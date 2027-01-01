//! Host-configured local inventory and revision-pinned playback.

mod changes;
#[cfg(test)]
pub(crate) use changes::tests as inventory_tests;
pub(crate) mod config_edit;
mod fadvise;
#[cfg(unix)]
pub(crate) mod fs_safe;
#[cfg(windows)]
#[path = "fs_safe_windows.rs"]
pub(crate) mod fs_safe;
#[cfg(target_os = "macos")]
mod fs_safe_darwin;
pub(crate) mod matcher;
pub(crate) mod nfo;
pub(crate) mod overlay;
mod owned;
pub(crate) mod preflight;
mod probe;
mod scanner;
mod sidecar_art;
pub(crate) mod stream;
pub(crate) mod tmdb_lookup;
mod windows_policy;

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore, watch};
use velvet_db::local::{LocalFile, LocalLibraryReconcileOp, VIDEO_KIND};
use velvet_proto::{OpticalAudioBadge, StreamCandidate, StreamResolveRequest};

use crate::BrainState;
pub(crate) use changes::{InventoryChanges, same_match};
use config_edit::{LibraryEditError, LibraryPatch, TomlOp, commit_toml_edit, rollback_toml_edit};
pub(crate) use fs_safe::normalize_display_text;
pub(crate) use owned::{OwnedLookup, nfo_numbered};

/// Wall-clock phase breakdown of one local scan (bench/diagnostics only).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalScanPhaseTimes {
    /// Walk, probe, identity matching, and pre-commit root verification.
    pub walk_probe_ms: f64,
    /// Atomic Turso publication of the verified snapshot.
    pub publish_ms: f64,
}

/// Maximum pre-flight directory test calls allowed per minute.
pub(crate) const PREFLIGHT_TESTS_PER_MINUTE: usize = 20;

pub(crate) const MATCH_STATE_UNMATCHED: i64 = 0;
pub(crate) const MATCH_STATE_MANUAL: i64 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RootIssue {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LocalLibraryKind {
    Movies,
    Series,
    Anime,
    Mixed,
    /// Home videos, clips, recordings: shown by folder, never looked up.
    Videos,
}

impl LocalLibraryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Movies => "movies",
            Self::Series => "series",
            Self::Anime => "anime",
            Self::Mixed => "mixed",
            Self::Videos => "videos",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "movies" | "movie" => Some(Self::Movies),
            "series" | "tv" | "shows" => Some(Self::Series),
            "anime" => Some(Self::Anime),
            "mixed" => Some(Self::Mixed),
            "videos" | "video" | "homevideos" => Some(Self::Videos),
            _ => None,
        }
    }

    fn media_kind(self) -> &'static str {
        match self {
            Self::Movies => "movie",
            Self::Videos => VIDEO_KIND,
            _ => self.as_str(),
        }
    }
}

/// Which side wins when a provider and a local `.nfo` both describe a title.
/// An `.nfo` always fills what the provider lacks, and one with
/// `<lockdata>true</lockdata>` always wins.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NfoPrecedence {
    #[default]
    Fallback,
    PreferNfo,
}

impl NfoPrecedence {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fallback => "fallback",
            Self::PreferNfo => "prefer_nfo",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "fallback" => Some(Self::Fallback),
            "prefer-nfo" | "prefer_nfo" => Some(Self::PreferNfo),
            _ => None,
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::Fallback
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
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
    // Older builds refuse unknown keys, so the default is never written.
    #[serde(default, skip_serializing_if = "NfoPrecedence::is_default")]
    pub nfo_precedence: NfoPrecedence,
    /// Give the library a Library tab of its own and keep it out of the others.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_tab: bool,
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
        "/lib32", "/lib64", "/var", "/opt", "/snap", "/net", "/misc", "/smb", "/afs",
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
                || path == Path::new("/home")
                || path == Path::new("/tmp")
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
            let raw = path.to_str().ok_or_else(|| {
                anyhow::anyhow!("invalid UTF-8 root for local library {}", cfg.id)
            })?;
            windows_policy::parse_windows_root(raw).map_err(|reason| {
                anyhow::anyhow!("invalid root for local library {}: {reason}", cfg.id)
            })?;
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

/// What [`file_id`] takes, for an extra a client calls `extra:<file id>`. Space
/// around an id of any kind goes first, so no caller can forget to trim it.
pub(crate) fn canonical_id(id: &mut String) {
    let trimmed = id.trim();
    if let Some(raw) = trimmed.strip_prefix("extra:").filter(|raw| valid_id(raw)) {
        *id = format!("local:{raw}");
    } else if trimmed.len() != id.len() {
        *id = trimmed.to_owned();
    }
}

/// Titles no provider or scraper has ever heard of.
pub(crate) fn is_local_title(media_id: &str) -> bool {
    file_id(media_id).is_some() || velvet_db::local::parse_local_show_id(media_id).is_some()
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

/// Process-unique lease for one active library binding. Disabling, repointing,
/// or removing a library marks its old lease revoked and advances the epoch so
/// active relays stop immediately and previously minted tickets never survive
/// disable -> re-enable.
#[derive(Debug)]
pub(crate) struct LibraryLease {
    pub epoch: u64,
    revoked: AtomicBool,
    cancel: watch::Sender<bool>,
    /// What plays each extra of the library. It also ends with the extra's title.
    extras: Mutex<HashMap<String, Weak<LibraryLease>>>,
}

impl LibraryLease {
    fn new(epoch: u64) -> Self {
        let (cancel, _) = watch::channel(false);
        Self {
            epoch,
            revoked: AtomicBool::new(false),
            cancel,
            extras: Mutex::default(),
        }
    }

    /// The lease of one extra, of the same epoch and revoked with this one.
    fn for_extra(&self, file_id: &str) -> Arc<Self> {
        let mut extras = self.extras.lock().expect("extra leases");
        if let Some(lease) = extras.get(file_id).and_then(Weak::upgrade) {
            return lease;
        }
        extras.retain(|_, lease| lease.strong_count() > 0);
        let lease = Arc::new(Self::new(self.epoch));
        // Under the lock: `revoke` either is seen here or finds the new lease.
        if self.is_revoked() {
            lease.revoke();
        }
        extras.insert(file_id.to_owned(), Arc::downgrade(&lease));
        lease
    }

    pub(crate) fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
        // Unlike `send`, this also reaches whoever subscribes from now on.
        self.cancel.send_replace(true);
        for (_, lease) in self.extras.lock().expect("extra leases").drain() {
            if let Some(lease) = lease.upgrade() {
                lease.revoke();
            }
        }
    }

    pub(crate) fn is_revoked(&self) -> bool {
        self.revoked.load(Ordering::Acquire)
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<bool> {
        self.cancel.subscribe()
    }
}

struct LibrarySnapshot {
    configs: Vec<LocalLibraryConfig>,
    generation: u64,
    next_epoch: u64,
    leases: HashMap<String, Arc<LibraryLease>>,
}

impl LibrarySnapshot {
    fn from_initial(configs: Vec<LocalLibraryConfig>) -> Self {
        let mut next_epoch = 1u64;
        let mut leases = HashMap::new();
        for cfg in &configs {
            if cfg.enabled {
                leases.insert(cfg.id.clone(), Arc::new(LibraryLease::new(next_epoch)));
                next_epoch += 1;
            }
        }
        Self {
            configs,
            generation: 1,
            next_epoch,
            leases,
        }
    }

    fn publish(&mut self, next: Vec<LocalLibraryConfig>, revoke_ids: &HashSet<String>) {
        self.generation = self.generation.saturating_add(1);
        let next_ids: HashSet<&str> = next.iter().map(|c| c.id.as_str()).collect();
        // Revoke removed or explicitly invalidated libraries.
        self.leases.retain(|id, lease| {
            let keep_active = next_ids.contains(id.as_str())
                && !revoke_ids.contains(id)
                && next.iter().any(|c| c.id == *id && c.enabled);
            if !keep_active {
                lease.revoke();
            }
            keep_active
        });
        // Allocate fresh leases for newly enabled or repointed libraries.
        for cfg in &next {
            if cfg.enabled && !self.leases.contains_key(&cfg.id) {
                let epoch = self.next_epoch;
                self.next_epoch = self.next_epoch.saturating_add(1);
                self.leases
                    .insert(cfg.id.clone(), Arc::new(LibraryLease::new(epoch)));
            }
        }
        self.configs = next;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScanScope {
    All,
    Only(BTreeSet<String>),
}

impl ScanScope {
    fn covers(&self, id: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(set) => set.contains(id),
        }
    }

    fn merge(&mut self, other: ScanScope) {
        match (self, other) {
            (Self::All, _) => {}
            (slot, Self::All) => *slot = Self::All,
            (Self::Only(existing), Self::Only(incoming)) => {
                existing.extend(incoming);
            }
        }
    }

    fn target_set(&self) -> Option<HashSet<String>> {
        match self {
            Self::All => None,
            Self::Only(set) => Some(set.iter().cloned().collect()),
        }
    }
}

type ScanReceipt = watch::Receiver<Option<Result<(), String>>>;

struct ActiveScanJob {
    job_id: String,
    scope: ScanScope,
    generation: u64,
    force: bool,
    receipt: ScanReceipt,
}

struct PendingScanBatch {
    job_id: String,
    scope: ScanScope,
    force: bool,
    done: watch::Sender<Option<Result<(), String>>>,
    receipt: ScanReceipt,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryScanView {
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_scan_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescanAccepted {
    pub id: String,
    pub job_id: String,
    pub state: String,
    pub coalesced: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LibraryRescanError {
    NotFound,
    Disabled,
}

#[derive(Default)]
struct ScanScheduler {
    active: Option<ActiveScanJob>,
    pending: Option<PendingScanBatch>,
    last_results: HashMap<String, (String, String)>,
}

type PlaybackProbes =
    HashMap<(String, velvet_db::local::FileRevision), std::sync::Weak<stream::PlaybackProbe>>;

#[derive(Default)]
pub(crate) struct ScanEdits {
    pub(crate) matches: HashMap<String, LocalFile>,
    new_hashes: HashSet<String>,
}

pub(crate) struct LocalMedia {
    libraries: RwLock<LibrarySnapshot>,
    edit_lock: AsyncMutex<()>,
    // While a scan is being prepared, track manual matches to retire
    // on removal and new playback hashes that can change move detection.
    pub(crate) publish_gate: AsyncMutex<Option<ScanEdits>>,
    scan: AsyncMutex<scanner::ScanCache>,
    scan_invalidated: watch::Sender<()>,
    #[cfg(test)]
    scan_paused: Arc<Notify>,
    playback_probes: Mutex<PlaybackProbes>,
    playback_probe_slot: Arc<Semaphore>,
    scheduler: Mutex<ScanScheduler>,
    root_issues: Mutex<HashMap<String, RootIssue>>,
    preflight_permits: Arc<Semaphore>,
    test_rate: Mutex<VecDeque<Instant>>,
    pub(crate) scanner_wake: Arc<Notify>,
    pub(crate) tmdb_cache: Mutex<tmdb_lookup::TmdbLookupCache>,
    art_salt: tokio::sync::OnceCell<Arc<str>>,
    unusable_art: Arc<Mutex<HashSet<String>>>,
    pub tickets: stream::Tickets,
}

impl LocalMedia {
    pub fn new(initial_libraries: Vec<LocalLibraryConfig>) -> Result<Self> {
        Ok(Self {
            libraries: RwLock::new(LibrarySnapshot::from_initial(initial_libraries)),
            edit_lock: AsyncMutex::new(()),
            publish_gate: AsyncMutex::new(None),
            scan: Default::default(),
            scan_invalidated: watch::channel(()).0,
            #[cfg(test)]
            scan_paused: Default::default(),
            playback_probes: Default::default(),
            playback_probe_slot: Arc::new(Semaphore::new(1)),
            scheduler: Default::default(),
            root_issues: Default::default(),
            preflight_permits: Arc::new(Semaphore::new(2)),
            test_rate: Mutex::new(VecDeque::new()),
            scanner_wake: Arc::new(Notify::new()),
            tmdb_cache: Default::default(),
            art_salt: Default::default(),
            unusable_art: Default::default(),
            tickets: stream::Tickets::new()?,
        })
    }

    pub(crate) fn clear_tmdb_cache(&self) {
        self.tmdb_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries_clear();
    }
}

fn next_job_id() -> String {
    format!("scan-{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}

impl BrainState {
    pub(crate) fn has_local_libraries(&self) -> bool {
        self.local
            .libraries
            .read()
            .unwrap()
            .configs
            .iter()
            .any(|c| c.enabled)
    }

    pub(crate) fn local_configs(&self) -> Vec<LocalLibraryConfig> {
        self.local
            .libraries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .configs
            .clone()
    }

    pub(crate) fn local_config(&self, id: &str) -> Option<LocalLibraryConfig> {
        self.local
            .libraries
            .read()
            .unwrap()
            .configs
            .iter()
            .find(|cfg| cfg.enabled && cfg.id == id)
            .cloned()
    }

    fn local_config_with_lease(&self, id: &str) -> Option<(LocalLibraryConfig, Arc<LibraryLease>)> {
        let guard = self
            .local
            .libraries
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let cfg = guard
            .configs
            .iter()
            .find(|cfg| cfg.enabled && cfg.id == id)?
            .clone();
        let lease = guard.leases.get(id)?.clone();
        Some((cfg, lease))
    }

    fn local_generation_and_configs(&self) -> (u64, Vec<LocalLibraryConfig>) {
        let guard = self
            .local
            .libraries
            .read()
            .unwrap_or_else(|e| e.into_inner());
        (guard.generation, guard.configs.clone())
    }

    /// Changes with every edit of the library configuration.
    pub(crate) fn local_generation(&self) -> u64 {
        let libraries = self.local.libraries.read();
        libraries.unwrap_or_else(|e| e.into_inner()).generation
    }

    pub(crate) fn allow_preflight_test(&self) -> bool {
        let now = Instant::now();
        let cutoff = now.checked_sub(Duration::from_secs(60)).unwrap_or(now);
        let mut ring = self
            .local
            .test_rate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while ring.front().is_some_and(|t| *t < cutoff) {
            ring.pop_front();
        }
        if ring.len() >= PREFLIGHT_TESTS_PER_MINUTE {
            return false;
        }
        ring.push_back(now);
        true
    }

    pub(crate) async fn test_local_library_root(
        &self,
        candidate: preflight::TestCandidate,
        exclude_id: Option<&str>,
    ) -> Result<preflight::LocalLibraryDiagnostic, preflight::PreflightBusy> {
        let existing = self.local_configs();
        preflight::test_candidate(
            &self.config,
            &existing,
            exclude_id,
            candidate,
            self.local.preflight_permits.clone(),
        )
        .await
    }

    pub(crate) fn local_library_scan_view(
        &self,
        id: &str,
        last_scan_at: Option<String>,
        scan_ms: Option<i64>,
    ) -> LibraryScanView {
        let sched = self.local.scheduler.lock().expect("scan scheduler");
        let (state, job_id) = if let Some(active) = &sched.active
            && active.scope.covers(id)
        {
            ("running".into(), Some(active.job_id.clone()))
        } else if let Some(pending) = &sched.pending
            && pending.scope.covers(id)
        {
            ("queued".into(), Some(pending.job_id.clone()))
        } else {
            ("idle".into(), None)
        };
        let (last_job_id, last_result) = sched
            .last_results
            .get(id)
            .map(|(j, r)| (Some(j.clone()), Some(r.clone())))
            .unwrap_or((None, None));
        LibraryScanView {
            state,
            job_id,
            last_job_id,
            last_result,
            last_scan_at,
            scan_ms,
        }
    }

    pub(crate) async fn scan_local_libraries(&self) -> Result<()> {
        self.scan_local_libraries_timed(&mut LocalScanPhaseTimes::default())
            .await
    }

    /// [`Self::scan_local_libraries`] recording its phase wall times.
    pub(crate) async fn scan_local_libraries_timed(
        &self,
        phases: &mut LocalScanPhaseTimes,
    ) -> Result<()> {
        let mut cache = self.local.scan.lock().await;
        let (live_gen, configs) = self.local_generation_and_configs();
        self.run_local_scan_scoped(&mut cache, configs, None, false, live_gen, None, phases)
            .await
    }

    /// Blocking single-flight full forced rescan (used by `POST /api/v1/local/rescan`
    /// and wake-from-sleep).
    pub(crate) async fn request_local_rescan(self: &Arc<Self>) -> Result<()> {
        let mut receipt = self.schedule_scan(ScanScope::All, true).0;
        let result = receipt
            .wait_for(Option::is_some)
            .await?
            .clone()
            .expect("completed rescan receipt");
        result.map_err(anyhow::Error::msg)
    }

    /// Non-blocking single-flight targeted rescan for one library (used by
    /// `POST /api/v1/setup/local-libraries/{id}/rescan` and post-edit triggers).
    pub(crate) fn enqueue_local_library_rescan(
        self: &Arc<Self>,
        id: &str,
    ) -> Result<RescanAccepted, LibraryRescanError> {
        let configs = self.local_configs();
        let Some(cfg) = configs.iter().find(|c| c.id == id) else {
            return Err(LibraryRescanError::NotFound);
        };
        if !cfg.enabled {
            return Err(LibraryRescanError::Disabled);
        }
        let mut set = BTreeSet::new();
        set.insert(id.to_owned());
        let (_receipt, job_id, state, coalesced) = self.schedule_scan(ScanScope::Only(set), true);
        Ok(RescanAccepted {
            id: id.to_owned(),
            job_id,
            state: state.into(),
            coalesced,
        })
    }

    fn schedule_scan(
        self: &Arc<Self>,
        scope: ScanScope,
        force: bool,
    ) -> (ScanReceipt, String, &'static str, bool) {
        let current_gen = self
            .local
            .libraries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .generation;
        let mut sched = self.local.scheduler.lock().expect("scan scheduler");

        // If an active same-generation job already covers this scope with at
        // least the requested force strength, coalesce directly onto it!
        if let Some(active) = &sched.active
            && active.generation == current_gen
            && (!force || active.force)
            && scope_covered_by(&scope, &active.scope)
        {
            return (
                active.receipt.clone(),
                active.job_id.clone(),
                "running",
                true,
            );
        }

        // If a pending batch already exists, merge into it (single-flight).
        if let Some(pending) = &mut sched.pending {
            pending.scope.merge(scope);
            pending.force |= force;
            return (
                pending.receipt.clone(),
                pending.job_id.clone(),
                "queued",
                true,
            );
        }

        // Otherwise create a new pending batch (or start immediately if idle).
        let (done, receipt) = watch::channel(None);
        let job_id = next_job_id();
        let spawn_worker = sched.active.is_none();
        let initial_state = if spawn_worker { "running" } else { "queued" };
        if spawn_worker {
            sched.active = Some(ActiveScanJob {
                job_id: job_id.clone(),
                scope: scope.clone(),
                generation: current_gen,
                force,
                receipt: receipt.clone(),
            });
            let state = self.clone();
            let first_job = job_id.clone();
            tokio::spawn(async move {
                state
                    .run_scan_worker(first_job, scope, current_gen, force, done)
                    .await;
            });
        } else {
            sched.pending = Some(PendingScanBatch {
                job_id: job_id.clone(),
                scope,
                force,
                done,
                receipt: receipt.clone(),
            });
        }
        (receipt, job_id, initial_state, false)
    }

    async fn run_scan_worker(
        self: Arc<Self>,
        mut job_id: String,
        mut scope: ScanScope,
        mut generation: u64,
        mut force: bool,
        mut done: watch::Sender<Option<Result<(), String>>>,
    ) {
        loop {
            let state_step = self.clone();
            let job_step = job_id.clone();
            let scope_step = scope.clone();
            let _ = generation;
            let result: Result<(), String> = match tokio::spawn(async move {
                let mut cache = state_step.local.scan.lock().await;
                let (live_gen, configs) = state_step.local_generation_and_configs();
                let target_ids = scope_step.target_set();
                state_step
                    .run_local_scan_scoped(
                        &mut cache,
                        configs,
                        target_ids,
                        force,
                        live_gen,
                        Some(&job_step),
                        &mut LocalScanPhaseTimes::default(),
                    )
                    .await
            })
            .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(format!("{error:#}")),
                Err(join_err) => {
                    tracing::error!(job_id = %job_id, error = %join_err, "local scan worker task panicked");
                    Err("local scan task failed unexpectedly".into())
                }
            };
            done.send_replace(Some(result));

            // Promote the next pending batch (if any) atomically under the scheduler lock.
            let next = {
                let mut sched = self.local.scheduler.lock().expect("scan scheduler");
                if let Some(pending) = sched.pending.take() {
                    let current_gen = self
                        .local
                        .libraries
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .generation;
                    sched.active = Some(ActiveScanJob {
                        job_id: pending.job_id.clone(),
                        scope: pending.scope.clone(),
                        generation: current_gen,
                        force: pending.force,
                        receipt: pending.receipt,
                    });
                    Some((
                        pending.job_id,
                        pending.scope,
                        current_gen,
                        pending.force,
                        pending.done,
                    ))
                } else {
                    sched.active = None;
                    None
                }
            };
            match next {
                Some((nj, ns, ng, nf, nd)) => {
                    job_id = nj;
                    scope = ns;
                    generation = ng;
                    force = nf;
                    done = nd;
                }
                None => break,
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_local_scan_scoped(
        &self,
        cache: &mut scanner::ScanCache,
        configs: Vec<LocalLibraryConfig>,
        target_ids: Option<HashSet<String>>,
        force: bool,
        captured_gen: u64,
        job_id: Option<&str>,
        phases: &mut LocalScanPhaseTimes,
    ) -> Result<()> {
        let walk_started = Instant::now();
        // Extract only the selected libraries' cache entries so an error or
        // superseded scan never discards unselected libraries' fast-scan caches.
        let mut selected_caches = scanner::ScanCache::new();
        for cfg in &configs {
            if !target_ids.as_ref().is_none_or(|set| set.contains(&cfg.id)) {
                continue;
            }
            let entry = match cache.remove(&cfg.id) {
                Some(entry) => entry,
                None => scanner::LibraryCache::with_images(self.load_art_index(&cfg.id).await),
            };
            selected_caches.insert(cfg.id.clone(), entry);
        }
        // One budget across all probes and retries. A paused player can
        // keep a relay open indefinitely, including across wake from sleep.
        let mut pause_budget = Duration::from_secs(30);
        let mut gate = self.local.publish_gate.lock().await;
        *gate = Some(ScanEdits::default());
        let mut prepared = loop {
            drop(gate);
            let result = scanner::prepare_scoped_scan(
                self,
                configs.clone(),
                target_ids.clone(),
                selected_caches,
                force,
                captured_gen,
                &mut pause_budget,
            )
            .await;
            gate = self.local.publish_gate.lock().await;
            let prepared = match result {
                Ok(prepared) => prepared,
                Err(error) => {
                    let interrupted = error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|err| err.kind() == std::io::ErrorKind::Interrupted);
                    if interrupted
                        && self.local_generation() != captured_gen
                        && !*self.watch.shutdown_rx().borrow()
                    {
                        // Follow the same superseded-job path as an edit
                        // arriving after preparation, while holding the gate.
                        break scanner::PreparedScopedScan::default();
                    }
                    gate.take();
                    return Err(error);
                }
            };
            // A move/remount paired using just the head must be rechecked
            // against any stronger evidence acquired during the walk. Warm
            // metadata-only updates preserve a concurrent hash in SQLite.
            let edits = gate.as_mut().expect("active scan");
            if edits.new_hashes.is_disjoint(&prepared.head_matches) {
                break prepared;
            }
            edits.new_hashes.clear();
            selected_caches = prepared.scanned_caches;
        };
        phases.walk_probe_ms = walk_started.elapsed().as_secs_f64() * 1000.0;
        let edits = gate.take().expect("active scan");
        ensure!(
            !*self.watch.shutdown_rx().borrow(),
            "library scan cancelled at shutdown"
        );
        let (live_gen, live_configs) = self.local_generation_and_configs();
        let live_ids: HashSet<&str> = live_configs.iter().map(|c| c.id.as_str()).collect();
        let superseded = captured_gen != live_gen;
        let art = std::mem::take(&mut prepared.art);

        if !superseded {
            let publish_started = Instant::now();
            scanner::commit_prepared_scan(&self.db, &prepared).await?;
            self.revoke_unlinked_extras().await;
            if prepared.availability_changed
                || !prepared.updates.is_empty()
                || !prepared.missing.is_empty()
                || !prepared.extras.is_empty()
            {
                // A newly matched file can also change a cached remote-only
                // result. Retire hits and make overlapping flights gather again.
                self.prefetch.clear_resolve_cache();
                prepared.changes.include_edits(edits.matches.into_values());
                prepared.changes.refresh(self).await;
            }
            phases.publish_ms = publish_started.elapsed().as_secs_f64() * 1000.0;
            for (id, mut entry) in prepared.scanned_caches {
                if live_ids.contains(id.as_str()) {
                    if entry.images_changed {
                        self.save_art_index(&id, &entry.images).await;
                        entry.images_changed = false;
                    }
                    cache.insert(id, entry);
                }
            }
        }
        cache.retain(|id, _| live_ids.contains(id.as_str()));

        {
            let mut issues = self.local.root_issues.lock().expect("local root issues");
            issues.retain(|id, _| live_ids.contains(id.as_str()));
            if !superseded {
                for (id, maybe_issue) in prepared.updated_issues {
                    if live_ids.contains(id.as_str()) {
                        match maybe_issue {
                            Some(issue) => {
                                issues.insert(id, issue);
                            }
                            None => {
                                issues.remove(&id);
                            }
                        }
                    }
                }
            }
        }
        if let Some(job_id) = job_id {
            let mut sched = self.local.scheduler.lock().expect("scan scheduler");
            if superseded {
                for cfg in &configs {
                    if live_ids.contains(cfg.id.as_str())
                        && target_ids.as_ref().is_none_or(|set| set.contains(&cfg.id))
                    {
                        sched
                            .last_results
                            .insert(cfg.id.clone(), (job_id.to_owned(), "superseded".into()));
                    }
                }
            } else {
                for (id, status) in prepared.statuses {
                    sched.last_results.insert(id, (job_id.to_owned(), status));
                }
            }
        }
        // The inventory is live already: a slow or broken image never holds it up.
        drop(gate);
        if !superseded && let Err(error) = self.publish_local_art(art).await {
            tracing::warn!(%error, "could not update local artwork");
        }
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

    /// Apply a full validated snapshot delta atomically across Turso and the
    /// live `LibrarySnapshot`, revoking leases and clearing caches for EVERY
    /// library that changed between the live snapshot and `next` (including any
    /// out-of-band `velvet.toml` edits).
    async fn commit_live_library_transition(
        self: &Arc<Self>,
        next: Vec<LocalLibraryConfig>,
        rollback_snapshot: Option<&config_edit::TomlSnapshot>,
    ) -> Result<(BTreeSet<String>, bool), LibraryEditError> {
        let prev = self.local_configs();
        let plan = build_reconcile_plan(&prev, &next)?;

        let _gate = self.local.publish_gate.lock().await;
        let reconcile = async {
            let mut changes = InventoryChanges::default();
            if !plan.revoke.is_empty() {
                // Deleting or repointing a root can erase the only record of
                // its old matches. Read only live roots being taken offline.
                let online = self
                    .db
                    .local_libraries()
                    .await?
                    .into_iter()
                    .filter(|l| l.status == "online" && plan.revoke.contains(&l.library_id))
                    .map(|l| l.library_id)
                    .collect();
                for file in self.db.local_scan_inventory(Some(&online)).await?.0 {
                    if file.missing_since.is_none() {
                        changes.local(&file);
                    }
                }
            }
            self.db.apply_local_library_reconcile(&plan.ops).await?;
            Ok::<_, anyhow::Error>(changes)
        }
        .await;
        let changes = match reconcile {
            Ok(changes) => changes,
            Err(err) => {
                if let Some(snapshot) = rollback_snapshot
                    && let Err(rb_err) = rollback_toml_edit(snapshot)
                {
                    tracing::error!(
                        db_error = %err,
                        rollback_error = %rb_err,
                        "failed to roll back velvet.toml after local library DB error"
                    );
                    return Err(LibraryEditError::Storage(format!(
                        "could not persist library state ({err}) and config rollback also failed ({rb_err})"
                    )));
                }
                return Err(LibraryEditError::Storage(format!(
                    "could not persist library state: {err}"
                )));
            }
        };

        self.local
            .libraries
            .write()
            .unwrap()
            .publish(next, &plan.revoke);
        self.local.scan_invalidated.send_replace(());
        if !plan.revoke.is_empty() {
            self.prefetch.clear_resolve_cache();
            changes.refresh(self).await;
        }
        {
            let mut issues = self.local.root_issues.lock().expect("local root issues");
            for id in &plan.revoke {
                issues.remove(id);
            }
        }
        if !plan.removed_ids.is_empty() {
            let mut sched = self.local.scheduler.lock().expect("scan scheduler");
            for id in &plan.removed_ids {
                sched.last_results.remove(id);
            }
        }
        drop(_gate);

        if !plan.clear_cache.is_empty() {
            let mut cache = self.local.scan.lock().await;
            for id in &plan.clear_cache {
                cache.remove(id);
            }
        }
        for id in &plan.clear_cache {
            sidecar_art::forget_index(&self.db, id).await;
        }
        // No scan may follow that would notice what is no longer used.
        if !plan.clear_cache.is_empty()
            && let Err(error) = self.reclaim_local_art().await
        {
            tracing::warn!(%error, "could not reclaim local artwork");
        }

        let setup_completed = if !plan.to_scan.is_empty() {
            if !prev.iter().any(|cfg| cfg.enabled) {
                self.local.scanner_wake.notify_one();
            }
            let _ = self.schedule_scan(ScanScope::Only(plan.to_scan.clone()), true);
            let before = self.setup_ever_completed();
            self.persist_setup_completed_if_ready().await;
            !before && self.setup_ever_completed()
        } else {
            false
        };
        Ok((plan.to_scan, setup_completed))
    }

    /// Add a new `[[local_libraries]]` entry atomically to `velvet.toml`,
    /// update Turso, publish the live snapshot, and queue a targeted scan if enabled.
    pub(crate) async fn add_local_library(
        self: &Arc<Self>,
        cfg: LocalLibraryConfig,
    ) -> Result<(LocalLibraryConfig, bool), LibraryEditError> {
        let Some(config_path) = self.config.config_path.clone() else {
            return Err(LibraryEditError::NotFileBacked);
        };
        let protected = self
            .config
            .protected_paths(None)
            .map_err(|e| LibraryEditError::Storage(format!("protected paths error: {e}")))?;

        let _edit = self.local.edit_lock.lock().await;
        let cfg_for_toml = cfg.clone();
        let (lock_file, snapshot) = tokio::task::spawn_blocking(move || {
            commit_toml_edit(&config_path, &protected, TomlOp::Add(cfg_for_toml))
        })
        .await
        .map_err(|_| LibraryEditError::Storage("config edit task failed".into()))??;

        let created = snapshot
            .affected
            .clone()
            .expect("add op always yields affected library");
        let (_, setup_completed) = self
            .commit_live_library_transition(snapshot.libraries.clone(), Some(&snapshot))
            .await?;
        drop(lock_file);
        Ok((created, setup_completed))
    }

    /// Update or toggle an existing `[[local_libraries]]` entry atomically.
    pub(crate) async fn update_local_library(
        self: &Arc<Self>,
        id: String,
        patch: LibraryPatch,
    ) -> Result<(LocalLibraryConfig, bool), LibraryEditError> {
        let Some(config_path) = self.config.config_path.clone() else {
            return Err(LibraryEditError::NotFileBacked);
        };
        let protected = self
            .config
            .protected_paths(None)
            .map_err(|e| LibraryEditError::Storage(format!("protected paths error: {e}")))?;

        let _edit = self.local.edit_lock.lock().await;
        let id_for_toml = id.clone();
        let (lock_file, snapshot) = tokio::task::spawn_blocking(move || {
            commit_toml_edit(
                &config_path,
                &protected,
                TomlOp::Patch {
                    id: id_for_toml,
                    patch,
                },
            )
        })
        .await
        .map_err(|_| LibraryEditError::Storage("config edit task failed".into()))??;

        let updated = snapshot
            .affected
            .clone()
            .expect("patch op always yields affected library");
        let (_, setup_completed) = self
            .commit_live_library_transition(snapshot.libraries.clone(), Some(&snapshot))
            .await?;
        drop(lock_file);
        Ok((updated, setup_completed))
    }

    /// Remove an existing `[[local_libraries]]` entry atomically (preserving
    /// watch progress, history, pins, and release facts).
    pub(crate) async fn remove_local_library(
        self: &Arc<Self>,
        id: String,
    ) -> Result<(), LibraryEditError> {
        let Some(config_path) = self.config.config_path.clone() else {
            return Err(LibraryEditError::NotFileBacked);
        };
        let protected = self
            .config
            .protected_paths(None)
            .map_err(|e| LibraryEditError::Storage(format!("protected paths error: {e}")))?;

        let _edit = self.local.edit_lock.lock().await;
        let id_for_toml = id.clone();
        let (lock_file, snapshot) = tokio::task::spawn_blocking(move || {
            commit_toml_edit(&config_path, &protected, TomlOp::Remove { id: id_for_toml })
        })
        .await
        .map_err(|_| LibraryEditError::Storage("config edit task failed".into()))??;

        self.commit_live_library_transition(snapshot.libraries.clone(), Some(&snapshot))
            .await?;
        drop(lock_file);
        Ok(())
    }

    /// Reload `[[local_libraries]]` from `velvet.toml` into the running Brain
    /// (used by `POST /api/v1/admin/reload?libraries=1`) while holding the
    /// `velvet.toml` file lock across the entire atomic DB + live transition.
    pub(crate) async fn reload_local_libraries_from_disk(
        self: &Arc<Self>,
    ) -> Result<Vec<LocalLibraryConfig>, LibraryEditError> {
        let Some(config_path) = self.config.config_path.clone() else {
            return Err(LibraryEditError::NotFileBacked);
        };
        let protected = self
            .config
            .protected_paths(None)
            .map_err(|e| LibraryEditError::Storage(format!("protected paths error: {e}")))?;

        let _edit = self.local.edit_lock.lock().await;
        let (lock_file, next) = tokio::task::spawn_blocking(move || {
            config_edit::read_libraries_from_disk_locked(&config_path, &protected)
        })
        .await
        .map_err(|_| LibraryEditError::Storage("library reload task failed".into()))?
        .map_err(LibraryEditError::PolicyViolation)?;

        self.commit_live_library_transition(next.clone(), None)
            .await?;
        drop(lock_file);
        Ok(next)
    }

    /// Stop what still plays an extra that lost its title. Call this after every
    /// change of the inventory that can link extras anew.
    pub(crate) async fn revoke_unlinked_extras(&self) {
        let leases: Vec<Arc<LibraryLease>> = {
            let libraries = self.local.libraries.read();
            let libraries = libraries.unwrap_or_else(|e| e.into_inner());
            libraries.leases.values().cloned().collect()
        };
        for library in leases {
            let playing: Vec<(String, Arc<LibraryLease>)> = library
                .extras
                .lock()
                .expect("extra leases")
                .iter()
                .filter_map(|(id, lease)| Some((id.clone(), lease.upgrade()?)))
                .collect();
            for (id, lease) in playing {
                match self.db.local_extra_linked(&id).await {
                    Ok(Some(true)) => continue,
                    Ok(_) => {}
                    // Nothing vouches for one that can't be checked either.
                    Err(error) => {
                        tracing::warn!(%error, "could not check the title of a playing extra");
                    }
                }
                lease.revoke();
                // Linked again it plays under a new lease.
                let mut extras = library.extras.lock().expect("extra leases");
                if extras
                    .get(&id)
                    .is_some_and(|current| current.as_ptr() == Arc::as_ptr(&lease))
                {
                    extras.remove(&id);
                }
            }
        }
    }

    async fn lookup_local_source(
        &self,
        file: LocalFile,
    ) -> Result<Option<Arc<stream::LocalSource>>> {
        let Some((cfg, mut lease)) = self.local_config_with_lease(&file.library_id) else {
            return Ok(None);
        };
        if file.media_kind == VIDEO_KIND {
            // Before asking: whatever unlinks it after the answer finds the lease.
            let own = lease.for_extra(&file.file_id);
            match self.db.local_extra_linked(&file.file_id).await? {
                Some(true) => lease = own,
                Some(false) => return Ok(None),
                None => {} // A home video.
            }
        }
        let library = self.db.local_libraries().await?.into_iter().find(|l| {
            l.library_id == cfg.id && Path::new(&l.root_path) == cfg.path && l.status == "online"
        });
        Ok(library.and_then(|library| {
            Some(Arc::new(stream::LocalSource {
                relays: self.watch.relays.clone(),
                cfg,
                lease,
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
        if !self.has_local_libraries() {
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
        if !self.has_local_libraries() {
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
        let Some(lookup) = OwnedLookup::load(self, req).await? else {
            return Ok(Vec::new());
        };
        let files = lookup.local_files(self, req.kind).await?;
        Ok(files.iter().map(candidate).collect())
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

struct ReconcilePlan {
    ops: Vec<LocalLibraryReconcileOp>,
    revoke: HashSet<String>,
    removed_ids: HashSet<String>,
    clear_cache: HashSet<String>,
    to_scan: BTreeSet<String>,
}

fn build_reconcile_plan(
    prev: &[LocalLibraryConfig],
    next: &[LocalLibraryConfig],
) -> Result<ReconcilePlan, LibraryEditError> {
    let prev_map: HashMap<&str, &LocalLibraryConfig> =
        prev.iter().map(|c| (c.id.as_str(), c)).collect();
    let next_map: HashMap<&str, &LocalLibraryConfig> =
        next.iter().map(|c| (c.id.as_str(), c)).collect();

    let mut ops = Vec::new();
    let mut revoke = HashSet::new();
    let mut removed_ids = HashSet::new();
    let mut clear_cache = HashSet::new();
    let mut to_scan = BTreeSet::new();

    for old in prev {
        if !next_map.contains_key(old.id.as_str()) {
            ops.push(LocalLibraryReconcileOp::Delete {
                library_id: old.id.clone(),
            });
            revoke.insert(old.id.clone());
            removed_ids.insert(old.id.clone());
            clear_cache.insert(old.id.clone());
        }
    }

    for cfg in next {
        let root_str = cfg
            .path
            .to_str()
            .ok_or_else(|| LibraryEditError::InvalidInput("library path must be UTF-8".into()))?
            .to_owned();
        match prev_map.get(cfg.id.as_str()) {
            None => {
                if cfg.enabled {
                    ops.push(LocalLibraryReconcileOp::MarkPending {
                        library_id: cfg.id.clone(),
                        root_path: root_str,
                        kind: cfg.kind.as_str().to_owned(),
                        clear_sentinel_stamp: true,
                    });
                    to_scan.insert(cfg.id.clone());
                } else {
                    ops.push(LocalLibraryReconcileOp::SetDisabled {
                        library_id: cfg.id.clone(),
                        root_path: root_str,
                        kind: cfg.kind.as_str().to_owned(),
                    });
                }
            }
            Some(old) if old.path != cfg.path => {
                let status = if cfg.enabled { "pending" } else { "disabled" };
                ops.push(LocalLibraryReconcileOp::ResetInventory {
                    library_id: cfg.id.clone(),
                    new_root_path: root_str,
                    kind: cfg.kind.as_str().to_owned(),
                    status: status.to_owned(),
                });
                revoke.insert(cfg.id.clone());
                clear_cache.insert(cfg.id.clone());
                if cfg.enabled {
                    to_scan.insert(cfg.id.clone());
                }
            }
            Some(old) => {
                let sentinel_changed = old.sentinel != cfg.sentinel;
                let binding_changed = old.enabled != cfg.enabled
                    || old.kind != cfg.kind
                    || old.removable != cfg.removable
                    || sentinel_changed;
                if binding_changed {
                    revoke.insert(cfg.id.clone());
                    if !cfg.enabled {
                        ops.push(LocalLibraryReconcileOp::SetDisabled {
                            library_id: cfg.id.clone(),
                            root_path: root_str,
                            kind: cfg.kind.as_str().to_owned(),
                        });
                        clear_cache.insert(cfg.id.clone());
                    } else {
                        ops.push(LocalLibraryReconcileOp::MarkPending {
                            library_id: cfg.id.clone(),
                            root_path: root_str,
                            kind: cfg.kind.as_str().to_owned(),
                            clear_sentinel_stamp: sentinel_changed,
                        });
                        to_scan.insert(cfg.id.clone());
                    }
                } else if cfg.enabled && old.nfo_precedence != cfg.nfo_precedence {
                    // Display follows the setting as it is read. Only matches and
                    // episode numbers need a new scan, and nothing stops playing.
                    to_scan.insert(cfg.id.clone());
                }
            }
        }
    }

    Ok(ReconcilePlan {
        ops,
        revoke,
        removed_ids,
        clear_cache,
        to_scan,
    })
}

/// Reconcile Turso's `local_libraries` / `local_files` against the loaded
/// `velvet.toml` configuration at startup so a process crash between a TOML
/// edit and its Turso commit leaves no orphan or stale-path inventory behind.
pub(crate) async fn reconcile_local_libraries_on_startup(
    db: &velvet_db::VelvetDb,
    configured: &[LocalLibraryConfig],
) -> Result<()> {
    let existing = db.local_libraries().await?;
    let existing_map: HashMap<&str, &velvet_db::local::LocalLibrary> = existing
        .iter()
        .map(|l| (l.library_id.as_str(), l))
        .collect();
    let cfg_map: HashMap<&str, &LocalLibraryConfig> =
        configured.iter().map(|c| (c.id.as_str(), c)).collect();

    let mut ops = Vec::new();
    for row in &existing {
        if !cfg_map.contains_key(row.library_id.as_str()) {
            ops.push(LocalLibraryReconcileOp::Delete {
                library_id: row.library_id.clone(),
            });
        }
    }
    for cfg in configured {
        let Some(root_str) = cfg.path.to_str() else {
            continue;
        };
        match existing_map.get(cfg.id.as_str()) {
            Some(row) if Path::new(&row.root_path) != cfg.path => {
                ops.push(LocalLibraryReconcileOp::ResetInventory {
                    library_id: cfg.id.clone(),
                    new_root_path: root_str.to_owned(),
                    kind: cfg.kind.as_str().to_owned(),
                    status: if cfg.enabled { "pending" } else { "disabled" }.to_owned(),
                });
            }
            Some(row) if !cfg.enabled && row.status != "disabled" => {
                ops.push(LocalLibraryReconcileOp::SetDisabled {
                    library_id: cfg.id.clone(),
                    root_path: root_str.to_owned(),
                    kind: cfg.kind.as_str().to_owned(),
                });
            }
            _ => {}
        }
    }
    db.apply_local_library_reconcile(&ops).await?;
    // As after a live edit. `BrainState::initialize` then drops the images.
    for op in &ops {
        let (LocalLibraryReconcileOp::Delete { library_id }
        | LocalLibraryReconcileOp::ResetInventory { library_id, .. }
        | LocalLibraryReconcileOp::SetDisabled { library_id, .. }) = op
        else {
            continue;
        };
        sidecar_art::forget_index(db, library_id).await;
    }
    Ok(())
}

fn scope_covered_by(wanted: &ScanScope, existing: &ScanScope) -> bool {
    match (wanted, existing) {
        (_, ScanScope::All) => true,
        (ScanScope::All, ScanScope::Only(_)) => false,
        (ScanScope::Only(w), ScanScope::Only(e)) => w.is_subset(e),
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod anime_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod nfo_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
#[cfg(all(test, windows))]
mod tests_windows;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod videos_tests;
