pub mod config;
pub mod demo;
pub mod http;
pub mod iroh_rpc;
pub mod remote;
pub mod series;

use std::net::UdpSocket;
use std::path::PathBuf;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use config::BrainConfig;
use futures::StreamExt;
use remote::RemoteHub;
use velvet_artwork::{
    ArtworkVariant, CachedArtwork, extract_adaptive_palette_from_path, fetch_and_cache,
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
    pub started: Instant,
    pub iroh_endpoint_id: RwLock<Option<String>>,
    pair_code: String,
    catalog_lock: tokio::sync::Mutex<()>,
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
        Ok(Self {
            config,
            secrets,
            db,
            plugins,
            hub: RemoteHub::default(),
            http,
            started: Instant::now(),
            iroh_endpoint_id: RwLock::new(None),
            pair_code,
            catalog_lock: tokio::sync::Mutex::new(()),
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
            pair_code: self.pair_code.clone(),
        }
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
            if let Some(palette) = extract_palette_async(palette_source).await {
                item.palette = palette;
            }
        }
        item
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
        match fetch_and_cache(&self.http, &self.config.data_dir, variant, url).await {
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
            if let Ok(Some(cached)) = self.db.get_catalog_item(&request.media_id).await {
                if cached.ids.imdb.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()) {
                    request.ids.imdb = cached.ids.imdb;
                    if request.ids.trakt.is_none() {
                        request.ids.trakt = cached.ids.trakt;
                    }
                }
            }
        }
        if request.ids.imdb.as_deref().map(str::trim).unwrap_or("").is_empty() {
            let tmdb_id = request.ids.tmdb.or_else(|| {
                request
                    .media_id
                    .split_once(':')
                    .and_then(|(_, raw)| raw.parse::<u64>().ok())
            });
            if let Some(tmdb_id) = tmdb_id {
                let tmdb_kind = match request.kind {
                    MediaKind::Movie => "movie",
                    MediaKind::Series | MediaKind::Anime => "tv",
                };
                let feed = format!("details:{tmdb_kind}:{tmdb_id}");
                if let Ok(mut items) = self.plugins.fetch_feed(&feed, 1).await {
                    if let Some(mut detailed) = items.drain(..).next() {
                        if detailed.ids.imdb.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()) {
                            request.ids.imdb = detailed.ids.imdb.clone();
                        }
                        if request.ids.trakt.is_none() {
                            request.ids.trakt = detailed.ids.trakt;
                        }
                        // Preserve existing local artwork paths while saving enriched metadata
                        detailed.id = request.media_id.clone();
                        if let Ok(Some(existing)) = self.db.get_catalog_item(&request.media_id).await {
                            if existing.poster_path.is_some() {
                                detailed.poster_path = existing.poster_path;
                            }
                            if existing.landscape_path.is_some() {
                                detailed.landscape_path = existing.landscape_path;
                            }
                            if existing.backdrop_path.is_some() {
                                detailed.backdrop_path = existing.backdrop_path;
                            }
                            if existing.clearlogo_path.is_some() {
                                detailed.clearlogo_path = existing.clearlogo_path;
                            }
                            detailed.palette = existing.palette;
                        }
                        let _ = self.db.upsert_catalog_item(&detailed).await;
                    }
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
        let auto_play = candidates.first().cloned();
        Ok(StreamResolveResponse {
            elapsed_ms: started.elapsed().as_millis() as u64,
            auto_play,
            candidates,
        })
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
