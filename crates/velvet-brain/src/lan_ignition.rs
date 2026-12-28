//! LAN Stream-Start Accelerator for Velvet Brain.
//!
//! When a direct-LAN TV calls `POST /api/v1/streams/play`, the Brain mints an unguessable
//! capability token pointing to `/api/v1/streams/lan/{token}/{filename}` on the Brain's own
//! LAN origin and immediately launches demand-directed, **cut-through streaming** WAN prefetch:
//!
//! 1. **Cut-Through `ProgressiveSpan` Streaming (Zero HOL Blocking):** Upstream chunks (16–64 KiB)
//!    are published via `tokio::sync::watch` (immune to lost wakeups) and forwarded onto the LAN
//!    socket within <1 ms of WAN arrival — never waiting for a full 2–4.5 MiB stripe to buffer.
//! 2. **Demand-Directed Ignition (`IgnitionHint`):**
//!    - Known resume cluster offset (`resume_byte_offset`): prefetches directly at that Cluster!
//!    - Capsule hit at `0:00` (`skip_head_bytes`): skips `0..512 KiB` and streams directly from
//!      `skip_head_bytes` at `t=0`!
//!    - Cold `0:00` open: streams one continuous `0..4.5 MiB` cut-through span (zero socket
//!      switches for `FLAG_DISABLE_SEEK_FOR_CUES` clients), then locates and prefetches EOF `Cues`
//!      once the first 512 KiB land so `Cues` never contends with Frame 0.
//!    - Cold mid-movie resume (`start_secs > 0`, no offset): fetches `0..512 KiB` + a `1.5 MiB`
//!      EOF `Cues` tail in parallel at `t=0` without wasting WAN bandwidth on Cluster 1.
//! 3. **Seamless Splicing & Warm TLS Pool:** When a TV request extends beyond a prefetched span,
//!    Brain splices transparently into a live upstream `Range` stream over its warm TLS pool.
//!
//! Security & debrid compliance:
//! - Only issued to direct-LAN peers (`direct_lan_peer == true`), preserving single-public-IP
//!   debrid compliance.
//! - Only server-owned URLs validated by `watch::proxy::validate_upstream` and fetched through
//!   `velvet_artwork::public_client_builder()` (public-IP-only DNS on every redirect hop).
//! - Capabilities carry `Cache-Control: private, no-store` and are never logged.
//! - Prefetch RAM buffers auto-evict 90 s after registration while the lightweight route entry
//!   stays valid for 6 hours of scrubbing.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Extension, Path as RoutePath, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::sync::watch;

use crate::BrainState;
use crate::preflight::mkv::cues::{CueStep, read_cues};
use crate::preflight::model::SparseBytes;
use crate::readahead::{
    PlaybackLane, ReadAheadConfig, ReadAheadConfigSource, ReadAheadMode, ReadAheadService,
    ReadAheadTelemetrySnapshot, RequestClass, UpstreamFault, UpstreamSpec, classify_request,
};
use crate::watch::proxy::{
    ByteRange, HEADER_WAIT, Upstream, parse_range, private_headers, unsatisfiable,
    validate_upstream,
};

const MAX_SESSIONS: usize = 8;
const SESSION_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const PREFETCH_BUFFER_TTL: Duration = Duration::from_secs(90);

pub(crate) const HEAD_STRIPE0_LEN: u64 = 512 * 1024;
const PRIMARY_PREFETCH_LEN: u64 = 4_608 * 1024; // 4.5 MiB continuous cut-through span
const CUES_PREFETCH_MAX: u64 = 2 * 1024 * 1024;
const SPECULATIVE_EOF_TAIL_LEN: u64 = 1_536 * 1024; // 1.5 MiB covers 50 GB+ remux Cues
const PREFETCH_WAIT_CAP: Duration = Duration::from_secs(5);
const PREFETCH_REQUEST_TIMEOUT: Duration = Duration::from_secs(12);

/// Optional registration metadata for LAN stream acceleration and parallel read-ahead.
#[derive(Clone, Debug, Default)]
pub struct IgnitionOptions {
    pub hint: IgnitionHint,
    /// Debrid provider id (e.g. `"realdebrid"`, `"torbox"`, `"premiumize"`, `"alldebrid"`),
    /// used to enforce per-provider parallel read-ahead concurrency caps.
    pub provider: Option<String>,
    /// Optional known average stream bitrate in bits/sec (for `auto` read-ahead ramp).
    pub avg_bitrate_bps: Option<u64>,
}
/// Optional playback-start hints sent by the TV on `POST /api/v1/streams/play`.
#[derive(Clone, Debug, Default)]
pub struct IgnitionHint {
    /// Target playback timestamp in seconds (0 / None = start from beginning).
    pub start_secs: Option<f64>,
    /// Number of leading bytes already cached locally on the TV (e.g. disk capsule `0..512 KiB`).
    pub skip_head_bytes: Option<u64>,
    /// Exact MKV Cluster byte offset for a mid-movie resume (from cached video SeekIndex).
    pub resume_byte_offset: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SpanProgress {
    bytes_ready: u64,
    total_size: Option<u64>,
    partial_ok: bool,
    done: bool,
    failed: bool,
}

struct SpanBuffer {
    chunks: Vec<Bytes>,
    bytes_ready: u64,
    total_size: Option<u64>,
    partial_ok: bool,
    done: bool,
    failed: bool,
}

/// Cut-through, offset-addressed byte span populated incrementally by an upstream fetch task.
/// Readers subscribe to `progress_tx` (`tokio::sync::watch`) so wakeups can never be lost and
/// bytes stream onto the LAN the microsecond each upstream chunk arrives.
struct ProgressiveSpan {
    start_offset: u64,
    max_len: u64,
    buf: Mutex<SpanBuffer>,
    progress_tx: watch::Sender<SpanProgress>,
    // The sender lives exactly as long as this span, even before the worker subscribes.
    cancel_tx: watch::Sender<bool>,
}

impl ProgressiveSpan {
    fn new(start_offset: u64, max_len: u64, initial_total: Option<u64>) -> Arc<Self> {
        let initial = SpanProgress {
            bytes_ready: 0,
            total_size: initial_total,
            partial_ok: false,
            done: false,
            failed: false,
        };
        let (progress_tx, _) = watch::channel(initial);
        Arc::new(Self {
            start_offset,
            max_len,
            buf: Mutex::new(SpanBuffer {
                chunks: Vec::new(),
                bytes_ready: 0,
                total_size: initial_total,
                partial_ok: false,
                done: false,
                failed: false,
            }),
            progress_tx,
            cancel_tx: watch::channel(false).0,
        })
    }

    fn set_headers(&self, total: Option<u64>, partial_ok: bool) {
        let snap = {
            let mut g = self.buf.lock().expect("span lock");
            if let Some(t) = total {
                g.total_size = Some(t);
            }
            g.partial_ok = partial_ok;
            SpanProgress {
                bytes_ready: g.bytes_ready,
                total_size: g.total_size,
                partial_ok: g.partial_ok,
                done: g.done,
                failed: g.failed,
            }
        };
        self.progress_tx.send_replace(snap);
    }

    fn push_chunk(&self, chunk: Bytes) -> u64 {
        let snap = {
            let mut g = self.buf.lock().expect("span lock");
            if g.done || g.failed || chunk.is_empty() {
                return g.bytes_ready;
            }
            let remaining = self.max_len.saturating_sub(g.bytes_ready) as usize;
            if remaining == 0 {
                return g.bytes_ready;
            }
            let slice = if chunk.len() > remaining {
                chunk.slice(..remaining)
            } else {
                chunk
            };
            g.bytes_ready += slice.len() as u64;
            g.chunks.push(slice);
            SpanProgress {
                bytes_ready: g.bytes_ready,
                total_size: g.total_size,
                partial_ok: g.partial_ok,
                done: g.done,
                failed: g.failed,
            }
        };
        self.progress_tx.send_replace(snap);
        snap.bytes_ready
    }

    fn finish(&self, failed: bool) {
        let snap = {
            let mut g = self.buf.lock().expect("span lock");
            g.done = true;
            if failed {
                g.failed = true;
            }
            SpanProgress {
                bytes_ready: g.bytes_ready,
                total_size: g.total_size,
                partial_ok: g.partial_ok,
                done: g.done,
                failed: g.failed,
            }
        };
        self.progress_tx.send_replace(snap);
    }

    fn cancel(&self) {
        self.cancel_tx.send_replace(true);
        let progress = self.progress();
        if !progress.done {
            self.finish(progress.bytes_ready == 0);
        }
    }

    fn clear(&self) {
        self.cancel_tx.send_replace(true);
        let snap = {
            let mut g = self.buf.lock().expect("span lock");
            g.chunks.clear();
            g.chunks.shrink_to_fit();
            g.bytes_ready = 0;
            g.done = true;
            g.failed = true;
            SpanProgress {
                bytes_ready: 0,
                total_size: g.total_size,
                partial_ok: g.partial_ok,
                done: true,
                failed: true,
            }
        };
        self.progress_tx.send_replace(snap);
    }

    fn progress(&self) -> SpanProgress {
        *self.progress_tx.borrow()
    }

    /// Copies up to `max_bytes` starting at `rel_start` (relative to `start_offset`).
    fn copy_slice(&self, rel_start: u64, max_bytes: u64) -> Bytes {
        if max_bytes == 0 {
            return Bytes::new();
        }
        let g = self.buf.lock().expect("span lock");
        if rel_start >= g.bytes_ready {
            return Bytes::new();
        }
        let avail = (g.bytes_ready - rel_start).min(max_bytes) as usize;
        // Fast zero-copy path when the requested range falls within a single chunk.
        let mut cursor = 0u64;
        for chunk in &g.chunks {
            let clen = chunk.len() as u64;
            if rel_start >= cursor && rel_start + avail as u64 <= cursor + clen {
                let s = (rel_start - cursor) as usize;
                return chunk.slice(s..s + avail);
            }
            cursor += clen;
        }
        let mut out = Vec::with_capacity(avail);
        let mut pos = 0u64;
        let target_end = rel_start + avail as u64;
        for chunk in &g.chunks {
            let cend = pos + chunk.len() as u64;
            if cend > rel_start && pos < target_end {
                let s = rel_start.saturating_sub(pos) as usize;
                let e = (target_end.min(cend) - pos) as usize;
                out.extend_from_slice(&chunk[s..e]);
            }
            pos = cend;
            if pos >= target_end {
                break;
            }
        }
        Bytes::from(out)
    }
}

struct IgnitionSession {
    upstream_url: String,
    upstream_headers: Vec<(String, String)>,
    content_type: &'static str,
    allow_private: bool,
    created_at: Instant,
    total_size: AtomicU64,
    primary: Mutex<Option<Arc<ProgressiveSpan>>>,
    cues: Mutex<Option<Arc<ProgressiveSpan>>>,
    /// One budget and request sequence for this capability, across all seeks.
    lane: Arc<PlaybackLane>,
}

impl IgnitionSession {
    fn known_total(&self) -> Option<u64> {
        let v = self.total_size.load(Ordering::Acquire);
        (v > 0).then_some(v)
    }

    fn record_total(&self, total: u64) {
        if total > 0 {
            self.total_size.store(total, Ordering::Release);
        }
    }

    fn get_primary(&self) -> Option<Arc<ProgressiveSpan>> {
        self.primary.lock().expect("ignition primary lock").clone()
    }

    fn replace_cues(&self, span: Arc<ProgressiveSpan>) -> bool {
        let mut slot = self.cues.lock().expect("ignition cues lock");
        // Eviction removes the primary before clearing this slot. A late SeekHead
        // must not restart a fetch after the session has been evicted.
        if self.get_primary().is_none() {
            return false;
        }
        if let Some(previous) = slot.replace(span) {
            previous.cancel();
        }
        true
    }

    fn get_cues(&self) -> Option<Arc<ProgressiveSpan>> {
        self.cues.lock().expect("ignition cues lock").clone()
    }

    fn cancel_primary_prefetch(&self) {
        if let Some(span) = self.get_primary() {
            span.cancel();
        }
    }

    fn clear_prefetch_buffers(&self) {
        if let Some(span) = self.primary.lock().expect("ignition primary lock").take() {
            span.clear();
        }
        if let Some(span) = self.cues.lock().expect("ignition cues lock").take() {
            span.clear();
        }
    }

    fn cancel_all(&self) {
        self.clear_prefetch_buffers();
        self.lane.cancel_active();
    }
}

pub struct LanIgnitionService {
    enabled: bool,
    allow_loopback: bool,
    upstream: Arc<Upstream>,
    readahead: Arc<ReadAheadService>,
    shutdown_tx: watch::Sender<bool>,
    sessions: Mutex<HashMap<String, Arc<IgnitionSession>>>,
    wan: Option<Arc<crate::wan::WanMonitor>>,
}

impl LanIgnitionService {
    pub fn new() -> Result<Self> {
        let mut ra = ReadAheadConfig::default();
        if let Ok(raw) = std::env::var("VELVET_LAN_READAHEAD")
            && !raw.trim().is_empty()
        {
            match ReadAheadMode::parse_strict(&raw) {
                Some(mode) => {
                    ra.mode = mode;
                    ra.source = ReadAheadConfigSource::Env;
                }
                None => {
                    ra.mode = ReadAheadMode::Off;
                    ra.source = ReadAheadConfigSource::Env;
                }
            }
        }
        Self::with_config(ra)
    }

    pub fn with_config(mut readahead_cfg: ReadAheadConfig) -> Result<Self> {
        let raw = std::env::var("VELVET_LAN_IGNITION").ok();
        let norm = raw.as_deref().map(|v| v.trim().to_ascii_lowercase());
        let enabled = !matches!(norm.as_deref(), Some("0" | "false" | "off" | "no"));
        let allow_loopback = matches!(norm.as_deref(), Some("loopback" | "all"));
        if !enabled {
            readahead_cfg.mode = ReadAheadMode::Off;
            readahead_cfg.source = ReadAheadConfigSource::DisabledByIgnition;
        }
        let upstream = Arc::new(Upstream::new()?);
        let readahead = Arc::new(ReadAheadService::new(readahead_cfg, upstream.clone()));
        let (shutdown_tx, _) = watch::channel(false);
        Ok(Self {
            enabled,
            allow_loopback,
            upstream,
            readahead,
            shutdown_tx,
            sessions: Mutex::new(HashMap::new()),
            wan: None,
        })
    }

    pub fn with_wan(mut self, wan: Arc<crate::wan::WanMonitor>) -> Self {
        let cfg = self.readahead.config().clone();
        self.readahead =
            Arc::new(ReadAheadService::new(cfg, self.upstream.clone()).with_wan(Arc::clone(&wan)));
        self.wan = Some(wan);
        self
    }

    pub fn with_enabled(enabled: bool) -> Result<Self> {
        Self::with_enabled_and_readahead(enabled, ReadAheadConfig::default())
    }

    pub fn with_enabled_and_readahead(
        enabled: bool,
        mut readahead_cfg: ReadAheadConfig,
    ) -> Result<Self> {
        if !enabled {
            readahead_cfg.mode = ReadAheadMode::Off;
            readahead_cfg.source = ReadAheadConfigSource::DisabledByIgnition;
        }
        let upstream = Arc::new(Upstream::new()?);
        let readahead = Arc::new(ReadAheadService::new(readahead_cfg, upstream.clone()));
        let (shutdown_tx, _) = watch::channel(false);
        Ok(Self {
            enabled,
            allow_loopback: false,
            upstream,
            readahead,
            shutdown_tx,
            sessions: Mutex::new(HashMap::new()),
            wan: None,
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn readahead(&self) -> &Arc<ReadAheadService> {
        &self.readahead
    }

    pub fn telemetry_snapshot(&self) -> ReadAheadTelemetrySnapshot {
        self.readahead.telemetry_snapshot()
    }

    /// Cancels all active ignition prefetches and parallel read-ahead workers on Brain shutdown.
    pub fn begin_shutdown(&self) {
        self.shutdown_tx.send_replace(true);
        self.readahead.begin_shutdown();
        let sessions: Vec<Arc<IgnitionSession>> = self
            .sessions
            .lock()
            .expect("lan ignition sessions")
            .values()
            .cloned()
            .collect();
        for sess in sessions {
            sess.cancel_all();
        }
    }

    /// True when this peer may receive a `lan_stream_url` capability. Direct RFC1918/link-local
    /// LAN peers are allowed whenever enabled; unforwarded loopback (`adb reverse` dev/testing)
    /// requires explicit `VELVET_LAN_IGNITION=loopback`.
    pub fn eligible(&self, direct_lan: bool, unforwarded_loopback: bool) -> bool {
        self.enabled && (direct_lan || (self.allow_loopback && unforwarded_loopback))
    }

    /// Registers a resolved upstream stream for LAN acceleration using default hints (`0:00`, no capsule).
    pub fn register(
        self: &Arc<Self>,
        upstream_url: String,
        upstream_headers: Vec<(String, String)>,
        filename: Option<&str>,
        size_bytes: Option<u64>,
        allow_private: bool,
    ) -> Option<String> {
        self.register_with_hint(
            upstream_url,
            upstream_headers,
            filename,
            size_bytes,
            allow_private,
            IgnitionHint::default(),
        )
    }

    /// Registers a resolved upstream stream for demand-directed cut-through LAN acceleration.
    /// Returns the relative capability path (`/api/v1/streams/lan/{token}/{filename}`) when enabled.
    pub fn register_with_hint(
        self: &Arc<Self>,
        upstream_url: String,
        upstream_headers: Vec<(String, String)>,
        filename: Option<&str>,
        size_bytes: Option<u64>,
        allow_private: bool,
        hint: IgnitionHint,
    ) -> Option<String> {
        self.register_with_options(
            upstream_url,
            upstream_headers,
            filename,
            size_bytes,
            allow_private,
            IgnitionOptions {
                hint,
                provider: None,
                avg_bitrate_bps: None,
            },
        )
    }

    /// Registers a resolved upstream stream with ignition hints and provider/bitrate metadata
    /// for opt-in parallel-range read-ahead.
    pub fn register_with_options(
        self: &Arc<Self>,
        upstream_url: String,
        upstream_headers: Vec<(String, String)>,
        filename: Option<&str>,
        size_bytes: Option<u64>,
        allow_private: bool,
        options: IgnitionOptions,
    ) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let hint = options.hint;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let safe_name = sanitize_filename(filename, &upstream_url);
        let content_type = content_type_for_name(&safe_name);

        let initial_total = size_bytes.filter(|&s| s > 0);
        let is_resume = hint.start_secs.is_some_and(|s| s > 0.5);
        let primary_span = if let Some(resume_off) = hint
            .resume_byte_offset
            .filter(|&o| initial_total.is_none_or(|t| o < t))
        {
            let len = initial_total.map_or(PRIMARY_PREFETCH_LEN, |t| {
                (t - resume_off).min(PRIMARY_PREFETCH_LEN)
            });
            ProgressiveSpan::new(resume_off, len, initial_total)
        } else if !is_resume
            && let Some(skip) = hint
                .skip_head_bytes
                .filter(|&o| o > 0 && initial_total.is_none_or(|t| o < t))
        {
            let len = initial_total.map_or(PRIMARY_PREFETCH_LEN, |t| {
                (t - skip).min(PRIMARY_PREFETCH_LEN)
            });
            ProgressiveSpan::new(skip, len, initial_total)
        } else if is_resume {
            let len = initial_total.map_or(HEAD_STRIPE0_LEN, |t| t.min(HEAD_STRIPE0_LEN));
            ProgressiveSpan::new(0, len, initial_total)
        } else {
            let len = initial_total.map_or(PRIMARY_PREFETCH_LEN, |t| t.min(PRIMARY_PREFETCH_LEN));
            ProgressiveSpan::new(0, len, initial_total)
        };

        // For cold mid-movie resumes (where the TV has no cached SeekIndex yet), register the
        // speculative 1.5 MiB EOF Cues span up front so both head0 and Cues race in parallel at t=0.
        let initial_cues_span = if is_resume
            && hint.resume_byte_offset.is_none()
            && let Some(total) = initial_total
            && total > HEAD_STRIPE0_LEN + SPECULATIVE_EOF_TAIL_LEN
        {
            Some(ProgressiveSpan::new(
                total - SPECULATIVE_EOF_TAIL_LEN,
                SPECULATIVE_EOF_TAIL_LEN,
                Some(total),
            ))
        } else {
            None
        };

        let spec = Arc::new(UpstreamSpec::new(
            upstream_url.clone(),
            upstream_headers.clone(),
            allow_private,
            options.provider,
        ));
        let lane = self.readahead.create_lane(spec, options.avg_bitrate_bps);

        let session = Arc::new(IgnitionSession {
            upstream_url,
            upstream_headers,
            content_type,
            allow_private,
            created_at: Instant::now(),
            total_size: AtomicU64::new(initial_total.unwrap_or(0)),
            primary: Mutex::new(Some(primary_span.clone())),
            cues: Mutex::new(initial_cues_span.clone()),
            lane,
        });

        {
            let mut map = self.sessions.lock().expect("lan ignition sessions");
            let now = Instant::now();
            map.retain(|_, s| {
                let alive = now.duration_since(s.created_at) < SESSION_TTL;
                if !alive {
                    s.cancel_all();
                }
                alive
            });
            while map.len() >= MAX_SESSIONS {
                // Prefer evicting an idle session over one actively serving a read-ahead stream.
                let candidate_key = map
                    .iter()
                    .filter(|(_, s)| !s.lane.has_active_generation())
                    .min_by_key(|(_, s)| s.created_at)
                    .or_else(|| map.iter().min_by_key(|(_, s)| s.created_at))
                    .map(|(k, _)| k.clone());
                if let Some(oldest_key) = candidate_key {
                    if let Some(evicted) = map.remove(&oldest_key) {
                        evicted.cancel_all();
                    }
                } else {
                    break;
                }
            }
            map.insert(token.clone(), session.clone());
        }

        let svc = self.clone();
        tokio::spawn(async move {
            svc.run_ignition_prefetch(session, primary_span, initial_cues_span, hint)
                .await;
        });

        Some(format!("/api/v1/streams/lan/{token}/{safe_name}"))
    }

    fn get_session(&self, token: &str) -> Option<Arc<IgnitionSession>> {
        if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let map = self.sessions.lock().expect("lan ignition sessions");
        let s = map.get(token)?.clone();
        (s.created_at.elapsed() < SESSION_TTL).then_some(s)
    }

    pub(crate) fn bind_playback(
        &self,
        url: &str,
        hub: &crate::remote::RemoteHub,
        device: String,
        playback_id: String,
    ) {
        if self.readahead.config().mode == ReadAheadMode::Buffer
            && let Some((_, path)) = url.split_once("/api/v1/streams/lan/")
            && let Some((token, _)) = path.split_once('/')
            && let Some(session) = self.get_session(token)
        {
            session.lane.bind_viewer(hub.clone(), device, playback_id);
        }
    }

    fn begin_main(&self, session: &IgnitionSession) -> u64 {
        // A new resolution may be staged and never played. Retire the old
        // source only when this TV actually starts the newer main response.
        if let Some(device) = session.lane.device_id() {
            let sessions = self.sessions.lock().expect("lan ignition sessions");
            for old in sessions.values() {
                if old.created_at < session.created_at && old.lane.device_id() == Some(device) {
                    old.cancel_all();
                }
            }
        }
        session.lane.begin_main_request()
    }

    async fn run_ignition_prefetch(
        self: Arc<Self>,
        session: Arc<IgnitionSession>,
        primary_span: Arc<ProgressiveSpan>,
        initial_cues_span: Option<Arc<ProgressiveSpan>>,
        hint: IgnitionHint,
    ) {
        let Ok(url) = validate_upstream(&session.upstream_url, session.allow_private).await else {
            session.clear_prefetch_buffers();
            return;
        };
        let spawn_fetch = |span: Arc<ProgressiveSpan>| {
            let client = self.upstream.client(session.allow_private).clone();
            let url = url.clone();
            let session = session.clone();
            let shutdown = self.shutdown_tx.subscribe();
            tokio::spawn(async move {
                stream_into_span(&client, &url, &session, &span, shutdown).await;
            })
        };

        // A cold resume needs Cues immediately. Fresh starts give the first
        // 512 KiB to the primary, then fetch the exact offset from SeekHead.
        let mut cues_task = initial_cues_span.clone().map(spawn_fetch);
        let primary_task = spawn_fetch(primary_span.clone());

        if primary_span.start_offset == 0 && hint.resume_byte_offset.is_none() {
            let mut rx = primary_span.progress_tx.subscribe();
            let head_probe_target = HEAD_STRIPE0_LEN.min(primary_span.max_len);
            let _ = tokio::time::timeout(
                PREFETCH_REQUEST_TIMEOUT,
                rx.wait_for(|p| p.failed || p.done || p.bytes_ready >= head_probe_target),
            )
            .await;
            let snap = primary_span.progress();
            if !snap.failed
                && snap.partial_ok
                && let Some(total) = session.known_total()
                && total > HEAD_STRIPE0_LEN
                && snap.bytes_ready >= 64
            {
                let head_sample =
                    primary_span.copy_slice(0, snap.bytes_ready.min(HEAD_STRIPE0_LEN));
                if let Some(cues_at) = locate_mkv_cues_offset(&head_sample, total)
                    && cues_at >= HEAD_STRIPE0_LEN
                    && cues_at < total
                {
                    let covered_by_spec = initial_cues_span.as_ref().is_some_and(|s| {
                        cues_at >= s.start_offset && cues_at < s.start_offset + s.max_len
                    });
                    if !covered_by_spec {
                        let cues_len = CUES_PREFETCH_MAX.min(total - cues_at);
                        let cues = ProgressiveSpan::new(cues_at, cues_len, Some(total));
                        if session.replace_cues(cues.clone()) {
                            cues_task = Some(spawn_fetch(cues));
                        }
                    }
                }
            }
        }

        let _ = primary_task.await;
        if let Some(task) = cues_task {
            let _ = task.await;
        }

        // Release ignition RAM buffers once playback has started and stabilized; the token itself
        // stays alive for 6 hours of scrubbing/seeking.
        let evict_session = Arc::downgrade(&session);
        tokio::spawn(async move {
            tokio::time::sleep(PREFETCH_BUFFER_TTL).await;
            if let Some(session) = evict_session.upgrade() {
                session.clear_prefetch_buffers();
            }
        });
    }
}

pub fn media_routes() -> Router<Arc<BrainState>> {
    Router::new().route(
        "/api/v1/streams/lan/{token}/{filename}",
        get(serve_lan_stream).head(serve_lan_stream),
    )
}

pub(crate) async fn serve_lan_stream(
    State(state): State<Arc<BrainState>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    RoutePath((token, _filename)): RoutePath<(String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    // Enforce single-IP debrid compliance on every LAN media fetch: WAN, Tailscale, and
    // reverse-proxied peers get 404 (indistinguishable from an unknown capability token).
    let lan = crate::http::direct_lan_peer(&state, connect.as_ref(), &headers);
    let unforwarded_loopback = !crate::http::forwarded(&headers)
        && crate::http::peer_ip(connect.as_ref()).is_some_and(|ip| ip.is_loopback());
    if !state.lan_ignition.eligible(lan, unforwarded_loopback) {
        return private_status(StatusCode::NOT_FOUND);
    }

    let Some(session) = state.lan_ignition.get_session(&token) else {
        return private_status(StatusCode::NOT_FOUND);
    };

    if method == Method::HEAD {
        return handle_head(&state.lan_ignition, &session).await;
    }

    let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let range = match parse_range(range_hdr) {
        Ok(r) => r,
        Err(_) => return unsatisfiable(session.known_total()),
    };
    let is_suffix = matches!(range, ByteRange::Suffix(_));

    let (start, bounded_end, is_ranged) = match range {
        ByteRange::Full => (0u64, None, false),
        ByteRange::From(a) => (a, None, true),
        ByteRange::Span(a, b) => (a, Some(b), true),
        ByteRange::Suffix(n) => {
            if session.known_total().is_none()
                && let Some(primary) = session.get_primary()
            {
                let mut rx = primary.progress_tx.subscribe();
                let _ = tokio::time::timeout(
                    PREFETCH_WAIT_CAP,
                    rx.wait_for(|p| p.total_size.is_some() || p.done || p.failed),
                )
                .await;
            }
            let Some(total) = session.known_total() else {
                return relay_direct_single(&state.lan_ignition, &session, range, None).await;
            };
            let start = total.saturating_sub(n);
            (start, Some(total.saturating_sub(1)), true)
        }
    };

    if let Some(total) = session.known_total()
        && start >= total
    {
        return unsatisfiable(Some(total));
    }

    let buffering = state.lan_ignition.readahead.config().mode == ReadAheadMode::Buffer;
    let main_active = session.lane.has_active_generation();
    let req_class = classify_request(
        start,
        bounded_end,
        session.known_total(),
        main_active,
        is_suffix,
    );

    // Metadata/EOF probes (`SeekHead`, `Cues`, small bounded reads, suffix ranges, or near-EOF
    // tail reads while main playback is active) NEVER cancel or thrash the active read-ahead ring.
    // Android's deferred MKV Cues fetch can be up to 2 MiB, and can
    // outlive the cached Cues span or sit well before the EOF window.
    let cues = session
        .get_cues()
        .filter(|span| start >= span.start_offset && start < span.start_offset + span.max_len);
    if req_class == RequestClass::BypassProbe
        || cues.is_some()
        || (buffering && bounded_end.is_some_and(|end| end - start < CUES_PREFETCH_MAX))
    {
        if main_active {
            state
                .lan_ignition
                .readahead
                .metrics()
                .probe_bypasses
                .fetch_add(1, Ordering::Relaxed);
        }
        if let Some(cues) = cues
            && let Some(resp) = try_serve_from_span_inner(
                &state.lan_ignition,
                &session,
                &cues,
                start,
                bounded_end,
                is_ranged,
                None,
            )
            .await
        {
            return resp;
        }
        if let Some(primary) = session.get_primary()
            && start >= primary.start_offset
            && start < primary.start_offset + primary.max_len
            && let Some(resp) = try_serve_from_span_inner(
                &state.lan_ignition,
                &session,
                &primary,
                start,
                bounded_end,
                is_ranged,
                None,
            )
            .await
        {
            return resp;
        }
        return relay_direct_single(&state.lan_ignition, &session, range, None).await;
    }

    // Assign a monotonic sequence number for this main playback request BEFORE awaiting so any
    // older in-flight ignition pump knows it has been superseded and cannot clobber a newer seek.
    let main_seq = state.lan_ignition.begin_main(&session);

    // 1. Primary cut-through span (0..4.5 MiB, capsule continuation, or resume cluster):
    //    emits HTTP 206 headers + chunks immediately as bytes arrive and hands off seamlessly
    //    into parallel read-ahead (when enabled) or single-stream splice past cached_end.
    if let Some(primary) = session.get_primary()
        && start >= primary.start_offset
        && start < primary.start_offset + primary.max_len
        && let Some(resp) = try_serve_from_span_inner(
            &state.lan_ignition,
            &session,
            &primary,
            start,
            bounded_end,
            is_ranged,
            Some(main_seq),
        )
        .await
    {
        return resp;
    }

    // 2. Main playback seek/miss outside prefetched spans: cancel unused primary prefetch so
    //    100% of WAN bandwidth serves the requested offset. When parallel read-ahead is enabled
    //    and total size has been confirmed by a real upstream 206, immediately re-anchor a fresh
    //    parallel generation at `start` with seamless single-range splice repair on soft faults!
    if bounded_end.is_none() && is_ranged {
        session.cancel_primary_prefetch();
    }
    if state.lan_ignition.readahead.uses_parallel_ranges()
        && let Some(total) = session.lane.confirmed_total()
        && session.lane.fallback_reason().is_none()
        && (session.allow_private || !state.wan.is_offline())
    {
        let req_end = bounded_end.map_or(total - 1, |e| e.min(total - 1));
        if let Ok(ra_stream) = state.lan_ignition.readahead.start_stream_for_seq(
            session.lane.clone(),
            start,
            req_end,
            total,
            true,
            Some(main_seq),
        ) {
            return build_readahead_spliced_response(
                &state.lan_ignition,
                &session,
                ra_stream,
                start,
                req_end,
                bounded_end.is_some(),
                total,
                is_ranged,
                main_seq,
            );
        }
    }

    // 3. Direct single streaming relay over Brain's warm TLS pool.
    let direct_range = if bounded_end.is_none() && is_ranged {
        ByteRange::From(start)
    } else {
        range
    };
    relay_direct_single(&state.lan_ignition, &session, direct_range, Some(main_seq)).await
}

async fn handle_head(svc: &LanIgnitionService, session: &Arc<IgnitionSession>) -> Response {
    if session.known_total().is_none()
        && let Some(primary) = session.get_primary()
    {
        let mut rx = primary.progress_tx.subscribe();
        let _ = tokio::time::timeout(
            PREFETCH_WAIT_CAP,
            rx.wait_for(|p| p.total_size.is_some() || p.done || p.failed),
        )
        .await;
    }
    let total = match session.known_total() {
        Some(t) => t,
        None => {
            let url = match validate_upstream(&session.upstream_url, session.allow_private).await {
                Ok(url) => url,
                Err(crate::watch::proxy::UpstreamRefused::Unresolved) if !session.allow_private => {
                    if let Some(wan) = &svc.wan
                        && wan.confirm_offline().await
                    {
                        return RelayError::BrainNoInternet.into_response();
                    }
                    return private_status(StatusCode::BAD_GATEWAY);
                }
                Err(_) => return private_status(StatusCode::BAD_GATEWAY),
            };
            let client = svc.upstream.client(session.allow_private);
            if let Some(wait) = session.lane.provider_limiter.retry_after_remaining_now() {
                return retry_later(wait);
            }
            match fetch_total_size(client, &url, session).await {
                Some(t) => {
                    if !session.allow_private
                        && let Some(wan) = &svc.wan
                    {
                        wan.note_ok();
                    }
                    session.record_total(t);
                    t
                }
                None => {
                    if !session.allow_private
                        && let Some(wan) = &svc.wan
                        && wan.confirm_offline().await
                    {
                        return RelayError::BrainNoInternet.into_response();
                    }
                    return private_status(StatusCode::BAD_GATEWAY);
                }
            }
        }
    };
    let mut resp = StatusCode::OK.into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(session.content_type),
    );
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(v) = HeaderValue::from_str(&total.to_string()) {
        h.insert(header::CONTENT_LENGTH, v);
    }
    private_headers(h);
    resp
}

/// Cut-through responder backed by a `ProgressiveSpan`. Returns HTTP headers the microsecond at
/// least 1 byte at `start` is available in `span` (never waiting for the full 4.5 MiB span to
/// finish), streams chunks as they land from upstream, and hands off seamlessly past the span end.
#[cfg(test)]
async fn try_serve_from_span(
    svc: &Arc<LanIgnitionService>,
    session: &Arc<IgnitionSession>,
    span: &Arc<ProgressiveSpan>,
    start: u64,
    bounded_end: Option<u64>,
    is_ranged: bool,
) -> Option<Response> {
    let seq = session.lane.begin_main_request();
    try_serve_from_span_inner(svc, session, span, start, bounded_end, is_ranged, Some(seq)).await
}

async fn try_serve_from_span_inner(
    svc: &Arc<LanIgnitionService>,
    session: &Arc<IgnitionSession>,
    span: &Arc<ProgressiveSpan>,
    start: u64,
    bounded_end: Option<u64>,
    is_ranged: bool,
    main_seq: Option<u64>,
) -> Option<Response> {
    let rel_start = start.checked_sub(span.start_offset)?;
    if rel_start >= span.max_len {
        return None;
    }

    let mut rx = span.progress_tx.subscribe();
    let mut superseded = Box::pin(
        session
            .lane
            .superseded(main_seq.filter(|_| svc.readahead.config().mode == ReadAheadMode::Buffer)),
    );
    let wait_res = tokio::select! {
        biased;
        _ = &mut superseded => return Some(private_status(StatusCode::GONE)),
        result = tokio::time::timeout(
            PREFETCH_WAIT_CAP,
            rx.wait_for(|p| {
                p.failed || (p.total_size.is_some() && (p.bytes_ready > rel_start || p.done))
            }),
        ) => result,
    };

    let snap = match wait_res {
        Ok(Ok(p)) => *p,
        _ => return None,
    };

    if snap.failed || snap.bytes_ready <= rel_start {
        return None;
    }
    let total = snap.total_size.or_else(|| session.known_total())?;
    if start >= total {
        return Some(unsatisfiable(Some(total)));
    }
    let req_end = bounded_end.map_or(total - 1, |e| e.min(total - 1));
    let req_len = req_end.saturating_sub(start) + 1;

    // Fast path: entire requested range is already buffered in RAM.
    if rel_start + req_len <= snap.bytes_ready {
        let slice = span.copy_slice(rel_start, req_len);
        if slice.len() as u64 == req_len {
            return Some(build_memory_response(
                session.content_type,
                slice,
                start,
                req_end,
                total,
                is_ranged,
            ));
        }
    }

    // Cut-through streaming path: emit HTTP 206 headers immediately and pump chunks as they land.
    // Once the first span bytes reach the TV, pre-arm the parallel read-ahead continuation at
    // `span_end + 1` while the remaining span drains so handoff has zero boundary stall and zero
    // play-start latency regression. Every wait observes `tx.closed()` so TV disconnect frees
    // the read-ahead lease immediately.
    let (tx, rx_body) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    let svc_clone = svc.clone();
    let sess_clone = session.clone();
    let span_clone = span.clone();
    let span_planned_end_excl = (span.start_offset + span.max_len).min(total);
    let can_handoff = main_seq.is_some()
        && snap.partial_ok
        && svc.readahead.uses_parallel_ranges()
        && session.lane.fallback_reason().is_none()
        && span_planned_end_excl <= req_end;
    let pump = async move {
        let mut cursor = start;
        let mut watch_rx = span_clone.progress_tx.subscribe();
        let mut handoff_armed = false;
        let mut readahead_stream: Option<crate::readahead::controller::ReadAheadStream> = None;

        loop {
            let p = *watch_rx.borrow_and_update();
            let span_avail_abs = span_clone.start_offset + p.bytes_ready;
            if span_avail_abs > cursor {
                let to_send = (span_avail_abs - cursor)
                    .min(req_end - cursor + 1)
                    .min(256 * 1024);
                let chunk = span_clone.copy_slice(cursor - span_clone.start_offset, to_send);
                if !chunk.is_empty() {
                    let sent = chunk.len() as u64;
                    if tx.send(Ok(chunk)).await.is_err() {
                        return;
                    }
                    cursor += sent;
                    if cursor > req_end {
                        return;
                    }
                    // Arm parallel read-ahead continuation at exact `span_planned_end_excl`
                    // AFTER first span bytes are delivered to the TV (zero play-start contention!),
                    // guarded by `main_seq` so an older response can never clobber a newer seek.
                    if can_handoff && !handoff_armed {
                        handoff_armed = true;
                        readahead_stream = svc_clone
                            .readahead
                            .start_stream_for_seq(
                                sess_clone.lane.clone(),
                                span_planned_end_excl,
                                req_end,
                                total,
                                false,
                                main_seq,
                            )
                            .ok();
                    }
                    continue;
                }
            }
            if p.done || p.failed {
                break;
            }
            tokio::select! {
                biased;
                _ = tx.closed() => return,
                res = watch_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                }
            }
        }

        // If a newer seek superseded this main response while the span was draining, stop cleanly
        // without opening a redundant fallback splice.
        if let Some(seq) = main_seq
            && !sess_clone.lane.is_current_main(seq)
        {
            return;
        }

        if cursor <= req_end {
            if cursor == span_planned_end_excl
                && let Some(mut ra) = readahead_stream.take()
            {
                loop {
                    let next = tokio::select! {
                        biased;
                        _ = tx.closed() => return,
                        item = ra.next_chunk() => item,
                    };
                    match next {
                        Some(Ok(chunk)) => {
                            let len = chunk.len() as u64;
                            if tx.send(Ok(chunk)).await.is_err() {
                                return;
                            }
                            cursor += len;
                        }
                        Some(Err(err)) => {
                            // Forward hard representation/integrity faults to abort the TV reply;
                            // for soft/eviction/timeout faults, drop `ra` and repair seamlessly
                            // from `cursor` via validated single-range splice!
                            if ra
                                .last_fault()
                                .is_some_and(UpstreamFault::is_hard_integrity_fault)
                            {
                                let _ = tx.send(Err(err)).await;
                                return;
                            }
                            break;
                        }
                        None => break,
                    }
                }
                if cursor > req_end {
                    return;
                }
            }
            drop(readahead_stream);
            if let Some(seq) = main_seq
                && !sess_clone.lane.is_current_main(seq)
            {
                return;
            }
            let range = if bounded_end.is_some() {
                ByteRange::Span(cursor, req_end)
            } else {
                ByteRange::From(cursor)
            };
            stream_upstream_into(
                &svc_clone,
                &sess_clone,
                range,
                req_end,
                total,
                main_seq,
                &tx,
            )
            .await;
        }
    };
    tokio::spawn(async move {
        tokio::select! {
            biased;
            _ = superseded => (),
            _ = pump => (),
        }
    });

    Some(build_stream_response(
        session.content_type,
        rx_body,
        start,
        req_end,
        total,
        is_ranged,
    ))
}

async fn stream_into_span(
    client: &reqwest::Client,
    url: &reqwest::Url,
    session: &IgnitionSession,
    span: &ProgressiveSpan,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut cancel_rx = span.cancel_tx.subscribe();
    if *cancel_rx.borrow()
        || *shutdown_rx.borrow()
        || span.max_len == 0
        || session
            .lane
            .provider_limiter
            .retry_after_remaining_now()
            .is_some()
    {
        span.finish(true);
        return;
    }
    let start = span.start_offset;
    let end = start + span.max_len - 1;
    let mut req = client.get(url.clone());
    for (k, v) in &session.upstream_headers {
        req = req.header(k.as_str(), v.as_str());
    }
    req = req.header(header::RANGE, format!("bytes={start}-{end}"));

    let mut resp = tokio::select! {
        biased;
        Ok(_) = cancel_rx.wait_for(|c| *c) => {
            span.finish(true);
            return;
        }
        _ = shutdown_rx.wait_for(|s| *s) => {
            span.finish(true);
            return;
        }
        res = tokio::time::timeout(PREFETCH_REQUEST_TIMEOUT, req.send()) => match res {
            Ok(Ok(r)) => r,
            _ => {
                span.finish(true);
                return;
            }
        }
    };

    session.lane.observe_throttle(&resp);
    let status = resp.status();
    let partial = status == StatusCode::PARTIAL_CONTENT;
    if !partial && !(status == StatusCode::OK && start == 0) {
        span.finish(true);
        return;
    }

    // Atomically verify & establish representation baseline with ZERO extra DNS on the first-byte
    // critical path (parallel read-ahead workers pin lazily after their own validated 206).
    let total = if partial {
        let Ok(cr) = session
            .lane
            .verify_and_record_partial(resp.headers(), start, end, None)
        else {
            span.finish(true);
            return;
        };
        Some(cr.total)
    } else {
        resp.content_length()
    };
    if let Some(t) = total {
        session.record_total(t);
    }
    let effective_total = total.or_else(|| session.known_total());
    span.set_headers(effective_total, partial);

    loop {
        let next_chunk = tokio::select! {
            biased;
            Ok(_) = cancel_rx.wait_for(|c| *c) => {
                let had_bytes = span.progress().bytes_ready > 0;
                span.finish(!had_bytes);
                return;
            }
            _ = shutdown_rx.wait_for(|s| *s) => {
                let had_bytes = span.progress().bytes_ready > 0;
                span.finish(!had_bytes);
                return;
            }
            res = tokio::time::timeout(PREFETCH_REQUEST_TIMEOUT, resp.chunk()) => res,
        };
        match next_chunk {
            Ok(Ok(Some(chunk))) if !chunk.is_empty() => {
                let ready = span.push_chunk(chunk);
                if ready >= span.max_len {
                    break;
                }
            }
            Ok(Ok(Some(_))) => {}
            Ok(Ok(None)) => break,
            Ok(Err(_)) | Err(_) => {
                let had_bytes = span.progress().bytes_ready > 0;
                span.finish(!had_bytes);
                return;
            }
        }
    }

    let had_bytes = span.progress().bytes_ready > 0;
    span.finish(!had_bytes);
}

async fn fetch_total_size(
    client: &reqwest::Client,
    url: &reqwest::Url,
    session: &IgnitionSession,
) -> Option<u64> {
    let mut req = client.get(url.clone());
    for (k, v) in &session.upstream_headers {
        req = req.header(k.as_str(), v.as_str());
    }
    req = req.header(header::RANGE, "bytes=0-0");
    let resp = tokio::time::timeout(PREFETCH_REQUEST_TIMEOUT, req.send())
        .await
        .ok()?
        .ok()?;
    session.lane.observe_throttle(&resp);
    if resp.status() == StatusCode::PARTIAL_CONTENT {
        total_from_content_range(resp.headers().get(header::CONTENT_RANGE))
    } else if resp.status() == StatusCode::OK {
        resp.content_length()
    } else {
        None
    }
}

enum RelayError {
    Status(StatusCode),
    Unsatisfiable(Option<u64>),
    Throttled(Duration),
    BrainNoInternet,
}

impl IntoResponse for RelayError {
    fn into_response(self) -> Response {
        match self {
            Self::Status(code) => private_status(code),
            Self::Unsatisfiable(total) => unsatisfiable(total),
            Self::Throttled(wait) => retry_later(wait),
            Self::BrainNoInternet => {
                let mut resp = StatusCode::SERVICE_UNAVAILABLE.into_response();
                let h = resp.headers_mut();
                h.insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
                h.insert(
                    header::HeaderName::from_static("x-velvet-fault"),
                    HeaderValue::from_static("brain_no_internet"),
                );
                private_headers(h);
                resp
            }
        }
    }
}

/// Open exactly one response on the existing warm client. A direct seek and
/// the post-ignition splice share validation, cooldown and cancellation.
async fn open_relay(
    svc: &LanIgnitionService,
    session: &IgnitionSession,
    range: ByteRange,
    main_seq: Option<u64>,
    splice: Option<(u64, u64)>, // already advertised (end, total)
) -> Result<(reqwest::Response, Option<u64>), RelayError> {
    let mut shutdown = svc.shutdown_tx.subscribe();
    let lane = &session.lane;
    let request = async {
        let url = match validate_upstream(&session.upstream_url, session.allow_private).await {
            Ok(url) => url,
            Err(crate::watch::proxy::UpstreamRefused::Unresolved) if !session.allow_private => {
                if let Some(wan) = &svc.wan
                    && wan.confirm_offline().await
                {
                    return Err(RelayError::BrainNoInternet);
                }
                return Err(RelayError::Status(StatusCode::BAD_GATEWAY));
            }
            Err(_) => return Err(RelayError::Status(StatusCode::BAD_GATEWAY)),
        };
        let mut req = svc.upstream.client(session.allow_private).get(url);
        for (k, v) in &session.upstream_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(hdr) = range_header(range) {
            req = req.header(header::RANGE, hdr);
        }

        // Recheck the shared deadline after sleeping. A long Retry-After
        // must never turn into an early request at the header timeout.
        let deadline = tokio::time::Instant::now() + HEADER_WAIT;
        while let Some(wait) = lane.provider_limiter.retry_after_remaining_now() {
            if tokio::time::Instant::now() + wait > deadline {
                return Err(RelayError::Throttled(wait));
            }
            tokio::time::sleep(wait).await;
        }
        match tokio::time::timeout(HEADER_WAIT, req.send()).await {
            Ok(Ok(r)) => {
                if !session.allow_private
                    && let Some(wan) = &svc.wan
                {
                    wan.note_ok();
                }
                Ok(r)
            }
            Ok(Err(_)) => {
                if !session.allow_private
                    && let Some(wan) = &svc.wan
                    && wan.confirm_offline().await
                {
                    return Err(RelayError::BrainNoInternet);
                }
                Err(RelayError::Status(StatusCode::BAD_GATEWAY))
            }
            Err(_) => {
                if !session.allow_private
                    && let Some(wan) = &svc.wan
                    && wan.confirm_offline().await
                {
                    return Err(RelayError::BrainNoInternet);
                }
                Err(RelayError::Status(StatusCode::GATEWAY_TIMEOUT))
            }
        }
    };
    let resp = tokio::select! {
        biased;
        _ = shutdown.wait_for(|s| *s) => return Err(RelayError::Status(StatusCode::SERVICE_UNAVAILABLE)),
        _ = lane.superseded(main_seq) => {
            return Err(RelayError::Status(StatusCode::GONE));
        }
        result = request => result?,
    };

    if let Some(wait) = lane.observe_throttle(&resp) {
        return Err(RelayError::Throttled(wait));
    }
    let len = match resp.status() {
        StatusCode::PARTIAL_CONTENT => {
            let (start, end) = match range {
                ByteRange::Full => (0, u64::MAX),
                ByteRange::From(start) => (start, u64::MAX),
                ByteRange::Span(start, end) => (start, end),
                ByteRange::Suffix(n) => {
                    let total = total_from_content_range(resp.headers().get(header::CONTENT_RANGE))
                        .ok_or(RelayError::Status(StatusCode::BAD_GATEWAY))?;
                    (total.saturating_sub(n), u64::MAX)
                }
            };
            let expected_end = splice.map_or(end, |(e, _)| e);
            let expected_total = splice.map(|(_, t)| t);
            let cr = if main_seq.is_some() {
                lane.verify_and_record_partial(resp.headers(), start, expected_end, expected_total)
            } else {
                // A probe may consult but never replace the playback baseline.
                lane.baseline
                    .lock()
                    .expect("lane baseline lock")
                    .verify_partial(resp.headers(), start, expected_end, expected_total)
            }
            .map_err(|_| RelayError::Status(StatusCode::BAD_GATEWAY))?;
            if main_seq.is_some() {
                session.record_total(cr.total);
            }
            Some(cr.len())
        }
        StatusCode::OK if range == ByteRange::Full && splice.is_none() => resp.content_length(),
        StatusCode::OK => return Err(RelayError::Unsatisfiable(session.known_total())),
        StatusCode::RANGE_NOT_SATISFIABLE => {
            return Err(RelayError::Unsatisfiable(total_from_content_range(
                resp.headers().get(header::CONTENT_RANGE),
            )));
        }
        _ => return Err(RelayError::Status(StatusCode::BAD_GATEWAY)),
    };
    Ok((resp, len))
}

fn retry_later(wait: Duration) -> Response {
    let mut resp = private_status(StatusCode::SERVICE_UNAVAILABLE);
    resp.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from(wait.as_secs_f64().ceil() as u64),
    );
    resp
}

async fn relay_direct_single(
    svc: &LanIgnitionService,
    session: &Arc<IgnitionSession>,
    range: ByteRange,
    main_seq: Option<u64>,
) -> Response {
    let (upstream, expected_len) = match open_relay(svc, session, range, main_seq, None).await {
        Ok(result) => result,
        Err(err) => return err.into_response(),
    };
    let mut builder = Response::builder().status(upstream.status());
    if let Some(headers) = builder.headers_mut() {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(session.content_type),
        );
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        // Never echo upstream ETag/Last-Modified or CDN-specific headers.
        for name in [header::CONTENT_LENGTH, header::CONTENT_RANGE] {
            if let Some(val) = upstream.headers().get(&name) {
                headers.insert(name, val.clone());
            }
        }
        private_headers(headers);
    }
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    tokio::spawn(svc.readahead.clone().relay_sequential(
        session.lane.clone(),
        main_seq,
        crate::readahead::response_body(upstream),
        expected_len,
        tx,
    ));
    builder
        .body(Body::from_stream(receiver_stream(rx)))
        .unwrap_or_else(|_| private_status(StatusCode::INTERNAL_SERVER_ERROR))
}

async fn stream_upstream_into(
    svc: &LanIgnitionService,
    session: &IgnitionSession,
    range: ByteRange,
    expected_end: u64,
    expected_total: u64,
    main_seq: Option<u64>,
    tx: &tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>,
) {
    let response = tokio::select! {
        biased;
        _ = tx.closed() => return,
        result = open_relay(svc, session, range, main_seq, Some((expected_end, expected_total))) => result,
    };
    let Ok((resp, len)) = response else {
        let _ = tx
            .send(Err(std::io::Error::other("upstream range splice failed")))
            .await;
        return;
    };
    svc.readahead
        .clone()
        .relay_sequential(
            session.lane.clone(),
            main_seq,
            crate::readahead::response_body(resp),
            len,
            tx.clone(),
        )
        .await;
}

fn locate_mkv_cues_offset(head: &[u8], total_size: u64) -> Option<u64> {
    if head.len() < 4 || &head[..4] != b"\x1A\x45\xDF\xA3" {
        return None;
    }
    let mut sparse = SparseBytes::new(Some(total_size));
    sparse.insert(0, head.to_vec());
    match read_cues(&sparse) {
        CueStep::Need { offset, .. } if offset >= head.len() as u64 && offset < total_size => {
            Some(offset)
        }
        CueStep::NeedMany(windows) => windows
            .into_iter()
            .map(|(off, _)| off)
            .filter(|&off| off >= head.len() as u64 && off < total_size)
            .max(),
        _ => None,
    }
}

fn build_memory_response(
    content_type: &'static str,
    body: Bytes,
    start: u64,
    end: u64,
    total: u64,
    is_ranged: bool,
) -> Response {
    let status = if is_ranged {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let mut builder = Response::builder().status(status);
    if let Some(h) = builder.headers_mut() {
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(v) = HeaderValue::from_str(&body.len().to_string()) {
            h.insert(header::CONTENT_LENGTH, v);
        }
        if is_ranged && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")) {
            h.insert(header::CONTENT_RANGE, v);
        }
        private_headers(h);
    }
    builder
        .body(Body::from(body))
        .unwrap_or_else(|_| private_status(StatusCode::INTERNAL_SERVER_ERROR))
}

fn build_stream_response(
    content_type: &'static str,
    rx: tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>,
    start: u64,
    end: u64,
    total: u64,
    is_ranged: bool,
) -> Response {
    let status = if is_ranged {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let len = end.saturating_sub(start) + 1;
    let mut builder = Response::builder().status(status);
    if let Some(h) = builder.headers_mut() {
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
            h.insert(header::CONTENT_LENGTH, v);
        }
        if is_ranged && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")) {
            h.insert(header::CONTENT_RANGE, v);
        }
        private_headers(h);
    }
    builder
        .body(Body::from_stream(receiver_stream(rx)))
        .unwrap_or_else(|_| private_status(StatusCode::INTERNAL_SERVER_ERROR))
}

#[allow(clippy::too_many_arguments)]
fn build_readahead_spliced_response(
    svc: &Arc<LanIgnitionService>,
    session: &Arc<IgnitionSession>,
    mut ra: crate::readahead::controller::ReadAheadStream,
    start: u64,
    req_end: u64,
    bounded: bool,
    total: u64,
    is_ranged: bool,
    main_seq: u64,
) -> Response {
    let (tx, rx_body) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    let svc_clone = svc.clone();
    let sess_clone = session.clone();
    tokio::spawn(async move {
        let mut cursor = start;
        loop {
            let next = tokio::select! {
                biased;
                _ = tx.closed() => return,
                item = ra.next_chunk() => item,
            };
            match next {
                Some(Ok(chunk)) => {
                    let len = chunk.len() as u64;
                    if tx.send(Ok(chunk)).await.is_err() {
                        return;
                    }
                    cursor += len;
                }
                Some(Err(err)) => {
                    // Forward hard representation/integrity faults to abort the TV reply;
                    // for soft/eviction/timeout faults, drop `ra` and repair seamlessly
                    // from `cursor` via validated single-range splice (matching initial play).
                    if ra
                        .last_fault()
                        .is_some_and(UpstreamFault::is_hard_integrity_fault)
                    {
                        let _ = tx.send(Err(err)).await;
                        return;
                    }
                    break;
                }
                None => break,
            }
        }
        drop(ra);
        if cursor > req_end {
            return;
        }
        if !sess_clone.lane.is_current_main(main_seq) {
            return;
        }
        let range = if bounded {
            ByteRange::Span(cursor, req_end)
        } else {
            ByteRange::From(cursor)
        };
        stream_upstream_into(
            &svc_clone,
            &sess_clone,
            range,
            req_end,
            total,
            Some(main_seq),
            &tx,
        )
        .await;
    });
    build_stream_response(
        session.content_type,
        rx_body,
        start,
        req_end,
        total,
        is_ranged,
    )
}

fn receiver_stream(
    rx: tokio::sync::mpsc::Receiver<Result<Bytes, std::io::Error>>,
) -> impl futures::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
}

fn private_status(status: StatusCode) -> Response {
    let mut resp = status.into_response();
    private_headers(resp.headers_mut());
    resp
}

fn range_header(range: ByteRange) -> Option<String> {
    match range {
        ByteRange::Full => None,
        ByteRange::From(a) => Some(format!("bytes={a}-")),
        ByteRange::Span(a, b) => Some(format!("bytes={a}-{b}")),
        ByteRange::Suffix(n) => Some(format!("bytes=-{n}")),
    }
}

fn total_from_content_range(value: Option<&reqwest::header::HeaderValue>) -> Option<u64> {
    value?
        .to_str()
        .ok()?
        .rsplit_once('/')?
        .1
        .trim()
        .parse()
        .ok()
}

fn sanitize_filename(filename: Option<&str>, fallback_url: &str) -> String {
    if let Some(raw) = filename
        .and_then(|f| f.rsplit(['/', '\\']).next())
        .filter(|s| !s.is_empty())
    {
        let clean: String = raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .take(120)
            .collect();
        if !clean.is_empty() && clean != "." && clean != ".." {
            return clean;
        }
    }
    // Never echo raw upstream URL path segments (which can contain opaque debrid tokens);
    // only preserve a recognized media extension on a neutral filename.
    let ext = fallback_url
        .split(['?', '#'])
        .next()
        .and_then(|p| p.rsplit('/').next())
        .and_then(|seg| {
            seg.rsplit_once('.')
                .map(|(_, ext)| ext.to_ascii_lowercase())
        });
    match ext.as_deref() {
        Some("mp4") => "stream.mp4".to_string(),
        Some("m4v") => "stream.m4v".to_string(),
        Some("webm") => "stream.webm".to_string(),
        Some("ts") => "stream.ts".to_string(),
        Some("m2ts") => "stream.m2ts".to_string(),
        _ => "stream.mkv".to_string(),
    }
}

fn content_type_for_name(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mkv" | "mka" | "mks") => "video/x-matroska",
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("ts" | "m2ts") => "video/mp2t",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    async fn start_range_fixture(
        payload: Arc<Vec<u8>>,
        mid_delay: Option<(usize, Duration)>,
    ) -> (String, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let app = Router::new().route(
            "/movie.mkv",
            get(move |headers: HeaderMap| {
                let data = payload.clone();
                let counter = hits_clone.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let total = data.len() as u64;
                    let (a, b, ranged) =
                        match parse_range(headers.get(header::RANGE).and_then(|v| v.to_str().ok()))
                        {
                            Ok(ByteRange::Span(a, b)) if a < total => (a, b.min(total - 1), true),
                            Ok(ByteRange::From(a)) if a < total => (a, total - 1, true),
                            _ => (0, total - 1, false),
                        };
                    if let Some((split_after, delay)) = mid_delay {
                        let (tx, rx) =
                            tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);
                        let slice_data = data.clone();
                        tokio::spawn(async move {
                            let start = a as usize;
                            let end = b as usize;
                            let first_end = (start + split_after).min(end + 1);
                            let _ = tx
                                .send(Ok(Bytes::copy_from_slice(&slice_data[start..first_end])))
                                .await;
                            if first_end <= end {
                                tokio::time::sleep(delay).await;
                                let _ = tx
                                    .send(Ok(Bytes::copy_from_slice(&slice_data[first_end..=end])))
                                    .await;
                            }
                        });
                        build_stream_response("application/octet-stream", rx, a, b, total, ranged)
                    } else {
                        let slice = Bytes::copy_from_slice(&data[a as usize..=b as usize]);
                        build_memory_response(
                            "application/octet-stream",
                            slice,
                            a,
                            b,
                            total,
                            ranged,
                        )
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/movie.mkv"), hits)
    }

    #[tokio::test]
    async fn cut_through_flushes_first_chunk_before_full_span_finishes() {
        let total_len = 6 * 1024 * 1024;
        let payload = Arc::new(
            (0..total_len)
                .map(|i| ((i * 29 + 7) & 0xFF) as u8)
                .collect::<Vec<u8>>(),
        );
        // Upstream sends first 64 KiB immediately, then stalls 1.5 s before sending the rest!
        let (upstream_url, _hits) = start_range_fixture(
            payload.clone(),
            Some((64 * 1024, Duration::from_millis(1500))),
        )
        .await;

        let svc = Arc::new(LanIgnitionService::with_enabled(true).unwrap());
        let path = svc
            .register_with_hint(
                upstream_url,
                Vec::new(),
                Some("Dune.2021.mkv"),
                Some(total_len as u64),
                true,
                IgnitionHint {
                    start_secs: Some(0.0),
                    skip_head_bytes: Some(HEAD_STRIPE0_LEN),
                    resume_byte_offset: None,
                },
            )
            .expect("lan ignition path");
        let token = path.split('/').nth(5).unwrap().to_string();
        let session = svc.get_session(&token).expect("session registered");
        let primary = session.get_primary().expect("primary span");

        let t0 = Instant::now();
        let resp = try_serve_from_span(&svc, &session, &primary, HEAD_STRIPE0_LEN, None, true)
            .await
            .expect("cut-through 206 headers before full 4.5 MiB completes");
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "HTTP 206 headers must arrive cut-through without waiting 1.5s for full span; took {:?}",
            t0.elapsed()
        );

        let body = axum::body::to_bytes(resp.into_body(), total_len)
            .await
            .unwrap();
        assert_eq!(&body[..], &payload[HEAD_STRIPE0_LEN as usize..]);
    }

    #[tokio::test]
    async fn prefetches_continuous_head_and_splices_seamlessly_without_lost_wakeups() {
        let total_len = 6 * 1024 * 1024;
        let payload = Arc::new(
            (0..total_len)
                .map(|i| ((i * 29 + 7) & 0xFF) as u8)
                .collect::<Vec<u8>>(),
        );
        let (upstream_url, hits) = start_range_fixture(payload.clone(), None).await;

        let svc = Arc::new(LanIgnitionService::with_enabled(true).unwrap());
        let path = svc
            .register(
                upstream_url,
                Vec::new(),
                Some("Dune.2021.mkv"),
                Some(total_len as u64),
                true,
            )
            .expect("lan ignition path");
        let token = path.split('/').nth(5).unwrap().to_string();
        let session = svc.get_session(&token).expect("session registered");
        let primary = session.get_primary().expect("primary span");

        // Wait until prefetch completes completely BEFORE subscribing (proves watch never loses wakeups).
        let mut rx = primary.progress_tx.subscribe();
        rx.wait_for(|p| p.done).await.unwrap();
        let hits_after_prefetch = hits.load(Ordering::SeqCst);
        assert_eq!(
            hits_after_prefetch, 1,
            "single continuous 0..4.5 MiB prefetch fetch"
        );

        // Bounded head probe served from RAM with zero extra upstream hits.
        let resp = try_serve_from_span(
            &svc,
            &session,
            &primary,
            0,
            Some(HEAD_STRIPE0_LEN - 1),
            true,
        )
        .await
        .expect("head served from RAM");
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "video/x-matroska"
        );
        let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(&body[..], &payload[..HEAD_STRIPE0_LEN as usize]);
        assert_eq!(hits.load(Ordering::SeqCst), hits_after_prefetch);

        // Unbounded read from 64 KiB across the 4.5 MiB cached boundary splices seamlessly to EOF!
        let start = 64 * 1024usize;
        let resp2 = try_serve_from_span(&svc, &session, &primary, start as u64, None, true)
            .await
            .expect("spliced stream");
        let body2 = axum::body::to_bytes(resp2.into_body(), total_len)
            .await
            .unwrap();
        assert_eq!(&body2[..], &payload[start..]);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            hits_after_prefetch + 1,
            "only 1 upstream splice past 4.5 MiB"
        );
    }

    #[tokio::test]
    async fn resume_byte_offset_prefetches_target_cluster_directly_and_cold_resume_cancels_cleanly()
    {
        let total_len = 8 * 1024 * 1024;
        let payload = Arc::new(
            (0..total_len)
                .map(|i| ((i * 13 + 3) & 0xFF) as u8)
                .collect::<Vec<u8>>(),
        );
        let (upstream_url, hits) = start_range_fixture(payload.clone(), None).await;

        let svc = Arc::new(LanIgnitionService::with_enabled(true).unwrap());
        let resume_at = 5 * 1024 * 1024usize;
        let path = svc
            .register_with_hint(
                upstream_url,
                Vec::new(),
                Some("Resume.mkv"),
                Some(total_len as u64),
                true,
                IgnitionHint {
                    start_secs: Some(1800.0),
                    skip_head_bytes: Some(HEAD_STRIPE0_LEN),
                    resume_byte_offset: Some(resume_at as u64),
                },
            )
            .unwrap();
        let token = path.split('/').nth(5).unwrap().to_string();
        let session = svc.get_session(&token).unwrap();
        let primary = session.get_primary().unwrap();
        assert_eq!(primary.start_offset, resume_at as u64);

        let resp = try_serve_from_span(&svc, &session, &primary, resume_at as u64, None, true)
            .await
            .expect("resume cluster served directly from target span");
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        let got = axum::body::to_bytes(resp.into_body(), total_len)
            .await
            .unwrap();
        assert_eq!(&got[..], &payload[resume_at..]);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "single upstream fetch at resume cluster with zero wasted head0"
        );
    }

    async fn assert_cues_prefetched(resume: bool) {
        let total = 6 * 1024 * 1024;
        let mut data = vec![0u8; total];
        let cue_at = total - 4096;
        if !resume {
            // EBML, Segment with unknown size, SeekHead with a segment-relative Cues entry.
            let mut head = b"\x1A\x45\xDF\xA3\x8B\x42\x82\x88matroska\x18\x53\x80\x67\xFF".to_vec();
            let relative = (cue_at - head.len()) as u32;
            head.extend_from_slice(
                b"\x11\x4D\x9B\x74\x91\x4D\xBB\x8E\x53\xAB\x84\x1C\x53\xBB\x6B\x53\xAC\x84",
            );
            head.extend_from_slice(&relative.to_be_bytes());
            head.extend_from_slice(b"\x15\x49\xA9\x66\x80\x16\x54\xAE\x6B\x80\x1F\x43\xB6\x75\xFF");
            data[..head.len()].copy_from_slice(&head);
            data[cue_at..cue_at + 5].copy_from_slice(b"\x1C\x53\xBB\x6B\x80");
            assert_eq!(
                locate_mkv_cues_offset(&data[..HEAD_STRIPE0_LEN as usize], total as u64),
                Some(cue_at as u64)
            );
        }
        let (url, hits) = start_range_fixture(Arc::new(data), None).await;
        let svc = Arc::new(LanIgnitionService::with_enabled(true).unwrap());
        let path = svc
            .register_with_hint(
                url,
                vec![],
                Some("movie.mkv"),
                Some(total as u64),
                true,
                IgnitionHint {
                    start_secs: resume.then_some(1800.0),
                    ..Default::default()
                },
            )
            .unwrap();
        let session = svc.get_session(path.split('/').nth(5).unwrap()).unwrap();
        let primary = session.get_primary().unwrap();
        let mut rx = primary.progress_tx.subscribe();
        tokio::time::timeout(Duration::from_secs(3), rx.wait_for(|p| p.done))
            .await
            .unwrap()
            .unwrap();
        assert!(!primary.progress().failed);
        assert!(primary.progress().bytes_ready >= HEAD_STRIPE0_LEN);
        let cues = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(s) = session.get_cues() {
                    break s;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let mut rx = cues.progress_tx.subscribe();
        tokio::time::timeout(Duration::from_secs(3), rx.wait_for(|p| p.done))
            .await
            .unwrap()
            .unwrap();
        let snap = cues.progress();
        assert_eq!(
            snap.bytes_ready,
            cues.max_len,
            "failed={}, origin requests={}",
            snap.failed,
            hits.load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn cancelling_the_head_keeps_resume_cues_alive_until_eviction() {
        let total = 6 * 1024 * 1024;
        let (url, hits) = start_range_fixture(
            Arc::new(vec![0u8; total]),
            Some((512, Duration::from_secs(60))),
        )
        .await;
        let svc = Arc::new(LanIgnitionService::with_enabled(true).unwrap());
        let path = svc
            .register_with_hint(
                url,
                vec![],
                Some("resume.mkv"),
                Some(total as u64),
                true,
                IgnitionHint {
                    start_secs: Some(1800.0),
                    ..Default::default()
                },
            )
            .unwrap();
        let session = svc.get_session(path.split('/').nth(5).unwrap()).unwrap();
        let cues = session.get_cues().unwrap();
        // No await since registration. The primary worker has not subscribed yet.
        session.cancel_primary_prefetch();
        let mut progress = cues.progress_tx.subscribe();
        tokio::time::timeout(
            Duration::from_secs(3),
            progress.wait_for(|p| p.bytes_ready >= 512),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(!cues.progress().done);
        assert_eq!(cues.cancel_tx.receiver_count(), 1);

        // Drop a pending body read immediately, without waiting for its timeout.
        session.cancel_all();
        tokio::time::timeout(Duration::from_secs(1), cues.cancel_tx.closed())
            .await
            .unwrap();
        assert!(cues.progress().failed);
        assert_eq!(cues.progress().bytes_ready, 0);
        assert!(!session.replace_cues(ProgressiveSpan::new(100, 10, None)));
        assert!(session.get_cues().is_none());
    }

    #[tokio::test]
    async fn cold_resume_fetches_speculative_tail() {
        assert_cues_prefetched(true).await;
    }

    #[tokio::test]
    async fn fresh_start_fetches_known_cues() {
        assert_cues_prefetched(false).await;
    }
}
