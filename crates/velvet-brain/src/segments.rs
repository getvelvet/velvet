//! File-local structural timelines with separately cached online markers.
//! IntroDB timestamps are available under the ODbL (introdb.app).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::{StatusCode, header};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use velvet_db::{EpisodeHint, Resolution};
use velvet_proto::timeline::{TimelineInput, TimelineMarker};
use velvet_proto::{
    AliasSpan, AliasState, EpisodeSegmentsResponse, SegmentKind, SegmentSource, SkipSegment,
};

use crate::{BrainState, episode_map};

const INTRODB_ORIGIN: &str = "https://api.introdb.app";
const ANISKIP_ORIGIN: &str = "https://api.aniskip.com";
const MAX_EPISODE_DURATION_MS: u64 = 86_400_000;
const DURATION_GUARD_MS: u64 = 15_000;
const EOF_TOLERANCE_MS: u64 = 250;
const MAX_ANISKIP_PER_MINUTE: usize = 90;
const CACHE_SLOTS: u16 = 2048;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);
const UPSTREAM_TIMEOUT: Duration = Duration::from_millis(2500);
const MAX_BODY_BYTES: usize = 64 * 1024;
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const FAILURE_BACKOFF: Duration = Duration::from_secs(30);
const DEFAULT_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_COOLDOWN: Duration = Duration::from_secs(HOUR);
const MAX_EPISODE_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

pub(crate) struct SegmentService {
    client: reqwest::Client,
    origin: String,
    aniskip_origin: String,
    requests: Mutex<Requests>,
}

#[derive(Default)]
struct Requests {
    in_flight: HashMap<String, watch::Receiver<Option<EpisodeSegmentsResponse>>>,
    episode_in_flight: HashMap<(u64, u16, u16), watch::Receiver<Option<EpisodeSegmentsResponse>>>,
    failures: HashMap<String, Instant>,
    cooldown: [Option<Instant>; 2],
    aniskip_starts: VecDeque<Instant>,
}

#[derive(Serialize, Deserialize)]
struct CacheEntry {
    response: EpisodeSegmentsResponse,
    confirmed_absent: bool,
}

impl CacheEntry {
    fn ttl(&self) -> u64 {
        if self.is_positive() {
            7 * DAY
        } else if self.confirmed_absent {
            DAY
        } else {
            6 * HOUR
        }
    }

    fn can_serve_stale(&self, updated_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
        self.is_positive() && velvet_db::is_fresh(updated_at, now, 30 * DAY)
    }

    fn is_positive(&self) -> bool {
        !self.response.segments.is_empty() || !self.response.timeline.is_empty()
    }

    fn empty() -> Self {
        Self {
            response: EpisodeSegmentsResponse::default(),
            confirmed_absent: false,
        }
    }
}

enum FetchError {
    Transient,
    RateLimited(Duration),
}

impl SegmentService {
    pub(crate) fn new() -> reqwest::Result<Self> {
        Self::with_origins(INTRODB_ORIGIN, ANISKIP_ORIGIN)
    }

    #[cfg(test)]
    fn with_origin(origin: &str) -> reqwest::Result<Self> {
        Self::with_origins(origin, origin)
    }

    fn with_origins(origin: &str, aniskip_origin: &str) -> reqwest::Result<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(UPSTREAM_TIMEOUT)
            .connect_timeout(Duration::from_secs(1))
            .user_agent(concat!("Velvet/", env!("VELVET_VERSION")))
            .build()?;
        Ok(Self {
            client,
            origin: origin.to_owned(),
            aniskip_origin: aniskip_origin.to_owned(),
            requests: Mutex::default(),
        })
    }

    async fn fetch(
        &self,
        imdb_id: &str,
        season: u16,
        episode: u16,
    ) -> Result<CacheEntry, FetchError> {
        let response = self
            .client
            .get(format!("{}/segments", self.origin))
            .query(&[("imdb_id", imdb_id)])
            .query(&[("season", season), ("episode", episode)])
            .send()
            .await
            .map_err(|_| FetchError::Transient)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(CacheEntry::empty());
        }
        let body = upstream_body(response, false).await?;
        parse_segments(&body, imdb_id, season, episode).ok_or(FetchError::Transient)
    }

    async fn fetch_aniskip(
        &self,
        mal_id: u64,
        episode: u32,
        seconds: u64,
    ) -> Result<CacheEntry, FetchError> {
        let response = self
            .client
            .get(format!(
                "{}/v2/skip-times/{mal_id}/{episode}",
                self.aniskip_origin
            ))
            .query(&["op", "ed", "recap", "mixed-op", "mixed-ed"].map(|kind| ("types[]", kind)))
            .query(&[("episodeLength", seconds)])
            .send()
            .await
            .map_err(|_| FetchError::Transient)?;
        let absent = response.status() == StatusCode::NOT_FOUND;
        let body = upstream_body(response, absent).await?;
        parse_aniskip(&body, absent).ok_or(FetchError::Transient)
    }

    fn refresh(
        &self,
        key: String,
        provider: usize,
        refresh: impl FnOnce(watch::Sender<Option<EpisodeSegmentsResponse>>),
    ) -> Option<watch::Receiver<Option<EpisodeSegmentsResponse>>> {
        let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = requests.in_flight.get(&key) {
            return Some(active.clone());
        }
        let now = Instant::now();
        requests.failures.retain(|_, until| *until > now);
        if requests.cooldown[provider].is_some_and(|until| until > now)
            || requests.in_flight.len() >= 64
            || requests.failures.contains_key(&key)
        {
            return None;
        }
        if provider == 1 {
            while requests
                .aniskip_starts
                .front()
                .is_some_and(|start| now - *start >= Duration::from_secs(60))
            {
                requests.aniskip_starts.pop_front();
            }
            if requests.aniskip_starts.len() == MAX_ANISKIP_PER_MINUTE {
                return None;
            }
            requests.aniskip_starts.push_back(now);
        }
        let (sender, receiver) = watch::channel(None);
        requests.in_flight.insert(key, receiver.clone());
        refresh(sender);
        Some(receiver)
    }

    fn finish_refresh(&self, key: String, provider: usize, outcome: Result<(), FetchError>) {
        let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        requests.in_flight.remove(&key);
        let now = Instant::now();
        match outcome {
            Ok(()) => {}
            Err(FetchError::Transient) => {
                requests.failures.insert(key, now + FAILURE_BACKOFF);
            }
            Err(FetchError::RateLimited(delay)) => {
                let until = now + delay.min(MAX_COOLDOWN);
                requests.cooldown[provider] =
                    Some(requests.cooldown[provider].map_or(until, |current| current.max(until)));
            }
        }
    }
    fn begin_episode(
        &self,
        key: (u64, u16, u16),
        start: impl FnOnce(watch::Sender<Option<EpisodeSegmentsResponse>>),
    ) -> watch::Receiver<Option<EpisodeSegmentsResponse>> {
        let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(active) = requests.episode_in_flight.get(&key) {
            return active.clone();
        }
        let (sender, receiver) = watch::channel(None);
        requests.episode_in_flight.insert(key, receiver.clone());
        start(sender);
        receiver
    }

    fn finish_episode(&self, key: (u64, u16, u16)) {
        let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        requests.episode_in_flight.remove(&key);
    }
}

async fn intro_segments(
    state: &Arc<BrainState>,
    tmdb_id: u64,
    season: u16,
    episode: u16,
) -> EpisodeSegmentsResponse {
    if !state.config.segments_online {
        return EpisodeSegmentsResponse::default();
    }
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    let ep_key = (tmdb_id, season, episode);
    let worker = state.clone();
    // Coalesce concurrent cold lookups by (tmdb_id, season, episode) before
    // TMDb external_ids and Cinemeta episode mapping run.
    let mut rx = state.segments.begin_episode(ep_key, |sender| {
        tokio::spawn(async move {
            struct EpisodeFlightGuard {
                state: Arc<BrainState>,
                key: (u64, u16, u16),
            }
            impl Drop for EpisodeFlightGuard {
                fn drop(&mut self) {
                    self.state.segments.finish_episode(self.key);
                }
            }
            let _guard = EpisodeFlightGuard {
                state: worker.clone(),
                key: ep_key,
            };
            let result = async {
                let resolved = timeout_at(deadline, async {
                    let imdb_id = series_imdb_id(&worker, tmdb_id).await?;
                    let mapped = episode_map::resolve_episode_for_segments(
                        &worker, &imdb_id, tmdb_id, season, episode,
                    )
                    .await?;
                    Some((imdb_id, mapped))
                })
                .await;
                let Ok(Some((imdb_id, mapped))) = resolved else {
                    return EpisodeSegmentsResponse::default();
                };
                cached_segments(&worker, imdb_id, mapped.season, mapped.episode, deadline).await
            }
            .await;
            let _ = sender.send(Some(result));
        });
    });
    if let Some(existing) = rx.borrow().clone() {
        return existing;
    }
    let _ = timeout_at(deadline, rx.changed()).await;
    rx.borrow().clone().unwrap_or_default()
}

async fn series_imdb_id(state: &BrainState, tmdb_id: u64) -> Option<String> {
    let (imdb_id, _) = state
        .imdb_and_tmdb_for_media(&format!("series:{tmdb_id}"))
        .await;
    if let Some(imdb_id) = imdb_id
        .map(|id| id.trim().to_owned())
        .filter(|id| episode_map::is_valid_imdb_id(id))
    {
        return Some(imdb_id);
    }
    let key = format!("segments:v1:external-id:tmdb:{tmdb_id}");
    if let Ok(Some((id, updated_at))) = state.db.kv_get_with_updated_at(&key).await
        && velvet_db::is_fresh(updated_at, Utc::now(), 7 * DAY)
        && episode_map::is_valid_imdb_id(&id)
    {
        return Some(id);
    }
    #[derive(Deserialize)]
    struct ExternalIds {
        imdb_id: Option<String>,
    }
    let raw = state
        .tmdb_get_text(&format!("/tv/{tmdb_id}/external_ids"), &[])
        .await
        .ok()?;
    let imdb_id = serde_json::from_str::<ExternalIds>(&raw).ok()?.imdb_id?;
    if !episode_map::is_valid_imdb_id(&imdb_id) {
        return None;
    }
    let _ = state.db.kv_set(&key, &imdb_id).await;
    Some(imdb_id)
}

#[derive(Serialize, Deserialize)]
struct CacheSlot<T> {
    key: String,
    entry: T,
}

pub(crate) fn segment_cache_slot(key: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, key.as_bytes());
    let slot = u16::from_be_bytes(digest.as_ref()[..2].try_into().unwrap()) % CACHE_SLOTS;
    let provider = if key.starts_with("segments:v1:aniskip:") {
        "aniskip"
    } else {
        "introdb"
    };
    format!("segments:v2:slots:{provider}:{slot}")
}

async fn read_cache(state: &BrainState, key: &str) -> Option<(CacheEntry, DateTime<Utc>)> {
    let (raw, updated_at) = state
        .db
        .kv_get_with_updated_at(&segment_cache_slot(key))
        .await
        .ok()??;
    let slot: CacheSlot<CacheEntry> = serde_json::from_str(&raw).ok()?;
    (slot.key == key).then_some((slot.entry, updated_at))
}

async fn store_cache(state: &BrainState, key: &str, entry: &CacheEntry) {
    let slot = CacheSlot {
        key: key.to_owned(),
        entry,
    };
    if let Ok(raw) = serde_json::to_string(&slot) {
        let _ = state.db.kv_set(&segment_cache_slot(key), &raw).await;
    }
}

enum ProviderQuery {
    IntroDb(String, u16, u16),
    AniSkip(u64, u32, u64),
}

impl ProviderQuery {
    fn key_and_index(&self) -> (String, usize) {
        match self {
            Self::IntroDb(id, season, episode) => (
                format!("segments:v2:introdb:imdb:{id}:{season}:{episode}"),
                0,
            ),
            Self::AniSkip(id, episode, seconds) => (
                format!("segments:v1:aniskip:mal:{id}:{episode}:{seconds}"),
                1,
            ),
        }
    }

    async fn fetch(self, service: &SegmentService) -> Result<CacheEntry, FetchError> {
        match self {
            Self::IntroDb(id, season, episode) => service.fetch(&id, season, episode).await,
            Self::AniSkip(id, episode, seconds) => {
                service.fetch_aniskip(id, episode, seconds).await
            }
        }
    }
}

async fn cached_segments(
    state: &Arc<BrainState>,
    imdb_id: String,
    season: u16,
    episode: u16,
    deadline: Instant,
) -> EpisodeSegmentsResponse {
    cached_provider(
        state,
        ProviderQuery::IntroDb(imdb_id, season, episode),
        deadline,
    )
    .await
}

struct RefreshFlight {
    state: Arc<BrainState>,
    key: String,
    provider: usize,
    outcome: Result<(), FetchError>,
}

impl RefreshFlight {
    fn finish(mut self, outcome: Result<(), FetchError>) {
        self.outcome = outcome;
    }
}

impl Drop for RefreshFlight {
    fn drop(&mut self) {
        self.state.segments.finish_refresh(
            std::mem::take(&mut self.key),
            self.provider,
            std::mem::replace(&mut self.outcome, Ok(())),
        );
    }
}

async fn cached_provider(
    state: &Arc<BrainState>,
    query: ProviderQuery,
    deadline: Instant,
) -> EpisodeSegmentsResponse {
    let (key, provider) = query.key_and_index();
    let mut fallback = EpisodeSegmentsResponse::default();
    if let Ok(Some((entry, updated_at))) = timeout_at(deadline, read_cache(state, &key)).await {
        let now = Utc::now();
        if velvet_db::is_fresh(updated_at, now, entry.ttl()) {
            return entry.response;
        }
        if entry.can_serve_stale(updated_at, now) {
            fallback = entry.response;
        }
    }

    if Instant::now() >= deadline {
        return fallback;
    }
    let Some(mut result) = state.segments.refresh(key.clone(), provider, |sender| {
        let flight = RefreshFlight {
            state: state.clone(),
            key,
            provider,
            outcome: Err(FetchError::Transient),
        };
        // Keep the shared fetch alive even if its first HTTP caller disconnects.
        tokio::spawn(async move {
            let worker = &flight.state;
            let key = &flight.key;
            let fetched = timeout_at(deadline, async {
                // A previous refresh can complete between the initial cache
                // read and this worker acquiring the in-flight slot.
                if let Some((entry, updated_at)) = read_cache(worker, key).await
                    && velvet_db::is_fresh(updated_at, Utc::now(), entry.ttl())
                {
                    return Ok((entry, false));
                }
                query
                    .fetch(&worker.segments)
                    .await
                    .map(|entry| (entry, true))
            })
            .await
            .unwrap_or(Err(FetchError::Transient));
            let outcome = match fetched {
                Ok((entry, from_upstream)) => {
                    // Publish the fetched response to waiting callers before
                    // persisting to SQLite so DB lock contention cannot push
                    // an already-resolved lookup past the caller deadline.
                    let response = entry.response.clone();
                    let _ = sender.send(Some(response));
                    if from_upstream {
                        store_cache(worker, key, &entry).await;
                    }
                    Ok(())
                }
                Err(error) => Err(error),
            };
            flight.finish(outcome);
        });
    }) else {
        return fallback;
    };

    // Listen until the shared fetch completes or our own lookup budget expires.
    // On expiry, still return any previous positive cache entry.
    let _ = timeout_at(deadline, result.changed()).await;
    result.borrow().clone().unwrap_or(fallback)
}

fn retry_after(value: &str) -> Option<Duration> {
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = DateTime::parse_from_rfc2822(value).ok()?;
    Some((date.to_utc() - Utc::now()).to_std().unwrap_or_default())
}

#[derive(Deserialize)]
struct IntroDbPayload {
    imdb_id: Option<String>,
    season: Option<u16>,
    episode: Option<u16>,
    intro: Option<RawSegment>,
    recap: Option<RawSegment>,
    outro: Option<RawSegment>,
    post_credits: Option<RawSegment>,
    reference_duration_ms: Option<f64>,
    episode_duration_ms: Option<f64>,
    #[serde(default)]
    no_intro: bool,
    #[serde(default)]
    no_recap: bool,
    #[serde(default)]
    no_outro: bool,
}

#[derive(Deserialize)]
struct RawSegment {
    start_ms: Option<f64>,
    end_ms: Option<f64>,
    start_sec: Option<f64>,
    end_sec: Option<f64>,
}

fn timestamp(ms: Option<f64>, seconds: Option<f64>) -> Option<u64> {
    let millis = ms.or_else(|| seconds.map(|value| value * 1000.0))?;
    (0.0..=MAX_EPISODE_MS)
        .contains(&millis)
        .then(|| millis.round() as u64)
}

impl RawSegment {
    fn bounds(&self) -> (Option<u64>, Option<u64>) {
        (
            timestamp(self.start_ms, self.start_sec),
            timestamp(self.end_ms, self.end_sec),
        )
    }
}

fn parse_segments(body: &[u8], imdb_id: &str, season: u16, episode: u16) -> Option<CacheEntry> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let object = value.as_object()?;
    if ![
        "intro",
        "recap",
        "outro",
        "post_credits",
        "no_intro",
        "no_recap",
        "no_outro",
    ]
    .iter()
    .any(|key| object.contains_key(*key))
    {
        return None;
    }
    let payload: IntroDbPayload = IntroDbPayload::deserialize(&value).ok()?;
    if (object.contains_key("imdb_id") && payload.imdb_id.as_deref() != Some(imdb_id))
        || (object.contains_key("season") && payload.season != Some(season))
        || (object.contains_key("episode") && payload.episode != Some(episode))
    {
        return None;
    }

    let mut segments = Vec::new();
    for (kind, raw, absent) in [
        (SegmentKind::Recap, payload.recap, payload.no_recap),
        (SegmentKind::Intro, payload.intro, payload.no_intro),
    ] {
        if !absent
            && let Some(raw) = raw
            && let (Some(start_ms), Some(end_ms)) = raw.bounds()
            && end_ms > start_ms
        {
            segments.push(SkipSegment {
                kind,
                source: SegmentSource::IntroDb,
                start_ms,
                end_ms,
            });
        }
    }
    let reference_duration_ms = timestamp(
        payload
            .reference_duration_ms
            .or(payload.episode_duration_ms),
        None,
    )
    .filter(|value| *value > 0);
    let mut timeline = Vec::new();
    let mut outro_start_ms = None;
    for (kind, raw) in [
        (
            SegmentKind::Credits,
            payload.outro.filter(|_| !payload.no_outro),
        ),
        (SegmentKind::PostCredits, payload.post_credits),
    ] {
        let Some(raw) = raw else { continue };
        let (start, end) = raw.bounds();
        if let (Some(start_ms), Some(end_ms)) = (start, end)
            && start_ms < end_ms
        {
            timeline.push(marker(
                kind,
                SegmentSource::IntroDb,
                start_ms,
                end_ms,
                reference_duration_ms,
                false,
            ));
        } else if kind == SegmentKind::Credits
            && ((raw.end_ms.is_none() && raw.end_sec.is_none())
                || (start.is_some() && start == end))
        {
            outro_start_ms = start.filter(|start| *start > 0);
        }
    }
    Some(CacheEntry {
        response: EpisodeSegmentsResponse {
            segments,
            outro_start_ms,
            timeline,
            reference_duration_ms,
            ..Default::default()
        },
        confirmed_absent: payload.no_intro && payload.no_recap,
    })
}

async fn upstream_body(
    mut response: reqwest::Response,
    allow_not_found: bool,
) -> Result<Vec<u8>, FetchError> {
    match response.status() {
        StatusCode::TOO_MANY_REQUESTS => {
            let delay = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(retry_after)
                .unwrap_or(DEFAULT_COOLDOWN);
            return Err(FetchError::RateLimited(delay));
        }
        StatusCode::NOT_FOUND if allow_not_found => {}
        status if status.is_success() => {}
        _ => return Err(FetchError::Transient),
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_BODY_BYTES as u64)
    {
        return Err(FetchError::Transient);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| FetchError::Transient)? {
        if chunk.len() > MAX_BODY_BYTES - body.len() {
            return Err(FetchError::Transient);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Deserialize)]
struct AniSkipPayload {
    found: bool,
    results: Vec<AniSkipResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AniSkipResult {
    skip_type: String,
    interval: AniSkipInterval,
    episode_length: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AniSkipInterval {
    start_time: f64,
    end_time: f64,
}

fn parse_aniskip(body: &[u8], absent: bool) -> Option<CacheEntry> {
    let payload: AniSkipPayload = serde_json::from_slice(body).ok()?;
    if absent == payload.found || payload.found == payload.results.is_empty() {
        return None;
    }
    let timeline = payload
        .results
        .into_iter()
        .filter_map(|result| {
            let kind = match result.skip_type.as_str() {
                "op" | "mixed-op" => SegmentKind::Intro,
                "ed" | "mixed-ed" => SegmentKind::Credits,
                "recap" => SegmentKind::Recap,
                _ => return None,
            };
            let start = timestamp(None, Some(result.interval.start_time))?;
            let end = timestamp(None, Some(result.interval.end_time))?;
            let reference = timestamp(None, result.episode_length).filter(|value| *value > 0);
            (start < end).then(|| {
                marker(
                    kind,
                    SegmentSource::AniSkip,
                    start,
                    end,
                    reference,
                    result.skip_type.starts_with("mixed-"),
                )
            })
        })
        .collect();
    Some(CacheEntry {
        response: EpisodeSegmentsResponse {
            timeline,
            ..Default::default()
        },
        confirmed_absent: absent,
    })
}

fn marker(
    kind: SegmentKind,
    source: SegmentSource,
    start_ms: u64,
    end_ms: u64,
    reference_duration_ms: Option<u64>,
    display_only: bool,
) -> TimelineMarker {
    TimelineMarker {
        interval: SkipSegment {
            kind,
            source,
            start_ms,
            end_ms,
        },
        reference_duration_ms,
        display_only,
    }
}

#[derive(Default, Deserialize)]
pub(crate) struct TimelineQuery {
    pub actual_duration_ms: Option<u64>,
    pub mal_id: Option<u64>,
    pub mal_episode: Option<u32>,
}

impl TimelineQuery {
    pub(crate) fn valid(&self) -> bool {
        self.actual_duration_ms
            .is_none_or(|value| (1..=MAX_EPISODE_DURATION_MS).contains(&value))
            && matches!(
                (self.mal_id, self.mal_episode),
                (None, None) | (Some(1..), Some(1..))
            )
    }
}

pub(crate) fn valid_input(input: &TimelineInput) -> bool {
    input.chapters.len() <= 256
        && input.user_markers.len() <= 64
        && input.chapters.iter().all(|chapter| {
            chapter.title.len() <= 256 && !chapter.title.chars().any(char::is_control)
        })
}

pub(crate) async fn episode_timeline(
    state: &Arc<BrainState>,
    (tmdb_id, season, episode): (u64, u16, u16),
    query: TimelineQuery,
    input: TimelineInput,
) -> EpisodeSegmentsResponse {
    if crate::wrestling::weekly_show_by_tmdb(tmdb_id).is_some() {
        // No intro / skip databases cover wrestling: local markers only, and
        // never an Up Next card.
        return wrestling_guard(merge_timeline(
            EpisodeSegmentsResponse::default(),
            EpisodeSegmentsResponse::default(),
            input,
            query.actual_duration_ms,
        ));
    }
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    let (intro, ani) = if state.config.segments_online {
        tokio::join!(intro_segments(state, tmdb_id, season, episode), async {
            let Some(duration) = query.actual_duration_ms else {
                return EpisodeSegmentsResponse::default();
            };
            let coordinates = if let Some(explicit) = query.mal_id.zip(query.mal_episode) {
                Some(explicit)
            } else {
                timeout_at(deadline, mal_coordinates(state, tmdb_id, season, episode))
                    .await
                    .ok()
                    .flatten()
            };
            let Some((id, episode)) = coordinates else {
                return EpisodeSegmentsResponse::default();
            };
            let seconds = (((duration + 2500) / 5000) * 5).max(1);
            cached_provider(
                state,
                ProviderQuery::AniSkip(id, episode, seconds),
                deadline,
            )
            .await
        })
    } else {
        Default::default()
    };
    merge_timeline(intro, ani, input, query.actual_duration_ms)
}

/// Work-native timeline composer for `GET|POST /api/v1/works/{work_id}/units/{unit}/timeline`.
/// Runs AniSkip directly via a confirmed MAL alias (zero TMDb required), runs
/// IntroDB only when a confirmed TMDb coordinate exists, and merges local
/// chapters + user markers through the exact same ±15s duration guard and
/// `suppress_up_next` post-credits logic as [`episode_timeline`].
pub(crate) async fn work_timeline(
    state: &Arc<BrainState>,
    mal_coords: Option<(u64, u32)>,
    tmdb_fallback: Option<(u64, u16, u16)>,
    query: TimelineQuery,
    input: TimelineInput,
) -> EpisodeSegmentsResponse {
    let deadline = Instant::now() + LOOKUP_TIMEOUT;
    let (intro, ani) = if state.config.segments_online {
        tokio::join!(
            async {
                match tmdb_fallback {
                    Some((tmdb_id, s, e)) if tmdb_id > 0 && s > 0 && e > 0 => {
                        intro_segments(state, tmdb_id, s, e).await
                    }
                    _ => EpisodeSegmentsResponse::default(),
                }
            },
            async {
                let Some(duration) = query.actual_duration_ms else {
                    return EpisodeSegmentsResponse::default();
                };
                let Some((id, episode)) = query.mal_id.zip(query.mal_episode).or(mal_coords) else {
                    return EpisodeSegmentsResponse::default();
                };
                let seconds = (((duration + 2500) / 5000) * 5).max(1);
                cached_provider(
                    state,
                    ProviderQuery::AniSkip(id, episode, seconds),
                    deadline,
                )
                .await
            }
        )
    } else {
        Default::default()
    };
    merge_timeline(intro, ani, input, query.actual_duration_ms)
}

/// Every wrestling timeline suppresses Up Next: its "credits" are a
/// main-event finish or a post-match angle, never something to slide a
/// next-episode card over.
pub(crate) fn wrestling_guard(mut timeline: EpisodeSegmentsResponse) -> EpisodeSegmentsResponse {
    timeline.suppress_up_next = true;
    timeline.outro_start_ms = None;
    timeline
}

fn from_work(span: Option<AliasSpan>, unit: u32) -> Option<u32> {
    let Some(span) = span else { return Some(unit) };
    let start = span.ep_start.unwrap_or(1);
    let offset = unit.checked_sub(span.work_ep_start.unwrap_or(1))?;
    let translated = start.checked_add(offset)?;
    (translated > 0 && span.ep_end.is_none_or(|end| translated <= end)).then_some(translated)
}

async fn mal_coordinates(
    state: &BrainState,
    tmdb: u64,
    season: u16,
    episode: u16,
) -> Option<(u64, u32)> {
    let number = u32::from(episode);
    let Resolution::Resolved(resolved) = state
        .db
        .resolve_work(
            "tmdb",
            "tv",
            &tmdb.to_string(),
            Some(EpisodeHint::new(Some(season), Some(number))),
        )
        .await
        .ok()?
    else {
        return None;
    };
    if resolved.alias.state != AliasState::Confirmed {
        return None;
    }
    let span = resolved.alias.span?;
    if !span.covers(Some(season), Some(number)) {
        return None;
    }
    let relative = match (span.ep_start, span.season, span.work_ep_start) {
        (Some(_), _, _) => span.relative_episode(number)?,
        (None, Some(s), None) if s == season => number,
        _ => return None,
    };
    let mut coordinates = None;
    for alias in state.db.get_aliases_for_work(resolved.work_id).await.ok()? {
        if alias.namespace != "mal" {
            continue;
        }
        let Some(episode) = from_work(alias.span, relative) else {
            continue;
        };
        if alias.state == AliasState::Contested {
            return None;
        }
        if alias.state != AliasState::Confirmed {
            continue;
        }
        let id = alias.external_id.parse::<u64>().ok().filter(|id| *id > 0)?;
        let pair = (id, episode);
        if coordinates.is_some_and(|existing| existing != pair) {
            return None;
        }
        coordinates = Some(pair);
    }
    coordinates
}

fn source_order(source: SegmentSource) -> u8 {
    match source {
        SegmentSource::User => 0,
        SegmentSource::Chapter => 1,
        SegmentSource::IntroDb => 2,
        SegmentSource::AniSkip => 3,
    }
}

fn duration_mismatch(reference: Option<u64>, actual: Option<u64>) -> bool {
    reference
        .zip(actual)
        .is_some_and(|(reference, actual)| reference.abs_diff(actual) > DURATION_GUARD_MS)
}

fn outro_in_window(start: u64, actual: Option<u64>) -> bool {
    start > 0
        && actual.is_none_or(|duration| {
            start.saturating_mul(100) >= duration * 55
                && duration
                    .checked_sub(start)
                    .is_some_and(|tail| (15_000..=300_000).contains(&tail))
        })
}

fn merge_timeline(
    intro: EpisodeSegmentsResponse,
    ani: EpisodeSegmentsResponse,
    mut input: TimelineInput,
    actual: Option<u64>,
) -> EpisodeSegmentsResponse {
    let limit = actual.unwrap_or(MAX_EPISODE_DURATION_MS);
    let fit = |start: u64, end: &mut u64| {
        if *end > limit && actual.is_some() && *end - limit <= EOF_TOLERANCE_MS {
            *end = limit;
        }
        start < *end && *end <= limit
    };
    input
        .chapters
        .retain_mut(|chapter| fit(chapter.start_ms, &mut chapter.end_ms));
    input
        .chapters
        .sort_by_key(|chapter| (chapter.start_ms, chapter.end_ms, chapter.index));
    let mut rejected_sources = Vec::new();
    let mut candidates = intro.timeline;
    let mut intro_segments = intro.segments;
    // IntroDB sometimes gives the recap and intro a partial overlap.
    // Shorten the recap so legacy clients keep both skip actions without
    // extending either interval or sending overlapping output.
    if let [recap, opening] = intro_segments.as_mut_slice()
        && recap.kind == SegmentKind::Recap
        && opening.kind == SegmentKind::Intro
        && recap.start_ms < opening.start_ms
        && recap.end_ms < opening.end_ms
        && recap.end_ms > opening.start_ms
        && fit(opening.start_ms, &mut opening.end_ms)
    {
        recap.end_ms = opening.start_ms;
    }
    candidates.extend(intro_segments.into_iter().map(|interval| TimelineMarker {
        interval,
        reference_duration_ms: intro.reference_duration_ms,
        display_only: false,
    }));
    candidates.extend(ani.timeline);
    candidates.retain_mut(|candidate| {
        if duration_mismatch(candidate.reference_duration_ms, actual) {
            if !rejected_sources.contains(&candidate.interval.source) {
                rejected_sources.push(candidate.interval.source);
            }
            return false;
        }
        fit(candidate.interval.start_ms, &mut candidate.interval.end_ms)
    });
    let raw_outro = if intro.outro_start_ms.is_some()
        && duration_mismatch(intro.reference_duration_ms, actual)
    {
        if !rejected_sources.contains(&SegmentSource::IntroDb) {
            rejected_sources.push(SegmentSource::IntroDb);
        }
        None
    } else {
        intro
            .outro_start_ms
            .filter(|start| outro_in_window(*start, actual))
    };
    rejected_sources.sort_by_key(|source| source_order(*source));

    let mixed: std::collections::HashSet<_> = candidates
        .iter()
        .filter(|candidate| candidate.display_only)
        .map(|candidate| {
            (
                candidate.interval.kind,
                candidate.interval.start_ms,
                candidate.interval.end_ms,
            )
        })
        .collect();
    for candidate in &mut candidates {
        let interval = &candidate.interval;
        if interval.source == SegmentSource::AniSkip
            && mixed.contains(&(interval.kind, interval.start_ms, interval.end_ms))
        {
            candidate.display_only = true;
        }
    }
    candidates.extend(input.chapters.iter().filter_map(|chapter| {
        let kind = chapter.kind?;
        Some(marker(
            kind,
            SegmentSource::Chapter,
            chapter.start_ms,
            chapter.end_ms,
            None,
            kind == SegmentKind::Scene,
        ))
    }));
    candidates.extend(input.user_markers.into_iter().filter_map(|mut item| {
        fit(item.start_ms, &mut item.end_ms).then(|| {
            marker(
                item.kind,
                SegmentSource::User,
                item.start_ms,
                item.end_ms,
                None,
                item.kind == SegmentKind::Scene,
            )
        })
    }));
    // Structural overlap can hide an interval in the rendered timeline, but
    // validated narrative after the credits still stops automatic advance.
    let has_post_credits = candidates.iter().any(|candidate| {
        !candidate.display_only && candidate.interval.kind == SegmentKind::PostCredits
    });
    let latest_preview = candidates
        .iter()
        .filter(|candidate| {
            !candidate.display_only && candidate.interval.kind == SegmentKind::Preview
        })
        .map(|candidate| candidate.interval.start_ms)
        .max();
    candidates.sort_by_key(|candidate| {
        let interval = &candidate.interval;
        let drift = actual.map_or(0, |duration| {
            candidate
                .reference_duration_ms
                .map_or(u64::MAX, |reference| reference.abs_diff(duration))
        });
        (
            candidate.display_only,
            source_order(interval.source),
            drift,
            interval.start_ms,
            std::cmp::Reverse(interval.end_ms - interval.start_ms),
            interval.kind,
            candidate.reference_duration_ms,
        )
    });

    let mut selected: Vec<TimelineMarker> = Vec::new();
    let mut winning_source = HashMap::new();
    for candidate in candidates {
        let interval = &candidate.interval;
        if winning_source
            .get(&interval.kind)
            .is_some_and(|source| *source != interval.source)
            || selected.iter().any(|other| {
                interval.start_ms < other.interval.end_ms
                    && other.interval.start_ms < interval.end_ms
            })
        {
            continue;
        }
        winning_source.insert(interval.kind, interval.source);
        selected.push(candidate);
    }
    selected.sort_by_key(|candidate| {
        (
            candidate.interval.start_ms,
            candidate.interval.end_ms,
            candidate.interval.kind,
        )
    });
    let latest_credits = selected
        .iter()
        .filter(|marker| !marker.display_only && marker.interval.kind == SegmentKind::Credits)
        .map(|marker| &marker.interval)
        .max_by_key(|interval| interval.end_ms);
    let credits_end = latest_credits.map(|interval| interval.end_ms).or(raw_outro);
    let suppress_up_next = has_post_credits
        || latest_preview
            .zip(credits_end)
            .is_some_and(|(start, end)| start >= end)
        || latest_credits
            .zip(actual)
            .is_some_and(|(credits, duration)| duration - credits.end_ms > DURATION_GUARD_MS);
    let outro_start_ms = if suppress_up_next {
        None
    } else {
        match latest_credits {
            Some(credits) => outro_in_window(credits.start_ms, actual).then_some(credits.start_ms),
            None => raw_outro,
        }
    };
    let mut segments = Vec::new();
    for kind in [SegmentKind::Recap, SegmentKind::Intro] {
        if let Some(marker) = selected
            .iter()
            .find(|marker| !marker.display_only && marker.interval.kind == kind)
        {
            segments.push(marker.interval.clone());
        }
    }
    segments.sort_by_key(|interval| interval.start_ms);
    let mut references = selected
        .iter()
        .filter_map(|marker| marker.reference_duration_ms);
    let reference_duration_ms = references
        .next()
        .filter(|first| references.all(|candidate| candidate == *first));
    EpisodeSegmentsResponse {
        segments,
        outro_start_ms,
        chapters: input.chapters,
        timeline: selected,
        reference_duration_ms,
        rejected_sources,
        suppress_up_next,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::body::{Body, Bytes};
    use axum::extract::Request;
    use axum::response::Response;
    use axum::{Router, routing::get};

    const IMDB: &str = "tt1234567";
    const KEY: &str = "segments:v2:introdb:imdb:tt1234567:1:1";
    const POSITIVE: &str = r#"{
        "imdb_id":"tt1234567","season":1,"episode":1,
        "recap":{"start_ms":0,"end_ms":22400},
        "intro":{"start_sec":24.5,"end_sec":58},
        "outro":{"start_ms":3395000}
    }"#;

    fn parse(body: &str) -> Option<CacheEntry> {
        parse_segments(body.as_bytes(), IMDB, 1, 1)
    }

    #[test]
    fn parses_nullable_ranges_and_applies_all_three_cache_lifetimes() {
        let positive = parse(POSITIVE).unwrap();
        assert_eq!(positive.ttl(), 7 * DAY);
        assert_eq!(positive.response.outro_start_ms, Some(3395000));
        assert_eq!(
            positive.response.segments,
            [
                SkipSegment {
                    kind: SegmentKind::Recap,
                    source: SegmentSource::IntroDb,
                    start_ms: 0,
                    end_ms: 22400
                },
                SkipSegment {
                    kind: SegmentKind::Intro,
                    source: SegmentSource::IntroDb,
                    start_ms: 24500,
                    end_ms: 58000
                }
            ]
        );
        let absent =
            parse(r#"{"intro":null,"recap":null,"no_intro":true,"no_recap":true}"#).unwrap();
        assert_eq!(absent.ttl(), DAY);
        assert_eq!(absent.response, EpisodeSegmentsResponse::default());

        let outro_only =
            parse(r#"{"outro":{"start_ms":1000,"end_ms":null},"no_recap":true}"#).unwrap();
        assert_eq!(outro_only.ttl(), 6 * HOUR);
        assert_eq!(outro_only.response.outro_start_ms, Some(1000));
        let now = Utc::now();
        assert!(positive.can_serve_stale(now - chrono::Duration::days(29), now));
        assert!(!positive.can_serve_stale(now - chrono::Duration::days(31), now));
        assert!(!outro_only.can_serve_stale(now, now));
    }

    #[test]
    fn rejects_mismatched_echoes_and_drops_invalid_ranges() {
        for malformed in [
            r#"{"intro":null,"imdb_id":"tt7654321"}"#,
            r#"{"intro":null,"season":2}"#,
            r#"{"intro":null,"episode":2}"#,
            r#"{"intro":null,"episode":null}"#,
            r#"{"intro":{"start_ms":NaN,"end_ms":14}}"#,
            r#"{"error":"internal error"}"#,
        ] {
            assert!(parse(malformed).is_none(), "{malformed}");
        }
        for invalid in [
            r#"{"intro":{"start_ms":-1,"end_ms":4000}}"#,
            r#"{"recap":{"start_ms":3000,"end_ms":3000}}"#,
            r#"{"intro":{"start_ms":3000,"end_ms":1e20}}"#,
            r#"{"outro":{"start_ms":0,"end_ms":null}}"#,
            r#"{"outro":{"start_ms":1000},"no_outro":true}"#,
        ] {
            let entry = parse(invalid).unwrap();
            assert_eq!(
                entry.response,
                EpisodeSegmentsResponse::default(),
                "{invalid}"
            );
            assert_eq!(entry.ttl(), 6 * HOUR);
        }
    }

    async fn start_mock(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (origin, server)
    }

    async fn test_brain(dir: &std::path::Path, origin: &str) -> Arc<BrainState> {
        let config = crate::config::BrainConfig {
            data_dir: dir.to_owned(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("secrets.toml"),
            ..Default::default()
        };
        let mut brain = BrainState::new(config, velvet_plugins::SecretConfig::default())
            .await
            .unwrap();
        brain.segments = SegmentService::with_origin(origin).unwrap();
        brain
            .db
            .kv_set("segments:v1:external-id:tmdb:42", IMDB)
            .await
            .unwrap();
        brain
            .db
            .kv_set(
                "cinemeta:series:tt1234567",
                r#"[{"s":1,"e":1},{"s":2,"e":1}]"#,
            )
            .await
            .unwrap();
        Arc::new(brain)
    }

    #[tokio::test]
    async fn coalesces_concurrent_fetches_and_serves_the_durable_cache() {
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let app = Router::new().route(
            "/segments",
            get(move |request: Request| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(
                        request.uri().query().unwrap(),
                        "imdb_id=tt1234567&season=1&episode=1"
                    );
                    assert!(
                        request.headers()[header::USER_AGENT]
                            .to_str()
                            .unwrap()
                            .starts_with("Velvet/")
                    );
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    POSITIVE
                }
            }),
        );
        let (origin, server) = start_mock(app).await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_brain(dir.path(), &origin).await;
        let (a, b, c) = tokio::join!(
            intro_segments(&state, 42, 1, 1),
            intro_segments(&state, 42, 1, 1),
            intro_segments(&state, 42, 1, 1),
        );
        let expected = parse(POSITIVE).unwrap().response;
        assert_eq!(a, expected);
        assert_eq!(b, expected);
        assert_eq!(c, expected);
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert!(read_cache(&state, KEY).await.is_some());
        assert_eq!(
            intro_segments(&state, 42, 1, 2).await,
            EpisodeSegmentsResponse::default()
        );
        assert_eq!(count.load(Ordering::Relaxed), 1);
        drop(state);

        server.abort();
        let restarted = test_brain(dir.path(), &origin).await;
        assert_eq!(intro_segments(&restarted, 42, 1, 1).await, expected);
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn preserves_stale_positive_on_5xx_and_honors_backoff_and_global_rate_limit() {
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        let app = Router::new().route(
            "/segments",
            get(move |request: Request| {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::Relaxed);
                    if request.uri().query().unwrap().ends_with("episode=1") {
                        Response::builder().status(503).body(Body::empty()).unwrap()
                    } else {
                        Response::builder()
                            .status(429)
                            .header("retry-after", "120")
                            .body(Body::empty())
                            .unwrap()
                    }
                }
            }),
        );
        let (origin, server) = start_mock(app).await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_brain(dir.path(), &origin).await;
        let positive = parse(POSITIVE).unwrap();
        let raw = serde_json::to_string(&CacheSlot {
            key: KEY.into(),
            entry: &positive,
        })
        .unwrap();
        let updated_at = Utc::now() - chrono::Duration::days(8);
        let db_path = dir.path().join("velvet.db");
        let db = turso::Builder::new_local(db_path.to_str().unwrap())
            .build()
            .await
            .unwrap();
        let conn = db.connect().unwrap();
        conn.execute(
            "INSERT INTO brain_kv(key, value, updated_at) VALUES (?1, ?2, ?3)",
            (
                segment_cache_slot(KEY),
                raw.clone(),
                updated_at.to_rfc3339(),
            ),
        )
        .await
        .unwrap();

        for _ in 0..2 {
            let result = intro_segments(&state, 42, 1, 1).await;
            assert_eq!(result, positive.response);
        }
        let persisted = state
            .db
            .kv_get_with_updated_at(&segment_cache_slot(KEY))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(persisted, (raw, updated_at));
        assert_eq!(count.load(Ordering::Relaxed), 1);

        for episode in [2, 3] {
            let result = cached_segments(
                &state,
                IMDB.to_owned(),
                1,
                episode,
                Instant::now() + LOOKUP_TIMEOUT,
            )
            .await;
            assert_eq!(result, EpisodeSegmentsResponse::default());
        }
        assert_eq!(count.load(Ordering::Relaxed), 2);
        let requests = state.segments.requests.lock().unwrap();
        assert!(requests.cooldown[0].unwrap() > Instant::now() + Duration::from_secs(90));
        server.abort();
    }

    #[tokio::test]
    async fn rejects_redirects_and_enforces_the_cap_without_content_length() {
        let app = Router::new()
            .route(
                "/segments",
                get(|request: Request| async move {
                    if request.uri().query().unwrap().ends_with("episode=1") {
                        return Response::builder()
                            .status(302)
                            .header("location", "/redirected")
                            .body(Body::empty())
                            .unwrap();
                    }
                    let chunk = Bytes::from(vec![b' '; MAX_BODY_BYTES / 2]);
                    let chunks = [
                        Ok::<_, std::io::Error>(chunk.clone()),
                        Ok(chunk),
                        Ok(Bytes::from_static(br#"{"intro":null,"recap":null}"#)),
                    ];
                    Response::new(Body::from_stream(futures::stream::iter(chunks)))
                }),
            )
            .route("/redirected", get(|| async { POSITIVE }));
        let (origin, server) = start_mock(app).await;
        let service = SegmentService::with_origin(&origin).unwrap();
        assert!(matches!(
            service.fetch(IMDB, 1, 1).await,
            Err(FetchError::Transient)
        ));
        assert!(matches!(
            service.fetch(IMDB, 1, 2).await,
            Err(FetchError::Transient)
        ));
        server.abort();
    }
    #[test]
    fn guards_external_lengths_at_both_boundaries_without_retiming_local_markers() {
        use velvet_proto::timeline::{ChapterMarker, UserMarker};

        let actual = 1_400_000_u64;
        for difference in [14_999_i64, 15_000, 15_001, -14_999, -15_000, -15_001] {
            let reference = actual.checked_add_signed(difference).unwrap();
            let intro = parse(&format!(
                r#"{{"intro":{{"start_ms":10000,"end_ms":40000}},
                "outro":{{"start_ms":1330000}},"reference_duration_ms":{reference}}}"#
            ))
            .unwrap()
            .response;
            let aniskip = EpisodeSegmentsResponse {
                timeline: vec![marker(
                    SegmentKind::Recap,
                    SegmentSource::AniSkip,
                    0,
                    9_000,
                    Some(reference),
                    false,
                )],
                ..Default::default()
            };
            let merged = merge_timeline(
                intro.clone(),
                aniskip.clone(),
                TimelineInput {
                    chapters: vec![ChapterMarker {
                        index: 2,
                        title: "Scene".into(),
                        start_ms: 60_000,
                        end_ms: 90_000,
                        kind: Some(SegmentKind::Scene),
                    }],
                    user_markers: vec![UserMarker {
                        kind: SegmentKind::Preview,
                        start_ms: 1_370_000,
                        end_ms: 1_390_000,
                    }],
                },
                Some(actual),
            );
            let rejected = difference.unsigned_abs() > 15_000;
            assert_eq!(merged.segments.len(), if rejected { 0 } else { 2 });
            assert_eq!(
                merged.rejected_sources,
                if rejected {
                    vec![SegmentSource::IntroDb, SegmentSource::AniSkip]
                } else {
                    vec![]
                }
            );
            assert_eq!(merged.chapters.len(), 1);
            assert_eq!(merged.suppress_up_next, !rejected);
            assert_eq!(
                merge_timeline(intro, aniskip, TimelineInput::default(), None)
                    .segments
                    .len(),
                2
            );
        }
    }

    #[test]
    fn preserves_chapters_and_prioritizes_user_and_chapter_with_touching_bounds() {
        use velvet_proto::timeline::{ChapterMarker, UserMarker};
        let chapter = |index, title: &str, start_ms, end_ms, kind| ChapterMarker {
            index,
            title: title.into(),
            start_ms,
            end_ms,
            kind,
        };
        let intro = parse(
            r#"{"intro":{"start_ms":25000,"end_ms":70000},"recap":{"start_ms":0,"end_ms":20000}}"#,
        )
        .unwrap()
        .response;
        let ani = EpisodeSegmentsResponse {
            timeline: vec![marker(
                SegmentKind::Intro,
                SegmentSource::AniSkip,
                100_000,
                140_000,
                Some(600_000),
                false,
            )],
            ..Default::default()
        };
        let result = merge_timeline(
            intro,
            ani,
            TimelineInput {
                chapters: vec![
                    chapter(3, "Unlabeled scene", 91_000, 200_000, None),
                    chapter(1, "Opening", 30_000, 90_000, Some(SegmentKind::Intro)),
                    chapter(0, "Recap", 0, 30_000, Some(SegmentKind::Recap)),
                    chapter(5, "Past EOF", 600_001, 650_000, None),
                ],
                user_markers: vec![UserMarker {
                    kind: SegmentKind::Recap,
                    start_ms: 0,
                    end_ms: 30_000,
                }],
            },
            Some(600_000),
        );
        assert_eq!(
            result
                .segments
                .iter()
                .map(|segment| (segment.kind, segment.source))
                .collect::<Vec<_>>(),
            [
                (SegmentKind::Recap, SegmentSource::User),
                (SegmentKind::Intro, SegmentSource::Chapter)
            ]
        );
        assert_eq!(
            result
                .chapters
                .iter()
                .map(|chapter| chapter.index)
                .collect::<Vec<_>>(),
            [0, 1, 3]
        );
        assert_eq!(result.timeline.len(), 2);
    }

    #[test]
    fn suppression_uses_latest_actionable_credits_and_ignores_mixed_endings() {
        use velvet_proto::timeline::UserMarker;

        let actual = 600_000;
        let credits = |end| UserMarker {
            kind: SegmentKind::Credits,
            start_ms: 540_000,
            end_ms: end,
        };
        for ending in [584_999, 585_000, 585_001, 600_000] {
            let timeline = merge_timeline(
                Default::default(),
                Default::default(),
                TimelineInput {
                    user_markers: vec![
                        UserMarker {
                            kind: SegmentKind::Credits,
                            start_ms: 260_000,
                            end_ms: 290_000,
                        },
                        credits(ending),
                    ],
                    ..Default::default()
                },
                Some(actual),
            );
            assert_eq!(timeline.suppress_up_next, ending == 584_999);
            assert_eq!(
                timeline.outro_start_ms,
                (ending >= 585_000).then_some(540_000)
            );
        }
        let mixed = EpisodeSegmentsResponse {
            timeline: vec![
                marker(
                    SegmentKind::Credits,
                    SegmentSource::AniSkip,
                    540_000,
                    570_000,
                    Some(actual),
                    true,
                ),
                marker(
                    SegmentKind::Credits,
                    SegmentSource::AniSkip,
                    540_000,
                    570_000,
                    Some(actual),
                    false,
                ),
            ],
            ..Default::default()
        };
        let preview = TimelineInput {
            user_markers: vec![UserMarker {
                kind: SegmentKind::Preview,
                start_ms: 575_000,
                end_ms: 587_000,
            }],
            ..Default::default()
        };
        let result = merge_timeline(Default::default(), mixed.clone(), preview, Some(actual));
        assert!(!result.suppress_up_next);
        assert!(result.timeline[0].display_only);
        let intro = parse(r#"{"outro":{"start_ms":540000}}"#).unwrap().response;
        let result = merge_timeline(intro, mixed, Default::default(), Some(actual));
        assert_eq!(result.outro_start_ms, Some(540_000));
        let post = parse(
            r#"{"outro":{"start_ms":540000,"end_ms":570000},
            "post_credits":{"start_ms":575000,"end_ms":580000}}"#,
        )
        .unwrap()
        .response;
        let result = merge_timeline(post, Default::default(), Default::default(), None);
        assert!(result.suppress_up_next);
        assert_eq!(result.outro_start_ms, None);
    }

    #[test]
    fn legacy_intro_and_recap_survive_partial_overlap_without_duration() {
        for recap_end in [25_000, 26_000, 30_000] {
            let raw = format!(
                r#"{{"recap":{{"start_ms":0,"end_ms":{recap_end}}},
                "intro":{{"start_ms":24000,"end_ms":80000}}}}"#
            );
            let intro = parse(&raw).unwrap().response;
            let result = merge_timeline(intro, Default::default(), Default::default(), None);
            assert_eq!(result.segments.len(), 2);
            assert_eq!(result.segments[0].kind, SegmentKind::Recap);
            assert_eq!(result.segments[0].end_ms, 24_000);
            assert_eq!(result.segments[1].kind, SegmentKind::Intro);
            assert_eq!(result.segments[1].start_ms, 24_000);
            assert_eq!(result.segments[1].end_ms, 80_000);
        }
    }

    #[test]
    fn out_of_bounds_intro_does_not_shorten_the_recap() {
        let intro = parse(
            r#"{"recap":{"start_ms":0,"end_ms":30000},"intro":{"start_ms":24000,"end_ms":80000}}"#,
        )
        .unwrap()
        .response;
        let result = merge_timeline(intro, Default::default(), Default::default(), Some(60_000));
        assert_eq!(result.segments.len(), 1);
        assert_eq!(result.segments[0].kind, SegmentKind::Recap);
        assert_eq!(result.segments[0].end_ms, 30_000);
    }

    #[test]
    fn legacy_adjacent_skips_and_near_eof_chapters_survive_rounding() {
        use velvet_proto::timeline::ChapterMarker;
        let intro = parse(r#"{"recap":{"start_ms":0,"end_ms":25000},
            "intro":{"start_ms":24000,"end_ms":80000},"outro":{"start_ms":540000,"end_ms":540000}}"#)
            .unwrap().response;
        let result = merge_timeline(
            intro,
            Default::default(),
            TimelineInput {
                chapters: vec![ChapterMarker {
                    index: 0,
                    title: "Final scene".into(),
                    start_ms: 580_000,
                    end_ms: 600_024,
                    kind: None,
                }],
                ..Default::default()
            },
            Some(600_000),
        );
        assert_eq!(result.segments.len(), 2);
        assert_eq!(result.segments[0].end_ms, result.segments[1].start_ms);
        assert_eq!(result.outro_start_ms, Some(540_000));
        assert_eq!(result.chapters[0].end_ms, 600_000);
    }

    #[test]
    fn post_credits_survive_an_overlapping_outline_for_suppression_only() {
        use velvet_proto::timeline::UserMarker;
        let intro = parse(r#"{"post_credits":{"start_ms":580000,"end_ms":590000}}"#)
            .unwrap()
            .response;
        let result = merge_timeline(
            intro,
            Default::default(),
            TimelineInput {
                user_markers: vec![UserMarker {
                    kind: SegmentKind::Credits,
                    start_ms: 540_000,
                    end_ms: 600_000,
                }],
                ..Default::default()
            },
            Some(600_000),
        );
        assert_eq!(result.timeline.len(), 1);
        assert_eq!(result.timeline[0].interval.kind, SegmentKind::Credits);
        assert!(result.suppress_up_next);
        assert_eq!(result.outro_start_ms, None);
    }

    #[test]
    fn bounded_actionable_markers_win_over_mixed_and_outro_hints() {
        use velvet_proto::timeline::UserMarker;
        let mut intro = parse(r#"{"outro":{"start_ms":540000}}"#).unwrap().response;
        let ani = EpisodeSegmentsResponse {
            timeline: vec![
                marker(
                    SegmentKind::Intro,
                    SegmentSource::AniSkip,
                    130_000,
                    180_000,
                    Some(600_000),
                    true,
                ),
                marker(
                    SegmentKind::Credits,
                    SegmentSource::AniSkip,
                    510_000,
                    535_000,
                    Some(600_000),
                    true,
                ),
            ],
            ..Default::default()
        };
        let result = merge_timeline(
            intro.clone(),
            ani,
            TimelineInput {
                user_markers: vec![
                    UserMarker {
                        kind: SegmentKind::Intro,
                        start_ms: 30_000,
                        end_ms: 120_000,
                    },
                    UserMarker {
                        kind: SegmentKind::Credits,
                        start_ms: 586_000,
                        end_ms: 600_000,
                    },
                ],
                ..Default::default()
            },
            Some(600_000),
        );
        assert_eq!(result.timeline.len(), 2);
        assert_eq!(result.outro_start_ms, None);
        assert!(!result.suppress_up_next);
        intro.outro_start_ms = Some(598_000);
        intro.reference_duration_ms = Some(620_000);
        let guarded = merge_timeline(intro, Default::default(), Default::default(), Some(600_000));
        assert_eq!(guarded.rejected_sources, [SegmentSource::IntroDb]);
    }

    #[tokio::test]
    async fn offline_providers_share_raw_fetches_and_merge_different_file_cuts() {
        let intro_hits = Arc::new(AtomicUsize::new(0));
        let ani_hits = Arc::new(AtomicUsize::new(0));
        let (intro_calls, ani_calls) = (intro_hits.clone(), ani_hits.clone());
        let (origin, mock) = start_mock(Router::new()
            .route("/segments", get(move || {
                let calls = intro_calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::Relaxed);
                    r#"{"intro":{"start_ms":30000,"end_ms":80000},"reference_duration_ms":1425000}"#
                }
            }))
            .route("/v2/skip-times/778/6", get(move |req: Request| {
                let calls = ani_calls.clone();
                async move {
                    let query = req.uri().query().unwrap();
                    let values: Vec<_> = url::form_urlencoded::parse(query.as_bytes()).collect();
                    assert_eq!(values.iter().filter(|(key, _)| key == "types[]").count(), 5);
                    assert!(values.iter().any(|(key, value)| key == "episodeLength" && value == "1440"));
                    calls.fetch_add(1, Ordering::Relaxed);
                    r#"{"found":true,"results":[
                        {"skipType":"recap","interval":{"startTime":0,"endTime":25},"episodeLength":1425},
                        {"skipType":"mixed-ed","interval":{"startTime":1390,"endTime":1410},"episodeLength":1425}
                    ]}"#
                }
            }))
        ).await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_brain(dir.path(), &origin).await;
        let (api, server) = start_mock(crate::http::create_router(state)).await;
        let client = reqwest::Client::new();
        let url = |duration| {
            format!(
                "{api}/api/v1/series/42/season/1/episode/1/segments?mal_id=778&mal_episode=6&actual_duration_ms={duration}"
            )
        };
        let a = client.get(url(1_440_000)).send();
        let b = client.post(url(1_440_001)).json(&serde_json::json!({
            "chapters":[{"index":0,"title":"Opening","start_ms":32000,"end_ms":82000,"kind":"intro"}]
        })).send();
        let (a, b) = tokio::join!(a, b);
        let a: EpisodeSegmentsResponse = a.unwrap().json().await.unwrap();
        let b: EpisodeSegmentsResponse = b.unwrap().json().await.unwrap();
        assert_eq!(a.segments.len(), 2);
        assert_eq!(a.timeline.len(), 3);
        assert!(a.timeline[2].display_only);
        assert!(!a.suppress_up_next);
        assert_eq!(b.segments.len(), 1);
        assert_eq!(b.segments[0].source, SegmentSource::Chapter);
        assert_eq!(b.chapters.len(), 1);
        assert_eq!(
            b.rejected_sources,
            [SegmentSource::IntroDb, SegmentSource::AniSkip]
        );
        assert_eq!(intro_hits.load(Ordering::Relaxed), 1);
        assert_eq!(ani_hits.load(Ordering::Relaxed), 1);
        assert_eq!(
            client
                .get(format!(
                    "{api}/api/v1/series/42/season/1/episode/1/segments?mal_id=778"
                ))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        server.abort();
        mock.abort();
    }

    #[tokio::test]
    async fn a_collision_in_the_bounded_cache_cannot_leak_another_episode() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_brain(dir.path(), "http://127.0.0.1:1").await;
        let key = "segments:v1:aniskip:mal:778:1:1440";
        let slot = segment_cache_slot(key);
        let collision = (2..200_000)
            .map(|episode| format!("segments:v1:aniskip:mal:778:{episode}:1440"))
            .find(|key| segment_cache_slot(key) == slot)
            .unwrap();
        store_cache(&state, key, &parse(POSITIVE).unwrap()).await;
        assert!(read_cache(&state, key).await.is_some());
        assert!(read_cache(&state, &collision).await.is_none());
    }

    #[tokio::test]
    async fn aniskip_negative_cache_and_rate_limit_are_provider_local() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mock_calls = calls.clone();
        let (origin, server) = start_mock(
            Router::new()
                .route("/segments", get(|| async { POSITIVE }))
                .route(
                    "/v2/skip-times/778/{episode}",
                    get(
                        move |axum::extract::Path(episode): axum::extract::Path<u32>| {
                            let calls = mock_calls.clone();
                            async move {
                                calls.fetch_add(1, Ordering::Relaxed);
                                match episode {
                                    1 => Response::builder()
                                        .status(404)
                                        .body(Body::from(r#"{"found":false,"results":[]}"#))
                                        .unwrap(),
                                    2 => Response::builder()
                                        .status(404)
                                        .body(Body::from("not upstream JSON"))
                                        .unwrap(),
                                    _ => Response::builder()
                                        .status(429)
                                        .header("retry-after", "999999999")
                                        .body(Body::empty())
                                        .unwrap(),
                                }
                            }
                        },
                    ),
                ),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_brain(dir.path(), &origin).await;
        let deadline = || Instant::now() + LOOKUP_TIMEOUT;
        for episode in [1, 1, 2, 2, 3, 4] {
            let response = cached_provider(
                &state,
                ProviderQuery::AniSkip(778, episode, 1440),
                deadline(),
            )
            .await;
            assert!(response.timeline.is_empty());
        }
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        let good = read_cache(&state, "segments:v1:aniskip:mal:778:1:1440")
            .await
            .unwrap()
            .0;
        assert!(good.confirmed_absent);
        assert!(
            read_cache(&state, "segments:v1:aniskip:mal:778:2:1440")
                .await
                .is_none()
        );
        {
            let requests = state.segments.requests.lock().unwrap();
            assert!(requests.cooldown[0].is_none());
            assert!(
                requests.cooldown[1].is_some_and(|until| until <= Instant::now() + MAX_COOLDOWN)
            );
        }
        let result = cached_segments(&state, IMDB.into(), 1, 1, deadline()).await;
        assert_eq!(result.segments.len(), 2);
        server.abort();
    }

    #[tokio::test]
    async fn mal_alias_translation_resolves_later_cours_and_rejects_ambiguity() {
        use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord};

        let dir = tempfile::tempdir().unwrap();
        let state = test_brain(dir.path(), "http://127.0.0.1:1").await;
        let work = state
            .db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Cour Two",
            ))
            .await
            .unwrap();
        let mut tmdb = EntityAlias::new("tmdb", "tv", "900", work);
        tmdb.span = Some(AliasSpan {
            season: Some(2),
            ep_start: Some(13),
            ep_end: Some(24),
            work_ep_start: None,
        });
        state.db.upsert_alias(&tmdb).await.unwrap();
        let mal = EntityAlias::new("mal", "anime", "778", work);
        state.db.upsert_alias(&mal).await.unwrap();
        assert_eq!(mal_coordinates(&state, 900, 2, 18).await, Some((778, 6)));
        assert_eq!(mal_coordinates(&state, 900, 2, 25).await, None);
        assert_eq!(mal_coordinates(&state, 900, 1, 18).await, None);
        let other = EntityAlias::new("mal", "anime", "779", work);
        state.db.upsert_alias(&other).await.unwrap();
        assert_eq!(mal_coordinates(&state, 900, 2, 18).await, None);
        let ranged = AliasSpan {
            season: None,
            ep_start: Some(20),
            ep_end: Some(31),
            work_ep_start: Some(50),
        };
        for episode in 20..=31 {
            assert_eq!(
                from_work(Some(ranged), ranged.relative_episode(episode).unwrap()),
                Some(episode)
            );
        }
        assert_eq!(from_work(Some(ranged), 62), None);
        assert_eq!(from_work(Some(ranged), 49), None);
    }
}
