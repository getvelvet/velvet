//! Velvet plugin host: loads MoonBit (or any language) WebAssembly Components
//! targeting `wit/velvet-provider.wit` into Wasmtime and exposes catalog,
//! scraper, and debrid operations to the brain.
//!
//! Security model:
//! - Each call runs in a fresh `Store` with memory limits and epoch-based
//!   preemption, so a hung plugin is cancelled by its timeout.
//! - The only capability a plugin gets is `velvet:provider/http.fetch`, gated
//!   by the plugin's declared host allowlist plus SSRF guards (https only, no
//!   IP literals / local names, public-only DNS answers in production).
//! - Credentials never enter plugin memory: plugins name an `auth-slot` and
//!   the host injects the secret only for that slot's own domain and only for
//!   plugins whose *implemented world* grants the slot's role. Any echo of a
//!   secret in responses or errors is redacted before it reaches the guest.
//! - User-configured Stremio addons (whose URLs are secrets) are scraped by a
//!   host-side client ([`addons`]) next to the Wasm scrapers, so their URLs
//!   never enter plugin memory either.

mod addon_caps;
mod addon_subtitles;
mod addons;
mod bindings;
mod policy;
mod target;
mod transport;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use velvet_proto::{
    AdaptivePalette, AddonInfo, ExternalIds, MediaItem, MediaKind, OpticalAudioBadge, ParsedRelease, ProviderStatus,
    StreamCandidate,
};
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{
    Config, Engine, InstanceAllocationStrategy, PoolingAllocationConfig, Store, StoreLimits, StoreLimitsBuilder,
};

use addons::{PlaybackTickets, StremioAddon};
pub use addons::{
    AddonError, AddonSecret, AddonUrl, AddonUrlError, DEFAULT_ADDON_TIMEOUT, MAX_ADDON_TIMEOUT_MS, MAX_ADDONS,
    MIN_ADDON_TIMEOUT_MS, ManifestProbe, NetworkScope, PLAYBACK_TIMEOUT, PlaybackError, StreamSample,
    addon_id_from_name, addon_timeout, is_reserved_addon_id,
    normalize_addon_url, sanitize_label, valid_addon_id,
};
pub use addon_subtitles::{AddonSubtitle, AddonSubtitleSource, normalize_subtitle_lang};
use bindings::{catalog, debrid, scraper, wit_http, wit_types};
pub use policy::{KNOWN_SLOTS, SlotSpec, is_known_slot, looks_like_jwt, secret_for_slot};
pub use target::{AnimeIds, ScrapeTarget};
pub use transport::{
    ADDON_POLICY_REFUSAL, HttpTransport, MAX_RESPONSE_BYTES, OutboundRequest, OutboundResponse, ReqwestTransport,
};

/// Per-plugin budget for one scrape fan-out; a slow scraper never stalls playback.
pub const SCRAPE_TIMEOUT: Duration = Duration::from_secs(3);
const CATALOG_TIMEOUT: Duration = Duration::from_secs(10);
const CACHE_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(20);
const META_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FETCH_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_FETCHES_PER_CALL: u32 = 64;
const MAX_REQUEST_BODY: usize = 1024 * 1024;
const MAX_PLUGIN_MEMORY: usize = 128 * 1024 * 1024;
/// Largest `.component.wasm` file the host will compile.
pub const MAX_PLUGIN_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum number of plugins loaded from the plugin directory.
pub const MAX_PLUGINS: usize = 32;
/// Concurrent Cranelift compilations during load.
const COMPILE_CONCURRENCY: usize = 4;
/// Concurrent guest calls across all plugins.
pub const MAX_CONCURRENT_GUEST_CALLS: usize = 16;
/// Concurrent custom-addon scrapes across all resolves.
pub const MAX_CONCURRENT_ADDON_SCRAPES: usize = 8;
/// Concurrent debrid-mode addon playback resolutions.
pub const MAX_CONCURRENT_PLAYBACK_RESOLVES: usize = 4;
/// How long a resolved debrid redirect is reused for the same ticket.
const PLAYBACK_REUSE: Duration = Duration::from_secs(10 * 60);
/// Guest-returned lists (feed/search/stream results) are truncated to this.
pub const MAX_GUEST_LIST_ITEMS: usize = 500;
/// Guest-returned strings are truncated to this many bytes.
pub const MAX_GUEST_STRING_BYTES: usize = 32 * 1024;
const MAX_TABLE_ELEMENTS: usize = 10_000;
const EPOCH_TICK: Duration = Duration::from_millis(10);
/// Pooling-allocator instance slots. A store holds its slot from
/// instantiation until it is dropped, which can briefly outlive its guest-call
/// permit, and plugin loading instantiates outside the permits; 2x headroom
/// over [`MAX_CONCURRENT_GUEST_CALLS`] keeps the pool from ever being the
/// limiter (exhaustion would fail a call instead of queueing it).
const POOL_SLOTS: u32 = (MAX_CONCURRENT_GUEST_CALLS as u32) * 2 + 8;
/// Core module instances per component (MoonBit components use 1-5: the
/// main module plus canonical-ABI shim/fixup modules).
const POOL_CORE_INSTANCES_PER_COMPONENT: u32 = 16;
const POOL_TABLES_PER_COMPONENT: u32 = 8;
/// Extension of precompiled native artifacts in the plugin cache dir.
const CWASM_EXT: &str = "cwasm";

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct SecretConfig {
    pub tmdb_api_key: Option<String>,
    pub trakt_client_id: Option<String>,
    pub mdblist_api_key: Option<String>,
    pub premiumize_api_key: Option<String>,
    pub realdebrid_api_key: Option<String>,
    #[serde(default)]
    pub extra_slots: HashMap<String, String>,
    /// User-configured Stremio addons by id (`[addons.<id>]` in
    /// `secrets.toml`). The URLs are secrets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub addons: BTreeMap<String, AddonSecret>,
}

impl std::fmt::Debug for SecretConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretConfig").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadedPluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub roles: Vec<String>,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ResolvedPlayback {
    pub direct_url: String,
    pub filename: Option<String>,
    pub size_bytes: Option<u64>,
    pub headers: Vec<(String, String)>,
}

/// Per-provider debrid cache answers for one batch of hashes.
#[derive(Debug, Clone, Default)]
pub struct DebridCacheCheck {
    /// Normalized (lowercase) hashes in the order each answer lists them.
    pub hashes: Vec<String>,
    /// Normalized hash -> the caller's original spelling.
    pub originals: HashMap<String, String>,
    /// `(provider id, answer)` in plugin load order. An `Ok` holds one flag per
    /// hash; an `Err` is a failed or malformed check, never "not cached".
    pub outcomes: Vec<(String, Result<Vec<bool>, String>)>,
}

// ---------------------------------------------------------------------------
// Store state + capability-gated http host import
// ---------------------------------------------------------------------------

struct HostContext {
    secrets: SecretConfig,
    transport: Arc<dyn HttpTransport>,
    redactions: Vec<Vec<u8>>,
}

/// Transports for custom addons, one per [`NetworkScope`].
#[derive(Clone)]
struct AddonTransports {
    public: Arc<dyn HttpTransport>,
    private: Arc<dyn HttpTransport>,
}

impl AddonTransports {
    fn production() -> Result<Self> {
        Ok(Self {
            public: Arc::new(ReqwestTransport::for_addons(NetworkScope::Public)?),
            private: Arc::new(ReqwestTransport::for_addons(NetworkScope::PrivateOptIn)?),
        })
    }

    fn shared(transport: Arc<dyn HttpTransport>) -> Self {
        Self { public: transport.clone(), private: transport }
    }

    fn for_scope(&self, scope: NetworkScope) -> Arc<dyn HttpTransport> {
        match scope {
            NetworkScope::Public => self.public.clone(),
            NetworkScope::PrivateOptIn => self.private.clone(),
        }
    }
}

struct PluginState {
    plugin_id: String,
    roles: Arc<Vec<String>>,
    allowed_hosts: Arc<Vec<String>>,
    ctx: Arc<HostContext>,
    limits: StoreLimits,
    fetches: u32,
}

impl wit_http::Host for PluginState {
    async fn fetch(&mut self, req: wit_http::Request) -> Result<wit_http::Response, String> {
        self.fetches += 1;
        if self.fetches > MAX_FETCHES_PER_CALL {
            return Err(format!("fetch budget of {MAX_FETCHES_PER_CALL} requests per call exhausted"));
        }
        let mut url = policy::authorize_url(&req.url, &self.allowed_hosts)?;
        let method = req.method.to_ascii_uppercase();
        if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD") {
            return Err(format!("method '{method}' denied"));
        }
        if req.body.as_ref().is_some_and(|b| b.len() > MAX_REQUEST_BODY) {
            return Err("request body too large".into());
        }
        let mut headers: Vec<(String, String)> = req
            .headers
            .into_iter()
            .filter(|h| policy::header_allowed(&h.name))
            .map(|h| (h.name, h.value))
            .collect();
        if let Some(slot) = req.auth_slot.as_deref() {
            let injections = policy::credential_injections(slot, &method, &url, &self.roles, &self.ctx.secrets)?;
            policy::apply_injections(&mut url, &mut headers, injections);
        }
        let timeout = match req.timeout_ms {
            0 => DEFAULT_FETCH_TIMEOUT,
            ms => Duration::from_millis(ms as u64).min(MAX_FETCH_TIMEOUT),
        };
        tracing::debug!(plugin = %self.plugin_id, %method, host = url.host_str().unwrap_or(""), "plugin fetch");
        let outbound = OutboundRequest { method, url, headers, body: req.body, timeout };
        let needles = &self.ctx.redactions;
        let resp = match tokio::time::timeout(timeout, self.ctx.transport.send(outbound)).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(e)) => return Err(policy::redact_str(&e, needles)),
            Err(_) => return Err(format!("request timed out after {} ms", timeout.as_millis())),
        };
        if resp.body.len() > MAX_RESPONSE_BYTES {
            return Err(format!("response exceeds {MAX_RESPONSE_BYTES} bytes"));
        }
        Ok(wit_http::Response {
            status: resp.status,
            headers: resp
                .headers
                .into_iter()
                .map(|(name, value)| wit_http::Header {
                    name: policy::redact_string(name, needles),
                    value: policy::redact_string(value, needles),
                })
                .collect(),
            body: policy::redact_owned(resp.body, needles),
        })
    }
}

impl wit_types::Host for PluginState {}

// ---------------------------------------------------------------------------
// Loaded plugins
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum PluginKind {
    Catalog(catalog::CatalogPluginPre<PluginState>),
    Scraper(scraper::ScraperPluginPre<PluginState>),
    Debrid(debrid::DebridPluginPre<PluginState>),
}

impl PluginKind {
    fn world_roles(&self) -> &'static [&'static str] {
        match self {
            PluginKind::Catalog(_) => policy::CATALOG_ROLES,
            PluginKind::Scraper(_) => &["scraper"],
            PluginKind::Debrid(_) => policy::DEBRID_ROLES,
        }
    }
}

struct LoadedPlugin {
    info: LoadedPluginInfo,
    roles: Arc<Vec<String>>,
    allowed_hosts: Arc<Vec<String>>,
    kind: PluginKind,
}

/// Credential-dependent plugin routing, swapped atomically with secrets.
#[derive(Default)]
struct PluginRoutes {
    /// Configured catalog plugins, TMDb first.
    catalogs: Arc<[Arc<LoadedPlugin>]>,
    /// Configured debrid plugins in load order.
    debrids: Arc<[Arc<LoadedPlugin>]>,
    /// Validated custom Stremio addons, sorted by id.
    addons: Arc<[Arc<StremioAddon>]>,
    /// Display-safe entry for every configured addon (valid or not).
    addon_listing: Arc<[AddonInfo]>,
}

struct Inner {
    engine: Engine,
    ctx: Arc<RwLock<Arc<HostContext>>>,
    plugins: Vec<Arc<LoadedPlugin>>,
    /// Role lists are computed once at load and again on each credential
    /// hot-reload (never filtered + sorted per request). Scrapers need no
    /// credential; catalogs/debrids depend on the configured slots.
    scrapers: Vec<Arc<LoadedPlugin>>,
    routes: RwLock<Arc<PluginRoutes>>,
    ticker: Arc<EpochTicker>,
    call_permits: Arc<Semaphore>,
    addon_transports: AddonTransports,
    /// `[scrapers] builtin`: run the bundled Wasm scrapers.
    builtin_scrapers: AtomicBool,
    /// Concurrent custom-addon scrapes across all resolves, bounding the
    /// memory held by in-flight addon responses.
    addon_permits: Arc<Semaphore>,
    /// Debrid-mode addon links behind ticketed candidate ids.
    tickets: Arc<Mutex<PlaybackTickets>>,
    /// Concurrent ticket resolutions (each may make an addon add a torrent
    /// to the user's debrid account).
    playback_permits: Arc<Semaphore>,
    /// Base URLs of addons whose links turned out to stream through their
    /// own proxy: their links are skipped instead of offered.
    proxy_addons: Arc<Mutex<HashSet<String>>>,
    /// Manifest capabilities (`resources`, `types`, `idPrefixes`) of the
    /// configured addons, refreshed off the warm scrape path.
    caps: Arc<addon_caps::CapsCache>,
    /// Addon subtitle URLs behind opaque tickets (never handed out).
    subtitle_tickets: Arc<Mutex<addon_subtitles::SubtitleTickets>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.ticker.stop();
    }
}

/// Drives `engine.increment_epoch()` every [`EPOCH_TICK`] while at least one
/// guest call is running, and parks on a condvar (zero wakeups) while idle.
/// Guests only need epochs to advance while they execute: a call that starts
/// while parked wakes the ticker before entering the guest.
struct EpochTicker {
    state: Mutex<TickerState>,
    wake: Condvar,
    ticks: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct TickerState {
    active: usize,
    stopped: bool,
}

impl EpochTicker {
    fn spawn(engine: Engine) -> Result<Arc<Self>> {
        let ticker = Arc::new(Self {
            state: Mutex::new(TickerState::default()),
            wake: Condvar::new(),
            ticks: std::sync::atomic::AtomicU64::new(0),
        });
        let worker = ticker.clone();
        std::thread::Builder::new()
            .name("velvet-wasm-epoch".into())
            .spawn(move || worker.run(&engine))
            .context("spawn epoch ticker")?;
        Ok(ticker)
    }

    fn run(&self, engine: &Engine) {
        loop {
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                while state.active == 0 && !state.stopped {
                    state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                if state.stopped {
                    return;
                }
            }
            std::thread::sleep(EPOCH_TICK);
            engine.increment_epoch();
            self.ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Mark a guest call active for the lifetime of the returned guard
    /// (dropped on completion, error, or timeout cancellation).
    fn enter(self: &Arc<Self>) -> ActiveCall {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active += 1;
        if state.active == 1 {
            self.wake.notify_one();
        }
        ActiveCall(self.clone())
    }

    fn stop(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
        self.wake.notify_all();
    }

    #[cfg(test)]
    fn active(&self) -> usize {
        self.state.lock().unwrap().active
    }

    #[cfg(test)]
    fn ticks(&self) -> u64 {
        self.ticks.load(std::sync::atomic::Ordering::Relaxed)
    }
}

struct ActiveCall(Arc<EpochTicker>);

impl Drop for ActiveCall {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active = state.active.saturating_sub(1);
    }
}

impl Inner {
    fn store(&self, plugin_id: &str, roles: Arc<Vec<String>>, allowed_hosts: Arc<Vec<String>>) -> Store<PluginState> {
        let state = PluginState {
            plugin_id: plugin_id.to_string(),
            roles,
            allowed_hosts,
            ctx: self.context(),
            limits: plugin_store_limits(),
            fetches: 0,
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        // Yield back to the executor on every epoch tick so tokio timeouts
        // can cancel CPU-bound guests.
        store.set_epoch_deadline(1);
        store.epoch_deadline_async_yield_and_update(1);
        store
    }

    fn plugin_store(&self, plugin: &LoadedPlugin) -> Store<PluginState> {
        self.store(&plugin.info.id, plugin.roles.clone(), plugin.allowed_hosts.clone())
    }

    fn context(&self) -> Arc<HostContext> {
        self.ctx.read().unwrap().clone()
    }

    fn slot_configured(&self, plugin_id: &str) -> bool {
        slot_configured(plugin_id, &self.context().secrets)
    }

    fn routes(&self) -> Arc<PluginRoutes> {
        self.routes.read().unwrap().clone()
    }

    fn compute_routes(&self, secrets: &SecretConfig) -> PluginRoutes {
        let mut catalogs: Vec<_> = self
            .plugins
            .iter()
            .filter(|p| matches!(p.kind, PluginKind::Catalog(_)) && slot_configured(&p.info.id, secrets))
            .cloned()
            .collect();
        // TMDb is the primary catalog (artwork + trailers); others are fallbacks.
        catalogs.sort_by_key(|p| p.info.id != "tmdb");
        let debrids: Vec<_> = self
            .plugins
            .iter()
            .filter(|p| matches!(p.kind, PluginKind::Debrid(_)) && slot_configured(&p.info.id, secrets))
            .cloned()
            .collect();
        let plugin_ids: HashSet<String> = self.plugins.iter().map(|p| p.info.id.clone()).collect();
        let addons = addons::resolve_addons(&secrets.addons, &plugin_ids);
        PluginRoutes {
            catalogs: catalogs.into(),
            debrids: debrids.into(),
            addons: addons.active.into(),
            addon_listing: addons.listing.into(),
        }
    }
}

fn slot_configured(plugin_id: &str, secrets: &SecretConfig) -> bool {
    !policy::is_known_slot(plugin_id) || policy::secret_for_slot(plugin_id, secrets).is_some()
}

/// One linear memory per store makes `MAX_PLUGIN_MEMORY` a true total cap.
fn plugin_store_limits() -> StoreLimits {
    StoreLimitsBuilder::new()
        .memory_size(MAX_PLUGIN_MEMORY)
        .memories(1)
        .instances(16)
        .tables(32)
        .table_elements(MAX_TABLE_ELEMENTS)
        .build()
}

/// Run `fut` with a deadline, flattening timeout + plugin errors into one
/// string. The guest-call permit is acquired inside the deadline so a queued
/// call cannot wait forever; the epoch ticker runs while the call is active.
async fn with_timeout<T>(
    inner: &Inner,
    plugin_id: &str,
    limit: Duration,
    fut: impl Future<Output = wasmtime::Result<Result<T, String>>>,
) -> Result<T, String> {
    let guarded = async {
        let _permit = inner.call_permits.acquire().await.map_err(|e| wasmtime::Error::msg(e.to_string()))?;
        let _active = inner.ticker.enter();
        fut.await
    };
    match tokio::time::timeout(limit, guarded).await {
        Ok(Ok(Ok(v))) => Ok(v),
        Ok(Ok(Err(e))) => Err(format!("{plugin_id}: {e}")),
        Ok(Err(trap)) => Err(format!("{plugin_id}: trapped: {trap:#}")),
        Err(_) => Err(format!("{plugin_id}: timed out after {} ms", limit.as_millis())),
    }
}

pub struct PluginHost {
    inner: Arc<Inner>,
}

impl PluginHost {
    /// New stores see the new credentials. In-flight calls keep one consistent
    /// credential and redaction snapshot for their entire lifetime. The
    /// configured catalog/debrid routes are recomputed under the same lock.
    pub fn update_secrets(&self, secrets: SecretConfig) {
        let redactions = policy::redaction_needles(&secrets);
        let routes = Arc::new(self.inner.compute_routes(&secrets));
        // Forget proxy-mode verdicts for addons that are no longer configured
        // with the same URL (turning the addon's proxy off changes its URL).
        self.inner
            .proxy_addons
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|base| routes.addons.iter().any(|a| a.url.secret_str() == base));
        let mut ctx = self.inner.ctx.write().unwrap();
        let transport = ctx.transport.clone();
        *ctx = Arc::new(HostContext {
            secrets,
            transport,
            redactions,
        });
        // Manifest caps and subtitle tickets of removed or re-pointed addons
        // go too; a late manifest fetch for them can never publish again.
        self.inner.caps.retain(routes.addons.iter().map(|a| addon_caps::CapsKey::of(a)));
        self.inner
            .subtitle_tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id, base| routes.addons.iter().any(|a| a.id == id && a.url.secret_str() == base));
        *self.inner.routes.write().unwrap() = routes;
    }

    pub fn secrets_snapshot(&self) -> SecretConfig {
        self.inner.context().secrets.clone()
    }

    /// Load every `*.component.wasm` in `dir` using the production reqwest
    /// transport, without a precompiled-artifact cache.
    pub async fn load_from_dir(dir: &Path, secrets: SecretConfig) -> Result<Self> {
        let transport = Arc::new(ReqwestTransport::new()?);
        Self::load_inner(dir, secrets, transport, AddonTransports::production()?, None).await
    }

    /// Like [`PluginHost::load_from_dir`], caching Cranelift output as
    /// `.cwasm` files in `cache_dir` so warm restarts compile nothing.
    pub async fn load_from_dir_cached(dir: &Path, cache_dir: &Path, secrets: SecretConfig) -> Result<Self> {
        let transport = Arc::new(ReqwestTransport::new()?);
        Self::load_inner(dir, secrets, transport, AddonTransports::production()?, Some(cache_dir.to_path_buf())).await
    }

    /// Like [`PluginHost::load_from_dir`] but with an injected transport —
    /// used by tests to serve deterministic upstream responses. Allowlists,
    /// SSRF guards, credential injection and redaction still apply. Custom
    /// addons use the same transport (their URL scope checks still apply).
    pub async fn load_from_dir_with_transport(
        dir: &Path,
        secrets: SecretConfig,
        transport: Arc<dyn HttpTransport>,
    ) -> Result<Self> {
        Self::load_with_options(dir, secrets, transport, None).await
    }

    /// Full loader: optional `.cwasm` cache directory (see [`compile_cached`]).
    ///
    /// The cache directory must only be writable by the brain itself: a
    /// precompiled artifact is native code and is trusted on load.
    pub async fn load_with_options(
        dir: &Path,
        secrets: SecretConfig,
        transport: Arc<dyn HttpTransport>,
        cache_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let addon_transports = AddonTransports::shared(transport.clone());
        Self::load_inner(dir, secrets, transport, addon_transports, cache_dir).await
    }

    async fn load_inner(
        dir: &Path,
        secrets: SecretConfig,
        transport: Arc<dyn HttpTransport>,
        addon_transports: AddonTransports,
        cache_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let engine = build_engine()?;
        let ticker = EpochTicker::spawn(engine.clone())?;

        let redactions = policy::redaction_needles(&secrets);
        let ctx = Arc::new(RwLock::new(Arc::new(HostContext {
            secrets,
            transport,
            redactions,
        })));

        let mut linker: Linker<PluginState> = Linker::new(&engine);
        wit_http::add_to_linker::<PluginState, HasSelf<PluginState>>(&mut linker, |s| s)
            .map_err(|e| anyhow!("link http: {e:#}"))?;
        wit_types::add_to_linker::<PluginState, HasSelf<PluginState>>(&mut linker, |s| s)
            .map_err(|e| anyhow!("link types: {e:#}"))?;

        let mut inner = Inner {
            engine: engine.clone(),
            ctx,
            plugins: Vec::new(),
            scrapers: Vec::new(),
            routes: RwLock::default(),
            ticker,
            call_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_GUEST_CALLS)),
            addon_transports,
            builtin_scrapers: AtomicBool::new(true),
            addon_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_ADDON_SCRAPES)),
            tickets: Arc::new(Mutex::new(
                addons::PlaybackTickets::new().context("system randomness unavailable for playback tickets")?,
            )),
            playback_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_PLAYBACK_RESOLVES)),
            proxy_addons: Arc::default(),
            caps: Arc::new(addon_caps::CapsCache::new()),
            subtitle_tickets: Arc::new(Mutex::new(
                addon_subtitles::SubtitleTickets::new().context("system randomness unavailable for subtitle tickets")?,
            )),
        };

        let mut paths: Vec<PathBuf> = match std::fs::read_dir(dir) {
            Ok(rd) => rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.to_string_lossy().ends_with(".component.wasm"))
                .collect(),
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "plugin directory unreadable; no plugins loaded");
                Vec::new()
            }
        };
        paths.sort();
        let paths = select_plugin_paths(paths);

        let cache_dir = cache_dir.and_then(|dir| match prepare_cache_dir(&dir) {
            Ok(()) => Some(Arc::new(dir)),
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "plugin compile cache unavailable; compiling in memory");
                None
            }
        });
        let compat = Arc::new(engine_compat_tag(&engine));

        // Compile (or load precompiled) on the blocking pool (Cranelift is
        // CPU-bound), bounded so a plugin dir full of components cannot pin
        // every core.
        let compile_permits = Arc::new(Semaphore::new(COMPILE_CONCURRENCY));
        let mut compiles = JoinSet::new();
        for (idx, path) in paths.into_iter().enumerate() {
            let engine = engine.clone();
            let permits = compile_permits.clone();
            let cache_dir = cache_dir.clone();
            let compat = compat.clone();
            compiles.spawn(async move {
                let _permit = permits.acquire_owned().await.ok();
                let blocking_path = path.clone();
                let res = tokio::task::spawn_blocking(move || {
                    compile_cached(&engine, &blocking_path, cache_dir.as_deref().map(PathBuf::as_path), &compat)
                })
                .await
                .unwrap_or_else(|e| Err(anyhow!("compile task panicked: {e}")));
                (idx, path, res)
            });
        }
        let mut compiled = Vec::new();
        while let Some(joined) = compiles.join_next().await {
            compiled.push(joined.context("compile task panicked")?);
        }
        compiled.sort_by_key(|(idx, _, _)| *idx);

        let mut seen_ids = HashSet::new();
        let mut live_artifacts = HashSet::new();
        let mut compiled_fresh = false;
        for (_, path, component) in compiled {
            let component = match component {
                Ok((c, artifact, fresh)) => {
                    live_artifacts.extend(artifact);
                    compiled_fresh |= fresh;
                    c
                }
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "failed to compile plugin; skipping");
                    continue;
                }
            };
            match inner.instantiate_plugin(&linker, &component, &path).await {
                Ok(plugin) => {
                    if !seen_ids.insert(plugin.info.id.clone()) {
                        tracing::warn!(id = %plugin.info.id, path = %path.display(), "duplicate plugin id; skipping");
                        continue;
                    }
                    tracing::info!(id = %plugin.info.id, roles = ?plugin.roles, hosts = ?plugin.allowed_hosts, "loaded plugin");
                    inner.plugins.push(Arc::new(plugin));
                }
                Err(e) => tracing::warn!(path = %path.display(), error = %e, "failed to load plugin; skipping"),
            }
        }
        if let Some(cache_dir) = &cache_dir {
            prune_cache_dir(cache_dir, &live_artifacts);
        }
        if compiled_fresh {
            // Cranelift's working set is freed by now but glibc keeps it
            // mapped; hand it back so a cold boot settles at warm-boot RSS.
            release_freed_heap();
        }

        inner.scrapers = inner.plugins.iter().filter(|p| matches!(p.kind, PluginKind::Scraper(_))).cloned().collect();
        let routes = inner.compute_routes(&inner.context().secrets);
        inner.caps.retain(routes.addons.iter().map(|a| addon_caps::CapsKey::of(a)));
        inner.routes = RwLock::new(Arc::new(routes));
        Ok(Self { inner: Arc::new(inner) })
    }

    pub fn loaded_plugins(&self) -> Vec<LoadedPluginInfo> {
        self.inner.plugins.iter().map(|p| p.info.clone()).collect()
    }

    /// Configured catalog plugins, TMDb first (recomputed only on reload).
    fn catalogs(&self) -> Arc<[Arc<LoadedPlugin>]> {
        self.inner.routes().catalogs.clone()
    }

    /// Configured debrid plugins in load order (recomputed only on reload).
    fn debrids(&self) -> Arc<[Arc<LoadedPlugin>]> {
        self.inner.routes().debrids.clone()
    }

    /// Fetch a named feed. `feed` may be routed explicitly with a plugin
    /// prefix (`"trakt/trending_movies"`); otherwise catalog plugins are tried
    /// in priority order (TMDb first) and the first non-empty result wins.
    pub async fn fetch_feed(&self, feed: &str, page: u32) -> Result<Vec<MediaItem>> {
        let catalogs = self.catalogs();
        let (targets, feed_name) = match feed.split_once('/') {
            Some((id, rest)) => {
                let p = catalogs
                    .iter()
                    .find(|p| p.info.id == id)
                    .ok_or_else(|| anyhow!("no configured catalog plugin '{id}'"))?;
                (std::slice::from_ref(p), rest)
            }
            None => (&catalogs[..], feed),
        };
        if targets.is_empty() {
            bail!("no configured catalog plugins loaded");
        }
        let mut errors = Vec::new();
        let mut any_ok = false;
        for plugin in targets {
            match self.call_feed(plugin, feed_name, page).await {
                Ok(items) if !items.is_empty() => return Ok(items),
                Ok(_) => any_ok = true,
                Err(e) => errors.push(e),
            }
        }
        if any_ok { Ok(Vec::new()) } else { bail!("feed '{feed}' failed: {}", errors.join("; ")) }
    }

    async fn call_feed(&self, plugin: &LoadedPlugin, feed: &str, page: u32) -> Result<Vec<MediaItem>, String> {
        let PluginKind::Catalog(pre) = &plugin.kind else { return Err("not a catalog plugin".into()) };
        let mut store = self.inner.plugin_store(plugin);
        let items = with_timeout(&self.inner, &plugin.info.id, CATALOG_TIMEOUT, async {
            let inst = pre.instantiate_async(&mut store).await?;
            inst.velvet_provider_catalog_provider().call_fetch_feed(&mut store, feed, page).await
        })
        .await?;
        Ok(items.into_iter().take(MAX_GUEST_LIST_ITEMS).map(media_item_from_wit).collect())
    }

    /// Run `call` across `plugins` concurrently with per-plugin `timeout` and
    /// return `(plugin_id, elapsed_ms, result)` sorted in plugin load order.
    async fn fan_out<T, F, Fut>(
        &self,
        plugins: &[Arc<LoadedPlugin>],
        timeout: Duration,
        call: F,
    ) -> Vec<(String, u64, Result<T, String>)>
    where
        T: Send + 'static,
        F: Fn(Arc<LoadedPlugin>, Store<PluginState>) -> Fut + Send + Sync + Clone + 'static,
        Fut: std::future::Future<Output = wasmtime::Result<Result<T, String>>> + Send + 'static,
    {
        let mut set = JoinSet::new();
        for (order, plugin) in plugins.iter().cloned().enumerate() {
            let inner = self.inner.clone();
            let call = call.clone();
            set.spawn(async move {
                let started = std::time::Instant::now();
                let store = inner.plugin_store(&plugin);
                let id = plugin.info.id.clone();
                let res = with_timeout(&inner, &id, timeout, call(plugin, store)).await;
                (order, id, started.elapsed().as_millis() as u64, res)
            });
        }
        let mut outcomes = Vec::new();
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok((order, id, elapsed_ms, res)) => outcomes.push((order, id, elapsed_ms, res)),
                Err(e) => outcomes.push((
                    usize::MAX,
                    "<task>".into(),
                    0,
                    Err(format!("plugin task failed: {e}")),
                )),
            }
        }
        outcomes.sort_by_key(|(order, _, _, _)| *order);
        outcomes
            .into_iter()
            .map(|(_, id, elapsed_ms, res)| (id, elapsed_ms, res))
            .collect()
    }

    /// Search every configured catalog plugin in parallel; TMDb results first,
    /// duplicates (same kind + TMDb/IMDb id) merged.
    pub async fn search(&self, query: &str, kind: Option<MediaKind>) -> Result<Vec<MediaItem>> {
        let catalogs = self.catalogs();
        if catalogs.is_empty() {
            bail!("no configured catalog plugins loaded");
        }
        let wit_kind = kind.map(media_kind_to_wit);
        let query = Arc::<str>::from(query);
        let outcomes = self
            .fan_out(&catalogs, CATALOG_TIMEOUT, move |plugin, mut store| {
                let query = query.clone();
                async move {
                    let PluginKind::Catalog(pre) = &plugin.kind else { unreachable!() };
                    let inst = pre.instantiate_async(&mut store).await?;
                    let res = inst
                        .velvet_provider_catalog_provider()
                        .call_search(&mut store, &query, wit_kind)
                        .await?;
                    Ok(res.map(|mut items| {
                        items.truncate(MAX_GUEST_LIST_ITEMS);
                        items
                    }))
                }
            })
            .await;

        let mut results = Vec::new();
        let mut errors = Vec::new();
        for (_, _, outcome) in outcomes {
            match outcome {
                Ok(items) => results.push(items),
                Err(e) => errors.push(e),
            }
        }
        if results.is_empty() {
            bail!("search failed: {}", errors.join("; "));
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for item in results.into_iter().flatten().map(media_item_from_wit) {
            if seen.insert(dedupe_key(&item)) {
                out.push(item);
            }
        }
        Ok(out)
    }

    /// Fan out to every scraper in parallel: the bundled Wasm scrapers (unless
    /// `[scrapers] builtin = false`), each under [`SCRAPE_TIMEOUT`], and every
    /// custom Stremio addon, each under its own timeout. Late or failing
    /// sources are dropped (logged by id) without delaying the rest.
    pub async fn scrape_all(
        &self,
        ids: &ExternalIds,
        kind: MediaKind,
        title: &str,
        year: Option<u16>,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> Vec<StreamCandidate> {
        self.scrape_all_target(&ScrapeTarget::new(ids, kind, title, year, season, episode)).await
    }

    /// [`Self::scrape_all`] for a full [`ScrapeTarget`] (anime ids and every
    /// episode coordinate).
    pub async fn scrape_all_target(&self, target: &ScrapeTarget) -> Vec<StreamCandidate> {
        let ids = &target.ids;
        let query = Arc::new(wit_types::ScrapeQuery {
            ids: wit_types::ExternalIds { tmdb: ids.tmdb, imdb: ids.imdb.clone(), trakt: ids.trakt },
            kind: media_kind_to_wit(target.kind),
            title: target.title.clone(),
            year: target.year,
            episode: target.provider_episode().map(|(season, episode)| wit_types::EpisodeRef { season, episode }),
        });
        let builtin: &[Arc<LoadedPlugin>] = if self.builtin_scrapers_enabled() { &self.inner.scrapers } else { &[] };
        let wasm = self.fan_out(builtin, SCRAPE_TIMEOUT, move |plugin, mut store| {
            let query = query.clone();
            async move {
                let PluginKind::Scraper(pre) = &plugin.kind else { unreachable!() };
                let inst = pre.instantiate_async(&mut store).await?;
                let res = inst
                    .velvet_provider_scraper_provider()
                    .call_scrape(&mut store, &query)
                    .await?;
                Ok(res.map(|mut streams| {
                    streams.truncate(MAX_GUEST_LIST_ITEMS);
                    streams.into_iter().map(Scraped::torrent).collect::<Vec<_>>()
                }))
            }
        });
        let custom = self.scrape_addons(target);
        let (mut outcomes, custom) = tokio::join!(wasm, custom);
        outcomes.extend(custom);
        merge_scrape_outcomes(outcomes)
    }

    /// Scrape every configured custom addon concurrently, each under its own
    /// timeout, with the first `(type, id)` pair its manifest accepts (see
    /// [`addon_caps`]; one request per addon). Addons without a stream
    /// resource are skipped. Outcomes come back in addon (id) order.
    async fn scrape_addons(&self, target: &ScrapeTarget) -> Vec<ScrapeOutcome> {
        let addons = self.inner.routes().addons.clone();
        if addons.is_empty() {
            return Vec::new();
        }
        let candidates = match addon_caps::candidates(target) {
            Ok(candidates) => Arc::new(candidates),
            Err(err) => return addons.iter().map(|a| (a.id.clone(), 0, Err(format!("{}: {err}", a.id)))).collect(),
        };
        let mut set = JoinSet::new();
        for (order, addon) in addons.iter().cloned().enumerate() {
            let transport = self.inner.addon_transports.for_scope(addon.scope);
            let permits = self.inner.addon_permits.clone();
            let tickets = self.inner.tickets.clone();
            let proxy_addons = self.inner.proxy_addons.clone();
            let (caps, candidates) = (self.inner.caps.clone(), candidates.clone());
            set.spawn(async move {
                let started = std::time::Instant::now();
                // Waiting for a cold manifest (bounded, non-IMDb targets only)
                // and for a permit counts against the addon's own budget.
                let scrape = async {
                    let cold = candidates.cold_policy(addon.timeout);
                    let caps = addon_caps::caps_for(&caps, &addon, &transport, cold).await;
                    let pair = candidates.for_streams(caps.as_deref()).ok_or(AddonError::MissingId)?;
                    let _permit = permits.acquire().await.map_err(|_| AddonError::Network)?;
                    addon.scrape(transport.as_ref(), &pair.target, pair.episode).await
                };
                let res = match tokio::time::timeout(addon.timeout, scrape).await {
                    Ok(res) => res,
                    Err(_) => Err(AddonError::Timeout(addon.timeout.as_millis() as u64)),
                }
                .map(|found| {
                    let mut out: Vec<Scraped> = found.torrents.into_iter().map(Scraped::torrent).collect();
                    let proxied = proxy_addons
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains(addon.url.secret_str());
                    if !proxied {
                        let mut tickets = tickets.lock().unwrap_or_else(|e| e.into_inner());
                        for link in found.links {
                            let ticket = tickets.mint(&addon, &link);
                            out.push(Scraped { raw: link.raw, ticket: Some(ticket) });
                        }
                    }
                    out
                })
                .map_err(|e| format!("{}: {e}", addon.id));
                (order, addon.id.clone(), started.elapsed().as_millis() as u64, res)
            });
        }
        let mut outcomes = Vec::with_capacity(addons.len());
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(outcome) => outcomes.push(outcome),
                // A JoinError's text can include a panic message: keep it out.
                Err(_) => outcomes.push((usize::MAX, "<addon>".into(), 0, Err("addon task failed".into()))),
            }
        }
        outcomes.sort_by_key(|(order, ..)| *order);
        outcomes.into_iter().map(|(_, id, elapsed, res)| (id, elapsed, res)).collect()
    }

    /// Enable or disable the bundled Wasm scrapers (`[scrapers] builtin`).
    /// Custom addons are unaffected.
    pub fn set_builtin_scrapers(&self, enabled: bool) {
        self.inner.builtin_scrapers.store(enabled, Ordering::Relaxed);
    }

    pub fn builtin_scrapers_enabled(&self) -> bool {
        self.inner.builtin_scrapers.load(Ordering::Relaxed)
    }

    /// Number of bundled Wasm scraper plugins loaded.
    pub fn builtin_scraper_count(&self) -> usize {
        self.inner.scrapers.len()
    }

    /// Number of custom addons that will be scraped.
    pub fn active_addon_count(&self) -> usize {
        self.inner.routes().addons.len()
    }

    /// Display-safe listing of every configured custom addon (never URLs).
    pub fn custom_addons(&self) -> Vec<AddonInfo> {
        self.inner.routes().addon_listing.to_vec()
    }

    /// Probe every configured addon's manifest concurrently.
    pub async fn probe_addons(&self) -> Vec<AddonInfo> {
        self.probe_addons_limited(usize::MAX).await
    }

    /// Probe at most `limit` addons (in id order); the rest stay
    /// `unchecked`. Callers charge `limit` against a probe budget.
    pub async fn probe_addons_limited(&self, limit: usize) -> Vec<AddonInfo> {
        let routes = self.inner.routes();
        let probes = routes.addons.iter().take(limit).map(|addon| {
            let transport = self.inner.addon_transports.for_scope(addon.scope);
            async move {
                let status = match addon_caps::probe_configured(&self.inner.caps, addon, transport.as_ref()).await {
                    Ok(_) => ProviderStatus::Ok,
                    Err(err) => err.provider_status(),
                };
                (addon.id.clone(), status)
            }
        });
        let statuses: HashMap<String, ProviderStatus> = futures::future::join_all(probes).await.into_iter().collect();
        routes
            .addon_listing
            .iter()
            .cloned()
            .map(|mut info| {
                if let Some(status) = statuses.get(&info.id) {
                    info.status = *status;
                }
                info
            })
            .collect()
    }

    /// Probe one configured addon; `None` when no addon has this id.
    pub async fn probe_addon(&self, id: &str) -> Option<AddonInfo> {
        let routes = self.inner.routes();
        let mut info = routes.addon_listing.iter().find(|a| a.id == id)?.clone();
        if let Some(addon) = routes.addons.iter().find(|a| a.id == id) {
            let transport = self.inner.addon_transports.for_scope(addon.scope);
            info.status = match addon_caps::probe_configured(&self.inner.caps, addon, transport.as_ref()).await {
                Ok(_) => ProviderStatus::Ok,
                Err(err) => err.provider_status(),
            };
        }
        Some(info)
    }

    /// Validate a candidate addon URL (not yet configured) by fetching its
    /// manifest under `scope`. Never writes the manifest-caps cache.
    pub async fn probe_addon_url(&self, url: &AddonUrl, scope: NetworkScope) -> Result<ManifestProbe, AddonError> {
        let transport = self.inner.addon_transports.for_scope(scope);
        addons::probe_manifest(transport.as_ref(), url, scope).await
    }

    /// Sample a configured addon (see [`PluginHost::sample_addon_url`]);
    /// `None` when no active addon has this id.
    pub async fn sample_addon(&self, id: &str) -> Option<Result<StreamSample, AddonError>> {
        let addon = self.inner.routes().addons.iter().find(|a| a.id == id)?.clone();
        let transport = self.inner.addon_transports.for_scope(addon.scope);
        Some(addons::sample_streams(transport.as_ref(), &addon.url, addon.scope, addon.timeout).await)
    }

    /// True when `stream_id` names a debrid-mode addon stream (a ticket).
    pub fn is_playback_stream(stream_id: &str) -> bool {
        addons::ticket_from_stream_id(stream_id).is_some()
    }

    /// Play a debrid-mode addon stream: follow the ticket's addon link to
    /// its first redirect to another host and return only that URL. Tickets
    /// only resolve while their addon is configured with the same URL; a
    /// resolved target is reused for a few minutes (single-flight per
    /// ticket), and at most [`MAX_CONCURRENT_PLAYBACK_RESOLVES`] run at once.
    pub async fn resolve_playback(&self, stream_id: &str) -> Result<ResolvedPlayback, PlaybackError> {
        let ticket = addons::ticket_from_stream_id(stream_id).ok_or(PlaybackError::Expired)?;
        let entry = self
            .inner
            .tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(ticket)
            .ok_or(PlaybackError::Expired)?;
        if stream_id != addons::ticket_stream_id(&entry.addon_id, ticket) {
            return Err(PlaybackError::Expired);
        }
        let addon = self
            .inner
            .routes()
            .addons
            .iter()
            .find(|a| a.id == entry.addon_id && a.url.secret_str() == &*entry.addon_base)
            .cloned()
            .ok_or(PlaybackError::AddonChanged)?;
        if self.inner.proxy_addons.lock().unwrap_or_else(|e| e.into_inner()).contains(&*entry.addon_base) {
            return Err(PlaybackError::ProxyOnly);
        }
        let mut cached = entry.resolved.lock().await;
        let target = match cached.as_ref() {
            Some((target, at)) if at.elapsed() < PLAYBACK_REUSE => target.clone(),
            _ => {
                let _permit = tokio::time::timeout(PLAYBACK_TIMEOUT, self.inner.playback_permits.acquire())
                    .await
                    .map_err(|_| PlaybackError::Busy)?
                    .map_err(|_| PlaybackError::Busy)?;
                let scope = addons::link_scope(&addon.url, addon.scope, &entry.url);
                let transport = self.inner.addon_transports.for_scope(scope);
                match addons::resolve_playback(transport.as_ref(), &addon, &entry.url).await {
                    Ok(target) => {
                        *cached = Some((target.clone(), std::time::Instant::now()));
                        target
                    }
                    Err(PlaybackError::ProxyOnly) => {
                        tracing::warn!(addon = %addon.id, "custom addon streams through its own proxy; skipping its debrid links");
                        self.inner
                            .proxy_addons
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(entry.addon_base.to_string());
                        return Err(PlaybackError::ProxyOnly);
                    }
                    Err(err) => return Err(err),
                }
            }
        };
        tracing::debug!(addon = %addon.id, "addon playback link resolved");
        Ok(ResolvedPlayback {
            direct_url: target.to_string(),
            filename: entry.filename,
            size_bytes: entry.size_bytes,
            headers: Vec::new(),
        })
    }

    /// Subtitles from every configured addon whose `subtitles` resource
    /// accepts one of `target`'s `(type, id)` pairs, in the languages `langs`
    /// names (normalized ISO 639-1 codes; empty for any), at most 100 per
    /// addon. Each subtitle carries an opaque ticket; its URL stays in the
    /// host (see [`Self::fetch_addon_subtitle`]).
    pub async fn addon_subtitles(&self, target: &ScrapeTarget, langs: &[String]) -> Vec<AddonSubtitle> {
        addon_subtitles::search(&self.inner, target, langs).await
    }

    /// Fetch an addon subtitle file by ticket: `Ok(None)` when the ticket is
    /// unknown, expired, or its addon was changed or removed; `Err` (fixed
    /// text) when the fetch itself failed. At most 2 MiB, raw bytes.
    pub async fn fetch_addon_subtitle(&self, ticket: &str) -> Result<Option<Vec<u8>>, AddonError> {
        addon_subtitles::fetch(&self.inner, ticket).await
    }

    /// A cloneable handle for fetching addon subtitles by ticket later (the
    /// brain's subtitle registry keeps one).
    pub fn addon_subtitle_source(&self) -> AddonSubtitleSource {
        AddonSubtitleSource { inner: self.inner.clone() }
    }

    /// Scrape a well-known title once to count torrent (info-hash) streams
    /// versus url-only streams, so setup can warn about debrid-mode addons.
    pub async fn sample_addon_url(
        &self,
        url: &AddonUrl,
        scope: NetworkScope,
        timeout: Duration,
    ) -> Result<StreamSample, AddonError> {
        let transport = self.inner.addon_transports.for_scope(scope);
        addons::sample_streams(transport.as_ref(), url, scope, timeout).await
    }
}

/// Display-safe listing of configured addons without a plugin host (CLI,
/// offline doctor). Never includes URLs.
pub fn describe_addons(addons: &BTreeMap<String, AddonSecret>) -> Vec<AddonInfo> {
    addons::resolve_addons(addons, &HashSet::new()).listing
}

/// Manifest probes and stream samples for addons outside a running brain
/// (the `velvet-brain addon` CLI and offline doctor), using the same scoped
/// production transports as the brain.
pub struct AddonProber {
    transports: AddonTransports,
}

impl AddonProber {
    pub fn new() -> Result<Self> {
        Ok(Self { transports: AddonTransports::production()? })
    }

    pub async fn probe(&self, url: &AddonUrl, scope: NetworkScope) -> Result<ManifestProbe, AddonError> {
        addons::probe_manifest(self.transports.for_scope(scope).as_ref(), url, scope).await
    }

    pub async fn sample(&self, url: &AddonUrl, scope: NetworkScope, timeout: Duration) -> Result<StreamSample, AddonError> {
        addons::sample_streams(self.transports.for_scope(scope).as_ref(), url, scope, timeout).await
    }

    /// Probe every valid configured addon; invalid ones keep their problem.
    pub async fn probe_all(&self, addons: &BTreeMap<String, AddonSecret>) -> Vec<AddonInfo> {
        let resolved = addons::resolve_addons(addons, &HashSet::new());
        let probes = resolved.active.iter().map(|addon| async move {
            let status = match self.probe(&addon.url, addon.scope).await {
                Ok(_) => ProviderStatus::Ok,
                Err(err) => err.provider_status(),
            };
            (addon.id.clone(), status)
        });
        let statuses: HashMap<String, ProviderStatus> = futures::future::join_all(probes).await.into_iter().collect();
        resolved
            .listing
            .into_iter()
            .map(|mut info| {
                if let Some(status) = statuses.get(&info.id) {
                    info.status = *status;
                }
                info
            })
            .collect()
    }
}

/// One scraped stream; `ticket` is set for debrid-mode addon streams.
struct Scraped {
    raw: wit_types::RawStream,
    ticket: Option<String>,
}

impl Scraped {
    fn torrent(raw: wit_types::RawStream) -> Self {
        Self { raw, ticket: None }
    }
}

/// `(provider id, elapsed ms, streams or error)` for one scraper or addon.
type ScrapeOutcome = (String, u64, Result<Vec<Scraped>, String>);

/// Convert and dedupe scraper outcomes (in order: first provider wins the
/// attribution; later duplicates only fill in seeders/size/cached/filename).
fn merge_scrape_outcomes(outcomes: Vec<ScrapeOutcome>) -> Vec<StreamCandidate> {
    let mut out: Vec<StreamCandidate> = Vec::new();
    let mut index: HashMap<(String, Option<u32>), usize> = HashMap::new();
    for (plugin_id, elapsed_ms, outcome) in outcomes {
        tracing::debug!(
            plugin = %plugin_id,
            elapsed_ms,
            ok = outcome.is_ok(),
            "scrape finished"
        );
        let streams = match outcome {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(plugin = %plugin_id, error = %e, "scraper failed");
                continue;
            }
        };
        for scraped in streams {
            let candidate = match scraped.ticket {
                Some(ticket) => ticket_candidate(&plugin_id, scraped.raw, &ticket),
                None => match stream_candidate_from_wit(&plugin_id, scraped.raw) {
                    Some(candidate) => candidate,
                    None => continue,
                },
            };
            // Ticketed streams have neither a hash nor a URL: key them by id.
            let key = (
                candidate
                    .info_hash
                    .clone()
                    .or_else(|| candidate.direct_url.clone())
                    .unwrap_or_else(|| candidate.id.clone()),
                candidate.file_idx,
            );
            match index.get(&key) {
                Some(&i) => {
                    let existing = &mut out[i];
                    existing.seeders = existing.seeders.max(candidate.seeders);
                    if existing.size_bytes == 0 {
                        existing.size_bytes = candidate.size_bytes;
                    }
                    existing.cached |= candidate.cached;
                    if existing.filename.is_none() {
                        existing.filename = candidate.filename;
                    }
                }
                None => {
                    index.insert(key, out.len());
                    out.push(candidate);
                }
            }
        }
    }
    out
}

impl PluginHost {
    /// Ask every configured debrid plugin (in parallel) which hashes are
    /// instantly cached. Returns `info_hash -> debrid plugin id`, preferring
    /// plugins in load order when several have the same hash cached.
    pub async fn check_debrid_cache(&self, info_hashes: &[String]) -> HashMap<String, String> {
        let check = self.check_debrid_cache_by_provider(info_hashes).await;
        let mut out = HashMap::new();
        for (id, outcome) in &check.outcomes {
            match outcome {
                Ok(flags) => {
                    for (hash, cached) in check.hashes.iter().zip(flags) {
                        if *cached {
                            out.entry(check.originals[hash].clone()).or_insert_with(|| id.clone());
                        }
                    }
                }
                Err(e) => tracing::warn!(plugin = %id, error = %e, "debrid cache check failed"),
            }
        }
        out
    }

    /// Configured debrid plugin ids, in load order.
    pub fn debrid_provider_ids(&self) -> Vec<String> {
        self.debrids().iter().map(|p| p.info.id.clone()).collect()
    }

    /// Ask every configured debrid plugin (in parallel) which of `info_hashes`
    /// are cached, keeping each provider's answer (or error) separate so the
    /// brain can tell a definitive "not cached" from a failed check.
    pub async fn check_debrid_cache_by_provider(&self, info_hashes: &[String]) -> DebridCacheCheck {
        self.check_debrid_cache_with(None, info_hashes).await
    }

    /// [`Self::check_debrid_cache_by_provider`] limited to `providers` (all
    /// configured debrid plugins when `None`), so each provider can be checked
    /// under its own budget.
    pub async fn check_debrid_cache_with(
        &self,
        providers: Option<&[String]>,
        info_hashes: &[String],
    ) -> DebridCacheCheck {
        let mut check = DebridCacheCheck::default();
        for h in info_hashes {
            let n = h.trim().to_ascii_lowercase();
            if is_valid_info_hash(&n) && !check.originals.contains_key(&n) {
                check.originals.insert(n.clone(), h.clone());
                check.hashes.push(n);
            }
        }
        if check.hashes.is_empty() {
            return check;
        }
        let hashes = Arc::new(check.hashes.clone());
        let debrids: Vec<Arc<LoadedPlugin>> = self
            .debrids()
            .iter()
            .filter(|p| providers.is_none_or(|ids| ids.iter().any(|id| id == &p.info.id)))
            .cloned()
            .collect();
        // fan_out returns answers in plugin load order.
        let outcomes = self
            .fan_out(&debrids, CACHE_CHECK_TIMEOUT, move |plugin, mut store| {
                let hashes = hashes.clone();
                async move {
                    let PluginKind::Debrid(pre) = &plugin.kind else { unreachable!() };
                    let inst = pre.instantiate_async(&mut store).await?;
                    inst.velvet_provider_debrid_provider()
                        .call_check_cache(&mut store, &hashes)
                        .await
                }
            })
            .await;
        let expected = check.hashes.len();
        check.outcomes = outcomes
            .into_iter()
            .map(|(id, _, outcome)| {
                let outcome = outcome.and_then(|flags| {
                    if flags.len() == expected {
                        Ok(flags)
                    } else {
                        Err(format!("returned {} flags for {expected} hashes", flags.len()))
                    }
                });
                (id, outcome)
            })
            .collect();
        check
    }

    /// Resolve an info-hash to a direct CDN URL through `debrid_id`, or through
    /// each configured debrid plugin in order until one succeeds.
    pub async fn resolve_debrid(
        &self,
        debrid_id: Option<&str>,
        info_hash: &str,
        file_idx: Option<u32>,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> Result<ResolvedPlayback> {
        let hash = info_hash.trim().to_ascii_lowercase();
        if !is_valid_info_hash(&hash) {
            bail!("invalid info hash '{info_hash}'");
        }
        let debrids = self.debrids();
        let candidates: &[Arc<LoadedPlugin>] = match debrid_id {
            Some(id) => {
                let p = self
                    .inner
                    .plugins
                    .iter()
                    .find(|p| p.info.id == id && matches!(p.kind, PluginKind::Debrid(_)))
                    .ok_or_else(|| anyhow!("no debrid plugin '{id}' loaded"))?;
                if !self.inner.slot_configured(id) {
                    bail!("debrid plugin '{id}' has no credential configured");
                }
                std::slice::from_ref(p)
            }
            None => &debrids,
        };
        if candidates.is_empty() {
            bail!("no configured debrid plugins loaded");
        }
        let mut errors = Vec::new();
        for plugin in candidates {
            let PluginKind::Debrid(pre) = &plugin.kind else { continue };
            let mut store = self.inner.plugin_store(plugin);
            let res = with_timeout(&self.inner, &plugin.info.id, RESOLVE_TIMEOUT, async {
                let inst = pre.instantiate_async(&mut store).await?;
                inst.velvet_provider_debrid_provider()
                    .call_resolve(&mut store, &hash, file_idx, season, episode)
                    .await
            })
            .await;
            match res {
                Ok(stream) if stream.direct_url.starts_with("https://") || stream.direct_url.starts_with("http://") => {
                    if stream.direct_url.len() > MAX_GUEST_STRING_BYTES {
                        errors.push(format!("{}: direct url too long", plugin.info.id));
                        continue;
                    }
                    return Ok(ResolvedPlayback {
                        direct_url: stream.direct_url,
                        filename: cap_opt_str(stream.filename),
                        size_bytes: stream.size_bytes,
                        headers: stream
                            .headers
                            .into_iter()
                            .take(32)
                            .map(|(k, v)| (cap_str(k), cap_str(v)))
                            .collect(),
                    });
                }
                Ok(stream) => errors.push(format!("{}: invalid direct url '{}'", plugin.info.id, stream.direct_url)),
                Err(e) => errors.push(e),
            }
        }
        bail!("debrid resolve failed: {}", errors.join("; "))
    }
}

impl Inner {
    async fn instantiate_plugin(
        &self,
        linker: &Linker<PluginState>,
        component: &Component,
        path: &Path,
    ) -> Result<LoadedPlugin> {
        let pre = linker.instantiate_pre(component).map_err(|e| anyhow!("link: {e:#}"))?;
        let exports: Vec<String> = component
            .component_type()
            .exports(&self.engine)
            .map(|(name, _)| name.to_string())
            .collect();
        let has = |iface: &str| exports.iter().any(|e| e.starts_with(&format!("velvet:provider/{iface}@")));
        let kind = if has("catalog-provider") {
            PluginKind::Catalog(catalog::CatalogPluginPre::new(pre).map_err(|e| anyhow!("{e:#}"))?)
        } else if has("scraper-provider") {
            PluginKind::Scraper(scraper::ScraperPluginPre::new(pre).map_err(|e| anyhow!("{e:#}"))?)
        } else if has("debrid-provider") {
            PluginKind::Debrid(debrid::DebridPluginPre::new(pre).map_err(|e| anyhow!("{e:#}"))?)
        } else {
            bail!("component exports no velvet:provider interface (exports: {exports:?})");
        };

        // meta() runs with an empty allowlist: it cannot reach the network.
        let mut store = self.store("<loading>", Arc::new(Vec::new()), Arc::new(Vec::new()));
        let _active = self.ticker.enter();
        let fut = async {
            let meta = match &kind {
                PluginKind::Catalog(pre) => {
                    let inst = pre.instantiate_async(&mut store).await?;
                    inst.velvet_provider_catalog_provider().call_meta(&mut store).await?
                }
                PluginKind::Scraper(pre) => {
                    let inst = pre.instantiate_async(&mut store).await?;
                    inst.velvet_provider_scraper_provider().call_meta(&mut store).await?
                }
                PluginKind::Debrid(pre) => {
                    let inst = pre.instantiate_async(&mut store).await?;
                    inst.velvet_provider_debrid_provider().call_meta(&mut store).await?
                }
            };
            Ok::<_, wasmtime::Error>(meta)
        };
        let meta = tokio::time::timeout(META_TIMEOUT, fut)
            .await
            .map_err(|_| anyhow!("meta() timed out"))?
            .map_err(|e| anyhow!("meta() trapped: {e:#}"))?;
        if meta.id.trim().is_empty() || meta.id.contains('/') {
            bail!("invalid plugin id '{}'", meta.id);
        }

        // Effective roles come from the implemented world, never from claims alone.
        let world_roles = kind.world_roles();
        let mut roles: Vec<String> = meta
            .roles
            .iter()
            .filter(|r| world_roles.contains(&r.as_str()))
            .cloned()
            .collect();
        if roles.is_empty() {
            roles.push(world_roles[0].to_string());
        }
        let allowed_hosts: Vec<String> = meta
            .allowed_hosts
            .iter()
            .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|h| !h.is_empty() && h != "*" && !h.starts_with("*.*"))
            .collect();

        Ok(LoadedPlugin {
            info: LoadedPluginInfo {
                id: meta.id,
                name: meta.name,
                version: meta.version,
                roles: roles.clone(),
                path: path.to_path_buf(),
            },
            roles: Arc::new(roles),
            allowed_hosts: Arc::new(allowed_hosts),
            kind,
        })
    }
}

// ---------------------------------------------------------------------------
// WIT <-> velvet-proto conversions
// ---------------------------------------------------------------------------

fn media_kind_to_wit(kind: MediaKind) -> wit_types::MediaKind {
    match kind {
        MediaKind::Movie => wit_types::MediaKind::Movie,
        MediaKind::Series => wit_types::MediaKind::Series,
        MediaKind::Anime => wit_types::MediaKind::Anime,
    }
}

fn media_kind_from_wit(kind: wit_types::MediaKind) -> MediaKind {
    match kind {
        wit_types::MediaKind::Movie => MediaKind::Movie,
        wit_types::MediaKind::Series => MediaKind::Series,
        wit_types::MediaKind::Anime => MediaKind::Anime,
    }
}

/// `movie:474350` / `series:94404` / `anime:...`; falls back to IMDb or Trakt ids.
fn media_id(kind: MediaKind, ids: &ExternalIds) -> String {
    let prefix = kind.as_str();
    if let Some(tmdb) = ids.tmdb {
        format!("{prefix}:{tmdb}")
    } else if let Some(imdb) = &ids.imdb {
        format!("{prefix}:{imdb}")
    } else if let Some(trakt) = ids.trakt {
        format!("{prefix}:trakt-{trakt}")
    } else {
        format!("{prefix}:unknown")
    }
}

/// Artwork fields carry the upstream URL; `velvet-artwork` rewrites them to
/// brain-served pre-sized WebP paths.
fn media_item_from_wit(item: wit_types::CatalogItem) -> MediaItem {
    let kind = media_kind_from_wit(item.kind);
    let ids = ExternalIds {
        tmdb: item.ids.tmdb,
        imdb: cap_opt_str(item.ids.imdb),
        trakt: item.ids.trakt,
    };
    let backdrop = cap_url(item.backdrop_url);
    MediaItem {
        id: media_id(kind, &ids),
        ids,
        kind,
        title: cap_str(item.title),
        year: item.year,
        premiered: None,
        overview: cap_str(item.overview),
        rating: item.rating,
        mdblist_score: None,
        runtime_mins: item.runtime_mins,
        certification: cap_opt_str(item.certification),
        director: None,
        genres: item.genres.into_iter().take(32).map(cap_str).collect(),
        poster_path: cap_url(item.poster_url),
        landscape_path: backdrop.clone(),
        backdrop_path: backdrop,
        clearlogo_path: cap_url(item.clearlogo_url),
        trailer_youtube_key: cap_opt_str(item.trailer_youtube_key),
        original_language: normalize_original_language(item.original_language),
        palette: AdaptivePalette::default(),
        progress: None,
        up_next: None,
    }
}

fn normalize_original_language(raw: Option<String>) -> Option<String> {
    let cleaned = raw?.trim().to_ascii_lowercase().replace('_', "-");
    if cleaned.is_empty()
        || cleaned.len() > 16
        || matches!(cleaned.as_str(), "und" | "xx" | "zxx" | "mis" | "mul" | "unknown" | "none")
    {
        return None;
    }
    if !cleaned
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    Some(cleaned)
}

fn dedupe_key(item: &MediaItem) -> String {
    let family = if item.kind == MediaKind::Movie { "m" } else { "s" };
    if let Some(t) = item.ids.tmdb {
        format!("{family}:tmdb:{t}")
    } else if let Some(i) = &item.ids.imdb {
        format!("imdb:{i}")
    } else {
        format!("{family}:{}:{:?}", item.title.to_lowercase(), item.year)
    }
}

/// A lowercase BTIH: 40 hex characters, or 32 base32 characters.
pub fn is_valid_info_hash(h: &str) -> bool {
    (h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        || (h.len() == 32 && h.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7')))
}

/// A debrid-mode addon stream: no hash and no URL, only an opaque ticketed
/// id that `/streams/play` resolves on the brain.
fn ticket_candidate(addon_id: &str, raw: wit_types::RawStream, ticket: &str) -> StreamCandidate {
    StreamCandidate {
        id: addons::ticket_stream_id(addon_id, ticket),
        provider: addon_id.to_string(),
        debrid_provider: None,
        raw_title: cap_str(raw.title),
        filename: cap_opt_str(raw.filename),
        info_hash: None,
        file_idx: None,
        direct_url: None,
        size_bytes: raw.size_bytes.unwrap_or(0),
        seeders: raw.seeders.unwrap_or(0),
        cached: raw.cached_hint.unwrap_or(false),
        parsed: ParsedRelease::default(),
        score: 0,
        optical_badge: OpticalAudioBadge::Unknown,
        veto: 0,
        why: 0,
        provenance: None,
    }
}

fn stream_candidate_from_wit(plugin_id: &str, raw: wit_types::RawStream) -> Option<StreamCandidate> {
    let info_hash = raw.info_hash.map(|h| h.trim().to_ascii_lowercase()).filter(|h| is_valid_info_hash(h));
    let direct_url = raw.direct_url.filter(|u| u.starts_with("https://") && u.len() <= MAX_GUEST_STRING_BYTES);
    if info_hash.is_none() && direct_url.is_none() {
        return None;
    }
    let id = match (&info_hash, raw.file_idx) {
        (Some(h), Some(idx)) => format!("{plugin_id}:{h}:{idx}"),
        (Some(h), None) => format!("{plugin_id}:{h}"),
        (None, _) => format!("{plugin_id}:url:{:016x}", fnv1a(direct_url.as_deref().unwrap_or_default())),
    };
    Some(StreamCandidate {
        id,
        provider: plugin_id.to_string(),
        debrid_provider: None,
        raw_title: cap_str(raw.title),
        filename: cap_opt_str(raw.filename),
        info_hash,
        file_idx: raw.file_idx,
        direct_url,
        size_bytes: raw.size_bytes.unwrap_or(0),
        seeders: raw.seeders.unwrap_or(0),
        cached: raw.cached_hint.unwrap_or(false),
        parsed: ParsedRelease::default(),
        score: 0,
        optical_badge: OpticalAudioBadge::Unknown,
        veto: 0,
        why: 0,
        provenance: None,
    })
}

// ---------------------------------------------------------------------------
// Engine + precompiled artifact cache
// ---------------------------------------------------------------------------

fn base_config() -> Config {
    let mut config = Config::new();
    config.wasm_component_model(true);
    config.epoch_interruption(true);
    config
}

/// Engine with a pooling instance allocator (instantiation reuses pre-mapped
/// memory/table/stack slots instead of mmap/munmap per call). Falls back to
/// on-demand allocation if the pool's virtual reservation is refused (e.g. a
/// strict `ulimit -v` or `vm.overcommit_memory=2`).
fn build_engine() -> Result<Engine> {
    let mut pool = PoolingAllocationConfig::default();
    pool.total_component_instances(POOL_SLOTS)
        .total_core_instances(POOL_SLOTS * POOL_CORE_INSTANCES_PER_COMPONENT)
        .total_memories(POOL_SLOTS)
        .total_tables(POOL_SLOTS * POOL_TABLES_PER_COMPONENT)
        .total_stacks(POOL_SLOTS)
        .max_core_instances_per_component(POOL_CORE_INSTANCES_PER_COMPONENT)
        .max_memories_per_component(2)
        .max_tables_per_component(POOL_TABLES_PER_COMPONENT)
        .max_memories_per_module(1)
        .max_tables_per_module(POOL_TABLES_PER_COMPONENT)
        .table_elements(MAX_TABLE_ELEMENTS)
        .max_memory_size(MAX_PLUGIN_MEMORY);
    let mut config = base_config();
    config.allocation_strategy(InstanceAllocationStrategy::Pooling(pool));
    match Engine::new(&config) {
        Ok(engine) => Ok(engine),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "wasmtime pooling allocator unavailable; using on-demand allocation");
            Engine::new(&base_config()).map_err(|e| anyhow!("wasmtime engine: {e:#}"))
        }
    }
}

/// Stable tag for "artifacts produced by this engine build + config": wasmtime
/// version, target, and the engine's own compatibility hash. Any change (new
/// wasmtime, different tunables/features) yields a new cache key, and
/// `deserialize_file` re-validates compatibility on top of that.
fn engine_compat_tag(engine: &Engine) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    engine.precompile_compatibility_hash().hash(&mut hasher);
    let mut tag = <sha2::Sha256 as Digest>::new();
    tag.update(hasher.finish().to_le_bytes());
    tag.update(std::env::consts::ARCH.as_bytes());
    tag.update(std::env::consts::OS.as_bytes());
    hex(&tag.finalize()[..8])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn prepare_cache_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Precompiled artifacts are trusted native code: owner-only.
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Load a component, reusing a precompiled `.cwasm` from `cache_dir` keyed by
/// SHA-256 of the component bytes + [`engine_compat_tag`]. On a miss (or any
/// deserialize error: truncated file, version skew) the component is compiled
/// once with Cranelift, written atomically (temp + rename), and memory-mapped
/// from the cache. Returns the component, the artifact path it used, and
/// whether Cranelift ran.
fn compile_cached(
    engine: &Engine,
    path: &Path,
    cache_dir: Option<&Path>,
    compat: &str,
) -> Result<(Component, Option<PathBuf>, bool)> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let Some(cache_dir) = cache_dir else {
        let component = Component::new(engine, &bytes).map_err(|e| anyhow!("{e:#}"))?;
        return Ok((component, None, true));
    };
    let digest = sha2::Sha256::digest(&bytes);
    let artifact = cache_dir.join(format!("{}-{compat}.{CWASM_EXT}", hex(&digest[..16])));
    if artifact.is_file() {
        // SAFETY: the artifact was produced by `precompile_component` on an
        // engine with the same compatibility tag and lives in a brain-owned,
        // owner-only directory; wasmtime additionally validates the header
        // and engine compatibility and errors (we then rebuild) on mismatch.
        match unsafe { Component::deserialize_file(engine, &artifact) } {
            Ok(component) => {
                tracing::debug!(path = %path.display(), artifact = %artifact.display(), "loaded precompiled plugin");
                return Ok((component, Some(artifact), false));
            }
            Err(e) => {
                tracing::warn!(artifact = %artifact.display(), error = %format!("{e:#}"), "stale plugin artifact; recompiling");
                let _ = std::fs::remove_file(&artifact);
            }
        }
    }
    let serialized = engine.precompile_component(&bytes).map_err(|e| anyhow!("{e:#}"))?;
    match write_artifact(&artifact, &serialized) {
        // SAFETY: as above; we just wrote this artifact from this engine.
        Ok(()) => match unsafe { Component::deserialize_file(engine, &artifact) } {
            Ok(component) => return Ok((component, Some(artifact), true)),
            Err(e) => tracing::warn!(artifact = %artifact.display(), error = %format!("{e:#}"), "fresh plugin artifact unreadable"),
        },
        Err(e) => tracing::warn!(artifact = %artifact.display(), error = %e, "failed to cache plugin artifact"),
    }
    // SAFETY: `serialized` came from `precompile_component` on this engine.
    let component = unsafe { Component::deserialize(engine, &serialized) }.map_err(|e| anyhow!("{e:#}"))?;
    Ok((component, None, true))
}

/// Return freed heap pages to the OS (glibc only; a no-op elsewhere).
fn release_freed_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: glibc's malloc_trim takes no pointers and is thread-safe.
        unsafe {
            malloc_trim(0);
        }
    }
}

fn write_artifact(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.with_context(|| format!("write {}", path.display()))
}

/// Remove `.cwasm` artifacts (and orphaned temp files) not used by this load.
fn prune_cache_dir(dir: &Path, live: &HashSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let ours = path.extension().is_some_and(|e| e == CWASM_EXT) || name.contains(".tmp-");
        if ours && !live.contains(&path) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Plugin directory entries above the size cap are skipped and the list is
/// truncated to [`MAX_PLUGINS`].
fn select_plugin_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in paths {
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_PLUGIN_FILE_BYTES => out.push(path),
            Ok(meta) => tracing::warn!(path = %path.display(), bytes = meta.len(), "plugin exceeds size cap or is not a file; skipping"),
            Err(e) => tracing::warn!(path = %path.display(), error = %e, "plugin unreadable; skipping"),
        }
        if out.len() >= MAX_PLUGINS {
            tracing::warn!(max = MAX_PLUGINS, "plugin count cap reached; ignoring remaining plugins");
            break;
        }
    }
    out
}

/// Truncate a guest string to [`MAX_GUEST_STRING_BYTES`] on a char boundary.
fn cap_str(mut s: String) -> String {
    if s.len() > MAX_GUEST_STRING_BYTES {
        let mut cut = MAX_GUEST_STRING_BYTES;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
    s
}

fn cap_opt_str(s: Option<String>) -> Option<String> {
    s.map(cap_str)
}

/// URLs are dropped (not truncated) when oversized: a cut URL is just broken.
fn cap_url(s: Option<String>) -> Option<String> {
    s.filter(|u| u.len() <= MAX_GUEST_STRING_BYTES)
}

fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_hash_validation() {
        assert!(is_valid_info_hash("61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c9"));
        assert!(!is_valid_info_hash("61065ea115b7cc3e8db9fb5ab1f6f327f08bd1cz"));
        assert!(!is_valid_info_hash("../../etc/passwd"));
    }

    #[test]
    fn media_ids() {
        let ids = ExternalIds { tmdb: Some(603), imdb: Some("tt0133093".into()), trakt: None };
        assert_eq!(media_id(MediaKind::Movie, &ids), "movie:603");
        let ids = ExternalIds { tmdb: None, imdb: Some("tt0944947".into()), trakt: Some(1) };
        assert_eq!(media_id(MediaKind::Series, &ids), "series:tt0944947");
    }

    #[test]
    fn guest_strings_and_paths_are_capped() {
        let long = "é".repeat(MAX_GUEST_STRING_BYTES);
        let capped = cap_str(long);
        assert!(capped.len() <= MAX_GUEST_STRING_BYTES);
        assert!(capped.chars().all(|c| c == 'é'));
        assert_eq!(cap_str("short".into()), "short");
        assert!(cap_url(Some("x".repeat(MAX_GUEST_STRING_BYTES + 1))).is_none());

        let dir = std::env::temp_dir().join(format!("velvet-plugin-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut paths = Vec::new();
        for i in 0..(MAX_PLUGINS + 3) {
            let p = dir.join(format!("p{i:02}.component.wasm"));
            std::fs::write(&p, b"\0asm").unwrap();
            paths.push(p);
        }
        let big = dir.join("big.component.wasm");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(MAX_PLUGIN_FILE_BYTES + 1).unwrap();
        let mut all = vec![big.clone()];
        all.extend(paths);
        let selected = select_plugin_paths(all);
        assert_eq!(selected.len(), MAX_PLUGINS);
        assert!(!selected.contains(&big));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn epoch_ticker_parks_while_no_guest_call_is_active() {
        let engine = build_engine().unwrap();
        let ticker = EpochTicker::spawn(engine).unwrap();
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(ticker.ticks(), 0, "idle ticker must not wake");
        let guard = ticker.enter();
        let nested = ticker.enter();
        assert_eq!(ticker.active(), 2);
        std::thread::sleep(Duration::from_millis(80));
        assert!(ticker.ticks() >= 2, "active call must advance epochs (ticks={})", ticker.ticks());
        drop(nested);
        drop(guard);
        assert_eq!(ticker.active(), 0);
        std::thread::sleep(EPOCH_TICK * 3);
        let parked_at = ticker.ticks();
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(ticker.ticks(), parked_at, "ticker must park again once idle");
        ticker.stop();
    }

    // Pre-encoded minimal WebAssembly binary modules so unit tests do not pull in
    // wasmtime's `wat` feature (which previously forced a second full wasmtime build).
    const WASM_OK_MEM1_TAB10: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x04, 0x04, 0x01, 0x70, 0x00, 0x0a,
        0x05, 0x03, 0x01, 0x00, 0x01,
    ]; // (module (memory 1) (table 10 funcref))
    const WASM_BIG_MEM_2064: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x05, 0x04, 0x01, 0x00, 0x90, 0x10,
    ]; // (module (memory 2064))
    const WASM_TWO_MEMS: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x05, 0x05, 0x02, 0x00, 0x01, 0x00, 0x01,
    ]; // (module (memory 1) (memory 1))
    const WASM_HUGE_TABLE_20000: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x04, 0x06, 0x01, 0x70, 0x00, 0xa0,
        0x9c, 0x01,
    ]; // (module (table 20000 funcref))

    #[test]
    fn pooling_engine_builds_and_instantiates() {
        let engine = build_engine().unwrap();
        let mut store = Store::new(&engine, plugin_store_limits());
        store.limiter(|l| l);
        let module = wasmtime::Module::new(&engine, WASM_OK_MEM1_TAB10).unwrap();
        // Repeated instantiate/drop cycles reuse pool slots instead of leaking them.
        for _ in 0..(POOL_SLOTS * 3) {
            let mut store = Store::new(&engine, plugin_store_limits());
            store.limiter(|l| l);
            wasmtime::Instance::new(&mut store, &module, &[]).unwrap();
        }
        // A memory above the per-plugin cap is refused by the pool as well
        // (already when the module is validated against the pool).
        let refused = wasmtime::Module::new(&engine, WASM_BIG_MEM_2064)
            .map_or(true, |m| wasmtime::Instance::new(&mut store, &m, &[]).is_err());
        assert!(refused);
    }

    #[test]
    fn store_limits_cap_memories_and_tables() {
        let mut config = Config::new();
        config.wasm_component_model(true);
        let engine = Engine::new(&config).unwrap();
        let mut store = Store::new(&engine, plugin_store_limits());
        store.limiter(|l| l);
        // Two memories in one module exceed `memories(1)`.
        let two = wasmtime::Module::new(&engine, WASM_TWO_MEMS);
        if let Ok(module) = two {
            assert!(wasmtime::Instance::new(&mut store, &module, &[]).is_err());
        }
        let mut store = Store::new(&engine, plugin_store_limits());
        store.limiter(|l| l);
        let huge_table = wasmtime::Module::new(&engine, WASM_HUGE_TABLE_20000).unwrap();
        assert!(wasmtime::Instance::new(&mut store, &huge_table, &[]).is_err());
        let mut store = Store::new(&engine, plugin_store_limits());
        store.limiter(|l| l);
        // 129 MiB initial memory (2064 pages) exceeds the 128 MiB cap.
        let big_mem = wasmtime::Module::new(&engine, WASM_BIG_MEM_2064).unwrap();
        assert!(wasmtime::Instance::new(&mut store, &big_mem, &[]).is_err());
        let mut store = Store::new(&engine, plugin_store_limits());
        store.limiter(|l| l);
        let ok = wasmtime::Module::new(&engine, WASM_OK_MEM1_TAB10).unwrap();
        assert!(wasmtime::Instance::new(&mut store, &ok, &[]).is_ok());
    }
}
