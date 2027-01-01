//! Wave 3A: Tonight's Screening Plan — time lenses that lead the Lists strip.
//!
//! * `tonight:fits:movies:<mins>` — films that run at most `<mins>` minutes.
//!   The TV (or Phone Remote) computes `<mins>` from its own wall clock and
//!   `Lights out` setting with the 10-minute deciding margin, bucketed to
//!   five minutes ([`velvet_proto::ends_before_budget`]), so the brain never
//!   guesses a household's timezone and the cache stays warm while the clock
//!   ticks. `tonight:ends_before:movies` is the catalog entry: it answers with
//!   the brain's own clock and the household `Lights out`
//!   ([`crate::household`]), or the default 11 PM when Lights out is Off.
//! * `tonight:under95:movies` — films under 95 minutes.
//! * `tonight:miniseries:tv` — finished miniseries you can watch in a
//!   weekend (2–13 episodes, at most 12 hours, ended).
//!
//! Every row carries the facts its reason line needs (exact runtime,
//! director; or episodes, total runtime and the year it finished). Rows with
//! an unknown runtime are dropped rather than guessed.

use std::sync::Arc;

use anyhow::{Result, bail};
use chrono::Timelike;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use velvet_proto::{
    DEFAULT_LIGHTS_OUT_MINS, ENDS_BEFORE_BUCKET_MINS, ExternalIds, FeedPageResponse, MediaItem,
    MediaKind, SeriesRun, ends_before_budget, lights_out_label,
};

use crate::BrainState;
use crate::connections::{MovieGraph, TvGraph, fetch_movie_graph, fetch_tv_graph};
use crate::series::{TMDB_IMG, fetch_tmdb_cached};

pub const ENDS_BEFORE_FEED: &str = "tonight:ends_before:movies";
pub const UNDER_95_FEED: &str = "tonight:under95:movies";
pub const MINISERIES_FEED: &str = "tonight:miniseries:tv";
const FITS_PREFIX: &str = "tonight:fits:movies:";
/// Built pages stay warm this long (runtimes and casts do not change).
const PAGE_TTL_SECS: u64 = 6 * 3600;
const DISCOVER_TTL_SECS: u64 = 12 * 3600;
const MAX_PAGES: u32 = 5;
/// A TMDb discover page contains at most 20 candidates.
const CANDIDATE_CONCURRENCY: usize = 20;
const PAGE_CACHE_VERSION: &str = "tonight:v1";
/// One-Weekend Miniseries bounds.
const MINI_MIN_EPISODES: u32 = 2;
const MINI_MAX_EPISODES: u32 = 13;
const MINI_MAX_TOTAL_MINS: u32 = 12 * 60;

fn discover_ttl(_: &str) -> u64 {
    DISCOVER_TTL_SECS
}

pub fn is_tonight_feed(feed: &str) -> bool {
    feed.starts_with("tonight:")
}

/// What a Tonight feed asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TonightLens {
    /// Films that run at most this many minutes.
    Fits(u16),
    Miniseries,
}

/// Parse a Tonight feed key. `ends_before` uses the brain's clock with the
/// household's `lights_out_mins` (the 11 PM default when it is Off/`None`);
/// `None` minutes means nothing could finish tonight.
pub fn parse_feed(
    feed: &str,
    now_local_mins: u16,
    lights_out_mins: Option<u16>,
) -> Option<Option<TonightLens>> {
    match feed {
        ENDS_BEFORE_FEED => Some(
            ends_before_budget(
                now_local_mins,
                lights_out_mins.unwrap_or(DEFAULT_LIGHTS_OUT_MINS),
            )
            .map(TonightLens::Fits),
        ),
        UNDER_95_FEED => Some(Some(TonightLens::Fits(95))),
        MINISERIES_FEED => Some(Some(TonightLens::Miniseries)),
        _ => {
            let mins: u16 = feed.strip_prefix(FITS_PREFIX)?.parse().ok()?;
            let bucket = ENDS_BEFORE_BUCKET_MINS;
            let mins = (mins / bucket * bucket).min(600);
            Some((mins >= 30).then_some(TonightLens::Fits(mins)))
        }
    }
}

/// Shelf title and section. `Ends Before` names the household's Lights out
/// (`Ends Before 10:30 PM`, `Ends Before Midnight`), or 11 PM when Off/`None`.
pub fn feed_title(feed: &str, lights_out_mins: Option<u16>) -> (String, String) {
    match feed {
        UNDER_95_FEED => ("Under 95 Minutes".into(), "movies".into()),
        MINISERIES_FEED => ("One-Weekend Miniseries".into(), "tv".into()),
        _ => (
            format!(
                "Ends Before {}",
                lights_out_label(lights_out_mins.unwrap_or(DEFAULT_LIGHTS_OUT_MINS))
            ),
            "movies".into(),
        ),
    }
}

#[derive(Debug, Default, Deserialize)]
struct DiscoverRow {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    original_language: Option<String>,
    #[serde(default)]
    genre_ids: Vec<u32>,
}

#[derive(Debug, Default, Deserialize)]
struct Discover {
    #[serde(default)]
    results: Vec<DiscoverRow>,
    #[serde(default)]
    total_pages: u32,
}

#[derive(Debug, Default, Deserialize)]
struct SeasonEpisode {
    #[serde(default)]
    runtime: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
struct SeasonPayload {
    #[serde(default)]
    episodes: Vec<SeasonEpisode>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedPage {
    has_more: bool,
    items: Vec<MediaItem>,
}

/// A detail or runtime lookup failed upstream (a TMDb blip, not a row that
/// simply doesn't fit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Transient;

struct BuiltPage {
    page: CachedPage,
    /// False when transient failures left the page empty or under-filled:
    /// it is served best-effort but never pinned in the six-hour cache.
    cacheable: bool,
}

/// May a page built from `attempted` detail lookups (`failed` of them
/// transient failures) that produced `items` rows be cached for six hours?
/// Any transient failure leaves titles missing from the page, so never pin
/// an incomplete page for six hours.
fn page_cacheable(_attempted: usize, _items: usize, failed: usize) -> bool {
    failed == 0
}

fn image(size: &str, path: Option<&str>) -> Option<String> {
    path.filter(|p| p.starts_with('/'))
        .map(|p| format!("{TMDB_IMG}/{size}{p}"))
}

fn blank(id: String, kind: MediaKind, title: String) -> MediaItem {
    MediaItem {
        id,
        ids: ExternalIds::default(),
        kind,
        title,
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
    }
}

/// A film row for a runtime budget: the exact runtime is required and must
/// fit; the director rides along for the reason line.
pub(crate) fn movie_row(g: &MovieGraph, budget: u16) -> Option<MediaItem> {
    let runtime = g.runtime.filter(|r| *r > 0 && *r <= budget)?;
    if g.id == 0 || g.title.trim().is_empty() || g.poster_path.is_none() {
        return None;
    }
    let mut item = blank(format!("movie:{}", g.id), MediaKind::Movie, g.title.clone());
    item.ids.tmdb = Some(g.id);
    item.year = g.year();
    item.premiered = g.release_date.clone();
    item.runtime_mins = Some(runtime);
    item.director = g.director();
    item.overview = g.overview.clone().unwrap_or_default();
    item.rating = g.vote_average.filter(|v| *v > 0.0);
    item.genres = g.genres.iter().take(4).map(|n| n.name.clone()).collect();
    item.original_language = g.original_language.clone();
    item.poster_path = image("w500", g.poster_path.as_deref());
    item.backdrop_path = image("w1280", g.backdrop_path.as_deref());
    item.landscape_path = item.backdrop_path.clone();
    Some(item)
}

/// A miniseries row: ended, 2–13 episodes, a known total of at most 12 h.
pub(crate) fn miniseries_row(g: &TvGraph, total_mins: Option<u32>) -> Option<MediaItem> {
    let episodes = g.number_of_episodes?;
    if !g.ended()
        || !(MINI_MIN_EPISODES..=MINI_MAX_EPISODES).contains(&episodes)
        || g.poster_path.is_none()
        || g.name.trim().is_empty()
    {
        return None;
    }
    let total = total_mins.filter(|t| *t > 0 && *t <= MINI_MAX_TOTAL_MINS)?;
    let mut item = blank(
        format!("series:{}", g.id),
        MediaKind::Series,
        g.name.clone(),
    );
    item.ids.tmdb = Some(g.id);
    item.year = g.year();
    item.premiered = g.first_air_date.clone();
    item.runtime_mins = u16::try_from(total / episodes).ok();
    item.overview = g.overview.clone().unwrap_or_default();
    item.rating = g.vote_average.filter(|v| *v > 0.0);
    item.genres = g.genres.iter().take(4).map(|n| n.name.clone()).collect();
    item.original_language = g.original_language.clone();
    item.poster_path = image("w500", g.poster_path.as_deref());
    item.backdrop_path = image("w1280", g.backdrop_path.as_deref());
    item.landscape_path = item.backdrop_path.clone();
    item.run = Some(SeriesRun {
        episodes: u16::try_from(episodes).unwrap_or(u16::MAX),
        total_mins: total,
        finished_year: g.finished_year(),
    });
    Some(item)
}

/// Total runtime: TMDb's per-episode figure when it has one, else the sum
/// of the (at most two) seasons' episode runtimes. `Ok(None)` when unknown,
/// `Err` when a season lookup failed upstream.
async fn total_runtime(state: &BrainState, g: &TvGraph) -> Result<Option<u32>, Transient> {
    let Some(episodes) = g.number_of_episodes else {
        return Ok(None);
    };
    if let Some(avg) = g.episode_run_time.iter().copied().find(|r| *r > 0) {
        return Ok(Some(u32::from(avg) * episodes));
    }
    let seasons = g.number_of_seasons.unwrap_or(1).clamp(1, 2);
    let mut known = 0u32;
    let mut known_count = 0u32;
    let mut count = 0u32;
    let details = futures::future::try_join_all((1..=seasons).map(|s| async move {
        let body = fetch_tmdb_cached(
            state,
            &format!("tmdb:tonight:season:{}:{s}", g.id),
            &format!("/tv/{}/season/{s}", g.id),
            &[],
            discover_ttl,
        )
        .await
        .map_err(|_| Transient)?;
        serde_json::from_str::<SeasonPayload>(&body).map_err(|_| Transient)
    }))
    .await?;
    for season in details {
        for ep in season.episodes {
            count += 1;
            if let Some(r) = ep.runtime.filter(|r| *r > 0) {
                known += r;
                known_count += 1;
            }
        }
    }
    // Every episode counted, at least most runtimes known.
    if count == 0 || known_count * 2 < count {
        return Ok(None);
    }
    Ok(Some(known * count / known_count))
}

async fn discover(state: &BrainState, lens: TonightLens, page: u32) -> Option<Discover> {
    let page_s = page.to_string();
    let (key, path, query): (String, &str, Vec<(&str, String)>) = match lens {
        TonightLens::Fits(mins) => {
            let floor = if mins >= 75 { 60 } else { 20 };
            (
                format!("tmdb:tonight:fits:{mins}:{page}"),
                "/discover/movie",
                vec![
                    ("with_runtime.lte", mins.to_string()),
                    ("with_runtime.gte", floor.to_string()),
                    ("sort_by", "popularity.desc".into()),
                    ("vote_count.gte", "400".into()),
                    ("include_adult", "false".into()),
                    ("page", page_s.clone()),
                ],
            )
        }
        TonightLens::Miniseries => (
            format!("tmdb:tonight:miniseries:{page}"),
            "/discover/tv",
            vec![
                // TMDb type 2 = Miniseries, status 3 = Ended.
                ("with_type", "2".into()),
                ("with_status", "3".into()),
                ("sort_by", "popularity.desc".into()),
                ("vote_count.gte", "150".into()),
                ("page", page_s.clone()),
            ],
        ),
    };
    let query: Vec<(&str, &str)> = query.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let body = fetch_tmdb_cached(state, &key, path, &query, discover_ttl)
        .await
        .map_err(|err| tracing::debug!(error = %err, "tonight discover failed"))
        .ok()?;
    serde_json::from_str(&body).ok()
}

async fn build_page(state: &Arc<BrainState>, lens: TonightLens, page: u32) -> Result<BuiltPage> {
    let Some(found) = discover(state, lens, page).await else {
        bail!("TMDb discover is unavailable");
    };
    let has_more = page < found.total_pages.min(MAX_PAGES);
    let rows: Vec<Result<Option<MediaItem>, Transient>> = match lens {
        TonightLens::Fits(budget) => {
            futures::stream::iter(found.results.into_iter().map(|r| async move {
                let g = fetch_movie_graph(state, r.id).await.ok_or(Transient)?;
                Ok(movie_row(&g, budget))
            }))
            .buffered(CANDIDATE_CONCURRENCY)
            .collect()
            .await
        }
        TonightLens::Miniseries => {
            futures::stream::iter(
                found
                    .results
                    .into_iter()
                    // Anime keeps its own `lens:short_runs`.
                    .filter(|r| {
                        !(r.original_language.as_deref() == Some("ja") && r.genre_ids.contains(&16))
                    })
                    .map(|r| async move {
                        let g = fetch_tv_graph(state, r.id).await.ok_or(Transient)?;
                        let total = total_runtime(state, &g).await?;
                        Ok(miniseries_row(&g, total))
                    }),
            )
            .buffered(CANDIDATE_CONCURRENCY)
            .collect()
            .await
        }
    };
    let attempted = rows.len();
    let failed = rows.iter().filter(|r| r.is_err()).count();
    let items: Vec<MediaItem> = rows.into_iter().filter_map(|r| r.ok().flatten()).collect();
    let items = crate::series::dedupe_by_id(state.defer_catalog_items(items).await);
    let cacheable = page_cacheable(attempted, items.len(), failed);
    if !cacheable {
        tracing::debug!(
            ?lens,
            page,
            failed,
            rows = items.len(),
            "tonight page degraded by provider failures; serving without caching"
        );
    }
    Ok(BuiltPage {
        page: CachedPage { has_more, items },
        cacheable,
    })
}

/// Serve one Tonight feed page (built pages cached for six hours; progress
/// attached fresh on every request).
pub async fn fetch_tonight_feed(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
) -> Result<FeedPageResponse> {
    let page = page.max(1);
    let now = chrono::Local::now();
    let now_mins = u16::try_from(now.hour() * 60 + now.minute()).unwrap_or(0);
    // Only the catalog `ends_before` entry reads the household Lights out
    // (the TV's `fits:<mins>` keys already carry its own budget).
    let lights_out = if feed == ENDS_BEFORE_FEED {
        crate::household::load(state)
            .await
            .map_err(|err| tracing::debug!(error = %err, "household prefs unavailable"))
            .ok()
            .and_then(|p| p.lights_out_mins)
    } else {
        None
    };
    let Some(lens) = parse_feed(feed, now_mins, lights_out) else {
        bail!("unknown tonight feed");
    };
    let (title, section) = feed_title(feed, lights_out);
    let empty = |page| FeedPageResponse {
        feed: feed.to_string(),
        title: title.clone(),
        section: section.clone(),
        page,
        has_more: false,
        total_results: None,
        items: Vec::new(),
    };
    let Some(lens) = lens else {
        return Ok(empty(page));
    };
    if page > MAX_PAGES {
        return Ok(empty(page));
    }
    let key = match lens {
        TonightLens::Fits(mins) => format!("{PAGE_CACHE_VERSION}:fits:{mins}:{page}"),
        TonightLens::Miniseries => format!("{PAGE_CACHE_VERSION}:miniseries:{page}"),
    };
    let cached = match state.db.kv_get_with_updated_at(&key).await {
        Ok(Some((raw, updated_at)))
            if velvet_db::is_fresh(updated_at, chrono::Utc::now(), PAGE_TTL_SECS) =>
        {
            serde_json::from_str::<CachedPage>(&raw).ok()
        }
        _ => None,
    };
    let built = match cached {
        Some(mut page) => {
            crate::series::proxy_cached_artwork(state, &mut page.items).await;
            page
        }
        None => {
            let BuiltPage {
                page: built,
                cacheable,
            } = build_page(state, lens, page).await?;
            // A degraded page is served, never pinned for six hours.
            if cacheable && let Ok(raw) = serde_json::to_string(&built) {
                let _ = state.db.kv_set(&key, &raw).await;
            }
            built
        }
    };
    let mut items = built.items;
    if let Err(err) = state.db.attach_latest_progress(&mut items).await {
        tracing::debug!(feed, error = %err, "tonight progress failed");
    }
    Ok(FeedPageResponse {
        feed: feed.to_string(),
        title,
        section,
        page,
        has_more: built.has_more,
        total_results: None,
        items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_keys_parse_to_bucketed_budgets() {
        assert_eq!(
            parse_feed(UNDER_95_FEED, 0, None),
            Some(Some(TonightLens::Fits(95)))
        );
        assert_eq!(
            parse_feed(MINISERIES_FEED, 0, None),
            Some(Some(TonightLens::Miniseries))
        );
        assert_eq!(
            parse_feed("tonight:fits:movies:123", 0, None),
            Some(Some(TonightLens::Fits(120)))
        );
        assert_eq!(
            parse_feed("tonight:fits:movies:20", 0, None),
            Some(None),
            "nothing fits"
        );
        assert_eq!(
            parse_feed("tonight:fits:movies:9999", 0, None),
            Some(Some(TonightLens::Fits(600)))
        );
        // 8:47 PM with the default 11 PM lights out.
        assert_eq!(
            parse_feed(ENDS_BEFORE_FEED, 20 * 60 + 47, None),
            Some(Some(TonightLens::Fits(120)))
        );
        assert_eq!(parse_feed(ENDS_BEFORE_FEED, 22 * 60 + 55, None), Some(None));
        assert_eq!(parse_feed("tonight:nope", 0, None), None);
        assert_eq!(parse_feed("tonight:fits:movies:abc", 0, None), None);
    }

    #[test]
    fn ends_before_follows_the_household_lights_out() {
        // 8:47 PM with a 10 PM household Lights out: 73 − 10 = 63 → 60.
        assert_eq!(
            parse_feed(ENDS_BEFORE_FEED, 20 * 60 + 47, Some(22 * 60)),
            Some(Some(TonightLens::Fits(60)))
        );
        // Past midnight: 9:00 PM with a 1:00 AM Lights out.
        assert_eq!(
            parse_feed(ENDS_BEFORE_FEED, 21 * 60, Some(60)),
            Some(Some(TonightLens::Fits(230)))
        );
        // Lights out Off falls back to the 11 PM catalog default.
        assert_eq!(
            parse_feed(ENDS_BEFORE_FEED, 20 * 60 + 47, None),
            parse_feed(
                ENDS_BEFORE_FEED,
                20 * 60 + 47,
                Some(DEFAULT_LIGHTS_OUT_MINS)
            )
        );
        // `fits:<mins>` keys carry the TV's own budget and ignore it.
        assert_eq!(
            parse_feed("tonight:fits:movies:123", 20 * 60, Some(21 * 60)),
            Some(Some(TonightLens::Fits(120)))
        );
        assert_eq!(feed_title(ENDS_BEFORE_FEED, None).0, "Ends Before 11 PM");
        assert_eq!(
            feed_title(ENDS_BEFORE_FEED, Some(22 * 60 + 30)).0,
            "Ends Before 10:30 PM"
        );
        assert_eq!(
            feed_title(ENDS_BEFORE_FEED, Some(0)).0,
            "Ends Before Midnight"
        );
        assert_eq!(feed_title(UNDER_95_FEED, Some(0)).0, "Under 95 Minutes");
    }

    #[test]
    fn degraded_pages_are_served_but_never_cached() {
        // Healthy pages cache whatever fits, even an honestly empty tight budget.
        assert!(page_cacheable(20, 0, 0));
        assert!(page_cacheable(20, 3, 0));
        // A TMDb blip that emptied the page, or left it under-filled, is not pinned.
        assert!(!page_cacheable(20, 0, 20));
        assert!(!page_cacheable(20, 0, 1));
        assert!(!page_cacheable(20, 7, 2));
        assert!(!page_cacheable(5, 3, 1), "short of what discover offered");
        // Any transient failure leaves missing titles, so it is served best-effort but never cached.
        assert!(!page_cacheable(20, 14, 2));
        assert!(!page_cacheable(20, 12, 8));
        assert!(page_cacheable(5, 5, 0));
    }

    #[test]
    fn film_rows_require_a_known_runtime_inside_the_budget() {
        let g: MovieGraph = serde_json::from_str(
            r#"{"id":329865,"title":"Arrival","release_date":"2016-11-10","runtime":116,
                "poster_path":"/a.jpg","credits":{"crew":[{"id":1,"name":"Denis Villeneuve","job":"Director"}]}}"#,
        )
        .unwrap();
        let row = movie_row(&g, 120).unwrap();
        assert_eq!(
            (
                row.id.as_str(),
                row.runtime_mins,
                row.director.as_deref(),
                row.year
            ),
            (
                "movie:329865",
                Some(116),
                Some("Denis Villeneuve"),
                Some(2016)
            )
        );
        assert!(
            movie_row(&g, 115).is_none(),
            "1h 56m does not fit 115 minutes"
        );
        let unknown: MovieGraph =
            serde_json::from_str(r#"{"id":1,"title":"X","poster_path":"/x.jpg"}"#).unwrap();
        assert!(
            movie_row(&unknown, 600).is_none(),
            "unknown runtimes are dropped"
        );
    }

    #[test]
    fn miniseries_rows_need_an_ended_run_of_two_to_thirteen_episodes() {
        let g: TvGraph = serde_json::from_str(
            r#"{"id":87108,"name":"Chernobyl","first_air_date":"2019-05-06","last_air_date":"2019-06-03",
                "status":"Ended","number_of_episodes":5,"number_of_seasons":1,"poster_path":"/c.jpg"}"#,
        )
        .unwrap();
        let row = miniseries_row(&g, Some(330)).unwrap();
        assert_eq!(
            row.run,
            Some(SeriesRun {
                episodes: 5,
                total_mins: 330,
                finished_year: Some(2019)
            })
        );
        assert!(
            miniseries_row(&g, None).is_none(),
            "unknown totals are dropped"
        );
        assert!(miniseries_row(&g, Some(13 * 60)).is_none(), "over 12 hours");
        let running: TvGraph = serde_json::from_str(
            r#"{"id":1,"name":"Ongoing","status":"Returning Series","number_of_episodes":6,"poster_path":"/o.jpg"}"#,
        )
        .unwrap();
        assert!(
            miniseries_row(&running, Some(300)).is_none(),
            "must have ended"
        );
    }
}
