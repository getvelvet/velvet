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

mod adapter_secrets;
mod addon_caps;
mod addon_catalogs;
mod addon_subtitles;
mod addons;
mod artifact_cache;
mod bindings;
pub mod egress;
mod evidence;
mod load_stats;
mod policy;
mod radar;
mod relay;
mod target;
mod transport;
mod v2;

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
    AdaptivePalette, AddonInfo, ExternalIds, MediaItem, MediaKind, OpticalAudioBadge,
    ParsedRelease, ProviderStatus, StreamCandidate,
};
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime::{
    Config, Engine, InstanceAllocationStrategy, PoolingAllocationConfig, Store, StoreLimits,
    StoreLimitsBuilder,
};

pub use adapter_secrets::{
    AdapterSecret, DEFAULT_ADAPTER_TIMEOUT_MS, MAX_ADAPTER_TIMEOUT_MS, MAX_ADAPTERS,
    MIN_ADAPTER_TIMEOUT_MS, adapter_timeout_ms, is_reserved_adapter_id, valid_adapter_id,
};
pub use addon_caps::{CatalogDescriptor, MAX_ADDON_CATALOG_SELECTION};
pub use addon_catalogs::{
    ADDON_CATALOG_FEED_PREFIX, AddonCatalogFeed, AddonCatalogLookup, AddonCatalogSource,
    AddonShelves, CATALOG_PAGE_SIZE, CatalogPage, KITSU_ONLY_PREFIX, MAX_ADDON_CATALOG_FEED_BYTES,
    UnreadAddonCatalog, addon_catalog_feed_id, catalog_key, clean_catalog_selection,
    is_addon_catalog_feed, parse_addon_catalog_feed, section_for_catalog_type, valid_catalog_key,
};
pub use addon_subtitles::{
    AddonSubtitle, AddonSubtitleSource, FetchedSubtitle, Validation, normalize_subtitle_lang,
};
pub use addons::aiomanager::{
    AioManagerApiKey, AioManagerError, AioManagerUrl, HYDRA_TIMEOUT, HydraAddon, HydraCollection,
    MAX_HYDRA_ADDONS, MAX_HYDRA_RESPONSE_BYTES, fallback_addon_label, is_private_network_url_error,
    sanitize_hydra_label,
};
pub use addons::{
    AddonError, AddonSecret, AddonUrl, AddonUrlError, DEFAULT_ADDON_TIMEOUT, MAX_ADDON_TIMEOUT_MS,
    MAX_ADDONS, MIN_ADDON_TIMEOUT_MS, ManifestProbe, NetworkScope, PLAYBACK_TIMEOUT, PlaybackError,
    Refusal, StreamSample, Unsupported, addon_id_from_name, addon_timeout, is_reserved_addon_id,
    normalize_addon_url, sanitize_label, valid_addon_id,
};
use addons::{PlaybackTickets, StremioAddon};
use artifact_cache::hex;
use artifact_cache::{ArtifactCache, EngineIdentity, Lookup};
use bindings::v2 as b2;
use bindings::{catalog, debrid, scraper, wit_http, wit_types};
pub use evidence::{
    ChangeEvidence, EvidenceFailure, EvidenceOp, EvidencePage, EvidencePageRequest,
};
pub use load_stats::{LoadCounters, load_counters};
pub use policy::{KNOWN_SLOTS, SlotSpec, is_known_slot, looks_like_jwt, secret_for_slot};
pub use relay::{
    AddonPlayback, AddonRelay, OpenedRelay, RelayBody, RelayBodyError, RelayHold, RelayId,
    RelayKind, RelaySpan, RelayStop, SelfServedKind,
};
pub use target::{AnimeIds, ScrapeTarget};
pub use transport::{
    ADDON_POLICY_REFUSAL, ByteStream, HttpTransport, MAX_RESPONSE_BYTES, OutboundRequest,
    OutboundResponse, ReqwestTransport, StreamError, StreamRequest, StreamResponse,
};
pub use v2::{
    Abi, AccountHash, CacheAnswer, DebridCaps, DebridFailure, FetchFailure, FileSelector, HashPage,
    HealthObserver, InventoryFile, MAX_ACCOUNT_HASHES_PER_PAGE, MAX_INVENTORY_FILES, MeterSnapshot,
    OP_NAMES, ScrapeHints, SelectedFile, TorrentInventory, canonical_info_hash,
};
use v2::{CallContext, CallMode};

/// Per-plugin budget for one scrape fan-out; a slow scraper never stalls playback.
pub const SCRAPE_TIMEOUT: Duration = Duration::from_secs(3);
const CATALOG_TIMEOUT: Duration = Duration::from_secs(10);
const CACHE_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// Ignore scheduling jitter in the shared five-second phase. A quarter
/// second lost to earlier batches or local queueing is material.
const CACHE_CHECK_LOCAL_DELAY: Duration = Duration::from_millis(250);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(20);
/// Budget for a v2 `inspect` or one `account-hashes` page.
const INSPECT_TIMEOUT: Duration = Duration::from_secs(8);
/// Prepaid upstream requests for one v2 `inspect` call.
pub const INSPECT_ALLOWANCE: u32 = 4;
/// Prepaid upstream requests for one v2 `account-hashes` page.
pub const ACCOUNT_PAGE_ALLOWANCE: u32 = 1;
/// v1 debrid resolves keep today's charge.
pub const V1_RESOLVE_ALLOWANCE: u32 = 5;
/// Account refs kept for the account-ref resolve fast path.
const MAX_ACCOUNT_REFS: usize = 16_384;
const META_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const DEFAULT_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const MAX_FETCH_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const MAX_FETCHES_PER_CALL: u32 = 64;
pub(crate) const MAX_REQUEST_BODY: usize = 1024 * 1024;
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
/// How long what a play found is reused for the same ticket: the debrid
/// file it was redirected to, or the relay that was started for it. A play
/// of the same ticket after that asks the addon again, and a relay it
/// starts is a new one: the first viewer's is left alone. A relay nobody
/// is playing is kept for exactly this long, so that stopping and pressing
/// play again inside the window costs the addon nothing.
pub(crate) const PLAYBACK_REUSE: Duration = Duration::from_secs(10 * 60);
/// How long a ticket answers "busy" by itself after its stream could not
/// be relayed for want of room. The addon was asked, and asking again may
/// cost a download.
const RELAY_BUSY_HOLD: Duration = Duration::from_secs(30);
/// How far past the deadline a play waits for its attempt's answer. The
/// attempt itself always ends by the deadline.
const PLAYBACK_JOIN_GRACE: Duration = Duration::from_secs(1);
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
    /// User-configured media-server adapters by id (`[adapters.<id>]` in
    /// `secrets.toml`). URLs and tokens/passwords are secrets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapters: BTreeMap<String, AdapterSecret>,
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
    /// Provider ABI the component implements: `0.1` or `0.2`.
    #[serde(default)]
    pub abi: String,
    /// Declared outbound host allowlist (never credentials).
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
}

/// Where a resolved stream's bytes live.
///
/// A `Direct` link is public and credential-free, safe to hand to a player.
/// A `Relayed` link carries a provider credential (such as TorBox's
/// `?token=<api_key>` CDN URL) and stays sealed inside `velvet-plugins`: the
/// brain must serve it through a signed media grant and never expose the
/// upstream URL to any client or log.
#[derive(Clone)]
pub enum PlaybackTarget {
    Direct {
        url: String,
        headers: Vec<(String, String)>,
    },
    Relayed(AddonRelay),
}

impl std::fmt::Debug for PlaybackTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Direct { url, headers } => {
                let host = url::Url::parse(url)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_string));
                let names: Vec<&str> = headers.iter().map(|(name, _)| name.as_str()).collect();
                f.debug_struct("Direct")
                    .field("host", &host)
                    .field("headers", &names)
                    .finish()
            }
            Self::Relayed(relay) => f.debug_tuple("Relayed").field(relay).finish(),
        }
    }
}

#[derive(Clone)]
pub struct ResolvedPlayback {
    pub target: PlaybackTarget,
    pub filename: Option<String>,
    pub size_bytes: Option<u64>,
    /// The file a v2 provider says it served (`None` from v1 providers).
    pub selected: Option<SelectedFile>,
    /// When the direct URL stops working (Unix seconds), when known.
    pub expires_at_epoch: Option<u64>,
    /// The play may have been served from a torrent already in the user's
    /// account (an account-ref resolve): its success says nothing about the
    /// provider's shared cache, so it must not be recorded as cache truth.
    pub account_scoped: bool,
}

impl ResolvedPlayback {
    /// Convenience constructor for a public, credential-free direct URL.
    pub fn direct(
        direct_url: String,
        headers: Vec<(String, String)>,
        filename: Option<String>,
        size_bytes: Option<u64>,
        selected: Option<SelectedFile>,
        expires_at_epoch: Option<u64>,
        account_scoped: bool,
    ) -> Self {
        Self {
            target: PlaybackTarget::Direct {
                url: direct_url,
                headers,
            },
            filename,
            size_bytes,
            selected,
            expires_at_epoch,
            account_scoped,
        }
    }

    /// The direct URL, when this playback is public and credential-free.
    /// Always `None` for sealed/relayed targets.
    pub fn direct_url(&self) -> Option<&str> {
        match &self.target {
            PlaybackTarget::Direct { url, .. } => Some(url.as_str()),
            PlaybackTarget::Relayed(_) => None,
        }
    }

    /// Upstream headers for direct playback (always empty for relayed targets).
    pub fn headers(&self) -> &[(String, String)] {
        match &self.target {
            PlaybackTarget::Direct { headers, .. } => headers.as_slice(),
            PlaybackTarget::Relayed(_) => &[],
        }
    }

    /// The relay handle, when this playback must be served through Velvet Brain.
    pub fn relay(&self) -> Option<&AddonRelay> {
        match &self.target {
            PlaybackTarget::Relayed(relay) => Some(relay),
            PlaybackTarget::Direct { .. } => None,
        }
    }
}

/// Prints the target's host/relay summary only: direct URLs can be download
/// capabilities, relayed URLs stay sealed inside `velvet-plugins`, and
/// untrusted filenames are omitted.
impl std::fmt::Debug for ResolvedPlayback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedPlayback")
            .field("target", &self.target)
            .field("has_filename", &self.filename.is_some())
            .field("size_bytes", &self.size_bytes)
            .field("selected", &self.selected)
            .field("expires_at_epoch", &self.expires_at_epoch)
            .field("account_scoped", &self.account_scoped)
            .finish()
    }
}

/// Per-provider debrid cache answers for one batch of hashes.
#[derive(Debug, Clone, Default)]
pub struct DebridCacheCheck {
    /// Normalized (lowercase) hashes in the order each answer lists them.
    pub hashes: Vec<String>,
    /// Normalized hash -> the caller's original spelling.
    pub originals: HashMap<String, String>,
    /// `(provider id, answer)` in plugin load order. An `Ok` holds one answer
    /// per hash; an `Err` is a failed or malformed check, never "not cached".
    pub outcomes: Vec<(String, Result<Vec<CacheAnswer>, DebridFailure>)>,
    /// `(provider id, upstream requests)` for each provider asked.
    pub meters: Vec<(String, MeterSnapshot)>,
}

// ---------------------------------------------------------------------------
// Store state + capability-gated http host import
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct HostContext {
    secrets: SecretConfig,
    transport: Arc<dyn HttpTransport>,
    redactions: Vec<Vec<u8>>,
    /// Raw secret values matched through escapes in v2 responses.
    secret_values: Vec<Vec<u8>>,
    /// Every spelling of every secret, compiled for content served verbatim.
    secret_matcher: Arc<policy::SecretMatcher>,
    /// Bumped on credential or supplier route changes. In-flight stores
    /// retain the generation they started with.
    generation: u64,
    /// Last credential change. A component reload cannot let a new resolve
    /// race an outstanding cleanup on the same account.
    account_generation: u64,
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
        Self {
            public: transport.clone(),
            private: transport,
        }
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
    /// A single target-bound public lookup. Set before guest instantiation
    /// and never removed from the store, even after spending the permit.
    radar: Option<radar::Permit>,
    /// ABI, network mode, prepaid allowance and meter of this call.
    call: CallContext,
}

impl wit_http::Host for PluginState {
    async fn fetch(&mut self, req: wit_http::Request) -> Result<wit_http::Response, String> {
        self.fetches += 1;
        if self.fetches > MAX_FETCHES_PER_CALL {
            return Err(format!(
                "fetch budget of {MAX_FETCHES_PER_CALL} requests per call exhausted"
            ));
        }
        if self.radar.is_some() {
            return radar::fetch_v1(self, req).await;
        }
        let mut url = policy::authorize_url(&req.url, &self.allowed_hosts)?;
        let method = req.method.to_ascii_uppercase();
        if !matches!(
            method.as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD"
        ) {
            return Err(format!("method '{method}' denied"));
        }
        if req
            .body
            .as_ref()
            .is_some_and(|b| b.len() > MAX_REQUEST_BODY)
        {
            return Err("request body too large".into());
        }
        let mut headers: Vec<(String, String)> = req
            .headers
            .into_iter()
            .filter(|h| policy::header_allowed(&h.name))
            .map(|h| (h.name, h.value))
            .collect();
        if let Some(slot) = req.auth_slot.as_deref() {
            let injections = policy::credential_injections(
                slot,
                &method,
                &url,
                &self.plugin_id,
                &self.roles,
                &self.ctx.secrets,
            )?;
            policy::apply_injections(&mut url, &mut headers, injections);
        }
        let timeout = match req.timeout_ms {
            0 => DEFAULT_FETCH_TIMEOUT,
            ms => Duration::from_millis(ms as u64).min(MAX_FETCH_TIMEOUT),
        };
        tracing::debug!(plugin = %self.plugin_id, %method, host = url.host_str().unwrap_or(""), "plugin fetch");
        // Counted for the caller's budget settlement; v1 policy is unchanged.
        self.call.meter.dispatched_untagged();
        let rd_availability = req.auth_slot.as_deref() == Some("realdebrid")
            && url
                .path()
                .starts_with("/rest/1.0/torrents/instantAvailability/");
        let outbound = OutboundRequest {
            method,
            url,
            headers,
            body: req.body,
            timeout,
        };
        let needles = &self.ctx.redactions;
        // Credentialed requests never auto-follow redirects, preventing a 3xx
        // hop from bypassing `credential_route_allowed` (matching v2).
        let dispatched = if req.auth_slot.is_some() {
            self.ctx.transport.send_no_redirect(outbound)
        } else {
            self.ctx.transport.send(outbound)
        };
        let send = transport::RESPONSE_OBSERVER.scope(self.call.meter.clone(), dispatched);
        let resp = match tokio::time::timeout(timeout + transport::TRANSPORT_GRACE, send).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(e)) => {
                self.call.meter.fail(FetchFailure::Transport);
                return Err(policy::redact_string(e, needles, &self.ctx.secret_values));
            }
            Err(_) => {
                self.call.meter.fail(FetchFailure::Timeout);
                return Err(format!(
                    "request timed out after {} ms",
                    timeout.as_millis()
                ));
            }
        };
        // Observational for v1: the brain's backoff sees a 429 however the
        // guest words its error.
        self.call.meter.observe(resp.status, &resp.headers);
        self.call
            .meter
            .body(resp.status, &resp.body, false, rd_availability);
        if resp.body.len() > MAX_RESPONSE_BYTES {
            return Err(format!("response exceeds {MAX_RESPONSE_BYTES} bytes"));
        }
        // Literal, form-encoded and escaped spellings, as for v2 (the v1 WIT
        // and route policy are unchanged; only echoed secrets differ).
        let encoded = &self.ctx.secret_values;
        let body = v2::scrub_body(resp.body, needles, encoded, MAX_RESPONSE_BYTES)?;
        Ok(wit_http::Response {
            status: resp.status,
            headers: resp
                .headers
                .into_iter()
                .map(|(name, value)| wit_http::Header {
                    name: policy::redact_string(name, needles, encoded),
                    value: policy::redact_string(value, needles, encoded),
                })
                .collect(),
            body,
        })
    }
}

impl wit_types::Host for PluginState {}

// ---------------------------------------------------------------------------
// Loaded plugins
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum PluginKind {
    #[cfg(test)]
    TestScraper,
    #[cfg(test)]
    TestCatalog,
    Catalog(catalog::CatalogPluginPre<PluginState>),
    Scraper(scraper::ScraperPluginPre<PluginState>),
    Debrid(debrid::DebridPluginPre<PluginState>),
    EvidenceV2(
        b2::evidence::EvidencePluginPre<PluginState>,
        Arc<Vec<b2::wit_evidence::Capability>>,
    ),
    ScraperV2(
        b2::scraper::ScraperPluginPre<PluginState>,
        Arc<Vec<b2::wit_scraper::KeyKind>>,
    ),
    DebridV2(b2::debrid::DebridPluginPre<PluginState>, DebridCaps),
}

impl PluginKind {
    fn world_roles(&self) -> &'static [&'static str] {
        match self {
            #[cfg(test)]
            PluginKind::TestScraper => &["scraper"],
            #[cfg(test)]
            PluginKind::TestCatalog => policy::CATALOG_ROLES,
            PluginKind::Catalog(_) | PluginKind::EvidenceV2(..) => policy::CATALOG_ROLES,
            PluginKind::Scraper(_) | PluginKind::ScraperV2(..) => &["scraper"],
            PluginKind::Debrid(_) | PluginKind::DebridV2(..) => policy::DEBRID_ROLES,
        }
    }

    fn abi(&self) -> Abi {
        match self {
            #[cfg(test)]
            PluginKind::TestScraper | PluginKind::TestCatalog => Abi::V1,
            PluginKind::Catalog(_) | PluginKind::Scraper(_) | PluginKind::Debrid(_) => Abi::V1,
            PluginKind::EvidenceV2(..) | PluginKind::ScraperV2(..) | PluginKind::DebridV2(..) => {
                Abi::V2
            }
        }
    }

    fn is_scraper(&self) -> bool {
        matches!(self, PluginKind::Scraper(_) | PluginKind::ScraperV2(..))
    }

    fn is_debrid(&self) -> bool {
        matches!(self, PluginKind::Debrid(_) | PluginKind::DebridV2(..))
    }
}

struct LoadedPlugin {
    info: LoadedPluginInfo,
    roles: Arc<Vec<String>>,
    allowed_hosts: Arc<Vec<String>>,
    kind: PluginKind,
    /// SHA-256 prefix of the component bytes (binds evidence handles to
    /// the exact build that minted them).
    digest: [u8; 8],
    /// Full SHA-256 of the component bytes: its identity in the compiled
    /// component memo (see [`EngineShared`]).
    sha256: [u8; 32],
    /// Host-verified built-in curation authority (never derived from guest `meta.id` alone).
    trusted_curation: bool,
}

impl LoadedPlugin {
    /// The network contract for a call to this plugin: v1 plugins always run
    /// under the frozen v1 rules; v2 plugins under `mode` and `allowance`.
    fn call(&self, mode: CallMode, allowance: Option<u32>) -> CallContext {
        match self.kind.abi() {
            Abi::V1 => CallContext::v1(),
            Abi::V2 => CallContext::v2(mode, allowance),
        }
    }
}

/// Credential-dependent plugin routing, swapped atomically with secrets.
#[derive(Default)]
struct PluginRoutes {
    /// Stamped under the context write lock so every route selection reads
    /// the component and both generations in one snapshot.
    provider_generation: u64,
    /// Also covers catalogs and evidence providers, which do not affect playback.
    health_generation: u64,
    plugins: Arc<[Arc<LoadedPlugin>]>,
    scrapers: Arc<[Arc<LoadedPlugin>]>,
    /// Configured catalog plugins, TMDb first.
    catalogs: Arc<[Arc<LoadedPlugin>]>,
    /// Configured debrid plugins in load order.
    debrids: Arc<[Arc<LoadedPlugin>]>,
    /// Validated custom Stremio addons, sorted by id.
    addons: Arc<[Arc<StremioAddon>]>,
    /// Display-safe entry for every configured addon (valid or not).
    addon_listing: Arc<[AddonInfo]>,
}

impl PluginRoutes {
    /// Load order decides which provider wins. The filename participates in
    /// Radar's permit, and a replacement can keep its ID and version.
    fn same_components(a: &[Arc<LoadedPlugin>], b: &[Arc<LoadedPlugin>]) -> bool {
        a.len() == b.len()
            && a.iter().zip(b).all(|(a, b)| {
                a.sha256 == b.sha256
                    && a.info.id == b.info.id
                    && a.info.path.file_name() == b.info.path.file_name()
                    && a.allowed_hosts == b.allowed_hosts
                    && match (&a.kind, &b.kind) {
                        (PluginKind::DebridV2(_, x), PluginKind::DebridV2(_, y)) => x == y,
                        (PluginKind::ScraperV2(_, x), PluginKind::ScraperV2(_, y)) => x == y,
                        (PluginKind::EvidenceV2(_, x), PluginKind::EvidenceV2(_, y)) => x == y,
                        _ => true,
                    }
            })
    }

    fn same_sources(&self, other: &Self) -> bool {
        Self::same_components(&self.scrapers, &other.scrapers)
            && Self::same_components(&self.debrids, &other.debrids)
    }
}

struct Inner {
    observer: std::sync::OnceLock<Arc<dyn HealthObserver>>,
    /// The engine, its epoch ticker and compiled components, shared with
    /// this host's validation siblings.
    shared: Arc<EngineShared>,
    /// `shared.engine` (a handle to the same engine).
    engine: Engine,
    ctx: Arc<RwLock<Arc<HostContext>>>,
    routes: RwLock<Arc<PluginRoutes>>,
    reload: tokio::sync::Mutex<()>,
    cache: CompileCache,
    /// `shared.ticker`.
    ticker: Arc<EpochTicker>,
    /// A validation sibling: borrows another host's engine, never decides
    /// which compiled components stay in memory, and has no artifact cache.
    sibling: bool,
    call_permits: Arc<Semaphore>,
    addon_transports: AddonTransports,
    /// `[scrapers] builtin`: run the bundled Wasm scrapers.
    builtin_scrapers: AtomicBool,
    /// Respect a scraper's Retry-After across background searches.
    radar_cooldowns: radar::Cooldowns,
    /// Concurrent custom-addon scrapes across all resolves, bounding the
    /// memory held by in-flight addon responses.
    addon_permits: Arc<Semaphore>,
    /// The number of each configured addon's current incarnation, assigned
    /// when routes are published. Locked through the publication, so the
    /// numbers and the routes that carry them change as one.
    incarnations: Mutex<addons::Incarnations>,
    /// Debrid-mode addon links behind ticketed candidate ids.
    tickets: Arc<Mutex<PlaybackTickets>>,
    /// Concurrent ticket resolutions (each may make an addon add a torrent
    /// to the user's debrid account).
    playback_permits: Arc<Semaphore>,
    /// What failed plays may still cost each addon: its rate-limit
    /// cool-down and its per-title retry budget.
    playback_limits: Mutex<addons::PlaybackLimits>,
    /// Streams the addons serve themselves that are being played through
    /// the brain. Their links never leave this crate.
    relays: Mutex<relay::RelayRegistry>,
    /// Provider generation (see [`HostContext::generation`]).
    generation: std::sync::atomic::AtomicU64,
    /// `(provider, info hash) -> (account ref, generation)` from v2
    /// `account-hashes`, handed back to `resolve`.
    account_refs: Mutex<AccountRefs>,
    /// Evidence cursor and ETag handles.
    evidence_handles: Mutex<evidence::Handles>,
    /// Manifest capabilities (`resources`, `types`, `idPrefixes`) of the
    /// configured addons, refreshed off the warm scrape path.
    caps: Arc<addon_caps::CapsCache>,
    /// Addon subtitle URLs behind opaque tickets (never handed out).
    subtitle_tickets: Arc<Mutex<addon_subtitles::SubtitleTickets>>,
    /// Per-torrent `(account_generation, info_hash)` settlement barrier for
    /// TorBox mutating resolves: blocks overlapping resolves (including across
    /// LAN/remote or different files in the same torrent) until any newly
    /// created torrent is either kept or deleted.
    torbox_pending: Mutex<HashMap<(u64, String), tokio::sync::watch::Receiver<bool>>>,
}

/// Bounded map of account refs (oldest evicted first).
#[derive(Default)]
struct AccountRefs {
    map: HashMap<(String, String), (String, u64)>,
    order: std::collections::VecDeque<(String, String)>,
}

impl AccountRefs {
    /// Record a ref read under `generation`; never over one a newer
    /// account published (a late page from rotated credentials loses).
    fn insert(&mut self, provider: &str, hash: &str, account_ref: String, generation: u64) {
        let key = (provider.to_string(), hash.to_string());
        if self.map.get(&key).is_some_and(|(_, g)| *g > generation) {
            return;
        }
        if self
            .map
            .insert(key.clone(), (account_ref, generation))
            .is_none()
        {
            self.order.push_back(key);
        }
        while self.map.len() > MAX_ACCOUNT_REFS {
            match self.order.pop_front() {
                Some(old) => {
                    self.map.remove(&old);
                }
                None => break,
            }
        }
    }

    fn get(&self, provider: &str, hash: &str, generation: u64) -> Option<String> {
        self.map
            .get(&(provider.to_string(), hash.to_string()))
            .filter(|(_, g)| *g == generation)
            .map(|(r, _)| r.clone())
    }

    /// Forget the ref only when it belongs to `generation`: a late failure
    /// under old credentials never evicts a ref the new account published.
    fn remove(&mut self, provider: &str, hash: &str, generation: u64) {
        let key = (provider.to_string(), hash.to_string());
        if self.map.get(&key).is_some_and(|(_, g)| *g == generation) {
            self.map.remove(&key);
            self.order.retain(|k| k != &key);
        }
    }

    /// Drop every ref read under a generation older than `current`.
    fn retire_before(&mut self, current: u64) {
        self.map.retain(|_, (_, g)| *g >= current);
        let map = &self.map;
        self.order.retain(|k| map.contains_key(k));
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if self.sibling {
            // Whatever this validation compiled and the engine's own host
            // did not go on to publish is of no further use.
            self.shared.clear_staging();
        }
    }
}

/// How a host may use a directory of precompiled `.cwasm` artifacts.
#[derive(Clone, Debug, Default)]
pub enum CompileCache {
    /// Compile in memory on every load.
    #[default]
    None,
    /// Reuse artifacts that are already there; never create, replace or
    /// remove one. For inspection alongside a running brain.
    ReadOnly(PathBuf),
    /// Reuse artifacts, write the ones that are missing, and collect the
    /// ones no longer used.
    ReadWrite(PathBuf),
}

impl CompileCache {
    /// Open the cache for one load. A cache that cannot be trusted or
    /// reached is not an error: the load compiles in memory instead.
    fn open(&self) -> Option<ArtifactCache> {
        let (dir, access) = match self {
            CompileCache::None => return None,
            CompileCache::ReadOnly(dir) => (dir, artifact_cache::Access::ReadOnly),
            CompileCache::ReadWrite(dir) => (dir, artifact_cache::Access::ReadWrite),
        };
        match ArtifactCache::open(dir, access) {
            Ok(cache) => Some(cache),
            Err(e) if access == artifact_cache::Access::ReadWrite => {
                tracing::warn!(dir = %dir.display(), error = %format!("{e:#}"), "plugin compile cache unavailable; compiling in memory");
                None
            }
            Err(e) => {
                tracing::debug!(dir = %dir.display(), error = %format!("{e:#}"), "no reusable plugin compile cache; compiling in memory");
                None
            }
        }
    }
}

/// Engine-scoped state shared by a host and its validation siblings.
///
/// A compiled [`Component`] is only usable with the engine that built it, so
/// everything that must outlive a single host lives here: the engine, the one
/// thread that advances its epoch, and a memo of the components already
/// compiled for it. The memo is what makes installing a plugin cost one
/// Cranelift compilation per *new* component: validation and the live reload
/// both find every component they have seen before.
struct EngineShared {
    engine: Engine,
    /// What the engine compiles components into (keys the artifact cache).
    identity: EngineIdentity,
    ticker: Arc<EpochTicker>,
    memo: Mutex<ComponentMemo>,
}

#[derive(Default)]
struct ComponentMemo {
    /// Compiled components the engine's own (non-sibling) host currently routes
    /// to. Only updated upon route publication.
    live: HashMap<[u8; 32], Component>,
    /// Transient compiled components produced by a completed sibling validation
    /// reload; cleared as soon as the sibling drops or the live host publishes.
    staging: HashMap<[u8; 32], Component>,
}

impl EngineShared {
    fn new() -> Result<Arc<Self>> {
        let (engine, flags) = build_engine()?;
        let identity = EngineIdentity::of(&engine, flags);
        let ticker = EpochTicker::spawn(engine.clone())?;
        Ok(Arc::new(Self {
            engine,
            identity,
            ticker,
            memo: Mutex::default(),
        }))
    }

    fn memo(&self) -> std::sync::MutexGuard<'_, ComponentMemo> {
        self.memo.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn remembered(&self, sha256: &[u8; 32]) -> Option<Component> {
        let memo = self.memo();
        memo.live
            .get(sha256)
            .or_else(|| memo.staging.get(sha256))
            .cloned()
    }

    /// Record components validated by a sibling reload for adoption by the
    /// immediately following live reload. Never called from a blocking compile
    /// worker, so a cancelled or failed validation never leaks into the memo.
    fn set_staging(&self, staged: HashMap<[u8; 32], Component>) {
        self.memo().staging = staged;
    }

    fn clear_staging(&self) {
        self.memo().staging.clear();
    }

    /// The engine's own host published `live`: keep exactly those and drop
    /// any transient sibling staging entries.
    fn commit_live(&self, live: HashMap<[u8; 32], Component>) {
        let mut memo = self.memo();
        memo.live = live;
        memo.staging.clear();
    }

    #[cfg(test)]
    fn remembered_count(&self) -> usize {
        let memo = self.memo();
        let mut keys: HashSet<[u8; 32]> = memo.live.keys().copied().collect();
        keys.extend(memo.staging.keys().copied());
        keys.len()
    }
}

impl Drop for EngineShared {
    fn drop(&mut self) {
        // The last host on this engine is gone: stop the epoch thread.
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
            self.ticks
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
    fn store(
        &self,
        plugin_id: &str,
        health_generation: u64,
        roles: Arc<Vec<String>>,
        allowed_hosts: Arc<Vec<String>>,
        call: CallContext,
    ) -> Store<PluginState> {
        // Read the revision before the credential snapshot. Rotation between
        // the two reads can only discard a sample, never revive an old one.
        let observer = self
            .observer
            .get()
            .map(|o| (o.clone(), o.revision(plugin_id)));
        let state = PluginState {
            plugin_id: plugin_id.to_string(),
            roles,
            allowed_hosts,
            ctx: self.context(),
            limits: plugin_store_limits(),
            fetches: 0,
            radar: None,
            call,
        };
        if let Some((observer, revision)) = observer {
            let _ = state
                .call
                .meter
                .observer
                .set((observer, health_generation, revision));
        }
        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        // Every guest lift (v1 and v2, import arguments and export results) is
        // charged against a per-call allowance before the host allocates.
        store.set_hostcall_fuel(v2::V2_LIFT_ALLOWANCE);
        // Yield back to the executor on every epoch tick so tokio timeouts
        // can cancel CPU-bound guests.
        store.set_epoch_deadline(1);
        store.epoch_deadline_async_yield_and_update(1);
        store
    }

    fn redact_error(&self, text: String) -> String {
        let ctx = self.context();
        cap_str(policy::redact_string(
            text,
            &ctx.redactions,
            &ctx.secret_values,
        ))
    }

    fn plugin_store(&self, plugin: &LoadedPlugin, health_generation: u64) -> Store<PluginState> {
        self.plugin_store_with(plugin, health_generation, CallMode::Standard, None)
    }

    fn plugin_store_with(
        &self,
        plugin: &LoadedPlugin,
        health_generation: u64,
        mode: CallMode,
        allowance: Option<u32>,
    ) -> Store<PluginState> {
        self.store(
            &plugin.info.id,
            health_generation,
            plugin.roles.clone(),
            plugin.allowed_hosts.clone(),
            plugin.call(mode, allowance),
        )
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

    fn compute_routes(plugins: Arc<[Arc<LoadedPlugin>]>, secrets: &SecretConfig) -> PluginRoutes {
        let mut catalogs: Vec<_> = plugins
            .iter()
            .filter(|p| {
                matches!(p.kind, PluginKind::Catalog(_)) && slot_configured(&p.info.id, secrets)
            })
            .cloned()
            .collect();
        // TMDb is the primary catalog (artwork + trailers); others are fallbacks.
        catalogs.sort_by_key(|p| p.info.id != "tmdb");
        let debrids: Vec<_> = plugins
            .iter()
            .filter(|p| p.kind.is_debrid() && slot_configured(&p.info.id, secrets))
            .cloned()
            .collect();
        let scrapers: Vec<_> = plugins
            .iter()
            .filter(|p| p.kind.is_scraper())
            .cloned()
            .collect();
        let plugin_ids: HashSet<String> = plugins.iter().map(|p| p.info.id.clone()).collect();
        let addons = addons::resolve_addons(&secrets.addons, &plugin_ids);
        PluginRoutes {
            provider_generation: 0,
            health_generation: 0,
            plugins,
            scrapers: scrapers.into(),
            catalogs: catalogs.into(),
            debrids: debrids.into(),
            addons: addons.active.into(),
            addon_listing: addons.listing.into(),
        }
    }

    fn publish_routes(&self, mut routes: PluginRoutes, ctx: &HostContext) {
        let previous = self.routes();
        routes.provider_generation = ctx.generation;
        // All callers hold the context write lock. Even a same-ID replacement
        // outside the playback routes must fence calls selected before the swap.
        let changed = previous.provider_generation != ctx.generation
            || !PluginRoutes::same_components(&previous.plugins, &routes.plugins);
        routes.health_generation = previous.health_generation + u64::from(changed);
        // Every addon that stays as it was keeps its incarnation; one that
        // is new, re-added, re-pointed or re-scoped gets a number never
        // used before. Held until the routes are live.
        let mut incarnations = self.incarnations.lock().unwrap_or_else(|e| e.into_inner());
        routes.addons = incarnations.assign(&routes.addons).into();
        // Forget cached addon state when the addon is removed, re-pointed, or
        // shadowed by a newly installed plugin of the same id.
        self.caps
            .retain(routes.addons.iter().map(|a| addon_caps::CapsKey::of(a)));
        self.subtitle_tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id, base| {
                routes
                    .addons
                    .iter()
                    .any(|a| a.id == id && a.url.secret_str() == base)
            });
        let routes = Arc::new(routes);
        *self.routes.write().unwrap() = routes.clone();
        // Everything below is swept after the routes are live, never
        // before. Whatever adds to one of these stores for an addon checks
        // that the addon's incarnation is still the live one, with that
        // store locked. So work that outlived its addon either sees the new
        // routes and adds nothing, or adds first and is swept here. Swept
        // before the swap, a late scrape, resolve or refresh would put an
        // addon's links or its secret base URL back after the sweep, where
        // nothing would ever drop them.
        let live = |id: &str, incarnation: u64| {
            routes
                .addons
                .iter()
                .any(|a| a.id == id && a.incarnation == incarnation)
        };
        // Tickets of an incarnation that is gone can never resolve again:
        // their links leave memory now, not when they would have expired.
        self.tickets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(live);
        self.playback_limits()
            .retain(|base| routes.addons.iter().any(|a| a.url.secret_str() == base));
        // Bodies being read, opens still waiting and refreshes in flight
        // stop now (covering removed/changed addons, rotated debrid keys, and
        // any CDN relay invalidated by a secret change).
        self.relays
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain_entries(|entry| entry.is_live_with_snapshot(&routes, ctx));
        drop(incarnations);
    }
}

pub(crate) fn addon_cdn_target_allowed_in_ctx(
    addon_id: &str,
    ctx: &HostContext,
    target: &url::Url,
) -> bool {
    let Some(split) = policy::split_torbox_cdn_url(target) else {
        return false;
    };
    if ctx
        .secret_matcher
        .contains_any_case(split.scrubbed.as_str().as_bytes())
    {
        return false;
    }
    if ctx.secret_matcher.contains_any_case(split.token.as_bytes())
        && policy::non_torbox_secret_matches(&ctx.secrets, Some(addon_id), &split.token)
    {
        return false;
    }
    true
}

pub(crate) fn debrid_relay_live_in_ctx(
    routes: &PluginRoutes,
    ctx: &HostContext,
    provider: &str,
    account_generation: u64,
    expires_at_epoch: Option<u64>,
) -> bool {
    if ctx.account_generation != account_generation {
        return false;
    }
    if policy::secret_for_slot(provider, &ctx.secrets).is_none() {
        return false;
    }
    if !routes.plugins.iter().any(|p| p.info.id == provider) {
        return false;
    }
    if let Some(expires) = expires_at_epoch {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        if expires <= now {
            return false;
        }
    }
    true
}

impl Inner {
    /// Whether `target` spells a credential configured when the ticket's
    /// route was admitted or one configured now (decoded config values
    /// included).
    fn target_leaks(&self, admitted: &Arc<HostContext>, target: &url::Url) -> bool {
        let current = self.context();
        [admitted, &current].iter().any(|ctx| {
            ctx.secret_matcher
                .contains_any_case(target.as_str().as_bytes())
        })
    }

    pub(crate) fn addon_cdn_target_allowed(
        &self,
        addon_id: &str,
        admitted: &Arc<HostContext>,
        target: &url::Url,
    ) -> bool {
        let current = self.context();
        [admitted, &current]
            .iter()
            .all(|ctx| addon_cdn_target_allowed_in_ctx(addon_id, ctx, target))
    }

    pub(crate) fn debrid_relay_live(
        &self,
        provider: &str,
        account_generation: u64,
        expires_at_epoch: Option<u64>,
    ) -> bool {
        debrid_relay_live_in_ctx(
            &self.routes(),
            &self.context(),
            provider,
            account_generation,
            expires_at_epoch,
        )
    }

    fn playback_limits(&self) -> std::sync::MutexGuard<'_, addons::PlaybackLimits> {
        self.playback_limits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Account for a resolve of `title` that the addon was asked for and
    /// that failed with `error`, unless the addon's incarnation has ended.
    ///
    /// The incarnation is checked with the limits locked. Removing an addon
    /// swaps the routes first and sweeps the limits after
    /// ([`Self::publish_routes`]), so an answer that comes in for an addon
    /// that is being removed is either refused here or swept there. Its
    /// base URL is a secret, and nothing else would ever drop it.
    fn record_failed_resolve(
        &self,
        addon_id: &str,
        incarnation: u64,
        base: &Arc<str>,
        title: &Arc<str>,
        error: PlaybackError,
        retry_after: Option<Duration>,
    ) {
        let mut limits = self.playback_limits();
        if self.incarnation_live(addon_id, incarnation) {
            limits.record(base, title, error, retry_after, tokio::time::Instant::now());
        }
    }

    /// A ticket's one play attempt, for a play pressed at `pressed`: wait
    /// for a slot, classify the link, and leave the answer on the ticket
    /// and with everyone who joined, all by `deadline`. A failure is
    /// accounted to the addon's limits.
    async fn fly_playback(
        self: Arc<Self>,
        addon: Arc<StremioAddon>,
        entry: addons::TicketEntry,
        admitted: Arc<HostContext>,
        pressed: tokio::time::Instant,
        deadline: tokio::time::Instant,
        tx: tokio::sync::watch::Sender<Option<addons::PlayAnswer>>,
    ) {
        // The slot is held until this attempt's answer is on the ticket and
        // in the addon's limits, so a play queued behind it sees what it
        // learned before asking the addon anything.
        let slot = tokio::time::timeout_at(deadline, self.playback_permits.acquire()).await;
        let outcome = match &slot {
            Ok(Ok(_)) => {
                self.classify_ticket(&addon, &entry, &admitted, pressed, deadline)
                    .await
            }
            // No slot in time: the brain is busy, and nothing was asked of
            // the addon. That says nothing about the link, so it is not
            // remembered or held against the title.
            _ => Err(addons::ClassifyFailure {
                error: PlaybackError::Busy,
                retry_after: None,
                local: true,
                hold: None,
            }),
        };
        // The addon may have been removed or changed while it was being
        // asked. What was found then belongs to an addon that is no longer
        // configured: it is not kept, not counted, and not handed out. (A
        // relay admitted for it is swept with the rest of its relays.)
        let outcome = match outcome {
            _ if !self.incarnation_live(&addon.id, addon.incarnation) => {
                Err(addons::ClassifyFailure {
                    error: PlaybackError::AddonChanged,
                    retry_after: None,
                    local: true,
                    hold: None,
                })
            }
            outcome => outcome,
        };
        let now = tokio::time::Instant::now();
        let (left, answer) = match outcome {
            Ok(played) => (
                addons::TicketPlay::Resolved {
                    played: played.clone(),
                    at: now,
                },
                Ok(played),
            ),
            // A failed play belongs to this one link: the addon's other
            // streams are still offered and still play.
            Err(failure) => {
                let error = failure.error;
                tracing::info!(reason = %error, "addon playback link did not resolve");
                // A cool-down or a spent budget is the brain's own answer:
                // counting it would extend the very limit that produced it.
                if !failure.local {
                    self.record_failed_resolve(
                        &addon.id,
                        addon.incarnation,
                        &entry.addon_base,
                        &entry.title,
                        error,
                        failure.retry_after,
                    );
                }
                let memory = match failure.hold {
                    Some(wait) => Some(addons::FailureMemory::For(wait)),
                    None if failure.local => None,
                    None => error.memory(),
                };
                let left = match memory {
                    None => addons::TicketPlay::Idle,
                    Some(addons::FailureMemory::For(wait)) => addons::TicketPlay::Failed {
                        error,
                        until: Some(now + wait),
                    },
                    Some(addons::FailureMemory::TicketLife) => {
                        addons::TicketPlay::Failed { error, until: None }
                    }
                };
                (left, Err(error))
            }
        };
        // The ticket first, then the waiters: a play that arrives in between
        // finds the answer on the ticket.
        *entry.play.lock().unwrap_or_else(|e| e.into_inner()) = left;
        let _ = tx.send(Some(answer));
        drop(slot);
    }

    async fn classify_ticket(
        &self,
        addon: &StremioAddon,
        entry: &addons::TicketEntry,
        admitted: &Arc<HostContext>,
        pressed: tokio::time::Instant,
        deadline: tokio::time::Instant,
    ) -> Result<addons::Played, addons::ClassifyFailure> {
        let unasked = |error| addons::ClassifyFailure {
            error,
            retry_after: None,
            local: true,
            hold: None,
        };
        // Everything here is asked again now that the slot is ours. The
        // wait can have taken the whole deadline. The addon can have been
        // removed or changed. A play that ran ahead of this one may have
        // just been rate limited, or spent this title's budget. In none of
        // these cases is the addon asked anything.
        if !self.incarnation_live(&addon.id, addon.incarnation) {
            return Err(unasked(PlaybackError::AddonChanged));
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(unasked(PlaybackError::Busy));
        }
        if let Err(error) = self
            .playback_limits()
            .admit(&entry.addon_base, &entry.title, now)
        {
            return Err(unasked(error));
        }
        let scope = addons::link_scope(&addon.url, addon.scope, &entry.url);
        let transport = self.addon_transports.for_scope(scope);
        let public_transport = self.addon_transports.for_scope(NetworkScope::Public);
        let classified = addons::classify_playback_with_cdn(
            transport.as_ref(),
            public_transport.as_ref(),
            addon,
            &entry.url,
            entry.size_bytes,
            None,
            deadline,
            |target| self.addon_cdn_target_allowed(&addon.id, admitted, target),
        )
        .await?;
        match classified {
            // Checked before it is kept or returned.
            addons::Classified::Direct(target) if self.target_leaks(admitted, &target) => {
                tracing::warn!("addon playback target carries a configured credential; refused");
                Err(PlaybackError::LeaksSecret.into())
            }
            addons::Classified::Direct(target) => Ok(addons::Played::Direct(target)),
            // A torrent on the addon's own engine downloads, and may
            // upload, from wherever the addon runs: often the user's home.
            // The classifier refuses one before it follows the redirect to
            // the engine, so the engine is never asked: this is the same
            // question once more, before anything is kept. The playback
            // link was asked, so the refusal is remembered on the ticket
            // and counts against the title's budget, like any other refused
            // resolve. A stream whose links do not say what it is cannot be
            // told apart from Usenet, and is relayed (`docs/AIOSTREAMS.md`,
            // section 9).
            addons::Classified::SelfServed(served)
                if served.via != addons::ServedVia::CdnRedirect
                    && relay::refused_engine_torrent(addon, &entry.url, &served.target) =>
            {
                tracing::info!("addon would stream a torrent from its own engine; refused");
                Err(PlaybackError::P2pRefused.into())
            }
            // Only the brain can play this, by relaying it: its link is a
            // key to the addon's or CDN's account and stays here.
            addons::Classified::SelfServed(served) => self
                .admit_relay(addon, entry, served, admitted, pressed)
                .map(addons::Played::Relay)
                .map_err(|error| addons::ClassifyFailure {
                    error,
                    retry_after: None,
                    // An addon removed while it answered is not one to
                    // count a failure against.
                    local: error == PlaybackError::AddonChanged,
                    // No room for another relay: the addon was asked all
                    // the same, so the ticket answers for a while before a
                    // press asks it again.
                    hold: (error == PlaybackError::Busy).then_some(RELAY_BUSY_HOLD),
                }),
        }
    }
}

fn slot_configured(plugin_id: &str, secrets: &SecretConfig) -> bool {
    !policy::is_known_slot(plugin_id) || policy::secret_for_slot(plugin_id, secrets).is_some()
}

fn v2_resolve_allowance(provider: &str) -> u32 {
    match provider {
        // directdl, plus one spare.
        "premiumize" => 2,
        "torbox" => 6,
        // account-ref probe + addMagnet, info, selectFiles, info,
        // unrestrict + cleanup.
        _ => 7,
    }
}

/// Only a guest's own miss can retire cache truth. The host may prefix its
/// id and the guest may repeat it as a slug (e.g. realdebrid: real-debrid).
pub fn is_definitive_miss(provider: &str, message: &str) -> bool {
    let rest = message.trim();
    let rest = rest.strip_prefix("debrid resolve failed: ").unwrap_or(rest);
    let Some(guest) = rest
        .strip_prefix(provider)
        .and_then(|s| s.strip_prefix(": "))
    else {
        return false;
    };
    let reason = match guest.split_once(": ") {
        Some((slug, reason)) if slug.replace(['-', '_'], "").eq_ignore_ascii_case(provider) => {
            reason
        }
        _ => guest,
    };
    // Unknown status text may be an upstream failure, not a cache answer.
    matches!(
        reason.to_ascii_lowercase().as_str(),
        "not cached"
            | "torrent is not cached"
            | "torrent is not cached (status: magnet_conversion)"
            | "torrent is not cached (status: waiting_files_selection)"
            | "torrent is not cached (status: queued)"
            | "torrent is not cached (status: downloading)"
    )
}

fn v1_resolve_failure(provider: &str, message: String) -> DebridFailure {
    let lower = message.to_ascii_lowercase();
    if lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("rate-limit")
        || lower.contains("too many requests")
    {
        DebridFailure::RateLimited {
            retry_after: retry_after_from_message(&message),
        }
    } else if [
        "http 401",
        "unauthorized",
        "authentication failed",
        "auth failed",
    ]
    .iter()
    .any(|s| lower.contains(s))
    {
        DebridFailure::AuthFailed
    } else if lower.contains("http ") || lower.contains("quota") || lower.contains("monthly limit")
    {
        DebridFailure::Upstream(cap_str(message))
    } else if lower.contains("no file matches") {
        DebridFailure::NoMatchingFile
    } else if matches!(lower.trim(), "not cached" | "torrent is not cached")
        || is_definitive_miss(provider, &message)
    {
        DebridFailure::NotCached
    } else {
        DebridFailure::Upstream(cap_str(message))
    }
}

fn normalize_cache_answer(
    answer: Result<Vec<CacheAnswer>, DebridFailure>,
    observed: MeterSnapshot,
    count: usize,
) -> Result<Vec<CacheAnswer>, DebridFailure> {
    match answer {
        _ if observed.unavailable => Ok(vec![CacheAnswer::Unknown; count]),
        Ok(_)
            if !observed.rate_limited
                && observed.status != 0
                && !(200..300).contains(&observed.status) =>
        {
            Err(DebridFailure::Host("unexpected cache response".into()))
        }
        Ok(answers) if answers.len() != count => Err(DebridFailure::Host(format!(
            "returned {} answers for {} hashes",
            answers.len(),
            count
        ))),
        other => other,
    }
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

#[derive(Clone, Copy)]
struct CallDeadline {
    at: tokio::time::Instant,
    limit: Duration,
    shortened_slice: bool,
}
impl CallDeadline {
    fn cache_check(phase_end: tokio::time::Instant) -> Self {
        let mut deadline = Self::from(CACHE_CHECK_TIMEOUT);
        deadline.shortened_slice =
            deadline.at.saturating_duration_since(phase_end) >= CACHE_CHECK_LOCAL_DELAY;
        deadline.at = deadline.at.min(phase_end);
        deadline
    }
}
impl From<Duration> for CallDeadline {
    fn from(limit: Duration) -> Self {
        Self {
            at: tokio::time::Instant::now() + limit,
            limit,
            shortened_slice: false,
        }
    }
}

async fn with_timeout<T>(
    inner: &Inner,
    plugin_id: &str,
    deadline: impl Into<CallDeadline>,
    meter: Arc<v2::CallMeter>,
    fut: impl Future<Output = wasmtime::Result<Result<T, String>>>,
) -> Result<T, String> {
    let CallDeadline {
        at,
        limit,
        shortened_slice,
    } = deadline.into();
    let mut truncated = shortened_slice;
    let guarded = async {
        let queued = tokio::time::Instant::now();
        let _permit = inner
            .call_permits
            .acquire()
            .await
            .map_err(|e| wasmtime::Error::msg(e.to_string()))?;
        let now = tokio::time::Instant::now();
        if now >= at {
            return std::future::pending().await;
        }
        // Ignore ordinary scheduling jitter. Only material local contention
        // should excuse an otherwise full cache-check timeout.
        truncated |= meter.cache_check.load(Ordering::Relaxed)
            && now.duration_since(queued) >= CACHE_CHECK_LOCAL_DELAY;
        let _active = inner.ticker.enter();
        fut.await
    };
    let result = tokio::time::timeout_at(at, guarded).await;
    if result.is_err() {
        meter.fail(if meter.requests() == 0 || truncated {
            FetchFailure::Busy
        } else {
            FetchFailure::Timeout
        });
    }
    meter.finish(plugin_id, true);
    match result {
        Ok(Ok(Ok(v))) => Ok(v),
        Ok(Ok(Err(e))) => Err(format!("{plugin_id}: {}", inner.redact_error(e))),
        Ok(Err(trap)) => Err(format!(
            "{plugin_id}: trapped: {}",
            inner.redact_error(format!("{trap:#}"))
        )),
        Err(_) => Err(format!(
            "{plugin_id}: timed out after {} ms",
            limit.as_millis()
        )),
    }
}

/// The `@0.1.0` query: one coordinate for every id, so a TMDb id stays out
/// when that coordinate was remapped for IMDb.
fn v1_scrape_query(target: &ScrapeTarget) -> wit_types::ScrapeQuery {
    let ids = &target.ids;
    wit_types::ScrapeQuery {
        ids: wit_types::ExternalIds {
            tmdb: ids.tmdb.filter(|_| !target.tmdb_numbering_differs()),
            imdb: ids.imdb.clone(),
            trakt: ids.trakt,
        },
        kind: media_kind_to_wit(target.kind),
        title: target.title.clone(),
        year: target.year,
        episode: target
            .provider_episode()
            .map(|(season, episode)| wit_types::EpisodeRef { season, episode }),
    }
}

/// Longest a resolve waits for a guest-call slot before it gives up without
/// sending anything.
const RESOLVE_QUEUE_WAIT: Duration = Duration::from_secs(10);

/// [`with_timeout`] for calls that must finish their own work (a resolve and
/// its cleanup): queueing for a call slot is bounded separately (refused
/// before any request), and `limit` covers only the guest's execution, so a
/// busy host never eats into the window a resolve's cleanup needs.
async fn with_exec_timeout<T>(
    inner: &Inner,
    plugin_id: &str,
    limit: Duration,
    meter: Arc<v2::CallMeter>,
    fut: impl Future<Output = wasmtime::Result<Result<T, String>>>,
) -> Result<T, String> {
    let run = async {
        let _active = inner.ticker.enter();
        fut.await
    };
    let result = exec_after_permit(&inner.call_permits, RESOLVE_QUEUE_WAIT, limit, run).await;
    match result {
        Err(Exec::Busy) => meter.fail(FetchFailure::Busy),
        Err(Exec::TimedOut) => meter.fail(FetchFailure::Timeout),
        _ => {}
    }
    // Resolve callers publish once the guest result has been interpreted.
    match result {
        Ok(Ok(Ok(v))) => Ok(v),
        Ok(Ok(Err(e))) => Err(format!("{plugin_id}: {}", inner.redact_error(e))),
        Ok(Err(trap)) => Err(format!(
            "{plugin_id}: trapped: {}",
            inner.redact_error(format!("{trap:#}"))
        )),
        Err(Exec::Busy) => Err(format!(
            "{plugin_id}: busy: no call slot within {} ms",
            RESOLVE_QUEUE_WAIT.as_millis()
        )),
        Err(Exec::TimedOut) => Err(format!(
            "{plugin_id}: timed out after {} ms",
            limit.as_millis()
        )),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Exec {
    Busy,
    TimedOut,
}

/// Wait at most `queue` for a permit, then give `fut` its whole `limit`
/// (the future is not polled, so nothing is sent, before the permit).
async fn exec_after_permit<T>(
    permits: &Semaphore,
    queue: Duration,
    limit: Duration,
    fut: impl Future<Output = T>,
) -> Result<T, Exec> {
    let _permit = match tokio::time::timeout(queue, permits.acquire()).await {
        Ok(Ok(permit)) => permit,
        _ => return Err(Exec::Busy),
    };
    tokio::time::timeout(limit, fut)
        .await
        .map_err(|_| Exec::TimedOut)
}

/// The plugin host. Cheap to clone: every clone shares one engine, plugin
/// set, credentials and caches.
#[derive(Clone)]
pub struct PluginHost {
    inner: Arc<Inner>,
}

impl PluginHost {
    /// New stores see the new credentials. In-flight calls keep one consistent
    /// credential and redaction snapshot for their entire lifetime. The
    /// configured catalog/debrid routes are recomputed under the same lock.
    pub fn update_secrets(&self, secrets: SecretConfig) {
        let redactions = policy::redaction_needles(&secrets);
        let mut ctx = self.inner.ctx.write().unwrap();
        let routes = Inner::compute_routes(self.inner.routes().plugins.clone(), &secrets);
        let transport = ctx.transport.clone();
        let generation = self.inner.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let secret_values = policy::secret_values(&secrets);
        let secret_matcher = Arc::new(policy::SecretMatcher::new(&redactions, &secret_values));
        let ctx_snap = Arc::new(HostContext {
            secrets,
            transport,
            redactions,
            secret_values,
            secret_matcher,
            generation,
            account_generation: generation,
        });
        *ctx = ctx_snap.clone();
        self.inner.publish_routes(routes, &ctx_snap);
        drop(ctx);
        // Refs of the old credentials go; a ref the new account already
        // published (between the swap above and here) stays.
        self.inner
            .account_refs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retire_before(generation);
    }

    /// Updates rotated OAuth credentials (e.g. same-account Trakt token refresh)
    /// without bumping provider/account generations or retiring active debrid
    /// playback refs, so unrelated concurrent resolves never fail with
    /// `PROVIDER_CHANGED`.
    pub fn update_secrets_preserving_generation(&self, secrets: SecretConfig) {
        let redactions = policy::redaction_needles(&secrets);
        let mut ctx = self.inner.ctx.write().unwrap();
        let transport = ctx.transport.clone();
        let generation = ctx.generation;
        let account_generation = ctx.account_generation;
        let secret_values = policy::secret_values(&secrets);
        let secret_matcher = Arc::new(policy::SecretMatcher::new(&redactions, &secret_values));
        let ctx_snap = Arc::new(HostContext {
            secrets,
            transport,
            redactions,
            secret_values,
            secret_matcher,
            generation,
            account_generation,
        });
        *ctx = ctx_snap.clone();
        let routes = self.inner.routes();
        self.inner
            .relays
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain_entries(|entry| entry.is_live_with_snapshot(&routes, &ctx_snap));
    }

    /// Identifies the last account configuration. Replacing a component
    /// leaves credentials and pending cleanup for that same account intact.
    pub fn credential_generation(&self) -> u64 {
        self.inner.context().account_generation
    }

    /// Bumped on every credential or supplier route change. Provider
    /// observations are only valid for the generation they were made under.
    pub fn provider_generation(&self) -> u64 {
        self.inner.context().generation
    }

    /// Keep a passive observation's generation current through publication.
    /// The guard excludes route reloads and credential changes. Drop it before
    /// awaiting or calling back into the host.
    pub fn guard_health_generation(&self, generation: u64) -> Option<impl Drop + '_> {
        let ctx = self.inner.ctx.read().unwrap();
        (self.inner.routes().health_generation == generation).then_some(ctx)
    }

    pub fn secrets_snapshot(&self) -> SecretConfig {
        self.inner.context().secrets.clone()
    }

    /// Load every `*.component.wasm` in `dir` using the production reqwest
    /// transport, without a precompiled-artifact cache.
    pub async fn load_from_dir(dir: &Path, secrets: SecretConfig) -> Result<Self> {
        let transport = Arc::new(ReqwestTransport::new()?);
        Self::load_inner(
            dir,
            secrets,
            transport,
            AddonTransports::production()?,
            CompileCache::None,
        )
        .await
    }

    /// Like [`PluginHost::load_from_dir`], caching Cranelift output as
    /// `.cwasm` files in `cache_dir` so warm restarts compile nothing.
    pub async fn load_from_dir_cached(
        dir: &Path,
        cache_dir: &Path,
        secrets: SecretConfig,
    ) -> Result<Self> {
        let transport = Arc::new(ReqwestTransport::new()?);
        let cache = CompileCache::ReadWrite(cache_dir.to_path_buf());
        Self::load_inner(
            dir,
            secrets,
            transport,
            AddonTransports::production()?,
            cache,
        )
        .await
    }

    /// Like [`PluginHost::load_from_dir`], reusing the `.cwasm` artifacts a
    /// running brain keeps in `cache_dir` without writing or removing any:
    /// for inspecting an installation (`doctor`) without recompiling it.
    pub async fn load_from_dir_inspecting(
        dir: &Path,
        cache_dir: &Path,
        secrets: SecretConfig,
    ) -> Result<Self> {
        let transport = Arc::new(ReqwestTransport::new()?);
        let cache = CompileCache::ReadOnly(cache_dir.to_path_buf());
        Self::load_inner(
            dir,
            secrets,
            transport,
            AddonTransports::production()?,
            cache,
        )
        .await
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
    /// A precompiled artifact is native code, so nothing in the cache
    /// directory is trusted as found: see [`artifact_cache`] for how an
    /// artifact is keyed, authenticated and loaded.
    pub async fn load_with_options(
        dir: &Path,
        secrets: SecretConfig,
        transport: Arc<dyn HttpTransport>,
        cache_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let cache = cache_dir.map_or(CompileCache::None, CompileCache::ReadWrite);
        Self::load_with_cache(dir, secrets, transport, cache).await
    }

    /// [`PluginHost::load_with_options`] with an explicit [`CompileCache`].
    pub async fn load_with_cache(
        dir: &Path,
        secrets: SecretConfig,
        transport: Arc<dyn HttpTransport>,
        cache: CompileCache,
    ) -> Result<Self> {
        let addon_transports = AddonTransports::shared(transport.clone());
        Self::load_inner(dir, secrets, transport, addon_transports, cache).await
    }

    async fn load_inner(
        dir: &Path,
        secrets: SecretConfig,
        transport: Arc<dyn HttpTransport>,
        addon_transports: AddonTransports,
        cache: CompileCache,
    ) -> Result<Self> {
        let host = Self::assemble(
            EngineShared::new()?,
            secrets,
            transport,
            addon_transports,
            cache,
            false,
        )?;
        host.load_components(dir, true, true, None).await?;
        Ok(host)
    }

    /// An empty host for validating untrusted components next to this one.
    ///
    /// The sibling runs on this host's engine, so a component it compiles is
    /// compiled once for both, and its guest calls are preempted by the same
    /// epoch thread. Nothing else is shared: it has its own credentials
    /// (`secrets`, normally empty), its own transport (normally one that
    /// refuses every request), its own routes, permits, tickets and caches,
    /// and no artifact cache. Load candidates into it with
    /// [`PluginHost::reload_components`]; nothing it loads is ever routed to
    /// by this host. Dropping it leaves this host and its engine untouched.
    pub fn validation_sibling(
        &self,
        secrets: SecretConfig,
        transport: Arc<dyn HttpTransport>,
    ) -> Result<Self> {
        let addon_transports = AddonTransports::shared(transport.clone());
        Self::assemble(
            self.inner.shared.clone(),
            secrets,
            transport,
            addon_transports,
            CompileCache::None,
            true,
        )
    }

    fn assemble(
        shared: Arc<EngineShared>,
        secrets: SecretConfig,
        transport: Arc<dyn HttpTransport>,
        addon_transports: AddonTransports,
        cache: CompileCache,
        sibling: bool,
    ) -> Result<Self> {
        let engine = shared.engine.clone();
        let ticker = shared.ticker.clone();

        let redactions = policy::redaction_needles(&secrets);
        let secret_values = policy::secret_values(&secrets);
        let secret_matcher = Arc::new(policy::SecretMatcher::new(&redactions, &secret_values));
        let ctx = Arc::new(RwLock::new(Arc::new(HostContext {
            secrets,
            transport,
            redactions,
            secret_values,
            secret_matcher,
            generation: 0,
            account_generation: 0,
        })));

        let inner = Inner {
            observer: Default::default(),
            shared,
            engine,
            ctx,
            routes: RwLock::default(),
            reload: tokio::sync::Mutex::new(()),
            cache,
            ticker,
            sibling,
            call_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_GUEST_CALLS)),
            addon_transports,
            builtin_scrapers: AtomicBool::new(true),
            radar_cooldowns: radar::Cooldowns::default(),
            addon_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_ADDON_SCRAPES)),
            incarnations: Mutex::default(),
            tickets: Arc::new(Mutex::new(
                addons::PlaybackTickets::new()
                    .context("system randomness unavailable for playback tickets")?,
            )),
            playback_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_PLAYBACK_RESOLVES)),
            playback_limits: Mutex::default(),
            relays: Mutex::new(relay::RelayRegistry::new(relay::MAX_RELAYS)),
            generation: std::sync::atomic::AtomicU64::new(0),
            account_refs: Mutex::default(),
            evidence_handles: Mutex::default(),
            caps: Arc::new(addon_caps::CapsCache::new()),
            subtitle_tickets: Arc::new(Mutex::new(
                addon_subtitles::SubtitleTickets::new()
                    .context("system randomness unavailable for subtitle tickets")?,
            )),
            torbox_pending: Mutex::default(),
        };

        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// Publish a new directory snapshot on the same engine and host. Existing
    /// calls keep their component and credentials, including any outstanding
    /// debrid cleanup. Reloads serialize so older snapshots cannot win.
    /// Returns an error (preserving previous routes) if `dir` cannot be read.
    pub async fn reload_components(&self, dir: &Path) -> Result<()> {
        self.load_components(dir, false, true, None)
            .await
            .map(|_| ())
    }

    /// Strict reload for managed installs/removals: builds and instantiates the
    /// full candidate directory on the current engine, verifies that every
    /// filename in `required_filenames` loaded without error and won unique-ID
    /// selection, and publishes routes ONLY if the check succeeds. On error,
    /// the previously published routes remain live untouched.
    pub async fn reload_components_checked(
        &self,
        dir: &Path,
        required_filenames: &std::collections::BTreeSet<String>,
    ) -> Result<Vec<LoadedPluginInfo>> {
        self.load_components(dir, false, false, Some(required_filenames))
            .await
    }

    async fn load_components(
        &self,
        dir: &Path,
        startup: bool,
        tolerant: bool,
        required_filenames: Option<&std::collections::BTreeSet<String>>,
    ) -> Result<Vec<LoadedPluginInfo>> {
        let inner = &self.inner;
        let _reload = inner.reload.lock().await;
        let engine = &inner.engine;

        // One linker hosts both ABIs: `velvet:provider/http@0.1.0` and
        // `@0.2.0` are distinct instance names, each registered once.
        let mut linker: Linker<PluginState> = Linker::new(engine);
        wit_http::add_to_linker::<PluginState, HasSelf<PluginState>>(&mut linker, |s| s)
            .map_err(|e| anyhow!("link http: {e:#}"))?;
        wit_types::add_to_linker::<PluginState, HasSelf<PluginState>>(&mut linker, |s| s)
            .map_err(|e| anyhow!("link types: {e:#}"))?;
        b2::wit_http::add_to_linker::<PluginState, HasSelf<PluginState>>(&mut linker, |s| s)
            .map_err(|e| anyhow!("link http@0.2: {e:#}"))?;
        b2::wit_types::add_to_linker::<PluginState, HasSelf<PluginState>>(&mut linker, |s| s)
            .map_err(|e| anyhow!("link types@0.2: {e:#}"))?;

        let mut paths = match component_paths(dir) {
            Ok(paths) => paths,
            Err(e) if startup => {
                tracing::warn!(dir = %dir.display(), error = %e, "plugin directory unreadable; no plugins loaded");
                Vec::new()
            }
            Err(e) => {
                return Err(e).with_context(|| format!("read plugin directory {}", dir.display()));
            }
        };
        paths.sort();
        let paths = select_plugin_paths(paths);

        // Opening the cache takes a file lock and may create its key.
        let cache = {
            let setting = inner.cache.clone();
            tokio::task::spawn_blocking(move || setting.open())
                .await
                .context("plugin cache task panicked")?
                .map(Arc::new)
        };

        // Compile (or load precompiled) on the blocking pool (Cranelift is
        // CPU-bound), bounded so a plugin dir full of components cannot pin
        // every core.
        let compile_permits = Arc::new(Semaphore::new(COMPILE_CONCURRENCY));
        let mut compiles = JoinSet::new();
        for (idx, path) in paths.into_iter().enumerate() {
            let shared = inner.shared.clone();
            let permits = compile_permits.clone();
            let cache = cache.clone();
            compiles.spawn(async move {
                let _permit = permits.acquire_owned().await.ok();
                let blocking_path = path.clone();
                let res = tokio::task::spawn_blocking(move || {
                    obtain_component(&shared, &blocking_path, cache.as_deref())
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

        let mut loaded: Vec<LoadedPlugin> = Vec::new();
        let mut batch_components: HashMap<[u8; 32], Component> = HashMap::new();
        let mut live_artifacts = HashSet::new();
        let mut heap_churned = false;
        for (_, path, component) in compiled {
            let fname = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned();
            let is_required = required_filenames.is_some_and(|req| req.contains(&fname));
            let (component, sha256) = match component {
                Ok(compiled) => {
                    live_artifacts.insert(compiled.key);
                    heap_churned |= compiled.source != ComponentSource::Memo;
                    batch_components.insert(compiled.sha256, compiled.component.clone());
                    (compiled.component, compiled.sha256)
                }
                Err(e) => {
                    if !tolerant || is_required {
                        return Err(anyhow!("failed to compile plugin {fname}: {e:#}"));
                    }
                    tracing::warn!(path = %path.display(), error = %e, "failed to compile plugin; skipping");
                    continue;
                }
            };
            match inner
                .instantiate_plugin(&linker, &component, &path, sha256)
                .await
            {
                Ok(plugin) => loaded.push(plugin),
                Err(e) => {
                    if !tolerant || is_required {
                        return Err(anyhow!("failed to instantiate plugin {fname}: {e:#}"));
                    }
                    tracing::warn!(path = %path.display(), error = %e, "failed to load plugin; skipping");
                }
            }
        }
        // Only components that finished initialization compete for an id:
        // the highest ABI wins, then the first by sorted path.
        let unique = select_unique_ids(loaded);
        if let Some(required) = required_filenames {
            let loaded_names: HashSet<String> = unique
                .iter()
                .filter_map(|p| {
                    p.info
                        .path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_owned)
                })
                .collect();
            for req in required {
                if !loaded_names.contains(req) {
                    return Err(anyhow!(
                        "plugin component {req} did not survive activation (missing, invalid, or duplicate id)"
                    ));
                }
            }
        }
        let mut plugins = Vec::new();
        let mut infos = Vec::new();
        for plugin in unique {
            tracing::info!(
                id = %plugin.info.id,
                abi = plugin.kind.abi().as_str(),
                roles = ?plugin.roles,
                hosts = ?plugin.allowed_hosts,
                "loaded plugin"
            );
            infos.push(plugin.info.clone());
            plugins.push(Arc::new(plugin));
        }
        if inner.sibling {
            // Promote compiled components into staging only after this sibling
            // reload completes cleanly; cancelled/failed validations never leak.
            inner.shared.set_staging(batch_components);
        } else {
            // This host decides what stays compiled in memory: exactly what
            // it is about to route to.
            let live_map: HashMap<[u8; 32], Component> = plugins
                .iter()
                .filter_map(|plugin: &Arc<LoadedPlugin>| {
                    batch_components
                        .get(&plugin.sha256)
                        .cloned()
                        .map(|comp| (plugin.sha256, comp))
                })
                .collect();
            inner.shared.commit_live(live_map);
        }
        if heap_churned {
            // Cranelift's working set (a cold load) and the artifact read
            // buffers (a warm one) are freed by now but glibc keeps them
            // mapped; hand them back so the brain settles at its steady RSS.
            // A reload that compiles and reads nothing skips this.
            release_freed_heap();
        }

        // Publish under the same lock as update_secrets. A generation read
        // must never observe the new routes with the old generation. Only
        // successful live supplier changes invalidate existing observations.
        let new_generation = {
            let mut ctx = inner.ctx.write().unwrap();
            let routes = Inner::compute_routes(plugins.into(), &ctx.secrets);
            let changed = !startup && !inner.sibling && !inner.routes().same_sources(&routes);
            if changed {
                Arc::make_mut(&mut ctx).generation =
                    inner.generation.fetch_add(1, Ordering::AcqRel) + 1;
            }
            inner.publish_routes(routes, &ctx);
            changed.then_some(ctx.generation)
        };
        if let Some(generation) = new_generation {
            inner
                .account_refs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retire_before(generation);
        }
        // With the new routes live, bound the cache off the critical install
        // transaction so post-publication GC cannot delay or expose rollback
        // cancellation windows.
        if let Some(cache) = cache.and_then(Arc::into_inner) {
            tokio::task::spawn_blocking(move || cache.collect_garbage(&live_artifacts));
        }
        Ok(infos)
    }

    pub fn observe_health(&self, observer: Arc<dyn HealthObserver>) {
        let _ = self.inner.observer.set(observer);
    }

    pub fn loaded_plugins(&self) -> Vec<LoadedPluginInfo> {
        self.inner
            .routes()
            .plugins
            .iter()
            .map(|p| p.info.clone())
            .collect()
    }

    /// True when catalog plugin `id` is loaded *and* has its credential, i.e.
    /// [`Self::fetch_feed`] would actually route feeds to it.
    pub fn has_catalog(&self, id: &str) -> bool {
        self.catalogs().iter().any(|p| p.info.id == id)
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
        let routes = self.inner.routes();
        let catalogs = &routes.catalogs;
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
            match self
                .call_feed(plugin, routes.health_generation, feed_name, page)
                .await
            {
                Ok(items) if !items.is_empty() => return Ok(items),
                Ok(_) => any_ok = true,
                Err(e) => errors.push(e),
            }
        }
        if any_ok {
            Ok(Vec::new())
        } else {
            bail!("feed '{feed}' failed: {}", errors.join("; "))
        }
    }

    async fn call_feed(
        &self,
        plugin: &LoadedPlugin,
        health_generation: u64,
        feed: &str,
        page: u32,
    ) -> Result<Vec<MediaItem>, String> {
        let PluginKind::Catalog(pre) = &plugin.kind else {
            return Err("not a catalog plugin".into());
        };
        let mut store = self.inner.plugin_store(plugin, health_generation);
        let items = with_timeout(
            &self.inner,
            &plugin.info.id,
            CATALOG_TIMEOUT,
            store.data().call.meter.clone(),
            async {
                let inst = pre.instantiate_async(&mut store).await?;
                inst.velvet_provider_catalog_provider()
                    .call_fetch_feed(&mut store, feed, page)
                    .await
            },
        )
        .await?;
        Ok(items
            .into_iter()
            .take(MAX_GUEST_LIST_ITEMS)
            .map(|item| media_item_from_wit(item, &plugin.info.id))
            .collect())
    }

    /// Run `call` across `plugins` concurrently with per-plugin `timeout` and
    /// return one [`FanOut`] per plugin, sorted in plugin load order. v2
    /// plugins run under `mode` and `allowance`; v1 plugins under the frozen
    /// v1 rules.
    async fn fan_out<T, F, Fut>(
        &self,
        plugins: &[Arc<LoadedPlugin>],
        health_generation: u64,
        deadline: impl Into<CallDeadline>,
        (mode, allowance): (CallMode, Option<u32>),
        call: F,
    ) -> Vec<FanOut<T>>
    where
        T: Send + 'static,
        F: Fn(Arc<LoadedPlugin>, Store<PluginState>) -> Fut + Send + Sync + Clone + 'static,
        Fut: std::future::Future<Output = wasmtime::Result<Result<T, String>>> + Send + 'static,
    {
        let deadline = deadline.into();
        let mut set = JoinSet::new();
        for (order, plugin) in plugins.iter().cloned().enumerate() {
            let inner = self.inner.clone();
            let call = call.clone();
            set.spawn(async move {
                let started = std::time::Instant::now();
                let store = inner.plugin_store_with(&plugin, health_generation, mode, allowance);
                let meter = store.data().call.meter.clone();
                let id = plugin.info.id.clone();
                let result =
                    with_timeout(&inner, &id, deadline, meter.clone(), call(plugin, store)).await;
                (
                    order,
                    FanOut {
                        id,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        result,
                        meter: meter.snapshot(),
                    },
                )
            });
        }
        let mut outcomes = Vec::new();
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(outcome) => outcomes.push(outcome),
                Err(e) => outcomes.push((
                    usize::MAX,
                    FanOut {
                        id: "<task>".into(),
                        elapsed_ms: 0,
                        result: Err(format!("plugin task failed: {e}")),
                        meter: MeterSnapshot::default(),
                    },
                )),
            }
        }
        outcomes.sort_by_key(|(order, _)| *order);
        outcomes.into_iter().map(|(_, outcome)| outcome).collect()
    }

    /// Search every configured catalog plugin in parallel; TMDb results first,
    /// duplicates (same kind + TMDb/IMDb id) merged.
    pub async fn search(&self, query: &str, kind: Option<MediaKind>) -> Result<Vec<MediaItem>> {
        let routes = self.inner.routes();
        let catalogs = &routes.catalogs;
        if catalogs.is_empty() {
            bail!("no configured catalog plugins loaded");
        }
        let wit_kind = kind.map(media_kind_to_wit);
        let query = Arc::<str>::from(query);
        let outcomes = self
            .fan_out(
                catalogs,
                routes.health_generation,
                CATALOG_TIMEOUT,
                (CallMode::Standard, None),
                move |plugin, mut store| {
                    let query = query.clone();
                    async move {
                        let PluginKind::Catalog(pre) = &plugin.kind else {
                            unreachable!()
                        };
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
                },
            )
            .await;

        let mut results = Vec::new();
        let mut errors = Vec::new();
        for outcome in outcomes {
            match outcome.result {
                Ok(items) => results.push((outcome.id, items)),
                Err(e) => errors.push(e),
            }
        }
        if results.is_empty() {
            bail!("search failed: {}", errors.join("; "));
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for item in results.into_iter().flat_map(|(id, items)| {
            items
                .into_iter()
                .map(move |item| media_item_from_wit(item, &id))
        }) {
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
        self.scrape_all_target(&ScrapeTarget::new(ids, kind, title, year, season, episode))
            .await
    }

    /// [`Self::scrape_all`] for a full [`ScrapeTarget`] (anime ids and every
    /// episode coordinate).
    pub async fn scrape_all_target(&self, target: &ScrapeTarget) -> Vec<StreamCandidate> {
        self.scrape_all_target_numbered(target).await.candidates
    }

    /// [`Self::scrape_all_target`], plus which hashes only TMDb-numbered
    /// routes found (see [`ScrapeResult`]), so a play of them can select the
    /// file at TMDb's numbering.
    pub async fn scrape_all_target_numbered(&self, target: &ScrapeTarget) -> ScrapeResult {
        let request_ctx = self.inner.context();
        let wasm = self.scrape_builtins(target, None);
        let custom = self.scrape_addons(target);
        let ((mut outcomes, incomplete), (custom, addon_ctx)) = tokio::join!(wasm, custom);
        outcomes.extend(custom);
        // Client-visible text is scrubbed against the credentials in force
        // when the scrape began and now: an addon can echo its own config
        // into a stream title or filename.
        let current = self.inner.context();
        let mut result = merge_scrape_outcomes(outcomes, &[&request_ctx, &addon_ctx, &current]);
        result.incomplete |= incomplete;
        result
    }

    async fn scrape_builtins(
        &self,
        target: &ScrapeTarget,
        radar: Option<Arc<radar::Plan>>,
    ) -> (Vec<ScrapeOutcome>, bool) {
        let query = Arc::new(v1_scrape_query(target));
        let query_v2 = Arc::new(v2::scrape_query(target));
        let query_tmdb = Arc::new(v2::scrape_query_tmdb(target));
        let episode = target.provider_episode().is_some()
            || target.relative_episode.is_some()
            || target.absolute_episode.is_some();
        let is_anime_target = target.is_anime_target();
        let routes = self.inner.routes();
        let mut builtin: Vec<Arc<LoadedPlugin>> = if self.builtin_scrapers_enabled() {
            routes
                .scrapers
                .iter()
                .filter(|p| {
                    if let Some(plan) = &radar
                        && plan.permit(&p.info).is_none()
                    {
                        return false;
                    }
                    // Built-in anime-only scrapers never run on ordinary western Movies/TV.
                    if (p.info.id == "nyaa" || p.info.id == "seadex") && !is_anime_target {
                        return false;
                    }
                    match &p.kind {
                        // A v2 scraper is only called when one of its accepted
                        // key kinds is in its query.
                        PluginKind::ScraperV2(_, accepted) => {
                            v2::query_has_accepted_key(&query_v2, accepted)
                                || query_tmdb
                                    .as_ref()
                                    .as_ref()
                                    .is_some_and(|q| v2::query_has_accepted_key(q, accepted))
                        }
                        _ => true,
                    }
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let total = builtin.len();
        if radar.is_some() {
            builtin.retain(|plugin| !self.inner.radar_cooldowns.active(&plugin.info.id));
        }
        let planned = radar.is_some();
        let fetched = self
            .fan_out(
                &builtin,
                routes.health_generation,
                SCRAPE_TIMEOUT,
                (CallMode::Standard, None),
                move |plugin, mut store| {
                    let query = query.clone();
                    let query_v2 = query_v2.clone();
                    let query_tmdb = query_tmdb.clone();
                    let radar = radar.clone();
                    async move {
                        if let Some(plan) = radar {
                            let Some(permit) = plan.permit(&plugin.info) else {
                                return Ok(Ok(Vec::new()));
                            };
                            store.data_mut().radar = Some(permit);
                        }
                        let answer = match &plugin.kind {
                            PluginKind::Scraper(pre) => {
                                let inst = pre.instantiate_async(&mut store).await?;
                                let res = inst
                                    .velvet_provider_scraper_provider()
                                    .call_scrape(&mut store, &query)
                                    .await?;
                                res.map(|mut streams| {
                                    streams.truncate(MAX_GUEST_LIST_ITEMS);
                                    streams
                                        .into_iter()
                                        .map(Scraped::torrent)
                                        .collect::<Vec<_>>()
                                })
                            }
                            PluginKind::ScraperV2(pre, accepted) => {
                                let (query, tmdb_numbered) = match query_tmdb.as_ref() {
                                    Some(tmdb)
                                        if !v2::query_has_accepted_key(&query_v2, accepted) =>
                                    {
                                        (tmdb, true)
                                    }
                                    _ => (&*query_v2, false),
                                };
                                let inst = pre.instantiate_async(&mut store).await?;
                                let res = inst
                                    .velvet_provider_scraper_provider()
                                    .call_scrape(&mut store, query)
                                    .await?;
                                let trusted_curation = plugin.trusted_curation;
                                res.map(|streams| {
                                    streams
                                        .into_iter()
                                        .take(MAX_GUEST_LIST_ITEMS)
                                        .map(|raw| {
                                            let (stream, hints) =
                                                v2::raw_stream_v1(trusted_curation, raw, episode);
                                            Scraped {
                                                tmdb_numbered,
                                                hints: Some(hints),
                                                ..Scraped::torrent(stream)
                                            }
                                        })
                                        .collect::<Vec<_>>()
                                })
                            }
                            _ => unreachable!("only scrapers are fanned out"),
                        };
                        if let Some(permit) = &store.data().radar {
                            return Ok(permit.results(answer));
                        }
                        Ok(answer)
                    }
                },
            )
            .await;
        let incomplete = fetched
            .iter()
            .any(|o| o.meter.failure.is_some() || (!planned && o.meter.refused > 0));
        let outcomes = fetched
            .into_iter()
            .map(|o| {
                self.inner.radar_cooldowns.observe(&o.id, o.meter);
                if o.result.is_err() {
                    // Guest error strings can contain arbitrary upstream bodies.
                    tracing::warn!(cause = ?o.meter.failure, "scraper failed");
                }
                (o.id, o.elapsed_ms, o.result)
            })
            .collect();
        (outcomes, incomplete || total != builtin.len())
    }

    /// Scrape every configured custom addon concurrently, each under its own
    /// timeout, with the first `(type, id)` pair its manifest accepts (see
    /// [`addon_caps`]; one request per addon). Addons without a stream
    /// resource are skipped. Outcomes come back in addon (id) order.
    async fn scrape_addons(&self, target: &ScrapeTarget) -> (Vec<ScrapeOutcome>, Arc<HostContext>) {
        // One consistent snapshot: the addon URLs requested and the
        // credentials they belong to (the order `update_secrets` writes).
        let (addons, health_generation, addon_ctx) = {
            let ctx = self.inner.ctx.read().unwrap();
            let routes = self.inner.routes();
            (routes.addons.clone(), routes.health_generation, ctx.clone())
        };
        if addons.is_empty() {
            return (Vec::new(), addon_ctx);
        }
        let candidates = match addon_caps::candidates(target) {
            Ok(candidates) => Arc::new(candidates),
            Err(err) => {
                return (
                    addons
                        .iter()
                        .map(|a| (a.id.clone(), 0, Err(format!("{}: {err}", a.id))))
                        .collect(),
                    addon_ctx,
                );
            }
        };
        let remapped = target.tmdb_numbering_differs();
        let mut set = JoinSet::new();
        for (order, addon) in addons.iter().cloned().enumerate() {
            let transport = self.inner.addon_transports.for_scope(addon.scope);
            let permits = self.inner.addon_permits.clone();
            let inner = self.inner.clone();
            let (caps, candidates) = (self.inner.caps.clone(), candidates.clone());
            let mint_ctx = addon_ctx.clone();
            set.spawn(async move {
                let started = std::time::Instant::now();
                // Waiting for a cold manifest (bounded, non-IMDb targets only)
                // and for a permit counts against the addon's own budget.
                let meter = Arc::new(v2::CallMeter::default());
                let public = addon.scope == NetworkScope::Public;
                if public && let Some(observer) = inner.observer.get() {
                    let _ = meter.observer.set((
                        observer.clone(),
                        health_generation,
                        observer.revision(&addon.id),
                    ));
                }
                let scrape = async {
                    let cold = candidates.cold_policy(addon.timeout);
                    let caps = addon_caps::caps_for(&caps, &addon, &transport, cold).await;
                    let pair = candidates
                        .for_streams(caps.as_deref())
                        .ok_or(AddonError::MissingId)?;
                    let _permit = permits.acquire().await.map_err(|_| AddonError::Network)?;
                    meter.dispatched_untagged();
                    let tmdb_numbered = remapped && pair.target.id.starts_with("tmdb:");
                    // What the addon itself calls this title or episode.
                    let title: Arc<str> =
                        Arc::from(format!("{}/{}", pair.target.kind, pair.target.id));
                    Ok((
                        transport::RESPONSE_OBSERVER
                            .scope(
                                meter.clone(),
                                addon.scrape(transport.as_ref(), &pair.target, pair.episode),
                            )
                            .await?,
                        tmdb_numbered,
                        title,
                    ))
                };
                let res = match tokio::time::timeout(addon.timeout, scrape).await {
                    Ok(res) => res,
                    Err(_) => Err(AddonError::Timeout(addon.timeout.as_millis() as u64)),
                }
                .inspect_err(|err| match err {
                    AddonError::Timeout(_) if meter.requests() > 0 => {
                        meter.fail(FetchFailure::Timeout)
                    }
                    AddonError::InvalidResponse => meter.fail(FetchFailure::Malformed),
                    AddonError::Network => meter.fail(FetchFailure::Transport),
                    _ => {}
                })
                .map(|(found, tmdb_numbered, title)| {
                    let mut out: Vec<Scraped> = found
                        .torrents
                        .into_iter()
                        .map(|raw| Scraped {
                            tmdb_numbered,
                            ..Scraped::torrent(raw)
                        })
                        .collect();
                    // What a ticket keeps (and `/streams/play` hands out) is
                    // scrubbed before it is minted, outside the lock.
                    let mut links = found.links;
                    for link in &mut links {
                        scrub_raw(&mut link.raw, &[&mint_ctx]);
                    }
                    let mut tickets = inner.tickets.lock().unwrap_or_else(|e| e.into_inner());
                    // A scrape that outlived its addon's incarnation leaves
                    // no tickets: nothing would ever play them, and nothing
                    // would drop their links before they expired. Checked
                    // with the store locked, since removing an addon swaps
                    // the routes first and sweeps the tickets after.
                    if inner.incarnation_live(&addon.id, addon.incarnation) {
                        for link in links {
                            let ticket = tickets.mint(&addon, &link, &title);
                            out.push(Scraped {
                                raw: link.raw,
                                ticket: Some(ticket),
                                tmdb_numbered,
                                hints: None,
                            });
                        }
                    }
                    drop(tickets);
                    out
                })
                .or_else(|e| match e {
                    AddonError::MissingId | AddonError::NeedsEpisode => Ok(Vec::new()),
                    _ => {
                        // AddonError is a closed set of fixed text and numeric
                        // status/duration values. Never log a URL or response body.
                        tracing::warn!(addon_index = order, error = %e, "scraper failed");
                        Err("addon lookup failed".to_string())
                    }
                });
                if meter.requests() > 0 {
                    meter.finish(&addon.id, public);
                }
                (
                    order,
                    addon.id.clone(),
                    started.elapsed().as_millis() as u64,
                    res,
                )
            });
        }
        let mut outcomes = Vec::with_capacity(addons.len());
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(outcome) => outcomes.push(outcome),
                // A JoinError's text can include a panic message: keep it out.
                Err(_) => outcomes.push((
                    usize::MAX,
                    "<addon>".into(),
                    0,
                    Err("addon task failed".into()),
                )),
            }
        }
        outcomes.sort_by_key(|(order, ..)| *order);
        (
            outcomes
                .into_iter()
                .map(|(_, id, elapsed, res)| (id, elapsed, res))
                .collect(),
            addon_ctx,
        )
    }

    /// Enable or disable the bundled Wasm scrapers (`[scrapers] builtin`).
    /// Custom addons are unaffected.
    pub fn set_builtin_scrapers(&self, enabled: bool) {
        self.inner
            .builtin_scrapers
            .store(enabled, Ordering::Relaxed);
    }

    pub fn builtin_scrapers_enabled(&self) -> bool {
        self.inner.builtin_scrapers.load(Ordering::Relaxed)
    }

    /// Number of bundled Wasm scraper plugins loaded.
    pub fn builtin_scraper_count(&self) -> usize {
        self.inner.routes().scrapers.len()
    }

    /// Number of custom addons that will be scraped.
    pub fn active_addon_count(&self) -> usize {
        self.inner.routes().addons.len()
    }

    /// A playback source for setup must match an active addon. The caller
    /// may be checking the saved configuration while an in-memory change
    /// is active. Never let an unsaved URL complete durable setup.
    pub fn has_playback_addon(&self, configured: &BTreeMap<String, AddonSecret>) -> bool {
        self.inner.routes().addons.iter().any(|active| {
            configured.get(&active.id).is_some_and(|saved| {
                saved.playback_links
                    && saved.problem.is_none()
                    && saved.scope() == active.scope
                    && saved.allow_p2p_engine == active.allow_p2p_engine
                    && addons::normalize_addon_url(&saved.url, saved.scope())
                        .is_ok_and(|url| url == active.url)
            })
        })
    }

    /// Display-safe listing of every configured custom addon (never URLs).
    pub fn custom_addons(&self) -> Vec<AddonInfo> {
        self.inner.routes().addon_listing.to_vec()
    }

    /// Discovery shelves for configured Stremio catalog addons (group `list`).
    ///
    /// Uses cached manifest caps only. An addon whose caps are not cached is
    /// skipped and its manifest is warmed in the background, so one slow or
    /// offline addon never stalls discovery on a cold start;
    /// [`AddonShelves::warming`] says so. Addons that explicitly turned every
    /// catalog off are not checked at all.
    /// Feed ids are opaque (`addoncat:…`) and never carry the addon URL.
    pub async fn addon_catalog_shelves(&self) -> AddonShelves {
        let addons = self.inner.routes().addons.clone();
        let mut shelves = AddonShelves::default();
        for addon in addons.iter() {
            if addon.catalogs.as_ref().is_some_and(Vec::is_empty) {
                continue;
            }
            match self.addon_caps(addon, addon_caps::Cold::Prewarm).await {
                Some(caps) => shelves
                    .categories
                    .extend(addon_catalogs::discovery_categories_for(addon, &caps)),
                None => {
                    let key = addon_caps::CapsKey::of(addon);
                    shelves.warming |= !self.inner.caps.failed_recently(&key);
                }
            }
        }
        shelves
    }

    /// The catalog shelf `feed` names. Waits briefly for a manifest nothing
    /// has cached yet.
    pub async fn addon_catalog_feed(&self, feed: &str) -> AddonCatalogLookup {
        self.find_addon_catalog(feed)
            .await
            .unwrap_or(AddonCatalogLookup::Unknown)
    }

    async fn find_addon_catalog(&self, feed: &str) -> Option<AddonCatalogLookup> {
        let (addon_id, type_, _) = addon_catalogs::parse_addon_catalog_feed(feed)?;
        let section = addon_catalogs::section_for_catalog_type(type_)?;
        let addon = self.configured_addon(addon_id)?;
        // A shelf that is switched off is not looked up at all.
        if !AddonCatalogSource::of(&addon).offers(feed) {
            return None;
        }
        let wait = addon_caps::Cold::Wait(addon_caps::cold_wait(addon.timeout));
        let Some(caps) = self.addon_caps(&addon, wait).await else {
            return Some(AddonCatalogLookup::Unavailable(UnreadAddonCatalog {
                label: addon.name.clone(),
                section: section.into(),
                source: addon.source_tag(),
                addon,
            }));
        };
        let shelf = addon_catalogs::discovery_categories_for(&addon, &caps)
            .into_iter()
            .find(|c| c.id == feed)?;
        let catalog = addon_catalogs::resolve_catalog(&addon.id, &caps, feed)?.clone();
        Some(AddonCatalogLookup::Found(AddonCatalogFeed {
            label: shelf.label,
            section: shelf.section,
            source: addon.source_tag(),
            addon,
            catalog,
        }))
    }

    fn configured_addon(&self, id: &str) -> Option<Arc<addons::StremioAddon>> {
        let routes = self.inner.routes();
        routes.addons.iter().find(|a| a.id == id).cloned()
    }

    /// Whether `feed` still belongs to the configuration it was looked up in:
    /// false once its addon was removed, re-pointed or re-added, or any of
    /// the addon's shelves was switched on or off.
    pub fn addon_catalog_is_current(&self, feed: &AddonCatalogFeed) -> bool {
        self.catalog_epoch_lasts(&feed.addon)
    }

    /// [`Self::addon_catalog_is_current`] for a shelf whose manifest could
    /// not be read.
    pub fn unread_addon_catalog_is_current(&self, unread: &UnreadAddonCatalog) -> bool {
        self.catalog_epoch_lasts(&unread.addon)
    }

    fn catalog_epoch_lasts(&self, addon: &addons::StremioAddon) -> bool {
        self.configured_addon(&addon.id)
            .is_some_and(|a| a.catalog_epoch == addon.catalog_epoch)
    }

    /// Fetch one page of a Stremio addon catalog feed. An empty page is the
    /// addon's own answer; anything that went wrong is an error.
    pub async fn fetch_addon_catalog_page(
        &self,
        feed: &AddonCatalogFeed,
        page: u32,
    ) -> Result<CatalogPage> {
        let transport = self.inner.addon_transports.for_scope(feed.addon.scope);
        addon_catalogs::fetch_catalog_page(transport.as_ref(), &feed.addon, &feed.catalog, page)
            .await
            .map_err(|err| anyhow::anyhow!("{err}"))
    }

    /// What cached catalog pages may be kept, by addon id. Pages of any other
    /// addon, source or shelf belong to a configuration that is gone.
    pub fn addon_catalog_sources(&self) -> HashMap<String, AddonCatalogSource> {
        self.inner
            .routes()
            .addons
            .iter()
            .map(|addon| (addon.id.clone(), AddonCatalogSource::of(addon)))
            .collect()
    }

    /// Changes whenever [`Self::addon_catalog_is_current`] may turn false.
    pub fn addon_catalog_epochs(&self) -> Vec<(String, u64)> {
        let routes = self.inner.routes();
        let mut epochs: Vec<_> = routes
            .addons
            .iter()
            .map(|addon| (addon.id.clone(), addon.catalog_epoch))
            .collect();
        epochs.sort();
        epochs
    }

    /// The shelves configured addon `id` advertises, or `None` while its
    /// manifest is not cached. An empty list means it really has none.
    pub async fn addon_catalog_choices(
        &self,
        id: &str,
    ) -> Option<Vec<velvet_proto::AddonCatalogChoice>> {
        let addon = self.configured_addon(id)?;
        let caps = self.addon_caps(&addon, addon_caps::Cold::Prewarm).await?;
        Some(addon_catalogs::catalog_choices(&addon, &caps))
    }

    async fn addon_caps(
        &self,
        addon: &Arc<addons::StremioAddon>,
        cold: addon_caps::Cold,
    ) -> Option<Arc<addon_caps::ManifestCaps>> {
        let transport = self.inner.addon_transports.for_scope(addon.scope);
        addon_caps::caps_for(&self.inner.caps, addon, &transport, cold).await
    }

    /// Remember the manifest `probe` read from `url` for addon `id`, when `id`
    /// is configured with exactly that URL: a just-added addon then has its
    /// catalogs without fetching the manifest twice.
    pub fn seed_addon_manifest(&self, id: &str, url: &AddonUrl, probe: &ManifestProbe) {
        let routes = self.inner.routes();
        if let Some(addon) = routes.addons.iter().find(|a| a.id == id && a.url == *url) {
            addon_caps::seed(&self.inner.caps, addon, probe);
        }
    }

    /// [`PluginHost::custom_addons`] plus the catalog shelves each one
    /// advertises and whether each is shown under Lists. Uses cached
    /// manifests only and warms missing ones in the background.
    pub async fn custom_addons_with_catalogs(&self) -> Vec<AddonInfo> {
        let routes = self.inner.routes();
        let mut listing = routes.addon_listing.to_vec();
        for addon in routes.addons.iter() {
            if let Some(info) = listing.iter_mut().find(|info| info.id == addon.id)
                && let Some(caps) = self.addon_caps(addon, addon_caps::Cold::Prewarm).await
            {
                info.catalogs = addon_catalogs::catalog_choices(addon, &caps);
            }
        }
        listing
    }

    /// Probe every configured addon's manifest concurrently.
    pub async fn probe_addons(&self) -> Vec<AddonInfo> {
        self.probe_addons_limited(usize::MAX).await
    }

    /// Probe at most `limit` addons (in id order); the rest stay
    /// `unchecked`. Callers charge `limit` against a probe budget.
    pub async fn probe_addons_limited(&self, limit: usize) -> Vec<AddonInfo> {
        self.probe_listing(limit, false).await
    }

    /// Include recent ticket resolutions even with a zero probe budget.
    /// A sample only follows a successful probe of the same addon snapshot.
    pub async fn diagnose_addons(&self, limit: usize) -> Vec<AddonInfo> {
        self.probe_listing(limit, true).await
    }

    async fn probe_listing(&self, limit: usize, sample: bool) -> Vec<AddonInfo> {
        let routes = self.inner.routes();
        let mut listing = self
            .inner
            .addon_transports
            .probe_listing(
                routes.addon_listing.to_vec(),
                &routes.addons[..limit.min(routes.addons.len())],
                Some(&self.inner.caps),
                sample,
            )
            .await;
        if sample {
            self.inner
                .incarnations
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .describe_plays(&routes.addons, &mut listing);
        }
        listing
    }

    /// Probe one configured addon; `None` when no addon has this id.
    pub async fn probe_addon(&self, id: &str) -> Option<AddonInfo> {
        self.probe_one(id, false).await.map(|(info, _)| info)
    }

    /// Validate the manifest and, if it offers streams, search that same
    /// configuration. A concurrent edit cannot move the sample to a new URL.
    pub async fn validate_addon(&self, id: &str) -> Option<(AddonInfo, Option<StreamSample>)> {
        self.probe_one(id, true).await
    }

    async fn probe_one(&self, id: &str, sample: bool) -> Option<(AddonInfo, Option<StreamSample>)> {
        let mut result = None;
        let routes = self.inner.routes();
        let mut info = routes.addon_listing.iter().find(|a| a.id == id)?.clone();
        if let Some(addon) = routes.addons.iter().find(|a| a.id == id) {
            let transport = self.inner.addon_transports.for_scope(addon.scope);
            info.status =
                match addon_caps::probe_configured(&self.inner.caps, addon, transport.as_ref())
                    .await
                {
                    Ok(probe) => {
                        if sample && probe.has_streams {
                            result = addons::sample_streams(
                                transport.as_ref(),
                                &addon.url,
                                addon.scope,
                                addon.timeout,
                            )
                            .await
                            .ok();
                        }
                        ProviderStatus::Ok
                    }
                    Err(err) => err.provider_status(),
                };
        }
        Some((info, result))
    }

    /// Validate a candidate addon URL (not yet configured) by fetching its
    /// manifest under `scope`. Never writes the manifest-caps cache.
    pub async fn probe_addon_url(
        &self,
        url: &AddonUrl,
        scope: NetworkScope,
    ) -> Result<ManifestProbe, AddonError> {
        let transport = self.inner.addon_transports.for_scope(scope);
        addons::probe_manifest(transport.as_ref(), url, scope).await
    }

    /// Sample a configured addon (see [`PluginHost::sample_addon_url`]);
    /// `None` when no active addon has this id.
    pub async fn sample_addon(&self, id: &str) -> Option<Result<StreamSample, AddonError>> {
        let addon = self
            .inner
            .routes()
            .addons
            .iter()
            .find(|a| a.id == id)?
            .clone();
        let transport = self.inner.addon_transports.for_scope(addon.scope);
        Some(
            addons::sample_streams(transport.as_ref(), &addon.url, addon.scope, addon.timeout)
                .await,
        )
    }

    /// True when `stream_id` names a debrid-mode addon stream (a ticket).
    pub fn is_playback_stream(stream_id: &str) -> bool {
        addons::ticket_from_stream_id(stream_id).is_some()
    }

    /// The id of the addon a ticketed stream id says it belongs to (`None`
    /// unless `stream_id` is one). A queue of sources uses it to tell which
    /// ones share an addon; [`Self::resolve_playback`] is what checks it.
    pub fn playback_stream_addon(stream_id: &str) -> Option<&str> {
        addons::ticket_parts(stream_id).map(|(addon_id, _)| addon_id)
    }

    /// Play a link-only addon stream: classify the ticket's addon link (see
    /// [`addons::classify_playback`]). A file on another host comes back
    /// as [`AddonPlayback::Direct`], with only that file's URL. A stream
    /// the addon serves itself comes back as [`AddonPlayback::Relay`]: a
    /// handle with no URL in it, whose bytes are read with
    /// [`Self::open_relay`], and this press's [`RelayHold`] on it. Anything
    /// else is that one link's failure.
    ///
    /// **How long a relay lasts.** The hold says that somebody is playing
    /// the file: keep it for as long as the play lasts and drop it when the
    /// play ends, however it ends. A relay that is held lives six hours
    /// from its last press. Dropping the last hold does not end it at once:
    /// it stays for the rest of the ten minutes in which a press of the
    /// same stream is answered from memory, so stopping and pressing play
    /// again costs the addon nothing, and a new press in that time holds it
    /// again for another six hours. A relay nobody holds once that time is
    /// up is retired: what is open on it stops, and its links leave memory.
    /// Taking the hold and giving it back are each one step, so a press is
    /// never answered with a relay that a viewer who just stopped is taking
    /// away. There is no other way to end a relay because its viewer
    /// stopped.
    ///
    /// Tickets only resolve while the addon incarnation they were minted
    /// under is the configured one: an addon that was removed, re-pointed
    /// or re-scoped takes its tickets with it, and adding the same URL back
    /// does not revive them.
    ///
    /// What a play may cost is limited here, because older TV apps retry
    /// blindly (`docs/AIOSTREAMS.md` section 2):
    /// - plays of one ticket share a single attempt, its failure included,
    ///   and the attempt runs to its end even if every caller gives up;
    /// - what a play found is reused for a few minutes, and a failure is
    ///   repeated from memory for as long as its reason says
    ///   ([`PlaybackError`]);
    /// - a rate-limited addon's other tickets answer locally while it cools
    ///   down, and after two failed resolves for one title the addon is not
    ///   asked about that title again for a few minutes;
    /// - at most [`MAX_CONCURRENT_PLAYBACK_RESOLVES`] attempts run at once,
    ///   and each one, its wait for a slot included, ends by one
    ///   [`PLAYBACK_TIMEOUT`] deadline.
    pub async fn resolve_playback(&self, stream_id: &str) -> Result<AddonPlayback, PlaybackError> {
        // The press of play: the deadline and a relay's six hours both
        // count from here, however long the addon takes to answer.
        let pressed = tokio::time::Instant::now();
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
        // The admitted route and the credentials it belongs to, as one snapshot.
        let (addon, admitted) = {
            let ctx = self.inner.ctx.read().unwrap();
            let addon = self
                .inner
                .routes()
                .addons
                .iter()
                .find(|a| a.id == entry.addon_id && a.incarnation == entry.incarnation)
                .cloned();
            (addon, ctx.clone())
        };
        let addon = addon.ok_or(PlaybackError::AddonChanged)?;
        let result = self.resolve_ticket(&addon, entry, admitted, pressed).await;
        self.inner
            .incarnations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_play(&addon, result.as_ref().err().copied())?;
        result
    }

    async fn resolve_ticket(
        &self,
        addon: &Arc<StremioAddon>,
        entry: addons::TicketEntry,
        admitted: Arc<HostContext>,
        pressed: tokio::time::Instant,
    ) -> Result<AddonPlayback, PlaybackError> {
        let deadline = pressed + PLAYBACK_TIMEOUT;
        /// What this press plays.
        enum Found {
            Direct(url::Url),
            /// A relay, and this press's hold on it.
            Relay(AddonRelay, RelayHold),
        }
        enum Step {
            Reuse(Found),
            Join(tokio::sync::watch::Receiver<Option<addons::PlayAnswer>>),
        }
        let step = {
            let mut play = entry.play.lock().unwrap_or_else(|e| e.into_inner());
            let now = tokio::time::Instant::now();
            // A relay is only reused while it can still be played, and
            // this press holds it from the moment it is chosen: checked
            // and held in one step, so a viewer who stops at this very
            // moment cannot take it away in between.
            let reusable = match &*play {
                addons::TicketPlay::Resolved { played, at }
                    if now.duration_since(*at) < PLAYBACK_REUSE =>
                {
                    match played {
                        addons::Played::Direct(target) => Some(Found::Direct(target.clone())),
                        addons::Played::Relay(id) => self
                            .inner
                            .press_relay(id, pressed)
                            .ok()
                            .map(|(relay, hold)| Found::Relay(relay, hold)),
                    }
                }
                _ => None,
            };
            match (&*play, reusable) {
                (_, Some(found)) => Step::Reuse(found),
                (addons::TicketPlay::Failed { error, until }, _)
                    if until.is_none_or(|until| now < until) =>
                {
                    return Err(*error);
                }
                // An attempt is running (its sender is alive and silent).
                (addons::TicketPlay::Flying(answer), _)
                    if answer.borrow().is_none() && answer.has_changed().is_ok() =>
                {
                    Step::Join(answer.clone())
                }
                // Nothing to reuse or repeat: this play starts the ticket's
                // one attempt, unless the addon is cooling down or has used
                // up this title's budget. Those answers cost it nothing.
                _ => {
                    self.inner
                        .playback_limits()
                        .admit(&entry.addon_base, &entry.title, now)?;
                    let (tx, answer) = tokio::sync::watch::channel(None);
                    *play = addons::TicketPlay::Flying(answer.clone());
                    // Detached: a caller that gives up must not cancel what
                    // the next press would otherwise pay for again.
                    tokio::spawn(Inner::fly_playback(
                        self.inner.clone(),
                        addon.clone(),
                        entry.clone(),
                        admitted.clone(),
                        pressed,
                        deadline,
                        tx,
                    ));
                    Step::Join(answer)
                }
            }
        };
        let found = match step {
            Step::Reuse(found) => found,
            // The attempt answers by its own deadline, which is no later
            // than this play's. The grace only covers the hand-over, so a
            // play never reports its own guess over the attempt's answer.
            Step::Join(mut answer) => {
                let waited = tokio::time::timeout_at(
                    deadline + PLAYBACK_JOIN_GRACE,
                    answer.wait_for(|answer| answer.is_some()),
                )
                .await;
                let played = match waited {
                    Ok(Ok(answer)) => answer
                        .clone()
                        .unwrap_or(Err(PlaybackError::Refused(Refusal::Failed)))?,
                    // The attempt ended without an answer (shutdown).
                    Ok(Err(_)) => return Err(PlaybackError::Refused(Refusal::Failed)),
                    Err(_) => return Err(PlaybackError::Refused(Refusal::NotReady)),
                };
                match played {
                    addons::Played::Direct(target) => Found::Direct(target),
                    // This press of play starts the relay's six hours
                    // again, and holds it. A relay that ended while the
                    // attempt was flying is not handed out.
                    addons::Played::Relay(id) => {
                        let (relay, hold) = self.inner.press_relay(&id, pressed)?;
                        Found::Relay(relay, hold)
                    }
                }
            }
        };
        // The addon can have been removed, re-pointed or re-scoped while
        // this play waited: for its attempt, or for one it joined. Nothing
        // found for an incarnation that has ended is handed out, whichever
        // kind of answer it is. (A hold taken for it is given back here.)
        if !self.inner.incarnation_live(&addon.id, addon.incarnation) {
            return Err(PlaybackError::AddonChanged);
        }
        let target = match found {
            Found::Direct(target) => target,
            Found::Relay(relay, hold) => {
                tracing::debug!("addon playback link resolved to a relay");
                return Ok(AddonPlayback::Relay(relay, hold));
            }
        };
        // A target handed out may spell neither the credentials this play
        // was admitted with nor the ones in force now (cheap), whether it
        // was just found, reused from an earlier play, or found by an
        // attempt this play joined under another snapshot.
        if self.inner.target_leaks(&admitted, &target) {
            let mut play = entry.play.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*play, addons::TicketPlay::Resolved { played: addons::Played::Direct(kept), .. } if *kept == target)
            {
                *play = addons::TicketPlay::Idle;
            }
            tracing::warn!("addon playback target carries a configured credential; refused");
            return Err(PlaybackError::LeaksSecret);
        }
        // The filename is scrubbed with the same pair.
        let current = self.inner.context();
        tracing::debug!("addon playback link resolved");
        Ok(AddonPlayback::Direct(ResolvedPlayback::direct(
            target.to_string(),
            Vec::new(),
            entry
                .filename
                .map(|f| scrub_visible(f, &[&admitted, &current])),
            entry.size_bytes,
            None,
            None,
            false,
        )))
    }

    /// The configured addons, each with the number of its current
    /// incarnation, sorted by id. The numbers say nothing about an addon
    /// and are not secret. Two answers differ exactly when an addon was
    /// added, removed, re-pointed or had a host-side setting changed in
    /// between: everything that was made for the old incarnation (tickets,
    /// relays, and whatever a caller remembered about them) is dead then.
    pub fn addon_incarnations(&self) -> Vec<(String, u64)> {
        let mut addons: Vec<(String, u64)> = self
            .inner
            .routes()
            .addons
            .iter()
            .map(|addon| (addon.id.clone(), addon.incarnation))
            .collect();
        addons.sort();
        addons
    }

    /// Whether `relay` can still be opened: it is known, its time is not
    /// up (six hours from its last press while a play holds it, the end of
    /// its reuse window once nobody does), it is still the file it was made
    /// for, and its addon is still the incarnation it was made under. Costs
    /// no request.
    pub fn relay_is_live(&self, relay: &AddonRelay) -> bool {
        self.inner.relay_is_live(relay)
    }

    /// True when `playback` can still be opened (always `true` for direct
    /// links; checks relay liveness and credential generation for relayed ones).
    pub fn playback_is_live(&self, playback: &ResolvedPlayback) -> bool {
        match &playback.target {
            PlaybackTarget::Direct { .. } => true,
            PlaybackTarget::Relayed(relay) => self.relay_is_live(relay),
        }
    }

    /// The relay behind `id`, when it is live ([`Self::relay_is_live`]).
    pub fn lookup_relay(&self, id: &RelayId) -> Option<AddonRelay> {
        self.inner.relay_handle(id)
    }

    /// Take a hold on a relay that another press of play resolved, for a
    /// play that starts on the same file: a phone catching what a TV is
    /// playing. The addon is asked nothing. The hold is what a press gets
    /// from [`Self::resolve_playback`]: it counts as a press, so the
    /// relay's six hours start again, and dropping it gives it back.
    /// Checking that the relay can still be played and holding it are one
    /// step, so the hold is never on a relay that a viewer who just stopped
    /// is taking away. `None` when the relay is no longer live
    /// ([`Self::relay_ended`] says why).
    pub fn hold_relay(&self, relay: &AddonRelay) -> Option<RelayHold> {
        self.inner.hold_relay(relay)
    }

    /// Open the bytes `span` of a relayed stream.
    ///
    /// One `GET` with that `Range` goes to where the stream was resolved
    /// to, never back through the addon's playback link, and only to the
    /// address that answered the resolve when the addon is named on a
    /// private network. Nothing is followed. The answer must be a `206`
    /// for exactly `span` of a file of exactly the relay's size, sent
    /// without a content encoding. Its `ETag`, when it has a strong one,
    /// must be the first strong one any answer for this relay carried; one
    /// that cannot be read (two of them, or not an entity-tag) fails the
    /// answer. Another size or tag ends the relay for good with
    /// [`PlaybackError::SourceChanged`], and counts once against its
    /// title's retry budget, like a failed play. A redirect to one of the
    /// addon's error clips fails with that clip's reason, and any other
    /// redirect just fails.
    ///
    /// When the target answers 401, 403, 404 or 410, its link may have
    /// expired: the playback link is asked once for a new one, by one
    /// request shared with every other caller waiting on this relay, and
    /// the range is asked again there. Every range that was asked before
    /// that refresh gets its answer, a failure included. It happens at
    /// most once in ten minutes and twice in a relay's life, and counts
    /// against the addon's cost limits like a press of play. For a relay
    /// pinned to an address, every request of the refresh goes to that
    /// address too. The new target must be on the addon's own origin and
    /// be the same file, or the relay ends with
    /// [`PlaybackError::SourceChanged`]. An answer that comes in about a
    /// target that has since been replaced is discarded, and the range is
    /// asked of the new one. Nothing is retried once a byte has been
    /// handed out.
    ///
    /// `deadline` is for the response head, any refresh included. The body
    /// may run for hours. The caller applies its own idle timeout and
    /// reports an elapsed read via [`RelayBody::upstream_timed_out`]. Dropping
    /// this future or the body cancels this one range and nothing else.
    ///
    /// From the moment it is admitted until its body is dropped, an open
    /// keeps its relay where removing the addon or dropping the host stops
    /// it, even past the relay's six hours.
    ///
    /// This is a viewer's open: someone is playing the file. A stream that
    /// resolved and then will not start is as expensive to retry as one
    /// that did not resolve, so the first time the addon's server refuses
    /// an open, misses `deadline` or fails to send data on a relay no
    /// viewer has had a byte of, that is counted against the title's retry
    /// budget before the error comes back: once per relay, however many
    /// ranges failed together or were tried again, and not again for a
    /// failure a refresh or the relay's end already counted. A rate limit
    /// starts the addon's cool-down for as long as its server asked. What
    /// the brain decides by itself, a dropped open and a connection failure
    /// before headers do not count. Neither does anything once a viewer has had
    /// a byte: after that a failed range is a failed seek. To look at the
    /// file without playing it, use [`Self::probe_relay`].
    pub async fn open_relay(
        &self,
        relay: &AddonRelay,
        span: RelaySpan,
        deadline: tokio::time::Instant,
    ) -> Result<OpenedRelay, PlaybackError> {
        self.inner
            .open_relay(relay, span, deadline, relay::Purpose::Viewer)
            .await
    }

    /// Open the bytes `span` of a relayed stream to look at them: to tell
    /// what kind of file it is, say. Everything [`Self::open_relay`] checks
    /// about the answer is checked here too, and a file that turns out to
    /// be another one still ends the relay. But a probe is not a viewer:
    ///
    /// - it never asks the playback link for a new target. A stale target
    ///   (401, 403, 404 or 410) is its answer, as a refused range. It does
    ///   wait, inside `deadline`, for a refresh a viewer already started;
    /// - its failure is never counted against the title;
    /// - reading through it does not make the relay one that has started
    ///   for a viewer, and its end does not count as the relay's last use
    ///   when the registry looks for an idle relay to make room.
    pub async fn probe_relay(
        &self,
        relay: &AddonRelay,
        span: RelaySpan,
        deadline: tokio::time::Instant,
    ) -> Result<OpenedRelay, PlaybackError> {
        self.inner
            .open_relay(relay, span, deadline, relay::Purpose::Probe)
            .await
    }

    /// Why `relay` can no longer be played, if it cannot: its addon was
    /// removed or changed ([`PlaybackError::AddonChanged`]), its file
    /// turned out to be another one ([`PlaybackError::SourceChanged`]), or
    /// its time is up ([`PlaybackError::Expired`]). `None` while
    /// [`Self::relay_is_live`]. Costs no request.
    pub fn relay_ended(&self, relay: &AddonRelay) -> Option<PlaybackError> {
        self.inner.relay_ended(relay)
    }

    /// Subtitles from every configured addon whose `subtitles` resource
    /// accepts one of `target`'s `(type, id)` pairs, in the languages `langs`
    /// names (normalized ISO 639-1 codes; empty for any), at most 100 per
    /// addon. Each subtitle carries an opaque ticket; its URL stays in the
    /// host (see [`Self::fetch_addon_subtitle`]).
    pub async fn addon_subtitles(
        &self,
        target: &ScrapeTarget,
        langs: &[String],
    ) -> Vec<AddonSubtitle> {
        addon_subtitles::search(&self.inner, target, langs).await
    }

    /// Fetch an addon subtitle file by ticket: `Ok(None)` when the ticket is
    /// unknown, expired, or its addon was changed or removed; `Err` (fixed
    /// text) when the fetch itself failed. At most 2 MiB, raw bytes.
    pub async fn fetch_addon_subtitle(&self, ticket: &str) -> Result<Option<Vec<u8>>, AddonError> {
        Ok(addon_subtitles::fetch(&self.inner, ticket)
            .await?
            .map(|fetched| fetched.bytes.to_vec()))
    }

    /// A cloneable handle for fetching addon subtitles by ticket later (the
    /// brain's subtitle registry keeps one).
    pub fn addon_subtitle_source(&self) -> AddonSubtitleSource {
        AddonSubtitleSource {
            inner: self.inner.clone(),
        }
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

    /// Fetch an AIOManager collection via its Hydra pull API under `scope`.
    pub async fn fetch_aiomanager_addons(
        &self,
        url: &AioManagerUrl,
        api_key: &AioManagerApiKey,
        scope: NetworkScope,
    ) -> Result<HydraCollection, AioManagerError> {
        let transport = self.inner.addon_transports.for_scope(scope);
        addons::aiomanager::fetch_hydra_addons(transport.as_ref(), url, api_key, scope).await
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
        Ok(Self {
            transports: AddonTransports::production()?,
        })
    }

    pub async fn probe(
        &self,
        url: &AddonUrl,
        scope: NetworkScope,
    ) -> Result<ManifestProbe, AddonError> {
        addons::probe_manifest(self.transports.for_scope(scope).as_ref(), url, scope).await
    }

    pub async fn sample(
        &self,
        url: &AddonUrl,
        scope: NetworkScope,
        timeout: Duration,
    ) -> Result<StreamSample, AddonError> {
        addons::sample_streams(
            self.transports.for_scope(scope).as_ref(),
            url,
            scope,
            timeout,
        )
        .await
    }

    /// Fetch an AIOManager collection via its Hydra pull API under `scope`.
    pub async fn fetch_aiomanager_addons(
        &self,
        url: &AioManagerUrl,
        api_key: &AioManagerApiKey,
        scope: NetworkScope,
    ) -> Result<HydraCollection, AioManagerError> {
        addons::aiomanager::fetch_hydra_addons(
            self.transports.for_scope(scope).as_ref(),
            url,
            api_key,
            scope,
        )
        .await
    }

    /// Probe every valid configured addon; invalid ones keep their problem.
    pub async fn probe_all(&self, addons: &BTreeMap<String, AddonSecret>) -> Vec<AddonInfo> {
        self.probe_listing(addons, false).await
    }

    /// Offline doctor uses the same manifest and sample budget as the brain.
    pub async fn diagnose_addons(&self, addons: &BTreeMap<String, AddonSecret>) -> Vec<AddonInfo> {
        self.probe_listing(addons, true).await
    }

    async fn probe_listing(
        &self,
        addons: &BTreeMap<String, AddonSecret>,
        sample: bool,
    ) -> Vec<AddonInfo> {
        let resolved = addons::resolve_addons(addons, &HashSet::new());
        self.transports
            .probe_listing(resolved.listing, &resolved.active, None, sample)
            .await
    }
}

impl AddonTransports {
    async fn probe_listing(
        &self,
        mut listing: Vec<AddonInfo>,
        active: &[Arc<StremioAddon>],
        cache: Option<&addon_caps::CapsCache>,
        sample: bool,
    ) -> Vec<AddonInfo> {
        // Doctor waits ten seconds for the entire diagnostics response.
        // Manifests already have a six-second cap. Start each sample as
        // soon as its own manifest finishes, sharing one absolute deadline.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        let probes = active.iter().map(|addon| async move {
            let transport = self.for_scope(addon.scope);
            let manifest = match cache {
                Some(cache) => addon_caps::probe_configured(cache, addon, transport.as_ref()).await,
                None => addons::probe_manifest(transport.as_ref(), &addon.url, addon.scope).await,
            };
            let (status, has_streams) = match manifest {
                Ok(probe) => (ProviderStatus::Ok, probe.has_streams),
                Err(error) => (error.provider_status(), false),
            };
            let note = if sample && has_streams {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                let result = if remaining.is_zero() {
                    None
                } else {
                    addons::sample_streams(
                        transport.as_ref(),
                        &addon.url,
                        addon.scope,
                        addon.timeout.min(remaining),
                    )
                    .await
                    .ok()
                };
                match result {
                    None => Some("The sample search failed. Try again later.".into()),
                    Some(s) if s.streams == 0 => {
                        Some("The sample search returned no streams for this title.".into())
                    }
                    Some(s) => s.unplayable_warning(),
                }
            } else {
                None
            };
            (&addon.id, status, note)
        });
        for (id, status, note) in futures::future::join_all(probes).await {
            if let Some(info) = listing.iter_mut().find(|info| info.id == *id) {
                info.status = status;
                info.sample_note = note;
            }
        }
        listing
    }
}

/// One scraped stream; `ticket` is set for debrid-mode addon streams.
struct Scraped {
    raw: wit_types::RawStream,
    ticket: Option<String>,
    /// Found through a TMDb id at TMDb's own coordinates while the provider
    /// coordinates were remapped for IMDb: its files follow TMDb numbering.
    tmdb_numbered: bool,
    /// Host-validated v2 scraper hints (curation, release group, sub langs).
    hints: Option<ScrapeHints>,
}

impl Scraped {
    fn torrent(raw: wit_types::RawStream) -> Self {
        Self {
            raw,
            ticket: None,
            tmdb_numbered: false,
            hints: None,
        }
    }
}

/// [`PluginHost::scrape_all_target_numbered`]: the merged candidates,
/// the info hashes only TMDb-numbered routes found (a `tmdb:` addon pair, or
/// a v2 TMDb-coordinate query, while the target's coordinates are IMDb's), and
/// canonical-hash-fused v2 scraper hints (`seadex` curation, release groups,
/// subtitle languages).
#[derive(Debug, Default)]
pub struct ScrapeResult {
    pub candidates: Vec<StreamCandidate>,
    pub tmdb_numbered: Vec<String>,
    pub hints: HashMap<String, ScrapeHints>,
    /// At least one eligible lookup failed or is cooling down. A successful
    /// empty answer remains distinguishable from a timeout or refusal.
    pub incomplete: bool,
}

/// `(provider id, elapsed ms, streams or error)` for one scraper or addon.
type ScrapeOutcome = (String, u64, Result<Vec<Scraped>, String>);

/// One plugin's answer in a fan-out.
struct FanOut<T> {
    id: String,
    elapsed_ms: u64,
    result: Result<T, String>,
    meter: MeterSnapshot,
}

/// Convert and dedupe scraper outcomes (in order: first provider wins the
/// attribution; later duplicates only fill in seeders/size/cached/filename).
fn merge_scrape_outcomes(
    outcomes: Vec<ScrapeOutcome>,
    secrets: &[&Arc<HostContext>],
) -> ScrapeResult {
    // Every distinct credential value, lowercased once per merge (the
    // snapshots are usually the same `Arc`).
    let mut folded: Vec<String> = Vec::new();
    let mut seen_ctx: Vec<&Arc<HostContext>> = Vec::new();
    for ctx in secrets {
        if seen_ctx.iter().any(|s| Arc::ptr_eq(s, ctx)) {
            continue;
        }
        seen_ctx.push(ctx);
        for v in &ctx.secret_values {
            let v = String::from_utf8_lossy(v).to_ascii_lowercase();
            if !folded.contains(&v) {
                folded.push(v);
            }
        }
    }
    let mut out: Vec<StreamCandidate> = Vec::new();
    let mut incomplete = false;
    let mut out_file_scoped: Vec<bool> = Vec::new();
    // Torrent (canonical hash) -> (found by a TMDb-numbered route, found by
    // any other route, the spellings it was found under).
    let mut numbering: HashMap<String, (bool, bool, Vec<String>)> = HashMap::new();
    let mut fused_hints: HashMap<String, ScrapeHints> = HashMap::new();
    let mut index: HashMap<(String, Option<u32>), usize> = HashMap::new();
    for (plugin_id, elapsed_ms, outcome) in outcomes {
        tracing::debug!(elapsed_ms, ok = outcome.is_ok(), "scrape finished");
        let streams = match outcome {
            Ok(s) => s,
            Err(_) => {
                incomplete = true;
                continue;
            }
        };
        for mut scraped in streams {
            scrub_raw(&mut scraped.raw, secrets);
            // A hash or URL that spells a credential is not a stream.
            // Fields that could never become a candidate are dropped first,
            // so the checks below stay bounded.
            if scraped
                .raw
                .direct_url
                .as_ref()
                .is_some_and(|u| u.len() > MAX_GUEST_STRING_BYTES)
            {
                scraped.raw.direct_url = None;
            }
            // Trimmed first, so padding never reaches the matchers below.
            scraped.raw.info_hash = scraped.raw.info_hash.take().and_then(|h| {
                let trimmed = h.trim();
                (trimmed.len() <= 64).then(|| trimmed.to_owned())
            });
            let reveals = |s: Option<&str>| {
                s.is_some_and(|s| {
                    secrets
                        .iter()
                        .any(|ctx| ctx.secret_matcher.contains(s.as_bytes()))
                })
            };
            // A hash is stored lowercased: a valid one must not be a
            // case-folded spelling of (part of) a credential either. (An
            // invalid hash never reaches a candidate and is not compared.)
            let hash_folds_a_secret = scraped.raw.info_hash.as_deref().is_some_and(|h| {
                let h = h.trim().to_ascii_lowercase();
                is_valid_info_hash(&h)
                    && folded
                        .iter()
                        .any(|v| v.contains(&h) || (v.len() >= 8 && h.contains(v.as_str())))
            });
            if reveals(scraped.raw.info_hash.as_deref())
                || hash_folds_a_secret
                || reveals(scraped.raw.direct_url.as_deref())
            {
                tracing::warn!("stream dropped: its hash or URL carries a configured credential");
                continue;
            }
            let tmdb_numbered = scraped.tmdb_numbered;
            let hints = scraped.hints;
            let mut candidate = match scraped.ticket {
                Some(ticket) => ticket_candidate(&plugin_id, scraped.raw, &ticket),
                None => match stream_candidate_from_wit(&plugin_id, scraped.raw) {
                    Some(candidate) => candidate,
                    None => continue,
                },
            };
            let incoming_file_scoped =
                hints.as_ref().is_some_and(|h| h.size_is_file) && candidate.size_bytes > 0;
            if let Some(ref h) = hints
                && candidate.release_group.is_none()
            {
                candidate.release_group = h.release_group.clone();
            }
            // Collapse spellings only in the identity key. Keep the first
            // provider's spelling and record every route for numbering below.
            let source = if let Some(hash) = &candidate.info_hash {
                let torrent = canonical_info_hash(hash).unwrap_or_else(|| hash.clone());
                let seen = numbering.entry(torrent.clone()).or_default();
                if tmdb_numbered {
                    seen.0 = true
                } else {
                    seen.1 = true
                }
                if !seen.2.contains(hash) {
                    seen.2.push(hash.clone());
                }
                if let Some(h) = hints {
                    let entry = fused_hints.entry(torrent.clone()).or_default();
                    let is_curation_source = h.curation.is_some();
                    // Allowlisted curation (`best` beats `alt`) and SeaDex release group win.
                    let incoming_best = h.curation.as_deref() == Some("best");
                    let existing_best = entry.curation.as_deref() == Some("best");
                    if incoming_best || (!existing_best && h.curation.is_some()) {
                        entry.curation = h.curation.clone();
                    }
                    entry.dual_audio |= h.dual_audio;
                    if let Some(group) = h.release_group
                        && (entry.release_group.is_none() || is_curation_source)
                    {
                        entry.release_group = Some(group);
                    }
                    for lang in h.sub_langs {
                        if entry.sub_langs.len() < 16 && !entry.sub_langs.contains(&lang) {
                            entry.sub_langs.push(lang);
                        }
                    }
                }
                torrent
            } else {
                // Ticketed streams have neither a hash nor a URL.
                candidate
                    .direct_url
                    .clone()
                    .unwrap_or_else(|| candidate.id.clone())
            };
            let key = (source, candidate.file_idx);
            match index.get(&key) {
                Some(&i) => {
                    let existing = &mut out[i];
                    existing.seeders = existing.seeders.max(candidate.seeders);
                    // Prefer positive file-scoped bytes over an earlier scraper's torrent/pack size
                    // so `size_bytes` and `size_is_file` stay strictly synchronized per `(hash, file_idx)`.
                    if incoming_file_scoped && !out_file_scoped[i] {
                        existing.size_bytes = candidate.size_bytes;
                        out_file_scoped[i] = true;
                    } else if existing.size_bytes == 0 && candidate.size_bytes > 0 {
                        existing.size_bytes = candidate.size_bytes;
                        out_file_scoped[i] = incoming_file_scoped;
                    }
                    existing.cached |= candidate.cached;
                    if existing.filename.is_none() {
                        existing.filename = candidate.filename;
                    }
                    if (existing.release_group.is_none() || plugin_id == "seadex")
                        && let Some(g) = candidate.release_group
                    {
                        existing.release_group = Some(g);
                    }
                }
                None => {
                    index.insert(key, out.len());
                    out.push(candidate);
                    out_file_scoped.push(incoming_file_scoped);
                }
            }
        }
    }
    // Each file now has a single surviving candidate. Its size and
    // provenance were merged together, even across hex/base32 spellings.
    for (candidate, file_scoped) in out.iter_mut().zip(out_file_scoped) {
        if let Some(hash) = candidate.info_hash.as_deref() {
            let canon = canonical_info_hash(hash).unwrap_or_else(|| hash.to_string());
            if file_scoped {
                fused_hints
                    .entry(canon.clone())
                    .or_default()
                    .size_is_file_indices
                    .push(candidate.file_idx);
            }
            if let Some(h) = fused_hints.get(&canon)
                && candidate.release_group.is_none()
            {
                candidate.release_group = h.release_group.clone();
            }
        }
    }
    // Only where every route that found a torrent, under any spelling,
    // numbers like TMDb; then every spelling of it is listed (so the
    // decision never depends on which spelling came last).
    let mut tmdb_numbered: Vec<String> = numbering
        .into_values()
        .filter(|(tmdb, other, _)| *tmdb && !*other)
        .flat_map(|(_, _, spellings)| spellings)
        .collect();
    tmdb_numbered.sort();
    ScrapeResult {
        candidates: out,
        tmdb_numbered,
        hints: fused_hints,
        incomplete,
    }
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
                Ok(answers) => {
                    for (hash, answer) in check.hashes.iter().zip(answers) {
                        if *answer == CacheAnswer::Ready {
                            out.entry(check.originals[hash].clone())
                                .or_insert_with(|| id.clone());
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

    /// What a configured debrid provider can do (`None` when it isn't one).
    pub fn debrid_capabilities(&self, provider: &str) -> Option<DebridCaps> {
        self.debrids()
            .iter()
            .find(|p| p.info.id == provider)
            .map(|p| match &p.kind {
                PluginKind::DebridV2(_, caps) => *caps,
                _ => DebridCaps::default(),
            })
    }

    /// Upstream requests one resolve through `provider` may make, which is
    /// what the brain prepays from its debrid budget. v1 providers keep
    /// today's charge; v2 providers are capped at exactly this many.
    pub fn resolve_allowance(&self, provider: &str) -> u32 {
        match self
            .inner
            .routes()
            .plugins
            .iter()
            .find(|p| p.info.id == provider)
            .map(|p| p.kind.abi())
        {
            Some(Abi::V2) => v2_resolve_allowance(provider),
            _ => V1_RESOLVE_ALLOWANCE,
        }
    }

    /// Forget an account ref read under `generation` (the play through it
    /// failed, or the account no longer lists the hash). A ref published
    /// under newer credentials is kept.
    pub fn forget_account_ref(&self, provider: &str, info_hash: &str, generation: u64) {
        if let Some(hash) = canonical_info_hash(info_hash) {
            self.inner
                .account_refs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(provider, &hash, generation);
        }
    }

    /// Ask every configured debrid plugin (in parallel) which of `info_hashes`
    /// are cached, keeping each provider's answer (or error) separate so the
    /// brain can tell a definitive "not cached" from a failed check.
    pub async fn check_debrid_cache_by_provider(&self, info_hashes: &[String]) -> DebridCacheCheck {
        self.check_debrid_cache_with(None, info_hashes).await
    }

    /// [`Self::check_debrid_cache_by_provider`] limited to `providers` (all
    /// configured debrid plugins when `None`), so each provider can be checked
    /// under its own budget. v2 providers run read-only under
    /// [`check_cache_allowance`] upstream requests.
    pub async fn check_debrid_cache_with(
        &self,
        providers: Option<&[String]>,
        info_hashes: &[String],
    ) -> DebridCacheCheck {
        self.check_debrid_cache_deadline(providers, info_hashes, CACHE_CHECK_TIMEOUT.into())
            .await
    }

    pub async fn check_debrid_cache_until(
        &self,
        providers: Option<&[String]>,
        info_hashes: &[String],
        deadline: tokio::time::Instant,
    ) -> DebridCacheCheck {
        self.check_debrid_cache_deadline(
            providers,
            info_hashes,
            CallDeadline::cache_check(deadline),
        )
        .await
    }

    async fn check_debrid_cache_deadline(
        &self,
        providers: Option<&[String]>,
        info_hashes: &[String],
        deadline: CallDeadline,
    ) -> DebridCacheCheck {
        let mut check = DebridCacheCheck::default();
        for h in info_hashes {
            // Keys keep the caller's (lowercased) spelling, the one persisted
            // cache truth uses; v2 plugins are handed canonical hex below.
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
        let routes = self.inner.routes();
        let debrids: Vec<Arc<LoadedPlugin>> = routes
            .debrids
            .iter()
            .filter(|p| providers.is_none_or(|ids| ids.iter().any(|id| id == &p.info.id)))
            .cloned()
            .collect();
        let allowance = check_cache_allowance(check.hashes.len());
        // fan_out returns answers in plugin load order.
        let outcomes = self
            .fan_out(
                &debrids,
                routes.health_generation,
                deadline,
                (CallMode::ReadOnly, Some(allowance)),
                move |plugin, mut store| {
                    let hashes = hashes.clone();
                    store
                        .data()
                        .call
                        .meter
                        .cache_check
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    // The store's own credential snapshot scrubs its errors.
                    let needles = store.data().ctx.redactions.clone();
                    async move {
                        let answer: Result<Vec<CacheAnswer>, DebridFailure> = match &plugin.kind {
                            PluginKind::Debrid(pre) => {
                                let inst = pre.instantiate_async(&mut store).await?;
                                match inst
                                    .velvet_provider_debrid_provider()
                                    .call_check_cache(&mut store, &hashes)
                                    .await?
                                {
                                    Ok(flags) => {
                                        Ok(flags.into_iter().map(CacheAnswer::from_v1).collect())
                                    }
                                    Err(e) => Err(DebridFailure::Upstream(cap_str(e))),
                                }
                            }
                            PluginKind::DebridV2(pre, _) => {
                                // One canonical hex hash per key, answers in key order.
                                let canonical: Vec<String> = hashes
                                    .iter()
                                    .map(|h| canonical_info_hash(h).unwrap_or_else(|| h.clone()))
                                    .collect();
                                let inst = pre.instantiate_async(&mut store).await?;
                                match inst
                                    .velvet_provider_debrid_provider()
                                    .call_check_cache(&mut store, &canonical)
                                    .await?
                                {
                                    Ok(states) => {
                                        Ok(states.into_iter().map(CacheAnswer::from_wit).collect())
                                    }
                                    Err(e) => Err(DebridFailure::from_wit(
                                        e,
                                        &needles,
                                        store.data().call.meter.retry_after(),
                                    )),
                                }
                            }
                            _ => unreachable!("only debrid plugins are routed here"),
                        };
                        let meter = &store.data().call.meter;
                        let observed = meter.snapshot();
                        let answer = normalize_cache_answer(answer, observed, hashes.len());
                        if let Err(err) = &answer {
                            meter.guest_failure(err);
                        }
                        Ok(Ok(answer))
                    }
                },
            )
            .await;
        for outcome in outcomes {
            check.meters.push((outcome.id.clone(), outcome.meter));
            let answer = outcome
                .result
                .unwrap_or_else(|host| Err(DebridFailure::Host(host)));
            check.outcomes.push((outcome.id, answer));
        }
        check
    }

    /// Resolve an info-hash to a direct CDN URL through `debrid_id`, or through
    /// each configured debrid plugin in order until one succeeds. v2 plugins
    /// get the matching heuristic [`FileSelector`] and keep the error wording
    /// the brain's play path parses (`torrent is not cached`, `no file
    /// matches`, `rate limit`).
    pub async fn resolve_debrid(
        &self,
        debrid_id: Option<&str>,
        info_hash: &str,
        file_idx: Option<u32>,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> Result<ResolvedPlayback> {
        self.resolve_debrid_metered(debrid_id, info_hash, file_idx, season, episode)
            .await
            .result
    }

    /// [`Self::resolve_debrid`], plus what the attempt cost upstream (every
    /// provider tried, v1 and v2), so a prepaid budget can be settled.
    pub async fn resolve_debrid_metered(
        &self,
        debrid_id: Option<&str>,
        info_hash: &str,
        file_idx: Option<u32>,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> MeteredResolve {
        let mut meter = MeterSnapshot::default();
        let mut generation = self.provider_generation();
        let result = self
            .resolve_debrid_counted(
                debrid_id,
                info_hash,
                file_idx,
                season,
                episode,
                &mut meter,
                &mut generation,
            )
            .await;
        MeteredResolve {
            result,
            meter,
            generation,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn resolve_debrid_counted(
        &self,
        debrid_id: Option<&str>,
        info_hash: &str,
        file_idx: Option<u32>,
        season: Option<u16>,
        episode: Option<u16>,
        meter: &mut MeterSnapshot,
        generation: &mut u64,
    ) -> Result<ResolvedPlayback> {
        // v1 plugins keep the caller's (lowercased) spelling, exactly as
        // before v2; v2 calls, account refs and snapshots use canonical hex.
        let spelled = info_hash.trim().to_ascii_lowercase();
        let Some(hash) = canonical_info_hash(&spelled).filter(|_| is_valid_info_hash(&spelled))
        else {
            bail!("invalid info hash '{info_hash}'");
        };
        let routes = self.inner.routes();
        let candidates: Vec<Arc<LoadedPlugin>> = match debrid_id {
            Some(id) => {
                let p = routes
                    .plugins
                    .iter()
                    .find(|p| p.info.id == id && p.kind.is_debrid())
                    .ok_or_else(|| anyhow!("no debrid plugin '{id}' loaded"))?;
                if !self.inner.slot_configured(id) {
                    bail!("debrid plugin '{id}' has no credential configured");
                }
                vec![p.clone()]
            }
            None => routes.debrids.to_vec(),
        };
        if candidates.is_empty() {
            bail!("no configured debrid plugins loaded");
        }
        let selector = FileSelector::heuristic(file_idx, season, episode);
        let mut errors = Vec::new();
        for plugin in &candidates {
            match &plugin.kind {
                PluginKind::Debrid(pre) => {
                    let mut store = self.inner.plugin_store(plugin, routes.health_generation);
                    *generation = store.data().ctx.generation;
                    let res = with_exec_timeout(
                        &self.inner,
                        &plugin.info.id,
                        RESOLVE_TIMEOUT,
                        store.data().call.meter.clone(),
                        async {
                            let inst = pre.instantiate_async(&mut store).await?;
                            inst.velvet_provider_debrid_provider()
                                .call_resolve(&mut store, &spelled, file_idx, season, episode)
                                .await
                        },
                    )
                    .await;
                    let call = &store.data().call.meter;
                    if let Err(message) = &res {
                        call.guest_failure(&v1_resolve_failure(&plugin.info.id, message.clone()));
                    }
                    call.finish(&plugin.info.id, true);
                    meter.absorb(&call.snapshot());
                    match res {
                        Ok(stream) if valid_direct_url(&stream.direct_url) => {
                            return Ok(ResolvedPlayback::direct(
                                stream.direct_url,
                                cap_headers(stream.headers),
                                cap_opt_str(stream.filename),
                                stream.size_bytes,
                                None,
                                stream.expires_at_epoch,
                                false,
                            ));
                        }
                        Ok(stream) if stream.direct_url.len() > MAX_GUEST_STRING_BYTES => {
                            errors.push(format!("{}: direct url too long", plugin.info.id));
                        }
                        Ok(stream) => {
                            let redacted = self.inner.redact_error(stream.direct_url);
                            errors.push(format!(
                                "{}: invalid direct url '{redacted}'",
                                plugin.info.id
                            ));
                        }
                        Err(e) => errors.push(e),
                    }
                }
                PluginKind::DebridV2(..) => {
                    let mut outcome = self
                        .resolve_v2(
                            plugin,
                            routes.health_generation,
                            &hash,
                            &selector,
                            CallMode::Mutating,
                        )
                        .await;
                    meter.absorb(&outcome.meter);
                    *generation = outcome.generation;
                    if outcome.result.is_ok() {
                        outcome.retain_created();
                    }
                    match outcome.result {
                        Ok(playback) => return Ok(playback),
                        Err(failure) => errors.push(format!(
                            "{}: {}",
                            plugin.info.id,
                            failure.legacy_text(selector.is_episode())
                        )),
                    }
                }
                _ => {}
            }
        }
        bail!("debrid resolve failed: {}", errors.join("; "))
    }

    /// Resolve through one v2 debrid provider with an explicit selector,
    /// keeping the typed failure and the request meter. Exact selectors never
    /// fall back to heuristics, and the identity the plugin reports is
    /// re-checked against the request before the URL is returned.
    pub async fn resolve_debrid_on(
        &self,
        provider: &str,
        info_hash: &str,
        selector: &FileSelector,
    ) -> DebridResolveOutcome {
        let routes = self.inner.routes();
        let generation = routes.provider_generation;
        let failed = |failure| DebridResolveOutcome {
            result: Err(failure),
            meter: MeterSnapshot::default(),
            generation,
            cleanup: None,
        };
        let Some(hash) = canonical_info_hash(info_hash) else {
            return failed(DebridFailure::Host("invalid info hash".into()));
        };
        let Some(plugin) = routes
            .debrids
            .iter()
            .find(|p| p.info.id == provider)
            .cloned()
        else {
            return failed(DebridFailure::Host(format!(
                "no configured debrid plugin '{provider}'"
            )));
        };
        // v1 has no exact selection: only heuristic selectors map onto it,
        // and its requests are metered like any other resolve.
        let (file_idx, season, episode) = match (&plugin.kind, selector) {
            (PluginKind::DebridV2(..), _) => {
                return self
                    .resolve_v2(
                        &plugin,
                        routes.health_generation,
                        &hash,
                        selector,
                        CallMode::Mutating,
                    )
                    .await;
            }
            (_, FileSelector::Exact { .. }) => return failed(DebridFailure::Unsupported),
            (
                _,
                FileSelector::Episode {
                    season,
                    episode,
                    file_idx_hint,
                },
            ) => (*file_idx_hint, *season, Some(*episode)),
            (_, FileSelector::Best(hint)) => (*hint, None, None),
        };
        let metered = self
            .resolve_debrid_metered(Some(provider), info_hash, file_idx, season, episode)
            .await;
        DebridResolveOutcome {
            result: metered
                .result
                .map_err(|e| v1_resolve_failure(provider, format!("{e:#}"))),
            meter: metered.meter,
            generation: metered.generation,
            cleanup: None,
        }
    }

    pub fn supports_exact_resolve(&self, provider: &str) -> bool {
        self.debrids()
            .iter()
            .any(|p| p.info.id == provider && matches!(p.kind, PluginKind::DebridV2(..)))
    }

    /// Exact playback from an existing record, or a provider's inventory-only
    /// link endpoint. The host prohibits account writes for this call.
    pub async fn resolve_existing_debrid_on(
        &self,
        provider: &str,
        info_hash: &str,
        selector: &FileSelector,
    ) -> DebridResolveOutcome {
        let routes = self.inner.routes();
        if let Some(hash) = canonical_info_hash(info_hash)
            && let Some(plugin) = routes
                .debrids
                .iter()
                .find(|p| p.info.id == provider && matches!(p.kind, PluginKind::DebridV2(..)))
        {
            return self
                .resolve_v2(
                    plugin,
                    routes.health_generation,
                    &hash,
                    selector,
                    CallMode::ExistingPlayback,
                )
                .await;
        }
        DebridResolveOutcome {
            result: Err(DebridFailure::Unsupported),
            meter: MeterSnapshot::default(),
            generation: self.provider_generation(),
            cleanup: None,
        }
    }

    async fn resolve_v2(
        &self,
        plugin: &LoadedPlugin,
        health_generation: u64,
        hash: &str,
        selector: &FileSelector,
        mode: CallMode,
    ) -> DebridResolveOutcome {
        // The ref is looked up under the generation of the credentials this
        // very call runs with: a rotation between the lookup and the store
        // can never hand one account's ref to another account's key.
        let id = plugin.info.id.as_str();
        let mut store = self.inner.plugin_store_with(
            plugin,
            health_generation,
            mode,
            Some(v2_resolve_allowance(id)),
        );
        let generation = store.data().ctx.generation;
        let failed = |failure| DebridResolveOutcome {
            result: Err(failure),
            meter: MeterSnapshot::default(),
            generation,
            cleanup: None,
        };
        let PluginKind::DebridV2(pre, _) = &plugin.kind else {
            return failed(DebridFailure::Host("not a v2 debrid plugin".into()));
        };
        let wit_selector = match selector.to_wit() {
            Ok(s) => s,
            Err(failure) => return failed(failure),
        };
        let account_ref = self
            .inner
            .account_refs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id, hash, generation);
        let meter = store.data().call.meter.clone();
        let needles = store.data().ctx.redactions.clone();
        let cleanup = if id == "torbox" {
            let key = (store.data().ctx.account_generation, hash.to_owned());
            loop {
                let wait = {
                    let mut pending = self
                        .inner
                        .torbox_pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    pending.retain(|_, rx| !*rx.borrow());
                    if let Some(rx) = pending.get(&key) {
                        Some(rx.clone())
                    } else {
                        // Register BOTH Mutating and ExistingPlayback resolves on the
                        // per-torrent barrier so ExistingPlayback can never race a
                        // subsequent Mutating create before reading the account list.
                        let cleanup = v2::TorBoxCleanup::arm(store.data_mut());
                        pending.insert(key, cleanup.settled_rx());
                        break Some(cleanup);
                    }
                };
                if let Some(mut rx) = wait {
                    let _ = rx.wait_for(|&done| done).await;
                }
            }
        } else {
            None
        };
        let res = with_exec_timeout(
            &self.inner,
            id,
            RESOLVE_TIMEOUT,
            store.data().call.meter.clone(),
            async {
                let inst = pre.instantiate_async(&mut store).await?;
                let answer = inst
                    .velvet_provider_debrid_provider()
                    .call_resolve(&mut store, hash, &wit_selector, account_ref.as_deref())
                    .await?;
                Ok(Ok(answer))
            },
        )
        .await;
        enum PendingResolve {
            Ready(ResolvedPlayback),
            SealedTorBox {
                real: url::Url,
                account_generation: u64,
                selected: SelectedFile,
                expires_at_epoch: Option<u64>,
                account_scoped: bool,
                admitted_ctx: Arc<HostContext>,
            },
        }
        let pending = match res {
            Ok(Ok(file)) => {
                let selected = SelectedFile::from_wit(file.file);
                let sealed_links = store
                    .data()
                    .call
                    .sealed_torbox_links
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let matched_sealed = (id == "torbox")
                    .then(|| {
                        sealed_links
                            .iter()
                            .find(|link| link.stand_in == file.direct_url)
                            .cloned()
                    })
                    .flatten();
                let smuggled_nonce = id == "torbox"
                    && matched_sealed.is_none()
                    && sealed_links
                        .iter()
                        .any(|link| file.direct_url.contains(&link.nonce));
                let expires_at_epoch = file.expires_at_epoch.or_else(|| {
                    // TorBox documents a one-hour minimum start window.
                    (id == "torbox").then(|| {
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |elapsed| elapsed.as_secs())
                            + 3600
                    })
                });
                let expired = file.expires_at_epoch.is_some_and(|epoch| {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |elapsed| elapsed.as_secs());
                    epoch <= now
                });
                let account_scoped = if id == "torbox" {
                    !meter.has_torbox_created()
                } else {
                    account_ref.is_some()
                };
                if let Some(sealed) = matched_sealed {
                    let current = self.inner.context();
                    let admitted = store.data().ctx.clone();
                    let still_valid_secret = current.account_generation
                        == sealed.account_generation
                        && policy::split_torbox_cdn_url(&sealed.real).is_some_and(|split| {
                            policy::secret_for_slot("torbox", &current.secrets)
                                == Some(split.token.as_str())
                                && !current
                                    .secret_matcher
                                    .contains_any_case(split.scrubbed.as_str().as_bytes())
                        });
                    if !file.headers.is_empty() {
                        Err(DebridFailure::Host(
                            "TorBox sealed link must not carry guest headers".into(),
                        ))
                    } else if sealed.file_id.is_some()
                        && selected.provider_file_id.as_deref() != sealed.file_id.as_deref()
                    {
                        Err(DebridFailure::SelectionMismatch)
                    } else if !still_valid_secret {
                        Err(DebridFailure::Host(
                            "TorBox credential changed during resolve".into(),
                        ))
                    } else if torbox_placeholder_url(sealed.real.as_str()) {
                        Err(DebridFailure::NotCached)
                    } else if expired {
                        Err(DebridFailure::Host(
                            "resolved download link is already expired".into(),
                        ))
                    } else if !selector.verify(&selected) {
                        Err(DebridFailure::SelectionMismatch)
                    } else {
                        Ok(PendingResolve::SealedTorBox {
                            real: sealed.real,
                            account_generation: sealed.account_generation,
                            selected,
                            expires_at_epoch,
                            account_scoped,
                            admitted_ctx: admitted,
                        })
                    }
                } else if id == "torbox"
                    && (smuggled_nonce
                        || file.direct_url.contains("[redacted]")
                        || [&store.data().ctx, &self.inner.context()]
                            .iter()
                            .any(|ctx| {
                                ctx.secret_matcher
                                    .contains_any_case(file.direct_url.as_bytes())
                            }))
                {
                    Err(DebridFailure::Host(
                        "TorBox download link contains a configured credential".into(),
                    ))
                } else if id == "torbox" && torbox_placeholder_url(&file.direct_url) {
                    Err(DebridFailure::NotCached)
                } else if !valid_direct_url(&file.direct_url) {
                    Err(DebridFailure::Host("invalid direct url".into()))
                } else if expired {
                    Err(DebridFailure::Host(
                        "resolved download link is already expired".into(),
                    ))
                } else if !selector.verify(&selected) {
                    Err(DebridFailure::SelectionMismatch)
                } else {
                    Ok(PendingResolve::Ready(ResolvedPlayback::direct(
                        file.direct_url,
                        cap_headers(file.headers),
                        Some(selected.filename.clone()),
                        Some(selected.byte_length),
                        Some(selected),
                        expires_at_epoch,
                        account_scoped,
                    )))
                }
            }
            Ok(Err(e)) => Err(DebridFailure::from_wit(e, &needles, meter.retry_after())),
            Err(host) => Err(DebridFailure::Host(host)),
        };
        drop(store);
        let result = match pending {
            Ok(PendingResolve::Ready(playback)) => Ok(playback),
            Ok(PendingResolve::SealedTorBox {
                real,
                account_generation,
                selected,
                expires_at_epoch,
                account_scoped,
                admitted_ctx,
            }) => {
                let public_transport = self.inner.addon_transports.for_scope(NetworkScope::Public);
                let deadline = tokio::time::Instant::now() + RESOLVE_TIMEOUT;
                match addons::probe_debrid_cdn(
                    public_transport.as_ref(),
                    &real,
                    Some(selected.byte_length),
                    deadline,
                )
                .await
                {
                    Ok(identity) => self
                        .inner
                        .admit_debrid_relay(
                            "torbox",
                            account_generation,
                            real,
                            identity,
                            Some(selected.filename.clone()),
                            expires_at_epoch,
                            &admitted_ctx,
                        )
                        .map(|relay| ResolvedPlayback {
                            target: PlaybackTarget::Relayed(relay),
                            filename: Some(selected.filename.clone()),
                            size_bytes: Some(selected.byte_length),
                            selected: Some(selected),
                            expires_at_epoch,
                            account_scoped,
                        }),
                    Err(err) => Err(err),
                }
            }
            Err(err) => Err(err),
        };
        let cleanup = if result.is_ok() {
            cleanup.and_then(|cleanup| {
                if meter.has_torbox_created() {
                    Some(CreatedTorrentGuard(cleanup))
                } else {
                    // Existing TorBox torrent reused: nothing to delete, release the
                    // per-torrent settlement barrier immediately.
                    cleanup.keep();
                    None
                }
            })
        } else {
            if let Some(cleanup) = cleanup {
                if Arc::strong_count(&cleanup) == 1 {
                    // Wait for the bounded delete inline before returning the error so
                    // an immediate retry cannot race the background deletion.
                    cleanup.cleanup_now().await;
                } else {
                    // An in-flight create task after timeout still owns a handle and
                    // will clean up and signal `settled` when it finishes.
                    drop(cleanup);
                }
            }
            None
        };
        // A play through the ref failed (and, having tried the account's own
        // link, the plugin did not fall back to the add flow): the next play
        // takes the add flow instead. A rate limit says nothing about the
        // ref, and neither does a call that never sent a request (refused
        // while queueing).
        if let Err(failure) = &result {
            meter.guest_failure(failure);
        }
        meter.finish(id, true);
        let sent = meter.snapshot();
        if let Err(failure) = &result
            && account_ref.is_some()
            && sent.requests > 0
            && !sent.rate_limited
            && !sent.mutation_blocked
            && !matches!(sent.failure, Some(FetchFailure::Http(401)))
            && !matches!(
                failure,
                DebridFailure::RateLimited { .. }
                    | DebridFailure::NoMatchingFile
                    | DebridFailure::AuthFailed
            )
        {
            self.forget_account_ref(id, hash, generation);
        }
        DebridResolveOutcome {
            result,
            meter: sent,
            generation,
            cleanup,
        }
    }

    /// A torrent's file inventory from a v2 provider that advertises
    /// `inspect`, read without adding the torrent to the account (the call
    /// runs read-only under [`INSPECT_ALLOWANCE`] requests).
    pub async fn inspect_debrid(
        &self,
        provider: &str,
        info_hash: &str,
    ) -> (Result<TorrentInventory, DebridFailure>, MeterSnapshot) {
        let Some(hash) = canonical_info_hash(info_hash) else {
            return (
                Err(DebridFailure::Host("invalid info hash".into())),
                MeterSnapshot::default(),
            );
        };
        let routes = self.inner.routes();
        let Some(plugin) = routes
            .debrids
            .iter()
            .find(|p| p.info.id == provider)
            .cloned()
        else {
            return (
                Err(DebridFailure::Host(format!(
                    "no configured debrid plugin '{provider}'"
                ))),
                MeterSnapshot::default(),
            );
        };
        let PluginKind::DebridV2(pre, caps) = &plugin.kind else {
            return (Err(DebridFailure::Unsupported), MeterSnapshot::default());
        };
        if !caps.inspect {
            return (Err(DebridFailure::Unsupported), MeterSnapshot::default());
        }
        let mut store = self.inner.plugin_store_with(
            &plugin,
            routes.health_generation,
            CallMode::ReadOnly,
            Some(INSPECT_ALLOWANCE),
        );
        let meter = store.data().call.meter.clone();
        let needles = store.data().ctx.redactions.clone();
        let res = with_timeout(
            &self.inner,
            provider,
            INSPECT_TIMEOUT,
            meter.clone(),
            async {
                let inst = pre.instantiate_async(&mut store).await?;
                let answer = inst
                    .velvet_provider_debrid_provider()
                    .call_inspect(&mut store, &hash)
                    .await?
                    .map_err(|e| DebridFailure::from_wit(e, &needles, meter.retry_after()));
                if let Err(error) = &answer {
                    meter.guest_failure(error);
                }
                Ok(Ok(answer))
            },
        )
        .await;
        let result = match res {
            Ok(Ok(inv)) => Ok(TorrentInventory::from_wit(inv)),
            Ok(Err(e)) => Err(e),
            Err(host) => Err(DebridFailure::Host(host)),
        };
        (result, meter.snapshot())
    }

    /// One page of the hashes already in the user's cloud on a v2 provider
    /// that advertises `account-hashes` (read-only, one upstream request).
    /// Account refs on the page are kept for the resolve fast path, bound to
    /// the provider generation the page was read under.
    pub async fn debrid_account_hashes(
        &self,
        provider: &str,
        cursor: Option<&str>,
        expected_generation: Option<u64>,
    ) -> AccountHashesOutcome {
        let failed = |failure| AccountHashesOutcome {
            result: Err(failure),
            meter: MeterSnapshot::default(),
            generation: self.provider_generation(),
        };
        if cursor.is_some_and(|c| !v2::printable(c, v2::MAX_GUEST_CURSOR_BYTES)) {
            return failed(DebridFailure::Host("invalid cursor".into()));
        }
        let routes = self.inner.routes();
        let Some(plugin) = routes
            .debrids
            .iter()
            .find(|p| p.info.id == provider)
            .cloned()
        else {
            return failed(DebridFailure::Host(format!(
                "no configured debrid plugin '{provider}'"
            )));
        };
        let PluginKind::DebridV2(pre, caps) = &plugin.kind else {
            return failed(DebridFailure::Unsupported);
        };
        if !caps.account_hashes {
            return failed(DebridFailure::Unsupported);
        }
        let mut store = self.inner.plugin_store_with(
            &plugin,
            routes.health_generation,
            CallMode::ReadOnly,
            Some(ACCOUNT_PAGE_ALLOWANCE),
        );
        let generation = store.data().ctx.generation;
        // A cursor read under other credentials never goes out with these.
        if expected_generation.is_some_and(|expected| expected != generation) {
            return AccountHashesOutcome {
                result: Err(DebridFailure::Host("credentials rotated".into())),
                meter: MeterSnapshot::default(),
                generation,
            };
        }
        let meter = store.data().call.meter.clone();
        let needles = store.data().ctx.redactions.clone();
        let res = with_timeout(
            &self.inner,
            provider,
            INSPECT_TIMEOUT,
            meter.clone(),
            async {
                let inst = pre.instantiate_async(&mut store).await?;
                let answer = inst
                    .velvet_provider_debrid_provider()
                    .call_account_hashes(&mut store, cursor)
                    .await?
                    .map_err(|e| DebridFailure::from_wit(e, &needles, meter.retry_after()));
                if let Err(error) = &answer {
                    meter.guest_failure(error);
                }
                Ok(Ok(answer))
            },
        )
        .await;
        let result = match res {
            Ok(Ok(page)) => Ok(HashPage::from_wit(page)),
            Ok(Err(e)) => Err(e),
            Err(host) => Err(DebridFailure::Host(host)),
        };
        if let Ok(page) = &result {
            // Checked under the refs lock: a rotation either happened before
            // (nothing is published) or retires these refs after.
            let mut refs = self
                .inner
                .account_refs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if self.inner.context().generation == generation {
                for hash in &page.hashes {
                    if let Some(account_ref) = &hash.account_ref {
                        refs.insert(provider, &hash.info_hash, account_ref.clone(), generation);
                    }
                }
            }
        }
        AccountHashesOutcome {
            result,
            meter: meter.snapshot(),
            generation,
        }
    }
}

impl PluginHost {
    /// Loaded `velvet:provider@0.2.0` evidence providers, in load order.
    pub fn evidence_provider_ids(&self) -> Vec<String> {
        self.inner
            .routes()
            .plugins
            .iter()
            .filter(|p| {
                matches!(p.kind, PluginKind::EvidenceV2(..))
                    && self.inner.slot_configured(&p.info.id)
            })
            .map(|p| p.info.id.clone())
            .collect()
    }

    /// One page of typed evidence from `provider`. Cursors and ETags cross
    /// this boundary only as bound host handles (see [`EvidencePageRequest`]);
    /// an op the provider doesn't advertise is refused without a call.
    pub async fn evidence(
        &self,
        provider: &str,
        op: &EvidenceOp,
        page: &EvidencePageRequest,
    ) -> (Result<EvidencePage, EvidenceFailure>, MeterSnapshot) {
        let none = MeterSnapshot::default();
        if let Err(e) = evidence::validate_op(op) {
            return (Err(e), none);
        }
        let routes = self.inner.routes();
        let Some(plugin) = routes
            .plugins
            .iter()
            .find(|p| p.info.id == provider && matches!(p.kind, PluginKind::EvidenceV2(..)))
            .cloned()
        else {
            return (
                Err(EvidenceFailure::Host(format!(
                    "no evidence provider '{provider}'"
                ))),
                none,
            );
        };
        let PluginKind::EvidenceV2(pre, caps) = &plugin.kind else {
            unreachable!()
        };
        if !evidence::has_capability(caps, op) {
            return (Err(EvidenceFailure::Unsupported), none);
        }
        let mut store = self.inner.plugin_store_with(
            &plugin,
            routes.health_generation,
            CallMode::Standard,
            None,
        );
        let generation = store.data().ctx.generation;
        let needles = store.data().ctx.redactions.clone();
        let meter = store.data().call.meter.clone();
        let binding = evidence::binding(Abi::V2, provider, plugin.digest, generation, op);
        let request = {
            let handles = self
                .inner
                .evidence_handles
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match evidence::resolve_page(&handles, &binding, page) {
                Ok(request) => request,
                Err(e) => return (Err(e), none),
            }
        };
        let res = with_timeout(
            &self.inner,
            provider,
            CATALOG_TIMEOUT,
            store.data().call.meter.clone(),
            async {
                let inst = pre.instantiate_async(&mut store).await?;
                let guest = inst.velvet_provider_evidence_provider();
                let answer = match op {
                    EvidenceOp::Lookup { ids, kind } => {
                        guest
                            .call_lookup_work(
                                &mut store,
                                &evidence::ids_to_wit(ids),
                                kind.map(evidence::media_kind_to_wit),
                                &request,
                            )
                            .await?
                    }
                    EvidenceOp::Search { query, kind } => {
                        guest
                            .call_search(
                                &mut store,
                                query,
                                kind.map(evidence::media_kind_to_wit),
                                &request,
                            )
                            .await?
                    }
                    EvidenceOp::ReadLens { lens } => {
                        guest.call_read_lens(&mut store, lens, &request).await?
                    }
                    EvidenceOp::Credits { ids, kind } => {
                        guest
                            .call_credits(
                                &mut store,
                                &evidence::ids_to_wit(ids),
                                kind.map(evidence::media_kind_to_wit),
                                &request,
                            )
                            .await?
                    }
                    EvidenceOp::Relations { ids, kind } => {
                        guest
                            .call_relations(
                                &mut store,
                                &evidence::ids_to_wit(ids),
                                kind.map(evidence::media_kind_to_wit),
                                &request,
                            )
                            .await?
                    }
                    EvidenceOp::Changes { since_epoch } => {
                        guest
                            .call_changes(&mut store, *since_epoch, &request)
                            .await?
                    }
                };
                Ok(Ok(answer))
            },
        )
        .await;
        let result = match res {
            Ok(Ok(page_result)) => {
                let mut handles = self
                    .inner
                    .evidence_handles
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                evidence::accept_page(&mut handles, &binding, op, page, page_result)
            }
            Ok(Err(e)) => Err(EvidenceFailure::from_wit(e, &needles, meter.retry_after())),
            Err(host) => Err(EvidenceFailure::Host(host)),
        };
        (result, meter.snapshot())
    }
}

/// The `Retry-After` a v2 rate-limit failure carries in its legacy text
/// (`… retry after 12 s`), so a string-based caller can honour the delay of
/// the attempt that produced it.
pub fn retry_after_from_message(message: &str) -> Option<Duration> {
    let message = message.to_ascii_lowercase();
    let rest = &message[message.rfind("retry after ")? + "retry after ".len()..];
    let secs: u64 = rest.split(' ').next()?.parse().ok()?;
    Some(Duration::from_secs(secs).clamp(Duration::from_secs(1), Duration::from_secs(600)))
}

/// Upstream requests one cache check of `hashes` hashes may make: one per
/// 40 hashes plus one, at most 10. The brain prepays exactly this.
pub fn check_cache_allowance(hashes: usize) -> u32 {
    (1 + hashes / 40).min(10) as u32
}

/// Holds a newly created TorBox torrent until the caller accepts the resolved
/// URL for delivery. Dropping without [`Self::keep`] deletes the torrent.
#[derive(Clone)]
pub struct CreatedTorrentGuard(Arc<v2::TorBoxCleanup>);

/// Non-owning handle to an in-progress [`CreatedTorrentGuard`]. Upgrading while
/// any caller still holds the guard shares ownership of the torrent; once every
/// holder drops without calling [`CreatedTorrentGuard::keep`], upgrades return
/// `None` and the torrent is deleted.
#[derive(Clone)]
pub struct WeakCreatedTorrentGuard(std::sync::Weak<v2::TorBoxCleanup>);

impl WeakCreatedTorrentGuard {
    pub fn upgrade(&self) -> Option<CreatedTorrentGuard> {
        self.0.upgrade().map(CreatedTorrentGuard)
    }
}

impl CreatedTorrentGuard {
    pub fn keep(self) {
        self.0.keep();
    }

    pub fn downgrade(&self) -> WeakCreatedTorrentGuard {
        WeakCreatedTorrentGuard(Arc::downgrade(&self.0))
    }

    /// Resolves to `true` once the guard is kept or its background delete
    /// attempt has finished.
    pub fn settled_rx(&self) -> tokio::sync::watch::Receiver<bool> {
        self.0.settled_rx()
    }
}

impl std::fmt::Debug for CreatedTorrentGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CreatedTorrentGuard(..)")
    }
}

/// A resolve through one provider: the playback or the typed failure, and
/// what it cost upstream.
#[derive(Debug)]
pub struct DebridResolveOutcome {
    pub result: Result<ResolvedPlayback, DebridFailure>,
    pub meter: MeterSnapshot,
    /// The provider generation the resolve ran under.
    pub generation: u64,
    cleanup: Option<CreatedTorrentGuard>,
}

impl DebridResolveOutcome {
    pub fn take_cleanup(&mut self) -> Option<CreatedTorrentGuard> {
        self.cleanup.take()
    }

    pub fn retain_created(&mut self) {
        if let Some(guard) = self.cleanup.take() {
            guard.keep();
        }
    }
}

/// [`PluginHost::resolve_debrid_metered`]: the outcome, what it cost
/// upstream, and the provider generation it ran under (so its failure
/// only evicts state of that generation).
#[derive(Debug)]
pub struct MeteredResolve {
    pub result: Result<ResolvedPlayback>,
    pub meter: MeterSnapshot,
    pub generation: u64,
}

/// One `account-hashes` page, what it cost, and the provider generation
/// the page was read under: a snapshot built from it is only valid for that
/// generation.
#[derive(Debug)]
pub struct AccountHashesOutcome {
    pub result: Result<HashPage, DebridFailure>,
    pub meter: MeterSnapshot,
    pub generation: u64,
}

fn valid_direct_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && url.len() <= MAX_GUEST_STRING_BYTES
}

fn torbox_placeholder_url(raw: &str) -> bool {
    url::Url::parse(raw).ok().is_some_and(|url| {
        url.path_segments()
            .and_then(|mut segments| segments.next_back())
            .is_some_and(|name| {
                // Only the path basename matters. Query strings can contain the same name harmlessly.
                !name.contains(['&', '='])
                    && url::form_urlencoded::parse(name.as_bytes()).any(|(name, value)| {
                        value.is_empty() && name.eq_ignore_ascii_case("torrent_not_downloaded.mp4")
                    })
            })
    })
}

#[test]
fn torbox_download_url_rejects_placeholder_basenames() {
    assert!(torbox_placeholder_url(
        "https://cdn.example/dir/TORRENT_NOT_DOWNLOADED.MP4?x=1"
    ));
    assert!(torbox_placeholder_url(
        "https://cdn.example/dir/torrent_not_downloaded%2Emp4"
    ));
    assert!(!torbox_placeholder_url(
        "https://cdn.example/film.mkv?name=torrent_not_downloaded.mp4"
    ));
    assert!(!torbox_placeholder_url(
        "https://torrent_not_downloaded.mp4"
    ));
}

fn cap_headers(headers: Vec<(String, String)>) -> Vec<(String, String)> {
    headers
        .into_iter()
        .take(32)
        .map(|(k, v)| (cap_str(k), cap_str(v)))
        .collect()
}

impl Inner {
    async fn instantiate_plugin(
        &self,
        linker: &Linker<PluginState>,
        component: &Component,
        path: &Path,
        sha256: [u8; 32],
    ) -> Result<LoadedPlugin> {
        let ty = component.component_type();
        let exports: Vec<String> = ty
            .exports(&self.engine)
            .map(|(name, _)| name.to_string())
            .collect();
        let imports: Vec<String> = ty
            .imports(&self.engine)
            .map(|(name, _)| name.to_string())
            .collect();
        let (iface, abi) = provider_export(&exports, &imports)?;
        let pre = linker
            .instantiate_pre(component)
            .map_err(|e| anyhow!("link: {e:#}"))?;

        // meta() and capability probes run with an empty allowlist in an
        // `Init` store: they cannot reach the network.
        let init = match abi {
            Abi::V1 => CallContext::v1(),
            Abi::V2 => CallContext::v2(CallMode::Init, None),
        };
        let mut store = self.store(
            "<loading>",
            self.routes().health_generation,
            Arc::new(Vec::new()),
            Arc::new(Vec::new()),
            init,
        );
        let _active = self.ticker.enter();
        let fut = async {
            let loaded: (PluginKind, wit_types::PluginMeta) = match (abi, iface.as_str()) {
                (Abi::V1, "catalog-provider") => {
                    let pre = catalog::CatalogPluginPre::new(pre)
                        .map_err(|e| wasmtime::Error::msg(format!("{e:#}")))?;
                    let inst = pre.instantiate_async(&mut store).await?;
                    let meta = inst
                        .velvet_provider_catalog_provider()
                        .call_meta(&mut store)
                        .await?;
                    (PluginKind::Catalog(pre), meta)
                }
                (Abi::V1, "scraper-provider") => {
                    let pre = scraper::ScraperPluginPre::new(pre)
                        .map_err(|e| wasmtime::Error::msg(format!("{e:#}")))?;
                    let inst = pre.instantiate_async(&mut store).await?;
                    let meta = inst
                        .velvet_provider_scraper_provider()
                        .call_meta(&mut store)
                        .await?;
                    (PluginKind::Scraper(pre), meta)
                }
                (Abi::V1, "debrid-provider") => {
                    let pre = debrid::DebridPluginPre::new(pre)
                        .map_err(|e| wasmtime::Error::msg(format!("{e:#}")))?;
                    let inst = pre.instantiate_async(&mut store).await?;
                    let meta = inst
                        .velvet_provider_debrid_provider()
                        .call_meta(&mut store)
                        .await?;
                    (PluginKind::Debrid(pre), meta)
                }
                (Abi::V2, "evidence-provider") => {
                    let pre = b2::evidence::EvidencePluginPre::new(pre)
                        .map_err(|e| wasmtime::Error::msg(format!("{e:#}")))?;
                    let inst = pre.instantiate_async(&mut store).await?;
                    let guest = inst.velvet_provider_evidence_provider();
                    let meta = guest.call_meta(&mut store).await?;
                    let mut caps = guest.call_capabilities(&mut store).await?;
                    caps.truncate(16);
                    (PluginKind::EvidenceV2(pre, Arc::new(caps)), v1_meta(meta))
                }
                (Abi::V2, "scraper-provider") => {
                    let pre = b2::scraper::ScraperPluginPre::new(pre)
                        .map_err(|e| wasmtime::Error::msg(format!("{e:#}")))?;
                    let inst = pre.instantiate_async(&mut store).await?;
                    let guest = inst.velvet_provider_scraper_provider();
                    let meta = guest.call_meta(&mut store).await?;
                    let mut keys = guest.call_accepted_keys(&mut store).await?;
                    keys.truncate(16);
                    (PluginKind::ScraperV2(pre, Arc::new(keys)), v1_meta(meta))
                }
                (Abi::V2, "debrid-provider") => {
                    let pre = b2::debrid::DebridPluginPre::new(pre)
                        .map_err(|e| wasmtime::Error::msg(format!("{e:#}")))?;
                    let inst = pre.instantiate_async(&mut store).await?;
                    let guest = inst.velvet_provider_debrid_provider();
                    let meta = guest.call_meta(&mut store).await?;
                    let caps = guest.call_capabilities(&mut store).await?;
                    (
                        PluginKind::DebridV2(pre, DebridCaps::from_wit(&caps)),
                        v1_meta(meta),
                    )
                }
                (abi, other) => {
                    return Err(wasmtime::Error::msg(format!(
                        "velvet:provider/{other}@{} is not supported by this host",
                        abi.as_str()
                    )));
                }
            };
            Ok::<_, wasmtime::Error>(loaded)
        };
        let (kind, meta) = tokio::time::timeout(META_TIMEOUT, fut)
            .await
            .map_err(|_| anyhow!("meta() timed out"))?
            .map_err(|e| anyhow!("meta() trapped: {}", self.redact_error(format!("{e:#}"))))?;
        let (id, name, version, roles, allowed_hosts) =
            sanitize_plugin_meta(meta, kind.world_roles(), |s| self.redact_error(s))?;

        let trusted_curation = path.file_name().and_then(|n| n.to_str())
            == Some("seadex.component.wasm")
            && id == "seadex"
            && allowed_hosts.len() == 1
            && allowed_hosts[0] == "seadex.moe";

        Ok(LoadedPlugin {
            info: LoadedPluginInfo {
                id,
                name,
                version,
                roles: roles.clone(),
                path: path.to_path_buf(),
                abi: abi.as_str().to_string(),
                allowed_hosts: allowed_hosts.clone(),
            },
            roles: Arc::new(roles),
            allowed_hosts: Arc::new(allowed_hosts),
            kind,
            digest: sha256[..8].try_into().expect("eight-byte digest prefix"),
            sha256,
            trusted_curation,
        })
    }
}

/// The `velvet:provider/*-provider@<ver>` interface a component exports,
/// and its ABI. A v2 (or mixed) component must export exactly one provider
/// interface; a v1-only component keeps the historical choice among several
/// (catalog, then scraper, then debrid). A component importing
/// `velvet:provider/*` from another version than it exports (e.g. both
/// `http@0.1.0` and `http@0.2.0`) mixes ABIs and is refused.
fn provider_export(exports: &[String], imports: &[String]) -> Result<(String, Abi)> {
    let abi_of = |version: &str| match version.split('.').take(2).collect::<Vec<_>>().as_slice() {
        ["0", "1"] => Some(Abi::V1),
        ["0", "2"] => Some(Abi::V2),
        _ => None,
    };
    let provided: Vec<(&str, &str)> = exports
        .iter()
        .filter_map(|name| name.strip_prefix("velvet:provider/"))
        .filter_map(|rest| rest.split_once('@'))
        .filter(|(iface, _)| iface.ends_with("-provider"))
        .collect();
    let all_v1 = !provided.is_empty() && provided.iter().all(|(_, v)| abi_of(v) == Some(Abi::V1));
    let (iface, version) = match provided.as_slice() {
        [one] => *one,
        [] => bail!("component exports no velvet:provider interface (exports: {exports:?})"),
        // v1-only components keep the historical choice: catalog, then
        // scraper, then debrid.
        many if all_v1 => ["catalog-provider", "scraper-provider", "debrid-provider"]
            .iter()
            .find_map(|want| many.iter().find(|(iface, _)| iface == want).copied())
            .ok_or_else(|| {
                anyhow!("component exports no supported velvet:provider@0.1 interface: {many:?}")
            })?,
        many => bail!("component exports several velvet:provider interfaces: {many:?}"),
    };
    let abi =
        abi_of(version).ok_or_else(|| anyhow!("unsupported velvet:provider version {version}"))?;
    for name in imports {
        if let Some((_, imported)) = name
            .strip_prefix("velvet:provider/")
            .and_then(|rest| rest.split_once('@'))
            && abi_of(imported) != Some(abi)
        {
            bail!("component exports velvet:provider@{version} but imports {name}");
        }
    }
    Ok((iface.to_string(), abi))
}

/// Pick one plugin per id: the highest ABI wins, then the first by path
/// (paths arrive sorted). Losers are logged.
fn select_unique_ids(loaded: Vec<LoadedPlugin>) -> Vec<LoadedPlugin> {
    let mut best: HashMap<String, usize> = HashMap::new();
    for (i, plugin) in loaded.iter().enumerate() {
        match best.get(&plugin.info.id) {
            Some(&j) if loaded[j].kind.abi() >= plugin.kind.abi() => {}
            _ => {
                best.insert(plugin.info.id.clone(), i);
            }
        }
    }
    loaded
        .into_iter()
        .enumerate()
        .filter_map(|(i, plugin)| {
            if best.get(&plugin.info.id) == Some(&i) {
                Some(plugin)
            } else {
                tracing::warn!(id = %plugin.info.id, path = %plugin.info.path.display(), "duplicate plugin id; skipping");
                None
            }
        })
        .collect()
}

/// Validate and cap plugin metadata uniformly across v1 and v2 components.
type SanitizedMeta = (String, String, String, Vec<String>, Vec<String>);

fn sanitize_plugin_meta(
    meta: wit_types::PluginMeta,
    world_roles: &[&str],
    redact: impl FnOnce(String) -> String,
) -> Result<SanitizedMeta> {
    if meta.id.trim().is_empty() || meta.id.contains('/') || meta.id.len() > 64 {
        bail!("invalid plugin id '{}'", redact(meta.id));
    }
    let mut roles: Vec<String> = meta
        .roles
        .into_iter()
        .take(8)
        .filter(|r| world_roles.contains(&r.as_str()))
        .collect();
    roles.dedup();
    if roles.is_empty() {
        roles.push(world_roles[0].to_string());
    }
    let allowed_hosts: Vec<String> = meta
        .allowed_hosts
        .into_iter()
        .take(64)
        .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|h| policy::valid_allowed_host_pattern(h))
        .collect();
    Ok((
        meta.id,
        cap_str(meta.name),
        cap_str(meta.version),
        roles,
        allowed_hosts,
    ))
}

/// v2 `plugin-meta` in the v1 shape (identical fields).
fn v1_meta(meta: b2::wit_types::PluginMeta) -> wit_types::PluginMeta {
    wit_types::PluginMeta {
        id: meta.id,
        name: meta.name,
        version: meta.version,
        roles: meta.roles,
        allowed_hosts: meta.allowed_hosts,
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
fn media_item_from_wit(item: wit_types::CatalogItem, provider: &str) -> MediaItem {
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
        rating_source: (provider == "tmdb").then_some(velvet_proto::RatingSource::Tmdb),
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
        work_id: None,
        airing: None,
        poster_has_title: true,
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

fn normalize_original_language(raw: Option<String>) -> Option<String> {
    let cleaned = raw?.trim().to_ascii_lowercase().replace('_', "-");
    if cleaned.is_empty()
        || cleaned.len() > 16
        || matches!(
            cleaned.as_str(),
            "und" | "xx" | "zxx" | "mis" | "mul" | "unknown" | "none"
        )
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
    let family = if item.kind == MediaKind::Movie {
        "m"
    } else {
        "s"
    };
    if let Some(t) = item.ids.tmdb {
        format!("{family}:tmdb:{t}")
    } else if let Some(i) = &item.ids.imdb {
        format!("imdb:{i}")
    } else {
        format!("{family}:{}:{:?}", item.title.to_lowercase(), item.year)
    }
}

/// Scrub a stream's client-visible text (title, filename). A field larger
/// than the candidate cap is dropped whole first: scrubbing stays bounded,
/// and no truncation can leave part of a credential behind.
fn scrub_raw(raw: &mut wit_types::RawStream, secrets: &[&Arc<HostContext>]) {
    if raw.title.len() > MAX_GUEST_STRING_BYTES {
        raw.title = String::new();
    }
    if raw
        .filename
        .as_ref()
        .is_some_and(|f| f.len() > MAX_GUEST_STRING_BYTES)
    {
        raw.filename = None;
    }
    raw.title = scrub_visible(std::mem::take(&mut raw.title), secrets);
    raw.filename = raw.filename.take().map(|f| scrub_visible(f, secrets));
}

/// Stream text a client sees (title, filename) without any spelling of a
/// secret configured in `secrets` (literal, form-encoded, escaped).
///
/// One pass over all of them: while a credential rotates, the old and the new
/// one can overlap in the text, and scrubbing the first would cut the second
/// short and leave the rest of it behind.
fn scrub_visible(text: String, secrets: &[&Arc<HostContext>]) -> String {
    let mut seen: Vec<&Arc<HostContext>> = Vec::new();
    for ctx in secrets {
        if !seen.iter().any(|s| Arc::ptr_eq(s, ctx)) {
            seen.push(ctx);
        }
    }
    let sets: Vec<policy::SecretSpellings> = seen
        .iter()
        .map(|ctx| (&ctx.redactions[..], &ctx.secret_values[..]))
        .collect();
    policy::redact_string_sets(text, &sets)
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
        veto_line: None,
        release_group: None,
        print: None,
    }
}

fn stream_candidate_from_wit(
    plugin_id: &str,
    raw: wit_types::RawStream,
) -> Option<StreamCandidate> {
    let info_hash = raw
        .info_hash
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| is_valid_info_hash(h));
    let direct_url = raw
        .direct_url
        .filter(|u| u.starts_with("https://") && u.len() <= MAX_GUEST_STRING_BYTES);
    if info_hash.is_none() && direct_url.is_none() {
        return None;
    }
    let id = match (&info_hash, raw.file_idx) {
        (Some(h), Some(idx)) => format!("{plugin_id}:{h}:{idx}"),
        (Some(h), None) => format!("{plugin_id}:{h}"),
        (None, _) => format!(
            "{plugin_id}:url:{:016x}",
            fnv1a(direct_url.as_deref().unwrap_or_default())
        ),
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
        veto_line: None,
        release_group: None,
        print: None,
    })
}

// ---------------------------------------------------------------------------
// Engine + precompiled artifact cache
// ---------------------------------------------------------------------------

fn base_config() -> Config {
    let mut config = Config::new();
    config.wasm_component_model(true);
    config.epoch_interruption(true);
    // No native-to-wasm address map: nothing in the host reads wasm program
    // counters (there is no addr2line/coredump support compiled in), and the
    // table is about a tenth of every artifact, which the host holds in
    // memory. A guest trap still reports its trap code and function.
    config.generate_address_map(false);
    config
}

/// Engine with a pooling instance allocator (instantiation reuses pre-mapped
/// memory/table/stack slots instead of mmap/munmap per call). Falls back to
/// on-demand allocation if the pool's virtual reservation is refused (e.g. a
/// strict `ulimit -v` or `vm.overcommit_memory=2`).
fn build_engine() -> Result<(Engine, String)> {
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
    load_stats::note_engine_built();
    let (engine, allocator) = match Engine::new(&config) {
        Ok(engine) => (engine, "pooling"),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "wasmtime pooling allocator unavailable; using on-demand allocation");
            let engine =
                Engine::new(&base_config()).map_err(|e| anyhow!("wasmtime engine: {e:#}"))?;
            (engine, "on-demand")
        }
    };
    Ok((engine, engine_flags(allocator)))
}

/// The host's engine configuration, spelled out for the artifact-cache key
/// (see [`artifact_cache::EngineIdentity`]). Every setting [`base_config`]
/// and [`build_engine`] make belongs here.
fn engine_flags(allocator: &str) -> String {
    format!(
        "component-model=1;epoch-interruption=1;address-map=0;allocator={allocator};\
         pool-slots={POOL_SLOTS};max-memory={MAX_PLUGIN_MEMORY};max-memories-comp=2;\
         max-memories-mod=1;table-elements={MAX_TABLE_ELEMENTS};\
         core-instances={POOL_CORE_INSTANCES_PER_COMPONENT};tables={POOL_TABLES_PER_COMPONENT}"
    )
}

/// Where a load got a compiled component from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComponentSource {
    /// Cranelift compiled it during this load.
    Compiled,
    /// A precompiled artifact from the on-disk cache.
    Cache,
    /// Already compiled for this engine in this process.
    Memo,
}

struct CompiledComponent {
    component: Component,
    /// The component's artifact-cache key on this engine.
    key: [u8; 32],
    source: ComponentSource,
    /// SHA-256 of the component bytes that were compiled.
    sha256: [u8; 32],
}

/// The compiled form of the component at `path`: from the engine's memo when
/// these exact bytes were compiled before in this process, else from
/// [`compile_cached`]. The path can be replaced during a reload, so the bytes
/// are read once and everything is keyed by their digest.
fn obtain_component(
    shared: &EngineShared,
    path: &Path,
    cache: Option<&ArtifactCache>,
) -> Result<CompiledComponent> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let sha256: [u8; 32] = sha2::Sha256::digest(&bytes).into();
    let key = shared.identity.artifact_key(&sha256);
    if let Some(component) = shared.remembered(&sha256) {
        // A validation sibling may have compiled this without a cache: the
        // host that owns the cache files the artifact on first use.
        if let Some(cache) = cache.filter(|cache| cache.writable())
            && std::fs::symlink_metadata(cache.path_for(&key)).is_err()
        {
            let stored = component
                .serialize()
                .map_err(|e| anyhow!("{e:#}"))
                .and_then(|serialized| cache.store(&key, &serialized));
            if let Err(e) = stored {
                tracing::warn!(path = %path.display(), error = %format!("{e:#}"), "failed to cache plugin artifact");
            }
        }
        return Ok(CompiledComponent {
            component,
            key,
            source: ComponentSource::Memo,
            sha256,
        });
    }
    compile_cached(&shared.engine, path, &bytes, sha256, key, cache)
}

/// Compile `bytes`, reusing the precompiled artifact filed under `key` in
/// `cache` when it authenticates (see [`artifact_cache`]). On a miss, or
/// when the file there is refused for any reason (altered, another install's
/// key, a symlink, loosened permissions, a different component's artifact,
/// version skew), the component is compiled once with Cranelift and a
/// writable cache gets the artifact filed atomically in its place. A
/// read-only cache is used as found and never written or repaired.
fn compile_cached(
    engine: &Engine,
    path: &Path,
    bytes: &[u8],
    sha256: [u8; 32],
    key: [u8; 32],
    cache: Option<&ArtifactCache>,
) -> Result<CompiledComponent> {
    let compiled = |component, source| CompiledComponent {
        component,
        key,
        source,
        sha256,
    };
    if let Some(cache) = cache {
        match cache.load(&key) {
            Lookup::Hit(envelope) => {
                // SAFETY: the envelope's MAC, keyed by this install's secret,
                // was just verified over these very bytes, and it names
                // `key`: the artifact is what this install's
                // `precompile_component` produced for exactly these component
                // bytes on an engine with this identity. The buffer was read
                // once through a descriptor checked to be an owner-only
                // regular file, and it is that buffer that is deserialized.
                match unsafe { Component::deserialize(engine, artifact_cache::payload(&envelope)) }
                {
                    Ok(component) => {
                        load_stats::note_cwasm_deserialize();
                        tracing::debug!(path = %path.display(), "loaded precompiled plugin");
                        return Ok(compiled(component, ComponentSource::Cache));
                    }
                    Err(e) => {
                        tracing::warn!(path = %path.display(), error = %format!("{e:#}"), "stale plugin artifact; recompiling");
                    }
                }
            }
            Lookup::Miss => {}
            Lookup::Rejected(reason) => {
                tracing::warn!(path = %path.display(), reason = ?reason, "refusing cached plugin artifact; recompiling");
            }
        }
    }
    load_stats::note_cranelift_compile();
    let Some(cache) = cache.filter(|cache| cache.writable()) else {
        let component = Component::new(engine, bytes).map_err(|e| anyhow!("{e:#}"))?;
        return Ok(compiled(component, ComponentSource::Compiled));
    };
    let serialized = engine
        .precompile_component(bytes)
        .map_err(|e| anyhow!("{e:#}"))?;
    // SAFETY: `serialized` came from `precompile_component` on this engine.
    let component =
        unsafe { Component::deserialize(engine, &serialized) }.map_err(|e| anyhow!("{e:#}"))?;
    if let Err(e) = cache.store(&key, &serialized) {
        tracing::warn!(path = %path.display(), error = %format!("{e:#}"), "failed to cache plugin artifact");
    }
    Ok(compiled(component, ComponentSource::Compiled))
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

/// A missing or partially unreadable directory is not a valid empty snapshot.
fn component_paths(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.to_string_lossy().ends_with(".component.wasm") {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// Plugin directory entries above the size cap are skipped and the list is
/// truncated to [`MAX_PLUGINS`].
fn select_plugin_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in paths {
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_PLUGIN_FILE_BYTES => out.push(path),
            Ok(meta) => {
                tracing::warn!(path = %path.display(), bytes = meta.len(), "plugin exceeds size cap or is not a file; skipping")
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "plugin unreadable; skipping")
            }
        }
        if out.len() >= MAX_PLUGINS {
            tracing::warn!(
                max = MAX_PLUGINS,
                "plugin count cap reached; ignoring remaining plugins"
            );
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
    s.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// During a rotation the request, addon and current snapshots each know
    /// one credential. Where two overlap, scrubbing one snapshot at a time
    /// left the tail of the second in the text.
    #[test]
    fn overlapping_secrets_of_different_snapshots_leave_no_fragment() {
        let snapshot = |key: &str| {
            let secrets = SecretConfig {
                realdebrid_api_key: Some(key.into()),
                ..Default::default()
            };
            let redactions = policy::redaction_needles(&secrets);
            let secret_values = policy::secret_values(&secrets);
            Arc::new(HostContext {
                secret_matcher: Arc::new(policy::SecretMatcher::new(&redactions, &secret_values)),
                redactions,
                secret_values,
                secrets,
                transport: Arc::new(ReqwestTransport::new().unwrap()),
                generation: 1,
                account_generation: 1,
            })
        };
        let old = snapshot("OldKey-1234-Shared");
        let addon = snapshot("Shared-Middle-Link");
        let new = snapshot("Link-5678-NewKey");
        for text in [
            "x OldKey-1234-Shared-Middle-Link-5678-NewKey y",
            "x OldKey%2D1234-Shared-Middle-Link-5678%2DNewKey y",
            r"x \u004fldKey-1234-Shared%2dMiddle-Link-5678-NewKe\u0079 y",
        ] {
            for order in [
                [&old, &addon, &new],
                [&old, &new, &addon],
                [&addon, &old, &new],
                [&addon, &new, &old],
                [&new, &old, &addon],
                [&new, &addon, &old],
            ] {
                assert_eq!(
                    scrub_visible(text.into(), &order),
                    "x [redacted] y",
                    "{text}"
                );
            }
        }
        // Repeating a snapshot changes nothing, and neither does clean text.
        let twice = scrub_visible("OldKey-1234-Shared!".into(), &[&old, &old]);
        assert_eq!(twice, "[redacted]!");
        assert_eq!(
            scrub_visible("a 100% clean".into(), &[&old, &new]),
            "a 100% clean"
        );
    }

    /// A resolve's window starts once it holds a call slot: queueing behind
    /// busy guests never eats into the time its cleanup needs, and a slot
    /// that never frees is refused before the future runs (nothing sent).
    #[tokio::test]
    async fn resolve_deadlines_cover_execution_not_queueing() {
        let permits = Arc::new(Semaphore::new(1));
        let held = permits.clone().acquire_owned().await.unwrap();
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            drop(held);
        });
        let started = std::time::Instant::now();
        let work = async {
            tokio::time::sleep(Duration::from_millis(80)).await;
            "done"
        };
        let ran = exec_after_permit(
            &permits,
            Duration::from_secs(5),
            Duration::from_millis(100),
            work,
        )
        .await;
        assert_eq!(
            ran,
            Ok("done"),
            "150 ms queued + 80 ms run fits a 100 ms execution window"
        );
        assert!(started.elapsed() >= Duration::from_millis(150));
        release.await.unwrap();

        let _blocked = permits.clone().acquire_owned().await.unwrap();
        let polled = std::sync::atomic::AtomicBool::new(false);
        let never = async { polled.store(true, std::sync::atomic::Ordering::SeqCst) };
        let refused = exec_after_permit(
            &permits,
            Duration::from_millis(30),
            Duration::from_secs(1),
            never,
        )
        .await;
        assert_eq!(refused, Err(Exec::Busy));
        assert!(
            !polled.load(std::sync::atomic::Ordering::SeqCst),
            "nothing runs without a slot"
        );
        let slow = exec_after_permit(
            &Semaphore::new(1),
            Duration::from_secs(1),
            Duration::from_millis(20),
            async {
                tokio::time::sleep(Duration::from_millis(200)).await;
            },
        )
        .await;
        assert_eq!(slow, Err(Exec::TimedOut));
    }

    #[test]
    fn account_refs_keep_the_newest_generation() {
        let mut refs = AccountRefs::default();
        refs.insert("rd", "h", "B".into(), 2);
        refs.insert("rd", "h", "A".into(), 1);
        assert_eq!(
            refs.get("rd", "h", 2).as_deref(),
            Some("B"),
            "a late page from old credentials loses"
        );
        refs.remove("rd", "h", 1);
        assert_eq!(
            refs.get("rd", "h", 2).as_deref(),
            Some("B"),
            "an old failure evicts nothing newer"
        );
        refs.insert("rd", "old", "X".into(), 1);
        refs.retire_before(2);
        assert_eq!(
            (refs.get("rd", "h", 2).as_deref(), refs.map.len()),
            (Some("B"), 1)
        );
    }

    #[test]
    fn v1_queries_drop_a_tmdb_id_whose_numbering_was_remapped() {
        let ids = ExternalIds {
            tmdb: Some(1429),
            imdb: Some("tt2560140".into()),
            trakt: None,
        };
        let mut target = ScrapeTarget::new(&ids, MediaKind::Anime, "Show", None, Some(2), Some(5));
        assert_eq!(v1_scrape_query(&target).ids.tmdb, Some(1429));
        target.tmdb_episode = Some((1, 30));
        let query = v1_scrape_query(&target);
        assert_eq!(
            (query.ids.tmdb, query.ids.imdb.as_deref()),
            (None, Some("tt2560140"))
        );
        assert_eq!(
            query.episode.map(|e| (e.season, e.episode)),
            Some((2, 5)),
            "the IMDb coordinate stays"
        );
    }

    #[test]
    fn the_v1_wit_is_frozen() {
        // velvet:provider@0.1.0 never changes: every shipped v1 component
        // was built against exactly these bytes.
        let wit = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit/velvet-provider.wit"),
        )
        .unwrap();
        assert_eq!(
            hex(&sha2::Sha256::digest(&wit)),
            "67c18d3fed8117d230dd7cb6c1a1d8046c57ddd6a394643483f5a3d5ee61ea81"
        );
    }

    #[test]
    fn provider_exports_are_selected_by_abi() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let v1 = names(&["velvet:provider/http@0.1.0", "velvet:provider/types@0.1.0"]);
        let v2 = names(&["velvet:provider/http@0.2.0", "velvet:provider/types@0.2.0"]);
        assert_eq!(
            provider_export(&names(&["velvet:provider/debrid-provider@0.2.0"]), &v2).unwrap(),
            ("debrid-provider".to_string(), Abi::V2)
        );
        // A v1-only component exporting several interfaces keeps the
        // historical choice: catalog, then scraper, then debrid.
        assert_eq!(
            provider_export(
                &names(&[
                    "velvet:provider/debrid-provider@0.1.0",
                    "velvet:provider/scraper-provider@0.1.0"
                ]),
                &v1
            )
            .unwrap(),
            ("scraper-provider".to_string(), Abi::V1)
        );
        // v2 (or mixed) components must export exactly one.
        assert!(
            provider_export(
                &names(&[
                    "velvet:provider/debrid-provider@0.2.0",
                    "velvet:provider/scraper-provider@0.2.0"
                ]),
                &v2
            )
            .is_err()
        );
        assert!(
            provider_export(
                &names(&[
                    "velvet:provider/debrid-provider@0.2.0",
                    "velvet:provider/scraper-provider@0.1.0"
                ]),
                &v2
            )
            .is_err()
        );
        // Imports from another ABI than the export are refused.
        let mixed = names(&["velvet:provider/http@0.1.0", "velvet:provider/http@0.2.0"]);
        assert!(
            provider_export(&names(&["velvet:provider/debrid-provider@0.2.0"]), &mixed).is_err()
        );
        assert!(provider_export(&names(&["velvet:provider/debrid-provider@0.3.0"]), &[]).is_err());
        assert!(provider_export(&names(&["wasi:cli/run@0.2.0"]), &[]).is_err());
    }

    #[test]
    fn retry_after_is_read_from_the_attempts_own_text() {
        let text = "debrid resolve failed: realdebrid: rate limited (HTTP 429), retry after 12 s";
        assert_eq!(
            retry_after_from_message(text),
            Some(Duration::from_secs(12))
        );
        assert_eq!(
            retry_after_from_message("realdebrid: rate limited (HTTP 429)"),
            None
        );
        assert_eq!(
            retry_after_from_message("retry after 99999 s"),
            Some(Duration::from_secs(600))
        );
        assert_eq!(
            retry_after_from_message("Rate limited. Retry after 90 s"),
            Some(Duration::from_secs(90)),
            "any case"
        );
        assert_eq!(check_cache_allowance(1), 1);
        assert_eq!(check_cache_allowance(160), 5);
        assert_eq!(check_cache_allowance(10_000), 10);
    }

    #[test]
    fn info_hash_validation() {
        assert!(is_valid_info_hash(
            "61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c9"
        ));
        assert!(!is_valid_info_hash(
            "61065ea115b7cc3e8db9fb5ab1f6f327f08bd1cz"
        ));
        assert!(!is_valid_info_hash("../../etc/passwd"));
    }

    #[test]
    fn media_ids() {
        let ids = ExternalIds {
            tmdb: Some(603),
            imdb: Some("tt0133093".into()),
            trakt: None,
        };
        assert_eq!(media_id(MediaKind::Movie, &ids), "movie:603");
        let ids = ExternalIds {
            tmdb: None,
            imdb: Some("tt0944947".into()),
            trakt: Some(1),
        };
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

    /// Polls: a loaded machine can take far longer than two ticks to schedule the epoch thread.
    fn wait_for_ticks(ticker: &EpochTicker, target: u64, why: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while ticker.ticks() < target {
            assert!(
                std::time::Instant::now() < deadline,
                "{why} (ticks={}, want {target})",
                ticker.ticks()
            );
            std::thread::sleep(EPOCH_TICK);
        }
    }

    #[test]
    fn epoch_ticker_parks_while_no_guest_call_is_active() {
        let (engine, _) = build_engine().unwrap();
        let ticker = EpochTicker::spawn(engine).unwrap();
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(ticker.ticks(), 0, "idle ticker must not wake");
        let guard = ticker.enter();
        let nested = ticker.enter();
        assert_eq!(ticker.active(), 2);
        wait_for_ticks(&ticker, 2, "active call must advance epochs");
        drop(nested);
        drop(guard);
        assert_eq!(ticker.active(), 0);
        // The tick already under way may still land, however late; a parked ticker adds no more.
        let idle_at = ticker.ticks();
        std::thread::sleep(EPOCH_TICK * 8);
        assert!(
            ticker.ticks() <= idle_at + 1,
            "ticker must park again once idle"
        );
        ticker.stop();
    }

    /// A scratch directory removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "velvet-plugins-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The smallest valid component (preamble only) plus a custom section
    /// carrying `tag`: compiles, exports nothing, and has its own SHA-256.
    fn tagged_component(tag: &str) -> Vec<u8> {
        let mut bytes = b"\0asm\x0d\x00\x01\x00".to_vec();
        let name = b"velvet-test";
        bytes.push(0);
        bytes.push((1 + name.len() + tag.len()) as u8);
        bytes.push(name.len() as u8);
        bytes.extend_from_slice(name);
        bytes.extend_from_slice(tag.as_bytes());
        bytes
    }

    fn write_component(dir: &Path, name: &str, tag: &str) -> PathBuf {
        let path = dir.join(format!("{name}.component.wasm"));
        std::fs::write(&path, tagged_component(tag)).unwrap();
        path
    }

    fn rw_cache(dir: &Path) -> ArtifactCache {
        ArtifactCache::open(dir, artifact_cache::Access::ReadWrite).unwrap()
    }

    /// Where a fresh engine (a restarted brain) gets the component from.
    fn source_after_restart(path: &Path, cache: &ArtifactCache) -> ComponentSource {
        obtain_component(&EngineShared::new().unwrap(), path, Some(cache))
            .unwrap()
            .source
    }

    #[test]
    fn a_component_is_compiled_once_then_served_from_the_memo_and_the_cache() {
        let scratch = Scratch::new("compile-once");
        let path = write_component(&scratch.0, "one", "v1");
        let cache = rw_cache(&scratch.0.join("cache"));
        let shared = EngineShared::new().unwrap();

        let first = obtain_component(&shared, &path, Some(&cache)).unwrap();
        assert_eq!(first.source, ComponentSource::Compiled);
        // An uncommitted compile (e.g. a cancelled worker) must not leak into
        // the live engine memo until publication commits it.
        assert_eq!(shared.remembered_count(), 0);
        shared.commit_live(HashMap::from([(first.sha256, first.component.clone())]));
        // Same process, same engine: no compile and no artifact read.
        assert_eq!(
            obtain_component(&shared, &path, Some(&cache))
                .unwrap()
                .source,
            ComponentSource::Memo
        );
        // A restart: the authenticated artifact, no compile.
        assert_eq!(source_after_restart(&path, &cache), ComponentSource::Cache);

        // Different bytes at the same path are a different component.
        std::fs::write(&path, tagged_component("v2")).unwrap();
        let upgraded = obtain_component(&shared, &path, Some(&cache)).unwrap();
        assert_eq!(upgraded.source, ComponentSource::Compiled);
        assert_ne!(upgraded.key, first.key);
        assert_ne!(upgraded.sha256, first.sha256);
    }

    #[test]
    fn a_tampered_artifact_is_refused_recompiled_and_repaired() {
        use std::io::{Read, Seek, SeekFrom, Write};
        let scratch = Scratch::new("tamper");
        let path = write_component(&scratch.0, "one", "v1");
        let cache = rw_cache(&scratch.0.join("cache"));
        let key = obtain_component(&EngineShared::new().unwrap(), &path, Some(&cache))
            .unwrap()
            .key;
        let artifact = cache.path_for(&key);
        let len = std::fs::metadata(&artifact).unwrap().len();

        // One flipped bit anywhere: header, native code, or MAC.
        for offset in [0, len / 3, len / 2, len - 40, len - 1] {
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&artifact)
                .unwrap();
            let mut byte = [0u8];
            file.seek(SeekFrom::Start(offset)).unwrap();
            file.read_exact(&mut byte).unwrap();
            file.seek(SeekFrom::Start(offset)).unwrap();
            file.write_all(&[byte[0] ^ 0x01]).unwrap();
            drop(file);
            assert_eq!(
                source_after_restart(&path, &cache),
                ComponentSource::Compiled,
                "flip at byte {offset}"
            );
            assert_eq!(
                source_after_restart(&path, &cache),
                ComponentSource::Cache,
                "artifact repaired after {offset}"
            );
        }

        // Not an artifact at all.
        std::fs::write(&artifact, b"definitely not a cwasm").unwrap();
        assert_eq!(
            source_after_restart(&path, &cache),
            ComponentSource::Compiled
        );
        assert_eq!(source_after_restart(&path, &cache), ComponentSource::Cache);
    }

    #[test]
    fn an_artifact_built_for_another_engine_configuration_is_a_miss() {
        let scratch = Scratch::new("drift");
        let path = write_component(&scratch.0, "one", "v1");
        let cache = rw_cache(&scratch.0.join("cache"));
        let shared = EngineShared::new().unwrap();
        let compiled = obtain_component(&shared, &path, Some(&cache)).unwrap();

        let identity = &shared.identity;
        assert_eq!(compiled.key, identity.artifact_key(&compiled.sha256));
        for drifted in [
            EngineIdentity {
                flags: engine_flags("on-demand"),
                ..identity.clone()
            },
            EngineIdentity {
                flags: identity.flags.replace("address-map=0", "address-map=1"),
                ..identity.clone()
            },
            EngineIdentity {
                wasmtime_version: "0.0.0".into(),
                ..identity.clone()
            },
            EngineIdentity {
                target: "riscv64gc-unknown-linux-gnu".into(),
                ..identity.clone()
            },
            EngineIdentity {
                compat: [0; 32],
                ..identity.clone()
            },
        ] {
            let key = drifted.artifact_key(&compiled.sha256);
            assert_ne!(key, compiled.key);
            assert!(
                matches!(cache.load(&key), Lookup::Miss),
                "{drifted:?} must not find the artifact"
            );
        }
        assert_eq!(identity.wasmtime_version, env!("VELVET_WASMTIME_VERSION"));
        assert!(
            identity.wasmtime_version.split('.').count() >= 3,
            "a real version: {}",
            identity.wasmtime_version
        );
        assert_eq!(identity.target, env!("VELVET_TARGET_TRIPLE"));
        assert!(identity.flags.contains("allocator="));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_or_world_readable_artifact_is_recompiled_not_loaded() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("perms");
        let path = write_component(&scratch.0, "one", "v1");
        let cache = rw_cache(&scratch.0.join("cache"));
        let key = obtain_component(&EngineShared::new().unwrap(), &path, Some(&cache))
            .unwrap()
            .key;
        let artifact = cache.path_for(&key);
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&artifact), 0o600);

        std::fs::set_permissions(&artifact, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            source_after_restart(&path, &cache),
            ComponentSource::Compiled
        );
        assert_eq!(
            mode(&artifact),
            0o600,
            "the rebuilt artifact is owner-only again"
        );

        // The genuine artifact, reached through a symlink: still not loaded.
        let moved = scratch.0.join("moved.cwasm");
        std::fs::rename(&artifact, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &artifact).unwrap();
        assert_eq!(
            source_after_restart(&path, &cache),
            ComponentSource::Compiled
        );
        assert!(
            std::fs::symlink_metadata(&artifact).unwrap().is_file(),
            "the link is replaced by a real file"
        );
        assert_eq!(source_after_restart(&path, &cache), ComponentSource::Cache);
    }

    #[test]
    fn a_read_only_cache_is_used_but_never_written_or_repaired() {
        let scratch = Scratch::new("readonly");
        let one = write_component(&scratch.0, "one", "v1");
        let two = write_component(&scratch.0, "two", "v2");
        let dir = scratch.0.join("cache");
        let key = obtain_component(&EngineShared::new().unwrap(), &one, Some(&rw_cache(&dir)))
            .unwrap()
            .key;

        let reader = ArtifactCache::open(&dir, artifact_cache::Access::ReadOnly).unwrap();
        assert_eq!(source_after_restart(&one, &reader), ComponentSource::Cache);
        let listing = || {
            let mut names: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            names.sort();
            names
        };
        let before = listing();
        assert_eq!(
            source_after_restart(&two, &reader),
            ComponentSource::Compiled
        );
        std::fs::write(reader.path_for(&key), b"corrupt").unwrap();
        assert_eq!(
            source_after_restart(&one, &reader),
            ComponentSource::Compiled
        );
        assert_eq!(listing(), before, "a reader adds and removes nothing");
        assert_eq!(std::fs::read(reader.path_for(&key)).unwrap(), b"corrupt");
    }

    struct CountingTransport(std::sync::atomic::AtomicU64);

    impl HttpTransport for CountingTransport {
        fn send(
            &self,
            _req: OutboundRequest,
        ) -> futures::future::BoxFuture<'static, Result<OutboundResponse, String>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(async { Err("no network in this test".to_string()) })
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_validation_sibling_shares_the_engine_and_nothing_else() {
        let scratch = Scratch::new("sibling");
        let secrets = SecretConfig {
            tmdb_api_key: Some("live-secret".into()),
            ..Default::default()
        };
        let live_transport = Arc::new(CountingTransport(Default::default()));
        let live = PluginHost::load_with_options(&scratch.0, secrets, live_transport.clone(), None)
            .await
            .unwrap();
        let denied = Arc::new(CountingTransport(Default::default()));
        let sibling = live
            .validation_sibling(SecretConfig::default(), denied.clone())
            .unwrap();

        // One engine and one epoch thread.
        assert!(Arc::ptr_eq(&live.inner.shared, &sibling.inner.shared));
        assert!(Arc::ptr_eq(&live.inner.ticker, &sibling.inner.ticker));
        // Everything a guest call can reach is the sibling's own.
        assert!(!Arc::ptr_eq(&live.inner.ctx, &sibling.inner.ctx));
        assert!(!Arc::ptr_eq(
            &live.inner.call_permits,
            &sibling.inner.call_permits
        ));
        assert!(!Arc::ptr_eq(&live.inner.tickets, &sibling.inner.tickets));
        assert!(!Arc::ptr_eq(&live.inner.caps, &sibling.inner.caps));
        assert!(sibling.secrets_snapshot().tmdb_api_key.is_none());
        assert_eq!(
            live.secrets_snapshot().tmdb_api_key.as_deref(),
            Some("live-secret")
        );
        assert!(matches!(sibling.inner.cache, CompileCache::None));
        assert!(sibling.inner.sibling && !live.inner.sibling);

        // Candidates load into the sibling's routes only, and make no request.
        write_component(&scratch.0, "candidate", "v1");
        sibling.reload_components(&scratch.0).await.unwrap();
        assert!(live.loaded_plugins().is_empty());
        assert_eq!(denied.0.load(Ordering::Relaxed), 0);
        assert_eq!(live_transport.0.load(Ordering::Relaxed), 0);

        // Dropping the sibling leaves the live host's epoch thread running...
        drop(sibling);
        let ticker = live.inner.ticker.clone();
        let before = ticker.ticks();
        let active = ticker.enter();
        wait_for_ticks(
            &ticker,
            before + 2,
            "the live epoch thread must keep ticking",
        );
        drop(active);
        assert!(!ticker.state.lock().unwrap().stopped);
        // ...which stops with the last host on the engine.
        drop(live);
        assert!(ticker.state.lock().unwrap().stopped);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_memo_holds_validated_components_only_until_the_sibling_is_gone() {
        let scratch = Scratch::new("memo");
        let live_dir = scratch.0.join("live");
        let candidates = scratch.0.join("candidates");
        std::fs::create_dir_all(&live_dir).unwrap();
        std::fs::create_dir_all(&candidates).unwrap();
        let transport = Arc::new(CountingTransport(Default::default()));
        let live = PluginHost::load_with_options(
            &live_dir,
            SecretConfig::default(),
            transport.clone(),
            None,
        )
        .await
        .unwrap();
        let shared = live.inner.shared.clone();
        assert_eq!(shared.remembered_count(), 0);

        // A component the sibling compiled stays compiled while the sibling
        // lives, so activation can adopt it without compiling again.
        let path = write_component(&candidates, "candidate", "v1");
        let sibling = live
            .validation_sibling(SecretConfig::default(), transport.clone())
            .unwrap();
        sibling.reload_components(&candidates).await.unwrap();
        assert_eq!(shared.remembered_count(), 1);
        assert_eq!(
            obtain_component(&shared, &path, None).unwrap().source,
            ComponentSource::Memo
        );

        // The live host never routed to it: it goes with the sibling.
        drop(sibling);
        assert_eq!(shared.remembered_count(), 0);

        // Whatever the live host itself does not publish is not kept either
        // (this component compiles but is not a provider plugin).
        std::fs::copy(&path, live_dir.join("candidate.component.wasm")).unwrap();
        live.reload_components(&live_dir).await.unwrap();
        assert!(live.loaded_plugins().is_empty());
        assert_eq!(shared.remembered_count(), 0);
    }

    // Pre-encoded minimal WebAssembly binary modules so unit tests do not pull in
    // wasmtime's `wat` feature (which previously forced a second full wasmtime build).
    const WASM_OK_MEM1_TAB10: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x04, 0x04, 0x01, 0x70, 0x00, 0x0a, 0x05,
        0x03, 0x01, 0x00, 0x01,
    ]; // (module (memory 1) (table 10 funcref))
    const WASM_BIG_MEM_2064: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x05, 0x04, 0x01, 0x00, 0x90, 0x10,
    ]; // (module (memory 2064))
    const WASM_TWO_MEMS: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x05, 0x05, 0x02, 0x00, 0x01, 0x00, 0x01,
    ]; // (module (memory 1) (memory 1))
    const WASM_HUGE_TABLE_20000: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x04, 0x06, 0x01, 0x70, 0x00, 0xa0, 0x9c,
        0x01,
    ]; // (module (table 20000 funcref))

    #[test]
    fn pooling_engine_builds_and_instantiates() {
        let (engine, _) = build_engine().unwrap();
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
        let refused = wasmtime::Module::new(&engine, WASM_BIG_MEM_2064).map_or(true, |m| {
            wasmtime::Instance::new(&mut store, &m, &[]).is_err()
        });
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

    #[tokio::test]
    async fn v1_credentialed_fetch_uses_no_redirect_while_unauth_uses_send() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct SpyTransport {
            send_calls: Arc<AtomicUsize>,
            no_redirect_calls: Arc<AtomicUsize>,
        }
        impl HttpTransport for SpyTransport {
            fn send(
                &self,
                _req: OutboundRequest,
            ) -> futures::future::BoxFuture<'static, Result<OutboundResponse, String>> {
                self.send_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {
                    Ok(OutboundResponse {
                        status: 200,
                        headers: vec![],
                        body: b"{}".to_vec(),
                    })
                })
            }
            fn send_no_redirect(
                &self,
                _req: OutboundRequest,
            ) -> futures::future::BoxFuture<'static, Result<OutboundResponse, String>> {
                self.no_redirect_calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {
                    Ok(OutboundResponse {
                        status: 302,
                        headers: vec![(
                            "location".into(),
                            "https://api.real-debrid.com/rest/1.0/settings".into(),
                        )],
                        body: Vec::new(),
                    })
                })
            }
        }
        let send_calls = Arc::new(AtomicUsize::new(0));
        let no_redirect_calls = Arc::new(AtomicUsize::new(0));
        let transport: Arc<dyn HttpTransport> = Arc::new(SpyTransport {
            send_calls: send_calls.clone(),
            no_redirect_calls: no_redirect_calls.clone(),
        });
        let secrets = SecretConfig {
            realdebrid_api_key: Some("rd-secret-token-123456".into()),
            ..Default::default()
        };
        let mut state = PluginState {
            plugin_id: "realdebrid".into(),
            roles: Arc::new(vec!["debrid".into()]),
            allowed_hosts: Arc::new(vec!["api.real-debrid.com".into()]),
            ctx: Arc::new(HostContext {
                redactions: policy::redaction_needles(&secrets),
                secret_values: policy::secret_values(&secrets),
                secret_matcher: Arc::new(policy::SecretMatcher::new(
                    &policy::redaction_needles(&secrets),
                    &policy::secret_values(&secrets),
                )),
                secrets,
                transport,
                generation: 1,
                account_generation: 1,
            }),
            limits: plugin_store_limits(),
            fetches: 0,
            radar: None,
            call: CallContext::v1(),
        };
        // Credentialed v1 request must dispatch via send_no_redirect so a 302 to
        // a disallowed route (/rest/1.0/settings) is returned unfollowed.
        let resp = wit_http::Host::fetch(
            &mut state,
            wit_http::Request {
                method: "GET".into(),
                url: "https://api.real-debrid.com/rest/1.0/user".into(),
                headers: vec![],
                body: None,
                timeout_ms: 1000,
                auth_slot: Some("realdebrid".into()),
            },
        )
        .await
        .unwrap();
        assert_eq!(resp.status, 302);
        assert_eq!(no_redirect_calls.load(Ordering::SeqCst), 1);
        assert_eq!(send_calls.load(Ordering::SeqCst), 0);

        // Unauthenticated v1 request still dispatches via send.
        let resp2 = wit_http::Host::fetch(
            &mut state,
            wit_http::Request {
                method: "GET".into(),
                url: "https://api.real-debrid.com/rest/1.0/time".into(),
                headers: vec![],
                body: None,
                timeout_ms: 1000,
                auth_slot: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(resp2.status, 200);
        assert_eq!(send_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn v1_meta_caps_hostcall_fuel_and_error_redaction_match_v2() {
        // sanitize_plugin_meta rejects >64-byte ids (with redaction), deduplicates
        // roles, caps name/version/allowed_hosts, and strips single-label TLD wildcards.
        let bad_meta = wit_types::PluginMeta {
            id: format!("bad-secret-token-{}", "x".repeat(60)),
            name: "n".into(),
            version: "1".into(),
            roles: vec![],
            allowed_hosts: vec![],
        };
        let err = sanitize_plugin_meta(bad_meta, policy::DEBRID_ROLES, |s| {
            s.replace("secret-token", "[redacted]")
        })
        .unwrap_err()
        .to_string();
        assert!(!err.contains("secret-token"), "{err}");

        let mut hosts: Vec<String> = (0..80).map(|i| format!("h{i}.example.com")).collect();
        hosts.insert(0, "*.com".into());
        hosts.insert(1, "*.org".into());
        let ok_meta = wit_types::PluginMeta {
            id: "demo".into(),
            name: "A".repeat(MAX_GUEST_STRING_BYTES + 100),
            version: "V".repeat(MAX_GUEST_STRING_BYTES + 100),
            roles: vec!["catalog".into(), "catalog".into(), "debrid".into()],
            allowed_hosts: hosts,
        };
        let (id, name, version, roles, allowed_hosts) =
            sanitize_plugin_meta(ok_meta, policy::CATALOG_ROLES, |s| s).unwrap();
        assert_eq!(id, "demo");
        assert_eq!(name.len(), MAX_GUEST_STRING_BYTES);
        assert_eq!(version.len(), MAX_GUEST_STRING_BYTES);
        assert_eq!(roles, vec!["catalog"]);
        assert!(allowed_hosts.len() <= 64);
        assert!(!allowed_hosts.iter().any(|h| h == "*.com" || h == "*.org"));

        // v1 stores instantiate cleanly with hostcall fuel enabled, and
        // Inner::redact_error scrubs literal + percent-encoded secrets.
        let dir = std::env::temp_dir().join(format!(
            "velvet-plugins-v1-parity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let secrets = SecretConfig {
            tmdb_api_key: Some("tmdb-super-secret-9999".into()),
            ..Default::default()
        };
        let host = PluginHost::load_from_dir(&dir, secrets).await.unwrap();
        let _store = host.inner.store(
            "v1-test",
            host.inner.routes().health_generation,
            Arc::new(vec![]),
            Arc::new(vec![]),
            CallContext::v1(),
        );
        let scrubbed = host.inner.redact_error(
            "guest failed with tmdb-super-secret-9999 and tmdb%2Dsuper%2Dsecret%2D9999".into(),
        );
        assert!(!scrubbed.contains("tmdb-super-secret-9999"), "{scrubbed}");
        assert!(!scrubbed.contains("tmdb%2Dsuper"), "{scrubbed}");
        assert!(scrubbed.contains("[redacted]"), "{scrubbed}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_hash_spellings_by_file_and_preserve_file_scoped_sizes() {
        let make = |hash: String, file_idx, seeders| {
            Scraped::torrent(wit_types::RawStream {
                provider: "fixture".into(),
                title: "Show.S01E01.1080p".into(),
                info_hash: Some(hash),
                file_idx: Some(file_idx),
                seeders: Some(seeders),
                filename: None,
                size_bytes: Some(1500),
                direct_url: None,
                cached_hint: None,
                sources: vec![],
            })
        };
        let hex = "0".repeat(40);
        let base32 = "a".repeat(32);
        assert_eq!(canonical_info_hash(&base32), Some(hex.clone()));
        let mut file = make(base32, 0, 9);
        file.raw.size_bytes = Some(100);
        file.hints = Some(ScrapeHints {
            size_is_file: true,
            ..Default::default()
        });
        let result = merge_scrape_outcomes(
            vec![
                (
                    "first".into(),
                    0,
                    Ok(vec![make(hex.clone(), 0, 1), make(hex.clone(), 1, 3)]),
                ),
                ("second".into(), 0, Ok(vec![file])),
            ],
            &[],
        );
        let rows: Vec<_> = result
            .candidates
            .iter()
            .map(|c| (c.provider.as_str(), c.file_idx, c.seeders, c.size_bytes))
            .collect();
        assert_eq!(
            rows,
            [("first", Some(0), 9, 100), ("first", Some(1), 3, 1500)]
        );
        assert_eq!(result.hints[&hex].size_is_file_indices, vec![Some(0)]);
    }

    #[tokio::test]
    async fn missing_reload_directory_preserves_snapshot_until_an_explicit_empty_reload() {
        let scratch = Scratch::new("missing-reload");
        let transport = Arc::new(CountingTransport(Default::default()));
        let live = PluginHost::load_with_options(
            &scratch.0,
            SecretConfig::default(),
            transport.clone(),
            None,
        )
        .await
        .unwrap();
        let sibling = live
            .validation_sibling(SecretConfig::default(), transport)
            .unwrap();
        let candidates = scratch.0.join("candidates");
        std::fs::create_dir(&candidates).unwrap();
        write_component(&candidates, "candidate", "v1");
        sibling.reload_components(&candidates).await.unwrap();
        assert_eq!(live.inner.shared.remembered_count(), 1);
        std::fs::rename(&candidates, scratch.0.join("old")).unwrap();
        assert!(sibling.reload_components(&candidates).await.is_err());
        assert_eq!(live.inner.shared.remembered_count(), 1);
        assert!(
            sibling
                .reload_components_checked(&candidates, &Default::default())
                .await
                .is_err()
        );
        assert_eq!(live.inner.shared.remembered_count(), 1);
        std::fs::create_dir(&candidates).unwrap();
        sibling.reload_components(&candidates).await.unwrap();
        assert_eq!(live.inner.shared.remembered_count(), 0);
    }

    #[derive(Debug, Default)]
    struct HealthSamples(Mutex<Vec<u64>>);
    impl HealthObserver for HealthSamples {
        fn revision(&self, _: &str) -> u64 {
            0
        }
        fn public_response(&self) {}
        fn completed(
            &self,
            _: &str,
            generation: u64,
            _: u64,
            _: MeterSnapshot,
            _: Duration,
            _: bool,
        ) {
            self.0.lock().unwrap().push(generation);
        }
    }

    fn health_fixture(kind: PluginKind, tag: u8) -> Arc<LoadedPlugin> {
        Arc::new(LoadedPlugin {
            info: LoadedPluginInfo {
                id: "fixture".into(),
                name: String::new(),
                version: String::new(),
                roles: vec![],
                path: "fixture.component.wasm".into(),
                abi: "0.1".into(),
                allowed_hosts: vec![],
            },
            roles: Arc::default(),
            allowed_hosts: Arc::default(),
            kind,
            digest: [tag; 8],
            sha256: [tag; 32],
            trusted_curation: false,
        })
    }

    #[tokio::test]
    async fn catalog_reload_fences_health_without_invalidating_playback() {
        let scratch = Scratch::new("catalog-health-reload");
        let host = PluginHost::load_from_dir(&scratch.0, SecretConfig::default())
            .await
            .unwrap();
        let samples = Arc::new(HealthSamples::default());
        host.observe_health(samples.clone());
        let publish_catalog = |tag| {
            let catalog = health_fixture(PluginKind::TestCatalog, tag);
            let ctx = host.inner.ctx.write().unwrap();
            host.inner.publish_routes(
                PluginRoutes {
                    plugins: vec![catalog.clone()].into(),
                    catalogs: vec![catalog].into(),
                    ..Default::default()
                },
                &ctx,
            );
        };
        publish_catalog(1);
        let selected = host.inner.routes();
        let playback = host.provider_generation();
        publish_catalog(1);
        assert!(
            host.guard_health_generation(selected.health_generation)
                .is_some()
        );
        publish_catalog(2);
        let current = host.inner.routes();
        assert_eq!(host.provider_generation(), playback);
        assert_eq!(current.health_generation, selected.health_generation + 1);

        // Both stores start after replacement, but only the second selection is live.
        for routes in [&selected, &current] {
            let store = host
                .inner
                .plugin_store(&routes.catalogs[0], routes.health_generation);
            let meter = &store.data().call.meter;
            meter.dispatched_untagged();
            meter.finish("fixture", true);
        }
        let seen = samples.0.lock().unwrap().clone();
        assert_eq!(
            seen,
            [selected.health_generation, current.health_generation]
        );
        assert!(host.guard_health_generation(seen[0]).is_none());
        assert!(host.guard_health_generation(seen[1]).is_some());

        // Remove the catalog through the full directory reload path as well.
        host.reload_components(&scratch.0).await.unwrap();
        assert_eq!(host.provider_generation(), playback);
        assert!(host.guard_health_generation(seen[1]).is_none());
    }

    #[tokio::test]
    async fn reload_between_selection_and_store_cannot_relabel_health_samples() {
        let scratch = Scratch::new("health-reload");
        let host = PluginHost::load_with_options(
            &scratch.0,
            SecretConfig::default(),
            Arc::new(CountingTransport(Default::default())),
            None,
        )
        .await
        .unwrap();
        let samples = Arc::new(HealthSamples::default());
        host.observe_health(samples.clone());
        // Select a synthetic scraper, then remove it via a real empty reload
        // before the fan-out task has a chance to create its store.
        let scraper = health_fixture(PluginKind::TestScraper, 0);
        host.update_secrets(SecretConfig::default());
        {
            let ctx = host.inner.ctx.write().unwrap();
            host.inner.publish_routes(
                PluginRoutes {
                    plugins: vec![scraper.clone()].into(),
                    scrapers: vec![scraper].into(),
                    ..Default::default()
                },
                &ctx,
            );
        }
        let selected = host.inner.routes();
        let generation = host.provider_generation();
        host.reload_components(&scratch.0).await.unwrap();
        assert_eq!(host.provider_generation(), generation + 1);
        host.fan_out(
            &selected.scrapers,
            selected.health_generation,
            SCRAPE_TIMEOUT,
            (CallMode::Standard, None),
            |_, store| async move {
                store.data().call.meter.dispatched_untagged();
                Ok(Ok(()))
            },
        )
        .await;
        let seen = samples.0.lock().unwrap();
        assert_eq!(*seen, [selected.health_generation]);
        assert!(host.guard_health_generation(seen[0]).is_none());
    }

    #[tokio::test]
    async fn health_publication_excludes_route_generation_writes() {
        let scratch = Scratch::new("health-generation");
        let host = PluginHost::load_with_options(
            &scratch.0,
            SecretConfig::default(),
            Arc::new(CountingTransport(Default::default())),
            None,
        )
        .await
        .unwrap();
        let generation = host.inner.routes().health_generation;
        let guard = host.guard_health_generation(generation).unwrap();
        assert!(matches!(
            host.inner.ctx.try_write(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        drop(guard);
        host.update_secrets(SecretConfig::default());
        assert!(host.guard_health_generation(generation).is_none());
    }

    #[tokio::test]
    async fn timeout_releases_call_permit_and_epoch_guard() {
        let scratch = Scratch::new("call-timeout");
        let live = PluginHost::load_with_options(
            &scratch.0,
            SecretConfig::default(),
            Arc::new(CountingTransport(Default::default())),
            None,
        )
        .await
        .unwrap();
        let before = live.inner.call_permits.available_permits();
        let reply = with_timeout::<()>(
            &live.inner,
            "test",
            Duration::from_millis(50),
            Arc::default(),
            std::future::pending(),
        )
        .await;
        assert!(reply.unwrap_err().contains("timed out"));
        assert_eq!(live.inner.call_permits.available_permits(), before);
        assert_eq!(live.inner.ticker.state.lock().unwrap().active, 0);

        let meter = Arc::new(v2::CallMeter::default());
        meter
            .cache_check
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let deadline =
            CallDeadline::cache_check(tokio::time::Instant::now() + Duration::from_millis(20));
        let result = with_timeout::<()>(&live.inner, "test", deadline, meter.clone(), async {
            meter.dispatched_untagged();
            std::future::pending().await
        })
        .await;
        assert!(result.is_err());
        assert_eq!(meter.snapshot().failure, Some(FetchFailure::Busy));
        let expired = Arc::new(v2::CallMeter::default());
        let result = with_timeout::<()>(&live.inner, "test", deadline, expired.clone(), async {
            panic!("an expired fan-out must not dispatch");
        })
        .await;
        assert!(result.is_err());
        assert_eq!(expired.snapshot().failure, Some(FetchFailure::Busy));
    }

    #[tokio::test]
    async fn full_cache_timeout_is_upstream_unless_queued_locally() {
        let scratch = Scratch::new("cache-timeout");
        let live = PluginHost::load_with_options(
            &scratch.0,
            SecretConfig::default(),
            Arc::new(CountingTransport(Default::default())),
            None,
        )
        .await
        .unwrap();
        tokio::time::pause();
        for (wait, expected) in [(0, FetchFailure::Timeout), (250, FetchFailure::Busy)] {
            let inner = &live.inner;
            let permits = inner
                .call_permits
                .acquire_many(MAX_CONCURRENT_GUEST_CALLS as u32)
                .await
                .unwrap();
            let meter = Arc::new(v2::CallMeter::default());
            meter.cache_check.store(true, Ordering::Relaxed);
            // The brain starts its five-second phase before acquiring its
            // own budget. Neither that overhead nor task spawn is a short slice.
            let phase_end = tokio::time::Instant::now() + CACHE_CHECK_TIMEOUT;
            tokio::time::advance(Duration::from_millis(1)).await;
            let deadline = CallDeadline::cache_check(phase_end);
            tokio::time::advance(Duration::from_millis(1)).await;
            let mut call = std::pin::pin!(with_timeout::<()>(
                inner,
                "test",
                deadline,
                meter.clone(),
                async {
                    meter.dispatched_untagged();
                    std::future::pending().await
                }
            ));
            if wait > 0 {
                assert!(futures::poll!(&mut call).is_pending());
                tokio::time::advance(Duration::from_millis(wait)).await;
            }
            drop(permits);
            assert!(call.await.is_err());
            assert_eq!(meter.snapshot().requests, 1);
            assert_eq!(meter.snapshot().failure, Some(expected));
        }
    }

    #[test]
    fn v1_mixed_failures_never_evict_cached_sources() {
        for message in [
            "torrent is not cached, HTTP 429",
            "plugin: torrent is not cached, rate-limited",
        ] {
            assert!(matches!(
                v1_resolve_failure("plugin", message.into()),
                DebridFailure::RateLimited { .. }
            ));
        }
        assert_eq!(
            v1_resolve_failure("plugin", "plugin: torrent is not cached, HTTP 401".into()),
            DebridFailure::AuthFailed
        );
        for reason in [
            "HTTP 503: torrent is not cached",
            "trapped: torrent is not cached",
            "torrent is not cached, quota exceeded",
            "torrent is not cached (status: quota_exceeded)",
            "torrent is not cached, HTTP 502",
            "possibly not cached",
        ] {
            let message = format!("debrid resolve failed: plugin: {reason}");
            assert!(!is_definitive_miss("plugin", &message));
            assert!(matches!(
                v1_resolve_failure("plugin", message),
                DebridFailure::Upstream(_)
            ));
        }
    }

    #[test]
    fn v1_coordinate_misses_are_retryable() {
        for message in ["torrent is not cached", "plugin: NOT CACHED"] {
            assert_eq!(
                v1_resolve_failure("plugin", message.into()),
                DebridFailure::NotCached
            );
        }
        assert_eq!(
            v1_resolve_failure("plugin", "plugin: no file matches episode".into()),
            DebridFailure::NoMatchingFile
        );
    }
}
