//! Cue-Clock subtitle auto-sync: an online subtitle that was not hash-matched to the playing
//! file is aligned against the timing of the file's own embedded subtitles, read from the
//! MKV `Cues` index, and served already shifted.
//!
//! * **Lazy.** Nothing happens at preflight or search time beyond issuing a lease. The `Cues`
//!   element (≤ 4 MiB, one deadline) is read on the first fetch of a leased subtitle, once per
//!   file, and shared by every lease for that file.
//! * **Capability-scoped.** A lease is an unguessable id bound to one subtitle file token, one
//!   file `(info_hash, file_key)`, the stream URL the viewer's own LAN play produced, and the
//!   peer that played it. Only that same direct LAN peer can obtain or redeem it (re-checked on
//!   the fetch, before any upstream byte), and only within a short window after issue. Stream
//!   URLs carry debrid tokens: they live in memory only and never reach a log, the database or
//!   a status reply.
//! * **Conservative.** [`align`] applies a shift only on strong, unique, whole-runtime
//!   evidence; anything else serves the subtitle untouched. Every failure degrades to the
//!   original bytes, and playback never waits on any of it (Media3 loads sidecars on its own).
//! * **Frozen.** A lease's decision is computed once (concurrent fetches share the flight) and
//!   then served and reported identically for the lease's lifetime, and only ever applied to
//!   the exact bytes it was computed for. One thing reopens it: Speech-Clock proving that the
//!   embedded track it was timed against is itself off. Shared caches are keyed by the exact stream as well
//!   as the file, so a source switch on the same episode never reuses another file's clock.
//! * **Bounded.** The `Cues` read and the alignment share one deadline; the CPU-bound part runs
//!   on the blocking pool with a capped amount of work, so a hostile index can never stall the
//!   brain's request workers.

pub mod align;
mod correlate;
mod sample;
pub(crate) mod speech;
pub mod timing;
mod vad;

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::OnceCell;
use tokio::time::Instant;

use crate::preflight::cues::{CueIndex, CueTrack};
use crate::preflight::model::SubCodec;
use crate::preflight::{CUES_BUDGET, Prober};
use align::{Model, Verdict};
use timing::SubFormat;

/// How long after issue a lease may still trigger the (one) `Cues` read.
pub const LEASE_IO_WINDOW: Duration = Duration::from_secs(10 * 60);
/// How long a lease (and its frozen decision) is honoured at all.
pub const LEASE_TTL: Duration = Duration::from_secs(6 * 3_600);
/// How long a LAN play's stream URL is remembered for auto-sync.
pub const STREAM_TTL: Duration = Duration::from_secs(4 * 3_600);
/// A failed `Cues` read is retried no sooner than this.
const INDEX_RETRY: Duration = Duration::from_secs(5 * 60);
const LEASE_CAPACITY: usize = 512;
const STREAM_CAPACITY: usize = 64;
const INDEX_CAPACITY: usize = 16;
const DECISION_CAPACITY: usize = 256;
/// Ratios this close to 1 are refit drift, not a frame-rate conversion.
const RATE_EPSILON: f64 = 0.002;
/// References tried per subtitle (the best text track, then one more).
const MAX_REFERENCES: usize = 2;

pub const SOURCE_AUDIO_VAD: &str = "audio_vad";
pub const SOURCE_MKV_CUES: &str = "mkv_cues";

/// The direct LAN peer a play or a request came from (`None` only where no socket address is
/// known, which also never matches a real peer).
pub type Peer = Option<IpAddr>;

/// IPv4-mapped IPv6 addresses compare as the IPv4 address they carry.
fn canonical(peer: Peer) -> Peer {
    peer.map(|ip| ip.to_canonical())
}

/// The stream a LAN play resolved. `Debug` never prints the URL (or its digest).
#[derive(Clone)]
struct StreamSnapshot {
    url: String,
    /// SHA-256 of the URL: the stream's identity in the shared index and decision caches.
    id: String,
    headers: Vec<(String, String)>,
    peer: Peer,
    remembered: Instant,
}

impl std::fmt::Debug for StreamSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamSnapshot")
            .field("url", &"<redacted>")
            .field("headers", &self.headers.len())
            .finish()
    }
}

/// The online subtitle a lease covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeasedSubtitle {
    /// The served file name, `<token>.<ext>`.
    pub file: String,
    /// Normalized language (`en`, `pt`…).
    pub language: String,
    pub hearing_impaired: bool,
}

/// What a client may learn about a lease (`GET /api/v1/subtitles/sync`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncStatus {
    /// `pending` (not fetched yet), `timed` (served shifted), `unchanged` (already in sync)
    /// or `unavailable` (no usable reference; served untouched).
    pub state: &'static str,
    pub source: &'static str,
    /// The correction at the subtitle's first cue, rounded to 10 ms (`timed` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset_ms: Option<i64>,
    /// The frame rate the subtitle was timed for, × 1000, when a rate conversion was applied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_fps_milli: Option<u32>,
    /// Why nothing was applied (fixed text, never a URL).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

impl SyncStatus {
    fn pending() -> Self {
        Self {
            state: "pending",
            source: SOURCE_MKV_CUES,
            offset_ms: None,
            from_fps_milli: None,
            reason: None,
        }
    }

    fn unavailable(reason: &'static str) -> Self {
        Self {
            state: "unavailable",
            reason: Some(reason),
            ..Self::pending()
        }
    }

    fn unchanged() -> Self {
        Self {
            state: "unchanged",
            ..Self::pending()
        }
    }
}

/// A frozen decision: the model to apply (if any) and what to report.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub model: Option<Model>,
    pub status: SyncStatus,
}

impl Decision {
    fn untouched(status: SyncStatus) -> Arc<Self> {
        Arc::new(Self {
            model: None,
            status,
        })
    }
}

struct Lease {
    file_key: (String, i64),
    subtitle: LeasedSubtitle,
    stream: StreamSnapshot,
    issued: Instant,
    /// The SHA-256 of the subtitle bytes the decision was made for, and the decision.
    decision: OnceCell<(String, Arc<Decision>)>,
    /// The last fetch found different bytes than the decision was made for (status then says
    /// so instead of a stale `timed`).
    bytes_changed: AtomicBool,
}

type IndexCell = Arc<OnceCell<Result<Arc<CueIndex>, &'static str>>>;
/// A file and the exact stream it was read through.
type IndexKey = ((String, i64), String);

/// One file's cue index read. `readers` counts the requests currently waiting on (or running)
/// an unfinished read, under the state lock: only those pin it against eviction, and the last
/// one to leave an unfinished read removes it, so a cancelled read never holds a slot.
struct IndexSlot {
    at: Instant,
    cell: IndexCell,
    readers: usize,
}

impl IndexSlot {
    fn pinned(&self) -> bool {
        self.readers > 0 && !self.cell.initialized()
    }

    /// A finished read is reused; a failed one only until [`INDEX_RETRY`].
    fn reusable(&self) -> bool {
        !matches!(self.cell.get(), Some(Err(_))) || self.at.elapsed() < INDEX_RETRY
    }
}

/// Holds one reader on an index slot for the life of a request (see [`IndexSlot`]).
struct IndexReader<'a> {
    service: &'a SubSyncService,
    key: &'a IndexKey,
    cell: &'a IndexCell,
}

impl Drop for IndexReader<'_> {
    fn drop(&mut self) {
        let Ok(mut state) = self.service.state.lock() else {
            return;
        };
        let abandoned = match state.indexes.get_mut(self.key) {
            Some(slot) if Arc::ptr_eq(&slot.cell, self.cell) => {
                slot.readers = slot.readers.saturating_sub(1);
                slot.readers == 0 && !slot.cell.initialized()
            }
            _ => false,
        };
        if abandoned {
            state.indexes.remove(self.key);
        }
        // If every slot was pinned during an earlier insert, trim any now-unpinned overflow
        // back down to INDEX_CAPACITY as soon as a reader finishes.
        state
            .indexes
            .evict_keeping(INDEX_CAPACITY, IndexSlot::pinned);
    }
}

/// How a `?sync=` id relates to one request (see [`SubSyncService::redemption`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Redemption {
    /// A live lease for exactly this file, held by this peer.
    Covered,
    /// A live lease for this file, issued to another TV (or the request's peer is unknown).
    WrongPeer,
    /// No live lease covers this file: unknown, expired, or issued for another file.
    Unknown,
}

#[derive(Default)]
struct State {
    streams: Fifo<(String, i64, Peer), StreamSnapshot>,
    leases: Fifo<String, Arc<Lease>>,
    indexes: Fifo<IndexKey, IndexSlot>,
    decisions: Fifo<((String, i64), String, String), Arc<Decision>>,
    /// Tracks the soundtrack proved wrong, by stream: never a clock again.
    rejected: Fifo<String, Vec<u32>>,
}

/// Insertion-ordered map that forgets its oldest entry past capacity.
struct Fifo<K, V> {
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K, V> Default for Fifo<K, V> {
    fn default() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<K: std::hash::Hash + Eq + Clone, V> Fifo<K, V> {
    fn insert(&mut self, key: K, value: V, capacity: usize) {
        self.insert_keeping(key, value, capacity, |_| false);
    }

    /// Insert, then forget the oldest entries past capacity, skipping any `pinned` one (an
    /// in-flight read must never be evicted from under its waiters).
    fn insert_keeping(&mut self, key: K, value: V, capacity: usize, pinned: impl Fn(&V) -> bool) {
        if self.map.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
        }
        self.evict_keeping(capacity, pinned);
    }

    fn evict_keeping(&mut self, capacity: usize, pinned: impl Fn(&V) -> bool) {
        let mut i = 0;
        while self.order.len() > capacity && i < self.order.len() {
            if self.map.get(&self.order[i]).is_some_and(&pinned) {
                i += 1;
            } else if let Some(old) = self.order.remove(i) {
                self.map.remove(&old);
            }
        }
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.map.get_mut(key)
    }

    fn retain(&mut self, keep: impl Fn(&V) -> bool) {
        self.map.retain(|_, value| keep(value));
        self.order.retain(|key| self.map.contains_key(key));
    }

    fn remove(&mut self, key: &K) -> Option<V> {
        let value = self.map.remove(key)?;
        self.order.retain(|k| k != key);
        Some(value)
    }
}

/// Outcome of serving one leased fetch.
pub struct Served {
    pub body: Vec<u8>,
    pub status: SyncStatus,
}

pub struct SubSyncService {
    state: Mutex<State>,
    budget: Duration,
}

impl Default for SubSyncService {
    fn default() -> Self {
        Self::new()
    }
}

impl SubSyncService {
    pub fn new() -> Self {
        Self::with_budget(CUES_BUDGET)
    }

    pub fn with_budget(budget: Duration) -> Self {
        Self {
            state: Mutex::new(State::default()),
            budget,
        }
    }

    /// Remember the stream a direct LAN peer's play resolved for `(info_hash, file_key)`, for
    /// that peer only. Callers have already checked the peer; nothing here logs or persists the
    /// URL.
    pub fn remember_stream(
        &self,
        info_hash: &str,
        file_key: i64,
        peer: Peer,
        url: &str,
        headers: &[(String, String)],
    ) {
        let peer = canonical(peer);
        if peer.is_none() {
            return;
        }
        let snapshot = StreamSnapshot {
            url: url.to_string(),
            id: velvet_artwork::sha256_hex(url.as_bytes()),
            headers: headers.to_vec(),
            peer,
            remembered: Instant::now(),
        };
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .streams
            .insert(
                (info_hash.to_string(), file_key, peer),
                snapshot,
                STREAM_CAPACITY,
            );
    }

    /// Whether `peer` itself played this file recently enough to time subtitles against it.
    pub fn knows_stream(&self, info_hash: &str, file_key: i64, peer: Peer) -> bool {
        self.remembered_at(info_hash, file_key, peer).is_some()
    }

    /// When `peer` last played this file (within [`STREAM_TTL`]).
    fn remembered_at(&self, info_hash: &str, file_key: i64, peer: Peer) -> Option<Instant> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .streams
            .get(&(info_hash.to_string(), file_key, canonical(peer)))
            .map(|s| s.remembered)
            .filter(|at| at.elapsed() < STREAM_TTL)
    }

    /// Of the keys one play may be filed under (episode key, explicit index, served name), the
    /// one `peer` played most recently: that is the play on screen now. An older play under
    /// another key never lends its stream, or its clock, to a source switch.
    pub fn freshest_stream_key(
        &self,
        keys: Vec<(String, i64)>,
        peer: Peer,
    ) -> Option<(String, i64)> {
        keys.into_iter()
            .filter_map(|(hash, key)| {
                self.remembered_at(&hash, key, peer)
                    .map(|at| (at, (hash, key)))
            })
            .max_by_key(|(at, _)| *at)
            .map(|(_, key)| key)
    }

    /// Issue a lease for one online subtitle against the stream `peer`'s own LAN play resolved.
    /// `None` when that peer has no fresh stream for the file (the subtitle is then served as
    /// published). Another TV on the same network can neither obtain nor redeem it.
    pub fn issue(
        &self,
        info_hash: &str,
        file_key: i64,
        peer: Peer,
        subtitle: LeasedSubtitle,
    ) -> Option<String> {
        let peer = canonical(peer)?;
        let key = (info_hash.to_string(), file_key);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let stream = state
            .streams
            .get(&(key.0.clone(), key.1, Some(peer)))
            .filter(|s| s.remembered.elapsed() < STREAM_TTL)?
            .clone();
        let id = lease_id()?;
        let lease = Lease {
            file_key: key,
            subtitle,
            stream,
            issued: Instant::now(),
            decision: OnceCell::new(),
            bytes_changed: AtomicBool::new(false),
        };
        state
            .leases
            .insert(id.clone(), Arc::new(lease), LEASE_CAPACITY);
        Some(id)
    }

    /// Speech-Clock found embedded track `track_idx` of the stream at `url` out of step with
    /// its own soundtrack. Decisions made for that stream are made again without it.
    pub(crate) fn reject_reference(&self, url: &str, track_idx: u32) {
        let stream = velvet_artwork::sha256_hex(url.as_bytes());
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut tracks = state.rejected.get(&stream).cloned().unwrap_or_default();
        if tracks.contains(&track_idx) {
            return;
        }
        tracks.push(track_idx);
        state
            .rejected
            .insert(stream.clone(), tracks, STREAM_CAPACITY);
        let stale: Vec<_> = state
            .decisions
            .map
            .keys()
            .filter(|key| key.1 == stream)
            .cloned()
            .collect();
        for key in stale {
            state.decisions.remove(&key);
        }
        for lease in state.leases.map.values_mut() {
            if lease.stream.id == stream {
                // Same capability and clock, undecided. A fetch already deciding finds its
                // lease replaced and starts over on this one.
                *lease = Arc::new(Lease {
                    file_key: lease.file_key.clone(),
                    subtitle: lease.subtitle.clone(),
                    stream: lease.stream.clone(),
                    issued: lease.issued,
                    decision: OnceCell::new(),
                    bytes_changed: AtomicBool::new(false),
                });
            }
        }
    }

    fn rejected(&self, stream: &str) -> Vec<u32> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .rejected
            .get(&stream.to_owned())
            .cloned()
            .unwrap_or_default()
    }

    fn lease(&self, id: &str) -> Option<Arc<Lease>> {
        if !valid_lease_id(id) {
            return None;
        }
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .leases
            .get(&id.to_string())
            .filter(|l| l.issued.elapsed() < LEASE_TTL)
            .cloned()
    }

    /// A live lease held by the peer it was issued to (an unknown peer never holds one).
    fn held(&self, id: &str, peer: Peer) -> Option<Arc<Lease>> {
        let peer = canonical(peer);
        self.lease(id)
            .filter(|l| peer.is_some() && l.stream.peer == peer)
    }

    /// A live lease for exactly this served file name, held by the peer it was issued to.
    fn redeemable(&self, id: &str, file: &str, peer: Peer) -> Option<Arc<Lease>> {
        self.held(id, peer).filter(|l| l.subtitle.file == file)
    }

    /// The lease covers exactly this served file name for this peer.
    pub fn covers(&self, id: &str, file: &str, peer: Peer) -> bool {
        self.redemption(id, file, peer) == Redemption::Covered
    }

    /// Whether `id` is a live lease for `file` held by `peer`, one issued to another TV, or
    /// neither.
    pub fn redemption(&self, id: &str, file: &str, peer: Peer) -> Redemption {
        if self.redeemable(id, file, peer).is_some() {
            Redemption::Covered
        } else if self.lease(id).is_some_and(|l| l.subtitle.file == file) {
            Redemption::WrongPeer
        } else {
            Redemption::Unknown
        }
    }

    /// What a lease decided so far, for the peer it was issued to (`None` for an unknown or
    /// expired lease, or any other peer).
    pub fn status(&self, id: &str, peer: Peer) -> Option<SyncStatus> {
        let lease = self.held(id, peer)?;
        if lease.bytes_changed.load(Ordering::Relaxed) {
            return Some(SyncStatus::unavailable(
                "subtitle changed since it was timed",
            ));
        }
        Some(
            lease
                .decision
                .get()
                .map_or_else(SyncStatus::pending, |(_, d)| d.status.clone()),
        )
    }

    /// Serve a leased subtitle: decide once (reading the file's `Cues` at most once across
    /// leases), then apply the frozen decision to `body`. The caller has verified that the
    /// request comes from a direct LAN peer; the lease must cover `file` for that same peer.
    pub async fn serve(
        &self,
        prober: &Prober,
        id: &str,
        file: &str,
        peer: Peer,
        mime: &str,
        body: Vec<u8>,
    ) -> Served {
        let Some(mut lease) = self.redeemable(id, file, peer) else {
            return Served {
                body,
                status: SyncStatus::unavailable("lease expired"),
            };
        };
        let Some(format) = SubFormat::from_mime(mime) else {
            return Served {
                body,
                status: SyncStatus::unavailable("unsupported subtitle format"),
            };
        };
        let Ok(text) = std::str::from_utf8(&body) else {
            return Served {
                body,
                status: SyncStatus::unavailable("subtitle is not UTF-8"),
            };
        };
        let content = velvet_artwork::sha256_hex(text.as_bytes());
        let (decided_for, decision) = loop {
            let decided = lease
                .decision
                .get_or_init(|| async {
                    let decision = self.decide(prober, &lease, text, format, &content).await;
                    (content.clone(), decision)
                })
                .await
                .clone();
            // Its reference may have been rejected meanwhile. What was decided on that word is
            // never served: the lease that took this one's place decides again without it. Only
            // a newly rejected track replaces a lease, so this ends.
            match self.redeemable(id, file, peer) {
                Some(current) if Arc::ptr_eq(&current, &lease) => break decided,
                Some(current) => lease = current,
                None => {
                    return Served {
                        body,
                        status: SyncStatus::unavailable("lease expired"),
                    };
                }
            }
        };
        lease
            .bytes_changed
            .store(decided_for != content, Ordering::Relaxed);
        if decided_for != content {
            // The bytes behind this subtitle URL changed after the lease decided: an old model
            // is never applied to new text.
            return Served {
                body,
                status: SyncStatus::unavailable("subtitle changed since it was timed"),
            };
        }
        match decision.model {
            Some(model) => Served {
                body: timing::retime(text, format, &model).into_bytes(),
                status: decision.status.clone(),
            },
            None => Served {
                body,
                status: decision.status.clone(),
            },
        }
    }

    async fn decide(
        &self,
        prober: &Prober,
        lease: &Lease,
        text: &str,
        format: SubFormat,
        content: &str,
    ) -> Arc<Decision> {
        // One deadline for the whole decision: the `Cues` read and the alignment after it.
        let deadline = Instant::now() + self.budget;
        let decision_key = (
            lease.file_key.clone(),
            lease.stream.id.clone(),
            content.to_string(),
        );
        if let Some(hit) = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .decisions
            .get(&decision_key)
        {
            return hit.clone();
        }
        let spans = timing::cue_spans(text, format);
        if spans.len() < align::MIN_CUES {
            return Decision::untouched(SyncStatus::unavailable("subtitle has too few cues"));
        }
        if lease.issued.elapsed() >= LEASE_IO_WINDOW {
            // Too long after the play to touch the stream: say so, but do not freeze it
            // into the shared decision cache.
            return Decision::untouched(SyncStatus::unavailable("lease expired"));
        }
        let index = match self.index(prober, lease, deadline).await {
            Ok(index) => index,
            Err(reason) => return Decision::untouched(SyncStatus::unavailable(reason)),
        };
        // CPU-bound and capped ([`align::MAX_PAIR_VISITS`]), but still off the request workers
        // and inside the same deadline. A miss serves the published timing (not cached).
        let excluded = self.rejected(&lease.stream.id);
        let index = without(index, &excluded);
        let subtitle = lease.subtitle.clone();
        let job = tokio::task::spawn_blocking(move || decide_against(&index, &subtitle, &spans));
        let mut decision = match tokio::time::timeout_at(deadline, job).await {
            Ok(Ok(decision)) => decision,
            Ok(Err(_)) => return Decision::untouched(SyncStatus::unavailable("timing failed")),
            Err(_) => return Decision::untouched(SyncStatus::unavailable("timing took too long")),
        };
        if decision
            .model
            .is_some_and(|m| (m.ratio - 1.0).abs() > RATE_EPSILON)
            && timing::has_timed_overrides(text, format)
        {
            decision = Decision {
                model: None,
                status: SyncStatus::unavailable("animated styling cannot be rate-converted"),
            };
        }
        let decision = Arc::new(decision);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.rejected.get(&lease.stream.id).map_or(0, Vec::len) == excluded.len() {
            state
                .decisions
                .insert(decision_key, decision.clone(), DECISION_CAPACITY);
        }
        decision
    }

    /// The file's cue index, read once per file and stream (concurrent leases share one read;
    /// a failed read is remembered for [`INDEX_RETRY`], a timed-out one not at all). An
    /// unfinished read with waiters is never evicted, one whose waiters all went away is
    /// removed, and whichever caller ends up running it (a waiter takes over if the first
    /// request goes away) re-checks its own lease's I/O window and never reads past it or
    /// `deadline`.
    async fn index(
        &self,
        prober: &Prober,
        lease: &Lease,
        deadline: Instant,
    ) -> Result<Arc<CueIndex>, &'static str> {
        let key: IndexKey = (lease.file_key.clone(), lease.stream.id.clone());
        let cell = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match state.indexes.get_mut(&key).filter(|slot| slot.reusable()) {
                Some(slot) => {
                    slot.readers += 1;
                    slot.cell.clone()
                }
                None => {
                    let cell: IndexCell = Arc::new(OnceCell::new());
                    state.indexes.insert_keeping(
                        key.clone(),
                        IndexSlot {
                            at: Instant::now(),
                            cell: cell.clone(),
                            readers: 1,
                        },
                        INDEX_CAPACITY,
                        IndexSlot::pinned,
                    );
                    cell
                }
            }
        };
        let _reader = IndexReader {
            service: self,
            key: &key,
            cell: &cell,
        };
        // An outer `Err` (this lease may no longer touch the stream, or the file did not answer
        // in time) is not cached in the cell; the inner result (what the file said) is.
        let read = cell
            .get_or_try_init(|| async {
                let cutoff = deadline.min(lease.issued + LEASE_IO_WINDOW);
                let budget = cutoff
                    .checked_duration_since(Instant::now())
                    .filter(|left| !left.is_zero())
                    .ok_or("lease expired")?;
                let outcome: Result<Result<Arc<CueIndex>, &'static str>, &'static str> =
                    match prober
                        .read_cue_index(&lease.stream.url, &lease.stream.headers, budget)
                        .await
                    {
                        Ok(read) => Ok(Ok(Arc::new(read.index))),
                        Err(err) => {
                            let reason = classify(&err);
                            // Reason text only: the error chain may quote the URL.
                            tracing::debug!(
                                info_hash = %lease.file_key.0,
                                file_key = lease.file_key.1,
                                "subtitle auto-sync: cues unavailable ({reason})"
                            );
                            // A timeout says nothing about the file: the next lease may try again.
                            if reason == TIMED_OUT {
                                Err(reason)
                            } else {
                                Ok(Err(reason))
                            }
                        }
                    };
                outcome
            })
            .await?;
        read.clone()
    }
}

const TIMED_OUT: &str = "file did not answer in time";

/// Fixed-text reason for a failed `Cues` read (never the error's own text, which may carry
/// the stream URL).
fn classify(err: &anyhow::Error) -> &'static str {
    let text = format!("{err:#}");
    if text.contains("timed out") {
        TIMED_OUT
    } else if text.contains("exceed the auto-sync cap") {
        "file index too large"
    } else if text.contains("no matroska Cues") {
        "file has no index"
    } else if text.contains("not matroska") {
        "not a Matroska file"
    } else {
        "file index unreadable"
    }
}

/// The index minus tracks known to be wrong.
fn without(mut index: Arc<CueIndex>, excluded: &[u32]) -> Arc<CueIndex> {
    if index
        .tracks
        .iter()
        .any(|t| excluded.contains(&t.sub.track_idx))
    {
        Arc::make_mut(&mut index)
            .tracks
            .retain(|t| !excluded.contains(&t.sub.track_idx));
    }
    index
}

/// The aligner over the best references the index offers for this subtitle.
pub fn decide_against(
    index: &CueIndex,
    subtitle: &LeasedSubtitle,
    spans: &[(i64, i64)],
) -> Decision {
    let refs = references(index, subtitle);
    if refs.is_empty() {
        return Decision {
            model: None,
            status: SyncStatus::unavailable("file has no dialogue subtitles to time against"),
        };
    }
    let starts: Vec<i64> = spans.iter().map(|s| s.0).collect();
    let first = starts.iter().copied().min().unwrap_or(0);
    let last = spans.iter().map(|s| s.1.max(s.0)).max().unwrap_or(first);
    // Every eligible reference is heard before anything is applied: one that already agrees
    // with the published timing vetoes a shift, and two that disagree cancel out.
    let mut shift: Option<align::Alignment> = None;
    let mut last_reason = "no consistent timing";
    for track in refs.into_iter().take(MAX_REFERENCES) {
        let verdict = if is_bitmap(track.sub.codec) {
            // Bitmap cues mark both the display and the clear of each event.
            let edges: Vec<i64> = spans.iter().flat_map(|&(a, b)| [a, b]).collect();
            align::align_with(&edges, &track.starts(), align::BITMAP)
        } else {
            align::align_with(&starts, &track.starts(), align::TEXT)
        };
        match verdict {
            Verdict::AlreadySynced => {
                return Decision {
                    model: None,
                    status: SyncStatus::unchanged(),
                };
            }
            Verdict::Shift(a) => match &shift {
                None => shift = Some(a),
                Some(best)
                    if best.model.distance(&a.model, first, last)
                        > align::MATERIAL_DIFFERENCE_MS =>
                {
                    return Decision {
                        model: None,
                        status: SyncStatus::unavailable("the file's subtitles disagree"),
                    };
                }
                Some(_) => {}
            },
            Verdict::Rejected(why) => last_reason = why,
        }
    }
    match shift {
        Some(a) => {
            let offset = (a.model.shift_at(first) / 10.0).round() as i64 * 10;
            Decision {
                model: Some(a.model),
                status: SyncStatus {
                    state: "timed",
                    source: SOURCE_MKV_CUES,
                    offset_ms: Some(offset),
                    from_fps_milli: a.retimed().then_some(a.ratio_num),
                    reason: None,
                },
            }
        }
        None => Decision {
            model: None,
            status: SyncStatus::unavailable(last_reason),
        },
    }
}

fn is_bitmap(codec: SubCodec) -> bool {
    matches!(codec, SubCodec::Pgs | SubCodec::Vobsub)
}

/// Full-dialogue embedded tracks, best first: text before bitmap, the subtitle's language
/// before others, matching SDH-ness, then the busiest track. Forced, commentary and sparse
/// tracks never serve as a clock.
fn references<'a>(index: &'a CueIndex, subtitle: &LeasedSubtitle) -> Vec<&'a CueTrack> {
    let mut refs: Vec<&CueTrack> = index
        .tracks
        .iter()
        .filter(|t| !t.sub.is_forced && t.cues.len() >= align::MIN_CUES)
        .filter(|t| {
            !t.sub
                .title
                .as_deref()
                .is_some_and(crate::preflight::names_commentary)
        })
        .filter(|t| t.sub.codec != SubCodec::Other)
        .collect();
    let lang = |t: &CueTrack| {
        t.sub
            .lang
            .as_deref()
            .and_then(crate::subtitles::normalize_lang_code)
    };
    refs.sort_by_key(|t| {
        (
            is_bitmap(t.sub.codec),
            lang(t).as_deref() != Some(subtitle.language.as_str()),
            t.sub.is_sdh != subtitle.hearing_impaired,
            std::cmp::Reverse(t.cues.len()),
            t.sub.track_idx,
        )
    });
    refs
}

/// 128 random bits, hex.
fn lease_id() -> Option<String> {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).ok()?;
    Some(hex::encode(raw))
}

fn valid_lease_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests;
