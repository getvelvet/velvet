//! Online episode timestamps from IntroDB, available under the ODbL (introdb.app).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::{StatusCode, header};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use velvet_proto::{EpisodeSegmentsResponse, SegmentKind, SegmentSource, SkipSegment};

use crate::{BrainState, episode_map};

const INTRODB_ORIGIN: &str = "https://api.introdb.app";
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);
const UPSTREAM_TIMEOUT: Duration = Duration::from_millis(2500);
const MAX_BODY_BYTES: usize = 64 * 1024;
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const FAILURE_BACKOFF: Duration = Duration::from_secs(30);
const DEFAULT_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_EPISODE_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

pub(crate) struct SegmentService {
    client: reqwest::Client,
    origin: String,
    requests: Mutex<Requests>,
}

#[derive(Default)]
struct Requests {
    in_flight: HashMap<String, watch::Receiver<Option<EpisodeSegmentsResponse>>>,
    episode_in_flight: HashMap<(u64, u16, u16), watch::Receiver<Option<EpisodeSegmentsResponse>>>,
    failures: HashMap<String, Instant>,
    cooldown: Option<Instant>,
}

#[derive(Serialize, Deserialize)]
struct CacheEntry {
    response: EpisodeSegmentsResponse,
    confirmed_absent: bool,
}

impl CacheEntry {
    fn ttl(&self) -> u64 {
        if !self.response.segments.is_empty() {
            7 * DAY
        } else if self.confirmed_absent {
            DAY
        } else {
            6 * HOUR
        }
    }

    fn can_serve_stale(&self, updated_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
        !self.response.segments.is_empty() && velvet_db::is_fresh(updated_at, now, 30 * DAY)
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
        Self::with_origin(INTRODB_ORIGIN)
    }

    fn with_origin(origin: &str) -> reqwest::Result<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(UPSTREAM_TIMEOUT)
            .connect_timeout(Duration::from_secs(1))
            .user_agent(concat!("Velvet/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            client,
            origin: origin.to_owned(),
            requests: Mutex::default(),
        })
    }

    async fn fetch(
        &self,
        imdb_id: &str,
        season: u16,
        episode: u16,
    ) -> Result<CacheEntry, FetchError> {
        let mut response = self
            .client
            .get(format!("{}/segments", self.origin))
            .query(&[("imdb_id", imdb_id)])
            .query(&[("season", season), ("episode", episode)])
            .send()
            .await
            .map_err(|_| FetchError::Transient)?;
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
            StatusCode::NOT_FOUND => return Ok(CacheEntry::empty()),
            status if !status.is_success() => return Err(FetchError::Transient),
            _ => {}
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
        parse_segments(&body, imdb_id, season, episode).ok_or(FetchError::Transient)
    }

    fn refresh(
        &self,
        key: String,
        refresh: impl FnOnce(watch::Sender<Option<EpisodeSegmentsResponse>>),
    ) -> Option<watch::Receiver<Option<EpisodeSegmentsResponse>>> {
        let mut requests = self.requests.lock().unwrap();
        if let Some(active) = requests.in_flight.get(&key) {
            return Some(active.clone());
        }
        let now = Instant::now();
        requests.failures.retain(|_, until| *until > now);
        if requests.cooldown.is_some_and(|until| until > now)
            || requests.failures.contains_key(&key)
        {
            return None;
        }
        let (sender, receiver) = watch::channel(None);
        requests.in_flight.insert(key, receiver.clone());
        refresh(sender);
        Some(receiver)
    }

    fn finish_refresh(&self, key: String, outcome: Result<(), FetchError>) {
        let mut requests = self.requests.lock().unwrap();
        requests.in_flight.remove(&key);
        let now = Instant::now();
        match outcome {
            Ok(()) => {}
            Err(FetchError::Transient) => {
                requests.failures.insert(key, now + FAILURE_BACKOFF);
            }
            Err(FetchError::RateLimited(delay)) => {
                let until = now.checked_add(delay).unwrap_or(now + DEFAULT_COOLDOWN);
                requests.cooldown = Some(
                    requests
                        .cooldown
                        .map_or(until, |current| current.max(until)),
                );
            }
        }
    }
    fn begin_episode(
        &self,
        key: (u64, u16, u16),
        start: impl FnOnce(watch::Sender<Option<EpisodeSegmentsResponse>>),
    ) -> watch::Receiver<Option<EpisodeSegmentsResponse>> {
        let mut requests = self.requests.lock().unwrap();
        if let Some(active) = requests.episode_in_flight.get(&key) {
            return active.clone();
        }
        let (sender, receiver) = watch::channel(None);
        requests.episode_in_flight.insert(key, receiver.clone());
        start(sender);
        receiver
    }

    fn finish_episode(&self, key: (u64, u16, u16)) {
        let mut requests = self.requests.lock().unwrap();
        requests.episode_in_flight.remove(&key);
    }
}

pub(crate) async fn episode_segments(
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

async fn read_cache(state: &BrainState, key: &str) -> Option<(CacheEntry, DateTime<Utc>)> {
    let (raw, updated_at) = state.db.kv_get_with_updated_at(key).await.ok()??;
    let entry = serde_json::from_str(&raw).ok()?;
    Some((entry, updated_at))
}

async fn cached_segments(
    state: &Arc<BrainState>,
    imdb_id: String,
    season: u16,
    episode: u16,
    deadline: Instant,
) -> EpisodeSegmentsResponse {
    let key = format!("segments:v1:introdb:imdb:{imdb_id}:{season}:{episode}");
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
    let worker = state.clone();
    let Some(mut result) = state.segments.refresh(key.clone(), |sender| {
        // Keep the shared fetch alive even if its first HTTP caller disconnects.
        tokio::spawn(async move {
            let fetched = timeout_at(deadline, async {
                // A previous refresh can complete between the initial cache
                // read and this worker acquiring the in-flight slot.
                if let Some((entry, updated_at)) = read_cache(&worker, &key).await
                    && velvet_db::is_fresh(updated_at, Utc::now(), entry.ttl())
                {
                    return Ok((entry, false));
                }
                worker
                    .segments
                    .fetch(&imdb_id, season, episode)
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
                    if from_upstream && let Ok(raw) = serde_json::to_string(&entry) {
                        let _ = worker.db.kv_set(&key, &raw).await;
                    }
                    Ok(())
                }
                Err(error) => Err(error),
            };
            worker.segments.finish_refresh(key, outcome);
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
        "intro", "recap", "outro", "no_intro", "no_recap", "no_outro",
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
    let outro_start_ms = payload.outro.filter(|_| !payload.no_outro).and_then(|raw| {
        let (start, end) = raw.bounds();
        let start = start?;
        (start > 0 || end.is_some_and(|end| end > start)).then_some(start)
    });
    Some(CacheEntry {
        response: EpisodeSegmentsResponse {
            segments,
            outro_start_ms,
        },
        confirmed_absent: payload.no_intro && payload.no_recap,
    })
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
    const KEY: &str = "segments:v1:introdb:imdb:tt1234567:1:1";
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
            episode_segments(&state, 42, 1, 1),
            episode_segments(&state, 42, 1, 1),
            episode_segments(&state, 42, 1, 1),
        );
        let expected = parse(POSITIVE).unwrap().response;
        assert_eq!(a, expected);
        assert_eq!(b, expected);
        assert_eq!(c, expected);
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert!(read_cache(&state, KEY).await.is_some());
        assert_eq!(
            episode_segments(&state, 42, 1, 2).await,
            EpisodeSegmentsResponse::default()
        );
        assert_eq!(count.load(Ordering::Relaxed), 1);
        drop(state);

        server.abort();
        let restarted = test_brain(dir.path(), &origin).await;
        assert_eq!(episode_segments(&restarted, 42, 1, 1).await, expected);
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
        let raw = serde_json::to_string(&positive).unwrap();
        let updated_at = Utc::now() - chrono::Duration::days(8);
        let db_path = dir.path().join("velvet.db");
        let db = turso::Builder::new_local(db_path.to_str().unwrap())
            .build()
            .await
            .unwrap();
        let conn = db.connect().unwrap();
        conn.execute(
            "INSERT INTO brain_kv(key, value, updated_at) VALUES (?1, ?2, ?3)",
            (KEY.to_owned(), raw.clone(), updated_at.to_rfc3339()),
        )
        .await
        .unwrap();

        for _ in 0..2 {
            let result = episode_segments(&state, 42, 1, 1).await;
            assert_eq!(result, positive.response);
        }
        let persisted = state.db.kv_get_with_updated_at(KEY).await.unwrap().unwrap();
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
        assert!(requests.cooldown.unwrap() > Instant::now() + Duration::from_secs(90));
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
}
