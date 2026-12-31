//! Trakt episode ratings for sparse TMDb seasons.
//!
//! TMDb leaves many episodes without a usable `vote_average` (new seasons,
//! long-running anime). Trakt usually has a rating for them. The request path
//! is zero-lag: `/season` and `/units` only ever read the local `brain_kv`
//! cache (`trakt:ep_ratings:v1:{tmdb}:{season}`) and overlay it onto episodes
//! whose rating is still `None`; a missing or stale entry starts one deduped
//! background warm (bounded 6 s per Trakt call) that fills the cache for the
//! next open. A TMDb rating is never overwritten.
//!
//! Freshness: 7 days for a season with ratings, 24 hours for an empty `{}`
//! miss. Show ids are cached for 30 days (`"none"` for 24 hours). A 429, 5xx
//! or transport failure writes nothing (the cache is never poisoned) and
//! pauses every warm for 10 minutes.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::BrainState;

pub(crate) const EP_RATINGS_PREFIX: &str = "trakt:ep_ratings:v1:";
const SHOW_ID_PREFIX: &str = "trakt:show_id:v1:";
const RATINGS_TTL_SECS: u64 = 7 * 86_400;
const EMPTY_RATINGS_TTL_SECS: u64 = 86_400;
const SHOW_ID_TTL_SECS: u64 = 30 * 86_400;
const SHOW_MISS_TTL_SECS: u64 = 86_400;
const SHOW_MISS: &str = "none";
/// Every warm pauses at least this long after Trakt rate limits or fails.
const COOLDOWN: Duration = Duration::from_secs(10 * 60);
const MAX_COOLDOWN: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_CONCURRENT_WARMS: usize = 2;
const TRAKT_TIMEOUT: Duration = Duration::from_secs(6);
const DEFAULT_BASE: &str = "https://api.trakt.tv";
const USER_AGENT: &str = "VelvetBrain/0.1";

/// Trakt API base (overridable in tests), bounded concurrency, and the shared failure cooldown.
pub(crate) struct TraktRatings {
    base: RwLock<String>,
    cooldown_until: Mutex<Option<Instant>>,
    permits: tokio::sync::Semaphore,
}

impl Default for TraktRatings {
    fn default() -> Self {
        Self {
            base: RwLock::new(DEFAULT_BASE.to_string()),
            cooldown_until: Mutex::new(None),
            permits: tokio::sync::Semaphore::new(MAX_CONCURRENT_WARMS),
        }
    }
}

impl TraktRatings {
    #[cfg(test)]
    pub(crate) fn set_base(&self, base: impl Into<String>) {
        *self.base.write().unwrap_or_else(|e| e.into_inner()) = base.into();
    }

    #[cfg(test)]
    pub(crate) fn clear_cooldown(&self) {
        *self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn base(&self) -> String {
        self.base
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .trim_end_matches('/')
            .to_string()
    }

    pub(crate) fn cooling(&self) -> bool {
        self.cooldown_until
            .lock()
            .unwrap()
            .is_some_and(|until| Instant::now() < until)
    }

    fn cool_down_for(&self, retry_after: Option<Duration>) {
        let wait = retry_after
            .unwrap_or(COOLDOWN)
            .clamp(COOLDOWN, MAX_COOLDOWN);
        let target = Instant::now() + wait;
        let mut guard = self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.is_none_or(|current| target > current) {
            *guard = Some(target);
        }
    }
}

/// Same floor as TMDb episodes (`> 0.05`), capped at Trakt's 10-point scale.
pub(crate) fn usable_rating(rating: f32) -> bool {
    rating.is_finite() && rating > 0.05 && rating <= 10.0
}

pub(crate) fn ratings_key(tmdb_id: u64, season: u16) -> String {
    format!("{EP_RATINGS_PREFIX}{tmdb_id}:{season}")
}

fn show_id_key(tmdb_id: u64) -> String {
    format!("{SHOW_ID_PREFIX}{tmdb_id}")
}

/// Parse a cached season entry; `None` when it is unreadable.
fn parse_ratings(raw: &str) -> Option<HashMap<u16, f32>> {
    serde_json::from_str::<HashMap<u16, f32>>(raw).ok()
}

/// Is a cached season entry still fresh (7 days, 24 hours for `{}`)?
fn ratings_fresh(
    ratings: &HashMap<u16, f32>,
    updated_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> bool {
    let ttl = if ratings.is_empty() {
        EMPTY_RATINGS_TTL_SECS
    } else {
        RATINGS_TTL_SECS
    };
    velvet_db::is_fresh(updated_at, now, ttl)
}

/// Cached Trakt ratings for one season, from local SQLite only. A missing,
/// unreadable or stale entry starts a background warm (when a Trakt client
/// id is configured); a stale entry is still returned meanwhile.
pub(crate) async fn season_ratings(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    season: u16,
) -> HashMap<u16, f32> {
    let cached = state
        .db
        .kv_get_with_updated_at(&ratings_key(tmdb_id, season))
        .await
        .ok()
        .flatten()
        .and_then(|(raw, updated_at)| parse_ratings(&raw).map(|r| (r, updated_at)));
    let (mut ratings, fresh) = match cached {
        Some((ratings, updated_at)) => {
            let fresh = ratings_fresh(&ratings, updated_at, Utc::now());
            (ratings, fresh)
        }
        None => (HashMap::new(), false),
    };
    if !fresh {
        spawn_warm(state, tmdb_id, season);
    }
    ratings.retain(|_, r| usable_rating(*r));
    ratings
}

/// Overlay cached Trakt ratings onto every `((season, episode), rating)`
/// slot whose rating is still `None`. Never touches an existing rating and
/// never waits on Trakt.
pub(crate) async fn backfill<'a>(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    slots: impl IntoIterator<Item = ((u16, u16), &'a mut Option<f32>)>,
) {
    let mut missing: Vec<((u16, u16), &'a mut Option<f32>)> = slots
        .into_iter()
        .filter(|(_, rating)| rating.is_none())
        .collect();
    if missing.is_empty() {
        return;
    }
    let seasons: BTreeSet<u16> = missing.iter().map(|((s, _), _)| *s).collect();
    for season in seasons {
        let ratings = season_ratings(state, tmdb_id, season).await;
        if ratings.is_empty() {
            continue;
        }
        for ((s, e), rating) in missing.iter_mut() {
            if *s == season {
                **rating = ratings.get(e).copied();
            }
        }
    }
}

fn spawn_warm(state: &Arc<BrainState>, tmdb_id: u64, season: u16) {
    let Some(client_id) = state.secret("trakt") else {
        return;
    };
    if state.trakt_ratings.cooling() {
        return;
    }
    let job = format!("trakt-ep:{tmdb_id}:{season}");
    let Some(job_guard) = state.try_begin_job(&job) else {
        return;
    };
    let state = state.clone();
    tokio::spawn(async move {
        let _job_guard = job_guard;
        if let Err(err) = warm_season(&state, &client_id, tmdb_id, season).await {
            tracing::debug!(tmdb_id, season, error = %err, "trakt episode ratings unavailable; cooling down");
        }
    });
}

enum Fetched<T> {
    Found(T),
    /// 404: Trakt does not know it (a cacheable miss).
    Missing,
    /// Already cooling down: skip without resetting cooldown.
    Cooling,
    /// 429, 5xx, transport or body errors: retry after the cooldown.
    Transient(String, Option<Duration>),
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let dt = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
    let delta = dt.signed_duration_since(Utc::now()).to_std().ok()?;
    Some(delta)
}

async fn trakt_get<T: DeserializeOwned>(
    state: &BrainState,
    client_id: &str,
    path: &str,
) -> Fetched<T> {
    if state.trakt_ratings.cooling() {
        return Fetched::Cooling;
    }
    let url = format!("{}{path}", state.trakt_ratings.base());
    let response = state
        .http
        .get(url)
        .timeout(TRAKT_TIMEOUT)
        .header("trakt-api-key", client_id)
        .header("trakt-api-version", "2")
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(err) => {
            return Fetched::Transient(format!("request failed: {}", err.without_url()), None);
        }
    };
    let retry_after = parse_retry_after(response.headers());
    match response.status() {
        StatusCode::NOT_FOUND => Fetched::Missing,
        status if status.is_success() => match response.json::<T>().await {
            Ok(body) => Fetched::Found(body),
            Err(err) => Fetched::Transient(format!("bad body: {}", err.without_url()), None),
        },
        status => Fetched::Transient(format!("HTTP {status}"), retry_after),
    }
}

#[derive(Deserialize)]
struct SearchHit {
    show: Option<SearchShow>,
}

#[derive(Deserialize)]
struct SearchShow {
    ids: SearchIds,
}

#[derive(Deserialize)]
struct SearchIds {
    trakt: Option<u64>,
}

#[derive(Deserialize)]
struct TraktEpisode {
    number: u16,
    #[serde(default)]
    rating: Option<f32>,
    #[serde(default)]
    votes: Option<u32>,
}

/// Trakt show id for a TMDb show (`Ok(None)`: Trakt has no such show).
async fn trakt_show_id(
    state: &BrainState,
    client_id: &str,
    tmdb_id: u64,
) -> Result<Option<u64>, String> {
    let key = show_id_key(tmdb_id);
    if let Ok(Some((raw, updated_at))) = state.db.kv_get_with_updated_at(&key).await {
        let now = Utc::now();
        if raw == SHOW_MISS && velvet_db::is_fresh(updated_at, now, SHOW_MISS_TTL_SECS) {
            return Ok(None);
        }
        if let Ok(id) = raw.parse::<u64>()
            && velvet_db::is_fresh(updated_at, now, SHOW_ID_TTL_SECS)
        {
            return Ok(Some(id));
        }
    }
    let found = match trakt_get::<Vec<SearchHit>>(
        state,
        client_id,
        &format!("/search/tmdb/{tmdb_id}?type=show"),
    )
    .await
    {
        Fetched::Found(hits) => hits.into_iter().find_map(|h| h.show?.ids.trakt),
        Fetched::Missing => None,
        Fetched::Cooling => return Err("cooling down".into()),
        Fetched::Transient(err, retry_after) => {
            state.trakt_ratings.cool_down_for(retry_after);
            return Err(format!("show lookup: {err}"));
        }
    };
    let value = found.map_or_else(|| SHOW_MISS.to_string(), |id| id.to_string());
    let _ = state.db.kv_set(&key, &value).await;
    Ok(found)
}

async fn warm_season(
    state: &BrainState,
    client_id: &str,
    tmdb_id: u64,
    season: u16,
) -> Result<(), String> {
    let _permit = state
        .trakt_ratings
        .permits
        .acquire()
        .await
        .map_err(|_| "semaphore closed".to_string())?;
    if state.trakt_ratings.cooling() {
        return Err("cooling down".into());
    }
    let key = ratings_key(tmdb_id, season);
    let Some(trakt_id) = trakt_show_id(state, client_id, tmdb_id).await? else {
        let _ = state.db.kv_set(&key, "{}").await;
        return Ok(());
    };
    let path = format!("/shows/{trakt_id}/seasons/{season}?extended=full");
    let ratings: HashMap<u16, f32> =
        match trakt_get::<Vec<TraktEpisode>>(state, client_id, &path).await {
            Fetched::Found(episodes) => episodes
                .into_iter()
                .filter(|ep| ep.votes.unwrap_or(0) >= 1)
                .filter_map(|ep| Some((ep.number, ep.rating.filter(|r| usable_rating(*r))?)))
                .collect(),
            Fetched::Missing => HashMap::new(),
            Fetched::Cooling => return Err("cooling down".into()),
            Fetched::Transient(err, retry_after) => {
                state.trakt_ratings.cool_down_for(retry_after);
                return Err(format!("season: {err}"));
            }
        };
    let encoded = serde_json::to_string(&ratings).map_err(|err| err.to_string())?;
    state
        .db
        .kv_set(&key, &encoded)
        .await
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use axum::Router;
    use axum::extract::{Path as AxPath, State as AxState};
    use axum::http::HeaderMap;
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use serde_json::json;
    use velvet_proto::EpisodeItem;

    #[derive(Default)]
    struct Mock {
        searches: AtomicUsize,
        seasons: AtomicUsize,
        rate_limited: AtomicBool,
        bad_headers: AtomicUsize,
    }

    fn headers_ok(headers: &HeaderMap) -> bool {
        let get = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string()
        };
        get("trakt-api-key") == "client-123"
            && get("trakt-api-version") == "2"
            && get("user-agent") == USER_AGENT
    }

    async fn search(
        AxState(mock): AxState<Arc<Mock>>,
        AxPath(id): AxPath<u64>,
        headers: HeaderMap,
    ) -> Response {
        mock.searches.fetch_add(1, Ordering::SeqCst);
        if !headers_ok(&headers) {
            mock.bad_headers.fetch_add(1, Ordering::SeqCst);
        }
        match id {
            404 => axum::Json(json!([])).into_response(),
            _ => axum::Json(json!([{ "type": "show", "score": 1000, "show": { "title": "Show", "ids": { "trakt": id + 1000, "tmdb": id } } }]))
                .into_response(),
        }
    }

    async fn season(
        AxState(mock): AxState<Arc<Mock>>,
        AxPath((trakt, season)): AxPath<(u64, u16)>,
        headers: HeaderMap,
    ) -> Response {
        mock.seasons.fetch_add(1, Ordering::SeqCst);
        if !headers_ok(&headers) {
            mock.bad_headers.fetch_add(1, Ordering::SeqCst);
        }
        if mock.rate_limited.load(Ordering::SeqCst) {
            return (StatusCode::TOO_MANY_REQUESTS, "slow down").into_response();
        }
        if trakt == 1042 && season == 1 {
            // Slow on purpose: the request path must never wait for this.
            tokio::time::sleep(Duration::from_millis(400)).await;
            return axum::Json(json!([
                { "number": 1, "rating": 8.4, "votes": 120 },
                { "number": 2, "rating": 7.0, "votes": 0 },
                { "number": 3, "rating": 0.0, "votes": 5 },
                { "number": 4, "rating": 9.1, "votes": 3 },
                { "number": 5, "rating": 11.0, "votes": 3 }
            ]))
            .into_response();
        }
        if season == 3 {
            return axum::Json(json!([{ "number": 1, "rating": 7.7, "votes": 9 }])).into_response();
        }
        axum::Json(json!([])).into_response()
    }

    async fn spawn_mock() -> (String, Arc<Mock>) {
        let mock = Arc::new(Mock::default());
        let app = Router::new()
            .route("/search/tmdb/{id}", get(search))
            .route("/shows/{trakt}/seasons/{season}", get(season))
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), mock)
    }

    async fn state_with(
        trakt: Option<&str>,
        tmdb: Option<&str>,
        base: &str,
    ) -> (Arc<BrainState>, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let state = BrainState::new(
            crate::config::BrainConfig {
                data_dir: root.path().join("db"),
                plugins_dir: root.path().join("plugins"),
                secrets_path: root.path().join("secrets.toml"),
                tmdb_api_base: Some("http://127.0.0.1:9".into()),
                ..Default::default()
            },
            velvet_plugins::SecretConfig {
                trakt_client_id: trakt.map(str::to_string),
                tmdb_api_key: tmdb.map(str::to_string),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        state.trakt_ratings.set_base(base);
        (Arc::new(state), root)
    }

    async fn wait_job(state: &BrainState, job: &str) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if state.try_begin_job(job).is_some() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("trakt warm job never finished");
    }

    fn episode(season: u16, episode: u16, rating: Option<f32>) -> EpisodeItem {
        EpisodeItem {
            display_season: None,
            season,
            episode,
            title: format!("Episode {episode}"),
            overview: String::new(),
            air_date: None,
            runtime_mins: None,
            rating,
            still_path: None,
            progress: None,
        }
    }

    async fn run_backfill(state: &Arc<BrainState>, tmdb_id: u64, episodes: &mut [EpisodeItem]) {
        backfill(
            state,
            tmdb_id,
            episodes
                .iter_mut()
                .map(|e| ((e.season, e.episode), &mut e.rating)),
        )
        .await;
    }

    fn ratings_of(episodes: &[EpisodeItem]) -> Vec<Option<f32>> {
        episodes.iter().map(|e| e.rating).collect()
    }

    #[tokio::test]
    async fn sparse_seasons_backfill_from_trakt_in_the_background_without_overwriting_tmdb() {
        let (base, mock) = spawn_mock().await;
        let (state, _root) = state_with(Some("client-123"), None, &base).await;
        let mut episodes: Vec<EpisodeItem> = vec![
            episode(1, 1, None),
            episode(1, 2, None),
            episode(1, 3, None),
            episode(1, 4, Some(6.5)),
            episode(1, 5, None),
        ];

        // Cold: answered from SQLite alone while Trakt takes 400 ms.
        let started = Instant::now();
        run_backfill(&state, 42, &mut episodes).await;
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "request path waited {:?}",
            started.elapsed()
        );
        assert_eq!(ratings_of(&episodes), [None, None, None, Some(6.5), None]);

        // A second open while the warm runs does not start another one.
        run_backfill(&state, 42, &mut episodes).await;
        wait_job(&state, "trakt-ep:42:1").await;
        assert_eq!(
            (
                mock.searches.load(Ordering::SeqCst),
                mock.seasons.load(Ordering::SeqCst)
            ),
            (1, 1)
        );
        assert_eq!(
            mock.bad_headers.load(Ordering::SeqCst),
            0,
            "trakt-api-key, version 2 and UA on every call"
        );
        assert_eq!(
            state
                .db
                .kv_get("trakt:show_id:v1:42")
                .await
                .unwrap()
                .as_deref(),
            Some("1042")
        );
        let cached =
            parse_ratings(&state.db.kv_get(&ratings_key(42, 1)).await.unwrap().unwrap()).unwrap();
        assert_eq!(
            cached,
            HashMap::from([(1, 8.4), (4, 9.1)]),
            "votes >= 1 and 0.05 < rating <= 10 only"
        );

        // Warm: overlaid immediately; TMDb's own 6.5 stays; no new Trakt call.
        run_backfill(&state, 42, &mut episodes).await;
        assert_eq!(
            ratings_of(&episodes),
            [Some(8.4), None, None, Some(6.5), None]
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            mock.seasons.load(Ordering::SeqCst),
            1,
            "a fresh cache never re-fetches"
        );

        // Another season of the same show reuses the cached Trakt id.
        let mut s3 = vec![episode(3, 1, None)];
        run_backfill(&state, 42, &mut s3).await;
        wait_job(&state, "trakt-ep:42:3").await;
        run_backfill(&state, 42, &mut s3).await;
        assert_eq!(ratings_of(&s3), [Some(7.7)]);
        assert_eq!(mock.searches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn empty_misses_cache_for_a_day_and_unknown_shows_are_remembered() {
        let (base, mock) = spawn_mock().await;
        let (state, _root) = state_with(Some("client-123"), None, &base).await;
        // Trakt knows the show but has no rated episodes: `{}` is cached.
        let mut eps = vec![episode(2, 1, None)];
        run_backfill(&state, 42, &mut eps).await;
        wait_job(&state, "trakt-ep:42:2").await;
        assert_eq!(
            state
                .db
                .kv_get(&ratings_key(42, 2))
                .await
                .unwrap()
                .as_deref(),
            Some("{}")
        );
        run_backfill(&state, 42, &mut eps).await;
        wait_job(&state, "trakt-ep:42:2").await;
        assert_eq!(
            mock.seasons.load(Ordering::SeqCst),
            1,
            "an empty miss is fresh for 24 hours"
        );
        assert_eq!(ratings_of(&eps), [None]);

        // Trakt has no such show: "none" + `{}`, then no more searches.
        let mut unknown = vec![episode(1, 1, None)];
        run_backfill(&state, 404, &mut unknown).await;
        wait_job(&state, "trakt-ep:404:1").await;
        assert_eq!(
            state
                .db
                .kv_get("trakt:show_id:v1:404")
                .await
                .unwrap()
                .as_deref(),
            Some(SHOW_MISS)
        );
        assert_eq!(
            state
                .db
                .kv_get(&ratings_key(404, 1))
                .await
                .unwrap()
                .as_deref(),
            Some("{}")
        );
        run_backfill(&state, 404, &mut unknown).await;
        wait_job(&state, "trakt-ep:404:1").await;
        assert_eq!(mock.searches.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn freshness_is_a_week_for_ratings_and_a_day_for_empty_misses() {
        let now = Utc::now();
        let rated = HashMap::from([(1u16, 8.0f32)]);
        let empty = HashMap::new();
        assert!(ratings_fresh(&rated, now - chrono::Duration::days(6), now));
        assert!(!ratings_fresh(&rated, now - chrono::Duration::days(8), now));
        assert!(ratings_fresh(
            &empty,
            now - chrono::Duration::hours(23),
            now
        ));
        assert!(!ratings_fresh(
            &empty,
            now - chrono::Duration::hours(25),
            now
        ));
        assert!(parse_ratings("not json").is_none());
        assert!(
            !usable_rating(0.05)
                && usable_rating(0.06)
                && usable_rating(10.0)
                && !usable_rating(10.01)
        );
        assert!(!usable_rating(f32::NAN));
    }

    #[tokio::test]
    async fn rate_limits_cool_down_without_poisoning_the_cache() {
        let (base, mock) = spawn_mock().await;
        let (state, _root) = state_with(Some("client-123"), None, &base).await;
        mock.rate_limited.store(true, Ordering::SeqCst);
        let mut eps = vec![episode(3, 1, None)];
        run_backfill(&state, 42, &mut eps).await;
        wait_job(&state, "trakt-ep:42:3").await;
        assert!(
            state
                .db
                .kv_get(&ratings_key(42, 3))
                .await
                .unwrap()
                .is_none(),
            "a 429 writes nothing"
        );
        assert!(state.trakt_ratings.cooling());
        // Cooling: no Trakt traffic at all, for any season.
        let mut other = vec![episode(4, 1, None)];
        run_backfill(&state, 42, &mut eps).await;
        run_backfill(&state, 42, &mut other).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(mock.seasons.load(Ordering::SeqCst), 1);

        // After the cooldown the warm retries and fills the cache.
        mock.rate_limited.store(false, Ordering::SeqCst);
        state.trakt_ratings.clear_cooldown();
        run_backfill(&state, 42, &mut eps).await;
        wait_job(&state, "trakt-ep:42:3").await;
        run_backfill(&state, 42, &mut eps).await;
        assert_eq!(ratings_of(&eps), [Some(7.7)]);
    }

    #[tokio::test]
    async fn no_client_id_means_no_trakt_traffic_but_cached_ratings_still_apply() {
        let (base, mock) = spawn_mock().await;
        let (state, _root) = state_with(None, None, &base).await;
        let mut eps = vec![episode(1, 1, None), episode(1, 2, None)];
        run_backfill(&state, 42, &mut eps).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            mock.searches.load(Ordering::SeqCst) + mock.seasons.load(Ordering::SeqCst),
            0
        );
        state
            .db
            .kv_set(&ratings_key(42, 1), r#"{"2":7.25,"1":42.0}"#)
            .await
            .unwrap();
        run_backfill(&state, 42, &mut eps).await;
        assert_eq!(
            ratings_of(&eps),
            [None, Some(7.25)],
            "out-of-range cached values are ignored"
        );
    }

    #[tokio::test]
    async fn season_and_unit_reads_overlay_the_cache_through_the_real_paths() {
        // TMDb and Trakt are both unreachable: everything comes from brain_kv.
        let (state, _root) =
            state_with(Some("client-123"), Some("tmdbkey"), "http://127.0.0.1:9").await;
        let season = json!({ "name": "Season 1", "episodes": [
            { "season_number": 1, "episode_number": 1, "name": "One", "vote_average": 0.0 },
            { "season_number": 1, "episode_number": 2, "name": "Two", "vote_average": 7.9 },
            { "season_number": 1, "episode_number": 3, "name": "Three" }
        ]});
        state
            .db
            .kv_set("tmdb:tv:77:s:1", &season.to_string())
            .await
            .unwrap();
        state
            .db
            .kv_set(&ratings_key(77, 1), r#"{"1":8.6,"2":5.0,"3":8.1}"#)
            .await
            .unwrap();
        let started = Instant::now();
        let response = crate::series::fetch_season_episodes(&state, 77, 1)
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        let ratings: Vec<Option<f32>> = response.episodes.iter().map(|e| e.rating).collect();
        assert_eq!(ratings, [Some(8.6), Some(7.9), Some(8.1)]);
        assert!(
            !state.trakt_ratings.cooling(),
            "a fresh cache never reached Trakt"
        );
    }
}
