//! Reception control plane: BYOK multi-source scores (MDBList) and opt-in
//! two-tier community reviews (Trakt, TMDb, AniList).
//!
//! * Scores are strictly BYOK: when no `mdblist` key is saved, zero requests
//!   leave the brain and `scores_configured` is `false`.
//! * Community reviews are behind a household opt-in toggle stored in its own
//!   `brain_kv` key ([`RECEPTION_REVIEWS_KV_KEY`], never `household:prefs:v1`),
//!   defaulting to `false` (off). While off, zero review requests are made.
//! * Cached payloads live in the bounded `reception_cache` Turso table
//!   (14-day hit TTL, 24-hour miss TTL, 1,500-entry LRU cap per kind) and
//!   serve stale-on-error fallback without poisoning the cache on 429/5xx.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, TimeZone, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use velvet_proto::{
    MediaKind, MediaReceptionResponse, ReceptionPrefs, ReceptionPrefsPatch, ReceptionReview,
    ReceptionReviewsBlock, ReceptionScore, ReceptionScoresBlock, ReviewSegment, ReviewSource,
    ReviewTier, ScoreScale, ScoreSource, ScoreTier,
};

use crate::BrainState;
use crate::http::api_error;

/// `brain_kv` key holding `{"reviews_enabled":bool,"rev":u64}`. Deliberately
/// separate from `household:prefs:v1` so toggling reviews never disturbs
/// `Lights out` defaults.
pub const RECEPTION_REVIEWS_KV_KEY: &str = "reception:reviews_enabled:v1";

const TRAKT_ID_KV_PREFIX: &str = "reception:trakt_id:v1:";
const SCORES_CACHE_PREFIX: &str = "scores:v1:";
const REVIEWS_CACHE_PREFIX: &str = "reviews:v1:";

const HIT_TTL_SECS: i64 = 14 * 86_400;
const EMPTY_TTL_SECS: i64 = 86_400;
const COOLDOWN_DEFAULT: Duration = Duration::from_secs(10 * 60);
const COOLDOWN_MAX: Duration = Duration::from_secs(6 * 60 * 60);
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_UPSTREAM_BODY: usize = 256 * 1024;
const MAX_CONCURRENT_FETCHES: usize = 4;

const MAX_QUICK_TAKES: usize = 8;
const MAX_FULL_REVIEWS: usize = 16;
const MAX_QUICK_TAKE_BYTES: usize = 500;
const MAX_FULL_REVIEW_BYTES: usize = 4_000;
const MAX_AUTHOR_BYTES: usize = 80;
const THIN_CRITICS_VOTES: u64 = 20;
const THIN_AUDIENCE_VOTES: u64 = 50;

const DEFAULT_MDBLIST_BASE: &str = "https://api.mdblist.com";
const DEFAULT_TRAKT_BASE: &str = "https://api.trakt.tv";
const DEFAULT_TMDB_BASE: &str = "https://api.themoviedb.org";
const DEFAULT_ANILIST_BASE: &str = "https://graphql.anilist.co";
const USER_AGENT: &str = "VelvetBrain/0.1";

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct StoredPrefs {
    reviews_enabled: bool,
    #[serde(default)]
    rev: u64,
}

#[derive(Default)]
struct ProviderGate {
    cooldown_until: Mutex<Option<Instant>>,
}

impl ProviderGate {
    fn cooling(&self) -> bool {
        self.cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|until| Instant::now() < until)
    }

    fn cool_down(&self, retry_after: Option<Duration>) {
        let wait = retry_after
            .unwrap_or(COOLDOWN_DEFAULT)
            .clamp(COOLDOWN_DEFAULT, COOLDOWN_MAX);
        let target = Instant::now() + wait;
        let mut guard = self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.is_none_or(|cur| target > cur) {
            *guard = Some(target);
        }
    }

    #[cfg(test)]
    fn clear(&self) {
        *self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Shared upstream base URLs (overridable in tests), per-provider failure
/// cooldowns, and bounded fetch concurrency for reception lookups.
pub(crate) struct ReceptionService {
    mdblist_base: RwLock<String>,
    trakt_base: RwLock<String>,
    tmdb_base: RwLock<String>,
    anilist_base: RwLock<String>,
    mdblist_gate: ProviderGate,
    trakt_gate: ProviderGate,
    tmdb_gate: ProviderGate,
    anilist_gate: ProviderGate,
    permits: tokio::sync::Semaphore,
}

impl Default for ReceptionService {
    fn default() -> Self {
        Self {
            mdblist_base: RwLock::new(DEFAULT_MDBLIST_BASE.to_string()),
            trakt_base: RwLock::new(DEFAULT_TRAKT_BASE.to_string()),
            tmdb_base: RwLock::new(DEFAULT_TMDB_BASE.to_string()),
            anilist_base: RwLock::new(DEFAULT_ANILIST_BASE.to_string()),
            mdblist_gate: ProviderGate::default(),
            trakt_gate: ProviderGate::default(),
            tmdb_gate: ProviderGate::default(),
            anilist_gate: ProviderGate::default(),
            permits: tokio::sync::Semaphore::new(MAX_CONCURRENT_FETCHES),
        }
    }
}

impl ReceptionService {
    fn base(lock: &RwLock<String>) -> String {
        lock.read()
            .unwrap_or_else(|e| e.into_inner())
            .trim_end_matches('/')
            .to_string()
    }

    #[cfg(test)]
    pub(crate) fn set_bases(
        &self,
        mdblist: Option<&str>,
        trakt: Option<&str>,
        tmdb: Option<&str>,
        anilist: Option<&str>,
    ) {
        if let Some(v) = mdblist {
            *self.mdblist_base.write().unwrap_or_else(|e| e.into_inner()) = v.to_string();
            self.mdblist_gate.clear();
        }
        if let Some(v) = trakt {
            *self.trakt_base.write().unwrap_or_else(|e| e.into_inner()) = v.to_string();
            self.trakt_gate.clear();
        }
        if let Some(v) = tmdb {
            *self.tmdb_base.write().unwrap_or_else(|e| e.into_inner()) = v.to_string();
            self.tmdb_gate.clear();
        }
        if let Some(v) = anilist {
            *self.anilist_base.write().unwrap_or_else(|e| e.into_inner()) = v.to_string();
            self.anilist_gate.clear();
        }
    }
}

// ---------------------------------------------------------------------------
// Household opt-in flag
// ---------------------------------------------------------------------------

fn parse_stored_prefs(raw: &str) -> ReceptionPrefs {
    match serde_json::from_str::<StoredPrefs>(raw) {
        Ok(stored) => ReceptionPrefs {
            reviews_enabled: stored.reviews_enabled,
            rev: stored.rev,
        },
        Err(err) => {
            tracing::warn!(error = %err, "unreadable reception prefs; answering off");
            ReceptionPrefs::default()
        }
    }
}

pub async fn load_prefs_from_db(db: &velvet_db::VelvetDb) -> Result<ReceptionPrefs> {
    Ok(db
        .kv_get(RECEPTION_REVIEWS_KV_KEY)
        .await?
        .map(|raw| parse_stored_prefs(&raw))
        .unwrap_or_default())
}

pub async fn load_prefs(state: &BrainState) -> Result<ReceptionPrefs> {
    load_prefs_from_db(&state.db).await
}

pub async fn set_reviews_enabled(
    state: &Arc<BrainState>,
    reviews_enabled: bool,
) -> Result<ReceptionPrefs> {
    let _write = state.reception_write.lock().await;
    let current = load_prefs(state).await?;
    if current.reviews_enabled == reviews_enabled {
        state
            .reviews_enabled
            .store(reviews_enabled, Ordering::Release);
        return Ok(current);
    }
    let prefs = ReceptionPrefs {
        reviews_enabled,
        rev: current.rev.saturating_add(1),
    };
    let stored = StoredPrefs {
        reviews_enabled,
        rev: prefs.rev,
    };
    state
        .db
        .kv_set(RECEPTION_REVIEWS_KV_KEY, &serde_json::to_string(&stored)?)
        .await?;
    state
        .reviews_enabled
        .store(reviews_enabled, Ordering::Release);
    state.hub.broadcast_reception_prefs(&prefs);
    Ok(prefs)
}

/// `{"type":"reception_prefs","reviews_enabled":bool,"rev":u64}`.
pub(crate) fn prefs_message(prefs: &ReceptionPrefs) -> String {
    serde_json::json!({
        "type": "reception_prefs",
        "reviews_enabled": prefs.reviews_enabled,
        "rev": prefs.rev,
    })
    .to_string()
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route(
            "/api/v1/reception/settings",
            get(settings_get)
                .post(settings_post)
                .layer(axum::extract::DefaultBodyLimit::max(4 * 1024)),
        )
        .route("/api/v1/media/{id}/reception", get(media_reception))
}

fn no_store_json<T: Serialize>(value: &T) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

async fn settings_get(State(state): State<Arc<BrainState>>) -> Response {
    match load_prefs(&state).await {
        Ok(prefs) => no_store_json(&prefs),
        Err(err) => {
            tracing::warn!(error = %err, "failed to load reception prefs");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "reception settings unavailable",
            )
            .into_response()
        }
    }
}

async fn settings_post(
    State(state): State<Arc<BrainState>>,
    body: std::result::Result<Json<ReceptionPrefsPatch>, JsonRejection>,
) -> Response {
    let Ok(Json(patch)) = body else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "expected {\"reviews_enabled\": true|false}",
        )
        .into_response();
    };
    match set_reviews_enabled(&state, patch.reviews_enabled).await {
        Ok(prefs) => no_store_json(&prefs),
        Err(err) => {
            tracing::warn!(error = %err, "failed to save reception prefs");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "reception settings unavailable",
            )
            .into_response()
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct ReceptionQuery {
    #[serde(default)]
    refresh: Option<String>,
}

fn wants_refresh(raw: Option<&str>) -> bool {
    matches!(raw.map(str::trim), Some("1" | "true" | "yes"))
}

async fn media_reception(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ReceptionQuery>,
) -> std::result::Result<Response, crate::http::ApiError> {
    let media_id = id.trim();
    if media_id.is_empty() || media_id.len() > 256 {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid media id"));
    }
    state.check_media(media_id).await?;
    let refresh = wants_refresh(query.refresh.as_deref());
    let payload = load_media_reception(&state, media_id, refresh).await;
    Ok(no_store_json(&payload))
}

// ---------------------------------------------------------------------------
// Subject resolution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Subject {
    kind: MediaKind,
    tmdb_id: Option<u64>,
    imdb_id: Option<String>,
    anilist_id: Option<u64>,
}

async fn resolve_subject(state: &BrainState, media_id: &str) -> Option<Subject> {
    let mut kind: Option<MediaKind> = None;
    let mut tmdb_id: Option<u64> = None;
    let mut imdb_id: Option<String> = None;
    let mut anilist_id: Option<u64> = None;

    if let Some(rest) = media_id.strip_prefix("movie:") {
        kind = Some(MediaKind::Movie);
        tmdb_id = rest.parse::<u64>().ok().filter(|&v| v > 0);
    } else if let Some(rest) = media_id
        .strip_prefix("series:")
        .or_else(|| media_id.strip_prefix("tv:"))
    {
        kind = Some(MediaKind::Series);
        tmdb_id = rest.parse::<u64>().ok().filter(|&v| v > 0);
    } else if let Some(rest) = media_id.strip_prefix("anime:") {
        kind = Some(MediaKind::Anime);
        tmdb_id = rest.parse::<u64>().ok().filter(|&v| v > 0);
    } else if let Some(rest) = media_id.strip_prefix("al:") {
        kind = Some(MediaKind::Anime);
        anilist_id = rest.parse::<u64>().ok().filter(|&v| v > 0);
    }

    if let Ok(Some(item)) = state.db.get_catalog_item(media_id).await {
        kind = Some(item.kind);
        tmdb_id = tmdb_id.or(item.ids.tmdb);
        imdb_id = imdb_id.or(item.ids.imdb);
    }

    // Also inspect canonical work aliases when `work:<id>` or when some IDs
    // (such as AniList or IMDb) are still missing.
    let work_id = if let Some(rest) = media_id.strip_prefix("work:") {
        rest.parse::<i64>().ok().filter(|&v| v > 0)
    } else if let Some(tid) = tmdb_id {
        let entity_kind = match kind.unwrap_or(MediaKind::Movie) {
            MediaKind::Movie => "movie",
            MediaKind::Series | MediaKind::Anime => "tv",
        };
        state
            .db
            .aliases_for_external("tmdb", entity_kind, &tid.to_string())
            .await
            .ok()
            .and_then(|rows| rows.into_iter().next().map(|a| a.work_id))
    } else if let Some(aid) = anilist_id {
        state
            .db
            .aliases_for_external("anilist", "anime", &aid.to_string())
            .await
            .ok()
            .and_then(|rows| rows.into_iter().next().map(|a| a.work_id))
    } else {
        state
            .db
            .resolve_legacy_media_id(media_id)
            .await
            .ok()
            .flatten()
    };

    if let Some(wid) = work_id
        && let Ok(Some(work)) = state.db.get_work(wid).await
    {
        if !state.wrestling_enabled() && work.domain == velvet_proto::WorkDomain::Wrestling {
            return None;
        }
        kind = kind.or(Some(match work.domain {
            velvet_proto::WorkDomain::Movie => MediaKind::Movie,
            velvet_proto::WorkDomain::Tv | velvet_proto::WorkDomain::Wrestling => MediaKind::Series,
            velvet_proto::WorkDomain::Anime => MediaKind::Anime,
        }));
        if let Ok(aliases) = state.db.get_aliases_for_work(wid).await {
            for alias in aliases {
                match alias.namespace.as_str() {
                    "tmdb" if tmdb_id.is_none() => {
                        tmdb_id = alias.external_id.parse::<u64>().ok().filter(|&v| v > 0);
                    }
                    "imdb" if imdb_id.is_none() => {
                        if alias.external_id.starts_with("tt") {
                            imdb_id = Some(alias.external_id);
                        }
                    }
                    "anilist" if anilist_id.is_none() => {
                        anilist_id = alias.external_id.parse::<u64>().ok().filter(|&v| v > 0);
                    }
                    _ => {}
                }
            }
        }
    }

    let kind = kind?;
    if tmdb_id.is_none() && imdb_id.is_none() && anilist_id.is_none() {
        return None;
    }
    Some(Subject {
        kind,
        tmdb_id,
        imdb_id,
        anilist_id,
    })
}

// ---------------------------------------------------------------------------
// Orchestration: scores + reviews in parallel
// ---------------------------------------------------------------------------

pub(crate) async fn load_media_reception(
    state: &Arc<BrainState>,
    media_id: &str,
    refresh: bool,
) -> MediaReceptionResponse {
    let mdblist_key = state.secret("mdblist");
    let scores_configured = mdblist_key.is_some();
    let reviews_enabled = state.reviews_enabled();

    if !scores_configured && !reviews_enabled {
        return MediaReceptionResponse {
            media_id: media_id.to_string(),
            scores_configured: false,
            reviews_enabled: false,
            scores: None,
            reviews: None,
            scores_error: None,
            reviews_error: None,
        };
    }

    let Some(subject) = resolve_subject(state, media_id).await else {
        return MediaReceptionResponse {
            media_id: media_id.to_string(),
            scores_configured,
            reviews_enabled,
            scores: None,
            reviews: None,
            scores_error: None,
            reviews_error: None,
        };
    };

    let (scores_res, reviews_res) = tokio::join!(
        async {
            if let Some(key) = mdblist_key.as_deref() {
                load_scores(state, &subject, key, refresh).await
            } else {
                (None, None)
            }
        },
        async {
            if reviews_enabled {
                load_reviews(state, &subject, refresh).await
            } else {
                (None, None)
            }
        }
    );

    MediaReceptionResponse {
        media_id: media_id.to_string(),
        scores_configured,
        reviews_enabled,
        scores: scores_res.0,
        reviews: reviews_res.0,
        scores_error: scores_res.1,
        reviews_error: reviews_res.1,
    }
}

fn scores_cache_key(subject: &Subject) -> Option<String> {
    let tmdb_id = subject.tmdb_id?;
    let media_type = match subject.kind {
        MediaKind::Movie => "movie",
        MediaKind::Series | MediaKind::Anime => "show",
    };
    Some(format!("{SCORES_CACHE_PREFIX}{media_type}:{tmdb_id}"))
}

fn reviews_cache_key(subject: &Subject) -> String {
    let tmdb = subject.tmdb_id.unwrap_or(0);
    let al = subject.anilist_id.unwrap_or(0);
    let kind = subject.kind.as_str();
    format!("{REVIEWS_CACHE_PREFIX}{kind}:{tmdb}:{al}")
}

fn format_unix(ts: i64) -> String {
    Utc.timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(Utc::now)
        .to_rfc3339()
}

// ---------------------------------------------------------------------------
// MDBList scores
// ---------------------------------------------------------------------------

async fn load_scores(
    state: &BrainState,
    subject: &Subject,
    api_key: &str,
    refresh: bool,
) -> (Option<ReceptionScoresBlock>, Option<String>) {
    let Some(cache_key) = scores_cache_key(subject) else {
        return (None, None);
    };
    let Some(tmdb_id) = subject.tmdb_id else {
        return (None, None);
    };
    let now = Utc::now().timestamp();
    let cached = state
        .db
        .get_reception_cache(&cache_key, now)
        .await
        .ok()
        .flatten();
    if !refresh
        && let Some(row) = cached.as_ref()
        && row.is_fresh
        && let Ok(block) = serde_json::from_str::<ReceptionScoresBlock>(&row.payload)
    {
        return (Some(block), None);
    }

    match fetch_mdblist_scores(state, subject.kind, tmdb_id, api_key).await {
        FetchOutcome::Ok(items) => {
            let ttl = if items.is_empty() {
                EMPTY_TTL_SECS
            } else {
                HIT_TTL_SECS
            };
            let block = ReceptionScoresBlock {
                items,
                observed_at: format_unix(now),
                stale: false,
            };
            if let Ok(raw) = serde_json::to_string(&block) {
                let _ = state
                    .db
                    .put_reception_cache(&cache_key, "scores", &raw, now, now + ttl)
                    .await;
            }
            (Some(block), None)
        }
        FetchOutcome::Missing => {
            let block = ReceptionScoresBlock {
                items: Vec::new(),
                observed_at: format_unix(now),
                stale: false,
            };
            if let Ok(raw) = serde_json::to_string(&block) {
                let _ = state
                    .db
                    .put_reception_cache(&cache_key, "scores", &raw, now, now + EMPTY_TTL_SECS)
                    .await;
            }
            (Some(block), None)
        }
        FetchOutcome::Unavailable => {
            if let Some(row) = cached
                && let Ok(mut block) = serde_json::from_str::<ReceptionScoresBlock>(&row.payload)
            {
                block.stale = true;
                return (Some(block), None);
            }
            (None, Some("Scores are unavailable right now".into()))
        }
    }
}

enum FetchOutcome<T> {
    Ok(T),
    Missing,
    Unavailable,
}

#[derive(Debug, Deserialize)]
struct MdblistResponse {
    #[serde(default)]
    ratings: Vec<MdblistRating>,
}

#[derive(Debug, Deserialize)]
struct MdblistRating {
    #[serde(default)]
    source: String,
    value: Option<f64>,
    votes: Option<u64>,
}

async fn fetch_mdblist_scores(
    state: &BrainState,
    kind: MediaKind,
    tmdb_id: u64,
    api_key: &str,
) -> FetchOutcome<Vec<ReceptionScore>> {
    if state.reception.mdblist_gate.cooling() {
        return FetchOutcome::Unavailable;
    }
    let Ok(_permit) = state.reception.permits.acquire().await else {
        return FetchOutcome::Unavailable;
    };
    let media_type = match kind {
        MediaKind::Movie => "movie",
        MediaKind::Series | MediaKind::Anime => "show",
    };
    let base = ReceptionService::base(&state.reception.mdblist_base);
    let url = format!("{base}/tmdb/{media_type}/{tmdb_id}");
    let response = state
        .http
        .get(&url)
        .query(&[("apikey", api_key)])
        .timeout(UPSTREAM_TIMEOUT)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await;
    let parsed: FetchOutcome<MdblistResponse> =
        parse_http_json(response, &state.reception.mdblist_gate, "mdblist").await;
    match parsed {
        FetchOutcome::Ok(body) => FetchOutcome::Ok(normalize_mdblist_ratings(body.ratings)),
        FetchOutcome::Missing => FetchOutcome::Missing,
        FetchOutcome::Unavailable => FetchOutcome::Unavailable,
    }
}

fn normalize_mdblist_ratings(raw: Vec<MdblistRating>) -> Vec<ReceptionScore> {
    let mut scores = Vec::new();
    for entry in raw {
        let Some(value) = entry.value.filter(|v| v.is_finite() && *v > 0.0) else {
            continue;
        };
        let source = match entry.source.trim().to_ascii_lowercase().as_str() {
            "tomatoes" => ScoreSource::RtCritics,
            "metacritic" => ScoreSource::Metacritic,
            "rogerebert" | "ebert" => ScoreSource::Ebert,
            "imdb" => ScoreSource::Imdb,
            "tomatoesaudience" | "popcornmeter" => ScoreSource::RtAudience,
            "letterboxd" => ScoreSource::Letterboxd,
            "trakt" => ScoreSource::Trakt,
            "myanimelist" | "mal" => ScoreSource::Mal,
            _ => continue,
        };
        let scale = source.scale();
        let max_val = match scale {
            ScoreScale::Percent | ScoreScale::OutOf100 => 100.0,
            ScoreScale::OutOf10 => 10.0,
            ScoreScale::OutOf5 => 5.0,
            ScoreScale::OutOf4 => 4.0,
        };
        if value > max_val {
            continue;
        }
        let tier = source.tier();
        let votes = entry.votes.filter(|&v| v > 0);
        let thin = match source {
            ScoreSource::Ebert => true,
            _ => match (tier, votes) {
                (ScoreTier::Critics, Some(v)) => v < THIN_CRITICS_VOTES,
                (ScoreTier::Audience, Some(v)) => v < THIN_AUDIENCE_VOTES,
                _ => false,
            },
        };
        if scores.iter().any(|s: &ReceptionScore| s.source == source) {
            continue;
        }
        scores.push(ReceptionScore {
            source,
            tier,
            value: value as f32,
            scale,
            votes,
            thin,
        });
    }
    scores.sort_by_key(|s| s.source.sort_rank());
    scores
}

// ---------------------------------------------------------------------------
// Community reviews (Trakt + TMDb + AniList)
// ---------------------------------------------------------------------------

async fn load_reviews(
    state: &BrainState,
    subject: &Subject,
    refresh: bool,
) -> (Option<ReceptionReviewsBlock>, Option<String>) {
    let cache_key = reviews_cache_key(subject);
    let now = Utc::now().timestamp();
    let cached = state
        .db
        .get_reception_cache(&cache_key, now)
        .await
        .ok()
        .flatten();
    if !refresh
        && let Some(row) = cached.as_ref()
        && row.is_fresh
        && let Ok(block) = serde_json::from_str::<ReceptionReviewsBlock>(&row.payload)
    {
        return (Some(block), None);
    }

    let trakt_key = state.secret("trakt");
    let tmdb_key = state.secret("tmdb");

    let (trakt_res, tmdb_res, anilist_res) = tokio::join!(
        async {
            if let Some(key) = trakt_key.as_deref() {
                Some(fetch_trakt_reviews(state, subject, key).await)
            } else {
                None
            }
        },
        async {
            if let (Some(key), Some(tmdb_id)) = (tmdb_key.as_deref(), subject.tmdb_id) {
                Some(fetch_tmdb_reviews(state, subject.kind, tmdb_id, key).await)
            } else {
                None
            }
        },
        async {
            if let Some(al_id) = subject.anilist_id {
                Some(fetch_anilist_reviews(state, al_id).await)
            } else {
                None
            }
        }
    );

    let mut quick_takes: Vec<ReceptionReview> = Vec::new();
    let mut full_reviews: Vec<ReceptionReview> = Vec::new();
    let mut sources: Vec<ReviewSource> = Vec::new();
    let mut any_ok = false;
    let mut any_failed = false;

    for (src, outcome) in [
        (ReviewSource::Trakt, trakt_res),
        (ReviewSource::Tmdb, tmdb_res),
        (ReviewSource::Anilist, anilist_res),
    ] {
        let Some(outcome) = outcome else { continue };
        match outcome {
            FetchOutcome::Ok((q, f)) => {
                any_ok = true;
                if !q.is_empty() || !f.is_empty() {
                    sources.push(src);
                }
                quick_takes.extend(q);
                full_reviews.extend(f);
            }
            FetchOutcome::Missing => {
                any_ok = true;
            }
            FetchOutcome::Unavailable => {
                any_failed = true;
            }
        }
    }

    if !any_ok && any_failed {
        if let Some(row) = cached
            && let Ok(mut block) = serde_json::from_str::<ReceptionReviewsBlock>(&row.payload)
        {
            block.stale = true;
            return (Some(block), None);
        }
        return (None, Some("Reviews are unavailable right now".into()));
    }

    // Order Quick Takes: most-liked first, while guaranteeing an AniList
    // summary gets a top-2 slot when present alongside Trakt shouts.
    quick_takes.sort_by(|a, b| {
        b.likes
            .unwrap_or(0)
            .cmp(&a.likes.unwrap_or(0))
            .then_with(|| a.id.cmp(&b.id))
    });
    if let Some(al_pos) = quick_takes
        .iter()
        .position(|r| r.source == ReviewSource::Anilist)
        && al_pos > 1
    {
        let summary = quick_takes.remove(al_pos);
        quick_takes.insert(1, summary);
    }
    quick_takes.truncate(MAX_QUICK_TAKES);

    // Order Full Reviews: spoiler-checked sources (Trakt/AniList) by likes/rating
    // first, followed by TMDb (not spoiler-checked).
    full_reviews.sort_by(|a, b| {
        b.spoiler_checked
            .cmp(&a.spoiler_checked)
            .then_with(|| b.likes.unwrap_or(0).cmp(&a.likes.unwrap_or(0)))
            .then_with(|| a.id.cmp(&b.id))
    });
    full_reviews.truncate(MAX_FULL_REVIEWS);

    let ttl = if quick_takes.is_empty() && full_reviews.is_empty() {
        EMPTY_TTL_SECS
    } else {
        HIT_TTL_SECS
    };
    let block = ReceptionReviewsBlock {
        quick_takes,
        full_reviews,
        sources,
        observed_at: format_unix(now),
        stale: false,
        partial_error: any_failed,
    };
    // Avoid caching a degraded partial result for 14 days.
    if !any_failed && let Ok(raw) = serde_json::to_string(&block) {
        let _ = state
            .db
            .put_reception_cache(&cache_key, "reviews", &raw, now, now + ttl)
            .await;
    }
    (Some(block), None)
}

// --- Trakt Comments ---

#[derive(Debug, Deserialize)]
struct TraktSearchHit {
    movie: Option<TraktItemWrap>,
    show: Option<TraktItemWrap>,
}

#[derive(Debug, Deserialize)]
struct TraktItemWrap {
    ids: TraktIds,
}

#[derive(Debug, Deserialize)]
struct TraktIds {
    trakt: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct TraktComment {
    id: u64,
    #[serde(default)]
    comment: String,
    #[serde(default)]
    spoiler: bool,
    #[serde(default)]
    review: bool,
    #[serde(default)]
    likes: u64,
    user_rating: Option<f32>,
    created_at: Option<String>,
    user: Option<TraktUser>,
}

#[derive(Debug, Deserialize)]
struct TraktUser {
    username: Option<String>,
    name: Option<String>,
}

async fn resolve_trakt_target(
    state: &BrainState,
    subject: &Subject,
    client_id: &str,
) -> FetchOutcome<String> {
    if let Some(imdb) = subject.imdb_id.as_deref()
        && imdb.starts_with("tt")
        && imdb[2..].bytes().all(|b| b.is_ascii_digit())
    {
        return FetchOutcome::Ok(imdb.to_string());
    }
    let Some(tmdb_id) = subject.tmdb_id else {
        return FetchOutcome::Missing;
    };
    let search_type = match subject.kind {
        MediaKind::Movie => "movie",
        MediaKind::Series | MediaKind::Anime => "show",
    };
    let kv_key = format!("{TRAKT_ID_KV_PREFIX}{search_type}:{tmdb_id}");
    if let Ok(Some((cached, updated_at))) = state.db.kv_get_with_updated_at(&kv_key).await {
        let ttl = if cached == "none" {
            86_400
        } else {
            30 * 86_400
        };
        if velvet_db::is_fresh(updated_at, Utc::now(), ttl) {
            return if cached == "none" {
                FetchOutcome::Missing
            } else {
                FetchOutcome::Ok(cached)
            };
        }
    }
    if state.reception.trakt_gate.cooling() {
        return FetchOutcome::Unavailable;
    }
    let base = ReceptionService::base(&state.reception.trakt_base);
    let url = format!("{base}/search/tmdb/{tmdb_id}");
    let response = state
        .http
        .get(&url)
        .query(&[("type", search_type)])
        .timeout(UPSTREAM_TIMEOUT)
        .header("trakt-api-key", client_id)
        .header("trakt-api-version", "2")
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await;
    let parsed: FetchOutcome<Vec<TraktSearchHit>> =
        parse_http_json(response, &state.reception.trakt_gate, "trakt").await;
    match parsed {
        FetchOutcome::Ok(hits) => {
            let found = hits.into_iter().find_map(|h| match subject.kind {
                MediaKind::Movie => h.movie.and_then(|m| m.ids.trakt),
                MediaKind::Series | MediaKind::Anime => h.show.and_then(|s| s.ids.trakt),
            });
            match found {
                Some(id) => {
                    let s = id.to_string();
                    let _ = state.db.kv_set(&kv_key, &s).await;
                    FetchOutcome::Ok(s)
                }
                None => {
                    let _ = state.db.kv_set(&kv_key, "none").await;
                    FetchOutcome::Missing
                }
            }
        }
        FetchOutcome::Missing => FetchOutcome::Missing,
        FetchOutcome::Unavailable => FetchOutcome::Unavailable,
    }
}

async fn fetch_trakt_reviews(
    state: &BrainState,
    subject: &Subject,
    client_id: &str,
) -> FetchOutcome<(Vec<ReceptionReview>, Vec<ReceptionReview>)> {
    if state.reception.trakt_gate.cooling() {
        return FetchOutcome::Unavailable;
    }
    let Ok(_permit) = state.reception.permits.acquire().await else {
        return FetchOutcome::Unavailable;
    };
    let target = match resolve_trakt_target(state, subject, client_id).await {
        FetchOutcome::Ok(t) => t,
        FetchOutcome::Missing => return FetchOutcome::Missing,
        FetchOutcome::Unavailable => return FetchOutcome::Unavailable,
    };
    let path_kind = match subject.kind {
        MediaKind::Movie => "movies",
        MediaKind::Series | MediaKind::Anime => "shows",
    };
    let base = ReceptionService::base(&state.reception.trakt_base);
    let url = format!("{base}/{path_kind}/{target}/comments/likes");
    let response = state
        .http
        .get(&url)
        .query(&[("limit", "25")])
        .timeout(UPSTREAM_TIMEOUT)
        .header("trakt-api-key", client_id)
        .header("trakt-api-version", "2")
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await;
    let parsed: FetchOutcome<Vec<TraktComment>> =
        parse_http_json(response, &state.reception.trakt_gate, "trakt").await;
    let comments = match parsed {
        FetchOutcome::Ok(c) => c,
        FetchOutcome::Missing => return FetchOutcome::Missing,
        FetchOutcome::Unavailable => return FetchOutcome::Unavailable,
    };

    let mut quick = Vec::new();
    let mut full = Vec::new();
    for c in comments {
        let cleaned = clean_text(&c.comment);
        if cleaned.is_empty() {
            continue;
        }
        let words = count_words(&cleaned);
        let is_full = c.review || words >= 200;
        let max_bytes = if is_full {
            MAX_FULL_REVIEW_BYTES
        } else {
            MAX_QUICK_TAKE_BYTES
        };
        let body = clamp_text(&cleaned, max_bytes);
        let author = c
            .user
            .and_then(|u| u.username.or(u.name))
            .map(|s| clamp_text(&clean_text(&s), MAX_AUTHOR_BYTES))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Trakt member".into());
        let rating = c
            .user_rating
            .filter(|r| r.is_finite() && *r > 0.0 && *r <= 10.0);
        let item = ReceptionReview {
            id: format!("trakt:{}", c.id),
            tier: if is_full {
                ReviewTier::FullReview
            } else {
                ReviewTier::QuickTake
            },
            source: ReviewSource::Trakt,
            author,
            body,
            segments: Vec::new(),
            rating,
            rating_scale: rating.map(|_| ScoreScale::OutOf10),
            likes: Some(c.likes),
            spoiler: c.spoiler,
            spoiler_checked: true,
            word_count: words,
            created_at: c.created_at,
            related_full_id: None,
        };
        if is_full {
            if full.len() < 8 {
                full.push(item);
            }
        } else if quick.len() < MAX_QUICK_TAKES {
            quick.push(item);
        }
    }
    FetchOutcome::Ok((quick, full))
}

// --- TMDb Reviews ---

#[derive(Debug, Deserialize)]
struct TmdbReviewsPage {
    #[serde(default)]
    results: Vec<TmdbReview>,
}

#[derive(Debug, Deserialize)]
struct TmdbReview {
    #[serde(default)]
    id: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    content: String,
    created_at: Option<String>,
    author_details: Option<TmdbAuthorDetails>,
}

#[derive(Debug, Deserialize)]
struct TmdbAuthorDetails {
    username: Option<String>,
    rating: Option<f32>,
}

async fn fetch_tmdb_reviews(
    state: &BrainState,
    kind: MediaKind,
    tmdb_id: u64,
    api_key: &str,
) -> FetchOutcome<(Vec<ReceptionReview>, Vec<ReceptionReview>)> {
    if state.reception.tmdb_gate.cooling() {
        return FetchOutcome::Unavailable;
    }
    let Ok(_permit) = state.reception.permits.acquire().await else {
        return FetchOutcome::Unavailable;
    };
    let base = ReceptionService::base(&state.reception.tmdb_base);
    let url = format!("{base}/3/{}/{tmdb_id}/reviews", kind.tmdb_path());
    let mut req = state
        .http
        .get(&url)
        .timeout(UPSTREAM_TIMEOUT)
        .header(reqwest::header::USER_AGENT, USER_AGENT);
    if api_key.contains('.') && api_key.len() > 40 {
        req = req.bearer_auth(api_key);
    } else {
        req = req.query(&[("api_key", api_key)]);
    }
    let parsed: FetchOutcome<TmdbReviewsPage> =
        parse_http_json(req.send().await, &state.reception.tmdb_gate, "tmdb").await;
    let page = match parsed {
        FetchOutcome::Ok(p) => p,
        FetchOutcome::Missing => return FetchOutcome::Missing,
        FetchOutcome::Unavailable => return FetchOutcome::Unavailable,
    };

    // TMDb provides no upstream spoiler flag: keep TMDb reviews strictly in
    // Tier 2 (Full Reviews) with `spoiler_checked: false`.
    let mut full = Vec::new();
    for r in page.results.into_iter().take(8) {
        let cleaned = clean_text(&r.content);
        if cleaned.is_empty() {
            continue;
        }
        let words = count_words(&cleaned);
        let body = clamp_text(&cleaned, MAX_FULL_REVIEW_BYTES);
        let author_raw = if !r.author.trim().is_empty() {
            r.author
        } else {
            r.author_details
                .as_ref()
                .and_then(|d| d.username.clone())
                .unwrap_or_else(|| "TMDb member".into())
        };
        let rating = r
            .author_details
            .and_then(|d| d.rating)
            .filter(|v| v.is_finite() && *v > 0.0 && *v <= 10.0);
        let id = if r.id.trim().is_empty() {
            format!("tmdb:{tmdb_id}:{}", full.len())
        } else {
            format!("tmdb:{}", r.id.trim())
        };
        full.push(ReceptionReview {
            id,
            tier: ReviewTier::FullReview,
            source: ReviewSource::Tmdb,
            author: clamp_text(&clean_text(&author_raw), MAX_AUTHOR_BYTES),
            body,
            segments: Vec::new(),
            rating,
            rating_scale: rating.map(|_| ScoreScale::OutOf10),
            likes: None,
            spoiler: false,
            spoiler_checked: false,
            word_count: words,
            created_at: r.created_at,
            related_full_id: None,
        });
    }
    FetchOutcome::Ok((Vec::new(), full))
}

// --- AniList GraphQL Reviews ---

const ANILIST_REVIEWS_QUERY: &str = "query ($id: Int) {
  Media(id: $id, type: ANIME) {
    reviews(sort: RATING_DESC, perPage: 8) {
      nodes {
        id
        summary
        body
        score
        rating
        createdAt
        user { name }
      }
    }
  }
}";

#[derive(Debug, Deserialize)]
struct AnilistResp {
    data: Option<AnilistData>,
}

#[derive(Debug, Deserialize)]
struct AnilistData {
    #[serde(rename = "Media")]
    media: Option<AnilistMedia>,
}

#[derive(Debug, Deserialize)]
struct AnilistMedia {
    reviews: Option<AnilistReviewPage>,
}

#[derive(Debug, Deserialize)]
struct AnilistReviewPage {
    #[serde(default)]
    nodes: Vec<AnilistReviewNode>,
}

#[derive(Debug, Deserialize)]
struct AnilistReviewNode {
    id: u64,
    summary: Option<String>,
    body: Option<String>,
    score: Option<f32>,
    rating: Option<u64>,
    #[serde(rename = "createdAt")]
    created_at: Option<i64>,
    user: Option<AnilistUser>,
}

#[derive(Debug, Deserialize)]
struct AnilistUser {
    name: Option<String>,
}

async fn fetch_anilist_reviews(
    state: &BrainState,
    anilist_id: u64,
) -> FetchOutcome<(Vec<ReceptionReview>, Vec<ReceptionReview>)> {
    if state.reception.anilist_gate.cooling() {
        return FetchOutcome::Unavailable;
    }
    let Ok(_permit) = state.reception.permits.acquire().await else {
        return FetchOutcome::Unavailable;
    };
    let url = ReceptionService::base(&state.reception.anilist_base);
    let payload = serde_json::json!({
        "query": ANILIST_REVIEWS_QUERY,
        "variables": { "id": anilist_id },
    });
    let response = state
        .http
        .post(&url)
        .timeout(UPSTREAM_TIMEOUT)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .json(&payload)
        .send()
        .await;
    let parsed: FetchOutcome<AnilistResp> =
        parse_http_json(response, &state.reception.anilist_gate, "anilist").await;
    let resp = match parsed {
        FetchOutcome::Ok(r) => r,
        FetchOutcome::Missing => return FetchOutcome::Missing,
        FetchOutcome::Unavailable => return FetchOutcome::Unavailable,
    };
    let Some(nodes) = resp
        .data
        .and_then(|d| d.media)
        .and_then(|m| m.reviews)
        .map(|r| r.nodes)
    else {
        return FetchOutcome::Missing;
    };

    let mut quick = Vec::new();
    let mut full = Vec::new();
    for node in nodes {
        let author = node
            .user
            .and_then(|u| u.name)
            .map(|s| clamp_text(&clean_text(&s), MAX_AUTHOR_BYTES))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "AniList member".into());
        let rating = node
            .score
            .filter(|s| s.is_finite() && *s > 0.0 && *s <= 100.0);
        let created_at = node.created_at.map(format_unix);
        let full_id = format!("anilist:full:{}", node.id);
        let mut has_full = false;

        if let Some(raw_body) = node.body.as_deref() {
            let cleaned = clean_text(raw_body);
            if !cleaned.is_empty() {
                let words = count_words(&cleaned);
                let clamped = clamp_text(&cleaned, MAX_FULL_REVIEW_BYTES);
                let segments = parse_inline_spoilers(&clamped);
                full.push(ReceptionReview {
                    id: full_id.clone(),
                    tier: ReviewTier::FullReview,
                    source: ReviewSource::Anilist,
                    author: author.clone(),
                    body: clamped,
                    segments,
                    rating,
                    rating_scale: rating.map(|_| ScoreScale::OutOf100),
                    likes: node.rating,
                    spoiler: false,
                    spoiler_checked: true,
                    word_count: words,
                    created_at: created_at.clone(),
                    related_full_id: None,
                });
                has_full = true;
            }
        }

        if let Some(raw_summary) = node.summary.as_deref() {
            let cleaned = clean_text(raw_summary);
            if !cleaned.is_empty() {
                let words = count_words(&cleaned);
                let clamped = clamp_text(&cleaned, MAX_QUICK_TAKE_BYTES);
                let segments = parse_inline_spoilers(&clamped);
                quick.push(ReceptionReview {
                    id: format!("anilist:summary:{}", node.id),
                    tier: ReviewTier::QuickTake,
                    source: ReviewSource::Anilist,
                    author,
                    body: clamped,
                    segments,
                    rating,
                    rating_scale: rating.map(|_| ScoreScale::OutOf100),
                    likes: node.rating,
                    spoiler: false,
                    spoiler_checked: true,
                    word_count: words,
                    created_at,
                    related_full_id: has_full.then_some(full_id),
                });
            }
        }
    }
    FetchOutcome::Ok((quick, full))
}

// ---------------------------------------------------------------------------
// HTTP + text helpers
// ---------------------------------------------------------------------------

async fn parse_http_json<T: DeserializeOwned>(
    response: std::result::Result<reqwest::Response, reqwest::Error>,
    gate: &ProviderGate,
    label: &'static str,
) -> FetchOutcome<T> {
    let response = match response {
        Ok(r) => r,
        Err(err) => {
            tracing::debug!(provider = label, error = %err.without_url(), "reception request failed");
            gate.cool_down(None);
            return FetchOutcome::Unavailable;
        }
    };
    let status = response.status();
    if status == StatusCode::NOT_FOUND {
        return FetchOutcome::Missing;
    }
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        let retry_after = parse_retry_after(response.headers());
        tracing::debug!(
            provider = label,
            status = status.as_u16(),
            "reception upstream throttled/error"
        );
        gate.cool_down(retry_after);
        return FetchOutcome::Unavailable;
    }
    if !status.is_success() {
        tracing::debug!(
            provider = label,
            status = status.as_u16(),
            "reception upstream rejected request"
        );
        gate.cool_down(None);
        return FetchOutcome::Unavailable;
    }
    let Some(bytes) = read_bounded_body(response).await else {
        gate.cool_down(None);
        return FetchOutcome::Unavailable;
    };
    match serde_json::from_slice::<T>(&bytes) {
        Ok(parsed) => FetchOutcome::Ok(parsed),
        Err(err) => {
            tracing::debug!(provider = label, error = %err, "reception response parse failed");
            FetchOutcome::Unavailable
        }
    }
}

async fn read_bounded_body(mut response: reqwest::Response) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if out.len().saturating_add(chunk.len()) > MAX_UPSTREAM_BODY {
            return None;
        }
        out.extend_from_slice(&chunk);
    }
    Some(out)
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
    let dt: DateTime<chrono::FixedOffset> = DateTime::parse_from_rfc2822(raw).ok()?;
    dt.signed_duration_since(Utc::now()).to_std().ok()
}

fn clean_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_FULL_REVIEW_BYTES));
    let mut prev_space = false;
    let mut prev_newline = 0u8;
    for ch in raw.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            if prev_newline < 2 && !out.is_empty() {
                out.push('\n');
                prev_newline += 1;
                prev_space = false;
            }
            continue;
        }
        if ch.is_control() {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() && prev_newline == 0 {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        prev_space = false;
        prev_newline = 0;
        out.push(ch);
    }
    out.trim().to_string()
}

fn clamp_text(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut cut = max_bytes.saturating_sub(1);
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let slice = text[..cut].trim_end();
    // Step back to a word boundary when close so clamped text reads naturally.
    let tidy = match slice.rfind(char::is_whitespace) {
        Some(idx) if idx + 32 >= slice.len() => slice[..idx].trim_end(),
        _ => slice,
    };
    format!("{tidy}…")
}

fn count_words(text: &str) -> u32 {
    u32::try_from(text.split_whitespace().count()).unwrap_or(u32::MAX)
}

/// Split AniList inline spoiler tags (`~!hidden text!~`) into structured
/// segments. Returns an empty `Vec` when no valid spoiler spans are present so
/// plain reviews stay compact on the wire.
pub(crate) fn parse_inline_spoilers(text: &str) -> Vec<ReviewSegment> {
    if !text.contains("~!") {
        return Vec::new();
    }
    let mut segments = Vec::new();
    let mut rest = text;
    let mut found_spoiler = false;
    while let Some(start) = rest.find("~!") {
        let before = &rest[..start];
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("!~") else {
            break;
        };
        if !before.is_empty() {
            segments.push(ReviewSegment::Text {
                text: before.to_string(),
            });
        }
        let hidden = after_open[..end].trim();
        if !hidden.is_empty() {
            found_spoiler = true;
            segments.push(ReviewSegment::Spoiler {
                text: hidden.to_string(),
            });
        }
        rest = &after_open[end + 2..];
    }
    if !found_spoiler {
        return Vec::new();
    }
    if !rest.is_empty() {
        segments.push(ReviewSegment::Text {
            text: rest.to_string(),
        });
    }
    segments
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use tokio::net::TcpListener;

    #[test]
    fn inline_spoilers_parse_cleanly() {
        assert!(parse_inline_spoilers("No spoilers here.").is_empty());
        assert!(parse_inline_spoilers("Unclosed ~!tag stays plain").is_empty());
        let segs = parse_inline_spoilers(
            "Quiet hallway — especially when ~!Frieren walks north!~ at dusk.",
        );
        assert_eq!(
            segs,
            vec![
                ReviewSegment::Text {
                    text: "Quiet hallway — especially when ".into()
                },
                ReviewSegment::Spoiler {
                    text: "Frieren walks north".into()
                },
                ReviewSegment::Text {
                    text: " at dusk.".into()
                },
            ]
        );
    }

    #[test]
    fn mdblist_normalization_preserves_native_scales_and_flags_thin_samples() {
        let scores = normalize_mdblist_ratings(vec![
            MdblistRating {
                source: "tmdb".into(),
                value: Some(8.1),
                votes: Some(5000),
            },
            MdblistRating {
                source: "letterboxd".into(),
                value: Some(4.4),
                votes: Some(2_100_000),
            },
            MdblistRating {
                source: "tomatoes".into(),
                value: Some(92.0),
                votes: Some(458),
            },
            MdblistRating {
                source: "rogerebert".into(),
                value: Some(3.5),
                votes: Some(1),
            },
            MdblistRating {
                source: "imdb".into(),
                value: Some(8.5),
                votes: Some(12),
            },
        ]);
        assert_eq!(scores.len(), 4);
        assert_eq!(scores[0].source, ScoreSource::RtCritics);
        assert!(!scores[0].thin);
        assert_eq!(scores[1].source, ScoreSource::Ebert);
        assert!(scores[1].thin);
        assert_eq!(scores[2].source, ScoreSource::Imdb);
        assert!(scores[2].thin);
        assert_eq!(scores[3].source, ScoreSource::Letterboxd);
        assert_eq!(scores[3].scale, ScoreScale::OutOf5);
    }

    async fn spawn_mock_upstream(app: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn reception_enforces_byok_opt_in_and_merges_sources_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::BrainConfig {
            bind_addr: "127.0.0.1:0".into(),
            data_dir: dir.path().to_path_buf(),
            plugins_dir: dir.path().join("plugins"),
            secrets_path: dir.path().join("secrets.toml"),
            require_auth: false,
            ..Default::default()
        };
        let secrets = velvet_plugins::SecretConfig {
            tmdb_api_key: Some("tmdb-test-key".into()),
            trakt_client_id: Some("trakt-test-id".into()),
            ..Default::default()
        };

        let state = Arc::new(BrainState::new(config, secrets).await.unwrap());

        let mock = Router::new()
            .route(
                "/tmdb/movie/693134",
                get(|| async {
                    Json(serde_json::json!({
                        "ratings": [
                            {"source": "tomatoes", "value": 92, "votes": 458},
                            {"source": "metacritic", "value": 79, "votes": 62},
                            {"source": "imdb", "value": 8.5, "votes": 580000},
                            {"source": "tomatoesaudience", "value": 95, "votes": 10000},
                            {"source": "letterboxd", "value": 4.4, "votes": 2100000},
                            {"source": "trakt", "value": 86, "votes": 34000}
                        ]
                    }))
                }),
            )
            .route(
                "/search/tmdb/693134",
                get(|| async {
                    Json(serde_json::json!([{"movie": {"ids": {"trakt": 725216}}}]))
                }),
            )
            .route(
                "/movies/725216/comments/likes",
                get(|| async {
                    Json(serde_json::json!([
                        {
                            "id": 1,
                            "comment": "Villeneuve shoots the worm ride like a liturgy.",
                            "spoiler": false,
                            "review": false,
                            "likes": 1284,
                            "user_rating": 10,
                            "user": {"username": "sandwalker"}
                        },
                        {
                            "id": 2,
                            "comment": "The Feyd duel strips the score completely.",
                            "spoiler": true,
                            "review": false,
                            "likes": 962,
                            "user_rating": 9,
                            "user": {"username": "arrakis_dawn"}
                        },
                        {
                            "id": 3,
                            "comment": "A deep long-form take on power and prophecy.",
                            "spoiler": false,
                            "review": true,
                            "likes": 412,
                            "user_rating": 9,
                            "user": {"username": "marcus_v"}
                        }
                    ]))
                }),
            )
            .route(
                "/3/movie/693134/reviews",
                get(|| async {
                    Json(serde_json::json!({
                        "results": [
                            {
                                "id": "r1",
                                "author": "cinema_notes",
                                "content": "A staggering technical achievement with sound design that shakes the room.",
                                "author_details": {"rating": 8.0}
                            }
                        ]
                    }))
                }),
            )
            .route(
                "/anilist",
                post(|| async {
                    Json(serde_json::json!({
                        "data": {
                            "Media": {
                                "reviews": {
                                    "nodes": [
                                        {
                                            "id": 99,
                                            "summary": "Quiet and resonant.",
                                            "body": "When ~!Frieren walks north!~ everything lands.",
                                            "score": 92,
                                            "rating": 164,
                                            "createdAt": 1700000000,
                                            "user": {"name": "kuro_k"}
                                        }
                                    ]
                                }
                            }
                        }
                    }))
                }),
            );
        let base = spawn_mock_upstream(mock).await;
        state.reception.set_bases(
            Some(&base),
            Some(&base),
            Some(&base),
            Some(&format!("{base}/anilist")),
        );

        // 1. Default off + no MDBList key => zero scores, zero reviews.
        let empty = load_media_reception(&state, "movie:693134", false).await;
        assert!(!empty.scores_configured);
        assert!(!empty.reviews_enabled);
        assert!(empty.scores.is_none());
        assert!(empty.reviews.is_none());

        // 2. Add MDBList key + enable community reviews.
        state.secrets.write().unwrap().mdblist_api_key = Some("mdb-test-key".into());
        let prefs = set_reviews_enabled(&state, true).await.unwrap();
        assert!(prefs.reviews_enabled);
        assert_eq!(prefs.rev, 1);

        let full = load_media_reception(&state, "movie:693134", false).await;
        assert!(full.scores_configured);
        assert!(full.reviews_enabled);
        let scores = full.scores.expect("scores present");
        assert_eq!(scores.items.len(), 6);
        assert_eq!(scores.items[0].source, ScoreSource::RtCritics);
        assert_eq!(scores.items[4].source, ScoreSource::Letterboxd);

        let reviews = full.reviews.expect("reviews present");
        assert_eq!(reviews.quick_takes.len(), 2);
        assert_eq!(reviews.quick_takes[0].author, "sandwalker");
        assert!(!reviews.quick_takes[0].spoiler);
        assert_eq!(reviews.quick_takes[1].author, "arrakis_dawn");
        assert!(reviews.quick_takes[1].spoiler);
        assert_eq!(reviews.full_reviews.len(), 2);
        let tmdb_rev = reviews
            .full_reviews
            .iter()
            .find(|r| r.source == ReviewSource::Tmdb)
            .expect("tmdb full review");
        assert!(!tmdb_rev.spoiler_checked);

        // 3. AniList inline spoiler parsing works end-to-end.
        let anime = load_media_reception(&state, "al:154587", false).await;
        let al_reviews = anime.reviews.expect("anilist reviews");
        assert_eq!(al_reviews.quick_takes.len(), 1);
        assert_eq!(
            al_reviews.quick_takes[0].related_full_id.as_deref(),
            Some("anilist:full:99")
        );
        assert_eq!(al_reviews.full_reviews[0].segments.len(), 3);
        assert!(matches!(
            al_reviews.full_reviews[0].segments[1],
            ReviewSegment::Spoiler { .. }
        ));
    }

    #[tokio::test]
    async fn reception_http_routes_settings_no_store_and_stale_fallback() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::BrainConfig {
            bind_addr: "127.0.0.1:0".into(),
            data_dir: dir.path().to_path_buf(),
            plugins_dir: dir.path().join("plugins"),
            secrets_path: dir.path().join("secrets.toml"),
            require_auth: false,
            ..Default::default()
        };
        let secrets = velvet_plugins::SecretConfig {
            mdblist_api_key: Some("mdb-http-key".into()),
            tmdb_api_key: Some("tmdb-http-key".into()),
            ..Default::default()
        };

        let state = Arc::new(BrainState::new(config, secrets).await.unwrap());
        let fail_upstream = Arc::new(AtomicBool::new(false));
        let fail_flag = fail_upstream.clone();
        let mock = Router::new().route(
            "/tmdb/movie/693134",
            get(move || {
                let fail_flag = fail_flag.clone();
                async move {
                    if fail_flag.load(Ordering::Relaxed) {
                        return (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({"error": "upstream down"})),
                        );
                    }
                    (
                        axum::http::StatusCode::OK,
                        Json(serde_json::json!({
                            "ratings": [
                                {"source": "tomatoes", "value": 92, "votes": 458},
                                {"source": "imdb", "value": 8.5, "votes": 580000}
                            ]
                        })),
                    )
                }
            }),
        );
        let upstream_base = spawn_mock_upstream(mock).await;
        state.reception.set_bases(
            Some(&upstream_base),
            Some(&upstream_base),
            Some(&upstream_base),
            Some(&format!("{upstream_base}/anilist")),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = state.clone();
        tokio::spawn(async move {
            let _ = crate::http::serve(listener, served).await;
        });

        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // Default GET settings => off + no-store
        let res = client
            .get(format!("{base}/api/v1/reception/settings"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::OK);
        assert_eq!(
            res.headers()
                .get(axum::http::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let prefs: velvet_proto::ReceptionPrefs = res.json().await.unwrap();
        assert!(!prefs.reviews_enabled);

        // Empty PATCH => 400
        let bad = client
            .post(format!("{base}/api/v1/reception/settings"))
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), reqwest::StatusCode::BAD_REQUEST);

        // Toggle reviews ON => persists without touching household:prefs:v1
        let toggled = client
            .post(format!("{base}/api/v1/reception/settings"))
            .json(&serde_json::json!({"reviews_enabled": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(toggled.status(), reqwest::StatusCode::OK);
        let prefs: velvet_proto::ReceptionPrefs = toggled.json().await.unwrap();
        assert!(prefs.reviews_enabled);
        assert!(
            state
                .db
                .kv_get("household:prefs:v1")
                .await
                .unwrap()
                .is_none(),
            "toggling reception reviews must never write household:prefs:v1"
        );

        // Prime cache via HTTP GET
        let first = client
            .get(format!("{base}/api/v1/media/movie:693134/reception"))
            .send()
            .await
            .unwrap();
        assert_eq!(first.status(), reqwest::StatusCode::OK);
        assert_eq!(
            first
                .headers()
                .get(axum::http::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let body: velvet_proto::MediaReceptionResponse = first.json().await.unwrap();
        assert!(body.scores_configured);
        assert_eq!(body.scores.as_ref().unwrap().items.len(), 2);

        // Force upstream 500 + ?refresh=1 => falls back cleanly to stale cached scores
        fail_upstream.store(true, Ordering::Relaxed);
        let stale = client
            .get(format!(
                "{base}/api/v1/media/movie:693134/reception?refresh=1"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(stale.status(), reqwest::StatusCode::OK);
        let body: velvet_proto::MediaReceptionResponse = stale.json().await.unwrap();
        let scores = body.scores.expect("stale fallback scores preserved");
        assert!(scores.stale);
        assert_eq!(scores.items.len(), 2);
    }
}
