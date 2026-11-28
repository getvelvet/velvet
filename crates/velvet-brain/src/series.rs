use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use velvet_artwork::ArtworkVariant;
use velvet_proto::{
    DiscoveryCatalog, DiscoveryCategory, EpisodeItem, FeedPageResponse, MediaItem, MediaKind,
    NextUpEpisode, SeasonEpisodesResponse, SeasonSummary, SeriesDetailResponse, WatchProgress,
};

use crate::BrainState;

const TMDB_API: &str = "https://api.themoviedb.org/3";
const TMDB_IMG: &str = "https://image.tmdb.org/t/p";

#[derive(Debug, Deserialize)]
struct TmdbShowSummary {
    name: Option<String>,
    #[serde(default)]
    seasons: Vec<TmdbSeasonEntry>,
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
    let raw_items = state.plugins.fetch_feed(feed, page).await?;
    let has_more = raw_items.len() >= 15 && !feed.eq_ignore_ascii_case("boxoffice_movies");
    let mut items = state.materialize_catalog_items(raw_items).await;
    let _ = state.db.upsert_catalog_items(&items).await;

    // Attach latest watch progress for each item
    for item in &mut items {
        if item.kind == MediaKind::Movie {
            if let Ok(Some(p)) = state.db.watch_progress(&item.id, None, None).await {
                item.progress = Some(p);
            }
        } else if let Some(tmdb_id) = item.ids.tmdb {
            if let Ok(eps) = state.db.series_watch_progress(tmdb_id).await {
                if let Some(latest) = eps.into_iter().max_by_key(|p| p.last_played) {
                    item.progress = Some(latest);
                }
            }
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
    )
    .await?;
    let show: TmdbShowSummary =
        serde_json::from_str(&show_raw).context("failed to parse TMDb show seasons JSON")?;

    // 3. Load all per-episode progress rows from Turso
    let all_progress = state.db.series_watch_progress(tmdb_id).await?;
    let mut progress_map: HashMap<(u16, u16), WatchProgress> = HashMap::new();
    for p in &all_progress {
        if let (Some(s), Some(e)) = (p.season, p.episode) {
            progress_map.insert((s, e), p.clone());
        }
    }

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
    let next_up = compute_next_up(&season_resp.episodes, &all_progress, &seasons);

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

    let raw = fetch_tmdb_cached(
        state,
        &format!("tmdb:tv:{tmdb_id}:s:{season}"),
        &format!("{TMDB_API}/tv/{tmdb_id}/season/{season}?api_key={api_key}&language=en-US"),
    )
    .await?;
    let detail: TmdbSeasonDetail =
        serde_json::from_str(&raw).context("failed to parse TMDb season JSON")?;

    let all_progress = state.db.series_watch_progress(tmdb_id).await?;
    let mut progress_map: HashMap<(u16, u16), WatchProgress> = HashMap::new();
    for p in all_progress {
        if let (Some(s), Some(e)) = (p.season, p.episode) {
            progress_map.insert((s, e), p);
        }
    }

    let mut episodes = Vec::with_capacity(detail.episodes.len());
    for ep in detail.episodes {
        let snum = ep.season_number.unwrap_or(season);
        let still_path = match ep.still_path.as_deref() {
            Some(p) if !p.is_empty() => {
                let url = format!("{TMDB_IMG}/w780{p}");
                state
                    .cache_remote_artwork_path(ArtworkVariant::Landscape, &url)
                    .await
            }
            _ => None,
        };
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

fn compute_next_up(
    active_episodes: &[EpisodeItem],
    all_progress: &[WatchProgress],
    seasons: &[SeasonSummary],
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
    let highest_watched = active_episodes
        .iter()
        .filter(|ep| ep.progress.as_ref().is_some_and(|p| p.watched))
        .map(|ep| ep.episode)
        .max()
        .unwrap_or(0);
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

    // 3. If the entire active season was watched and there's a next season, point to S(n+1)E1.
    if let Some(last_s) = active_episodes.first().map(|e| e.season) {
        if all_progress.iter().any(|p| p.season == Some(last_s) && p.watched) {
            if let Some(next_season) = seasons.iter().find(|s| s.season_number == last_s + 1) {
                return Some(NextUpEpisode {
                    season: next_season.season_number,
                    episode: 1,
                    title: format!("{} · Episode 1", next_season.name),
                    resume_secs: 0.0,
                    is_resume: false,
                });
            }
        }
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
    for candidate_id in [format!("series:{tmdb_id}"), format!("anime:{tmdb_id}")] {
        if let Ok(Some(item)) = state.db.get_catalog_item(&candidate_id).await {
            if item.ids.imdb.is_some() && item.poster_path.is_some() {
                return Ok(item);
            }
        }
    }
    let feed = format!("details:tv:{tmdb_id}");
    if let Ok(mut items) = state.plugins.fetch_feed(&feed, 1).await {
        if let Some(item) = items.drain(..).next() {
            let mut materialized = state.materialize_catalog_items(vec![item]).await;
            if let Some(item) = materialized.pop() {
                let _ = state.db.upsert_catalog_item(&item).await;
                return Ok(item);
            }
        }
    }
    for candidate_id in [format!("series:{tmdb_id}"), format!("anime:{tmdb_id}")] {
        if let Ok(Some(item)) = state.db.get_catalog_item(&candidate_id).await {
            return Ok(item);
        }
    }
    Err(anyhow!("series {tmdb_id} not found"))
}

async fn fetch_tmdb_cached(state: &Arc<BrainState>, kv_key: &str, url: &str) -> Result<String> {
    if let Ok(Some(cached)) = state.db.kv_get(kv_key).await {
        if !cached.is_empty() {
            return Ok(cached);
        }
    }
    let response = state
        .http
        .get(url)
        .send()
        .await
        .context("failed to query TMDb series endpoint")?;
    if !response.status().is_success() {
        return Err(anyhow!("TMDb returned HTTP {}", response.status()));
    }
    let body = response
        .text()
        .await
        .context("failed to read TMDb series response")?;
    let _ = state.db.kv_set(kv_key, &body).await;
    Ok(body)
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
        let next = compute_next_up(&eps, &[], &seasons).unwrap();
        assert_eq!((next.season, next.episode, next.is_resume), (1, 2, true));

        // Watched 1 & 2 -> Next Up is episode 3
        let eps2 = vec![ep(1, 1, true, 100.0, 2400.0), ep(1, 2, true, 100.0, 2400.0), ep(1, 3, false, 0.0, 0.0)];
        let next2 = compute_next_up(&eps2, &[], &seasons).unwrap();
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
}
