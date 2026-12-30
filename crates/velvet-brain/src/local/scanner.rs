use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Result;
use velvet_db::VelvetDb;
use velvet_db::local::{
    FileRevision, LocalFile, LocalFileUpdate, LocalLibrary, LocalSidecar, LocalUnit,
};

use super::{
    InventoryChanges, LocalLibraryConfig, LocalLibraryKind, MATCH_STATE_MANUAL, RootIssue, fadvise,
    fs_safe, matcher, nfo, probe, tmdb_lookup,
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
    nfos: HashMap<PathBuf, (FileRevision, Option<nfo::NfoIds>)>,
}

pub type ScanCache = HashMap<String, LibraryCache>;

struct Seen {
    path: String,
    revision: FileRevision,
    os_hash: Option<String>,
    report: Option<ProbeReport>,
    sidecars: Vec<LocalSidecar>,
    nfo: nfo::FileNfoCandidates,
}

struct Walk<'a> {
    library_id: &'a str,
    library_kind: LocalLibraryKind,
    previous: &'a HashMap<(String, String), LocalFile>,
    fast: LibraryCache,
    scanned: LibraryCache,
    cache_directories: bool,
    directories: HashSet<(i64, i64)>,
    incomplete: HashSet<PathBuf>,
    case_sensitive: bool,
    network_fs: bool,
    video_entries: bool,
    seen: Vec<Seen>,
}

#[derive(Default)]
struct Siblings {
    sidecars: Vec<(PathBuf, FileRevision, String)>,
    /// Exact-stem `.nfo` entries (`None` marks a conflicting case/NFC collision).
    stem_nfos: HashMap<String, Option<nfo::NfoIds>>,
    /// Folder-level `movie.nfo` (`Some(None)` if multiple conflicting `movie.nfo` exist).
    movie_nfo: Option<Option<nfo::NfoIds>>,
    /// Number of unignored video candidates seen in this directory (before probing).
    video_candidates: usize,
    videos: Vec<Seen>,
}

fn directory_revision(dir: &File) -> io::Result<DirectoryRevision> {
    Ok(fs_safe::stat(dir)?.dir_revision())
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
    fn visit(
        &mut self,
        dir: &File,
        relative: &Path,
        depth: usize,
        inherited_tvshow_nfo: Option<&nfo::NfoIds>,
    ) -> io::Result<()> {
        let before = directory_revision(dir)?;
        if depth > 128 || !self.directories.insert((before.0, before.1)) {
            return Err(io::Error::other(
                "library contains a cyclic or too-deep directory",
            ));
        }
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
        // Inspect any `tvshow.nfo` in this directory BEFORE descending into
        // `Season N` subdirectories so directory enumeration order never matters.
        let mut dir_tvshow_nfo: Option<Option<nfo::NfoIds>> = None;
        for name in &names {
            if let Some(name_str) = name.to_str()
                && !fs_safe::skip_entry(name_str)
                && name_str.eq_ignore_ascii_case("tvshow.nfo")
            {
                let path = relative.join(name);
                match self.inspect_nfo(dir, name, &path) {
                    Ok(Some(ids)) if ids.valid_for_series() => match &mut dir_tvshow_nfo {
                        None => dir_tvshow_nfo = Some(Some(ids)),
                        Some(Some(existing)) if *existing == ids => {}
                        Some(slot) => *slot = None,
                    },
                    Ok(_) => {}
                    Err(error) => {
                        self.skip(&path, &error);
                        complete = false;
                    }
                }
            }
        }
        let dir_tvshow_nfo = dir_tvshow_nfo.flatten();
        let mut siblings = Siblings::default();
        for name in &names {
            let path = relative.join(name);
            if let Err(error) = self.visit_entry(
                dir,
                name,
                &path,
                depth,
                dir_tvshow_nfo.as_ref(),
                &mut siblings,
            ) {
                self.skip(&path, &error);
                complete = false;
            }
        }
        let Siblings {
            sidecars,
            stem_nfos,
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
        let effective_tvshow_nfo = dir_tvshow_nfo.as_ref().or(inherited_tvshow_nfo);
        for (video, vstem) in videos.iter_mut().zip(&stems) {
            video.nfo = nfo::FileNfoCandidates {
                stem: stem_nfos.get(vstem).cloned().flatten(),
                movie_folder: single_video_movie_nfo.clone(),
                tvshow: effective_tvshow_nfo.cloned(),
            };
        }
        for video in &mut videos {
            video
                .sidecars
                .sort_unstable_by(|a, b| a.rel_path.cmp(&b.rel_path));
        }
        self.seen.extend(videos);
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
    ) -> io::Result<Option<nfo::NfoIds>> {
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
    ) -> io::Result<Option<nfo::NfoIds>> {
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
        let parsed = nfo::read_nfo_pin(pin, rev)?;
        self.scanned
            .nfos
            .insert(path.to_path_buf(), (rev, parsed.clone()));
        Ok(parsed)
    }

    fn visit_entry(
        &mut self,
        dir: &File,
        name: &OsStr,
        path: &Path,
        depth: usize,
        dir_tvshow_nfo: Option<&nfo::NfoIds>,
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
            Err(error) => return Err(error),
        };
        let st = fs_safe::stat(&pin)?;
        if st.kind == fs_safe::EntryKind::Dir && !skip_dir(name_str) {
            let child = fs_safe::open_dir(dir, name)?;
            if fs_safe::stat(&child)?.identity() != st.identity() {
                return Err(io::Error::other("directory changed during library scan"));
            }
            let inherited = matcher::is_season_folder(name_str, self.library_kind)
                .then_some(dir_tvshow_nfo)
                .flatten();
            self.visit(&child, path, depth + 1, inherited)?;
        } else if st.kind == fs_safe::EntryKind::File {
            let rev = st.revision();
            let ext = suffix(path);
            if subtitle_format(&ext) {
                if (1..=fs_safe::MAX_SIDECAR).contains(&rev.size_bytes) {
                    siblings.sidecars.push((path.to_path_buf(), rev, ext));
                }
            } else if ext == "nfo" {
                if let Some(ids) = self.read_nfo_cached(&pin, path, rev)? {
                    if name_str.eq_ignore_ascii_case("movie.nfo") && ids.valid_for_movie() {
                        match &mut siblings.movie_nfo {
                            None => siblings.movie_nfo = Some(Some(ids.clone())),
                            Some(Some(existing)) if *existing == ids => {}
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
                            siblings.stem_nfos.insert(stem_key, Some(ids));
                        }
                        Some(Some(existing)) if *existing == ids => {}
                        Some(slot) => *slot = None,
                    }
                }
            } else if matches!(
                ext.as_str(),
                "mkv"
                    | "mp4"
                    | "m4v"
                    | "mov"
                    | "avi"
                    | "ts"
                    | "m2ts"
                    | "webm"
                    | "mpg"
                    | "mpeg"
                    | "wmv"
            ) && !ignored_video(path, rev)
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
        let Some(rel) = fs_safe::db_rel_path(path) else {
            return Ok(None);
        };
        let old = self
            .previous
            .get(&(self.library_id.to_owned(), rel.clone()))
            // The probe reads video bytes only. The inventory fingerprint also
            // includes effective NFO metadata, which is known after the walk.
            .filter(|f| f.revision == rev);
        let (os_hash, report) = if let Some(old) = old {
            (old.os_hash.clone(), None)
        } else {
            if self.fast.rejected.get(path) == Some(&rev) {
                self.scanned.rejected.insert(path.to_path_buf(), rev);
                return Ok(None);
            }
            let file = fs_safe::read_regular(pin)?;
            let report = probe::probe(&file, rev.size_bytes as u64);
            fadvise::drop_scanned(&file, rev);
            let report = report?;
            if fs_safe::stat(&file)?.revision() != rev {
                return Err(io::Error::other("file changed during library scan"));
            }
            let Some(report) = report else {
                self.scanned.rejected.insert(path.to_path_buf(), rev);
                return Ok(None);
            };
            (report.os_file_hash.clone(), Some(report))
        };
        Ok(Some(Seen {
            path: rel,
            revision: rev,
            os_hash,
            report,
            sidecars: Vec::new(),
            nfo: nfo::FileNfoCandidates::default(),
        }))
    }

    fn skip(&mut self, path: &Path, error: &io::Error) {
        tracing::warn!(library = %self.library_id, path = %path.display(), %error, "skipping local scan entry");
        self.incomplete.insert(path.to_path_buf());
    }
}

// Keep the original fingerprint for videos without effective NFO tags.
// Persist inputs separately from the resolved IDs, which may include aliases,
// title matches or a manual override. Removal survives a cold scanner cache.
fn inventory_fingerprint(revision: FileRevision, applied: &matcher::AppliedNfo<'_>) -> i64 {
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
    if let Some(ids) = applied.ids {
        digest.update(b"nfo");
        digest.update(ids.tmdb.unwrap_or_default().to_le_bytes());
        digest.update(ids.imdb.as_deref().unwrap_or_default().as_bytes());
    }
    if let Some(cert) = applied.certification {
        digest.update(b"cert");
        digest.update(cert.as_bytes());
    }
    i64::from_le_bytes(digest.finalize()[..8].try_into().expect("sha256 prefix"))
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
    incomplete: HashSet<PathBuf>,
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

    walk.visit(&root, Path::new(""), 0, None)?;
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
                walk.previous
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
    previous: &HashMap<(String, String), LocalFile>,
    saved: Option<&LocalLibrary>,
    fast: LibraryCache,
    roots: &HashSet<(i64, i64)>,
    populated: bool,
) -> RootScan {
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
        previous,
        fast,
        scanned: LibraryCache::default(),
        cache_directories: true,
        directories: HashSet::new(),
        incomplete: HashSet::new(),
        case_sensitive: true,
        network_fs: false,
        video_entries: false,
        seen: Vec::new(),
    };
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
            Err(error) => {
                library.status = "offline".into();
                issue = Some(classify_root_error(cfg, &error));
                walk.seen.clear();
                walk.scanned = LibraryCache::default();
                tracing::warn!(library = %cfg.id, %error, "local library scan could not be verified");
            }
        }
        library.scan_ms = i64::try_from(started.elapsed().as_millis()).ok();
    }
    RootScan {
        library,
        remounted,
        stable_inodes,
        issue,
        seen: walk.seen,
        incomplete: walk.incomplete,
        cache: walk.scanned,
    }
}

/// A prepared scoped scan ready to be committed atomically once the caller
/// verifies the library snapshot generation has not changed under `publish_gate`.
pub struct PreparedScopedScan {
    pub libraries: Vec<LocalLibrary>,
    pub updates: Vec<LocalFileUpdate>,
    pub missing: Vec<String>,
    pub scanned_caches: ScanCache,
    pub updated_issues: HashMap<String, Option<RootIssue>>,
    pub statuses: HashMap<String, String>,
    pub availability_changed: bool,
    pub changes: InventoryChanges,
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
) -> Result<PreparedScopedScan> {
    let db = &state.db;
    if configs.is_empty() {
        return Ok(PreparedScopedScan {
            libraries: Vec::new(),
            updates: Vec::new(),
            missing: Vec::new(),
            scanned_caches: ScanCache::new(),
            updated_issues: HashMap::new(),
            statuses: HashMap::new(),
            availability_changed: false,
            changes: InventoryChanges::default(),
        });
    }
    let selected_configs: Vec<LocalLibraryConfig> = match &target_ids {
        Some(targets) => configs
            .iter()
            .filter(|cfg| targets.contains(&cfg.id))
            .cloned()
            .collect(),
        None => configs.clone(),
    };
    if selected_configs.is_empty() {
        return Ok(PreparedScopedScan {
            libraries: Vec::new(),
            updates: Vec::new(),
            missing: Vec::new(),
            scanned_caches: ScanCache::new(),
            updated_issues: HashMap::new(),
            statuses: HashMap::new(),
            availability_changed: false,
            changes: InventoryChanges::default(),
        });
    }
    let selected_set: HashSet<String> = selected_configs.iter().map(|c| c.id.clone()).collect();
    let (inventory, old_sidecars) = db
        .local_scan_inventory(target_ids.as_ref().map(|_| &selected_set))
        .await?;
    let previous: HashMap<_, _> = inventory
        .into_iter()
        .map(|f| ((f.library_id.clone(), f.rel_path.clone()), f))
        .collect();
    let unitless_matches = db.local_unitless_episode_matches().await?;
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
    let (scans, previous, saved) = tokio::task::spawn_blocking(move || {
        let mut selected_caches = selected_caches;
        let mut roots = seeded_roots;
        let populated: HashSet<_> = previous.values().map(|f| f.library_id.as_str()).collect();
        let scans: Vec<_> = selected_configs
            .into_iter()
            .map(|cfg| {
                let mut fast = selected_caches.remove(&cfg.id).unwrap_or_default();
                if force {
                    fast.directories.clear();
                    fast.nfos.clear();
                }
                let root = scan_root(
                    &cfg,
                    &previous,
                    saved.get(&cfg.id),
                    fast,
                    &roots,
                    populated.contains(cfg.id.as_str()),
                );
                if root.library.status == "online"
                    && let Some(stamp) = root.library.root
                {
                    roots.insert(stamp);
                }
                (cfg, root)
            })
            .collect();
        (scans, previous, saved)
    })
    .await?;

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
        let inode_match = identity(old.revision) == identity(seen.revision)
            && (scan.stable_inodes || same_hash(old, seen));
        inode_match || (scan.remounted && same_hash(old, seen))
    };
    let checked = |file: &LocalFile| {
        online.get(file.library_id.as_str()).is_some_and(|scan| {
            !Path::new(&file.rel_path)
                .ancestors()
                .any(|path| scan.incomplete.contains(path))
        })
    };
    let mut new_inodes = HashMap::new();
    let mut new_hashes = HashMap::new();
    for (path, seen) in &present {
        if previous.get(path).is_some_and(|old| keeps_path(old, seen)) {
            continue;
        }
        *new_inodes.entry(identity(seen.revision)).or_insert(0usize) += 1;
        if let Some(hash) = seen.os_hash.as_deref() {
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
        if let Some(hash) = f.os_hash.as_deref() {
            hashes
                .entry((hash, f.revision.size_bytes))
                .or_default()
                .push(f);
        }
    }
    let mut claimed = HashSet::new();
    let mut updates = Vec::new();
    let mut to_match = Vec::new();
    let mut rematch_old: HashMap<usize, &LocalFile> = HashMap::new();
    for (cfg, scan) in &scans {
        for seen in &scan.seen {
            let path = (cfg.id.clone(), seen.path.clone());
            let current = previous.get(&path);
            let inode = identity(seen.revision);
            let exact = current.filter(|f| keeps_path(f, seen));
            let renamed = (new_inodes.get(&inode) == Some(&1))
                .then(|| unique(&inodes, inode))
                .flatten()
                .filter(|f| scan.stable_inodes || same_hash(f, seen));
            let copied = seen
                .os_hash
                .as_deref()
                .and_then(|h| {
                    let key = (h, seen.revision.size_bytes);
                    (new_hashes.get(&key) == Some(&1))
                        .then(|| unique(&hashes, key))
                        .flatten()
                })
                .filter(|f| !new_inodes.contains_key(&identity(f.revision)));
            let same_path_copy = current
                .filter(|f| same_hash(f, seen) && !new_inodes.contains_key(&identity(f.revision)));
            let old = exact
                .or(renamed)
                .or(same_path_copy)
                .or(copied)
                .filter(|f| claimed.insert(f.file_id.clone()));
            let parse = || matcher::parse(Path::new(&seen.path), cfg.kind);
            let mut parsed = (seen.nfo != nfo::FileNfoCandidates::default()).then(parse);
            let applied = parsed
                .as_mut()
                .map(|p| matcher::apply_nfo(p, &seen.nfo))
                .unwrap_or_default();
            let fingerprint = inventory_fingerprint(seen.revision, &applied);
            let same_file = old.filter(|f| {
                f.library_id == cfg.id
                    && f.rel_path == seen.path
                    && f.revision == seen.revision
                    && f.missing_since.is_none()
                    && seen.report.is_none()
                    && old_sidecars.get(&f.file_id).map_or(&[][..], Vec::as_slice) == seen.sidecars
                    && (cfg.kind == super::LocalLibraryKind::Mixed
                        || cfg.kind.media_kind() == f.media_kind)
            });
            let unchanged = same_file.is_some_and(|f| {
                f.probed_fp == fingerprint
                    && f.certification.as_deref() == applied.certification
                    && f.match_state != 0
                    && !unitless_matches.contains(&f.file_id)
            });
            if unchanged && !force {
                continue;
            }
            let (file_id, uid) = match old {
                Some(f) => (f.file_id.clone(), f.uid.clone()),
                None => {
                    let mut bytes = [0; 24];
                    getrandom::fill(&mut bytes)
                        .map_err(|err| anyhow::anyhow!("local media identity: {err}"))?;
                    (
                        hex::encode(&bytes[..16]),
                        format!("loc:{}", hex::encode(&bytes[16..])),
                    )
                }
            };
            let parsed = parsed.unwrap_or_else(parse);
            let mut file = LocalFile {
                certification: parsed.certification.clone(),
                file_id,
                uid,
                library_id: cfg.id.clone(),
                rel_path: seen.path.clone(),
                revision: seen.revision,
                os_hash: seen.os_hash.clone(),
                probed_fp: fingerprint,
                media_kind: parsed.kind.as_str().into(),
                title: parsed.title.clone(),
                year: parsed.year,
                tmdb_id: None,
                imdb_id: None,
                work_id: None,
                match_state: 0,
                missing_since: None,
            };
            let preserve_manual = old.is_some_and(|prev| {
                prev.match_state == MATCH_STATE_MANUAL && prev.media_kind == parsed.kind.as_str()
            });
            // #142: a series/anime match is reachable only through its episode
            // units, so a file without one stays its own playable `local:` card.
            let unitless_episode =
                parsed.kind != velvet_proto::MediaKind::Movie && parsed.units.is_empty();
            let preserve_remount = exact.filter(|old| {
                !unitless_episode
                    && scan.remounted
                    && old.probed_fp == inventory_fingerprint(old.revision, &applied)
                    && same_hash(old, seen)
                    && old.match_state != 0
                    && old.media_kind == parsed.kind.as_str()
            });
            if preserve_manual {
                // Leave match fields cleared in `LocalFileUpdate` and skip `to_match`:
                // `UPSERT_FILE` atomically preserves the live DB manual match (`match_state=2`)
                // if still set (including a mid-scan re-match) and will never resurrect a
                // manual match that was cleared mid-scan.
            } else if let Some(preserved) = preserve_remount {
                file.tmdb_id = preserved.tmdb_id;
                file.imdb_id.clone_from(&preserved.imdb_id);
                file.work_id = preserved.work_id;
                file.match_state = preserved.match_state;
            } else if !unitless_episode {
                to_match.push((updates.len(), matcher::identity_query(&parsed)));
            }
            let facts = seen
                .report
                .as_ref()
                .map(|report| facts_row(&file.uid, 0, report));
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
    // Drop re-matched rows whose stored identity and persisted units did not change.
    let rematch_unit_ids: Vec<&str> = rematch_old
        .values()
        .map(|old| old.file_id.as_str())
        .collect();
    let persisted_units = db.local_units_for_files(&rematch_unit_ids).await?;
    let unit_key = |u: &LocalUnit| (u.season, u.episode, u.abs_episode);
    let mut index = 0;
    let mut metadata_only = HashSet::new();
    updates.retain(|update| {
        let keep = match rematch_old.get(&index) {
            Some(old) => {
                let f = &update.file;
                let units_same = {
                    let mut incoming: Vec<_> = update.units.iter().map(unit_key).collect();
                    incoming.sort_unstable();
                    let mut existing: Vec<_> = persisted_units
                        .get(&old.file_id)
                        .map(|v| v.iter().map(unit_key).collect())
                        .unwrap_or_default();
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
                    || f.certification != old.certification;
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
    let failed = tokio::task::spawn_blocking(move || {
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
        for lib in &failed {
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
            scanned_caches: ScanCache::new(),
            updated_issues,
            statuses,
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
        scanned_caches,
        updated_issues,
        statuses,
    })
}

/// Commit a prepared scan into Turso. Callers must hold `publish_gate` and
/// verify that the library snapshot generation did not change since preparation.
pub async fn commit_prepared_scan(db: &VelvetDb, prepared: &PreparedScopedScan) -> Result<()> {
    if prepared.libraries.is_empty() && prepared.updates.is_empty() && prepared.missing.is_empty() {
        return Ok(());
    }
    db.apply_local_scan(&prepared.libraries, &prepared.updates, &prepared.missing)
        .await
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

fn same_hash(old: &LocalFile, seen: &Seen) -> bool {
    seen.os_hash.is_some()
        && seen.os_hash == old.os_hash
        && old.revision.size_bytes == seen.revision.size_bytes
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
                &HashMap::new(),
                None,
                LibraryCache::default(),
                &HashSet::new(),
                false,
            )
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
