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
use std::time::Duration;
use tokio::time::Instant;

use anyhow::Result;
use futures::future::BoxFuture;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use velvet_proto::{MediaKind, StreamResolveRequest, StreamResolveResponse};

/// HTTP header sent by clients on speculative focus-dwell / Detail warm-up requests.
pub const PREFETCH_HEADER: &str = "x-velvet-prefetch";

// The replay sweep ties FIFO and SLRU at these limits on both traces.
const DEFAULT_RESOLVE_CACHE_TTL: Duration = Duration::from_secs(120);
const DEFAULT_MAX_CACHE_ENTRIES: usize = 256;
const DEFAULT_MAX_CONCURRENT_PREFETCH: usize = 2;
const DEFAULT_BACKOFF_DURATION: Duration = Duration::from_secs(60);
const MAX_WRITE_FENCE_WAIT: Duration = Duration::from_millis(500);
const MAX_RANK_RETRIES: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ResolveKey {
    pub(crate) policy_rev: u64,
    /// The viewer's `Default subtitles` mode doesn't need full dialogue, so a
    /// ranking made before they changed it can't answer for the new one.
    pub(crate) dialogue_optional: bool,
    viewer: String,
    media_id: String,
    kind: MediaKind,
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
    tmdb: Option<u64>,
    imdb: Option<String>,
    original_language: Option<String>,
}

impl ResolveKey {
    pub fn from_request(req: &StreamResolveRequest, screen_bitrate_mbps: Option<u16>) -> Self {
        let screen_caps_json = req
            .screen
            .as_ref()
            .and_then(|s| serde_json::to_string(s).ok());
        Self {
            policy_rev: 0,
            dialogue_optional: false,
            viewer: velvet_db::viewer::current(),
            media_id: req.media_id.trim().to_ascii_lowercase(),
            kind: req.kind,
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
            tmdb: req.ids.tmdb,
            imdb: req.ids.imdb.clone(),
            original_language: req.original_language.clone(),
        }
    }

    /// Season reports omit the bitrate cap and subtitle mode but retain the
    /// policy that ranked the sources, even if the viewer is edited during
    /// inspection.
    pub(crate) fn season_query(&self) -> Self {
        Self {
            screen_bitrate_mbps: None,
            dialogue_optional: false,
            ..self.clone()
        }
    }

    pub(crate) fn affected_by(
        &self,
        changes: &velvet_db::radar::InventoryChanges,
        resolved_work: Option<i64>,
    ) -> bool {
        changes.contains(&self.media_id, resolved_work.or(self.work_id))
            || self
                .imdb
                .as_deref()
                .is_some_and(|id| changes.contains(id, None))
            || self.tmdb.is_some_and(|id| {
                let kind = if self.kind == MediaKind::Movie {
                    "movie"
                } else {
                    "show"
                };
                changes.contains(&format!("{kind}:{id}"), None)
            })
    }
}

/// Keep the exact device and track policy that produced the order. Volatile
/// inventory, playback choices and pin revisions are applied *after* a cache hit.
pub(crate) type Ranked = (
    StreamResolveResponse,
    Option<Arc<crate::season::Context>>,
    GatherStatus,
);

#[derive(Debug, Clone, Default)]
pub(crate) struct GatherStatus {
    pub retry: Option<StreamResolveRequest>,
    pub scraper_incomplete: bool,
    pub failures: Vec<velvet_proto::ProviderIssue>,
}

impl GatherStatus {
    pub fn incomplete(&self) -> bool {
        self.scraper_incomplete || !self.failures.is_empty()
    }
}

use crate::preflight::budget::Priority;
type Completion = Arc<std::sync::OnceLock<(Arc<Ranked>, Priority, u64)>>;

#[derive(Debug, Clone)]
struct CachedResolve {
    stored_at: Instant,
    ttl: Duration,
    priority: Priority,
    used: u64,
    protected: bool,
    response: Arc<Ranked>,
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
    resolves: Arc<Mutex<Resolves>>,
    writes_finished: Arc<Notify>,
    speculative_slots: Arc<Semaphore>,
    backoff_until: Mutex<Option<Instant>>,
    resolve_ttl: Duration,
    max_cache_entries: usize,
    segmented: bool,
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
            resolves: Arc::default(),
            writes_finished: Arc::default(),
            speculative_slots: Arc::new(Semaphore::new(max_concurrent_prefetch.max(1))),
            backoff_until: Mutex::new(None),
            resolve_ttl,
            max_cache_entries: max_cache_entries.max(1),
            segmented: false,
            backoff_duration,
            stats: PrefetchStats::default(),
        }
    }

    pub(crate) fn with_policy(ttl: Duration, entries: usize, segmented: bool) -> Self {
        let mut coordinator = Self::with_limits(
            ttl,
            entries,
            DEFAULT_MAX_CONCURRENT_PREFETCH,
            DEFAULT_BACKOFF_DURATION,
        );
        coordinator.segmented = segmented;
        coordinator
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
            let mut until = self.backoff_until.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut until = self.backoff_until.lock().unwrap_or_else(|e| e.into_inner());
        *until = Some(Instant::now() + self.backoff_duration);
    }

    /// Fence a DB write from before its first await through commit or cancellation.
    /// Existing hits containing this hash are evicted when the write starts.
    pub(crate) fn begin_info_hash_write(&self, hash: &str) -> ResolveWrite {
        let hash = hash.trim();
        // Resolve the second spelling once, outside the cache lock.
        let alias = velvet_db::alternate_btih(&hash.to_ascii_lowercase());
        self.begin_write(None, |_, entry| {
            entry.response.0.candidates.iter().any(|candidate| {
                candidate.info_hash.as_deref().is_some_and(|h| {
                    let h = h.trim();
                    h.eq_ignore_ascii_case(hash)
                        || alias
                            .as_deref()
                            .is_some_and(|other| h.eq_ignore_ascii_case(other))
                })
            })
        })
    }

    /// Link mutations affect gathering as well as ranking. Fence the write and
    /// ask affected flights to gather again, including flights started mid-write.
    pub(crate) fn begin_movie_alias_write(
        &self,
        tmdb: u64,
        anilist: u64,
        work: i64,
    ) -> ResolveWrite {
        let keys = [
            format!("movie:{tmdb}"),
            format!("al:{anilist}"),
            format!("work:{work}"),
        ];
        self.begin_write(Some(keys.clone()), |key, _| keys.contains(&key.media_id))
    }

    fn begin_write(
        &self,
        movie_keys: Option<[String; 3]>,
        invalidated: impl Fn(&ResolveKey, &CachedResolve) -> bool,
    ) -> ResolveWrite {
        let mut state = self.resolves.lock().unwrap_or_else(|e| e.into_inner());
        state.writes += 1;
        state.revision += 1;
        state.cache.retain(|key, entry| !invalidated(key, entry));
        ResolveWrite {
            state: Arc::clone(&self.resolves),
            notify: Arc::clone(&self.writes_finished),
            movie_keys,
        }
    }

    pub fn clear_resolve_cache(&self) {
        self.clear_where(|_| true);
    }

    /// Owned files participate in gathering, including on a miss that
    /// returned only other sources. Re-gather those flights on recovery too.
    pub(crate) fn clear_inventory(&self, changes: &velvet_db::radar::InventoryChanges) {
        self.clear_where(|key| key.affected_by(changes, None));
    }

    /// Invalidate rankings that actually rely on the lost supplier. A gather
    /// can itself report hundreds of misses, so never restart every flight.
    pub(crate) fn forget_sources(&self, lost: impl Fn(&str, &str) -> bool) {
        let mut state = self.resolves.lock().unwrap_or_else(|e| e.into_inner());
        // Even uncached rankings may be waiting for a follower to wake.
        state.revision += 1;
        state.cache.retain(|_, entry| {
            !entry.response.0.candidates.iter().any(|c| {
                c.debrid_provider
                    .as_deref()
                    .zip(c.info_hash.as_deref())
                    .is_some_and(|(p, h)| lost(p, h))
            })
        });
    }

    // These inputs are inherited during gather, outside the request key.
    // Expire the previous ranking and any in-flight gather that read it.
    pub(crate) fn clear_screen(&self, device: &str) {
        self.clear_where(|key| key.device_id.as_deref() == Some(device));
    }

    pub(crate) fn clear_inherited_audio(&self) {
        self.clear_where(|key| key.audio_mode.is_none() && key.kind == MediaKind::Anime);
    }

    fn clear_where(&self, affected: impl Fn(&ResolveKey) -> bool) {
        let mut state = self.resolves.lock().unwrap_or_else(|e| e.into_inner());
        state.revision += 1;
        state.cache.retain(|key, _| !affected(key));
        for (key, flight) in &mut state.flights {
            if affected(key) {
                flight.regather = true;
            }
        }
    }

    /// Register a leader, join a leader, or clone a cache handle under one lock.
    /// Gathering can do remote I/O. Only ranking is repeated after a facts/outcome write.
    pub(crate) async fn resolve_gathered<P, G, Gather, R, H, Hook>(
        &self,
        key: ResolveKey,
        priority: Priority,
        mut gather: G,
        mut rank: R,
        mut after_rank: H,
    ) -> Result<Ranked>
    where
        G: FnMut() -> Gather,
        Gather: Future<Output = Result<P>>,
        R: for<'a> FnMut(&'a P) -> BoxFuture<'a, Result<Ranked>>,
        H: FnMut() -> Hook,
        Hook: Future<Output = ()>,
    {
        let guard = loop {
            let access = {
                let mut state = self.resolves.lock().unwrap_or_else(|e| e.into_inner());
                let cached = state.cache.get(&key).filter(|e| {
                    e.stored_at.elapsed() < e.ttl
                        && !(priority == Priority::Interactive
                            && e.priority == Priority::Background
                            && e.response.2.incomplete())
                });
                if let Some(entry) = cached {
                    CacheAccess::Hit(Arc::clone(&entry.response))
                } else if let Some(flight) = state.flights.get(&key) {
                    let mut wait = Box::pin(flight.notify.clone().notified_owned());
                    wait.as_mut().enable();
                    CacheAccess::Wait(wait, flight.completion.clone())
                } else {
                    state.cache.remove(&key);
                    state.flights.insert(key.clone(), Flight::default());
                    CacheAccess::Lead
                }
            };
            match access {
                CacheAccess::Hit(entry) => {
                    let mut response = (*entry).clone();
                    response.0.elapsed_ms = 0;
                    // Recheck after cloning in case an invalidator ran on another worker.
                    let mut state = self.resolves.lock().unwrap_or_else(|e| e.into_inner());
                    if state
                        .cache
                        .get(&key)
                        .is_some_and(|e| Arc::ptr_eq(&e.response, &entry))
                    {
                        if self.segmented {
                            state.touch(&key, self.max_cache_entries * 3 / 4);
                        }
                        self.stats.cache_hits.fetch_add(1, Ordering::Relaxed);
                        return Ok(response);
                    }
                }
                CacheAccess::Wait(wait, completion) => {
                    self.stats.in_flight_joins.fetch_add(1, Ordering::Relaxed);
                    wait.await;
                    if let Some((response, leader, revision)) = completion.get()
                        && !(priority == Priority::Interactive
                            && *leader == Priority::Background
                            && response.2.incomplete())
                    {
                        let mut answer = (**response).clone();
                        let state = self.resolves.lock().unwrap_or_else(|e| e.into_inner());
                        if state.revision == *revision && state.writes == 0 {
                            answer.0.elapsed_ms = 0;
                            self.stats.cache_hits.fetch_add(1, Ordering::Relaxed);
                            return Ok(answer);
                        }
                    }
                }
                CacheAccess::Lead => {
                    break InFlightGuard {
                        state: &self.resolves,
                        key: &key,
                    };
                }
            }
        };

        'gather: loop {
            {
                let mut state = self.resolves.lock().unwrap_or_else(|e| e.into_inner());
                state.flights.get_mut(&key).unwrap().regather = false;
            }
            let gathered = gather().await?;
            let mut rank_attempts = 0usize;
            loop {
                let write_deadline = Instant::now() + MAX_WRITE_FENCE_WAIT;
                let mut fenced_revision = None;
                loop {
                    let wait = {
                        let state = self.resolves.lock().unwrap_or_else(|e| e.into_inner());
                        if state.flights[&key].regather {
                            continue 'gather;
                        }
                        if state.writes == 0 {
                            fenced_revision = Some(state.revision);
                            break;
                        }
                        let mut wait = Box::pin(self.writes_finished.clone().notified_owned());
                        wait.as_mut().enable();
                        wait
                    };
                    if tokio::time::timeout_at(write_deadline, wait).await.is_err() {
                        break;
                    }
                }

                let response = rank(&gathered).await?;
                after_rank().await;
                rank_attempts += 1;
                let Some(revision) = fenced_revision else {
                    // A slow unrelated write held the fence past MAX_WRITE_FENCE_WAIT:
                    // return fresh-enough data immediately without caching it.
                    drop(guard);
                    return Ok(response);
                };
                let shared = Arc::new(response.clone());
                let mut state = self.resolves.lock().unwrap_or_else(|e| e.into_inner());
                if state.flights[&key].regather {
                    continue 'gather;
                }
                if state.revision != revision {
                    if rank_attempts < MAX_RANK_RETRIES {
                        continue;
                    }
                    drop(state);
                    drop(guard);
                    return Ok(response);
                }
                if cacheable(&response.0) && response.2.failures.is_empty() {
                    self.store(&mut state, key.clone(), shared.clone(), priority);
                }
                let _ = state.flights[&key]
                    .completion
                    .set((shared, priority, revision));
                drop(state);
                drop(guard);
                return Ok(response);
            }
        }
    }

    fn store(
        &self,
        state: &mut Resolves,
        key: ResolveKey,
        response: Arc<Ranked>,
        priority: Priority,
    ) {
        let now = Instant::now();
        state
            .cache
            .retain(|_, entry| now.duration_since(entry.stored_at) < entry.ttl);
        if !state.cache.contains_key(&key)
            && state.cache.len() >= self.max_cache_entries
            && let Some(oldest) = state
                .cache
                .iter()
                .min_by_key(|(_, entry)| (entry.protected, entry.used))
                .map(|(key, _)| key.clone())
        {
            state.cache.remove(&oldest);
        }
        state.used += 1;
        state.cache.insert(
            key,
            CachedResolve {
                stored_at: now,
                priority,
                ttl: if response.2.scraper_incomplete {
                    self.resolve_ttl.min(Duration::from_secs(12))
                } else {
                    self.resolve_ttl
                },
                used: state.used,
                protected: false,
                response,
            },
        );
    }
}

fn cacheable(response: &StreamResolveResponse) -> bool {
    !response.candidates.is_empty()
        && response
            .candidates
            .iter()
            .chain(response.auto_play.iter())
            .all(|candidate| candidate.direct_url.as_deref().is_none_or(str::is_empty))
}

#[derive(Default)]
struct Resolves {
    cache: HashMap<ResolveKey, CachedResolve>,
    flights: HashMap<ResolveKey, Flight>,
    revision: u64,
    writes: usize,
    used: u64,
}

impl Resolves {
    fn touch(&mut self, key: &ResolveKey, protected_limit: usize) {
        self.used += 1;
        let entry = self.cache.get_mut(key).expect("cache hit still current");
        let promoted = !entry.protected;
        entry.protected = true;
        entry.used = self.used;
        if promoted
            && self.cache.values().filter(|entry| entry.protected).count() > protected_limit
            && let Some(oldest) = self
                .cache
                .values_mut()
                .filter(|entry| entry.protected)
                .min_by_key(|entry| entry.used)
        {
            oldest.protected = false;
        }
    }
}

#[derive(Default)]
struct Flight {
    completion: Completion,
    notify: Arc<Notify>,
    regather: bool,
}

enum CacheAccess {
    Hit(Arc<Ranked>),
    Wait(
        std::pin::Pin<Box<tokio::sync::futures::OwnedNotified>>,
        Completion,
    ),
    Lead,
}

pub(crate) struct ResolveWrite {
    state: Arc<Mutex<Resolves>>,
    notify: Arc<Notify>,
    movie_keys: Option<[String; 3]>,
}

impl ResolveWrite {
    #[cfg(test)]
    pub(crate) fn commit_alias(self) {
        self.commit_alias_except(None);
    }

    pub(crate) fn commit_alias_except(self, caller: Option<&ResolveKey>) {
        if let Some(keys) = &self.movie_keys {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for (key, flight) in &mut state.flights {
                if caller.is_some_and(|c| c == key) {
                    continue;
                }
                flight.regather |= keys.contains(&key.media_id);
            }
        }
    }
}

impl Drop for ResolveWrite {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.revision += 1;
        state.writes -= 1;
        if state.writes == 0 {
            self.notify.notify_waiters();
        }
    }
}

struct InFlightGuard<'a> {
    state: &'a Mutex<Resolves>,
    key: &'a ResolveKey,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let flight = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .flights
            .remove(self.key);
        if let Some(flight) = flight {
            flight.notify.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::{ExternalIds, OpticalAudioBadge, ParsedRelease, StreamCandidate};

    impl PrefetchCoordinator {
        async fn resolve_single_flight<F, Fut>(
            &self,
            key: ResolveKey,
            work: F,
        ) -> Result<StreamResolveResponse>
        where
            F: FnMut() -> Fut,
            Fut: Future<Output = Result<StreamResolveResponse>>,
        {
            self.resolve_gathered(
                key,
                Priority::Interactive,
                work,
                |response| Box::pin(async { Ok((response.clone(), None, Default::default())) }),
                || std::future::ready(()),
            )
            .await
            .map(|v| v.0)
        }
    }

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
            resolve_status: None,
            degraded_providers: Vec::new(),
            audio_mode: None,
            preferred_audio_lang: None,
            preferred_subtitle_lang: None,
            season_plan: None,
            episode_parts: Vec::new(),
            continuations: Vec::new(),
            auto_fallback_indices: None,
            auto_play: candidates.first().cloned(),
            candidates,
            elapsed_ms: 420,
            original_language: Some("en".to_string()),
        }
    }

    #[tokio::test]
    async fn degraded_completion_is_shared_once_but_never_cached() {
        for leader in [Priority::Interactive, Priority::Background] {
            let c = PrefetchCoordinator::new();
            let request = sample_request("shared");
            let key = ResolveKey::from_request(&request, None);
            let first = c.resolve_gathered(
                key.clone(),
                leader,
                || async {
                    tokio::task::yield_now().await;
                    Ok(())
                },
                |_| {
                    Box::pin(async {
                        Ok((
                            sample_response(1),
                            None,
                            GatherStatus {
                                retry: Some(sample_request("hydrated")),
                                failures: vec![velvet_proto::ProviderIssue {
                                    provider: "torbox".into(),
                                    reason: "timeout".into(),
                                    retry_after_secs: None,
                                }],
                                ..Default::default()
                            },
                        ))
                    })
                },
                || async {},
            );
            let follower = c.resolve_gathered(
                key.clone(),
                Priority::Interactive,
                || async { Ok(()) },
                |_| Box::pin(async { Ok((sample_response(2), None, Default::default())) }),
                || async {},
            );
            let (a, b) = tokio::join!(biased; first, follower);
            assert!(a.unwrap().2.incomplete());
            let answer = b.unwrap();
            if leader == Priority::Interactive {
                assert_eq!(answer.2.retry.unwrap().media_id, "hydrated");
                let retry = c
                    .resolve_single_flight(key, || async { Ok(sample_response(3)) })
                    .await
                    .unwrap();
                assert_eq!(retry.candidates.len(), 3);
            } else {
                assert_eq!(answer.0.candidates.len(), 2);
            }
        }
    }

    #[tokio::test]
    async fn supplier_loss_fences_an_uncached_degraded_completion() {
        let c = PrefetchCoordinator::new();
        let key = ResolveKey::from_request(&sample_request("movie:1"), None);
        let mut leader = std::pin::pin!(c.resolve_gathered(
            key.clone(),
            Priority::Interactive,
            || async {
                tokio::task::yield_now().await;
                Ok(())
            },
            |_| Box::pin(async {
                let mut status = GatherStatus::default();
                status.failures.push(velvet_proto::ProviderIssue {
                    provider: "torbox".into(),
                    reason: "timeout".into(),
                    retry_after_secs: None,
                });
                Ok((sample_response(1), None, status))
            }),
            || async {},
        ));
        let mut follower =
            std::pin::pin!(c.resolve_single_flight(key, || async { Ok(sample_response(2)) }));
        assert!(futures::poll!(&mut leader).is_pending());
        assert!(futures::poll!(&mut follower).is_pending());
        leader.await.unwrap();
        assert!(c.resolves.lock().unwrap().cache.is_empty());
        c.forget_sources(|p, _| p == "realdebrid");
        assert_eq!(follower.await.unwrap().candidates.len(), 2);
    }

    #[tokio::test]
    async fn loss_after_completion_fences_a_sleeping_follower() {
        let c = PrefetchCoordinator::new();
        let key = ResolveKey::from_request(&sample_request("movie:1"), None);
        let mut leader = std::pin::pin!(c.resolve_single_flight(key.clone(), || async {
            tokio::task::yield_now().await;
            Ok(sample_response(1))
        }));
        let mut follower =
            std::pin::pin!(c.resolve_single_flight(key, || async { Ok(sample_response(2)) }));
        assert!(futures::poll!(&mut leader).is_pending());
        assert!(futures::poll!(&mut follower).is_pending());
        leader.await.unwrap();
        c.forget_sources(|p, _| p == "realdebrid");
        assert_eq!(follower.await.unwrap().candidates.len(), 2);
    }

    #[tokio::test]
    async fn a_supplier_loss_evicts_only_rankings_that_used_that_supplier() {
        let coordinator = PrefetchCoordinator::new();
        let key = ResolveKey::from_request(&sample_request("movie:1"), None);
        let gather = || std::future::ready(Ok(sample_response(1)));
        let resolve = || coordinator.resolve_single_flight(key.clone(), gather);
        let hash = "0".repeat(40);
        assert_ne!(resolve().await.unwrap().elapsed_ms, 0);
        coordinator.forget_sources(|p, h| p == "another" && h == hash);
        assert_eq!(resolve().await.unwrap().elapsed_ms, 0);
        coordinator.forget_sources(|p, h| p == "realdebrid" && h == hash);
        assert_ne!(resolve().await.unwrap().elapsed_ms, 0);
    }

    #[tokio::test]
    async fn outcomes_and_probes_evict_equivalent_hash_spellings() {
        let hex = "abcdef0123456789abcdef0123456789abcdef01";
        let base32 = "VPG66AJDIVTYTK6N54ASGRLHRGV433YB";
        let key = ResolveKey::from_request(&sample_request("movie:1"), None);
        for (hash, alias) in [(hex, base32), (base32, hex)] {
            let coordinator = PrefetchCoordinator::new();
            let resolve = || {
                coordinator.resolve_single_flight(key.clone(), || async {
                    let mut response = sample_response(1);
                    response.candidates[0].info_hash = Some(hash.into());
                    response.auto_play = response.candidates.first().cloned();
                    Ok(response)
                })
            };
            assert_ne!(resolve().await.unwrap().elapsed_ms, 0);
            drop(coordinator.begin_info_hash_write(&"a".repeat(40)));
            assert_eq!(resolve().await.unwrap().elapsed_ms, 0);
            drop(coordinator.begin_info_hash_write(alias));
            assert_ne!(resolve().await.unwrap().elapsed_ms, 0);
        }
    }

    #[tokio::test]
    async fn committed_write_reuses_gathered_candidates_and_wakes_follower_with_fresh_rank() {
        let coordinator = Arc::new(PrefetchCoordinator::new());
        let key = ResolveKey::from_request(&sample_request("movie:1"), None);
        let notify = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let commits = Arc::new(AtomicU64::new(0));
        let gathered = Arc::new(AtomicU64::new(0));
        let task = {
            let coordinator = coordinator.clone();
            let key = key.clone();
            let notify = notify.clone();
            let release = release.clone();
            let commits = commits.clone();
            let gathered = gathered.clone();
            tokio::spawn(async move {
                coordinator
                    .resolve_gathered(
                        key,
                        Priority::Interactive,
                        || {
                            gathered.fetch_add(1, Ordering::Relaxed);
                            std::future::ready(Ok(sample_response(1)))
                        },
                        |prepared| {
                            let count = commits.load(Ordering::Relaxed);
                            let mut response = prepared.clone();
                            response.candidates[0].score = count as i32;
                            Box::pin(std::future::ready(Ok((response, None, Default::default()))))
                        },
                        || async {
                            if commits.load(Ordering::Relaxed) == 0 {
                                notify.notify_one();
                                release.notified().await;
                            }
                        },
                    )
                    .await
                    .unwrap()
                    .0
            })
        };
        notify.notified().await;
        let follower = {
            let coordinator = coordinator.clone();
            let key = key.clone();
            tokio::spawn(async move {
                coordinator
                    .resolve_single_flight(key, || async { panic!("leader lost the flight") })
                    .await
                    .unwrap()
            })
        };
        while coordinator.stats().in_flight_joins == 0 {
            tokio::task::yield_now().await;
        }
        let write = coordinator.begin_info_hash_write("a");
        release.notify_one();
        tokio::task::yield_now().await;
        assert!(!task.is_finished());
        commits.store(1, Ordering::Relaxed);
        drop(write);
        assert_eq!(task.await.unwrap().candidates[0].score, 1);
        assert_eq!(follower.await.unwrap().candidates[0].score, 1);
        assert_eq!(gathered.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn movie_alias_write_retires_cache_hits_for_both_identities() {
        let coordinator = PrefetchCoordinator::new();
        let ids = ["movie:561", "al:2", "work:8", "movie:9"];
        let keys = ids.map(|id| ResolveKey::from_request(&sample_request(id), None));
        for key in &keys {
            coordinator
                .resolve_single_flight(key.clone(), || async { Ok(sample_response(1)) })
                .await
                .unwrap();
        }
        coordinator
            .begin_movie_alias_write(561, 2, 8)
            .commit_alias();
        for (i, key) in keys.into_iter().enumerate() {
            let response = coordinator
                .resolve_single_flight(key, || async { Ok(sample_response(2)) })
                .await
                .unwrap();
            assert_eq!(response.candidates.len(), if i < 3 { 2 } else { 1 });
        }
    }

    #[tokio::test]
    async fn direct_url_in_list_or_auto_play_is_not_retained() {
        let coordinator = PrefetchCoordinator::new();
        for only_auto_play in [false, true] {
            let key = ResolveKey::from_request(&sample_request("movie:561"), None);
            coordinator
                .resolve_single_flight(key.clone(), || async {
                    let mut response = sample_response(1);
                    let candidate = if only_auto_play {
                        response.auto_play.as_mut().unwrap()
                    } else {
                        &mut response.candidates[0]
                    };
                    candidate.direct_url = Some("https://fixture.invalid/play".into());
                    Ok(response)
                })
                .await
                .unwrap();
            let response = coordinator
                .resolve_single_flight(key, || async { Ok(sample_response(2)) })
                .await
                .unwrap();
            assert_eq!(response.candidates.len(), 2);
            coordinator.clear_resolve_cache();
        }
    }

    #[tokio::test]
    async fn a_failed_resolve_leaves_the_key_available_for_retry() {
        let coordinator = PrefetchCoordinator::new();
        let key = ResolveKey::from_request(&sample_request("movie:561"), None);
        let failure = coordinator
            .resolve_single_flight(key.clone(), || async {
                Err(anyhow::anyhow!("fixture provider unavailable"))
            })
            .await;
        assert!(failure.is_err());
        let retried = coordinator
            .resolve_single_flight(key, || async { Ok(sample_response(1)) })
            .await
            .unwrap();
        assert_eq!(retried.candidates.len(), 1);
        assert_eq!(coordinator.stats().cache_hits, 0);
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
        assert!(
            coord.try_acquire_prefetch().is_none(),
            "3rd speculative must shed"
        );
        drop(p1);
        let p3 = coord.try_acquire_prefetch().expect("permit freed");
        drop(p2);
        drop(p3);

        coord.record_prefetch_failure();
        assert!(
            coord.try_acquire_prefetch().is_none(),
            "backoff must skip speculative"
        );
        let stats = coord.stats();
        assert_eq!(stats.prefetch_accepted, 3);
        assert_eq!(stats.prefetch_shed, 1);
        assert_eq!(stats.backoff_skips, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_write_fence_returns_uncached_after_deadline() {
        let coordinator = Arc::new(PrefetchCoordinator::new());
        let key = ResolveKey::from_request(&sample_request("movie:777"), None);
        let held_write = coordinator.begin_info_hash_write("deadbeef");

        let response = coordinator
            .resolve_single_flight(key.clone(), || async { Ok(sample_response(1)) })
            .await
            .unwrap();
        assert_eq!(response.candidates.len(), 1);
        assert_eq!(coordinator.stats().cache_hits, 0);

        drop(held_write);
        // Because the previous resolve finished while the write fence was held, it must NOT
        // have been cached; the next call gathers fresh results.
        let fresh = coordinator
            .resolve_single_flight(key, || async { Ok(sample_response(2)) })
            .await
            .unwrap();
        assert_eq!(fresh.candidates.len(), 2);
        assert_eq!(coordinator.stats().cache_hits, 0);
    }

    #[tokio::test]
    async fn self_movie_alias_commit_does_not_regather_calling_flight_but_regathers_peer() {
        let coordinator = Arc::new(PrefetchCoordinator::new());
        let caller_key = ResolveKey::from_request(&sample_request("movie:561"), None);
        let peer_key = ResolveKey::from_request(&sample_request("al:2"), None);
        let caller_gathers = Arc::new(AtomicU64::new(0));
        let peer_gathers = Arc::new(AtomicU64::new(0));
        let peer_started = Arc::new(Notify::new());
        let release_peer = Arc::new(Notify::new());

        let peer = {
            let coordinator = Arc::clone(&coordinator);
            let peer_key = peer_key.clone();
            let peer_gathers = Arc::clone(&peer_gathers);
            let peer_started = Arc::clone(&peer_started);
            let release_peer = Arc::clone(&release_peer);
            tokio::spawn(async move {
                coordinator
                    .resolve_single_flight(peer_key, || {
                        let peer_gathers = Arc::clone(&peer_gathers);
                        let peer_started = Arc::clone(&peer_started);
                        let release_peer = Arc::clone(&release_peer);
                        async move {
                            let n = peer_gathers.fetch_add(1, Ordering::SeqCst);
                            if n == 0 {
                                peer_started.notify_one();
                                release_peer.notified().await;
                            }
                            Ok(sample_response((n + 1) as usize))
                        }
                    })
                    .await
                    .unwrap()
            })
        };
        peer_started.notified().await;

        let caller_response = coordinator
            .resolve_single_flight(caller_key.clone(), || {
                let coordinator = Arc::clone(&coordinator);
                let caller_key = caller_key.clone();
                let caller_gathers = Arc::clone(&caller_gathers);
                async move {
                    caller_gathers.fetch_add(1, Ordering::SeqCst);
                    coordinator
                        .begin_movie_alias_write(561, 2, 8)
                        .commit_alias_except(Some(&caller_key));
                    Ok(sample_response(1))
                }
            })
            .await
            .unwrap();
        assert_eq!(caller_response.candidates.len(), 1);
        assert_eq!(
            caller_gathers.load(Ordering::SeqCst),
            1,
            "calling flight must not throw away its own post-link gather"
        );

        release_peer.notify_one();
        let peer_response = peer.await.unwrap();
        assert_eq!(
            peer_gathers.load(Ordering::SeqCst),
            2,
            "peer flight on al:2 must still regather after alias commit"
        );
        assert_eq!(peer_response.candidates.len(), 2);
    }

    #[tokio::test]
    async fn store_overwrite_does_not_evict_unrelated_entry() {
        let coordinator = PrefetchCoordinator::with_limits(
            Duration::from_secs(60),
            2,
            2,
            Duration::from_secs(60),
        );
        let k1 = ResolveKey::from_request(&sample_request("movie:1"), None);
        let k2 = ResolveKey::from_request(&sample_request("movie:2"), None);
        coordinator
            .resolve_single_flight(k1.clone(), || async { Ok(sample_response(1)) })
            .await
            .unwrap();
        coordinator
            .resolve_single_flight(k2.clone(), || async { Ok(sample_response(1)) })
            .await
            .unwrap();
        {
            let mut state = coordinator.resolves.lock().unwrap();
            coordinator.store(
                &mut state,
                k1.clone(),
                Arc::new((sample_response(2), None, Default::default())),
                Priority::Interactive,
            );
            assert_eq!(state.cache.len(), 2);
            assert!(state.cache.contains_key(&k1));
            assert!(state.cache.contains_key(&k2));
        }
    }
}
