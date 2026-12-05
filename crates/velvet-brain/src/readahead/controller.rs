//! Adaptive parallel HTTP Range worker controller, stall watchdog/hedging, and zero-copy body stream.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use futures::{Stream, StreamExt};
use tokio::sync::watch;
use tokio::task::JoinSet;

use super::ring::{BodyLease, Generation, PopOutcome, PushOutcome, Slot};
use super::{
    FallbackReason, PlaybackLane, ReadAheadMetrics, ReadAheadMode, ReadAheadService,
    UpstreamFault, ValidatedUpstream,
};

const SPECULATIVE_HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const FRONTIER_HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const SPECULATIVE_CHUNK_IDLE: Duration = Duration::from_secs(8);
const FRONTIER_CHUNK_IDLE: Duration = Duration::from_secs(12);
const CONTROL_TICK: Duration = Duration::from_millis(200);
const SCALE_DOWN_HOLD: Duration = Duration::from_secs(5);

/// Zero-copy async stream of bytes yielded directly to Axum's HTTP response body.
/// Owns [`BodyLease`], so dropping the response body cancels all workers and frees all RAM instantly.
pub struct ReadAheadStream {
    generation: Arc<Generation>,
    _lease: BodyLease,
    metrics: Arc<ReadAheadMetrics>,
    wake_rx: watch::Receiver<u64>,
    stop_rx: watch::Receiver<bool>,
}

impl ReadAheadStream {
    pub(crate) fn new(
        generation: Arc<Generation>,
        lease: BodyLease,
        metrics: Arc<ReadAheadMetrics>,
    ) -> Self {
        let wake_rx = generation.subscribe_wake();
        let stop_rx = generation.subscribe_stop();
        Self {
            generation,
            _lease: lease,
            metrics,
            wake_rx,
            stop_rx,
        }
    }

    pub fn generation(&self) -> &Arc<Generation> {
        &self.generation
    }

    pub fn last_fault(&self) -> Option<UpstreamFault> {
        self.generation.terminal_error()
    }

    /// Pulls the next zero-copy `Bytes` fragment at the current cursor.
    pub async fn next_chunk(&mut self) -> Option<Result<Bytes, std::io::Error>> {
        self.generation.note_consumer_poll();
        let mut waited_since: Option<Instant> = None;
        loop {
            let cur = self.generation.cursor();
            if cur > self.generation.end_offset {
                return None;
            }

            // Always mark the current wake revision seen BEFORE inspecting state (lost-wakeup-free).
            let _ = self.wake_rx.borrow_and_update();

            if let Some(fault) = self.generation.terminal_error() {
                return Some(Err(std::io::Error::other(format!(
                    "lan readahead stream aborted: {fault:?}"
                ))));
            }

            let Some(slot) = self.generation.frontier_slot() else {
                // `cur <= end_offset` but ring is closed/drained -> emit error so Hyper aborts
                // rather than ending a Content-Length response cleanly short!
                return Some(Err(std::io::Error::other("lan readahead stream closed")));
            };

            match slot.pop_next(cur) {
                PopOutcome::Chunk {
                    data,
                    slot_finished,
                } => {
                    let len = data.len() as u64;
                    if let Some(since) = waited_since.take() {
                        self.metrics.cache_misses.fetch_add(1, Ordering::Relaxed);
                        self.metrics.frontier_wait_us.fetch_add(
                            since.elapsed().as_micros().min(u64::MAX as u128) as u64,
                            Ordering::Relaxed,
                        );
                    } else {
                        self.metrics.cache_hits.fetch_add(1, Ordering::Relaxed);
                    }
                    self.metrics
                        .delivered_bytes
                        .fetch_add(len, Ordering::Relaxed);
                    self.generation.advance_cursor(len);
                    if slot_finished {
                        self.generation.remove_slot(slot.index);
                    }
                    return Some(Ok(data));
                }
                PopOutcome::EndOfSlot => {
                    self.generation.remove_slot(slot.index);
                    continue;
                }
                PopOutcome::Failed(fault) => {
                    return Some(Err(std::io::Error::other(format!(
                        "lan readahead chunk failed: {fault:?}"
                    ))));
                }
                PopOutcome::Wait => {
                    if waited_since.is_none() {
                        waited_since = Some(Instant::now());
                        self.generation.note_consumer_waiting();
                    }
                    if *self.stop_rx.borrow() {
                        if let Some(fault) = self.generation.terminal_error() {
                            return Some(Err(std::io::Error::other(format!(
                                "lan readahead stream aborted: {fault:?}"
                            ))));
                        }
                        return Some(Err(std::io::Error::other("lan readahead stream cancelled")));
                    }
                    tokio::select! {
                        biased;
                        res = self.stop_rx.wait_for(|s| *s) => {
                            let _ = res;
                            if let Some(fault) = self.generation.terminal_error() {
                                return Some(Err(std::io::Error::other(format!(
                                    "lan readahead stream aborted: {fault:?}"
                                ))));
                            }
                            return Some(Err(std::io::Error::other("lan readahead stream cancelled")));
                        }
                        changed = self.wake_rx.changed() => {
                            if changed.is_err() {
                                return Some(Err(std::io::Error::other("lan readahead wake closed")));
                            }
                        }
                    }
                }
            }
        }
    }

    /// Converts this reader into a `Stream` suitable for `axum::body::Body::from_stream`.
    pub fn into_body_stream(
        self,
    ) -> Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static>> {
        Box::pin(futures::stream::unfold(self, |mut reader| async move {
            reader.next_chunk().await.map(|item| (item, reader))
        }))
    }
}

struct WorkerMeta {
    slot: Arc<Slot>,
    slot_index: u64,
    is_hedge: bool,
    abort: tokio::task::AbortHandle,
}

enum WorkerOutcome {
    Completed {
        slot_index: u64,
        attempt: u64,
        is_hedge: bool,
    },
    Stale {
        slot: Arc<Slot>,
        attempt: u64,
        is_hedge: bool,
    },
    ShortRead {
        slot: Arc<Slot>,
        attempt: u64,
        is_hedge: bool,
    },
    PermitDeferred {
        slot: Arc<Slot>,
        attempt: u64,
        is_hedge: bool,
    },
    Fault {
        slot: Arc<Slot>,
        attempt: u64,
        is_hedge: bool,
        used_pin_epoch: Option<u64>,
        fault: UpstreamFault,
    },
}

/// Ensures that any incomplete exit of the generation controller (shutdown, panic, or break)
/// ALWAYS stops and wakes the generation so a downstream 206 body can never hang indefinitely.
struct ControllerExitGuard {
    generation: Arc<Generation>,
}

impl Drop for ControllerExitGuard {
    fn drop(&mut self) {
        if self.generation.cursor() <= self.generation.end_offset && !self.generation.is_stopped() {
            self.generation.cancel_and_drain();
        }
    }
}

/// Spawns the generation's adaptive worker controller.
pub(crate) fn spawn_generation_controller(
    service: Arc<ReadAheadService>,
    lane: Arc<PlaybackLane>,
    generation: Arc<Generation>,
) {
    tokio::spawn(async move {
        run_controller(service, lane, generation).await;
    });
}

async fn run_controller(
    service: Arc<ReadAheadService>,
    lane: Arc<PlaybackLane>,
    generation: Arc<Generation>,
) {
    let _exit_guard = ControllerExitGuard {
        generation: generation.clone(),
    };
    let cfg = service.config().clone();
    let metrics = service.metrics().clone();
    let mut stop_rx = generation.subscribe_stop();
    let mut wake_rx = generation.subscribe_wake();
    let mut shutdown_rx = service.subscribe_shutdown();

    let mut workers: JoinSet<WorkerOutcome> = JoinSet::new();
    let mut active_meta: HashMap<u64, WorkerMeta> = HashMap::new();
    let mut completed_chunks: u64 = 0;
    let mut retry_count: u64 = 0;
    let mut target_workers: usize = 1;
    let mut hedge_in_flight = false;
    let mut last_hedge_at: Option<Instant> = None;
    let mut high_runway_since: Option<Instant> = None;
    let mut pinned_gone_retried = false;

    let started_at = Instant::now();
    let mut last_sample_at = started_at;
    let mut last_sample_cursor = generation.cursor();
    let mut drain_bps_ewma: f64 = 0.0;

    let hedge_delay = Duration::from_millis(cfg.hedge_delay_ms);
    let hedge_cooldown = (hedge_delay.saturating_mul(4))
        .clamp(Duration::from_millis(500), Duration::from_secs(30));
    let pause_after = Duration::from_secs(cfg.pause_after_secs);
    let evict_after = Duration::from_secs(cfg.evict_after_secs);
    let auto_threshold_bps = (cfg.auto_bitrate_mbps as u64) * 1_000_000;
    let auto_size_threshold = (cfg.auto_min_size_gib as u64) * 1024 * 1024 * 1024;
    let stream_window = cfg.max_stream_bytes();

    let mut tick = tokio::time::interval(CONTROL_TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        // Mark wake revision seen BEFORE inspecting state so no wakeup between inspect and select
        // can ever be missed!
        let _ = wake_rx.borrow_and_update();

        if *stop_rx.borrow() || *shutdown_rx.borrow() {
            if *shutdown_rx.borrow() {
                generation.cancel_and_drain();
            }
            break;
        }
        let now = Instant::now();
        let cur = generation.cursor();
        if cur > generation.end_offset {
            break;
        }

        // Check idle consumer timeout (starts only after consumer begins reading!).
        let idle = generation.consumer_idle_duration(now);
        if idle >= evict_after {
            generation.cancel_and_drain();
            break;
        }
        let consumer_paused = idle >= pause_after;

        // Effective concurrency ceiling considering provider policy, 429 cooldowns, and session clamp.
        let effective_cap = if lane.is_clamped_to_one()
            || !lane.provider_limiter.parallel_allowed_now(now)
            || lane.fallback_reason().is_some()
        {
            1
        } else {
            lane.effective_max_workers.min(cfg.max_workers).max(1)
        };
        target_workers = target_workers.min(effective_cap).max(1);

        let runway = generation.contiguous_runway_bytes();
        metrics
            .buffered_bytes_ahead
            .store(generation.total_buffered_bytes(), Ordering::Relaxed);

        let first_byte_ready = generation.first_byte_delivered()
            || generation
                .frontier_slot()
                .is_some_and(|s| s.next_publish() > s.start);

        if !consumer_paused && effective_cap > 1 && first_byte_ready {
            match cfg.mode {
                ReadAheadMode::On => {
                    target_workers = effective_cap;
                }
                ReadAheadMode::Auto => {
                    let qualified_by_prior = (lane
                        .avg_bitrate_bps
                        .is_some_and(|bps| bps >= auto_threshold_bps)
                        || generation.total_size >= auto_size_threshold)
                        && (completed_chunks >= 2
                            || now.saturating_duration_since(started_at) >= Duration::from_secs(2));
                    let qualified_by_drain = drain_bps_ewma as u64 >= auto_threshold_bps;
                    let qualified_by_starvation = generation.is_consumer_waiting()
                        || (runway < generation.chunk_size.saturating_mul(2)
                            && completed_chunks >= 1);

                    if (qualified_by_prior || qualified_by_drain || qualified_by_starvation)
                        && runway < stream_window / 2
                    {
                        target_workers = (target_workers + 1).min(effective_cap);
                        high_runway_since = None;
                    } else if runway > (stream_window * 3) / 4 {
                        match high_runway_since {
                            Some(since)
                                if now.saturating_duration_since(since) >= SCALE_DOWN_HOLD =>
                            {
                                target_workers = target_workers.saturating_sub(1).max(1);
                                high_runway_since = Some(now);
                            }
                            None => high_runway_since = Some(now),
                            _ => {}
                        }
                    } else {
                        high_runway_since = None;
                    }
                }
                ReadAheadMode::Off => break,
            }
        }

        let provider_retry_paused = lane.provider_limiter.retry_after_remaining(now).is_some();

        // Stall watchdog & bounded frontier hedging.
        let can_hedge = !hedge_in_flight
            && !provider_retry_paused
            && !lane.is_clamped_to_one()
            && lane.fallback_reason().is_none()
            && lane.provider_limiter.parallel_allowed_now(now)
            && last_hedge_at
                .is_none_or(|last| now.saturating_duration_since(last) >= hedge_cooldown);

        if can_hedge
            && let Some(frontier) = generation.frontier_slot()
        {
            let attempt = generation.next_attempt_id();
            if let Some(resume_off) = frontier.try_claim_hedge(attempt, now, hedge_delay) {
                if active_meta.len() >= effective_cap
                    && let Some((&furthest_attempt, _)) = active_meta
                        .iter()
                        .filter(|(_, m)| m.slot_index != frontier.index && !m.is_hedge)
                        .max_by_key(|(_, m)| m.slot_index)
                    && let Some(meta) = active_meta.remove(&furthest_attempt)
                {
                    meta.abort.abort();
                    let _ = meta.slot.release_for_retry(furthest_attempt, None, false);
                }

                hedge_in_flight = true;
                last_hedge_at = Some(now);
                metrics.hedges.fetch_add(1, Ordering::Relaxed);
                let abort = spawn_worker(
                    &mut workers,
                    service.clone(),
                    lane.clone(),
                    generation.clone(),
                    frontier.clone(),
                    attempt,
                    resume_off,
                    true,
                    true,
                );
                active_meta.insert(
                    attempt,
                    WorkerMeta {
                        slot: frontier,
                        slot_index: generation.slot_index_for(cur),
                        is_hedge: true,
                        abort,
                    },
                );
            }
        }

        // Schedule new workers up to `target_workers` (respecting provider-wide Retry-After!).
        if !provider_retry_paused {
            while active_meta.len() < target_workers {
                let allow_speculative = !consumer_paused && first_byte_ready;
                let Some((slot, is_frontier)) =
                    generation.pick_next_work(stream_window, allow_speculative)
                else {
                    break;
                };
                let attempt = generation.next_attempt_id();
                let Some(resume_off) =
                    slot.try_claim(attempt, now, &generation.stream_budget, is_frontier)
                else {
                    break;
                };
                let slot_index = slot.index;
                let abort = spawn_worker(
                    &mut workers,
                    service.clone(),
                    lane.clone(),
                    generation.clone(),
                    slot.clone(),
                    attempt,
                    resume_off,
                    is_frontier,
                    false,
                );
                active_meta.insert(
                    attempt,
                    WorkerMeta {
                        slot,
                        slot_index,
                        is_hedge: false,
                        abort,
                    },
                );
                if !first_byte_ready {
                    break;
                }
            }
        }

        tokio::select! {
            biased;
            _ = stop_rx.wait_for(|s| *s) => break,
            _ = shutdown_rx.wait_for(|s| *s) => {
                generation.cancel_and_drain();
                break;
            }
            joined = workers.join_next(), if !workers.is_empty() => {
                match joined {
                    Some(Ok(outcome)) => {
                        match outcome {
                            WorkerOutcome::Completed { slot_index, attempt, is_hedge } => {
                                active_meta.remove(&attempt);
                                if is_hedge {
                                    hedge_in_flight = false;
                                }
                                let losers: Vec<u64> = active_meta
                                    .iter()
                                    .filter(|(_, m)| m.slot_index == slot_index)
                                    .map(|(&id, _)| id)
                                    .collect();
                                for id in losers {
                                    if let Some(m) = active_meta.remove(&id) {
                                        if m.is_hedge {
                                            hedge_in_flight = false;
                                        }
                                        m.abort.abort();
                                        let _ = m.slot.release_for_retry(id, None, false);
                                    }
                                }
                                completed_chunks += 1;
                            }
                            WorkerOutcome::Stale { slot, attempt, is_hedge } => {
                                active_meta.remove(&attempt);
                                if is_hedge {
                                    hedge_in_flight = false;
                                }
                                let _ = slot.release_for_retry(attempt, None, false);
                            }
                            WorkerOutcome::PermitDeferred { slot, attempt, is_hedge } => {
                                active_meta.remove(&attempt);
                                if is_hedge {
                                    hedge_in_flight = false;
                                }
                                let _ = slot.release_for_retry(
                                    attempt,
                                    Some(Instant::now() + Duration::from_millis(50)),
                                    false,
                                );
                            }
                            WorkerOutcome::ShortRead { slot, attempt, is_hedge } => {
                                active_meta.remove(&attempt);
                                if is_hedge {
                                    hedge_in_flight = false;
                                }
                                let (released, short_reads, _) = slot.release_for_retry(attempt, None, true);
                                if released {
                                    if short_reads >= 2 {
                                        lane.trip_fallback(FallbackReason::ProtocolViolation);
                                        metrics.single_stream_fallbacks.fetch_add(1, Ordering::Relaxed);
                                        cancel_speculative(
                                            &mut active_meta,
                                            generation.slot_index_for(generation.cursor()),
                                            &mut hedge_in_flight,
                                        );
                                        target_workers = 1;
                                        if short_reads >= 3 {
                                            generation.fail_generation(UpstreamFault::TruncatedBody);
                                            break;
                                        }
                                    }
                                    metrics.retries.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                            WorkerOutcome::Fault { slot, attempt, is_hedge, used_pin_epoch, fault } => {
                                active_meta.remove(&attempt);
                                if is_hedge {
                                    hedge_in_flight = false;
                                }
                                let now = Instant::now();
                                let cur_frontier_idx = generation.slot_index_for(generation.cursor());
                                match fault {
                                    UpstreamFault::Cancelled => {
                                        let _ = slot.release_for_retry(attempt, None, false);
                                    }
                                    UpstreamFault::TotalMismatch | UpstreamFault::InvalidContentRange => {
                                        let _ = slot.release_for_retry(attempt, None, false);
                                        lane.trip_fallback(FallbackReason::ProtocolViolation);
                                        metrics.single_stream_fallbacks.fetch_add(1, Ordering::Relaxed);
                                        generation.fail_generation(fault);
                                        break;
                                    }
                                    UpstreamFault::NonPartialResponse => {
                                        let _ = slot.release_for_retry(attempt, None, false);
                                        lane.trip_fallback(FallbackReason::RangeUnsupported);
                                        metrics.single_stream_fallbacks.fetch_add(1, Ordering::Relaxed);
                                        generation.fail_generation(fault);
                                        break;
                                    }
                                    UpstreamFault::ValidatorMismatch => {
                                        let _ = slot.release_for_retry(attempt, None, false);
                                        lane.trip_fallback(FallbackReason::ValidatorMismatch);
                                        metrics.single_stream_fallbacks.fetch_add(1, Ordering::Relaxed);
                                        cancel_speculative(&mut active_meta, cur_frontier_idx, &mut hedge_in_flight);
                                        generation.fail_generation(fault);
                                        break;
                                    }
                                    UpstreamFault::RedirectRefused => {
                                        let _ = slot.release_for_retry(attempt, None, false);
                                        lane.trip_fallback(FallbackReason::RedirectRefused);
                                        metrics.single_stream_fallbacks.fetch_add(1, Ordering::Relaxed);
                                        generation.fail_generation(fault);
                                        break;
                                    }
                                    UpstreamFault::OversizedBody | UpstreamFault::ProtocolViolation => {
                                        let _ = slot.release_for_retry(attempt, None, false);
                                        lane.trip_fallback(FallbackReason::ProtocolViolation);
                                        metrics.single_stream_fallbacks.fetch_add(1, Ordering::Relaxed);
                                        cancel_speculative(&mut active_meta, cur_frontier_idx, &mut hedge_in_flight);
                                        // Fail cleanly so the slot is never stranded and TV reconnects to passthrough.
                                        generation.fail_generation(fault);
                                        break;
                                    }
                                    UpstreamFault::UpstreamGone(_) => {
                                        // Pin-epoch-aware 401/403/404/410 handling: concurrent failures on the
                                        // same expired pin coalesce into ONE original-URL recovery attempt.
                                        let retry_original = if let Some(epoch) = used_pin_epoch {
                                            if lane.spec.clear_pinned_if_epoch(epoch) {
                                                pinned_gone_retried = true;
                                                true
                                            } else {
                                                // Another concurrent worker already cleared this exact pin epoch;
                                                // let this slot retry against the original URL rather than failing early.
                                                epoch < lane.spec.current_pin_epoch() && pinned_gone_retried
                                            }
                                        } else {
                                            false
                                        };
                                        if retry_original {
                                            cancel_speculative(&mut active_meta, cur_frontier_idx, &mut hedge_in_flight);
                                            target_workers = 1;
                                            let _ = slot.release_for_retry(attempt, None, false);
                                        } else {
                                            let _ = slot.release_for_retry(attempt, None, false);
                                            lane.trip_fallback(FallbackReason::UpstreamGone);
                                            metrics.single_stream_fallbacks.fetch_add(1, Ordering::Relaxed);
                                            generation.fail_generation(fault);
                                            break;
                                        }
                                    }
                                    UpstreamFault::RateLimited { retry_after_secs } => {
                                        let retry_after = retry_after_secs.map(Duration::from_secs);
                                        let (wait, is_new_event) =
                                            lane.provider_limiter.record_rate_limit(retry_after, now);
                                        if is_new_event {
                                            metrics.rate_limits_429.fetch_add(1, Ordering::Relaxed);
                                        }
                                        let circuit_opened = lane.record_session_429(now);
                                        cancel_speculative(&mut active_meta, cur_frontier_idx, &mut hedge_in_flight);
                                        target_workers = 1;
                                        let _ = slot.release_for_retry(attempt, Some(now + wait), false);
                                        if circuit_opened {
                                            metrics.single_stream_fallbacks.fetch_add(1, Ordering::Relaxed);
                                            generation.fail_generation(fault);
                                            break;
                                        }
                                    }
                                    UpstreamFault::ServiceUnavailable { retry_after_secs } => {
                                        let max_retries = (completed_chunks / 10).saturating_add(3);
                                        retry_count += 1;
                                        metrics.retries.fetch_add(1, Ordering::Relaxed);
                                        cancel_speculative(&mut active_meta, cur_frontier_idx, &mut hedge_in_flight);
                                        target_workers = 1;
                                        if retry_count > max_retries {
                                            let _ = slot.release_for_retry(attempt, None, false);
                                            lane.trip_fallback(FallbackReason::RetryBudgetExhausted);
                                            metrics.single_stream_fallbacks.fetch_add(1, Ordering::Relaxed);
                                            generation.fail_generation(fault);
                                            break;
                                        }
                                        let wait = if let Some(secs) = retry_after_secs {
                                            let d = Duration::from_secs(secs);
                                            let _ = lane.provider_limiter.record_rate_limit(Some(d), now);
                                            d
                                        } else {
                                            backoff_for_attempt(retry_count)
                                        };
                                        let _ = slot.release_for_retry(attempt, Some(now + wait), false);
                                    }
                                    UpstreamFault::RangeNotSatisfiable => {
                                        let _ = slot.release_for_retry(attempt, None, false);
                                        generation.fail_generation(fault);
                                        break;
                                    }
                                    UpstreamFault::Timeout
                                    | UpstreamFault::Connect
                                    | UpstreamFault::BodyIo
                                    | UpstreamFault::UnexpectedStatus(_)
                                    | UpstreamFault::Refused
                                    | UpstreamFault::TruncatedBody => {
                                        let max_retries = (completed_chunks / 10).saturating_add(3);
                                        retry_count += 1;
                                        metrics.retries.fetch_add(1, Ordering::Relaxed);
                                        if retry_count > max_retries {
                                            let _ = slot.release_for_retry(attempt, None, false);
                                            lane.trip_fallback(FallbackReason::RetryBudgetExhausted);
                                            metrics.single_stream_fallbacks.fetch_add(1, Ordering::Relaxed);
                                            generation.fail_generation(fault);
                                            break;
                                        }
                                        let backoff = backoff_for_attempt(retry_count);
                                        let _ = slot.release_for_retry(attempt, Some(now + backoff), false);
                                        if slot.index == cur_frontier_idx {
                                            generation.notify();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Some(Err(join_err)) if join_err.is_panic() => {
                        // An unexpected worker panic must fail the generation cleanly rather than
                        // stranding a slot forever.
                        generation.fail_generation(UpstreamFault::BodyIo);
                        break;
                    }
                    Some(Err(_)) | None => {}
                }
            }
            _ = wake_rx.changed() => {}
            _ = tick.tick() => {
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(last_sample_at).as_secs_f64();
                if elapsed >= 0.15 {
                    let cur = generation.cursor();
                    let delta_bytes = cur.saturating_sub(last_sample_cursor);
                    let inst_bps = (delta_bytes as f64 * 8.0) / elapsed;
                    if drain_bps_ewma == 0.0 {
                        drain_bps_ewma = inst_bps;
                    } else {
                        drain_bps_ewma = drain_bps_ewma * 0.7 + inst_bps * 0.3;
                    }
                    metrics
                        .sustained_bps_x10
                        .store((drain_bps_ewma * 10.0) as u64, Ordering::Relaxed);
                    last_sample_at = now;
                    last_sample_cursor = cur;
                }
            }
        }
    }

    for (id, meta) in active_meta.drain() {
        meta.abort.abort();
        let _ = meta.slot.release_for_retry(id, None, false);
    }
    workers.abort_all();
    while workers.join_next().await.is_some() {}
}

fn cancel_speculative(
    active_meta: &mut HashMap<u64, WorkerMeta>,
    frontier_idx: u64,
    hedge_in_flight: &mut bool,
) {
    let to_abort: Vec<u64> = active_meta
        .iter()
        .filter(|(_, m)| m.slot_index != frontier_idx || m.is_hedge)
        .map(|(&id, _)| id)
        .collect();
    for id in to_abort {
        if let Some(meta) = active_meta.remove(&id) {
            if meta.is_hedge {
                *hedge_in_flight = false;
            }
            meta.abort.abort();
            let _ = meta.slot.release_for_retry(id, None, false);
        }
    }
}

fn backoff_for_attempt(attempt: u64) -> Duration {
    let shift = attempt.saturating_sub(1).min(4);
    let base_ms = 150u64.saturating_mul(1u64 << shift);
    Duration::from_millis(base_ms.min(2500))
}

#[allow(clippy::too_many_arguments)]
fn spawn_worker(
    workers: &mut JoinSet<WorkerOutcome>,
    service: Arc<ReadAheadService>,
    lane: Arc<PlaybackLane>,
    generation: Arc<Generation>,
    slot: Arc<Slot>,
    attempt: u64,
    resume_offset: u64,
    is_frontier: bool,
    is_hedge: bool,
) -> tokio::task::AbortHandle {
    workers.spawn(async move {
        struct WorkerMetricGuard(Arc<ReadAheadMetrics>);
        impl Drop for WorkerMetricGuard {
            fn drop(&mut self) {
                self.0.record_worker_stop();
            }
        }

        let metrics = service.metrics().clone();
        metrics.record_worker_start();
        let _guard = WorkerMetricGuard(metrics.clone());

        let mut stop_rx = generation.subscribe_stop();
        let mut shutdown_rx = service.subscribe_shutdown();

        // Acquire per-provider concurrency permit (reserving 1 permit for frontiers when multiple
        // concurrent streams share this provider; a single stream uses 100% of its worker cap).
        let multi_stream = metrics.active_streams.load(Ordering::Relaxed) > 1;
        let _provider_permit = tokio::select! {
            biased;
            _ = stop_rx.wait_for(|s| *s) => {
                return WorkerOutcome::Fault {
                    slot,
                    attempt,
                    is_hedge,
                    used_pin_epoch: None,
                    fault: UpstreamFault::Cancelled,
                };
            }
            _ = shutdown_rx.wait_for(|s| *s) => {
                return WorkerOutcome::Fault {
                    slot,
                    attempt,
                    is_hedge,
                    used_pin_epoch: None,
                    fault: UpstreamFault::Cancelled,
                };
            }
            permit = lane.provider_limiter.acquire_permit(is_frontier, multi_stream) => match permit {
                Some(p) => p,
                None => {
                    return WorkerOutcome::PermitDeferred {
                        slot,
                        attempt,
                        is_hedge,
                    };
                }
            }
        };

        // Re-check provider-wide `Retry-After` deadline AFTER acquiring permit.
        if let Some(wait) = lane.provider_limiter.retry_after_remaining(Instant::now()) {
            let cancelled = tokio::select! {
                biased;
                _ = stop_rx.wait_for(|s| *s) => true,
                _ = shutdown_rx.wait_for(|s| *s) => true,
                _ = tokio::time::sleep(wait) => false,
            };
            if cancelled {
                return WorkerOutcome::Fault {
                    slot,
                    attempt,
                    is_hedge,
                    used_pin_epoch: None,
                    fault: UpstreamFault::Cancelled,
                };
            }
        }

        let pinned = lane.spec.pinned();
        let used_pin_epoch = pinned.as_ref().map(|p| p.epoch);
        let header_timeout = if is_frontier {
            FRONTIER_HEADER_TIMEOUT
        } else {
            SPECULATIVE_HEADER_TIMEOUT
        };
        let chunk_idle = if is_frontier {
            FRONTIER_CHUNK_IDLE
        } else {
            SPECULATIVE_CHUNK_IDLE
        };

        let fetch_res = tokio::select! {
            biased;
            _ = stop_rx.wait_for(|s| *s) => Err(UpstreamFault::Cancelled),
            _ = shutdown_rx.wait_for(|s| *s) => Err(UpstreamFault::Cancelled),
            res = service.transport().fetch_range(
                &lane.spec,
                resume_offset,
                slot.end,
                pinned,
                header_timeout,
            ) => res,
        };

        let mut resp = match fetch_res {
            Ok(r) => r,
            Err(fault) => {
                return WorkerOutcome::Fault {
                    slot,
                    attempt,
                    is_hedge,
                    used_pin_epoch,
                    fault,
                };
            }
        };

        // Atomically verify `Content-Range`, `generation.total_size`, and representation validators
        // BEFORE pinning the URL or publishing any bytes!
        if let Err(fault) = lane.verify_and_record_partial(
            &resp.headers,
            resume_offset,
            slot.end,
            Some(generation.total_size),
        ) {
            return WorkerOutcome::Fault {
                slot,
                attempt,
                is_hedge,
                used_pin_epoch,
                fault,
            };
        }

        // Pin final URL ONLY after `verify_and_record_partial` succeeded!
        if used_pin_epoch.is_none()
            && let Some(final_url) = resp.final_url.as_deref()
            && let Ok(validated) =
                ValidatedUpstream::validate(final_url, lane.spec.allow_private()).await
        {
            lane.spec.set_pinned(validated);
        }

        let mut stream_offset = resume_offset;

        loop {
            let next_item = tokio::select! {
                biased;
                _ = stop_rx.wait_for(|s| *s) => {
                    return WorkerOutcome::Fault {
                        slot,
                        attempt,
                        is_hedge,
                        used_pin_epoch,
                        fault: UpstreamFault::Cancelled,
                    };
                }
                _ = shutdown_rx.wait_for(|s| *s) => {
                    return WorkerOutcome::Fault {
                        slot,
                        attempt,
                        is_hedge,
                        used_pin_epoch,
                        fault: UpstreamFault::Cancelled,
                    };
                }
                item = tokio::time::timeout(chunk_idle, resp.body.next()) => item,
            };

            match next_item {
                Ok(Some(Ok(bytes))) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    let raw_len = bytes.len() as u64;
                    metrics.origin_bytes.fetch_add(raw_len, Ordering::Relaxed);
                    let outcome = slot.push_fragment(attempt, stream_offset, bytes, Instant::now());
                    stream_offset = stream_offset.saturating_add(raw_len);
                    match outcome {
                        PushOutcome::Accepted {
                            accepted,
                            discarded,
                            completed,
                        } => {
                            if discarded > 0 {
                                metrics
                                    .discarded_bytes
                                    .fetch_add(discarded, Ordering::Relaxed);
                            }
                            if accepted > 0 {
                                generation.notify();
                            }
                            if completed {
                                return WorkerOutcome::Completed {
                                    slot_index: slot.index,
                                    attempt,
                                    is_hedge,
                                };
                            }
                        }
                        PushOutcome::Stale => {
                            metrics
                                .discarded_bytes
                                .fetch_add(raw_len, Ordering::Relaxed);
                            return WorkerOutcome::Stale {
                                slot,
                                attempt,
                                is_hedge,
                            };
                        }
                        PushOutcome::Oversized { accepted, overflow } => {
                            metrics
                                .discarded_bytes
                                .fetch_add(overflow, Ordering::Relaxed);
                            if accepted > 0 {
                                generation.notify();
                            }
                            return WorkerOutcome::Fault {
                                slot,
                                attempt,
                                is_hedge,
                                used_pin_epoch,
                                fault: UpstreamFault::OversizedBody,
                            };
                        }
                    }
                }
                Ok(Some(Err(fault))) => {
                    return WorkerOutcome::Fault {
                        slot,
                        attempt,
                        is_hedge,
                        used_pin_epoch,
                        fault,
                    };
                }
                Ok(None) => {
                    if slot.next_publish() > slot.end {
                        return WorkerOutcome::Completed {
                            slot_index: slot.index,
                            attempt,
                            is_hedge,
                        };
                    }
                    return WorkerOutcome::ShortRead {
                        slot,
                        attempt,
                        is_hedge,
                    };
                }
                Err(_) => {
                    return WorkerOutcome::Fault {
                        slot,
                        attempt,
                        is_hedge,
                        used_pin_epoch,
                        fault: UpstreamFault::Timeout,
                    };
                }
            }
        }
    })
}
