//! Media-server adapters (Jellyfin, Plex, WebDAV): unified inventory indexing,
//! canonical work identity mapping, hardware-truth candidate ranking, zero-credential
//! authenticated Range proxy, and opt-in watch-state sync.

pub(crate) mod byte_truth;
pub mod jellyfin;
pub mod plex;
pub mod proxy;
mod schedule;
pub mod sync;
pub mod webdav;
pub mod xml;

use std::collections::{BTreeMap, HashMap};
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use ring::hmac;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc};
use velvet_db::VelvetDb;
use velvet_db::adapters::{
    AdapterCandidateRow, AdapterItem, AdapterScope, AdapterSidecar, AdapterUnit, AdapterVideo,
};
use velvet_plugins::{
    AdapterSecret, MAX_ADAPTER_TIMEOUT_MS, MAX_ADAPTERS, MIN_ADAPTER_TIMEOUT_MS, NetworkScope,
    adapter_timeout_ms, addon_id_from_name, is_reserved_adapter_id, sanitize_label,
    valid_adapter_id,
};
use velvet_proto::{
    AdapterInfo, AdapterKind, AdapterSyncReceipt, AdaptivePalette, ExternalIds, ExternalSubtitle,
    MediaItem, MediaKind, OpticalAudioBadge, ProviderStatus, SetupAdapterUpdateRequest,
    SetupAdapterUpdateResponse, SetupAdapterValidateRequest, SetupAdapterValidateResponse,
    SetupAdaptersResponse, StreamCandidate, StreamResolveRequest, profiles::AdapterLibraryEntry,
};

pub(crate) use proxy::media_routes;
pub use proxy::{
    AdapterError, AdapterHttp, AdapterRequest, AdapterSource, AdapterTickets, AdapterUrl,
    TicketScope,
};
pub use sync::ScrobbleEvent;

use crate::BrainState;
use crate::http::{ApiError, api_error, coded_error};

/// Upper bound on one adapter's in-flight sync requests (crawl + artwork).
const MAX_SYNC_REQUESTS_PER_ADAPTER: usize = 8;

/// Hard upper bound on HTTP page requests issued for a single paginated crawl
/// (including `TooLarge` retries and speculative prefetches). Allows a full
/// `50_000`-item library to finish even if adaptive sizing shrinks pages down
/// to ~15 items, while preventing an adversarial 1-item-per-page server from
/// causing unbounded request DoS.
pub(crate) const MAX_PAGE_REQUESTS: usize = 4_000;

/// Adaptive page-size controller shared by Jellyfin and Plex catalog crawls.
///
/// Starts at `initial` (500) and halves down to `1` whenever a page exceeds the
/// 8 MiB response cap (`AdapterError::TooLarge`). After four consecutive full
/// pages that stay under a quarter of the cap (`<= 2 MiB`), it cautiously
/// doubles back up so a single outlier item does not trap the rest of a large
/// library at tiny page sizes; if growing back up hits `TooLarge` repeatedly,
/// the ceiling locks below the failing size to prevent oscillation.
#[derive(Debug, Clone)]
pub(crate) struct AdaptivePageSizer {
    current: usize,
    ceiling: usize,
    min_limit_seen: usize,
    grow_threshold_bytes: usize,
    small_streak: usize,
    reverts: u8,
    in_shrink_cascade: bool,
}

impl AdaptivePageSizer {
    const GROW_STREAK_REQUIRED: usize = 4;
    const MAX_GROWTH_REVERTS: u8 = 2;

    pub(crate) fn new(initial: usize, max_api_bytes: usize) -> Self {
        let initial = initial.max(1);
        Self {
            current: initial,
            ceiling: initial,
            min_limit_seen: initial,
            grow_threshold_bytes: max_api_bytes / 4,
            small_streak: 0,
            reverts: 0,
            in_shrink_cascade: false,
        }
    }

    pub(crate) fn limit(&self) -> usize {
        self.current
    }

    /// Shrink the page size after an `AdapterError::TooLarge`.
    /// Returns `None` when already at `1` item per page (cannot shrink further).
    pub(crate) fn on_too_large(&mut self) -> Option<usize> {
        if self.current <= 1 {
            return None;
        }
        let failed = self.current;
        let next = (failed / 2).max(1);
        if !self.in_shrink_cascade && failed > self.min_limit_seen {
            self.reverts = self.reverts.saturating_add(1);
            if self.reverts >= Self::MAX_GROWTH_REVERTS {
                self.ceiling = self.ceiling.min(next);
            }
        }
        self.in_shrink_cascade = true;
        self.min_limit_seen = self.min_limit_seen.min(next);
        self.current = next;
        self.small_streak = 0;
        Some(next)
    }

    /// Record a successful page response (`got` items in `body_bytes`).
    /// Returns `true` if `limit()` grew so callers can reset speculative offsets.
    pub(crate) fn on_success(&mut self, got: usize, body_bytes: usize) -> bool {
        self.in_shrink_cascade = false;
        if got >= self.current
            && self.current < self.ceiling
            && body_bytes <= self.grow_threshold_bytes
        {
            self.small_streak += 1;
            if self.small_streak >= Self::GROW_STREAK_REQUIRED {
                self.small_streak = 0;
                let grown = self.current.saturating_mul(2).min(self.ceiling);
                if grown > self.current {
                    self.current = grown;
                    return true;
                }
            }
        } else {
            self.small_streak = 0;
        }
        false
    }
}

const UID_KEY_FILE: &str = "adapter-uid.key";
const ADAPTER_CANDIDATE_PREFIX: &str = "adapter:";

/// Maximum character length accepted for imported content ratings.
const MAX_CERTIFICATION_CHARS: usize = 32;

/// Normalize a raw upstream content rating / certification string.
pub(crate) fn sanitize_certification(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if velvet_db::is_placeholder_certification(trimmed)
        || trimmed.chars().count() > MAX_CERTIFICATION_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Views can disagree about the same upstream item. A known rating wins
/// over an unknown label, and a stricter rating wins in either order.
fn merge_certification(current: &mut Option<String>, incoming: Option<String>) {
    use crate::parental::normalize_certification;
    if current.is_none()
        || incoming.as_deref().and_then(normalize_certification)
            > current.as_deref().and_then(normalize_certification)
    {
        *current = incoming;
    }
}

#[test]
fn duplicate_view_ratings_keep_the_strictest_in_either_order() {
    for (first, second) in [("R", "PG"), ("PG", "R"), ("R", "US:NR"), ("Unknown", "R")] {
        let mut stored = sanitize_certification(first);
        merge_certification(&mut stored, sanitize_certification(second));
        assert_eq!(stored.as_deref(), Some("R"));
    }
}

/// Normalized server probe metadata returned by Jellyfin, Plex, and WebDAV probes.
#[derive(Debug, Clone)]
pub struct AdapterProbeResult {
    pub server_id: Option<String>,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub resolved_user_id: Option<String>,
    pub libraries: Vec<String>,
    pub library_entries: Vec<AdapterLibraryEntry>,
    /// Keys of the libraries that hold home videos or clips, not films or shows.
    pub video_libraries: Vec<String>,
    pub lan: bool,
}

#[derive(Debug, Clone)]
pub struct RawWatchObservation {
    pub position_secs: f64,
    pub duration_secs: Option<f64>,
    pub watched: bool,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct RawAdapterVariant {
    pub locator_kind: String,
    pub locator_value: String,
    pub filename: String,
    pub container: Option<String>,
    pub size_bytes: u64,
    pub duration_ms: Option<i64>,
    pub bitrate_bps: Option<i64>,
    pub revision: String,
    pub facts: Option<velvet_db::ReleaseFactsRow>,
    pub sidecars: Vec<AdapterSidecar>,
}

#[derive(Debug, Clone)]
pub struct RawAdapterItem {
    pub upstream_id: String,
    pub parent_upstream_id: Option<String>,
    pub media_kind: MediaKind,
    pub title: String,
    pub year: Option<i64>,
    pub overview: String,
    pub genres: Vec<String>,
    pub runtime_mins: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i64>,
    pub units: Vec<AdapterUnit>,
    pub variants: Vec<RawAdapterVariant>,
    pub has_poster: bool,
    pub has_backdrop: bool,
    pub has_logo: bool,
    pub poster_has_title: bool,
    pub art_tag: Option<String>,
    pub date_added: Option<String>,
    pub watch: Option<RawWatchObservation>,
    pub certification: Option<String>,
    pub library_keys: Vec<String>,
    /// Only in libraries of home videos or clips: never looked up as a film.
    pub video: bool,
    /// What it is in each library of home videos or clips.
    pub videos: Vec<AdapterVideo>,
}

impl RawAdapterItem {
    /// Add what another library says about the same item. Each keeps its own
    /// word, whichever was read first: a film stays one in Movies, and a home
    /// video stays in its folder.
    fn merge(&mut self, mut other: Self) {
        if self.video && !other.video {
            std::mem::swap(self, &mut other);
        }
        merge_certification(&mut self.certification, other.certification);
        for key in other.library_keys {
            if !self.library_keys.contains(&key) {
                self.library_keys.push(key);
            }
        }
        for video in other.videos {
            if !self.videos.iter().any(|v| v.library == video.library) {
                self.videos.push(video);
            }
        }
    }

    /// The `media_kind` of its inventory row.
    pub fn stored_kind(&self) -> &'static str {
        if self.video {
            velvet_db::local::VIDEO_KIND
        } else {
            self.media_kind.as_str()
        }
    }
}

/// Object-safe protocol trait implemented by Jellyfin, Plex, and WebDAV adapters.
pub trait MediaAdapter: Send + Sync {
    fn kind(&self) -> AdapterKind;

    fn probe<'a>(
        &'a self,
        http: &'a AdapterHttp,
        secret: &'a AdapterSecret,
        device_id: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<AdapterProbeResult, AdapterError>>;

    fn build_media_request(
        &self,
        secret: &AdapterSecret,
        device_id: &str,
        source: &AdapterSource,
        range_header: Option<String>,
    ) -> Result<AdapterRequest, AdapterError>;
}

pub struct JellyfinAdapter;
pub struct PlexAdapter;
pub struct WebdavAdapter;

impl MediaAdapter for JellyfinAdapter {
    fn kind(&self) -> AdapterKind {
        AdapterKind::Jellyfin
    }

    fn probe<'a>(
        &'a self,
        http: &'a AdapterHttp,
        secret: &'a AdapterSecret,
        device_id: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<AdapterProbeResult, AdapterError>> {
        Box::pin(jellyfin::probe(http, secret, device_id))
    }

    fn build_media_request(
        &self,
        secret: &AdapterSecret,
        device_id: &str,
        source: &AdapterSource,
        range_header: Option<String>,
    ) -> Result<AdapterRequest, AdapterError> {
        jellyfin::build_media_request(secret, device_id, source, range_header)
    }
}

impl MediaAdapter for PlexAdapter {
    fn kind(&self) -> AdapterKind {
        AdapterKind::Plex
    }

    fn probe<'a>(
        &'a self,
        http: &'a AdapterHttp,
        secret: &'a AdapterSecret,
        device_id: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<AdapterProbeResult, AdapterError>> {
        Box::pin(plex::probe(http, secret, device_id))
    }

    fn build_media_request(
        &self,
        secret: &AdapterSecret,
        device_id: &str,
        source: &AdapterSource,
        range_header: Option<String>,
    ) -> Result<AdapterRequest, AdapterError> {
        plex::build_media_request(secret, device_id, source, range_header)
    }
}

impl MediaAdapter for WebdavAdapter {
    fn kind(&self) -> AdapterKind {
        AdapterKind::Webdav
    }

    fn probe<'a>(
        &'a self,
        http: &'a AdapterHttp,
        secret: &'a AdapterSecret,
        _device_id: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<AdapterProbeResult, AdapterError>> {
        Box::pin(webdav::probe(http, secret))
    }

    fn build_media_request(
        &self,
        secret: &AdapterSecret,
        _device_id: &str,
        source: &AdapterSource,
        range_header: Option<String>,
    ) -> Result<AdapterRequest, AdapterError> {
        webdav::build_media_request(secret, source, range_header)
    }
}

pub fn adapter_impl(kind: AdapterKind) -> &'static dyn MediaAdapter {
    match kind {
        AdapterKind::Jellyfin => &JellyfinAdapter,
        AdapterKind::Plex => &PlexAdapter,
        AdapterKind::Webdav => &WebdavAdapter,
    }
}

fn source_name(id: &str, configured: Option<&str>, scope: Option<&AdapterScope>) -> String {
    configured
        .and_then(sanitize_label)
        .or_else(|| scope.and_then(|s| s.server_name.clone()))
        .unwrap_or_else(|| id.to_owned())
}

struct AdapterRuntime {
    /// Its `tab_libraries` are those it started with. [`Self::tabs`] has the
    /// current ones.
    secret: AdapterSecret,
    tabs: RwLock<Vec<String>>,
    fingerprint: [u8; 32],
    scope_key: String,
    generation: AtomicU64,
    /// Last committed playable inventory for this particular server scope.
    inventory: Mutex<Option<Arc<sync::Snapshot>>>,
    /// An otherwise empty picker can offer the previous snapshot after a
    /// catalog-only failure. Never survives a new server/account runtime.
    manual_retry: Mutex<sync::ManualRetry>,
    /// The generation and time of the last successful sync.
    synced: Mutex<Option<(u64, tokio::time::Instant)>>,
}

impl AdapterRuntime {
    fn retry(&self) -> std::sync::MutexGuard<'_, sync::ManualRetry> {
        self.manual_retry.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn can_retry(&self) -> bool {
        self.retry().available
    }

    /// The server ID precedes the Jellyfin user, views and catalog pages.
    /// Withdraw a mismatched copy as soon as each fact arrives, even if the
    /// caller is cancelled while waiting for the very next response. `seen`
    /// hears which server answered, or that it didn't say.
    async fn probe_current(
        &self,
        http: &AdapterHttp,
        device_id: &str,
        generation: u64,
        trigger: sync::Trigger,
        seen: impl Fn(Option<&str>),
    ) -> Result<AdapterProbeResult, AdapterError> {
        // A diagnostic can overlap a successful sync without changing the
        // configuration generation. Its reply belongs to the old snapshot.
        let snapshot = self.retry().published.clone();
        let current = || {
            let retry = self.retry();
            (self.generation.load(Ordering::Acquire) == generation
                && Arc::ptr_eq(snapshot.as_ref()?, retry.published.as_ref()?))
            .then_some(retry)
        };
        let observe = |server: Option<&str>, user: Option<&str>| {
            seen(server);
            if let Some(mut retry) = current() {
                retry.observe(server, user);
            }
        };
        let result = match self.secret.kind {
            AdapterKind::Jellyfin => {
                jellyfin::probe_observed(http, &self.secret, device_id, observe).await
            }
            AdapterKind::Plex => plex::probe_observed(http, &self.secret, device_id, observe).await,
            AdapterKind::Webdav => webdav::probe(http, &self.secret).await,
        };
        let unasked = trigger == sync::Trigger::Background;
        if result
            .as_ref()
            .is_err_and(|e| !(unasked && e.is_transient()))
            && let Some(mut retry) = current()
        {
            retry.verify(None);
        }
        result
    }

    fn verify_retry(&self, generation: u64, identity: Option<&sync::CatalogIdentity>) {
        let mut retry = self.retry();
        if self.generation.load(Ordering::Acquire) == generation {
            retry.verify(identity);
        }
    }
}

/// Brain-owned registry, ticket issuer, HTTP transport, sync coordinator, and
/// non-blocking scrobble dispatcher for Jellyfin, Plex, and WebDAV adapters.
pub struct AdaptersService {
    pub(crate) byte_truth: byte_truth::ByteTruthCache,
    uid_key: hmac::Key,
    brain_id: String,
    pub(crate) relay_limits: Arc<crate::relay::RelayLimits>,
    pub http: AdapterHttp,
    pub tickets: AdapterTickets,
    next_generation: AtomicU64,
    runtimes: RwLock<BTreeMap<String, Arc<AdapterRuntime>>>,
    sync_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    /// Per-adapter cap on concurrent upstream requests issued by inventory
    /// syncs (crawl pages, PROPFINDs, artwork). Deliberately separate from the
    /// playback relay limits so a sync can never starve playback.
    sync_slots: Mutex<HashMap<String, Arc<Semaphore>>>,
    publish_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    sync_receipts: Mutex<HashMap<String, AdapterSyncReceipt>>,
    /// Per-adapter/revision WebDAV probe failure backoff (24h TTL, bounded) so
    /// failing or unparseable files cannot starve the rest of the library.
    webdav_probe_backoff: Mutex<HashMap<(String, String), Instant>>,
    /// Per-adapter rotating cursor over unprobed WebDAV files so repeated syncs
    /// make forward progress even across backoff TTL expirations.
    webdav_probe_cursor: Mutex<HashMap<String, usize>>,
    scrobble_tx: RwLock<Option<mpsc::Sender<ScrobbleEvent>>>,
}

/// Stable server/account scope fingerprint binding persisted inventory rows and
/// queued scrobbles to a specific server identity and root path.
pub(crate) fn compute_scope_key(secret: &AdapterSecret) -> String {
    let mut h = Sha256::new();
    h.update(b"velvet/adapter-scope/v1\0");
    h.update(secret.kind.as_str().as_bytes());
    h.update([0]);
    if let Ok(parsed) = url::Url::parse(secret.url.trim()) {
        h.update(parsed.scheme().to_ascii_lowercase().as_bytes());
        h.update(b"://");
        if let Some(host) = parsed.host_str() {
            h.update(host.to_ascii_lowercase().as_bytes());
        }
        h.update(b":");
        h.update(
            parsed
                .port_or_known_default()
                .unwrap_or(0)
                .to_string()
                .as_bytes(),
        );
        if secret.kind == AdapterKind::Webdav {
            h.update(parsed.path().trim_end_matches('/').as_bytes());
        }
    } else {
        h.update(secret.url.trim().as_bytes());
    }
    h.update([0]);
    if let Some(sid) = secret.server_id.as_deref() {
        h.update(sid.trim().as_bytes());
    }
    h.update([0]);
    if let Some(uid) = secret.user_id.as_deref() {
        h.update(uid.trim().as_bytes());
    }
    hex::encode(&h.finalize()[..16])
}

impl std::fmt::Debug for AdaptersService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .runtimes
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len();
        f.debug_struct("AdaptersService")
            .field("configured_adapters", &count)
            .finish_non_exhaustive()
    }
}

impl AdaptersService {
    pub fn new(
        data_dir: &Path,
        brain_id: String,
        initial: &BTreeMap<String, AdapterSecret>,
    ) -> Result<Arc<Self>> {
        let uid_key_bytes = load_or_create_uid_key(data_dir)?;
        let service = Arc::new(Self {
            byte_truth: byte_truth::ByteTruthCache::default(),
            uid_key: hmac::Key::new(hmac::HMAC_SHA256, &uid_key_bytes),
            brain_id,
            relay_limits: Arc::new(crate::relay::RelayLimits::new()),
            http: AdapterHttp::new()?,
            tickets: AdapterTickets::new()?,
            next_generation: AtomicU64::new(1),
            runtimes: RwLock::new(BTreeMap::new()),
            sync_locks: Mutex::new(HashMap::new()),
            sync_slots: Mutex::new(HashMap::new()),
            publish_locks: Mutex::new(HashMap::new()),
            sync_receipts: Mutex::new(HashMap::new()),
            webdav_probe_backoff: Mutex::new(HashMap::new()),
            webdav_probe_cursor: Mutex::new(HashMap::new()),
            scrobble_tx: RwLock::new(None),
        });
        service.replace_configs(initial);
        Ok(service)
    }

    /// Start the background scrobble worker once `VelvetDb` is available. It
    /// ends when the returned handle, which `BrainState` owns, is dropped.
    pub(crate) fn start_scrobble_worker(self: &Arc<Self>, db: VelvetDb) -> sync::ScrobbleWorker {
        let (tx, worker) = sync::spawn_scrobble_worker(Arc::downgrade(self), self.http.clone(), db);
        *self.scrobble_tx.write().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        worker
    }

    fn alloc_generation(&self) -> u64 {
        self.next_generation.fetch_add(1, Ordering::AcqRel)
    }

    fn purge_webdav_backoff(&self, adapter_id: &str) {
        self.webdav_probe_backoff
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(id, _), _| id != adapter_id);
        self.webdav_probe_cursor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(adapter_id);
    }

    /// Update active runtime map on startup or `secrets.toml` reload.
    /// Allocates strictly monotonic process-wide generations so removing and
    /// re-adding an adapter ID can never resurrect old tickets.
    /// Returns adapter IDs that were removed or changed server/account scope.
    pub fn replace_configs(&self, configs: &BTreeMap<String, AdapterSecret>) -> Vec<String> {
        let mut map = self.runtimes.write().unwrap_or_else(|e| e.into_inner());
        let mut next = BTreeMap::new();
        let mut scope_changed = Vec::new();
        for (id, secret) in configs.iter().take(MAX_ADAPTERS) {
            let fp = secret.fingerprint();
            let scope_key = compute_scope_key(secret);
            let runtime = if let Some(existing) = map.get(id) {
                if existing.scope_key != scope_key {
                    scope_changed.push(id.clone());
                }
                if existing.fingerprint == fp {
                    existing
                        .tabs
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone_from(&secret.tab_libraries);
                    existing.clone()
                } else {
                    self.byte_truth.purge_adapter(id);
                    self.purge_webdav_backoff(id);
                    Arc::new(AdapterRuntime {
                        secret: secret.clone(),
                        tabs: RwLock::new(secret.tab_libraries.clone()),
                        fingerprint: fp,
                        scope_key,
                        generation: AtomicU64::new(self.alloc_generation()),
                        inventory: Mutex::default(),
                        manual_retry: Mutex::default(),
                        synced: Mutex::default(),
                    })
                }
            } else {
                Arc::new(AdapterRuntime {
                    secret: secret.clone(),
                    tabs: RwLock::new(secret.tab_libraries.clone()),
                    fingerprint: fp,
                    scope_key,
                    generation: AtomicU64::new(self.alloc_generation()),
                    inventory: Mutex::default(),
                    manual_retry: Mutex::default(),
                    synced: Mutex::default(),
                })
            };
            next.insert(id.clone(), runtime);
        }
        for old_id in map.keys() {
            if !next.contains_key(old_id) {
                self.byte_truth.purge_adapter(old_id);
                self.purge_webdav_backoff(old_id);
                scope_changed.push(old_id.clone());
            }
        }
        *map = next;
        scope_changed
    }

    pub fn expected_scope_keys(&self) -> HashMap<String, String> {
        self.runtimes
            .read()
            .unwrap()
            .iter()
            .map(|(id, rt)| (id.clone(), rt.scope_key.clone()))
            .collect()
    }

    pub fn enabled_adapter_ids(&self) -> Vec<String> {
        self.runtimes
            .read()
            .unwrap()
            .iter()
            .filter(|(_, rt)| rt.secret.enabled && rt.secret.problem.is_none())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// What each of `ids` is called in settings, in order.
    pub(crate) async fn source_names(&self, db: &VelvetDb, ids: &[String]) -> Result<Vec<String>> {
        let scopes = db.adapter_scopes().await?;
        Ok(ids
            .iter()
            .map(|id| {
                let secret = self.configured(id);
                let scope = scopes.iter().find(|scope| scope.adapter_id == *id);
                source_name(id, secret.and_then(|s| s.name).as_deref(), scope)
            })
            .collect())
    }

    /// A failed sync retains the catalog for recovery. Only an available
    /// scope belonging to the current server/account can offer a file.
    fn available_runtime(&self, scope: &AdapterScope) -> Option<Arc<AdapterRuntime>> {
        let runtime = self.enabled_runtime(&scope.adapter_id)?;
        (scope.status == "ok" && scope.scope_key == runtime.scope_key).then_some(runtime)
    }

    fn retry_runtime(&self, scope: &AdapterScope) -> Option<Arc<AdapterRuntime>> {
        let runtime = self.enabled_runtime(&scope.adapter_id)?;
        (matches!(scope.status.as_str(), "invalid" | "unreachable")
            && scope.scope_key == runtime.scope_key
            && scope.last_sync_at.is_some()
            && runtime.can_retry())
        .then_some(runtime)
    }

    pub(crate) async fn available_inventory(
        &self,
        db: &VelvetDb,
    ) -> Result<HashMap<String, AdapterKind>> {
        if !self.has_enabled_adapters() {
            return Ok(HashMap::new());
        }
        Ok(db
            .adapter_scopes()
            .await?
            .into_iter()
            .filter_map(|scope| {
                let runtime = self.available_runtime(&scope)?;
                Some((scope.adapter_id, runtime.secret.kind))
            })
            .collect())
    }

    pub fn has_enabled_adapters(&self) -> bool {
        self.runtimes
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|rt| {
                rt.secret.enabled
                    && rt.secret.problem.is_none()
                    && AdapterUrl::parse(&rt.secret.url, rt.secret.scope()).is_ok()
            })
    }

    fn configured_runtime(&self, id: &str) -> Option<Arc<AdapterRuntime>> {
        self.runtimes.read().unwrap().get(id).cloned()
    }

    pub fn configured(&self, id: &str) -> Option<AdapterSecret> {
        self.configured_runtime(id).map(|rt| AdapterSecret {
            tab_libraries: rt.tabs.read().unwrap_or_else(|e| e.into_inner()).clone(),
            ..rt.secret.clone()
        })
    }

    fn enabled_runtime(&self, id: &str) -> Option<Arc<AdapterRuntime>> {
        let map = self.runtimes.read().unwrap_or_else(|e| e.into_inner());
        let rt = map.get(id)?;
        if !rt.secret.enabled || rt.secret.problem.is_some() {
            return None;
        }
        Some(rt.clone())
    }

    pub fn active_runtime(&self, id: &str) -> Option<(AdapterSecret, u64)> {
        let rt = self.enabled_runtime(id)?;
        Some((rt.secret.clone(), rt.generation.load(Ordering::Acquire)))
    }

    /// Identifies a configuration, credentials included, without revealing it.
    fn config_mark(&self, runtime: &AdapterRuntime) -> String {
        hex::encode(hmac::sign(&self.uid_key, &runtime.fingerprint))
    }

    /// When this generation of the configuration last synced successfully.
    fn synced_at(&self, id: &str, generation: u64) -> Option<tokio::time::Instant> {
        let runtime = self.enabled_runtime(id)?;
        let synced = *runtime.synced.lock().unwrap_or_else(|e| e.into_inner());
        synced.filter(|(g, _)| *g == generation).map(|(_, at)| at)
    }

    pub fn is_generation_live(&self, id: &str, expected: u64) -> bool {
        self.active_runtime(id).is_some_and(|(_, g)| g == expected)
    }

    pub fn publish_lock(&self, adapter_id: &str) -> Arc<AsyncMutex<()>> {
        let mut map = self.publish_locks.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(adapter_id.to_owned())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    pub fn bump_generation(&self, id: &str) {
        if let Some(rt) = self
            .runtimes
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
        {
            rt.generation
                .store(self.alloc_generation(), Ordering::Release);
            self.byte_truth.purge_adapter(id);
        }
    }

    pub fn device_id_for(&self, adapter_id: &str) -> String {
        let mut msg = Vec::with_capacity(self.brain_id.len() + adapter_id.len() + 24);
        msg.extend_from_slice(b"velvet/adapter-device/v1\0");
        msg.extend_from_slice(self.brain_id.as_bytes());
        msg.push(0);
        msg.extend_from_slice(adapter_id.as_bytes());
        let tag = hmac::sign(&self.uid_key, &msg);
        hex::encode(&tag.as_ref()[..16])
    }

    pub fn mint_item_uid(&self, adapter_id: &str, upstream_key: &str) -> String {
        let mut msg = Vec::with_capacity(32 + adapter_id.len() + upstream_key.len());
        msg.extend_from_slice(b"velvet/adapter-uid/v1\0");
        msg.extend_from_slice(adapter_id.as_bytes());
        msg.push(0);
        msg.extend_from_slice(upstream_key.as_bytes());
        let tag = hmac::sign(&self.uid_key, &msg);
        format!("{adapter_id}.{}", hex::encode(&tag.as_ref()[..16]))
    }

    pub fn mint_variant_uid(
        &self,
        adapter_id: &str,
        locator_kind: &str,
        locator_value: &str,
    ) -> String {
        let mut msg =
            Vec::with_capacity(36 + adapter_id.len() + locator_kind.len() + locator_value.len());
        msg.extend_from_slice(b"velvet/adapter-variant/v1\0");
        msg.extend_from_slice(adapter_id.as_bytes());
        msg.push(0);
        msg.extend_from_slice(locator_kind.as_bytes());
        msg.push(0);
        msg.extend_from_slice(locator_value.as_bytes());
        let tag = hmac::sign(&self.uid_key, &msg);
        format!("{adapter_id}.{}", hex::encode(&tag.as_ref()[..16]))
    }

    /// Semaphore bounding one adapter's concurrent sync requests.
    pub(crate) fn sync_slots(&self, adapter_id: &str) -> Arc<Semaphore> {
        let mut slots = self.sync_slots.lock().unwrap_or_else(|e| e.into_inner());
        slots
            .entry(adapter_id.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(MAX_SYNC_REQUESTS_PER_ADAPTER)))
            .clone()
    }

    pub(crate) fn sync_lock(&self, adapter_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.sync_locks.lock().unwrap_or_else(|e| e.into_inner());
        locks
            .entry(adapter_id.to_owned())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    pub(crate) fn set_sync_receipt(&self, receipt: AdapterSyncReceipt) {
        self.sync_receipts
            .lock()
            .unwrap()
            .insert(receipt.id.clone(), receipt);
    }

    pub fn sync_receipt(&self, adapter_id: &str) -> Option<AdapterSyncReceipt> {
        self.sync_receipts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(adapter_id)
            .cloned()
    }

    /// Non-blocking enqueue for outbound watch-state scrobble (drops on full queue, never blocks).
    pub fn enqueue_scrobble(&self, event: ScrobbleEvent) {
        if let Some(tx) = self
            .scrobble_tx
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = tx.try_send(event);
        }
    }

    pub async fn load_source(
        &self,
        db: &VelvetDb,
        variant_uid: &str,
    ) -> Result<Option<Arc<AdapterSource>>> {
        self.load_selection(db, variant_uid, false).await
    }

    pub(crate) async fn load_selection(
        &self,
        db: &VelvetDb,
        variant_uid: &str,
        manual: bool,
    ) -> Result<Option<Arc<AdapterSource>>> {
        let Some(row) = db.adapter_variant(variant_uid).await? else {
            return Ok(None);
        };
        // A remembered candidate can outlive the resolve cache.
        let Some(runtime) = db
            .adapter_scope(&row.variant.adapter_id)
            .await?
            .and_then(|scope| {
                self.available_runtime(&scope).or_else(|| {
                    if manual {
                        self.retry_runtime(&scope)
                    } else {
                        None
                    }
                })
            })
        else {
            return Ok(None);
        };
        if row.item.adapter_id != row.variant.adapter_id {
            return Ok(None);
        }
        Ok(Some(Arc::new(AdapterSource {
            adapter_id: row.variant.adapter_id,
            kind: runtime.secret.kind,
            variant_uid: row.variant.variant_uid,
            item_uid: row.item.item_uid,
            upstream_id: row.item.upstream_id,
            locator_kind: row.variant.locator_kind,
            locator_value: row.variant.locator_value,
            filename: row.variant.filename,
            container: row.variant.container,
            size_bytes: row.variant.size_bytes.max(0) as u64,
            revision: row.variant.revision,
            facts_hash: row.variant.facts_hash,
            generation: runtime.generation.load(Ordering::Acquire),
        })))
    }

    /// Display-safe view of all configured adapters (merged with DB sync scope stats).
    pub async fn describe_all(&self, db: &VelvetDb, probe: bool) -> Vec<AdapterInfo> {
        let entries: Vec<_> = self
            .runtimes
            .read()
            .unwrap()
            .iter()
            .map(|(id, rt)| {
                (
                    id.clone(),
                    Arc::clone(rt),
                    rt.generation.load(Ordering::Acquire),
                )
            })
            .collect();
        let scopes: HashMap<String, velvet_db::adapters::AdapterScope> = db
            .adapter_scopes()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|s| (s.adapter_id.clone(), s))
            .collect();

        let mut out = Vec::with_capacity(entries.len());
        for (id, runtime, generation) in entries {
            let secret = &runtime.secret;
            let scope = scopes.get(&id);
            let mut info = describe_one(&id, secret, scope);
            info.tab_libraries = runtime
                .tabs
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let url_valid = AdapterUrl::parse(&secret.url, secret.scope()).is_ok();
            if probe && secret.enabled && secret.problem.is_none() && url_valid {
                let device_id = self.device_id_for(&id);
                let probe = runtime
                    .probe_current(
                        &self.http,
                        &device_id,
                        generation,
                        sync::Trigger::Requested,
                        |_| {},
                    )
                    .await;
                match probe {
                    Ok(res) => {
                        if res.server_version.is_some() {
                            info.server_version = res.server_version;
                        }
                        if !res.libraries.is_empty() {
                            info.libraries = res.libraries;
                        }
                        // A live probe verifies reachability and credentials, not catalog
                        // pagination. Preserve catalog sync cap/limit problems so
                        // diagnostics doesn't hide them as `ok` or mislabel them `unreachable`.
                        if scope.is_some_and(is_catalog_sync_problem) {
                            info.status = ProviderStatus::Invalid;
                        } else {
                            info.status = ProviderStatus::Ok;
                            info.problem = None;
                        }
                    }
                    Err(err) => {
                        info.status = err.provider_status();
                        info.problem = Some(err.for_remote().to_string());
                    }
                }
            }
            out.push(info);
        }
        out
    }

    /// Build provenance badge label for a candidate from `adapter_id`, e.g.
    /// `"Jellyfin · LAN"`, `"Plex · Direct"`, `"WebDAV · LAN"`, or with server name
    /// disambiguation when multiple adapters of the same kind exist.
    pub fn provenance_label(&self, adapter_id: &str) -> Option<(String, bool)> {
        let map = self.runtimes.read().unwrap_or_else(|e| e.into_inner());
        let rt = map.get(adapter_id)?;
        let kind = rt.secret.kind;
        let same_kind_count = map
            .values()
            .filter(|other| other.secret.enabled && other.secret.kind == kind)
            .count();
        let lan = AdapterUrl::parse(&rt.secret.url, rt.secret.scope())
            .map(|u| u.is_lan_host())
            .unwrap_or(false);
        let brand = if same_kind_count > 1 {
            let label = rt
                .secret
                .name
                .as_deref()
                .and_then(sanitize_label)
                .unwrap_or_else(|| adapter_id.to_owned());
            format!("{} ({label})", kind.display_name())
        } else {
            kind.display_name().to_owned()
        };
        let badge = match (kind, lan) {
            (_, true) => format!("{brand} · LAN"),
            (AdapterKind::Webdav, false) => brand,
            (_, false) => format!("{brand} · Direct"),
        };
        Some((badge, lan))
    }

    pub async fn subtitle_tracks(
        &self,
        db: &VelvetDb,
        variant_uid: &str,
        languages: &[String],
    ) -> Result<Vec<ExternalSubtitle>> {
        let Some(adapter_id) = adapter_id_from_uid(variant_uid) else {
            return Ok(Vec::new());
        };
        let Some((secret, generation)) = self.active_runtime(adapter_id) else {
            return Ok(Vec::new());
        };
        let sidecars = db.adapter_sidecars(variant_uid).await?;
        let langs = crate::subtitles::normalize_wanted_languages(languages);
        let mut matches: Vec<_> = sidecars
            .into_iter()
            .filter(|s| s.lang.as_ref().is_none_or(|l| langs.contains(l)))
            .collect();
        matches.sort_by_key(|s| (!s.is_default, s.forced, s.sdh));
        Ok(matches
            .into_iter()
            .filter_map(|sub| {
                let idx = u16::try_from(sub.idx).ok()?;
                let language = sub.lang.clone().unwrap_or_else(|| "und".into());
                let language_name = if sub.lang.is_some() {
                    crate::subtitles::language_display_name(&language)
                } else {
                    "Unknown language"
                }
                .to_owned();
                let mut label = format!("{language_name} · {}", secret.kind.display_name());
                if sub.forced {
                    label.push_str(" · Forced");
                }
                if sub.sdh {
                    label.push_str(" · SDH");
                }
                let t = self.tickets.mint(
                    adapter_id,
                    variant_uid,
                    TicketScope::Subtitle,
                    idx,
                    generation,
                    &sub.revision,
                    proxy::VIDEO_TICKET_TTL,
                );
                Some(ExternalSubtitle {
                    id: format!("adapter:{variant_uid}:{idx}"),
                    provider: secret.kind.display_name().into(),
                    language,
                    language_name,
                    label,
                    format: sub.format.clone(),
                    mime_type: crate::subtitles::mime_for_format(&sub.format).into(),
                    url: format!("/api/v1/adapters/subs/{variant_uid}/{idx}?t={t}"),
                    hearing_impaired: sub.sdh,
                    forced: sub.forced,
                    hash_match: true,
                    sync_id: None,
                })
            })
            .collect())
    }
}

/// Build display-safe `AdapterInfo` from static `AdapterSecret` + optional persisted DB scope.
pub fn describe_one(
    id: &str,
    secret: &AdapterSecret,
    scope: Option<&velvet_db::adapters::AdapterScope>,
) -> AdapterInfo {
    let parsed_url = AdapterUrl::parse(&secret.url, secret.scope());
    let origin = parsed_url.as_ref().ok().map(AdapterUrl::origin);
    let mut problem = secret.problem.clone();
    let status = if problem.is_some() {
        ProviderStatus::Invalid
    } else if let Err(err) = &parsed_url {
        problem = Some(err.to_string());
        ProviderStatus::Invalid
    } else if !secret.enabled {
        ProviderStatus::Unchecked
    } else if let Some(sc) = scope {
        if sc.status == "ok" {
            ProviderStatus::Ok
        } else if sc.status == "invalid" {
            if problem.is_none() {
                problem = sc.last_error.clone();
            }
            ProviderStatus::Invalid
        } else if sc.status == "unreachable" || sc.status == "error" {
            if problem.is_none() {
                problem = sc.last_error.clone();
            }
            if sc.status == "error"
                && sc
                    .last_error
                    .as_deref()
                    .is_some_and(is_non_reachability_sync_error)
            {
                ProviderStatus::Invalid
            } else {
                ProviderStatus::Unreachable
            }
        } else {
            ProviderStatus::Unchecked
        }
    } else {
        ProviderStatus::Unchecked
    };

    let name = source_name(id, secret.name.as_deref(), scope);

    AdapterInfo {
        id: id.to_owned(),
        kind: secret.kind,
        name,
        origin,
        private_network: secret.allow_private_network,
        from_env: secret.from_env,
        managed_on_host: secret.managed_on_host(),
        enabled: secret.enabled,
        sync_watch_state: secret.sync_watch_state,
        import_watch_state: secret.import_watch_state,
        signed_in: secret.signed_in(),
        timeout_ms: adapter_timeout_ms(secret.timeout_ms),
        status,
        problem,
        item_count: scope.map(|s| s.item_count.max(0) as u64),
        matched_count: scope.map(|s| s.matched_count.max(0) as u64),
        last_sync_at: scope.and_then(|s| s.last_sync_at.clone()),
        server_version: scope.and_then(|s| s.server_version.clone()),
        libraries: scope
            .map(|s| s.libraries.clone())
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| secret.libraries.clone()),
        library_entries: scope.map(|s| s.library_entries.clone()).unwrap_or_default(),
        tab_libraries: secret.tab_libraries.clone(),
    }
}

pub fn describe_adapters(configs: &BTreeMap<String, AdapterSecret>) -> Vec<AdapterInfo> {
    configs
        .iter()
        .map(|(id, secret)| describe_one(id, secret, None))
        .collect()
}

pub(crate) fn adapter_id_from_uid(uid: &str) -> Option<&str> {
    let (adapter_id, hex_part) = uid.split_once('.')?;
    if !valid_adapter_id(adapter_id) || hex_part.len() != 32 {
        return None;
    }
    if !hex_part
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    Some(adapter_id)
}

pub(crate) fn parse_adapter_media_id(media_id: &str) -> Option<&str> {
    let uid = media_id.strip_prefix(ADAPTER_CANDIDATE_PREFIX)?;
    adapter_id_from_uid(uid).map(|_| uid)
}

pub(crate) fn variant_uid_from_candidate_id(id: &str) -> Option<&str> {
    let uid = id.strip_prefix(ADAPTER_CANDIDATE_PREFIX)?;
    adapter_id_from_uid(uid).map(|_| uid)
}

pub(crate) fn is_candidate(candidate: &StreamCandidate) -> bool {
    variant_uid_from_candidate_id(&candidate.id).is_some()
        && candidate
            .info_hash
            .as_deref()
            .is_some_and(|h| h.starts_with("adp:"))
        && candidate.file_idx == Some(0)
        && candidate.direct_url.is_none()
}

pub(crate) fn variant_facts_hash(variant_uid: &str, revision: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"velvet/adapter-facts/v1\0");
    h.update(variant_uid.as_bytes());
    h.update([0]);
    h.update(revision.as_bytes());
    let digest = h.finalize();
    format!("adp:{}", hex::encode(&digest[..8]))
}

pub(crate) fn build_media_request(
    secret: &AdapterSecret,
    source: &AdapterSource,
    range_header: Option<String>,
) -> Result<AdapterRequest, AdapterError> {
    let device_id = fallback_device_id(&source.adapter_id);
    adapter_impl(secret.kind).build_media_request(secret, &device_id, source, range_header)
}

pub(crate) fn build_subtitle_request(
    secret: &AdapterSecret,
    locator_value: &str,
) -> Result<AdapterRequest, AdapterError> {
    match secret.kind {
        AdapterKind::Webdav => webdav::build_subtitle_request(secret, locator_value),
        _ => Err(AdapterError::Unsupported("adapter sidecar subtitles")),
    }
}

fn fallback_device_id(seed: &str) -> String {
    let digest = Sha256::digest(format!("velvet-brain-{seed}").as_bytes());
    hex::encode(&digest[..12])
}

fn load_or_create_uid_key(data_dir: &Path) -> Result<[u8; 32]> {
    let path = data_dir.join(UID_KEY_FILE);
    if let Ok(bytes) = std::fs::read(&path)
        && bytes.len() == 32
    {
        crate::config::ensure_private_file(&path);
        let mut key = [0u8; 32];
        key.copy_from_slice(&bytes);
        return Ok(key);
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|err| anyhow!("generate adapter uid key: {err}"))?;
    crate::config::write_atomic(&path, &key, false)?;
    Ok(key)
}

/// Merge adapter-indexed search cards without duplicating canonical TMDb/work cards.
pub(crate) fn merge_search_card(target: &mut Vec<MediaItem>, adp: MediaItem) {
    let duplicate = target.iter_mut().find(|existing| {
        existing.id == adp.id
            || (existing.work_id.is_some() && existing.work_id == adp.work_id)
            || (existing.ids.tmdb.is_some()
                && existing.ids.tmdb == adp.ids.tmdb
                && existing.kind == adp.kind)
            || (existing.ids.imdb.is_some() && existing.ids.imdb == adp.ids.imdb)
    });
    if let Some(existing) = duplicate {
        // Canonical card wins; absorb adapter artwork only where missing.
        if existing.poster_path.is_none() {
            existing.poster_path = adp.poster_path;
        }
        if existing.backdrop_path.is_none() {
            existing.backdrop_path = adp.backdrop_path;
        }
        if existing.landscape_path.is_none() {
            existing.landscape_path = adp.landscape_path;
        }
        if existing.clearlogo_path.is_none() {
            existing.clearlogo_path = adp.clearlogo_path;
        }
        merge_certification(&mut existing.certification, adp.certification);
    } else {
        target.push(adp);
    }
}

pub(crate) fn media_item_from_adapter(item: &AdapterItem, palette: AdaptivePalette) -> MediaItem {
    let kind = MediaKind::parse(&item.media_kind).unwrap_or(MediaKind::Movie);
    MediaItem {
        id: sync::canonical_media_id(item),
        ids: ExternalIds {
            tmdb: item.tmdb_id.and_then(|id| u64::try_from(id).ok()),
            imdb: item.imdb_id.clone(),
            trakt: None,
        },
        kind,
        title: item.title.clone(),
        year: item.year.and_then(|y| u16::try_from(y).ok()),
        premiered: None,
        overview: item.overview.clone(),
        rating: None,
        rating_source: None,
        mdblist_score: None,
        runtime_mins: item.runtime_mins.and_then(|m| u16::try_from(m).ok()),
        certification: item.certification.clone(),
        director: None,
        genres: item.genres.clone(),
        poster_path: item.poster_path.clone(),
        landscape_path: item.landscape_path.clone(),
        backdrop_path: item.backdrop_path.clone(),
        clearlogo_path: item.clearlogo_path.clone(),
        trailer_youtube_key: None,
        original_language: None,
        palette,
        progress: None,
        up_next: None,
        work_id: item.work_id,
        airing: None,
        poster_has_title: item.poster_has_title,
        backdrop_is_composed: false,
        connections: Vec::new(),
        run: None,
        print_ready: None,
        owned: None,
        ended: None,
        saved: false,
        watched: false,
    }
}

fn candidate_from_row(row: &AdapterCandidateRow, kind: AdapterKind) -> StreamCandidate {
    let name = &row.variant.filename;
    StreamCandidate {
        id: format!("{ADAPTER_CANDIDATE_PREFIX}{}", row.variant.variant_uid),
        provider: kind.display_name().into(),
        debrid_provider: None,
        raw_title: name.clone(),
        filename: Some(name.clone()),
        info_hash: Some(row.variant.facts_hash.clone()),
        file_idx: Some(0),
        direct_url: None,
        size_bytes: row.variant.size_bytes.max(0) as u64,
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

impl BrainState {
    /// Resolve matching adapter candidates for `POST /api/v1/streams/resolve` (index-only, zero network).
    pub(crate) async fn adapter_candidates(
        &self,
        req: &StreamResolveRequest,
    ) -> Result<Vec<StreamCandidate>> {
        self.candidates_from_inventory(req, false).await
    }

    /// Only for an otherwise empty interactive picker, after automatic
    /// selection and all retry plans have finished.
    pub(crate) async fn retained_adapter_candidates(
        &self,
        req: &StreamResolveRequest,
    ) -> Result<Vec<StreamCandidate>> {
        if !self
            .adapters
            .runtimes
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|rt| rt.can_retry())
        {
            return Ok(Vec::new());
        }
        self.candidates_from_inventory(req, true).await
    }

    async fn candidates_from_inventory(
        &self,
        req: &StreamResolveRequest,
        retained: bool,
    ) -> Result<Vec<StreamCandidate>> {
        if !self.adapters.has_enabled_adapters() || crate::local::file_id(&req.media_id).is_some() {
            return Ok(Vec::new());
        }
        let rows = if let Some(item_uid) = parse_adapter_media_id(&req.media_id) {
            self.db.adapter_candidates_for_item(item_uid).await?
        } else {
            let Some(lookup) = crate::local::OwnedLookup::load(self, req).await? else {
                return Ok(Vec::new());
            };
            lookup.adapter_rows(self, req.kind).await?
        };
        let active = if retained {
            self.db
                .adapter_scopes()
                .await?
                .into_iter()
                .filter_map(|scope| {
                    let runtime = self.adapters.retry_runtime(&scope)?;
                    Some((scope.adapter_id, runtime.secret.kind))
                })
                .collect()
        } else {
            self.adapters.available_inventory(&self.db).await?
        };
        Ok(rows
            .iter()
            .filter(|row| row.item.adapter_id == row.variant.adapter_id)
            .filter_map(|row| {
                active.get(&row.variant.adapter_id).map(|&kind| {
                    let mut candidate = candidate_from_row(row, kind);
                    if retained {
                        candidate.veto_line =
                            Some("Library refresh failed. Try this copy manually.".into());
                    }
                    candidate
                })
            })
            .collect())
    }

    /// Search adapter inventory (index-only) and return normalized `MediaItem`s.
    pub(crate) async fn search_adapter_items(
        &self,
        query: &str,
        kind: Option<MediaKind>,
        limit: usize,
    ) -> Vec<MediaItem> {
        let enabled: std::collections::HashSet<_> =
            self.adapters.enabled_adapter_ids().into_iter().collect();
        if enabled.is_empty() || limit == 0 {
            return Vec::new();
        }
        self.db
            .visit_adapter_search(
                query,
                kind.map(MediaKind::as_str),
                Vec::new(),
                move |cards, item| {
                    if enabled.contains(&item.adapter_id) {
                        merge_search_card(
                            cards,
                            media_item_from_adapter(&item, AdaptivePalette::default()),
                        );
                    }
                    if cards.len() < limit {
                        ControlFlow::Continue(())
                    } else {
                        ControlFlow::Break(())
                    }
                },
            )
            .await
            .unwrap_or_else(|err| {
                tracing::debug!(error = %err, "adapter search failed");
                Vec::new()
            })
    }

    /// Resolve a live media detail card from enabled adapter inventory (covers both
    /// unmatched `adapter:<uid>` cards and canonical `movie:<id>`/`series:<id>` cards
    /// on adapter-only Brains without TMDb).
    pub(crate) async fn adapter_media_detail(&self, id: &str) -> Result<Option<MediaItem>> {
        if !self.adapters.has_enabled_adapters() {
            return Ok(None);
        }
        if let Some(item_uid) = parse_adapter_media_id(id) {
            let Some(item) = self.db.adapter_item(item_uid).await? else {
                return Ok(None);
            };
            if item.missing_since.is_some()
                || self.adapters.active_runtime(&item.adapter_id).is_none()
            {
                return Ok(None);
            }
            let profile = self
                .content_profile()
                .await
                .map_err(|_| anyhow!("profile unavailable"))?;
            return Ok(Some(crate::library::adapter_direct_card(&profile, &item)));
        }
        let Some((prefix, rest)) = id.split_once(':') else {
            return Ok(None);
        };
        let Some(kind) = MediaKind::parse(prefix) else {
            return Ok(None);
        };
        let Ok(tmdb_id) = rest.parse::<i64>() else {
            return Ok(None);
        };
        let enabled = self.adapters.enabled_adapter_ids();
        let Some(item) = self
            .db
            .adapter_item_by_canonical(kind.as_str(), tmdb_id, &enabled)
            .await?
        else {
            return Ok(None);
        };
        Ok(Some(media_item_from_adapter(
            &item,
            AdaptivePalette::default(),
        )))
    }
}

// ---------------------------------------------------------------------------
// Admin / Setup HTTP Routes (`/api/v1/setup/adapters*` + `/api/v1/adapters/revoke`)
// ---------------------------------------------------------------------------

pub(crate) fn admin_routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route(
            "/api/v1/setup/adapters",
            get(list_adapters).post(update_adapter),
        )
        .route("/api/v1/setup/adapters/validate", post(validate_adapter))
        .route("/api/v1/setup/adapters/{id}/sync", post(trigger_sync))
        .route("/api/v1/adapters/revoke", post(revoke_ticket))
}

async fn list_adapters(State(state): State<Arc<BrainState>>) -> Json<SetupAdaptersResponse> {
    let adapters = state.adapters.describe_all(&state.db, false).await;
    Json(SetupAdaptersResponse {
        max_adapters: MAX_ADAPTERS,
        adapters,
    })
}

fn invalid_adapter(message: impl std::fmt::Display) -> ApiError {
    coded_error(
        StatusCode::BAD_REQUEST,
        "INVALID_ADAPTER",
        message,
        Some(
            "Use an https server URL over HTTP setup. LAN servers are added on the brain host with `velvet-brain adapter add --allow-private-network`.",
        ),
    )
}

fn checked_adapter_id(raw: &str) -> Result<String, ApiError> {
    let id = raw.trim();
    if !valid_adapter_id(id) {
        return Err(invalid_adapter(
            "adapter id must be 1-32 lowercase letters, digits, or dashes",
        ));
    }
    if is_reserved_adapter_id(id) {
        return Err(invalid_adapter("adapter id is reserved; choose another id"));
    }
    Ok(id.to_owned())
}

fn is_non_reachability_sync_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("exceeded size cap")
        || lower.contains("rejected credentials")
        || lower.contains("unexpected response")
        || lower.contains("safety limit")
        || lower.contains("scan was incomplete")
        || lower.contains("identity changed")
        || lower.contains("endpoint is not a ")
        || lower.contains("unsupported adapter operation")
        || lower.contains("library was not found")
        || lower.contains("matched no views")
        || lower.contains("returned http 400")
        || lower.contains("returned http 401")
        || lower.contains("returned http 403")
        || lower.contains("returned http 404")
        || lower.contains("returned http 410")
}

/// True when the persisted scope failed for a sync-only reason that a live
/// `probe()` (identity + views check) does not re-verify.
fn is_catalog_sync_problem(scope: &velvet_db::adapters::AdapterScope) -> bool {
    let is_invalid = scope.status == "invalid"
        || (scope.status == "error"
            && scope
                .last_error
                .as_deref()
                .is_some_and(is_non_reachability_sync_error));
    if !is_invalid {
        return false;
    }
    scope.last_error.as_deref().is_some_and(|msg| {
        let lower = msg.to_ascii_lowercase();
        !(lower.contains("rejected credentials")
            || lower.contains("endpoint is not a ")
            || lower.contains("identity changed"))
    })
}

fn adapter_validation_error(err: AdapterError) -> ApiError {
    let err = err.for_remote();
    let (status, hint) = match &err {
        AdapterError::TooLarge => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "The server answered, but a response exceeded Velvet's 8 MiB safety cap even at 1 item per page. Check for unusually large item metadata on the media server.",
        ),
        AdapterError::Limit(_) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "This server hit Velvet's sync safety limits. Filter specific libraries on the adapter to keep syncs bounded.",
        ),
        AdapterError::InvalidResponse => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "The server answered, but the response format was unexpected. Check the server version and any reverse proxy.",
        ),
        _ => match err.provider_status() {
            ProviderStatus::Unreachable => (
                StatusCode::BAD_GATEWAY,
                "Check that the media server is online and reachable from the brain, then retry.",
            ),
            _ => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "Check the server URL and credentials.",
            ),
        },
    };
    coded_error(
        status,
        "VALIDATION_FAILED",
        format!("adapter check failed: {err}"),
        Some(hint),
    )
}

fn unique_adapter_id(state: &BrainState, base: &str) -> String {
    let taken = |id: &str| is_reserved_adapter_id(id) || state.adapters.configured(id).is_some();
    if !taken(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| {
            let suffix = format!("-{n}");
            let stem = base[..base.len().min(32 - suffix.len())].trim_end_matches('-');
            format!("{stem}{suffix}")
        })
        .find(|id| valid_adapter_id(id) && !taken(id))
        .expect("a free adapter suffix exists below MAX_ADAPTERS")
}

async fn update_adapter(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<SetupAdapterUpdateRequest>, JsonRejection>,
) -> Result<Json<SetupAdapterUpdateResponse>, ApiError> {
    let Json(req) =
        payload.map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid JSON request body"))?;
    let persist = req.persist;

    if req.clear {
        let id = checked_adapter_id(req.id.as_deref().unwrap_or_default())?;
        if let Some(existing) = state.adapters.configured(&id)
            && existing.managed_on_host()
        {
            return Err(coded_error(
                StatusCode::CONFLICT,
                "ADAPTER_MANAGED_ON_HOST",
                "this adapter is managed on the brain host",
                Some(
                    "Edit secrets.toml or VELVET_ADAPTER_* on the brain host, or run `velvet-brain adapter remove`.",
                ),
            ));
        }
        let state_for_write = state.clone();
        let id_for_write = id.clone();
        let existed = tokio::task::spawn_blocking(move || {
            state_for_write.remove_adapter_entry(&id_for_write, persist, true)
        })
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "could not remove adapter"))?
        .map_err(|err| {
            if err.to_string().contains("managed on host") {
                coded_error(
                    StatusCode::CONFLICT,
                    "ADAPTER_MANAGED_ON_HOST",
                    "this adapter is managed on the brain host",
                    Some("Edit secrets.toml or VELVET_ADAPTER_* on the brain host, or run `velvet-brain adapter remove`."),
                )
            } else {
                api_error(StatusCode::INTERNAL_SERVER_ERROR, "could not remove adapter")
            }
        })?;
        if !existed {
            return Err(coded_error(
                StatusCode::NOT_FOUND,
                "ADAPTER_NOT_FOUND",
                "no adapter has this id",
                Some("See GET /api/v1/setup/adapters for configured adapters."),
            ));
        }
        let pub_lock = state.adapters.publish_lock(&id);
        let _pub_guard = pub_lock.lock().await;
        let warning = match state.db.delete_adapter_inventory(&id).await {
            Ok(()) => None,
            Err(err) => {
                tracing::warn!(adapter_id = %id, error = %err, "failed to clear removed adapter inventory");
                Some("Adapter was removed, but clearing its cached inventory failed; retry or restart Brain to complete cleanup.".into())
            }
        };
        return Ok(Json(SetupAdapterUpdateResponse {
            id,
            adapter: None,
            removed: true,
            persisted: persist,
            validated: None,
            warning,
        }));
    }

    // Security invariant: HTTP setup NEVER allows allow_private_network = true.
    if req.allow_private_network == Some(true) {
        return Err(invalid_adapter(
            "private-network adapters cannot be configured over HTTP",
        ));
    }
    if let Some(ms) = req.timeout_ms
        && !(MIN_ADAPTER_TIMEOUT_MS..=MAX_ADAPTER_TIMEOUT_MS).contains(&ms)
    {
        return Err(invalid_adapter(format!(
            "timeout_ms must be between {MIN_ADAPTER_TIMEOUT_MS} and {MAX_ADAPTER_TIMEOUT_MS}"
        )));
    }

    let explicit_id = req.id.as_deref().map(checked_adapter_id).transpose()?;
    let existing = explicit_id
        .as_deref()
        .and_then(|id| state.adapters.configured(id));
    if existing
        .as_ref()
        .is_some_and(AdapterSecret::managed_on_host)
    {
        return Err(coded_error(
            StatusCode::CONFLICT,
            "ADAPTER_MANAGED_ON_HOST",
            "this adapter is managed on the brain host",
            Some(
                "Edit secrets.toml or VELVET_ADAPTER_* on the brain host, or use `velvet-brain adapter`.",
            ),
        ));
    }

    let kind = req
        .kind
        .or_else(|| existing.as_ref().map(|e| e.kind))
        .ok_or_else(|| invalid_adapter("adapter kind (jellyfin, plex, or webdav) is required"))?;
    if kind == AdapterKind::Webdav && req.sync_watch_state == Some(true) {
        return Err(invalid_adapter(
            "WebDAV adapters do not support outbound watch-state scrobble",
        ));
    }

    let url_str = match req.url.as_deref() {
        Some(raw) => {
            // Strictly Public scope over HTTP setup!
            let _ = AdapterUrl::parse(raw, NetworkScope::Public)
                .map_err(|e| invalid_adapter(e.for_remote()))?;
            raw.trim().to_owned()
        }
        None => existing
            .as_ref()
            .map(|e| e.url.clone())
            .ok_or_else(|| invalid_adapter("a new adapter needs an https URL"))?,
    };

    let mut next_secret = existing.clone().unwrap_or_else(|| AdapterSecret {
        kind,
        url: url_str.clone(),
        enabled: true,
        ..Default::default()
    });

    // Security boundary: changing server origin, protocol kind, or WebDAV root path
    // MUST NEVER forward saved credentials from the previous server to the new target.
    if let Some(prev) = existing.as_ref() {
        let origin_changed = match (
            url::Url::parse(prev.url.trim()),
            url::Url::parse(url_str.trim()),
        ) {
            (Ok(a), Ok(b)) => {
                a.scheme() != b.scheme()
                    || a.host_str() != b.host_str()
                    || a.port_or_known_default() != b.port_or_known_default()
                    || (kind == AdapterKind::Webdav
                        && a.path().trim_end_matches('/') != b.path().trim_end_matches('/'))
            }
            _ => prev.url.trim() != url_str.trim(),
        };
        let target_changed = origin_changed || prev.kind != kind;
        if target_changed {
            let has_fresh_creds = req.token.as_deref().is_some_and(|t| !t.trim().is_empty())
                || req
                    .username
                    .as_deref()
                    .is_some_and(|u| !u.trim().is_empty())
                || req.password.as_deref().is_some_and(|p| !p.is_empty());
            if !has_fresh_creds {
                return Err(coded_error(
                    StatusCode::CONFLICT,
                    "ADAPTER_REAUTH_REQUIRED",
                    "re-enter credentials when changing an adapter's server or root path",
                    Some(
                        "Provide fresh credentials in the same request, or create a new adapter entry.",
                    ),
                ));
            }
            // Drop all prior credentials and identity pins before probing the new target.
            next_secret.token = None;
            next_secret.username = None;
            next_secret.password = None;
            next_secret.user_id = None;
            next_secret.server_id = None;
        }
    }

    next_secret.kind = kind;
    next_secret.url = url_str;
    if let Some(name) = req.name.as_deref().and_then(sanitize_label) {
        next_secret.name = Some(name);
    }
    if let Some(token) = req.token {
        let t = token.trim().to_owned();
        if t.len() > 8192 || t.chars().any(char::is_control) {
            return Err(invalid_adapter("invalid token format"));
        }
        next_secret.token = (!t.is_empty()).then_some(t);
    }
    if let Some(user_id) = req.user_id {
        let u = user_id.trim().to_owned();
        if u.len() > 256 || u.chars().any(char::is_control) {
            return Err(invalid_adapter("invalid user_id format"));
        }
        next_secret.user_id = (!u.is_empty()).then_some(u);
    }
    if let Some(libs) = req.libraries {
        if libs.len() > 64 {
            return Err(invalid_adapter("too many library filters (max 64)"));
        }
        next_secret.libraries = libs
            .into_iter()
            .filter_map(|l| sanitize_label(&l))
            .collect();
    }
    if let Some(tabs) = req.tab_libraries {
        if tabs.len() > 64 {
            return Err(invalid_adapter("too many library tabs (max 64)"));
        }
        if !tabs.is_empty() && !crate::library::has_library_tabs(kind) {
            return Err(invalid_adapter(
                "only the libraries of Jellyfin and Plex can have a tab of their own",
            ));
        }
        next_secret.tab_libraries = tabs.iter().filter_map(|l| sanitize_label(l)).collect();
    }
    if let Some(sync_ws) = req.sync_watch_state {
        next_secret.sync_watch_state = sync_ws;
    }
    if let Some(import_ws) = req.import_watch_state {
        next_secret.import_watch_state = import_ws;
    }
    if let Some(ms) = req.timeout_ms {
        next_secret.timeout_ms = Some(ms);
    }
    if let Some(enabled) = req.enabled {
        next_secret.enabled = enabled;
    }

    // Handle credentials per kind: Jellyfin username+password exchanges for a token and
    // NEVER persists the password! WebDAV persists username+password.
    let mut jellyfin_auth_creds = None;
    match kind {
        AdapterKind::Jellyfin => {
            if let (Some(u), Some(p)) = (req.username.as_deref(), req.password.as_deref()) {
                if u.len() > 8192
                    || p.len() > 8192
                    || u.chars().any(char::is_control)
                    || p.chars().any(char::is_control)
                {
                    return Err(invalid_adapter("invalid username or password format"));
                }
                jellyfin_auth_creds = Some((u.trim().to_owned(), p.to_owned()));
            }
            next_secret.username = None;
            next_secret.password = None;
        }
        AdapterKind::Plex => {
            next_secret.username = None;
            next_secret.password = None;
        }
        AdapterKind::Webdav => {
            if let Some(u) = req.username {
                if u.len() > 8192 || u.chars().any(char::is_control) {
                    return Err(invalid_adapter("invalid username format"));
                }
                next_secret.username = (!u.is_empty()).then_some(u);
            }
            if let Some(p) = req.password {
                if p.len() > 8192 || p.chars().any(char::is_control) {
                    return Err(invalid_adapter("invalid password format"));
                }
                next_secret.password = (!p.is_empty()).then_some(p);
            }
        }
    }

    let id = match explicit_id {
        Some(id) => id,
        None => {
            let base = next_secret
                .name
                .as_deref()
                .and_then(addon_id_from_name)
                .unwrap_or_else(|| format!("{}-server", kind.as_str()));
            unique_adapter_id(&state, &base)
        }
    };

    if let Some((user, pass)) = jellyfin_auth_creds {
        let base_url = AdapterUrl::parse(&next_secret.url, NetworkScope::Public)
            .map_err(|e| invalid_adapter(e.for_remote()))?;
        let device_id = state.adapters.device_id_for(&id);
        let timeout = Duration::from_millis(adapter_timeout_ms(next_secret.timeout_ms));
        let (token, uid, sid) = jellyfin::authenticate_by_name(
            &state.adapters.http,
            &base_url,
            NetworkScope::Public,
            &device_id,
            &user,
            &pass,
            timeout,
        )
        .await
        .map_err(adapter_validation_error)?;
        next_secret.token = Some(token);
        next_secret.user_id = Some(uid);
        next_secret.server_id = sid;
    }

    let mut validated = None;
    if req.validate {
        if !state.allow_addon_probe() {
            return Err(coded_error(
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMITED",
                "too many validation checks",
                Some("Wait a minute before checking again."),
            ));
        }
        let device_id = state.adapters.device_id_for(&id);
        let probe = adapter_impl(kind)
            .probe(&state.adapters.http, &next_secret, &device_id)
            .await
            .map_err(adapter_validation_error)?;
        if next_secret.name.is_none() {
            next_secret.name = probe.server_name;
        }
        if next_secret.server_id.is_none() {
            next_secret.server_id = probe.server_id;
        }
        if next_secret.user_id.is_none() {
            next_secret.user_id = probe.resolved_user_id;
        }
        validated = Some(true);
    }

    let state_for_write = state.clone();
    let id_for_write = id.clone();
    let secret_for_write = next_secret.clone();
    tokio::task::spawn_blocking(move || {
        state_for_write.upsert_adapter_entry(&id_for_write, secret_for_write, persist, true)
    })
    .await
    .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "could not save adapter"))?
    .map_err(|err| {
        if err.to_string().contains("managed on host") {
            coded_error(
                StatusCode::CONFLICT,
                "ADAPTER_MANAGED_ON_HOST",
                "this adapter is managed on the brain host",
                Some("Edit secrets.toml or VELVET_ADAPTER_* on the brain host, or use `velvet-brain adapter`."),
            )
        } else if err.to_string().contains("limit") {
            coded_error(
                StatusCode::CONFLICT,
                "ADAPTER_LIMIT",
                format!("at most {MAX_ADAPTERS} media-server adapters are supported"),
                Some("Remove an adapter first."),
            )
        } else {
            api_error(StatusCode::INTERNAL_SERVER_ERROR, "could not save adapter")
        }
    })?;

    if persist {
        state.persist_setup_completed_if_ready().await;
    }
    let scope = state.db.adapter_scope(&id).await.ok().flatten();
    let info = describe_one(&id, &next_secret, scope.as_ref());
    Ok(Json(SetupAdapterUpdateResponse {
        id,
        adapter: Some(info),
        removed: false,
        persisted: persist,
        validated,
        warning: None,
    }))
}

async fn validate_adapter(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<SetupAdapterValidateRequest>, JsonRejection>,
) -> Result<Json<SetupAdapterValidateResponse>, ApiError> {
    let Json(req) =
        payload.map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid JSON request body"))?;
    if !state.allow_addon_probe() {
        return Err(coded_error(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            "too many validation checks",
            Some("Wait a minute before checking again."),
        ));
    }

    let (id, probe) = match (req.id.as_deref(), req.url.as_deref()) {
        (Some(raw_id), None) => {
            let id = checked_adapter_id(raw_id)?;
            let existing = state.adapters.configured_runtime(&id).ok_or_else(|| {
                coded_error(
                    StatusCode::NOT_FOUND,
                    "ADAPTER_NOT_FOUND",
                    "no adapter has this id",
                    None,
                )
            })?;
            let device_id = state.adapters.device_id_for(&id);
            let generation = existing.generation.load(Ordering::Acquire);
            let probe = existing
                .probe_current(
                    &state.adapters.http,
                    &device_id,
                    generation,
                    sync::Trigger::Requested,
                    |_| {},
                )
                .await;
            (Some(id), probe)
        }
        (None, Some(raw_url)) => {
            let kind = req
                .kind
                .ok_or_else(|| invalid_adapter("adapter kind is required"))?;
            let _ = AdapterUrl::parse(raw_url, NetworkScope::Public)
                .map_err(|e| invalid_adapter(e.for_remote()))?;
            let secret = AdapterSecret {
                kind,
                url: raw_url.trim().to_owned(),
                token: req.token,
                username: req.username,
                password: req.password,
                user_id: req.user_id,
                ..Default::default()
            };
            let device_id = state.adapters.device_id_for("probe");
            (
                None,
                adapter_impl(kind)
                    .probe(&state.adapters.http, &secret, &device_id)
                    .await,
            )
        }
        _ => return Err(invalid_adapter("send either id or kind + url")),
    };

    match probe {
        Ok(res) => Ok(Json(SetupAdapterValidateResponse {
            id,
            valid: true,
            status: ProviderStatus::Ok,
            problem: None,
            server_name: res.server_name,
            server_version: res.server_version,
            libraries: res.libraries,
            lan: res.lan,
            warning: None,
        })),
        Err(err) => {
            let err = err.for_remote();
            Ok(Json(SetupAdapterValidateResponse {
                id,
                valid: false,
                status: err.provider_status(),
                problem: Some(err.to_string()),
                server_name: None,
                server_version: None,
                libraries: Vec::new(),
                lan: false,
                warning: None,
            }))
        }
    }
}

async fn trigger_sync(
    State(state): State<Arc<BrainState>>,
    AxumPath(raw_id): AxumPath<String>,
) -> Result<(StatusCode, Json<AdapterSyncReceipt>), ApiError> {
    let id = checked_adapter_id(&raw_id)?;
    if state.adapters.active_runtime(&id).is_none() {
        return Err(coded_error(
            StatusCode::NOT_FOUND,
            "ADAPTER_NOT_FOUND",
            "no active adapter has this id",
            None,
        ));
    }
    let receipt = sync::sync_adapter(&state, &id)
        .await
        .map_err(adapter_validation_error)?;
    Ok((StatusCode::OK, Json(receipt)))
}

#[derive(Deserialize)]
struct RevokeTicketRequest {
    uid: String,
    ticket: String,
}

async fn revoke_ticket(
    State(state): State<Arc<BrainState>>,
    Json(req): Json<RevokeTicketRequest>,
) -> StatusCode {
    let Some(adapter_id) = adapter_id_from_uid(&req.uid) else {
        return StatusCode::NOT_FOUND;
    };
    if state
        .adapters
        .tickets
        .revoke(adapter_id, &req.uid, &req.ticket)
    {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

// ---------------------------------------------------------------------------
// Shared Normalization Helpers
// ---------------------------------------------------------------------------

/// A path of a media server, which can run on another system than this one and
/// need not write its own paths the same way twice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerPath {
    /// Its names as they are shown.
    names: Vec<String>,
    /// Its names as they compare: Windows doesn't tell `C:` from `c:`.
    key: Vec<String>,
}

impl ServerPath {
    /// `None` for a path that names nothing, such as `/`.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let windows = raw.starts_with(r"\\")
            || raw.starts_with("//")
            || matches!(raw.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic());
        let names: Vec<String> = raw
            .split(['/', '\\'])
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        let key = if windows {
            names.iter().map(|name| name.to_lowercase()).collect()
        } else {
            names.clone()
        };
        (!names.is_empty()).then_some(Self { names, key })
    }

    pub(crate) fn depth(&self) -> usize {
        self.names.len()
    }

    pub(crate) fn name(&self) -> &str {
        self.names.last().map_or("", String::as_str)
    }

    /// `names` in order, the first that can be shown.
    pub(crate) fn display_name(names: &[&str]) -> String {
        names
            .iter()
            .find_map(|name| sanitize_label(name))
            .unwrap_or_else(|| "Folder".into())
    }

    /// Whether `file` is somewhere below this folder.
    pub(crate) fn holds(&self, file: &Self) -> bool {
        file.depth() > self.depth() && file.key.starts_with(&self.key)
    }

    /// The folder directly below this one that `file` is in.
    pub(crate) fn top_folder(&self, file: &Self) -> Option<Self> {
        let depth = self.depth() + 1;
        (self.holds(file) && file.depth() > depth).then(|| Self {
            names: file.names[..depth].to_vec(),
            key: file.key[..depth].to_vec(),
        })
    }

    /// The same for every way to write this path.
    pub(crate) fn id(&self) -> String {
        let mut h = Sha256::new();
        h.update(b"velvet/server-path/v1");
        for name in &self.key {
            h.update([0]);
            h.update(name.as_bytes());
        }
        hex::encode(&h.finalize()[..16])
    }
}

#[test]
fn server_paths_compare_in_either_style() {
    let parse = |raw| ServerPath::parse(raw).unwrap();
    for (root, file, folder) in [
        ("/videos/", "/videos/Italy/a.mp4", Some("Italy")),
        ("/videos", "/videos/Italy/Rome/a.mp4", Some("Italy")),
        ("/videos", "/videos/a.mp4", None),
        ("/videos", "/videos2/Italy/a.mp4", None),
        ("/videos", "/Videos/Italy/a.mp4", None),
        (r"C:\Videos\", "c:/videos/Italy/a.mp4", Some("Italy")),
        ("c:/Videos", r"C:\Videos\Italy\a.mp4", Some("Italy")),
        (r"\\nas\videos", r"\\NAS\Videos\Italy\a.mp4", Some("Italy")),
        ("//NAS/Videos", r"\\nas\videos\Italy\a.mp4", Some("Italy")),
        (r"\\nas\videos", "//NAS/Videos/Italy/a.mp4", Some("Italy")),
    ] {
        let found = parse(root).top_folder(&parse(file));
        assert_eq!(
            found.as_ref().map(ServerPath::name),
            folder,
            "{root} {file}"
        );
    }
    for nothing in ["", " ", "/", "\\", "//"] {
        assert!(ServerPath::parse(nothing).is_none(), "{nothing:?}");
    }
    assert_eq!(
        parse(r"C:\Videos\Italy\").id(),
        parse("c:/videos/italy").id()
    );
    assert_ne!(parse("/videos/Italy").id(), parse("/videos/italy").id());
    assert_ne!(parse("/a/b c").id(), parse("/a b/c").id());
}

pub(crate) fn clamp_str(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() || c == '\n' || c == '\t')
        .take(max_chars)
        .collect();
    cleaned.trim().to_owned()
}

pub(crate) fn parse_positive_i64(raw: &str) -> Option<i64> {
    raw.trim().parse::<i64>().ok().filter(|&n| n > 0)
}

pub(crate) fn normalize_container(container: Option<&str>, filename: &str) -> String {
    let raw = container
        .map(|s| s.split(',').next().unwrap_or(s).trim().to_ascii_lowercase())
        .or_else(|| {
            filename
                .rsplit_once('.')
                .map(|(_, e)| e.to_ascii_lowercase())
        })
        .unwrap_or_default();
    match raw.as_str() {
        "mkv" | "matroska" | "webm" => "mkv".into(),
        "mp4" | "m4v" | "mov" | "qt" => "mp4".into(),
        "ts" | "m2ts" | "mpegts" => "ts".into(),
        "avi" => "avi".into(),
        _ => "unknown".into(),
    }
}

pub(crate) fn normalize_video_codec(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "hevc" | "h265" | "h.265" | "x265" => Some("hevc"),
        "h264" | "h.264" | "avc" | "x264" => Some("avc"),
        "av1" | "av01" => Some("av1"),
        "vp9" => Some("vp9"),
        "mpeg2video" | "mpeg2" => Some("mpeg2"),
        "vc1" | "wvc1" => Some("vc1"),
        _ => None,
    }
}

pub(crate) fn normalize_audio_codec(codec: Option<&str>, profile: Option<&str>) -> &'static str {
    let c = codec.unwrap_or("").trim().to_ascii_lowercase();
    let p = profile.unwrap_or("").trim().to_ascii_lowercase();
    if c == "dca" || c.starts_with("dts") {
        if p.contains("hd") || p.contains("ma") || p.contains("hra") || p.contains("x") {
            return "dts_hd";
        }
        return "dts";
    }
    match c.as_str() {
        "ac3" | "ac-3" => "ac3",
        "eac3" | "ec-3" | "e-ac-3" => "eac3",
        "truehd" | "mlp" => "truehd",
        "aac" => "aac",
        "flac" => "flac",
        "opus" => "opus",
        "mp3" => "mp3",
        "vorbis" => "vorbis",
        _ if c.starts_with("pcm") => "pcm",
        _ => "other",
    }
}

pub(crate) fn normalize_sub_codec(codec: Option<&str>) -> &'static str {
    match codec.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "ass" | "ssa" => "ass",
        "subrip" | "srt" => "srt",
        "webvtt" | "vtt" => "vtt",
        "hdmv_pgs_subtitle" | "pgs" | "pgssub" => "pgs",
        "dvd_subtitle" | "vobsub" => "vobsub",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_db::adapters::AdapterScope;

    const CAP_8_MIB: usize = 8 * 1024 * 1024;
    const TWO_MIB: usize = 2 * 1024 * 1024;

    #[test]
    fn adaptive_page_sizer_halves_down_to_one_then_returns_none() {
        let mut sizer = AdaptivePageSizer::new(500, CAP_8_MIB);
        assert_eq!(sizer.limit(), 500);

        let expected = [250, 125, 62, 31, 15, 7, 3, 1];
        for next in expected {
            assert_eq!(sizer.on_too_large(), Some(next));
            assert_eq!(sizer.limit(), next);
        }
        assert_eq!(sizer.on_too_large(), None);
        assert_eq!(sizer.limit(), 1);
        // Repeated TooLarge at 1 stays None and 1.
        assert_eq!(sizer.on_too_large(), None);
        assert_eq!(sizer.limit(), 1);
    }

    #[test]
    fn adaptive_page_sizer_recovers_after_four_small_full_pages_and_short_page_resets_streak() {
        let mut sizer = AdaptivePageSizer::new(500, CAP_8_MIB);
        assert_eq!(sizer.on_too_large(), Some(250));
        assert_eq!(sizer.on_too_large(), Some(125));

        // 3 small full pages do not yet grow.
        for _ in 0..3 {
            assert!(!sizer.on_success(125, 512 * 1024));
            assert_eq!(sizer.limit(), 125);
        }

        // A short page (got < current) must NOT increment or preserve the growth streak.
        assert!(!sizer.on_success(124, 64 * 1024));
        assert_eq!(sizer.limit(), 125);

        // Need a fresh 4 consecutive small full pages now.
        for _ in 0..3 {
            assert!(!sizer.on_success(125, TWO_MIB));
            assert_eq!(sizer.limit(), 125);
        }
        // A page just above 2 MiB resets the streak as well.
        assert!(!sizer.on_success(125, TWO_MIB + 1));
        assert_eq!(sizer.limit(), 125);

        for _ in 0..3 {
            assert!(!sizer.on_success(125, TWO_MIB));
            assert_eq!(sizer.limit(), 125);
        }
        assert!(sizer.on_success(125, TWO_MIB));
        assert_eq!(sizer.limit(), 250);

        // Another 4 small full pages grow back to the initial ceiling (500).
        for _ in 0..3 {
            assert!(!sizer.on_success(250, 256 * 1024));
            assert_eq!(sizer.limit(), 250);
        }
        assert!(sizer.on_success(250, 256 * 1024));
        assert_eq!(sizer.limit(), 500);

        // Already at ceiling: never grows past 500.
        for _ in 0..8 {
            assert!(!sizer.on_success(500, 64 * 1024));
            assert_eq!(sizer.limit(), 500);
        }
    }

    #[test]
    fn adaptive_page_sizer_locks_ceiling_after_two_growth_reverts() {
        let mut sizer = AdaptivePageSizer::new(500, CAP_8_MIB);
        // Initial shrink cascade (500 -> 250 -> 125) must not count as growth reverts.
        assert_eq!(sizer.on_too_large(), Some(250));
        assert_eq!(sizer.on_too_large(), Some(125));

        // First recovery growth to 250, then revert #1 back to 125.
        for _ in 0..3 {
            assert!(!sizer.on_success(125, 256 * 1024));
        }
        assert!(sizer.on_success(125, 256 * 1024));
        assert_eq!(sizer.limit(), 250);
        assert_eq!(sizer.on_too_large(), Some(125));

        // Second recovery growth to 250, then revert #2 back to 125 -> ceiling locks at 125.
        for _ in 0..3 {
            assert!(!sizer.on_success(125, 256 * 1024));
        }
        assert!(sizer.on_success(125, 256 * 1024));
        assert_eq!(sizer.limit(), 250);
        assert_eq!(sizer.on_too_large(), Some(125));

        // Oscillation guard: subsequent small full pages never grow past locked ceiling 125.
        for _ in 0..20 {
            assert!(!sizer.on_success(125, 64 * 1024));
            assert_eq!(sizer.limit(), 125);
        }
    }

    #[test]
    fn adapter_error_provider_status_classification() {
        let invalid_cases = [
            AdapterError::TooLarge,
            AdapterError::InvalidResponse,
            AdapterError::Limit("max_items"),
            AdapterError::Unsupported("sidecar subtitles"),
            AdapterError::Unauthorized,
            AdapterError::InvalidUrl("bad url"),
            AdapterError::InvalidConfig("bad config"),
            AdapterError::NotAServer(AdapterKind::Jellyfin),
            AdapterError::ServerMismatch,
            AdapterError::Status(400),
            AdapterError::Status(401),
            AdapterError::Status(403),
            AdapterError::Status(404),
            AdapterError::Status(410),
        ];
        for err in invalid_cases {
            assert_eq!(
                err.provider_status(),
                ProviderStatus::Invalid,
                "expected Invalid for {err:?}"
            );
        }

        let unreachable_cases = [
            AdapterError::Network,
            AdapterError::Timeout,
            AdapterError::Blocked,
            AdapterError::Tls,
            AdapterError::Redirected,
            AdapterError::Status(500),
            AdapterError::Status(502),
            AdapterError::Status(503),
            AdapterError::Status(429),
        ];
        for err in unreachable_cases {
            assert_eq!(
                err.provider_status(),
                ProviderStatus::Unreachable,
                "expected Unreachable for {err:?}"
            );
        }
    }

    fn test_adapter_secret() -> AdapterSecret {
        AdapterSecret {
            kind: AdapterKind::Jellyfin,
            url: "http://127.0.0.1:8096".into(),
            name: Some("Living Room".into()),
            token: Some("tok".into()),
            allow_private_network: true,
            enabled: true,
            ..Default::default()
        }
    }

    fn test_scope(status: &str, last_error: Option<&str>) -> AdapterScope {
        AdapterScope {
            library_entries: vec![],
            adapter_id: "home-jf".into(),
            kind: "jellyfin".into(),
            server_id: Some("srv1".into()),
            server_name: Some("Living Room".into()),
            server_version: Some("10.10.3".into()),
            status: status.into(),
            last_sync_at: Some("2026-01-01T00:00:00Z".into()),
            sync_ms: Some(120),
            item_count: 10,
            matched_count: 10,
            unmatched_count: 0,
            libraries: vec!["Movies".into()],
            last_error: last_error.map(str::to_owned),
            scope_key: "scope".into(),
        }
    }

    #[test]
    fn describe_one_classifies_invalid_unreachable_and_legacy_error_rows() {
        let secret = test_adapter_secret();

        let invalid = describe_one(
            "home-jf",
            &secret,
            Some(&test_scope(
                "invalid",
                Some("adapter response exceeded size cap"),
            )),
        );
        assert_eq!(invalid.status, ProviderStatus::Invalid);
        assert_eq!(
            invalid.problem.as_deref(),
            Some("adapter response exceeded size cap")
        );

        let unreachable = describe_one(
            "home-jf",
            &secret,
            Some(&test_scope("unreachable", Some("adapter request failed"))),
        );
        assert_eq!(unreachable.status, ProviderStatus::Unreachable);
        assert_eq!(
            unreachable.problem.as_deref(),
            Some("adapter request failed")
        );

        let legacy_cap = describe_one(
            "home-jf",
            &secret,
            Some(&test_scope(
                "error",
                Some("adapter response exceeded size cap"),
            )),
        );
        assert_eq!(legacy_cap.status, ProviderStatus::Invalid);
        assert_eq!(
            legacy_cap.problem.as_deref(),
            Some("adapter response exceeded size cap")
        );

        let legacy_net = describe_one(
            "home-jf",
            &secret,
            Some(&test_scope("error", Some("adapter request failed"))),
        );
        assert_eq!(legacy_net.status, ProviderStatus::Unreachable);
        assert_eq!(
            legacy_net.problem.as_deref(),
            Some("adapter request failed")
        );
    }
}
