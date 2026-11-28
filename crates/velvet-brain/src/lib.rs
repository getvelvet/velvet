pub mod config;
pub mod demo;
pub mod http;
pub mod iroh_rpc;
pub mod remote;
pub mod series;

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use config::BrainConfig;
use futures::StreamExt;
use remote::RemoteHub;
use velvet_artwork::{
    ArtworkVariant, CachedArtwork, extract_adaptive_palette_from_path, fetch_and_cache,
    public_artwork_client, sha256_hex,
};
use velvet_db::VelvetDb;
use velvet_plugins::{PluginHost, SecretConfig};
use velvet_proto::{
    AdaptivePalette, CardStyle, DeviceProfile, HomeRail, HomeSnapshot, MediaItem, MediaKind,
    PairingInfo, StreamCandidate, StreamResolveRequest, StreamResolveResponse, WatchProgress,
};

pub struct BrainState {
    pub config: BrainConfig,
    pub secrets: SecretConfig,
    pub db: VelvetDb,
    pub plugins: PluginHost,
    pub hub: RemoteHub,
    pub http: reqwest::Client,
    /// Public-IP-only client with per-hop redirect validation for artwork.
    pub artwork_http: reqwest::Client,
    pub started: Instant,
    pub iroh_endpoint_id: RwLock<Option<String>>,
    pair_code: RwLock<String>,
    pairing_attempts: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
    catalog_lock: tokio::sync::Mutex<()>,
    /// Adaptive palettes by cached artwork key: warm feeds never re-decode
    /// a poster just to recompute its palette.
    palette_cache: Mutex<HashMap<String, AdaptivePalette>>,
    /// Brain artwork URLs handed out before their file was cached (deferred
    /// episode stills): `variant/sha256` -> upstream URL, fetched through on
    /// first request by the artwork route.
    pending_artwork: Mutex<HashMap<String, String>>,
    /// Keys of background jobs in flight (feed refreshes, still prewarms) so
    /// repeated requests never stack duplicate work.
    background_jobs: Mutex<HashSet<String>>,
}

/// Bound for the in-memory palette / pending-artwork maps (cleared when full).
const MEMO_CAPACITY: usize = 16_384;

/// Pairing exchange attempts allowed per client IP per minute.
pub const PAIRING_ATTEMPTS_PER_MINUTE: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingError {
    RateLimited,
    InvalidCode,
    InvalidPeer,
    Storage(String),
}

impl std::fmt::Display for PairingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RateLimited => write!(f, "too many pairing attempts; wait a minute"),
            Self::InvalidCode => write!(f, "invalid pairing code"),
            Self::InvalidPeer => write!(f, "invalid iroh node id"),
            Self::Storage(err) => write!(f, "failed to store enrollment: {err}"),
        }
    }
}

impl BrainState {
    pub async fn new(config: BrainConfig, secrets: SecretConfig) -> Result<Self> {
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
        let plugins = PluginHost::load_from_dir(&config.plugins_dir, secrets.clone()).await?;
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(6))
            .user_agent(concat!("velvet-brain/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("failed to build HTTP client")?;
        let artwork_http = public_artwork_client()?;
        Ok(Self {
            config,
            secrets,
            db,
            plugins,
            hub: RemoteHub::default(),
            http,
            artwork_http,
            started: Instant::now(),
            iroh_endpoint_id: RwLock::new(None),
            pair_code: RwLock::new(pair_code),
            pairing_attempts: Mutex::new(HashMap::new()),
            catalog_lock: tokio::sync::Mutex::new(()),
            palette_cache: Mutex::new(HashMap::new()),
            pending_artwork: Mutex::new(HashMap::new()),
            background_jobs: Mutex::new(HashSet::new()),
        })
    }

    pub async fn initialize(&self) -> Result<()> {
        for profile in self.db.devices().await.unwrap_or_default() {
            self.hub.register_disconnected_device(profile);
        }
        if let Some(path) = &self.config.import_redlight {
            let stats = self.db.import_redlight_watched_db(path).await?;
            tracing::info!(?stats, path = %path.display(), "imported Red Light watched.db");
        }
        Ok(())
    }

    pub fn set_iroh_endpoint_id(&self, endpoint_id: String) {
        *self.iroh_endpoint_id.write().unwrap() = Some(endpoint_id);
    }

    pub fn pairing_info(&self) -> PairingInfo {
        let lan_url = self
            .config
            .lan_url
            .clone()
            .unwrap_or_else(|| infer_lan_url(&self.config.bind_addr));
        PairingInfo {
            brain_name: self.config.name.clone(),
            iroh_endpoint_id: self
                .iroh_endpoint_id
                .read()
                .unwrap()
                .clone()
                .unwrap_or_default(),
            remote_url: format!("{}/remote", lan_url.trim_end_matches('/')),
            lan_url,
            tailscale_url: self.config.tailscale_url.clone(),
            pair_code: self.pair_code.read().unwrap().clone(),
        }
    }

    /// One-time pairing exchange: validates the active code (rate limited per
    /// IP), issues a random 256-bit bearer token, stores only its SHA-256, and
    /// rotates the code so it cannot be replayed.
    pub async fn exchange_pairing(
        &self,
        client_ip: IpAddr,
        code: &str,
        device_name: &str,
        iroh_node_id: Option<&str>,
    ) -> Result<String, PairingError> {
        if !self.note_pairing_attempt(client_ip, Instant::now()) {
            return Err(PairingError::RateLimited);
        }
        let expected = self.pair_code.read().unwrap().clone();
        if !constant_time_eq(code.trim().as_bytes(), expected.as_bytes()) {
            return Err(PairingError::InvalidCode);
        }
        let iroh_node_id = match iroh_node_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => Some(
                raw.parse::<iroh::PublicKey>()
                    .map_err(|_| PairingError::InvalidPeer)?
                    .to_string(),
            ),
            None => None,
        };
        let token = generate_device_token();
        let name: String = device_name.trim().chars().take(64).collect();
        let name = if name.is_empty() { "Velvet device".to_string() } else { name };
        self.db
            .enroll_device(&sha256_hex(token.as_bytes()), &name, iroh_node_id.as_deref())
            .await
            .map_err(|err| PairingError::Storage(err.to_string()))?;
        let next = generate_pair_code();
        let _ = self.db.kv_set("pair_code", &next).await;
        *self.pair_code.write().unwrap() = next;
        Ok(token)
    }

    /// Sliding one-minute window per IP. Returns false once the budget is spent.
    fn note_pairing_attempt(&self, ip: IpAddr, now: Instant) -> bool {
        let mut attempts = self.pairing_attempts.lock().unwrap();
        if attempts.len() > 4096 {
            attempts.retain(|_, q| q.back().is_some_and(|t| now.duration_since(*t) < Duration::from_secs(60)));
        }
        let queue = attempts.entry(ip).or_default();
        while queue
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            queue.pop_front();
        }
        if queue.len() >= PAIRING_ATTEMPTS_PER_MINUTE {
            return false;
        }
        queue.push_back(now);
        true
    }

    /// True when `token` was issued by the pairing exchange.
    pub async fn token_authorized(&self, token: &str) -> bool {
        let token = token.trim();
        if token.len() < 32 || token.len() > 256 {
            return false;
        }
        self.db
            .is_token_enrolled(&sha256_hex(token.as_bytes()))
            .await
            .unwrap_or(false)
    }

    pub async fn home_snapshot(&self) -> Result<HomeSnapshot> {
        self.ensure_warm_catalog().await?;
        self.db.build_home_snapshot(&self.config.name).await
    }

    pub async fn ensure_warm_catalog(&self) -> Result<()> {
        if self.db.catalog_rail_count().await? > 0 {
            return Ok(());
        }
        let _guard = self.catalog_lock.lock().await;
        if self.db.catalog_rail_count().await? > 0 {
            return Ok(());
        }
        self.refresh_warm_catalog_inner().await
    }

    pub async fn refresh_warm_catalog(&self) -> Result<()> {
        let _guard = self.catalog_lock.lock().await;
        self.refresh_warm_catalog_inner().await
    }

    async fn refresh_warm_catalog_inner(&self) -> Result<()> {
        let mut inserted = false;
        for (position, section, feed, title) in [
            (0, "movies", "trending_movies", "Movies"),
            (1, "tv", "trending_tv", "TV Shows"),
            (2, "anime", "trending_anime", "Anime"),
        ] {
            match self.plugins.fetch_feed(feed, 1).await {
                Ok(items) if !items.is_empty() => {
                    let items = self.materialize_catalog_items(items).await;
                    self.db
                        .upsert_home_rail(
                            &HomeRail {
                                id: format!("warm-{section}"),
                                section: section.into(),
                                title: title.into(),
                                card_style: CardStyle::Poster,
                                items,
                            },
                            position,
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
        // Hydrate any Continue Watching items (e.g. imported from Red Light watched.db)
        // that don't yet have TMDb artwork/metadata in catalog_items.
        self.hydrate_continue_watching_metadata().await;
        Ok(())
    }

    pub async fn hydrate_continue_watching_metadata(&self) {
        let Ok(snap) = self.db.build_home_snapshot(&self.config.name).await else {
            return;
        };
        let mut seen = std::collections::HashSet::new();
        let mut missing: Vec<(String, MediaKind, u64)> = Vec::new();
        for rail in snap.rails.iter().filter(|r| r.id.starts_with("continue-")) {
            for it in &rail.items {
                if it.poster_path.is_none() && it.backdrop_path.is_none() {
                    if let Some(tmdb_id) = it.ids.tmdb {
                        if seen.insert(it.id.clone()) {
                            missing.push((it.id.clone(), it.kind, tmdb_id));
                        }
                    }
                }
            }
        }
        if missing.is_empty() {
            return;
        }
        let mut hydrated = Vec::new();
        for (orig_id, kind, tmdb_id) in missing {
            let tmdb_kind = match kind {
                MediaKind::Movie => "movie",
                MediaKind::Series | MediaKind::Anime => "tv",
            };
            let feed = format!("details:{tmdb_kind}:{tmdb_id}");
            if let Ok(mut items) = self.plugins.fetch_feed(&feed, 1).await {
                if let Some(mut item) = items.drain(..).next() {
                    item.id = orig_id;
                    if item.kind != MediaKind::Anime {
                        item.kind = kind;
                    }
                    if item.landscape_path.is_none() {
                        item.landscape_path = item.backdrop_path.clone();
                    }
                    hydrated.push(item);
                }
            }
        }
        if !hydrated.is_empty() {
            let materialized = self.materialize_catalog_items(hydrated).await;
            let _ = self.db.upsert_catalog_items(&materialized).await;
        }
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
        let poster = self
            .cache_remote_artwork(ArtworkVariant::Poster, item.poster_path.as_deref())
            .await;
        if let Some(cached) = &poster {
            item.poster_path = Some(brain_artwork_path(cached.variant, &cached.sha256));
        }
        let landscape = self
            .cache_remote_artwork(ArtworkVariant::Landscape, item.landscape_path.as_deref())
            .await;
        if let Some(cached) = &landscape {
            item.landscape_path = Some(brain_artwork_path(cached.variant, &cached.sha256));
        }
        let backdrop = self
            .cache_remote_artwork(ArtworkVariant::Backdrop, item.backdrop_path.as_deref())
            .await;
        if let Some(cached) = &backdrop {
            item.backdrop_path = Some(brain_artwork_path(cached.variant, &cached.sha256));
        }
        let clearlogo = self
            .cache_remote_artwork(ArtworkVariant::Clearlogo, item.clearlogo_path.as_deref())
            .await;
        if let Some(cached) = &clearlogo {
            item.clearlogo_path = Some(brain_artwork_path(cached.variant, &cached.sha256));
        }

        if let Some(palette_source) = poster.as_ref().or(backdrop.as_ref()).or(landscape.as_ref()) {
            if let Some(palette) = self.palette_for(palette_source).await {
                item.palette = palette;
            }
        }
        item
    }

    /// Memoized adaptive palette for a cached artwork file.
    async fn palette_for(&self, cached: &CachedArtwork) -> Option<AdaptivePalette> {
        let key = format!("{}/{}", cached.variant.as_str(), cached.sha256);
        if let Some(palette) = self.palette_cache.lock().unwrap().get(&key) {
            return Some(*palette);
        }
        let palette = extract_palette_async(cached).await?;
        let mut memo = self.palette_cache.lock().unwrap();
        if memo.len() >= MEMO_CAPACITY {
            memo.clear();
        }
        memo.insert(key, palette);
        Some(palette)
    }

    /// Claim a background job key; `false` when the same job is already running.
    pub(crate) fn try_begin_job(&self, key: &str) -> bool {
        self.background_jobs.lock().unwrap().insert(key.to_string())
    }

    pub(crate) fn end_job(&self, key: &str) {
        self.background_jobs.lock().unwrap().remove(key);
    }

    /// Brain artwork path for `url` without downloading it: returns the
    /// content-addressed path immediately (cached or not) and remembers the
    /// source so the artwork route can fetch it through on first request.
    pub(crate) fn deferred_artwork_path(&self, variant: ArtworkVariant, url: &str) -> Option<String> {
        if !is_safe_remote_artwork_url(url) {
            return None;
        }
        let sha = sha256_hex(url.as_bytes());
        let path = velvet_artwork::artwork_cache_path(&self.config.data_dir, variant, &sha);
        if !path.exists() {
            let mut pending = self.pending_artwork.lock().unwrap();
            if pending.len() >= MEMO_CAPACITY {
                pending.clear();
            }
            pending.insert(format!("{}/{sha}", variant.as_str()), url.to_string());
        }
        Some(brain_artwork_path(variant, &sha))
    }

    /// Fetch-through for a deferred artwork path that has not been cached yet.
    pub async fn fetch_pending_artwork(&self, variant: ArtworkVariant, sha256: &str) -> Option<CachedArtwork> {
        let key = format!("{}/{sha256}", variant.as_str());
        let url = self.pending_artwork.lock().unwrap().get(&key).cloned()?;
        let cached = self.cache_remote_artwork(variant, Some(&url)).await?;
        self.pending_artwork.lock().unwrap().remove(&key);
        Some(cached)
    }

    pub(crate) async fn cache_remote_artwork_path(
        &self,
        variant: ArtworkVariant,
        url: &str,
    ) -> Option<String> {
        let cached = self.cache_remote_artwork(variant, Some(url)).await?;
        Some(brain_artwork_path(cached.variant, &cached.sha256))
    }

    async fn cache_remote_artwork(
        &self,
        variant: ArtworkVariant,
        source: Option<&str>,
    ) -> Option<CachedArtwork> {
        let url = source?;
        if !is_safe_remote_artwork_url(url) {
            return None;
        }
        match fetch_and_cache(&self.artwork_http, &self.config.data_dir, variant, url).await {
            Ok(cached) => Some(cached),
            Err(err) => {
                tracing::debug!(variant = variant.as_str(), url, error = %err, "artwork prewarm failed");
                None
            }
        }
    }

    pub async fn resolve_streams(
        &self,
        mut request: StreamResolveRequest,
    ) -> Result<StreamResolveResponse> {
        let started = Instant::now();
        // Scrapers (Torrentio, Comet, Torz) resolve by IMDb ID. Catalog feed items #4..20
        // don't include IMDb IDs until details are fetched, so hydrate on demand and cache.
        if request.ids.imdb.as_deref().map(str::trim).unwrap_or("").is_empty() {
            let tmdb_hint = request.ids.tmdb;
            if let Some(item) = self
                .hydrate_media_item(&request.media_id, request.kind, tmdb_hint)
                .await
            {
                if non_blank(item.ids.imdb.as_deref()) {
                    request.ids.imdb = item.ids.imdb.clone();
                }
                if request.ids.trakt.is_none() {
                    request.ids.trakt = item.ids.trakt;
                }
                if request.year.is_none() {
                    request.year = item.year;
                }
            }
        }

        let device = match request.device_id.as_deref() {
            Some(device_id) => self
                .db
                .get_device(device_id)
                .await?
                .unwrap_or_else(|| DeviceProfile::chromecast_sabrina(device_id)),
            None => DeviceProfile::chromecast_sabrina("unknown"),
        };
        let mut candidates = self
            .plugins
            .scrape_all(
                &request.ids,
                request.kind,
                &request.title,
                request.year,
                request.season,
                request.episode,
            )
            .await;
        let hashes: Vec<String> = candidates
            .iter()
            .filter_map(|c| c.info_hash.clone())
            .collect();
        let cache = self.plugins.check_debrid_cache(&hashes).await;
        for candidate in &mut candidates {
            if let Some(hash) = &candidate.info_hash {
                if let Some(provider) = cache.get(hash) {
                    candidate.cached = true;
                    candidate.debrid_provider = Some(provider.clone());
                }
            }
        }
        velvet_ranker::rank_candidates(&mut candidates, &device);
        let candidates = refine_ranked_candidates(
            candidates,
            request.kind,
            &request.title,
            request.year,
        );
        // Only auto-play a top pick that is instantly cached and scored positive
        // (never a CAM-only or penalized release).
        let auto_play = candidates
            .first()
            .filter(|c| c.cached && c.score > 0)
            .cloned();
        Ok(StreamResolveResponse {
            elapsed_ms: started.elapsed().as_millis() as u64,
            auto_play,
            candidates,
        })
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
        let cached = self.db.get_catalog_item(media_id).await.ok().flatten();
        if let Some(item) = &cached {
            if !needs_hydration(item) {
                return cached;
            }
        }
        let marker = format!("hydrated:{media_id}");
        if cached.is_some() {
            if let Ok(velvet_db::KvFreshness::Fresh(_)) =
                self.db.kv_get_fresh(&marker, 24 * 3600).await
            {
                return cached;
            }
        }
        let tmdb_id = tmdb_hint
            .or_else(|| cached.as_ref().and_then(|c| c.ids.tmdb))
            .or_else(|| {
                media_id
                    .split_once(':')
                    .and_then(|(_, raw)| raw.parse::<u64>().ok())
            });
        let Some(tmdb_id) = tmdb_id else {
            return cached;
        };
        let tmdb_kind = match kind {
            MediaKind::Movie => "movie",
            MediaKind::Series | MediaKind::Anime => "tv",
        };
        let feed = format!("details:{tmdb_kind}:{tmdb_id}");
        let detailed = match self.plugins.fetch_feed(&feed, 1).await {
            Ok(mut items) => items.drain(..).next(),
            Err(err) => {
                tracing::debug!(media_id, error = %err, "metadata hydration failed");
                None
            }
        };
        let Some(detailed) = detailed else {
            return cached;
        };
        let merged = merge_hydrated(cached, detailed, media_id, kind);
        let merged = self
            .materialize_catalog_items(vec![merged])
            .await
            .pop()?;
        let _ = self.db.upsert_catalog_item(&merged).await;
        let _ = self.db.kv_set(&marker, "1").await;
        Some(merged)
    }

    pub async fn upsert_progress(&self, progress: WatchProgress) -> Result<()> {
        self.db.upsert_watch_progress(&progress).await?;
        self.hub.broadcast_progress(&progress);
        Ok(())
    }

    pub fn secrets_configured(&self) -> bool {
        self.secrets.tmdb_api_key.is_some()
            || self.secrets.trakt_client_id.is_some()
            || self.secrets.mdblist_api_key.is_some()
            || self.secrets.premiumize_api_key.is_some()
            || self.secrets.realdebrid_api_key.is_some()
            || !self.secrets.extra_slots.is_empty()
    }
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
    if requested_anime {
        detailed.kind = MediaKind::Anime;
    } else if detailed.kind != MediaKind::Anime {
        detailed.kind = kind;
    }
    if detailed.landscape_path.is_none() {
        detailed.landscape_path = detailed.backdrop_path.clone();
    }
    let Some(existing) = cached else {
        return detailed;
    };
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
    detailed.ids.imdb = detailed.ids.imdb.filter(|s| !s.trim().is_empty()).or(existing.ids.imdb);
    detailed.ids.trakt = detailed.ids.trakt.or(existing.ids.trakt);
    detailed.runtime_mins = detailed.runtime_mins.or(existing.runtime_mins);
    detailed.certification = detailed.certification.or(existing.certification);
    detailed.trailer_youtube_key = detailed.trailer_youtube_key.or(existing.trailer_youtube_key);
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

/// Post-rank cleanup: drop movie candidates whose release text names a
/// different film (title tokens / year ±1), demote AVI/XviD releases, and
/// re-sort. Falls back to the unfiltered list if filtering would empty it.
pub fn refine_ranked_candidates(
    candidates: Vec<StreamCandidate>,
    kind: MediaKind,
    title: &str,
    year: Option<u16>,
) -> Vec<StreamCandidate> {
    let mut out: Vec<StreamCandidate> = if kind == MediaKind::Movie {
        let filtered: Vec<StreamCandidate> = candidates
            .iter()
            .filter(|c| movie_candidate_matches(title, year, &c.raw_title, c.filename.as_deref()))
            .cloned()
            .collect();
        if filtered.is_empty() { candidates } else { filtered }
    } else {
        candidates
    };
    for candidate in &mut out {
        if is_legacy_release(&candidate.raw_title, candidate.filename.as_deref()) {
            candidate.score = candidate.score.saturating_sub(LEGACY_CONTAINER_PENALTY);
        }
    }
    out.sort_by_key(|c| std::cmp::Reverse(c.score));
    out
}

fn is_legacy_release(raw_title: &str, filename: Option<&str>) -> bool {
    let text = format!("{raw_title} {}", filename.unwrap_or_default()).to_ascii_lowercase();
    let first_line_avi = raw_title
        .lines()
        .next()
        .is_some_and(|l| l.trim().to_ascii_lowercase().ends_with(".avi"));
    filename.is_some_and(|f| f.to_ascii_lowercase().ends_with(".avi"))
        || first_line_avi
        || text.contains(".avi\n")
        || release_tokens(&text).any(|t| t == "xvid" || t == "divx")
}

fn release_tokens(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_lowercase())
}

const TITLE_STOPWORDS: &[&str] = &["the", "a", "an", "of", "and", "&", "in", "on", "at", "to"];

/// True when the candidate's release text contains the movie's significant
/// title tokens (one may be missing for titles of 4+ words) and, if it names
/// any plausible year, one within ±1 of the movie's year.
pub fn movie_candidate_matches(
    title: &str,
    year: Option<u16>,
    raw_title: &str,
    filename: Option<&str>,
) -> bool {
    let wanted: Vec<String> = release_tokens(title)
        .filter(|t| !TITLE_STOPWORDS.contains(&t.as_str()))
        .collect();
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
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// 256 random bits from the OS CSPRNG (via iroh's ed25519 key generator), hex.
fn generate_device_token() -> String {
    let bytes = iroh::SecretKey::generate().to_bytes();
    let mut out = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn brain_artwork_path(variant: ArtworkVariant, sha256: &str) -> String {
    format!("/api/v1/artwork/{}/{sha256}.webp", variant.as_str())
}

async fn extract_palette_async(cached: &CachedArtwork) -> Option<AdaptivePalette> {
    let path = cached.path.clone();
    tokio::task::spawn_blocking(move || extract_adaptive_palette_from_path(&path))
        .await
        .ok()
        .and_then(|result| result.ok())
}

fn is_safe_remote_artwork_url(raw: &str) -> bool {
    if !raw.starts_with("https://") {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return false;
    }
    host.parse::<std::net::IpAddr>().is_err()
}

pub fn infer_lan_url(bind_addr: &str) -> String {
    let port = bind_addr
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .unwrap_or(7420);
    let host = if bind_addr.starts_with("0.0.0.0") || bind_addr.starts_with("[::]") {
        UdpSocket::bind("0.0.0.0:0")
            .and_then(|socket| {
                socket.connect("192.0.2.1:80")?;
                socket.local_addr()
            })
            .map(|addr| addr.ip().to_string())
            .unwrap_or_else(|_| "127.0.0.1".into())
    } else {
        bind_addr
            .rsplit_once(':')
            .map(|(host, _)| host.trim_matches(['[', ']']).to_string())
            .unwrap_or_else(|| "127.0.0.1".into())
    };
    format!("http://{host}:{port}")
}

fn generate_pair_code() -> String {
    let id = uuid::Uuid::new_v4();
    let bytes = id.as_bytes();
    let value = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 1_000_000;
    format!("{value:06}")
}

pub fn database_path(config: &BrainConfig) -> PathBuf {
    config.data_dir.join("velvet.db")
}

pub fn kind_from_str(raw: &str) -> Option<MediaKind> {
    match raw {
        "movie" | "movies" => Some(MediaKind::Movie),
        "series" | "tv" | "tvshow" | "show" => Some(MediaKind::Series),
        "anime" => Some(MediaKind::Anime),
        _ => None,
    }
}

pub fn default_candidates() -> Vec<StreamCandidate> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::{ExternalIds, OpticalAudioBadge, ParsedRelease};

    fn candidate(raw_title: &str, filename: Option<&str>, score: i32, cached: bool) -> StreamCandidate {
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
        }
    }

    #[test]
    fn movie_filter_rejects_mis_indexed_films_and_wrong_years() {
        assert!(movie_candidate_matches("Ebenezer", Some(2025), "Ebenezer.2025.1080p.WEB-DL.x264\n👤 12 💾 2 GB", None));
        assert!(!movie_candidate_matches(
            "Ebenezer",
            Some(2025),
            "Der Medicus 2 (2025) [720p] [BRRip] [XviD]",
            Some("Der.Medicus.2.2025.avi")
        ));
        assert!(!movie_candidate_matches("The Matrix", Some(1999), "The.Matrix.Resurrections.2021.2160p", None));
        assert!(movie_candidate_matches("The Matrix", Some(1999), "Матрица / The Matrix [1999 WEB-DL 2160p]", None));
        // Year off by one (festival vs release) is fine; no year in the name is fine.
        assert!(movie_candidate_matches("Dune: Part Two", Some(2024), "Dune.Part.Two.2023.2160p", None));
        assert!(movie_candidate_matches("Dune: Part Two", Some(2024), "Dune Part Two 2160p REMUX", None));
        // Titles containing a year token do not confuse the year check.
        assert!(movie_candidate_matches("2001: A Space Odyssey", Some(1968), "2001.A.Space.Odyssey.1968.2160p", None));
    }

    #[test]
    fn refine_demotes_avi_and_auto_play_requires_cached_positive_top() {
        let ranked = vec![
            candidate("Ebenezer 2025 720p XviD", Some("Ebenezer.2025.avi"), 1500, true),
            candidate("Der Medicus 2 (2025) [720p] [XviD]", Some("Der.Medicus.2.avi"), 1341, true),
            candidate("Ebenezer.2025.1080p.WEB-DL", Some("Ebenezer.2025.1080p.mkv"), 900, true),
        ];
        let out = refine_ranked_candidates(ranked, MediaKind::Movie, "Ebenezer", Some(2025));
        let titles: Vec<&str> = out.iter().map(|c| c.raw_title.as_str()).collect();
        assert_eq!(titles, ["Ebenezer.2025.1080p.WEB-DL", "Ebenezer 2025 720p XviD"]);
        assert!(out[1].score < 0);

        let cam_only = refine_ranked_candidates(
            vec![candidate("Ebenezer 2025 CAM", None, -50, true)],
            MediaKind::Movie,
            "Ebenezer",
            Some(2025),
        );
        assert!(cam_only.first().filter(|c| c.cached && c.score > 0).is_none());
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
            vec![candidate("[SubsPlease] Dandadan - 06 (1080p).mkv", None, 10, true)],
            MediaKind::Anime,
            "Daemons",
            Some(2024),
        );
        assert_eq!(episodes.len(), 1);
    }

    fn item(id: &str, kind: MediaKind) -> MediaItem {
        MediaItem {
            id: id.into(),
            ids: ExternalIds { tmdb: Some(1), imdb: None, trakt: None },
            kind,
            title: "Show".into(),
            year: Some(2020),
            premiered: None,
            overview: "cached overview".into(),
            rating: None,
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
            palette: AdaptivePalette::default(),
            progress: None,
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
        assert_eq!(merged.poster_path.as_deref(), Some("/api/v1/artwork/poster/abc.webp"));
        assert_eq!(merged.clearlogo_path.as_deref(), Some("https://image.tmdb.org/logo.png"));
        assert_eq!(merged.landscape_path.as_deref(), Some("https://image.tmdb.org/b.jpg"));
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
}
