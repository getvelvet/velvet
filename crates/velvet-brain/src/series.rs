use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, NaiveDate, Utc};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use velvet_artwork::ArtworkVariant;
use velvet_db::UpNextPick;
use velvet_db::local::{LocalFile, LocalShowKey, LocalUnit};
use velvet_proto::{
    AdaptivePalette, DiscoveryCatalog, DiscoveryCategory, EpisodeItem, FeedPageResponse, MediaItem,
    MediaKind, NextUpEpisode, SeasonEpisodesResponse, SeasonSummary, SeriesDetailResponse,
    WatchProgress,
};

use crate::BrainState;
use crate::library::EpisodeScope;
use crate::local::overlay::{
    EpisodeIdentity, days_apart, merge_episodes, merge_episodes_of, same_title,
};
use velvet_db::adapters::{AdapterItem, AdapterShowKey, AdapterUnit};

pub(crate) const TMDB_IMG: &str = "https://image.tmdb.org/t/p";

/// TTL for TMDb show/season JSON that may still change (airing shows,
/// seasons with recent or unannounced air dates).
const TMDB_TTL_LIVE_SECS: u64 = 12 * 3600;
/// TTL for ended shows and seasons that finished airing long ago.
const TMDB_TTL_SETTLED_SECS: u64 = 30 * 24 * 3600;
/// Concurrent episode-still downloads when a season is opened cold.
const STILL_CONCURRENCY: usize = 16;
/// Episodes whose stills are cached before a season response is returned.
/// The rest get their content-addressed URL immediately (fetched through on
/// first request) and are prewarmed in the background, so a 1,500-episode
/// season opens as fast as a 10-episode one.
pub const EAGER_STILL_LIMIT: usize = 24;
/// Gentler concurrency for background still prewarming.
const BACKGROUND_STILL_CONCURRENCY: usize = 4;
/// Materialized feed pages are served from `brain_kv` for this long; older
/// copies are still served instantly while a background refresh runs.
const FEED_PAGE_TTL_SECS: u64 = 30 * 60;
pub(crate) const FEED_PAGE_CACHE_VERSION: &str = "feedpage:v1";

#[derive(serde::Serialize, Deserialize)]
pub(crate) struct CachedFeedPage {
    pub(crate) has_more: bool,
    pub(crate) items: Vec<MediaItem>,
}

#[derive(Debug, Deserialize)]
struct TmdbShowSummary {
    status: Option<String>,
    #[serde(default)]
    original_language: Option<String>,
    #[serde(default)]
    seasons: Vec<TmdbSeasonEntry>,
}

impl TmdbShowSummary {
    fn ended(&self) -> Option<bool> {
        let status = self.status.as_deref()?.trim();
        (!status.is_empty()).then(|| {
            matches!(
                status.to_ascii_lowercase().as_str(),
                "ended" | "canceled" | "cancelled" | "finished" | "completed"
            )
        })
    }

    fn episode_count(&self, season: u16) -> u16 {
        self.seasons
            .iter()
            .find(|s| s.season_number == i32::from(season))
            .and_then(|s| s.episode_count)
            .unwrap_or_default()
    }
}

/// Just the fields that decide how long a show payload stays fresh.
#[derive(Debug, Default, Deserialize)]
struct TmdbShowStatus {
    status: Option<String>,
    in_production: Option<bool>,
    next_episode_to_air: Option<serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
struct TmdbSeasonDates {
    air_date: Option<String>,
    #[serde(default)]
    episodes: Vec<TmdbEpisodeDate>,
}

#[derive(Debug, Default, Deserialize)]
struct TmdbEpisodeDate {
    air_date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TmdbSeasonEntry {
    season_number: i32,
    name: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    episode_count: Option<u16>,
    poster_path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct TmdbSeasonDetail {
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) episodes: Vec<TmdbEpisodeEntry>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct TmdbEpisodeEntry {
    pub(crate) season_number: Option<u16>,
    pub(crate) episode_number: u16,
    pub(crate) name: Option<String>,
    pub(crate) overview: Option<String>,
    pub(crate) air_date: Option<String>,
    pub(crate) runtime: Option<u16>,
    pub(crate) vote_average: Option<f32>,
    pub(crate) still_path: Option<String>,
}

/// Studio / Network shelves stay fresh for half a day: a studio's catalog
/// does not change hourly, and each page costs TMDb a discover + 3 detail calls.
const SHELF_FEED_TTL_SECS: u64 = 12 * 3600;

/// Discovery groups whose feeds are TMDb `/discover` queries no other catalog
/// plugin can answer (Movies → Studios, Series → Networks).
pub const TMDB_ONLY_GROUPS: [&str; 2] = ["studio", "network"];

fn is_tmdb_only_group(group: &str) -> bool {
    TMDB_ONLY_GROUPS.contains(&group)
}

/// The full static discovery catalog, built once per process.
pub fn discovery_catalog() -> &'static DiscoveryCatalog {
    static CATALOG: std::sync::OnceLock<DiscoveryCatalog> = std::sync::OnceLock::new();
    CATALOG.get_or_init(build_discovery_catalog)
}

/// The catalog `GET /api/v1/discovery` serves. Without a configured TMDb
/// catalog the Studios / Networks shelves are left out, so the TV keeps its
/// `Popular` tab instead of promoting shelves that could never load.
pub fn served_discovery_catalog(tmdb_catalog: bool) -> &'static DiscoveryCatalog {
    if tmdb_catalog {
        return discovery_catalog();
    }
    static WITHOUT_TMDB: std::sync::OnceLock<DiscoveryCatalog> = std::sync::OnceLock::new();
    WITHOUT_TMDB.get_or_init(|| DiscoveryCatalog {
        categories: discovery_catalog()
            .categories
            .iter()
            .filter(|c| !is_tmdb_only_group(&c.group))
            .cloned()
            .collect(),
        library: None,
        addon_catalogs_warming: false,
    })
}

/// True for a `studio:` / `network:` key that is not one of the catalog's
/// shelves. Only curated keys are served, so a client can neither mint
/// arbitrary TMDb discover queries nor grow the feed cache with them. A
/// plugin-routed key (`tmdb/studio:…`, which the plugin host would hand
/// straight to TMDb) is never a catalog shelf, so it is refused too.
pub fn is_unknown_shelf_feed(feed: &str) -> bool {
    if !feed.split('/').any(is_shelf_feed) {
        return false;
    }
    feed.contains('/')
        || !discovery_catalog()
            .categories
            .iter()
            .any(|c| c.id == feed && is_tmdb_only_group(&c.group))
}

fn is_shelf_feed(feed: &str) -> bool {
    feed.starts_with("studio:") || feed.starts_with("network:")
}

/// Network shelves never carry anime: a title Velvet opens on the Anime spine
/// lives in the Anime section. Filtered here, on the final merged rows, rather
/// than in the plugin: `has_more` is decided from TMDb's unfiltered page, and
/// detail enrichment or a previously hydrated catalog row can still turn a
/// discover result into Anime.
fn keeps_anime_off_shelf(feed: &str) -> bool {
    feed.starts_with("network:")
}

/// Oldest TMDb catalog component that answers `studio:` / `network:` feeds.
const TMDB_SHELVES_MIN_VERSION: (u64, u64, u64) = (0, 2, 0);

/// True when the TMDb catalog can serve Studios / Networks: loaded, keyed and
/// new enough. An older component would answer every cold shelf with an error.
pub fn tmdb_serves_shelves(plugins: &velvet_plugins::PluginHost) -> bool {
    plugins.has_catalog("tmdb")
        && plugins
            .loaded_plugins()
            .iter()
            .any(|p| p.id == "tmdb" && version_at_least(&p.version, TMDB_SHELVES_MIN_VERSION))
}

fn version_at_least(version: &str, min: (u64, u64, u64)) -> bool {
    let nums: Vec<u64> = version
        .split('.')
        .map_while(|part| part.trim().parse().ok())
        .collect();
    let at = |i: usize| nums.get(i).copied().unwrap_or(0);
    !nums.is_empty() && (at(0), at(1), at(2)) >= min
}

fn feed_page_ttl_secs(feed: &str) -> u64 {
    if is_shelf_feed(feed) {
        SHELF_FEED_TTL_SECS
    } else {
        FEED_PAGE_TTL_SECS
    }
}

fn build_discovery_catalog() -> DiscoveryCatalog {
    let cats = vec![
        // Movies — Curated Lists. Tonight's time lenses lead (Wave 3A); the
        // TV relabels "Ends Before" from its own Lights out setting.
        cat(
            "tonight:ends_before:movies",
            "Ends Before 11 PM",
            "list",
            "movies",
        ),
        cat(
            "tonight:under95:movies",
            "Under 95 Minutes",
            "list",
            "movies",
        ),
        cat("trending_movies", "Trending Now", "list", "movies"),
        cat("popular_movies", "Popular Movies", "list", "movies"),
        cat("boxoffice_movies", "Box Office Top 10", "list", "movies"),
        cat("blockbusters", "All-Time Blockbusters", "list", "movies"),
        cat("top_rated_movies", "Top Rated Classics", "list", "movies"),
        cat("now_playing_movies", "In Theaters Now", "list", "movies"),
        cat("hidden_gems", "Hidden Gems", "list", "movies"),
        // Movies — Genres
        cat("genre:movie:53", "Thriller", "genre", "movies"),
        cat("genre:movie:27", "Horror", "genre", "movies"),
        cat("genre:movie:878", "Sci-Fi", "genre", "movies"),
        cat("genre:movie:28", "Action", "genre", "movies"),
        cat("genre:movie:35", "Comedy", "genre", "movies"),
        cat("genre:movie:18", "Drama", "genre", "movies"),
        cat("genre:movie:9648", "Mystery", "genre", "movies"),
        cat("genre:movie:80", "Crime", "genre", "movies"),
        cat("genre:movie:14", "Fantasy", "genre", "movies"),
        cat("genre:movie:16", "Animation", "genre", "movies"),
        cat("genre:movie:99", "Documentary", "genre", "movies"),
        // Movies — Studios (TMDb company ids, `|` = OR; verified against TMDb's
        // production_company_ids export and live /discover, 2026-12-01).
        // Auteur houses lead, then animation, the majors, franchise houses last. NEON sits
        // fourth: TMDb indexes only its ~9 produced features, not its distribution slate.
        cat("studio:movie:41077", "A24", "studio", "movies"),
        cat("studio:movie:127929|43", "Searchlight", "studio", "movies"),
        cat("studio:movie:10146", "Focus Features", "studio", "movies"),
        cat("studio:movie:90733", "NEON", "studio", "movies"),
        cat("studio:movie:3172", "Blumhouse", "studio", "movies"),
        cat("studio:movie:3", "Pixar", "studio", "movies"),
        cat("studio:movie:10342", "Studio Ghibli", "studio", "movies"),
        cat("studio:movie:11537", "Laika", "studio", "movies"),
        cat("studio:movie:521", "DreamWorks", "studio", "movies"),
        cat("studio:movie:2|6125", "Disney", "studio", "movies"),
        cat("studio:movie:174", "Warner Bros.", "studio", "movies"),
        cat("studio:movie:33", "Universal", "studio", "movies"),
        cat("studio:movie:4", "Paramount", "studio", "movies"),
        cat("studio:movie:5|34", "Sony Pictures", "studio", "movies"),
        cat("studio:movie:420", "Marvel Studios", "studio", "movies"),
        cat("studio:movie:1", "Lucasfilm", "studio", "movies"),
        // TV Shows — Curated Lists (Tonight's miniseries lens leads).
        cat(
            "tonight:miniseries:tv",
            "One-Weekend Miniseries",
            "list",
            "tv",
        ),
        cat("trending_tv", "Trending Shows", "list", "tv"),
        cat("popular_tv", "Popular Shows", "list", "tv"),
        cat("top_rated_tv", "Top Rated Shows", "list", "tv"),
        cat("on_the_air_tv", "On The Air", "list", "tv"),
        cat("anticipated_tv", "Most Anticipated", "list", "tv"),
        // TV Shows — Genres
        cat("genre:tv:10765", "Sci-Fi & Fantasy", "genre", "tv"),
        cat("genre:tv:10759", "Action & Adventure", "genre", "tv"),
        cat("genre:tv:9648", "Mystery", "genre", "tv"),
        cat("genre:tv:80", "Crime", "genre", "tv"),
        cat("genre:tv:18", "Drama", "genre", "tv"),
        cat("genre:tv:35", "Comedy", "genre", "tv"),
        cat("genre:tv:99", "Documentary", "genre", "tv"),
        // TV Shows — Networks (TMDb network ids, `|` = OR; verified against
        // TMDb's tv_network_ids export and live /discover, 2026-12-01).
        // Prestige homes lead, then the streamers; Adult Swim closes.
        cat("network:tv:49|3186", "HBO", "network", "tv"),
        cat("network:tv:2552", "Apple TV", "network", "tv"),
        cat("network:tv:88|1035", "FX", "network", "tv"),
        cat("network:tv:174|4661", "AMC", "network", "tv"),
        cat("network:tv:4|332|3|100", "BBC", "network", "tv"),
        cat("network:tv:213", "Netflix", "network", "tv"),
        cat("network:tv:453", "Hulu", "network", "tv"),
        cat("network:tv:1024", "Prime Video", "network", "tv"),
        cat("network:tv:2739", "Disney+", "network", "tv"),
        cat("network:tv:67", "Showtime", "network", "tv"),
        cat("network:tv:318", "Starz", "network", "tv"),
        cat("network:tv:4330", "Paramount+", "network", "tv"),
        cat("network:tv:80", "Adult Swim", "network", "tv"),
        // Anime — Curated Lists & Genres
        cat("trending_anime", "Trending Anime", "list", "anime"),
        cat("popular_anime", "All-Time Popular", "list", "anime"),
        cat("genre:anime:10759", "Shonen & Action", "genre", "anime"),
        cat("genre:anime:10765", "Sci-Fi & Fantasy", "genre", "anime"),
        cat("genre:anime:9648", "Mystery & Thriller", "genre", "anime"),
        cat("genre:anime:35", "Comedy & Slice of Life", "genre", "anime"),
        cat("genre:anime:18", "Drama", "genre", "anime"),
    ];
    DiscoveryCatalog {
        categories: cats,
        library: None,
        addon_catalogs_warming: false,
    }
}

fn cat(id: &str, label: &str, group: &str, section: &str) -> DiscoveryCategory {
    DiscoveryCategory {
        id: id.into(),
        label: label.into(),
        group: group.into(),
        section: section.into(),
    }
}

pub fn feed_meta(feed: &str) -> (String, String) {
    match feed {
        "history_movies" => return ("History".into(), "movies".into()),
        "history_tv" => return ("History".into(), "tv".into()),
        "history_anime" => return ("History".into(), "anime".into()),
        "saved_all" => return ("Saved".into(), "all".into()),
        "saved_movies" => return ("Saved Movies".into(), "movies".into()),
        "saved_tv" => return ("Saved TV Shows".into(), "tv".into()),
        "saved_anime" => return ("Saved Anime".into(), "anime".into()),
        "radar_all" => return ("Radar".into(), "all".into()),
        "radar_movies" => return ("Radar Movies".into(), "movies".into()),
        "radar_tv" => return ("Radar TV Shows".into(), "tv".into()),
        "radar_anime" => return ("Radar Anime".into(), "anime".into()),
        _ => {}
    }
    if let Some((title, section)) = crate::library::feed_meta(feed) {
        return (title, section);
    }
    if let Some(c) = discovery_catalog().categories.iter().find(|c| c.id == feed) {
        return (c.label.clone(), c.section.clone());
    }
    if let Some((_, type_, _)) = velvet_plugins::parse_addon_catalog_feed(feed) {
        let section = velvet_plugins::section_for_catalog_type(type_).unwrap_or("movies");
        return (feed.replace(['_', ':'], " "), section.into());
    }
    let section = if feed.contains("anime") {
        "anime"
    } else if feed.contains("tv") || feed.contains("show") {
        "tv"
    } else {
        "movies"
    };
    (feed.replace(['_', ':'], " "), section.into())
}

/// Kitsu-only catalog entries become the native `work:<id>` card when the
/// identity graph knows that Kitsu id; otherwise they are dropped, because
/// Velvet has no detail or playback path for `anime:kitsu-<id>` yet.
async fn resolve_kitsu_only_items(state: &BrainState, items: &mut Vec<MediaItem>) {
    let mut resolved = Vec::with_capacity(items.len());
    for mut item in items.drain(..) {
        let Some(kitsu) = item
            .id
            .strip_prefix(velvet_plugins::KITSU_ONLY_PREFIX)
            .map(str::to_owned)
        else {
            resolved.push(item);
            continue;
        };
        let Ok(Some(work_id)) = state
            .db
            .resolve_work_id("kitsu", "anime", &kitsu, None)
            .await
        else {
            continue;
        };
        if let Ok(Some(work)) = state.db.get_work(work_id).await {
            item.id = format!("work:{work_id}");
            item.work_id = Some(work_id);
            // Addons often list films as `anime`; a film opens and plays as one.
            item.kind = if work.entity_kind == velvet_proto::EntityKind::Movie {
                MediaKind::Movie
            } else {
                MediaKind::Anime
            };
            resolved.push(item);
        }
    }
    *items = resolved;
}

fn artwork_fields(item: &mut MediaItem) -> [(ArtworkVariant, &mut Option<String>); 4] {
    [
        (ArtworkVariant::Poster, &mut item.poster_path),
        (ArtworkVariant::Landscape, &mut item.landscape_path),
        (ArtworkVariant::Backdrop, &mut item.backdrop_path),
        (ArtworkVariant::Clearlogo, &mut item.clearlogo_path),
    ]
}

/// Give each card the artwork Velvet already has for the title it goes by, as
/// far as that works. What an addon sent only fills the gaps.
pub(crate) async fn prefer_stored_artwork(state: &BrainState, mut items: Vec<&mut MediaItem>) {
    let shared: Vec<&str> = items
        .iter()
        .filter(|item| item.ids.tmdb.is_some() || item.work_id.is_some())
        .map(|item| item.id.as_str())
        .collect();
    let stored = state
        .db
        .get_catalog_items_with_raw_artwork(&shared)
        .await
        .unwrap_or_default()
        .0;
    for item in &mut items {
        let Some(mut kept) = stored.get(&item.id).cloned() else {
            continue;
        };
        // Merging never carries anything from a show to a film or back.
        if (kept.kind == MediaKind::Movie) != (item.kind == MediaKind::Movie) {
            continue;
        }
        state.strip_dead_artwork_paths(&mut kept).await;
        for (_, field) in artwork_fields(&mut kept) {
            field.take_if(|path| {
                velvet_db::is_external_artwork(path)
                    && velvet_artwork::validate_artwork_url(path).is_err()
            });
        }
        if kept.poster_path.is_some() {
            item.poster_has_title = kept.poster_has_title;
            if kept.palette != AdaptivePalette::default() {
                item.palette = kept.palette;
            }
        }
        if kept.backdrop_path.is_some() {
            item.backdrop_is_composed = kept.backdrop_is_composed;
        }
        for ((_, field), (_, kept)) in artwork_fields(item)
            .into_iter()
            .zip(artwork_fields(&mut kept))
        {
            if kept.is_some() {
                *field = kept.take();
            }
        }
    }
}

type ArtworkSource = (ArtworkVariant, String, String);

/// Addon artwork URLs can carry the addon's own keys, so clients, the catalog
/// and cached pages only ever get Brain artwork paths. Artwork the Brain
/// would not fetch is left out. Returns the sources those paths need, which
/// are not registered yet.
pub(crate) fn proxy_artwork<'a>(
    items: impl IntoIterator<Item = &'a mut MediaItem>,
) -> Vec<ArtworkSource> {
    proxy_artwork_if(items, velvet_db::is_external_artwork)
}

fn proxy_artwork_if<'a>(
    items: impl IntoIterator<Item = &'a mut MediaItem>,
    wanted: fn(&str) -> bool,
) -> Vec<ArtworkSource> {
    let mut sources = Vec::new();
    for item in items {
        for (variant, field) in artwork_fields(item) {
            let Some(url) = field.take_if(|path| wanted(path)) else {
                continue;
            };
            if let Some((path, source)) = crate::brain_artwork_record(variant, &url) {
                sources.push(source);
                *field = Some(path);
            }
        }
    }
    sources
}

/// For cards of a native page cached earlier: merging once let catalog rows
/// hand on addon artwork. URLs of the built-in catalogs stay as they are.
pub(crate) async fn proxy_cached_artwork(state: &BrainState, items: &mut [MediaItem]) {
    let sources = proxy_artwork_if(items, velvet_db::is_foreign_artwork);
    for source in &sources {
        state.defer_artwork(source);
    }
    state.persist_artwork_sources(&sources).await;
}

/// Store addon cards whose artwork went through [`proxy_artwork`], and only
/// then register `sources`. `Ok(None)`, with nothing left behind, when
/// `current` turned false on the way.
pub(crate) async fn store_addon_cards(
    state: &BrainState,
    items: &[MediaItem],
    sources: &[ArtworkSource],
    observed_at: DateTime<Utc>,
    current: &(dyn Fn() -> bool + Send + Sync),
) -> Result<Option<Vec<MediaItem>>> {
    let rows: Vec<_> = sources
        .iter()
        .map(|(variant, sha, url)| (crate::artwork_source_kv_key(*variant, sha), url.clone()))
        .collect();
    let stored = state
        .db
        .upsert_addon_catalog_items(items, &rows, observed_at, current)
        .await;
    if !matches!(stored, Ok(None)) {
        for source in sources {
            state.defer_artwork(source);
        }
    }
    stored
}

/// A feed id in the addon-catalog namespace that names no enabled shelf.
#[derive(Debug)]
pub(crate) struct UnknownAddonCatalog;

impl std::fmt::Display for UnknownAddonCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unknown addon catalog feed")
    }
}

impl std::error::Error for UnknownAddonCatalog {}

/// The addon catalog shelves `profile` may see. A viewer without external
/// sources gets none, and no addon is contacted for them.
pub(crate) async fn viewer_addon_shelves(
    state: &BrainState,
    profile: &velvet_proto::profiles::Profile,
) -> velvet_plugins::AddonShelves {
    if crate::parental::external_sources_allowed(profile) {
        state.plugins.addon_catalog_shelves().await
    } else {
        Default::default()
    }
}

/// Key prefix of every cached addon-catalog page.
fn addon_feed_cache_prefix() -> String {
    format!(
        "{FEED_PAGE_CACHE_VERSION}:{}",
        velvet_plugins::ADDON_CATALOG_FEED_PREFIX
    )
}

/// Cache key of one addon-catalog page. It ends in the addon configuration
/// the page came from, so a page fetched from an old URL can never answer for
/// the new one, whichever of the two finishes last.
fn addon_feed_cache_key(feed: &str, page: u32, source: &str) -> String {
    format!("{FEED_PAGE_CACHE_VERSION}:{feed}:{page}:{source}")
}

/// Whether a cached feed page may stay: anything but an addon-catalog page
/// whose addon was removed or re-pointed, or whose shelf was switched off,
/// since. `sources` is [`velvet_plugins::PluginHost::addon_catalog_sources`].
pub(crate) fn feed_page_is_live(
    key: &str,
    sources: &HashMap<String, velvet_plugins::AddonCatalogSource>,
) -> bool {
    let Some(rest) = key.strip_prefix(&addon_feed_cache_prefix()) else {
        return true;
    };
    let mut parts = rest.rsplitn(3, ':');
    let (Some(source), Some(_page), Some(shelf)) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let feed = format!("{}{shelf}", velvet_plugins::ADDON_CATALOG_FEED_PREFIX);
    shelf
        .split(':')
        .next()
        .and_then(|id| sources.get(id))
        .is_some_and(|live| live.keeps(&feed, source))
}

/// Orders the writes of durable addon-catalog pages. A deletion is decided
/// when an addon changes but runs later, and switching a shelf back on brings
/// its cache key back: what was published since then has to stay.
#[derive(Clone, Default)]
pub(crate) struct AddonFeedWrites(Arc<AddonFeedWritesInner>);

#[derive(Default)]
struct AddonFeedWritesInner {
    /// Deletions decided so far.
    prunes: AtomicU64,
    /// By key, how many deletions had been decided when a page was published.
    /// Held across each write, so none can land between check and deletion.
    published: tokio::sync::Mutex<HashMap<String, u64>>,
}

impl AddonFeedWrites {
    /// Decide now that the pages [`feed_page_is_live`] rejects are to go.
    pub(crate) fn prune(
        &self,
        sources: HashMap<String, velvet_plugins::AddonCatalogSource>,
    ) -> AddonFeedPrune {
        AddonFeedPrune {
            writes: self.clone(),
            number: self.0.prunes.fetch_add(1, Ordering::AcqRel) + 1,
            sources,
        }
    }
}

/// A deletion of dead addon-catalog pages that has yet to run.
pub(crate) struct AddonFeedPrune {
    writes: AddonFeedWrites,
    number: u64,
    sources: HashMap<String, velvet_plugins::AddonCatalogSource>,
}

impl AddonFeedPrune {
    pub(crate) async fn run(self, db: &velvet_db::VelvetDb) -> Result<()> {
        for key in db.kv_keys_with_prefix(&addon_feed_cache_prefix()).await? {
            if feed_page_is_live(&key, &self.sources) {
                continue;
            }
            let mut published = self.writes.0.published.lock().await;
            if published.get(&key).is_some_and(|&at| at >= self.number) {
                continue;
            }
            db.kv_delete(&key).await?;
            published.remove(&key);
        }
        Ok(())
    }
}

/// The cached copy of an addon-catalog page: the in-memory memo, else
/// `brain_kv`. Durable rows are ignored while pages of an older addon
/// configuration are still being deleted from there.
async fn cached_addon_page(
    state: &BrainState,
    shelf: Option<&velvet_plugins::AddonCatalogFeed>,
    cache_key: &str,
) -> Option<(Arc<CachedFeedPage>, DateTime<Utc>)> {
    if let Some(hit) = state.cached_feed_page(cache_key) {
        return Some(hit);
    }
    if state.addon_feed_prune_pending() {
        return None;
    }
    let (raw, updated_at) = state
        .db
        .kv_get_with_updated_at(cache_key)
        .await
        .ok()
        .flatten()?;
    let mut page = serde_json::from_str::<CachedFeedPage>(&raw).ok()?;
    // Written before addon artwork was proxied: its URLs can carry keys.
    let raw_artwork = page.items.iter_mut().any(|item| {
        artwork_fields(item)
            .into_iter()
            .any(|(_, path)| path.as_deref().is_some_and(velvet_db::is_external_artwork))
    });
    if raw_artwork {
        return None;
    }
    let page = Arc::new(page);
    if let Some(shelf) = shelf {
        remember_addon_page(state, shelf, cache_key, &page, updated_at);
    }
    Some((page, updated_at))
}

/// Memoize a page only while its shelf is configured as it was looked up.
/// Checked again afterwards, because the configuration can change in between.
/// Returns whether the page may stay.
fn remember_addon_page(
    state: &BrainState,
    shelf: &velvet_plugins::AddonCatalogFeed,
    cache_key: &str,
    page: &Arc<CachedFeedPage>,
    updated_at: DateTime<Utc>,
) -> bool {
    if state.plugins.addon_catalog_is_current(shelf) {
        state.remember_feed_page(cache_key, page.clone(), updated_at);
        if state.plugins.addon_catalog_is_current(shelf) {
            return true;
        }
        state.forget_feed_page(cache_key);
    }
    false
}

/// Cache what an addon answered. An empty catalog replaces what was cached
/// before. An answer to a configuration that is gone is never kept; returns
/// whether this one is still good.
async fn publish_addon_page(
    state: &BrainState,
    shelf: &velvet_plugins::AddonCatalogFeed,
    cache_key: &str,
    page: &Arc<CachedFeedPage>,
) -> bool {
    let writes = &state.addon_feed_writes.0;
    let mut published = writes.published.lock().await;
    if !state.plugins.addon_catalog_is_current(shelf) {
        return false;
    }
    let number = writes.prunes.load(Ordering::Acquire);
    let kept = !page.items.is_empty()
        && match serde_json::to_string(&**page) {
            Ok(raw) => state.db.kv_set(cache_key, &raw).await.is_ok(),
            Err(_) => false,
        }
        && remember_addon_page(state, shelf, cache_key, page, Utc::now());
    if kept {
        published.insert(cache_key.to_owned(), number);
    } else {
        state.forget_feed_page(cache_key);
        let _ = state.db.kv_delete(cache_key).await;
        published.remove(cache_key);
    }
    state.plugins.addon_catalog_is_current(shelf)
}

/// Paginated Stremio addon catalog feed. Unknown and switched-off feeds are
/// [`UnknownAddonCatalog`]. While the addon or its manifest does not answer,
/// the last good page is served, or an empty one, so built-in shelves stay
/// healthy. An empty catalog the addon confirms is shown as empty.
/// Pages are cached like other feeds: repeat visits skip the addon, and a page
/// past its lifetime is served as it is while it refreshes in the background.
/// When the addon is edited while a page loads, the page is loaded again.
///
/// A viewer without external sources gets an empty page before any addon,
/// cache or shelf name is touched: nothing says whether the shelf exists.
async fn fetch_addon_catalog_feed_page(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
) -> Result<FeedPageResponse> {
    if velvet_plugins::parse_addon_catalog_feed(feed).is_none() {
        return Err(UnknownAddonCatalog.into());
    }
    let profile = state
        .content_profile()
        .await
        .map_err(|_| anyhow::anyhow!("profile unavailable"))?;
    if !crate::parental::external_sources_allowed(&profile) {
        let (title, section) = feed_meta(feed);
        return Ok(FeedPageResponse {
            feed: feed.into(),
            title,
            section,
            page,
            has_more: false,
            total_results: None,
            items: Vec::new(),
        });
    }
    let (title, section) = feed_meta(feed);
    let mut loaded = AddonPage {
        title,
        section,
        page: None,
    };
    for _ in 0..ADDON_CONFIG_RETRIES {
        if let Some(current) = load_addon_page(state, feed, page).await? {
            loaded = current;
            break;
        }
    }
    let (has_more, mut items) = loaded
        .page
        .map_or_else(Default::default, |page| (page.has_more, page.items.clone()));
    // Ids learned since the page was cached.
    crate::imdb::adopt_known_titles(state, &mut items).await;
    let mut items = dedupe_by_id(items);
    overlay_feed_items(state, feed, &loaded.section, &mut items).await;
    Ok(FeedPageResponse {
        feed: feed.into(),
        title: loaded.title,
        section: loaded.section,
        page,
        has_more,
        total_results: None,
        items,
    })
}

/// How often a page is asked for again because its addon was edited while it
/// was loading.
const ADDON_CONFIG_RETRIES: usize = 3;

struct AddonPage {
    title: String,
    section: String,
    /// `None` when there is nothing to show.
    page: Option<Arc<CachedFeedPage>>,
}

/// One page of `feed` as its addon is configured now, or `None` when that
/// changed on the way: what was loaded then belongs to nobody.
async fn load_addon_page(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
) -> Result<Option<AddonPage>> {
    use velvet_plugins::AddonCatalogLookup;
    let lookup = state.plugins.addon_catalog_feed(feed).await;
    let (shelf, title, section, source) = match &lookup {
        AddonCatalogLookup::Unknown => return Err(UnknownAddonCatalog.into()),
        AddonCatalogLookup::Unavailable(unread) => {
            (None, &unread.label, &unread.section, &unread.source)
        }
        AddonCatalogLookup::Found(shelf) => {
            (Some(shelf), &shelf.label, &shelf.section, &shelf.source)
        }
    };
    let cache_key = addon_feed_cache_key(feed, page, source);
    let cached = cached_addon_page(state, shelf, &cache_key).await;
    let fresh = cached.as_ref().is_some_and(|(_, updated_at)| {
        velvet_db::is_fresh(*updated_at, Utc::now(), feed_page_ttl_secs(feed))
    });
    // The durable copy was awaited, and the addon may have been edited since,
    // even back to what it was: only the epoch tells.
    let current = match &lookup {
        AddonCatalogLookup::Unknown => false,
        AddonCatalogLookup::Unavailable(unread) => {
            state.plugins.unread_addon_catalog_is_current(unread)
        }
        AddonCatalogLookup::Found(shelf) => state.plugins.addon_catalog_is_current(shelf),
    };
    if !current {
        return Ok(None);
    }
    let page_data = match (cached, shelf) {
        (Some((page_data, _)), Some(shelf)) => {
            if !fresh {
                spawn_addon_page_refresh(state, feed, page, shelf.clone(), cache_key);
            }
            Some(page_data)
        }
        (Some((page_data, _)), None) => Some(page_data),
        (None, Some(shelf)) => match read_addon_page(state, feed, page, shelf, &cache_key).await {
            Ok(page_data) => page_data,
            Err(ShelfChanged) => return Ok(None),
        },
        (None, None) => None,
    };
    Ok(Some(AddonPage {
        title: title.clone(),
        section: section.clone(),
        page: page_data,
    }))
}

/// The addon was edited while its page was being read.
#[derive(Debug)]
pub(crate) struct ShelfChanged;

/// Read one page from the addon and cache what it says. `None` when it does
/// not answer; whatever was cached before then stays.
async fn read_addon_page(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
    shelf: &velvet_plugins::AddonCatalogFeed,
    cache_key: &str,
) -> Result<Option<Arc<CachedFeedPage>>, ShelfChanged> {
    let fetched = state.plugins.fetch_addon_catalog_page(shelf, page).await;
    if !state.plugins.addon_catalog_is_current(shelf) {
        return Err(ShelfChanged);
    }
    let fetched = match fetched {
        Ok(fetched) => fetched,
        Err(err) => {
            tracing::debug!(feed, error = %err, "addon catalog fetch failed");
            return Ok(None);
        }
    };
    let observed_at = Utc::now();
    let mut items = fetched.items;
    resolve_kitsu_only_items(state, &mut items).await;
    crate::imdb::adopt_known_ids(state, &mut items).await;
    let items = dedupe_by_id(items);
    let settled = Arc::new(CachedFeedPage {
        has_more: fetched.has_more,
        items: settle_addon_items(state, feed, shelf, items, observed_at).await?,
    });
    // Only the addon can say that its catalog is empty, not our being unable
    // to open any of its titles.
    if !settled.items.is_empty() || fetched.raw_count == 0 {
        if !publish_addon_page(state, shelf, cache_key, &settled).await {
            return Err(ShelfChanged);
        }
        crate::imdb::spawn_shelf_lookup(state, cache_key, &settled.items);
    }
    Ok(Some(settled))
}

/// Refresh a stale addon-catalog page off the request path (one per key). It
/// publishes under the same rules as any read, so an answer to a shelf that
/// was edited meanwhile is dropped.
fn spawn_addon_page_refresh(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
    shelf: velvet_plugins::AddonCatalogFeed,
    cache_key: String,
) {
    let Some(job_guard) = state.try_begin_job(&cache_key) else {
        return;
    };
    let state = state.clone();
    let feed = feed.to_string();
    tokio::spawn(async move {
        let _job_guard = job_guard;
        let _ = read_addon_page(&state, &feed, page, &shelf, &cache_key).await;
    });
}

/// Per-viewer and live state of a feed page: attached on every read and never
/// cached with it.
async fn overlay_feed_items(
    state: &Arc<BrainState>,
    feed: &str,
    section: &str,
    items: &mut Vec<MediaItem>,
) {
    crate::wrestling::retain_visible(items, state.wrestling_enabled());
    // Progress is per-user state: never cached, attached in one batched query.
    if let Err(err) = state.db.attach_latest_progress(items).await {
        tracing::debug!(feed, error = %err, "batched feed progress failed");
    }
    if section == "anime" {
        // Ratings are a read-path overlay (never cached): linked cards get
        // their AniList score, pending ones warm a forward link.
        crate::anime_enrich::refresh_crosswalk_ratings(state, items, Some(state)).await;
        crate::anime_enrich::clear_uncovered_legacy_work_ids(state, items).await;
    }
}

pub async fn fetch_feed_page(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
) -> Result<FeedPageResponse> {
    let page = page.max(1);
    if feed.starts_with("lens:") {
        return crate::anime::fetch_lens_feed(state, feed, page).await;
    }
    if crate::tonight::is_tonight_feed(feed) {
        return crate::tonight::fetch_tonight_feed(state, feed, page).await;
    }
    if velvet_plugins::is_addon_catalog_feed(feed) {
        return fetch_addon_catalog_feed_page(state, feed, page).await;
    }
    if is_unknown_shelf_feed(feed) {
        bail!("unknown studio or network shelf");
    }
    let (title, section) = feed_meta(feed);
    if matches!(feed, "history_movies" | "history_tv" | "history_anime") {
        return fetch_history_feed_page(state, feed, &section, page).await;
    }
    if matches!(
        feed,
        "saved_all" | "saved_movies" | "saved_tv" | "saved_anime"
    ) {
        return crate::saved::fetch_saved_feed_page(state, feed, &section, page).await;
    }
    if matches!(
        feed,
        "radar_all" | "radar_movies" | "radar_tv" | "radar_anime"
    ) {
        return crate::saved::fetch_radar_feed_page(state, feed, &section, page).await;
    }
    let is_boxoffice = feed.eq_ignore_ascii_case("boxoffice_movies");
    // Box office is a single top-10 list: later pages would repeat page 1.
    if is_boxoffice && page > 1 {
        return Ok(FeedPageResponse {
            feed: feed.into(),
            title,
            section,
            page,
            has_more: false,
            total_results: None,
            items: Vec::new(),
        });
    }
    let cache_key = format!("{FEED_PAGE_CACHE_VERSION}:{feed}:{page}");
    // Deserialized pages are memoized in memory; `brain_kv` is the durable
    // copy (first read after a restart).
    let cached = match state.cached_feed_page(&cache_key) {
        Some(hit) => Some(hit),
        None => match state.db.kv_get_with_updated_at(&cache_key).await {
            Ok(Some((raw, updated_at))) => match serde_json::from_str::<CachedFeedPage>(&raw) {
                Ok(mut page_data) => {
                    proxy_cached_artwork(state, &mut page_data.items).await;
                    let page_data = Arc::new(page_data);
                    state.remember_feed_page(&cache_key, page_data.clone(), updated_at);
                    Some((page_data, updated_at))
                }
                Err(_) => None,
            },
            _ => None,
        },
    };
    let (has_more, mut items) = match cached {
        Some((page_data, updated_at)) => {
            let mut needs_refresh =
                !velvet_db::is_fresh(updated_at, chrono::Utc::now(), feed_page_ttl_secs(feed));
            if !needs_refresh {
                for item in page_data.items.iter().take(8) {
                    if state.item_has_dead_artwork(item).await {
                        needs_refresh = true;
                        break;
                    }
                }
            }
            if needs_refresh {
                spawn_feed_refresh(state, feed.to_string(), page, cache_key);
            }
            (page_data.has_more, page_data.items.clone())
        }
        None => {
            let page_data =
                build_feed_page(state, feed, page, is_boxoffice, &cache_key, true).await?;
            (page_data.has_more, page_data.items.clone())
        }
    };

    overlay_feed_items(state, feed, &section, &mut items).await;

    Ok(FeedPageResponse {
        feed: feed.into(),
        title,
        section,
        page,
        has_more,
        total_results: None,
        items,
    })
}

const HISTORY_PAGE_SIZE: usize = 30;
const HISTORY_SYNC_HYDRATE_LIMIT: usize = 12;

/// Live per-user Watch History feed page. Never written to `brain_kv` or
/// `remember_feed_page` so removes, restores, and plays reflect immediately.
pub(crate) async fn history_page(
    state: &BrainState,
    section: &str,
    page: u32,
) -> Result<(Vec<MediaItem>, bool)> {
    let profile = state
        .content_profile()
        .await
        .map_err(|_| anyhow::anyhow!("profile unavailable"))?;
    let wrestling = section == "mixed";
    if !wrestling && !profile.is_restricted() {
        // Keep the indexed single-page movie lookup for unrestricted viewers.
        let (mut items, more) = state
            .db
            .history_items(section, page, HISTORY_PAGE_SIZE)
            .await?;
        items.retain(|item| !crate::wrestling::is_wrestling_item(item));
        return Ok((items, more));
    }
    let profile = &profile;
    state
        .db
        .history_items_by_batch(section, page, HISTORY_PAGE_SIZE, |mut items| {
            items.retain(|item| crate::wrestling::is_wrestling_item(item) == wrestling);
            async move {
                state
                    .filter_cards(profile, vec![&mut items])
                    .await
                    .map_err(|_| anyhow::anyhow!("history eligibility unavailable"))?;
                Ok(items)
            }
        })
        .await
}

async fn fetch_history_feed_page(
    state: &Arc<BrainState>,
    feed: &str,
    section: &str,
    page: u32,
) -> Result<FeedPageResponse> {
    let (mut items, has_more) = history_page(state, section, page).await?;

    // TMDb titles hydrate from TMDb; native `al:` / `work:` titles from AniList.
    let unhydrated: Vec<(usize, String, MediaKind, Option<u64>)> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            if item.poster_path.is_some() {
                None
            } else if velvet_db::is_native_media_id(&item.id) {
                Some((idx, item.id.clone(), item.kind, None))
            } else {
                item.ids
                    .tmdb
                    .map(|tmdb_id| (idx, item.id.clone(), item.kind, Some(tmdb_id)))
            }
        })
        .collect();

    if !unhydrated.is_empty() {
        let sync_count = unhydrated.len().min(HISTORY_SYNC_HYDRATE_LIMIT);
        let has_remainder = unhydrated.len() > sync_count;
        let sync_batch = unhydrated.into_iter().take(sync_count);
        let hydrated = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            futures::stream::iter(sync_batch.map(|(idx, id, kind, tmdb_id)| async move {
                (idx, state.hydrate_history_item(&id, kind, tmdb_id).await)
            }))
            .buffer_unordered(4)
            .collect::<Vec<_>>(),
        )
        .await;
        let timed_out = match hydrated {
            Ok(results) => {
                for (idx, maybe_item) in results {
                    if let Some(mut fresh) = maybe_item {
                        fresh.progress = items[idx].progress.clone();
                        items[idx] = fresh;
                    }
                }
                false
            }
            Err(_) => true,
        };
        let id = velvet_db::viewer::current();
        if (has_remainder || timed_out)
            && let Some(job_guard) =
                state.try_begin_job(&velvet_db::profiles::viewer_key(&id, "hydrate:history"))
        {
            let bg_state = state.clone();
            tokio::spawn(velvet_db::viewer::scope(id, async move {
                let _job_guard = job_guard;
                bg_state.run_history_hydration().await;
            }));
        }
        state.db.stamp_saved_items(&mut items);
    }

    if section == "anime" {
        crate::anime_enrich::unify_anime_cards(state, &mut items, Some(state)).await;
        crate::anime_enrich::dedupe_anime_identities(state, &mut items).await;
    }

    Ok(FeedPageResponse {
        feed: feed.into(),
        title: "History".into(),
        section: section.into(),
        page,
        has_more,
        total_results: None,
        items,
    })
}

/// Maximum time a cold interactive feed page spends synchronously downloading
/// artwork before deferring the remaining items to background materialization.
const COLD_FEED_ART_BUDGET: std::time::Duration = std::time::Duration::from_millis(1200);
/// Leading items materialized inline on a cold feed page (hero + top visible row).
const COLD_FEED_INLINE_ITEMS: usize = 6;

/// Live feed page: plugin fetch, artwork materialization, catalog upsert,
/// then store the progress-free page in `brain_kv` for warm reads.
///
/// When `progressive` is true (interactive cold open), only the top items are
/// materialized synchronously under [`COLD_FEED_ART_BUDGET`]; remaining remote
/// artwork URLs become durable deferred brain paths (fetched through on demand
/// via `/api/v1/artwork/...`) while a background task finishes downloading,
/// extracts palettes, and updates the cached page.
async fn build_feed_page(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
    is_boxoffice: bool,
    cache_key: &str,
    progressive: bool,
) -> Result<Arc<CachedFeedPage>> {
    let raw_items = state.plugins.fetch_feed(feed, page).await?;
    let observed_at = chrono::Utc::now();
    let has_more = raw_items.len() >= 15 && !is_boxoffice;
    let raw_items = dedupe_by_id(raw_items);
    let raw_items = fill_missing_art(state, raw_items).await;

    let (mut items, deferred_remainder) = if progressive
        && state.config.prewarm_artwork
        && raw_items.len() > COLD_FEED_INLINE_ITEMS
    {
        let mut head = raw_items;
        let tail = head.split_off(COLD_FEED_INLINE_ITEMS);
        let head_done = match tokio::time::timeout(
            COLD_FEED_ART_BUDGET,
            state.materialize_catalog_items(head.clone()),
        )
        .await
        {
            Ok(mat) => mat,
            Err(_) => {
                // Budget exceeded on head: defer head too so the TV renders immediately.
                let mut combined = head;
                combined.extend(tail);
                let deferred = state.defer_catalog_items(combined).await;
                let page_data = finish_feed_page(
                    state,
                    feed,
                    is_boxoffice,
                    cache_key,
                    has_more,
                    deferred,
                    observed_at,
                )
                .await?;
                spawn_warm_feed_materialization(state, feed, page, is_boxoffice, cache_key);
                return Ok(page_data);
            }
        };
        let tail_deferred = state.defer_catalog_items(tail).await;
        let mut combined = head_done;
        combined.extend(tail_deferred);
        (combined, true)
    } else {
        (state.materialize_catalog_items(raw_items).await, false)
    };

    for item in &mut items {
        item.up_next = None;
        item.progress = None;
        item.watched = false;
        item.print_ready = None;
        item.saved = false;
    }
    let page_data = finish_feed_page(
        state,
        feed,
        is_boxoffice,
        cache_key,
        has_more,
        items,
        observed_at,
    )
    .await?;
    if deferred_remainder {
        spawn_warm_feed_materialization(state, feed, page, is_boxoffice, cache_key);
    }
    Ok(page_data)
}

fn spawn_warm_feed_materialization(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
    is_boxoffice: bool,
    cache_key: &str,
) {
    let refresh_job_key = format!("warm:{cache_key}");
    let Some(job_guard) = state.try_begin_job(&refresh_job_key) else {
        return;
    };
    let bg_state = state.clone();
    let bg_feed = feed.to_string();
    let bg_key = cache_key.to_string();
    tokio::spawn(async move {
        let _job_guard = job_guard;
        let _ = Box::pin(build_feed_page(
            &bg_state,
            &bg_feed,
            page,
            is_boxoffice,
            &bg_key,
            false,
        ))
        .await;
    });
}

/// The items of a fetched feed page as they are cached: without per-viewer
/// state, anime unified, and merged with what the catalog already knew.
async fn settle_feed_items(
    state: &Arc<BrainState>,
    feed: &str,
    mut items: Vec<MediaItem>,
    observed_at: chrono::DateTime<chrono::Utc>,
) -> Vec<MediaItem> {
    unify_feed_items(state, feed, &mut items).await;
    let merged = state
        .db
        .upsert_catalog_items_observed(&items, observed_at)
        .await;
    merged_feed_items(feed, items, merged.ok())
}

/// [`settle_feed_items`] for a page of a custom addon. Its artwork mappings
/// and catalog rows are written together, and only while the addon is still
/// configured as when the page was asked for.
pub(crate) async fn settle_addon_items(
    state: &Arc<BrainState>,
    feed: &str,
    shelf: &velvet_plugins::AddonCatalogFeed,
    mut items: Vec<MediaItem>,
    observed_at: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<MediaItem>, ShelfChanged> {
    prefer_stored_artwork(state, items.iter_mut().collect()).await;
    let sources = proxy_artwork(&mut items);
    unify_feed_items(state, feed, &mut items).await;
    let current = || state.plugins.addon_catalog_is_current(shelf);
    let merged = match store_addon_cards(state, &items, &sources, observed_at, &current).await {
        Ok(None) => return Err(ShelfChanged),
        Ok(merged) => merged,
        Err(err) => {
            tracing::debug!(feed, error = %err, "addon catalog upsert failed");
            None
        }
    };
    Ok(merged_feed_items(feed, items, merged))
}

async fn unify_feed_items(state: &Arc<BrainState>, feed: &str, items: &mut [MediaItem]) {
    for item in items.iter_mut() {
        item.up_next = None;
        item.progress = None;
        item.watched = false;
        item.print_ready = None;
        item.saved = false;
    }
    if feed_meta(feed).1 == "anime" {
        // Popular / Trending anime open the same AniList Franchise Spine as
        // This Season. No rating pass here: the TMDb score is what gets
        // cached and upserted; `fetch_feed_page` overlays AniList scores on
        // every read (a blank pending score must never pin for 12 hours).
        crate::anime_enrich::unify_anime_cards_for_cache(state, items, Some(state)).await;
    }
}

fn merged_feed_items(
    feed: &str,
    mut items: Vec<MediaItem>,
    merged: Option<Vec<MediaItem>>,
) -> Vec<MediaItem> {
    // Serve and cache the merged rows so previously hydrated fields (Anime
    // kind, clearlogos, IMDb ids, ...) survive bare feed entries.
    if let Some(merged) = merged
        && merged.len() == items.len()
    {
        items = merged;
        for item in &mut items {
            item.progress = None;
        }
    }
    if keeps_anime_off_shelf(feed) {
        items.retain(|item| item.kind != MediaKind::Anime);
    }
    items
}

#[allow(clippy::too_many_arguments)]
async fn finish_feed_page(
    state: &Arc<BrainState>,
    feed: &str,
    _is_boxoffice: bool,
    cache_key: &str,
    has_more: bool,
    items: Vec<MediaItem>,
    observed_at: chrono::DateTime<chrono::Utc>,
) -> Result<Arc<CachedFeedPage>> {
    let items = settle_feed_items(state, feed, items, observed_at).await;
    let page_data = Arc::new(CachedFeedPage { has_more, items });
    // An empty answer is normally not cached (a flaky upstream must not blank a
    // warm page), but a shelf page TMDb confirms is gone replaces the stale copy.
    if (!page_data.items.is_empty() || is_shelf_feed(feed))
        && let Ok(raw) = serde_json::to_string(&*page_data)
        && state.db.kv_set(cache_key, &raw).await.is_ok()
    {
        state.remember_feed_page(cache_key, page_data.clone(), chrono::Utc::now());
    }
    Ok(page_data)
}

/// Refresh a stale cached feed page off the request path (one per key).
fn spawn_feed_refresh(state: &Arc<BrainState>, feed: String, page: u32, cache_key: String) {
    let Some(job_guard) = state.try_begin_job(&cache_key) else {
        return;
    };
    let state = state.clone();
    tokio::spawn(async move {
        let _job_guard = job_guard;
        let is_boxoffice = feed.eq_ignore_ascii_case("boxoffice_movies");
        if let Err(err) =
            build_feed_page(&state, &feed, page, is_boxoffice, &cache_key, false).await
        {
            tracing::debug!(feed, page, error = %err, "background feed refresh failed");
        }
    });
}

/// Drop repeated ids (TMDb pages shift between requests; merged feeds overlap).
pub fn dedupe_by_id(items: Vec<MediaItem>) -> Vec<MediaItem> {
    let mut seen = HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.id.clone()))
        .collect()
}

/// Trakt feeds often omit posters/backdrops: reuse the cached catalog copy's
/// artwork, else fall back to TMDb details through the shared hydrator.
async fn fill_missing_art(state: &Arc<BrainState>, items: Vec<MediaItem>) -> Vec<MediaItem> {
    futures::stream::iter(items.into_iter().map(|mut item| async move {
        if item.poster_path.is_some() && item.backdrop_path.is_some() {
            return item;
        }
        if item.ids.tmdb.is_none() {
            return item;
        }
        let source = match state.db.get_catalog_item(&item.id).await {
            Ok(Some(mut cached)) => {
                state.strip_dead_artwork_paths(&mut cached).await;
                if cached.poster_path.is_some() && cached.backdrop_path.is_some() {
                    Some(cached)
                } else {
                    state
                        .hydrate_media_item(&item.id, item.kind, item.ids.tmdb)
                        .await
                }
            }
            _ => {
                state
                    .hydrate_media_item(&item.id, item.kind, item.ids.tmdb)
                    .await
            }
        };
        if let Some(source) = source {
            item.poster_path = item.poster_path.or(source.poster_path);
            item.backdrop_path = item.backdrop_path.or(source.backdrop_path);
            item.landscape_path = item.landscape_path.or(source.landscape_path);
            item.clearlogo_path = item.clearlogo_path.or(source.clearlogo_path);
            if item.ids.imdb.is_none() {
                item.ids.imdb = source.ids.imdb;
            }
            if item.original_language.is_none() {
                item.original_language = source.original_language;
            }
        }
        item
    }))
    .buffered(6)
    .collect()
    .await
}

fn season_activity<'a>(
    progress: impl Iterator<Item = &'a WatchProgress> + Clone,
) -> (u16, Option<u16>) {
    let watched = progress.clone().filter(|p| p.watched).count();
    let in_progress = progress
        .filter(|p| velvet_db::has_resume_point(p))
        .max_by_key(|p| p.last_played)
        .and_then(|p| p.episode);
    (u16::try_from(watched).unwrap_or(u16::MAX), in_progress)
}

/// Archive shows number their seasons by year: those read as the year itself.
const FIRST_YEAR_SEASON: u16 = 1900;

fn season_name(season: u16) -> String {
    match season {
        0 => "Specials".into(),
        FIRST_YEAR_SEASON.. => season.to_string(),
        _ => format!("Season {season}"),
    }
}

/// The season that follows `active` among those a show has. Year seasons leave
/// gaps (1930, then 1932).
fn season_after(active: u16, seasons: &[SeasonSummary]) -> Option<u16> {
    seasons
        .iter()
        .map(|s| s.season_number)
        .filter(|&s| s > active)
        .min()
}

/// Live local copies of a show's episodes this viewer may use.
pub(crate) async fn permitted_local_units(
    state: &BrainState,
    profile: &velvet_proto::profiles::Profile,
    show: LocalShowKey<'_>,
    season: Option<u16>,
) -> Result<Vec<(LocalFile, LocalUnit)>> {
    if !state.has_local_libraries() {
        return Ok(Vec::new());
    }
    let mut rows = state.db.local_series_units(show, season).await?;
    rows.retain(|(file, _)| {
        state.local_config(&file.library_id).is_some()
            && crate::parental::local_library_allowed(profile, &file.library_id)
    });
    Ok(rows)
}

/// What a show is known by. Anything missing is no restriction.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ShowIds<'a> {
    pub tmdb: Option<i64>,
    pub imdb: Option<&'a str>,
    pub work: Option<i64>,
}

impl ShowIds<'_> {
    /// A copy found by one of these that also names a different show or cour
    /// is not this one, as in `OwnedLookup::accepts`.
    pub(crate) fn agree(&self, tmdb: Option<i64>, imdb: Option<&str>, work: Option<i64>) -> bool {
        (self.tmdb.is_none() || tmdb.is_none() || tmdb == self.tmdb)
            && (self.imdb.is_none() || imdb.is_none() || imdb == self.imdb)
            && (self.work.is_none() || work.is_none() || work == self.work)
    }
}

/// Each indexed unit is a coordinate, including every episode of a combined file.
/// Permissions apply to copies before coordinates are deduplicated.
#[derive(Default)]
pub(crate) struct EpisodeRows {
    pub local: Vec<(LocalFile, LocalUnit)>,
    pub adapters: Vec<(AdapterItem, AdapterUnit)>,
    /// Indexed on an enabled server that can't play them right now.
    offline: Vec<(AdapterItem, AdapterUnit)>,
}

impl EpisodeRows {
    /// Every copy indexed under any of these identities, unless [`ShowIds`]
    /// disagree.
    pub(crate) async fn load(
        state: &BrainState,
        tmdb: Option<u64>,
        imdb: Option<&str>,
        work: Option<i64>,
        season: Option<u16>,
    ) -> Result<Self> {
        let profile = state
            .content_profile()
            .await
            .map_err(|_| anyhow!("content profile unavailable"))?;
        let tmdb = tmdb.map(i64::try_from).transpose()?;
        let ids = ShowIds { tmdb, imdb, work };
        let mut result = Self::default();
        let mut seen = HashSet::new();
        for key in [
            tmdb.map(LocalShowKey::Tmdb),
            imdb.map(LocalShowKey::Imdb),
            work.map(LocalShowKey::Work),
        ]
        .into_iter()
        .flatten()
        {
            for (file, unit) in permitted_local_units(state, &profile, key, season).await? {
                if ids.agree(file.tmdb_id, file.imdb_id.as_deref(), file.work_id)
                    && seen.insert((file.file_id.clone(), unit.season, unit.episode))
                {
                    result.local.push((file, unit));
                }
            }
        }
        let enabled = state.adapters.enabled_adapter_ids();
        if enabled.is_empty() {
            return Ok(result);
        }
        let online = state.adapters.available_inventory(&state.db).await?;
        let mut seen = HashSet::new();
        for key in [
            tmdb.map(AdapterShowKey::Tmdb),
            imdb.map(AdapterShowKey::Imdb),
            work.map(AdapterShowKey::Work),
        ]
        .into_iter()
        .flatten()
        {
            for (item, unit) in state.db.adapter_series_units(key, &enabled, season).await? {
                if item.media_kind == "movie"
                    || !ids.agree(item.tmdb_id, item.imdb_id.as_deref(), item.work_id)
                    || !crate::parental::adapter_library_allowed(
                        &profile,
                        &item.adapter_id,
                        &item.library_keys,
                    )
                    || !seen.insert((item.item_uid.clone(), unit.season, unit.episode))
                {
                    continue;
                }
                if online.contains_key(&item.adapter_id) {
                    result.adapters.push((item, unit));
                } else {
                    result.offline.push((item, unit));
                }
            }
        }
        Ok(result)
    }

    /// The full catalog keeps listing an unreachable server's episodes.
    /// They never count as owned.
    fn with_offline(mut self) -> Self {
        self.adapters.append(&mut self.offline);
        self
    }

    /// `imdb` is what [`known_imdb`] found for a TMDb show.
    async fn for_show(state: &BrainState, show: &ShowId, imdb: Option<&str>) -> Result<Self> {
        match show {
            ShowId::Tmdb(id) => Self::load(state, Some(*id), imdb, None, None).await,
            ShowId::Imdb(id) => {
                let tmdb = state
                    .db
                    .tmdb_ids_for_imdb(&[(velvet_db::imdb::ImdbKind::Show, id)])
                    .await?
                    .first()
                    .copied()
                    .flatten();
                Self::load(state, tmdb, Some(id), None, None).await
            }
            ShowId::Local(id) => {
                let profile = state
                    .content_profile()
                    .await
                    .map_err(|_| anyhow!("content profile unavailable"))?;
                Ok(Self {
                    local: permitted_local_units(state, &profile, LocalShowKey::Local(id), None)
                        .await?,
                    ..Self::default()
                })
            }
        }
    }

    fn coordinates(&self) -> BTreeMap<u16, BTreeSet<u16>> {
        let mut out = BTreeMap::<u16, BTreeSet<u16>>::new();
        for (season, episode) in self
            .local
            .iter()
            .map(|(_, u)| (u.season, u.episode))
            .chain(self.adapters.iter().map(|(_, u)| (u.season, u.episode)))
        {
            if let (Ok(s), Ok(e @ 1..)) = (u16::try_from(season), u16::try_from(episode)) {
                out.entry(s).or_default().insert(e);
            }
        }
        out
    }

    /// The provider's episodes an owned season is described by: those with the
    /// same numbers, and those a winning `.nfo` names under another one.
    /// [`Self::owned_season`] drops the latter again.
    fn keep_described(
        &self,
        state: &BrainState,
        season: u16,
        numbers: &BTreeSet<u16>,
        episodes: &mut Vec<TmdbEpisodeEntry>,
    ) {
        let named: Vec<_> = self
            .local
            .iter()
            .filter(|(_, unit)| unit.season == i64::from(season))
            .filter_map(|(file, unit)| EpisodeIdentity::of(state, [(file, unit)]))
            .collect();
        episodes.retain(|ep| {
            numbers.contains(&ep.episode_number)
                || named.iter().any(|own| {
                    let title = own.title.as_deref().zip(ep.name.as_deref());
                    title.is_some_and(|(a, b)| same_title(a, b))
                        || days_apart(own.aired.as_deref(), ep.air_date.as_deref())
                            .is_some_and(|days| days <= 2)
                })
        });
    }

    /// Metadata can be incomplete. Keep provider fields when available and
    /// supply missing owned episodes from the index, including sparse seasons.
    fn owned_season(
        &self,
        state: &BrainState,
        season: u16,
        episodes: &mut Vec<EpisodeItem>,
        numbers: Option<&BTreeSet<u16>>,
        progress: &[WatchProgress],
    ) {
        let Some(numbers) = numbers else {
            episodes.clear();
            return;
        };
        let provider = episodes.clone();
        let mut seen = HashSet::new();
        episodes.retain(|ep| {
            ep.season == season && numbers.contains(&ep.episode) && seen.insert(ep.episode)
        });
        let mut by_episode = build_progress_map(progress);
        for (row, unit) in &self.adapters {
            if unit.season == i64::from(season)
                && let Ok(episode) = u16::try_from(unit.episode)
                && numbers.contains(&episode)
                && seen.insert(episode)
            {
                episodes.push(adapter_episode(
                    row,
                    season,
                    episode,
                    by_episode.remove(&(season, episode)),
                ));
            }
        }
        merge_episodes_of(
            state,
            &provider,
            episodes,
            &self.local,
            season,
            &mut by_episode,
            |unit| u16::try_from(unit.episode).is_ok_and(|n| numbers.contains(&n)),
        );
    }
}

/// The IMDb id of a TMDb show, without asking TMDb.
async fn known_imdb(state: &BrainState, asked: &ShowId, show: &ShowId) -> Result<Option<String>> {
    if let ShowId::Imdb(id) = asked {
        return Ok(Some(id.clone()));
    }
    if let ShowId::Tmdb(id) = show
        && has_inventory(state)
    {
        for prefix in ["series", "anime"] {
            if let Some(card) = state.db.get_catalog_item(&format!("{prefix}:{id}")).await?
                && card.ids.imdb.is_some()
            {
                return Ok(card.ids.imdb);
            }
        }
    }
    Ok(None)
}

fn has_inventory(state: &BrainState) -> bool {
    state.has_local_libraries() || state.adapters.has_enabled_adapters()
}

pub(crate) fn adapter_episode(
    row: &AdapterItem,
    season: u16,
    episode: u16,
    progress: Option<WatchProgress>,
) -> EpisodeItem {
    EpisodeItem {
        display_season: None,
        season,
        episode,
        title: format!("Episode {episode}"),
        overview: row.overview.clone(),
        air_date: None,
        runtime_mins: row.runtime_mins.and_then(|r| u16::try_from(r).ok()),
        rating: None,
        still_path: row.backdrop_path.clone(),
        progress,
    }
}

/// The season is a navigation hint only. Every copy keeps the same progress key.
#[derive(Default)]
struct Specials {
    positions: BTreeMap<u16, velvet_db::local::SpecialPlacement>,
    episodes: Vec<EpisodeItem>,
}

impl Specials {
    fn from_rows(
        state: &BrainState,
        show: &ShowId,
        inline: bool,
        rows: &[(LocalFile, LocalUnit)],
    ) -> Self {
        if !inline
            || matches!(show, ShowId::Tmdb(id) if crate::wrestling::weekly_show_by_tmdb(*id).is_some())
        {
            return Self::default();
        }
        let mut specials = Self::default();
        for (_, unit) in rows.iter().filter(|(_, u)| u.season == 0) {
            if let (Ok(n), Some(position)) = (u16::try_from(unit.episode), unit.placement()) {
                specials.positions.entry(n).or_insert(position);
            }
        }
        if !specials.positions.is_empty() {
            merge_episodes(
                state,
                &mut specials.episodes,
                rows,
                0,
                &mut HashMap::new(),
                |u| u.placement().is_some(),
            );
        }
        specials
    }

    fn host(&self, progress: &WatchProgress) -> Option<u16> {
        match progress.season? {
            0 => self.positions.get(&progress.episode?).map(|pos| pos.season),
            s => Some(s),
        }
    }

    fn place(&self, season: u16, episodes: &mut Vec<EpisodeItem>, progress: &[WatchProgress]) {
        if season == 0 || episodes.is_empty() || self.positions.is_empty() {
            return;
        }
        let by_episode = build_progress_map(progress);
        for special in &self.episodes {
            let Some(pos) = self
                .positions
                .get(&special.episode)
                .filter(|pos| pos.season == season)
            else {
                continue;
            };
            let mut ep = special.clone();
            ep.progress = by_episode.get(&(0, ep.episode)).cloned();
            ep.display_season = Some(pos.season);
            episodes.push(ep);
        }
        episodes.sort_by_key(|ep| {
            velvet_db::local::display_order(ep.season, ep.episode, &self.positions)
        });
    }
}

struct AdapterSeries {
    item: MediaItem,
    seasons: BTreeMap<u16, Vec<EpisodeItem>>,
    progress: Vec<WatchProgress>,
}

async fn indexed_series(
    state: &Arc<BrainState>,
    show: &ShowId,
    rows: &EpisodeRows,
) -> Result<Option<AdapterSeries>> {
    let adapter_rows = &rows.adapters;
    let local_rows = &rows.local;
    let item = if let Some((first, _)) = adapter_rows.first() {
        crate::adapters::media_item_from_adapter(first, AdaptivePalette::default())
    } else if let Some((first, _)) = local_rows.first() {
        let Some(mut card) = state.local_file_card(first.clone()) else {
            return Ok(None);
        };
        if matches!(show, ShowId::Tmdb(_))
            && let Ok(Some(cached)) = state.db.get_catalog_item(&card.id).await
        {
            card = cached;
        }
        card
    } else {
        return Ok(None);
    };

    let mut item = item;

    if let ShowId::Imdb(id) = show {
        item.id = format!("{}:{id}", item.kind.as_str());
        item.ids.imdb = Some(id.clone());
    }
    let progress = match show {
        ShowId::Tmdb(id) => series_progress(state, *id, Some(item.kind)).await?,
        ShowId::Local(id) | ShowId::Imdb(id) => {
            let mut rows = state.db.show_watch_progress(id).await?;
            for row in &mut rows {
                state.db.normalize_watched(row, Some(item.kind));
            }
            rows
        }
    };
    let mut seasons = BTreeMap::new();
    for (season, numbers) in rows.coordinates() {
        let mut episodes = Vec::new();
        rows.owned_season(state, season, &mut episodes, Some(&numbers), &progress);
        for ep in &mut episodes {
            if ep.still_path.is_none() {
                ep.still_path.clone_from(&item.backdrop_path);
            }
        }
        seasons.insert(season, episodes);
    }
    Ok((!seasons.is_empty()).then_some(AdapterSeries {
        item,
        seasons,
        progress,
    }))
}

fn local_seasons(rows: &[(LocalFile, LocalUnit)]) -> BTreeSet<u16> {
    rows.iter()
        .filter_map(|(_, unit)| u16::try_from(unit.season).ok())
        .collect()
}

fn newest_progress<'a>(rows: impl Iterator<Item = &'a WatchProgress>) -> Option<WatchProgress> {
    rows.max_by_key(|p| (p.last_played, p.season, p.episode))
        .cloned()
}

/// The detail of a show whose episodes come from a complete list, not from
/// TMDb season by season.
async fn listed_series_detail(
    state: &Arc<BrainState>,
    series: AdapterSeries,
    specials: &Specials,
    restrict: bool,
) -> Result<SeriesDetailResponse> {
    let AdapterSeries {
        mut item,
        seasons: mut available,
        progress,
    } = series;
    let latest_owned = restrict.then(|| {
        newest_progress(progress.iter().filter(|p| {
            p.season
                .and_then(|s| available.get(&s))
                .is_some_and(|eps| eps.iter().any(|ep| Some(ep.episode) == p.episode))
        }))
    });
    let mut seasons = Vec::with_capacity(available.len());
    for (&season, episodes) in &available {
        let (watched_count, in_progress_episode) =
            season_activity(episodes.iter().filter_map(|ep| ep.progress.as_ref()));
        seasons.push(SeasonSummary {
            season_number: season,
            name: season_name(season),
            overview: String::new(),
            air_date: None,
            episode_count: u16::try_from(episodes.len()).unwrap_or(u16::MAX),
            poster_path: item.poster_path.clone(),
            watched_count,
            in_progress_episode,
        });
    }
    seasons.sort_by_key(|s| (s.season_number == 0, s.season_number));
    // Unavailable episodes and Specials must not displace a regular season.
    let active_season = available
        .values()
        .flatten()
        .filter(|ep| ep.season > 0)
        .filter_map(|ep| ep.progress.as_ref())
        .chain(progress.iter().filter(|p| {
            p.season == Some(0)
                && (p.watched || velvet_db::has_resume_point(p))
                && specials.host(p).is_some_and(|s| available.contains_key(&s))
        }))
        .max_by_key(|p| (p.last_played, specials.host(p)))
        .and_then(|p| specials.host(p))
        .or_else(|| seasons.first().map(|s| s.season_number))
        .unwrap_or(0);
    let mut episodes = available.remove(&active_season).unwrap_or_default();
    specials.place(active_season, &mut episodes, &progress);
    let next = season_after(active_season, &seasons)
        .and_then(|s| {
            let eps = available.get_mut(&s)?;
            specials.place(s, eps, &progress);
            Some(&*eps)
        })
        .map(Vec::as_slice)
        .unwrap_or_default();
    let next_up = compute_next_up(active_season, &episodes, &progress, &seasons, next);
    state
        .overlay_local_nfo_for_viewer(std::slice::from_mut(&mut item))
        .await;
    state.db.stamp_saved_item(&mut item);
    state
        .db
        .attach_latest_progress(std::slice::from_mut(&mut item))
        .await?;
    if let Some(latest) = latest_owned {
        item.progress = latest;
    }
    stamp_title_watched(state, std::slice::from_mut(&mut item));
    Ok(SeriesDetailResponse {
        item,
        seasons,
        active_season,
        episodes,
        next_up,
        extras: Vec::new(),
    })
}

/// The show a client asked for: by TMDb id, by IMDb id for a card nothing
/// has matched to TMDb (yet), or by the id of a local-only show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ShowId {
    Tmdb(u64),
    Imdb(String),
    Local(String),
}

impl ShowId {
    /// The `{tmdb_id}` of `/api/v1/series/{tmdb_id}`.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        if velvet_db::imdb::valid_imdb_id(raw) {
            return Some(Self::Imdb(raw.to_owned()));
        }
        if velvet_db::local::valid_local_show_id(raw) {
            return Some(Self::Local(raw.to_owned()));
        }
        raw.parse().ok().map(Self::Tmdb)
    }

    pub(crate) fn media_id(&self) -> String {
        match self {
            Self::Tmdb(id) => format!("series:{id}"),
            Self::Imdb(id) | Self::Local(id) => format!("series:{id}"),
        }
    }

    /// This show by TMDb id, where that can be found out.
    pub(crate) async fn resolved(&self, state: &BrainState) -> Self {
        crate::imdb::resolve_media_id(state, &self.media_id())
            .await
            .and_then(|id| velvet_db::parse_tmdb_media_id(&id))
            .map_or_else(|| self.clone(), Self::Tmdb)
    }
}

/// Episodes of a show nothing could match to TMDb, by season: Cinemeta lists
/// them under the same IMDb numbering the addons use.
async fn imdb_seasons(
    state: &Arc<BrainState>,
    imdb: &str,
) -> Result<Option<(BTreeMap<u16, Vec<EpisodeItem>>, Vec<WatchProgress>)>> {
    let listed = crate::episode_map::cinemeta_episodes(state, imdb)
        .await
        .unwrap_or_default();
    if listed.is_empty() && !state.has_local_libraries() {
        return Ok(None);
    }
    let progress = state.db.show_watch_progress(imdb).await?;
    let mut by_episode = build_progress_map(&progress);
    let mut seasons: BTreeMap<u16, Vec<EpisodeItem>> = BTreeMap::new();
    for ep in listed {
        let episodes = seasons.entry(ep.season).or_default();
        if episodes.iter().any(|known| known.episode == ep.episode) {
            continue;
        }
        episodes.push(EpisodeItem {
            display_season: None,
            season: ep.season,
            episode: ep.episode,
            title: ep.name.unwrap_or_else(|| format!("Episode {}", ep.episode)),
            overview: String::new(),
            air_date: ep.released,
            runtime_mins: None,
            rating: None,
            still_path: None,
            progress: by_episode.remove(&(ep.season, ep.episode)),
        });
    }
    for episodes in seasons.values_mut() {
        episodes.sort_by_key(|ep| ep.episode);
    }
    // Cinemeta may omit Specials entirely. Keep their canonical copies
    // accessible, including when local files are the only episode list.
    if state.has_local_libraries() {
        let profile = state
            .content_profile()
            .await
            .map_err(|_| anyhow!("content profile unavailable"))?;
        let rows = permitted_local_units(state, &profile, LocalShowKey::Imdb(imdb), None).await?;
        for season in local_seasons(&rows) {
            merge_episodes(
                state,
                seasons.entry(season).or_default(),
                &rows,
                season,
                &mut by_episode,
                |_| true,
            );
        }
        seasons.retain(|_, episodes| !episodes.is_empty());
    }
    Ok((!seasons.is_empty()).then_some((seasons, progress)))
}

pub(crate) async fn show_detail_scoped(
    state: &Arc<BrainState>,
    asked: &ShowId,
    show: &ShowId,
    inline: bool,
    scope: EpisodeScope,
) -> Result<SeriesDetailResponse> {
    let imdb = known_imdb(state, asked, show).await?;
    let detail = show_detail(state, asked, show, inline, scope, imdb.as_deref()).await?;
    // The first open of a show is what teaches its IMDb id, which can add
    // copies that carry no other id and rule out ones that name another show.
    // The second pass reads what the first one cached.
    if imdb.is_none()
        && matches!(show, ShowId::Tmdb(_))
        && let Some(imdb) = known_imdb(state, asked, show).await?
    {
        return show_detail(state, asked, show, inline, scope, Some(&imdb)).await;
    }
    Ok(detail)
}

/// `owned` and `ended` of a show, decided as on its page.
pub(crate) async fn show_ownership(
    state: &BrainState,
    asked: &ShowId,
    show: &ShowId,
) -> Result<(bool, Option<bool>)> {
    let imdb = known_imdb(state, asked, show).await?;
    let owned = has_inventory(state)
        && !EpisodeRows::for_show(state, show, imdb.as_deref())
            .await?
            .coordinates()
            .is_empty();
    let ended = match show {
        ShowId::Tmdb(id) if state.has_secret("tmdb") => tmdb_show_raw(state, *id)
            .await
            .ok()
            .and_then(|raw| serde_json::from_str::<TmdbShowSummary>(&raw).ok())
            .and_then(|summary| summary.ended()),
        _ => None,
    };
    Ok((owned, ended))
}

async fn show_detail(
    state: &Arc<BrainState>,
    asked: &ShowId,
    show: &ShowId,
    inline: bool,
    scope: EpisodeScope,
    imdb: Option<&str>,
) -> Result<SeriesDetailResponse> {
    let mut rows = EpisodeRows::for_show(state, show, imdb).await?;
    let owned = !rows.coordinates().is_empty();
    let restrict = scope.restrict(owned);
    if !restrict {
        rows = rows.with_offline();
    }
    let specials = &Specials::from_rows(state, show, inline, &rows.local);
    let mut detail = match show {
        ShowId::Tmdb(id) if state.has_secret("tmdb") => {
            match tmdb_series_detail(state, *id, specials, &rows, restrict).await {
                Ok(detail) => detail,
                Err(err) => {
                    let series = indexed_series(state, show, &rows).await?.ok_or(err)?;
                    listed_series_detail(state, series, specials, restrict).await?
                }
            }
        }
        ShowId::Imdb(imdb) => {
            let mut card = None;
            for prefix in ["series", "anime"] {
                card = state
                    .db
                    .get_catalog_item(&format!("{prefix}:{imdb}"))
                    .await?;
                if card.is_some() {
                    break;
                }
            }
            let indexed = indexed_series(state, show, &rows).await?;
            let series = if restrict {
                match (indexed, card) {
                    (Some(mut series), card) => {
                        if let Some(item) = card {
                            series.item = item;
                        }
                        series
                    }
                    (None, Some(item)) => AdapterSeries {
                        item,
                        seasons: BTreeMap::new(),
                        progress: vec![],
                    },
                    _ => return Err(NoEpisodeList.into()),
                }
            } else if let Some(item) = card
                && let Some((seasons, progress)) = imdb_seasons(state, imdb).await?
            {
                AdapterSeries {
                    item,
                    seasons,
                    progress,
                }
            } else {
                indexed.ok_or(NoEpisodeList)?
            };
            listed_series_detail(state, series, specials, restrict).await?
        }
        _ => {
            let series = indexed_series(state, show, &rows)
                .await?
                .ok_or(NoEpisodeList)?;
            listed_series_detail(state, series, specials, restrict).await?
        }
    };
    // Stamp after all catalog writes so one viewer never seeds another's card.
    detail.item.owned = Some(owned);
    if let ShowId::Imdb(imdb) = asked {
        detail.item.ids.imdb = Some(imdb.clone());
    }
    Ok(detail)
}

/// No source lists the episodes of an IMDb-only show.
#[derive(Debug)]
pub(crate) struct NoEpisodeList;

impl std::fmt::Display for NoEpisodeList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no episode list for this show")
    }
}

impl std::error::Error for NoEpisodeList {}

/// [`fetch_season_episodes`] for either kind of id.
pub(crate) async fn fetch_show_season(
    state: &Arc<BrainState>,
    show: &ShowId,
    season: u16,
    inline: bool,
) -> Result<SeasonEpisodesResponse> {
    show_season_scoped(state, show, show, season, inline, EpisodeScope::Catalog).await
}

pub(crate) async fn show_season_scoped(
    state: &Arc<BrainState>,
    asked: &ShowId,
    show: &ShowId,
    season: u16,
    inline: bool,
    scope: EpisodeScope,
) -> Result<SeasonEpisodesResponse> {
    if !inline
        && scope == EpisodeScope::Catalog
        && state.has_secret("tmdb")
        && let ShowId::Tmdb(id) = show
    {
        return fetch_season_episodes(state, *id, season).await;
    }
    let mut imdb = known_imdb(state, asked, show).await?;
    if imdb.is_none()
        && scope != EpisodeScope::Catalog
        && has_inventory(state)
        && state.has_secret("tmdb")
        && let ShowId::Tmdb(id) = show
        && load_or_fetch_show_item(state, *id).await.is_ok()
    {
        imdb = known_imdb(state, asked, show).await?;
    }
    let rows = EpisodeRows::for_show(state, show, imdb.as_deref()).await?;
    let specials = Specials::from_rows(state, show, inline, &rows.local);
    let coords = rows.coordinates();
    let mut response = if matches!(show, ShowId::Local(_)) {
        let mut series = indexed_series(state, show, &rows)
            .await?
            .ok_or(NoEpisodeList)?;
        SeasonEpisodesResponse {
            media_id: series.item.id,
            tmdb_id: 0,
            season,
            name: season_name(season),
            episodes: match series.seasons.remove(&season) {
                Some(episodes) => episodes,
                None if scope.restrict(!coords.is_empty()) => Vec::new(),
                None => return Err(NoEpisodeList.into()),
            },
        }
    } else if scope.restrict(!coords.is_empty()) {
        let mut response = SeasonEpisodesResponse {
            media_id: show.media_id(),
            tmdb_id: match show {
                ShowId::Tmdb(id) => *id,
                _ => 0,
            },
            season,
            name: season_name(season),
            episodes: Vec::new(),
        };
        if let Some(numbers) = coords.get(&season) {
            let progress = match show {
                ShowId::Tmdb(id) => {
                    series_progress(state, *id, show_kind_hint(state, *id).await).await?
                }
                ShowId::Imdb(id) | ShowId::Local(id) => state.db.show_watch_progress(id).await?,
            };
            if let ShowId::Tmdb(id) = show
                && state.has_secret("tmdb")
                && let Ok(mut detail) = load_season_detail(state, *id, season).await
            {
                rows.keep_described(state, season, numbers, &mut detail.episodes);
                response =
                    season_episodes_with_progress(state, *id, season, &progress, detail).await;
            }
            rows.owned_season(
                state,
                season,
                &mut response.episodes,
                Some(numbers),
                &progress,
            );
        }
        response
    } else if let ShowId::Tmdb(id) = show {
        if state.has_secret("tmdb") {
            fetch_season_episodes(state, *id, season).await?
        } else {
            indexed_season(state, *id, season, &rows.with_offline()).await?
        }
    } else {
        let ShowId::Imdb(imdb) = show else {
            unreachable!()
        };
        let episodes = imdb_seasons(state, imdb)
            .await?
            .and_then(|(mut seasons, _)| seasons.remove(&season))
            .ok_or(NoEpisodeList)?;
        SeasonEpisodesResponse {
            media_id: show.media_id(),
            tmdb_id: 0,
            season,
            name: season_name(season),
            episodes,
        }
    };
    if season > 0 && !specials.positions.is_empty() {
        let mut progress = match show {
            ShowId::Tmdb(id) => {
                series_progress(state, *id, show_kind_hint(state, *id).await).await?
            }
            ShowId::Local(id) | ShowId::Imdb(id) => state.db.show_watch_progress(id).await?,
        };
        if response.media_id.starts_with("anime:") {
            for row in &mut progress {
                state.db.normalize_watched(row, Some(MediaKind::Anime));
            }
        }
        specials.place(season, &mut response.episodes, &progress);
    }
    Ok(response)
}

pub async fn fetch_series_detail(
    state: &Arc<BrainState>,
    tmdb_id: u64,
) -> Result<SeriesDetailResponse> {
    let show = ShowId::Tmdb(tmdb_id);
    show_detail_scoped(state, &show, &show, false, EpisodeScope::Catalog).await
}

async fn tmdb_series_detail(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    specials: &Specials,
    rows: &EpisodeRows,
    restrict: bool,
) -> Result<SeriesDetailResponse> {
    let coords = rows.coordinates();
    // Season choice depends on playback recency, not hydrated metadata. Use
    // local progress to start the likely season in the same wave as the show.
    let raw_progress = state.db.series_watch_progress(tmdb_id).await?;
    let mut all_progress: Vec<_> = build_progress_map(&raw_progress).into_values().collect();
    if restrict {
        all_progress.retain(|p| {
            p.season
                .and_then(|s| coords.get(&s))
                .is_some_and(|eps| p.episode.is_some_and(|e| eps.contains(&e)))
        });
    }
    let last_season = all_progress
        .iter()
        .filter(|p| p.season.is_some_and(|s| s > 0))
        .max_by_key(|p| (p.last_played, p.season))
        .and_then(|p| p.season);
    let predicted = last_season
        .or_else(|| restrict.then(|| coords.keys().copied().find(|s| *s > 0).unwrap_or(0)))
        .unwrap_or(1);
    let predicted_progress = || all_progress.iter().filter(|p| p.season == Some(predicted));
    let predicted_next = predicted.checked_add(1).filter(|_| {
        predicted_progress().any(|p| p.watched)
            && !predicted_progress().any(velvet_db::has_resume_point)
    });
    struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);
    impl<T> AbortOnDrop<T> {
        async fn join(mut self) -> Result<T, tokio::task::JoinError> {
            (&mut self.0).await
        }
    }
    impl<T> Drop for AbortOnDrop<T> {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    // Start speculative season reads concurrently without letting an unused or
    // nonexistent prediction delay the show metadata or valid response.
    let spec_active = (!restrict || !coords.is_empty()).then(|| {
        AbortOnDrop(tokio::spawn({
            let state = state.clone();
            async move { load_season_detail(&state, tmdb_id, predicted).await }
        }))
    });
    let spec_next = predicted_next
        .filter(|n| !restrict || coords.contains_key(n))
        .map(|season| {
            let state = state.clone();
            (
                season,
                AbortOnDrop(tokio::spawn(async move {
                    load_season_detail(&state, tmdb_id, season).await
                })),
            )
        });

    let (item, show_raw) = tokio::join!(
        load_or_fetch_show_item(state, tmdb_id),
        tmdb_show_raw(state, tmdb_id),
    );
    let mut item = item?;
    let show: TmdbShowSummary =
        serde_json::from_str(&show_raw?).context("failed to parse TMDb show seasons JSON")?;
    if item.original_language.is_none()
        && let Some(lang) = show
            .original_language
            .as_deref()
            .and_then(crate::subtitles::normalize_lang_code)
    {
        item.original_language = Some(lang);
        // Patch only the language without re-writing a cached rating observation.
        let mut lang_patch = item.clone();
        lang_patch.rating = None;
        lang_patch.rating_source = None;
        let _ = state.db.upsert_catalog_item(&lang_patch).await;
    }

    item.ended = show.ended();

    // Apply the anime completion threshold once the real kind is known.
    for row in &mut all_progress {
        state.db.normalize_watched(row, Some(item.kind));
    }

    // Regular seasons first, Specials/Season 0 last.
    let mut raw_seasons: Vec<TmdbSeasonEntry> = show
        .seasons
        .into_iter()
        .filter(|s| s.episode_count.unwrap_or(0) > 0 && s.season_number >= 0)
        .collect();
    // An absolute number (`Show - 1071`) says nothing about TMDb's seasons.
    let adds_season = |unit: &LocalUnit| unit.abs_episode.is_none();
    let adds_episode = |unit: &LocalUnit| adds_to_season(unit, false);
    let profile = state
        .content_profile()
        .await
        .map_err(|_| anyhow!("content profile unavailable"))?;
    let local_rows = &rows.local;
    let mut local_only = BTreeSet::new();
    // A wrestling weekly show is newest-first (its newest year is what
    // anyone watches) and always opens on its newest season.
    let wrestling_show = crate::wrestling::weekly_show_by_tmdb(tmdb_id);
    if restrict {
        raw_seasons
            .retain(|s| u16::try_from(s.season_number).is_ok_and(|n| coords.contains_key(&n)));
        for &n in coords.keys() {
            if !raw_seasons.iter().any(|s| s.season_number == i32::from(n)) {
                local_only.insert(n);
                raw_seasons.push(TmdbSeasonEntry {
                    season_number: i32::from(n),
                    name: None,
                    overview: None,
                    air_date: None,
                    episode_count: None,
                    poster_path: None,
                });
            }
        }
        raw_seasons.sort_by_key(|s| (s.season_number == 0, s.season_number));
    } else if wrestling_show.is_some() {
        crate::wrestling::sort_seasons_newest_first(&mut raw_seasons, |s| s.season_number as u16);
    } else {
        // Seasons TMDb doesn't list, but the household owns.
        for season in local_seasons(local_rows) {
            if raw_seasons
                .iter()
                .any(|s| s.season_number == i32::from(season))
            {
                continue;
            }
            let episodes: BTreeSet<_> = local_rows
                .iter()
                .filter(|(_, u)| u.season == i64::from(season) && adds_season(u))
                .map(|(_, u)| u.episode)
                .collect();
            if !episodes.is_empty() {
                raw_seasons.push(TmdbSeasonEntry {
                    season_number: i32::from(season),
                    name: Some(season_name(season)),
                    overview: None,
                    air_date: None,
                    episode_count: u16::try_from(episodes.len()).ok(),
                    poster_path: None,
                });
                local_only.insert(season);
            }
        }
        raw_seasons.sort_by_key(|s| {
            if s.season_number == 0 {
                u16::MAX
            } else {
                s.season_number as u16
            }
        });
    }

    // Validate the prediction against the show, falling back to the first
    // regular season (or Specials if it is the only season).
    let last_season = if specials.positions.is_empty() {
        last_season
    } else {
        all_progress
            .iter()
            .filter(|p| p.season != Some(0) || p.watched || velvet_db::has_resume_point(p))
            .filter(|p| {
                specials
                    .host(p)
                    .is_some_and(|s| raw_seasons.iter().any(|x| x.season_number == i32::from(s)))
            })
            .max_by_key(|p| (p.last_played, specials.host(p)))
            .and_then(|p| specials.host(p))
    };
    let active_season = last_season
        .filter(|_| restrict || wrestling_show.is_none())
        .filter(|s| raw_seasons.iter().any(|x| x.season_number as u16 == *s))
        .or_else(|| raw_seasons.first().map(|s| s.season_number as u16))
        .unwrap_or(if restrict { 0 } else { 1 });
    let poster_sources = raw_seasons
        .iter()
        .map(|s| s.poster_path.clone())
        .collect::<Vec<_>>();
    let season_posters = futures::stream::iter(poster_sources.into_iter().map(|source| {
        let fallback = item.poster_path.clone();
        async move {
            match source.as_deref() {
                Some(p) if !p.is_empty() => {
                    let url = format!("{TMDB_IMG}/w500{p}");
                    state
                        .cache_remote_artwork_path(ArtworkVariant::Poster, &url)
                        .await
                }
                _ => fallback,
            }
        }
    }))
    .buffered(STILL_CONCURRENCY)
    .collect::<Vec<_>>();
    let mut spec_active = spec_active;
    if active_season != predicted {
        // Drop immediately to abort an unneeded speculative fetch.
        drop(spec_active.take());
    }
    let active_episodes = async {
        if local_only.contains(&active_season) || (restrict && coords.is_empty()) {
            return Ok(SeasonEpisodesResponse {
                media_id: format!("series:{tmdb_id}"),
                tmdb_id,
                season: active_season,
                name: season_name(active_season),
                episodes: Vec::new(),
            });
        }
        let detail = if let Some(handle) = spec_active.take() {
            match handle.join().await {
                Ok(res) => res,
                Err(_) => load_season_detail(state, tmdb_id, active_season).await,
            }
        } else {
            load_season_detail(state, tmdb_id, active_season).await
        };
        let mut detail = match detail {
            Ok(detail) => detail,
            Err(_) if restrict => TmdbSeasonDetail {
                name: None,
                episodes: vec![],
            },
            Err(err) => return Err(err),
        };
        if restrict {
            rows.keep_described(
                state,
                active_season,
                &coords[&active_season],
                &mut detail.episodes,
            );
        }
        Ok::<_, anyhow::Error>(
            season_episodes_with_progress(state, tmdb_id, active_season, &all_progress, detail)
                .await,
        )
    };
    let (season_posters, season_resp) = tokio::join!(season_posters, active_episodes);
    let mut season_resp = season_resp?;
    let merge_local = |season: u16, episodes: &mut Vec<EpisodeItem>| {
        if restrict {
            rows.owned_season(state, season, episodes, coords.get(&season), &all_progress);
            return;
        }
        if wrestling_show.is_some() {
            return;
        }
        let mut progress = build_progress_map(&all_progress);
        let whole = local_only.contains(&season);
        merge_episodes(state, episodes, local_rows, season, &mut progress, |unit| {
            if whole {
                adds_season(unit)
            } else {
                adds_episode(unit)
            }
        });
    };
    merge_local(active_season, &mut season_resp.episodes);

    let mut additions: HashMap<u16, HashSet<u16>> = HashMap::new();
    if !restrict && wrestling_show.is_none() {
        for (_, unit) in local_rows {
            if adds_episode(unit)
                && let (Ok(season), Ok(ep)) =
                    (u16::try_from(unit.season), u16::try_from(unit.episode))
                && season != active_season
                && !local_only.contains(&season)
            {
                additions.entry(season).or_default().insert(ep);
            }
        }
    }
    let mut seasons = Vec::with_capacity(raw_seasons.len());
    for (s, poster_path) in raw_seasons.into_iter().zip(season_posters) {
        let snum = s.season_number as u16;
        let (watched_count, in_progress_episode) =
            season_activity(all_progress.iter().filter(|p| p.season == Some(snum)));
        let count = s.episode_count.unwrap_or(0);
        let episode_count = if restrict {
            u16::try_from(coords[&snum].len()).unwrap_or(u16::MAX)
        } else if snum == active_season {
            count.max(u16::try_from(season_resp.episodes.len()).unwrap_or(u16::MAX))
        } else if let Some(local) = additions.get(&snum) {
            // Don't fetch every season to populate the rail. A complete cached
            // page knows about gaps. Until then assume TMDb numbered 1..=count.
            let cached = fresh_season_detail(state, tmdb_id, snum, Utc::now())
                .await
                .map(|page| {
                    page.episodes
                        .into_iter()
                        .filter(|ep| {
                            ep.season_number.unwrap_or(snum) == snum && ep.episode_number > 0
                        })
                        .map(|ep| ep.episode_number)
                        .collect::<HashSet<_>>()
                })
                .filter(|numbers| numbers.len() == usize::from(count));
            let extra = local
                .iter()
                .filter(|n| {
                    cached
                        .as_ref()
                        .map_or(**n > count, |numbers| !numbers.contains(n))
                })
                .count();
            count.saturating_add(u16::try_from(extra).unwrap_or(u16::MAX))
        } else {
            count
        };
        seasons.push(SeasonSummary {
            season_number: snum,
            name: s
                .name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| season_name(snum)),
            // A wrestling season overview can name champions: never shipped.
            overview: if wrestling_show.is_some() {
                String::new()
            } else {
                s.overview.unwrap_or_default()
            },
            air_date: s.air_date.filter(|d| !d.trim().is_empty()),
            episode_count,
            poster_path,
            watched_count,
            in_progress_episode,
        });
    }

    // A speculative next season is only used if the actual episode list
    // confirms that Next Up should advance into it; otherwise dropping
    // `spec_next` aborts the in-flight request immediately.
    specials.place(active_season, &mut season_resp.episodes, &all_progress);
    let next_needed = if wrestling_show.is_some() {
        None
    } else {
        next_season_needed(active_season, &season_resp.episodes, &seasons)
    };
    let mut next_season_episodes = match next_needed {
        Some(next) if local_only.contains(&next) => Vec::new(),
        Some(next) => {
            let detail = match spec_next {
                Some((season, handle)) if season == next => match handle.join().await {
                    Ok(res) => res,
                    Err(_) => load_season_detail(state, tmdb_id, next).await,
                },
                other => {
                    drop(other);
                    load_season_detail(state, tmdb_id, next).await
                }
            };
            detail
                .map(|detail| bare_episodes(detail, next, &all_progress))
                .unwrap_or_default()
        }
        None => Vec::new(),
    };
    if let Some(next) = next_needed {
        merge_local(next, &mut next_season_episodes);
        specials.place(next, &mut next_season_episodes, &all_progress);
    }
    ensure_air_ledger_from_cache(state, tmdb_id, active_season).await;
    let next_up = if wrestling_show.is_some() {
        crate::wrestling::next_up(&season_resp.episodes)
    } else {
        compute_next_up(
            active_season,
            &season_resp.episodes,
            &all_progress,
            &seasons,
            &next_season_episodes,
        )
    };

    crate::anime_enrich::refresh_crosswalk_ratings(
        state,
        std::slice::from_mut(&mut item),
        Some(state),
    )
    .await;
    if wrestling_show.is_some() {
        crate::wrestling::tag_genre(&mut item);
    } else {
        state.overlay_local_nfo(&profile, [&mut item]).await;
    }
    state.db.stamp_saved_item(&mut item);
    state
        .db
        .attach_latest_progress(std::slice::from_mut(&mut item))
        .await?;
    if restrict {
        // `all_progress` holds owned episodes only.
        item.progress = newest_progress(all_progress.iter());
    }
    stamp_title_watched(state, std::slice::from_mut(&mut item));
    Ok(SeriesDetailResponse {
        item,
        seasons,
        active_season,
        episodes: season_resp.episodes,
        next_up,
        extras: Vec::new(),
    })
}

/// Whether a local copy adds an episode the provider doesn't list. In a season it
/// has nothing on (`whole`) every copy does. Elsewhere only one an `.nfo`
/// describes: a stray number in a filename is no episode.
fn adds_to_season(unit: &LocalUnit, whole: bool) -> bool {
    whole || (unit.abs_episode.is_none() && unit.has_nfo())
}

/// Episodes of one season that can have been watched: those that aired, and the
/// ones without a date the household has a copy of. The same list as
/// [`fetch_season_episodes`] shows, without fetching its stills.
pub(crate) async fn aired_season_episodes(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    season: u16,
    today: NaiveDate,
) -> Result<Vec<u16>> {
    let profile = state
        .content_profile()
        .await
        .map_err(|_| anyhow!("content profile unavailable"))?;
    let owned: HashSet<u16>;
    let mut episodes = if state.has_secret("tmdb") {
        let rows = if crate::wrestling::weekly_show_by_tmdb(tmdb_id).is_some() {
            Vec::new()
        } else {
            let key = LocalShowKey::Tmdb(i64::try_from(tmdb_id)?);
            permitted_local_units(state, &profile, key, Some(season)).await?
        };
        let (mut episodes, whole) = match load_season_detail(state, tmdb_id, season).await {
            Ok(mut detail) => {
                detail
                    .episodes
                    .retain(|ep| ep.season_number.unwrap_or(season) == season);
                (bare_episodes(detail, season, &[]), false)
            }
            Err(err) if rows.is_empty() => return Err(err),
            Err(_) => (Vec::new(), true),
        };
        merge_episodes(
            state,
            &mut episodes,
            &rows,
            season,
            &mut HashMap::new(),
            |unit| adds_to_season(unit, whole),
        );
        owned = rows
            .iter()
            .filter_map(|(_, unit)| u16::try_from(unit.episode).ok())
            .collect();
        episodes
    } else {
        let episodes = fetch_season_episodes(state, tmdb_id, season)
            .await?
            .episodes;
        owned = episodes.iter().map(|ep| ep.episode).collect();
        episodes
    };
    episodes.retain(|ep| {
        let date = ep.air_date.as_deref().map(str::trim);
        match date.filter(|raw| !raw.is_empty()) {
            Some(raw) => NaiveDate::parse_from_str(raw, "%Y-%m-%d").is_ok_and(|day| day <= today),
            None => owned.contains(&ep.episode),
        }
    });
    let mut episodes: Vec<_> = episodes.into_iter().map(|ep| ep.episode).collect();
    episodes.sort_unstable();
    episodes.dedup();
    Ok(episodes)
}

/// A season only the household's own index can list, without a TMDb key.
async fn indexed_season(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    season: u16,
    rows: &EpisodeRows,
) -> Result<SeasonEpisodesResponse> {
    let episodes = indexed_series(state, &ShowId::Tmdb(tmdb_id), rows)
        .await?
        .and_then(|mut series| series.seasons.remove(&season))
        .ok_or_else(|| anyhow!("TMDb API key is required for season episodes"))?;
    Ok(SeasonEpisodesResponse {
        media_id: format!("series:{tmdb_id}"),
        tmdb_id,
        season,
        name: season_name(season),
        episodes,
    })
}

pub async fn fetch_season_episodes(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    season: u16,
) -> Result<SeasonEpisodesResponse> {
    if !state.has_secret("tmdb") {
        let rows = EpisodeRows::load(state, Some(tmdb_id), None, None, Some(season))
            .await?
            .with_offline();
        return indexed_season(state, tmdb_id, season, &rows).await;
    }
    let kind_hint = show_kind_hint(state, tmdb_id).await;
    let all_progress = series_progress(state, tmdb_id, kind_hint).await?;
    let provider = load_season_episodes_with_progress(state, tmdb_id, season, &all_progress).await;
    if crate::wrestling::weekly_show_by_tmdb(tmdb_id).is_some() {
        return provider;
    }
    let profile = state
        .content_profile()
        .await
        .map_err(|_| anyhow!("content profile unavailable"))?;
    let key = LocalShowKey::Tmdb(i64::try_from(tmdb_id)?);
    let rows = permitted_local_units(state, &profile, key, Some(season)).await?;
    let (mut response, whole) = match provider {
        Ok(response) => (response, false),
        Err(err) if rows.is_empty() => return Err(err),
        // A season TMDb doesn't have.
        Err(_) => (
            SeasonEpisodesResponse {
                media_id: format!("series:{tmdb_id}"),
                tmdb_id,
                season,
                name: season_name(season),
                episodes: Vec::new(),
            },
            true,
        ),
    };
    let mut progress = build_progress_map(&all_progress);
    merge_episodes(
        state,
        &mut response.episodes,
        &rows,
        season,
        &mut progress,
        |unit| adds_to_season(unit, whole),
    );
    Ok(response)
}

async fn load_season_episodes_with_progress(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    season: u16,
    all_progress: &[WatchProgress],
) -> Result<SeasonEpisodesResponse> {
    let detail = load_season_detail(state, tmdb_id, season).await?;
    Ok(season_episodes_with_progress(state, tmdb_id, season, all_progress, detail).await)
}

async fn season_episodes_with_progress(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    season: u16,
    all_progress: &[WatchProgress],
    detail: TmdbSeasonDetail,
) -> SeasonEpisodesResponse {
    let mut progress_map = build_progress_map(all_progress);
    let wrestling_show = crate::wrestling::weekly_show_by_tmdb(tmdb_id);

    // Cache stills for an eager window (bounded concurrency) around where
    // the viewer is; every other episode gets its content-addressed URL now
    // and is fetched through on demand / prewarmed in the background.
    // A wrestling still can show a finish: never fetched or shipped.
    let still_urls: Vec<Option<String>> = detail
        .episodes
        .iter()
        .map(|ep| match ep.still_path.as_deref() {
            Some(p) if !p.is_empty() && wrestling_show.is_none() => {
                Some(format!("{TMDB_IMG}/w780{p}"))
            }
            _ => None,
        })
        .collect();
    let episode_keys: Vec<(u16, u16)> = detail
        .episodes
        .iter()
        .map(|ep| (ep.season_number.unwrap_or(season), ep.episode_number))
        .collect();
    let eager = eager_still_window(&episode_keys, &progress_map, EAGER_STILL_LIMIT);
    let mut stills: Vec<Option<String>> = vec![None; still_urls.len()];
    let eager_jobs = eager
        .clone()
        .filter_map(|idx| still_urls[idx].clone().map(|url| (idx, url)));
    let eager_paths: Vec<(usize, Option<String>)> =
        futures::stream::iter(eager_jobs.map(|(idx, url)| async move {
            (
                idx,
                state
                    .cache_remote_artwork_path(ArtworkVariant::Landscape, &url)
                    .await,
            )
        }))
        .buffer_unordered(STILL_CONCURRENCY)
        .collect()
        .await;
    for (idx, path) in eager_paths {
        stills[idx] = path;
    }
    let mut deferred = Vec::new();
    let mut deferred_sources = Vec::new();
    for (idx, url) in still_urls.iter().enumerate() {
        if eager.contains(&idx) {
            continue;
        }
        if let Some(url) = url {
            if let Some((path, source)) =
                state.deferred_artwork_record(ArtworkVariant::Landscape, url)
            {
                stills[idx] = Some(path);
                deferred_sources.push(source);
            }
            deferred.push(url.clone());
        }
    }
    state.persist_artwork_sources(&deferred_sources).await;
    spawn_still_prewarm(state, &format!("{tmdb_id}:{season}"), deferred);
    let mut stills = stills.into_iter();

    let mut episodes: Vec<EpisodeItem> = detail
        .episodes
        .into_iter()
        .map(|ep| {
            let snum = ep.season_number.unwrap_or(season);
            let progress = progress_map.remove(&(snum, ep.episode_number));
            build_episode_item(ep, season, stills.next().flatten(), progress)
        })
        .collect();
    // Sparse TMDb votes: overlay cached Trakt ratings (local read only; a
    // missing or stale cache warms in the background).
    crate::trakt_ratings::backfill(
        state,
        tmdb_id,
        episodes
            .iter_mut()
            .map(|ep| ((ep.season, ep.episode), &mut ep.rating)),
    )
    .await;
    if let Some(show) = wrestling_show {
        crate::wrestling::present_episodes(show, &mut episodes, Utc::now().date_naive());
    }

    SeasonEpisodesResponse {
        media_id: format!("series:{tmdb_id}"),
        tmdb_id,
        season,
        name: detail
            .name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| format!("Season {season}")),
        episodes,
    }
}

pub(crate) fn build_progress_map(
    all_progress: &[WatchProgress],
) -> HashMap<(u16, u16), WatchProgress> {
    let mut map: HashMap<(u16, u16), WatchProgress> = HashMap::new();
    for p in all_progress {
        if let (Some(s), Some(e)) = (p.season, p.episode) {
            match map.get(&(s, e)) {
                Some(existing) if existing.last_played >= p.last_played => {}
                _ => {
                    map.insert((s, e), p.clone());
                }
            }
        }
    }
    map
}

fn build_episode_item(
    ep: TmdbEpisodeEntry,
    default_season: u16,
    still_path: Option<String>,
    progress: Option<WatchProgress>,
) -> EpisodeItem {
    let season = ep.season_number.unwrap_or(default_season);
    EpisodeItem {
        display_season: None,
        season,
        episode: ep.episode_number,
        title: ep
            .name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| format!("Episode {}", ep.episode_number)),
        overview: ep.overview.unwrap_or_default(),
        air_date: ep.air_date.filter(|d| !d.trim().is_empty()),
        runtime_mins: ep.runtime,
        rating: ep.vote_average.filter(|r| *r > 0.05),
        still_path,
        progress,
    }
}

/// Indices of the episodes whose stills are cached synchronously: `limit`
/// episodes starting a few before the first unwatched episode after the
/// furthest watched one (so a viewer at episode 900 of 1,500 sees real
/// stills where the list opens), else the first `limit` episodes.
pub(crate) fn eager_still_window(
    episodes: &[(u16, u16)],
    progress: &HashMap<(u16, u16), WatchProgress>,
    limit: usize,
) -> std::ops::Range<usize> {
    if episodes.len() <= limit {
        return 0..episodes.len();
    }
    let last_touched = episodes.iter().rposition(|key| {
        progress
            .get(key)
            .is_some_and(|p| p.watched || velvet_db::has_resume_point(p))
    });
    let anchor = match last_touched {
        Some(idx) => {
            let in_progress = progress.get(&episodes[idx]).is_some_and(|p| !p.watched);
            if in_progress { idx } else { idx + 1 }
        }
        None => 0,
    };
    let start = anchor.saturating_sub(4).min(episodes.len() - limit);
    start..start + limit
}

/// Cache the deferred stills of a large season (or an anime work's units)
/// off the request path, one job per `key`.
pub(crate) fn spawn_still_prewarm(state: &Arc<BrainState>, key: &str, urls: Vec<String>) {
    if urls.is_empty() {
        return;
    }
    let job = format!("stills:{key}");
    let Some(job_guard) = state.try_begin_job(&job) else {
        return;
    };
    let state = state.clone();
    tokio::spawn(async move {
        let _job_guard = job_guard;
        futures::stream::iter(urls.into_iter().map(|url| {
            let state = &state;
            async move {
                state
                    .cache_remote_artwork_path(ArtworkVariant::Landscape, &url)
                    .await
            }
        }))
        .buffer_unordered(BACKGROUND_STILL_CONCURRENCY)
        .for_each(|_| async {})
        .await;
    });
}

/// When the active season has been watched through (Next Up steps 1-2 find
/// nothing), the next regular season to advance into.
fn next_season_needed(
    active_season: u16,
    active_episodes: &[EpisodeItem],
    seasons: &[SeasonSummary],
) -> Option<u16> {
    if !active_episodes.last()?.progress.as_ref()?.watched
        || active_episodes.iter().any(|ep| {
            ep.progress
                .as_ref()
                .is_some_and(velvet_db::has_resume_point)
        })
    {
        return None;
    }
    season_after(active_season, seasons)
}

/// Episode list without stills (used for the S(n+1) Next Up lookup).
fn bare_episodes(
    detail: TmdbSeasonDetail,
    season: u16,
    all_progress: &[WatchProgress],
) -> Vec<EpisodeItem> {
    let mut progress_map = build_progress_map(all_progress);
    detail
        .episodes
        .into_iter()
        .map(|ep| {
            let snum = ep.season_number.unwrap_or(season);
            let progress = progress_map.remove(&(snum, ep.episode_number));
            build_episode_item(ep, season, None, progress)
        })
        .collect()
}

fn compute_next_up(
    active_season: u16,
    active_episodes: &[EpisodeItem],
    all_progress: &[WatchProgress],
    seasons: &[SeasonSummary],
    next_season_episodes: &[EpisodeItem],
) -> Option<NextUpEpisode> {
    let pick = |ep: &EpisodeItem| {
        let resume = ep
            .progress
            .as_ref()
            .filter(|p| velvet_db::has_resume_point(p));
        NextUpEpisode {
            display_season: ep.display_season,
            season: ep.season,
            episode: ep.episode,
            title: ep.title.clone(),
            resume_secs: resume.map_or(0.0, |p| p.position_secs),
            is_resume: resume.is_some(),
        }
    };
    if let Some(ep) = active_episodes
        .iter()
        .filter(|ep| {
            ep.progress
                .as_ref()
                .is_some_and(velvet_db::has_resume_point)
        })
        .max_by_key(|ep| ep.progress.as_ref().map(|p| p.last_played))
    {
        return Some(pick(ep));
    }
    let watched = |ep: &EpisodeItem| ep.progress.as_ref().is_some_and(|p| p.watched);
    let after = active_episodes
        .iter()
        .rposition(watched)
        .map_or(0, |i| i + 1);
    if let Some(ep) = active_episodes.get(after) {
        return Some(pick(ep));
    }
    if let Some(next) = next_season_needed(active_season, active_episodes, seasons) {
        if let Some(ep) = next_season_episodes
            .iter()
            .find(|ep| !watched(ep))
            .or_else(|| next_season_episodes.first())
        {
            return Some(pick(ep));
        }
        let resume = all_progress.iter().find(|p| {
            p.season == Some(next) && p.episode == Some(1) && velvet_db::has_resume_point(p)
        });
        return Some(NextUpEpisode {
            display_season: None,
            season: next,
            episode: 1,
            title: "Episode 1".into(),
            resume_secs: resume.map_or(0.0, |p| p.position_secs),
            is_resume: resume.is_some(),
        });
    }
    active_episodes.first().map(pick)
}

async fn load_or_fetch_show_item(state: &Arc<BrainState>, tmdb_id: u64) -> Result<MediaItem> {
    let anime_id = format!("anime:{tmdb_id}");
    let (media_id, kind) = match state.db.get_catalog_item(&anime_id).await {
        Ok(Some(_)) => (anime_id, MediaKind::Anime),
        _ => (format!("series:{tmdb_id}"), MediaKind::Series),
    };
    state
        .hydrate_media_item(&media_id, kind, Some(tmdb_id))
        .await
        .ok_or_else(|| anyhow!("series {tmdb_id} not found"))
}

/// Anime when the catalog knows this show as anime (88% completion threshold).
async fn show_kind_hint(state: &Arc<BrainState>, tmdb_id: u64) -> Option<MediaKind> {
    for id in [format!("anime:{tmdb_id}"), format!("series:{tmdb_id}")] {
        if let Ok(Some(item)) = state.db.get_catalog_item(&id).await {
            return Some(item.kind);
        }
    }
    None
}

pub(crate) async fn series_progress(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    kind_hint: Option<MediaKind>,
) -> Result<Vec<WatchProgress>> {
    let mut rows = state.db.series_watch_progress(tmdb_id).await?;
    for row in &mut rows {
        state.db.normalize_watched(row, kind_hint);
    }
    Ok(rows)
}

pub(crate) async fn load_season_detail(
    state: &BrainState,
    tmdb_id: u64,
    season: u16,
) -> Result<TmdbSeasonDetail> {
    let raw = load_season_raw(state, tmdb_id, season, 0).await?;
    serde_json::from_str(&raw).context("failed to parse TMDb season JSON")
}

/// Cached TMDb `/tv/{id}` JSON (seasons list, names, first air date).
pub(crate) async fn tmdb_show_raw(state: &BrainState, tmdb_id: u64) -> Result<String> {
    fetch_tmdb_cached(
        state,
        &format!("tmdb:tv:{tmdb_id}"),
        &format!("/tv/{tmdb_id}"),
        &[("language", "en-US")],
        show_ttl_secs,
    )
    .await
}

/// Earliest TMDb Digital (type 4) or Physical (type 5) release date for a movie.
/// Uses `brain_kv` cache; when `local_only` is true, never issues a network call.
pub(crate) async fn tmdb_movie_digital_release(
    state: &BrainState,
    tmdb_id: u64,
    local_only: bool,
) -> Option<chrono::NaiveDate> {
    let key = format!("tmdb:movie:{tmdb_id}:release_dates");
    let raw = if local_only {
        state.db.kv_get(&key).await.ok().flatten()?
    } else {
        fetch_tmdb_cached(
            state,
            &key,
            &format!("/movie/{tmdb_id}/release_dates"),
            &[],
            |body| {
                let today = Utc::now().date_naive();
                if parse_tmdb_digital_release(body).is_some_and(|d| d <= today) {
                    TMDB_TTL_SETTLED_SECS
                } else {
                    TMDB_TTL_LIVE_SECS
                }
            },
        )
        .await
        .ok()?
    };
    parse_tmdb_digital_release(&raw)
}

fn parse_tmdb_digital_release(raw: &str) -> Option<chrono::NaiveDate> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let results = v.get("results")?.as_array()?;
    let mut earliest: Option<chrono::NaiveDate> = None;
    for country in results {
        let Some(entries) = country.get("release_dates").and_then(|r| r.as_array()) else {
            continue;
        };
        for entry in entries {
            let kind = entry.get("type").and_then(|t| t.as_u64()).unwrap_or(0);
            if kind != 4 && kind != 5 {
                continue;
            }
            let Some(date_str) = entry
                .get("release_date")
                .and_then(|d| d.as_str())
                .and_then(|s| s.get(..10))
            else {
                continue;
            };
            if let Ok(day) = chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
                earliest = Some(match earliest {
                    Some(prev) => prev.min(day),
                    None => day,
                });
            }
        }
    }
    earliest
}

/// Alternative titles already in `brain_kv` (fresh or stale), never fetched.
pub(crate) async fn tmdb_alt_titles_cached(state: &BrainState, tmdb_id: u64) -> Option<String> {
    state
        .db
        .kv_get(&format!("tmdb:tv:{tmdb_id}:alt"))
        .await
        .ok()
        .flatten()
        .filter(|raw| !raw.is_empty())
}

/// Cached TMDb `/tv/{id}/alternative_titles` JSON (Latin title fallback).
pub(crate) async fn tmdb_alt_titles_raw(state: &BrainState, tmdb_id: u64) -> Result<String> {
    fetch_tmdb_cached(
        state,
        &format!("tmdb:tv:{tmdb_id}:alt"),
        &format!("/tv/{tmdb_id}/alternative_titles"),
        &[],
        |_| TMDB_TTL_SETTLED_SECS,
    )
    .await
}

fn season_cache_key(tmdb_id: u64, season: u16) -> String {
    format!("tmdb:tv:{tmdb_id}:s:{season}")
}

async fn fresh_season_detail(
    state: &BrainState,
    tmdb_id: u64,
    season: u16,
    now: DateTime<Utc>,
) -> Option<TmdbSeasonDetail> {
    let (page, updated) = state
        .db
        .kv_get_with_updated_at(&season_cache_key(tmdb_id, season))
        .await
        .ok()??;
    if !velvet_db::is_fresh(updated, now, season_ttl_secs(&page)) {
        return None;
    }
    serde_json::from_str(&page).ok()
}

/// Use only the existing detail cache. A planned count cannot tell us which
/// episodes have aired, and a partial season page cannot supply its own total.
pub(crate) async fn cached_season_dates(
    state: &BrainState,
    tmdb_id: u64,
    season: u16,
) -> Option<(u16, Vec<(u16, Option<NaiveDate>)>)> {
    let now = Utc::now();
    let count = state
        .db
        .kv_get_with_updated_at(&format!("tmdb:tv:{tmdb_id}"))
        .await
        .ok()?
        .filter(|(show, updated)| velvet_db::is_fresh(*updated, now, show_ttl_secs(show)))
        .and_then(|(show, _)| serde_json::from_str::<TmdbShowSummary>(&show).ok())
        .map_or(0, |show| show.episode_count(season));
    let page = fresh_season_detail(state, tmdb_id, season, now).await?;
    let dates = page
        .episodes
        .into_iter()
        .map(|ep| {
            (ep.season_number.unwrap_or(season) == season && ep.episode_number > 0)
                .then(|| (ep.episode_number, parse_air_date(ep.air_date.as_deref())))
        })
        .collect::<Option<Vec<_>>>()?;
    Some((count, dates))
}

/// Use the same episode numbering as the detail screen without fetching TMDb on the resolve path.
pub(crate) async fn cached_episode_runtime_secs(
    state: &BrainState,
    tmdb_id: u64,
    season: u16,
    episode: u16,
) -> Option<u32> {
    let raw = state
        .db
        .kv_get(&season_cache_key(tmdb_id, season))
        .await
        .ok()??;
    let detail: TmdbSeasonDetail = serde_json::from_str(&raw).ok()?;
    let mins = detail
        .episodes
        .into_iter()
        .find(|ep| ep.episode_number == episode && ep.season_number.unwrap_or(season) == season)?
        .runtime?;
    (mins > 0).then_some(u32::from(mins) * 60)
}

/// An episode's air date from the cached season (never fetched: the resolve
/// path must not reach a provider).
pub(crate) async fn cached_episode_air_date(
    state: &BrainState,
    tmdb_id: u64,
    season: u16,
    episode: u16,
) -> Option<NaiveDate> {
    let raw = state
        .db
        .kv_get(&season_cache_key(tmdb_id, season))
        .await
        .ok()??;
    let detail: TmdbSeasonDetail = serde_json::from_str(&raw).ok()?;
    let ep = detail
        .episodes
        .into_iter()
        .find(|ep| ep.episode_number == episode && ep.season_number.unwrap_or(season) == season)?;
    parse_air_date(ep.air_date.as_deref())
}

async fn load_season_raw(
    state: &BrainState,
    tmdb_id: u64,
    season: u16,
    episode_count: u16,
) -> Result<String> {
    load_season_raw_dated(state, tmdb_id, season, episode_count)
        .await
        .map(|(body, _)| body)
}

async fn load_season_raw_dated(
    state: &BrainState,
    tmdb_id: u64,
    season: u16,
    episode_count: u16,
) -> Result<(String, DateTime<Utc>)> {
    let path = format!("/tv/{tmdb_id}/season/{season}");
    fetch_tmdb_cached_with(
        state,
        &season_cache_key(tmdb_id, season),
        season_ttl_secs,
        |raw| episode_count == 0 || air_episodes(raw, season, episode_count).is_ok(),
        state.tmdb_get_text(&path, &[("language", "en-US")]),
    )
    .await
}

pub(crate) const AIR_LEDGER_PREFIX: &str = "upnext:v1:";
pub const UP_NEXT_REFRESH_SECS: u64 = TMDB_TTL_LIVE_SECS;

type AirEpisodes = Vec<(u16, Option<String>)>;

// An updated summary can add or remove episodes. Count only distinct regular
// episodes with the same numbering used by the detail screen.
fn air_episodes(raw: &str, season: u16, count: u16) -> Result<AirEpisodes> {
    let detail: TmdbSeasonDetail = serde_json::from_str(raw)?;
    let mut episodes: Vec<_> = detail
        .episodes
        .into_iter()
        .filter(|e| e.episode_number > 0 && e.season_number.unwrap_or(season) == season)
        .map(|e| (e.episode_number, e.air_date))
        .collect();
    episodes.sort_unstable_by_key(|e| e.0);
    if episodes.len() != usize::from(count) || episodes.windows(2).any(|w| w[0].0 == w[1].0) {
        bail!("episode list disagrees with show summary for season {season}");
    }
    Ok(episodes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct SeasonSource {
    count: u16,
    updated_at: DateTime<Utc>,
    live: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AirLedger {
    pub seasons: Vec<u16>,
    pub loaded: Vec<(u16, AirEpisodes)>,
    // The show summary and each season have independent cache lifetimes.
    // Older v1 entries only have the conservative minimum of those dates.
    pub live: bool,
    pub built_at: DateTime<Utc>,
    #[serde(default)]
    sources: BTreeMap<u16, SeasonSource>,
}

impl AirLedger {
    fn new(show: &TmdbShowSummary, raw: &str, built_at: DateTime<Utc>) -> Self {
        let sources: BTreeMap<_, _> = show
            .seasons
            .iter()
            .filter_map(|s| {
                let season = u16::try_from(s.season_number).ok().filter(|&s| s > 0)?;
                let count = s.episode_count.filter(|&n| n > 0)?;
                Some((
                    season,
                    SeasonSource {
                        count,
                        updated_at: built_at,
                        live: false,
                    },
                ))
            })
            .collect();
        Self {
            seasons: sources.keys().copied().collect(),
            sources,
            loaded: Vec::new(),
            live: show_ttl_secs(raw) == TMDB_TTL_LIVE_SECS,
            built_at,
        }
    }

    fn load(&mut self, season: u16, raw: &str, updated_at: DateTime<Utc>) -> Result<()> {
        let source = self.sources.get_mut(&season).context("unknown season")?;
        let episodes = air_episodes(raw, season, source.count)?;
        source.updated_at = updated_at;
        source.live = season_ttl_secs(raw) == TMDB_TTL_LIVE_SECS;
        self.loaded.push((season, episodes));
        Ok(())
    }

    pub(crate) fn has_episodes(&self, season: u16) -> bool {
        self.loaded
            .iter()
            .any(|(s, episodes)| *s == season && !episodes.is_empty())
    }

    /// Keep the newest complete page for each season still present in the
    /// latest summary. Replace pages whole so corrections and removals stick.
    fn merge(&mut self, other: &Self) {
        if other.built_at > self.built_at {
            let older = std::mem::replace(self, other.clone());
            self.merge(&older);
            return;
        }
        let mut pages: BTreeMap<_, _> = self.loaded.drain(..).collect();
        for (season, episodes) in &other.loaded {
            let Some(source) = self.sources.get_mut(season) else {
                continue;
            };
            let previous = other.sources.get(season).copied().unwrap_or(SeasonSource {
                count: u16::try_from(episodes.len()).unwrap_or_default(),
                updated_at: other.built_at,
                live: other.live,
            });
            if previous.count != source.count {
                continue;
            }
            // A failed fetch's empty placeholder never beats a real page.
            if let Some(page) = pages.get(season)
                && (!page.is_empty(), source.updated_at)
                    >= (!episodes.is_empty(), previous.updated_at)
            {
                continue;
            }
            pages.insert(*season, episodes.clone());
            *source = previous;
        }
        self.loaded = pages.into_iter().collect();
    }

    fn fresh_at(&self, anchor: u16, now: DateTime<Utc>) -> bool {
        let fresh = |updated_at, live| {
            let ttl = if live {
                TMDB_TTL_LIVE_SECS
            } else {
                TMDB_TTL_SETTLED_SECS
            };
            velvet_db::is_fresh(updated_at, now, ttl)
        };
        ledger_covers_at(self, anchor, now)
            && fresh(self.built_at, self.live)
            && self
                .seasons_to_load(anchor)
                .into_iter()
                .flatten()
                .all(|season| {
                    self.sources
                        .get(&season)
                        .is_none_or(|s| fresh(s.updated_at, s.live))
                })
    }

    fn seasons_to_load(&self, anchor: u16) -> [Option<u16>; 2] {
        [
            self.seasons.contains(&anchor).then_some(anchor),
            self.seasons.iter().copied().find(|&s| s > anchor),
        ]
    }
}

fn parse_air_date(raw: Option<&str>) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(raw?.trim(), "%Y-%m-%d").ok()
}

fn episode_aired(
    date: Option<NaiveDate>,
    mut later_dates: impl Iterator<Item = NaiveDate>,
    today: NaiveDate,
) -> bool {
    match date {
        Some(date) => date <= today,
        None => later_dates.any(|date| date <= today),
    }
}

pub fn pick_up_next(
    ledger: &AirLedger,
    anchor_season: u16,
    anchor_episode: u16,
    watched_set: &HashSet<(u16, u16)>,
    today: NaiveDate,
) -> Option<UpNextPick> {
    // Other viewers may have loaded distant seasons. They cannot bridge an
    // uncached season or supply evidence that an undated episode has aired.
    let window = ledger.seasons_to_load(anchor_season);
    let mut episodes = ledger
        .loaded
        .iter()
        .filter(|(s, _)| window.contains(&Some(*s)))
        .flat_map(|(s, episodes)| {
            episodes
                .iter()
                .map(move |(e, date)| ((*s, *e), date.as_deref()))
        });
    let ((season, episode), raw_date) = episodes
        .find(|(key, _)| *key > (anchor_season, anchor_episode) && !watched_set.contains(key))?;
    let date = parse_air_date(raw_date);
    if !episode_aired(
        date,
        episodes
            .filter(|(key, _)| *key > (season, episode))
            .filter_map(|(_, raw)| parse_air_date(raw)),
        today,
    ) {
        return None;
    }
    Some(UpNextPick {
        display_season: None,
        season,
        episode,
        air_date: date.map(|d| d.to_string()),
        air_timestamp: date
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .map(|d| d.and_utc()),
    })
}

/// Resolve against a viewer's local inventory without putting personal
/// placements in the household's shared TMDb air ledger.
#[derive(Default)]
pub(crate) struct Continuation {
    pub next: Option<UpNextPick>,
    caught_up: bool,
}

/// The episodes a library-only viewer can play, of every show they have
/// played. Identities follow [`EpisodeRows::for_show`].
#[derive(Default)]
pub(crate) struct OwnedEpisodes {
    tmdb: HashMap<u64, BTreeSet<(u16, u16)>>,
    imdb: HashMap<String, BTreeSet<(u16, u16)>>,
}

impl OwnedEpisodes {
    /// `None` for a viewer who sees the full catalog.
    pub(crate) async fn for_viewer(state: &BrainState) -> Result<Option<Self>> {
        // Nothing to limit, whoever is watching.
        if !has_inventory(state) {
            return Ok(None);
        }
        let profile = state
            .content_profile()
            .await
            .map_err(|_| anyhow!("content profile unavailable"))?;
        if EpisodeScope::for_viewer(state, &profile, false) != EpisodeScope::Owned {
            return Ok(None);
        }
        let online = state.adapters.available_inventory(&state.db).await?;
        let mut owned = Self::default();
        for copy in state.db.played_show_copies().await? {
            let permitted = if copy.local {
                state.local_config(&copy.source).is_some()
                    && crate::parental::local_library_allowed(&profile, &copy.source)
            } else {
                online.contains_key(&copy.source)
                    && crate::parental::adapter_library_allowed(
                        &profile,
                        &copy.source,
                        &copy.library_keys,
                    )
            };
            if !permitted {
                continue;
            }
            let key = (copy.season, copy.episode);
            // History may use either id, whichever one the copy carries.
            let tmdb = copy
                .tmdb_id
                .or_else(|| state.db.tmdb_id_for_show(copy.imdb_id.as_deref()?));
            let mut imdb = tmdb.map_or_else(Vec::new, |id| state.db.imdb_ids_for_show(id));
            if let Some(id) = copy.imdb_id
                && !imdb.contains(&id)
            {
                // It names another show than its TMDb id does.
                if !imdb.is_empty() {
                    continue;
                }
                imdb.push(id);
            }
            for id in imdb {
                owned.imdb.entry(id).or_default().insert(key);
            }
            if let Some(id) = tmdb {
                owned.tmdb.entry(id).or_default().insert(key);
            }
        }
        Ok(Some(owned))
    }

    /// A local-only show has no other episodes than its files'.
    fn of(&self, show: velvet_db::ShowRef<'_>) -> Option<BTreeSet<(u16, u16)>> {
        match show {
            velvet_db::ShowRef::Tmdb(id) => Some(self.tmdb.get(&id).cloned().unwrap_or_default()),
            velvet_db::ShowRef::Imdb(id) => Some(self.imdb.get(id).cloned().unwrap_or_default()),
            velvet_db::ShowRef::Local(_) => None,
        }
    }
}

pub(crate) fn continuation(
    state: &BrainState,
    show: velvet_db::ShowRef<'_>,
    rows: &[WatchProgress],
    today: NaiveDate,
    owned: Option<&OwnedEpisodes>,
) -> Continuation {
    let owned = owned.and_then(|owned| owned.of(show));
    let mut positions = BTreeMap::new();
    let mut files = BTreeMap::new();
    let mut add = |ep: &velvet_db::local::LocalShowEpisode| {
        if ep.season == 0
            && let Some(pos) = ep.placement
        {
            positions.entry(ep.episode).or_insert(pos);
        }
        let (date, has_nfo) = files
            .entry((ep.season, ep.episode))
            .or_insert((None, false));
        if date.is_none() {
            date.clone_from(&ep.aired);
        }
        *has_nfo |= ep.has_nfo;
    };
    let (local, ledger) = match show {
        velvet_db::ShowRef::Local(id) => {
            let Some(view) = state.db.local_show_view(id) else {
                return Continuation::default();
            };
            if !state
                .cached_content_profile()
                .is_some_and(|p| crate::parental::local_library_allowed(&p, &view.show.library_id))
            {
                return Continuation::default();
            }
            view.episodes.iter().for_each(&mut add);
            (None, None)
        }
        velvet_db::ShowRef::Imdb(id) => (state.db.local_imdb_episodes(id), None),
        velvet_db::ShowRef::Tmdb(id) => {
            let local = if crate::wrestling::weekly_show_by_tmdb(id).is_none() {
                state.db.local_tmdb_episodes(id)
            } else {
                None
            };
            (local, state.air_ledgers.read().unwrap().get(&id).cloned())
        }
    };
    if let Some(local) = local
        && let Some(profile) = state.cached_content_profile()
    {
        for (library, ep) in local.iter() {
            if crate::parental::local_library_allowed(&profile, library) {
                add(ep);
            }
        }
    }
    let mut seasons: BTreeSet<_> = files.keys().map(|&(s, _)| s).filter(|&s| s > 0).collect();
    if let Some(ledger) = &ledger {
        seasons.extend(&ledger.seasons);
    }
    if let Some(owned) = &owned {
        seasons.extend(owned.iter().map(|&(s, _)| s).filter(|&s| s > 0));
    }
    positions.retain(|_, pos| seasons.contains(&pos.season));
    let order = |(s, e)| velvet_db::local::display_order(s, e, &positions);
    let watched: HashSet<_> = rows
        .iter()
        .filter(|p| p.watched)
        .filter_map(|p| p.season.zip(p.episode))
        .collect();
    let newest = |regular_only: bool| {
        rows.iter()
            .filter(|p| p.watched)
            .filter_map(|p| Some((p, p.season.zip(p.episode)?)))
            .filter(|(_, key)| key.0 > 0 || (!regular_only && positions.contains_key(&key.1)))
            .max_by_key(|(p, key)| (p.last_played, order(*key)))
            .map(|(_, key)| key)
    };
    let Some(mut anchor) = newest(false) else {
        return Continuation::default();
    };
    if let Some(owned) = owned {
        // The list is complete, so it needs no season window. A copy in hand
        // can be played whatever its air date says, as on the show's page.
        let next = owned
            .into_iter()
            .filter(|key| !watched.contains(key) && order(*key) > order(anchor))
            .min_by_key(|key| order(*key))
            .map(|(season, episode)| {
                let provider = ledger
                    .iter()
                    .flat_map(|l| &l.loaded)
                    .filter(|(s, _)| *s == season)
                    .flat_map(|(_, list)| list)
                    .find(|(n, _)| *n == episode)
                    .and_then(|(_, raw)| parse_air_date(raw.as_deref()));
                let date = provider.or_else(|| {
                    let (raw, _) = files.get(&(season, episode))?;
                    parse_air_date(raw.as_deref())
                });
                UpNextPick {
                    season,
                    episode,
                    display_season: (season == 0).then(|| positions[&episode].season),
                    air_date: date.map(|d| d.to_string()),
                    air_timestamp: provider
                        .filter(|d| *d <= today)
                        .and_then(|d| d.and_hms_opt(0, 0, 0))
                        .map(|d| d.and_utc()),
                }
            });
        return Continuation {
            next,
            caught_up: false,
        };
    }
    loop {
        let host = order(anchor).0;
        let mut episodes = BTreeMap::new();
        let covered = if let Some(ledger) = &ledger {
            // Keep the same two-season window as the provider, including
            // intervening local seasons. Never bridge an unloaded provider page.
            let end = seasons
                .range(host..)
                .copied()
                .find(|&s| s > host)
                .unwrap_or(host);
            let complete = seasons.last().is_none_or(|&s| s <= end)
                && ledger_covers(ledger, host)
                && ledger
                    .seasons
                    .iter()
                    .filter(|&&s| (host..=end).contains(&s))
                    .all(|&s| ledger.has_episodes(s));
            if files.is_empty() {
                if !ledger.has_episodes(host) {
                    return Continuation::default();
                }
                let next = pick_up_next(ledger, host, anchor.1, &watched, today);
                return Continuation {
                    caught_up: complete && next.is_none(),
                    next,
                };
            }
            if ledger.seasons.contains(&host) && !ledger.has_episodes(host) {
                return Continuation::default();
            }
            // Keep provider origin separate from local ownership. Only a
            // provider episode can move a card up the shelf on its air date.
            for (season, list) in &ledger.loaded {
                if (host..=end).contains(season) {
                    for (n, date) in list {
                        episodes.insert((*season, *n), (date.as_deref(), true));
                    }
                }
            }
            for (&key, (date, has_nfo)) in &files {
                let s = order(key).0;
                let whole = !ledger.seasons.contains(&s);
                if !(host..=end).contains(&s) || (!whole && !ledger.has_episodes(s)) {
                    continue;
                }
                // As in adds_to_season, filename-only copies cannot extend
                // a provider season. The local index excludes absolute numbers.
                if let Some((aired, _)) = episodes.get_mut(&key) {
                    if parse_air_date(*aired).is_none() {
                        *aired = date.as_deref();
                    }
                } else if key.0 == 0 || whole || *has_nfo {
                    episodes.insert(key, (date.as_deref(), false));
                }
            }
            complete
        } else {
            episodes.extend(
                files
                    .iter()
                    .map(|(&key, (date, _))| (key, (date.as_deref(), false))),
            );
            matches!(show, velvet_db::ShowRef::Local(_))
        };
        let mut later: Vec<_> = episodes
            .into_iter()
            .filter(|(key, _)| order(*key) > order(anchor))
            .collect();
        later.sort_by_key(|(key, _)| order(*key));
        let mut later = later.into_iter();
        let candidate = later.find(|(key, _)| !watched.contains(key));
        // A recently finished early special can trail a much later regular
        // bookmark. Retry from that bookmark once if this window is exhausted.
        if candidate.is_none()
            && anchor.0 == 0
            && ledger.is_some()
            && let Some(regular) = newest(true)
            && order(regular) > order(anchor)
        {
            anchor = regular;
            continue;
        }
        let next = candidate.and_then(|((season, episode), (raw, from_ledger))| {
            let date = parse_air_date(raw);
            let local = files.contains_key(&(season, episode));
            let aired = if local {
                date.is_none_or(|d| d <= today)
            } else {
                episode_aired(
                    date,
                    later.filter_map(|(_, (raw, _))| parse_air_date(raw)),
                    today,
                )
            };
            aired.then(|| UpNextPick {
                season,
                episode,
                display_season: (season == 0).then(|| positions[&episode].season),
                air_date: date.map(|d| d.to_string()),
                air_timestamp: date
                    .filter(|_| from_ledger)
                    .and_then(|d| d.and_hms_opt(0, 0, 0))
                    .map(|d| d.and_utc()),
            })
        });
        return Continuation {
            caught_up: covered && next.is_none(),
            next,
        };
    }
}

/// Stamps the title-level `watched` flag (the TV's poster check badge and its
/// "Hide watched" filter) on items that already carry their latest progress.
pub(crate) fn stamp_title_watched(state: &BrainState, items: &mut [MediaItem]) {
    let today = Utc::now().date_naive();
    for item in items {
        item.watched = title_watched(state, item, today);
    }
}

/// A finished movie, or a TMDb show with no aired episode left past its latest
/// watched one (the same rule that drops a show from Continue Watching). A show
/// stays unmarked until its air ledger covers that season, so a cold or
/// partial ledger never claims "caught up".
fn title_watched(state: &BrainState, item: &MediaItem, today: NaiveDate) -> bool {
    // The latest-played row must be finished (a newer partial episode means the
    // show is still in progress), exactly as Continue Watching requires.
    if !item.progress.as_ref().is_some_and(|p| p.watched) {
        return false;
    }
    if item.kind == MediaKind::Movie {
        return true;
    }
    let show = if let Some(id) = velvet_db::local::parse_local_show_id(&item.id) {
        velvet_db::ShowRef::Local(id)
    } else if let Some(id) = velvet_db::parse_tmdb_media_id(&item.id) {
        velvet_db::ShowRef::Tmdb(id)
    } else if let Some((_, id)) = item.id.split_once(':')
        && velvet_db::imdb::valid_imdb_id(id)
    {
        velvet_db::ShowRef::Imdb(id)
    } else {
        return false;
    };
    let mut rows = state.db.title_watch_progress(&item.id);
    // Same normalization as `latest_progress`: each row's own kind first (anime
    // rows finish at 88%), then the card's.
    for row in &mut rows {
        state.db.normalize_watched(row, None);
        state.db.normalize_watched(row, Some(item.kind));
    }
    continuation(state, show, &rows, today, None).caught_up
}

pub(crate) fn ledger_covers(ledger: &AirLedger, anchor_season: u16) -> bool {
    ledger_covers_at(ledger, anchor_season, Utc::now())
}

pub(crate) fn ledger_covers_at(ledger: &AirLedger, anchor_season: u16, now: DateTime<Utc>) -> bool {
    if ledger
        .seasons
        .last()
        .is_none_or(|&last| anchor_season > last)
    {
        // Only treat an out-of-range anchor as covered if we recently checked TMDb;
        // otherwise watching a newly aired season triggers an immediate refresh once.
        return velvet_db::is_fresh(ledger.built_at, now, TMDB_TTL_LIVE_SECS);
    }
    // An empty placeholder suppresses retries for the successor only. It
    // cannot stand in for another viewer's actual anchor season.
    let has = |season| {
        ledger
            .loaded
            .iter()
            .any(|(s, episodes)| *s == season && (season != anchor_season || !episodes.is_empty()))
    };
    ledger
        .seasons_to_load(anchor_season)
        .into_iter()
        .flatten()
        .all(has)
}

async fn store_air_ledger(state: &BrainState, tmdb_id: u64, mut ledger: AirLedger) -> Result<()> {
    let _guard = state.air_ledger_write.lock().await;
    let current = state.air_ledgers.read().unwrap().get(&tmdb_id).cloned();
    if let Some(current) = current {
        ledger.merge(&current);
        if ledger == *current {
            return Ok(());
        }
    }
    state
        .db
        .kv_set(
            &format!("{AIR_LEDGER_PREFIX}{tmdb_id}"),
            &serde_json::to_string(&ledger)?,
        )
        .await?;
    state.update_air_ledgers(|entries| {
        entries.insert(tmdb_id, Arc::new(ledger));
    });
    Ok(())
}

pub(crate) async fn ensure_air_ledger_from_cache(
    state: &BrainState,
    tmdb_id: u64,
    anchor: u16,
) -> bool {
    if anchor == 0 {
        return false;
    }
    let Ok(Some((raw, updated_at))) = state
        .db
        .kv_get_with_updated_at(&format!("tmdb:tv:{tmdb_id}"))
        .await
    else {
        return false;
    };
    let Ok(show) = serde_json::from_str(&raw) else {
        return false;
    };
    let mut ledger = AirLedger::new(&show, &raw, updated_at);
    for season in ledger.seasons_to_load(anchor).into_iter().flatten() {
        let Ok(Some((raw, updated_at))) = state
            .db
            .kv_get_with_updated_at(&season_cache_key(tmdb_id, season))
            .await
        else {
            break;
        };
        if ledger.load(season, &raw, updated_at).is_err() {
            break;
        }
    }
    let usable = !ledger.loaded.is_empty() || ledger_covers(&ledger, anchor);
    // Even an incomplete window can retire seasons from an older summary.
    store_air_ledger(state, tmdb_id, ledger).await.is_ok() && usable
}

pub(crate) fn progress_series_season(
    state: &BrainState,
    progress: &WatchProgress,
) -> Option<(u64, u16)> {
    if progress.kind == MediaKind::Movie {
        return None;
    }
    let id = velvet_db::canonical_history_key(&progress.media_id);
    let id = id.strip_prefix("show:")?.parse().ok()?;
    let season = match progress.season? {
        0 => {
            let profile = state.cached_content_profile()?;
            state
                .db
                .local_tmdb_episodes(id)?
                .iter()
                .find_map(|(lib, ep)| {
                    (ep.season == 0
                        && Some(ep.episode) == progress.episode
                        && crate::parental::local_library_allowed(&profile, lib))
                    .then_some(ep.placement?)
                    .map(|pos| pos.season)
                })?
        }
        s => s,
    };
    Some((id, season))
}

pub async fn rebuild_air_ledger(state: &BrainState, tmdb_id: u64, anchor: u16) {
    let job = format!("upnext:{tmdb_id}:{anchor}");
    // A disabled wrestling section never reaches TMDb, saved progress or not.
    if crate::wrestling::show_fetch_blocked(state.wrestling_enabled(), tmdb_id)
        || !state.has_secret("tmdb")
    {
        return;
    }
    let Some(_job_guard) = state.try_begin_job(&job) else {
        return;
    };
    if let Err(err) = rebuild_air_ledger_inner(state, tmdb_id, anchor).await {
        tracing::debug!(tmdb_id, error = %err, "Up Next episode refresh failed");
    }
}

async fn rebuild_air_ledger_inner(state: &BrainState, tmdb_id: u64, anchor: u16) -> Result<()> {
    let (raw, built_at) = fetch_tmdb_cached_dated(
        state,
        &format!("tmdb:tv:{tmdb_id}"),
        &format!("/tv/{tmdb_id}"),
        &[("language", "en-US")],
        show_ttl_secs,
    )
    .await?;
    let show: TmdbShowSummary = serde_json::from_str(&raw)?;
    let mut ledger = AirLedger::new(&show, &raw, built_at);
    let [anchor_season, next_season] = ledger.seasons_to_load(anchor);
    if let Some(season) = anchor_season {
        let count = show.episode_count(season);
        if let Err(err) = load_season_raw_dated(state, tmdb_id, season, count)
            .await
            .and_then(|(raw, at)| ledger.load(season, &raw, at))
        {
            // A new summary still invalidates removed or resized seasons
            // even when the replacement page isn't available yet.
            store_air_ledger(state, tmdb_id, ledger).await?;
            return Err(err);
        }
    }
    if let Some(season) = next_season {
        let count = show.episode_count(season);
        match load_season_raw_dated(state, tmdb_id, season, count).await {
            Ok((season_raw, season_updated_at)) => {
                if let Err(err) = ledger.load(season, &season_raw, season_updated_at) {
                    tracing::debug!(tmdb_id, season, error = %err, "next season JSON parse failed");
                }
            }
            Err(err) => {
                // Keep the anchor season even when an announced next season is 404/unpopulated,
                // and record an empty live placeholder so progress heartbeats don't retry-storm TMDb.
                tracing::debug!(tmdb_id, season, error = %err, "next season fetch failed; keeping anchor season");
                ledger.loaded.push((season, Vec::new()));
                if let Some(source) = ledger.sources.get_mut(&season) {
                    source.live = true;
                }
            }
        }
    }
    store_air_ledger(state, tmdb_id, ledger).await
}

pub async fn refresh_up_next_index(state: &BrainState) {
    let Some(_job_guard) = state.try_begin_job("upnext:index") else {
        return;
    };
    match state.db.air_ledger_anchors().await {
        Ok(mut candidates) => {
            let now = Utc::now();
            // Saved wrestling progress is never indexed while the section is off.
            let wrestling = state.wrestling_enabled();
            candidates
                .retain(|(tmdb_id, _)| !crate::wrestling::show_fetch_blocked(wrestling, *tmdb_id));
            futures::stream::iter(candidates)
                .for_each_concurrent(4, |(tmdb_id, anchor)| async move {
                    let stale = state
                        .air_ledgers
                        .read()
                        .unwrap()
                        .get(&tmdb_id)
                        .is_none_or(|ledger| !ledger.fresh_at(anchor, now));
                    if stale {
                        ensure_air_ledger_from_cache(state, tmdb_id, anchor).await;
                        rebuild_air_ledger(state, tmdb_id, anchor).await;
                    }
                })
                .await;
        }
        Err(err) => tracing::debug!(error = %err, "could not read Up Next refresh candidates"),
    }
}

/// Shows still airing / in production refresh every 12h; ended shows 30d.
fn show_ttl_secs(raw: &str) -> u64 {
    let status: TmdbShowStatus = serde_json::from_str(raw).unwrap_or_default();
    let ended = matches!(status.status.as_deref(), Some("Ended" | "Canceled"))
        && status.in_production != Some(true)
        && status
            .next_episode_to_air
            .as_ref()
            .is_none_or(|v| v.is_null());
    if ended {
        TMDB_TTL_SETTLED_SECS
    } else {
        TMDB_TTL_LIVE_SECS
    }
}

/// Seasons with blank, future or recent (< 60 days) air dates refresh every
/// 12h (new episodes, real titles and stills land); older seasons 30d.
fn season_ttl_secs(raw: &str) -> u64 {
    season_ttl_at(raw, chrono::Utc::now().date_naive())
}

fn season_ttl_at(raw: &str, today: chrono::NaiveDate) -> u64 {
    let dates: TmdbSeasonDates = serde_json::from_str(raw).unwrap_or_default();
    let recent = |d: &Option<String>| -> bool {
        match d.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => true,
            Some(d) => chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
                .map(|date| (today - date).num_days() < 60)
                .unwrap_or(true),
        }
    };
    if dates.episodes.is_empty()
        || recent(&dates.air_date)
        || dates.episodes.iter().any(|e| recent(&e.air_date))
    {
        TMDB_TTL_LIVE_SECS
    } else {
        TMDB_TTL_SETTLED_SECS
    }
}

/// TMDb JSON cached in `brain_kv` with a payload-dependent TTL. Serves the
/// stale copy when TMDb is unreachable or errors.
pub(crate) async fn fetch_tmdb_cached(
    state: &BrainState,
    kv_key: &str,
    path: &str,
    query: &[(&str, &str)],
    ttl_for: fn(&str) -> u64,
) -> Result<String> {
    fetch_tmdb_cached_dated(state, kv_key, path, query, ttl_for)
        .await
        .map(|(body, _)| body)
}

async fn fetch_tmdb_cached_dated(
    state: &BrainState,
    kv_key: &str,
    path: &str,
    query: &[(&str, &str)],
    ttl_for: fn(&str) -> u64,
) -> Result<(String, DateTime<Utc>)> {
    fetch_tmdb_cached_with(
        state,
        kv_key,
        ttl_for,
        |_| true,
        state.tmdb_get_text(path, query),
    )
    .await
}

async fn fetch_tmdb_cached_with(
    state: &BrainState,
    kv_key: &str,
    ttl_for: fn(&str) -> u64,
    usable: impl FnOnce(&str) -> bool,
    fetch: impl std::future::Future<Output = Result<String>>,
) -> Result<(String, DateTime<Utc>)> {
    let mut stale = None;
    if let Ok(Some((cached, updated_at))) = state.db.kv_get_with_updated_at(kv_key).await
        && !cached.is_empty()
    {
        let now = chrono::Utc::now();
        if (velvet_db::is_fresh(updated_at, now, TMDB_TTL_LIVE_SECS)
            || velvet_db::is_fresh(updated_at, now, ttl_for(&cached)))
            && usable(&cached)
        {
            return Ok((cached, updated_at));
        }
        stale = Some((cached, updated_at));
    }
    match fetch.await {
        Ok(body) => {
            let now = chrono::Utc::now();
            let _ = state.db.kv_set(kv_key, &body).await;
            Ok((body, now))
        }
        Err(err) => match stale {
            Some((cached, updated_at)) => {
                tracing::warn!(key = kv_key, error = %err, "TMDb refresh failed; serving stale cache");
                Ok((cached, updated_at))
            }
            None => Err(err),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn owned_only_tmdb_status_preserves_unknown_and_explicit_false() {
        let ended = |status: Option<&str>| {
            serde_json::from_value::<TmdbShowSummary>(serde_json::json!({"status":status}))
                .unwrap()
                .ended()
        };
        for status in ["Ended", "Canceled", " CANCELLED ", "finished", "Completed"] {
            assert_eq!(ended(Some(status)), Some(true));
        }
        assert_eq!(ended(Some("Returning Series")), Some(false));
        for status in [None, Some(""), Some("  ")] {
            assert_eq!(ended(status), None);
        }
    }

    #[test]
    fn up_next_respects_air_dates_and_episode_order() {
        let today = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        for (label, anchor, tail, later, watched, expected) in [
            ("future", (1, 3), Some("2026-12-01"), None, vec![], None),
            (
                "today",
                (1, 3),
                Some("2026-11-30"),
                None,
                vec![],
                Some((1, 4)),
            ),
            ("trailing TBA", (1, 3), None, None, vec![], None),
            (
                "inferred across seasons",
                (1, 3),
                Some("invalid"),
                Some("2026-11-29"),
                vec![],
                Some((1, 4)),
            ),
            (
                "season gap",
                (1, 4),
                None,
                Some("2026-11-29"),
                vec![],
                Some((3, 1)),
            ),
            (
                "already watched out of order",
                (1, 3),
                None,
                Some("2026-11-29"),
                vec![(1, 4)],
                Some((3, 1)),
            ),
            (
                "never skip a future episode",
                (1, 3),
                Some("2026-12-01"),
                Some("2026-11-29"),
                vec![],
                None,
            ),
            ("no regular episode left", (3, 1), None, None, vec![], None),
            (
                "anchor beyond ledger",
                (4, 1),
                None,
                Some("2026-11-29"),
                vec![],
                None,
            ),
            (
                "specials ignored",
                (0, 1),
                Some("2026-11-29"),
                None,
                vec![],
                Some((1, 4)),
            ),
        ] {
            let mut loaded = vec![
                (0, vec![(2, Some("2026-11-28".into()))]),
                (1, vec![(4, tail.map(str::to_string))]),
            ];
            if let Some(later) = later {
                loaded.push((3, vec![(1, Some(later.into()))]));
            }
            let ledger = AirLedger {
                seasons: vec![1, 3],
                loaded,
                live: true,
                built_at: Utc::now(),
                sources: BTreeMap::new(),
            };
            let picked = pick_up_next(
                &ledger,
                anchor.0,
                anchor.1,
                &watched.into_iter().collect(),
                today,
            );
            assert_eq!(
                picked.as_ref().map(|p| (p.season, p.episode)),
                expected,
                "{label}"
            );
            if label == "today" {
                assert_eq!(
                    picked.unwrap().air_timestamp,
                    today.and_hms_opt(0, 0, 0).map(|d| d.and_utc())
                );
            }
        }
    }

    #[tokio::test]
    async fn ranking_runtime_uses_requested_cached_episode() {
        let (state, dir) = test_state("rank-runtime", None).await;
        state
            .db
            .kv_set(
                &season_cache_key(9, 1),
                r#"{"episodes":[
                {"episode_number":1,"runtime":22},
                {"episode_number":2,"runtime":0},
                {"episode_number":3,"season_number":2,"runtime":99},
                {"episode_number":4,"season_number":1,"runtime":45}
            ]}"#,
            )
            .await
            .unwrap();
        for (episode, expected) in [
            (1, Some(1320)),
            (2, None),
            (3, None),
            (4, Some(2700)),
            (5, None),
        ] {
            assert_eq!(
                cached_episode_runtime_secs(&state, 9, 1, episode).await,
                expected
            );
        }
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn cached_air_ledger_advances_immediately_and_reloads_on_initialization() {
        let (state, dir) = test_state("cw-up-next", None).await;
        state
            .db
            .kv_set(
                "tmdb:tv:9",
                r#"{"status":"Ended","seasons":[{"season_number":1,"episode_count":3}]}"#,
            )
            .await
            .unwrap();
        state
            .db
            .kv_set(
                "tmdb:tv:9:s:1",
                r#"{"air_date":"2020-01-01","episodes":[
            {"episode_number":3,"air_date":"2020-01-01"},
            {"episode_number":4,"air_date":"2020-01-02"},
            {"episode_number":5,"air_date":"2020-01-03"}
        ]}"#,
            )
            .await
            .unwrap();
        for episode in [3, 4] {
            state
                .upsert_progress(progress_at(1, episode, true, 100.0))
                .await
                .unwrap();
            let snapshot = state.home_snapshot().await.unwrap();
            let rail = snapshot
                .rails
                .iter()
                .find(|r| r.id == "continue-anime")
                .unwrap();
            let card = &rail.items[0];
            assert_eq!(card.up_next.as_ref().unwrap().episode, episode + 1);
            assert_eq!(card.progress.as_ref().unwrap().episode, Some(episode));
        }
        state.update_air_ledgers(|entries| entries.clear());
        state.initialize().await.unwrap();
        assert!(state.air_ledger_covers(9, 1));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ledger_covers_discovers_new_seasons_and_avoids_gap_retry_storms() {
        let now = Utc::now();
        let stale_at = now - chrono::Duration::hours(24);
        let show: TmdbShowSummary = serde_json::from_str(
            r#"{"status":"Returning Series","seasons":[
                {"season_number":1,"episode_count":10},
                {"season_number":2,"episode_count":0},
                {"season_number":3,"episode_count":8}
            ]}"#,
        )
        .unwrap();
        let mut ledger = AirLedger::new(&show, r#"{"status":"Returning Series"}"#, stale_at);
        // Zero-episode announced placeholder season is excluded so season 3 is loaded directly.
        assert_eq!(ledger.seasons, vec![1, 3]);
        ledger
            .loaded
            .push((3, vec![(1, Some("2026-01-01".into()))]));
        // Season gap (anchor = 2 between [1, 3]): covered once season 3 is loaded (no heartbeat storm).
        assert!(ledger_covers_at(&ledger, 2, now));
        // Anchor beyond last known season on a stale ledger triggers discovery.
        assert!(!ledger_covers_at(&ledger, 4, now));
        // Once freshly checked, out-of-range anchor is covered for the live TTL window.
        ledger.built_at = now;
        assert!(ledger_covers_at(&ledger, 4, now));
    }

    #[tokio::test]
    async fn up_next_survives_another_viewers_season_open_restart_and_refresh() {
        use velvet_db::viewer;

        async fn next(state: &BrainState, id: &str) -> Option<(u16, u16)> {
            let cards = viewer::scope(
                id.into(),
                state.db.continue_watching_items_with(|show| {
                    state.resolve_up_next(show, Utc::now().date_naive(), None)
                }),
            )
            .await
            .unwrap();
            let card = cards.first()?;
            let pick = card.up_next.as_ref().unwrap();
            Some((pick.season, pick.episode))
        }

        let (state, dir) = test_state("cw-viewer-windows", None).await;
        state
            .db
            .kv_set(
                "tmdb:tv:9",
                r#"{"status":"Ended","seasons":[
            {"season_number":1,"episode_count":2},{"season_number":2,"episode_count":2},
            {"season_number":3,"episode_count":2},{"season_number":4,"episode_count":2},
            {"season_number":5,"episode_count":2}
        ]}"#,
            )
            .await
            .unwrap();
        for season in [1, 2, 4, 5] {
            state
                .db
                .kv_set(
                    &season_cache_key(9, season),
                    r#"{"episodes":[
                {"episode_number":1,"air_date":"2020-01-01"},
                {"episode_number":2,"air_date":"2020-01-02"}
            ]}"#,
                )
                .await
                .unwrap();
        }
        let sam = "profile:sam";
        let alex = "profile:alex";
        viewer::scope(
            sam.into(),
            state.upsert_progress(progress_at(1, 1, true, 100.0)),
        )
        .await
        .unwrap();
        assert!(viewer::scope(alex.into(), ensure_air_ledger_from_cache(&state, 9, 4)).await);
        assert_eq!(next(&state, sam).await, Some((1, 2)));
        assert_eq!(next(&state, alex).await, None);
        viewer::scope(
            alex.into(),
            state.upsert_progress(progress_at(4, 1, true, 100.0)),
        )
        .await
        .unwrap();

        state.update_air_ledgers(|entries| entries.clear());
        state.initialize().await.unwrap();
        assert_eq!(next(&state, sam).await, Some((1, 2)));
        assert_eq!(next(&state, alex).await, Some((4, 2)));

        // The periodic worker runs outside a personal scope. Neither viewer
        // is Everyone, and only metadata is shared after a cold refresh.
        state.update_air_ledgers(|entries| entries.clear());
        refresh_up_next_index(&state).await;
        assert_eq!(next(&state, sam).await, Some((1, 2)));
        assert_eq!(next(&state, alex).await, Some((4, 2)));
        assert!(state.db.series_watch_progress(9).await.unwrap().is_empty());
        viewer::scope(sam.into(), state.db.remove_history("series:9"))
            .await
            .unwrap();
        refresh_up_next_index(&state).await;
        assert_eq!(next(&state, sam).await, None);
        assert_eq!(next(&state, alex).await, Some((4, 2)));
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn merging_windows_keeps_page_ages_and_cannot_jump_over_a_missing_season() {
        let now = Utc::now();
        let old = now - chrono::Duration::days(2);
        let show = r#"{"status":"Ended","seasons":[
            {"season_number":1,"episode_count":2},{"season_number":2,"episode_count":1},
            {"season_number":4,"episode_count":1}
        ]}"#;
        let mut first = AirLedger::new(&serde_json::from_str(show).unwrap(), show, old);
        first
            .load(
                1,
                r#"{"episodes":[{"episode_number":1},{"episode_number":2}]}"#,
                old,
            )
            .unwrap();
        let mut fourth = AirLedger::new(&serde_json::from_str(show).unwrap(), show, now);
        fourth
            .load(
                4,
                r#"{"episodes":[{"episode_number":1,"air_date":"2020-01-01"}]}"#,
                now,
            )
            .unwrap();
        fourth.merge(&first);
        for episode in [1, 2] {
            assert_eq!(
                pick_up_next(&fourth, 1, episode, &HashSet::new(), now.date_naive()),
                None,
                "season four cannot imply a missing date or become the successor"
            );
        }
        first
            .load(
                2,
                r#"{"episodes":[{"episode_number":1,"air_date":"2020-01-01"}]}"#,
                old,
            )
            .unwrap();
        fourth.merge(&first);
        assert!(ledger_covers(&fourth, 1));
        assert!(!fourth.fresh_at(1, now));
        assert!(fourth.fresh_at(4, now));
        assert_eq!(
            pick_up_next(&fourth, 1, 2, &HashSet::new(), now.date_naive())
                .unwrap()
                .season,
            2
        );
    }

    #[test]
    fn late_ledger_writes_cannot_restore_superseded_dates_or_removed_episodes() {
        let now = Utc::now();
        let old = now - chrono::Duration::hours(1);
        let original = r#"{"seasons":[{"season_number":1,"episode_count":1},
            {"season_number":2,"episode_count":1},{"season_number":3,"episode_count":2}]}"#;
        let mut before = AirLedger::new(&serde_json::from_str(original).unwrap(), original, old);
        let aired = r#"{"episodes":[{"episode_number":1,"air_date":"2020-01-01"}]}"#;
        before.load(1, aired, old).unwrap();
        before.load(2, aired, old).unwrap();
        let two = r#"{"episodes":[{"episode_number":1},{"episode_number":2}]}"#;
        before.load(3, two, old).unwrap();
        let updated = r#"{"seasons":[{"season_number":1,"episode_count":1},
            {"season_number":3,"episode_count":1}]}"#;
        let mut after = AirLedger::new(&serde_json::from_str(updated).unwrap(), updated, now);
        after
            .load(
                1,
                r#"{"episodes":[{"episode_number":1,"air_date":"2999-01-01"}]}"#,
                now,
            )
            .unwrap();
        assert!(after.load(3, two, old).is_err());
        let expected = after.clone();
        after.merge(&before);
        assert_eq!(after, expected);
        before.merge(&after);
        assert_eq!(before, expected);
        assert!(
            air_episodes(
                r#"{"episodes":[{"season_number":1,"episode_number":2}]}"#,
                3,
                1
            )
            .is_err()
        );
    }

    #[test]
    fn a_failed_successor_fetch_keeps_real_episodes_from_a_legacy_ledger() {
        let now = Utc::now();
        let old = now - chrono::Duration::days(2);
        let legacy: AirLedger = serde_json::from_value(serde_json::json!({
            "seasons":[1,2], "loaded":[[2,[[1,"2020-01-01"]]]],
            "live":true, "built_at":old
        }))
        .unwrap();
        let show = r#"{"seasons":[{"season_number":1,"episode_count":1},
            {"season_number":2,"episode_count":1}]}"#;
        let mut ledger = AirLedger::new(&serde_json::from_str(show).unwrap(), show, now);
        ledger
            .load(1, r#"{"episodes":[{"episode_number":1}]}"#, now)
            .unwrap();
        ledger.loaded.push((2, Vec::new()));
        assert!(ledger_covers_at(&ledger, 1, now));
        assert!(!ledger_covers_at(&ledger, 2, now));
        ledger.merge(&legacy);
        assert!(ledger.has_episodes(2));
        assert!(!ledger.fresh_at(1, now));
        assert_eq!(
            pick_up_next(&ledger, 1, 1, &HashSet::new(), now.date_naive())
                .unwrap()
                .season,
            2
        );
    }

    #[tokio::test]
    async fn a_larger_show_episode_count_refetches_even_a_fresh_settled_season() {
        let (state, dir) = test_state("cw-up-next-cour", None).await;
        let key = "tmdb:tv:9:s:1";
        let cached = r#"{"air_date":"2020-01-01","episodes":[{"episode_number":1,"air_date":"2020-01-01"}]}"#;
        let refreshed = r#"{"air_date":"2020-01-01","episodes":[
            {"episode_number":1,"air_date":"2020-01-01"},{"episode_number":2,"air_date":"2020-02-01"}
        ]}"#;
        assert_eq!(season_ttl_secs(cached), TMDB_TTL_SETTLED_SECS);
        state.db.kv_set(key, cached).await.unwrap();
        state
            .db
            .kv_set(
                "tmdb:tv:9",
                r#"{"status":"Ended","seasons":[{"season_number":1,"episode_count":2}]}"#,
            )
            .await
            .unwrap();
        assert!(!ensure_air_ledger_from_cache(&state, 9, 1).await);
        let (raw, _) = fetch_tmdb_cached_with(
            &state,
            key,
            season_ttl_secs,
            |raw| air_episodes(raw, 1, 2).is_ok(),
            async { Ok(refreshed.to_string()) },
        )
        .await
        .unwrap();
        assert_eq!(raw, refreshed);
        assert_eq!(
            state.db.kv_get(key).await.unwrap().as_deref(),
            Some(refreshed)
        );
        let (raw, _) = fetch_tmdb_cached_with(
            &state,
            key,
            season_ttl_secs,
            |raw| air_episodes(raw, 1, 2).is_ok(),
            async { panic!("complete cached season should be reused") },
        )
        .await
        .unwrap();
        assert_eq!(raw, refreshed);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn ep(season: u16, episode: u16, watched: bool, percent: f32, pos: f64) -> EpisodeItem {
        let progress = if watched || percent > 0.0 {
            Some(WatchProgress {
                media_id: "series:1".into(),
                kind: MediaKind::Series,
                title: "Test Show".into(),
                season: Some(season),
                episode: Some(episode),
                position_secs: pos,
                duration_secs: Some(2400.0),
                percent,
                watched,
                last_played: Utc::now(),
            })
        } else {
            None
        };
        EpisodeItem {
            display_season: None,
            season,
            episode,
            title: format!("Ep {episode}"),
            overview: String::new(),
            air_date: None,
            runtime_mins: Some(40),
            rating: None,
            still_path: None,
            progress,
        }
    }

    #[test]
    fn next_up_resumes_in_progress_else_advances_past_watched() {
        let seasons = vec![
            SeasonSummary {
                season_number: 1,
                name: "Season 1".into(),
                overview: String::new(),
                air_date: None,
                episode_count: 3,
                poster_path: None,
                watched_count: 1,
                in_progress_episode: Some(2),
            },
            SeasonSummary {
                season_number: 2,
                name: "Season 2".into(),
                overview: String::new(),
                air_date: None,
                episode_count: 3,
                poster_path: None,
                watched_count: 0,
                in_progress_episode: None,
            },
        ];

        // In-progress episode 2 wins
        let eps = vec![
            ep(1, 1, true, 100.0, 2400.0),
            ep(1, 2, false, 45.0, 1080.0),
            ep(1, 3, false, 0.0, 0.0),
        ];
        let next = compute_next_up(1, &eps, &[], &seasons, &[]).unwrap();
        assert_eq!((next.season, next.episode, next.is_resume), (1, 2, true));

        // A named viewer imported from a pre-profile lease only has seconds.
        let mut imported = eps;
        let bookmark = imported[1].progress.as_mut().unwrap();
        bookmark.duration_secs = None;
        bookmark.percent = 0.0;
        let next = compute_next_up(1, &imported, &[], &seasons, &[]).unwrap();
        assert_eq!(
            (next.episode, next.is_resume, next.resume_secs),
            (2, true, 1080.0)
        );

        // Watched 1 & 2 -> Next Up is episode 3
        let eps2 = vec![
            ep(1, 1, true, 100.0, 2400.0),
            ep(1, 2, true, 100.0, 2400.0),
            ep(1, 3, false, 0.0, 0.0),
        ];
        let next2 = compute_next_up(1, &eps2, &[], &seasons, &[]).unwrap();
        assert_eq!(
            (next2.season, next2.episode, next2.is_resume),
            (1, 3, false)
        );
    }

    #[test]
    fn discovery_catalog_covers_movies_tv_anime_genres_and_lists() {
        let cat = discovery_catalog();
        assert!(
            cat.categories
                .iter()
                .any(|c| c.id == "genre:movie:53" && c.label == "Thriller")
        );
        assert!(
            cat.categories
                .iter()
                .any(|c| c.id == "boxoffice_movies" && c.group == "list")
        );
        assert!(
            cat.categories
                .iter()
                .any(|c| c.section == "tv" && c.group == "genre")
        );
        assert!(cat.categories.iter().any(|c| c.section == "anime"));
    }

    fn shelf(group: &str) -> Vec<(&'static str, &'static str)> {
        discovery_catalog()
            .categories
            .iter()
            .filter(|c| c.group == group)
            .map(|c| (c.label.as_str(), c.id.as_str()))
            .collect()
    }

    /// The curated rosters, pinned to the TMDb ids verified against TMDb's
    /// own daily id exports and live `/discover` on 2026-12-01. A change here
    /// must be re-verified, never guessed.
    #[test]
    fn studio_and_network_shelves_pin_verified_tmdb_ids_in_curated_order() {
        assert_eq!(
            shelf("studio"),
            [
                ("A24", "studio:movie:41077"),
                ("Searchlight", "studio:movie:127929|43"),
                ("Focus Features", "studio:movie:10146"),
                // NEON's famous releases are distribution credits TMDb's company filter
                // can't see (~9 produced features), so it sits behind the deeper shelves.
                ("NEON", "studio:movie:90733"),
                ("Blumhouse", "studio:movie:3172"),
                ("Pixar", "studio:movie:3"),
                ("Studio Ghibli", "studio:movie:10342"),
                ("Laika", "studio:movie:11537"),
                ("DreamWorks", "studio:movie:521"),
                ("Disney", "studio:movie:2|6125"),
                ("Warner Bros.", "studio:movie:174"),
                ("Universal", "studio:movie:33"),
                ("Paramount", "studio:movie:4"),
                ("Sony Pictures", "studio:movie:5|34"),
                ("Marvel Studios", "studio:movie:420"),
                ("Lucasfilm", "studio:movie:1"),
            ]
        );
        assert_eq!(
            shelf("network"),
            [
                ("HBO", "network:tv:49|3186"),
                ("Apple TV", "network:tv:2552"),
                ("FX", "network:tv:88|1035"),
                ("AMC", "network:tv:174|4661"),
                ("BBC", "network:tv:4|332|3|100"),
                ("Netflix", "network:tv:213"),
                ("Hulu", "network:tv:453"),
                ("Prime Video", "network:tv:1024"),
                ("Disney+", "network:tv:2739"),
                ("Showtime", "network:tv:67"),
                ("Starz", "network:tv:318"),
                ("Paramount+", "network:tv:4330"),
                ("Adult Swim", "network:tv:80"),
            ]
        );
    }

    #[test]
    fn shelf_keys_are_canonical_unions_and_labels_suit_the_tv_atlas() {
        // Brand marks the TV may set in capitals; everything else is title case.
        const CAPS_MARKS: [&str; 6] = ["A24", "NEON", "HBO", "FX", "AMC", "BBC"];
        let mut seen_ids = HashSet::new();
        for c in discovery_catalog()
            .categories
            .iter()
            .filter(|c| is_tmdb_only_group(&c.group))
        {
            let (prefix, section) = match c.group.as_str() {
                "studio" => ("studio:movie:", "movies"),
                _ => ("network:tv:", "tv"),
            };
            assert_eq!(c.section, section, "{}", c.id);
            let ids: Vec<&str> =
                c.id.strip_prefix(prefix)
                    .expect("shelf prefix")
                    .split('|')
                    .collect();
            assert!((1..=4).contains(&ids.len()), "{}: 1..=4 ids", c.id);
            for id in &ids {
                assert!(
                    !id.is_empty()
                        && id.len() <= 9
                        && id.bytes().all(|b| b.is_ascii_digit())
                        && !id.starts_with('0'),
                    "{}: `{id}` is not a canonical TMDb id",
                    c.id
                );
                assert!(
                    seen_ids.insert(format!("{}:{id}", c.group)),
                    "{}: id {id} on two shelves",
                    c.id
                );
            }
            assert!(!is_unknown_shelf_feed(&c.id), "{}", c.id);
            assert!(
                c.label.chars().all(|ch| (' '..='\u{17F}').contains(&ch)),
                "{}: outside the TV atlas",
                c.label
            );
            let shouting = c
                .label
                .chars()
                .filter(|ch| ch.is_ascii_alphabetic())
                .count()
                > 1
                && c.label.chars().all(|ch| !ch.is_ascii_lowercase());
            assert!(
                !shouting || CAPS_MARKS.contains(&c.label.as_str()),
                "{}: no ALL-CAPS labels",
                c.label
            );
            assert_eq!(feed_meta(&c.id), (c.label.clone(), c.section.clone()));
        }
        assert_eq!(
            feed_meta("studio:movie:41077"),
            ("A24".into(), "movies".into())
        );
        assert_eq!(feed_meta("network:tv:49|3186"), ("HBO".into(), "tv".into()));
    }

    #[test]
    fn served_catalog_hides_shelves_without_tmdb_and_keeps_popular_in_lists() {
        let full = discovery_catalog();
        assert!(std::ptr::eq(served_discovery_catalog(true), full));
        let without = served_discovery_catalog(false);
        assert!(
            without
                .categories
                .iter()
                .all(|c| !is_tmdb_only_group(&c.group))
        );
        let expected: Vec<&str> = full
            .categories
            .iter()
            .filter(|c| !is_tmdb_only_group(&c.group))
            .map(|c| c.id.as_str())
            .collect();
        let got: Vec<&str> = without.categories.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(got, expected, "everything else ships unchanged, in order");
        // Studios / Networks take the `Popular` tab slot: Popular stays one tap away in Lists.
        for cat in [full, without] {
            for (id, section) in [("popular_movies", "movies"), ("popular_tv", "tv")] {
                assert!(
                    cat.categories
                        .iter()
                        .any(|c| c.id == id && c.group == "list" && c.section == section),
                    "{id} must stay in {section} Lists"
                );
            }
        }
    }

    #[test]
    fn unknown_or_malformed_shelf_keys_are_refused() {
        for bad in [
            "studio:movie:999999",
            "studio:movie:41077&api_key=x",
            "studio:movie:41077|",
            "studio:movie:041077",
            "studio:movie:43|127929",
            "studio:tv:41077",
            "network:tv:49",
            "network:tv:49|3186|1",
            "network:movie:49|3186",
            "network:tv:49%7C3186",
            "studio:",
            "network:",
            // Plugin-routed keys would reach TMDb directly: never a catalog shelf.
            "tmdb/studio:movie:41077",
            "tmdb/studio:movie:999999",
            "trakt/network:tv:213",
            "x/tmdb/network:tv:49|3186",
        ] {
            assert!(is_unknown_shelf_feed(bad), "{bad}");
        }
        assert!(!is_unknown_shelf_feed("tmdb/trending_movies"));
        for ok in [
            "studio:movie:41077",
            "network:tv:4|332|3|100",
            "genre:movie:53",
            "popular_tv",
            "lens:studio:569",
        ] {
            assert!(!is_unknown_shelf_feed(ok), "{ok}");
        }
        assert_eq!(
            feed_page_ttl_secs("studio:movie:41077"),
            SHELF_FEED_TTL_SECS
        );
        assert_eq!(feed_page_ttl_secs("network:tv:213"), SHELF_FEED_TTL_SECS);
        assert_eq!(feed_page_ttl_secs("trending_movies"), FEED_PAGE_TTL_SECS);
    }

    #[test]
    fn shelf_support_needs_a_tmdb_component_at_least_0_2_0() {
        for (v, ok) in [
            ("0.2.0", true),
            ("0.2.1", true),
            ("0.10.0", true),
            ("1.0", true),
            ("0.2.0-beta", true),
            ("0.1.0", false),
            ("0.1.9", false),
            ("", false),
            ("x", false),
        ] {
            assert_eq!(version_at_least(v, TMDB_SHELVES_MIN_VERSION), ok, "{v}");
        }
    }

    #[tokio::test]
    async fn unknown_shelf_feed_never_reaches_plugins_or_the_cache() {
        let (state, dir) = test_state("unknown-shelf", Some("k")).await;
        let err = fetch_feed_page(&state, "studio:movie:999999", 1)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("unknown studio or network shelf"),
            "{err}"
        );
        assert!(
            state
                .db
                .kv_get_with_updated_at(&format!("{FEED_PAGE_CACHE_VERSION}:studio:movie:999999:1"))
                .await
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn next_up_step3_uses_real_next_season_title_and_resume_point() {
        let seasons = vec![
            SeasonSummary {
                season_number: 1,
                name: "Season 1".into(),
                overview: String::new(),
                air_date: None,
                episode_count: 2,
                poster_path: None,
                watched_count: 2,
                in_progress_episode: None,
            },
            SeasonSummary {
                season_number: 2,
                name: "Cyberpunk: Edgerunners 2".into(),
                overview: String::new(),
                air_date: None,
                episode_count: 2,
                poster_path: None,
                watched_count: 0,
                in_progress_episode: Some(1),
            },
        ];
        let s1 = vec![ep(1, 1, true, 100.0, 2400.0), ep(1, 2, true, 100.0, 2400.0)];
        let all_progress: Vec<WatchProgress> =
            s1.iter().filter_map(|e| e.progress.clone()).collect();
        assert_eq!(next_season_needed(1, &s1, &seasons), Some(2));

        let mut s2e1 = ep(2, 1, false, 40.0, 960.0);
        s2e1.title = "Last Chance for a Slow Dance".into();
        let s2 = vec![s2e1, ep(2, 2, false, 0.0, 0.0)];
        let mut progress = all_progress.clone();
        progress.push(s2[0].progress.clone().unwrap());
        let next = compute_next_up(1, &s1, &progress, &seasons, &s2).unwrap();
        assert_eq!((next.season, next.episode), (2, 1));
        assert_eq!(next.title, "Last Chance for a Slow Dance");
        assert!(next.is_resume);
        assert_eq!(next.resume_secs, 960.0);

        // A watched S2E1 (e.g. anime finished at 88%) advances to S2E2.
        let s2_watched = vec![ep(2, 1, true, 88.6, 1270.0), ep(2, 2, false, 0.0, 0.0)];
        let next = compute_next_up(1, &s1, &all_progress, &seasons, &s2_watched).unwrap();
        assert_eq!((next.season, next.episode, next.is_resume), (2, 2, false));

        // Metadata unavailable: still S2E1, never a fabricated "Season · Episode" title.
        let next = compute_next_up(1, &s1, &all_progress, &seasons, &[]).unwrap();
        assert_eq!((next.season, next.episode), (2, 1));
        assert_eq!(next.title, "Episode 1");
    }

    #[test]
    fn tmdb_cache_ttls_depend_on_airing_state() {
        assert_eq!(
            show_ttl_secs(r#"{"status":"Ended","in_production":false,"next_episode_to_air":null}"#),
            TMDB_TTL_SETTLED_SECS
        );
        assert_eq!(
            show_ttl_secs(r#"{"status":"Returning Series","in_production":true}"#),
            TMDB_TTL_LIVE_SECS
        );
        assert_eq!(show_ttl_secs("not json"), TMDB_TTL_LIVE_SECS);
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
        let old = r#"{"air_date":"2019-01-01","episodes":[{"air_date":"2019-01-01"},{"air_date":"2019-02-01"}]}"#;
        assert_eq!(season_ttl_at(old, today), TMDB_TTL_SETTLED_SECS);
        let airing =
            r#"{"air_date":"2026-11-22","episodes":[{"air_date":"2026-11-22"},{"air_date":""}]}"#;
        assert_eq!(season_ttl_at(airing, today), TMDB_TTL_LIVE_SECS);
        let blank =
            r#"{"air_date":"2019-01-01","episodes":[{"air_date":"2019-01-01"},{"air_date":null}]}"#;
        assert_eq!(season_ttl_at(blank, today), TMDB_TTL_LIVE_SECS);
    }

    async fn test_state(
        name: &str,
        tmdb_key: Option<&str>,
    ) -> (Arc<BrainState>, std::path::PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "velvet-series-{name}-{}-{nanos}",
            std::process::id()
        ));
        let config = crate::config::BrainConfig {
            bind_addr: "127.0.0.1:0".into(),
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            ..Default::default()
        };
        let secrets = velvet_plugins::SecretConfig {
            tmdb_api_key: tmdb_key.map(str::to_string),
            ..Default::default()
        };
        (
            Arc::new(BrainState::new(config, secrets).await.unwrap()),
            dir,
        )
    }

    fn progress_at(season: u16, episode: u16, watched: bool, percent: f32) -> WatchProgress {
        WatchProgress {
            media_id: "anime:9".into(),
            kind: MediaKind::Anime,
            title: "Mega".into(),
            season: Some(season),
            episode: Some(episode),
            position_secs: 60.0,
            duration_secs: Some(1400.0),
            percent,
            watched,
            last_played: Utc::now(),
        }
    }

    #[test]
    fn eager_still_window_caps_mega_seasons_and_follows_the_viewer() {
        let keys: Vec<(u16, u16)> = (1..=1500).map(|e| (1, e)).collect();
        let none = HashMap::new();
        assert_eq!(eager_still_window(&keys, &none, EAGER_STILL_LIMIT), 0..24);
        let small: Vec<(u16, u16)> = (1..=10).map(|e| (1, e)).collect();
        assert_eq!(eager_still_window(&small, &none, EAGER_STILL_LIMIT), 0..10);

        // Watched through episode 900 -> window opens just before episode 901.
        let mut watched = HashMap::new();
        for e in [1u16, 2, 900] {
            watched.insert((1, e), progress_at(1, e, true, 100.0));
        }
        let w = eager_still_window(&keys, &watched, EAGER_STILL_LIMIT);
        assert_eq!(w.len(), 24);
        assert!(
            w.contains(&900),
            "index 900 = episode 901 must be eager: {w:?}"
        );
        assert_eq!(w.start, 896);

        // In-progress episode 1200 anchors on itself; the tail clamps to the end.
        let mut resume = HashMap::new();
        resume.insert((1, 1200), progress_at(1, 1200, false, 40.0));
        assert!(eager_still_window(&keys, &resume, EAGER_STILL_LIMIT).contains(&1199));
        let mut last = HashMap::new();
        last.insert((1, 1500), progress_at(1, 1500, false, 40.0));
        assert_eq!(
            eager_still_window(&keys, &last, EAGER_STILL_LIMIT),
            1476..1500
        );
    }

    #[tokio::test]
    async fn mega_season_opens_fast_with_eager_cap_and_deferred_still_urls() {
        let (state, dir) = test_state("mega", Some("test-key")).await;
        let episodes: Vec<serde_json::Value> = (1..=1500)
            .map(|e| {
                serde_json::json!({
                    "season_number": 1,
                    "episode_number": e,
                    "name": format!("Episode {e}"),
                    "air_date": "1979-04-02",
                    "still_path": format!("/still-{e}.jpg"),
                })
            })
            .collect();
        let season_json =
            serde_json::json!({"name": "Season 1", "air_date": "1979-04-02", "episodes": episodes});
        state
            .db
            .kv_set("tmdb:tv:9:s:1", &season_json.to_string())
            .await
            .unwrap();
        // Pre-cache only the eager window's stills: any network fetch would fail the timing.
        let img = velvet_artwork::image::DynamicImage::ImageRgb8(
            velvet_artwork::image::RgbImage::new(64, 36),
        );
        for e in 1..=EAGER_STILL_LIMIT {
            let url = format!("{TMDB_IMG}/w780/still-{e}.jpg");
            velvet_artwork::cache_image(
                &state.config.data_dir,
                ArtworkVariant::Landscape,
                url.as_bytes(),
                &img,
            )
            .unwrap();
        }

        let started = std::time::Instant::now();
        let resp = fetch_season_episodes(&state, 9, 1).await.unwrap();
        let elapsed = started.elapsed();
        if std::env::var_os("VELVET_PERF_GATES").is_some() {
            assert!(
                elapsed < std::time::Duration::from_secs(1),
                "1,500-episode season took {elapsed:?}"
            );
        }
        assert_eq!(resp.episodes.len(), 1500);
        assert!(
            resp.episodes.iter().all(|ep| ep.still_path.is_some()),
            "every episode gets a still URL"
        );
        let expected = format!(
            "/api/v1/artwork/landscape/{}.webp",
            velvet_artwork::sha256_hex(format!("{TMDB_IMG}/w780/still-1500.jpg").as_bytes())
        );
        assert_eq!(
            resp.episodes[1499].still_path.as_deref(),
            Some(expected.as_str())
        );
        // Deferred (uncached) stills are registered for fetch-through.
        let pending = state.pending_artwork.lock().unwrap().len();
        assert_eq!(pending, 1500 - EAGER_STILL_LIMIT);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn title_watched_marks_finished_movies_and_caught_up_shows_only() {
        let (state, dir) = test_state("title-watched", None).await;
        let card = |id: &str, kind: MediaKind| {
            let mut item: MediaItem = serde_json::from_value(serde_json::json!({
                "id": id, "ids": {}, "kind": kind, "title": id, "year": null,
                "premiered": null, "overview": "", "rating": null, "mdblist_score": null,
                "runtime_mins": null, "certification": null, "director": null, "genres": [],
                "poster_path": null, "landscape_path": null, "backdrop_path": null,
                "clearlogo_path": null, "trailer_youtube_key": null,
                "palette": velvet_proto::AdaptivePalette::default(),
                "progress": null,
            }))
            .unwrap();
            item.kind = kind;
            item
        };
        let movie = |id: &str, percent: f32| WatchProgress {
            media_id: id.into(),
            kind: MediaKind::Movie,
            title: id.into(),
            season: None,
            episode: None,
            position_secs: 60.0,
            duration_secs: Some(6000.0),
            percent,
            watched: false,
            last_played: Utc::now(),
        };
        for row in [
            movie("movie:1", 99.0),
            movie("movie:2", 40.0),
            progress_at(1, 1, true, 100.0),
            // An anime finale stopped at 89% is finished (anime threshold 88%),
            // even when the card is a `series:` spelling.
            progress_at(1, 2, false, 89.0),
        ] {
            state.db.upsert_watch_progress(&row).await.unwrap();
        }
        let stamp = |state: &BrainState| {
            let mut items = vec![
                card("movie:1", MediaKind::Movie),
                card("movie:2", MediaKind::Movie),
                card("anime:9", MediaKind::Anime),
                card("movie:3", MediaKind::Movie),
                card("series:9", MediaKind::Series),
            ];
            futures::executor::block_on(state.db.attach_latest_progress(&mut items)).unwrap();
            stamp_title_watched(state, &mut items);
            items.iter().map(|i| i.watched).collect::<Vec<_>>()
        };
        let ledger = |episodes: AirEpisodes| {
            Arc::new(AirLedger {
                seasons: vec![1],
                loaded: vec![(1, episodes)],
                live: false,
                built_at: Utc::now(),
                sources: BTreeMap::new(),
            })
        };
        let aired = |e: u16| (e, Some("2020-01-01".to_string()));

        // No air ledger yet: a watched episode never claims the whole show.
        assert_eq!(stamp(&state), [true, false, false, false, false]);

        state.update_air_ledgers(|l| {
            l.insert(
                9,
                ledger(vec![aired(1), aired(2), (3, Some("2999-01-01".into()))]),
            );
        });
        assert_eq!(stamp(&state), [true, false, true, false, true], "caught up");

        // A newer watched special never un-marks a caught-up show.
        state
            .db
            .upsert_watch_progress(&progress_at(0, 1, true, 100.0))
            .await
            .unwrap();
        assert_eq!(stamp(&state), [true, false, true, false, true], "special");

        state.update_air_ledgers(|l| {
            l.insert(9, ledger(vec![aired(1), aired(2), aired(3)]));
        });
        assert_eq!(
            stamp(&state),
            [true, false, false, false, false],
            "E3 aired"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn warm_feed_page_is_served_from_cache_with_fresh_batched_progress() {
        let (state, dir) = test_state("feed-cache", None).await;
        let make = |id: &str, kind: MediaKind| MediaItem {
            id: id.into(),
            ids: Default::default(),
            kind,
            title: id.into(),
            year: None,
            premiered: None,
            overview: String::new(),
            rating: None,
            rating_source: None,
            mdblist_score: None,
            runtime_mins: None,
            certification: None,
            director: None,
            genres: Vec::new(),
            poster_path: None,
            landscape_path: None,
            backdrop_path: None,
            clearlogo_path: None,
            trailer_youtube_key: None,
            original_language: None,
            palette: Default::default(),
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
        };
        let page = CachedFeedPage {
            has_more: true,
            items: vec![
                make("movie:1", MediaKind::Movie),
                make("anime:9", MediaKind::Anime),
            ],
        };
        state
            .db
            .kv_set(
                &format!("{FEED_PAGE_CACHE_VERSION}:trending_anime:1"),
                &serde_json::to_string(&page).unwrap(),
            )
            .await
            .unwrap();
        state
            .db
            .upsert_watch_progress(&progress_at(1, 3, false, 40.0))
            .await
            .unwrap();

        // No catalog plugins are loaded: a live fetch would error, so this is a cache hit.
        let started = std::time::Instant::now();
        let resp = fetch_feed_page(&state, "trending_anime", 1).await.unwrap();
        if std::env::var_os("VELVET_PERF_GATES").is_some() {
            assert!(started.elapsed() < std::time::Duration::from_millis(200));
        }
        assert!(resp.has_more);
        assert_eq!(resp.items.len(), 2);
        assert!(resp.items[0].progress.is_none());
        assert_eq!(
            resp.items[1].progress.as_ref().and_then(|p| p.episode),
            Some(3)
        );
        let other = velvet_db::viewer::scope(
            "profile:other".into(),
            fetch_feed_page(&state, "trending_anime", 1),
        )
        .await
        .unwrap();
        assert_eq!(other.items.len(), resp.items.len());
        assert!(other.items.iter().all(|item| item.progress.is_none()));
        assert!(fetch_feed_page(&state, "trending_movies", 1).await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cached_anime_shelves_keep_tmdb_scores_and_overlay_the_crosswalk_on_read() {
        use velvet_proto::RatingSource;
        let (state, dir) = test_state("xwalk-shelf", None).await;
        let card: MediaItem = serde_json::from_value(serde_json::json!({
            "id": "anime:777", "ids": {"tmdb": 777, "imdb": null, "trakt": null}, "kind": "anime",
            "title": "Uncrosswalked", "year": 2024, "premiered": null, "overview": "", "rating": 7.9,
            "rating_source": "tmdb", "mdblist_score": null, "runtime_mins": 24, "certification": null,
            "director": null, "genres": ["Animation"], "poster_path": null, "landscape_path": null,
            "backdrop_path": null, "clearlogo_path": null, "trailer_youtube_key": null,
            "palette": {"focus_rgb": [1, 2, 3], "ambient_rgb": [1, 2, 3], "on_focus_rgb": [1, 2, 3]},
            "progress": null
        }))
        .unwrap();
        // The build path (what reaches the 12 h cache and the catalog) never blanks the score.
        let mut built = vec![card.clone()];
        crate::anime_enrich::unify_anime_cards_for_cache(&state, &mut built, Some(&state)).await;
        assert_eq!(
            (built[0].rating, built[0].rating_source),
            (Some(7.9), Some(RatingSource::Tmdb))
        );

        let key = format!("{FEED_PAGE_CACHE_VERSION}:trending_anime:1");
        let page = CachedFeedPage {
            has_more: false,
            items: built,
        };
        state
            .db
            .kv_set(&key, &serde_json::to_string(&page).unwrap())
            .await
            .unwrap();

        // Read path, crosswalk undecided: pending (no score yet).
        let pending = fetch_feed_page(&state, "trending_anime", 1).await.unwrap();
        assert_eq!(
            (pending.items[0].rating, pending.items[0].rating_source),
            (None, Some(RatingSource::Anilist))
        );
        // ...while the cached copy still holds TMDb's number.
        let cached: CachedFeedPage =
            serde_json::from_str(&state.db.kv_get(&key).await.unwrap().unwrap()).unwrap();
        assert_eq!(cached.items[0].rating, Some(7.9));

        // AniList confirmed no match: the TMDb score is the one to show.
        state
            .db
            .kv_set("anime:xwalk:tmdb:777", "none")
            .await
            .unwrap();
        let missed = fetch_feed_page(&state, "trending_anime", 1).await.unwrap();
        assert_eq!(
            (missed.items[0].rating, missed.items[0].rating_source),
            (Some(7.9), Some(RatingSource::Tmdb))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn feed_items_are_deduped_by_id() {
        let make = |id: &str| MediaItem {
            id: id.into(),
            ids: Default::default(),
            kind: MediaKind::Movie,
            title: id.into(),
            year: None,
            premiered: None,
            overview: String::new(),
            rating: None,
            rating_source: None,
            mdblist_score: None,
            runtime_mins: None,
            certification: None,
            director: None,
            genres: Vec::new(),
            poster_path: None,
            landscape_path: None,
            backdrop_path: None,
            clearlogo_path: None,
            trailer_youtube_key: None,
            original_language: None,
            palette: Default::default(),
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
        };
        let out = dedupe_by_id(vec![make("movie:1"), make("movie:2"), make("movie:1")]);
        let ids: Vec<&str> = out.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["movie:1", "movie:2"]);
    }

    #[tokio::test]
    async fn history_feeds_bypass_brain_kv_and_memory_cache_and_paginate() {
        use chrono::TimeZone;

        assert_eq!(
            feed_meta("history_movies"),
            ("History".into(), "movies".into())
        );
        assert_eq!(feed_meta("history_tv"), ("History".into(), "tv".into()));
        assert_eq!(
            feed_meta("history_anime"),
            ("History".into(), "anime".into())
        );

        let (state, dir) = test_state("history-feeds", None).await;

        // Pre-seed a bogus cached page in both brain_kv and memory memo to prove history bypasses both.
        let bogus_key = format!("{FEED_PAGE_CACHE_VERSION}:history_movies:1");
        let bogus = CachedFeedPage {
            has_more: false,
            items: vec![MediaItem {
                id: "movie:999999".into(),
                ids: Default::default(),
                kind: MediaKind::Movie,
                title: "Stale Cache".into(),
                year: None,
                premiered: None,
                overview: String::new(),
                rating: None,
                rating_source: None,
                mdblist_score: None,
                runtime_mins: None,
                certification: None,
                director: None,
                original_language: None,
                genres: Vec::new(),
                poster_path: None,
                landscape_path: None,
                backdrop_path: None,
                clearlogo_path: None,
                trailer_youtube_key: None,
                palette: Default::default(),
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
            }],
        };
        state
            .db
            .kv_set(&bogus_key, &serde_json::to_string(&bogus).unwrap())
            .await
            .unwrap();
        state.remember_feed_page(&bogus_key, Arc::new(bogus), Utc::now());

        // Seed 32 qualifying movies + 1 TV show + 1 anime show.
        let mut batch = Vec::new();
        for i in 1..=32u32 {
            let day = (i % 28) + 1;
            let hour = i / 28;
            batch.push(WatchProgress {
                media_id: format!("movie:{i}"),
                kind: MediaKind::Movie,
                title: format!("Film {i}"),
                season: None,
                episode: None,
                position_secs: 3000.0,
                duration_secs: Some(6000.0),
                percent: 50.0,
                watched: false,
                last_played: Utc.with_ymd_and_hms(2026, 10, day, hour, 0, 0).unwrap(),
            });
        }
        batch.push(WatchProgress {
            media_id: "series:501".into(),
            kind: MediaKind::Series,
            title: "Live Show".into(),
            season: Some(1),
            episode: Some(2),
            position_secs: 600.0,
            duration_secs: Some(2400.0),
            percent: 25.0,
            watched: false,
            last_played: Utc.with_ymd_and_hms(2026, 10, 15, 12, 0, 0).unwrap(),
        });
        batch.push(WatchProgress {
            media_id: "anime:601".into(),
            kind: MediaKind::Anime,
            title: "Anime Show".into(),
            season: Some(1),
            episode: Some(4),
            position_secs: 1300.0,
            duration_secs: Some(1440.0),
            percent: 90.0,
            watched: true,
            last_played: Utc.with_ymd_and_hms(2026, 10, 16, 12, 0, 0).unwrap(),
        });
        state.db.upsert_watch_progress_batch(&batch).await.unwrap();

        let page1 = fetch_feed_page(&state, "history_movies", 1).await.unwrap();
        assert_eq!(page1.title, "History");
        assert_eq!(page1.section, "movies");
        assert_eq!(page1.items.len(), 30);
        assert!(page1.has_more);
        assert!(!page1.items.iter().any(|i| i.id == "movie:999999"));

        let page2 = fetch_feed_page(&state, "history_movies", 2).await.unwrap();
        assert_eq!(page2.items.len(), 2);
        assert!(!page2.has_more);

        let tv = fetch_feed_page(&state, "history_tv", 1).await.unwrap();
        assert_eq!(tv.title, "History");
        assert_eq!(tv.section, "tv");
        assert_eq!(tv.items.len(), 1);
        assert_eq!(tv.items[0].id, "series:501");

        let anime = fetch_feed_page(&state, "history_anime", 1).await.unwrap();
        assert_eq!(anime.title, "History");
        assert_eq!(anime.section, "anime");
        assert_eq!(anime.items.len(), 1);
        assert_eq!(anime.items[0].id, "anime:601");

        // Verify history_tv and history_anime were never written to brain_kv or feed_pages memo.
        for key in [
            format!("{FEED_PAGE_CACHE_VERSION}:history_tv:1"),
            format!("{FEED_PAGE_CACHE_VERSION}:history_anime:1"),
            format!("{FEED_PAGE_CACHE_VERSION}:history_movies:2"),
        ] {
            assert!(
                state.db.kv_get(&key).await.unwrap().is_none(),
                "{key} must not be cached in brain_kv"
            );
            assert!(
                state.cached_feed_page(&key).is_none(),
                "{key} must not be memoized"
            );
        }

        // Remove immediately reflects on live history_tv fetch.
        let removed = state.remove_history("series:501").await.unwrap();
        let tv_after = fetch_feed_page(&state, "history_tv", 1).await.unwrap();
        assert!(tv_after.items.is_empty());

        // Restore immediately brings it back.
        state
            .restore_history(&removed.removal_id)
            .await
            .unwrap()
            .unwrap();
        let tv_restored = fetch_feed_page(&state, "history_tv", 1).await.unwrap();
        assert_eq!(tv_restored.items.len(), 1);
        assert_eq!(tv_restored.items[0].id, "series:501");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn fetch_series_detail_attaches_progress_and_stamps_watched() {
        let (state, dir) = test_state("detail-watched", Some("test-key")).await;
        let show_item: MediaItem = serde_json::from_value(serde_json::json!({
            "id": "series:9",
            "ids": {"tmdb": 9},
            "kind": "series",
            "title": "Test Show",
            "year": 2020,
            "premiered": "2020-01-01",
            "overview": "",
            "rating": null,
            "mdblist_score": null,
            "runtime_mins": 45,
            "certification": null,
            "director": null,
            "genres": [],
            "poster_path": null,
            "landscape_path": null,
            "backdrop_path": null,
            "clearlogo_path": null,
            "trailer_youtube_key": null,
            "palette": velvet_proto::AdaptivePalette::default(),
            "progress": null,
        }))
        .unwrap();
        state.db.upsert_catalog_item(&show_item).await.unwrap();
        let show_json = serde_json::json!({
            "id": 9,
            "name": "Test Show",
            "overview": "",
            "first_air_date": "2020-01-01",
            "status": "Ended",
            "in_production": false,
            "seasons": [{
                "season_number": 1,
                "name": "Season 1",
                "air_date": "2020-01-01",
                "episode_count": 2
            }]
        });
        let season_json = serde_json::json!({
            "name": "Season 1",
            "air_date": "2020-01-01",
            "episodes": [
                {"season_number": 1, "episode_number": 1, "name": "Ep 1", "air_date": "2020-01-01"},
                {"season_number": 1, "episode_number": 2, "name": "Ep 2", "air_date": "2020-01-08"}
            ]
        });
        state
            .db
            .kv_set("tmdb:tv:9", &show_json.to_string())
            .await
            .unwrap();
        state
            .db
            .kv_set("tmdb:tv:9:s:1", &season_json.to_string())
            .await
            .unwrap();

        // Only ep 1 watched: item.progress is attached and item.watched is false.
        state
            .db
            .upsert_watch_progress(&progress_at(1, 1, true, 100.0))
            .await
            .unwrap();
        let partial = fetch_series_detail(&state, 9).await.unwrap();
        assert!(partial.item.progress.is_some());
        assert!(!partial.item.watched);

        // Finale ep 2 watched too: item.progress is attached and item.watched is true.
        state
            .db
            .upsert_watch_progress(&progress_at(1, 2, true, 100.0))
            .await
            .unwrap();
        let caught_up = fetch_series_detail(&state, 9).await.unwrap();
        assert!(caught_up.item.progress.is_some());
        assert!(caught_up.item.watched);

        let _ = std::fs::remove_dir_all(dir);
    }
}
