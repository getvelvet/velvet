//! Bounded zero-copy sliding-window chunk ring with RAII memory permits and frontier reservation.
//!
//! Invariants:
//! - Every byte held in the ring is pre-reserved against both the per-stream [`StreamBudget`]
//!   and the process-wide [`MemoryBudget`] *before* an upstream HTTP Range request is issued.
//! - Emitted fragments carry `Arc<MemoryPermit>` via `Bytes::from_owner` with zero `memcpy`,
//!   keeping RAM charged until the HTTP transport actually finishes writing and drops the slice.
//! - Dedicated frontier headroom (`>= max_streams * chunk_bytes` globally + `2 * chunk_bytes`
//!   per stream) prevents speculative workers from ever deadlocking or starving any frontier.
//! - Each slot tracks distinct live attempt IDs so hedge/primary races can never alias or leave
//!   a slot stranded in `InFlight` after all attempts exit.
//! - `RingInner::closed` is set atomically under the ring lock during `cancel_and_drain` so no
//!   worker can materialize or claim a slot after cancellation.
//! - Lock ordering: `Generation::inner` is NEVER held while locking any `Slot::state`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use tokio::sync::watch;

use super::clock;
use super::{PlaybackLane, ReadAheadMetrics, UpstreamFault};

const MAX_TRANSIENT_RETRIES: u8 = 3;
const MAX_FRONTIER_TRANSIENT_RETRIES: u8 = 5;
const RETRY_BUDGET_RECOVERY: Duration = Duration::from_secs(30);

const PAGE_BYTES: u64 = 4096;
/// Bound fragment metadata per slot when an upstream drips tiny TCP segments.
const MAX_FRAGMENTS_PER_SLOT: usize = 32;

fn bytes_to_pages(bytes: u64) -> u32 {
    let pages = bytes.div_ceil(PAGE_BYTES).max(1);
    u32::try_from(pages).unwrap_or(u32::MAX)
}

/// Which reservation of a [`PageBudget`] a permit's pages came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pool {
    General,
    Frontier,
}

/// A fixed number of pages, taken and returned without a lock. Nothing waits
/// for pages: a caller that gets none tries again after its next wake-up.
struct PagePool {
    cap: usize,
    used: AtomicUsize,
}

impl PagePool {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            used: AtomicUsize::new(0),
        }
    }

    fn try_take(&self, pages: u32) -> bool {
        let pages = pages as usize;
        let mut used = self.used.load(Ordering::Relaxed);
        while pages <= self.cap - used {
            match self.used.compare_exchange_weak(
                used,
                used + pages,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => used = actual,
            }
        }
        false
    }

    fn give_back(&self, pages: u32) {
        let before = self.used.fetch_sub(pages as usize, Ordering::AcqRel);
        debug_assert!(before >= pages as usize, "returned more pages than taken");
    }
}

/// The general pool, and the reserve only a frontier fetch may fall back to.
struct PageBudget {
    general: PagePool,
    frontier: PagePool,
}

impl PageBudget {
    fn new(general_pages: usize, frontier_pages: usize) -> Self {
        Self {
            general: PagePool::new(general_pages),
            frontier: PagePool::new(frontier_pages),
        }
    }

    fn try_take(&self, pages: u32, is_frontier: bool) -> Option<Pool> {
        if self.general.try_take(pages) {
            Some(Pool::General)
        } else if is_frontier && self.frontier.try_take(pages) {
            Some(Pool::Frontier)
        } else {
            None
        }
    }

    fn give_back(&self, pages: u32, pool: Pool) {
        match pool {
            Pool::General => self.general.give_back(pages),
            Pool::Frontier => self.frontier.give_back(pages),
        }
    }
}

/// Process-wide RAM cap across all concurrent LAN read-ahead streams.
pub struct MemoryBudget {
    max_bytes: u64,
    pages: PageBudget,
    active_streams: AtomicUsize,
    used_bytes: AtomicU64,
    peak_bytes: AtomicU64,
}

impl MemoryBudget {
    pub fn new(max_bytes: u64) -> Self {
        Self::with_frontier_reserve(max_bytes, (max_bytes / 4).min(16 * 1024 * 1024))
    }

    pub fn with_frontier_reserve(max_bytes: u64, min_frontier_bytes: u64) -> Self {
        let total_pages = bytes_to_pages(max_bytes) as usize;
        let requested_frontier = bytes_to_pages(min_frontier_bytes) as usize;
        let default_frontier = (total_pages / 4).min(bytes_to_pages(16 * 1024 * 1024) as usize);
        let frontier_pages = requested_frontier
            .max(default_frontier)
            .min(total_pages.saturating_sub(1).max(1))
            .max(1);
        let general_pages = total_pages.saturating_sub(frontier_pages).max(1);
        Self {
            max_bytes,
            pages: PageBudget::new(general_pages, frontier_pages),
            active_streams: AtomicUsize::new(0),
            used_bytes: AtomicU64::new(0),
            peak_bytes: AtomicU64::new(0),
        }
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn used_bytes(&self) -> u64 {
        self.used_bytes.load(Ordering::Acquire)
    }

    pub fn peak_bytes(&self) -> u64 {
        self.peak_bytes.load(Ordering::Acquire)
    }

    pub fn available_bytes(&self) -> u64 {
        self.max_bytes.saturating_sub(self.used_bytes())
    }

    fn record_add(&self, bytes: u64) {
        let now = self.used_bytes.fetch_add(bytes, Ordering::AcqRel) + bytes;
        let mut peak = self.peak_bytes.load(Ordering::Relaxed);
        while now > peak {
            match self.peak_bytes.compare_exchange_weak(
                peak,
                now,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => peak = actual,
            }
        }
    }

    fn record_sub(&self, bytes: u64) {
        saturating_sub_u64(&self.used_bytes, bytes);
    }

    fn allows_speculation(&self, lane_pages: usize) -> bool {
        let streams = self.active_streams.load(Ordering::Acquire).max(1);
        lane_pages <= self.pages.general.cap.div_ceil(streams)
    }
}

/// Per-playback-lane RAM budget (shared across seeks so departing frames still account for RAM).
pub struct StreamBudget {
    global: Arc<MemoryBudget>,
    max_bytes: u64,
    pages: PageBudget,
    used_bytes: AtomicU64,
    peak_bytes: AtomicU64,
}

impl StreamBudget {
    pub fn new(global: Arc<MemoryBudget>, max_bytes: u64, frontier_reserve_bytes: u64) -> Self {
        let total_pages = bytes_to_pages(max_bytes) as usize;
        let frontier_pages = (bytes_to_pages(frontier_reserve_bytes) as usize)
            .min(total_pages.saturating_sub(1).max(1))
            .max(1);
        let speculative_pages = total_pages.saturating_sub(frontier_pages).max(1);
        Self {
            global,
            max_bytes,
            pages: PageBudget::new(speculative_pages, frontier_pages),
            used_bytes: AtomicU64::new(0),
            peak_bytes: AtomicU64::new(0),
        }
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn used_bytes(&self) -> u64 {
        self.used_bytes.load(Ordering::Acquire)
    }

    pub fn peak_bytes(&self) -> u64 {
        self.peak_bytes.load(Ordering::Acquire)
    }

    pub(super) fn add_active_stream(&self) {
        self.global.active_streams.fetch_add(1, Ordering::AcqRel);
    }

    pub(super) fn remove_active_stream(&self) {
        self.global.active_streams.fetch_sub(1, Ordering::AcqRel);
    }

    /// Non-blocking pre-fetch reservation for `bytes`.
    pub fn try_reserve(
        self: &Arc<Self>,
        bytes: u64,
        is_frontier: bool,
    ) -> Option<Arc<MemoryPermit>> {
        let pages = bytes_to_pages(bytes);
        let rounded = (pages as u64) * PAGE_BYTES;

        let stream_pool = self.pages.try_take(pages, is_frontier)?;

        // Existing reservations remain valid when another lane joins. Fresh
        // speculative reservations wait for the lane to drain into its share.
        let lane_pages = self.pages.general.used.load(Ordering::Acquire);
        let global_pool = if is_frontier || self.global.allows_speculation(lane_pages) {
            self.global.pages.try_take(pages, is_frontier)
        } else {
            None
        };
        let Some(global_pool) = global_pool else {
            self.pages.give_back(pages, stream_pool);
            return None;
        };

        self.global.record_add(rounded);
        let now = self.used_bytes.fetch_add(rounded, Ordering::AcqRel) + rounded;
        let mut peak = self.peak_bytes.load(Ordering::Relaxed);
        while now > peak {
            match self.peak_bytes.compare_exchange_weak(
                peak,
                now,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => peak = actual,
            }
        }

        Some(Arc::new(MemoryPermit {
            bytes: rounded,
            pages,
            global: self.global.clone(),
            global_pool,
            stream: self.clone(),
            stream_pool,
        }))
    }
}

/// RAII memory reservation guard. Dropping the last `Arc<MemoryPermit>` immediately releases
/// both stream and global RAM.
pub struct MemoryPermit {
    bytes: u64,
    pages: u32,
    global: Arc<MemoryBudget>,
    global_pool: Pool,
    stream: Arc<StreamBudget>,
    stream_pool: Pool,
}

impl MemoryPermit {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for MemoryPermit {
    fn drop(&mut self) {
        // Bytes before pages, so whoever takes these pages next never sees
        // `used_bytes` above the cap.
        self.global.record_sub(self.bytes);
        saturating_sub_u64(&self.stream.used_bytes, self.bytes);
        self.global.pages.give_back(self.pages, self.global_pool);
        self.stream.pages.give_back(self.pages, self.stream_pool);
    }
}

fn saturating_sub_u64(atom: &AtomicU64, delta: u64) {
    let mut cur = atom.load(Ordering::Acquire);
    loop {
        let next = cur.saturating_sub(delta);
        match atom.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotStatus {
    Pending,
    InFlight,
    Complete,
    Failed(UpstreamFault),
}

struct SlotState {
    next_publish: u64,
    next_consume: u64,
    pieces: VecDeque<Bytes>,
    status: SlotStatus,
    /// Distinct currently live worker attempts on this slot (at most 2: primary + hedge).
    live_attempts: Vec<u64>,
    headers_received: bool,
    last_progress: Option<Instant>,
    retry_at: Option<Instant>,
    attempts: u8,
    short_reads: u8,
    retry_failures: u8,
    last_retry_failure: Option<Instant>,
    retired: bool,
    permit: Option<Arc<MemoryPermit>>,
}

/// One fixed-span chunk slot inside a [`Generation`]'s sliding window.
pub struct Slot {
    pub index: u64,
    pub start: u64,
    pub end: u64, // inclusive
    state: Mutex<SlotState>,
}

/// Outcome of attempting to push a zero-copy fragment into a [`Slot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    Accepted {
        accepted: u64,
        discarded: u64,
        completed: bool,
    },
    Stale,
    Oversized {
        accepted: u64,
        overflow: u64,
    },
}

/// Result of popping the next contiguous fragment for the LAN consumer.
pub enum PopOutcome {
    Chunk { data: Bytes, slot_finished: bool },
    Wait,
    EndOfSlot,
    Failed(UpstreamFault),
}

impl Slot {
    pub fn new(index: u64, start: u64, end: u64) -> Arc<Self> {
        Arc::new(Self {
            index,
            start,
            end,
            state: Mutex::new(SlotState {
                next_publish: start,
                next_consume: start,
                pieces: VecDeque::new(),
                status: SlotStatus::Pending,
                live_attempts: Vec::with_capacity(2),
                headers_received: false,
                last_progress: None,
                retry_at: None,
                attempts: 0,
                short_reads: 0,
                retry_failures: 0,
                last_retry_failure: None,
                retired: false,
                permit: None,
            }),
        })
    }

    pub fn len(&self) -> u64 {
        self.end - self.start + 1
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn status(&self) -> SlotStatus {
        self.state.lock().expect("slot lock").status
    }

    pub fn next_publish(&self) -> u64 {
        self.state.lock().expect("slot lock").next_publish
    }

    pub fn buffered_unconsumed(&self) -> u64 {
        let g = self.state.lock().expect("slot lock");
        g.next_publish.saturating_sub(g.next_consume)
    }

    fn pending_for_worker(&self, now: Instant, is_frontier: bool) -> bool {
        let g = self.state.lock().expect("slot lock");
        if g.status != SlotStatus::Pending {
            return false;
        }
        // The controller waits on the frontier deadline itself. Speculative
        // work can pass over cooling slots and leave exhausted slots for playback.
        is_frontier
            || (g.retry_at.is_none_or(|until| now >= until)
                && (g.retry_failures <= MAX_TRANSIENT_RETRIES
                    || g.last_retry_failure.is_some_and(|last| {
                        now.saturating_duration_since(last) >= RETRY_BUDGET_RECOVERY
                    })))
    }

    pub(super) fn retry_deadline(&self) -> Option<Instant> {
        self.state.lock().expect("slot lock").retry_at
    }

    /// Claims ownership of a `Pending` (and non-retired) slot for worker `attempt`.
    pub fn try_claim(
        &self,
        attempt: u64,
        now: Instant,
        budget: &Arc<StreamBudget>,
        is_frontier: bool,
    ) -> Option<u64> {
        let mut g = self.state.lock().expect("slot lock");
        if g.retired || g.status != SlotStatus::Pending {
            return None;
        }
        if let Some(until) = g.retry_at
            && now < until
        {
            return None;
        }
        if g.permit.is_none() {
            let permit = budget.try_reserve(self.len(), is_frontier)?;
            g.permit = Some(permit);
        }
        g.status = SlotStatus::InFlight;
        g.live_attempts.clear();
        g.live_attempts.push(attempt);
        g.headers_received = false;
        g.last_progress = None;
        g.retry_at = None;
        g.attempts = g.attempts.saturating_add(1);
        Some(g.next_publish)
    }

    pub(super) fn note_fetch_started(&self, attempt: u64, now: Instant) {
        let mut g = self.state.lock().expect("slot lock");
        if g.live_attempts.contains(&attempt) && g.last_progress.is_none() {
            g.last_progress = Some(now);
        }
    }

    pub(super) fn note_headers_received(&self, attempt: u64, now: Instant) {
        let mut g = self.state.lock().expect("slot lock");
        if g.live_attempts.contains(&attempt) {
            g.headers_received = true;
            g.last_progress = Some(now);
        }
    }

    pub(super) fn headers_received(&self) -> bool {
        self.state.lock().expect("slot lock").headers_received
    }

    /// Claims a bounded hedge attempt on an `InFlight` frontier slot that has stalled for
    /// at least `hedge_delay`. Only one hedge may run alongside the primary attempt.
    pub fn try_claim_hedge(
        &self,
        hedge_attempt: u64,
        now: Instant,
        hedge_delay: Duration,
    ) -> Option<u64> {
        let mut g = self.state.lock().expect("slot lock");
        if g.retired || g.status != SlotStatus::InFlight || g.live_attempts.len() != 1 {
            return None;
        }
        let last = g.last_progress?;
        if now.saturating_duration_since(last) < hedge_delay {
            return None;
        }
        if (self.end + 1).saturating_sub(g.next_publish) < 128 * 1024 {
            return None;
        }
        g.live_attempts.push(hedge_attempt);
        Some(g.next_publish)
    }

    /// Publishes an upstream zero-copy `Bytes` fragment starting at absolute offset `chunk_offset`.
    pub fn push_fragment(
        &self,
        attempt: u64,
        chunk_offset: u64,
        data: Bytes,
        now: Instant,
    ) -> PushOutcome {
        if data.is_empty() {
            return PushOutcome::Accepted {
                accepted: 0,
                discarded: 0,
                completed: false,
            };
        }
        let mut g = self.state.lock().expect("slot lock");
        if g.retired || g.status != SlotStatus::InFlight || !g.live_attempts.contains(&attempt) {
            return PushOutcome::Stale;
        }
        let slot_limit = self.end + 1;
        if g.next_publish >= slot_limit {
            return PushOutcome::Stale;
        }

        let data_len = data.len() as u64;
        let chunk_end_excl = chunk_offset.saturating_add(data_len);
        if chunk_end_excl <= g.next_publish {
            return PushOutcome::Accepted {
                accepted: 0,
                discarded: data_len,
                completed: false,
            };
        }
        if chunk_offset > g.next_publish {
            return PushOutcome::Stale;
        }

        // Trim any already-published prefix zero-copy via `Bytes::slice`.
        let skip = (g.next_publish - chunk_offset) as usize;
        let remaining_slot = (slot_limit - g.next_publish) as usize;
        let available = data.len() - skip;
        let (slice, overflow) = if available > remaining_slot {
            (
                data.slice(skip..skip + remaining_slot),
                (available - remaining_slot) as u64,
            )
        } else {
            (if skip > 0 { data.slice(skip..) } else { data }, 0)
        };

        let accepted = slice.len() as u64;
        // Bound fragment count if an upstream drips tiny segments; normal 16-64 KiB chunks stay zero-copy!
        if g.pieces.len() >= MAX_FRAGMENTS_PER_SLOT {
            let total_queued: usize = g.pieces.iter().map(Bytes::len).sum::<usize>() + slice.len();
            let mut merged = Vec::with_capacity(total_queued);
            while let Some(prev) = g.pieces.pop_front() {
                merged.extend_from_slice(&prev);
            }
            merged.extend_from_slice(&slice);
            g.pieces.push_back(Bytes::from(merged));
        } else {
            g.pieces.push_back(slice);
        }
        g.next_publish += accepted;
        g.last_progress = Some(now);

        let completed = g.next_publish >= slot_limit;
        if completed {
            g.status = SlotStatus::Complete;
            g.live_attempts.clear();
        }

        if overflow > 0 {
            PushOutcome::Oversized { accepted, overflow }
        } else {
            PushOutcome::Accepted {
                accepted,
                discarded: skip as u64,
                completed,
            }
        }
    }

    /// Removes `attempt` from `live_attempts`. Only transitions the slot back to `Pending`
    /// once the LAST live attempt exits — mathematically preventing hedge/primary aliasing bugs!
    pub fn release_for_retry(
        &self,
        attempt: u64,
        retry_at: Option<Instant>,
        is_short_read: bool,
    ) -> (bool, u8, u8) {
        let mut g = self.state.lock().expect("slot lock");
        if !Self::release_last_attempt(&mut g, attempt) {
            return (false, g.short_reads, g.attempts);
        }
        if is_short_read {
            g.short_reads = g.short_reads.saturating_add(1);
        }
        g.retry_at = retry_at;
        (true, g.short_reads, g.attempts)
    }

    /// Releases a failed worker and applies retry backoff to its slot only.
    /// Returns whether that slot's retry budget has run out.
    pub(super) fn retry_transient(
        &self,
        attempt: u64,
        now: Instant,
        retry_after: Option<Duration>,
        is_frontier: bool,
    ) -> Option<bool> {
        let mut g = self.state.lock().expect("slot lock");
        if !Self::release_last_attempt(&mut g, attempt) {
            return None;
        }
        if g.last_retry_failure
            .is_none_or(|last| now.saturating_duration_since(last) >= RETRY_BUDGET_RECOVERY)
        {
            g.retry_failures = 0;
        }
        g.last_retry_failure = Some(now);
        g.retry_failures = g.retry_failures.saturating_add(1);
        let shift = g.retry_failures.saturating_sub(1).min(4);
        let wait = retry_after.unwrap_or_else(|| Duration::from_millis(150 << shift));
        g.retry_at = Some(now + wait);
        let max_retries = if is_frontier {
            MAX_FRONTIER_TRANSIENT_RETRIES
        } else {
            MAX_TRANSIENT_RETRIES
        };
        Some(g.retry_failures > max_retries)
    }

    fn release_last_attempt(g: &mut SlotState, attempt: u64) -> bool {
        if g.retired || g.status != SlotStatus::InFlight {
            return false;
        }
        let Some(index) = g.live_attempts.iter().position(|&id| id == attempt) else {
            return false;
        };
        g.live_attempts.swap_remove(index);
        if !g.live_attempts.is_empty() {
            return false;
        }
        if g.pieces.is_empty() && g.next_publish == g.next_consume {
            g.permit = None;
        }
        g.headers_received = false;
        g.status = SlotStatus::Pending;
        true
    }

    /// Marks the slot permanently failed and releases its RAM immediately.
    pub fn mark_failed(&self, fault: UpstreamFault) {
        let mut g = self.state.lock().expect("slot lock");
        g.retired = true;
        g.status = SlotStatus::Failed(fault);
        g.live_attempts.clear();
        g.pieces.clear();
        g.permit = None;
    }

    /// Pops the next contiguous zero-copy `Bytes` fragment at `expected_cursor`.
    /// Releases the slot's [`MemoryPermit`] once the final byte of the slot has been handed off
    /// to the downstream HTTP body (preventing consumer-side buffering like `to_bytes` from
    /// deadlocking the ring budget).
    pub fn pop_next(&self, expected_cursor: u64) -> PopOutcome {
        let mut g = self.state.lock().expect("slot lock");
        let slot_limit = self.end + 1;
        if expected_cursor >= slot_limit {
            return PopOutcome::EndOfSlot;
        }
        if let Some(piece) = g.pieces.pop_front() {
            let len = piece.len() as u64;
            g.next_consume = g.next_consume.saturating_add(len);
            let slot_finished = g.next_consume >= slot_limit;
            if slot_finished {
                g.permit = None;
            }
            return PopOutcome::Chunk {
                data: piece,
                slot_finished,
            };
        }
        match g.status {
            SlotStatus::Failed(fault) => PopOutcome::Failed(fault),
            SlotStatus::Complete => PopOutcome::EndOfSlot,
            SlotStatus::Pending | SlotStatus::InFlight => PopOutcome::Wait,
        }
    }

    /// Synchronously retires the slot, clears all queued bytes, and drops its [`MemoryPermit`].
    pub fn clear_and_release(&self) -> u64 {
        let mut g = self.state.lock().expect("slot lock");
        let discarded = g.next_publish.saturating_sub(g.next_consume);
        g.retired = true;
        g.pieces.clear();
        g.pieces.shrink_to_fit();
        g.live_attempts.clear();
        g.permit = None;
        if !matches!(g.status, SlotStatus::Failed(_)) {
            g.status = SlotStatus::Failed(UpstreamFault::Cancelled);
        }
        discarded
    }
}

struct RingInner {
    slots: BTreeMap<u64, Arc<Slot>>,
    next_materialize: u64,
    closed: bool,
    terminal_error: Option<UpstreamFault>,
    next_attempt_id: u64,
    /// Starts `None` until the consumer actually calls `next_chunk()` so pausing during the
    /// 4.5 MiB ignition span never prematurely evicts a pre-armed continuation ring!
    last_consumer_activity: Option<Instant>,
    consumer_waiting_since: Option<Instant>,
}

/// One active playback generation's sliding-window ring covering `[start_offset, end_offset]`.
pub struct Generation {
    pub start_offset: u64,
    pub end_offset: u64, // inclusive
    pub total_size: u64,
    pub chunk_size: u64,
    pub stream_budget: Arc<StreamBudget>,
    cursor: AtomicU64,
    first_byte_delivered: AtomicBool,
    stop_tx: watch::Sender<bool>,
    wake_tx: watch::Sender<u64>,
    inner: Mutex<RingInner>,
}

impl Generation {
    pub fn new(
        start_offset: u64,
        end_offset: u64,
        total_size: u64,
        chunk_size: u64,
        stream_budget: Arc<StreamBudget>,
    ) -> Self {
        let (stop_tx, _) = watch::channel(false);
        let (wake_tx, _) = watch::channel(0u64);
        Self {
            start_offset,
            end_offset,
            total_size,
            chunk_size: chunk_size.max(64 * 1024),
            stream_budget,
            cursor: AtomicU64::new(start_offset),
            first_byte_delivered: AtomicBool::new(false),
            stop_tx,
            wake_tx,
            inner: Mutex::new(RingInner {
                slots: BTreeMap::new(),
                next_materialize: start_offset,
                closed: false,
                terminal_error: None,
                next_attempt_id: 1,
                last_consumer_activity: None,
                consumer_waiting_since: None,
            }),
        }
    }

    pub fn cursor(&self) -> u64 {
        self.cursor.load(Ordering::Acquire)
    }

    pub fn note_consumer_poll(&self) {
        let mut g = self.inner.lock().expect("ring inner lock");
        g.last_consumer_activity = Some(clock::now());
    }

    pub fn advance_cursor(&self, bytes: u64) -> u64 {
        let new_cur = self.cursor.fetch_add(bytes, Ordering::AcqRel) + bytes;
        self.first_byte_delivered.store(true, Ordering::Release);
        {
            let mut g = self.inner.lock().expect("ring inner lock");
            g.last_consumer_activity = Some(clock::now());
            g.consumer_waiting_since = None;
        }
        self.notify();
        new_cur
    }

    pub fn first_byte_delivered(&self) -> bool {
        self.first_byte_delivered.load(Ordering::Acquire)
    }

    pub fn note_consumer_waiting(&self) {
        let mut g = self.inner.lock().expect("ring inner lock");
        if g.consumer_waiting_since.is_none() {
            g.consumer_waiting_since = Some(clock::now());
        }
    }

    pub fn is_consumer_waiting(&self) -> bool {
        self.inner
            .lock()
            .expect("ring inner lock")
            .consumer_waiting_since
            .is_some()
    }

    pub(super) fn clear_consumer_waiting(&self) {
        let mut g = self.inner.lock().expect("ring inner lock");
        if g.consumer_waiting_since.take().is_some() {
            g.last_consumer_activity = Some(clock::now());
        }
    }

    pub fn consumer_idle_duration(&self, now: Instant) -> Duration {
        let g = self.inner.lock().expect("ring inner lock");
        if g.consumer_waiting_since.is_some() {
            return Duration::ZERO;
        }
        g.last_consumer_activity
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last))
    }

    pub fn subscribe_stop(&self) -> watch::Receiver<bool> {
        self.stop_tx.subscribe()
    }

    pub fn is_stopped(&self) -> bool {
        *self.stop_tx.borrow()
    }

    pub fn subscribe_wake(&self) -> watch::Receiver<u64> {
        self.wake_tx.subscribe()
    }

    pub fn notify(&self) {
        self.wake_tx.send_modify(|rev| *rev = rev.wrapping_add(1));
    }

    pub fn next_attempt_id(&self) -> u64 {
        let mut g = self.inner.lock().expect("ring inner lock");
        let id = g.next_attempt_id;
        g.next_attempt_id += 1;
        id
    }

    pub fn terminal_error(&self) -> Option<UpstreamFault> {
        self.inner.lock().expect("ring inner lock").terminal_error
    }

    pub fn fail_generation(&self, fault: UpstreamFault) {
        let slots_to_clear = {
            let mut g = self.inner.lock().expect("ring inner lock");
            g.closed = true;
            if g.terminal_error.is_none() {
                g.terminal_error = Some(fault);
            }
            let drained: Vec<Arc<Slot>> = g.slots.values().cloned().collect();
            g.slots.clear();
            drained
        };
        for slot in slots_to_clear {
            slot.mark_failed(fault);
        }
        self.stop_tx.send_replace(true);
        self.notify();
    }

    /// Synchronously closes the ring, cancels all workers, and frees 100% of slots and permits.
    pub fn cancel_and_drain(&self) -> u64 {
        self.stop_tx.send_replace(true);
        let slots: Vec<Arc<Slot>> = {
            let mut g = self.inner.lock().expect("ring inner lock");
            g.closed = true;
            let list = g.slots.values().cloned().collect();
            g.slots.clear();
            list
        };
        let mut discarded = 0u64;
        for slot in slots {
            discarded = discarded.saturating_add(slot.clear_and_release());
        }
        self.notify();
        discarded
    }

    #[inline]
    pub fn slot_index_for(&self, offset: u64) -> u64 {
        offset.saturating_sub(self.start_offset) / self.chunk_size
    }

    pub fn ensure_window_materialized(&self, window_bytes: u64) {
        let cur = self.cursor();
        let target_excl = cur
            .saturating_add(window_bytes)
            .min(self.end_offset.saturating_add(1));
        let mut g = self.inner.lock().expect("ring inner lock");
        if g.closed {
            return;
        }
        while g.next_materialize < target_excl {
            let s_start = g.next_materialize;
            let s_end = s_start
                .saturating_add(self.chunk_size)
                .saturating_sub(1)
                .min(self.end_offset);
            let idx = (s_start - self.start_offset) / self.chunk_size;
            g.slots
                .entry(idx)
                .or_insert_with(|| Slot::new(idx, s_start, s_end));
            g.next_materialize = s_end.saturating_add(1);
            if s_end == self.end_offset {
                break;
            }
        }
    }

    pub fn frontier_slot(&self) -> Option<Arc<Slot>> {
        let cur = self.cursor();
        if cur > self.end_offset {
            return None;
        }
        let idx = self.slot_index_for(cur);
        let mut g = self.inner.lock().expect("ring inner lock");
        if let Some(slot) = g.slots.get(&idx) {
            return Some(slot.clone());
        }
        if g.closed {
            return None;
        }
        let s_start = self.start_offset + idx * self.chunk_size;
        if s_start > self.end_offset {
            return None;
        }
        let s_end = s_start
            .saturating_add(self.chunk_size)
            .saturating_sub(1)
            .min(self.end_offset);
        let slot = Slot::new(idx, s_start, s_end);
        g.slots.insert(idx, slot.clone());
        if g.next_materialize < s_end + 1 {
            g.next_materialize = s_end + 1;
        }
        Some(slot)
    }

    pub fn remove_slot(&self, index: u64) {
        let removed = self
            .inner
            .lock()
            .expect("ring inner lock")
            .slots
            .remove(&index);
        if let Some(slot) = removed {
            let _ = slot.clear_and_release();
        }
        self.notify();
    }

    pub fn snapshot_slots(&self) -> Vec<Arc<Slot>> {
        self.inner
            .lock()
            .expect("ring inner lock")
            .slots
            .values()
            .cloned()
            .collect()
    }

    pub fn contiguous_runway_bytes(&self) -> u64 {
        let cur = self.cursor();
        if cur > self.end_offset {
            return 0;
        }
        let slots = self.snapshot_slots();
        let mut contiguous_end = cur;
        for slot in slots {
            if slot.end < cur {
                continue;
            }
            if slot.start > contiguous_end {
                break;
            }
            let np = slot.next_publish();
            if np > contiguous_end {
                contiguous_end = np;
            }
            if np <= slot.end {
                break;
            }
        }
        contiguous_end.saturating_sub(cur)
    }

    pub fn total_buffered_bytes(&self) -> u64 {
        self.snapshot_slots()
            .into_iter()
            .map(|s| s.buffered_unconsumed())
            .sum()
    }

    pub fn pick_next_work(
        &self,
        window_bytes: u64,
        allow_speculative: bool,
    ) -> Option<(Arc<Slot>, bool)> {
        self.ensure_window_materialized(if allow_speculative {
            window_bytes
        } else {
            self.chunk_size
        });
        let cur = self.cursor();
        if cur > self.end_offset {
            return None;
        }
        let frontier_idx = self.slot_index_for(cur);
        let slots = self.snapshot_slots();
        let now = clock::now();
        for slot in slots {
            if slot.end < cur {
                continue;
            }
            let is_frontier = slot.index == frontier_idx;
            if !is_frontier
                && (!allow_speculative || slot.start >= cur.saturating_add(window_bytes))
            {
                break;
            }
            if slot.pending_for_worker(now, is_frontier) {
                return Some((slot, is_frontier));
            }
        }
        None
    }
}

/// RAII lease owned by the LAN HTTP response body.
/// Dropping the response body cancels all workers, drains the ring, and detaches the generation
/// from its [`PlaybackLane`] (releasing the lane's `max_streams` permit if not superseded).
pub struct BodyLease {
    gen_id: u64,
    generation: Arc<Generation>,
    lane: Arc<PlaybackLane>,
    metrics: Arc<ReadAheadMetrics>,
}

impl BodyLease {
    pub fn new(
        gen_id: u64,
        generation: Arc<Generation>,
        lane: Arc<PlaybackLane>,
        metrics: Arc<ReadAheadMetrics>,
    ) -> Self {
        Self {
            gen_id,
            generation,
            lane,
            metrics,
        }
    }
}

impl Drop for BodyLease {
    fn drop(&mut self) {
        let discarded = self.generation.cancel_and_drain();
        if discarded > 0 {
            self.metrics
                .discarded_bytes
                .fetch_add(discarded, Ordering::Relaxed);
        }
        self.lane.detach_generation(self.gen_id);
        self.metrics
            .buffered_bytes_ahead
            .store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used(pages: &PageBudget) -> (usize, usize) {
        (
            pages.general.used.load(Ordering::Acquire),
            pages.frontier.used.load(Ordering::Acquire),
        )
    }

    #[test]
    fn a_permit_returns_its_pages_to_the_pools_they_came_from() {
        // Global: 6 general + 2 frontier pages. Lane: 3 speculative + 1 frontier.
        let global = Arc::new(MemoryBudget::with_frontier_reserve(
            8 * PAGE_BYTES,
            2 * PAGE_BYTES,
        ));
        let lane = Arc::new(StreamBudget::new(
            global.clone(),
            4 * PAGE_BYTES,
            PAGE_BYTES,
        ));
        let speculative = lane.try_reserve(3 * PAGE_BYTES, false).unwrap();
        assert!(lane.try_reserve(1, false).is_none(), "reserve is not lent");
        let frontier = lane.try_reserve(1, true).unwrap();
        assert_eq!((used(&lane.pages), used(&global.pages)), ((3, 1), (4, 0)));
        assert!(lane.try_reserve(1, true).is_none(), "lane is full");
        drop(speculative);
        assert_eq!((used(&lane.pages), used(&global.pages)), ((0, 1), (1, 0)));
        drop(frontier);
        assert_eq!((used(&lane.pages), used(&global.pages)), ((0, 0), (0, 0)));
        assert_eq!((lane.used_bytes(), global.used_bytes()), (0, 0));
    }

    #[test]
    fn a_reservation_the_global_budget_refuses_leaves_the_lane_unchanged() {
        let global = Arc::new(MemoryBudget::with_frontier_reserve(
            4 * PAGE_BYTES,
            PAGE_BYTES,
        ));
        let lane = Arc::new(StreamBudget::new(
            global.clone(),
            64 * PAGE_BYTES,
            8 * PAGE_BYTES,
        ));
        for is_frontier in [false, true] {
            assert!(lane.try_reserve(5 * PAGE_BYTES, is_frontier).is_none());
        }
        // More than a lane's fair share is refused before the global pool.
        global.active_streams.store(3, Ordering::Release);
        assert!(lane.try_reserve(2 * PAGE_BYTES, false).is_none());
        assert_eq!((used(&lane.pages), used(&global.pages)), ((0, 0), (0, 0)));
        assert_eq!(global.peak_bytes(), 0);
    }

    #[test]
    fn concurrent_lanes_never_exceed_a_cap_or_lose_a_page() {
        const GLOBAL: u64 = 24 * PAGE_BYTES;
        const LANE: u64 = 12 * PAGE_BYTES;
        let global = Arc::new(MemoryBudget::with_frontier_reserve(GLOBAL, 6 * PAGE_BYTES));
        let lanes: Vec<_> = (0..3)
            .map(|_| Arc::new(StreamBudget::new(global.clone(), LANE, 2 * PAGE_BYTES)))
            .collect();
        std::thread::scope(|scope| {
            for thread in 0..6u64 {
                let lane = &lanes[thread as usize % lanes.len()];
                let global = &global;
                scope.spawn(move || {
                    let mut held = VecDeque::new();
                    let mut taken = 0;
                    for step in 0..20_000u64 {
                        let pages = 1 + (step * 7 + thread) % 4;
                        let reserved = lane.try_reserve(pages * PAGE_BYTES, step % 3 == 0);
                        taken += u64::from(reserved.is_some());
                        held.extend(reserved);
                        assert!(global.used_bytes() <= GLOBAL && lane.used_bytes() <= LANE);
                        if held.len() > 3 || step % 2 == 0 {
                            held.pop_front();
                        }
                    }
                    assert!(taken > 0);
                });
            }
        });
        assert!(global.peak_bytes() <= GLOBAL);
        assert_eq!((used(&global.pages), global.used_bytes()), ((0, 0), 0));
        for lane in &lanes {
            assert!(lane.peak_bytes() <= LANE);
            assert_eq!((used(&lane.pages), lane.used_bytes()), ((0, 0), 0));
        }
    }
}
