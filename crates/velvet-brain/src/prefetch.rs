//! Speculative prefetch guardrails and single-flight stream-resolve caching.
//!
//! Keeps focus-dwell and Detail-screen warm-ups completely subordinate to interactive playback:
//! - Speculative traffic (`X-Velvet-Prefetch: 1`) shares a tight non-blocking concurrency cap
//!   and backs off automatically after upstream errors / 429s without ever blocking real clicks.
//! - Stream resolves share a single-flight + short-TTL cache so an interactive Play click that
//!   races a speculative warm-up joins the in-flight resolve instead of duplicating scraper or
//!   debrid-cache traffic. Never caches empty results or errors, and never touches `/play` or
//!   debrid `direct_url` byte ranges.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use velvet_proto::{MediaKind, StreamResolveRequest, StreamResolveResponse};

/// HTTP header sent by clients on speculative focus-dwell / Detail warm-up requests.
pub const PREFETCH_HEADER: &str = "x-velvet-prefetch";

const DEFAULT_RESOLVE_CACHE_TTL: Duration = Duration::from_secs(45);
const DEFAULT_MAX_CACHE_ENTRIES: usize = 64;
const DEFAULT_MAX_CONCURRENT_PREFETCH: usize = 2;
const DEFAULT_BACKOFF_DURATION: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ResolveKey {
    media_id: String,
    kind: u8,
    season: Option<u16>,
    episode: Option<u16>,
    work_id: Option<i64>,
    unit: Option<u32>,
    device_id: Option<String>,
    preferred_audio_lang: Option<String>,
    preferred_subtitle_lang: Option<String>,
    audio_mode: Option<String>,
    screen_bitrate_mbps: Option<u16>,
    screen_caps_json: Option<String>,
}

impl ResolveKey {
    pub fn from_request(req: &StreamResolveRequest, screen_bitrate_mbps: Option<u16>) -> Self {
        let screen_caps_json = req
            .screen
            .as_ref()
            .and_then(|s| serde_json::to_string(s).ok());
        Self {
            media_id: req.media_id.trim().to_ascii_lowercase(),
            kind: match req.kind {
                MediaKind::Movie => 0,
                MediaKind::Series => 1,
                MediaKind::Anime => 2,
            },
            season: req.season,
            episode: req.episode,
            work_id: req.work_id,
            unit: req.unit,
            device_id: req.device_id.as_deref().map(|s| s.trim().to_string()),
            preferred_audio_lang: req
                .preferred_audio_lang
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase()),
            preferred_subtitle_lang: req
                .preferred_subtitle_lang
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase()),
            audio_mode: req
                .audio_mode
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase()),
            screen_bitrate_mbps,
            screen_caps_json,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedResolve {
    stored_at: Instant,
    response: StreamResolveResponse,
}

#[derive(Debug, Default)]
pub struct PrefetchStats {
    pub cache_hits: AtomicU64,
    pub in_flight_joins: AtomicU64,
    pub prefetch_accepted: AtomicU64,
    pub prefetch_shed: AtomicU64,
    pub backoff_skips: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefetchStatsSnapshot {
    pub cache_hits: u64,
    pub in_flight_joins: u64,
    pub prefetch_accepted: u64,
    pub prefetch_shed: u64,
    pub backoff_skips: u64,
}

pub struct PrefetchCoordinator {
    resolve_cache: Mutex<HashMap<ResolveKey, CachedResolve>>,
    in_flight: Arc<Mutex<HashMap<ResolveKey, Arc<Notify>>>>,
    speculative_slots: Arc<Semaphore>,
    backoff_until: Mutex<Option<Instant>>,
    resolve_ttl: Duration,
    max_cache_entries: usize,
    backoff_duration: Duration,
    stats: PrefetchStats,
}

impl Default for PrefetchCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl PrefetchCoordinator {
    pub fn new() -> Self {
        Self::with_limits(
            DEFAULT_RESOLVE_CACHE_TTL,
            DEFAULT_MAX_CACHE_ENTRIES,
            DEFAULT_MAX_CONCURRENT_PREFETCH,
            DEFAULT_BACKOFF_DURATION,
        )
    }

    pub fn with_limits(
        resolve_ttl: Duration,
        max_cache_entries: usize,
        max_concurrent_prefetch: usize,
        backoff_duration: Duration,
    ) -> Self {
        Self {
            resolve_cache: Mutex::new(HashMap::new()),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            speculative_slots: Arc::new(Semaphore::new(max_concurrent_prefetch.max(1))),
            backoff_until: Mutex::new(None),
            resolve_ttl,
            max_cache_entries: max_cache_entries.max(1),
            backoff_duration,
            stats: PrefetchStats::default(),
        }
    }

    pub fn stats(&self) -> PrefetchStatsSnapshot {
        PrefetchStatsSnapshot {
            cache_hits: self.stats.cache_hits.load(Ordering::Relaxed),
            in_flight_joins: self.stats.in_flight_joins.load(Ordering::Relaxed),
            prefetch_accepted: self.stats.prefetch_accepted.load(Ordering::Relaxed),
            prefetch_shed: self.stats.prefetch_shed.load(Ordering::Relaxed),
            backoff_skips: self.stats.backoff_skips.load(Ordering::Relaxed),
        }
    }

    /// Non-blocking permit acquisition for speculative traffic (`X-Velvet-Prefetch: 1`).
    /// Returns `None` if speculative backoff is active or concurrency permits are full.
    pub fn try_acquire_prefetch(&self) -> Option<OwnedSemaphorePermit> {
        let now = Instant::now();
        {
            let mut until = self.backoff_until.lock().unwrap();
            if let Some(deadline) = *until {
                if now < deadline {
                    self.stats.backoff_skips.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                *until = None;
            }
        }
        match self.speculative_slots.clone().try_acquire_owned() {
            Ok(permit) => {
                self.stats.prefetch_accepted.fetch_add(1, Ordering::Relaxed);
                Some(permit)
            }
            Err(_) => {
                self.stats.prefetch_shed.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Trips the speculative backoff window after a speculative upstream failure / 429.
    /// Interactive requests never consult this backoff.
    pub fn record_prefetch_failure(&self) {
        let mut until = self.backoff_until.lock().unwrap();
        *until = Some(Instant::now() + self.backoff_duration);
    }

    pub fn get_cached_resolve(&self, key: &ResolveKey) -> Option<StreamResolveResponse> {
        let now = Instant::now();
        let mut cache = self.resolve_cache.lock().unwrap();
        let entry = cache.get(key)?;
        if now.saturating_duration_since(entry.stored_at) >= self.resolve_ttl {
            cache.remove(key);
            return None;
        }
        self.stats.cache_hits.fetch_add(1, Ordering::Relaxed);
        let mut response = entry.response.clone();
        response.elapsed_ms = 0;
        Some(response)
    }

    pub fn store_cached_resolve(&self, key: ResolveKey, response: &StreamResolveResponse) {
        // Never cache empty candidate lists so transient scraper misses retry cleanly.
        if response.candidates.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut cache = self.resolve_cache.lock().unwrap();
        cache.retain(|_, v| now.saturating_duration_since(v.stored_at) < self.resolve_ttl);
        if cache.len() >= self.max_cache_entries
            && !cache.contains_key(&key)
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, v)| v.stored_at)
                .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(
            key,
            CachedResolve {
                stored_at: now,
                response: response.clone(),
            },
        );
    }

    /// Evict cached resolves containing `info_hash` so fresh byte-truth / playback
    /// outcomes feed immediately into the next resolve instead of waiting out the TTL.
    pub fn invalidate_for_info_hash(&self, info_hash: &str) {
        let needle = info_hash.trim();
        if needle.is_empty() {
            return;
        }
        let mut cache = self.resolve_cache.lock().unwrap();
        cache.retain(|_, entry| {
            !entry.response.candidates.iter().any(|c| {
                c.info_hash
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(needle))
            })
        });
    }

    pub fn clear_resolve_cache(&self) {
        self.resolve_cache.lock().unwrap().clear();
    }

    /// Deduplicates concurrent resolves for `key` and serves warm results within TTL.
    /// An RAII guard ensures cancelled leaders always wake followers so interactive clicks never hang.
    pub async fn resolve_single_flight<F, Fut>(
        &self,
        key: ResolveKey,
        mut work: F,
    ) -> Result<StreamResolveResponse>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<StreamResolveResponse>>,
    {
        loop {
            if let Some(cached) = self.get_cached_resolve(&key) {
                return Ok(cached);
            }
            let wait_for = {
                let mut map = self.in_flight.lock().unwrap();
                if let Some(notify) = map.get(&key) {
                    let notify = Arc::clone(notify);
                    Some(notify.notified_owned())
                } else {
                    map.insert(key.clone(), Arc::new(Notify::new()));
                    None
                }
            };
            if let Some(notified) = wait_for {
                self.stats.in_flight_joins.fetch_add(1, Ordering::Relaxed);
                notified.await;
                continue;
            }

            let guard = InFlightGuard {
                map: Arc::clone(&self.in_flight),
                key: key.clone(),
            };
            let result = work().await;
            if let Ok(resp) = result.as_ref() {
                self.store_cached_resolve(key, resp);
            }
            drop(guard);
            return result;
        }
    }
}

struct InFlightGuard {
    map: Arc<Mutex<HashMap<ResolveKey, Arc<Notify>>>>,
    key: ResolveKey,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let notify = self.map.lock().unwrap().remove(&self.key);
        if let Some(notify) = notify {
            notify.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::{ExternalIds, OpticalAudioBadge, ParsedRelease, StreamCandidate};

    fn sample_request(media_id: &str) -> StreamResolveRequest {
        StreamResolveRequest {
            media_id: media_id.to_string(),
            ids: ExternalIds {
                imdb: Some("tt0360486".to_string()),
                tmdb: Some(561),
                ..Default::default()
            },
            kind: MediaKind::Movie,
            title: "Constantine".to_string(),
            year: Some(2005),
            season: None,
            episode: None,
            work_id: None,
            unit: None,
            device_id: Some("tv-1".to_string()),
            preferred_audio_lang: Some("en".to_string()),
            preferred_subtitle_lang: Some("en".to_string()),
            original_language: None,
            audio_mode: None,
            screen: None,
        }
    }

    fn sample_response(count: usize) -> StreamResolveResponse {
        let candidates = (0..count)
            .map(|i| StreamCandidate {
                id: format!("c{i}"),
                provider: "torrentio".to_string(),
                debrid_provider: Some("realdebrid".to_string()),
                raw_title: format!("Constantine.2005.2160p.{i}.mkv"),
                filename: None,
                info_hash: Some(format!("{i:040x}")),
                file_idx: Some(0),
                direct_url: None,
                size_bytes: 12_000_000_000,
                seeders: 42,
                cached: true,
                parsed: ParsedRelease::default(),
                score: 900 - i as i32,
                optical_badge: OpticalAudioBadge::OpticalNative,
                veto: 0,
                why: 0,
                provenance: None,
                veto_line: None,
                release_group: None,
                print: None,
            })
            .collect::<Vec<_>>();
        StreamResolveResponse {
            auto_play: candidates.first().cloned(),
            candidates,
            elapsed_ms: 420,
            original_language: Some("en".to_string()),
        }
    }

    #[tokio::test]
    async fn single_flight_deduplicates_concurrent_resolves_and_caches_non_empty() {
        let coord = Arc::new(PrefetchCoordinator::with_limits(
            Duration::from_secs(30),
            16,
            2,
            Duration::from_secs(30),
        ));
        let key = ResolveKey::from_request(&sample_request("movie:561"), None);
        let calls = Arc::new(AtomicU64::new(0));
        let gate = Arc::new(Notify::new());

        let c1 = Arc::clone(&coord);
        let k1 = key.clone();
        let calls1 = Arc::clone(&calls);
        let gate1 = Arc::clone(&gate);
        let leader = tokio::spawn(async move {
            c1.resolve_single_flight(k1, || {
                let calls = Arc::clone(&calls1);
                let gate = Arc::clone(&gate1);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    gate.notified().await;
                    Ok(sample_response(2))
                }
            })
            .await
        });

        // Wait until leader registers in-flight.
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }

        let c2 = Arc::clone(&coord);
        let k2 = key.clone();
        let calls2 = Arc::clone(&calls);
        let follower = tokio::spawn(async move {
            c2.resolve_single_flight(k2, || {
                let calls = Arc::clone(&calls2);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(sample_response(1))
                }
            })
            .await
        });

        while coord.stats().in_flight_joins == 0 {
            tokio::task::yield_now().await;
        }
        gate.notify_waiters();

        let r1 = leader.await.unwrap().unwrap();
        let r2 = follower.await.unwrap().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "expected 1 upstream call");
        assert_eq!(r1.candidates.len(), 2);
        assert_eq!(r2.candidates.len(), 2);
        assert_eq!(r2.elapsed_ms, 0, "joined follower hits warm cache");

        // Subsequent resolve within TTL hits cache without calling work.
        let r3 = coord
            .resolve_single_flight(key, || async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(sample_response(1))
            })
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(r3.candidates.len(), 2);
        assert!(coord.stats().cache_hits >= 2);
    }

    #[tokio::test]
    async fn empty_candidates_are_not_cached_and_cancelled_leader_wakes_follower() {
        let coord = Arc::new(PrefetchCoordinator::with_limits(
            Duration::from_secs(30),
            16,
            2,
            Duration::from_secs(30),
        ));
        let key = ResolveKey::from_request(&sample_request("movie:999"), None);
        let calls = Arc::new(AtomicU64::new(0));

        // Empty result is not cached.
        let _ = coord
            .resolve_single_flight(key.clone(), || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(sample_response(0))
                }
            })
            .await
            .unwrap();
        let _ = coord
            .resolve_single_flight(key.clone(), || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(sample_response(0))
                }
            })
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Cancelled leader wakes waiting follower cleanly.
        let started = Arc::new(Notify::new());
        let c1 = Arc::clone(&coord);
        let k1 = key.clone();
        let s1 = Arc::clone(&started);
        let leader = tokio::spawn(async move {
            c1.resolve_single_flight(k1, || {
                let s = Arc::clone(&s1);
                async move {
                    s.notify_one();
                    std::future::pending::<Result<StreamResolveResponse>>().await
                }
            })
            .await
        });
        started.notified().await;

        let c2 = Arc::clone(&coord);
        let k2 = key.clone();
        let follower = tokio::spawn(async move {
            c2.resolve_single_flight(k2, || async { Ok(sample_response(3)) })
                .await
        });
        while coord.stats().in_flight_joins == 0 {
            tokio::task::yield_now().await;
        }
        leader.abort();
        let r = follower.await.unwrap().unwrap();
        assert_eq!(r.candidates.len(), 3);
    }

    #[test]
    fn concurrency_cap_and_backoff_shed_speculative_requests() {
        let coord = PrefetchCoordinator::with_limits(
            Duration::from_secs(30),
            16,
            2,
            Duration::from_millis(80),
        );
        let p1 = coord.try_acquire_prefetch().expect("permit 1");
        let p2 = coord.try_acquire_prefetch().expect("permit 2");
        assert!(coord.try_acquire_prefetch().is_none(), "3rd speculative must shed");
        drop(p1);
        let p3 = coord.try_acquire_prefetch().expect("permit freed");
        drop(p2);
        drop(p3);

        coord.record_prefetch_failure();
        assert!(coord.try_acquire_prefetch().is_none(), "backoff must skip speculative");
        let stats = coord.stats();
        assert_eq!(stats.prefetch_accepted, 3);
        assert_eq!(stats.prefetch_shed, 1);
        assert_eq!(stats.backoff_skips, 1);
    }
}
