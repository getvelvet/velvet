//! Host-configured local inventory and revision-pinned playback.

#[cfg(unix)]
mod fs_safe;
#[cfg(windows)]
#[path = "fs_safe_windows.rs"]
mod fs_safe;
#[cfg(target_os = "macos")]
mod fs_safe_darwin;
mod matcher;
mod probe;
mod scanner;
pub(crate) mod stream;
mod windows_policy;

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, watch};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use velvet_db::local::{LocalFile, LocalLookup};
use velvet_proto::{OpticalAudioBadge, StreamCandidate, StreamResolveRequest};

use crate::BrainState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RootIssue {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LocalLibraryKind {
    Movies,
    Series,
    Anime,
    Mixed,
}

impl LocalLibraryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Movies => "movies",
            Self::Series => "series",
            Self::Anime => "anime",
            Self::Mixed => "mixed",
        }
    }

    fn media_kind(self) -> &'static str {
        match self {
            Self::Movies => "movie",
            _ => self.as_str(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalLibraryConfig {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub kind: LocalLibraryKind,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub removable: bool,
    pub sentinel: Option<String>,
}

fn enabled() -> bool {
    true
}

#[cfg(not(windows))]
fn overlap(a: &Path, b: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        fs_safe_darwin::paths_overlap(a, b)
    }
    #[cfg(not(target_os = "macos"))]
    {
        a.starts_with(b) || b.starts_with(a)
    }
}

pub(crate) fn validate_libraries(
    libraries: &[LocalLibraryConfig],
    protected: &[PathBuf],
) -> Result<()> {
    #[cfg(not(windows))]
    let home = std::env::home_dir();
    #[cfg(not(windows))]
    let canonical_home = home.as_ref().and_then(|p| std::fs::canonicalize(p).ok());
    #[cfg(not(any(windows, target_os = "macos")))]
    let system = [
        "/root", "/boot", "/etc", "/proc", "/sys", "/dev", "/usr", "/bin", "/sbin", "/lib",
        "/lib32", "/lib64", "/var",
    ];
    #[cfg(windows)]
    let win_env = windows_policy::WindowsEnvRoots::from_env();

    let mut ids = HashSet::new();
    let mut roots: Vec<PathBuf> = Vec::new();
    for cfg in libraries {
        ensure!(
            !cfg.id.trim().is_empty()
                && cfg.id.len() <= 128
                && !cfg.id.chars().any(char::is_control),
            "invalid local library id"
        );
        ensure!(ids.insert(&cfg.id), "duplicate local library id {}", cfg.id);
        ensure!(
            !cfg.name.trim().is_empty(),
            "local library {} has no name",
            cfg.id
        );
        let path = &cfg.path;
        ensure!(
            path.is_absolute()
                && path.to_str().is_some_and(|p| !p.contains('\0'))
                && !path.components().any(|c| c == Component::ParentDir),
            "invalid root for local library {}",
            cfg.id
        );
        let path: PathBuf = path.components().collect();
        #[cfg(target_os = "macos")]
        {
            let is_protected = fs_safe_darwin::is_protected_root(
                &path,
                home.as_deref(),
                canonical_home.as_deref(),
                protected,
            );
            ensure!(!is_protected, "protected root for local library {}", cfg.id);
            ensure!(
                !roots.iter().any(|p| overlap(p, &path)),
                "overlapping root for local library {}",
                cfg.id
            );
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let is_protected = path == Path::new("/")
                || home.as_ref() == Some(&path)
                || canonical_home.as_ref() == Some(&path)
                || system.iter().any(|p| path.starts_with(p))
                || (path.starts_with("/run") && !path.starts_with("/run/media"))
                || path.components().any(|part| {
                    matches!(part, Component::Normal(name) if
                        matches!(name.to_str(), Some(".ssh" | ".gnupg" | ".config")))
                })
                || protected.iter().any(|p| overlap(p, &path));
            ensure!(!is_protected, "protected root for local library {}", cfg.id);
            ensure!(
                !roots.iter().any(|p| overlap(p, &path)),
                "overlapping root for local library {}",
                cfg.id
            );
        }
        #[cfg(windows)]
        {
            let raw = path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("invalid UTF-8 root for local library {}", cfg.id))?;
            windows_policy::parse_windows_root(raw)
                .map_err(|reason| anyhow::anyhow!("invalid root for local library {}: {reason}", cfg.id))?;
            ensure!(
                !windows_policy::is_protected_windows_path(raw, &win_env)
                    && !windows_policy::overlaps_any_protected(raw, protected),
                "protected root for local library {}",
                cfg.id
            );
            ensure!(
                !roots.iter().any(|existing| {
                    existing
                        .to_str()
                        .is_some_and(|e| windows_policy::windows_paths_overlap(e, raw))
                }),
                "overlapping root for local library {}",
                cfg.id
            );
        }
        if let Some(sentinel) = &cfg.sentinel {
            let path = Path::new(sentinel);
            ensure!(
                !sentinel.contains('\0')
                    && path.file_name().is_some_and(|n| n == path.as_os_str())
                    && matches!(path.components().next(), Some(Component::Normal(_))),
                "sentinel must be a single filename in local library {}",
                cfg.id
            );
            #[cfg(windows)]
            ensure!(
                windows_policy::is_valid_windows_component(sentinel),
                "sentinel contains an invalid Windows filename in local library {}",
                cfg.id
            );
        }
        ensure!(
            fs_safe::SUPPORTED || !cfg.enabled,
            "enabled local libraries require Linux, macOS, or Windows"
        );
        roots.push(path);
    }
    Ok(())
}

pub(crate) fn probe_root_access(cfg: &LocalLibraryConfig) -> std::result::Result<(), RootIssue> {
    fs_safe::open_root(cfg, None, None)
        .map(|_| ())
        .map_err(|error| scanner::classify_root_error(cfg, &error))
}

pub(crate) fn file_id(id: &str) -> Option<&str> {
    let raw = id.strip_prefix("local:")?;
    valid_id(raw).then_some(raw)
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn is_local_identity(hash: &str) -> bool {
    hash.starts_with("loc:")
}

pub(crate) fn local_uid(hash: &str) -> Option<&str> {
    let raw = hash.strip_prefix("loc:")?;
    (raw.len() == 16
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(hash)
}

pub(crate) fn is_candidate(candidate: &StreamCandidate) -> bool {
    candidate.provider == "local"
        && file_id(&candidate.id).is_some()
        && candidate.info_hash.as_deref().and_then(local_uid).is_some()
        && candidate.file_idx == Some(0)
}

pub(crate) fn filename(file: &LocalFile) -> &str {
    Path::new(&file.rel_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
}

fn candidate(file: &LocalFile) -> StreamCandidate {
    let name = filename(file);
    StreamCandidate {
        id: format!("local:{}", file.file_id),
        provider: "local".into(),
        debrid_provider: None,
        raw_title: name.to_owned(),
        filename: Some(name.to_owned()),
        info_hash: Some(file.uid.clone()),
        file_idx: Some(0),
        direct_url: None,
        size_bytes: file.revision.size_bytes as u64,
        seeders: 0,
        cached: true,
        parsed: velvet_ranker::parse_release(name, Some(name)),
        score: 0,
        optical_badge: OpticalAudioBadge::Unknown,
        veto: 0,
        why: 0,
        provenance: None,
        veto_line: None,
        release_group: None,
        print: None,
    }
}

type ScanReceipts = watch::Receiver<Option<Result<(), String>>>;

pub(crate) struct LocalMedia {
    scan: AsyncMutex<scanner::ScanCache>,
    pending_rescan: Mutex<Option<ScanReceipts>>,
    root_issues: Mutex<HashMap<String, RootIssue>>,
    pub tickets: stream::Tickets,
}

impl LocalMedia {
    pub fn new() -> Result<Self> {
        Ok(Self {
            scan: Default::default(),
            pending_rescan: Default::default(),
            root_issues: Default::default(),
            tickets: stream::Tickets::new()?,
        })
    }
}

impl BrainState {
    fn local_config(&self, id: &str) -> Option<&LocalLibraryConfig> {
        self.config
            .local_libraries
            .iter()
            .find(|cfg| cfg.enabled && cfg.id == id)
    }

    pub(crate) async fn scan_local_libraries(&self) -> Result<()> {
        let mut cache = self.local.scan.lock().await;
        self.run_local_scan(&mut cache, false).await
    }

    pub(crate) async fn request_local_rescan(self: &Arc<Self>) -> Result<()> {
        let mut receipt = {
            let mut pending = self.local.pending_rescan.lock().expect("rescan queue");
            if let Some(receipt) = pending.as_ref() {
                receipt.clone()
            } else {
                let (done, receipt) = watch::channel(None);
                *pending = Some(receipt.clone());
                let state = self.clone();
                tokio::spawn(async move {
                    let mut cache = state.local.scan.lock().await;
                    // While this run holds the scan lock, all new requests share
                    // at most one queued rerun. The worker owns both lifetimes.
                    state
                        .local
                        .pending_rescan
                        .lock()
                        .expect("rescan queue")
                        .take();
                    let result = state.run_local_scan(&mut cache, true).await;
                    done.send_replace(Some(result.map_err(|error| format!("{error:#}"))));
                });
                receipt
            }
        };
        let result = receipt
            .wait_for(Option::is_some)
            .await?
            .clone()
            .expect("completed rescan receipt");
        result.map_err(anyhow::Error::msg)
    }

    async fn run_local_scan(&self, cache: &mut scanner::ScanCache, force: bool) -> Result<()> {
        let (next_cache, issues) = scanner::rescan(
            &self.db,
            self.config.local_libraries.clone(),
            std::mem::take(cache),
            force,
        )
        .await?;
        *cache = next_cache;
        *self.local.root_issues.lock().expect("local root issues") = issues;
        Ok(())
    }

    pub(crate) fn local_root_issue(&self, id: &str) -> Option<RootIssue> {
        self.local
            .root_issues
            .lock()
            .expect("local root issues")
            .get(id)
            .cloned()
    }

    async fn lookup_local_source(
        &self,
        file: LocalFile,
    ) -> Result<Option<Arc<stream::LocalSource>>> {
        let Some(cfg) = self.local_config(&file.library_id) else {
            return Ok(None);
        };
        let library = self.db.local_libraries().await?.into_iter().find(|l| {
            l.library_id == cfg.id && Path::new(&l.root_path) == cfg.path && l.status == "online"
        });
        Ok(library.and_then(|library| {
            Some(Arc::new(stream::LocalSource {
                cfg: cfg.clone(),
                root: library.root?,
                sentinel_stamp: library.sentinel_stamp,
                file,
            }))
        }))
    }

    pub(crate) async fn local_source(
        &self,
        id: Option<&str>,
        uid: Option<&str>,
    ) -> Result<Option<Arc<stream::LocalSource>>> {
        if !self.config.has_local_libraries() {
            return Ok(None);
        }
        let file = if let Some(id) = id {
            self.db
                .local_file(id)
                .await?
                .filter(|f| uid.is_none_or(|u| u == f.uid))
        } else if let Some(uid) = uid {
            self.db.local_file_by_uid(uid).await?
        } else {
            None
        };
        match file {
            Some(file) => self.lookup_local_source(file).await,
            None => Ok(None),
        }
    }

    pub(crate) async fn local_candidates(
        &self,
        req: &StreamResolveRequest,
    ) -> Result<Vec<StreamCandidate>> {
        if !self.config.has_local_libraries() {
            return Ok(Vec::new());
        }
        if let Some(id) = file_id(&req.media_id) {
            return Ok(self
                .local_source(Some(id), None)
                .await?
                .into_iter()
                .map(|s| candidate(&s.file))
                .collect());
        }
        let tmdb = req
            .ids
            .tmdb
            .or_else(|| crate::parse_tmdb_id(&req.media_id))
            .and_then(|id| i64::try_from(id).ok());
        let work_id = match crate::parse_work_id(&req.media_id) {
            Some(id) => Some(id),
            None => self.db.resolve_legacy_media_id(&req.media_id).await?,
        };
        let imdb = req.ids.imdb.as_deref().or_else(|| {
            req.media_id
                .starts_with("tt")
                .then_some(req.media_id.as_str())
        });
        let files = self
            .db
            .local_lookup(LocalLookup {
                media_kind: req.kind.as_str(),
                tmdb_id: tmdb,
                imdb_id: imdb,
                work_id,
                season: req.season.map(i64::from),
                episode: req.episode.map(i64::from),
                abs_episode: req.unit.map(i64::from),
            })
            .await?;
        Ok(files
            .iter()
            .filter(|f| self.local_config(&f.library_id).is_some())
            .map(candidate)
            .collect())
    }

    pub(crate) async fn local_subtitle_tracks(
        &self,
        uid: &str,
        languages: &[String],
    ) -> Result<Vec<velvet_proto::ExternalSubtitle>> {
        let Some(source) = self.local_source(None, Some(uid)).await? else {
            return Ok(Vec::new());
        };
        let sidecars = self.db.local_sidecars(&source.file.file_id).await?;
        Ok(stream::subtitles_for(
            &self.local.tickets,
            &source,
            &sidecars,
            languages,
        ))
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
#[cfg(all(test, windows))]
mod tests_windows;
