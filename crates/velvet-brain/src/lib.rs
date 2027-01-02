pub mod adapters;
pub(crate) mod addon_import;
mod addon_media;
mod addon_source;
pub mod anime;
mod anime_crosswalk;
mod anime_enrich;
mod anime_numbering;
pub mod cli;
pub mod config;
pub mod connections;
mod debrid_play;
pub mod demo;
mod embed;
pub(crate) mod episode_map;
pub(crate) mod fs_acl;
pub mod household;
pub mod http;
mod identity;
mod imdb;
pub(crate) mod lan;
pub mod lan_ignition;
pub mod lenses;
pub mod library;
mod local;
pub mod mdns;
pub mod parental;
mod parts;
pub mod pin_auth;
mod pins;
pub(crate) mod plans;
pub(crate) mod playhead;
pub mod plugin_install;
pub mod prefetch;
pub mod preflight;
pub(crate) mod process;
pub(crate) mod profiles;
mod provider_health;
pub mod providers;
pub(crate) mod radar;
pub mod readahead;
pub mod reception;
mod relay;
pub mod remote;
#[doc(hidden)]
pub mod resolve_bench_support;
pub(crate) mod saved;
mod scrape_target;
mod season;
mod segments;
pub mod series;
pub mod setup;
mod sparse_probe;
pub mod subsync;
pub(crate) mod subtitle_merge;
pub mod subtitles;
mod throw;
mod tickets;
pub mod tonight;
pub mod tools;
pub mod trailer;
mod trakt_ratings;
pub mod update_check;
pub mod wan;
pub mod watch;
mod watched;
pub mod wrestling;

#[doc(hidden)]
pub use local::LocalScanPhaseTimes;

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use chrono::{NaiveDate, Utc};
use config::BrainConfig;
use futures::StreamExt;
use remote::RemoteHub;
use subtle::ConstantTimeEq;
use velvet_artwork::{
    ArtworkCache, ArtworkVariant, CachedArtwork, extract_adaptive_palette_from_path,
    public_artwork_client, sha256_hex,
};
use velvet_db::{EnrolledRole, ShowWatchState, UpNextPick, VelvetDb, device_override_key};
use velvet_plugins::{
    AddonSecret, KNOWN_SLOTS, MAX_ADDONS, PluginHost, SecretConfig, secret_for_slot,
};
use velvet_proto::{
    AdaptivePalette, CardStyle, DeviceProfile, DeviceProfilePatchRequest, EffectiveDeviceProfile,
    HistoryRemoveResponse, HistoryRestoreResponse, HomeRail, HomeSnapshot, MediaItem, MediaKind,
    PairingInfo, PairingLinkResponse, RemoteEvent, ResolveTrace, StreamCandidate,
    StreamResolveRequest, StreamResolveResponse, SubtitleSearchRequest, SubtitleSearchResponse,
    WatchProgress,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TmdbFetchError {
    /// How long TMDb asked to be left alone, if it said so in seconds.
    RateLimited(Option<Duration>),
    AuthFailed,
    Transient(String),
}

impl std::fmt::Display for TmdbFetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RateLimited(_) => f.write_str("TMDb returned HTTP 429 Too Many Requests"),
            Self::AuthFailed => f.write_str("TMDb API key is required or rejected"),
            Self::Transient(msg) => f.write_str(msg),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveDeviceOutcome {
    Removed,
    Online,
    NotFound,
}

struct GatheredResolve {
    status: prefetch::GatherStatus,
    request: StreamResolveRequest,
    started: Instant,
    device: DeviceProfile,
    candidates: Vec<StreamCandidate>,
    original_language: Option<String>,
    duration: (u32, bool),
    scrape_coords: (Option<u16>, Option<u16>),
    scrape_hints: HashMap<String, velvet_plugins::ScrapeHints>,
    active_pin: Option<(String, Option<String>)>,
    inherited_audio_root: Option<i64>,
    anime_titles: Vec<String>,
}

pub struct BrainState {
    health: Arc<provider_health::ProviderHealthTracker>,
    pub config: BrainConfig,
    secrets: Arc<RwLock<SecretConfig>>,
    secret_updates: Arc<Mutex<()>>,
    resolve_traces: Mutex<VecDeque<ResolveTrace>>,
    setup_tokens: setup::SetupTokens,
    device_auth: setup::DeviceAuth,
    provider_http: reqwest::Client,
    device_updates: tokio::sync::Mutex<()>,
    pub db: VelvetDb,
    pub pin_auth: pin_auth::PinAuthManager,
    // Durable stored `Profile` records kept in sync under `household_write` on
    // profile save, delete, and playback-prefs updates (used by content policy
    // and public roster snapshots). PIN state is always read live from durable
    // storage, and profile edits/imports read full `StoredProfile` rows from DB.
    content_profiles: RwLock<HashMap<String, velvet_proto::profiles::Profile>>,
    pub(crate) local: local::LocalMedia,
    pub adapters: Arc<adapters::AdaptersService>,
    /// Cancels the scrobble worker with the state. Requests that relay adapter
    /// media can keep `adapters` itself for longer.
    _scrobble_worker: adapters::sync::ScrobbleWorker,
    /// Grants and plays of streams relayed for an addon.
    pub(crate) addon_media: Arc<addon_media::AddonMedia>,
    /// What Watch Here, handoff, probes and subtitle windows read a
    /// relayed addon stream through.
    pub(crate) addon_sources: Arc<addon_source::AddonSources>,
    air_ledgers: RwLock<HashMap<u64, Arc<series::AirLedger>>>,
    air_ledger_revision: AtomicU64,
    pub(crate) radar: radar::Worker,
    air_ledger_write: tokio::sync::Mutex<()>,
    home_payload: Mutex<Option<(http::HomeCacheKey, http::payload::Payload)>>,
    pub plugins: PluginHost,
    pub(crate) debrid_cache: preflight::oracle::CacheStore,
    pub hub: RemoteHub,
    pub http: reqwest::Client,
    /// Public-IP-only client with per-hop redirect validation for artwork.
    pub artwork_http: reqwest::Client,
    artwork_cache: ArtworkCache,
    pub subtitles: Arc<subtitles::SubtitleService>,
    segments: segments::SegmentService,
    pub started: Instant,
    brain_id: String,
    admin_token: String,
    setup_completed: AtomicBool,
    setup_completion_persisted: tokio::sync::Mutex<bool>,
    bound_addr: OnceLock<SocketAddr>,
    pair_code: RwLock<String>,
    pairing_links: PairingLinkTokens,
    pairing_lock: tokio::sync::Mutex<()>,
    identity: identity::BrainIdentity,
    ws_tickets: tickets::Tickets,
    pairing_attempts: Mutex<PairingRateLimiter>,
    catalog_lock: tokio::sync::Mutex<()>,
    /// Adaptive palettes by cached artwork key: warm feeds never re-decode
    /// a poster just to recompute its palette.
    palette_cache: Mutex<HashMap<String, AdaptivePalette>>,
    playlists: Arc<library::playlists::Playlists>,
    /// Brain artwork URLs handed out before their file was cached (deferred
    /// episode stills): `variant/sha256` -> upstream URL, fetched through on
    /// first request by the artwork route.
    pending_artwork: Mutex<HashMap<String, String>>,
    /// Durable `artwork:src:<variant>:<sha256>` keys already written to
    /// `brain_kv` in this process, so repeated materializations skip SQL.
    artwork_sources_persisted: Mutex<HashSet<String>>,
    /// Test-only HTTP origin override for artwork downloads (URL validation,
    /// cache keys, and durable `brain_kv` storage still use the real `https://`
    /// source URL).
    #[cfg(test)]
    pub(crate) artwork_test_origin: Mutex<Option<String>>,
    /// What catalog plugins would answer to `details:` feeds, by feed.
    #[cfg(test)]
    pub(crate) details_test_feeds: Mutex<HashMap<String, MediaItem>>,
    /// Keys of background jobs in flight (feed refreshes, still prewarms) so
    /// repeated requests never stack duplicate work. Always released via
    /// [`BackgroundJobGuard`] on drop.
    background_jobs: Arc<Mutex<HashSet<String>>>,
    /// Per-state AniList request pacer (24 req/min + Retry-After backoff).
    pub(crate) anilist_limiter: Mutex<crate::anime::AniListLimiter>,
    /// Single-flight in-progress anime hydration/lens jobs with waiter notification
    /// (always cleaned up via RAII Drop guard so HTTP cancellation never leaks locks).
    pub(crate) single_flight: Arc<Mutex<HashMap<String, Arc<tokio::sync::Notify>>>>,
    /// Single-flight stream-resolve cache and speculative prefetch concurrency/backoff guard.
    pub(crate) prefetch: Arc<prefetch::PrefetchCoordinator>,
    /// Serializes crosswalk alias writes (forward TMDb→AniList links, reverse
    /// AniList→TMDb links and span refreshes) so the "already linked to
    /// another franchise" check and the write happen atomically.
    pub(crate) crosswalk_write: tokio::sync::Mutex<()>,
    /// LAN URL resolved at startup and again once the listener is bound
    /// (the UDP routing probe is not free, so it never runs per request).
    lan_url: RwLock<String>,
    /// Active friendly mDNS hostname claimed on the LAN (e.g. `velvet.local`
    /// or `velvet-2.local` after RFC 6762 conflict resolution); `None` when
    /// mDNS advertisement is inactive (loopback or disabled).
    mdns_host: RwLock<Option<String>>,
    /// Auto-detected Tailscale HTTP URL (`http://100.x:7420`) refreshed on bind
    /// and by the background Tailscale watcher; overridden by `config.tailscale_url`.
    tailscale_url: RwLock<Option<String>>,
    /// Learned Tailscale MagicDNS FQDN (`<host>.<tailnet>.ts.net`) from the
    /// local `tailscale` CLI, trusted by exact match in Host/CORS/WS checks.
    tailscale_dns_name: RwLock<Option<String>>,
    /// Set once the catalog has rails; rails are only ever replaced, never
    /// all removed, so warm stays warm and skips the count query.
    catalog_warm: AtomicBool,
    /// Deserialized feed pages by `brain_kv` key with their `updated_at`, so
    /// warm feed requests skip the KV read + JSON parse.
    feed_pages: Mutex<HashMap<String, MemoFeedPage>>,
    /// Deletions of durable addon-catalog pages that have not finished yet.
    addon_feed_prunes: Arc<std::sync::atomic::AtomicUsize>,
    addon_feed_writes: series::AddonFeedWrites,
    /// Shared by every background lookup of IMDb-only titles.
    imdb_lookups: imdb::LookupBudget,
    /// Canonical web-remote root (resolved lazily until the dir exists).
    remote_root: RwLock<Option<PathBuf>>,
    /// In-memory `/remote` static assets by sanitized relative path.
    pub(crate) remote_assets: Mutex<HashMap<String, Arc<http::StaticAsset>>>,
    lens_payloads: http::payload::PayloadCache<lenses::LensCacheKey>,
    wall_payloads: http::payload::PayloadCache<http::WallCacheKey>,
    /// Recent custom-addon validation probes (they make outbound requests to
    /// caller-supplied hosts), for [`ADDON_PROBES_PER_MINUTE`].
    addon_probes: Mutex<VecDeque<Instant>>,
    /// Ephemeral RAM-only AIOManager import preview sessions.
    pub(crate) aiomanager_previews: Arc<addon_import::AioManagerPreviewStore>,
    /// Byte-truth preflight, the debrid budget, shared play resolves and
    /// playback attempts (Foundation 2, `docs/BYTE-TRUTH.md`).
    pub preflight: Arc<preflight::PreflightService>,
    pub(crate) seasons: season::Seasons,
    play_stages: pins::PlayStages,
    /// Cue-Clock subtitle auto-sync leases, LAN stream memory and cue indexes.
    pub subsync: Arc<subsync::SubSyncService>,
    /// Watch Here sessions, server-owned sources and the remux supervisor
    /// (Wave 3B, `docs/HANDOFF.md`).
    pub watch: Arc<watch::WatchService>,
    /// LAN stream-start accelerator: striped WAN head/Cues prefetch and LAN HTTP relay.
    pub lan_ignition: Arc<lan_ignition::LanIgnitionService>,
    /// Event-driven WAN reachability monitor (zero idle polling).
    pub wan: Arc<wan::WanMonitor>,
    /// Limits concurrent lazy ETC2 transcode jobs on the blocking pool
    /// ([`etc2_permits`]).
    pub(crate) etc2_semaphore: Arc<tokio::sync::Semaphore>,
    /// Lazy ETC2 transcodes started.
    #[cfg(test)]
    pub(crate) etc2_encodes: Arc<AtomicU64>,
    /// Wave 3A: which (TV, film) pairs last resolved to a verified cached
    /// 2160p print ("4K ready" on Tonight reason lines and walls).
    pub prints: connections::PrintLedger,
    /// Serializes household preference writes so revisions never repeat.
    pub(crate) household_write: tokio::sync::Mutex<()>,
    /// TMDb anime shows whose background AniList forward link last ended
    /// retryable (rate limited, provider down), by when: not re-warmed for
    /// [`anime_crosswalk::FORWARD_WARM_COOLDOWN`].
    pub(crate) xwalk_forward_cooldown: Mutex<HashMap<u64, Instant>>,
    /// Trakt episode-rating backfill: API base and the shared failure cooldown.
    pub(crate) trakt_ratings: trakt_ratings::TraktRatings,
    /// Cached public Trakt account info (`username`, `name`, `vip`, etc.) bound
    /// to a non-secret SHA-256 fingerprint of `(client_id, access_token)`.
    pub(crate) trakt_account: Arc<RwLock<Option<setup::CachedTraktAccount>>>,
    /// Serializes Trakt account cache writes/deletes against `brain_kv`.
    pub(crate) trakt_account_write: tokio::sync::Mutex<()>,
    /// Serializes Trakt OAuth refresh rotations so concurrent callers never
    /// double-spend a rotating refresh token or undo a concurrent sign-out.
    pub(crate) trakt_refresh_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serializes Real-Debrid OAuth refresh rotations so concurrent requests
    /// coalesce onto a single token-endpoint exchange and atomic secret write.
    pub(crate) realdebrid_refresh_lock: Arc<tokio::sync::Mutex<()>>,
    /// Per-credential-fingerprint cooldown after a failed or rejected
    /// Real-Debrid OAuth refresh so revoked tokens fail closed without loops.
    pub(crate) realdebrid_refresh_backoff: Arc<Mutex<Option<setup::RealDebridRefreshBackoff>>>,
    /// Backoff timestamp for background Trakt account warming so repeated
    /// status checks during upstream outages do not hammer Trakt.
    pub(crate) trakt_warm_last_attempt: Mutex<Option<Instant>>,
    /// Stage 4B: the household's opt-in wrestling section, mirrored from its
    /// own `brain_kv` key ([`wrestling::WRESTLING_KV_KEY`]).
    pub(crate) wrestling_enabled: AtomicBool,
    /// Serializes wrestling flag writes so revisions never repeat.
    pub(crate) wrestling_write: tokio::sync::Mutex<()>,
    /// Household opt-in for community reviews, mirrored from its own
    /// `brain_kv` key ([`reception::RECEPTION_REVIEWS_KV_KEY`]).
    pub(crate) reviews_enabled: AtomicBool,
    /// Serializes reception flag writes so revisions never repeat.
    pub(crate) reception_write: tokio::sync::Mutex<()>,
    /// Upstream cooldowns, concurrency permits, and test base overrides for
    /// MDBList scores and community reviews.
    pub(crate) reception: reception::ReceptionService,
    /// Cached background GitHub release check (read-only on HTTP requests).
    pub update_checker: Arc<update_check::UpdateChecker>,
    /// Verified remote plugin installation coordinator (concurrency, rate limit, fetcher).
    pub(crate) plugin_install: plugin_install::PluginInstallService,
}

/// RAII guard for a [`BrainState`] background job key: removes the key
/// automatically on drop even if a spawned task is aborted or unwinds.
#[must_use]
pub(crate) struct BackgroundJobGuard {
    jobs: Arc<Mutex<HashSet<String>>>,
    key: String,
}

impl Drop for BackgroundJobGuard {
    fn drop(&mut self) {
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

/// Custom-addon manifest probes allowed per minute across all callers
/// (setup validation and diagnostics `probe=1`, one per addon checked).
pub const ADDON_PROBES_PER_MINUTE: usize = 30;

/// A change to one custom Stremio addon made through the setup API.
#[derive(Clone)]
pub enum AddonChange {
    Remove,
    /// Create or update a public addon. `url` is the normalized base URL
    /// (secret); `None` keeps the stored URL of an existing addon. With
    /// `create_only`, an existing id is refused instead of updated (ids
    /// derived from a name must never replace another addon's URL).
    Upsert {
        url: Option<String>,
        playback_links: bool,
        name: Option<String>,
        timeout_ms: Option<u64>,
        create_only: bool,
        /// Catalog shelves to show under Lists; `None` keeps the stored choice.
        catalogs: Option<Vec<String>>,
    },
}

/// Why an addon change was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddonChangeError {
    NotFound,
    /// Env-sourced, private-network, or hand-edited addons are host-only.
    ManagedOnHost,
    Limit,
    MissingUrl,
    Exists,
}

impl std::fmt::Display for AddonChangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFound => "no custom addon has this id",
            Self::ManagedOnHost => "this addon is managed on the brain host",
            Self::Limit => "the custom addon limit is reached",
            Self::MissingUrl => "a new addon needs a URL",
            Self::Exists => "an addon with this id already exists",
        })
    }
}

impl std::error::Error for AddonChangeError {}

/// A deserialized feed page and the `brain_kv.updated_at` it was read at.
type MemoFeedPage = (Arc<series::CachedFeedPage>, chrono::DateTime<chrono::Utc>);

/// Bound for the deserialized feed-page memo (cleared when full).
const FEED_PAGE_MEMO_CAPACITY: usize = 256;
/// Delay before the one-time dead-artwork self-heal pass starts.
const ARTWORK_BACKFILL_DELAY: Duration = Duration::from_secs(5);
/// Marker recording that the one-time legacy artwork backfill finished.
const ARTWORK_BACKFILL_MARKER: &str = "artwork:backfill:v1";
/// Maximum time an artwork HTTP handler waits on a detached fetch-through
/// before returning `503 Retry-After: 3` while the download finishes.
const ARTWORK_FETCH_WAIT: Duration = Duration::from_secs(4);
/// Minimum age before an artwork cache hit refreshes its file mtime for LRU.
pub(crate) const ARTWORK_TOUCH_STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// Prefix for durable `(variant, sha256) -> source_url` entries in `brain_kv`.
pub(crate) const ARTWORK_SOURCE_KV_PREFIX: &str = "artwork:src:";

/// Outcome of an on-demand artwork fetch-through.
pub(crate) enum ArtworkFetchOutcome {
    /// Artwork landed on disk and is ready to serve.
    Ready,
    /// A valid source exists, but fetching timed out or failed transiently.
    Transient,
    /// No valid source mapping exists for this `(variant, sha256)`.
    Missing,
}

/// Delay before the legacy-artwork sweep starts (lets startup traffic settle).
const LEGACY_SWEEP_DELAY: Duration = Duration::from_secs(30);
/// Pause after each converted file so the sweep never competes with traffic.
const LEGACY_SWEEP_PAUSE: Duration = Duration::from_millis(50);
/// Periodic DB TTL pruning and on-disk artwork cache eviction cadence.
const HOUSEKEEPING_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// Bound for the in-memory palette / pending-artwork maps (cleared when full).
const MEMO_CAPACITY: usize = 16_384;

/// Pairing exchange attempts allowed per client bucket (IPv4 or IPv6 /64) per minute.
pub const PAIRING_ATTEMPTS_PER_MINUTE: usize = 5;
/// Global pairing exchange attempts allowed across all buckets per minute.
pub const PAIRING_GLOBAL_ATTEMPTS_PER_MINUTE: usize = 60;
/// Hard ceiling on tracked pairing rate-limit buckets.
const MAX_PAIRING_BUCKETS: usize = 4096;
/// Lifetime of single-use high-entropy pairing links from `POST /api/v1/pairing/link`.
pub const PAIRING_LINK_TTL: Duration = Duration::from_secs(5 * 60);
/// Maximum concurrent unconsumed single-use pairing links.
const PAIRING_LINK_CAPACITY: usize = 16;

#[derive(Default)]
struct PairingLinkTokens(Mutex<VecDeque<([u8; 32], Instant)>>);

impl PairingLinkTokens {
    fn mint(&self, now: Instant, ttl: Duration) -> Result<String> {
        let token = setup::new_token()?;
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|(_, expiry)| *expiry > now);
        if entries.len() == PAIRING_LINK_CAPACITY {
            entries.pop_front();
        }
        entries.push_back((token, now + ttl));
        Ok(token.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    fn consume(&self, token: &str, now: Instant) -> bool {
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let mut decoded = [0u8; 32];
        for (i, byte) in decoded.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&token[i * 2..i * 2 + 2], 16).unwrap();
        }
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|(_, expiry)| *expiry > now);
        let mut matched_idx: Option<usize> = None;
        for (idx, (expected, _)) in entries.iter().enumerate() {
            if bool::from(expected.ct_eq(&decoded)) {
                matched_idx = Some(idx);
            }
        }
        if let Some(idx) = matched_idx {
            entries.remove(idx);
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PairingAttemptBucket {
    V4(Ipv4Addr),
    V6Prefix([u8; 8]),
}

impl PairingAttemptBucket {
    fn from_ip(ip: IpAddr) -> Self {
        match ip.to_canonical() {
            IpAddr::V4(v4) => Self::V4(v4),
            IpAddr::V6(v6) => {
                let octets = v6.octets();
                let mut prefix = [0u8; 8];
                prefix.copy_from_slice(&octets[..8]);
                Self::V6Prefix(prefix)
            }
        }
    }
}

#[derive(Default)]
struct PairingRateLimiter {
    buckets: HashMap<PairingAttemptBucket, VecDeque<Instant>>,
    global: VecDeque<Instant>,
}

impl PairingRateLimiter {
    fn note_attempt(&mut self, ip: IpAddr, now: Instant, charge_global: bool) -> bool {
        let window = Duration::from_secs(60);
        if charge_global {
            while self
                .global
                .front()
                .is_some_and(|t| now.duration_since(*t) >= window)
            {
                self.global.pop_front();
            }
            if self.global.len() >= PAIRING_GLOBAL_ATTEMPTS_PER_MINUTE {
                return false;
            }
        }

        let bucket = PairingAttemptBucket::from_ip(ip);
        if !self.buckets.contains_key(&bucket) && self.buckets.len() >= MAX_PAIRING_BUCKETS {
            self.buckets.retain(|_, q| {
                while q.front().is_some_and(|t| now.duration_since(*t) >= window) {
                    q.pop_front();
                }
                !q.is_empty()
            });
            if self.buckets.len() >= MAX_PAIRING_BUCKETS
                && let Some(oldest_key) = self
                    .buckets
                    .iter()
                    .min_by_key(|(_, q)| q.back().copied())
                    .map(|(k, _)| *k)
            {
                self.buckets.remove(&oldest_key);
            }
        }

        let queue = self.buckets.entry(bucket).or_default();
        while queue
            .front()
            .is_some_and(|t| now.duration_since(*t) >= window)
        {
            queue.pop_front();
        }
        if queue.len() >= PAIRING_ATTEMPTS_PER_MINUTE {
            return false;
        }
        queue.push_back(now);
        if charge_global {
            self.global.push_back(now);
        }
        true
    }
}

/// How a request or WebSocket authenticated to the Brain.
#[derive(Clone, Debug)]
pub(crate) enum ClientAccess {
    /// No bearer on a Brain with `require_auth = false`.
    OpenLan,
    Enrolled(EnrolledRole),
}

/// Outcome of a device profile registration.
pub(crate) enum DeviceRegistration {
    Registered(EffectiveDeviceProfile),
    /// The caller's enrollment does not own this device ID.
    NotOwner,
    /// The device is claimed by another live connection or the device table is full.
    Unavailable,
}

struct NotDeviceOwner;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingError {
    RateLimited,
    InvalidCode,
    AuthDisabled,
    DeviceAlreadyEnrolled,
    Storage(String),
}

impl std::fmt::Display for PairingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RateLimited => write!(f, "too many pairing attempts; wait a minute"),
            Self::InvalidCode => write!(f, "invalid or expired pairing code"),
            Self::AuthDisabled => write!(
                f,
                "pairing is only needed when require_auth is enabled on this Brain"
            ),
            Self::DeviceAlreadyEnrolled => write!(f, "this TV ID is already enrolled"),
            Self::Storage(err) => write!(f, "failed to store enrollment: {err}"),
        }
    }
}

/// Where the brain keeps precompiled plugin artifacts: under its own data
/// dir, never the plugin dir (which may be shared or read-only).
pub(crate) fn plugin_cache_dir(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("cache").join("plugins")
}

/// How many lazy ETC2 transcodes may run at once: half the cores, so the rest
/// stay free for playback and remuxing. Hosts with 1-3 cores (or an unknown
/// count) run one at a time. Capped at 4: past that, a wall of posters finishes
/// only milliseconds sooner on a SIMD host (`etc2_bench`, `burst20`).
///
/// This bounds jobs, not threads: `velvet_artwork` spreads each encode over its
/// own per-core pool.
fn etc2_permits() -> usize {
    etc2_permits_for(std::thread::available_parallelism().map_or(1, |cores| cores.get()))
}

fn etc2_permits_for(cores: usize) -> usize {
    (cores / 2).clamp(1, 4)
}

impl BrainState {
    pub async fn new(config: BrainConfig, secrets: SecretConfig) -> Result<Self> {
        Self::new_inner(config, secrets, None).await
    }

    /// Construct a `BrainState` whose Wasmtime plugin host routes outbound HTTP through a
    /// caller-supplied transport (for deterministic end-to-end integration tests).
    pub async fn new_with_plugin_transport(
        config: BrainConfig,
        secrets: SecretConfig,
        transport: Arc<dyn velvet_plugins::HttpTransport>,
    ) -> Result<Self> {
        Self::new_inner(config, secrets, Some(transport)).await
    }

    async fn new_inner(
        config: BrainConfig,
        secrets: SecretConfig,
        plugin_transport: Option<Arc<dyn velvet_plugins::HttpTransport>>,
    ) -> Result<Self> {
        config.validate_local_libraries(None)?;
        std::fs::create_dir_all(&config.data_dir).with_context(|| {
            format!(
                "failed to create data directory {}",
                config.data_dir.display()
            )
        })?;
        let db = VelvetDb::open(config.data_dir.join("velvet.db")).await?;
        let pair_code = match db.kv_get("pair_code").await {
            Ok(Some(code)) if code.len() == 6 => code,
            _ => {
                let code = generate_pair_code();
                let _ = db.kv_set("pair_code", &code).await;
                code
            }
        };
        let brain_id = match db.kv_get("brain_id").await {
            Ok(Some(id)) if !id.trim().is_empty() && id.len() <= 64 => id,
            _ => {
                let id = uuid::Uuid::new_v4().simple().to_string();
                let _ = db.kv_set("brain_id", &id).await;
                id
            }
        };
        let identity = identity::BrainIdentity::load_or_create(&config.data_dir)?;
        identity::load_tv_pair_code(&config.data_dir)?;
        let plugin_cache = plugin_cache_dir(&config.data_dir);
        let plugins = match plugin_transport {
            Some(transport) => {
                PluginHost::load_from_dir_with_transport(
                    &config.plugins_dir,
                    secrets.clone(),
                    transport,
                )
                .await?
            }
            None => {
                PluginHost::load_from_dir_cached(
                    &config.plugins_dir,
                    &plugin_cache,
                    secrets.clone(),
                )
                .await?
            }
        };
        plugins.set_builtin_scrapers(config.builtin_scrapers);
        let durable = config::load_secrets(&config.secrets_path)?;
        let adapters =
            adapters::AdaptersService::new(&config.data_dir, brain_id.clone(), &secrets.adapters)?;
        let _ = db
            .prune_adapter_scopes_not_matching(&adapters.expected_scope_keys())
            .await;
        let scrobble_worker = adapters.start_scrobble_worker(db.clone());
        let initially_ready = config.has_local_libraries()
            || adapters.has_enabled_adapters()
            || !Self::secrets_need_setup_for_plugins(&durable, &plugins);
        let was_completed = db.kv_get("setup_completed").await?.as_deref() == Some("1");
        let setup_completed = initially_ready || was_completed;
        if initially_ready && !was_completed {
            db.kv_set("setup_completed", "1").await?;
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .connect_timeout(Duration::from_secs(3))
            .tcp_nodelay(true)
            .user_agent(concat!("velvet-brain/", env!("VELVET_VERSION")))
            .build()
            .context("failed to build HTTP client")?;
        let artwork_http = public_artwork_client()?;
        let subtitles = Arc::new(subtitles::SubtitleService::new()?);
        let provider_http = providers::client()?;
        let admin_token = setup::new_token()?
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        setup::remove_first_run_link(&config.data_dir)?;
        config::write_atomic(
            &config.data_dir.join(config::ADMIN_TOKEN_FILE),
            admin_token.as_bytes(),
            false,
        )?;
        let lan_url = config
            .lan_url
            .clone()
            .unwrap_or_else(|| infer_lan_url(&config.bind_addr));
        let initial_port = config
            .bind_addr
            .parse::<SocketAddr>()
            .ok()
            .map(|addr| addr.port())
            .filter(|&port| port != 0)
            .unwrap_or(0);
        let tailscale_url = lan::resolve_tailscale_url(
            config.tailscale_url.as_deref(),
            &config.bind_addr,
            initial_port,
        );
        let remote_root = std::fs::canonicalize(&config.web_remote_dir).ok();
        let hub = RemoteHub::default();
        let wan = wan::WanMonitor::new(hub.clone());
        let watch = Arc::new(watch::WatchService::new(&config.data_dir)?);
        let lan_ignition = Arc::new(
            lan_ignition::LanIgnitionService::with_config(config.readahead.clone())?
                .with_wan(Arc::clone(&wan)),
        );
        // One local KV read: nothing wrestling is seeded or fetched at startup.
        let wrestling_enabled = wrestling::load_from_db(&db)
            .await
            .map(|p| p.enabled)
            .unwrap_or(false);
        let reviews_enabled = reception::load_prefs_from_db(&db)
            .await
            .map(|p| p.reviews_enabled)
            .unwrap_or(false);
        // Curated wrestling titles always live in the wrestling domain (a
        // local re-domain of works watch history already created; nothing is
        // seeded or fetched), so core lenses never reach them while it is off.
        if let Err(err) = wrestling::reconcile_legacy_domains(&db).await {
            tracing::warn!(error = %format!("{err:#}"), "wrestling domain reconcile failed");
        }
        let update_checker = Arc::new(update_check::UpdateChecker::new(
            config.update_check,
            config.update_api_base.clone(),
        ));
        if let Err(err) =
            local::reconcile_local_libraries_on_startup(&db, &config.local_libraries).await
        {
            tracing::warn!(error = %format!("{err:#}"), "local library startup reconcile failed");
        }
        let local = local::LocalMedia::new(config.local_libraries.clone())?;
        let addon_media = Arc::new(addon_media::AddonMedia::new()?);
        let addon_sources = Arc::new(addon_source::AddonSources::new(
            plugins.clone(),
            adapters.relay_limits.clone(),
            addon_media.clone(),
        ));
        let trakt_account =
            if let Some(expected_fp) = setup::trakt_fingerprint_from_secrets(&secrets) {
                db.kv_get(setup::TRAKT_ACCOUNT_KV_KEY)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|raw| serde_json::from_str::<setup::CachedTraktAccount>(&raw).ok())
                    .filter(|cached| cached.fingerprint == expected_fp)
            } else {
                None
            };
        let segments = segments::SegmentService::new(&config.data_dir)?;
        db.link_imdb_titles(secret_for_slot("tmdb", &secrets).is_some());
        Ok(Self {
            wrestling_enabled: AtomicBool::new(wrestling_enabled),
            wrestling_write: tokio::sync::Mutex::new(()),
            reviews_enabled: AtomicBool::new(reviews_enabled),
            reception_write: tokio::sync::Mutex::new(()),
            reception: reception::ReceptionService::default(),
            update_checker,
            health: Default::default(),
            plugin_install: plugin_install::PluginInstallService::default(),
            artwork_cache: ArtworkCache::new(&config.data_dir),
            config,
            secrets: Arc::new(RwLock::new(secrets)),
            secret_updates: Arc::new(Mutex::new(())),
            resolve_traces: Mutex::new(VecDeque::with_capacity(32)),
            prints: connections::PrintLedger::default(),
            pin_auth: pin_auth::PinAuthManager::new(),
            content_profiles: RwLock::new(
                db.stored_profiles()
                    .await?
                    .into_iter()
                    .map(|s| (s.profile.id.clone(), s.profile))
                    .collect(),
            ),
            household_write: tokio::sync::Mutex::new(()),
            xwalk_forward_cooldown: Mutex::new(HashMap::new()),
            trakt_ratings: trakt_ratings::TraktRatings::default(),
            trakt_account: Arc::new(RwLock::new(trakt_account)),
            trakt_account_write: tokio::sync::Mutex::new(()),
            trakt_refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
            realdebrid_refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
            realdebrid_refresh_backoff: Arc::new(Mutex::new(None)),
            trakt_warm_last_attempt: Mutex::new(None),
            setup_tokens: setup::SetupTokens::default(),
            device_auth: setup::DeviceAuth::default(),
            provider_http,
            device_updates: tokio::sync::Mutex::new(()),
            debrid_cache: preflight::oracle::CacheStore::open(&db, &plugins).await,
            db,
            local,
            adapters,
            _scrobble_worker: scrobble_worker,
            addon_media,
            addon_sources,
            plugins,
            hub,
            wan,
            http,
            artwork_http,
            subtitles,
            segments,
            started: Instant::now(),
            brain_id,
            admin_token,
            setup_completed: AtomicBool::new(setup_completed),
            setup_completion_persisted: tokio::sync::Mutex::new(setup_completed),
            bound_addr: OnceLock::new(),
            pair_code: RwLock::new(pair_code),
            pairing_links: PairingLinkTokens::default(),
            pairing_lock: tokio::sync::Mutex::new(()),
            identity,
            ws_tickets: tickets::Tickets::default(),
            pairing_attempts: Mutex::new(PairingRateLimiter::default()),
            air_ledgers: RwLock::new(HashMap::new()),
            air_ledger_revision: AtomicU64::new(0),
            radar: radar::Worker::default(),
            air_ledger_write: tokio::sync::Mutex::new(()),
            home_payload: Mutex::new(None),
            catalog_lock: tokio::sync::Mutex::new(()),
            palette_cache: Mutex::new(HashMap::new()),
            playlists: Arc::default(),
            pending_artwork: Mutex::new(HashMap::new()),
            artwork_sources_persisted: Mutex::new(HashSet::new()),
            #[cfg(test)]
            artwork_test_origin: Mutex::new(None),
            #[cfg(test)]
            details_test_feeds: Mutex::default(),
            background_jobs: Arc::new(Mutex::new(HashSet::new())),
            anilist_limiter: Mutex::new(crate::anime::AniListLimiter::new()),
            single_flight: Arc::new(Mutex::new(HashMap::new())),
            prefetch: Arc::default(),
            crosswalk_write: tokio::sync::Mutex::new(()),
            lan_url: RwLock::new(lan_url),
            mdns_host: RwLock::new(None),
            tailscale_url: RwLock::new(tailscale_url),
            tailscale_dns_name: RwLock::new(None),
            catalog_warm: AtomicBool::new(false),
            feed_pages: Mutex::new(HashMap::new()),
            addon_feed_prunes: Arc::default(),
            addon_feed_writes: Default::default(),
            imdb_lookups: Default::default(),
            remote_root: RwLock::new(remote_root),
            remote_assets: Mutex::new(HashMap::new()),
            lens_payloads: Default::default(),
            wall_payloads: Default::default(),
            addon_probes: Mutex::new(VecDeque::new()),
            aiomanager_previews: Arc::new(addon_import::AioManagerPreviewStore::default()),
            preflight: Arc::new(preflight::PreflightService::new()?),
            seasons: Default::default(),
            play_stages: Default::default(),
            subsync: Arc::new(subsync::SubSyncService::new()),
            watch,
            lan_ignition,
            etc2_semaphore: Arc::new(tokio::sync::Semaphore::new(etc2_permits())),
            #[cfg(test)]
            etc2_encodes: Default::default(),
        })
    }

    /// Start the delayed, zero-telemetry background release update checker.
    pub fn spawn_update_checker(&self) -> Option<tokio::task::AbortHandle> {
        self.update_checker.spawn_background()
    }

    /// Start the periodic background IntroDB bulk snapshot refresher when
    /// `segments.online` is enabled.
    pub fn spawn_introdb_sync(&self) -> Option<tokio::task::AbortHandle> {
        self.segments
            .spawn_introdb_sync(self.config.segments_online)
    }

    /// Background best-effort watcher that refreshes the local Tailscale
    /// interface address and MagicDNS FQDN (`Self.DNSName`) without blocking
    /// server startup.
    pub fn spawn_tailscale_watcher(self: &Arc<Self>) -> tokio::task::AbortHandle {
        let state = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                state.refresh_tailscale_async().await;
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        })
        .abort_handle()
    }

    /// Background best-effort refresher that keeps signed-in OAuth access
    /// tokens (Trakt and Real-Debrid device-code sessions) fresh ahead of
    /// expiry during normal Brain operation. Checks expiry immediately on
    /// launch so a restarted Brain with an expired token does not wait 30
    /// minutes before rotating. Permanent `/apitoken` Real-Debrid setups are
    /// unaffected.
    pub fn spawn_oauth_token_refresher(self: &Arc<Self>) -> tokio::task::AbortHandle {
        let state = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let _ = tokio::join!(
                    state.refresh_trakt_token_if_needed(None),
                    state.refresh_realdebrid_token_if_needed(
                        setup::RealDebridRefreshTrigger::Background
                    ),
                );
                tokio::time::sleep(Duration::from_secs(30 * 60)).await;
            }
        })
        .abort_handle()
    }

    async fn refresh_tailscale_async(&self) {
        let bind_str = self.effective_bind_addr();
        let port = self.effective_port().unwrap_or(0);
        if self.config.tailscale_url.is_none() {
            let detected = lan::infer_tailscale_url(&bind_str, port);
            *self
                .tailscale_url
                .write()
                .unwrap_or_else(|e| e.into_inner()) = detected;
        }
        if !lan::bind_allows_tailscale(&bind_str) {
            *self
                .tailscale_dns_name
                .write()
                .unwrap_or_else(|e| e.into_inner()) = None;
            return;
        }
        match lan::probe_tailscale_cli().await {
            lan::TailscaleCliStatus::Running { dns_name } => {
                *self
                    .tailscale_dns_name
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = dns_name;
            }
            lan::TailscaleCliStatus::Stopped | lan::TailscaleCliStatus::NotFound => {
                *self
                    .tailscale_dns_name
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
    }

    pub fn spawn_local_scanner(self: &Arc<Self>) {
        let state = self.clone();
        // Existing libraries need a startup scan. Live additions already queue
        // their own forced scan, so waking an idle worker only starts its timer.
        let startup = state.has_local_libraries();
        tokio::spawn(async move {
            if startup && let Err(err) = state.scan_local_libraries().await {
                tracing::warn!(error = %err, "local inventory refresh failed");
            }
            loop {
                while !state.has_local_libraries() {
                    state.local.scanner_wake.notified().await;
                }
                tokio::time::sleep(Duration::from_secs(300)).await;
                if state.has_local_libraries()
                    && let Err(err) = state.scan_local_libraries().await
                {
                    tracing::warn!(error = %err, "local inventory refresh failed");
                }
            }
        });
    }

    /// Bench hook: run the real adapter sync (identity, artwork, generation-fenced
    /// atomic publish) and return its receipt plus phase wall times.
    #[doc(hidden)]
    pub async fn sync_adapter_bench(
        &self,
        adapter_id: &str,
    ) -> std::result::Result<
        (
            velvet_proto::AdapterSyncReceipt,
            adapters::sync::SyncPhaseTimes,
        ),
        adapters::AdapterError,
    > {
        let mut times = adapters::sync::SyncPhaseTimes::default();
        let receipt = adapters::sync::sync_adapter_timed(self, adapter_id, &mut times).await?;
        Ok((receipt, times))
    }

    /// Bench hook: run the real periodic (non-forced) local library scan and
    /// return its phase wall times.
    #[doc(hidden)]
    pub async fn scan_local_libraries_bench(&self) -> Result<LocalScanPhaseTimes> {
        let mut phases = LocalScanPhaseTimes::default();
        self.scan_local_libraries_timed(&mut phases).await?;
        Ok(phases)
    }

    /// Let preflight probe loopback/LAN stream URLs (local fixtures and tests).
    #[doc(hidden)]
    pub fn with_local_preflight(mut self) -> Self {
        self.preflight = Arc::new(preflight::PreflightService::with_prober(
            preflight::Prober::for_local_testing(),
        ));
        self.watch.set_allow_private(true);
        let wan = wan::WanMonitor::with_probe(self.hub.clone(), Arc::new(wan::AlwaysOnlineProbe));
        self.wan = Arc::clone(&wan);
        if let Ok(ign) =
            lan_ignition::LanIgnitionService::with_config(self.config.readahead.clone())
        {
            self.lan_ignition = Arc::new(ign.with_wan(wan));
        }
        self
    }

    /// Replace the WAN reachability probe (used by deterministic outage tests).
    #[doc(hidden)]
    pub fn with_wan_probe(mut self, probe: Arc<dyn wan::WanProbe>) -> Self {
        let wan = wan::WanMonitor::with_probe(self.hub.clone(), probe);
        self.wan = Arc::clone(&wan);
        if let Ok(ign) =
            lan_ignition::LanIgnitionService::with_config(self.config.readahead.clone())
        {
            self.lan_ignition = Arc::new(ign.with_wan(wan));
        }
        self
    }

    /// Move the clock that grants for relayed addon streams expire by.
    #[doc(hidden)]
    pub fn advance_addon_media_clock_for_tests(&self, by: Duration) {
        self.addon_media.advance_clock(by);
    }

    /// How long a client of a relayed addon stream may take nothing before
    /// it loses the stream (two minutes outside tests).
    #[doc(hidden)]
    pub fn set_addon_media_stall_for_tests(&self, stall: Duration) {
        self.addon_media.set_downstream_stall(stall);
    }

    /// How long the container probe of a relayed addon stream may take (ten
    /// seconds outside tests).
    #[doc(hidden)]
    pub fn set_addon_probe_budget_for_tests(&self, budget: Duration) {
        self.addon_sources.set_probe_budget(budget);
    }

    /// End the play `lease_id` of a stream relayed for an addon, when
    /// `caller_owner` started it: its grant opens nothing from now on, its
    /// streams stop, and its hold on the relay is given back. The relay
    /// itself is the plugin host's to end: it stays for another play that
    /// holds it, and for the rest of its ten-minute reuse window.
    pub(crate) fn release_addon_play(&self, lease_id: uuid::Uuid, caller_owner: Option<&str>) {
        self.addon_media.release(lease_id, caller_owner);
    }

    /// Inject a custom remote artifact fetcher for deterministic plugin-install E2E tests.
    /// Production URL validation, SHA-256 verification, archive checks, Wasmtime validation,
    /// and rollback logic remain active.
    #[doc(hidden)]
    pub fn with_plugin_fetcher(
        mut self,
        fetcher: Arc<dyn plugin_install::ArtifactFetcher>,
    ) -> Self {
        self.plugin_install = plugin_install::PluginInstallService::new(fetcher);
        self
    }

    /// Bench hook: run the real setup-API plugin install transaction (remote
    /// fetch through the injected fetcher, SHA-256 verification, isolated
    /// validation, atomic publish, checked live reload) without the HTTP
    /// handler's rate limiter.
    #[doc(hidden)]
    pub async fn install_plugin_bench(
        self: &Arc<Self>,
        url: &str,
        sha256: [u8; 32],
    ) -> std::result::Result<plugin_install::PluginInstallOutcome, plugin_install::PluginInstallError>
    {
        plugin_install::install_remote_live(
            self,
            url,
            Some(sha256),
            plugin_install::InstallPolicy::HttpSetup,
        )
        .await
    }

    /// Canonical web-remote root, retried until the directory exists.
    pub(crate) fn remote_root(&self) -> Option<PathBuf> {
        if let Some(root) = self
            .remote_root
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Some(root);
        }
        let root = std::fs::canonicalize(&self.config.web_remote_dir).ok()?;
        *self.remote_root.write().unwrap_or_else(|e| e.into_inner()) = Some(root.clone());
        Some(root)
    }

    /// Has the household opted into the wrestling section?
    pub fn wrestling_enabled(&self) -> bool {
        self.wrestling_enabled.load(Ordering::Acquire)
    }

    /// Has the household opted into community reviews?
    pub fn reviews_enabled(&self) -> bool {
        self.reviews_enabled.load(Ordering::Acquire)
    }

    /// Forget the memoized `/api/v1/home` payload.
    pub(crate) fn invalidate_home_payload(&self) {
        *self.home_payload.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Memoized deserialized feed page for `key`.
    pub(crate) fn cached_feed_page(&self, key: &str) -> Option<MemoFeedPage> {
        self.feed_pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    pub(crate) fn remember_feed_page(
        &self,
        key: &str,
        page: Arc<series::CachedFeedPage>,
        updated_at: chrono::DateTime<chrono::Utc>,
    ) {
        let mut memo = self.feed_pages.lock().unwrap_or_else(|e| e.into_inner());
        if memo.len() >= FEED_PAGE_MEMO_CAPACITY && !memo.contains_key(key) {
            memo.clear();
        }
        memo.insert(key.to_string(), (page, updated_at));
    }

    pub(crate) fn forget_feed_page(&self, key: &str) {
        self.feed_pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }

    /// Whether `brain_kv` may still hold catalog pages of an addon
    /// configuration that is gone.
    pub(crate) fn addon_feed_prune_pending(&self) -> bool {
        self.addon_feed_prunes.load(Ordering::Acquire) > 0
    }

    /// Run one bounded DB TTL prune and on-disk artwork cache LRU eviction pass.
    pub async fn run_housekeeping_once(&self) {
        // Addons edited while the brain was off, or while a page was loading.
        self.forget_dead_addon_feed_pages();
        match self
            .db
            .run_housekeeping(chrono::Utc::now(), velvet_db::HousekeepingPolicy::default())
            .await
        {
            Ok(report) if report.total() > 0 => {
                tracing::info!(
                    retired_playheads = report.retired_playheads,
                    trailer_cache = report.trailer_cache,
                    release_facts = report.release_facts,
                    release_outcome = report.release_outcome,
                    debrid_cache = report.debrid_cache,
                    plans = report.plans,
                    "periodic database housekeeping pruned expired rows"
                );
            }
            Ok(_) => {}
            Err(err) => tracing::warn!(error = %err, "periodic database housekeeping failed"),
        }
        let artwork_dir = self.config.data_dir.join("artwork");
        let reconstructable = match self.db.kv_keys_with_prefix(ARTWORK_SOURCE_KV_PREFIX).await {
            Ok(keys) => {
                let mut set = HashSet::with_capacity(keys.len());
                for key in keys {
                    if let Some(rest) = key.strip_prefix(ARTWORK_SOURCE_KV_PREFIX)
                        && let Some((variant, sha)) = rest.split_once(':')
                    {
                        set.insert(format!("{variant}/{sha}"));
                    }
                }
                Some(set)
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "skipping tier-2 artwork eviction because source keys could not be read"
                );
                Some(HashSet::new())
            }
        };
        let mut protected = HashSet::new();
        if let Ok(active_paths) = self.db.active_artwork_paths().await {
            for p in active_paths {
                if let Some(rel) = artwork_rel_key_from_path(&p) {
                    protected.insert(rel);
                }
            }
        }
        let policy = velvet_artwork::EvictionPolicy {
            reconstructable,
            protected,
        };
        match tokio::task::spawn_blocking(move || {
            velvet_artwork::evict_cache_to_budget_with_policy(
                &artwork_dir,
                velvet_artwork::DEFAULT_CACHE_BUDGET_BYTES,
                &policy,
            )
        })
        .await
        {
            Ok(stats) if stats.files_evicted > 0 => {
                tracing::info!(
                    evicted = stats.files_evicted,
                    freed_mib =
                        stats.bytes_before.saturating_sub(stats.bytes_after) / (1024 * 1024),
                    "artwork cache evicted oldest files to budget"
                );
            }
            Ok(_) => {}
            Err(err) => tracing::warn!(error = %err, "artwork cache eviction task failed"),
        }
    }

    /// Low-priority startup maintenance: after a short delay, transcode legacy
    /// lossless opaque artwork to JPEG q84 on two throttled plain threads
    /// (outside the async runtime and its blocking pool), run one-time dead-path
    /// artwork backfill, and run periodic DB TTL pruning + bounded on-disk
    /// artwork cache eviction.
    pub fn spawn_maintenance(self: &Arc<Self>) {
        let data_dir = self.config.data_dir.clone();
        let spawned = std::thread::Builder::new()
            .name("velvet-artwork-sweep".into())
            .spawn(move || {
                std::thread::sleep(LEGACY_SWEEP_DELAY);
                let started = Instant::now();
                let stats =
                    velvet_artwork::sweep_legacy_artwork(&data_dir, 2, LEGACY_SWEEP_PAUSE, &|| {
                        false
                    });
                if stats.converted > 0 || stats.failed > 0 {
                    tracing::info!(
                        converted = stats.converted,
                        failed = stats.failed,
                        freed_mib =
                            (stats.bytes_before.saturating_sub(stats.bytes_after)) / (1024 * 1024),
                        elapsed_secs = started.elapsed().as_secs(),
                        "legacy artwork transcoded to JPEG"
                    );
                }
            });
        if let Err(err) = spawned {
            tracing::warn!(error = %err, "failed to start artwork maintenance");
        }
        // Discovery only reads cached addon manifests: fetch them now, so the
        // first TV to reconnect after a restart already gets their shelves.
        let warm_state = Arc::clone(self);
        tokio::spawn(async move {
            let _ = warm_state.plugins.addon_catalog_shelves().await;
        });
        let backfill_state = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(ARTWORK_BACKFILL_DELAY).await;
            backfill_state.run_artwork_backfill_once().await;
        });
        let state = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(LEGACY_SWEEP_DELAY).await;
            let mut ticker = tokio::time::interval(HOUSEKEEPING_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                state.run_housekeeping_once().await;
            }
        });
    }

    /// Forget the cached catalog pages of addons that were removed or
    /// re-pointed, and of shelves that were switched off: in memory now, in
    /// the database right after.
    fn forget_dead_addon_feed_pages(&self) {
        let sources = self.plugins.addon_catalog_sources();
        self.feed_pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|key, _| series::feed_page_is_live(key, &sources));
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            struct Pending(Arc<std::sync::atomic::AtomicUsize>);
            impl Drop for Pending {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::AcqRel);
                }
            }
            self.addon_feed_prunes.fetch_add(1, Ordering::AcqRel);
            let pending = Pending(self.addon_feed_prunes.clone());
            let db = self.db.clone();
            let prune = self.addon_feed_writes.prune(sources);
            handle.spawn(async move {
                let _pending = pending;
                if let Err(err) = prune.run(&db).await {
                    tracing::debug!(error = %err, "failed to clear replaced addon catalog pages");
                }
            });
        }
    }

    /// Clear in-memory and durable cached feed pages so TVs fetch fresh artwork
    /// paths after self-heal rewrites dead catalog artwork references.
    pub(crate) async fn invalidate_feed_page_caches(&self) {
        self.feed_pages
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let prefix = format!("{}:", series::FEED_PAGE_CACHE_VERSION);
        if let Err(err) = self.db.kv_delete_prefix(&prefix).await {
            tracing::debug!(error = %err, "failed to clear cached feed pages after artwork repair");
        }
    }

    /// One-time resumable background self-heal for legacy catalog rows whose
    /// local `/api/v1/artwork/...` files were evicted before durable source
    /// mappings (`artwork:src:*`) existed. Prioritizes Continue Watching /
    /// Watch History / Saved items first, then scans the remaining catalog.
    pub async fn run_artwork_backfill_once(self: &Arc<Self>) -> usize {
        if !self.config.prewarm_artwork {
            return 0;
        }
        if self
            .db
            .kv_get(ARTWORK_BACKFILL_MARKER)
            .await
            .ok()
            .flatten()
            .as_deref()
            == Some("done")
        {
            return 0;
        }
        let Some(_job) = self.try_begin_job("artwork:backfill") else {
            return 0;
        };

        let wrestling = self.wrestling_enabled();
        let mut seen = HashSet::new();
        let mut repaired = 0usize;
        let mut all_ok = true;

        let mut candidates: Vec<MediaItem> = Vec::new();
        if let Ok(active) = self.db.active_catalog_items().await {
            for item in active {
                if seen.insert(item.id.clone()) {
                    candidates.push(item);
                }
            }
        }

        // Phase 1: repair active Continue Watching / History / Saved rows first.
        repaired += self
            .repair_dead_artwork_batch(&candidates, wrestling, &mut all_ok)
            .await;

        // Phase 2: paginated sweep across remaining catalog rows.
        let mut cursor: Option<String> = None;
        loop {
            let batch = match self.db.catalog_items_batch(cursor.as_deref(), 200).await {
                Ok(rows) if !rows.is_empty() => rows,
                Ok(_) => break,
                Err(err) => {
                    tracing::warn!(error = %err, "artwork backfill catalog scan failed");
                    all_ok = false;
                    break;
                }
            };
            cursor = batch.last().map(|item| item.id.clone());
            let mut slice = Vec::new();
            for item in batch {
                if seen.insert(item.id.clone()) {
                    slice.push(item);
                }
            }
            repaired += self
                .repair_dead_artwork_batch(&slice, wrestling, &mut all_ok)
                .await;
        }

        if repaired > 0 {
            self.invalidate_feed_page_caches().await;
            tracing::info!(
                repaired,
                "repaired catalog items with missing legacy artwork"
            );
        }
        if all_ok {
            let _ = self.db.kv_set(ARTWORK_BACKFILL_MARKER, "done").await;
        }
        repaired
    }

    async fn repair_dead_artwork_batch(
        &self,
        items: &[MediaItem],
        wrestling: bool,
        all_ok: &mut bool,
    ) -> usize {
        let mut dead = Vec::new();
        for item in items {
            if !wrestling && wrestling::is_wrestling_item(item) {
                continue;
            }
            if !self.item_has_dead_artwork(item).await {
                continue;
            }
            if velvet_db::is_native_media_id(&item.id) {
                dead.push((item.id.clone(), item.kind, None));
            } else if let Some(tmdb_id) = item
                .ids
                .tmdb
                .or_else(|| velvet_db::parse_tmdb_media_id(&item.id))
            {
                dead.push((item.id.clone(), item.kind, Some(tmdb_id)));
            }
        }
        if dead.is_empty() {
            return 0;
        }
        let results: Vec<Option<MediaItem>> =
            futures::stream::iter(dead.into_iter().map(|(id, kind, tmdb_id)| async move {
                let res = self.hydrate_history_item(&id, kind, tmdb_id).await;
                tokio::time::sleep(Duration::from_millis(60)).await;
                res
            }))
            .buffer_unordered(3)
            .collect()
            .await;
        let mut repaired = 0usize;
        for res in results {
            if res.is_some() {
                repaired += 1;
            } else {
                *all_ok = false;
            }
        }
        repaired
    }

    pub async fn initialize(&self) -> Result<()> {
        // One-time self-heal of native catalog rows poisoned by the old
        // `al:<id>` → TMDb fallback; the startup Continue Watching / History
        // hydration passes then rebuild them from AniList. Later starts skip
        // the scan (the fixed fallback can no longer create such rows).
        if self
            .db
            .kv_get(POISON_PURGE_MIGRATION_KEY)
            .await
            .ok()
            .flatten()
            .is_none()
        {
            match self.db.purge_poisoned_native_catalog_rows().await {
                Ok(purged) => {
                    if !purged.is_empty() {
                        tracing::info!(count = purged.len(), ids = ?purged, "purged poisoned native catalog rows");
                    }
                    let _ = self
                        .db
                        .kv_set(POISON_PURGE_MIGRATION_KEY, &purged.len().to_string())
                        .await;
                }
                Err(err) => {
                    tracing::warn!(error = %err, "poisoned native catalog scan failed; retrying next start")
                }
            }
        }
        let ledgers = self.db.kv_scan_prefix(series::AIR_LEDGER_PREFIX).await?;
        self.update_air_ledgers(|entries| {
            entries.extend(ledgers.into_iter().filter_map(|(key, raw)| {
                let id = key.strip_prefix(series::AIR_LEDGER_PREFIX)?.parse().ok()?;
                let ledger = serde_json::from_str(&raw).ok()?;
                Some((id, Arc::new(ledger)))
            }));
        });
        for profile in self.db.devices().await? {
            let profile = match self.apply_device_overrides(profile.clone()).await {
                Ok(profile) => profile,
                Err(err) => {
                    tracing::warn!(
                        device_id = %profile.device_id,
                        error = %err,
                        "skipping corrupt device profile overrides during startup"
                    );
                    profile.into()
                }
            };
            self.hub.register_disconnected_device(profile);
        }
        profiles::restore_defaults(self).await?;
        // `velvet.toml` may have lost a library while the Brain was off.
        if let Err(err) = self.reclaim_local_art().await {
            tracing::warn!(error = %err, "could not reclaim local artwork");
        }
        Ok(())
    }

    pub fn brain_id(&self) -> &str {
        &self.brain_id
    }

    pub fn setup_ever_completed(&self) -> bool {
        self.setup_completed.load(Ordering::Acquire)
    }

    pub(crate) fn admin_token_authorized(&self, token: &[u8]) -> bool {
        bool::from(self.admin_token.as_bytes().ct_eq(token))
    }

    pub async fn persist_setup_completed_if_ready(&self) {
        let mut persisted = self.setup_completion_persisted.lock().await;
        if *persisted {
            return;
        }
        if !self.setup_ever_completed() {
            let path = self.config.secrets_path.clone();
            let Ok(Ok(durable)) =
                tokio::task::spawn_blocking(move || config::load_secrets(&path)).await
            else {
                tracing::warn!("could not check durable setup credentials");
                return;
            };
            if !self.has_local_libraries()
                && !self.adapters.has_enabled_adapters()
                && Self::secrets_need_setup_for_plugins(&durable, &self.plugins)
            {
                return;
            }
            self.setup_tokens.revoke_all();
            self.setup_completed.store(true, Ordering::Release);
            if let Err(error) = setup::remove_first_run_link(&self.config.data_dir) {
                tracing::warn!(%error, "could not remove revoked first-run setup link");
            }
        }
        match self.db.kv_set("setup_completed", "1").await {
            Ok(()) => *persisted = true,
            Err(error) => tracing::warn!(%error, "could not record setup completion"),
        }
    }

    pub fn has_secret(&self, slot: &str) -> bool {
        secret_for_slot(
            slot,
            &self.secrets.read().unwrap_or_else(|e| e.into_inner()),
        )
        .is_some()
    }

    /// The configured credential for `slot` (trimmed, never empty).
    pub(crate) fn secret(&self, slot: &str) -> Option<String> {
        secret_for_slot(
            slot,
            &self.secrets.read().unwrap_or_else(|e| e.into_inner()),
        )
        .map(str::to_owned)
    }

    pub fn has_debrid_key(&self) -> bool {
        Self::secrets_have_debrid_for_plugins(
            &self.secrets.read().unwrap_or_else(|e| e.into_inner()),
            &self.plugins,
        )
    }

    /// Only debrid slots backed by a loaded debrid plugin (or the built-in
    /// shipped Real-Debrid, Premiumize and TorBox plugins when no debrid plugins are
    /// loaded yet, e.g. in unit tests) count toward playback readiness.
    fn secrets_have_debrid_for_plugins(secrets: &SecretConfig, plugins: &PluginHost) -> bool {
        let loaded = plugins.loaded_plugins();
        let loaded_debrid_ids: Vec<&str> = loaded
            .iter()
            .filter(|p| p.roles.iter().any(|r| r == "debrid"))
            .map(|p| p.id.as_str())
            .collect();
        KNOWN_SLOTS.iter().any(|spec| {
            if spec.role != "debrid" || secret_for_slot(spec.name, secrets).is_none() {
                return false;
            }
            if loaded_debrid_ids.is_empty() {
                matches!(spec.name, "realdebrid" | "premiumize" | "torbox")
            } else {
                loaded_debrid_ids.contains(&spec.name)
            }
        })
    }

    pub(crate) fn secrets_need_setup(secrets: &SecretConfig, playback_addon: bool) -> bool {
        secret_for_slot("tmdb", secrets).is_none()
            || !playback_addon
                && !KNOWN_SLOTS.iter().any(|spec| {
                    spec.role == "debrid"
                        && matches!(spec.name, "realdebrid" | "premiumize" | "torbox")
                        && secret_for_slot(spec.name, secrets).is_some()
                })
    }

    pub(crate) fn secrets_need_setup_for_plugins(
        secrets: &SecretConfig,
        plugins: &PluginHost,
    ) -> bool {
        secret_for_slot("tmdb", secrets).is_none()
            || (!Self::secrets_have_debrid_for_plugins(secrets, plugins)
                && !plugins.has_playback_addon(&secrets.addons))
    }

    pub fn needs_setup(&self) -> bool {
        !self.has_local_libraries()
            && !self.adapters.has_enabled_adapters()
            && Self::secrets_need_setup_for_plugins(
                &self.secrets.read().unwrap_or_else(|e| e.into_inner()),
                &self.plugins,
            )
    }

    /// True when Velvet has at least one external streaming playback source
    /// (a configured debrid provider or a verified `playback_links` custom addon).
    pub(crate) fn has_external_streaming_source(&self) -> bool {
        let secrets = self.secrets.read().unwrap_or_else(|e| e.into_inner());
        Self::secrets_have_debrid_for_plugins(&secrets, &self.plugins)
            || self.plugins.has_playback_addon(&secrets.addons)
    }

    /// True when Velvet already has at least one playback-capable source
    /// (local library, media-server adapter, configured debrid provider, or a
    /// verified `playback_links` custom addon).
    pub(crate) fn has_playback_source(&self) -> bool {
        if self.has_local_libraries() || self.adapters.has_enabled_adapters() {
            return true;
        }
        self.has_external_streaming_source()
    }

    pub fn reload_secrets_from_disk(&self) -> Result<()> {
        let _update = self
            .secret_updates
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let secrets = config::load_secrets(&self.config.secrets_path)?;
        self.publish_secrets(secrets);
        Ok(())
    }

    pub fn update_secret_slot(
        &self,
        slot: &str,
        value: Option<String>,
        persist: bool,
    ) -> Result<()> {
        self.try_change_secrets(
            persist,
            false,
            |_| true,
            |secrets| config::set_secret_slot(secrets, slot, value.clone()),
            || {
                if slot == "trakt" {
                    self.device_auth.clear_trakt_sessions();
                }
            },
        )?;
        Ok(())
    }

    pub fn clear_trakt_session(&self, persist: bool) -> Result<()> {
        self.try_change_secrets(
            persist,
            false,
            |_| true,
            |secrets| {
                config::clear_trakt_session(secrets);
                Ok(())
            },
            || {
                self.device_auth.clear_trakt_sessions();
            },
        )?;
        Ok(())
    }

    fn change_secrets(
        &self,
        persist: bool,
        change: impl Fn(&mut SecretConfig) -> Result<()>,
    ) -> Result<()> {
        self.try_change_secrets(persist, false, |_| true, change, || {})?;
        Ok(())
    }

    /// Serialized conditional secret update. Returns `Ok(false)` without disk
    /// writes or cache invalidation when `check` rejects a stale operation.
    /// When `metadata_only` is true (OAuth-only Trakt or Real-Debrid token
    /// rotation), active credentials and plugins update without flushing
    /// unrelated playback memo, resolve, seasons, or Radar caches.
    pub(crate) fn try_change_secrets(
        &self,
        persist: bool,
        metadata_only: bool,
        check: impl FnOnce(&SecretConfig) -> bool,
        change: impl Fn(&mut SecretConfig) -> Result<()>,
        on_commit: impl FnOnce(),
    ) -> Result<bool> {
        if metadata_only {
            let committed = commit_oauth_secret_rotation(
                &self.secret_updates,
                &self.secrets,
                &self.config.secrets_path,
                &self.plugins,
                &self.trakt_account,
                &self.health,
                persist,
                check,
                |_| true,
                change,
            )?;
            if committed {
                on_commit();
            }
            return Ok(committed);
        }
        let _update = self
            .secret_updates
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut effective = self
            .secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !check(&effective) {
            return Ok(false);
        }
        change(&mut effective)?;
        if persist {
            // Keep unrelated volatile and environment credentials out of the file.
            let _file_lock = config::lock_for_update(&self.config.secrets_path)?;
            let mut persisted = config::read_secrets_file(&self.config.secrets_path)?;
            change(&mut persisted)?;
            config::write_secrets_atomic(&self.config.secrets_path, &persisted)?;
        }
        self.publish_secrets(effective);
        on_commit();
        Ok(true)
    }

    /// The effective configuration of one custom addon (file + env).
    pub fn configured_addon(&self, id: &str) -> Option<AddonSecret> {
        self.secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .addons
            .get(id)
            .cloned()
    }

    /// Apply an addon change to the effective credentials and, when
    /// `persist`, to `secrets.toml` (read-modify-write under the file lock).
    /// Host-managed addons (env, private-network, hand-edited) are refused.
    pub fn change_addon(&self, id: &str, change: AddonChange, persist: bool) -> Result<()> {
        if matches!(change, AddonChange::Remove) {
            // Removal succeeds if either side has the addon, so an addon
            // added with persist=false (memory only) can still be removed.
            let in_memory = self
                .secrets
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .addons
                .contains_key(id);
            let on_disk = persist
                && config::read_secrets_file(&self.config.secrets_path)?
                    .addons
                    .contains_key(id);
            if !in_memory && !on_disk {
                return Err(AddonChangeError::NotFound.into());
            }
        }
        self.change_secrets(persist, |secrets| apply_addon_change(secrets, id, &change))
    }

    /// Take one slot from the addon probe budget.
    pub(crate) fn allow_addon_probe(&self) -> bool {
        self.take_addon_probes(1) == 1
    }

    fn prune_addon_probes(probes: &mut VecDeque<Instant>, now: Instant) {
        while probes
            .front()
            .is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(60))
        {
            probes.pop_front();
        }
    }

    /// Take up to `wanted` slots from the addon probe budget; returns how
    /// many were granted.
    pub(crate) fn take_addon_probes(&self, wanted: usize) -> usize {
        let now = Instant::now();
        let mut probes = self.addon_probes.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune_addon_probes(&mut probes, now);
        let granted = wanted.min(ADDON_PROBES_PER_MINUTE.saturating_sub(probes.len()));
        probes.extend(std::iter::repeat_n(now, granted));
        granted
    }

    /// Reserve `needed` slots from the addon probe budget all-or-nothing, so a
    /// rejected batch request never drains slots before failing with 429.
    pub(crate) fn try_reserve_addon_probes(&self, needed: usize) -> bool {
        if needed == 0 {
            return true;
        }
        let now = Instant::now();
        let mut probes = self.addon_probes.lock().unwrap_or_else(|e| e.into_inner());
        Self::prune_addon_probes(&mut probes, now);
        if ADDON_PROBES_PER_MINUTE.saturating_sub(probes.len()) < needed {
            return false;
        }
        probes.extend(std::iter::repeat_n(now, needed));
        true
    }

    /// Upgrade an existing non-host-managed addon's `playback_links` flag from
    /// `false` to `true` after a live sample confirms playable links for the
    /// unchanged normalized URL and scope. Never downgrades `true -> false`.
    pub(crate) fn mark_addon_playback_links(
        &self,
        id: &str,
        expected_url: &str,
        expected_scope: velvet_plugins::NetworkScope,
    ) -> Result<bool> {
        let Ok(expected_norm) = velvet_plugins::normalize_addon_url(expected_url, expected_scope)
        else {
            return Ok(false);
        };
        let _update = self
            .secret_updates
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut effective = self
            .secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let matches_unchanged = |addon: &velvet_plugins::AddonSecret| {
            !addon.managed_on_host()
                && !addon.playback_links
                && addon.scope() == expected_scope
                && velvet_plugins::normalize_addon_url(&addon.url, addon.scope())
                    .is_ok_and(|u| u == expected_norm)
        };
        let Some(eff_entry) = effective.addons.get_mut(id) else {
            return Ok(false);
        };
        if !matches_unchanged(eff_entry) {
            return Ok(false);
        }
        eff_entry.playback_links = true;

        // Persist when the matching entry also exists in secrets.toml.
        let _file_lock = config::lock_for_update(&self.config.secrets_path)?;
        let mut persisted = config::read_secrets_file(&self.config.secrets_path)?;
        if let Some(disk_entry) = persisted.addons.get_mut(id)
            && matches_unchanged(disk_entry)
        {
            disk_entry.playback_links = true;
            config::write_secrets_atomic(&self.config.secrets_path, &persisted)?;
        }
        self.publish_secrets(effective);
        Ok(true)
    }

    /// Atomically import a batch of validated custom addons (create-only).
    ///
    /// Allocates one fixed set of IDs against the union of effective secrets,
    /// persisted secrets, reserved IDs, loaded plugins, and earlier items in
    /// the batch, deduplicates by normalized URL under the write lock, enforces
    /// `MAX_ADDONS` against both memory and disk, writes `secrets.toml` once,
    /// and publishes once. Never modifies or removes existing or host-managed
    /// addons.
    pub(crate) fn import_addons_batch(
        &self,
        specs: Vec<addon_import::BatchAddonSpec>,
        persist: bool,
    ) -> Result<Vec<addon_import::BatchAddonOutcome>> {
        let _update = self
            .secret_updates
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut effective = self
            .secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let _file_lock = if persist {
            Some(config::lock_for_update(&self.config.secrets_path)?)
        } else {
            None
        };
        let persisted = if persist {
            Some(config::read_secrets_file(&self.config.secrets_path)?)
        } else {
            None
        };

        let loaded_plugin_ids: HashSet<String> = self
            .plugins
            .loaded_plugins()
            .into_iter()
            .map(|p| p.id)
            .collect();
        let (mut existing_urls, _) = addon_import::index_existing_addons(&effective.addons);
        if let Some(ref disk) = persisted {
            let (disk_urls, _) = addon_import::index_existing_addons(&disk.addons);
            for (url, id) in disk_urls {
                existing_urls.entry(url).or_insert(id);
            }
        }
        let mut taken_ids: HashSet<String> = effective.addons.keys().cloned().collect();
        if let Some(ref disk) = persisted {
            taken_ids.extend(disk.addons.keys().cloned());
        }

        let mut outcomes = Vec::with_capacity(specs.len());
        let mut to_commit: Vec<(String, velvet_plugins::AddonSecret)> = Vec::new();
        let mut eff_count = effective.addons.len();
        let mut disk_count = persisted.as_ref().map_or(0, |d| d.addons.len());

        for spec in specs {
            let canonical = spec.url.expose_secret().to_owned();
            if let Some(existing_id) = existing_urls.get(&canonical) {
                outcomes.push(addon_import::BatchAddonOutcome::AlreadyAdded {
                    key: spec.key,
                    existing_id: existing_id.clone(),
                });
                continue;
            }
            if eff_count >= velvet_plugins::MAX_ADDONS
                || (persist && disk_count >= velvet_plugins::MAX_ADDONS)
            {
                outcomes.push(addon_import::BatchAddonOutcome::CapacityExceeded { key: spec.key });
                continue;
            }
            let base = velvet_plugins::addon_id_from_name(&spec.name)
                .unwrap_or_else(|| "imported".to_owned());
            let id = addon_import::unique_addon_id_with(&base, |cand| {
                velvet_plugins::is_reserved_addon_id(cand)
                    || loaded_plugin_ids.contains(cand)
                    || taken_ids.contains(cand)
            });
            taken_ids.insert(id.clone());
            existing_urls.insert(canonical.clone(), id.clone());
            eff_count += 1;
            if persist {
                disk_count += 1;
            }
            let secret = velvet_plugins::AddonSecret {
                url: canonical,
                name: Some(spec.name),
                allow_private_network: spec.allow_private_network,
                allow_p2p_engine: false,
                playback_links: spec.playback_links,
                timeout_ms: spec.timeout_ms,
                ..Default::default()
            };
            to_commit.push((id.clone(), secret));
            outcomes.push(addon_import::BatchAddonOutcome::Imported { key: spec.key, id });
        }

        if !to_commit.is_empty() {
            if let Some(mut disk) = persisted {
                for (id, secret) in &to_commit {
                    config::set_addon(&mut disk, id, secret.clone());
                }
                config::write_secrets_atomic(&self.config.secrets_path, &disk)?;
            }
            for (id, secret) in to_commit {
                config::set_addon(&mut effective, &id, secret);
            }
            self.publish_secrets(effective);
        }

        Ok(outcomes)
    }

    /// Create or update one media-server adapter entry in memory and optionally on disk.
    pub fn upsert_adapter_entry(
        &self,
        id: &str,
        adapter: velvet_plugins::AdapterSecret,
        persist: bool,
        enforce_http_policy: bool,
    ) -> Result<()> {
        self.change_secrets(persist, |secrets| {
            if enforce_http_policy
                && secrets
                    .adapters
                    .get(id)
                    .is_some_and(velvet_plugins::AdapterSecret::managed_on_host)
            {
                anyhow::bail!("adapter managed on host");
            }
            if !secrets.adapters.contains_key(id)
                && secrets.adapters.len() >= velvet_plugins::MAX_ADAPTERS
            {
                anyhow::bail!("adapter limit reached");
            }
            config::set_adapter(secrets, id, adapter.clone());
            Ok(())
        })
    }

    /// Remove one media-server adapter entry in memory and optionally on disk.
    pub fn remove_adapter_entry(
        &self,
        id: &str,
        persist: bool,
        enforce_http_policy: bool,
    ) -> Result<bool> {
        let in_memory = self
            .secrets
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .adapters
            .contains_key(id);
        let on_disk = persist
            && config::read_secrets_file(&self.config.secrets_path)?
                .adapters
                .contains_key(id);
        if !in_memory && !on_disk {
            return Ok(false);
        }
        self.change_secrets(persist, |secrets| {
            if enforce_http_policy
                && secrets
                    .adapters
                    .get(id)
                    .is_some_and(velvet_plugins::AdapterSecret::managed_on_host)
            {
                anyhow::bail!("adapter managed on host");
            }
            config::remove_adapter(secrets, id);
            Ok(())
        })?;
        Ok(true)
    }

    fn publish_secrets(&self, secrets: SecretConfig) {
        let mut current = self.secrets.write().unwrap_or_else(|e| e.into_inner());
        let addons_before = self.plugins.addon_incarnations();
        let shelves_before = self.plugins.addon_catalog_epochs();
        self.db
            .link_imdb_titles(secret_for_slot("tmdb", &secrets).is_some());
        self.plugins.update_secrets(secrets.clone());
        // An addon that was removed, re-pointed or re-scoped took its
        // tickets with it. The ranked results the brain remembers for a
        // title still list them, for two minutes: a search would hand out
        // candidates that can only answer "expired". They are dropped, and
        // a search that is gathering right now gathers again.
        if self.plugins.addon_incarnations() != addons_before {
            self.prefetch.clear_resolve_cache();
        }
        // So are the shelves browsed from it, and those just switched off.
        if self.plugins.addon_catalog_epochs() != shelves_before {
            self.forget_dead_addon_feed_pages();
        }
        let invalidated = self.adapters.replace_configs(&secrets.adapters);
        if !invalidated.is_empty()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let db = self.db.clone();
            let adapters = self.adapters.clone();
            handle.spawn(async move {
                for id in invalidated {
                    let pub_lock = adapters.publish_lock(&id);
                    let _guard = pub_lock.lock().await;
                    let _ = db.delete_adapter_inventory(&id).await;
                }
            });
        }
        self.subtitles.forget_dead_addon_subtitles();
        // Memoized play resolves were made with the old credentials.
        self.preflight.memo.clear();
        self.prefetch.clear_resolve_cache();
        self.seasons.invalidate();
        self.radar.configuration_changed();
        if current.tmdb_api_key != secrets.tmdb_api_key {
            self.local.clear_tmdb_cache();
        }
        let next_trakt_fp = setup::trakt_fingerprint_from_secrets(&secrets);
        {
            let mut cached = self
                .trakt_account
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let still_matches = match (&*cached, &next_trakt_fp) {
                (Some(entry), Some(fp)) => entry.fingerprint == *fp,
                _ => false,
            };
            if !still_matches {
                *cached = None;
                *self
                    .trakt_warm_last_attempt
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
        let rd_changed = [
            "realdebrid",
            "realdebrid_refresh_token",
            "realdebrid_client_id",
            "realdebrid_client_secret",
        ]
        .into_iter()
        .any(|slot| secret_for_slot(slot, &current) != secret_for_slot(slot, &secrets));
        if rd_changed {
            *self
                .realdebrid_refresh_backoff
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        }
        self.health.changed(&current, &secrets);
        *current = secrets;
    }

    pub fn resolve_traces(&self) -> Vec<ResolveTrace> {
        self.resolve_traces
            .lock()
            .unwrap()
            .iter()
            .rev()
            .cloned()
            .collect()
    }

    pub(crate) async fn register_device(
        &self,
        profile: DeviceProfile,
        connection: Option<uuid::Uuid>,
        access: &ClientAccess,
    ) -> Result<DeviceRegistration> {
        let mode = match (connection, access) {
            (Some(_), ClientAccess::Enrolled(EnrolledRole::Tv(_))) => {
                remote::DeviceReplaceMode::ReplaceAny
            }
            _ => remote::DeviceReplaceMode::Exclusive,
        };
        self.register_device_with_mode(profile, connection, access, mode)
            .await
    }

    pub(crate) async fn register_device_with_mode(
        &self,
        profile: DeviceProfile,
        connection: Option<uuid::Uuid>,
        access: &ClientAccess,
        mode: remote::DeviceReplaceMode,
    ) -> Result<DeviceRegistration> {
        Ok(
            match self
                .register_device_inner(profile, connection, access, mode)
                .await?
            {
                Ok(Some(profile)) => DeviceRegistration::Registered(profile),
                Ok(None) => DeviceRegistration::Unavailable,
                Err(NotDeviceOwner) => DeviceRegistration::NotOwner,
            },
        )
    }

    async fn register_device_inner(
        &self,
        profile: DeviceProfile,
        connection: Option<uuid::Uuid>,
        access: &ClientAccess,
        mode: remote::DeviceReplaceMode,
    ) -> Result<Result<Option<EffectiveDeviceProfile>, NotDeviceOwner>> {
        if !remote::valid_device_profile(&profile) {
            return Ok(Ok(None));
        }
        // Serialize the open LAN fallback with TV enrollment so it cannot
        // overwrite an enrolled profile between this check and the route update.
        // Lock order: pairing_lock, then device_updates.
        let _enrollment = self.pairing_lock.lock().await;
        let allowed = match access {
            ClientAccess::Enrolled(EnrolledRole::Tv(id)) => id == &profile.device_id,
            ClientAccess::Enrolled(EnrolledRole::Remote) => false,
            ClientAccess::OpenLan => !self.db.tv_enrolled(&profile.device_id).await?,
        };
        if !allowed {
            return Ok(Err(NotDeviceOwner));
        }
        let _update = self.device_updates.lock().await;
        let id = &profile.device_id;
        if let Some(connection) = connection {
            if !self.hub.can_claim_device_with_mode(connection, id, mode) {
                return Ok(Ok(None));
            }
        } else if !self.hub.can_add_device(id) {
            return Ok(Ok(None));
        } else if self.hub.device_is_online(id) {
            // TVs also request the effective profile over HTTP after connecting.
            // Only the owning socket may change a live device's base profile.
            return match self.db.get_device(id).await? {
                Some(existing) => Ok(Ok(Some(self.apply_device_overrides(existing).await?))),
                None => Ok(Ok(None)),
            };
        }
        let effective = self.apply_device_overrides(profile.clone()).await?;
        let effective = if remote::valid_device_profile(&effective.profile) {
            effective
        } else {
            // Legacy overrides may predate the field limits.
            profile.clone().into()
        };
        let changed = self.db.get_device(id).await?.as_ref() != Some(&profile);
        self.db.register_device(&profile).await?;
        if changed {
            self.prefetch.clear_screen(id);
        }
        let registered = if let Some(connection) = connection {
            // A (re)registering TV syncs Lights out immediately: queued just
            // before the device list that announces it online, so the TV
            // holds the household's time by the time it sees itself live.
            match household::load(self).await {
                Ok(prefs) => self.hub.send_household_prefs(connection, &prefs),
                Err(err) => {
                    tracing::debug!(error = %err, "household prefs unavailable for a registering TV")
                }
            }
            if let Ok(prefs) = wrestling::load(self).await {
                self.hub.send_wrestling_prefs(connection, &prefs);
            }
            let registered =
                self.hub
                    .register_device_with_mode(connection, effective.clone(), mode);
            if !registered {
                // A slow connection can be evicted while the DB write is in flight.
                // Count its saved profile against the device limit regardless.
                self.hub.register_disconnected_device(effective.clone());
            } else {
                // If Brain is currently confirmed WAN-offline, inform this newly
                // registered TV and ensure the backed-off recovery loop is active.
                if self.wan.is_offline() {
                    self.hub.send_wan_connectivity(connection, false);
                    self.wan.ensure_recovery_loop();
                }
                // Prune stale offline duplicates left behind by app reinstalls with a new random ID.
                for stale_id in self.hub.stale_offline_duplicates(&effective.profile) {
                    if let Err(error) = self.remove_offline_device_locked(&stale_id).await {
                        tracing::warn!(%error, "could not prune an offline TV after reinstall");
                    }
                }
            }
            registered
        } else {
            self.hub.register_disconnected_device(effective.clone())
        };
        if changed {
            self.reassess_radar_screen(id).await;
        }
        Ok(Ok(registered.then_some(effective)))
    }

    pub(crate) async fn handle_remote_event(
        &self,
        connection: uuid::Uuid,
        event: RemoteEvent,
        lan_peer: Option<std::net::IpAddr>,
    ) {
        if let RemoteEvent::PlayMedia {
            ref target_device_id,
            ..
        } = event
        {
            let lock = self.hub.commit_lock(target_device_id);
            let _commit = lock.lock().await;
            let _profile = self.household_write.lock().await;
            if self.remote_play_allowed(&event).await {
                self.hub.handle_event(connection, event);
            }
            return;
        }
        // The reply goes out as soon as it is queued, so store what 4 AM ended before building it.
        if matches!(event, RemoteEvent::DeviceList { .. }) {
            profiles::expire_active(self).await;
        }
        // Serialize device state with registration so a route cannot change
        // while its profile is being saved.
        let _update = if matches!(event, RemoteEvent::DeviceState { .. }) {
            Some(self.device_updates.lock().await)
        } else {
            None
        };
        let start = self.hub.handle_event_with_start(connection, event);
        drop(_update);
        if let Some(start) = start
            && let Err(error) = playhead::observe_tv_start(self, start, lan_peer).await
        {
            tracing::warn!(%error, "could not retain legacy TV playback ownership");
        }
    }

    pub async fn update_device_profile(
        &self,
        device_id: &str,
        patch: DeviceProfilePatchRequest,
    ) -> Result<Option<DeviceProfile>> {
        let _update = self.device_updates.lock().await;
        let Some(mut profile) = self.db.get_device(device_id).await? else {
            return Ok(None);
        };
        let key = device_override_key(device_id);
        let mut overrides = self.device_profile_overrides(device_id).await?;
        merge_device_patch(&mut overrides, patch);
        let dolby_vision_override = overrides.supports_dolby_vision;
        apply_device_patch(&mut profile, overrides.clone());
        if !remote::valid_device_profile(&profile) {
            anyhow::bail!("invalid device profile fields");
        }
        self.db
            .kv_set(&key, &serde_json::to_string(&overrides)?)
            .await?;
        self.prefetch.clear_screen(device_id);
        let changed = self.hub.device(device_id).and_then(|d| d.profile).as_ref() != Some(&profile);
        self.hub
            .register_disconnected_device(EffectiveDeviceProfile {
                profile: profile.clone(),
                dolby_vision_override,
            });
        if changed {
            self.reassess_radar_screen(device_id).await;
        }
        Ok(Some(profile))
    }

    pub async fn remove_offline_device(&self, device_id: &str) -> Result<RemoveDeviceOutcome> {
        let _update = self.device_updates.lock().await;
        self.remove_offline_device_locked(device_id).await
    }

    async fn remove_offline_device_locked(&self, device_id: &str) -> Result<RemoveDeviceOutcome> {
        if self.hub.device_is_online(device_id) {
            return Ok(RemoveDeviceOutcome::Online);
        }
        let removed = self
            .radar
            .forget_screen(device_id, async {
                let existed_in_db = self.db.delete_device(device_id).await?;
                self.prefetch.clear_screen(device_id);
                let existed_in_hub = self.hub.remove_offline_device(device_id);
                Ok(existed_in_db || existed_in_hub)
            })
            .await?;
        // Also after a failed earlier try, or a removal that only found a stored row.
        profiles::store_active(self).await;
        if removed {
            Ok(RemoveDeviceOutcome::Removed)
        } else {
            Ok(RemoveDeviceOutcome::NotFound)
        }
    }

    async fn device_profile_overrides(&self, id: &str) -> Result<DeviceProfilePatchRequest> {
        self.db
            .kv_get(&device_override_key(id))
            .await?
            .map(|text| {
                serde_json::from_str(&text).context("invalid stored device profile overrides")
            })
            .transpose()
            .map(Option::unwrap_or_default)
    }

    async fn effective_device_profile(&self, profile: DeviceProfile) -> Result<DeviceProfile> {
        Ok(self.apply_device_overrides(profile).await?.profile)
    }

    async fn apply_device_overrides(
        &self,
        mut profile: DeviceProfile,
    ) -> Result<EffectiveDeviceProfile> {
        let patch = self.device_profile_overrides(&profile.device_id).await?;
        let dolby_vision_override = patch.supports_dolby_vision;
        apply_device_patch(&mut profile, patch);
        Ok(EffectiveDeviceProfile {
            profile,
            dolby_vision_override,
        })
    }

    pub fn note_bound_addr(&self, addr: SocketAddr) {
        if self.bound_addr.set(addr).is_ok() {
            let bind_str = addr.to_string();
            if self.config.lan_url.is_none() {
                *self.lan_url.write().unwrap_or_else(|e| e.into_inner()) = infer_lan_url(&bind_str);
            }
            if self.config.tailscale_url.is_none() {
                *self
                    .tailscale_url
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) =
                    lan::infer_tailscale_url(&bind_str, addr.port());
            }
        }
    }

    fn effective_bind_addr(&self) -> String {
        self.bound_addr
            .get()
            .map(SocketAddr::to_string)
            .unwrap_or_else(|| self.config.bind_addr.clone())
    }

    pub fn note_mdns_host(&self, host: &str) {
        if let Some(normalized) = crate::mdns::normalize_friendly_host(host) {
            *self.mdns_host.write().unwrap_or_else(|e| e.into_inner()) = Some(normalized);
        }
    }

    pub fn mdns_host(&self) -> Option<String> {
        self.mdns_host
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn note_tailscale_dns_name(&self, host: Option<&str>) {
        *self
            .tailscale_dns_name
            .write()
            .unwrap_or_else(|e| e.into_inner()) = host.and_then(lan::normalize_tailscale_dns_name);
    }

    pub fn tailscale_dns_name(&self) -> Option<String> {
        self.tailscale_dns_name
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn tailscale_url(&self) -> Option<String> {
        self.config.tailscale_url.clone().or_else(|| {
            self.tailscale_url
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        })
    }

    pub fn tailscale_name_url(&self) -> Option<String> {
        let host = self.tailscale_dns_name()?;
        let port = self.effective_port()?;
        Some(lan::format_http_host_url(&host, port))
    }

    pub(crate) fn effective_port(&self) -> Option<u16> {
        self.bound_addr
            .get()
            .map(SocketAddr::port)
            .or_else(|| {
                self.config
                    .bind_addr
                    .parse::<SocketAddr>()
                    .ok()
                    .map(|addr| addr.port())
            })
            .filter(|&port| port != 0)
    }

    pub fn mdns_url(&self) -> Option<String> {
        let host = self.mdns_host()?;
        let port = self.effective_port()?;
        Some(if port == 80 {
            format!("http://{host}")
        } else {
            format!("http://{host}:{port}")
        })
    }

    pub fn identity_fingerprint(&self) -> String {
        self.identity.fingerprint()
    }

    pub fn pairing_info(&self) -> PairingInfo {
        let lan_url = self
            .lan_url
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let tailscale_url = self.tailscale_url();
        let tailscale_name_url = self.tailscale_name_url().filter(|name_url| {
            let name_host = reqwest::Url::parse(name_url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
            let primary_host = tailscale_url
                .as_deref()
                .and_then(|u| reqwest::Url::parse(u).ok())
                .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
            name_host.is_none() || name_host != primary_host
        });
        PairingInfo {
            brain_name: self.config.name.clone(),
            remote_url: format!("{}/remote", lan_url.trim_end_matches('/')),
            lan_url,
            tailscale_url,
            tailscale_name_url,
            pair_code: self
                .pair_code
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            mdns_url: self.mdns_url(),
        }
    }

    /// Mint a short-lived (5-minute), high-entropy, single-use browser pairing link
    /// for `require_auth = true` brains without exposing the persistent 6-digit code.
    pub fn mint_pairing_link(&self) -> Result<PairingLinkResponse, PairingError> {
        if !self.config.require_auth {
            return Err(PairingError::AuthDisabled);
        }
        let token = self
            .pairing_links
            .mint(Instant::now(), PAIRING_LINK_TTL)
            .map_err(|err| PairingError::Storage(err.to_string()))?;
        let info = self.pairing_info();
        let make_url = |origin: &str| {
            format!(
                "{}/remote#pair={token}",
                origin.trim_end_matches('/').trim_end_matches("/remote")
            )
        };
        Ok(PairingLinkResponse {
            brain_name: info.brain_name,
            pair_url: make_url(&info.remote_url),
            expires_in_secs: PAIRING_LINK_TTL.as_secs(),
            single_use: true,
            mdns_pair_url: info.mdns_url.as_deref().map(make_url),
            tailscale_pair_url: info.tailscale_url.as_deref().map(make_url),
        })
    }

    /// One-time pairing exchange: validates either the active 6-digit code or a
    /// short-lived single-use pairing link token (rate limited per IP/prefix),
    /// issues a random 256-bit bearer token, stores only its SHA-256, and rotates
    /// the manual code (or consumes the single-use link token) so it cannot replay.
    pub async fn exchange_pairing(
        &self,
        client_ip: IpAddr,
        code: &str,
        device_name: &str,
        role: EnrolledRole,
    ) -> Result<String, PairingError> {
        if !self.config.require_auth && matches!(role, EnrolledRole::Remote) {
            return Err(PairingError::AuthDisabled);
        }
        let trimmed = code.trim();
        let used_link_token = matches!(role, EnrolledRole::Remote)
            && trimmed.len() == 64
            && trimmed.bytes().all(|b| b.is_ascii_hexdigit());
        // High-entropy 256-bit single-use link tokens still enforce per-bucket rate limits,
        // but bypass the global 6-digit brute-force ceiling so noisy LAN peers cannot DoS `pair-url`.
        if !self.note_pairing_attempt(client_ip, Instant::now(), !used_link_token) {
            return Err(PairingError::RateLimited);
        }
        let _guard = self.pairing_lock.lock().await;
        let storage_error = |err: anyhow::Error| PairingError::Storage(err.to_string());
        let current_pair_code = self
            .pair_code
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if used_link_token {
            if !self.pairing_links.consume(trimmed, Instant::now()) {
                return Err(PairingError::InvalidCode);
            }
        } else {
            let expected = match &role {
                EnrolledRole::Remote => current_pair_code.clone(),
                EnrolledRole::Tv(_) => {
                    identity::load_tv_pair_code(&self.config.data_dir).map_err(storage_error)?
                }
            };
            if !constant_time_eq(trimmed.as_bytes(), expected.as_bytes()) {
                return Err(PairingError::InvalidCode);
            }
        }
        let token = generate_device_token();
        let name: String = device_name.trim().chars().take(64).collect();
        let name = if name.is_empty() {
            "Velvet device".to_string()
        } else {
            name
        };
        let next = if used_link_token {
            current_pair_code
        } else {
            let expected = match &role {
                EnrolledRole::Remote => current_pair_code,
                EnrolledRole::Tv(_) => {
                    identity::load_tv_pair_code(&self.config.data_dir).map_err(storage_error)?
                }
            };
            loop {
                let code = match &role {
                    EnrolledRole::Remote => generate_pair_code(),
                    EnrolledRole::Tv(_) => generate_tv_pair_code(),
                };
                if code != expected {
                    break code;
                }
            }
        };
        if let EnrolledRole::Tv(id) = &role {
            if self.db.tv_enrolled(id).await.map_err(storage_error)? {
                return Err(PairingError::DeviceAlreadyEnrolled);
            }
            // Consume the locally provisioned code before issuing a credential.
            identity::replace_tv_pair_code(&self.config.data_dir, &next).map_err(storage_error)?;
        }
        let inserted = self
            .db
            .enroll_device(&sha256_hex(token.as_bytes()), &name, &role, &next)
            .await
            .map_err(storage_error)?;
        if !inserted {
            return Err(PairingError::DeviceAlreadyEnrolled);
        }
        match role {
            EnrolledRole::Remote if !used_link_token => {
                *self.pair_code.write().unwrap_or_else(|e| e.into_inner()) = next
            }
            EnrolledRole::Remote => {}
            EnrolledRole::Tv(id) => {
                self.hub.reserve_device(&id);
                profiles::store_active(self).await;
            }
        }
        Ok(token)
    }

    /// Sliding one-minute window per IPv4 / IPv6 /64 bucket plus global ceiling for short codes.
    fn note_pairing_attempt(&self, ip: IpAddr, now: Instant, charge_global: bool) -> bool {
        self.pairing_attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note_attempt(ip, now, charge_global)
    }

    pub(crate) fn token_hash(token: &str) -> Option<String> {
        let token = token.trim();
        if token.len() < 32 || token.len() > 256 {
            return None;
        }
        Some(sha256_hex(token.as_bytes()))
    }

    pub(crate) async fn enrolled_role_for_hash(&self, hash: &str) -> Option<EnrolledRole> {
        self.db.enrolled_role(hash).await.ok().flatten()
    }

    async fn token_role(&self, token: &str) -> Option<EnrolledRole> {
        let hash = Self::token_hash(token)?;
        self.enrolled_role_for_hash(&hash).await
    }

    fn update_air_ledgers(&self, update: impl FnOnce(&mut HashMap<u64, Arc<series::AirLedger>>)) {
        let mut ledgers = self.air_ledgers.write().unwrap_or_else(|e| e.into_inner());
        update(&mut ledgers);
        self.air_ledger_revision.fetch_add(1, Ordering::Release);
    }

    pub async fn home_snapshot(&self) -> Result<HomeSnapshot> {
        self.ensure_warm_catalog().await?;
        let (mut snapshot, _) = self.build_home_snapshot(Utc::now().date_naive()).await?;
        let profile = self
            .content_profile()
            .await
            .map_err(|_| anyhow::anyhow!("profile unavailable"))?;
        self.personalize_home(&profile, &mut snapshot)
            .await
            .map_err(|_| anyhow::anyhow!("home unavailable"))?;
        Ok(snapshot)
    }

    /// Returns whether this snapshot was computed without provider lookups.
    async fn build_home_snapshot(&self, today: NaiveDate) -> Result<(HomeSnapshot, bool)> {
        let owned = series::OwnedEpisodes::for_viewer(self).await?;
        let mut snapshot = self
            .db
            .build_home_snapshot_with(&self.config.name, |s| {
                self.resolve_up_next(s, today, owned.as_ref())
            })
            .await?;
        partition_wrestling_rails(&mut snapshot.rails, self.wrestling_enabled());
        for rail in &mut snapshot.rails {
            series::stamp_title_watched(self, &mut rail.items);
        }
        // Stored anime rails may carry a work_id cached before a legacy
        // bookmark no span covers existed: that card keeps the legacy view.
        for rail in snapshot
            .rails
            .iter_mut()
            .filter(|r| r.section == "anime" && r.id != "continue-anime")
        {
            anime_enrich::clear_uncovered_legacy_work_ids(self, &mut rail.items).await;
        }
        // Anime Continue Watching cards carry their AniList work so opening one
        // lands on the same Franchise Spine as every other anime surface.
        let mut cacheable = true;
        for rail in snapshot
            .rails
            .iter_mut()
            .filter(|r| r.id == "continue-anime")
        {
            // Non-Latin titles may need a retryable inline TMDb lookup.
            cacheable &= rail
                .items
                .iter()
                .all(|item| anime::is_latin_atlas_safe(item.title.trim()));
            anime_enrich::unify_anime_cards(self, &mut rail.items, None).await;
            anime_enrich::dedupe_anime_identities(self, &mut rail.items).await;
            // A native Up Next for the next cour may not have a catalog row yet:
            // hydrate a few such cards inline (cached after the first time).
            let bare: Vec<usize> = rail
                .items
                .iter()
                .enumerate()
                .filter(|(_, i)| {
                    velvet_db::is_native_media_id(&i.id)
                        && i.poster_path.is_none()
                        && i.backdrop_path.is_none()
                })
                .map(|(idx, _)| idx)
                .take(CW_INLINE_HYDRATE)
                .collect();
            cacheable &= bare.is_empty();
            let hydrated = futures::future::join_all(bare.into_iter().map(|idx| {
                let id = rail.items[idx].id.clone();
                async move {
                    let res = tokio::time::timeout(
                        CW_INLINE_HYDRATE_BUDGET,
                        anime::hydrate_native_media_item(self, &id),
                    )
                    .await;
                    (idx, res)
                }
            }))
            .await;
            for (idx, res) in hydrated {
                if let Ok(Some(mut fresh)) = res {
                    let card = &rail.items[idx];
                    fresh.progress = card.progress.clone();
                    fresh.up_next = card.up_next.clone();
                    rail.items[idx] = fresh;
                }
            }
        }
        Ok((snapshot, cacheable))
    }

    /// `owned` limits the pick to those episodes.
    pub(crate) fn resolve_up_next(
        &self,
        state: &ShowWatchState<'_>,
        today: NaiveDate,
        owned: Option<&series::OwnedEpisodes>,
    ) -> Option<UpNextPick> {
        series::continuation(self, state.show, state.rows, today, owned).next
    }

    pub(crate) fn air_ledger_covers(&self, tmdb_id: u64, season: u16) -> bool {
        self.air_ledgers
            .read()
            .unwrap()
            .get(&tmdb_id)
            .is_some_and(|ledger| series::ledger_covers(ledger, season))
    }

    pub async fn ensure_warm_catalog(&self) -> Result<()> {
        if self.catalog_warm.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.db.catalog_rail_count().await? > 0 {
            self.catalog_warm.store(true, Ordering::Release);
            return Ok(());
        }
        let _guard = self.catalog_lock.lock().await;
        if self.db.catalog_rail_count().await? > 0 {
            self.catalog_warm.store(true, Ordering::Release);
            return Ok(());
        }
        self.refresh_warm_catalog_inner().await?;
        if self.db.catalog_rail_count().await? > 0 {
            self.catalog_warm.store(true, Ordering::Release);
        }
        Ok(())
    }

    pub async fn refresh_warm_catalog(&self) -> Result<()> {
        let _guard = self.catalog_lock.lock().await;
        self.refresh_warm_catalog_inner().await
    }

    async fn refresh_warm_catalog_inner(&self) -> Result<()> {
        let mut inserted = false;
        let sections = [
            (0, "movies", "trending_movies", "Movies"),
            (1, "tv", "trending_tv", "TV Shows"),
            (2, "anime", "trending_anime", "Anime"),
        ];
        // The three trending feeds (plugin call + artwork) run concurrently;
        // rails are still written in position order.
        let fetched =
            futures::future::join_all(sections.iter().map(|&(_, _, feed, _)| async move {
                match self.plugins.fetch_feed(feed, 1).await {
                    Ok(items) => {
                        let observed_at = chrono::Utc::now();
                        Ok((self.materialize_catalog_items(items).await, observed_at))
                    }
                    Err(err) => Err(err),
                }
            }))
            .await;
        for ((position, section, feed, title), result) in sections.into_iter().zip(fetched) {
            match result {
                Ok((mut items, observed_at)) if !items.is_empty() => {
                    if section == "anime" {
                        anime_enrich::unify_anime_cards(self, &mut items, None).await;
                    }
                    let rail = HomeRail {
                        id: format!("warm-{section}"),
                        section: section.into(),
                        title: title.into(),
                        card_style: CardStyle::Poster,
                        items,
                    };
                    // Atomically upsert warm-{section} and delete demo-{section}
                    // so concurrent home reads never see both merged together.
                    self.db
                        .replace_demo_with_warm_rail_observed(
                            &rail,
                            position,
                            &format!("demo-{section}"),
                            observed_at,
                        )
                        .await?;
                    inserted = true;
                }
                Ok(_) => {}
                Err(err) => tracing::debug!(feed, error = %err, "warm feed unavailable"),
            }
        }

        if !inserted && self.db.catalog_rail_count().await? == 0 {
            demo::install_demo_catalog(&self.db, &self.config.data_dir).await?;
        }
        // Hydrate any Continue Watching and History items (e.g. imported via `/api/v1/progress/batch`)
        // that don't yet have TMDb artwork/metadata in catalog_items.
        series::refresh_up_next_index(self).await;
        self.hydrate_continue_watching_metadata().await;
        self.hydrate_history_metadata().await;
        Ok(())
    }

    pub async fn hydrate_continue_watching_metadata(&self) {
        let today = Utc::now().date_naive();
        let Ok(owned) = series::OwnedEpisodes::for_viewer(self).await else {
            return;
        };
        let Ok(continue_items) = self
            .db
            .continue_watching_items_with(|s| self.resolve_up_next(s, today, owned.as_ref()))
            .await
        else {
            return;
        };
        let mut seen = std::collections::HashSet::new();
        let mut missing = Vec::new();
        let wrestling = self.wrestling_enabled();
        for item in continue_items {
            let poster_live = match item.poster_path.as_deref() {
                Some(p) => self.artwork_path_is_live(p).await,
                None => false,
            };
            let backdrop_live = match item.backdrop_path.as_deref() {
                Some(p) => self.artwork_path_is_live(p).await,
                None => false,
            };
            if (poster_live && backdrop_live) || !seen.insert(item.id.clone()) {
                continue;
            }
            if !wrestling && wrestling::is_wrestling_item(&item) {
                continue;
            }
            if velvet_db::is_native_media_id(&item.id) {
                // `al:` / `work:` hydrate from AniList / the works graph, never TMDb.
                missing.push((item.id, item.kind, None));
            } else if let Some(tmdb_id) = item.ids.tmdb {
                missing.push((item.id, item.kind, Some(tmdb_id)));
            }
        }
        futures::stream::iter(missing.into_iter().map(|(id, kind, tmdb_id)| async move {
            let _ = self.hydrate_history_item(&id, kind, tmdb_id).await;
        }))
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    }

    /// Hydrate one Continue Watching / History title by namespace: native
    /// `al:` / `work:` ids from the works graph (AniList), TMDb ids from TMDb.
    pub(crate) async fn hydrate_history_item(
        &self,
        media_id: &str,
        kind: MediaKind,
        tmdb_id: Option<u64>,
    ) -> Option<MediaItem> {
        if wrestling::provider_blocked(self.wrestling_enabled(), media_id, kind, tmdb_id) {
            return None;
        }
        if velvet_db::is_native_media_id(media_id) {
            return anime::hydrate_native_media_item(self, media_id).await;
        }
        self.hydrate_media_item(media_id, kind, tmdb_id).await
    }

    /// Hydrate metadata and artwork for up to 48 of the most recently played
    /// unhydrated history titles, deduplicated via `"hydrate:history"`.
    pub async fn hydrate_history_metadata(&self) {
        let Some(_job) = self.try_begin_job(&velvet_db::profiles::viewer_key(
            &velvet_db::viewer::current(),
            "hydrate:history",
        )) else {
            return;
        };
        self.run_history_hydration().await;
    }

    pub(crate) async fn run_history_hydration(&self) {
        let Ok(mut candidates) = self.db.unhydrated_history_candidates(48).await else {
            return;
        };
        // Saved wrestling history is never hydrated while the section is off.
        let wrestling = self.wrestling_enabled();
        candidates.retain(|(id, kind, tmdb_id)| {
            !wrestling::provider_blocked(wrestling, id, *kind, *tmdb_id)
        });
        futures::stream::iter(
            candidates
                .into_iter()
                .map(|(id, kind, tmdb_id)| async move {
                    let _ = self.hydrate_history_item(&id, kind, tmdb_id).await;
                }),
        )
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    }

    pub async fn materialize_catalog_items(&self, items: Vec<MediaItem>) -> Vec<MediaItem> {
        if !self.config.prewarm_artwork {
            return items;
        }
        futures::stream::iter(
            items
                .into_iter()
                .map(|item| self.materialize_catalog_item(item)),
        )
        .buffered(4)
        .collect()
        .await
    }

    async fn materialize_catalog_item(&self, mut item: MediaItem) -> MediaItem {
        let poster_src = item.poster_path.clone();
        let landscape_src = item.landscape_path.clone();
        let backdrop_src = item.backdrop_path.clone();
        let clearlogo_src = item.clearlogo_path.clone();

        // The four variants download/transcode concurrently.
        let (poster, landscape, backdrop, clearlogo) = tokio::join!(
            self.fetch_remote_artwork(ArtworkVariant::Poster, poster_src.as_deref()),
            self.fetch_remote_artwork(ArtworkVariant::Landscape, landscape_src.as_deref()),
            self.fetch_remote_artwork(ArtworkVariant::Backdrop, backdrop_src.as_deref()),
            self.fetch_remote_artwork(ArtworkVariant::Clearlogo, clearlogo_src.as_deref()),
        );
        let mut sources = Vec::with_capacity(4);
        for (field, cached, src) in [
            (&mut item.poster_path, &poster, poster_src.as_deref()),
            (
                &mut item.landscape_path,
                &landscape,
                landscape_src.as_deref(),
            ),
            (&mut item.backdrop_path, &backdrop, backdrop_src.as_deref()),
            (
                &mut item.clearlogo_path,
                &clearlogo,
                clearlogo_src.as_deref(),
            ),
        ] {
            if let Some(cached) = cached {
                if let Some(url) = src.filter(|u| u.starts_with("https://")) {
                    sources.push((cached.variant, cached.sha256.clone(), url.to_string()));
                }
                *field = Some(brain_artwork_path(cached.variant, &cached.sha256));
            }
        }
        self.persist_artwork_sources(&sources).await;

        if (item.palette == AdaptivePalette::default() || poster.is_some())
            && let Some(palette_source) =
                poster.as_ref().or(backdrop.as_ref()).or(landscape.as_ref())
            && let Some(palette) = self.palette_for(palette_source).await
        {
            item.palette = palette;
        }
        item
    }

    /// Search results without blocking on downloads: every artwork field gets
    /// its content-addressed brain path immediately (identical to the path
    /// materialization produces, fetched through on first request), palettes
    /// come from the memo or the stored catalog copy when known, items new to
    /// the catalog are stored right away (so detail lookups find them), and
    /// full materialization + catalog upsert run in the background.
    pub async fn defer_catalog_items(self: &Arc<Self>, items: Vec<MediaItem>) -> Vec<MediaItem> {
        let observed_at = chrono::Utc::now();
        if !self.config.prewarm_artwork {
            let _ = self
                .db
                .upsert_catalog_items_observed(&items, observed_at)
                .await;
            return items;
        }
        let mut deferred_sources = Vec::new();
        let mut deferred: Vec<MediaItem> = items
            .iter()
            .cloned()
            .map(|mut item| {
                for (variant, field) in [
                    (ArtworkVariant::Poster, &mut item.poster_path),
                    (ArtworkVariant::Landscape, &mut item.landscape_path),
                    (ArtworkVariant::Backdrop, &mut item.backdrop_path),
                    (ArtworkVariant::Clearlogo, &mut item.clearlogo_path),
                ] {
                    if let Some(url) = field.as_deref().filter(|u| u.starts_with("https://"))
                        && let Some((path, source)) = self.deferred_artwork_record(variant, url)
                    {
                        deferred_sources.push(source);
                        *field = Some(path);
                    }
                }
                if item.palette == AdaptivePalette::default()
                    && let Some(palette) = self.memo_palette_for_paths(&item)
                {
                    item.palette = palette;
                }
                item
            })
            .collect();
        self.persist_artwork_sources(&deferred_sources).await;
        let ids: Vec<_> = deferred.iter().map(|item| item.id.as_str()).collect();
        let mut fresh = Vec::new();
        match self.db.get_catalog_items_with_invalid(&ids).await {
            Ok((stored, invalid)) => {
                for item in &mut deferred {
                    // Every duplicate merges against the same stored copy.
                    if let Some(mut previous) = stored.get(&item.id).cloned() {
                        self.strip_dead_artwork_paths(&mut previous).await;
                        *item = velvet_db::merge_catalog_item(previous, item.clone());
                    } else if !invalid.contains(&item.id) {
                        fresh.push(item.clone());
                    }
                }
            }
            Err(_) => {
                // A failed batch says nothing about which individual IDs are readable.
                for item in &mut deferred {
                    match self.db.get_catalog_item(&item.id).await {
                        Ok(Some(mut stored)) => {
                            self.strip_dead_artwork_paths(&mut stored).await;
                            *item = velvet_db::merge_catalog_item(stored, item.clone())
                        }
                        Ok(None) => fresh.push(item.clone()),
                        Err(_) => {}
                    }
                }
            }
        }
        let _ = self
            .db
            .upsert_catalog_items_observed(&series::dedupe_by_id(fresh), observed_at)
            .await;
        let state = self.clone();
        tokio::spawn(async move {
            let materialized = series::dedupe_by_id(state.materialize_catalog_items(items).await);
            let _ = state
                .db
                .upsert_catalog_items_observed(&materialized, observed_at)
                .await;
        });
        deferred
    }

    /// Palette already computed for one of `item`'s brain artwork paths.
    fn memo_palette_for_paths(&self, item: &MediaItem) -> Option<AdaptivePalette> {
        let memo = self.palette_cache.lock().unwrap_or_else(|e| e.into_inner());
        [&item.poster_path, &item.backdrop_path, &item.landscape_path]
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let rest = p.strip_prefix("/api/v1/artwork/")?;
                let (variant, file) = rest.split_once('/')?;
                memo.get(&format!("{variant}/{}", file.strip_suffix(".webp")?))
                    .copied()
            })
            .next()
    }

    /// Memoized adaptive palette for a cached artwork file.
    async fn palette_for(&self, cached: &CachedArtwork) -> Option<AdaptivePalette> {
        let key = format!("{}/{}", cached.variant.as_str(), cached.sha256);
        if let Some(palette) = self
            .palette_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return Some(*palette);
        }
        let palette = extract_palette_async(cached).await?;
        let mut memo = self.palette_cache.lock().unwrap_or_else(|e| e.into_inner());
        if memo.len() >= MEMO_CAPACITY {
            memo.clear();
        }
        memo.insert(key, palette);
        Some(palette)
    }

    /// Claim a background job key; `None` when the same job is already running.
    /// Dropping the returned [`BackgroundJobGuard`] releases the key automatically
    /// even on task cancellation or panic.
    pub(crate) fn try_begin_job(&self, key: &str) -> Option<BackgroundJobGuard> {
        if self
            .background_jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string())
        {
            Some(BackgroundJobGuard {
                jobs: self.background_jobs.clone(),
                key: key.to_string(),
            })
        } else {
            None
        }
    }

    /// Brain artwork path for `url` without downloading it: returns the
    /// content-addressed path immediately (cached or not) and remembers the
    /// source so the artwork route can fetch it through on first request.
    pub(crate) fn deferred_artwork_record(
        &self,
        variant: ArtworkVariant,
        url: &str,
    ) -> Option<(String, (ArtworkVariant, String, String))> {
        let (path, source) = brain_artwork_record(variant, url)?;
        self.defer_artwork(&source);
        Some((path, source))
    }

    /// Let the artwork route fetch `source` through on first request.
    pub(crate) fn defer_artwork(&self, (variant, sha, url): &(ArtworkVariant, String, String)) {
        let path = velvet_artwork::artwork_cache_path(&self.config.data_dir, *variant, sha);
        // Memo check only (no stat): an unknown-but-present file just gets a
        // harmless pending entry the artwork route never needs.
        if velvet_artwork::known_cached(&path).is_none() {
            let mut pending = self
                .pending_artwork
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if pending.len() >= MEMO_CAPACITY {
                pending.clear();
            }
            pending.insert(format!("{}/{sha}", variant.as_str()), url.clone());
        }
    }

    #[allow(dead_code)]
    pub(crate) fn deferred_artwork_path(
        &self,
        variant: ArtworkVariant,
        url: &str,
    ) -> Option<String> {
        self.deferred_artwork_record(variant, url)
            .map(|(path, _)| path)
    }

    /// Durably record validated `(variant, sha256) -> source_url` mappings in
    /// `brain_kv` so evicted cache files can be reconstructed after eviction
    /// or process restarts.
    pub(crate) async fn persist_artwork_sources(
        &self,
        entries: &[(ArtworkVariant, String, String)],
    ) {
        if entries.is_empty() {
            return;
        }
        let mut batch: Vec<(String, String)> = Vec::new();
        let mut seen = HashSet::new();
        {
            let persisted = self
                .artwork_sources_persisted
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for (variant, sha256, url) in entries {
                if velvet_artwork::validate_artwork_url(url).is_err() {
                    continue;
                }
                if velvet_artwork::artwork_cache_key(*variant, url) != *sha256 {
                    continue;
                }
                let kv_key = artwork_source_kv_key(*variant, sha256);
                if persisted.contains(&kv_key) || !seen.insert(kv_key.clone()) {
                    continue;
                }
                batch.push((kv_key, url.clone()));
            }
        }
        if batch.is_empty() {
            return;
        }
        match self.db.kv_set_many_if_absent(&batch).await {
            Ok(()) => {
                let mut persisted = self
                    .artwork_sources_persisted
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if persisted.len().saturating_add(batch.len()) >= MEMO_CAPACITY {
                    persisted.clear();
                }
                for (key, _) in batch {
                    persisted.insert(key);
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "failed to persist artwork source mapping");
            }
        }
    }

    /// True when the local cache file for `(variant, sha256)` is present on disk.
    pub(crate) fn artwork_file_exists(&self, variant: ArtworkVariant, sha256: &str) -> bool {
        let path = velvet_artwork::artwork_cache_path(&self.config.data_dir, variant, sha256);
        velvet_artwork::known_cached(&path).is_some() || path.is_file()
    }

    /// True when `(variant, sha256)` has a valid pending or durable source URL
    /// that can reconstruct the file on demand.
    pub(crate) async fn artwork_has_valid_source(
        &self,
        variant: ArtworkVariant,
        sha256: &str,
    ) -> bool {
        let key = format!("{}/{sha256}", variant.as_str());
        let pending_url = self
            .pending_artwork
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned();
        if let Some(url) = pending_url {
            return velvet_artwork::validate_artwork_url(&url).is_ok()
                && velvet_artwork::artwork_cache_key(variant, &url) == sha256;
        }
        let kv_key = artwork_source_kv_key(variant, sha256);
        if self
            .artwork_sources_persisted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&kv_key)
        {
            return true;
        }
        let Ok(Some(url)) = self.db.kv_get(&kv_key).await else {
            return false;
        };
        velvet_artwork::validate_artwork_url(&url).is_ok()
            && velvet_artwork::artwork_cache_key(variant, &url) == sha256
    }

    /// True when `path` is either a non-local URL or a local `/api/v1/artwork/...`
    /// path that exists on disk or has a valid reconstructable source mapping.
    pub(crate) async fn artwork_path_is_live(&self, path: &str) -> bool {
        let Some((variant, sha256)) = parse_brain_artwork_path(path) else {
            return true;
        };
        if self.artwork_file_exists(variant, sha256) {
            return true;
        }
        self.artwork_has_valid_source(variant, sha256).await
    }

    /// True when any local artwork field on `item` is missing on disk and has
    /// no valid source mapping.
    pub(crate) async fn item_has_dead_artwork(&self, item: &MediaItem) -> bool {
        for field in [
            item.poster_path.as_deref(),
            item.landscape_path.as_deref(),
            item.backdrop_path.as_deref(),
            item.clearlogo_path.as_deref(),
        ] {
            if let Some(path) = field
                && !self.artwork_path_is_live(path).await
            {
                return true;
            }
        }
        false
    }

    /// Clear any local `/api/v1/artwork/...` field on `item` that is missing on
    /// disk and has no valid reconstructable source mapping. Returns `true` if
    /// any field was cleared.
    pub(crate) async fn strip_dead_artwork_paths(&self, item: &mut MediaItem) -> bool {
        let mut stripped = false;
        for field in [
            &mut item.poster_path,
            &mut item.landscape_path,
            &mut item.backdrop_path,
            &mut item.clearlogo_path,
        ] {
            if let Some(path) = field.as_deref()
                && !self.artwork_path_is_live(path).await
            {
                *field = None;
                stripped = true;
            }
        }
        if stripped
            && item.poster_path.is_none()
            && item.backdrop_path.is_none()
            && item.landscape_path.is_none()
        {
            item.palette = AdaptivePalette::default();
        }
        stripped
    }

    /// Fetch-through for a deferred or evicted artwork path that is missing
    /// from disk, falling back to the durable `(variant, sha256) -> source_url`
    /// mapping in `brain_kv` when the volatile in-memory map does not have it.
    ///
    /// Runs the leader download in a detached task so a cancelled client
    /// connection never aborts an in-flight download for waiting followers.
    pub(crate) async fn fetch_pending_artwork(
        self: &Arc<Self>,
        variant: ArtworkVariant,
        sha256: &str,
    ) -> ArtworkFetchOutcome {
        let key = format!("{}/{sha256}", variant.as_str());
        let pending_url = self
            .pending_artwork
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned();
        let url = match pending_url {
            Some(url) => url,
            None => match self
                .db
                .kv_get(&artwork_source_kv_key(variant, sha256))
                .await
                .ok()
                .flatten()
            {
                Some(url) => url,
                None => return ArtworkFetchOutcome::Missing,
            },
        };
        if velvet_artwork::validate_artwork_url(&url).is_err() {
            return ArtworkFetchOutcome::Missing;
        }
        if velvet_artwork::artwork_cache_key(variant, &url) != sha256 {
            return ArtworkFetchOutcome::Missing;
        }
        let flight_key = format!("artwork:{key}");
        let path = velvet_artwork::artwork_cache_path(&self.config.data_dir, variant, sha256);
        match crate::anime::enter_single_flight(self, &flight_key) {
            crate::anime::SingleFlight::Leader(guard) => {
                let state = Arc::clone(self);
                let sha_owned = sha256.to_string();
                let key_owned = key;
                let path_for_task = path.clone();
                let (tx, rx) = tokio::sync::oneshot::channel();
                tokio::spawn(async move {
                    let _guard = guard;
                    velvet_artwork::forget_cached(&path_for_task);
                    let cached = state.fetch_remote_artwork(variant, Some(&url)).await;
                    if let Some(ref c) = cached {
                        state
                            .pending_artwork
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&key_owned);
                        state
                            .persist_artwork_sources(&[(variant, c.sha256.clone(), url)])
                            .await;
                    }
                    let _ = tx.send(cached);
                    drop(sha_owned);
                });
                match tokio::time::timeout(ARTWORK_FETCH_WAIT, rx).await {
                    Ok(Ok(Some(_))) => ArtworkFetchOutcome::Ready,
                    _ => {
                        if velvet_artwork::known_cached(&path).is_some() || path.is_file() {
                            ArtworkFetchOutcome::Ready
                        } else {
                            ArtworkFetchOutcome::Transient
                        }
                    }
                }
            }
            crate::anime::SingleFlight::Follower(waiter) => {
                let _ = tokio::time::timeout(ARTWORK_FETCH_WAIT, waiter).await;
                if velvet_artwork::known_cached(&path).is_some() || path.is_file() {
                    return ArtworkFetchOutcome::Ready;
                }
                ArtworkFetchOutcome::Transient
            }
        }
    }

    pub(crate) async fn cache_remote_artwork_path(
        &self,
        variant: ArtworkVariant,
        url: &str,
    ) -> Option<String> {
        let cached = self.fetch_remote_artwork(variant, Some(url)).await?;
        self.persist_artwork_sources(&[(variant, cached.sha256.clone(), url.to_string())])
            .await;
        Some(brain_artwork_path(cached.variant, &cached.sha256))
    }

    async fn fetch_remote_artwork(
        &self,
        variant: ArtworkVariant,
        source: Option<&str>,
    ) -> Option<CachedArtwork> {
        let url = source?;
        // Local brain paths (`/api/v1/artwork/...`) are already materialized.
        if !url.starts_with("https://") {
            return None;
        }
        #[cfg(test)]
        {
            let test_origin = self
                .artwork_test_origin
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(origin) = test_origin {
                return self
                    .artwork_cache
                    .fetch_with(variant, url, |parsed| async move {
                        let target = reqwest::Url::parse(&format!("{origin}{}", parsed.path()))?;
                        velvet_artwork::download_capped(
                            &self.http,
                            target,
                            velvet_artwork::MAX_ARTWORK_BYTES,
                        )
                        .await
                    })
                    .await
                    .ok();
            }
        }
        match self
            .artwork_cache
            .fetch(&self.artwork_http, variant, url)
            .await
        {
            Ok(cached) => Some(cached),
            Err(err) => {
                // A custom addon's artwork URL can carry its keys: name only the host.
                let url = reqwest::Url::parse(url).ok();
                let host = url.as_ref().and_then(|url| url.host_str());
                tracing::debug!(variant = variant.as_str(), host, error = %err, "artwork prewarm failed");
                None
            }
        }
    }

    /// Query a TMDb v3 REST path (`"/tv/123"`), authenticating with
    /// `Authorization: Bearer <token>` for v4 Read Access JWTs and `?api_key=`
    /// for v3 API keys (matching the plugin host policy).
    pub(crate) async fn tmdb_get_text(&self, path: &str, query: &[(&str, &str)]) -> Result<String> {
        self.tmdb_get_text_checked(path, query)
            .await
            .map_err(|err| anyhow!("{err}"))
    }

    pub(crate) async fn tmdb_get_text_checked(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> std::result::Result<String, TmdbFetchError> {
        let base = self
            .config
            .tmdb_api_base
            .as_deref()
            .unwrap_or("https://api.themoviedb.org/3");
        self.tmdb_get_text_from(base, path, query).await
    }

    async fn tmdb_get_text_from(
        &self,
        base_url: &str,
        path: &str,
        query: &[(&str, &str)],
    ) -> std::result::Result<String, TmdbFetchError> {
        let api_key = secret_for_slot(
            "tmdb",
            &self.secrets.read().unwrap_or_else(|e| e.into_inner()),
        )
        .map(str::to_owned)
        .ok_or(TmdbFetchError::AuthFailed)?;
        let api_key = api_key.as_str();
        let mut req = self.http.get(format!("{base_url}{path}"));
        if velvet_plugins::looks_like_jwt(api_key) {
            req = req.bearer_auth(api_key);
            if !query.is_empty() {
                req = req.query(query);
            }
        } else {
            let mut params: Vec<(&str, &str)> = Vec::with_capacity(query.len() + 1);
            params.push(("api_key", api_key));
            params.extend_from_slice(query);
            req = req.query(&params);
        }
        let response = req.send().await.map_err(|err| {
            TmdbFetchError::Transient(format!("failed to query TMDb: {}", err.without_url()))
        })?;
        let status = response.status();
        if !status.is_success() {
            return Err(match status {
                reqwest::StatusCode::TOO_MANY_REQUESTS => TmdbFetchError::RateLimited(
                    response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok()?.trim().parse().ok())
                        .map(Duration::from_secs),
                ),
                reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
                    TmdbFetchError::AuthFailed
                }
                _ => TmdbFetchError::Transient(format!("TMDb returned HTTP {status}")),
            });
        }
        response.text().await.map_err(|err| {
            TmdbFetchError::Transient(format!(
                "failed to read TMDb response: {}",
                err.without_url()
            ))
        })
    }

    pub async fn resolve_streams(
        self: &Arc<Self>,
        request: StreamResolveRequest,
    ) -> Result<StreamResolveResponse> {
        self.resolve_streams_with_bitrate(request, None).await
    }

    pub async fn resolve_streams_with_bitrate(
        self: &Arc<Self>,
        request: StreamResolveRequest,
        screen_bitrate_mbps: Option<u16>,
    ) -> Result<StreamResolveResponse> {
        self.resolve_streams_with_priority(
            request,
            screen_bitrate_mbps,
            preflight::budget::Priority::Interactive,
            season::Mode::Interactive,
        )
        .await
    }

    pub(crate) async fn resolve_streams_with_priority(
        self: &Arc<Self>,
        request: StreamResolveRequest,
        screen_bitrate_mbps: Option<u16>,
        priority: preflight::budget::Priority,
        planning: season::Mode,
    ) -> Result<StreamResolveResponse> {
        let started = Instant::now();
        let device_id: Option<String> = request
            .device_id
            .as_ref()
            .map(|id| id.chars().take(256).collect());
        let media_id: String = request.media_id.chars().take(256).collect();
        let title: String = request.title.chars().take(512).collect();
        // "4K ready" speaks for one (TV, film): only the film this resolve actually scrapes.
        let print_claim = connections::PrintClaim::for_request(&request);
        // Resolution can run inside a Watch Here task and the DB parser has
        // its own deep call tree. Bound the stack used by enclosing futures.
        let result =
            Box::pin(
                self.resolve_ranked(request, screen_bitrate_mbps, priority, planning, || {
                    std::future::ready(())
                }),
            )
            .await;
        if let (Some(claim), Some(device), Ok(response)) =
            (print_claim.as_ref(), device_id.as_deref(), result.as_ref())
            && let Some(film) = claim.verify(self).await
        {
            let ready = connections::verified_cached_4k(self, response, Some(&film)).await;
            // `started` predates the resolve: a slower, older resolve never overwrites a newer verdict.
            self.prints.record(device, claim.media_id(), ready, started);
        }
        let resolved = result.as_ref().ok();
        let selected = resolved.and_then(|r| r.auto_play.as_ref());
        let trace = ResolveTrace {
            timestamp: chrono::Utc::now(),
            media_id,
            title,
            device_id,
            elapsed_ms: started.elapsed().as_millis() as u64,
            candidate_count: resolved.map_or(0, |r| r.candidates.len()),
            cached_count: resolved.map_or(0, |r| r.candidates.iter().filter(|c| c.cached).count()),
            selected_title: selected.map(|c| c.raw_title.chars().take(512).collect()),
            selected_score: selected.map(|c| c.score),
            error: match &result {
                Err(_) => Some("Stream resolution failed".into()),
                Ok(response) if response.candidates.is_empty() => {
                    Some("No stream candidates found".into())
                }
                _ => None,
            },
        };
        let mut traces = self
            .resolve_traces
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if traces.len() == 32 {
            traces.pop_front();
        }
        traces.push_back(trace);
        result
    }

    async fn resolve_ranked<H, Hook>(
        self: &Arc<Self>,
        request: StreamResolveRequest,
        screen_bitrate_mbps: Option<u16>,
        priority: preflight::budget::Priority,
        planning: season::Mode,
        mut after_rank: H,
    ) -> Result<StreamResolveResponse>
    where
        H: FnMut() -> Hook,
        Hook: std::future::Future<Output = ()>,
    {
        let mut request = request;
        let profile = radar::play::prepare(self, &mut request).await?;
        let generation = self.plugins.provider_generation();
        // Legacy clients send default language hints even if no viewer
        // chose a language. Only saved, explicit choices are mandatory, and
        // a subtitle language only when full subtitles are on.
        let dialogue = preflight::wants_dialogue_subtitles(
            &household::load_playback_prefs(self)
                .await
                .unwrap_or_default(),
        );
        let required = profile
            .as_ref()
            .map(|p| {
                (
                    p.audio_language.is_some() && request.preferred_audio_lang == p.audio_language,
                    dialogue
                        && p.subtitle_language.is_some()
                        && request.preferred_subtitle_lang == p.subtitle_language,
                )
            })
            .unwrap_or_default();
        let mut key = prefetch::ResolveKey::from_request(&request, screen_bitrate_mbps);
        let policy = profile.as_ref().filter(|p| p.is_restricted());
        key.policy_rev = profile.as_ref().map_or(0, |p| p.policy_rev);
        key.dialogue_optional = !dialogue;
        let req_episode = parental::episode_number(request.episode, request.unit);
        let policy_id = parental::playback_id(&request.media_id, request.season, req_episode);
        let mut external = true;
        if let Some(p) = policy {
            let evidence = self
                .db
                .resolve_title_parental_evidence(&policy_id, None)
                .await?;
            anyhow::ensure!(
                parental::evaluate_title(p, &(&evidence).into()).is_ok(),
                "content blocked"
            );
            // A library exception for an unrated item never admits a torrent.
            external = parental::external_sources_allowed(p)
                && parental::evaluate_title(
                    p,
                    &parental::TitleEvidence {
                        certification: evidence.certification.as_deref(),
                        certifications: &evidence.certifications,
                        ..Default::default()
                    },
                )
                .is_ok();
        }
        let started = Instant::now();
        let media_id: String = request.media_id.chars().take(256).collect();
        let title: String = request.title.chars().take(512).collect();
        // A follower or cache hit may never gather. Start its marker before
        // reading, then retry once if numbering changes during planning.
        for _ in 0..2 {
            let mut write = self.watch.begin_candidates(&media_id);
            // Empty rankings have no season context and are never cached. Keep
            // the final gather's hydrated IDs and normalized episode for the
            // picker without repeating hydration or caching a manual choice.
            let (mut response, context, status) = self
                .prefetch
                .resolve_gathered(
                    key.clone(),
                    priority,
                    || {
                        // A leader can be sent back to gather after a mapping
                        // change. Its new rows belong to the new marker.
                        write = self.watch.begin_candidates(&media_id);
                        self.gather_streams(
                            request.clone(),
                            started,
                            screen_bitrate_mbps,
                            priority,
                            &key,
                            policy,
                            external,
                        )
                    },
                    |gathered| {
                        let brain = self.clone();
                        Box::pin(async move {
                            Ok(brain.rank_gathered(gathered, required, !dialogue).await)
                        })
                    },
                    &mut after_rank,
                )
                .await?;
            let profile = profile.as_ref().filter(|_| planning != season::Mode::Off);
            let exact = profile
                .filter(|p| p.source_matching == velvet_proto::profiles::SourceMatching::Exact)
                .map(|_| self.seasons.begin_exact(&request, &response, generation));
            let inspected = if planning != season::Mode::Off
                && let Some(context) = &context
            {
                self.seasons
                    .apply(
                        self,
                        &request,
                        context.clone(),
                        key.season_query(),
                        planning == season::Mode::Picker
                            || priority == preflight::budget::Priority::Background,
                        &mut response,
                    )
                    .await
            } else {
                Vec::new()
            };
            parts::start_at_part_one(&mut response);
            // Defects belong to the bytes, including for guests, non-default
            // cuts and browser resolves where the TV planner isn't available.
            let selected_hint = radar::play::apply(
                self,
                profile,
                &request,
                &mut response,
                context.as_deref(),
                &inspected,
                required,
            )
            .await;
            parts::limit_retries(&mut response);
            if let Some(check) = exact
                && generation == self.plugins.provider_generation()
            {
                self.seasons.remember_exact(
                    &request,
                    &response,
                    &inspected,
                    selected_hint.as_ref(),
                    generation,
                    &check,
                );
            }
            if response.candidates.is_empty()
                && planning != season::Mode::Off
                && priority == preflight::budget::Priority::Interactive
                && let Some(lookup) = status.retry
            {
                let mut retained = self.retained_adapter_candidates(&lookup).await?;
                if let Some(p) = policy {
                    self.filter_owned(p, &policy_id, &mut retained).await?;
                }
                if !retained.is_empty() {
                    response.candidates = retained;
                    response.auto_play = None;
                    response.auto_fallback_indices = Some(Vec::new());
                }
            }
            // A TV's scoped file description must never replace a browser pick.
            if (request.device_id.is_some() && response.season_plan.is_some())
                || self.watch.publish_candidates(
                    write,
                    request.season,
                    req_episode,
                    &title,
                    request.kind,
                    &response.candidates,
                )
            {
                if status.scraper_incomplete || !status.failures.is_empty() {
                    response.resolve_status = Some(if self.wan.is_offline() {
                        velvet_proto::ResolveStatus::BrainOffline
                    } else {
                        velvet_proto::ResolveStatus::Degraded
                    });
                    if response.auto_play.is_none() && external && policy.is_none() {
                        response.degraded_providers = status.failures;
                        if response.degraded_providers.is_empty() && status.scraper_incomplete {
                            response
                                .degraded_providers
                                .push(velvet_proto::ProviderIssue {
                                    provider: "scraper".into(),
                                    reason: "check_incomplete".into(),
                                    retry_after_secs: None,
                                });
                        }
                    }
                }
                return Ok(response);
            }
        }
        anyhow::bail!("episode numbering changed during resolution")
    }

    async fn filter_owned(
        &self,
        profile: &velvet_proto::profiles::Profile,
        media: &str,
        candidates: &mut Vec<StreamCandidate>,
    ) -> Result<()> {
        let mut allowed = Vec::new();
        for candidate in candidates.drain(..) {
            if self.source_allowed(profile, &candidate.id, media).await? {
                allowed.push(candidate);
            }
        }
        *candidates = allowed;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn gather_streams(
        self: &Arc<Self>,
        mut request: StreamResolveRequest,
        started: Instant,
        screen_bitrate_mbps: Option<u16>,
        priority: preflight::budget::Priority,
        resolve_key: &prefetch::ResolveKey,
        policy: Option<&velvet_proto::profiles::Profile>,
        external: bool,
    ) -> Result<GatheredResolve> {
        // Prefer authoritative hydrated/catalog original_language over any
        // client-supplied hint (e.g. a sparse History card) so a guessed
        // language never overrides TMDb/Trakt metadata.
        let request_original_language = request
            .original_language
            .as_deref()
            .and_then(subtitles::normalize_lang_code);
        let mut original_language: Option<String> = None;
        let mut movie_runtime_mins = None;
        let mut movie_genres: Vec<String> = Vec::new();

        // Reject conflicting episode vs unit coordinates before scraping or ranking.
        if let (Some(ep), Some(u)) = (request.episode, request.unit)
            && u > 0
            && u32::from(ep) != u
        {
            anyhow::bail!("conflicting episode ({ep}) and unit ({u})");
        }
        // Only honour native work_id/unit overrides for native `al:` / `work:` IDs (never
        // override multi-season legacy `anime:<tmdb>` coordinates).
        let is_native_media_id = parse_work_id(&request.media_id).is_some()
            || parse_anilist_id(&request.media_id).is_some();
        let native_work_id = if is_native_media_id {
            request
                .work_id
                .filter(|&id| id > 0)
                .or_else(|| parse_work_id(&request.media_id))
        } else {
            None
        };
        let native_anilist_id = parse_anilist_id(&request.media_id);
        let is_native_anime =
            is_native_media_id && (native_work_id.is_some() || native_anilist_id.is_some());
        normalize_unit(&mut request);

        // Scrapers (Torrentio, Comet, Torz) resolve by IMDb ID. Catalog feed items #4..20
        // don't include IMDb IDs until details are fetched, so hydrate on demand and cache.
        // Only the ids are needed here: artwork materialization for the
        // hydrated item continues in the background instead of delaying scrapes.
        // Native `al:<id>` / `work:<id>` requests without TMDb never need TMDb hydration.
        let has_scrapers = (self.plugins.builtin_scrapers_enabled()
            && self.plugins.builtin_scraper_count() > 0)
            || self.plugins.active_addon_count() > 0;
        // A file of the viewer's own servers that nobody matched, such as a home
        // video. What it is called is no one else's business.
        let own_file = request.media_id.trim_start().starts_with("adapter:");
        let scrape_enabled =
            external && has_scrapers && !own_file && !local::is_local_title(&request.media_id);
        let tmdb_for_hydrate = request
            .ids
            .tmdb
            .or_else(|| parse_tmdb_id(&request.media_id));
        if external
            && (scrape_enabled || (!own_file && !self.has_local_libraries()))
            && request
                .ids
                .imdb
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            && (!is_native_anime || tmdb_for_hydrate.is_some())
        {
            let tmdb_hint = tmdb_for_hydrate;
            if let Some(item) = self
                .hydrate_media_item_ids_first(&request.media_id, request.kind, tmdb_hint)
                .await
            {
                movie_runtime_mins = item.runtime_mins.filter(|&mins| mins > 0);
                if movie_genres.is_empty() && !item.genres.is_empty() {
                    movie_genres = item.genres.clone();
                }
                if non_blank(item.ids.imdb.as_deref()) {
                    request.ids.imdb = item.ids.imdb.clone();
                }
                if request.ids.trakt.is_none() {
                    request.ids.trakt = item.ids.trakt;
                }
                if request.year.is_none() {
                    request.year = item.year;
                }
                if original_language.is_none() {
                    original_language = item
                        .original_language
                        .as_deref()
                        .and_then(subtitles::normalize_lang_code);
                }
            }
            // Fall back to `series:` / `anime:` / `tv:` aliases in the local catalog if
            // hydration didn't supply an IMDb ID (e.g. transient TMDb error).
            if request
                .ids
                .imdb
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            {
                let (alias_imdb, alias_tmdb) =
                    self.imdb_and_tmdb_for_media(&request.media_id).await;
                if non_blank(alias_imdb.as_deref()) {
                    request.ids.imdb = alias_imdb;
                }
                if request.ids.tmdb.is_none() {
                    request.ids.tmdb = alias_tmdb;
                }
            }
            if request
                .ids
                .imdb
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
                && !is_native_anime
            {
                tracing::warn!(
                    media_id = %request.media_id,
                    tmdb_id = ?request.ids.tmdb,
                    kind = request.kind.as_str(),
                    "no IMDb id available after hydration; Stremio scrapers require tt-prefixed IMDb ids"
                );
            }
        }
        if original_language.is_none() {
            original_language = self.original_language_for_media(&request.media_id).await;
        }
        if original_language.is_none() {
            original_language = request_original_language;
        }
        if original_language.is_none() && request.kind == MediaKind::Anime {
            original_language = Some("ja".to_string());
        }

        let device = match (request.device_id.as_deref(), request.screen.as_ref()) {
            (Some(device_id), _) => match self.db.get_device(device_id).await? {
                Some(profile) => self.effective_device_profile(profile).await?,
                None => DeviceProfile::generic(device_id),
            },
            (None, Some(screen)) => {
                DeviceProfile::for_screen(screen, screen_bitrate_mbps.unwrap_or(40))
            }
            (None, None) => DeviceProfile::generic("unknown"),
        };
        let is_native_work = native_work_id.is_some() || native_anilist_id.is_some();
        let native_special = is_native_special(&request);
        let (mut scrape_season, mut scrape_episode, mut remapped_from) = if is_native_work {
            if request.kind == MediaKind::Movie {
                (None, None, None)
            } else {
                let ep = request.episode.or_else(|| {
                    request
                        .unit
                        .filter(|&u| u > 0)
                        .and_then(|u| u16::try_from(u).ok())
                });
                (ep.map(|_| if native_special { 0 } else { 1 }), ep, None)
            }
        } else {
            match (request.season, request.episode) {
                (Some(s), Some(e)) if request.kind != MediaKind::Movie && scrape_enabled => {
                    let tmdb_id = request
                        .ids
                        .tmdb
                        .or_else(|| parse_tmdb_id(&request.media_id));
                    let mapped = episode_map::resolve_episode(
                        self,
                        request.ids.imdb.as_deref(),
                        tmdb_id,
                        s,
                        e,
                    )
                    .await;
                    let orig = mapped.remapped.then_some((s, e));
                    (Some(mapped.season), Some(mapped.episode), orig)
                }
                (s, e) => (s, e, None),
            }
        };
        // Anime ids and the work-relative episode come from native `work_id` /
        // `al:<id>` first, falling back to the request's TMDb coordinates.
        let mut anime = if scrape_enabled {
            scrape_target::anime_coordinates_native(
                &self.db,
                native_work_id,
                native_anilist_id,
                request.kind,
                request
                    .ids
                    .tmdb
                    .or_else(|| parse_tmdb_id(&request.media_id)),
                request.season,
                request.episode,
                request.unit,
            )
            .await
        } else {
            scrape_target::AnimeCoordinates::default()
        };
        // Crosswalk Japanese animated movies to AniList on first resolve so SeaDex
        // curation and Nyaa run alongside Torrentio/Torz while keeping `Domain::Movie`.
        if scrape_enabled
            && request.kind == MediaKind::Movie
            && anime.anime.anilist.is_none()
            && original_language.as_deref().is_none_or(|l| l == "ja")
            && let Some(tmdb_id) = request
                .ids
                .tmdb
                .or_else(|| parse_tmdb_id(&request.media_id))
        {
            // Native work ids do not establish the current TMDb alias.
            let existing = if is_native_work {
                anime_crosswalk::tmdb_movie_work(self, tmdb_id).await
            } else {
                anime.work_id
            };
            if let Ok(Some(work_id)) = tokio::time::timeout(
                Duration::from_millis(1500),
                anime_crosswalk::link_tmdb_movie(
                    self,
                    tmdb_id,
                    existing,
                    &request.title,
                    request.year,
                    original_language.as_deref(),
                    &movie_genres,
                    false,
                    Some(resolve_key),
                ),
            )
            .await
            {
                anime = scrape_target::anime_coordinates_native(
                    &self.db,
                    Some(work_id),
                    None,
                    MediaKind::Movie,
                    None,
                    None,
                    None,
                    None,
                )
                .await;
            }
        }
        let mut inherited_audio_root = None;
        if request.audio_mode.is_none() {
            (inherited_audio_root, request.audio_mode) = crate::anime::inherited_audio_mode(
                self,
                request.kind,
                &request.media_id,
                request.work_id.or(anime.work_id),
            )
            .await;
        }
        // Episodic continuity needs the actual unit, inventory and current
        // revision. A hash alone must not grant a pin boost here.
        let active_pin =
            if let Some(wid) = anime.work_id.filter(|_| request.kind == MediaKind::Movie) {
                self.db
                    .print_pin(wid, velvet_proto::works::WatchCut::Default)
                    .await
                    .ok()
                    .map(|inv| {
                        let spec = inv.pin.spec;
                        let canon = velvet_plugins::canonical_info_hash(&spec.info_hash)
                            .unwrap_or(spec.info_hash);
                        (canon, spec.release_group)
                    })
            } else {
                None
            };
        // The TMDb id the anime coordinates came from scrapes too, even when
        // only the media id carried it.
        let mut scrape_ids = velvet_proto::ExternalIds {
            tmdb: request
                .ids
                .tmdb
                .or_else(|| parse_tmdb_id(&request.media_id)),
            ..request.ids.clone()
        };
        // A native cour linked to its TMDb show: IMDb-only scrapers (Torrentio,
        // Comet, Torz) search the show's own numbering (Frieren cour 2 E2 =
        // tt22248376 S01E30, never S01E02), while AniList / SeaDex / Nyaa keep
        // the cour-local `(anilist id, unit)` coordinates in `anime`.
        let native_unit = if is_native_work { scrape_episode } else { None };
        let mut crosswalked = false;
        if native_special && scrape_enabled {
            // S00 is show-relative. A cour's AniList unit, IMDb id or crosswalk
            // span would query the main run instead. The unit says which show,
            // and only the part that lists a special has it, as with files.
            scrape_ids = Default::default();
            if let Some(wid) = anime.work_id
                && let Some(unit) = scrape_episode
                && let Some((tmdb, number)) = self.native_special(wid, unit).await
            {
                scrape_ids.tmdb = Some(tmdb);
                scrape_ids.imdb = self.show_imdb_id(tmdb).await;
                scrape_episode = Some(number);
            }
            anime = Default::default();
        } else if is_native_work
            && request.kind != MediaKind::Movie
            && scrape_enabled
            && let Some(xw) = self
                .crosswalk_scrape_coords(anime.work_id, scrape_episode)
                .await
        {
            crosswalked = true;
            scrape_ids.tmdb = Some(xw.tmdb_id);
            if xw.imdb_id.is_some() {
                scrape_ids.imdb = xw.imdb_id;
            }
            scrape_season = Some(xw.season);
            scrape_episode = Some(xw.episode);
            remapped_from = xw.remapped_from;
        }
        // Remapped coordinates are IMDb's: TMDb ids keep the request's own,
        // and the retry (TMDb numbering) carries no IMDb id.
        let (primary, retry) = scrape_target::play_targets(
            &scrape_ids,
            if native_special {
                MediaKind::Series
            } else {
                request.kind
            },
            &request.title,
            request.year,
            (scrape_season, scrape_episode),
            remapped_from,
            &anime,
        );
        let scraped = if scrape_enabled && (!native_special || scrape_ids.tmdb.is_some()) {
            self.plugins.scrape_all_target_numbered(&primary).await
        } else {
            Default::default()
        };
        let mut scraper_incomplete = scraped.incomplete;
        let mut candidates = scraped.candidates;
        if native_special && let Some(ep) = scrape_episode {
            // Anime ranking normally tolerates differing episode labels.
            // A provider returning a regular episode for S00 is a mismatch.
            candidates.retain(|c| {
                let markers = episode_markers(c.filename.as_deref().unwrap_or(&c.raw_title));
                markers.is_empty() || markers.contains(&(0, ep))
            });
        }
        let mut scrape_hints = scraped.hints;
        // Torrents only TMDb-numbered routes found (a `tmdb:` addon pair at
        // TMDb's coordinates) are played at TMDb's numbering.
        // Every hash this scrape found is decided again: a mark from an
        // earlier scrape never outlives an IMDb-numbered find of the same
        // torrent.
        if let (Some((tmdb_s, tmdb_e)), Some(_)) = (remapped_from, primary.tmdb_episode) {
            for hash in candidates.iter().filter_map(|c| c.info_hash.as_deref()) {
                if scraped
                    .tmdb_numbered
                    .binary_search_by(|h| h.as_str().cmp(hash))
                    .is_ok()
                {
                    self.preflight
                        .note_tmdb_numbered(&request.media_id, tmdb_s, tmdb_e, hash);
                } else {
                    self.preflight
                        .forget_tmdb_numbered(&request.media_id, tmdb_s, tmdb_e, hash);
                }
            }
        }
        // Native cour plays remember the show numbering each torrent was found
        // at, so the debrid file pick uses it (a `S01E01..S01E38` pack must yield
        // S01E30 for cour 2 episode 2, never S01E02). Anime-native finds (SeaDex,
        // Nyaa) are cour-numbered first and only fall back to the show's.
        if crosswalked
            && let (Some(unit), Some(season), Some(episode)) =
                (native_unit, scrape_season, scrape_episode)
        {
            for candidate in &candidates {
                let Some(hash) = candidate.info_hash.as_deref() else {
                    continue;
                };
                let tmdb_found = scraped
                    .tmdb_numbered
                    .binary_search_by(|h| h.as_str().cmp(hash))
                    .is_ok();
                let (s, e) = if tmdb_found {
                    remapped_from.unwrap_or((season, episode))
                } else {
                    (season, episode)
                };
                let anime_native = matches!(candidate.provider.as_str(), "seadex" | "nyaa");
                self.preflight.note_native_numbering(
                    &request.media_id,
                    unit,
                    hash,
                    preflight::NativeNumbering {
                        season: s,
                        episode: e,
                        show_first: tmdb_found || !anime_native,
                    },
                );
            }
        }
        if scrape_enabled
            && candidates.is_empty()
            && let (Some((orig_s, orig_e)), Some(retry)) = (remapped_from, retry)
        {
            tracing::debug!(
                media_id = %request.media_id,
                mapped_season = scrape_season,
                mapped_episode = scrape_episode,
                orig_season = orig_s,
                orig_episode = orig_e,
                "remapped scrape returned 0 candidates; falling back to original TMDb episode"
            );
            let retried = self.plugins.scrape_all_target_numbered(&retry).await;
            scraper_incomplete |= retried.incomplete;
            candidates = retried.candidates;
            scrape_hints.extend(retried.hints);
            // Their files are numbered like TMDb: a play of them must not be
            // remapped to IMDb's coordinates.
            for hash in candidates.iter().filter_map(|c| c.info_hash.as_deref()) {
                self.preflight
                    .note_tmdb_numbered(&request.media_id, orig_s, orig_e, hash);
                if crosswalked && let Some(unit) = native_unit {
                    self.preflight.note_native_numbering(
                        &request.media_id,
                        unit,
                        hash,
                        preflight::NativeNumbering {
                            season: orig_s,
                            episode: orig_e,
                            show_first: true,
                        },
                    );
                }
            }
        }
        // Rank a disposable projection. The authoritative v2 pass below still
        // sees the original order, ownership and actual cache evidence.
        let mut preview: Vec<_> = candidates
            .iter()
            .filter(|c| c.info_hash.is_some())
            .cloned()
            .collect();
        for c in &mut preview {
            c.cached = true;
        }
        velvet_ranker::rank_candidates(&mut preview, &device);
        let eligible = preview
            .iter()
            .filter(|c| c.score > 0)
            .filter_map(|c| c.info_hash.as_deref())
            .map(preflight::normalize_hash)
            .collect();
        let hashes: Vec<String> = preview.into_iter().filter_map(|c| c.info_hash).collect();
        // Fresh `debrid_cache_state` rows answer first; only the rest reach the
        // debrid plugins, through the calling request's budget class.
        let cache = if external {
            preflight::oracle::check_cached_for(self, &hashes, priority, &eligible).await?
        } else {
            Default::default()
        };
        for candidate in &mut candidates {
            if let Some(hash) = &candidate.info_hash
                && let Some(provider) = cache.cached.get(hash)
            {
                candidate.cached = true;
                candidate.debrid_provider = Some(provider.clone());
            }
        }
        // Owned local & media-server adapter candidates go first so exact ranker ties
        // naturally prefer the household's local disk and NAS over remote torrents.
        let mut owned = Vec::new();
        match self.local_candidates(&request).await {
            Ok(local) => owned.extend(local),
            Err(error) => {
                tracing::warn!(%error, "local inventory lookup failed during stream resolve")
            }
        }
        match self.adapter_candidates(&request).await {
            Ok(adp) => owned.extend(adp),
            Err(error) => {
                tracing::warn!(%error, "adapter inventory lookup failed during stream resolve")
            }
        }
        if let Some(p) = policy {
            self.filter_owned(
                p,
                &parental::playback_id(
                    &request.media_id,
                    request.season,
                    parental::episode_number(request.episode, request.unit),
                ),
                &mut owned,
            )
            .await?;
        }
        if !owned.is_empty() {
            owned.extend(candidates);
            candidates = owned;
        }
        let duration = if candidates.is_empty() {
            (0, false)
        } else {
            match request.kind {
                MediaKind::Movie => {
                    let runtime_mins = match movie_runtime_mins {
                        Some(mins) => Some(mins),
                        None => self
                            .db
                            .get_catalog_item(&request.media_id)
                            .await
                            .ok()
                            .flatten()
                            .and_then(|item| item.runtime_mins),
                    };
                    runtime_mins
                        .filter(|&mins| mins > 0)
                        .map_or((7200, false), |mins| (u32::from(mins) * 60, true))
                }
                MediaKind::Series | MediaKind::Anime => {
                    // TMDb's own coordinates (the cached season JSON is TMDb-numbered):
                    // the pre-remap pair when Cinemeta renumbered, else the scrape pair
                    // (crosswalk-mapped for native cours).
                    let tmdb_coords = remapped_from.or(scrape_season.zip(scrape_episode));
                    let runtime = match (
                        scrape_ids.tmdb,
                        tmdb_coords.map(|c| c.0),
                        tmdb_coords.map(|c| c.1),
                    ) {
                        (Some(tmdb_id), Some(season), Some(episode)) => {
                            series::cached_episode_runtime_secs(self, tmdb_id, season, episode)
                                .await
                        }
                        _ => None,
                    };
                    match runtime {
                        Some(secs) => (secs, true),
                        None if request.kind == MediaKind::Anime => (1440, false),
                        None => (2700, false),
                    }
                }
            }
        };
        Ok(GatheredResolve {
            status: prefetch::GatherStatus {
                scraper_incomplete,
                failures: cache.failures,
                retry: candidates.is_empty().then(|| request.clone()),
            },
            request,
            started,
            device,
            candidates,
            original_language,
            duration,
            scrape_coords: (scrape_season, scrape_episode),
            scrape_hints,
            active_pin,
            inherited_audio_root,
            anime_titles: anime.titles,
        })
    }

    async fn rank_gathered(
        &self,
        gathered: &GatheredResolve,
        required: (bool, bool),
        dialogue_optional: bool,
    ) -> prefetch::Ranked {
        let (mut candidates, confirmed_movies) = if gathered.candidates.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            self.rank_with_goose_v2_signals(
                gathered.candidates.clone(),
                &gathered.request,
                &gathered.device,
                gathered.original_language.as_deref(),
                gathered.duration,
                gathered.scrape_coords,
                &gathered.scrape_hints,
                gathered.active_pin.as_ref(),
                &gathered.anime_titles,
                required,
                dialogue_optional,
            )
            .await
        };
        let split = parts::arrange(self, gathered.request.kind, &mut candidates).await;
        // Only auto-play a top pick that is instantly cached and scored positive
        // (never a CAM-only or penalized release).
        let auto_play = candidates
            .first()
            .filter(|c| c.cached && c.score > 0)
            .cloned();
        let (audio_mode, preferred_audio_lang, preferred_subtitle_lang) =
            Self::playback_languages(&gathered.request, gathered.original_language.as_deref());
        let response = StreamResolveResponse {
            resolve_status: None,
            degraded_providers: Vec::new(),
            audio_mode: Some(audio_mode.to_owned()),
            preferred_audio_lang,
            preferred_subtitle_lang,
            season_plan: None,
            episode_parts: split.copies,
            continuations: split.continuations,
            auto_fallback_indices: None,
            elapsed_ms: gathered.started.elapsed().as_millis() as u64,
            auto_play,
            candidates,
            original_language: gathered.original_language.clone(),
        };
        (
            response,
            season::Context::for_rank(gathered, required, dialogue_optional, confirmed_movies),
            gathered.status.clone(),
        )
    }

    /// Goose v2 ranking with every pre-rank signal in place: work and episode
    /// identity, language and track fit, legacy containers, stored container
    /// facts and this device model's playback outcomes. Season continuity
    /// can only break a tie inside a feasible quality tier.
    #[allow(dead_code)]
    async fn rank_with_goose_v2(
        &self,
        candidates: Vec<StreamCandidate>,
        request: &StreamResolveRequest,
        device: &DeviceProfile,
        original_language: Option<&str>,
        duration: (u32, bool),
        scrape_ep: (Option<u16>, Option<u16>),
    ) -> Vec<StreamCandidate> {
        let empty = HashMap::new();
        self.rank_with_goose_v2_signals(
            candidates,
            request,
            device,
            original_language,
            duration,
            scrape_ep,
            &empty,
            None,
            &[],
            (false, false),
            false,
        )
        .await
        .0
    }

    /// Carry the ranking decision into both TV players. In particular a
    /// dual-audio release alone cannot tell the player which track to start.
    fn playback_languages(
        request: &StreamResolveRequest,
        original_language: Option<&str>,
    ) -> (&'static str, Option<String>, Option<String>) {
        use velvet_ranker::AudioMode;
        let (room, langs) = Self::room_preferences(request, original_language, (0, false));
        let (mode, audio) = match room.audio_mode {
            AudioMode::Sub => ("sub", langs.original.clone()),
            AudioMode::Dub => ("dub", Some(langs.target_audio(request.kind).to_owned())),
            AudioMode::DualPreferred => ("dual", Some(langs.target_audio(request.kind).to_owned())),
            AudioMode::Original => ("original", langs.audio.clone().or(langs.original.clone())),
        };
        let subtitle = (request.preferred_subtitle_lang.is_some()
            || matches!(room.audio_mode, AudioMode::Sub | AudioMode::DualPreferred))
        .then_some(langs.subtitle);
        (mode, audio, subtitle)
    }

    fn room_preferences(
        request: &StreamResolveRequest,
        original_language: Option<&str>,
        (duration_secs, duration_trusted): (u32, bool),
    ) -> (velvet_ranker::RoomPrefs, preflight::TrackLanguages) {
        use velvet_ranker::{AudioMode, Domain, RoomPrefs};
        let kind = request.kind;
        let normalize = |raw: Option<&str>| raw.and_then(subtitles::normalize_lang_code);
        let subtitle_lang = normalize(request.preferred_subtitle_lang.as_deref())
            .unwrap_or_else(|| "en".to_string());
        let audio_lang = normalize(request.preferred_audio_lang.as_deref());
        let native_lang = normalize(original_language);
        let audio_mode = match request
            .audio_mode
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("sub") => AudioMode::Sub,
            Some("dub") => AudioMode::Dub,
            Some("dual" | "dual_preferred") => AudioMode::DualPreferred,
            Some("original") => AudioMode::Original,
            _ => match kind {
                MediaKind::Anime if audio_lang.is_some() && audio_lang != native_lang => {
                    AudioMode::Dub
                }
                MediaKind::Anime => AudioMode::Sub,
                _ => AudioMode::Original,
            },
        };
        let room = RoomPrefs {
            domain: match kind {
                MediaKind::Movie => Domain::Movie,
                MediaKind::Series => Domain::Tv,
                MediaKind::Anime => Domain::Anime,
            },
            audio_mode,
            duration_secs,
            duration_trusted,
        };
        let langs = preflight::TrackLanguages {
            subtitle: subtitle_lang,
            audio: audio_lang,
            original: native_lang,
        };

        (room, langs)
    }

    #[allow(clippy::too_many_arguments)]
    async fn rank_with_goose_v2_signals(
        &self,
        mut candidates: Vec<StreamCandidate>,
        request: &StreamResolveRequest,
        device: &DeviceProfile,
        original_language: Option<&str>,
        (duration_secs, duration_trusted): (u32, bool),
        (scrape_season, scrape_episode): (Option<u16>, Option<u16>),
        scrape_hints: &HashMap<String, velvet_plugins::ScrapeHints>,
        active_pin: Option<&(String, Option<String>)>,
        anime_titles: &[String],
        (require_audio, require_subtitles): (bool, bool),
        // The same reading of `Default subtitles` as the cache key. Never read
        // it again here: a change made meanwhile belongs to the next resolve.
        dialogue_optional: bool,
    ) -> (Vec<StreamCandidate>, Vec<usize>) {
        use velvet_ranker::{CandidateSignals, CurationTier, IdentityTier, OutcomeSignal};
        let kind = request.kind;
        // A wrestling show or event is matched date-first (see
        // `wrestling::WrestlingTarget::identity`); local reads only.
        let wrestling_target = wrestling::target_for_request(self, request).await;
        let mut exact_movie = false;
        if kind == MediaKind::Movie && wrestling_target.is_none() {
            let wanted = significant_title_tokens(&request.title);
            let alt_wanted: Vec<Vec<String>> = anime_titles
                .iter()
                .map(|t| significant_title_tokens(t))
                .filter(|toks| !toks.is_empty())
                .collect();
            let has_curated_hint = |c: &StreamCandidate| {
                c.info_hash
                    .as_deref()
                    .and_then(velvet_plugins::canonical_info_hash)
                    .and_then(|h| scrape_hints.get(&h))
                    .is_some_and(|h| h.curation.is_some())
            };
            let mask: Vec<bool> = candidates
                .iter()
                .map(|c| {
                    movie_candidate_matches_tokens(
                        &wanted,
                        request.year,
                        &c.raw_title,
                        c.filename.as_deref(),
                    ) || alt_wanted.iter().any(|alt| {
                        movie_candidate_matches_tokens(
                            alt,
                            request.year,
                            &c.raw_title,
                            c.filename.as_deref(),
                        )
                    }) || has_curated_hint(c)
                })
                .collect();
            if mask.iter().any(|&keep| keep) {
                let mut keep = mask.into_iter();
                candidates.retain(|c| {
                    keep.next().unwrap_or(false)
                        || local::is_candidate(c)
                        || adapters::is_candidate(c)
                });
                exact_movie = !wanted.is_empty();
            }
            merge_single_file_movie_duplicates(&mut candidates);
        }

        let (room, langs) = Self::room_preferences(
            request,
            original_language,
            (duration_secs, duration_trusted),
        );
        let subtitle_lang = langs.subtitle.clone();
        let audio_lang = langs.audio.clone();
        let native_lang = langs.original.clone();
        let normalize = |raw: Option<&str>| raw.and_then(subtitles::normalize_lang_code);
        // The foreign-only test keeps the legacy refinement's language choice.
        let wanted_lang = normalize(
            request
                .preferred_subtitle_lang
                .as_deref()
                .or(request.preferred_audio_lang.as_deref()),
        )
        .unwrap_or_else(|| "en".to_string());
        let keys: Vec<Vec<(String, i64)>> =
            candidates.iter().map(|c| fact_keys(c, request)).collect();
        let unique: Vec<(String, i64)> = keys
            .iter()
            .flatten()
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let (facts, outcomes) = if unique.is_empty() {
            Default::default()
        } else if device.model.is_empty() {
            let facts = self.db.release_facts(&unique).await.unwrap_or_else(|err| {
                tracing::warn!(error = %err, "release facts lookup failed; ranking from names");
                HashMap::new()
            });
            (facts, HashMap::new())
        } else {
            let (facts_res, outcomes_res) = tokio::join!(
                self.db.release_facts(&unique),
                self.db.release_outcomes(&device.model, &unique),
            );
            let facts = facts_res.unwrap_or_else(|err| {
                tracing::warn!(error = %err, "release facts lookup failed; ranking from names");
                HashMap::new()
            });
            let outcomes = outcomes_res.unwrap_or_else(|err| {
                tracing::warn!(error = %err, "release outcome lookup failed");
                HashMap::new()
            });
            (facts, outcomes)
        };

        let mut local_subs = HashMap::new();
        for candidate in candidates.iter().filter(|c| local::is_candidate(c)) {
            if let Some(id) = local::file_id(&candidate.id)
                && let Ok(sidecars) = self.db.local_sidecars(id).await
            {
                let styled = sidecars
                    .iter()
                    .filter(|s| !s.forced && s.lang.as_deref() == Some(&subtitle_lang))
                    .map(|s| matches!(s.format.as_str(), "ass" | "ssa"))
                    .max();
                if let Some(styled) = styled {
                    local_subs.insert(candidate.id.as_str(), styled);
                }
            }
        }

        let title_tokens: HashSet<String> = release_tokens(&request.title).collect();
        let wanted_episodes = wanted_episodes(request, scrape_season.zip(scrape_episode));
        let mut confirmed = HashSet::new();
        let signals: Vec<CandidateSignals> = candidates
            .iter()
            .zip(&keys)
            .map(|(c, key)| {
                let is_local = local::is_candidate(c);
                let adapter_meta = adapters::variant_uid_from_candidate_id(&c.id)
                    .and_then(adapters::adapter_id_from_uid)
                    .and_then(|aid| self.adapters.provenance_label(aid));
                let is_adapter = adapter_meta.is_some();
                let is_owned = is_local || is_adapter;
                let (source_label, prefer_tie) = match adapter_meta {
                    Some((label, is_lan)) => (Some(label), is_lan),
                    None => (None, is_local),
                };
                let identity = match kind {
                    _ if is_owned => IdentityTier::Exact,
                    MediaKind::Movie => match wrestling_target
                        .as_ref()
                        .and_then(|w| w.identity(&c.raw_title, c.filename.as_deref()))
                    {
                        Some(tier) => tier,
                        None if exact_movie => IdentityTier::Exact,
                        None => IdentityTier::Plausible,
                    },
                    _ => episode_identity(
                        &c.raw_title,
                        c.filename.as_deref(),
                        &wanted_episodes,
                        kind,
                        wrestling_target.as_ref(),
                    ),
                };
                let foreign = is_foreign_only_release(
                    &c.raw_title,
                    c.filename.as_deref(),
                    kind,
                    &wanted_lang,
                    audio_lang.as_deref(),
                    native_lang.as_deref(),
                    &title_tokens,
                );
                let canon_hash = c.info_hash.as_deref().and_then(|h| {
                    local::local_uid(h)
                        .map(str::to_owned)
                        .or_else(|| velvet_plugins::canonical_info_hash(h))
                });
                let hint = canon_hash.as_deref().and_then(|h| scrape_hints.get(h));
                let fact = key.iter().find_map(|k| facts.get(k).map(|row| (k.1, row)));
                let (truth, verified_lang, fact_is_specific) = match fact {
                    Some((k, row)) => {
                        let size_specific = k != -1 || kind == MediaKind::Movie;
                        let lang_specific = k != -1
                            || is_owned
                            || hint.is_some_and(|h| h.size_is_file_for(c.file_idx));
                        let (mut truth, mut vlang) = preflight::truth_and_language_from_facts(
                            row,
                            &langs,
                            kind,
                            size_specific,
                        );
                        if let Some(&styled) = local_subs.get(c.id.as_str()) {
                            truth.has_target_sub = true;
                            truth.has_styled_sub |= styled;
                            vlang.has_target_sub = true;
                        }
                        (Some(truth), Some(vlang), lang_specific)
                    }
                    None => (None, None, false),
                };
                // Retain the per-file proof before sorting, including the
                // sidecar the ranker just verified. The legacy movie filter
                // keeps plausible rows when no title matched, and a generic
                // -1 probe cannot certify any particular indexed file.
                if kind == MediaKind::Movie
                    && identity == IdentityTier::Exact
                    && let Some((idx, row)) = fact
                    && idx >= 0
                    && Some(idx) == c.file_idx.map(i64::from)
                    && c.size_bytes != 0
                    && row.size_bytes == i64::try_from(c.size_bytes).ok()
                    && let (Some(truth), Some(tracks)) = (&truth, verified_lang)
                    && season::measured_picture(truth)
                    && truth.audio_codec_mask != 0
                    && let suited = season::TrackFit::new(
                        tracks,
                        &langs,
                        room.audio_mode,
                        truth,
                        (require_audio, require_subtitles),
                        dialogue_optional,
                    )
                    && suited.fits
                    && suited.complete
                    && radar::play::movie_identity(request, c, anime_titles)
                {
                    confirmed.insert(c.id.clone());
                }
                // The Print's bitrate: the container's own size over its own duration.
                let measured_kbps = fact.and_then(|(_, row)| {
                    let bytes = u64::try_from(row.size_bytes?).ok()?;
                    let ms = u64::try_from(row.duration_ms?)
                        .ok()
                        .filter(|ms| *ms >= 60_000)?;
                    u32::try_from(bytes.saturating_mul(8) / ms).ok()
                });
                let outcome = key.iter().find_map(|k| outcomes.get(k)).map_or_else(
                    OutcomeSignal::default,
                    |row| OutcomeSignal {
                        plays_ok: u32::try_from(row.plays_ok).unwrap_or(0),
                        decoder_fails: u32::try_from(row.decoder_fails).unwrap_or(0),
                        heavy_drops: row.avg_drops_pmin.is_some_and(|d| d > 30.0),
                    },
                );
                let viewer_understands_original =
                    native_lang.is_none() || native_lang.as_deref() == Some(subtitle_lang.as_str());
                let (lang_fit, lang_unfit) = match verified_lang {
                    Some(vl) => match kind {
                        MediaKind::Anime => {
                            let ok = truth
                                .as_ref()
                                .is_some_and(|t| t.has_target_sub || t.has_target_audio);
                            let verified_foreign_only = vl.complete
                                && !vl.has_understood_audio
                                && !vl.has_original_audio
                                && !vl.has_target_sub;
                            if ok {
                                (3, false)
                            } else if verified_foreign_only {
                                (0, !is_owned && fact_is_specific)
                            } else if foreign {
                                (0, false)
                            } else {
                                (2, false)
                            }
                        }
                        MediaKind::Movie | MediaKind::Series => {
                            let verified_ideal = if audio_lang.is_some() {
                                vl.has_preferred_audio
                            } else if viewer_understands_original {
                                vl.has_understood_audio || vl.has_original_audio
                            } else {
                                vl.has_original_audio && vl.has_target_sub
                            };
                            let verified_foreign_only = vl.complete
                                && !vl.has_understood_audio
                                && !vl.has_original_audio
                                && !vl.has_target_sub;
                            let verified_original_missing_sub = vl.complete
                                && !viewer_understands_original
                                && audio_lang.is_none()
                                && vl.has_original_audio
                                && !vl.has_understood_audio
                                && !vl.has_target_sub;
                            if verified_ideal {
                                (3, false)
                            } else if verified_foreign_only {
                                (0, !is_owned && fact_is_specific)
                            } else if verified_original_missing_sub {
                                (1, false)
                            } else if vl.has_understood_audio || vl.has_target_sub {
                                (2, false)
                            } else if foreign {
                                (0, false)
                            } else {
                                (2, false)
                            }
                        }
                    },
                    None => (if foreign { 0 } else { 2 }, false),
                };
                let lang_unfit = lang_unfit
                    || (fact_is_specific
                        && verified_lang
                            .zip(truth.as_ref())
                            .is_some_and(|(mut vl, facts)| {
                                vl.has_target_sub |= dialogue_optional;
                                vl.conflicts(
                                    &langs,
                                    room.audio_mode,
                                    facts.has_target_audio,
                                    (require_audio, require_subtitles),
                                    kind == MediaKind::Anime && request.audio_mode.is_some(),
                                )
                            }));
                let dialogue_optional = dialogue_optional
                    && verified_lang.is_none_or(|vl| {
                        !vl.audio_complete || vl.has_original_audio || vl.has_understood_audio
                    });
                let curation = match hint.and_then(|h| h.curation.as_deref()) {
                    Some("best") => CurationTier::Best,
                    Some("alt") => CurationTier::Alt,
                    _ => CurationTier::None,
                };
                let pin_lineage_match = active_pin.is_some_and(|(pin_hash, pin_group)| {
                    canon_hash.as_deref() == Some(pin_hash.as_str())
                        || match (pin_group.as_deref(), c.release_group.as_deref()) {
                            (Some(pg), Some(cg)) => pg.eq_ignore_ascii_case(cg),
                            _ => false,
                        }
                });
                let size_trusted = c.size_bytes > 0
                    && (is_owned
                        || hint.is_some_and(|h| h.size_is_file_for(c.file_idx))
                        || kind == MediaKind::Movie
                        || (c.file_idx.is_some()
                            && episode_markers(c.filename.as_deref().unwrap_or(&c.raw_title))
                                .len()
                                <= 1));
                CandidateSignals {
                    is_local,
                    source_label,
                    prefer_tie,
                    identity,
                    // Verified tracks outrank the release-name language guess.
                    lang_fit,
                    lang_unfit,
                    dialogue_optional,
                    suspected_upscale: false,
                    curation,
                    pin_lineage_match,
                    legacy_container: is_legacy_release(&c.raw_title, c.filename.as_deref()),
                    avi_container: is_avi_release(&c.raw_title, c.filename.as_deref()),
                    // A series size describes one file only with an explicit index
                    // and a single-episode name; packs never vouch for a bitrate.
                    size_trusted,
                    outcome,
                    truth,
                    measured_kbps,
                }
            })
            .collect();
        velvet_ranker::rank_candidates_v2_for_profile(&mut candidates, device, &room, &signals);
        // On LAN phone resolves, clarify over-link vetoes so Choose Source doesn't blame
        // the home network ("Too heavy for this connection") when the cap is phone-sized.
        if request.device_id.is_none()
            && request.screen.as_ref().and_then(|s| s.form) == Some(velvet_proto::ScreenForm::Phone)
            && device.max_bitrate_mbps >= 15
        {
            for c in &mut candidates {
                if c.veto == velvet_ranker::VETO_OVER_LINK
                    && c.veto_line.as_deref() == Some("Too heavy for this connection")
                {
                    c.veto_line = Some("Heavier than this phone needs".into());
                }
            }
        }
        // A duplicated stream ID cannot transfer a proof between files.
        let mut seen = HashSet::new();
        if !confirmed.is_empty() {
            for c in &candidates {
                if !seen.insert(c.id.as_str()) {
                    confirmed.remove(&c.id);
                }
            }
        }
        let confirmed_movies = candidates
            .iter()
            .enumerate()
            .filter_map(|(i, c)| confirmed.contains(&c.id).then_some(i))
            .collect();
        (candidates, confirmed_movies)
    }

    /// Search external online subtitles for a playing title: OpenSubtitles
    /// (resolving the IMDb id from the local catalog / TMDb if the caller only
    /// passed a TMDb id, and remapping TMDb multi-season anime coordinates to
    /// Cinemeta/IMDb numbering) and, in parallel, every custom addon that
    /// offers subtitles for one of the title's ids (anime ids from Foundation
    /// 1, so addons work without an IMDb id). The two fail independently.
    pub async fn search_subtitles(
        self: &Arc<Self>,
        request: SubtitleSearchRequest,
    ) -> Result<SubtitleSearchResponse> {
        self.search_subtitles_for_peer(request, None).await
    }

    pub async fn search_subtitles_for_peer(
        self: &Arc<Self>,
        request: SubtitleSearchRequest,
        peer: subsync::Peer,
    ) -> Result<SubtitleSearchResponse> {
        let started = Instant::now();
        if let Some(uid) = request.info_hash.as_deref().and_then(local::local_uid) {
            let tracks = self.local_subtitle_tracks(uid, &request.languages).await?;
            if !tracks.is_empty() {
                return Ok(SubtitleSearchResponse {
                    subtitles: tracks,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                });
            }
        }
        let mut imdb = request
            .imdb_id
            .as_deref()
            .map(str::trim)
            .filter(|s| s.starts_with("tt"))
            .map(str::to_string);

        if imdb.is_none()
            && let Some(tmdb_id) = request.tmdb_id
        {
            let media_id = format!("{}:{tmdb_id}", request.kind.as_str());
            if let Some(item) = self
                .hydrate_media_item_ids_first(&media_id, request.kind, Some(tmdb_id))
                .await
                && let Some(found) = item
                    .ids
                    .imdb
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| s.starts_with("tt"))
            {
                imdb = Some(found.to_string());
            }
        }

        // Cinemeta/IMDb coordinates for OpenSubtitles and `tt` ids.
        let remapped = match (imdb.as_deref(), request.season, request.episode) {
            (Some(imdb_id), Some(s), Some(e)) if request.kind != MediaKind::Movie => {
                let mapped =
                    episode_map::resolve_episode(self, Some(imdb_id), request.tmdb_id, s, e).await;
                mapped.remapped.then_some((mapped.season, mapped.episode))
            }
            _ => None,
        };

        let opensubtitles = async {
            let Some(imdb_id) = imdb.as_deref() else {
                return Ok(Vec::new());
            };
            let hint = if request
                .info_hash
                .as_deref()
                .is_some_and(|h| local::is_local_identity(h) || h.starts_with("adp:"))
            {
                subtitles::VideoHint::default()
            } else {
                self.subtitle_hint(&request, peer).await
            };
            if let Some((season, episode)) = remapped {
                let mut mapped_req = request.clone();
                mapped_req.season = Some(season);
                mapped_req.episode = Some(episode);
                let resp = self
                    .subtitles
                    .search_with_hint(&mapped_req, imdb_id, &hint)
                    .await?;
                if !resp.subtitles.is_empty() {
                    return Ok(resp.subtitles);
                }
            }
            self.subtitles
                .search_with_hint(&request, imdb_id, &hint)
                .await
                .map(|resp| resp.subtitles)
        };
        let addons = async {
            if self.plugins.active_addon_count() == 0 {
                return Vec::new();
            }
            let anime = scrape_target::anime_coordinates(
                &self.db,
                request.kind,
                request.tmdb_id,
                request.season,
                request.episode,
            )
            .await;
            let ids = velvet_proto::ExternalIds {
                tmdb: request.tmdb_id,
                imdb: imdb.clone(),
                trakt: None,
            };
            let (season, episode) = remapped.map_or((request.season, request.episode), |(s, e)| {
                (Some(s), Some(e))
            });
            // `tmdb:` ids keep TMDb's own numbering when `tt` ids were remapped.
            let tmdb_episode = remapped.and(request.season.zip(request.episode));
            let target = scrape_target::target(
                &ids,
                request.kind,
                "",
                None,
                season,
                episode,
                tmdb_episode,
                &anime,
            );
            self.subtitles
                .search_addons(&self.plugins, &target, &request.languages)
                .await
        };
        let (opensubtitles, addons): (Result<Vec<velvet_proto::ExternalSubtitle>>, _) =
            tokio::join!(opensubtitles, addons);
        Ok(SubtitleSearchResponse {
            subtitles: subtitles::combine_results(opensubtitles, addons, &request.languages)?,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// Lease Cue-Clock auto-sync (`docs/SUBTITLES.md`) for the online subtitles
    /// that were not timed to this exact file, when the viewer's own LAN play
    /// left a stream to read the file's `Cues` from. Stored facts can rule the
    /// file out first (not Matroska, or verified to carry no `Cues`). The
    /// caller has checked that the request comes from a direct LAN peer.
    pub async fn lease_subtitle_sync(
        &self,
        request: &SubtitleSearchRequest,
        subtitles: &mut [velvet_proto::ExternalSubtitle],
        peer: subsync::Peer,
    ) {
        if subtitles.iter().all(|s| s.hash_match || s.forced) {
            return;
        }
        // The play on screen is the freshest one this TV made under any of the request's keys:
        // an older play filed under the episode key never lends its stream (or its clock) to a
        // source switch on the same episode.
        let Some(key) = self
            .subsync
            .freshest_stream_key(self.subtitle_keys(request), peer)
        else {
            return;
        };
        // Legacy clients without a playback id can only consume synchronous Cue-Clock.
        if !preflight::is_episode_key(key.1)
            && let Ok(rows) = self.db.release_facts(std::slice::from_ref(&key)).await
            && let Some(row) = rows.get(&key)
            && (row.container != preflight::model::Container::Mkv.as_str()
                || row.has_cues == preflight::CuesState::Absent.as_db())
        {
            return;
        }
        for sub in subtitles.iter_mut().filter(|s| !s.hash_match && !s.forced) {
            let Some(file) = sub.url.strip_prefix("/api/v1/subtitles/file/") else {
                continue;
            };
            let language = subtitles::normalize_lang_code(&sub.language)
                .unwrap_or_else(|| sub.language.clone());
            sub.sync_id = self.subsync.issue(
                &key.0,
                key.1,
                peer,
                subsync::LeasedSubtitle {
                    file: file.to_string(),
                    language,
                    hearing_impaired: sub.hearing_impaired,
                },
            );
        }
    }

    /// The keys a play may have stored facts under: the explicit index, the
    /// episode key (an unconfirmed pack index), then the served filename.
    fn subtitle_keys(&self, request: &SubtitleSearchRequest) -> Vec<(String, i64)> {
        let mut keys: Vec<(String, i64)> = Vec::new();
        if let Some(hash) = request
            .info_hash
            .as_deref()
            .map(preflight::normalize_hash)
            .filter(|h| velvet_plugins::is_valid_info_hash(h))
        {
            let explicit = preflight::file_key(
                request.kind,
                request.file_idx,
                request.season,
                request.episode,
            );
            keys.push((hash.clone(), explicit));
            let episode = preflight::file_key(request.kind, None, request.season, request.episode);
            if request.kind != MediaKind::Movie
                && request.file_idx.is_some()
                && episode != -1
                && episode != explicit
            {
                keys.push((hash, episode));
            }
        }
        // The served filename may only stand in for the same torrent.
        let explicit_hash = keys.first().map(|(hash, _)| hash.clone());
        if let Some(known) = request
            .filename
            .as_deref()
            .and_then(|name| self.preflight.release_for_filename(name))
            && !keys.contains(&known)
            && explicit_hash.as_ref().is_none_or(|hash| hash == &known.0)
        {
            keys.push(known);
        }
        keys
    }

    /// Byte truth for the playing file (by its confirmed file index or single-file movie
    /// release key), for hash-matched subtitles. Synthetic per-episode keys are excluded
    /// because multiple unconfirmed files in a series/anime torrent can share one key.
    async fn subtitle_hint(
        &self,
        request: &SubtitleSearchRequest,
        peer: subsync::Peer,
    ) -> subtitles::VideoHint {
        let keys = self.subtitle_keys(request);
        if keys.is_empty() {
            return subtitles::VideoHint::default();
        }
        // When this TV has a fresh remembered play among the candidate keys, use ONLY
        // that active play's stored facts (and never a synthetic per-episode key, which
        // can collide across files in the same series/anime torrent even across restarts).
        let active = peer.and_then(|_| self.subsync.freshest_stream_key(keys.clone(), peer));
        let fact_keys: Vec<(String, i64)> = match active {
            Some(ref key) if !preflight::is_episode_key(key.1) => vec![key.clone()],
            Some(_) => return subtitles::VideoHint::default(),
            None => keys
                .into_iter()
                .filter(|key| !preflight::is_episode_key(key.1))
                .collect(),
        };
        if fact_keys.is_empty() {
            return subtitles::VideoHint::default();
        }
        let mut row = self
            .db
            .release_facts(&fact_keys)
            .await
            .ok()
            .and_then(|rows| fact_keys.iter().find_map(|key| rows.get(key).cloned()));
        if row
            .as_ref()
            .is_none_or(|r| r.os_file_hash.is_none() || r.fps_num.is_none())
            && self
                .preflight
                .wait_for_probe(&fact_keys, Duration::from_millis(1500))
                .await
            && let Ok(rows) = self.db.release_facts(&fact_keys).await
            && let Some(fresh) = fact_keys.iter().find_map(|key| rows.get(key).cloned())
        {
            row = Some(fresh);
        }
        let Some(row) = row else {
            return subtitles::VideoHint::default();
        };
        let fps_milli = match (row.fps_num, row.fps_den) {
            (Some(num), Some(den)) if num > 0 && den > 0 => {
                u32::try_from((num * 1000 + den / 2) / den).ok()
            }
            _ => None,
        };
        subtitles::VideoHint {
            os_hash: row.os_file_hash.clone(),
            size_bytes: row.size_bytes.and_then(|s| u64::try_from(s).ok()),
            fps_milli,
        }
    }

    /// TMDb / IMDb scrape coordinates of a native cour unit through its
    /// crosswalk span (one span per TMDb season for long runners), remapped to
    /// IMDb numbering when Cinemeta disagrees with TMDb. `None` when the work
    /// isn't linked or the unit falls outside every span.
    pub(crate) async fn crosswalk_scrape_coords(
        self: &Arc<Self>,
        work_id: Option<i64>,
        unit: Option<u16>,
    ) -> Option<CrosswalkCoords> {
        let unit = u32::from(unit.filter(|&u| u > 0)?);
        let links = anime_crosswalk::tmdb_links_for_work(self, work_id?).await;
        let (tmdb_id, season, episode) = anime_crosswalk::unit_in_links(&links, unit)?;
        let episode = u16::try_from(episode).ok()?;
        let imdb_id = self.show_imdb_id(tmdb_id).await;
        let mapped =
            episode_map::resolve_episode(self, imdb_id.as_deref(), Some(tmdb_id), season, episode)
                .await;
        Some(CrosswalkCoords {
            tmdb_id,
            imdb_id,
            season: mapped.season,
            episode: mapped.episode,
            remapped_from: mapped.remapped.then_some((season, episode)),
        })
    }

    /// The IMDb id of a TMDb show's own catalog row (`anime:<tmdb>`), never the
    /// native one.
    async fn show_imdb_id(self: &Arc<Self>, tmdb: u64) -> Option<String> {
        let show = format!("anime:{tmdb}");
        let known = self.imdb_and_tmdb_for_media(&show).await.0;
        if known.is_some() || !self.has_secret("tmdb") {
            return known;
        }
        self.hydrate_media_item_ids_first(&show, MediaKind::Anime, Some(tmdb))
            .await
            .and_then(|item| item.ids.imdb)
            .filter(|i| !i.trim().is_empty())
    }

    /// The TMDb show and its Season 0 number of a special this work lists.
    async fn native_special(&self, work_id: i64, unit: u16) -> Option<(u64, u16)> {
        let work = self.db.get_work(work_id).await.ok()??;
        let ask = anime_numbering::WorkNumbering::load(self, &work)
            .await
            .ok()?
            .special_ask(u32::from(unit))?;
        Some((u64::try_from(ask.tmdb?).ok()?, ask.episode))
    }

    /// The `SxxEyy` a torrent has a native special under.
    pub(crate) async fn native_special_coords(
        &self,
        media_id: &str,
        unit: u16,
    ) -> Option<(u16, u16)> {
        let work = self.resolve_native_work_id(media_id).await?;
        Some((0, self.native_special(work, unit).await?.1))
    }

    /// The linked show's `(primary, tmdb_span_fallback)` coordinates for a
    /// native `al:` / `work:` media unit: `primary` is IMDb-remapped when
    /// Cinemeta renumbers the show (`S02E05`), and `tmdb_span_fallback` carries
    /// the original TMDb span (`Some((1, 30))`) so a TMDb-numbered pack is
    /// still tried before falling back to cour-local `S01E<unit>`.
    pub(crate) async fn native_show_coords(
        self: &Arc<Self>,
        media_id: &str,
        unit: u16,
    ) -> Option<((u16, u16), Option<(u16, u16)>)> {
        let work_id = match parse_work_id(media_id) {
            Some(wid) => wid,
            None => match self
                .db
                .scrape_resolve_work(
                    "anilist",
                    "anime",
                    &parse_anilist_id(media_id)?.to_string(),
                    None,
                )
                .await
            {
                Ok(Some(velvet_db::Resolution::Resolved(r))) => r.work_id,
                _ => return None,
            },
        };
        let xw = self
            .crosswalk_scrape_coords(Some(work_id), Some(unit))
            .await?;
        Some(((xw.season, xw.episode), xw.remapped_from))
    }

    /// Resolves cached `(imdb_id, tmdb_id)` for a `media_id` (checking `series:`/`anime:` aliases
    /// and Foundation 1 `work:`/`al:` confirmed aliases).
    pub(crate) async fn imdb_and_tmdb_for_media(
        &self,
        media_id: &str,
    ) -> (Option<String>, Option<u64>) {
        if let Some((_, imdb)) = imdb::parse_media_id(media_id) {
            let known = imdb::known_media_id(self, media_id).await;
            return (
                Some(imdb.to_owned()),
                known.as_deref().and_then(parse_tmdb_id),
            );
        }
        let tmdb_from_id = parse_tmdb_id(media_id);
        let mut lookup_ids = vec![media_id.to_owned()];
        if let Some(rest) = media_id.strip_prefix("anime:") {
            lookup_ids.push(format!("series:{rest}"));
        } else if let Some(rest) = media_id.strip_prefix("series:") {
            lookup_ids.push(format!("anime:{rest}"));
        } else if let Some(rest) = media_id.strip_prefix("tv:") {
            lookup_ids.push(format!("series:{rest}"));
            lookup_ids.push(format!("anime:{rest}"));
        }
        // Scan every alias for an IMDb id before settling for a TMDb-only row:
        // the item's own row may exist unhydrated while its `anime:`/`series:`
        // alias already carries the IMDb id scrapers need.
        let mut first_tmdb = None;
        for id in &lookup_ids {
            if let Ok(Some(item)) = self.db.get_catalog_item(id).await {
                if let Some(imdb) = item.ids.imdb.filter(|s| !s.trim().is_empty()) {
                    return (Some(imdb), item.ids.tmdb.or(tmdb_from_id));
                }
                first_tmdb = first_tmdb.or(item.ids.tmdb);
            }
        }
        // Native anime/work ids (`al:<id>`, `work:<id>`) store their TMDb/IMDb links on
        // Foundation 1's `entity_aliases` rather than on `catalog_items["al:..."]`.
        if let Some(work_id) = self.resolve_native_work_id(media_id).await {
            if let Ok(Some(work)) = self.db.get_work(work_id).await
                && work.domain == velvet_proto::works::WorkDomain::Wrestling
                && !self.wrestling_enabled()
            {
                return (None, None);
            }
            let aliases = self
                .db
                .scrape_aliases_for_work(work_id)
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            let confirmed = || {
                aliases
                    .iter()
                    .filter(|a| a.state == velvet_proto::works::AliasState::Confirmed)
            };
            let mut imdb_ids: Vec<&str> = confirmed()
                .filter(|a| a.namespace == "imdb" && a.external_id.starts_with("tt"))
                .map(|a| a.external_id.as_str())
                .collect();
            imdb_ids.sort_unstable();
            imdb_ids.dedup();
            let mut tmdb_ids: Vec<(u64, bool)> = confirmed()
                .filter(|a| a.namespace == "tmdb")
                .filter_map(|a| {
                    a.external_id
                        .parse::<u64>()
                        .ok()
                        .map(|id| (id, a.entity_kind == "movie"))
                })
                .collect();
            tmdb_ids.sort_unstable();
            tmdb_ids.dedup();

            let unique_tmdb = (tmdb_ids.len() == 1).then(|| tmdb_ids[0]);
            let unique_imdb = (imdb_ids.len() == 1).then(|| imdb_ids[0].to_string());
            let tmdb = unique_tmdb
                .map(|(id, _)| id)
                .or(first_tmdb)
                .or(tmdb_from_id);
            if let Some(imdb) = unique_imdb {
                return (Some(imdb), tmdb);
            }
            if let Some((tid, is_movie)) = unique_tmdb
                && let Some(imdb) = self.catalog_imdb_for_tmdb(tid, is_movie).await
            {
                return (Some(imdb), Some(tid));
            }
            return (None, tmdb);
        }
        (None, first_tmdb.or(tmdb_from_id))
    }

    async fn catalog_imdb_for_tmdb(&self, tid: u64, is_movie: bool) -> Option<String> {
        let keys: Vec<String> = if is_movie {
            vec![format!("movie:{tid}")]
        } else {
            vec![format!("anime:{tid}"), format!("series:{tid}")]
        };
        for key in keys {
            if let Ok(Some(item)) = self.db.get_catalog_item(&key).await
                && let Some(imdb) = item.ids.imdb.filter(|s| !s.trim().is_empty())
            {
                return Some(imdb);
            }
        }
        None
    }

    async fn resolve_native_work_id(&self, media_id: &str) -> Option<i64> {
        if let Some(work_id) = parse_work_id(media_id) {
            return Some(work_id);
        }
        if let Some(anilist_id) = parse_anilist_id(media_id) {
            return self
                .db
                .resolve_work_id("anilist", "anime", &anilist_id.to_string(), None)
                .await
                .ok()
                .flatten();
        }
        None
    }

    /// Resolve subtitle lookup coordinates (`kind`, `imdb_id`, `tmdb_id`, `season`, `episode`)
    /// for a watch session. For native works (`al:*`, `work:*`), resolves the work once and
    /// chooses a coherent `(tmdb_id, span)` pair together so one show's ID can never be paired
    /// with another show's episode span.
    pub(crate) async fn subtitle_coordinates_for_media(
        &self,
        media_id: &str,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> (
        MediaKind,
        Option<String>,
        Option<u64>,
        Option<u16>,
        Option<u16>,
    ) {
        if let Some(work_id) = self.resolve_native_work_id(media_id).await {
            let work = self.db.get_work(work_id).await.ok().flatten();
            if work
                .as_ref()
                .is_some_and(|w| w.domain == velvet_proto::works::WorkDomain::Wrestling)
                && !self.wrestling_enabled()
            {
                return (MediaKind::Series, None, None, season, episode);
            }
            let aliases = self
                .db
                .scrape_aliases_for_work(work_id)
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            let confirmed: Vec<_> = aliases
                .iter()
                .filter(|a| a.state == velvet_proto::works::AliasState::Confirmed)
                .collect();

            let mut tmdb_movies: Vec<u64> = confirmed
                .iter()
                .filter(|a| a.namespace == "tmdb" && a.entity_kind == "movie")
                .filter_map(|a| a.external_id.parse::<u64>().ok())
                .collect();
            tmdb_movies.sort_unstable();
            tmdb_movies.dedup();

            let tmdb_tv: Vec<(u64, Option<velvet_proto::works::AliasSpan>)> = confirmed
                .iter()
                .filter(|a| a.namespace == "tmdb" && a.entity_kind != "movie")
                .filter_map(|a| a.external_id.parse::<u64>().ok().map(|id| (id, a.span)))
                .collect();

            let mut imdb_ids: Vec<&str> = confirmed
                .iter()
                .filter(|a| a.namespace == "imdb" && a.external_id.starts_with("tt"))
                .map(|a| a.external_id.as_str())
                .collect();
            imdb_ids.sort_unstable();
            imdb_ids.dedup();
            let unique_imdb = (imdb_ids.len() == 1).then(|| imdb_ids[0].to_string());

            let is_movie = work
                .as_ref()
                .is_some_and(|w| w.entity_kind == velvet_proto::works::EntityKind::Movie)
                || (!tmdb_movies.is_empty() && tmdb_tv.is_empty());
            if is_movie {
                let tid = (tmdb_movies.len() == 1).then(|| tmdb_movies[0]);
                let imdb = match tid {
                    Some(t) => self.catalog_imdb_for_tmdb(t, true).await.or(unique_imdb),
                    None => unique_imdb,
                };
                return (MediaKind::Movie, imdb, tid, None, None);
            }

            let kind = match work.as_ref().map(|w| w.domain) {
                Some(velvet_proto::works::WorkDomain::Anime) => MediaKind::Anime,
                Some(velvet_proto::works::WorkDomain::Movie) => MediaKind::Movie,
                _ => MediaKind::Series,
            };

            let map_span =
                |span: velvet_proto::works::AliasSpan, ep: u16| -> Option<(Option<u16>, u16)> {
                    let work_start = span.work_ep_start.unwrap_or(1);
                    let offset = u32::from(ep).checked_sub(work_start)?;
                    let tmdb_ep = span.ep_start.unwrap_or(1).checked_add(offset)?;
                    if span.ep_end.is_some_and(|end| tmdb_ep > end) {
                        return None;
                    }
                    let tmdb_ep = u16::try_from(tmdb_ep).ok()?;
                    Some((span.season, tmdb_ep))
                };

            // Pick a coherent `(tmdb_id, mapped_season, mapped_episode)` from the same alias.
            let mut chosen_tmdb: Option<u64> = None;
            let mut mapped_season = season;
            let mut mapped_episode = episode;
            if let Some(ep) = episode {
                let covered: Vec<(u64, Option<u16>, u16)> = tmdb_tv
                    .iter()
                    .filter_map(|&(tid, span)| {
                        let span = span?;
                        let (s, e) = map_span(span, ep)?;
                        Some((tid, s, e))
                    })
                    .collect();
                if !covered.is_empty() {
                    let first_tid = covered[0].0;
                    if covered.iter().all(|c| c.0 == first_tid) {
                        chosen_tmdb = Some(first_tid);
                        if covered.len() == 1 {
                            mapped_season = covered[0].1.or(mapped_season);
                            mapped_episode = Some(covered[0].2);
                        }
                    }
                } else {
                    let mut unspanned_tids: Vec<u64> = tmdb_tv
                        .iter()
                        .filter(|(_, span)| span.is_none())
                        .map(|&(tid, _)| tid)
                        .collect();
                    unspanned_tids.sort_unstable();
                    unspanned_tids.dedup();
                    if unspanned_tids.len() == 1 {
                        chosen_tmdb = Some(unspanned_tids[0]);
                    }
                }
            } else {
                let mut tids: Vec<u64> = tmdb_tv.iter().map(|&(tid, _)| tid).collect();
                tids.sort_unstable();
                tids.dedup();
                if tids.len() == 1 {
                    chosen_tmdb = Some(tids[0]);
                }
            }

            let mut distinct_tv_shows: Vec<u64> = tmdb_tv.iter().map(|&(tid, _)| tid).collect();
            distinct_tv_shows.sort_unstable();
            distinct_tv_shows.dedup();
            let imdb = match chosen_tmdb {
                Some(tid) => match self.catalog_imdb_for_tmdb(tid, false).await {
                    Some(id) => Some(id),
                    None if distinct_tv_shows.len() <= 1 => unique_imdb,
                    None => None,
                },
                None if distinct_tv_shows.is_empty() => unique_imdb,
                None => None,
            };
            return (kind, imdb, chosen_tmdb, mapped_season, mapped_episode);
        }

        let (imdb, tmdb) = self.imdb_and_tmdb_for_media(media_id).await;
        let kind = if media_id.starts_with("movie:") {
            MediaKind::Movie
        } else if media_id.starts_with("anime:") || velvet_db::is_native_media_id(media_id) {
            MediaKind::Anime
        } else {
            MediaKind::Series
        };
        (kind, imdb, tmdb, season, episode)
    }

    pub(crate) async fn original_language_for_media(&self, media_id: &str) -> Option<String> {
        let mut lookup_ids = vec![media_id.to_owned()];
        if let Some(rest) = media_id.strip_prefix("anime:") {
            lookup_ids.push(format!("series:{rest}"));
        } else if let Some(rest) = media_id.strip_prefix("series:") {
            lookup_ids.push(format!("anime:{rest}"));
        } else if let Some(rest) = media_id.strip_prefix("tv:") {
            lookup_ids.push(format!("series:{rest}"));
            lookup_ids.push(format!("anime:{rest}"));
        }
        for id in lookup_ids {
            if let Ok(Some(item)) = self.db.get_catalog_item(&id).await
                && let Some(lang) = item
                    .original_language
                    .as_deref()
                    .and_then(subtitles::normalize_lang_code)
            {
                return Some(lang);
            }
        }
        None
    }

    /// The one metadata-hydration path shared by stream resolve, series detail
    /// and `GET /api/v1/media/{id}`: when the cached item lacks an IMDb id,
    /// clearlogo, runtime, certification or trailer key, fetch TMDb details,
    /// merge them over the cached item (keeping already-cached local artwork
    /// and palette), cache the artwork, and persist. Re-hydration of an item
    /// whose upstream genuinely lacks a field is throttled to once per day.
    pub async fn hydrate_media_item(
        &self,
        media_id: &str,
        kind: MediaKind,
        tmdb_hint: Option<u64>,
    ) -> Option<MediaItem> {
        match self.hydrate_details(media_id, kind, tmdb_hint).await? {
            Hydration::Ready(item) => Some(item),
            Hydration::Fetched {
                merged,
                marker,
                observed_at,
            } => self.finish_hydration(merged, &marker, observed_at).await,
        }
    }

    /// [`Self::hydrate_media_item`] that returns as soon as TMDb details are
    /// merged (ids/year are final at that point) and finishes artwork
    /// materialization + persistence in the background.
    async fn hydrate_media_item_ids_first(
        self: &Arc<Self>,
        media_id: &str,
        kind: MediaKind,
        tmdb_hint: Option<u64>,
    ) -> Option<MediaItem> {
        if wrestling::provider_blocked(self.wrestling_enabled(), media_id, kind, tmdb_hint) {
            return None;
        }
        match self.hydrate_details(media_id, kind, tmdb_hint).await? {
            Hydration::Ready(item) => Some(item),
            Hydration::Fetched {
                merged,
                marker,
                observed_at,
            } => {
                let job = format!("hydrate-art:{media_id}");
                if let Some(job_guard) = self.try_begin_job(&job) {
                    let state = self.clone();
                    let background = merged.clone();
                    tokio::spawn(async move {
                        let _job_guard = job_guard;
                        let _ = state
                            .finish_hydration(background, &marker, observed_at)
                            .await;
                    });
                }
                Some(merged)
            }
        }
    }

    async fn finish_hydration(
        &self,
        merged: MediaItem,
        marker: &str,
        observed_at: chrono::DateTime<chrono::Utc>,
    ) -> Option<MediaItem> {
        let merged = self.materialize_catalog_items(vec![merged]).await.pop()?;
        if self
            .db
            .upsert_catalog_item_observed(&merged, observed_at)
            .await
            .is_ok()
        {
            let marker_value = if non_blank(merged.ids.imdb.as_deref()) {
                HYDRATION_MARKER_WITH_IMDB
            } else {
                HYDRATION_MARKER_NO_IMDB
            };
            let _ = self.db.kv_set(marker, marker_value).await;
        }
        Some(merged)
    }

    /// Cache check + TMDb details fetch + merge, without artwork work.
    async fn hydrate_details(
        &self,
        media_id: &str,
        kind: MediaKind,
        tmdb_hint: Option<u64>,
    ) -> Option<Hydration> {
        // A disabled wrestling section never reaches TMDb.
        if wrestling::provider_blocked(self.wrestling_enabled(), media_id, kind, tmdb_hint) {
            return None;
        }
        let mut cached = self.db.get_catalog_item(media_id).await.ok().flatten();
        if velvet_db::local::parse_local_show_id(media_id).is_some() {
            // Its folder is the only source, whatever id a client sends along.
            if let Some(item) = cached.as_mut() {
                self.strip_dead_artwork_paths(item).await;
            }
            return cached.map(Hydration::Ready);
        }
        let dead_art_stripped = match cached.as_mut() {
            Some(item) => self.strip_dead_artwork_paths(item).await,
            None => false,
        };
        if !dead_art_stripped
            && let Some(item) = &cached
            && !needs_hydration(item)
        {
            return cached.map(Hydration::Ready);
        }
        let marker = format!("hydrated:{media_id}");
        if !dead_art_stripped
            && let Some(item) = &cached
            && let Ok(Some((marker_val, updated_at))) =
                self.db.kv_get_with_updated_at(&marker).await
        {
            let throttle_secs = if non_blank(item.ids.imdb.as_deref()) {
                // IMDb ID is present; only optional cosmetic fields are absent.
                Some(HYDRATION_TTL_SECS)
            } else if marker_val == HYDRATION_MARKER_NO_IMDB {
                // TMDb genuinely lacked an IMDb ID on the last check; retry
                // after a short window instead of locking out streams for a day.
                Some(HYDRATION_NO_IMDB_TTL_SECS)
            } else {
                // Cached row has no IMDb ID while the marker is legacy ("1") or
                // recorded "v2:imdb" — metadata was previously overwritten, so
                // re-hydrate immediately to self-heal.
                None
            };
            if let Some(ttl) = throttle_secs
                && velvet_db::is_fresh(updated_at, chrono::Utc::now(), ttl)
            {
                return cached.map(Hydration::Ready);
            }
        }
        // Native `al:` / `work:` ids never reach TMDb: not by their own number and
        // not through a (possibly stale) client hint, so a TV card can never
        // re-poison `al:206814` with an unrelated TMDb show. Likewise, a TMDb
        // catalog id (`movie:<n>` / `series:<n>`) always takes precedence over a
        // client hint so one film's metadata can never be persisted under another.
        let tmdb_id = if velvet_db::is_native_media_id(media_id) {
            None
        } else {
            velvet_db::parse_tmdb_media_id(media_id)
                .or(tmdb_hint)
                .or_else(|| cached.as_ref().and_then(|c| c.ids.tmdb))
        };
        let Some(tmdb_id) = tmdb_id else {
            return cached.map(Hydration::Ready);
        };
        let (feed_path, merge_kind) = if media_id.starts_with("movie:") {
            ("movie", MediaKind::Movie)
        } else if media_id.starts_with("series:") {
            ("tv", MediaKind::Series)
        } else if media_id.starts_with("anime:") {
            ("tv", MediaKind::Anime)
        } else {
            (kind.tmdb_path(), kind)
        };
        let feed = format!("details:{feed_path}:{tmdb_id}");
        let fetched = self.plugins.fetch_feed(&feed, 1).await;
        #[cfg(test)]
        let fetched = match self.details_test_feeds.lock().unwrap().get(&feed) {
            Some(item) => Ok(vec![item.clone()]),
            None => fetched,
        };
        let detailed = match fetched {
            Ok(mut items) => items.drain(..).next(),
            Err(err) => {
                tracing::debug!(media_id, error = %err, "metadata hydration failed");
                None
            }
        };
        let Some(detailed) = detailed else {
            return cached.map(Hydration::Ready);
        };
        let observed_at = chrono::Utc::now();
        let merged = merge_hydrated(cached, detailed, media_id, merge_kind);
        Some(Hydration::Fetched {
            merged,
            marker,
            observed_at,
        })
    }

    pub async fn upsert_progress(&self, mut progress: WatchProgress) -> Result<()> {
        // Played from an IMDb-only card: the title keeps one history.
        if let Some(id) = imdb::known_media_id(self, &progress.media_id).await {
            progress.media_id = id;
        }
        if let Some((tmdb_id, season)) = series::progress_series_season(self, &progress)
            && !self.air_ledger_covers(tmdb_id, season)
        {
            series::ensure_air_ledger_from_cache(self, tmdb_id, season).await;
        }
        if self.db.upsert_watch_progress(&progress).await? > 0 {
            self.hub.broadcast_progress(&progress);
        }
        Ok(())
    }

    pub async fn remove_history(&self, media_id: &str) -> Result<HistoryRemoveResponse> {
        let response = self.db.remove_history(media_id).await?;
        self.hub.broadcast_history_removed(media_id);
        // Screens may hold the same title under its TMDb id.
        if let Some(id) = imdb::known_media_id(self, media_id).await {
            self.hub.broadcast_history_removed(&id);
        }
        Ok(response)
    }

    pub async fn restore_history(
        &self,
        removal_id: &str,
    ) -> Result<Option<HistoryRestoreResponse>> {
        let Some((restored, freshly_restored)) =
            self.db.restore_history_checked(removal_id).await?
        else {
            return Ok(None);
        };
        if freshly_restored && let Some(ref progress) = restored.latest_progress {
            self.hub.broadcast_progress(progress);
        }
        Ok(Some(restored))
    }
}

/// Serialized conditional OAuth-only secret rotation (Trakt or Real-Debrid).
/// Persists atomically under the secrets file lock and updates plugins and
/// health without bumping provider/account generations or flushing unrelated
/// playback memo, resolve, seasons, or Radar caches.
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_oauth_secret_rotation(
    secret_updates: &Mutex<()>,
    secrets: &RwLock<SecretConfig>,
    secrets_path: &std::path::Path,
    plugins: &PluginHost,
    trakt_account: &RwLock<Option<setup::CachedTraktAccount>>,
    health: &provider_health::ProviderHealthTracker,
    persist: bool,
    check_effective: impl FnOnce(&SecretConfig) -> bool,
    check_persisted: impl FnOnce(&SecretConfig) -> bool,
    change: impl Fn(&mut SecretConfig) -> Result<()>,
) -> Result<bool> {
    let _update = secret_updates.lock().unwrap_or_else(|e| e.into_inner());
    let mut effective = secrets.read().unwrap_or_else(|e| e.into_inner()).clone();
    if !check_effective(&effective) {
        return Ok(false);
    }
    change(&mut effective)?;
    if persist {
        // Keep unrelated volatile and environment credentials out of the file,
        // and refuse to clobber credentials edited or cleared externally on disk.
        let _file_lock = config::lock_for_update(secrets_path)?;
        let mut persisted = config::read_secrets_file(secrets_path)?;
        if !check_persisted(&persisted) {
            return Ok(false);
        }
        change(&mut persisted)?;
        config::write_secrets_atomic(secrets_path, &persisted)?;
    }
    publish_oauth_token_rotation(secrets, plugins, trakt_account, health, effective);
    Ok(true)
}

fn publish_oauth_token_rotation(
    secrets_lock: &RwLock<SecretConfig>,
    plugins: &PluginHost,
    trakt_account: &RwLock<Option<setup::CachedTraktAccount>>,
    health: &provider_health::ProviderHealthTracker,
    secrets: SecretConfig,
) {
    let mut current = secrets_lock.write().unwrap_or_else(|e| e.into_inner());
    plugins.update_secrets_preserving_generation(secrets.clone());
    let next_trakt_fp = setup::trakt_fingerprint_from_secrets(&secrets);
    if setup::trakt_fingerprint_from_secrets(&current) != next_trakt_fp
        && let Some(next_fp) = next_trakt_fp
    {
        let mut cached = trakt_account.write().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cached.as_mut() {
            entry.fingerprint = next_fp;
        }
    }
    health.changed(&current, &secrets);
    *current = secrets;
}

fn apply_addon_change(secrets: &mut SecretConfig, id: &str, change: &AddonChange) -> Result<()> {
    let existing = secrets.addons.get(id);
    if existing.is_some_and(AddonSecret::managed_on_host) {
        return Err(AddonChangeError::ManagedOnHost.into());
    }
    match change {
        AddonChange::Remove => {
            // Existence was checked across memory and disk by the caller.
            config::remove_addon(secrets, id);
        }
        AddonChange::Upsert {
            url,
            playback_links,
            name,
            timeout_ms,
            create_only,
            catalogs,
        } => {
            if *create_only && existing.is_some() {
                return Err(AddonChangeError::Exists.into());
            }
            if existing.is_none() && secrets.addons.len() >= MAX_ADDONS {
                return Err(AddonChangeError::Limit.into());
            }
            let mut addon = existing.cloned().unwrap_or_default();
            match url {
                Some(url) => {
                    // A different addon URL advertises different shelves.
                    if !addon.has_url(url) {
                        addon.catalogs = None;
                    }
                    addon.url = url.clone();
                    addon.playback_links = *playback_links;
                }
                None if addon.url.trim().is_empty() => {
                    return Err(AddonChangeError::MissingUrl.into());
                }
                None => {}
            }
            if name.is_some() {
                addon.name = name.clone();
            }
            if timeout_ms.is_some() {
                addon.timeout_ms = *timeout_ms;
            }
            if catalogs.is_some() {
                addon.catalogs = catalogs.clone();
            }
            // The HTTP API can only ever create public addons, and never
            // one whose own engine may stream torrents.
            addon.allow_private_network = false;
            addon.allow_p2p_engine = false;
            config::set_addon(secrets, id, addon);
        }
    }
    Ok(())
}

// Keep persisted overrides independent of the hardware defaults reported by a TV.
macro_rules! device_fields {
    ($field:ident, $($args:ident),+) => {
        $field!($($args),+; name, model, max_width, max_height, supports_hevc, supports_av1,
            supports_dolby_vision, supports_dv_fel, supports_hdr10, audio_output, max_bitrate_mbps,
            has_hi10p_hw, supports_ordered_chapters);
    };
}

fn merge_device_patch(current: &mut DeviceProfilePatchRequest, patch: DeviceProfilePatchRequest) {
    macro_rules! merge {
        ($target:ident, $source:ident; $($field:ident),+ $(,)?) => {
            $(if $source.$field.is_some() { $target.$field = $source.$field; })+
        };
    }
    device_fields!(merge, current, patch);
}

fn apply_device_patch(profile: &mut DeviceProfile, patch: DeviceProfilePatchRequest) {
    macro_rules! apply {
        ($target:ident, $source:ident; $($field:ident),+ $(,)?) => {
            $(if let Some(value) = $source.$field { $target.$field = value; })+
        };
    }
    device_fields!(apply, profile, patch);
}

/// Scrape coordinates of a native cour unit in its TMDb show's numbering.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CrosswalkCoords {
    tmdb_id: u64,
    imdb_id: Option<String>,
    season: u16,
    episode: u16,
    /// TMDb's own `(season, episode)` when IMDb numbering differs.
    remapped_from: Option<(u16, u16)>,
}

/// Native Continue Watching cards without art hydrated inline per snapshot,
/// and how long each may take.
const CW_INLINE_HYDRATE: usize = 4;
const CW_INLINE_HYDRATE_BUDGET: Duration = Duration::from_millis(1500);

/// `brain_kv` marker: the poisoned native catalog purge already ran.
/// v2 widens the purge to any unproven (or crosswalk-only) cached TMDb id on
/// a native row, so databases that already ran v1 scan once more.
const POISON_PURGE_MIGRATION_KEY: &str = "migration:purge_poisoned_native_catalog_v2";
const HYDRATION_TTL_SECS: u64 = 24 * 3600;
const HYDRATION_NO_IMDB_TTL_SECS: u64 = 10 * 60;
const HYDRATION_MARKER_WITH_IMDB: &str = "v2:imdb";
const HYDRATION_MARKER_NO_IMDB: &str = "v2:no_imdb";

enum Hydration {
    /// Cached item is complete (or recently re-checked): nothing to do.
    Ready(MediaItem),
    /// Fresh TMDb details merged; artwork + persistence still pending.
    Fetched {
        merged: MediaItem,
        marker: String,
        observed_at: chrono::DateTime<chrono::Utc>,
    },
}

fn non_blank(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|s| !s.is_empty())
}

fn needs_hydration(item: &MediaItem) -> bool {
    !non_blank(item.ids.imdb.as_deref())
        || item.clearlogo_path.is_none()
        || item.poster_path.is_none()
        || item.runtime_mins.is_none()
        || item.certification.is_none()
        || item.trailer_youtube_key.is_none()
        || !non_blank(item.original_language.as_deref())
}

fn is_local_artwork(path: Option<&str>) -> bool {
    path.is_some_and(|p| p.starts_with("/api/v1/artwork/"))
}

/// Merge freshly fetched TMDb details over a cached item: details win for
/// metadata, cached brain-local artwork wins over remote URLs, and the id /
/// anime kind of the requested item are preserved.
fn merge_hydrated(
    cached: Option<MediaItem>,
    mut detailed: MediaItem,
    media_id: &str,
    kind: MediaKind,
) -> MediaItem {
    detailed.id = media_id.to_string();
    let requested_anime = kind == MediaKind::Anime || media_id.starts_with("anime:");
    let detailed_anime = detailed.kind == MediaKind::Anime
        || (detailed.kind != MediaKind::Movie
            && detailed
                .genres
                .iter()
                .any(|g| g.eq_ignore_ascii_case("anime")));
    if requested_anime || detailed_anime {
        detailed.kind = MediaKind::Anime;
    } else {
        detailed.kind = kind;
    }
    if detailed.landscape_path.is_none() {
        detailed.landscape_path = detailed.backdrop_path.clone();
    }
    let Some(existing) = cached else {
        return detailed;
    };
    let expected_tmdb = velvet_db::parse_tmdb_media_id(media_id);
    if (existing.kind == MediaKind::Movie) != (detailed.kind == MediaKind::Movie)
        || (existing.ids.tmdb.is_some()
            && detailed.ids.tmdb.is_some()
            && existing.ids.tmdb != detailed.ids.tmdb)
        || (expected_tmdb.is_some()
            && existing.ids.tmdb.is_some()
            && existing.ids.tmdb != expected_tmdb)
    {
        return detailed;
    }
    if existing.kind == MediaKind::Anime {
        detailed.kind = MediaKind::Anime;
    }
    let keep = |old: Option<String>, new: Option<String>| -> Option<String> {
        if is_local_artwork(old.as_deref()) || new.is_none() {
            old.or(new)
        } else {
            new
        }
    };
    detailed.poster_path = keep(existing.poster_path, detailed.poster_path);
    detailed.landscape_path = keep(existing.landscape_path, detailed.landscape_path);
    detailed.backdrop_path = keep(existing.backdrop_path, detailed.backdrop_path);
    detailed.clearlogo_path = keep(existing.clearlogo_path, detailed.clearlogo_path);
    if existing.palette != AdaptivePalette::default() {
        detailed.palette = existing.palette;
    }
    detailed.ids.imdb = detailed
        .ids
        .imdb
        .filter(|s| !s.trim().is_empty())
        .or(existing.ids.imdb);
    detailed.ids.trakt = detailed.ids.trakt.or(existing.ids.trakt);
    detailed.runtime_mins = detailed.runtime_mins.or(existing.runtime_mins);
    detailed.certification = detailed.certification.or(existing.certification);
    detailed.trailer_youtube_key = detailed
        .trailer_youtube_key
        .or(existing.trailer_youtube_key);
    detailed.original_language = detailed
        .original_language
        .filter(|s| !s.trim().is_empty())
        .or(existing.original_language);
    detailed.year = detailed.year.or(existing.year);
    if detailed.genres.is_empty() {
        detailed.genres = existing.genres;
    }
    if detailed.overview.trim().is_empty() {
        detailed.overview = existing.overview;
    }
    detailed
}

/// Penalty applied to AVI/XviD/DivX releases (legacy codecs, poor TV support).
const LEGACY_CONTAINER_PENALTY: i32 = 2_000;
/// Penalty applied when a release is explicitly tagged with a non-preferred
/// regional language (e.g. Chinese-only CHS/CHT or French-only VFF) and carries
/// no Multi/Dual or preferred-language indicator. Beats the combined Optical
/// S/PDIF audio swing (400), DV P7/FEL delta (95), and seeder swing (80) while
/// staying above CAM (-2500) and uncached (-1000).
const FOREIGN_ONLY_LANGUAGE_PENALTY: i32 = 650;

/// Post-rank cleanup: drop movie candidates whose release text names a
/// different film (title tokens / year ±1), demote AVI/XviD releases and
/// explicitly non-preferred-language-only encodes, and re-sort.
pub fn refine_ranked_candidates(
    candidates: Vec<StreamCandidate>,
    kind: MediaKind,
    title: &str,
    year: Option<u16>,
) -> Vec<StreamCandidate> {
    refine_ranked_candidates_for_lang(candidates, kind, title, year, None)
}

pub fn refine_ranked_candidates_for_lang(
    candidates: Vec<StreamCandidate>,
    kind: MediaKind,
    title: &str,
    year: Option<u16>,
    preferred_lang: Option<&str>,
) -> Vec<StreamCandidate> {
    refine_ranked_candidates_with_languages(
        candidates,
        kind,
        title,
        year,
        preferred_lang,
        None,
        None,
    )
}

pub fn refine_ranked_candidates_with_languages(
    mut candidates: Vec<StreamCandidate>,
    kind: MediaKind,
    title: &str,
    year: Option<u16>,
    preferred_lang: Option<&str>,
    preferred_audio_lang: Option<&str>,
    original_lang: Option<&str>,
) -> Vec<StreamCandidate> {
    let title_tokens: HashSet<String> = release_tokens(title).collect();
    if kind == MediaKind::Movie {
        let wanted = significant_title_tokens(title);
        let mask: Vec<bool> = candidates
            .iter()
            .map(|c| {
                movie_candidate_matches_tokens(&wanted, year, &c.raw_title, c.filename.as_deref())
            })
            .collect();
        if mask.iter().any(|&keep| keep) {
            let mut keep = mask.into_iter();
            candidates.retain(|_| keep.next().unwrap_or(false));
        }
    }
    let wanted_lang = preferred_lang
        .and_then(subtitles::normalize_lang_code)
        .unwrap_or_else(|| "en".to_string());
    let audio_lang = preferred_audio_lang.and_then(subtitles::normalize_lang_code);
    let native_lang = original_lang.and_then(subtitles::normalize_lang_code);
    let mut penalized = false;
    for candidate in &mut candidates {
        if is_legacy_release(&candidate.raw_title, candidate.filename.as_deref()) {
            candidate.score = candidate.score.saturating_sub(LEGACY_CONTAINER_PENALTY);
            penalized = true;
        }
        if is_foreign_only_release(
            &candidate.raw_title,
            candidate.filename.as_deref(),
            kind,
            &wanted_lang,
            audio_lang.as_deref(),
            native_lang.as_deref(),
            &title_tokens,
        ) {
            candidate.score = candidate
                .score
                .saturating_sub(FOREIGN_ONLY_LANGUAGE_PENALTY);
            penalized = true;
        }
    }
    // Input arrives score-sorted from the ranker and `retain` keeps order, so
    // re-sort (stable, same result) only when a penalty changed a score.
    if penalized || !candidates.is_sorted_by_key(|c| std::cmp::Reverse(c.score)) {
        candidates.sort_by_key(|c| std::cmp::Reverse(c.score));
    }
    candidates
}

fn is_foreign_only_release(
    raw_title: &str,
    filename: Option<&str>,
    kind: MediaKind,
    wanted_lang: &str,
    preferred_audio_lang: Option<&str>,
    original_lang: Option<&str>,
    title_tokens: &HashSet<String>,
) -> bool {
    let combined = match filename {
        Some(f) => format!("{raw_title} {f}"),
        None => raw_title.to_string(),
    };
    if combined.contains("[MULTI]") {
        return false;
    }

    let mut tagged_langs: Vec<&'static str> = Vec::new();
    let mut has_multi = false;

    // 1. Structured `[LANG:zh,en]` tags preserved by `plugins/common/stremio.mbt`.
    if let Some(start) = combined.find("[LANG:")
        && let Some(end) = combined[start + 6..].find(']')
    {
        for part in combined[start + 6..start + 6 + end].split(',') {
            if let Some(code) = static_lang_code(part.trim())
                && !tagged_langs.contains(&code)
            {
                tagged_langs.push(code);
            }
        }
    }

    // 2. Unicode flag emojis / CJK subtitle markers directly in text.
    let flag_markers: &[(&str, &str)] = &[
        ("🇬🇧", "en"),
        ("🇺🇸", "en"),
        ("🇦🇺", "en"),
        ("🇨🇦", "en"),
        ("🇨🇳", "zh"),
        ("🇹🇼", "zh"),
        ("🇭🇰", "zh"),
        ("中字", "zh"),
        ("简繁", "zh"),
        ("简体", "zh"),
        ("繁体", "zh"),
        ("特效字幕", "zh"),
        ("国语", "zh"),
        ("粤语", "zh"),
        ("双语", "zh"),
        ("🇷🇺", "ru"),
        ("🇫🇷", "fr"),
        ("🇪🇸", "es"),
        ("🇲🇽", "es"),
        ("🇮🇹", "it"),
        ("🇩🇪", "de"),
        ("🇯🇵", "ja"),
        ("🇰🇷", "ko"),
        ("🇵🇹", "pt"),
        ("🇧🇷", "pt"),
        ("🇵🇱", "pl"),
        ("🇮🇳", "hi"),
    ];
    for &(needle, code) in flag_markers {
        if combined.contains(needle) && !tagged_langs.contains(&code) {
            tagged_langs.push(code);
        }
    }

    // 3. Release-name tokens (skipping any word that belongs to the movie title itself).
    let tokens: Vec<String> = release_tokens(&combined).collect();
    for (idx, tok) in tokens.iter().enumerate() {
        if title_tokens.contains(tok) {
            continue;
        }
        if tok == "multi"
            || tok == "dual"
            || (tok.starts_with("multi")
                && tok.len() > 5
                && tok[5..].bytes().all(|b| b.is_ascii_digit()))
        {
            has_multi = true;
            continue;
        }
        // Guard "GB" file sizes (`18.45 GB`, `68 GB`) from Chinese GB2312 `[GB]` tags.
        if tok == "gb" {
            let prev_is_number = idx > 0
                && !tokens[idx - 1].is_empty()
                && tokens[idx - 1].bytes().all(|b| b.is_ascii_digit());
            if !prev_is_number && !tagged_langs.contains(&"zh") {
                tagged_langs.push("zh");
            }
            continue;
        }
        let code = match tok.as_str() {
            "eng" | "english" => Some("en"),
            "chs" | "cht" | "big5" | "chinese" | "mandarin" | "cantonese" | "chi" | "zho" => {
                Some("zh")
            }
            "vff" | "vfq" | "vfi" | "truefrench" | "subfrench" | "french" => Some("fr"),
            "german" | "ger" | "deu" => Some("de"),
            "italian" | "ita" => Some("it"),
            "spanish" | "latino" | "castellano" | "esp" => Some("es"),
            "russian" | "rus" => Some("ru"),
            "polish" | "pol" => Some("pl"),
            "hindi" | "hin" => Some("hi"),
            "japanese" | "jpn" if kind != MediaKind::Anime => Some("ja"),
            _ => None,
        };
        if let Some(c) = code
            && !tagged_langs.contains(&c)
        {
            tagged_langs.push(c);
        }
    }

    if has_multi || tagged_langs.is_empty() {
        return false;
    }
    if kind == MediaKind::Anime && tagged_langs.iter().all(|&c| c == "ja") {
        return false;
    }
    if let Some(native) = original_lang
        && tagged_langs.iter().all(|&c| c == native)
    {
        return false;
    }
    if let Some(audio) = preferred_audio_lang
        && tagged_langs.contains(&audio)
    {
        return false;
    }
    !tagged_langs.contains(&wanted_lang)
}

/// Wrestling cards never sit in `continue-movies` / `continue-tv` (on or
/// off). While the section is on they move to their own `continue-wrestling`
/// rail right after `continue-anime`; while it is off they are dropped from
/// every rail, so a household that never enabled it gets the exact
/// pre-wrestling payload.
fn partition_wrestling_rails(rails: &mut Vec<HomeRail>, enabled: bool) {
    let mut continuing: Vec<MediaItem> = Vec::new();
    for rail in rails.iter_mut() {
        if rail.id.starts_with("continue-") {
            if rail.items.iter().any(wrestling::is_wrestling_item) {
                let (hit, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut rail.items)
                    .into_iter()
                    .partition(wrestling::is_wrestling_item);
                rail.items = rest;
                continuing.extend(hit);
            }
        } else if !enabled {
            rail.items
                .retain(|item| !wrestling::is_wrestling_item(item));
        }
    }
    if !enabled {
        return;
    }
    continuing.iter_mut().for_each(wrestling::tag_genre);
    continuing.sort_by(|a, b| {
        let at = |i: &MediaItem| i.progress.as_ref().map(|p| p.last_played);
        at(b).cmp(&at(a))
    });
    let at = rails
        .iter()
        .position(|r| r.id == "continue-anime")
        .map_or(rails.len().min(3), |idx| idx + 1);
    rails.insert(
        at,
        HomeRail {
            id: wrestling::CONTINUE_RAIL.into(),
            section: wrestling::SECTION.into(),
            title: "Continue Watching".into(),
            card_style: CardStyle::Landscape,
            items: continuing,
        },
    );
}

fn is_native_special(request: &StreamResolveRequest) -> bool {
    request.kind != MediaKind::Movie
        && request.season == Some(0)
        && (parse_work_id(&request.media_id).is_some()
            || parse_anilist_id(&request.media_id).is_some())
}

fn wanted_episodes(request: &StreamResolveRequest, scraped: Option<(u16, u16)>) -> Vec<(u16, u16)> {
    let requested = request.season.zip(request.episode);
    if is_native_special(request) {
        // The unit can count the specials of several shows. What was scraped
        // is the show's own number.
        let special = scraped.filter(|&(season, _)| season == 0);
        return special.or(requested).into_iter().collect();
    }
    requested.into_iter().chain(scraped).collect()
}

/// Episode identity from an explicit `SxxEyy` marker in the filename (or the
/// label's first line). A single marker naming another episode is ambiguous;
/// ranges and multi-episode files stay plausible. Anime numbering (absolute,
/// cour splits) disagrees with TMDb too often to veto on, so anime never
/// becomes ambiguous.
///
/// A wrestling weekly show (`wrestling`) is matched date-first: shoulder
/// programming is ambiguous, an air date within ±1 day is exact even when
/// `SxxEyy` is absent or disagrees, any other date is ambiguous; only a
/// name without dates falls through to the `SxxEyy` rules.
fn episode_identity(
    raw_title: &str,
    filename: Option<&str>,
    wanted: &[(u16, u16)],
    kind: MediaKind,
    wrestling: Option<&wrestling::WrestlingTarget>,
) -> velvet_ranker::IdentityTier {
    use velvet_ranker::IdentityTier;
    if let Some(tier) = wrestling.and_then(|w| w.identity(raw_title, filename)) {
        return tier;
    }
    let text = filename.unwrap_or_else(|| raw_title.lines().next().unwrap_or_default());
    let markers = episode_markers(text);
    if markers.is_empty() || wanted.is_empty() {
        return IdentityTier::Plausible;
    }
    if markers.iter().any(|m| wanted.contains(m)) {
        return IdentityTier::Exact;
    }
    if markers.len() == 1 && kind == MediaKind::Series {
        IdentityTier::Ambiguous
    } else {
        IdentityTier::Plausible
    }
}

/// Every `SxxEyy` (and `SxxEyyEzz`/`SxxEyy-Ezz` range member) in `text`.
fn episode_markers(text: &str) -> Vec<(u16, u16)> {
    let bytes = text.as_bytes();
    let digits = |at: usize, max: usize| -> Option<(u16, usize)> {
        let mut end = at;
        while end < bytes.len() && end - at < max && bytes[end].is_ascii_digit() {
            end += 1;
        }
        (end > at).then(|| (text[at..end].parse().unwrap_or(0), end))
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if boundary
            && bytes[i].eq_ignore_ascii_case(&b's')
            && let Some((season, end)) = digits(i + 1, 2)
            && end < bytes.len()
            && bytes[end].eq_ignore_ascii_case(&b'e')
            && let Some((first, mut end)) = digits(end + 1, 3)
        {
            let mut last = first;
            // S01E01E02, S01E01-E03 or S01E01-03.
            loop {
                let dash = end < bytes.len() && bytes[end] == b'-';
                let next = if dash { end + 1 } else { end };
                let next = if next < bytes.len() && bytes[next].eq_ignore_ascii_case(&b'e') {
                    next + 1
                } else if dash {
                    next
                } else {
                    break;
                };
                match digits(next, 3) {
                    Some((episode, after)) if episode >= last => {
                        last = episode;
                        end = after;
                    }
                    _ => break,
                }
            }
            if end >= bytes.len() || !bytes[end].is_ascii_digit() {
                for episode in first..=last.min(first.saturating_add(400)) {
                    out.push((season, episode));
                }
            }
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

fn static_lang_code(code: &str) -> Option<&'static str> {
    match code {
        "en" => Some("en"),
        "zh" => Some("zh"),
        "ja" => Some("ja"),
        "ko" => Some("ko"),
        "ru" => Some("ru"),
        "fr" => Some("fr"),
        "es" => Some("es"),
        "it" => Some("it"),
        "de" => Some("de"),
        "pt" => Some("pt"),
        "pl" => Some("pl"),
        "hi" => Some("hi"),
        _ => None,
    }
}

fn is_legacy_release(raw_title: &str, filename: Option<&str>) -> bool {
    let text = format!("{raw_title} {}", filename.unwrap_or_default()).to_ascii_lowercase();
    let title_line_avi = raw_title
        .lines()
        .any(|l| l.trim().to_ascii_lowercase().ends_with(".avi"));
    filename.is_some_and(|f| f.trim().to_ascii_lowercase().ends_with(".avi"))
        || title_line_avi
        || release_tokens(&text).any(|t| t == "xvid" || t == "divx")
}

/// True when release text indicates an AVI candidate eligible for a device's
/// `"avi"` container capability: an explicit `.avi` file/title, or an
/// unextended `XviD` release with no `DivX` tag or conflicting non-AVI
/// container extension/token.
pub(crate) fn is_avi_release(raw_title: &str, filename: Option<&str>) -> bool {
    const NON_AVI_EXTS: &[&str] = &[
        "mkv", "mp4", "m4v", "mov", "webm", "ts", "m2ts", "divx", "wmv", "flv", "mpg", "mpeg",
        "ogm", "asf", "rmvb",
    ];
    let ext = |s: &str| {
        s.trim()
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .filter(|e| e.len() <= 5 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
    };

    if let Some(file_ext) = filename.and_then(ext) {
        if file_ext == "avi" {
            return true;
        }
        if NON_AVI_EXTS.contains(&file_ext.as_str()) {
            return false;
        }
    }

    let first_line_ext = raw_title.lines().next().and_then(ext);
    if raw_title
        .lines()
        .any(|l| l.trim().to_ascii_lowercase().ends_with(".avi"))
    {
        return true;
    }
    if first_line_ext
        .as_deref()
        .is_some_and(|e| NON_AVI_EXTS.contains(&e))
    {
        return false;
    }

    let text = format!("{raw_title} {}", filename.unwrap_or_default()).to_ascii_lowercase();
    let mut has_xvid = false;
    for tok in release_tokens(&text) {
        match tok.as_str() {
            "xvid" => has_xvid = true,
            "divx" | "mkv" | "mp4" | "m4v" | "webm" => return false,
            _ => {}
        }
    }
    has_xvid
}

fn release_tokens(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_lowercase())
}

const TITLE_STOPWORDS: &[&str] = &["the", "a", "an", "of", "and", "&", "in", "on", "at", "to"];

fn significant_title_tokens(title: &str) -> Vec<String> {
    release_tokens(title)
        .filter(|t| !TITLE_STOPWORDS.contains(&t.as_str()))
        .collect()
}

/// True when the candidate's release text contains the movie's significant
/// title tokens (one may be missing for titles of 4+ words) and, if it names
/// any plausible year, one within ±1 of the movie's year.
pub fn movie_candidate_matches(
    title: &str,
    year: Option<u16>,
    raw_title: &str,
    filename: Option<&str>,
) -> bool {
    movie_candidate_matches_tokens(&significant_title_tokens(title), year, raw_title, filename)
}

fn normalized_movie_basename(filename: Option<&str>) -> Option<String> {
    let raw = filename?.trim();
    let base = raw.rsplit(['/', '\\']).next()?.trim();
    (!base.is_empty()).then(|| base.to_ascii_lowercase())
}

/// Collapses duplicate movie candidates for the same canonical info-hash where
/// one scraper emitted an explicit `file_idx` (e.g. Torrentio `Some(0)`) and
/// another omitted it (e.g. Torz `None`). Only merges when there is a single
/// indexed entry for that hash and both candidates carry the exact same
/// normalized video filename — never touching multi-file collections, owned
/// sources, or mismatched filenames.
fn merge_single_file_movie_duplicates(candidates: &mut Vec<StreamCandidate>) {
    enum IndexedSlot {
        One(usize),
        Many,
    }
    let mut indexed_by_hash: HashMap<String, IndexedSlot> = HashMap::new();
    for (idx, c) in candidates.iter().enumerate() {
        if local::is_candidate(c) || adapters::is_candidate(c) {
            continue;
        }
        let Some(hash) = c
            .info_hash
            .as_deref()
            .and_then(velvet_plugins::canonical_info_hash)
        else {
            continue;
        };
        if c.file_idx.is_some() {
            indexed_by_hash
                .entry(hash)
                .and_modify(|slot| *slot = IndexedSlot::Many)
                .or_insert(IndexedSlot::One(idx));
        }
    }
    if indexed_by_hash.is_empty() {
        return;
    }

    let mut drop_mask = vec![false; candidates.len()];
    for i in 0..candidates.len() {
        if drop_mask[i]
            || candidates[i].file_idx.is_some()
            || local::is_candidate(&candidates[i])
            || adapters::is_candidate(&candidates[i])
        {
            continue;
        }
        let Some(hash) = candidates[i]
            .info_hash
            .as_deref()
            .and_then(velvet_plugins::canonical_info_hash)
        else {
            continue;
        };
        let Some(&IndexedSlot::One(indexed_pos)) = indexed_by_hash.get(&hash) else {
            continue;
        };
        if drop_mask[indexed_pos] {
            continue;
        }
        let is_seadex_stub = candidates[i].provider == "seadex" && candidates[i].filename.is_none();
        if !is_seadex_stub {
            let Some(none_name) = normalized_movie_basename(candidates[i].filename.as_deref())
            else {
                continue;
            };
            let Some(idx_name) =
                normalized_movie_basename(candidates[indexed_pos].filename.as_deref())
            else {
                continue;
            };
            if none_name != idx_name {
                continue;
            }
        }
        // TorBox rejects `Best(Some(_))` if a torrent includes a second video (e.g. a sample);
        // keep the unindexed entry when TorBox serves the cache (except for metadata-only SeaDex
        // stubs), otherwise keep the indexed one so per-file facts/outcomes stay specific.
        let keep_unindexed = !is_seadex_stub
            && (candidates[indexed_pos].debrid_provider.as_deref() == Some("torbox")
                || candidates[i].debrid_provider.as_deref() == Some("torbox"));
        let (survivor_pos, dup_pos) = if keep_unindexed {
            (i, indexed_pos)
        } else {
            (indexed_pos, i)
        };
        let dup_seeders = candidates[dup_pos].seeders;
        let dup_cached = candidates[dup_pos].cached;
        let dup_debrid = candidates[dup_pos].debrid_provider.clone();
        let dup_size = candidates[dup_pos].size_bytes;
        let dup_group = candidates[dup_pos].release_group.clone();
        let survivor = &mut candidates[survivor_pos];
        survivor.seeders = survivor.seeders.max(dup_seeders);
        if !survivor.cached && dup_cached {
            survivor.cached = true;
            if survivor.debrid_provider.is_none() {
                survivor.debrid_provider = dup_debrid;
            }
        }
        if survivor.size_bytes == 0 && dup_size > 0 {
            survivor.size_bytes = dup_size;
        }
        if survivor.release_group.is_none() {
            survivor.release_group = dup_group;
        }
        drop_mask[dup_pos] = true;
    }

    if drop_mask.iter().any(|&d| d) {
        let mut keep = drop_mask.into_iter().map(|d| !d);
        candidates.retain(|_| keep.next().unwrap_or(true));
    }
}

fn movie_candidate_matches_tokens(
    wanted: &[String],
    year: Option<u16>,
    raw_title: &str,
    filename: Option<&str>,
) -> bool {
    let text = format!("{raw_title}\n{}", filename.unwrap_or_default());
    let have: std::collections::HashSet<String> = release_tokens(&text).collect();
    if !wanted.is_empty() {
        let missing = wanted.iter().filter(|t| !have.contains(*t)).count();
        let allowed_missing = if wanted.len() >= 4 { 1 } else { 0 };
        if missing > allowed_missing {
            return false;
        }
    }
    if let Some(year) = year {
        let years: Vec<u16> = have
            .iter()
            .filter(|t| t.len() == 4)
            .filter_map(|t| t.parse::<u16>().ok())
            .filter(|y| (1900..=2100).contains(y))
            .filter(|y| !wanted.iter().any(|w| w == &y.to_string()))
            .collect();
        if !years.is_empty() && !years.iter().any(|y| y.abs_diff(year) <= 1) {
            return false;
        }
    }
    true
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}

/// 256 random bits derived from OS CSPRNG bytes via `uuid::Uuid::new_v4`, hex.
fn generate_device_token() -> String {
    let mut entropy = [0u8; 48];
    for chunk in entropy.as_chunks_mut::<16>().0 {
        *chunk = *uuid::Uuid::new_v4().as_bytes();
    }
    sha256_hex(&entropy)
}

/// The coordinates a request is scraped and ranked by: a native `al:` or
/// `work:` unit is an episode of season 1.
pub(crate) fn normalize_unit(request: &mut StreamResolveRequest) {
    if parse_work_id(&request.media_id).is_none() && parse_anilist_id(&request.media_id).is_none() {
        // Legacy `anime:<tmdb>` / `series:<tmdb>` uses `(season, episode)`, not `unit`.
        request.unit = None;
        return;
    }
    if let Some(u) = request.unit.filter(|&u| u > 0) {
        if request.episode.is_none() {
            request.episode = u16::try_from(u).ok();
        }
        if request.season.is_none() && request.kind != MediaKind::Movie {
            request.season = Some(1);
        }
    }
}

/// Where a candidate's stored facts can be, the most specific first. Takes
/// the coordinates of [`normalize_unit`].
///
/// A series file index keys facts only when a play confirmed it served
/// that file; otherwise the play stored them under the episode key, so
/// read both (the index first).
pub(crate) fn fact_keys(c: &StreamCandidate, request: &StreamResolveRequest) -> Vec<(String, i64)> {
    let kind = request.kind;
    let Some(hash) = c.info_hash.as_deref().map(preflight::normalize_hash) else {
        return Vec::new();
    };
    let primary = preflight::file_key(kind, c.file_idx, request.season, request.episode);
    let episode = preflight::file_key(kind, None, request.season, request.episode);
    // The episode key describes what plays for this request (an
    // episode match beats a stale index), so it is read first.
    if local::is_candidate(c) || adapters::is_candidate(c) {
        vec![(hash, 0)]
    } else if kind == MediaKind::Movie && c.file_idx == Some(0) {
        // Single-file movies may have facts probed under either index 0 (Torrentio)
        // or unindexed -1 (Torz); prefer index 0 and fall back to -1.
        vec![(hash.clone(), 0), (hash, -1)]
    } else if kind != MediaKind::Movie && c.file_idx.is_some() && episode != -1 {
        vec![(hash.clone(), episode), (hash, primary)]
    } else {
        vec![(hash, primary)]
    }
}

fn parse_tmdb_id(media_id: &str) -> Option<u64> {
    let (prefix, raw) = media_id.rsplit_once(':')?;
    if !matches!(prefix, "movie" | "series" | "anime" | "tv" | "show") {
        return None;
    }
    raw.parse::<u64>().ok().filter(|&id| id > 0)
}

pub(crate) fn parse_anilist_id(media_id: &str) -> Option<u64> {
    let raw = media_id
        .strip_prefix("al:")
        .or_else(|| media_id.strip_prefix("anilist:"))?;
    raw.parse::<u64>().ok().filter(|&id| id > 0)
}

pub(crate) fn parse_work_id(media_id: &str) -> Option<i64> {
    let raw = media_id.strip_prefix("work:")?;
    raw.parse::<i64>().ok().filter(|&id| id > 0)
}

/// The Brain path that stands for the artwork at `url`, and the source mapping
/// that path needs. Neither is registered yet.
pub(crate) fn brain_artwork_record(
    variant: ArtworkVariant,
    url: &str,
) -> Option<(String, (ArtworkVariant, String, String))> {
    velvet_artwork::validate_artwork_url(url).ok()?;
    let sha = velvet_artwork::artwork_cache_key(variant, url);
    let path = brain_artwork_path(variant, &sha);
    Some((path, (variant, sha, url.to_string())))
}

pub(crate) fn artwork_source_kv_key(variant: ArtworkVariant, sha256: &str) -> String {
    format!("{ARTWORK_SOURCE_KV_PREFIX}{}:{sha256}", variant.as_str())
}

pub(crate) fn parse_brain_artwork_path(path: &str) -> Option<(ArtworkVariant, &str)> {
    let rest = path.strip_prefix("/api/v1/artwork/")?;
    let (variant_raw, file) = rest.split_once('/')?;
    let variant = ArtworkVariant::parse(variant_raw)?;
    let sha = file.strip_suffix(".webp")?;
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((variant, sha))
}

pub(crate) fn artwork_rel_key_from_path(path: &str) -> Option<String> {
    let (variant, sha) = parse_brain_artwork_path(path)?;
    Some(format!("{}/{sha}", variant.as_str()))
}

pub(crate) fn brain_artwork_path(variant: ArtworkVariant, sha256: &str) -> String {
    format!("/api/v1/artwork/{}/{sha256}.webp", variant.as_str())
}

async fn extract_palette_async(cached: &CachedArtwork) -> Option<AdaptivePalette> {
    let path = cached.path.clone();
    tokio::task::spawn_blocking(move || extract_adaptive_palette_from_path(&path))
        .await
        .ok()
        .and_then(|result| result.ok())
}

/// Returns `true` for macOS virtual, tunnel, peer-to-peer, or bridge interfaces
/// that must never be advertised as the Brain's LAN address or used for mDNS.
pub fn is_excluded_macos_interface(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "lo", "awdl", "llw", "anpi", "ap", "bridge", "utun", "ipsec", "gif", "stf", "pktap",
        "feth", "XHC", "vmnet", "vmenet", "vnic",
    ];
    PREFIXES.iter().any(|p| name.starts_with(p))
}

pub fn is_excluded_lan_interface(name: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        is_excluded_macos_interface(name)
    }
    #[cfg(not(target_os = "macos"))]
    {
        name == "lo" || name.starts_with("lo")
    }
}

/// Rank candidate LAN IPv4 addresses, filtering out virtual/tunnel interfaces.
/// Prefers `preferred` (when it belongs to an allowed interface and is RFC 1918),
/// then RFC 1918 addresses on `en*`, then other RFC 1918 addresses, then link-local
/// `169.254/16` only as a last resort.
pub fn pick_lan_ip(interfaces: &[(String, IpAddr)], preferred: Option<IpAddr>) -> Option<IpAddr> {
    pick_lan_ip_with_filter(interfaces, preferred, is_excluded_lan_interface)
}

fn pick_lan_ip_with_filter(
    interfaces: &[(String, IpAddr)],
    preferred: Option<IpAddr>,
    excluded: fn(&str) -> bool,
) -> Option<IpAddr> {
    let mut candidates: Vec<(&str, std::net::Ipv4Addr)> = interfaces
        .iter()
        .filter_map(|(name, ip)| {
            if excluded(name) {
                return None;
            }
            match ip {
                IpAddr::V4(v4) if v4.is_private() || v4.is_link_local() => {
                    Some((name.as_str(), *v4))
                }
                _ => None,
            }
        })
        .collect();
    if let Some(IpAddr::V4(pref)) = preferred
        && pref.is_private()
        && candidates.iter().any(|(_, ip)| *ip == pref)
    {
        return Some(IpAddr::V4(pref));
    }
    candidates.sort_by(|(name_a, ip_a), (name_b, ip_b)| {
        let rank = |name: &str, ip: std::net::Ipv4Addr| -> u8 {
            if ip.is_private() && name.starts_with("en") {
                0
            } else if ip.is_private() {
                1
            } else {
                2
            }
        };
        rank(name_a, *ip_a)
            .cmp(&rank(name_b, *ip_b))
            .then_with(|| name_a.cmp(name_b))
            .then_with(|| ip_a.cmp(ip_b))
    });
    candidates.first().map(|(_, ip)| IpAddr::V4(*ip))
}

/// Pure sleep/wake gap check for Darwin: `Instant` uses `CLOCK_UPTIME_RAW` (pauses
/// during system sleep) while `SystemTime` advances across sleep.
pub fn detect_sleep_wake_gap(wall_delta_secs: f64, mono_delta_secs: f64) -> bool {
    wall_delta_secs.is_finite()
        && mono_delta_secs.is_finite()
        && (wall_delta_secs - mono_delta_secs) > 10.0
}

pub fn infer_lan_url(bind_addr: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        let port = bind_addr
            .rsplit_once(':')
            .and_then(|(_, port)| port.parse::<u16>().ok())
            .unwrap_or(7420);
        let host = if bind_addr.starts_with("0.0.0.0") || bind_addr.starts_with("[::]") {
            let route_ip = std::net::UdpSocket::bind("0.0.0.0:0")
                .and_then(|socket| {
                    socket.connect("192.0.2.1:80")?;
                    socket.local_addr()
                })
                .map(|addr| addr.ip())
                .ok();
            let mcast_ip = std::net::UdpSocket::bind("0.0.0.0:0")
                .and_then(|socket| {
                    socket.connect("224.0.0.251:5353")?;
                    socket.local_addr()
                })
                .map(|addr| addr.ip())
                .ok();
            let ifaces: Vec<(String, IpAddr)> = if_addrs::get_if_addrs()
                .unwrap_or_default()
                .into_iter()
                .map(|i| {
                    let ip = i.ip();
                    (i.name, ip)
                })
                .collect();
            let preferred = mcast_ip.or(route_ip);
            pick_lan_ip(&ifaces, preferred)
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| "127.0.0.1".into())
        } else {
            bind_addr
                .rsplit_once(':')
                .map(|(host, _)| host.trim_matches(['[', ']']).to_string())
                .unwrap_or_else(|| "127.0.0.1".into())
        };
        if host.contains(':') {
            format!("http://[{host}]:{port}")
        } else {
            format!("http://{host}:{port}")
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        lan::infer_lan_url(bind_addr)
    }
}

fn generate_pair_code() -> String {
    format!("{:06}", pairing_entropy() % 1_000_000)
}

fn generate_tv_pair_code() -> String {
    format!("{:08}", pairing_entropy() % 100_000_000)
}

fn pairing_entropy() -> u32 {
    let id = uuid::Uuid::new_v4();
    u32::from_be_bytes(id.as_bytes()[..4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::{ExternalIds, OpticalAudioBadge, ParsedRelease};

    #[test]
    fn etc2_permits_are_half_the_cores_between_one_and_four() {
        for (cores, permits) in [(1, 1), (2, 1), (3, 1), (4, 2), (6, 3), (8, 4), (16, 4)] {
            assert_eq!(etc2_permits_for(cores), permits, "{cores} cores");
        }
    }

    #[test]
    fn macos_lan_ranker_ignores_virtual_tunnels_and_prefers_en0_private_ipv4() {
        let ifaces = vec![
            ("lo0".into(), "127.0.0.1".parse().unwrap()),
            ("utun4".into(), "10.0.0.2".parse().unwrap()),
            ("awdl0".into(), "169.254.1.1".parse().unwrap()),
            ("llw0".into(), "169.254.1.2".parse().unwrap()),
            ("anpi0".into(), "169.254.2.1".parse().unwrap()),
            ("bridge100".into(), "192.168.64.1".parse().unwrap()),
            ("en5".into(), "169.254.10.2".parse().unwrap()),
            ("en0".into(), "192.168.1.42".parse().unwrap()),
        ];
        // Even if default route points through VPN utun4 (10.0.0.2), pick en0's LAN IP.
        assert_eq!(
            pick_lan_ip_with_filter(
                &ifaces,
                Some("10.0.0.2".parse().unwrap()),
                is_excluded_macos_interface
            ),
            Some("192.168.1.42".parse().unwrap())
        );
        // Link-local is only selected when no RFC 1918 interface exists.
        let link_only = vec![
            ("utun0".into(), "10.8.0.1".parse().unwrap()),
            ("en5".into(), "169.254.10.2".parse().unwrap()),
        ];
        assert_eq!(
            pick_lan_ip_with_filter(&link_only, None, is_excluded_macos_interface),
            Some("169.254.10.2".parse().unwrap())
        );
        assert!(detect_sleep_wake_gap(45.0, 15.0));
        assert!(!detect_sleep_wake_gap(15.2, 15.0));
    }

    fn candidate(
        raw_title: &str,
        filename: Option<&str>,
        score: i32,
        cached: bool,
    ) -> StreamCandidate {
        StreamCandidate {
            id: raw_title.into(),
            provider: "test".into(),
            debrid_provider: None,
            raw_title: raw_title.into(),
            filename: filename.map(str::to_string),
            info_hash: None,
            file_idx: None,
            direct_url: None,
            size_bytes: 0,
            seeders: 0,
            cached,
            parsed: ParsedRelease::default(),
            score,
            optical_badge: OpticalAudioBadge::Unknown,
            veto: 0,
            why: 0,
            provenance: None,
            veto_line: None,
            release_group: None,
            print: None,
        }
    }

    #[test]
    fn movie_filter_rejects_mis_indexed_films_and_wrong_years() {
        assert!(movie_candidate_matches(
            "Ebenezer",
            Some(2025),
            "Ebenezer.2025.1080p.WEB-DL.x264\n👤 12 💾 2 GB",
            None
        ));
        assert!(!movie_candidate_matches(
            "Ebenezer",
            Some(2025),
            "Der Medicus 2 (2025) [720p] [BRRip] [XviD]",
            Some("Der.Medicus.2.2025.avi")
        ));
        assert!(!movie_candidate_matches(
            "The Matrix",
            Some(1999),
            "The.Matrix.Resurrections.2021.2160p",
            None
        ));
        assert!(movie_candidate_matches(
            "The Matrix",
            Some(1999),
            "Матрица / The Matrix [1999 WEB-DL 2160p]",
            None
        ));
        // Year off by one (festival vs release) is fine; no year in the name is fine.
        assert!(movie_candidate_matches(
            "Dune: Part Two",
            Some(2024),
            "Dune.Part.Two.2023.2160p",
            None
        ));
        assert!(movie_candidate_matches(
            "Dune: Part Two",
            Some(2024),
            "Dune Part Two 2160p REMUX",
            None
        ));
        // Titles containing a year token do not confuse the year check.
        assert!(movie_candidate_matches(
            "2001: A Space Odyssey",
            Some(1968),
            "2001.A.Space.Odyssey.1968.2160p",
            None
        ));
    }

    #[test]
    fn refine_demotes_avi_and_auto_play_requires_cached_positive_top() {
        let ranked = vec![
            candidate(
                "Ebenezer 2025 720p XviD",
                Some("Ebenezer.2025.avi"),
                1500,
                true,
            ),
            candidate(
                "Der Medicus 2 (2025) [720p] [XviD]",
                Some("Der.Medicus.2.avi"),
                1341,
                true,
            ),
            candidate(
                "Ebenezer.2025.1080p.WEB-DL",
                Some("Ebenezer.2025.1080p.mkv"),
                900,
                true,
            ),
        ];
        let out = refine_ranked_candidates(ranked, MediaKind::Movie, "Ebenezer", Some(2025));
        let titles: Vec<&str> = out.iter().map(|c| c.raw_title.as_str()).collect();
        assert_eq!(
            titles,
            ["Ebenezer.2025.1080p.WEB-DL", "Ebenezer 2025 720p XviD"]
        );
        assert!(out[1].score < 0);

        let cam_only = refine_ranked_candidates(
            vec![candidate("Ebenezer 2025 CAM", None, -50, true)],
            MediaKind::Movie,
            "Ebenezer",
            Some(2025),
        );
        assert!(
            cam_only
                .first()
                .filter(|c| c.cached && c.score > 0)
                .is_none()
        );
        // Filtering never empties the list.
        let unrelated = refine_ranked_candidates(
            vec![candidate("Something Else 1990", None, 10, false)],
            MediaKind::Movie,
            "Ebenezer",
            Some(2025),
        );
        assert_eq!(unrelated.len(), 1);
        // Episodes are not title-filtered.
        let episodes = refine_ranked_candidates(
            vec![candidate(
                "[SubsPlease] Dandadan - 06 (1080p).mkv",
                None,
                10,
                true,
            )],
            MediaKind::Anime,
            "Daemons",
            Some(2024),
        );
        assert_eq!(episodes.len(), 1);
    }

    #[test]
    fn refine_demotes_foreign_only_encodes_below_english_without_dropping_them() {
        // Cached Chinese-only AC-3 encode (+400 optical swing) vs Western TrueHD remux.
        let ranked = vec![
            candidate(
                "Constantine.2005.2160p.BluRay.AC3.CHS.CHT-WiKi [LANG:zh] [4k]",
                Some("Constantine.2005.2160p.CHS.mkv"),
                2100,
                true,
            ),
            candidate(
                "Constantine.2005.2160p.UHD.BluRay.REMUX.TrueHD [4k DV]",
                Some("Constantine.2005.2160p.REMUX.mkv"),
                1750,
                true,
            ),
        ];
        let out = refine_ranked_candidates_for_lang(
            ranked,
            MediaKind::Movie,
            "Constantine",
            Some(2005),
            Some("en"),
        );
        assert_eq!(
            out[0].raw_title,
            "Constantine.2005.2160p.UHD.BluRay.REMUX.TrueHD [4k DV]"
        );
        assert_eq!(out[1].score, 2100 - FOREIGN_ONLY_LANGUAGE_PENALTY);

        // Multi-audio and English+Chinese bilingual tracks are NOT penalized, and "18 GB" isn't confused with Chinese GB.
        let multi = refine_ranked_candidates_for_lang(
            vec![
                candidate("Constantine.2005.2160p.Multi4.18.GB.mkv", None, 2000, true),
                candidate("Constantine.2005.2160p [LANG:en,zh]", None, 1900, true),
            ],
            MediaKind::Movie,
            "Constantine",
            Some(2005),
            Some("en"),
        );
        assert_eq!(multi[0].score, 2000);
        assert_eq!(multi[1].score, 1900);

        // Movie title word ("French" in "The French Dispatch") is NOT penalized; preferring French spares VFF.
        let french_title = refine_ranked_candidates_for_lang(
            vec![candidate(
                "The.French.Dispatch.2021.2160p.WEB-DL",
                None,
                1800,
                true,
            )],
            MediaKind::Movie,
            "The French Dispatch",
            Some(2021),
            Some("en"),
        );
        assert_eq!(french_title[0].score, 1800);

        let french_pref = refine_ranked_candidates_for_lang(
            vec![candidate(
                "Constantine.2005.2160p.TRUEFRENCH.WEB-DL",
                None,
                1800,
                true,
            )],
            MediaKind::Movie,
            "Constantine",
            Some(2005),
            Some("fr"),
        );
        assert_eq!(french_pref[0].score, 1800);

        // Native-language releases of foreign films are never penalized as foreign-only dubs,
        // while unrelated dubs (e.g. Russian on a Japanese film) still get demoted.
        let jp_film = refine_ranked_candidates_with_languages(
            vec![
                candidate(
                    "Godzilla.Minus.One.2023.2160p.BluRay.Japanese [LANG:ja]",
                    None,
                    1900,
                    true,
                ),
                candidate(
                    "Godzilla.Minus.One.2023.2160p.BluRay.RUS [LANG:ru]",
                    None,
                    1950,
                    true,
                ),
            ],
            MediaKind::Movie,
            "Godzilla Minus One",
            Some(2023),
            Some("en"),
            Some("ja"),
            Some("ja"),
        );
        assert_eq!(jp_film[0].score, 1900);
        assert_eq!(jp_film[1].score, 1950 - FOREIGN_ONLY_LANGUAGE_PENALTY);

        let kr_film = refine_ranked_candidates_with_languages(
            vec![candidate(
                "Parasite.2019.2160p.UHD.BluRay [LANG:ko]",
                None,
                1850,
                true,
            )],
            MediaKind::Movie,
            "Parasite",
            Some(2019),
            Some("en"),
            None,
            Some("ko"),
        );
        assert_eq!(kr_film[0].score, 1850);
    }

    fn item(id: &str, kind: MediaKind) -> MediaItem {
        MediaItem {
            id: id.into(),
            ids: ExternalIds {
                tmdb: Some(1),
                imdb: None,
                trakt: None,
            },
            kind,
            title: "Show".into(),
            year: Some(2020),
            premiered: None,
            overview: "cached overview".into(),
            rating: None,
            rating_source: None,
            mdblist_score: None,
            runtime_mins: None,
            certification: None,
            director: None,
            genres: vec!["Animation".into()],
            poster_path: None,
            landscape_path: None,
            backdrop_path: None,
            clearlogo_path: None,
            trailer_youtube_key: None,
            original_language: None,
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

    #[test]
    fn hydration_merge_keeps_local_art_and_anime_kind() {
        let mut cached = item("anime:1", MediaKind::Anime);
        cached.poster_path = Some("/api/v1/artwork/poster/abc.webp".into());
        let mut detailed = item("series:1", MediaKind::Series);
        detailed.ids.imdb = Some("tt123".into());
        detailed.poster_path = Some("https://image.tmdb.org/p.jpg".into());
        detailed.clearlogo_path = Some("https://image.tmdb.org/logo.png".into());
        detailed.backdrop_path = Some("https://image.tmdb.org/b.jpg".into());
        detailed.runtime_mins = Some(24);
        detailed.overview = String::new();
        let merged = merge_hydrated(Some(cached), detailed, "anime:1", MediaKind::Anime);
        assert_eq!(merged.id, "anime:1");
        assert_eq!(merged.kind, MediaKind::Anime);
        assert_eq!(
            merged.poster_path.as_deref(),
            Some("/api/v1/artwork/poster/abc.webp")
        );
        assert_eq!(
            merged.clearlogo_path.as_deref(),
            Some("https://image.tmdb.org/logo.png")
        );
        assert_eq!(
            merged.landscape_path.as_deref(),
            Some("https://image.tmdb.org/b.jpg")
        );
        assert_eq!(merged.ids.imdb.as_deref(), Some("tt123"));
        assert_eq!(merged.runtime_mins, Some(24));
        assert_eq!(merged.overview, "cached overview");
        assert!(needs_hydration(&item("movie:2", MediaKind::Movie)));
    }

    #[test]
    fn token_and_code_helpers() {
        let a = generate_device_token();
        let b = generate_device_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(constant_time_eq(b"123456", b"123456"));
        assert!(!constant_time_eq(b"123456", b"123457"));
        assert!(!constant_time_eq(b"12345", b"123456"));
    }

    fn v2_request(
        kind: MediaKind,
        title: &str,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> StreamResolveRequest {
        StreamResolveRequest {
            media_id: format!("{}:1", kind.as_str()),
            ids: velvet_proto::ExternalIds::default(),
            kind,
            title: title.into(),
            year: Some(2024),
            season,
            episode,
            device_id: None,
            preferred_audio_lang: None,
            preferred_subtitle_lang: None,
            original_language: None,
            work_id: None,
            unit: None,
            audio_mode: None,
            screen: None,
        }
    }

    fn v2_candidate(id: &str, raw_title: &str, hash: char, size_bytes: u64) -> StreamCandidate {
        let mut c = candidate(raw_title, None, 0, true);
        c.id = id.into();
        c.info_hash = Some(hash.to_string().repeat(40));
        c.file_idx = Some(0);
        c.size_bytes = size_bytes;
        c
    }

    async fn v2_brain() -> (Arc<BrainState>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("velvet-goose-v2-{}", uuid::Uuid::new_v4()));
        let brain = BrainState::new(
            BrainConfig {
                data_dir: dir.clone(),
                plugins_dir: dir.join("plugins"),
                ..Default::default()
            },
            SecretConfig::default(),
        )
        .await
        .unwrap();
        (Arc::new(brain), dir)
    }

    fn remux_facts(hash: char) -> velvet_db::ReleaseFactsRow {
        velvet_db::ReleaseFactsRow {
            info_hash: hash.to_string().repeat(40),
            file_idx: 0,
            container: "mkv".into(),
            duration_ms: Some(7_200_000),
            vcodec: Some("hevc".into()),
            width: Some(3840),
            height: Some(2160),
            bit_depth: Some(10),
            fps_num: Some(24_000),
            fps_den: Some(1_001),
            hdr: Some("hdr10".into()),
            dv_profile: None,
            dv_bl_compat: None,
            dv_has_el: false,
            has_cues: 1,
            has_font_attachments: false,
            attachment_bytes: 0,
            has_ordered_chapters: false,
            os_file_hash: None,
            size_bytes: Some(50_000_000_000),
            audio_tracks_json:
                r#"[{"track_idx":2,"codec":"truehd","channels":8,"lang":"eng","is_default":true},
                {"track_idx":3,"codec":"ac3","channels":6,"lang":"eng"},
                {"track_idx":4,"codec":"ac3","channels":2,"lang":"eng","is_commentary":true}]"#
                    .into(),
            sub_tracks_json: "[]".into(),
            evidence: preflight::EVIDENCE_HDR | preflight::EVIDENCE_TRACKS_COMPLETE,
            probed_at: chrono::Utc::now(),
        }
    }

    #[tokio::test]
    async fn four_k_ready_needs_a_measured_2160p_picture_not_a_2160p_name() {
        let (brain, dir) = v2_brain().await;
        let device = DeviceProfile::fire_tv_aftdct31("optical");
        let name = "Film.2024.2160p.BluRay.REMUX.HDR10.HEVC.TrueHD.7.1-GRP";
        let request = v2_request(MediaKind::Movie, "Film", None, None);
        let resolve = |brain: Arc<BrainState>| {
            let request = request.clone();
            let device = device.clone();
            async move {
                let ranked = brain
                    .rank_with_goose_v2(
                        vec![v2_candidate("uhd", name, 'a', 50_000_000_000)],
                        &request,
                        &device,
                        Some("en"),
                        (7200, true),
                        (None, None),
                    )
                    .await;
                velvet_proto::StreamResolveResponse {
                    resolve_status: None,
                    degraded_providers: Vec::new(),
                    audio_mode: None,
                    preferred_audio_lang: None,
                    preferred_subtitle_lang: None,
                    season_plan: None,
                    episode_parts: Vec::new(),
                    continuations: Vec::new(),
                    auto_fallback_indices: None,
                    elapsed_ms: 0,
                    auto_play: ranked.first().cloned(),
                    candidates: ranked,
                    original_language: None,
                }
            }
        };
        // The probe read the container and its audio but never the picture.
        let mut audio_only = remux_facts('a');
        audio_only.width = None;
        audio_only.height = None;
        audio_only.vcodec = None;
        brain.db.upsert_release_facts(&audio_only).await.unwrap();
        let named = resolve(brain.clone()).await;
        let winner = named.auto_play.as_ref().unwrap();
        assert!(
            connections::claims_cached_4k(winner),
            "facts exist and the name says 2160p, so the Why word alone would certify it"
        );
        let film = connections::VerifiedFilm {
            title: "Film".into(),
            alt_titles: Vec::new(),
            year: Some(2024),
        };
        assert!(!connections::verified_cached_4k(&brain, &named, Some(&film)).await);

        // Once the stored probe measured 3840x2160, the same winner earns the label.
        let mut measured = remux_facts('a');
        measured.probed_at = chrono::Utc::now() + chrono::Duration::seconds(1);
        brain.db.upsert_release_facts(&measured).await.unwrap();
        let verified = resolve(brain.clone()).await;
        assert!(connections::verified_cached_4k(&brain, &verified, Some(&film)).await);
        // Title-only scrapers (Nyaa) and mismatched years never earn the label.
        let mut nyaa_win = verified.clone();
        nyaa_win.auto_play.as_mut().unwrap().provider = "nyaa".into();
        assert!(!connections::verified_cached_4k(&brain, &nyaa_win, Some(&film)).await);
        let other_year = connections::VerifiedFilm {
            title: "Film".into(),
            alt_titles: Vec::new(),
            year: Some(1999),
        };
        assert!(!connections::verified_cached_4k(&brain, &verified, Some(&other_year)).await);
        // A winner the TV would not auto-play never counts.
        let no_winner = velvet_proto::StreamResolveResponse {
            resolve_status: None,
            degraded_providers: Vec::new(),
            auto_play: None,
            ..verified
        };
        assert!(!connections::verified_cached_4k(&brain, &no_winner, Some(&film)).await);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_print_claim_needs_the_clients_imdb_id_to_be_this_films() {
        let (brain, dir) = v2_brain().await;
        let mut arrival = item("movie:329865", MediaKind::Movie);
        arrival.title = "Arrival".into();
        arrival.year = Some(2016);
        arrival.ids = ExternalIds {
            tmdb: Some(329865),
            imdb: Some("tt2543164".into()),
            trakt: None,
        };
        brain.db.upsert_catalog_item(&arrival).await.unwrap();
        let claim = |media_id: &str, title: &str, year: Option<u16>, imdb: Option<&str>| {
            let mut request = v2_request(MediaKind::Movie, title, None, None);
            request.media_id = media_id.into();
            request.year = year;
            request.ids = ExternalIds {
                tmdb: None,
                imdb: imdb.map(str::to_string),
                trakt: None,
            };
            connections::PrintClaim::for_request(&request).unwrap()
        };
        assert!(
            claim("movie:329865", "Arrival", Some(2016), None)
                .agrees(&brain)
                .await,
            "hydrated from the media id itself"
        );
        assert!(
            claim("movie:329865", "Arrival", Some(2016), Some("TT2543164"))
                .agrees(&brain)
                .await
        );
        assert!(
            !claim("movie:329865", "Arrival", Some(2016), Some("tt15239678"))
                .agrees(&brain)
                .await,
            "an IMDb id for another film would scrape that film"
        );
        assert!(
            !claim("movie:329865", "Interstellar", Some(2016), None)
                .agrees(&brain)
                .await,
            "a spoofed title would let Nyaa return another film's 4K print"
        );
        assert!(
            !claim("movie:329865", "Arrival", Some(2014), None)
                .agrees(&brain)
                .await,
            "a mismatched year would scrape a different film"
        );
        assert!(
            !claim("movie:1", "Arrival", Some(2016), Some("tt2543164"))
                .agrees(&brain)
                .await,
            "an id the brain can't place records nothing"
        );
        // A poisoned catalog row whose stored TMDb id disagrees with `movie:<id>` is refused.
        let mut poisoned = item("movie:999", MediaKind::Movie);
        poisoned.title = "Arrival".into();
        poisoned.year = Some(2016);
        poisoned.ids = ExternalIds {
            tmdb: Some(329865),
            imdb: Some("tt2543164".into()),
            trakt: None,
        };
        brain.db.upsert_catalog_item(&poisoned).await.unwrap();
        assert!(
            !claim("movie:999", "Arrival", Some(2016), Some("tt2543164"))
                .agrees(&brain)
                .await,
            "a catalog row with another film's TMDb id must never verify this claim"
        );
        // A non-movie row persisted under `movie:<id>` is refused even if its TMDb id matches,
        // and refreshing it with a movie row without an IMDb id must drop the old series IMDb id.
        let mut wrong_kind = item("movie:777", MediaKind::Series);
        wrong_kind.title = "Arrival".into();
        wrong_kind.year = Some(2016);
        wrong_kind.ids = ExternalIds {
            tmdb: Some(777),
            imdb: Some("tt9999999".into()),
            trakt: None,
        };
        brain.db.upsert_catalog_item(&wrong_kind).await.unwrap();
        assert!(
            !claim("movie:777", "Arrival", Some(2016), None)
                .agrees(&brain)
                .await,
            "a non-movie catalog row must never verify a movie claim"
        );
        let mut refreshed = item("movie:777", MediaKind::Movie);
        refreshed.title = "Arrival".into();
        refreshed.year = Some(2016);
        refreshed.ids = ExternalIds {
            tmdb: Some(777),
            imdb: None,
            trakt: None,
        };
        let hydrated = merge_hydrated(
            Some(wrong_kind.clone()),
            refreshed.clone(),
            "movie:777",
            MediaKind::Movie,
        );
        assert_eq!(
            hydrated.ids.imdb, None,
            "hydration must not inherit a series row's IMDb id"
        );
        brain.db.upsert_catalog_item(&refreshed).await.unwrap();
        assert!(
            !claim("movie:777", "Arrival", Some(2016), Some("tt9999999"))
                .agrees(&brain)
                .await,
            "catalog refresh must not carry a poisoned series row's IMDb id onto a movie row"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn neutral_fallback_ignores_sabrina_outcomes_and_omits_optical_badges() {
        let (brain, dir) = v2_brain().await;
        let generic = DeviceProfile::generic("unknown");
        let dv5 = "Film.2024.2160p.WEB-DL.DV.P5.HEVC.DDP5.1-GRP";
        let hdr = "Film.2024.2160p.WEB-DL.HDR10.HEVC.AC3.5.1-GRP";
        let hdr_hash = "b".repeat(40);
        // Poison Sabrina's outcome history — generic fallback must never inherit it.
        for _ in 0..4 {
            let _ = brain
                .db
                .record_release_outcome(&velvet_db::OutcomeReport {
                    device_model: "sabrina".into(),
                    info_hash: hdr_hash.clone(),
                    file_idx: 0,
                    kind: velvet_db::PlaybackOutcomeKind::DecoderError,
                    ttff_ms: None,
                    drops_per_min: None,
                    error_code: Some("decoder".into()),
                    at: chrono::Utc::now(),
                })
                .await;
        }
        let request = v2_request(MediaKind::Movie, "Film", None, None);
        let ranked = brain
            .rank_with_goose_v2(
                vec![
                    v2_candidate("dv5", dv5, 'a', 18_000_000_000),
                    v2_candidate("hdr", hdr, 'b', 16_000_000_000),
                ],
                &request,
                &generic,
                Some("en"),
                (7200, true),
                (None, None),
            )
            .await;
        assert_eq!(
            ranked[0].id, "hdr",
            "HDR10 wins over vetoed DV5 and ignores Sabrina failures"
        );
        assert_eq!(ranked[0].veto, 0);
        assert_ne!(
            ranked[0].optical_badge,
            velvet_proto::OpticalAudioBadge::OpticalNative
        );
        assert_ne!(
            ranked[1].veto, 0,
            "DV5 without HDR10 base must be vetoed on neutral fallback"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn goose_v2_resolves_the_optical_remux_paradox_from_stored_facts() {
        let (brain, dir) = v2_brain().await;
        let device = DeviceProfile::fire_tv_aftdct31("optical");
        let remux = "Film.2024.2160p.BluRay.REMUX.HDR10.HEVC.TrueHD.7.1-GRP";
        let webdl = "Film.2024.2160p.WEB-DL.HDR10.HEVC.AC3.5.1-GRP";
        let candidates = || {
            vec![
                v2_candidate("remux", remux, 'a', 50_000_000_000),
                v2_candidate("web", webdl, 'b', 16_000_000_000),
            ]
        };
        let request = v2_request(MediaKind::Movie, "Film", None, None);
        let rank = |brain: Arc<BrainState>| {
            let request = request.clone();
            let device = device.clone();
            async move {
                brain
                    .rank_with_goose_v2(
                        candidates(),
                        &request,
                        &device,
                        Some("en"),
                        (7200, true),
                        (None, None),
                    )
                    .await
            }
        };
        // From names alone, the TrueHD-only remux is heavy on optical.
        let named = rank(brain.clone()).await;
        assert_eq!(named[0].id, "web");
        assert_eq!(
            named[1].optical_badge,
            velvet_proto::OpticalAudioBadge::OpticalHeavy
        );

        // Its bytes show an English AC-3 5.1 track beside TrueHD (the commentary does not count).
        brain
            .db
            .upsert_release_facts(&remux_facts('a'))
            .await
            .unwrap();
        let verified = rank(brain.clone()).await;
        assert_eq!(verified[0].id, "remux");
        assert_eq!(
            verified[0].optical_badge,
            velvet_proto::OpticalAudioBadge::OpticalNative
        );
        assert_eq!(verified[0].parsed.audio, "AC3");
        assert_eq!(
            verified[0].provenance.as_deref(),
            Some("HDR10 · DD 5.1 · Remux")
        );
        // The Print adds what only the file can say: its resolution tier and measured bitrate.
        assert_eq!(
            verified[0].print.as_deref(),
            Some("4K · HDR10 · DD 5.1 · 56 Mbps · Remux")
        );
        assert_eq!(verified[0].why & 1, 1);

        // Two decoder failures on this model veto it again, and a clean play clears the streak.
        let report = |kind| velvet_db::OutcomeReport {
            info_hash: "a".repeat(40),
            file_idx: 0,
            device_model: "AFTDCT31".into(),
            kind,
            ttff_ms: Some(900),
            drops_per_min: None,
            error_code: Some("ERROR_CODE_DECODER_INIT_FAILED".into()),
            at: chrono::Utc::now(),
        };
        for _ in 0..2 {
            brain
                .db
                .record_release_outcome(&report(velvet_db::PlaybackOutcomeKind::DecoderError))
                .await
                .unwrap();
        }
        let failed = rank(brain.clone()).await;
        assert_eq!(failed[0].id, "web");
        assert_eq!(
            (failed[1].veto, failed[1].score),
            (velvet_ranker::VETO_OUTCOME_FAILED, i32::MIN)
        );
        brain
            .db
            .record_release_outcome(&report(velvet_db::PlaybackOutcomeKind::Ok))
            .await
            .unwrap();
        assert_eq!(rank(brain.clone()).await[0].id, "remux");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn goose_v2_vetoes_wrong_episodes_and_legacy_containers_before_ranking() {
        let (brain, dir) = v2_brain().await;
        let device = DeviceProfile::fire_tv_aftdct31("tv");
        let request = v2_request(MediaKind::Series, "Show", Some(1), Some(3));
        let mut wrong = v2_candidate(
            "wrong",
            "Show.S01E04.2160p.WEB-DL.HEVC.AC3.5.1",
            'c',
            4_000_000_000,
        );
        wrong.file_idx = None;
        let right = v2_candidate(
            "right",
            "Show.S01E03.720p.WEB-DL.AC3.5.1",
            'd',
            1_000_000_000,
        );
        let pack = v2_candidate(
            "pack",
            "Show.S01E01-E08.1080p.WEB-DL.AC3.5.1",
            'e',
            9_000_000_000,
        );
        let xvid = v2_candidate("xvid", "Show.S01E03.XviD.AC3", 'f', 400_000_000);
        let ranked = brain
            .rank_with_goose_v2(
                vec![wrong, xvid, pack, right],
                &request,
                &device,
                None,
                (2700, true),
                (Some(1), Some(3)),
            )
            .await;
        let ids: Vec<_> = ranked.iter().map(|c| c.id.as_str()).collect();
        // Both name episode 3; the 1080p pack outranks the 720p single.
        assert_eq!(ids[..2], ["pack", "right"]);
        let veto = |id: &str| ranked.iter().find(|c| c.id == id).unwrap().veto;
        assert_eq!(veto("wrong"), velvet_ranker::VETO_IDENTITY_AMBIGUOUS);
        assert_eq!(veto("xvid"), velvet_ranker::VETO_LEGACY_CONTAINER);
        assert!(ranked[2..].iter().all(|c| c.score == i32::MIN));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn goose_v2_allows_avi_on_android_tv_without_outranking_modern_prints() {
        let (brain, dir) = v2_brain().await;
        let request = v2_request(MediaKind::Series, "Show", Some(1), Some(3));

        let mut android = DeviceProfile::fire_tv_aftdct31("android-tv");
        android.containers = vec![
            "mkv".into(),
            "mp4".into(),
            "hls_fmp4".into(),
            "webm".into(),
            "avi".into(),
        ];
        let mut webos = DeviceProfile::fire_tv_aftdct31("webos-tv");
        webos.containers = vec!["mkv".into(), "mp4".into(), "hls_fmp4".into(), "webm".into()];

        let make_pool = || {
            let mut avi = v2_candidate("avi", "Show.S01E03.DVDRip.XviD.MP3.avi", 'a', 350_000_000);
            avi.filename = Some("Show.S01E03.DVDRip.XviD.MP3.avi".into());
            let mut mkv = v2_candidate(
                "mkv",
                "Show.S01E03.720p.WEB-DL.H264.AAC.mkv",
                'b',
                1_200_000_000,
            );
            mkv.filename = Some("Show.S01E03.720p.WEB-DL.H264.AAC.mkv".into());
            vec![avi, mkv]
        };

        // Android TV: AVI has no veto/warning, and modern MKV still ranks first.
        let android_ranked = brain
            .rank_with_goose_v2(
                make_pool(),
                &request,
                &android,
                None,
                (2700, true),
                (Some(1), Some(3)),
            )
            .await;
        assert_eq!(android_ranked[0].id, "mkv");
        assert_eq!(android_ranked[1].id, "avi");
        assert_eq!(android_ranked[1].veto, 0);
        assert_eq!(android_ranked[1].veto_line, None);
        assert!(android_ranked[1].score > 0);
        assert!(android_ranked[0].score > android_ranked[1].score);

        // When AVI is the only print on Android TV, it plays cleanly without a veto line.
        let mut solo_avi = v2_candidate("local-avi", "Show.S01E03.XviD.MP3.avi", 'c', 350_000_000);
        solo_avi.filename = Some("Show.S01E03.XviD.MP3.avi".into());
        let solo_ranked = brain
            .rank_with_goose_v2(
                vec![solo_avi],
                &request,
                &android,
                None,
                (2700, true),
                (Some(1), Some(3)),
            )
            .await;
        assert_eq!(solo_ranked[0].veto, 0);
        assert_eq!(solo_ranked[0].veto_line, None);
        assert!(solo_ranked[0].score > 0);

        // webOS (no "avi" in containers): AVI stays hard-vetoed with the legacy format warning.
        let webos_ranked = brain
            .rank_with_goose_v2(
                make_pool(),
                &request,
                &webos,
                None,
                (2700, true),
                (Some(1), Some(3)),
            )
            .await;
        let webos_avi = webos_ranked.iter().find(|c| c.id == "avi").unwrap();
        assert_eq!(webos_avi.veto, velvet_ranker::VETO_LEGACY_CONTAINER);
        assert_eq!(webos_avi.score, i32::MIN);
        assert_eq!(
            webos_avi.veto_line.as_deref(),
            Some("This TV can\u{2019}t play this video format")
        );

        // Non-AVI legacy releases (.divx, DivX, XviD-in-MKV) stay vetoed even on Android TV.
        let mut divx_file = v2_candidate("divx-file", "Show.S01E03.divx", 'd', 350_000_000);
        divx_file.filename = Some("Show.S01E03.divx".into());
        let divx_tag = v2_candidate("divx-tag", "Show.S01E03.DVDRip.DivX.AC3", 'e', 350_000_000);
        let mut xvid_mkv = v2_candidate("xvid-mkv", "Show.S01E03.XviD.mkv", 'f', 350_000_000);
        xvid_mkv.filename = Some("Show.S01E03.XviD.mkv".into());
        let non_avi_legacy = brain
            .rank_with_goose_v2(
                vec![divx_file, divx_tag, xvid_mkv],
                &request,
                &android,
                None,
                (2700, true),
                (Some(1), Some(3)),
            )
            .await;
        for c in &non_avi_legacy {
            assert_eq!(
                c.veto,
                velvet_ranker::VETO_LEGACY_CONTAINER,
                "{} should remain vetoed on AVI-capable Android TV",
                c.id
            );
            assert_eq!(c.score, i32::MIN);
        }

        // Trailing whitespace in a `.avi ` filename stays classified consistently as legacy AVI:
        // vetoed on non-AVI profiles and demoted below modern prints on AVI-capable Android TV.
        let mut spaced_avi = v2_candidate("spaced-avi", "Show.S01E03", 'g', 350_000_000);
        spaced_avi.filename = Some("Show.S01E03.avi ".into());
        let mut modern_mkv = v2_candidate(
            "modern-mkv",
            "Show.S01E03.720p.WEB-DL.H264.AAC.mkv",
            'h',
            1_200_000_000,
        );
        modern_mkv.filename = Some("Show.S01E03.720p.WEB-DL.H264.AAC.mkv".into());
        let spaced_webos = brain
            .rank_with_goose_v2(
                vec![spaced_avi.clone()],
                &request,
                &webos,
                None,
                (2700, true),
                (Some(1), Some(3)),
            )
            .await;
        assert_eq!(spaced_webos[0].veto, velvet_ranker::VETO_LEGACY_CONTAINER);
        let spaced_android = brain
            .rank_with_goose_v2(
                vec![spaced_avi, modern_mkv],
                &request,
                &android,
                None,
                (2700, true),
                (Some(1), Some(3)),
            )
            .await;
        assert_eq!(spaced_android[0].id, "modern-mkv");
        assert_eq!(spaced_android[1].id, "spaced-avi");
        assert_eq!(spaced_android[1].veto, 0);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn pack_sizes_never_veto_a_print_for_its_bitrate() {
        let (brain, dir) = v2_brain().await;
        let device = DeviceProfile::fire_tv_aftdct31("tv");
        let request = v2_request(MediaKind::Series, "Show", Some(1), Some(1));
        // A 60 GB eight-episode pack against a trusted 45-minute runtime.
        let mut pack = v2_candidate(
            "pack",
            "Show.S01E01-E08.2160p.WEB-DL.HEVC.AC3.5.1",
            'a',
            60_000_000_000,
        );
        pack.file_idx = None;
        pack.filename = Some("Show.S01E01-E08.2160p.WEB-DL.HEVC.AC3.5.1".into());
        let mut indexed_pack = pack.clone();
        indexed_pack.id = "indexed".into();
        indexed_pack.file_idx = Some(0);
        let ranked = brain
            .rank_with_goose_v2(
                vec![pack, indexed_pack],
                &request,
                &device,
                None,
                (2700, true),
                (Some(1), Some(1)),
            )
            .await;
        assert!(
            ranked
                .iter()
                .all(|c| c.veto & velvet_ranker::VETO_OVER_LINK == 0),
            "{:?}",
            ranked.iter().map(|c| c.veto).collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Issue #197: an anime mode asks for dialogue subtitles by itself, but
    /// not for a viewer who has full subtitles turned off.
    #[tokio::test]
    async fn anime_without_dialogue_subtitles_is_only_refused_when_they_are_on() {
        let (brain, dir) = v2_brain().await;
        let device = DeviceProfile::fire_tv_aftdct31("fire");
        for (hash, lang) in [('a', "ja"), ('b', "it")] {
            let audio = format!(
                r#"[{{"track_idx":2,"codec":"ac3","channels":2,"lang":"{lang}","is_default":true,"is_commentary":false}}]"#
            );
            let row = velvet_db::ReleaseFactsRow {
                audio_tracks_json: audio,
                sub_tracks_json: "[]".into(),
                evidence: preflight::EVIDENCE_HDR | preflight::EVIDENCE_TRACKS_COMPLETE,
                ..remux_facts(hash)
            };
            brain.db.upsert_release_facts(&row).await.unwrap();
        }
        let request = StreamResolveRequest {
            audio_mode: Some("sub".into()),
            ..v2_request(MediaKind::Anime, "Show", Some(1), Some(1))
        };
        for optional in [false, true] {
            // The setting now says the opposite, as when it is changed during
            // a scrape. Ranking keeps to what its cache key was made from.
            household::apply_playback_prefs_patch(
                &brain,
                velvet_proto::PlaybackPrefsPatch {
                    subtitle_default: Some(if optional { "on" } else { "off" }.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
            let (ranked, _) = brain
                .rank_with_goose_v2_signals(
                    vec![
                        v2_candidate("ja", "Show.S01E01.1080p.WEB-DL.H264", 'a', 1_400_000_000),
                        v2_candidate("it", "Show.S01E01.1080p.WEB-DL.H264", 'b', 1_400_000_000),
                        v2_candidate(
                            "raw",
                            "[Ohys-Raws] Show - 01 (BS11 1280x720 x264 AAC).mp4",
                            'c',
                            400_000_000,
                        ),
                    ],
                    &request,
                    &device,
                    Some("ja"),
                    (1440, true),
                    (Some(1), Some(1)),
                    &HashMap::new(),
                    None,
                    &[],
                    (false, false),
                    optional,
                )
                .await;
            let vetoed = |id: &str| {
                let c = ranked.iter().find(|c| c.id == id).unwrap();
                c.veto & velvet_ranker::VETO_NO_TARGET_SUB_OR_AUDIO != 0
            };
            assert_eq!(vetoed("ja"), !optional);
            assert_eq!(vetoed("raw"), !optional, "an unread raw");
            assert!(
                vetoed("it"),
                "{optional}: the wrong soundtrack still counts"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn verified_foreign_only_movie_is_vetoed_and_dub_or_missing_sub_degrades_gracefully() {
        let (brain, dir) = v2_brain().await;
        let device = DeviceProfile::fire_tv_aftdct31("fire");
        let make_facts = |hash_ch: char, file_idx: i64, audio_json: &str, sub_json: &str| {
            velvet_db::ReleaseFactsRow {
                info_hash: hash_ch.to_string().repeat(40),
                file_idx,
                container: "mkv".into(),
                vcodec: Some("hevc".into()),
                width: Some(3840),
                height: Some(2072),
                bit_depth: Some(10),
                fps_num: Some(24000),
                fps_den: Some(1001),
                hdr: Some("hdr10".into()),
                dv_profile: None,
                dv_bl_compat: None,
                dv_has_el: false,
                has_cues: 1,
                has_font_attachments: false,
                attachment_bytes: 0,
                has_ordered_chapters: false,
                os_file_hash: None,
                size_bytes: Some(10_000_000_000),
                duration_ms: Some(7_148_000),
                audio_tracks_json: audio_json.into(),
                sub_tracks_json: sub_json.into(),
                evidence: preflight::EVIDENCE_HDR | preflight::EVIDENCE_TRACKS_COMPLETE,
                probed_at: chrono::Utc::now(),
            }
        };

        // Exact Howl's Moving Castle Stream 1 (`ab5b7a9c` shape): Italian-only audio, 0 subs, even with plays_ok=1.
        brain
            .db
            .upsert_release_facts(&make_facts(
                'a',
                0,
                r#"[{"track_idx":2,"codec":"ac3","channels":6,"lang":"ita","is_default":true,"is_commentary":false}]"#,
                "[]",
            ))
            .await
            .unwrap();
        let _ = brain
            .db
            .record_release_outcome(&velvet_db::OutcomeReport {
                device_model: device.model.clone(),
                info_hash: "a".repeat(40),
                file_idx: 0,
                kind: velvet_db::PlaybackOutcomeKind::Ok,
                ttff_ms: Some(12000),
                drops_per_min: None,
                error_code: None,
                at: chrono::Utc::now(),
            })
            .await;

        // Exact Stream 2 (`NAHOM` shape): ja/en/it audio + en ASS sub.
        brain
            .db
            .upsert_release_facts(&make_facts(
                'b',
                0,
                r#"[{"track_idx":2,"codec":"eac3","channels":6,"lang":"ja","is_default":false,"is_commentary":false},{"track_idx":3,"codec":"dts","channels":6,"lang":"en","is_default":false,"is_commentary":false},{"track_idx":4,"codec":"ac3","channels":6,"lang":"it","is_default":true,"is_commentary":false}]"#,
                r#"[{"track_idx":5,"codec":"srt","lang":"it","title":"Forced","is_default":true,"is_forced":true,"is_sdh":false},{"track_idx":7,"codec":"ass","lang":"en","is_default":false,"is_forced":false,"is_sdh":false}]"#,
            ))
            .await
            .unwrap();

        // Pure Japanese remux with zero embedded subtitles: NOT vetoed, ranks below verified-subbed & unverified.
        brain
            .db
            .upsert_release_facts(&make_facts(
                'c',
                0,
                r#"[{"track_idx":2,"codec":"ac3","channels":6,"lang":"ja","is_default":true,"is_commentary":false}]"#,
                "[]",
            ))
            .await
            .unwrap();

        // English-dub-only release: understood audio -> NOT vetoed.
        brain
            .db
            .upsert_release_facts(&make_facts(
                'd',
                0,
                r#"[{"track_idx":2,"codec":"ac3","channels":6,"lang":"en","is_default":true,"is_commentary":false}]"#,
                "[]",
            ))
            .await
            .unwrap();

        // Undetermined-language audio track: never falsely vetoed.
        brain
            .db
            .upsert_release_facts(&make_facts(
                'e',
                0,
                r#"[{"track_idx":2,"codec":"ac3","channels":6,"lang":null,"is_default":true,"is_commentary":false}]"#,
                "[]",
            ))
            .await
            .unwrap();

        let request = StreamResolveRequest {
            preferred_subtitle_lang: Some("en".into()),
            original_language: Some("ja".into()),
            ..v2_request(MediaKind::Movie, "Howl's Moving Castle", None, None)
        };
        let ranked = brain
            .rank_with_goose_v2(
                vec![
                    v2_candidate(
                        "ita_only",
                        "Howl's Moving Castle 2004 4K Hdr 2160p Ac3 5.1 h265",
                        'a',
                        9_500_000_000,
                    ),
                    v2_candidate(
                        "nahom",
                        "Howl's.Moving.Castle.2004.4K.HDR.2160p WEEBDL Ita Eng Jap x265-NAHOM",
                        'b',
                        11_000_000_000,
                    ),
                    v2_candidate(
                        "ja_nosub",
                        "Howl's Moving Castle 2004 2160p HDR10 AC3 5.1",
                        'c',
                        11_000_000_000,
                    ),
                    v2_candidate(
                        "en_dub",
                        "Howl's Moving Castle 2004 1080p BluRay AC3 5.1",
                        'd',
                        9_000_000_000,
                    ),
                    v2_candidate(
                        "und_audio",
                        "Howl's Moving Castle 2004 1080p BluRay AC3 5.1",
                        'e',
                        9_000_000_000,
                    ),
                    v2_candidate(
                        "thora_bd",
                        "Howl's_Moving_Castle_(2004)_[1080p,BluRay,flac,dts,x264]_-_THORA v2",
                        'f',
                        9_500_000_000,
                    ),
                ],
                &request,
                &device,
                Some("ja"),
                (7148, true),
                (None, None),
            )
            .await;

        let by_id = |id: &str| ranked.iter().find(|c| c.id == id).unwrap();
        assert_eq!(
            by_id("ita_only").veto,
            velvet_ranker::VETO_NO_TARGET_SUB_OR_AUDIO,
            "verified Italian-only file must be vetoed even with plays_ok=1"
        );
        assert_eq!(by_id("ita_only").score, i32::MIN);
        assert_eq!(by_id("nahom").veto, 0);
        assert_eq!(
            by_id("ja_nosub").veto,
            0,
            "original-audio remux without subs stays playable for online subs"
        );
        assert_eq!(
            by_id("en_dub").veto,
            0,
            "English dub is understood and never vetoed"
        );
        assert_eq!(
            by_id("und_audio").veto,
            0,
            "undetermined audio track never triggers veto"
        );
        assert_eq!(
            ranked[0].id, "nahom",
            "verified ja+en_sub beats unverified and ja-without-subs"
        );
        assert!(
            by_id("thora_bd").score > by_id("ja_nosub").score,
            "unverified candidate beats verified missing-sub"
        );
        assert!(by_id("ja_nosub").score > by_id("ita_only").score);

        // Native-English movie (Dune) with verified English audio and 0 subs stays top-tier and unvetoed.
        let dune_req = StreamResolveRequest {
            preferred_subtitle_lang: Some("en".into()),
            original_language: Some("en".into()),
            ..v2_request(MediaKind::Movie, "Dune", None, None)
        };
        let dune = brain
            .rank_with_goose_v2(
                vec![
                    v2_candidate(
                        "en_movie",
                        "Dune 2021 1080p BluRay AC3 5.1",
                        'd',
                        9_000_000_000,
                    ),
                    v2_candidate(
                        "ita_movie",
                        "Dune 2021 2160p HDR AC3 5.1",
                        'a',
                        10_000_000_000,
                    ),
                ],
                &dune_req,
                &device,
                Some("en"),
                (9000, true),
                (None, None),
            )
            .await;
        assert_eq!(dune[0].id, "en_movie");
        assert_eq!(dune[0].veto, 0);
        assert_eq!(dune[1].id, "ita_movie");
        assert_eq!(dune[1].veto, velvet_ranker::VETO_NO_TARGET_SUB_OR_AUDIO);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn single_file_movie_dedup_merges_exact_filename_twins_and_preserves_packs() {
        let hash = "c".repeat(40);
        let name = "Howl's.Moving.Castle.2004.4K.HDR.2160p WEEBDL Ita Eng Jap x265-NAHOM.mkv";

        // Twin 1: torrentio Some(0) + torz None with identical basename -> merges into Some(0).
        let mut torz = v2_candidate("torz", name, 'c', 0);
        torz.provider = "torz".into();
        torz.file_idx = None;
        torz.filename = Some(name.into());
        torz.seeders = 96;
        torz.cached = true;
        torz.debrid_provider = Some("premiumize".into());

        let mut torrentio = v2_candidate("torrentio", name, 'c', 11_027_328_532);
        torrentio.provider = "torrentio".into();
        torrentio.file_idx = Some(0);
        torrentio.filename = Some(name.into());
        torrentio.seeders = 40;
        torrentio.cached = false;

        let mut single = vec![torz.clone(), torrentio.clone()];
        merge_single_file_movie_duplicates(&mut single);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].id, "torrentio");
        assert_eq!(single[0].file_idx, Some(0));
        assert_eq!(single[0].seeders, 96);
        assert!(single[0].cached);
        assert_eq!(single[0].debrid_provider.as_deref(), Some("premiumize"));

        // SeaDex stub (provider == "seadex", file_idx == None, filename == None) collapses into
        // the real torrent candidate sharing the same canonical info_hash.
        let mut seadex_stub = v2_candidate("seadex", "[ARC] Dual Audio", 'c', 0);
        seadex_stub.provider = "seadex".into();
        seadex_stub.file_idx = None;
        seadex_stub.filename = None;
        seadex_stub.release_group = Some("ARC".into());
        let mut with_stub = vec![torrentio.clone(), seadex_stub];
        merge_single_file_movie_duplicates(&mut with_stub);
        assert_eq!(with_stub.len(), 1);
        assert_eq!(with_stub[0].id, "torrentio");
        assert_eq!(with_stub[0].release_group.as_deref(), Some("ARC"));

        // TorBox twin keeps file_idx=None so multi-video sample torrents don't hit TorBox NoMatchingFile.
        let mut tb_torz = torz.clone();
        tb_torz.debrid_provider = Some("torbox".into());
        let mut tb_torrentio = torrentio.clone();
        tb_torrentio.debrid_provider = Some("torbox".into());
        let mut tb = vec![tb_torrentio, tb_torz];
        merge_single_file_movie_duplicates(&mut tb);
        assert_eq!(tb.len(), 1);
        assert_eq!(tb[0].file_idx, None);
        assert_eq!(tb[0].size_bytes, 11_027_328_532);

        // Multi-file pack (2 different indexed entries or mismatched filename) is never collapsed.
        let mut pack_0 = v2_candidate("p0", "Miyazaki Collection", 'd', 10_000_000_000);
        pack_0.info_hash = Some(hash.clone());
        pack_0.file_idx = Some(0);
        pack_0.filename = Some("Princess.Mononoke.mkv".into());
        let mut pack_2 = v2_candidate("p2", "Miyazaki Collection", 'd', 10_000_000_000);
        pack_2.info_hash = Some(hash);
        pack_2.file_idx = Some(2);
        pack_2.filename = Some("Howls.Moving.Castle.mkv".into());
        let mut pack_none = torz;
        pack_none.filename = Some("Howls.Moving.Castle.mkv".into());
        let mut pack = vec![pack_0, pack_2, pack_none];
        merge_single_file_movie_duplicates(&mut pack);
        assert_eq!(
            pack.len(),
            3,
            "multi-file movie packs must never be collapsed"
        );
    }

    #[tokio::test]
    async fn seadex_curated_movie_and_romaji_nyaa_survive_title_filter_and_beat_upscale() {
        let dir =
            std::env::temp_dir().join(format!("velvet-movie-seadex-{}", uuid::Uuid::new_v4()));
        let brain = Arc::new(
            BrainState::new(
                BrainConfig {
                    data_dir: dir.clone(),
                    plugins_dir: dir.join("plugins"),
                    ..Default::default()
                },
                velvet_plugins::SecretConfig::default(),
            )
            .await
            .unwrap(),
        );
        let device = DeviceProfile::fire_tv_aftdct31("fire");
        let request = StreamResolveRequest {
            preferred_subtitle_lang: Some("en".into()),
            original_language: Some("ja".into()),
            year: Some(2004),
            ..v2_request(MediaKind::Movie, "Howl's Moving Castle", None, None)
        };
        let mut hints = HashMap::new();
        hints.insert(
            "a".repeat(40),
            velvet_plugins::ScrapeHints {
                curation: Some("best".into()),
                release_group: Some("FraMeSToR".into()),
                ..Default::default()
            },
        );
        let (ranked, _) = brain
            .rank_with_goose_v2_signals(
                vec![
                    v2_candidate(
                        "nahom",
                        "Howl's.Moving.Castle.2004.4K.HDR.2160p WEEBDL Ita Eng Jap x265-NAHOM",
                        'b',
                        11_000_000_000,
                    ),
                    v2_candidate(
                        "seadex_best",
                        "[FraMeSToR] Remux Dual Audio Best",
                        'a',
                        24_000_000_000,
                    ),
                    v2_candidate(
                        "romaji_bd",
                        "[EbP] Hauru no Ugoku Shiro (2004) 1080p BluRay x264",
                        'c',
                        12_000_000_000,
                    ),
                    v2_candidate(
                        "unrelated",
                        "Castle in the Sky 1986 1080p BluRay x264",
                        'd',
                        10_000_000_000,
                    ),
                ],
                &request,
                &device,
                Some("ja"),
                (7148, true),
                (None, None),
                &hints,
                None,
                &["Hauru no Ugoku Shiro".to_string()],
                (false, false),
                false,
            )
            .await;

        assert!(
            ranked.iter().all(|c| c.id != "unrelated"),
            "unrelated film must be filtered out"
        );
        assert!(
            ranked.iter().any(|c| c.id == "romaji_bd"),
            "Romaji alternate title must survive movie filter"
        );
        assert_eq!(
            ranked[0].id, "seadex_best",
            "SeaDex Best movie curation must survive filter and beat NAHOM WEEBDL"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sustained_ok_play_gate_blocks_quick_bails_and_preserves_legacy_clients() {
        // Legacy clients omitting watched_secs stay accepted.
        assert!(http::is_sustained_ok_play(None, None));
        assert!(http::is_sustained_ok_play(None, Some(7200.0)));
        // Feature film (119m): 53s bail rejected; 90s+ accepted.
        assert!(!http::is_sustained_ok_play(Some(53.0), Some(7148.0)));
        assert!(http::is_sustained_ok_play(Some(90.0), Some(7148.0)));
        // Unknown duration: 90s floor.
        assert!(!http::is_sustained_ok_play(Some(89.9), None));
        assert!(http::is_sustained_ok_play(Some(90.0), None));
        // Short 4-minute clip: 25% = 60s.
        assert!(!http::is_sustained_ok_play(Some(50.0), Some(240.0)));
        assert!(http::is_sustained_ok_play(Some(60.0), Some(240.0)));
        // Tiny 20-second clip: 50% = 10s.
        assert!(!http::is_sustained_ok_play(Some(5.0), Some(20.0)));
        assert!(http::is_sustained_ok_play(Some(10.0), Some(20.0)));
    }

    #[test]
    fn native_special_wanted_episodes_exclude_regular_cour_coordinates() {
        let request: StreamResolveRequest = serde_json::from_value(serde_json::json!({
            "media_id":"work:42","kind":"anime","title":"Bebop","ids":{},
            "season":0,"episode":1,"unit":1
        }))
        .unwrap();
        for coords in [(0, 1), (1, 1), (1, 13)] {
            assert_eq!(wanted_episodes(&request, Some(coords)), [(0, 1)]);
        }
        // The first special of a work's second show.
        let request = StreamResolveRequest {
            episode: Some(10_001),
            unit: Some(10_001),
            ..request
        };
        assert_eq!(wanted_episodes(&request, Some((0, 1))), [(0, 1)]);
    }

    #[test]
    fn episode_markers_cover_ranges_and_ignore_lookalikes() {
        assert_eq!(episode_markers("Show.S01E03.1080p"), [(1, 3)]);
        assert_eq!(episode_markers("Show S02E01E02 720p"), [(2, 1), (2, 2)]);
        assert_eq!(
            episode_markers("Show.S01E01-E03.mkv"),
            [(1, 1), (1, 2), (1, 3)]
        );
        assert_eq!(
            episode_markers("Show.S01E09-11"),
            [(1, 9), (1, 10), (1, 11)]
        );
        assert!(episode_markers("Show.S01.Complete.1080p").is_empty());
        assert!(episode_markers("XS01E03").is_empty());
        assert!(episode_markers("Show.S01E0345").is_empty());
        assert_eq!(
            episode_identity("Show.S01E04", None, &[(1, 3)], MediaKind::Anime, None),
            velvet_ranker::IdentityTier::Plausible,
            "anime numbering never vetoes"
        );
    }

    /// Nothing in the background may keep the database open once the state is
    /// gone. Windows refuses to delete a file SQLite has open; elsewhere the
    /// lock file, released after the files are closed, tells.
    #[tokio::test]
    async fn dropping_the_state_closes_the_database() {
        let dir = std::env::temp_dir().join(format!("velvet-teardown-{}", uuid::Uuid::new_v4()));
        let config = BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            ..Default::default()
        };
        let brain = Arc::new(
            BrainState::new(config, SecretConfig::default())
                .await
                .unwrap(),
        );
        // Let every background task reach its idle state.
        tokio::task::yield_now().await;
        drop(brain);
        let lock = std::fs::File::open(dir.join("velvet.db.lock")).unwrap();
        assert!(lock.try_lock().is_ok(), "the database is still open");
        drop(lock);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn resolve_diagnostics_keep_newest_32_attempts() {
        let dir =
            std::env::temp_dir().join(format!("velvet-resolve-trace-{}", uuid::Uuid::new_v4()));
        let brain = Arc::new(
            BrainState::new(
                BrainConfig {
                    data_dir: dir.clone(),
                    plugins_dir: dir.join("plugins"),
                    ..Default::default()
                },
                SecretConfig::default(),
            )
            .await
            .unwrap(),
        );
        for id in 0..35 {
            let result = brain
                .resolve_streams(StreamResolveRequest {
                    media_id: format!("movie:{id}"),
                    ids: velvet_proto::ExternalIds {
                        imdb: Some("tt1234567".into()),
                        ..Default::default()
                    },
                    kind: MediaKind::Movie,
                    title: "Trace title".into(),
                    year: None,
                    season: None,
                    episode: None,
                    device_id: None,
                    preferred_audio_lang: None,
                    preferred_subtitle_lang: None,
                    original_language: None,
                    work_id: None,
                    unit: None,
                    audio_mode: None,
                    screen: None,
                })
                .await
                .unwrap();
            assert!(result.candidates.is_empty());
        }
        let traces = brain.resolve_traces();
        assert_eq!(traces.len(), 32);
        assert_eq!(traces[0].media_id, "movie:34");
        assert_eq!(traces[31].media_id, "movie:3");
        assert_eq!(traces[0].candidate_count, 0);
        assert_eq!(traces[0].cached_count, 0);
        assert!(traces[0].error.is_some());
        drop(brain);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn tmdb_get_text_uses_bearer_for_v4_jwt_and_query_for_v3_key() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        async fn spawn_echo_server() -> (String, tokio::task::JoinHandle<String>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                let _ = sock.write_all(resp.as_bytes()).await;
                raw
            });
            (format!("http://{addr}"), handle)
        }

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("velvet-tmdb-auth-{}-{nanos}", std::process::id()));
        let config = BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            ..Default::default()
        };

        // v4 JWT must use Authorization: Bearer and never leak into query string.
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ0ZXN0In0.c2lnbmF0dXJl";
        let state_jwt = BrainState::new(
            config.clone(),
            SecretConfig {
                tmdb_api_key: Some(jwt.into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (base_jwt, req_jwt) = spawn_echo_server().await;
        state_jwt
            .tmdb_get_text_from(&base_jwt, "/tv/123", &[("language", "en-US")])
            .await
            .unwrap();
        let raw_jwt = req_jwt.await.unwrap();
        assert!(
            raw_jwt.starts_with("GET /tv/123?language=en-US "),
            "{raw_jwt}"
        );
        assert!(
            !raw_jwt.contains("api_key="),
            "v4 JWT must not be sent as ?api_key=: {raw_jwt}"
        );
        assert!(
            raw_jwt.to_ascii_lowercase().contains(&format!(
                "authorization: bearer {}",
                jwt.to_ascii_lowercase()
            )),
            "v4 JWT must be sent via Authorization: Bearer: {raw_jwt}"
        );

        // v3 API key must use ?api_key= query parameter.
        let state_v3 = BrainState::new(
            config,
            SecretConfig {
                tmdb_api_key: Some("abc123v3key".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (base_v3, req_v3) = spawn_echo_server().await;
        state_v3
            .tmdb_get_text_from(&base_v3, "/tv/123", &[("language", "en-US")])
            .await
            .unwrap();
        let raw_v3 = req_v3.await.unwrap();
        assert!(raw_v3.contains("api_key=abc123v3key"), "{raw_v3}");
        assert!(raw_v3.contains("language=en-US"), "{raw_v3}");
        assert!(
            !raw_v3.to_ascii_lowercase().contains("authorization:"),
            "{raw_v3}"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn search_results_get_final_artwork_paths_without_waiting_for_downloads() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("velvet-defer-{}-{nanos}", std::process::id()));
        let config = BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            ..Default::default()
        };
        let state = Arc::new(
            BrainState::new(config, SecretConfig::default())
                .await
                .unwrap(),
        );
        let mut found = item("movie:5", MediaKind::Movie);
        // Unresolvable host: a blocking materialization would take the full
        // DNS/connect timeout; the deferred path answers instantly.
        let poster = "https://velvet-test.invalid/poster.jpg";
        found.poster_path = Some(poster.into());
        found.backdrop_path = Some("https://velvet-test.invalid/backdrop.jpg".into());
        found.clearlogo_path = Some("/api/v1/artwork/clearlogo/already-local.webp".into());
        let started = Instant::now();
        let out = state.defer_catalog_items(vec![found]).await;
        if std::env::var_os("VELVET_PERF_GATES").is_some() {
            assert!(started.elapsed() < Duration::from_millis(50));
        }
        let expected = brain_artwork_path(ArtworkVariant::Poster, &sha256_hex(poster.as_bytes()));
        assert_eq!(out[0].poster_path.as_deref(), Some(expected.as_str()));
        assert!(
            out[0]
                .backdrop_path
                .as_deref()
                .unwrap()
                .starts_with("/api/v1/artwork/backdrop/")
        );
        assert_eq!(
            out[0].clearlogo_path.as_deref(),
            Some("/api/v1/artwork/clearlogo/already-local.webp")
        );
        // The artwork route can fetch it through on first request.
        let key = format!("poster/{}", sha256_hex(poster.as_bytes()));
        assert_eq!(
            state
                .pending_artwork
                .lock()
                .unwrap()
                .get(&key)
                .map(String::as_str),
            Some(poster)
        );
        // New to the catalog: stored immediately so detail lookups find it.
        let stored = state.db.get_catalog_item("movie:5").await.unwrap().unwrap();
        assert_eq!(stored.poster_path.as_deref(), Some(expected.as_str()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn demo_rail_deletion_prevents_merging_with_warm_rail() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("velvet-demo-purge-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = VelvetDb::open(dir.join("velvet.db")).await.unwrap();
        demo::install_demo_catalog(&db, &dir).await.unwrap();

        let live_movie = item("movie:999999", MediaKind::Movie);
        db.replace_demo_with_warm_rail(
            &HomeRail {
                id: "warm-movies".into(),
                section: "movies".into(),
                title: "Movies".into(),
                card_style: CardStyle::Poster,
                items: vec![live_movie],
            },
            0,
            "demo-movies",
        )
        .await
        .unwrap();

        let snap = db.build_home_snapshot("Test").await.unwrap();
        let movies = snap
            .rails
            .iter()
            .find(|r| r.section == "movies" && !r.id.starts_with("continue-"))
            .unwrap();
        let ids: Vec<&str> = movies.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            ["movie:999999"],
            "demo-movies must not merge into warm-movies"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn merge_hydrated_promotes_anime_genre_for_shows_but_not_movies() {
        let mut detailed_show = item("series:10", MediaKind::Series);
        detailed_show.genres = vec!["Animation".into(), "Anime".into()];
        let merged_show = merge_hydrated(None, detailed_show, "series:10", MediaKind::Series);
        assert_eq!(merged_show.kind, MediaKind::Anime);

        let mut detailed_movie = item("movie:10", MediaKind::Movie);
        detailed_movie.genres = vec!["Animation".into(), "Anime".into()];
        let merged_movie = merge_hydrated(None, detailed_movie, "movie:10", MediaKind::Movie);
        assert_eq!(merged_movie.kind, MediaKind::Movie);
    }

    #[tokio::test]
    async fn remove_restore_and_tombstoned_upsert_control_tv_broadcasts() {
        use chrono::TimeZone;

        let dir = std::env::temp_dir().join(format!("velvet-history-hub-{}", uuid::Uuid::new_v4()));
        let brain = Arc::new(
            BrainState::new(
                BrainConfig {
                    data_dir: dir.clone(),
                    plugins_dir: dir.join("plugins"),
                    ..Default::default()
                },
                SecretConfig::default(),
            )
            .await
            .unwrap(),
        );
        let (tv_conn, mut tv_rx) = brain.hub.connect().unwrap();
        brain
            .hub
            .register_device(tv_conn, DeviceProfile::fire_tv_aftdct31("tv-hist"));
        while tv_rx.try_recv().is_ok() {}

        let prog = WatchProgress {
            media_id: "movie:500".into(),
            kind: MediaKind::Movie,
            title: "Solaris".into(),
            season: None,
            episode: None,
            position_secs: 1200.0,
            duration_secs: Some(6000.0),
            percent: 20.0,
            watched: false,
            last_played: chrono::Utc
                .with_ymd_and_hms(2026, 10, 10, 12, 0, 0)
                .unwrap(),
        };
        brain.upsert_progress(prog.clone()).await.unwrap();
        assert!(tv_rx.try_recv().unwrap().contains("watch_progress"));

        // Duplicate upsert (0 rows changed) must not rebroadcast.
        brain.upsert_progress(prog.clone()).await.unwrap();
        assert!(tv_rx.try_recv().is_err());

        // Remove broadcasts history_removed.
        let removed = brain.remove_history("movie:500").await.unwrap();
        assert_eq!(removed.removed_rows, 1);
        let removed_msg = tv_rx.try_recv().unwrap();
        assert!(removed_msg.contains("\"type\":\"history_removed\""));
        assert!(removed_msg.contains("movie:500"));

        // Stale upsert blocked by tombstone must not broadcast.
        brain.upsert_progress(prog.clone()).await.unwrap();
        assert!(tv_rx.try_recv().is_err());

        // Restore broadcasts latest_progress.
        let restored = brain
            .restore_history(&removed.removal_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.restored_rows, 1);
        let restored_msg = tv_rx.try_recv().unwrap();
        assert!(restored_msg.contains("watch_progress"));
        assert!(restored_msg.contains("movie:500"));

        drop(brain);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn subtitle_hint_prefers_explicit_index_and_active_peer_stream() {
        let dir = std::env::temp_dir().join(format!("velvet-subhint-{}", uuid::Uuid::new_v4()));
        let brain = Arc::new(
            BrainState::new(
                BrainConfig {
                    data_dir: dir.clone(),
                    plugins_dir: dir.join("plugins"),
                    ..Default::default()
                },
                SecretConfig::default(),
            )
            .await
            .unwrap(),
        );
        let hash = "a".repeat(40);
        let episode_key = preflight::file_key(MediaKind::Series, None, Some(1), Some(2));
        let explicit_key = preflight::file_key(MediaKind::Series, Some(5), Some(1), Some(2));
        assert_ne!(episode_key, explicit_key);

        let mut old_episode = remux_facts('a');
        old_episode.file_idx = episode_key;
        old_episode.os_file_hash = Some("1111111111111111".into());
        brain.db.upsert_release_facts(&old_episode).await.unwrap();

        let mut new_explicit = remux_facts('a');
        new_explicit.file_idx = explicit_key;
        new_explicit.os_file_hash = Some("2222222222222222".into());
        brain.db.upsert_release_facts(&new_explicit).await.unwrap();

        let req = SubtitleSearchRequest {
            playback_id: None,
            audio_index: None,
            kind: MediaKind::Series,
            tmdb_id: Some(10),
            imdb_id: Some("tt0000010".into()),
            season: Some(1),
            episode: Some(2),
            languages: vec!["en".into()],
            filename: None,
            info_hash: Some(hash.clone()),
            file_idx: Some(5),
        };

        // Without peer memory, explicit file_idx wins over an older unconfirmed episode-key row.
        let hint = brain.subtitle_hint(&req, None).await;
        assert_eq!(hint.os_hash.as_deref(), Some("2222222222222222"));

        // When a TV switches to a newly remembered unprobed explicit index (file_idx = 9),
        // an older probed episode-key row must NOT lend its OpenSubtitles hash to the new stream.
        let peer = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
            192, 168, 1, 50,
        )));
        let unprobed_key = preflight::file_key(MediaKind::Series, Some(9), Some(1), Some(2));
        brain
            .subsync
            .remember_stream(&hash, episode_key, peer, "https://cdn.example/old.mkv", &[]);
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        brain.subsync.remember_stream(
            &hash,
            unprobed_key,
            peer,
            "https://cdn.example/new.mkv",
            &[],
        );
        let switched = SubtitleSearchRequest {
            file_idx: Some(9),
            ..req
        };
        let hint_switched = brain.subtitle_hint(&switched, peer).await;
        assert_eq!(hint_switched.os_hash, None);

        drop(brain);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn subtitle_hint_and_sync_never_trust_synthetic_episode_key_facts() {
        let dir = std::env::temp_dir().join(format!(
            "velvet-sub-hint-episode-key-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        let brain = Arc::new(
            BrainState::new(
                BrainConfig {
                    data_dir: dir.clone(),
                    plugins_dir: dir.join("plugins"),
                    ..Default::default()
                },
                SecretConfig::default(),
            )
            .await
            .unwrap(),
        );
        let hash = "b".repeat(40);
        let episode_key = preflight::file_key(MediaKind::Series, None, Some(1), Some(2));
        let explicit_key = preflight::file_key(MediaKind::Series, Some(5), Some(1), Some(2));
        assert!(preflight::is_episode_key(episode_key));
        assert!(!preflight::is_episode_key(explicit_key));
        assert!(!preflight::is_episode_key(-1));

        // Seed a settled episode-key facts row (simulating an earlier play before restart or
        // another file in the same series torrent writing the shared episode_key row).
        let mut ep_facts = remux_facts('b');
        ep_facts.file_idx = episode_key;
        ep_facts.os_file_hash = Some("1111111111111111".into());
        ep_facts.has_cues = preflight::CuesState::Absent.as_db();
        brain.db.upsert_release_facts(&ep_facts).await.unwrap();

        let peer = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
            192, 168, 1, 51,
        )));
        let req = SubtitleSearchRequest {
            playback_id: None,
            audio_index: None,
            kind: MediaKind::Series,
            tmdb_id: Some(10),
            imdb_id: Some("tt0000010".into()),
            season: Some(1),
            episode: Some(2),
            languages: vec!["en".into()],
            filename: None,
            info_hash: Some(hash.clone()),
            file_idx: Some(2),
        };
        let make_sub = || velvet_proto::ExternalSubtitle {
            id: "sub-1".into(),
            provider: "opensubtitles".into(),
            language: "en".into(),
            language_name: "English".into(),
            label: "English".into(),
            format: "srt".into(),
            mime_type: "application/x-subrip".into(),
            url: "/api/v1/subtitles/file/token-1".into(),
            hearing_impaired: false,
            forced: false,
            hash_match: false,
            sync_id: None,
        };

        // 1. Without peer memory, a synthetic episode_key row must never supply an OpenSubtitles hash.
        assert_eq!(brain.subtitle_hint(&req, None).await.os_hash, None);

        // 2. With an active play remembered under episode_key (including after restart/switch),
        //    subtitle_hint returns no hash and lease_subtitle_sync does NOT inherit the episode_key
        //    has_cues=Absent veto — it still issues a Cue-Clock lease for the live stream.
        brain.subsync.remember_stream(
            &hash,
            episode_key,
            peer,
            "https://cdn.example/file2.mkv",
            &[],
        );
        assert_eq!(brain.subtitle_hint(&req, peer).await.os_hash, None);
        let mut subs_ep = vec![make_sub()];
        brain.lease_subtitle_sync(&req, &mut subs_ep, peer).await;
        assert!(
            subs_ep[0].sync_id.is_some(),
            "synthetic episode_key must still lease Cue-Clock against the live stream"
        );

        // 3. Confirmed explicit file_idx (>= 0) still supplies its exact OpenSubtitles hash
        //    and respects its own has_cues=Absent veto.
        let mut explicit_facts = remux_facts('b');
        explicit_facts.file_idx = explicit_key;
        explicit_facts.os_file_hash = Some("5555555555555555".into());
        explicit_facts.has_cues = preflight::CuesState::Absent.as_db();
        brain
            .db
            .upsert_release_facts(&explicit_facts)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        brain.subsync.remember_stream(
            &hash,
            explicit_key,
            peer,
            "https://cdn.example/file5.mkv",
            &[],
        );
        let req_explicit = SubtitleSearchRequest {
            file_idx: Some(5),
            ..req
        };
        assert_eq!(
            brain
                .subtitle_hint(&req_explicit, peer)
                .await
                .os_hash
                .as_deref(),
            Some("5555555555555555")
        );
        let mut subs_explicit = vec![make_sub()];
        brain
            .lease_subtitle_sync(&req_explicit, &mut subs_explicit, peer)
            .await;
        assert!(
            subs_explicit[0].sync_id.is_none(),
            "confirmed explicit file_idx row with has_cues=Absent vetoes sync"
        );

        drop(brain);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn native_anime_media_ids_resolve_imdb_tmdb_and_span_for_subtitles() {
        let dir = std::env::temp_dir().join(format!("velvet-native-subs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("plugins")).unwrap();
        let brain = Arc::new(
            BrainState::new(
                BrainConfig {
                    data_dir: dir.clone(),
                    plugins_dir: dir.join("plugins"),
                    ..Default::default()
                },
                SecretConfig::default(),
            )
            .await
            .unwrap(),
        );

        // Chainsaw Man S1 (`al:127230`) stored in works + entity_aliases, while `catalog_items`
        // holds an unhydrated `al:127230` row and the TMDb/IMDb ids on `anime:114410`.
        let work_id = brain
            .db
            .create_work(&velvet_proto::works::WorkRecord::new(
                velvet_proto::works::EntityKind::Cour,
                velvet_proto::works::WorkDomain::Anime,
                "Chainsaw Man",
            ))
            .await
            .unwrap();
        let mut al_alias =
            velvet_proto::works::EntityAlias::new("anilist", "anime", "127230", work_id);
        al_alias.state = velvet_proto::works::AliasState::Confirmed;
        brain.db.upsert_alias(&al_alias).await.unwrap();

        let mut tmdb_alias = velvet_proto::works::EntityAlias::new("tmdb", "tv", "114410", work_id);
        tmdb_alias.state = velvet_proto::works::AliasState::Confirmed;
        tmdb_alias.span = Some(velvet_proto::works::AliasSpan {
            season: Some(1),
            ep_start: Some(1),
            ep_end: Some(12),
            work_ep_start: Some(1),
        });
        brain.db.upsert_alias(&tmdb_alias).await.unwrap();

        // Unhydrated `al:127230` + hydrated `anime:114410` in catalog_items (matches production DB).
        let unhydrated: MediaItem = serde_json::from_value(serde_json::json!({
            "id": "al:127230",
            "ids": {},
            "kind": "anime",
            "title": "Chainsaw Man",
            "year": 2022,
            "overview": "",
            "genres": [],
            "original_language": "ja",
            "palette": velvet_proto::AdaptivePalette::default(),
            "work_id": work_id,
        }))
        .unwrap();
        let hydrated = MediaItem {
            id: "anime:114410".into(),
            ids: ExternalIds {
                tmdb: Some(114410),
                imdb: Some("tt13616990".into()),
                trakt: None,
            },
            ..unhydrated.clone()
        };
        brain
            .db
            .upsert_catalog_items(&[unhydrated.clone(), hydrated])
            .await
            .unwrap();

        assert_eq!(
            brain.imdb_and_tmdb_for_media("al:127230").await,
            (Some("tt13616990".into()), Some(114410))
        );
        assert_eq!(
            brain
                .subtitle_coordinates_for_media("al:127230", Some(1), Some(10))
                .await,
            (
                MediaKind::Anime,
                Some("tt13616990".into()),
                Some(114410),
                Some(1),
                Some(10)
            )
        );

        // Cour 2 with a shifted TMDb span (`season=2, ep_start=13, work_ep_start=1`) maps
        // work-relative episode 4 to TMDb S2 E16.
        let cour2 = brain
            .db
            .create_work(&velvet_proto::works::WorkRecord::new(
                velvet_proto::works::EntityKind::Cour,
                velvet_proto::works::WorkDomain::Anime,
                "Example Cour 2",
            ))
            .await
            .unwrap();
        let mut c2_al = velvet_proto::works::EntityAlias::new("anilist", "anime", "999002", cour2);
        c2_al.state = velvet_proto::works::AliasState::Confirmed;
        brain.db.upsert_alias(&c2_al).await.unwrap();
        let mut c2_tmdb = velvet_proto::works::EntityAlias::new("tmdb", "tv", "114410", cour2);
        c2_tmdb.state = velvet_proto::works::AliasState::Confirmed;
        c2_tmdb.span = Some(velvet_proto::works::AliasSpan {
            season: Some(2),
            ep_start: Some(13),
            ep_end: Some(24),
            work_ep_start: Some(1),
        });
        brain.db.upsert_alias(&c2_tmdb).await.unwrap();
        assert_eq!(
            brain
                .subtitle_coordinates_for_media("al:999002", Some(1), Some(4))
                .await,
            (
                MediaKind::Anime,
                Some("tt13616990".into()),
                Some(114410),
                Some(2),
                Some(16)
            )
        );

        // Movie part on a native work resolves as Movie with no season/episode.
        let film = brain
            .db
            .create_work(&velvet_proto::works::WorkRecord::new(
                velvet_proto::works::EntityKind::Movie,
                velvet_proto::works::WorkDomain::Anime,
                "Chainsaw Man Movie",
            ))
            .await
            .unwrap();
        let mut film_imdb =
            velvet_proto::works::EntityAlias::new("imdb", "movie", "tt30472557", film);
        film_imdb.state = velvet_proto::works::AliasState::Confirmed;
        brain.db.upsert_alias(&film_imdb).await.unwrap();
        assert_eq!(
            brain
                .subtitle_coordinates_for_media(&format!("work:{film}"), None, None)
                .await,
            (
                MediaKind::Movie,
                Some("tt30472557".into()),
                None,
                None,
                None
            )
        );

        // Two distinct TMDb TV aliases on one work (show A covering 1..=12, show B covering 13..=24):
        // unit 14 must resolve coherently to show B's TMDb & IMDb, never pairing show A's ID with show B's span.
        let split = brain
            .db
            .create_work(&velvet_proto::works::WorkRecord::new(
                velvet_proto::works::EntityKind::Series,
                velvet_proto::works::WorkDomain::Anime,
                "Split Franchise",
            ))
            .await
            .unwrap();
        let mut s_a = velvet_proto::works::EntityAlias::new("tmdb", "tv", "114410", split);
        s_a.state = velvet_proto::works::AliasState::Confirmed;
        s_a.span = Some(velvet_proto::works::AliasSpan {
            season: Some(1),
            ep_start: Some(1),
            ep_end: Some(12),
            work_ep_start: Some(1),
        });
        brain.db.upsert_alias(&s_a).await.unwrap();
        let mut s_b = velvet_proto::works::EntityAlias::new("tmdb", "tv", "222222", split);
        s_b.state = velvet_proto::works::AliasState::Confirmed;
        s_b.span = Some(velvet_proto::works::AliasSpan {
            season: Some(1),
            ep_start: Some(1),
            ep_end: Some(12),
            work_ep_start: Some(13),
        });
        brain.db.upsert_alias(&s_b).await.unwrap();
        let show_b = MediaItem {
            id: "anime:222222".into(),
            ids: ExternalIds {
                tmdb: Some(222222),
                imdb: Some("tt22222222".into()),
                trakt: None,
            },
            ..unhydrated.clone()
        };
        brain.db.upsert_catalog_items(&[show_b]).await.unwrap();
        assert_eq!(
            brain
                .subtitle_coordinates_for_media(&format!("work:{split}"), Some(1), Some(14))
                .await,
            (
                MediaKind::Anime,
                Some("tt22222222".into()),
                Some(222222),
                Some(1),
                Some(2)
            )
        );

        // Wrestling Special with a TMDb movie alias respects the opt-in gate and resolves as Movie when on.
        let ple = brain
            .db
            .create_work(&velvet_proto::works::WorkRecord::new(
                velvet_proto::works::EntityKind::Special,
                velvet_proto::works::WorkDomain::Wrestling,
                "WrestleMania",
            ))
            .await
            .unwrap();
        let mut ple_tmdb = velvet_proto::works::EntityAlias::new("tmdb", "movie", "555555", ple);
        ple_tmdb.state = velvet_proto::works::AliasState::Confirmed;
        brain.db.upsert_alias(&ple_tmdb).await.unwrap();
        assert_eq!(
            brain
                .subtitle_coordinates_for_media(&format!("work:{ple}"), None, None)
                .await,
            (MediaKind::Series, None, None, None, None),
            "wrestling subtitle lookup stays silent while wrestling is off"
        );

        drop(brain);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn background_job_guard_releases_key_when_spawned_task_is_aborted() {
        let dir = std::env::temp_dir().join(format!(
            "velvet-brain-job-guard-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let cfg = BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            ..BrainConfig::default()
        };
        let brain = Arc::new(BrainState::new(cfg, SecretConfig::default()).await.unwrap());

        let guard = brain
            .try_begin_job("test:abortable")
            .expect("first claim succeeds");
        assert!(
            brain.try_begin_job("test:abortable").is_none(),
            "duplicate claim is rejected while held"
        );

        let handle = tokio::spawn(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });
        handle.abort();
        let _ = handle.await;

        assert!(
            brain.try_begin_job("test:abortable").is_some(),
            "aborting the task releases the job key via Drop"
        );

        drop(brain);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pairing_link_tokens_expire_and_consume_once() {
        let store = PairingLinkTokens::default();
        let t0 = Instant::now();
        let token = store.mint(t0, PAIRING_LINK_TTL).unwrap();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        // Expired token cannot be consumed.
        assert!(!store.consume(&token, t0 + PAIRING_LINK_TTL + Duration::from_secs(1)));

        let fresh = store.mint(t0, PAIRING_LINK_TTL).unwrap();
        assert!(store.consume(&fresh, t0 + Duration::from_secs(10)));
        // Single-use: second consume fails.
        assert!(!store.consume(&fresh, t0 + Duration::from_secs(11)));
    }

    #[test]
    fn pairing_rate_limiter_buckets_ipv6_64_and_caps_global_and_map_growth() {
        let mut limiter = PairingRateLimiter::default();
        let t0 = Instant::now();
        // Rotating IIDs inside the same IPv6 /64 share the 5/min bucket.
        for i in 1u16..=5 {
            let ip: IpAddr = format!("2001:db8:abcd:1234::{i}").parse().unwrap();
            assert!(limiter.note_attempt(ip, t0, true));
        }
        let sixth: IpAddr = "2001:db8:abcd:1234::ffff".parse().unwrap();
        assert!(
            !limiter.note_attempt(sixth, t0, true),
            "6th attempt in same IPv6 /64 must be rate limited"
        );
        // Distinct IPv6 /64 still gets its own budget until the global cap hits.
        let other_prefix: IpAddr = "2001:db8:abcd:5678::1".parse().unwrap();
        assert!(limiter.note_attempt(other_prefix, t0, true));

        // Distributed spray across distinct IPv4s stops at the global 60/min ceiling.
        for i in 1u32..=(PAIRING_GLOBAL_ATTEMPTS_PER_MINUTE as u32 - 6) {
            let ip = IpAddr::V4(Ipv4Addr::new(10, 0, (i >> 8) as u8, (i & 0xff) as u8));
            assert!(limiter.note_attempt(ip, t0, true));
        }
        let over_global = IpAddr::V4(Ipv4Addr::new(10, 1, 0, 1));
        assert!(
            !limiter.note_attempt(over_global, t0, true),
            "global ceiling must halt distributed short-code brute force"
        );
        // High-entropy 256-bit link token exchanges bypass the global short-code cap
        // (while still enforcing per-bucket limits) so noisy LAN peers cannot DoS `pair-url`.
        assert!(
            limiter.note_attempt(over_global, t0, false),
            "256-bit pairing link exchange must not be blocked by short-code global spray"
        );
        assert!(limiter.buckets.len() <= MAX_PAIRING_BUCKETS);
    }
}
