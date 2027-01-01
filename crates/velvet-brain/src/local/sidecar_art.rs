//! Artwork files next to local media: `poster.jpg`, `fanart.jpg`, episode stills.
//!
//! The scanner only hashes them. Once its inventory is committed, new images are
//! framed into the artwork cache with bounded work, under a key made of their
//! content and a secret of this install. No client can ask for one by path, and
//! nothing here ever becomes a fetchable artwork source.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use futures::StreamExt;
use velvet_artwork::{ArtworkVariant, BACKDROP_FRAMING_VERSION, MAX_ARTWORK_BYTES};
use velvet_db::local::{FileRevision, LocalArt};

use super::{LocalLibraryConfig, fadvise, fs_safe};
use crate::{BrainState, artwork_rel_key_from_path, brain_artwork_path};

const SALT_KEY: &str = "artwork:local-salt";
/// One `<variant>/<sha256>` row per file this module put into the cache.
const BLOB_PREFIX: &str = "artwork:local:";
const INDEX_PREFIX: &str = "local-art-index:";
const ENCODERS: usize = 2;

/// Image extensions in order of preference.
const EXTENSIONS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];

/// One image, by content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArtFile {
    /// Relative to its library.
    pub rel_path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Sidecars {
    pub poster: Option<ArtFile>,
    pub backdrop: Option<ArtFile>,
    pub clearlogo: Option<ArtFile>,
    pub still: Option<ArtFile>,
    /// Images that are there but could not be read this time. What an earlier
    /// scan found of these stays.
    pub unreadable: Vec<ArtworkVariant>,
}

impl Sidecars {
    /// The images one file can carry itself: a film its poster, backdrop and
    /// logo, an episode only its still.
    pub(crate) fn of_file(&self, film: bool) -> Self {
        let mut own = self.clone();
        own.unreadable
            .retain(|&v| film != (v == ArtworkVariant::Landscape));
        if film {
            own.still = None;
        } else {
            (own.poster, own.backdrop, own.clearlogo) = (None, None, None);
        }
        own
    }

    /// The images of a video that no show lists: its own still, and the poster
    /// and backdrop of the folder it is filed under.
    pub(crate) fn in_folder(&self, folder: &Self) -> Self {
        let mut art = self.of_file(false);
        art.poster.clone_from(&folder.poster);
        art.backdrop.clone_from(&folder.backdrop);
        art.unreadable.extend(&folder.unreadable);
        art
    }

    pub(crate) fn files(&self) -> impl Iterator<Item = (ArtworkVariant, &ArtFile)> {
        [
            (ArtworkVariant::Poster, &self.poster),
            (ArtworkVariant::Backdrop, &self.backdrop),
            (ArtworkVariant::Clearlogo, &self.clearlogo),
            (ArtworkVariant::Landscape, &self.still),
        ]
        .into_iter()
        .filter_map(|(variant, file)| Some((variant, file.as_ref()?)))
    }
}

/// `name` split into its lowercase image stem and extension rank.
pub(crate) fn image_name(name: &str) -> Option<(&str, usize)> {
    let (stem, ext) = name.rsplit_once('.')?;
    let rank = EXTENSIONS
        .iter()
        .position(|known| ext.eq_ignore_ascii_case(known))?;
    (!stem.is_empty()).then_some((stem, rank))
}

/// The best image named after one of `stems`, earlier ones first.
pub(crate) fn pick<'a>(names: &[&'a str], stems: &[&str]) -> Option<&'a str> {
    names
        .iter()
        .filter_map(|name| {
            let (stem, ext) = image_name(name)?;
            let rank = stems.iter().position(|s| stem.eq_ignore_ascii_case(s))?;
            Some((rank, ext, *name))
        })
        .min()
        .map(|(_, _, name)| name)
}

/// Turns image content into cache paths. Images that turned out not to decode
/// have none.
#[derive(Clone)]
pub(crate) struct ArtKeys {
    salt: Arc<str>,
    unusable: Arc<Mutex<HashSet<String>>>,
}

impl ArtKeys {
    fn key(&self, variant: ArtworkVariant, content: &str) -> String {
        [
            "local-sidecar",
            variant.as_str(),
            BACKDROP_FRAMING_VERSION,
            content,
            &self.salt,
        ]
        .join("\0")
    }

    fn hash(&self, variant: ArtworkVariant, content: &str) -> String {
        velvet_artwork::sha256_hex(self.key(variant, content).as_bytes())
    }

    fn path(&self, variant: ArtworkVariant, file: Option<&ArtFile>) -> Option<String> {
        let hash = self.hash(variant, &file?.sha256);
        let unusable = self.unusable.lock().unwrap_or_else(|e| e.into_inner());
        (!unusable.contains(&hash)).then(|| brain_artwork_path(variant, &hash))
    }

    /// `earlier` is what the last scan stored in the same place.
    pub(crate) fn paths(&self, art: &Sidecars, earlier: &LocalArt) -> LocalArt {
        let path = |variant, file: &Option<ArtFile>, earlier: &Option<String>| {
            if art.unreadable.contains(&variant) {
                earlier.clone()
            } else {
                self.path(variant, file.as_ref())
            }
        };
        LocalArt {
            poster: path(ArtworkVariant::Poster, &art.poster, &earlier.poster),
            backdrop: path(ArtworkVariant::Backdrop, &art.backdrop, &earlier.backdrop),
            still: path(ArtworkVariant::Landscape, &art.still, &earlier.still),
            clearlogo: path(
                ArtworkVariant::Clearlogo,
                &art.clearlogo,
                &earlier.clearlogo,
            ),
        }
    }
}

/// Where the images of one scanned library can be opened again.
pub(crate) struct ArtRoot {
    pub cfg: LocalLibraryConfig,
    pub root: (i64, i64),
    pub sentinel: Option<String>,
    pub files: Vec<(ArtworkVariant, ArtFile)>,
}

struct Job {
    library: usize,
    variant: ArtworkVariant,
    file: ArtFile,
    key: String,
    hash: String,
}

/// The whole image, without leaving it in the page cache: a scan reads every
/// new image of a library, and afterwards only the framed copy is served.
pub(crate) fn read_image(file: &File, revision: FileRevision) -> std::io::Result<Vec<u8>> {
    let bytes = fs_safe::read_exact_at(file, 0, revision.size_bytes as usize);
    fadvise::drop_scanned(file, revision);
    bytes
}

fn blob_name(variant: ArtworkVariant, hash: &str) -> String {
    format!("{}/{hash}", variant.as_str())
}

enum Outcome {
    Stored,
    /// Not an image Velvet can show, whatever the library does.
    Unusable,
    /// Gone or changed since the walk, or the cache can't be written. The next
    /// scan tries again.
    Skipped,
}

fn store(data_dir: &Path, library: &ArtRoot, job: &Job) -> Outcome {
    let read = || -> std::io::Result<Vec<u8>> {
        let root = fs_safe::verify_root(&library.cfg, library.root, library.sentinel.as_deref())?;
        let file = fs_safe::open_regular_anchored(&root, Path::new(&job.file.rel_path))?;
        let revision = fs_safe::stat(&file)?.revision();
        if !(1..=MAX_ARTWORK_BYTES as i64).contains(&revision.size_bytes) {
            return Err(std::io::Error::other("image changed since the scan"));
        }
        read_image(&file, revision)
    };
    match read() {
        Ok(bytes) if velvet_artwork::sha256_hex(&bytes) == job.file.sha256 => {
            let key = job.key.as_bytes();
            match velvet_artwork::cache_image_bytes(data_dir, job.variant, key, &bytes) {
                Ok(_) => Outcome::Stored,
                Err(error) if velvet_artwork::is_usable_image(&bytes, job.variant) => {
                    tracing::warn!(library = %library.cfg.id, path = %job.file.rel_path, %error, "could not store local artwork");
                    Outcome::Skipped
                }
                Err(error) => {
                    tracing::warn!(library = %library.cfg.id, path = %job.file.rel_path, %error, "skipping unusable local artwork");
                    Outcome::Unusable
                }
            }
        }
        Ok(_) => Outcome::Skipped,
        Err(error) => {
            tracing::debug!(library = %library.cfg.id, path = %job.file.rel_path, %error, "local artwork unavailable");
            Outcome::Skipped
        }
    }
}

pub(crate) type ImageIndex = HashMap<std::path::PathBuf, (FileRevision, Option<String>)>;

pub(crate) async fn forget_index(db: &velvet_db::VelvetDb, library_id: &str) {
    let _ = db.kv_delete(&format!("{INDEX_PREFIX}{library_id}")).await;
}

impl BrainState {
    pub(crate) async fn local_art_keys(&self) -> Result<ArtKeys> {
        let salt = self
            .local
            .art_salt
            .get_or_try_init(|| async {
                if let Some(salt) = self.db.kv_get(SALT_KEY).await? {
                    return Ok::<Arc<str>, anyhow::Error>(salt.into());
                }
                let mut bytes = [0u8; 32];
                getrandom::fill(&mut bytes)
                    .map_err(|err| anyhow::anyhow!("local artwork salt: {err}"))?;
                let salt = hex::encode(bytes);
                self.db.kv_set(SALT_KEY, &salt).await?;
                Ok(salt.into())
            })
            .await?
            .clone();
        Ok(ArtKeys {
            salt,
            unusable: self.local.unusable_art.clone(),
        })
    }

    /// Image hashes of an earlier process, so a restart doesn't read every
    /// poster of a NAS again.
    pub(crate) async fn load_art_index(&self, library_id: &str) -> ImageIndex {
        let stored = self.db.kv_get(&format!("{INDEX_PREFIX}{library_id}")).await;
        let rows: Vec<(String, [i64; 4], Option<String>)> = stored
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        rows.into_iter()
            .map(|(path, [dev, ino, size_bytes, mtime_ns], sha)| {
                let revision = FileRevision {
                    dev,
                    ino,
                    size_bytes,
                    mtime_ns,
                };
                (path.into(), (revision, sha))
            })
            .collect()
    }

    pub(crate) async fn save_art_index(&self, library_id: &str, index: &ImageIndex) {
        let mut rows: Vec<_> = index
            .iter()
            .filter_map(|(path, (r, sha))| {
                let stamp = [r.dev, r.ino, r.size_bytes, r.mtime_ns];
                Some((path.to_str()?, stamp, sha))
            })
            .collect();
        rows.sort_unstable();
        let key = format!("{INDEX_PREFIX}{library_id}");
        let saved = match serde_json::to_string(&rows) {
            Ok(raw) if !rows.is_empty() => self.db.kv_set(&key, &raw).await,
            _ => self.db.kv_delete(&key).await,
        };
        if let Err(error) = saved {
            tracing::debug!(library = %library_id, %error, "could not remember local artwork hashes");
        }
    }

    /// Bring the artwork cache in line with a committed scan: frame images it
    /// lacks (new ones, or all of them after the cache was cleared), forget the
    /// ones that don't decode, and drop files no title uses any more.
    pub(crate) async fn publish_local_art(&self, libraries: Vec<ArtRoot>) -> Result<()> {
        let keys = self.local_art_keys().await?;
        let data_dir = self.config.data_dir.clone();
        let libraries = Arc::new(libraries);
        // A sidecar may belong to nothing that shows it, like the still of a film.
        let used = self.used_artwork().await?;
        let jobs = {
            let (keys, data_dir, libraries) = (keys.clone(), data_dir.clone(), libraries.clone());
            tokio::task::spawn_blocking(move || {
                let mut seen = HashSet::new();
                let mut jobs = Vec::new();
                for (library, root) in libraries.iter().enumerate() {
                    for (variant, file) in &root.files {
                        let hash = keys.hash(*variant, &file.sha256);
                        if keys.path(*variant, Some(file)).is_some()
                            && used.contains(&blob_name(*variant, &hash))
                            && seen.insert(hash.clone())
                            && !velvet_artwork::artwork_cache_path(&data_dir, *variant, &hash)
                                .is_file()
                        {
                            jobs.push(Job {
                                library,
                                variant: *variant,
                                file: file.clone(),
                                key: keys.key(*variant, &file.sha256),
                                hash,
                            });
                        }
                    }
                }
                jobs
            })
            .await?
        };
        // Remember each file before it exists, so none can be left behind.
        let blobs: Vec<_> = jobs
            .iter()
            .map(|job| {
                let key = format!("{BLOB_PREFIX}{}", blob_name(job.variant, &job.hash));
                (key, "1".to_owned())
            })
            .collect();
        if !blobs.is_empty() {
            self.db.kv_set_many_if_absent(&blobs).await?;
        }
        let unusable: Vec<String> = futures::stream::iter(jobs)
            .map(|job| {
                let (libraries, data_dir) = (libraries.clone(), data_dir.clone());
                async move {
                    let outcome = tokio::task::spawn_blocking(move || {
                        let outcome = store(&data_dir, &libraries[job.library], &job);
                        (outcome, job)
                    })
                    .await;
                    match outcome {
                        Ok((Outcome::Unusable, job)) => Some((job.variant, job.hash)),
                        _ => None,
                    }
                }
            })
            .buffer_unordered(ENCODERS)
            .filter_map(futures::future::ready)
            .map(|(variant, hash)| {
                let path = brain_artwork_path(variant, &hash);
                keys.unusable
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(hash);
                path
            })
            .collect()
            .await;

        let mut palettes = Vec::new();
        for show in self.db.local_shows().await? {
            if !show.is_local_only() || show.palette_json.is_some() {
                continue;
            }
            let Some((variant, sha)) = [&show.poster_path, &show.backdrop_path]
                .into_iter()
                .flatten()
                .filter(|path| !unusable.contains(path))
                .find_map(|path| crate::parse_brain_artwork_path(path))
            else {
                continue;
            };
            let path = velvet_artwork::artwork_cache_path(&data_dir, variant, sha);
            let palette = tokio::task::spawn_blocking(move || {
                velvet_artwork::extract_adaptive_palette_from_path(&path)
            })
            .await?;
            if let Ok(palette) = palette {
                palettes.push((show.show_id, serde_json::to_string(&palette)?));
            }
        }
        if !unusable.is_empty() || !palettes.is_empty() {
            self.db.settle_local_artwork(&unusable, &palettes).await?;
        }
        self.reclaim_local_art().await
    }

    /// Every artwork file some title refers to, as [`blob_name`] spells it.
    async fn used_artwork(&self) -> Result<HashSet<String>> {
        let paths = self.db.active_artwork_paths().await?;
        Ok(paths
            .iter()
            .filter_map(|path| artwork_rel_key_from_path(path))
            .collect())
    }

    /// Drop the cached files of local images that no title uses any more.
    pub(crate) async fn reclaim_local_art(&self) -> Result<()> {
        let stored = self.db.kv_keys_with_prefix(BLOB_PREFIX).await?;
        if stored.is_empty() {
            return Ok(());
        }
        let used = self.used_artwork().await?;
        for key in stored {
            let Some(rel) = key.strip_prefix(BLOB_PREFIX).filter(|k| !used.contains(*k)) else {
                continue;
            };
            if let Some((variant, sha)) = rel.split_once('/')
                && let Some(variant) = ArtworkVariant::parse(variant)
                && velvet_artwork::ensure_valid_hash_filename(&format!("{sha}.webp")).is_ok()
            {
                velvet_artwork::remove_cached(&self.config.data_dir, variant, sha);
            }
            self.db.kv_delete(&key).await?;
        }
        Ok(())
    }
}
