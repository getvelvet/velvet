use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use futures::StreamExt;
use serde::Deserialize;
use velvet_db::{KvFreshness, normalize_watched};
use velvet_artwork::ArtworkVariant;
use velvet_proto::{
    DiscoveryCatalog, DiscoveryCategory, EpisodeItem, FeedPageResponse, MediaItem, MediaKind,
    NextUpEpisode, SeasonEpisodesResponse, SeasonSummary, SeriesDetailResponse, WatchProgress,
};

use crate::BrainState;

const TMDB_API: &str = "https://api.themoviedb.org/3";
const TMDB_IMG: &str = "https://image.tmdb.org/t/p";

/// TTL for TMDb show/season JSON that may still change (airing shows,
/// seasons with recent or unannounced air dates).
const TMDB_TTL_LIVE_SECS: u64 = 12 * 3600;
/// TTL for ended shows and seasons that finished airing long ago.
const TMDB_TTL_SETTLED_SECS: u64 = 30 * 24 * 3600;
/// Concurrent episode-still downloads when a season is opened cold.
const STILL_CONCURRENCY: usize = 8;

#[derive(Debug, Deserialize)]
struct TmdbShowSummary {
    #[serde(default)]
    seasons: Vec<TmdbSeasonEntry>,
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
struct TmdbSeasonDetail {
    name: Option<String>,
    #[serde(default)]
    episodes: Vec<TmdbEpisodeEntry>,
}

#[derive(Debug, Deserialize)]
struct TmdbEpisodeEntry {
    season_number: Option<u16>,
    episode_number: u16,
    name: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    runtime: Option<u16>,
    vote_average: Option<f32>,
    still_path: Option<String>,
}

pub fn discovery_catalog() -> DiscoveryCatalog {
    let cats = vec![
        // Movies — Curated Lists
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
        // TV Shows — Curated Lists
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
        // Anime — Curated Lists & Genres
        cat("trending_anime", "Trending Anime", "list", "anime"),
        cat("popular_anime", "All-Time Popular", "list", "anime"),
        cat("genre:anime:10759", "Shonen & Action", "genre", "anime"),
        cat("genre:anime:10765", "Sci-Fi & Fantasy", "genre", "anime"),
        cat("genre:anime:9648", "Mystery & Thriller", "genre", "anime"),
        cat("genre:anime:35", "Comedy & Slice of Life", "genre", "anime"),
        cat("genre:anime:18", "Drama", "genre", "anime"),
    ];
    DiscoveryCatalog { categories: cats }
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
    for c in discovery_catalog().categories {
        if c.id == feed {
            return (c.label, c.section);
        }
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

pub async fn fetch_feed_page(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
) -> Result<FeedPageResponse> {
    let page = page.max(1);
    let (title, section) = feed_meta(feed);
    let is_boxoffice = feed.eq_ignore_ascii_case("boxoffice_movies");
    // Box office is a single top-10 list: later pages would repeat page 1.
    if is_boxoffice && page > 1 {
        return Ok(FeedPageResponse {
            feed: feed.into(),
            title,
            section,
            page,
            has_more: false,
            items: Vec::new(),
        });
    }
    let raw_items = state.plugins.fetch_feed(feed, page).await?;
    let has_more = raw_items.len() >= 15 && !is_boxoffice;
    let raw_items = dedupe_by_id(raw_items);
    let raw_items = fill_missing_art(state, raw_items).await;
    let mut items = state.materialize_catalog_items(raw_items).await;
    let _ = state.db.upsert_catalog_items(&items).await;

    for item in &mut items {
        if let Ok(Some(p)) = state.db.latest_media_progress(&item.id, item.kind).await {
            item.progress = Some(p);
        }
    }

    Ok(FeedPageResponse {
        feed: feed.into(),
        title,
        section,
        page,
        has_more,
        items,
    })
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
            Ok(Some(cached)) if cached.poster_path.is_some() && cached.backdrop_path.is_some() => {
                Some(cached)
            }
            _ => state
                .hydrate_media_item(&item.id, item.kind, item.ids.tmdb)
                .await,
        };
        if let Some(source) = source {
            item.poster_path = item.poster_path.or(source.poster_path);
            item.backdrop_path = item.backdrop_path.or(source.backdrop_path);
            item.landscape_path = item.landscape_path.or(source.landscape_path);
            item.clearlogo_path = item.clearlogo_path.or(source.clearlogo_path);
            if item.ids.imdb.is_none() {
                item.ids.imdb = source.ids.imdb;
            }
        }
        item
    }))
    .buffered(6)
    .collect()
    .await
}

pub async fn fetch_series_detail(
    state: &Arc<BrainState>,
    tmdb_id: u64,
) -> Result<SeriesDetailResponse> {
    let api_key = state
        .secrets
        .tmdb_api_key
        .as_deref()
        .ok_or_else(|| anyhow!("TMDb API key is required for series seasons"))?;

    // 1. Hydrate show metadata (with IMDb ID, clearlogo, trailer) if needed
    let item = load_or_fetch_show_item(state, tmdb_id).await?;

    // 2. Fetch TMDb show summary (seasons list), cached in brain_kv
    let show_raw = fetch_tmdb_cached(
        state,
        &format!("tmdb:tv:{tmdb_id}"),
        &format!("{TMDB_API}/tv/{tmdb_id}?api_key={api_key}&language=en-US"),
        show_ttl_secs,
    )
    .await?;
    let show: TmdbShowSummary =
        serde_json::from_str(&show_raw).context("failed to parse TMDb show seasons JSON")?;

    // 3. Load all per-episode progress rows (anime finishes at 88%).
    let all_progress = series_progress(state, tmdb_id, Some(item.kind)).await?;

    // 4. Build SeasonSummary list (prefer seasons >= 1 first, put Specials/Season 0 last if present)
    let mut raw_seasons: Vec<TmdbSeasonEntry> = show
        .seasons
        .into_iter()
        .filter(|s| s.episode_count.unwrap_or(0) > 0 && s.season_number >= 0)
        .collect();
    raw_seasons.sort_by_key(|s| {
        if s.season_number == 0 {
            u16::MAX
        } else {
            s.season_number as u16
        }
    });

    let mut seasons = Vec::with_capacity(raw_seasons.len());
    for s in raw_seasons {
        let snum = s.season_number as u16;
        let watched_count = all_progress
            .iter()
            .filter(|p| p.season == Some(snum) && p.watched)
            .count() as u16;
        let in_progress_episode = all_progress
            .iter()
            .filter(|p| p.season == Some(snum) && !p.watched && p.percent > 1.0 && p.percent < 95.0)
            .max_by_key(|p| p.last_played)
            .and_then(|p| p.episode);
        let poster_path = match s.poster_path.as_deref() {
            Some(p) if !p.is_empty() => {
                let url = format!("{TMDB_IMG}/w500{p}");
                state
                    .cache_remote_artwork_path(ArtworkVariant::Poster, &url)
                    .await
            }
            _ => item.poster_path.clone(),
        };
        seasons.push(SeasonSummary {
            season_number: snum,
            name: s
                .name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| {
                    if snum == 0 {
                        "Specials".into()
                    } else {
                        format!("Season {snum}")
                    }
                }),
            overview: s.overview.unwrap_or_default(),
            air_date: s.air_date.filter(|d| !d.trim().is_empty()),
            episode_count: s.episode_count.unwrap_or(0),
            poster_path,
            watched_count,
            in_progress_episode,
        });
    }

    // 5. Pick active season: most recently played season (in-progress or watched), else Season 1
    let active_season = all_progress
        .iter()
        .filter(|p| p.season.is_some_and(|s| s > 0))
        .max_by_key(|p| p.last_played)
        .and_then(|p| p.season)
        .filter(|s| seasons.iter().any(|x| x.season_number == *s))
        .or_else(|| {
            seasons
                .iter()
                .find(|s| s.season_number >= 1)
                .or_else(|| seasons.first())
                .map(|s| s.season_number)
        })
        .unwrap_or(1);

    // 6. Load episodes for the active season
    let season_resp = fetch_season_episodes(state, tmdb_id, active_season).await?;
    // When the active season is finished, Next Up moves to S(n+1): load its
    // real episode titles (cached JSON only, no still downloads).
    let next_season_episodes = match next_season_needed(&season_resp.episodes, &all_progress, &seasons) {
        Some(next) => load_season_detail(state, api_key, tmdb_id, next)
            .await
            .map(|detail| bare_episodes(detail, next, &all_progress))
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let next_up = compute_next_up(
        &season_resp.episodes,
        &all_progress,
        &seasons,
        &next_season_episodes,
    );

    Ok(SeriesDetailResponse {
        item,
        seasons,
        active_season,
        episodes: season_resp.episodes,
        next_up,
    })
}

pub async fn fetch_season_episodes(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    season: u16,
) -> Result<SeasonEpisodesResponse> {
    let api_key = state
        .secrets
        .tmdb_api_key
        .as_deref()
        .ok_or_else(|| anyhow!("TMDb API key is required for season episodes"))?;

    let detail = load_season_detail(state, api_key, tmdb_id, season).await?;

    let kind_hint = show_kind_hint(state, tmdb_id).await;
    let all_progress = series_progress(state, tmdb_id, kind_hint).await?;
    let mut progress_map: HashMap<(u16, u16), WatchProgress> = HashMap::new();
    for p in all_progress {
        if let (Some(s), Some(e)) = (p.season, p.episode) {
            progress_map.insert((s, e), p);
        }
    }

    // Download stills concurrently (bounded): a 60-episode season used to take
    // ~12s cold when fetched one after another.
    let still_sources: Vec<(usize, Option<String>)> = detail
        .episodes
        .iter()
        .enumerate()
        .map(|(idx, ep)| (idx, ep.still_path.clone()))
        .collect();
    let mut stills: Vec<(usize, Option<String>)> = futures::stream::iter(
        still_sources.into_iter().map(|(idx, still)| {
            async move {
                let path = match still.as_deref() {
                    Some(p) if !p.is_empty() => {
                        let url = format!("{TMDB_IMG}/w780{p}");
                        state
                            .cache_remote_artwork_path(ArtworkVariant::Landscape, &url)
                            .await
                    }
                    _ => None,
                };
                (idx, path)
            }
        }),
    )
    .buffer_unordered(STILL_CONCURRENCY)
    .collect()
    .await;
    stills.sort_by_key(|(idx, _)| *idx);
    let mut stills = stills.into_iter().map(|(_, path)| path);

    let mut episodes = Vec::with_capacity(detail.episodes.len());
    for ep in detail.episodes {
        let snum = ep.season_number.unwrap_or(season);
        let still_path = stills.next().flatten();
        let progress = progress_map.remove(&(snum, ep.episode_number));
        episodes.push(EpisodeItem {
            season: snum,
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
        });
    }

    Ok(SeasonEpisodesResponse {
        media_id: format!("series:{tmdb_id}"),
        tmdb_id,
        season,
        name: detail
            .name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| format!("Season {season}")),
        episodes,
    })
}

/// When the active season has been watched through (Next Up steps 1-2 find
/// nothing), the next regular season to advance into.
fn next_season_needed(
    active_episodes: &[EpisodeItem],
    all_progress: &[WatchProgress],
    seasons: &[SeasonSummary],
) -> Option<u16> {
    let in_progress = active_episodes.iter().any(|ep| {
        ep.progress
            .as_ref()
            .is_some_and(|p| !p.watched && p.percent > 1.0 && p.percent < 95.0)
    });
    if in_progress {
        return None;
    }
    let highest_watched = highest_watched_episode(active_episodes);
    let has_unwatched_after = active_episodes
        .iter()
        .any(|ep| ep.episode > highest_watched && !ep.progress.as_ref().is_some_and(|p| p.watched));
    if has_unwatched_after {
        return None;
    }
    let last_s = active_episodes.first().map(|e| e.season)?;
    if !all_progress.iter().any(|p| p.season == Some(last_s) && p.watched) {
        return None;
    }
    seasons
        .iter()
        .find(|s| s.season_number == last_s + 1)
        .map(|s| s.season_number)
}

fn highest_watched_episode(episodes: &[EpisodeItem]) -> u16 {
    episodes
        .iter()
        .filter(|ep| ep.progress.as_ref().is_some_and(|p| p.watched))
        .map(|ep| ep.episode)
        .max()
        .unwrap_or(0)
}

/// Episode list without stills (used for the S(n+1) Next Up lookup).
fn bare_episodes(
    detail: TmdbSeasonDetail,
    season: u16,
    all_progress: &[WatchProgress],
) -> Vec<EpisodeItem> {
    detail
        .episodes
        .into_iter()
        .map(|ep| {
            let snum = ep.season_number.unwrap_or(season);
            EpisodeItem {
                season: snum,
                episode: ep.episode_number,
                title: ep
                    .name
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| format!("Episode {}", ep.episode_number)),
                overview: ep.overview.unwrap_or_default(),
                air_date: ep.air_date.filter(|d| !d.trim().is_empty()),
                runtime_mins: ep.runtime,
                rating: ep.vote_average.filter(|r| *r > 0.05),
                still_path: None,
                progress: all_progress
                    .iter()
                    .find(|p| p.season == Some(snum) && p.episode == Some(ep.episode_number))
                    .cloned(),
            }
        })
        .collect()
}

fn compute_next_up(
    active_episodes: &[EpisodeItem],
    all_progress: &[WatchProgress],
    seasons: &[SeasonSummary],
    next_season_episodes: &[EpisodeItem],
) -> Option<NextUpEpisode> {
    // 1. If an episode in the active season is currently in progress, resume it.
    if let Some(ep) = active_episodes.iter().find(|ep| {
        ep.progress
            .as_ref()
            .is_some_and(|p| !p.watched && p.percent > 1.0 && p.percent < 95.0)
    }) {
        let secs = ep.progress.as_ref().map(|p| p.position_secs).unwrap_or(0.0);
        return Some(NextUpEpisode {
            season: ep.season,
            episode: ep.episode,
            title: ep.title.clone(),
            resume_secs: secs,
            is_resume: true,
        });
    }

    // 2. Otherwise find the first unwatched episode after the highest watched episode in active season.
    let highest_watched = highest_watched_episode(active_episodes);
    if let Some(next) = active_episodes
        .iter()
        .find(|ep| ep.episode > highest_watched && !ep.progress.as_ref().is_some_and(|p| p.watched))
    {
        return Some(NextUpEpisode {
            season: next.season,
            episode: next.episode,
            title: next.title.clone(),
            resume_secs: 0.0,
            is_resume: false,
        });
    }

    // 3. The active season is done: advance into S(n+1) using its real
    //    episode titles and carrying over any resume point.
    if let Some(next_season) = next_season_needed(active_episodes, all_progress, seasons) {
        let pick = next_season_episodes
            .iter()
            .filter(|ep| ep.season == next_season)
            .find(|ep| !ep.progress.as_ref().is_some_and(|p| p.watched))
            .or_else(|| next_season_episodes.iter().find(|ep| ep.season == next_season));
        if let Some(ep) = pick {
            let resume = ep
                .progress
                .as_ref()
                .filter(|p| !p.watched && p.percent > 1.0)
                .map(|p| p.position_secs);
            return Some(NextUpEpisode {
                season: ep.season,
                episode: ep.episode,
                title: ep.title.clone(),
                resume_secs: resume.unwrap_or(0.0),
                is_resume: resume.is_some(),
            });
        }
        // Season metadata unavailable: fall back to progress or a generic title.
        let progress = all_progress
            .iter()
            .find(|p| p.season == Some(next_season) && p.episode == Some(1));
        let resume = progress
            .filter(|p| !p.watched && p.percent > 1.0)
            .map(|p| p.position_secs);
        return Some(NextUpEpisode {
            season: next_season,
            episode: 1,
            title: "Episode 1".into(),
            resume_secs: resume.unwrap_or(0.0),
            is_resume: resume.is_some(),
        });
    }

    // 4. Default to the first episode in the active season.
    active_episodes.first().map(|ep| NextUpEpisode {
        season: ep.season,
        episode: ep.episode,
        title: ep.title.clone(),
        resume_secs: 0.0,
        is_resume: false,
    })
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

async fn series_progress(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    kind_hint: Option<MediaKind>,
) -> Result<Vec<WatchProgress>> {
    let mut rows = state.db.series_watch_progress(tmdb_id).await?;
    for row in &mut rows {
        normalize_watched(row, kind_hint);
    }
    Ok(rows)
}

async fn load_season_detail(
    state: &Arc<BrainState>,
    api_key: &str,
    tmdb_id: u64,
    season: u16,
) -> Result<TmdbSeasonDetail> {
    let raw = fetch_tmdb_cached(
        state,
        &format!("tmdb:tv:{tmdb_id}:s:{season}"),
        &format!("{TMDB_API}/tv/{tmdb_id}/season/{season}?api_key={api_key}&language=en-US"),
        season_ttl_secs,
    )
    .await?;
    serde_json::from_str(&raw).context("failed to parse TMDb season JSON")
}

/// Shows still airing / in production refresh every 12h; ended shows 30d.
fn show_ttl_secs(raw: &str) -> u64 {
    let status: TmdbShowStatus = serde_json::from_str(raw).unwrap_or_default();
    let ended = matches!(status.status.as_deref(), Some("Ended" | "Canceled"))
        && status.in_production != Some(true)
        && status.next_episode_to_air.as_ref().is_none_or(|v| v.is_null());
    if ended { TMDB_TTL_SETTLED_SECS } else { TMDB_TTL_LIVE_SECS }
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
    if dates.episodes.is_empty() || recent(&dates.air_date) || dates.episodes.iter().any(|e| recent(&e.air_date)) {
        TMDB_TTL_LIVE_SECS
    } else {
        TMDB_TTL_SETTLED_SECS
    }
}

/// TMDb JSON cached in `brain_kv` with a payload-dependent TTL. Serves the
/// stale copy when TMDb is unreachable or errors.
async fn fetch_tmdb_cached(
    state: &Arc<BrainState>,
    kv_key: &str,
    url: &str,
    ttl_for: fn(&str) -> u64,
) -> Result<String> {
    let mut stale = None;
    match state.db.kv_get_fresh(kv_key, TMDB_TTL_LIVE_SECS).await {
        Ok(KvFreshness::Fresh(cached)) if !cached.is_empty() => return Ok(cached),
        Ok(KvFreshness::Fresh(cached)) | Ok(KvFreshness::Stale(cached)) if !cached.is_empty() => {
            let ttl = ttl_for(&cached);
            if ttl > TMDB_TTL_LIVE_SECS {
                if let Ok(KvFreshness::Fresh(_)) = state.db.kv_get_fresh(kv_key, ttl).await {
                    return Ok(cached);
                }
            }
            stale = Some(cached);
        }
        _ => {}
    }
    match fetch_tmdb_live(state, url).await {
        Ok(body) => {
            let _ = state.db.kv_set(kv_key, &body).await;
            Ok(body)
        }
        Err(err) => match stale {
            Some(cached) => {
                tracing::warn!(key = kv_key, error = %err, "TMDb refresh failed; serving stale cache");
                Ok(cached)
            }
            None => Err(err),
        },
    }
}

async fn fetch_tmdb_live(state: &Arc<BrainState>, url: &str) -> Result<String> {
    let response = state
        .http
        .get(url)
        .send()
        .await
        .map_err(|err| anyhow!("failed to query TMDb series endpoint: {}", err.without_url()))?;
    if !response.status().is_success() {
        return Err(anyhow!("TMDb returned HTTP {}", response.status()));
    }
    response
        .text()
        .await
        .map_err(|err| anyhow!("failed to read TMDb series response: {}", err.without_url()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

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
        let eps = vec![ep(1, 1, true, 100.0, 2400.0), ep(1, 2, false, 45.0, 1080.0), ep(1, 3, false, 0.0, 0.0)];
        let next = compute_next_up(&eps, &[], &seasons, &[]).unwrap();
        assert_eq!((next.season, next.episode, next.is_resume), (1, 2, true));

        // Watched 1 & 2 -> Next Up is episode 3
        let eps2 = vec![ep(1, 1, true, 100.0, 2400.0), ep(1, 2, true, 100.0, 2400.0), ep(1, 3, false, 0.0, 0.0)];
        let next2 = compute_next_up(&eps2, &[], &seasons, &[]).unwrap();
        assert_eq!((next2.season, next2.episode, next2.is_resume), (1, 3, false));
    }

    #[test]
    fn discovery_catalog_covers_movies_tv_anime_genres_and_lists() {
        let cat = discovery_catalog();
        assert!(cat.categories.iter().any(|c| c.id == "genre:movie:53" && c.label == "Thriller"));
        assert!(cat.categories.iter().any(|c| c.id == "boxoffice_movies" && c.group == "list"));
        assert!(cat.categories.iter().any(|c| c.section == "tv" && c.group == "genre"));
        assert!(cat.categories.iter().any(|c| c.section == "anime"));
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
        let all_progress: Vec<WatchProgress> = s1.iter().filter_map(|e| e.progress.clone()).collect();
        assert_eq!(next_season_needed(&s1, &all_progress, &seasons), Some(2));

        let mut s2e1 = ep(2, 1, false, 40.0, 960.0);
        s2e1.title = "Last Chance for a Slow Dance".into();
        let s2 = vec![s2e1, ep(2, 2, false, 0.0, 0.0)];
        let mut progress = all_progress.clone();
        progress.push(s2[0].progress.clone().unwrap());
        let next = compute_next_up(&s1, &progress, &seasons, &s2).unwrap();
        assert_eq!((next.season, next.episode), (2, 1));
        assert_eq!(next.title, "Last Chance for a Slow Dance");
        assert!(next.is_resume);
        assert_eq!(next.resume_secs, 960.0);

        // A watched S2E1 (e.g. anime finished at 88%) advances to S2E2.
        let s2_watched = vec![ep(2, 1, true, 88.6, 1270.0), ep(2, 2, false, 0.0, 0.0)];
        let next = compute_next_up(&s1, &all_progress, &seasons, &s2_watched).unwrap();
        assert_eq!((next.season, next.episode, next.is_resume), (2, 2, false));

        // Metadata unavailable: still S2E1, never a fabricated "Season · Episode" title.
        let next = compute_next_up(&s1, &all_progress, &seasons, &[]).unwrap();
        assert_eq!((next.season, next.episode), (2, 1));
        assert_eq!(next.title, "Episode 1");
    }

    #[test]
    fn tmdb_cache_ttls_depend_on_airing_state() {
        assert_eq!(show_ttl_secs(r#"{"status":"Ended","in_production":false,"next_episode_to_air":null}"#), TMDB_TTL_SETTLED_SECS);
        assert_eq!(show_ttl_secs(r#"{"status":"Returning Series","in_production":true}"#), TMDB_TTL_LIVE_SECS);
        assert_eq!(show_ttl_secs("not json"), TMDB_TTL_LIVE_SECS);
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
        let old = r#"{"air_date":"2019-01-01","episodes":[{"air_date":"2019-01-01"},{"air_date":"2019-02-01"}]}"#;
        assert_eq!(season_ttl_at(old, today), TMDB_TTL_SETTLED_SECS);
        let airing = r#"{"air_date":"2026-11-22","episodes":[{"air_date":"2026-11-22"},{"air_date":""}]}"#;
        assert_eq!(season_ttl_at(airing, today), TMDB_TTL_LIVE_SECS);
        let blank = r#"{"air_date":"2019-01-01","episodes":[{"air_date":"2019-01-01"},{"air_date":null}]}"#;
        assert_eq!(season_ttl_at(blank, today), TMDB_TTL_LIVE_SECS);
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
            palette: Default::default(),
            progress: None,
        };
        let out = dedupe_by_id(vec![make("movie:1"), make("movie:2"), make("movie:1")]);
        let ids: Vec<&str> = out.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["movie:1", "movie:2"]);
    }
}
