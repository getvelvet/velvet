use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use velvet_artwork::ArtworkVariant;
use velvet_db::VelvetDb;
use velvet_db::local::{
    FileRevision, LocalArt, LocalExtra, LocalExtraChanges, LocalExtraUpdate, LocalFile,
    LocalFileUpdate, LocalLibrary, LocalShow, LocalShowChanges, LocalSidecar, LocalUnit,
};

use super::{
    InventoryChanges, LocalLibraryConfig, LocalLibraryKind, MATCH_STATE_MANUAL, NfoPrecedence,
    RootIssue, fadvise, fs_safe, matcher, nfo, probe,
    sidecar_art::{self, ArtFile, ArtKeys, ArtRoot, Sidecars},
    tmdb_lookup,
};
use crate::BrainState;
use crate::preflight::{ProbeReport, facts_row};

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
thread_local! { static STEM_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

type DirectoryRevision = (i64, i64, i64, i64);
type DirectoryCache = HashMap<PathBuf, (DirectoryRevision, Vec<OsString>)>;
#[derive(Default)]
pub struct LibraryCache {
    directories: DirectoryCache,
    rejected: HashMap<PathBuf, FileRevision>,
    nfos: HashMap<PathBuf, (FileRevision, Option<Arc<nfo::Nfo>>)>,
    /// Content hashes of artwork files (`None`: not usable as artwork).
    pub(crate) images: sidecar_art::ImageIndex,
    pub(crate) images_changed: bool,
}

impl LibraryCache {
    pub(crate) fn with_images(images: sidecar_art::ImageIndex) -> Self {
        Self {
            images,
            ..Self::default()
        }
    }
}

pub type ScanCache = HashMap<String, LibraryCache>;

struct Seen {
    path: String,
    revision: FileRevision,
    head_hash: Option<String>,
    os_hash: Option<String>,
    report: Option<ProbeReport>,
    sidecars: Vec<LocalSidecar>,
    nfo: nfo::FileNfoCandidates,
    /// Images named after this video, or for the only film of a folder.
    art: Sidecars,
    /// Images of the top-level folder it is in, for a video no show can list.
    folder_art: Sidecars,
    /// An `.nfo` that describes this video could not be read this time.
    unreliable: bool,
}

/// A video in an extras folder.
struct SeenExtra {
    seen: Seen,
    /// The folder of the film or show it belongs to.
    parent_dir: String,
    kind: &'static str,
}

/// What a directory passes on to one below it.
#[derive(Clone, Default)]
struct Inherited {
    /// For a season folder: the show folder it is in.
    show: nfo::ShowNfo,
    /// The nearest local-only show above, never the library root.
    outer: Option<Arc<nfo::ShowFolder>>,
    /// Whether the show above, if there is one, could not be read this time.
    outer_unreadable: bool,
    /// A `Shorts` folder counts only as a show of its own or as part of a
    /// local-only one. Everywhere else it holds extras.
    shorts: bool,
    /// The folder above looks like one of a film or show.
    titled: bool,
}

struct ScanHistory<'a> {
    previous: &'a HashMap<(String, String), LocalFile>,
    extras: &'a HashMap<(String, String), LocalExtra>,
    /// Previously played files and pre-upgrade rows without a head digest.
    hashed: HashSet<(i64, Option<&'a str>)>,
    check_cancelled: &'a dyn Fn() -> io::Result<()>,
    wait_for_idle: &'a dyn Fn() -> io::Result<()>,
}

struct Walk<'a> {
    library_id: &'a str,
    library_kind: LocalLibraryKind,
    history: &'a ScanHistory<'a>,
    remounted: bool,
    fast: LibraryCache,
    scanned: LibraryCache,
    cache_directories: bool,
    directories: HashSet<(i64, i64)>,
    incomplete: HashSet<PathBuf>,
    case_sensitive: bool,
    network_fs: bool,
    video_entries: bool,
    seen: Vec<Seen>,
    extras: Vec<SeenExtra>,
    /// Folders whose `tvshow.nfo` could not be read this time.
    unreadable_shows: HashSet<String>,
}

#[derive(Default)]
struct Siblings {
    sidecars: Vec<(PathBuf, FileRevision, String)>,
    /// Exact-stem `.nfo` entries (`None` marks a conflicting case/NFC collision).
    stem_nfos: HashMap<String, Option<Arc<nfo::Nfo>>>,
    /// Stems whose `.nfo` could not be read.
    failed_nfos: HashSet<String>,
    /// Folder-level `movie.nfo` (`Some(None)` if multiple conflicting `movie.nfo` exist).
    movie_nfo: Option<Option<Arc<nfo::Nfo>>>,
    /// Number of unignored video candidates seen in this directory (before probing).
    video_candidates: usize,
    videos: Vec<Seen>,
}

fn directory_revision(dir: &File) -> io::Result<DirectoryRevision> {
    Ok(fs_safe::stat(dir)?.dir_revision())
}

fn is_shorts(name: &str) -> bool {
    name.eq_ignore_ascii_case("shorts")
}

fn skip_dir(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase()
            .replace(['_', '-', '.'], " ")
            .as_str(),
        "extras"
            | "trailers"
            | "deleted scenes"
            | "featurettes"
            | "behind the scenes"
            | "interviews"
            | "shorts"
            | "other"
    )
}

/// What the folder names of Kodi and Jellyfin say about the videos in them.
fn extra_kind(name: &str) -> Option<&'static str> {
    Some(
        match name
            .to_ascii_lowercase()
            .replace(['_', '-', '.'], " ")
            .as_str()
        {
            "extras" => "extra",
            "featurettes" => "featurette",
            "deleted scenes" => "deleted_scene",
            "behind the scenes" => "behind_the_scenes",
            "interviews" => "interview",
            "scenes" => "scene",
            "shorts" => "short",
            "trailers" => "trailer",
            _ => return None,
        },
    )
}

fn video_format(format: &str) -> bool {
    matches!(
        format,
        "mkv" | "mp4" | "m4v" | "mov" | "avi" | "ts" | "m2ts" | "webm" | "mpg" | "mpeg" | "wmv"
    )
}

fn suffix(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn subtitle_format(format: &str) -> bool {
    matches!(format, "srt" | "ass" | "ssa" | "vtt")
}

fn ignored_video(path: &Path, rev: FileRevision) -> bool {
    if rev.size_bytes < fs_safe::MIN_VIDEO {
        return true;
    }
    path.file_stem()
        .and_then(OsStr::to_str)
        .is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            name.ends_with("-trailer")
                || name.contains("-trailer.")
                || name.ends_with(".trailer")
                || name.contains(".trailer.")
                || (rev.size_bytes < 300_000_000
                    && name
                        .split(|c: char| !c.is_alphanumeric())
                        .any(|part| part == "sample"))
        })
}

fn make_sidecar(path: &Path, rev: FileRevision, format: String, flags: &str) -> LocalSidecar {
    let mut sidecar = LocalSidecar {
        rel_path: fs_safe::db_rel_path(path).unwrap_or_default(),
        format,
        lang: None,
        forced: false,
        sdh: false,
        is_default: false,
        size_bytes: rev.size_bytes,
        mtime_ns: rev.mtime_ns,
    };
    for flag in flags.split('.') {
        match flag.to_ascii_lowercase().as_str() {
            "forced" => sidecar.forced = true,
            "sdh" | "hi" => sidecar.sdh = true,
            "default" => sidecar.is_default = true,
            lang if sidecar.lang.is_none() => {
                sidecar.lang = crate::subtitles::normalize_lang_code(lang)
            }
            _ => {}
        }
    }
    sidecar
}

impl Walk<'_> {
    fn enter(&mut self, dir: &File, depth: usize) -> io::Result<DirectoryRevision> {
        (self.history.check_cancelled)()?;
        let revision = directory_revision(dir)?;
        if depth > 128 || !self.directories.insert((revision.0, revision.1)) {
            return Err(io::Error::other(
                "library contains a cyclic or too-deep directory",
            ));
        }
        Ok(revision)
    }

    /// The folder of the film or show that extras in `folder` belong to. Extras
    /// of a season are extras of the show. The library itself is nobody's.
    fn title_dir(&self, folder: &Path) -> Option<String> {
        let above = folder.parent()?;
        let season = above
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| {
                self.library_kind != LocalLibraryKind::Movies
                    && matcher::is_season_folder(name, self.library_kind)
            });
        let title = if season { above.parent()? } else { above };
        fs_safe::db_rel_path(title).filter(|rel| !rel.is_empty())
    }

    fn visit_extras(
        &mut self,
        dir: &File,
        relative: &Path,
        parent_dir: &str,
        kind: &'static str,
        depth: usize,
    ) -> io::Result<()> {
        let mut names = Vec::new();
        for entry in fs_safe::read_names(dir)? {
            match entry {
                Ok(name) => names.push(name),
                Err(error) => self.skip(relative, &error),
            }
        }
        let stills = self.still_names(&names);
        for name in &names {
            let path = relative.join(name);
            if let Err(error) = self.visit_extra(dir, name, &path, parent_dir, kind, depth, &stills)
            {
                if error.kind() == ErrorKind::Interrupted {
                    return Err(error);
                }
                self.skip(&path, &error);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_extra(
        &mut self,
        dir: &File,
        name: &OsStr,
        path: &Path,
        parent_dir: &str,
        kind: &'static str,
        depth: usize,
        stills: &HashMap<String, String>,
    ) -> io::Result<()> {
        let Some(name_str) = name.to_str().filter(|name| !fs_safe::skip_entry(name)) else {
            return Ok(());
        };
        let pin = match fs_safe::inspect(dir, name) {
            Ok(pin) => pin,
            Err(error) if error.kind() == ErrorKind::Unsupported => return Ok(()),
            Err(_) if !video_format(&suffix(path)) => return Ok(()),
            Err(error) => return Err(error),
        };
        let st = fs_safe::stat(&pin)?;
        if st.kind == fs_safe::EntryKind::Dir {
            let child = self.open_child(dir, name, &st)?;
            self.enter(&child, depth + 1)?;
            // `Extras/Interviews` says more than `Extras`.
            let kind = extra_kind(name_str).unwrap_or(kind);
            return self.visit_extras(&child, path, parent_dir, kind, depth + 1);
        }
        let rev = st.revision();
        if st.kind != fs_safe::EntryKind::File
            || !video_format(&suffix(path))
            || rev.size_bytes < fs_safe::MIN_VIDEO
        {
            return Ok(());
        }
        let known = fs_safe::db_rel_path(path)
            .and_then(|rel| self.history.extras.get(&(self.library_id.to_owned(), rel)))
            .filter(|old| !self.remounted && old.revision == rev)
            .map(|old| (old.head_hash.clone(), old.os_hash.clone()));
        let Some(mut seen) = self.probe_file(&pin, path, rev, known)? else {
            return Ok(());
        };
        let stem = path.file_stem().and_then(OsStr::to_str).unwrap_or_default();
        if let Some(still) = stills.get(&fs_safe::stem_match_key(stem, self.case_sensitive)) {
            let relative = path.parent().unwrap_or(Path::new(""));
            match self.inspect_image(dir, still, relative) {
                Ok(file) => seen.art.still = file,
                Err(error) => {
                    self.unreadable_image(&relative.join(still), &error);
                    seen.art.unreadable.push(ArtworkVariant::Landscape);
                }
            }
        }
        self.extras.push(SeenExtra {
            seen,
            parent_dir: parent_dir.to_owned(),
            kind,
        });
        Ok(())
    }

    fn open_child(&self, dir: &File, name: &OsStr, st: &fs_safe::Stat) -> io::Result<File> {
        let child = fs_safe::open_dir(dir, name)?;
        if fs_safe::stat(&child)?.identity() != st.identity() {
            return Err(io::Error::other("directory changed during library scan"));
        }
        Ok(child)
    }

    /// Whether no show can list this video, so its folder stands for it.
    fn unlisted(&self, seen: &Seen) -> bool {
        if self.library_kind == LocalLibraryKind::Videos {
            return true;
        }
        let key = (self.library_id.to_owned(), seen.path.clone());
        let matched = |old: &LocalFile| old.match_state != 0;
        !self.history.previous.get(&key).is_some_and(matched)
            && !seen
                .nfo
                .stem
                .as_ref()
                .is_some_and(|nfo| nfo.kind == nfo::NfoKind::Episode)
            && matcher::parse(Path::new(&seen.path), self.library_kind)
                .units
                .is_empty()
    }

    fn visit(
        &mut self,
        dir: &File,
        relative: &Path,
        depth: usize,
        inherited: &Inherited,
    ) -> io::Result<()> {
        let before = self.enter(dir, depth)?;
        let first_seen = self.seen.len();
        let cached = if self.cache_directories && !self.network_fs {
            self.fast.directories.remove(relative)
        } else {
            None
        };
        let names = match cached {
            Some((stamp, names)) if stamp == before => names,
            _ => {
                let mut names = Vec::new();
                for entry in fs_safe::read_names(dir)? {
                    match entry {
                        Ok(name) => names.push(name),
                        Err(error) => self.skip(relative, &error),
                    }
                }
                names
            }
        };
        let mut complete = !self.incomplete.contains(relative);
        let rel_dir = match fs_safe::db_rel_path(relative) {
            Some(rel) if !rel.is_empty() => rel,
            _ => ".".to_owned(),
        };
        // Inspect any `tvshow.nfo` in this directory BEFORE descending into
        // `Season N` subdirectories so directory enumeration order never matters.
        let mut nfos: Vec<Arc<nfo::Nfo>> = Vec::new();
        let mut blocked = false;
        let mut unreadable = false;
        for name in &names {
            if let Some(name_str) = name.to_str()
                && !fs_safe::skip_entry(name_str)
                && name_str.eq_ignore_ascii_case("tvshow.nfo")
            {
                let path = relative.join(name);
                match self.inspect_nfo(dir, name, &path) {
                    Ok(Some(found)) if found.valid_for_series() => nfos.push(found),
                    Ok(_) => blocked = true,
                    Err(error) => {
                        self.skip(&path, &error);
                        complete = false;
                        unreadable = true;
                    }
                }
            }
        }
        blocked |= nfos.windows(2).any(|pair| pair[0] != pair[1]);
        let own_show = if unreadable {
            nfo::ShowNfo::Blocked { unreadable: true }
        } else if blocked {
            nfo::ShowNfo::Blocked { unreadable: false }
        } else if let Some(found) = nfos.pop() {
            nfo::ShowNfo::Valid(Arc::new(nfo::ShowFolder {
                tagged: relative
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(matcher::has_provider_tag),
                nfo: Arc::unwrap_or_clone(found),
                rel_dir: rel_dir.clone(),
                art: self.show_art(dir, relative, &names),
            }))
        } else {
            nfo::ShowNfo::Absent
        };
        if matches!(own_show, nfo::ShowNfo::Blocked { unreadable: true }) {
            self.unreadable_shows.insert(rel_dir.clone());
        }
        let outer_unreadable = match own_show {
            nfo::ShowNfo::Absent => inherited.outer_unreadable,
            nfo::ShowNfo::Blocked { unreadable: true } => rel_dir != ".",
            _ => false,
        };
        if inherited.shorts
            && inherited.outer.is_none()
            && !matches!(own_show, nfo::ShowNfo::Valid(_))
        {
            if outer_unreadable {
                // Unknown is not gone: keep what an earlier scan found here.
                self.incomplete.insert(relative.to_path_buf());
            } else if let Some(parent_dir) = self.title_dir(relative) {
                return self.visit_extras(dir, relative, &parent_dir, "short", depth);
            }
            return Ok(());
        }
        // Another `tvshow.nfo`, readable or not, ends what is inherited.
        let (show, outer) = match &own_show {
            nfo::ShowNfo::Absent => (inherited.show.clone(), inherited.outer.clone()),
            own => (own.clone(), None),
        };
        let below = Inherited {
            show: own_show,
            outer: show
                .valid()
                .filter(|folder| folder.is_local_only() && folder.rel_dir != ".")
                .cloned()
                .or_else(|| outer.clone()),
            outer_unreadable,
            shorts: false,
            titled: names.iter().filter_map(|name| name.to_str()).any(|name| {
                video_format(&suffix(Path::new(name)))
                    || name.eq_ignore_ascii_case("tvshow.nfo")
                    || matcher::is_season_folder(name, self.library_kind)
            }),
        };
        let mut siblings = Siblings::default();
        for name in &names {
            let path = relative.join(name);
            if let Err(error) = self.visit_entry(dir, name, &path, depth, &below, &mut siblings) {
                if error.kind() == ErrorKind::Interrupted {
                    return Err(error);
                }
                self.skip(&path, &error);
                complete = false;
                if suffix(&path) == "nfo"
                    && let Some(stem) = path.file_stem().and_then(OsStr::to_str)
                {
                    let key = fs_safe::stem_match_key(stem, self.case_sensitive);
                    siblings.failed_nfos.insert(key);
                }
            }
        }
        let Siblings {
            sidecars,
            stem_nfos,
            failed_nfos,
            movie_nfo,
            video_candidates,
            mut videos,
        } = siblings;
        // Longest stem wins ("Movie.Commentary.srt" belongs to
        // "Movie.Commentary.mkv" if present, otherwise it can belong to Movie).
        // On macOS, match on NFC (and lowercased on case-insensitive volumes)
        // keys while keeping stored `rel_path` raw for exact reopening.
        let stems: Vec<_> = videos
            .iter()
            .map(|v| {
                let raw = Path::new(&v.path)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                fs_safe::stem_match_key(raw, self.case_sensitive)
            })
            .collect();
        let mut owners: HashMap<&str, Vec<usize>> = HashMap::new();
        if !sidecars.is_empty() {
            for (index, stem) in stems.iter().enumerate() {
                owners.entry(stem).or_default().push(index);
            }
        }
        for (path, rev, format) in sidecars {
            let raw_stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let stem = fs_safe::stem_match_key(raw_stem, self.case_sensitive);
            // Peel whole suffixes only, so "Clip.10" cannot match "Clip.1".
            let mut prefix = stem.as_str();
            loop {
                #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
                STEM_CHECKS.set(STEM_CHECKS.get() + 1);
                if let Some(indices) = owners.get(prefix) {
                    for &index in indices {
                        videos[index].sidecars.push(make_sidecar(
                            &path,
                            rev,
                            format.clone(),
                            &stem[prefix.len()..],
                        ));
                    }
                    break;
                }
                let Some((shorter, _)) = prefix.rsplit_once('.') else {
                    break;
                };
                prefix = shorter;
            }
        }
        // Only apply folder-level `movie.nfo` when the directory completed cleanly
        // and contains a single video candidate so flat multi-movie directories
        // (even with an unreadable or rejected sibling) can never cross-contaminate.
        let single_video_movie_nfo = (complete && video_candidates == 1 && videos.len() == 1)
            .then(|| movie_nfo.flatten())
            .flatten();
        let show_unreadable =
            outer_unreadable || matches!(show, nfo::ShowNfo::Blocked { unreadable: true });
        let stills = if self.library_kind == LocalLibraryKind::Movies {
            HashMap::new()
        } else {
            self.still_names(&names)
        };
        for (video, vstem) in videos.iter_mut().zip(&stems) {
            video.nfo = nfo::FileNfoCandidates {
                stem: stem_nfos.get(vstem).cloned().flatten(),
                movie_folder: single_video_movie_nfo.clone(),
                show: show.valid().cloned(),
                outer_show: outer.clone(),
            };
            video.unreliable = show_unreadable
                || failed_nfos.contains(vstem)
                || (video_candidates == 1 && failed_nfos.contains("movie"));
            // Only a folder of its own says whose poster it is.
            if video_candidates == 1 && show.valid().is_none() {
                video.art = self.show_art(dir, relative, &names);
            }
            if let Some(name) = stills.get(vstem) {
                match self.inspect_image(dir, name, relative) {
                    Ok(still) => video.art.still = still,
                    Err(error) => {
                        self.unreadable_image(&relative.join(name), &error);
                        video.art.unreadable.push(ArtworkVariant::Landscape);
                    }
                }
            }
        }
        for video in &mut videos {
            video
                .sidecars
                .sort_unstable_by(|a, b| a.rel_path.cmp(&b.rel_path));
        }
        self.seen.extend(videos);
        // The folder a file without a show is filed under is its card.
        if depth == 1
            && matches!(
                self.library_kind,
                LocalLibraryKind::Videos | LocalLibraryKind::Series | LocalLibraryKind::Anime
            )
        {
            let unlisted: Vec<usize> = (first_seen..self.seen.len())
                .filter(|&at| self.unlisted(&self.seen[at]))
                .collect();
            if !unlisted.is_empty() {
                let art = self.folder_art(dir, relative, &names, &["folder", "poster", "cover"]);
                for at in unlisted {
                    self.seen[at].folder_art = art.clone();
                }
            }
        }
        if directory_revision(dir)? != before {
            self.skip(
                relative,
                &io::Error::other("directory changed during library scan"),
            );
        } else if complete && self.cache_directories {
            self.scanned
                .directories
                .insert(relative.to_path_buf(), (before, names));
        }
        Ok(())
    }

    fn inspect_nfo(
        &mut self,
        dir: &File,
        name: &OsStr,
        path: &Path,
    ) -> io::Result<Option<Arc<nfo::Nfo>>> {
        let pin = match fs_safe::inspect(dir, name) {
            Ok(pin) => pin,
            Err(error) if error.kind() == ErrorKind::Unsupported => return Ok(None),
            Err(error) => return Err(error),
        };
        let st = fs_safe::stat(&pin)?;
        if st.kind != fs_safe::EntryKind::File {
            return Ok(None);
        }
        let rev = st.revision();
        self.read_nfo_cached(&pin, path, rev)
    }

    fn read_nfo_cached(
        &mut self,
        pin: &File,
        path: &Path,
        rev: FileRevision,
    ) -> io::Result<Option<Arc<nfo::Nfo>>> {
        if !(1..=nfo::MAX_NFO_BYTES).contains(&rev.size_bytes) {
            return Ok(None);
        }
        if let Some((cached_rev, cached_ids)) = self.fast.nfos.get(path)
            && *cached_rev == rev
        {
            let cloned = cached_ids.clone();
            self.scanned
                .nfos
                .insert(path.to_path_buf(), (rev, cloned.clone()));
            return Ok(cloned);
        }
        let parsed = nfo::read_nfo_pin(pin, rev)?.map(Arc::new);
        self.scanned
            .nfos
            .insert(path.to_path_buf(), (rev, parsed.clone()));
        Ok(parsed)
    }

    /// Poster, backdrop and logo of the title a folder is about. Artwork that
    /// can't be read never keeps the folder itself from being understood.
    fn show_art(&mut self, dir: &File, relative: &Path, names: &[OsString]) -> Sidecars {
        self.folder_art(dir, relative, names, &["poster", "folder"])
    }

    fn folder_art(
        &mut self,
        dir: &File,
        relative: &Path,
        names: &[OsString],
        posters: &[&str],
    ) -> Sidecars {
        let names: Vec<&str> = names
            .iter()
            .filter_map(|name| name.to_str())
            .filter(|name| !fs_safe::skip_entry(name))
            .collect();
        let mut art = Sidecars::default();
        for (variant, stems) in [
            (ArtworkVariant::Poster, posters),
            (ArtworkVariant::Backdrop, &["fanart", "backdrop"]),
            (ArtworkVariant::Clearlogo, &["clearlogo", "logo"]),
        ] {
            let Some(name) = sidecar_art::pick(&names, stems) else {
                continue;
            };
            match self.inspect_image(dir, name, relative) {
                Ok(file) => match variant {
                    ArtworkVariant::Poster => art.poster = file,
                    ArtworkVariant::Backdrop => art.backdrop = file,
                    _ => art.clearlogo = file,
                },
                Err(error) => {
                    self.unreadable_image(&relative.join(name), &error);
                    art.unreadable.push(variant);
                }
            }
        }
        art
    }

    fn unreadable_image(&self, path: &Path, error: &io::Error) {
        tracing::warn!(library = %self.library_id, path = %path.display(), %error, "could not read local artwork");
    }

    /// The still of each video stem in a directory: `<stem>-thumb.*`, else
    /// `<stem>.*`.
    fn still_names(&self, names: &[OsString]) -> HashMap<String, String> {
        let mut best: HashMap<String, (bool, usize, &str)> = HashMap::new();
        for name in names.iter().filter_map(|name| name.to_str()) {
            let Some((stem, ext)) = sidecar_art::image_name(name) else {
                continue;
            };
            if fs_safe::skip_entry(name) {
                continue;
            }
            let thumb = stem.len().checked_sub("-thumb".len()).filter(|&at| {
                stem.is_char_boundary(at) && stem[at..].eq_ignore_ascii_case("-thumb")
            });
            let key =
                fs_safe::stem_match_key(&stem[..thumb.unwrap_or(stem.len())], self.case_sensitive);
            let rank = (thumb.is_none(), ext, name);
            let slot = best.entry(key).or_insert(rank);
            *slot = rank.min(*slot);
        }
        best.into_iter()
            .map(|(key, (_, _, name))| (key, name.to_owned()))
            .collect()
    }

    /// Hash one artwork file. An unusable one is `None`; only a file that could
    /// not be read is an error.
    fn inspect_image(
        &mut self,
        dir: &File,
        name: &str,
        relative: &Path,
    ) -> io::Result<Option<ArtFile>> {
        let path = relative.join(name);
        let Some(rel_path) = fs_safe::db_rel_path(&path) else {
            return Ok(None);
        };
        let pin = match fs_safe::inspect(dir, OsStr::new(name)) {
            Ok(pin) => pin,
            Err(error) if matches!(error.kind(), ErrorKind::Unsupported | ErrorKind::NotFound) => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let st = fs_safe::stat(&pin)?;
        if st.kind != fs_safe::EntryKind::File {
            return Ok(None);
        }
        let rev = st.revision();
        let known = self
            .scanned
            .images
            .get(&path)
            .or_else(|| self.fast.images.get(&path))
            .filter(|(cached, _)| *cached == rev);
        let sha256 = match known {
            Some((_, sha)) => sha.clone(),
            None => {
                self.scanned.images_changed = true;
                self.hash_image(&pin, &path, rev)?
            }
        };
        self.scanned.images.insert(path, (rev, sha256.clone()));
        Ok(sha256.map(|sha256| ArtFile { rel_path, sha256 }))
    }

    fn hash_image(&self, pin: &File, path: &Path, rev: FileRevision) -> io::Result<Option<String>> {
        if !(1..=velvet_artwork::MAX_ARTWORK_BYTES as i64).contains(&rev.size_bytes) {
            tracing::warn!(library = %self.library_id, path = %path.display(), bytes = rev.size_bytes, "skipping oversized local artwork");
            return Ok(None);
        }
        let file = fs_safe::read_regular(pin)?;
        let bytes = sidecar_art::read_image(&file, rev)?;
        if fs_safe::stat(&file)?.revision() != rev {
            return Err(io::Error::other("artwork changed during library scan"));
        }
        if let Err(error) = velvet_artwork::source_dimensions(&bytes) {
            tracing::warn!(library = %self.library_id, path = %path.display(), %error, "skipping unusable local artwork");
            return Ok(None);
        }
        Ok(Some(velvet_artwork::sha256_hex(&bytes)))
    }

    fn visit_entry(
        &mut self,
        dir: &File,
        name: &OsStr,
        path: &Path,
        depth: usize,
        below: &Inherited,
        siblings: &mut Siblings,
    ) -> io::Result<()> {
        let Some(name_str) = name.to_str() else {
            return Ok(());
        };
        if fs_safe::skip_entry(name_str) {
            return Ok(());
        }
        // `tvshow.nfo` was already inspected before descending into subdirectories.
        if name_str.eq_ignore_ascii_case("tvshow.nfo") {
            return Ok(());
        }
        let pin = match fs_safe::inspect(dir, name) {
            Ok(pin) => pin,
            Err(error) if error.kind() == ErrorKind::Unsupported => return Ok(()),
            // Artwork is read on its own and says nothing about the rest of the
            // folder: a `movie.nfo` next to it still counts.
            Err(_) if sidecar_art::image_name(name_str).is_some() => return Ok(()),
            Err(error) => return Err(error),
        };
        let st = fs_safe::stat(&pin)?;
        if st.kind == fs_safe::EntryKind::Dir {
            // In a `videos` library every folder is the viewer's own.
            let own_folders = self.library_kind == LocalLibraryKind::Videos;
            let shorts = !own_folders && is_shorts(name_str);
            if !own_folders
                && !shorts
                && let Some(kind) = extra_kind(name_str)
                // "Scenes" can be a genre, or a film.
                && (kind != "scene" || below.titled)
                && let Some(parent_dir) = self.title_dir(path)
            {
                let child = self.open_child(dir, name, &st)?;
                self.enter(&child, depth + 1)?;
                return self.visit_extras(&child, path, &parent_dir, kind, depth + 1);
            }
            if !own_folders && !shorts && skip_dir(name_str) {
                return Ok(());
            }
            let child = self.open_child(dir, name, &st)?;
            let season = matcher::is_season_folder(name_str, self.library_kind);
            let inherited = Inherited {
                show: if season {
                    below.show.clone()
                } else {
                    nfo::ShowNfo::Absent
                },
                outer: below.outer.clone(),
                outer_unreadable: below.outer_unreadable,
                shorts,
                titled: false,
            };
            self.visit(&child, path, depth + 1, &inherited)?;
        } else if st.kind == fs_safe::EntryKind::File {
            let rev = st.revision();
            let ext = suffix(path);
            if subtitle_format(&ext) {
                if (1..=fs_safe::MAX_SIDECAR).contains(&rev.size_bytes) {
                    siblings.sidecars.push((path.to_path_buf(), rev, ext));
                }
            } else if ext == "nfo" {
                if let Some(found) = self.read_nfo_cached(&pin, path, rev)? {
                    if name_str.eq_ignore_ascii_case("movie.nfo") && found.valid_for_movie() {
                        match &mut siblings.movie_nfo {
                            None => siblings.movie_nfo = Some(Some(found.clone())),
                            Some(Some(existing)) if *existing == found => {}
                            Some(slot) => *slot = None,
                        }
                    }
                    let raw_stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default();
                    let stem_key = fs_safe::stem_match_key(raw_stem, self.case_sensitive);
                    match siblings.stem_nfos.get_mut(&stem_key) {
                        None => {
                            siblings.stem_nfos.insert(stem_key, Some(found));
                        }
                        Some(Some(existing)) if *existing == found => {}
                        Some(slot) => *slot = None,
                    }
                }
            } else if video_format(&ext)
                && if self.library_kind == LocalLibraryKind::Videos {
                    rev.size_bytes >= fs_safe::MIN_VIDEO
                } else {
                    !ignored_video(path, rev)
                }
            {
                self.video_entries = true;
                siblings.video_candidates += 1;
                if let Some(video) = self.probe_video(&pin, path, rev)? {
                    siblings.videos.push(video);
                }
            }
        }
        Ok(())
    }

    fn probe_video(
        &mut self,
        pin: &File,
        path: &Path,
        rev: FileRevision,
    ) -> io::Result<Option<Seen>> {
        let known = fs_safe::db_rel_path(path)
            .and_then(|rel| {
                let previous = self.history.previous;
                previous.get(&(self.library_id.to_owned(), rel))
            })
            // The probe reads video bytes only. The inventory fingerprint also
            // includes effective NFO metadata, which is known after the walk.
            .filter(|f| !self.remounted && f.revision == rev)
            .map(|f| (f.head_hash.clone(), f.os_hash.clone()));
        self.probe_file(pin, path, rev, known)
    }

    /// `known` has the head and movie hash of this very revision.
    fn probe_file(
        &mut self,
        pin: &File,
        path: &Path,
        rev: FileRevision,
        known: Option<(Option<String>, Option<String>)>,
    ) -> io::Result<Option<Seen>> {
        let Some(rel) = fs_safe::db_rel_path(path) else {
            return Ok(None);
        };
        let (head_hash, os_hash, report) = if let Some((head_hash, os_hash)) = known {
            (head_hash, os_hash, None)
        } else {
            if !self.remounted && self.fast.rejected.get(path) == Some(&rev) {
                self.scanned.rejected.insert(path.to_path_buf(), rev);
                return Ok(None);
            }
            (self.history.wait_for_idle)()?;
            let file = fs_safe::read_regular(pin)?;
            let hashed = &self.history.hashed;
            let result = probe::index(
                rev.size_bytes as u64,
                |head| {
                    hashed.contains(&(rev.size_bytes, Some(head)))
                        || hashed.contains(&(rev.size_bytes, None))
                },
                |at, len| {
                    (self.history.wait_for_idle)()?;
                    probe::read_at(&file, at, len)
                },
            );
            fadvise::drop_scanned(&file, rev);
            let result = result?;
            if fs_safe::stat(&file)?.revision() != rev {
                return Err(io::Error::other("file changed during library scan"));
            }
            let Some((head_hash, report)) = result else {
                self.scanned.rejected.insert(path.to_path_buf(), rev);
                return Ok(None);
            };
            (Some(head_hash), report.os_file_hash.clone(), Some(report))
        };
        Ok(Some(Seen {
            path: rel,
            revision: rev,
            head_hash,
            os_hash,
            report,
            sidecars: Vec::new(),
            nfo: nfo::FileNfoCandidates::default(),
            art: Sidecars::default(),
            folder_art: Sidecars::default(),
            unreliable: false,
        }))
    }

    fn skip(&mut self, path: &Path, error: &io::Error) {
        tracing::warn!(library = %self.library_id, path = %path.display(), %error, "skipping local scan entry");
        self.incomplete.insert(path.to_path_buf());
    }
}

// What decides which title a file is: its revision, the provider IDs its `.nfo`
// gives, and the rating. Keep the original fingerprint for videos without
// effective NFO tags. Persist inputs separately from the resolved IDs, which may
// include aliases, title matches or a manual override. Removal survives a cold
// scanner cache. Display metadata, episode placement and artwork are compared on
// their own: a new poster must never send a matched file back to TMDb.
fn inventory_fingerprint(
    revision: FileRevision,
    ids: Option<&nfo::Nfo>,
    certification: Option<&str>,
) -> i64 {
    use sha2::{Digest, Sha256};

    let mut digest = Sha256::new();
    digest.update(b"velvet local probe v1");
    for field in [
        revision.dev,
        revision.ino,
        revision.size_bytes,
        revision.mtime_ns,
    ] {
        digest.update(field.to_le_bytes());
    }
    if let Some(ids) = ids {
        digest.update(b"nfo");
        digest.update(ids.tmdb.unwrap_or_default().to_le_bytes());
        digest.update(ids.imdb.as_deref().unwrap_or_default().as_bytes());
        if let Some(tvdb) = ids.tvdb {
            digest.update(b"tvdb");
            digest.update(tvdb.to_le_bytes());
        }
    }
    if let Some(cert) = certification {
        digest.update(b"cert");
        digest.update(cert.as_bytes());
    }
    i64::from_le_bytes(digest.finalize()[..8].try_into().expect("sha256 prefix"))
}

fn same_units(a: &[LocalUnit], b: &[LocalUnit]) -> bool {
    a.len() == b.len() && a.iter().all(|unit| b.contains(unit))
}

fn same_coordinates(a: &[LocalUnit], b: &[LocalUnit]) -> bool {
    let at = |unit: &LocalUnit| (unit.season, unit.episode);
    a.len() == b.len()
        && a.iter()
            .all(|unit| b.iter().any(|other| at(unit) == at(other)))
}

struct RootStamp {
    identity: (i64, i64),
    sentinel: Option<String>,
    stable_inodes: bool,
}

struct RootScan {
    library: LocalLibrary,
    remounted: bool,
    stable_inodes: bool,
    issue: Option<RootIssue>,
    seen: Vec<Seen>,
    extras: Vec<SeenExtra>,
    incomplete: HashSet<PathBuf>,
    unreadable_shows: HashSet<String>,
    cache: LibraryCache,
}

pub(crate) fn classify_root_error(cfg: &LocalLibraryConfig, error: &io::Error) -> RootIssue {
    #[cfg(unix)]
    let permission_denied = {
        let raw = error.raw_os_error();
        raw == Some(libc::EPERM)
            || raw == Some(libc::EACCES)
            || error.kind() == ErrorKind::PermissionDenied
    };
    #[cfg(not(unix))]
    let permission_denied = error.kind() == ErrorKind::PermissionDenied;
    if permission_denied {
        #[cfg(target_os = "macos")]
        let hint = Some(
            "Grant velvet-brain access in System Settings → Privacy & Security → Files & Folders (or Full Disk Access for external drives), then restart the service."
                .into(),
        );
        #[cfg(not(target_os = "macos"))]
        let hint = Some("Check directory permissions for the user running velvet-brain.".into());
        return RootIssue {
            code: "permission_denied".into(),
            message: format!("cannot access {}: {error}", cfg.path.display()),
            hint,
        };
    }
    if error.kind() == ErrorKind::NotFound {
        if let Some(alt) = fs_safe::detect_numbered_remount(&cfg.path) {
            return RootIssue {
                code: "mount_conflict".into(),
                message: format!(
                    "expected volume at {}, but macOS mounted a numbered volume at {}",
                    cfg.path.display(),
                    alt.display()
                ),
                hint: Some(format!(
                    "Eject the drive, remove the stale empty directory at {}, and reconnect the drive.",
                    cfg.path.display()
                )),
            };
        }
        return RootIssue {
            code: "not_found".into(),
            message: format!("{}: {error}", cfg.path.display()),
            hint: cfg.removable.then(|| {
                "Connect and mount the external volume, then trigger a library rescan.".into()
            }),
        };
    }
    let msg = error.to_string();
    let code = if msg.contains("sentinel") {
        "sentinel_mismatch"
    } else {
        "offline"
    };
    RootIssue {
        code: code.into(),
        message: msg,
        hint: None,
    }
}

fn inspect_root(
    cfg: &LocalLibraryConfig,
    library: &LocalLibrary,
    walk: &mut Walk<'_>,
    roots: &HashSet<(i64, i64)>,
    populated: bool,
) -> io::Result<RootStamp> {
    let saved_marker = library
        .sentinel_stamp
        .as_deref()
        .filter(|saved| saved.rsplit_once(':').map(|(name, _)| name) == cfg.sentinel.as_deref());
    let (root, marker) = fs_safe::open_root(cfg, library.root, saved_marker)?;
    let stamp = fs_safe::stat(&root)?.identity();
    if roots.contains(&stamp) {
        return Err(io::Error::other("duplicate local library root inode"));
    }
    walk.remounted = library.root.is_some_and(|old| old != stamp);
    walk.case_sensitive = fs_safe::is_case_sensitive(&root);
    walk.network_fs = fs_safe::is_network_fs(&root);
    let stable_inodes = fs_safe::stable_inodes(&root);
    let empty_to_content = saved_marker.is_some_and(|s| s.ends_with(':'))
        && marker.as_deref().is_some_and(|m| !m.ends_with(':'))
        && library.root.is_none_or(|old| old == stamp);
    if saved_marker.is_some() && marker.as_deref() != saved_marker && !empty_to_content {
        return Err(io::Error::other("library sentinel changed"));
    }
    walk.cache_directories = !walk.network_fs && fs_safe::dir_cache_reliable(&root);

    walk.visit(&root, Path::new(""), 0, &Inherited::default())?;
    if !walk.video_entries && walk.incomplete.is_empty() && (populated || cfg.removable) {
        return Err(io::Error::new(
            ErrorKind::NotFound,
            "library mount is empty",
        ));
    }
    if populated && library.root.is_some_and(|old| old != stamp) {
        // An empty or as-yet-unrecorded marker only establishes presence.
        // Confirm continuity by media at its known path in that case.
        let marker_verified = saved_marker.is_some_and(|saved| !saved.ends_with(':'));
        let known_file = (cfg.sentinel.is_some() || !cfg.removable)
            && walk.seen.iter().any(|seen| {
                walk.history
                    .previous
                    .get(&(cfg.id.clone(), seen.path.clone()))
                    .is_some_and(|old| same_hash(old, seen))
            });
        if !marker_verified && !known_file {
            return Err(io::Error::other(
                "could not verify remounted library identity",
            ));
        }
    }
    fs_safe::verify_root(cfg, stamp, marker.as_deref())?;
    Ok(RootStamp {
        identity: stamp,
        sentinel: marker,
        stable_inodes,
    })
}

fn scan_root(
    cfg: &LocalLibraryConfig,
    history: &ScanHistory<'_>,
    saved: Option<&LocalLibrary>,
    fast: LibraryCache,
    roots: &HashSet<(i64, i64)>,
    populated: bool,
) -> io::Result<RootScan> {
    let started = Instant::now();
    let root_path = cfg.path.to_str().expect("validated root").to_owned();
    let saved = saved.filter(|l| Path::new(&l.root_path) == cfg.path);
    let mut library = LocalLibrary {
        library_id: cfg.id.clone(),
        kind: cfg.kind.as_str().into(),
        status: "disabled".into(),
        root: saved.and_then(|l| l.root),
        sentinel_stamp: saved.and_then(|l| l.sentinel_stamp.clone()),
        root_path,
        last_scan_at: saved.and_then(|l| l.last_scan_at.clone()),
        scan_ms: saved.and_then(|l| l.scan_ms),
    };
    let mut walk = Walk {
        library_id: &cfg.id,
        library_kind: cfg.kind,
        history,
        remounted: false,
        fast,
        scanned: LibraryCache::default(),
        cache_directories: true,
        directories: HashSet::new(),
        incomplete: HashSet::new(),
        case_sensitive: true,
        network_fs: false,
        video_entries: false,
        seen: Vec::new(),
        extras: Vec::new(),
        unreadable_shows: HashSet::new(),
    };
    let known_images = walk.fast.images.len();
    let mut remounted = false;
    let mut stable_inodes = true;
    let mut issue = None;
    if cfg.enabled {
        match inspect_root(cfg, &library, &mut walk, roots, populated) {
            Ok(stamp) => {
                remounted = library.root.is_some_and(|old| old != stamp.identity);
                stable_inodes = stamp.stable_inodes;
                library.root = Some(stamp.identity);
                library.sentinel_stamp = stamp.sentinel;
                library.status = "online".into();
                library.last_scan_at = Some(chrono::Utc::now().to_rfc3339());
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => return Err(error),
            Err(error) => {
                library.status = "offline".into();
                issue = Some(classify_root_error(cfg, &error));
                walk.seen.clear();
                walk.extras.clear();
                walk.scanned = LibraryCache::with_images(std::mem::take(&mut walk.fast.images));
                tracing::warn!(library = %cfg.id, %error, "local library scan could not be verified");
            }
        }
        library.scan_ms = i64::try_from(started.elapsed().as_millis()).ok();
    }
    // A revalidation pass can reuse hashes that have not yet been saved.
    walk.scanned.images_changed |=
        walk.fast.images_changed || walk.scanned.images.len() != known_images;
    Ok(RootScan {
        library,
        remounted,
        stable_inodes,
        issue,
        seen: walk.seen,
        extras: walk.extras,
        incomplete: walk.incomplete,
        unreadable_shows: walk.unreadable_shows,
        cache: walk.scanned,
    })
}

/// A prepared scoped scan ready to be committed atomically once the caller
/// verifies the library snapshot generation has not changed under `publish_gate`.
#[derive(Default)]
pub struct PreparedScopedScan {
    pub libraries: Vec<LocalLibrary>,
    pub updates: Vec<LocalFileUpdate>,
    pub missing: Vec<String>,
    /// Rows whose identity was decided before a movie hash was available.
    pub head_matches: HashSet<String>,
    pub scanned_caches: ScanCache,
    pub updated_issues: HashMap<String, Option<RootIssue>>,
    pub statuses: HashMap<String, String>,
    pub availability_changed: bool,
    pub changes: InventoryChanges,
    pub shows: LocalShowChanges,
    pub extras: LocalExtraChanges,
    /// Every artwork file the scan refers to.
    pub(crate) art: Vec<ArtRoot>,
}

fn scan_cancelled() -> io::Error {
    io::Error::new(ErrorKind::Interrupted, "library scan cancelled")
}

/// Walk, probe, and verify the selected libraries without mutating Turso yet.
/// `selected_caches` only needs entries for the libraries being scanned; any
/// unselected library's cache stays untouched in the caller.
pub async fn prepare_scoped_scan(
    state: &BrainState,
    configs: Vec<LocalLibraryConfig>,
    target_ids: Option<HashSet<String>>,
    selected_caches: ScanCache,
    force: bool,
    captured_gen: u64,
    pause_budget: &mut Duration,
) -> Result<PreparedScopedScan> {
    let invalidated = state.local.scan_invalidated.subscribe();
    if state.local_generation() != captured_gen {
        return Err(scan_cancelled().into());
    }
    let db = &state.db;
    let selected_configs: Vec<LocalLibraryConfig> = match &target_ids {
        Some(targets) => configs
            .iter()
            .filter(|cfg| targets.contains(&cfg.id))
            .cloned()
            .collect(),
        None => configs.clone(),
    };
    if selected_configs.is_empty() {
        return Ok(PreparedScopedScan::default());
    }
    let selected_set: HashSet<String> = selected_configs.iter().map(|c| c.id.clone()).collect();
    let (inventory, old_sidecars) = db
        .local_scan_inventory(target_ids.as_ref().map(|_| &selected_set))
        .await?;
    let previous: HashMap<_, _> = inventory
        .into_iter()
        .map(|f| ((f.library_id.clone(), f.rel_path.clone()), f))
        .collect();
    let previous_extras: HashMap<_, _> = db
        .local_extra_inventory(target_ids.as_ref().map(|_| &selected_set))
        .await?
        .into_iter()
        .map(|e| ((e.library_id.clone(), e.rel_path.clone()), e))
        .collect();
    let unitless_matches = db.local_unitless_episode_matches().await?;
    let described = db.local_described_files().await?;
    let stored_shows = db.local_shows().await?;
    // The title of a file below one may have come from its `tvshow.nfo`.
    let show_dirs: HashSet<(String, String)> = stored_shows
        .iter()
        .map(|s| (s.library_id.clone(), s.rel_dir.clone()))
        .collect();
    let in_stored_show = |library_id: &str, rel_path: &str| {
        !show_dirs.is_empty()
            && Path::new(rel_path).ancestors().skip(1).any(|dir| {
                let dir = dir.to_str().filter(|dir| !dir.is_empty()).unwrap_or(".");
                show_dirs.contains(&(library_id.to_owned(), dir.to_owned()))
            })
    };
    let art_keys = state.local_art_keys().await?;
    let saved: HashMap<_, _> = db
        .local_libraries()
        .await?
        .into_iter()
        .map(|l| (l.library_id.clone(), l))
        .collect();
    // Seed duplicate-root detection with already-online roots of unscanned libraries.
    let seeded_roots: HashSet<(i64, i64)> = if target_ids.is_some() {
        configs
            .iter()
            .filter(|cfg| cfg.enabled && !selected_set.contains(&cfg.id))
            .filter_map(|cfg| {
                saved
                    .get(&cfg.id)
                    .filter(|l| l.status == "online" && Path::new(&l.root_path) == cfg.path)
                    .and_then(|l| l.root)
            })
            .collect()
    } else {
        HashSet::new()
    };
    #[cfg(test)]
    let paused = state.local.scan_paused.clone();
    let relays = state.watch.relays.clone();
    let shutdown = state.watch.shutdown_rx();
    // Dropping a spawn_blocking handle doesn't stop the walk. Wake a paused
    // worker on cancellation, shutdown or a superseding library edit.
    let (cancel, _running) = tokio::sync::watch::channel(());
    let remaining = std::cell::Cell::new(*pause_budget);
    let (scans, previous, previous_extras, saved, left) = tokio::task::spawn_blocking(move || {
        let check_cancelled = || {
            if cancel.is_closed() || invalidated.has_changed().unwrap_or(true) || *shutdown.borrow()
            {
                return Err(scan_cancelled());
            }
            Ok(())
        };
        let wait_for_idle = || {
            check_cancelled()?;
            if relays.is_closed() || remaining.get().is_zero() {
                return Ok(());
            }
            #[cfg(test)]
            paused.notify_one();
            let mut changed = invalidated.clone();
            let mut stopping = shutdown.clone();
            let started = Instant::now();
            tokio::runtime::Handle::current().block_on(async {
                tokio::select! {
                    _ = cancel.closed() => {},
                    _ = changed.changed() => {},
                    _ = stopping.wait_for(|stop| *stop) => {},
                    _ = relays.closed() => {},
                    _ = tokio::time::sleep(remaining.get()) => {},
                }
            });
            remaining.set(remaining.get().saturating_sub(started.elapsed()));
            check_cancelled()
        };
        let history = ScanHistory {
            previous: &previous,
            extras: &previous_extras,
            hashed: previous
                .values()
                .filter(|f| f.os_hash.is_some())
                .map(|f| (f.revision.size_bytes, f.head_hash.as_deref()))
                .collect(),
            check_cancelled: &check_cancelled,
            wait_for_idle: &wait_for_idle,
        };
        let mut selected_caches = selected_caches;
        let mut roots = seeded_roots;
        let populated: HashSet<_> = previous.values().map(|f| f.library_id.as_str()).collect();
        let scans: Vec<_> = selected_configs
            .into_iter()
            .map(|cfg| {
                check_cancelled()?;
                let mut fast = selected_caches.remove(&cfg.id).unwrap_or_default();
                if force {
                    fast.directories.clear();
                    fast.nfos.clear();
                }
                let root = scan_root(
                    &cfg,
                    &history,
                    saved.get(&cfg.id),
                    fast,
                    &roots,
                    populated.contains(cfg.id.as_str()),
                )?;
                if root.library.status == "online"
                    && let Some(stamp) = root.library.root
                {
                    roots.insert(stamp);
                }
                Ok((cfg, root))
            })
            .collect::<io::Result<_>>()?;
        check_cancelled()?;
        Ok::<_, io::Error>((scans, previous, previous_extras, saved, remaining.get()))
    })
    .await??;
    *pause_budget = left;

    anyhow::ensure!(
        !*state.watch.shutdown_rx().borrow(),
        "library scan cancelled at shutdown"
    );
    let online: HashMap<_, _> = scans
        .iter()
        .filter(|(_, s)| s.library.status == "online")
        .map(|(cfg, scan)| (cfg.id.as_str(), scan))
        .collect();
    let present: HashMap<_, _> = scans
        .iter()
        .flat_map(|(cfg, s)| s.seen.iter().map(|f| ((cfg.id.clone(), f.path.clone()), f)))
        .collect();
    let identity = |r: FileRevision| (r.dev, r.ino);
    let keeps_path = |old: &LocalFile, seen: &Seen| {
        let scan = online[old.library_id.as_str()];
        if scan.remounted {
            return same_hash(old, seen);
        }
        identity(old.revision) == identity(seen.revision)
            && (scan.stable_inodes || same_hash(old, seen))
    };
    let checked_path = |library_id: &str, rel_path: &str| {
        online.get(library_id).is_some_and(|scan| {
            !Path::new(rel_path)
                .ancestors()
                .any(|path| scan.incomplete.contains(path))
        })
    };
    let checked = |file: &LocalFile| checked_path(&file.library_id, &file.rel_path);
    let mut new_inodes = HashMap::new();
    let mut new_hashes = HashMap::new();
    for (path, seen) in &present {
        if previous.get(path).is_some_and(|old| keeps_path(old, seen)) {
            continue;
        }
        *new_inodes.entry(identity(seen.revision)).or_insert(0usize) += 1;
        for hash in seen.hashes() {
            *new_hashes
                .entry((hash, seen.revision.size_bytes))
                .or_insert(0usize) += 1;
        }
    }
    let mut inodes: HashMap<_, Vec<_>> = HashMap::new();
    let mut hashes: HashMap<_, Vec<_>> = HashMap::new();
    for (path, f) in &previous {
        // A still-present copy or an offline volume's inventory cannot be
        // consumed as a move. A missing row remains eligible when its root
        // has been verified again.
        if !checked(f) || present.get(path).is_some_and(|seen| keeps_path(f, seen)) {
            continue;
        }
        inodes
            .entry((f.revision.dev, f.revision.ino))
            .or_default()
            .push(f);
        if let Some(hash) = f.os_hash.as_deref().or(f.head_hash.as_deref()) {
            hashes
                .entry((hash, f.revision.size_bytes))
                .or_default()
                .push(f);
        }
    }
    let mut claimed = HashSet::new();
    let mut head_matches = HashSet::new();
    // Pair every file with its earlier row first: a show folder keeps its id
    // through a rename because its files bring it along.
    let mut found_files = Vec::new();
    for (cfg, scan) in &scans {
        for seen in &scan.seen {
            let path = (cfg.id.clone(), seen.path.clone());
            let current = previous.get(&path);
            let inode = identity(seen.revision);
            let exact = current.filter(|f| keeps_path(f, seen));
            let renamed = (new_inodes.get(&inode) == Some(&1))
                .then(|| unique(&inodes, inode))
                .flatten()
                .filter(|f| (!scan.remounted && scan.stable_inodes) || same_hash(f, seen));
            let copied = seen
                .hashes()
                .find_map(|h| {
                    let key = (h, seen.revision.size_bytes);
                    (new_hashes.get(&key) == Some(&1))
                        .then(|| unique(&hashes, key))
                        .flatten()
                })
                .filter(|f| same_hash(f, seen) && !new_inodes.contains_key(&identity(f.revision)));
            let same_path_copy = current
                .filter(|f| same_hash(f, seen) && !new_inodes.contains_key(&identity(f.revision)));
            let old = exact
                .or(renamed)
                .or(same_path_copy)
                .or(copied)
                .filter(|f| claimed.insert(f.file_id.clone()));
            // Include remount evidence even when an unreadable NFO later
            // causes us to keep the existing row without writing an update.
            if seen.report.is_some()
                && let Some(f) = old.filter(|f| f.os_hash.is_none() && same_hash(f, seen))
            {
                head_matches.insert(f.file_id.clone());
            }
            // The common case on a warm scan: nothing describes the file but its
            // name, and nothing about it changed. Don't even parse that.
            let undescribed = seen.nfo == nfo::FileNfoCandidates::default()
                && seen.art == Sidecars::default()
                && seen.folder_art == Sidecars::default();
            let settled = undescribed
                && !seen.unreliable
                && !force
                && old.is_some_and(|f| {
                    f.library_id == cfg.id
                        && f.rel_path == seen.path
                        && f.revision == seen.revision
                        && f.missing_since.is_none()
                        && seen.report.is_none()
                        && old_sidecars.get(&f.file_id).map_or(&[][..], Vec::as_slice)
                            == seen.sidecars
                        && (cfg.kind == super::LocalLibraryKind::Mixed
                            || cfg.kind.media_kind() == f.media_kind)
                        && f.match_state != 0
                        && f.local_show_id.is_none()
                        && f.certification.is_none()
                        && f.nfo == Default::default()
                        && f.art == Default::default()
                        && !unitless_matches.contains(&f.file_id)
                        && !described.contains(&f.file_id)
                        && !in_stored_show(&f.library_id, &f.rel_path)
                        && f.probed_fp == inventory_fingerprint(f.revision, None, None)
                });
            if !settled {
                found_files.push(FoundFile::new(cfg, scan, seen, exact, old));
            }
        }
    }
    let shows = ShowFolders::assign(&found_files, &stored_shows);
    let mut show_matches: HashMap<&str, ShowMatch> = HashMap::new();
    let mut updates = Vec::new();
    let mut to_match = Vec::new();
    // Files that keep their title but now hold another episode of it.
    let mut renumbered = Vec::new();
    let mut keep_unresolved: HashMap<usize, &LocalFile> = HashMap::new();
    let mut rematch_old: HashMap<usize, &LocalFile> = HashMap::new();
    let earlier_ids: Vec<&str> = found_files
        .iter()
        .filter_map(|found| Some(found.old?.file_id.as_str()))
        .collect();
    let persisted_units = db.local_units_for_files(&earlier_ids).await?;
    let units_of = |file: &LocalFile| {
        persisted_units
            .get(&file.file_id)
            .map_or(&[][..], Vec::as_slice)
    };
    for found in found_files {
        let FoundFile {
            cfg,
            scan,
            seen,
            exact,
            old,
            mut parsed,
            folder,
            ..
        } = found;
        {
            let show_id = folder
                .as_ref()
                .and_then(|folder| shows.id(&cfg.id, &folder.rel_dir));
            let standing = shows.standing(&cfg.id, folder.as_deref(), &parsed, old, &seen.path);
            // What describes this file could not be read. Keep its row as it was
            // rather than moving it out of its show for one scan.
            if seen.unreliable
                && let Some(f) = old
                && f.library_id == cfg.id
                && f.rel_path == seen.path
                && f.revision == seen.revision
                && f.missing_since.is_none()
            {
                continue;
            }
            let applied = matcher::apply_nfo(Path::new(&seen.path), &mut parsed, &seen.nfo);
            matcher::apply_metadata(
                Path::new(&seen.path),
                &mut parsed,
                &seen.nfo,
                standing == Standing::Local || cfg.nfo_precedence == NfoPrecedence::PreferNfo,
            );
            // An episode only the `.nfo` numbers still belongs to the show.
            let standing = if standing == Standing::Matched {
                Standing::Matched
            } else {
                shows.standing(&cfg.id, folder.as_deref(), &parsed, old, &seen.path)
            };
            let local_show = (standing == Standing::Local)
                .then(|| folder.as_deref().zip(show_id))
                .flatten();
            // One show, one title, however its files are called. Until a provider
            // describes the show, its folder knows better than a filename. Matching
            // still goes by the name (`parsed.title`).
            let named = folder
                .as_deref()
                .filter(|_| !parsed.units.is_empty())
                .and_then(|folder| Some((folder.nfo.title.clone()?, folder.nfo.year)));
            let (title, year) = match named {
                Some((title, year)) if local_show.is_some() => (title, year),
                Some((title, year)) => (title, year.or(parsed.year)),
                None => (parsed.title.clone(), parsed.year),
            };
            let film = parsed.kind == velvet_proto::MediaKind::Movie;
            let earlier_art = old.map(|f| f.art.clone()).unwrap_or_default();
            let art = if parsed.video || (!film && parsed.units.is_empty()) {
                seen.art.in_folder(&seen.folder_art)
            } else {
                seen.art.of_file(film)
            };
            let art_paths = art_keys.paths(&art, &earlier_art);
            let fingerprint =
                inventory_fingerprint(seen.revision, applied.ids, applied.certification);
            let same_video = old.filter(|f| {
                f.library_id == cfg.id
                    && f.rel_path == seen.path
                    && f.revision == seen.revision
                    && f.missing_since.is_none()
                    && seen.report.is_none()
                    && f.media_kind == parsed.stored_kind()
            });
            let same_file = same_video.filter(|f| {
                old_sidecars.get(&f.file_id).map_or(&[][..], Vec::as_slice) == seen.sidecars
            });
            let unchanged = same_file.is_some_and(|f| {
                f.probed_fp == fingerprint
                    && f.certification.as_deref() == applied.certification
                    && f.match_state != 0
                    && !unitless_matches.contains(&f.file_id)
                    && f.nfo == parsed.nfo
                    && f.art == art_paths
                    && same_units(units_of(f), &parsed.units)
                    && (f.match_state == MATCH_STATE_MANUAL
                        || f.local_show_id.as_deref() == local_show.map(|(_, id)| id))
                    && f.title == title
                    && f.year == year
            });
            if unchanged && !force {
                if let Some(id) = show_id
                    && let Some(f) = same_file
                {
                    show_matches.entry(id).or_default().file(f);
                }
                continue;
            }
            let (file_id, uid) = match old {
                Some(f) => (f.file_id.clone(), f.uid.clone()),
                None => new_identity()?,
            };
            // A comparison tail is identity evidence only. Carry playback
            // facts across verified moves, never across an in-place edit
            // (metadata between the two hash windows may have changed).
            let verified = old.filter(|f| {
                let renamed = f.library_id != cfg.id || f.rel_path != seen.path;
                // Even a synthetic inode match can signal an edit. A false
                // positive only costs a fresh probe at playback.
                let edited = identity(f.revision) == identity(seen.revision)
                    && f.revision.mtime_ns != seen.revision.mtime_ns;
                !edited
                    && f.os_hash.is_some()
                    && same_hash(f, seen)
                    && (seen.report.is_none() || scan.remounted || renamed)
            });
            let mut file = LocalFile {
                certification: parsed.certification.clone(),
                file_id,
                uid,
                library_id: cfg.id.clone(),
                rel_path: seen.path.clone(),
                revision: seen.revision,
                head_hash: seen.head_hash.clone(),
                os_hash: verified.and_then(|f| f.os_hash.clone()),
                probed_fp: fingerprint,
                media_kind: parsed.stored_kind().into(),
                title,
                year,
                tmdb_id: None,
                imdb_id: None,
                work_id: None,
                match_state: 0,
                missing_since: None,
                local_show_id: None,
                nfo: parsed.nfo.clone(),
                art: art_paths,
                duration_secs: seen.duration_secs(),
            };
            let preserve_manual = old.is_some_and(|prev| {
                prev.match_state == MATCH_STATE_MANUAL && prev.media_kind == parsed.stored_kind()
            });
            // #142: a series/anime match is reachable only through its episode
            // units, so a file without one stays its own playable `local:` card.
            let unitless_episode =
                parsed.kind != velvet_proto::MediaKind::Movie && parsed.units.is_empty();
            // The same video with the same provider IDs is still the same title,
            // whatever else its `.nfo`, rating, artwork or subtitles say now. Only a
            // full rescan asks again.
            let preserved = same_video
                .filter(|_| !force)
                .or_else(|| exact.filter(|old| scan.remounted && same_hash(old, seen)))
                .filter(|old| {
                    !unitless_episode
                        && !unitless_matches.contains(&old.file_id)
                        && old.local_show_id.is_none()
                        && old.match_state != 0
                        && old.media_kind == parsed.stored_kind()
                        && old.probed_fp
                            == inventory_fingerprint(
                                old.revision,
                                applied.ids,
                                old.certification.as_deref(),
                            )
                });
            if parsed.video {
                // Never looked up, and never matched by an earlier kind either.
            } else if preserve_manual {
                // Leave match fields cleared in `LocalFileUpdate` and skip `to_match`:
                // `UPSERT_FILE` atomically preserves the live DB manual match (`match_state=2`)
                // if still set (including a mid-scan re-match) and will never resurrect a
                // manual match that was cleared mid-scan.
            } else if let Some((_, id)) = local_show {
                file.local_show_id = Some(id.to_owned());
                file.match_state = 1;
            } else if standing == Standing::Matched
                && !unitless_episode
                && let Some(kept) = old
            {
                file.tmdb_id = kept.tmdb_id;
                file.imdb_id.clone_from(&kept.imdb_id);
                file.work_id = kept.work_id;
                file.match_state = 1;
            } else if seen.unreliable
                && old.is_none()
                && parsed.tmdb.is_none()
                && parsed.imdb.is_none()
            {
                // New next to an unreadable `.nfo`: leave it for the next scan
                // instead of guessing a title that the file may contradict.
            } else if let Some(preserved) = preserved {
                file.tmdb_id = preserved.tmdb_id;
                file.imdb_id.clone_from(&preserved.imdb_id);
                file.work_id = preserved.work_id;
                file.match_state = preserved.match_state;
            } else if !unitless_episode {
                let mut query = matcher::identity_query(&parsed);
                if let Standing::Follows(tmdb) = standing {
                    query.tmdb = query.tmdb.or(Some(tmdb));
                }
                if let Some(kept) = same_video.filter(|f| {
                    let without_tvdb = applied
                        .ids
                        .map(|ids| nfo::Nfo {
                            tvdb: None,
                            ..ids.clone()
                        })
                        .filter(nfo::Nfo::has_ids);
                    f.match_state == 1
                        && f.local_show_id.is_none()
                        && !unitless_matches.contains(&f.file_id)
                        // Older versions didn't read TVDb ids.
                        && [applied.ids, without_tvdb.as_ref()].into_iter().any(|ids| {
                            f.probed_fp
                                == inventory_fingerprint(
                                    f.revision,
                                    ids,
                                    f.certification.as_deref(),
                                )
                        })
                }) {
                    keep_unresolved.insert(updates.len(), kept);
                }
                to_match.push((updates.len(), query));
            }
            if file.match_state == 1
                && (file.tmdb_id.is_some() || file.imdb_id.is_some())
                && let Some(old) = old
                && !same_coordinates(units_of(old), &parsed.units)
            {
                renumbered.push((
                    updates.len(),
                    velvet_db::IdentityQuery {
                        tmdb: file.tmdb_id,
                        imdb: file.imdb_id.clone(),
                        ..matcher::identity_query(&parsed)
                    },
                ));
            }
            if let Some(id) = show_id {
                show_matches
                    .entry(id)
                    .or_default()
                    .updates
                    .push(updates.len());
            }
            let facts = seen
                .report
                .as_ref()
                .filter(|_| verified.is_none())
                .map(|report| {
                    let mut row = facts_row(&file.uid, 0, report);
                    row.os_file_hash = None;
                    row
                });
            let mut sidecars = seen.sidecars.clone();
            if let Some(prev) = old
                && prev.library_id == cfg.id
                && prev.rel_path == seen.path
                && let Some(prev_sidecars) = old_sidecars.get(&prev.file_id)
            {
                let dir_failed = Path::new(&seen.path)
                    .parent()
                    .is_some_and(|dir| scan.incomplete.contains(dir));
                for prev_sub in prev_sidecars {
                    let sub_failed =
                        dir_failed || scan.incomplete.contains(Path::new(&prev_sub.rel_path));
                    if sub_failed && !sidecars.iter().any(|s| s.rel_path == prev_sub.rel_path) {
                        sidecars.push(prev_sub.clone());
                    }
                }
                sidecars.sort_unstable_by(|a, b| a.rel_path.cmp(&b.rel_path));
            }
            if let Some(old) = same_file {
                rematch_old.insert(updates.len(), old);
            }
            updates.push(LocalFileUpdate {
                file,
                units: parsed.units,
                sidecars,
                facts,
            });
        }
    }
    // Canonical identities for every new/changed/unmatched file in chunked,
    // deduplicated lookups (same rules as one-at-a-time matching).
    let queries: Vec<_> = to_match.iter().map(|(_, q)| q.clone()).collect();
    let found = db.resolve_identities(&queries).await?;
    for ((index, _), found) in to_match.iter().zip(&found) {
        matcher::apply_identity_fields(&mut updates[*index].file, found);
    }
    // For still-unmatched files with no explicit filename/NFO IDs, fall back to
    // bounded, cached TMDb title/year search when TMDb is configured.
    let mut tmdb_candidates: Vec<(usize, velvet_db::IdentityQuery, tmdb_lookup::TmdbLookupKey)> =
        Vec::new();
    for ((index, query), resolved) in to_match.iter().zip(&found) {
        if updates[*index].file.match_state != 0
            || resolved.conflict
            || query.tmdb.is_some()
            || query.imdb.is_some()
        {
            continue;
        }
        if let Some(key) = tmdb_lookup::TmdbLookupKey::new(query.entity, &query.title, query.year) {
            tmdb_candidates.push((*index, query.clone(), key));
        }
    }
    if !tmdb_candidates.is_empty() && state.has_secret("tmdb") {
        let lookup_reqs: Vec<_> = tmdb_candidates
            .iter()
            .map(|(_, q, key)| (key.clone(), q.title.clone()))
            .collect();
        let tmdb_hits = tmdb_lookup::resolve_unmatched(state, &lookup_reqs, force).await;
        if !tmdb_hits.is_empty() {
            let mut followup_indices = Vec::new();
            let mut followup_queries = Vec::new();
            for (index, mut query, key) in tmdb_candidates {
                if let Some(&tmdb_id) = tmdb_hits.get(&key) {
                    query.tmdb = Some(tmdb_id);
                    followup_indices.push(index);
                    followup_queries.push(query);
                }
            }
            if !followup_queries.is_empty() {
                let followup_found = db.resolve_identities(&followup_queries).await?;
                for (index, resolved) in followup_indices.into_iter().zip(&followup_found) {
                    matcher::apply_identity_fields(&mut updates[index].file, resolved);
                }
            }
        }
    }
    // TMDb may be out of reach, or past its budget for this scan. Finding nothing
    // then says nothing against the match an unchanged file already has.
    for ((index, query), resolved) in to_match.iter().zip(&found) {
        let file = &mut updates[*index].file;
        if file.match_state == 0
            && !resolved.conflict
            && query.tmdb.is_none()
            && query.imdb.is_none()
            && let Some(kept) = keep_unresolved.get(index)
        {
            file.tmdb_id = kept.tmdb_id;
            file.imdb_id.clone_from(&kept.imdb_id);
            file.work_id = kept.work_id;
            file.match_state = kept.match_state;
            let query = velvet_db::IdentityQuery {
                tmdb: kept.tmdb_id,
                imdb: kept.imdb_id.clone(),
                ..query.clone()
            };
            if (query.tmdb.is_some() || query.imdb.is_some())
                && !same_coordinates(units_of(kept), &updates[*index].units)
            {
                renumbered.push((*index, query));
            }
        }
    }
    // An anime show can be a work per cour, and the episode decides which.
    let queries: Vec<_> = renumbered.iter().map(|(_, q)| q.clone()).collect();
    for ((index, _), found) in renumbered
        .iter()
        .zip(db.resolve_identities(&queries).await?)
    {
        updates[*index].file.work_id = found.work_id;
    }
    // Drop re-matched rows whose stored identity and persisted units did not change.
    let unit_key = |u: &LocalUnit| (u.season, u.episode, u.abs_episode, u.from_nfo);
    let show_changes = shows.changes(&show_matches, &updates, &stored_shows, &art_keys, |show| {
        scans.iter().any(|(cfg, scan)| {
            cfg.id == show.library_id
                && scan.library.status == "online"
                && !scan.unreadable_shows.contains(&show.rel_dir)
                && !Path::new(&show.rel_dir)
                    .ancestors()
                    .any(|path| scan.incomplete.contains(path))
        })
    });
    let art: Vec<_> = scans
        .iter()
        .filter_map(|(cfg, scan)| {
            let mut files: Vec<_> = scan
                .seen
                .iter()
                .flat_map(|seen| {
                    let folder = seen.nfo.show.iter().chain(&seen.nfo.outer_show);
                    let own = seen.art.files().chain(seen.folder_art.files());
                    own.chain(folder.flat_map(|f| f.art.files()))
                })
                .chain(scan.extras.iter().flat_map(|extra| extra.seen.art.files()))
                .map(|(variant, file)| (variant, file.clone()))
                .collect();
            files.sort_unstable_by(|a, b| {
                (a.0.as_str(), &a.1.sha256).cmp(&(b.0.as_str(), &b.1.sha256))
            });
            files.dedup_by(|a, b| a.0 == b.0 && a.1.sha256 == b.1.sha256);
            Some(ArtRoot {
                cfg: cfg.clone(),
                root: scan
                    .library
                    .root
                    .filter(|_| scan.library.status == "online")?,
                sentinel: scan.library.sentinel_stamp.clone(),
                files,
            })
        })
        .collect();
    let extra_changes = extra_changes(&scans, &previous_extras, &art_keys, checked_path)?;
    let mut index = 0;
    let mut metadata_only = HashSet::new();
    updates.retain(|update| {
        let keep = match rematch_old.get(&index) {
            Some(old) => {
                let f = &update.file;
                let stored_units = units_of(old);
                let units_same = {
                    let mut incoming: Vec<_> = update.units.iter().map(unit_key).collect();
                    incoming.sort_unstable();
                    let mut existing: Vec<_> = stored_units.iter().map(unit_key).collect();
                    existing.sort_unstable();
                    incoming == existing
                };
                let same_evidence = f.media_kind == old.media_kind
                    && (old.match_state == MATCH_STATE_MANUAL || super::same_match(old, f))
                    && f.os_hash == old.os_hash
                    && units_same;
                // A new NFO fingerprint still needs to be persisted, even
                // when a manual match kept the same file on the same title.
                let rewrite = f.probed_fp != old.probed_fp
                    || f.title != old.title
                    || f.year != old.year
                    || f.certification != old.certification
                    || f.nfo != old.nfo
                    || f.art != old.art
                    || !same_units(stored_units, &update.units);
                if same_evidence && rewrite {
                    metadata_only.insert(f.file_id.clone());
                }
                !same_evidence || rewrite
            }
            _ => true,
        };
        index += 1;
        keep
    });
    let missing: Vec<_> = previous
        .values()
        .filter(|f| checked(f) && f.missing_since.is_none() && !claimed.contains(&f.file_id))
        .map(|f| f.file_id.clone())
        .collect();
    let checks: Vec<_> = scans
        .iter()
        .filter_map(|(cfg, scan)| {
            (scan.library.status == "online")
                .then_some(scan.library.root)
                .flatten()
                .map(|root| (cfg.clone(), root, scan.library.clone()))
        })
        .collect();
    let mut failed = tokio::task::spawn_blocking(move || {
        checks
            .into_iter()
            .filter_map(|(cfg, root, mut library)| {
                if fs_safe::verify_root(&cfg, root, library.sentinel_stamp.as_deref()).is_ok() {
                    return None;
                }
                library.status = "offline".into();
                Some(library)
            })
            .collect::<Vec<_>>()
    })
    .await?;
    let availability_changed = |lib: &LocalLibrary| {
        let was_online = saved
            .get(&lib.library_id)
            .is_some_and(|old| old.status == "online");
        was_online != (lib.status == "online")
    };
    // Reuse the scoped inventory already read for the walk. A removed
    // match (including the old side of an NFO edit) is gone after commit.
    let changes = |libraries: &[LocalLibrary], updates: &[LocalFileUpdate], missing: &[String]| {
        let roots: HashSet<_> = libraries
            .iter()
            .filter(|l| availability_changed(l))
            .map(|l| l.library_id.as_str())
            .collect();
        let mut changes = InventoryChanges::default();
        if roots.is_empty() && updates.is_empty() && missing.is_empty() {
            return changes;
        }
        let changed = || {
            updates
                .iter()
                .filter(|u| !metadata_only.contains(&u.file.file_id))
        };
        let files: HashSet<_> = missing
            .iter()
            .chain(changed().map(|u| &u.file.file_id))
            .collect();
        for file in previous.values() {
            if (file.missing_since.is_none() && roots.contains(file.library_id.as_str()))
                || (files.contains(&file.file_id)
                    && (file.missing_since.is_none() || file.match_state == MATCH_STATE_MANUAL))
            {
                changes.local(file);
            }
        }
        for update in changed() {
            changes.local(&update.file);
        }
        changes
    };
    if !failed.is_empty() {
        // A move can span two roots. Keep the whole scanned inventory snapshot intact
        // when any contributing root vanished before this scan could commit, while
        // preserving unscanned libraries' caches untouched.
        let mut updated_issues = HashMap::new();
        let mut statuses = HashMap::new();
        for lib in &mut failed {
            // The inventory still belongs to the last committed mount. A
            // failed check cannot authorize this mount on the next scan.
            let prior = saved
                .get(&lib.library_id)
                .filter(|old| old.root_path == lib.root_path);
            lib.root = prior.and_then(|old| old.root);
            lib.sentinel_stamp = prior.and_then(|old| old.sentinel_stamp.clone());
            updated_issues.insert(
                lib.library_id.clone(),
                Some(RootIssue {
                    code: "offline".into(),
                    message: "library root changed or vanished before scan could commit".into(),
                    hint: None,
                }),
            );
            statuses.insert(lib.library_id.clone(), "offline".into());
        }
        return Ok(PreparedScopedScan {
            availability_changed: failed.iter().any(availability_changed),
            changes: changes(&failed, &[], &[]),
            libraries: failed,
            updates: Vec::new(),
            missing: Vec::new(),
            head_matches: HashSet::new(),
            scanned_caches: ScanCache::new(),
            updated_issues,
            statuses,
            shows: LocalShowChanges::default(),
            extras: LocalExtraChanges::default(),
            art: Vec::new(),
        });
    }
    let mut libraries = Vec::new();
    let mut updated_issues = HashMap::new();
    let mut statuses = HashMap::new();
    let mut scanned_caches = ScanCache::new();
    for (cfg, scan) in scans {
        updated_issues.insert(cfg.id.clone(), scan.issue);
        statuses.insert(cfg.id.clone(), scan.library.status.clone());
        scanned_caches.insert(cfg.id, scan.cache);
        libraries.push(scan.library);
    }
    Ok(PreparedScopedScan {
        availability_changed: libraries.iter().any(availability_changed),
        changes: changes(&libraries, &updates, &missing),
        libraries,
        updates,
        missing,
        head_matches,
        scanned_caches,
        updated_issues,
        statuses,
        shows: show_changes,
        extras: extra_changes,
        art,
    })
}

/// Commit a prepared scan into Turso. Callers must hold `publish_gate` and
/// verify that the library snapshot generation did not change since preparation.
pub async fn commit_prepared_scan(db: &VelvetDb, prepared: &PreparedScopedScan) -> Result<()> {
    if prepared.libraries.is_empty()
        && prepared.updates.is_empty()
        && prepared.missing.is_empty()
        && prepared.shows.is_empty()
        && prepared.extras.is_empty()
    {
        return Ok(());
    }
    db.publish_local_scan(
        &prepared.libraries,
        &prepared.updates,
        &prepared.missing,
        &prepared.shows,
        &prepared.extras,
    )
    .await
}

/// A random file id and playback uid.
fn new_identity() -> Result<(String, String)> {
    let mut bytes = [0; 24];
    getrandom::fill(&mut bytes).map_err(|err| anyhow::anyhow!("local media identity: {err}"))?;
    Ok((
        hex::encode(&bytes[..16]),
        format!("loc:{}", hex::encode(&bytes[16..])),
    ))
}

/// Extras keep their id, and with it what was watched, at the same path and
/// through a rename. `checked` says whether the scan would have seen a path.
fn extra_changes(
    scans: &[(LocalLibraryConfig, RootScan)],
    previous: &HashMap<(String, String), LocalExtra>,
    art_keys: &ArtKeys,
    checked: impl Fn(&str, &str) -> bool,
) -> Result<LocalExtraChanges> {
    let found = || {
        scans.iter().flat_map(|(cfg, scan)| {
            scan.extras
                .iter()
                .map(move |extra| ((cfg.id.clone(), extra.seen.path.clone()), scan, extra))
        })
    };
    let present: HashSet<_> = found().map(|(place, ..)| place).collect();
    let mut renamed: HashMap<(&str, FileRevision), Vec<&LocalExtra>> = HashMap::new();
    for (place, extra) in previous {
        if !present.contains(place) && checked(&extra.library_id, &extra.rel_path) {
            renamed
                .entry((&extra.library_id, extra.revision))
                .or_default()
                .push(extra);
        }
    }
    let mut kept: HashSet<&str> = HashSet::new();
    let mut changes = LocalExtraChanges::default();
    for (
        place,
        scan,
        SeenExtra {
            seen,
            parent_dir,
            kind,
        },
    ) in found()
    {
        let moved = || {
            let same = renamed.get(&(place.0.as_str(), seen.revision))?;
            (scan.stable_inodes && !scan.remounted && same.len() == 1).then(|| same[0])
        };
        let old = previous
            .get(&place)
            .or_else(moved)
            .filter(|old| kept.insert(&old.file_id));
        let same_video = old.filter(|old| old.revision == seen.revision);
        let (file_id, uid) = match old {
            Some(old) => (old.file_id.clone(), old.uid.clone()),
            None => new_identity()?,
        };
        let earlier = LocalArt {
            still: old.and_then(|old| old.still_path.clone()),
            ..Default::default()
        };
        let extra = LocalExtra {
            file_id,
            uid,
            library_id: place.0,
            rel_path: place.1,
            revision: seen.revision,
            head_hash: seen.head_hash.clone(),
            os_hash: same_video.and_then(|old| old.os_hash.clone()),
            parent_dir: parent_dir.clone(),
            parent_file_id: old.and_then(|old| old.parent_file_id.clone()),
            kind: (*kind).to_owned(),
            title: matcher::video_title(Path::new(&seen.path)),
            duration_secs: seen
                .duration_secs()
                .or_else(|| same_video.and_then(|old| old.duration_secs)),
            still_path: art_keys.paths(&seen.art, &earlier).still,
            missing_since: None,
        };
        if old == Some(&extra) {
            continue;
        }
        let facts = seen.report.as_ref().map(|report| {
            let mut row = facts_row(&extra.uid, 0, report);
            row.os_file_hash = None;
            row
        });
        changes.updates.push(LocalExtraUpdate { extra, facts });
    }
    changes.missing = previous
        .values()
        .filter(|old| {
            old.missing_since.is_none()
                && !kept.contains(old.file_id.as_str())
                && checked(&old.library_id, &old.rel_path)
        })
        .map(|old| old.file_id.clone())
        .collect();
    Ok(changes)
}

/// One scanned file with its earlier row and what its name says.
struct FoundFile<'a> {
    cfg: &'a LocalLibraryConfig,
    scan: &'a RootScan,
    seen: &'a Seen,
    /// The earlier row, when nothing about its place changed.
    exact: Option<&'a LocalFile>,
    old: Option<&'a LocalFile>,
    parsed: matcher::Parsed,
    /// The show folder it belongs to, unless it is a film.
    folder: Option<Arc<nfo::ShowFolder>>,
}

impl<'a> FoundFile<'a> {
    fn new(
        cfg: &'a LocalLibraryConfig,
        scan: &'a RootScan,
        seen: &'a Seen,
        exact: Option<&'a LocalFile>,
        old: Option<&'a LocalFile>,
    ) -> Self {
        let path = Path::new(&seen.path);
        let parsed = matcher::parse_with_nfo(path, cfg.kind, &seen.nfo);
        let folder = (parsed.kind != velvet_proto::MediaKind::Movie)
            .then(|| matcher::show_for(path, &seen.nfo).cloned())
            .flatten();
        Self {
            cfg,
            scan,
            seen,
            exact,
            old,
            parsed,
            folder,
        }
    }

    /// The automatic TMDb match an earlier scan stored for this very path.
    fn earlier_match(&self) -> Option<i64> {
        automatic_match(self.old?, &self.cfg.id, &self.seen.path, &self.parsed)
    }
}

fn automatic_match(
    old: &LocalFile,
    library_id: &str,
    path: &str,
    parsed: &matcher::Parsed,
) -> Option<i64> {
    (old.match_state == 1
        && old.local_show_id.is_none()
        && old.library_id == library_id
        && old.rel_path == path
        && old.media_kind == parsed.stored_kind())
    .then_some(old.tmdb_id)
    .flatten()
}

/// How a file in a show folder gets its identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    /// From ids, titles and TMDb, as anywhere else.
    Provider,
    /// Its folder is a local-only show.
    Local,
    /// It keeps the TMDb match it had before its folder counted as local-only.
    Matched,
    /// The files next to it agree on this TMDb show.
    Follows(i64),
}

/// What the files of one show folder turned out to be.
#[derive(Default)]
struct ShowMatch {
    updates: Vec<usize>,
    /// A file that didn't change stays in the local-only show.
    local: bool,
    ids: Option<(Option<i64>, Option<String>)>,
}

impl ShowMatch {
    fn file(&mut self, file: &LocalFile) {
        self.local |= file.local_show_id.is_some();
        if file.local_show_id.is_none()
            && file.match_state != 0
            && (file.tmdb_id.is_some() || file.imdb_id.is_some())
            && self.ids.as_ref().is_none_or(|(tmdb, _)| tmdb.is_none())
        {
            self.ids = Some((file.tmdb_id, file.imdb_id.clone()));
        }
    }
}

struct ShowEntry {
    id: String,
    folder: Arc<nfo::ShowFolder>,
    media_kind: &'static str,
    /// `prefer_nfo` or `<lockdata>`: earlier TMDb matches give way.
    deliberate: bool,
    /// The one TMDb show the folder was matched to before.
    follows: Option<i64>,
}

/// Show folders of one scan by library and relative path.
struct ShowFolders(HashMap<(String, String), ShowEntry>);

impl ShowFolders {
    fn assign(files: &[FoundFile<'_>], stored: &[LocalShow]) -> Self {
        struct Tally<'a> {
            folder: &'a Arc<nfo::ShowFolder>,
            cfg: &'a LocalLibraryConfig,
            media_kind: &'static str,
            votes: HashMap<&'a str, usize>,
            earlier: usize,
            matched: usize,
            tmdb: HashSet<i64>,
        }
        let mut folders: std::collections::BTreeMap<(&str, &str), Tally<'_>> = Default::default();
        for file in files {
            let Some(folder) = &file.folder else {
                continue;
            };
            let tally = folders
                .entry((&file.cfg.id, &folder.rel_dir))
                .or_insert_with(|| Tally {
                    folder,
                    cfg: file.cfg,
                    media_kind: file.parsed.kind.as_str(),
                    votes: HashMap::new(),
                    earlier: 0,
                    matched: 0,
                    tmdb: HashSet::new(),
                });
            if let Some(old) = file.old {
                tally.earlier += 1;
                if let Some(id) = &old.local_show_id {
                    *tally.votes.entry(id).or_default() += 1;
                }
                if let Some(tmdb) = file.earlier_match() {
                    tally.matched += 1;
                    tally.tmdb.insert(tmdb);
                }
            }
        }
        let by_place: HashMap<(&str, &str), &LocalShow> = stored
            .iter()
            .map(|s| ((s.library_id.as_str(), s.rel_dir.as_str()), s))
            .collect();
        let place_of: HashMap<&str, (&str, &str)> = by_place
            .iter()
            .map(|(place, show)| (show.show_id.as_str(), *place))
            .collect();
        let mut ids: HashMap<(&str, &str), String> = HashMap::new();
        let mut used: HashSet<String> = HashSet::new();
        // A folder that stayed keeps its id, then moved ones bring theirs along.
        for (place, tally) in &folders {
            if let Some(show) = by_place.get(place)
                && tally.votes.contains_key(show.show_id.as_str())
                && used.insert(show.show_id.clone())
            {
                ids.insert(*place, show.show_id.clone());
            }
        }
        let mut votes: Vec<_> = folders
            .iter()
            .filter(|(place, _)| !ids.contains_key(*place))
            .flat_map(|(place, tally)| tally.votes.iter().map(move |(id, n)| (*n, *place, *id)))
            .collect();
        votes.sort_unstable_by(|a, b| b.0.cmp(&a.0).then((a.1, a.2).cmp(&(b.1, b.2))));
        for (_, place, id) in votes {
            if !ids.contains_key(&place) && used.insert(id.to_owned()) {
                ids.insert(place, id.to_owned());
            }
        }
        for place in folders.keys() {
            if ids.contains_key(place) {
                continue;
            }
            let kept = by_place
                .get(place)
                .map(|show| show.show_id.clone())
                .filter(|id| !used.contains(id));
            let id = kept.unwrap_or_else(|| {
                (0u32..)
                    .map(|n| show_id(place.0, place.1, n))
                    .find(|id| !used.contains(id) && !place_of.contains_key(id.as_str()))
                    .expect("unbounded show ids")
            });
            used.insert(id.clone());
            ids.insert(*place, id);
        }
        Self(
            folders
                .into_iter()
                .map(|(place, tally)| {
                    let follows = match tally.tmdb.iter().collect::<Vec<_>>()[..] {
                        [only] if tally.votes.is_empty() && tally.matched * 2 >= tally.earlier => {
                            Some(*only)
                        }
                        _ => None,
                    };
                    let entry = ShowEntry {
                        id: ids.remove(&place).expect("every folder got an id"),
                        folder: tally.folder.clone(),
                        media_kind: tally.media_kind,
                        deliberate: tally.folder.nfo.locked
                            || tally.cfg.nfo_precedence == NfoPrecedence::PreferNfo,
                        follows,
                    };
                    ((place.0.to_owned(), place.1.to_owned()), entry)
                })
                .collect(),
        )
    }

    fn get(&self, library_id: &str, rel_dir: &str) -> Option<&ShowEntry> {
        self.0.get(&(library_id.to_owned(), rel_dir.to_owned()))
    }

    fn id(&self, library_id: &str, rel_dir: &str) -> Option<&str> {
        self.get(library_id, rel_dir).map(|entry| entry.id.as_str())
    }

    fn standing(
        &self,
        library_id: &str,
        folder: Option<&nfo::ShowFolder>,
        parsed: &matcher::Parsed,
        old: Option<&LocalFile>,
        path: &str,
    ) -> Standing {
        let Some(entry) = folder
            .filter(|folder| folder.is_local_only())
            .and_then(|folder| self.get(library_id, &folder.rel_dir))
        else {
            return Standing::Provider;
        };
        // A provider tag on the file, or on a season folder, still counts, and
        // so does a match somebody chose.
        if parsed.tmdb.is_some()
            || parsed.imdb.is_some()
            || old.is_some_and(|old| {
                old.match_state == MATCH_STATE_MANUAL && old.media_kind == parsed.stored_kind()
            })
        {
            return Standing::Provider;
        }
        if !entry.deliberate {
            // Never take a match away that the viewer has been using.
            if old
                .and_then(|old| automatic_match(old, library_id, path, parsed))
                .is_some()
            {
                return Standing::Matched;
            }
            if let Some(tmdb) = entry.follows {
                return Standing::Follows(tmdb);
            }
        }
        if parsed.units.is_empty() {
            // Without an episode number a show card could not reach it (#142).
            return Standing::Provider;
        }
        Standing::Local
    }

    /// Rows to write or drop so the stored shows match this scan. `checked` says
    /// whether the scan saw the whole folder of a stored show.
    fn changes(
        &self,
        matches: &HashMap<&str, ShowMatch>,
        updates: &[LocalFileUpdate],
        stored: &[LocalShow],
        art_keys: &ArtKeys,
        checked: impl Fn(&LocalShow) -> bool,
    ) -> LocalShowChanges {
        let mut changes = LocalShowChanges::default();
        let mut live: HashSet<&str> = HashSet::new();
        for ((library_id, rel_dir), entry) in &self.0 {
            let old = stored.iter().find(|s| s.show_id == entry.id);
            let Some(found) = matches.get(entry.id.as_str()) else {
                // Its files were left as they were.
                live.insert(&entry.id);
                continue;
            };
            let (mut local, mut ids) = (found.local, found.ids.clone());
            for index in &found.updates {
                let mut one = ShowMatch::default();
                one.file(&updates[*index].file);
                local |= one.local;
                if ids.as_ref().is_none_or(|(tmdb, _)| tmdb.is_none()) {
                    ids = one.ids.or(ids);
                }
            }
            let (tmdb_id, imdb_id) = match ids {
                _ if local => (None, None),
                Some(ids) => ids,
                None => continue,
            };
            let nfo = &entry.folder.nfo;
            let Some(title) = nfo.title.clone() else {
                continue;
            };
            live.insert(&entry.id);
            let earlier_art = old
                .map(|s| LocalArt {
                    poster: s.poster_path.clone(),
                    backdrop: s.backdrop_path.clone(),
                    clearlogo: s.clearlogo_path.clone(),
                    still: None,
                })
                .unwrap_or_default();
            let art = art_keys.paths(&entry.folder.art, &earlier_art);
            let mut show = LocalShow {
                show_id: entry.id.clone(),
                library_id: library_id.clone(),
                rel_dir: rel_dir.clone(),
                media_kind: entry.media_kind.to_owned(),
                title,
                sort_title: nfo.sort_title.clone(),
                year: nfo
                    .year
                    .or_else(|| nfo.premiered.as_deref()?.get(..4)?.parse().ok()),
                overview: nfo.overview.clone(),
                premiered: nfo.premiered.clone(),
                certification: nfo.certification.clone(),
                tmdb_id,
                imdb_id,
                nfo_locked: nfo.locked,
                tags: nfo.tags.clone(),
                genres: nfo.genres.clone(),
                countries: nfo.countries.clone(),
                poster_path: art.poster,
                backdrop_path: art.backdrop,
                clearlogo_path: art.clearlogo,
                palette_json: None,
                nfo_fp: 0,
            };
            show.nfo_fp = fingerprint(&format!("{show:?}"));
            if let Some(old) = old {
                if old.poster_path == show.poster_path && old.backdrop_path == show.backdrop_path {
                    show.palette_json.clone_from(&old.palette_json);
                }
                if *old == show {
                    continue;
                }
            }
            changes.upserts.push(show);
        }
        changes
            .upserts
            .sort_unstable_by(|a, b| a.show_id.cmp(&b.show_id));
        // Local-only shows go with their last live file, in the same commit.
        changes.removed = stored
            .iter()
            .filter(|s| !s.is_local_only() && !live.contains(s.show_id.as_str()) && checked(s))
            .map(|s| s.show_id.clone())
            .collect();
        changes
    }
}

/// Derived from where the folder is, so the same library mounted elsewhere, or
/// indexed again from nothing, keeps its watch history.
fn show_id(library_id: &str, rel_dir: &str, n: u32) -> String {
    let key = format!("velvet local show\0{library_id}\0{rel_dir}\0{n}");
    format!(
        "lshow_{}",
        &velvet_artwork::sha256_hex(key.as_bytes())[..16]
    )
}

fn fingerprint(raw: &str) -> i64 {
    use sha2::{Digest, Sha256};
    i64::from_le_bytes(
        Sha256::digest(raw.as_bytes())[..8]
            .try_into()
            .expect("sha256 prefix"),
    )
}

fn unique<'a, K: std::hash::Hash + Eq>(
    index: &HashMap<K, Vec<&'a LocalFile>>,
    key: K,
) -> Option<&'a LocalFile> {
    match index.get(&key)?.as_slice() {
        [one] => Some(one),
        _ => None,
    }
}

impl Seen {
    fn duration_secs(&self) -> Option<i64> {
        let ms = self.report.as_ref()?.facts.duration_ms?;
        i64::try_from(ms / 1000).ok().filter(|secs| *secs > 0)
    }

    fn hashes(&self) -> impl Iterator<Item = &str> {
        self.os_hash
            .as_deref()
            .into_iter()
            .chain(self.head_hash.as_deref())
    }
}

fn same_hash(old: &LocalFile, seen: &Seen) -> bool {
    old.revision.size_bytes == seen.revision.size_bytes
        && match &old.os_hash {
            Some(hash) => seen.os_hash.as_ref() == Some(hash),
            None => old.head_hash.is_some() && old.head_hash == seen.head_hash,
        }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use std::fs;

    use super::*;
    use crate::local::tests::{config, state};
    use crate::preflight::mp4;

    #[test]
    fn subtitle_owner_search_is_bounded_by_suffixes_and_keeps_all_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&dir);
        fs::create_dir(&cfg.path).unwrap();
        fs::write(cfg.path.join(".mounted"), "").unwrap();
        for i in 0..100 {
            fs::write(cfg.path.join(format!("Clip.{i}.mp4")), mp4::local_fixture()).unwrap();
            fs::write(cfg.path.join(format!("Clip.{i}.en.srt")), "text").unwrap();
        }
        let scan = || {
            scan_root(
                &cfg,
                &ScanHistory {
                    previous: &HashMap::new(),
                    extras: &HashMap::new(),
                    hashed: HashSet::new(),
                    check_cancelled: &|| Ok(()),
                    wait_for_idle: &|| Ok(()),
                },
                None,
                LibraryCache::default(),
                &HashSet::new(),
                false,
            )
            .unwrap()
        };
        STEM_CHECKS.set(0);
        let wide = scan();
        assert_eq!(wide.seen.len(), 100);
        assert!(wide.seen.iter().all(|v| v.sidecars.len() == 1));
        assert_eq!(STEM_CHECKS.get(), 200);

        fs::write(cfg.path.join("Clip.mp4"), mp4::local_fixture()).unwrap();
        fs::write(cfg.path.join("Clip.1.mkv"), mp4::local_fixture()).unwrap();
        let nested = scan();
        assert_eq!(nested.seen.len(), 102);
        for video in nested.seen {
            if video.path == "Clip.mp4" {
                assert!(video.sidecars.is_empty());
            } else if matches!(video.path.as_str(), "Clip.1.mp4" | "Clip.1.mkv") {
                assert_eq!(video.sidecars[0].rel_path, "Clip.1.en.srt");
            }
        }
    }

    #[tokio::test]
    async fn vanished_entry_keeps_root_online_and_indexes_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&dir);
        fs::create_dir(&cfg.path).unwrap();
        fs::write(cfg.path.join(".mounted"), "").unwrap();
        let vanished = cfg.path.join("Vanished.mp4");
        fs::write(&vanished, mp4::local_fixture()).unwrap();
        let brain = state(&dir, cfg.clone(), false).await;
        fs::remove_file(&vanished).unwrap();
        fs::write(cfg.path.join("Sibling.mp4"), mp4::local_fixture()).unwrap();

        // Model readdir returning the filename just before the file disappeared.
        let mut cached = brain.local.scan.lock().await;
        let root_file = File::open(&cfg.path).unwrap();
        let stamp = directory_revision(&root_file).unwrap();
        cached.get_mut(&cfg.id).unwrap().directories.insert(
            PathBuf::new(),
            (stamp, vec!["Vanished.mp4".into(), "Sibling.mp4".into()]),
        );
        drop(cached);
        brain.scan_local_libraries().await.unwrap();

        let library = brain.db.local_libraries().await.unwrap().pop().unwrap();
        assert_eq!(library.status, "online");
        let inventory = brain.db.local_inventory().await.unwrap();
        assert!(
            inventory
                .iter()
                .any(|f| f.rel_path == "Sibling.mp4" && f.missing_since.is_none())
        );
        assert!(
            inventory
                .iter()
                .any(|f| f.rel_path == "Vanished.mp4" && f.missing_since.is_none())
        );
        brain.scan_local_libraries().await.unwrap();
        assert!(
            brain
                .db
                .local_inventory()
                .await
                .unwrap()
                .iter()
                .any(|f| f.rel_path == "Vanished.mp4" && f.missing_since.is_some())
        );
    }

    #[tokio::test]
    async fn a_poster_that_cannot_be_opened_does_not_hide_the_movie_nfo() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&dir);
        let folder = cfg.path.join("Film");
        fs::create_dir_all(&folder).unwrap();
        fs::write(cfg.path.join(".mounted"), "").unwrap();
        fs::write(folder.join("Film.mp4"), mp4::local_fixture()).unwrap();
        let brain = state(&dir, cfg.clone(), false).await;
        let nfo = "<movie><tmdbid>7</tmdbid><mpaa>R</mpaa></movie>";
        fs::write(folder.join("movie.nfo"), nfo).unwrap();

        // Model readdir returning the poster just before it disappeared.
        let mut cached = brain.local.scan.lock().await;
        let stamp = directory_revision(&File::open(&folder).unwrap()).unwrap();
        let names = ["Film.mp4", "movie.nfo", "poster.png"].map(OsString::from);
        cached
            .get_mut(&cfg.id)
            .unwrap()
            .directories
            .insert("Film".into(), (stamp, names.to_vec()));
        drop(cached);
        brain.scan_local_libraries().await.unwrap();

        let film = brain.db.local_inventory().await.unwrap().remove(0);
        assert_eq!(film.tmdb_id, Some(7));
        assert_eq!(film.certification.as_deref(), Some("R"));
    }

    #[tokio::test]
    async fn wide_directory_keeps_valid_rejected_and_nested_videos() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&dir);
        fs::create_dir(&cfg.path).unwrap();
        fs::write(cfg.path.join(".mounted"), "").unwrap();
        // A wide directory interleaving valid and corrupt videos, with a
        // subdirectory listed between them.
        let total = 71;
        let mut valid = Vec::new();
        for i in 0..total {
            let name = format!("Clip.{i:03}.mp4");
            let path = cfg.path.join(&name);
            if i % 5 == 3 {
                fs::File::create(&path)
                    .unwrap()
                    .set_len(fs_safe::MIN_VIDEO as u64)
                    .unwrap();
            } else {
                fs::write(&path, mp4::local_fixture()).unwrap();
                valid.push(name);
            }
        }
        fs::create_dir(cfg.path.join("Clip.040.extras")).unwrap();
        fs::write(
            cfg.path.join("Clip.040.extras").join("Nested.mp4"),
            mp4::local_fixture(),
        )
        .unwrap();
        valid.push("Clip.040.extras/Nested.mp4".into());

        let brain = state(&dir, cfg.clone(), false).await;
        let indexed = |inventory: Vec<LocalFile>| {
            let mut paths: Vec<String> = inventory
                .into_iter()
                .filter(|f| f.missing_since.is_none())
                .map(|f| f.rel_path)
                .collect();
            paths.sort();
            paths
        };
        valid.sort();
        assert_eq!(indexed(brain.db.local_inventory().await.unwrap()), valid);
        let rejected = brain.local.scan.lock().await[&cfg.id].rejected.len();
        assert_eq!(rejected, (0..total).filter(|i| i % 5 == 3).count());

        // A warm rescan reuses cached probes and yields the same inventory.
        brain.scan_local_libraries().await.unwrap();
        assert_eq!(indexed(brain.db.local_inventory().await.unwrap()), valid);
    }

    #[tokio::test]
    async fn negative_probe_cache_tracks_the_revision_of_a_corrupt_video() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(&dir);
        fs::create_dir(&cfg.path).unwrap();
        fs::write(cfg.path.join(".mounted"), "").unwrap();
        let name = Path::new("Movie.mp4");
        let file = cfg.path.join(name);
        fs::File::create(&file)
            .unwrap()
            .set_len(fs_safe::MIN_VIDEO as u64)
            .unwrap();
        let brain = state(&dir, cfg.clone(), false).await;
        assert!(brain.db.local_inventory().await.unwrap().is_empty());
        assert!(
            brain.local.scan.lock().await[&cfg.id]
                .rejected
                .contains_key(name)
        );

        brain.scan_local_libraries().await.unwrap();
        assert!(
            brain.local.scan.lock().await[&cfg.id]
                .rejected
                .contains_key(name)
        );
        fs::write(&file, mp4::local_fixture()).unwrap();
        brain.scan_local_libraries().await.unwrap();
        assert_eq!(brain.db.local_inventory().await.unwrap().len(), 1);
        assert!(
            !brain.local.scan.lock().await[&cfg.id]
                .rejected
                .contains_key(name)
        );
    }
}
