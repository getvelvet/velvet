//! Opt-in Brain LAN read-ahead. `buffer` reads ahead on the ordinary sequential
//! response only. The separate `auto` and `on` modes can dispatch parallel ranges.
//!
//! Unifies with [`crate::lan_ignition`] to eliminate mid-movie `STATE_BUFFERING` stalls on
//! memory-constrained 32-bit TVs (e.g. 40 MiB ExoPlayer heap cap) when sustained VBR bursts
//! (63–100+ Mbps) exceed single-socket WAN throughput from a debrid CDN:
//!
//! - **Zero play-start regression:** Play-start remains on `lan_ignition`'s cut-through
//!   `ProgressiveSpan` with zero added DNS lookups; parallel read-ahead arms *after* first-byte
//!   delivery and fences the exact span boundary `[span_end, ...)` with disjoint intervals.
//! - **True multi-socket WAN fan-out:** Parallel workers use dedicated SSRF-guarded HTTP/1.1
//!   clients (`http1_only`, `PublicOnlyResolver`, `Policy::none()` on pinned URLs) so concurrent
//!   `Range` requests open distinct TCP pipes instead of collapsing onto a single HTTP/2 socket.
//! - **Bounded zero-copy sliding-window ring:** Strict per-stream and process-wide RAM caps
//!   enforced via pre-fetch `Arc<MemoryPermit>` reservations attached directly to emitted
//!   `Bytes::from_owner` chunks, with guaranteed per-stream frontier headroom so speculative
//!   workers can never deadlock or starve any playback cursor.
//! - **Debrid safety & opt-in defaults:** Defaults to `ReadAheadMode::Off` (explicit opt-in
//!   via `[playback.readahead]` in `velvet.toml` or `VELVET_LAN_READAHEAD=buffer|auto|on`), strictly
//!   gated by `direct_lan_peer`, per-provider concurrency caps, `429`/`Retry-After` circuit
//!   breaking, and atomic `206`/`Content-Range`/validator verification.

mod clock;
pub mod controller;
pub mod ring;
mod sequential;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use futures::Stream;
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

use crate::watch::proxy::{Upstream, validate_upstream};

use self::ring::{Generation, MemoryBudget, StreamBudget};

/// How the Brain reads ahead for eligible direct-LAN streams.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadAheadMode {
    /// Disabled (default): existing `lan_ignition` head/Cues prefetch + single-stream splice.
    #[default]
    Off,
    /// Maintain a time-sized reserve on the existing sequential response. No range workers.
    Buffer,
    /// Starts with one buffered worker and scales up to parallel workers when high bitrate or
    /// frontier starvation is detected.
    Auto,
    /// Arms adaptive parallel workers immediately after first-byte play-start delivery.
    On,
}

impl ReadAheadMode {
    /// Strictly parses `VELVET_LAN_READAHEAD`. Unrecognized values return `None` (never
    /// silently enabling parallelism on typos).
    pub fn parse_strict(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" | "no" => Some(Self::Off),
            "buffer" => Some(Self::Buffer),
            "auto" => Some(Self::Auto),
            "on" | "1" | "true" | "yes" => Some(Self::On),
            _ => None,
        }
    }
}

/// Where the effective read-ahead mode came from (for `doctor --json` and diagnostics).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadAheadConfigSource {
    #[default]
    Default,
    Config,
    Env,
    DisabledByIgnition,
}

/// Configuration for `[playback.readahead]` in `velvet.toml` and `VELVET_LAN_READAHEAD`.
///
/// `[AUTORESEARCH OPPORTUNITY]`: `chunk_kib`, `max_workers`, `max_stream_mib`,
/// `hedge_delay_ms`, and `auto_bitrate_mbps` are primary sweep knobs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadAheadConfig {
    pub mode: ReadAheadMode,
    pub source: ReadAheadConfigSource,
    /// Upper bound on concurrent HTTP Range workers per stream (clamped `1..=8`).
    pub max_workers: usize,
    /// Chunk slot size in KiB (clamped `64..=4096`; default `1024` = 1 MiB).
    pub chunk_kib: usize,
    /// Maximum RAM ring budget per playback lane in MiB (clamped `8..=256`; default `64`).
    pub max_stream_mib: usize,
    /// Process-wide RAM cap across all active read-ahead streams in MiB (clamped `max_stream_mib..=1024`; default `192`).
    pub max_total_mib: usize,
    /// Maximum concurrent LAN streams allowed to use read-ahead simultaneously (clamped `1..=8`; default `2`).
    pub max_streams: usize,
    /// Bitrate threshold (Mbps) that triggers parallel ramp in `auto` mode (default `25`).
    pub auto_bitrate_mbps: u32,
    /// File-size prior (GiB) that qualifies a stream for parallel ramp in `auto` mode (default `12`).
    pub auto_min_size_gib: u32,
    /// Stop issuing new prefetch chunks after this many seconds with no client reads (default `5`).
    pub pause_after_secs: u64,
    /// Evict idle ring buffers after this many seconds with no client reads (default `60`).
    pub evict_after_secs: u64,
    /// Base stalled-frontier hedge delay in milliseconds (clamped `50..=10_000`; default `1200`).
    pub hedge_delay_ms: u64,
    /// Optional per-provider concurrency overrides from `[debrid.<provider>] readahead_workers`.
    #[serde(default)]
    pub provider_max_workers: HashMap<String, usize>,
}

impl Default for ReadAheadConfig {
    fn default() -> Self {
        Self {
            mode: ReadAheadMode::Off,
            source: ReadAheadConfigSource::Default,
            max_workers: 4,
            chunk_kib: 1024,
            max_stream_mib: 64,
            max_total_mib: 192,
            max_streams: 2,
            auto_bitrate_mbps: 25,
            auto_min_size_gib: 12,
            pause_after_secs: 5,
            // Strictly > ExoPlayer's active buffer hysteresis (MAX_BUFFER_MS - MIN_BUFFER_MS = 35 s)
            // so healthy playing TVs on <=10 Mbps streams are never evicted while draining RAM buffer.
            evict_after_secs: 60,
            hedge_delay_ms: 1200,
            provider_max_workers: HashMap::new(),
        }
    }
}

impl ReadAheadConfig {
    /// Clamps every field into safe runtime bounds.
    pub fn normalized(mut self) -> Self {
        self.max_workers = self.max_workers.clamp(1, 8);
        self.chunk_kib = self.chunk_kib.clamp(64, 4096);
        self.max_stream_mib = self.max_stream_mib.clamp(8, 256);
        self.max_total_mib = self.max_total_mib.clamp(self.max_stream_mib, 1024);
        self.max_streams = self.max_streams.clamp(1, 8);
        self.auto_bitrate_mbps = self.auto_bitrate_mbps.clamp(5, 200);
        self.auto_min_size_gib = self.auto_min_size_gib.clamp(1, 100);
        self.pause_after_secs = self.pause_after_secs.clamp(2, 60);
        self.evict_after_secs = self.evict_after_secs.clamp(5, 300);
        self.hedge_delay_ms = self.hedge_delay_ms.clamp(50, 10_000);
        for v in self.provider_max_workers.values_mut() {
            *v = (*v).clamp(1, self.max_workers);
        }
        self
    }

    pub fn chunk_bytes(&self) -> u64 {
        (self.chunk_kib as u64) * 1024
    }

    pub fn max_stream_bytes(&self) -> u64 {
        (self.max_stream_mib as u64) * 1024 * 1024
    }

    pub fn max_total_bytes(&self) -> u64 {
        (self.max_total_mib as u64) * 1024 * 1024
    }

    /// Effective per-stream worker ceiling for `provider`, combining `[playback.readahead] max_workers`,
    /// optional `[debrid.<provider>] readahead_workers`, and conservative built-in provider defaults.
    pub fn effective_workers_for_provider(&self, provider: Option<&str>) -> usize {
        let Some(raw) = provider.map(str::trim).filter(|s| !s.is_empty()) else {
            // Unknown, custom, or ticketed addon links stay at 1 worker (buffered sequential
            // read-ahead, zero multi-socket fan-out).
            return 1;
        };
        let key = raw.to_ascii_lowercase();
        if let Some(&override_cap) = self.provider_max_workers.get(&key) {
            return override_cap.clamp(1, self.max_workers);
        }
        let default_cap = match key.as_str() {
            "torbox" => 4,
            "realdebrid" | "premiumize" | "alldebrid" => 2,
            _ => 1,
        };
        default_cap.min(self.max_workers).max(1)
    }
}

/// Type-enforced validated upstream URL: only constructible via [`validate_upstream`].
/// Its `Debug` implementation redacts the URL so debrid tokens never enter logs or errors.
#[derive(Clone)]
pub struct ValidatedUpstream(reqwest::Url);

impl ValidatedUpstream {
    pub async fn validate(raw: &str, allow_private: bool) -> Result<Self, UpstreamFault> {
        validate_upstream(raw, allow_private)
            .await
            .map(Self)
            .map_err(|err| match err {
                crate::watch::proxy::UpstreamRefused::Unresolved => UpstreamFault::Dns,
                _ => UpstreamFault::Refused,
            })
    }

    pub(crate) fn url(&self) -> &reqwest::Url {
        &self.0
    }
}

impl fmt::Debug for ValidatedUpstream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ValidatedUpstream(<redacted>)")
    }
}

fn url_origin(raw: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(raw).ok()?;
    let origin = parsed.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

fn is_sensitive_auth_header(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "authorization" | "cookie" | "proxy-authorization" | "www-authenticate"
    )
}

#[derive(Clone)]
pub struct PinnedTarget {
    pub url: ValidatedUpstream,
    pub epoch: u64,
    pub cross_origin: bool,
}

/// Redacted upstream descriptor shared across a session's workers.
/// Never derives `Debug` so URLs and auth headers cannot leak into traces.
pub struct UpstreamSpec {
    original_url: String,
    original_origin: Option<String>,
    pinned_url: Mutex<Option<PinnedTarget>>,
    pin_epoch: AtomicU64,
    headers: Vec<(String, String)>,
    allow_private: bool,
    provider: Option<String>,
}

impl UpstreamSpec {
    pub fn new(
        original_url: String,
        headers: Vec<(String, String)>,
        allow_private: bool,
        provider: Option<String>,
    ) -> Self {
        let original_origin = url_origin(&original_url);
        Self {
            original_url,
            original_origin,
            pinned_url: Mutex::new(None),
            pin_epoch: AtomicU64::new(0),
            headers,
            allow_private,
            provider,
        }
    }

    pub fn original_url(&self) -> &str {
        &self.original_url
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    pub fn allow_private(&self) -> bool {
        self.allow_private
    }

    pub fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
    }

    pub fn pinned(&self) -> Option<PinnedTarget> {
        self.pinned_url.lock().expect("pinned url lock").clone()
    }

    pub fn current_pin_epoch(&self) -> u64 {
        self.pin_epoch.load(Ordering::Acquire)
    }

    /// Pins a validated final URL. Never pins across origins when non-standard custom headers
    /// are present (preventing cross-host credential leakage on CDN redirects).
    pub fn set_pinned(&self, url: ValidatedUpstream) {
        let final_origin = url_origin(url.url().as_str());
        let cross_origin = match (&self.original_origin, &final_origin) {
            (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
            _ => true,
        };
        if cross_origin
            && self
                .headers
                .iter()
                .any(|(k, _)| !is_sensitive_auth_header(k))
        {
            // Refuse cross-origin pinning when arbitrary custom headers exist so we never
            // forward host-A headers directly to host-B.
            return;
        }
        let mut guard = self.pinned_url.lock().expect("pinned url lock");
        let epoch = self.pin_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        *guard = Some(PinnedTarget {
            url,
            epoch,
            cross_origin,
        });
    }

    /// Clears the pinned URL only if its epoch still matches `expected_epoch`.
    /// Returns `true` if this call actually cleared the pin (used to prevent concurrent 403s
    /// from defeating the single original-URL recovery attempt).
    pub fn clear_pinned_if_epoch(&self, expected_epoch: u64) -> bool {
        let mut guard = self.pinned_url.lock().expect("pinned url lock");
        if guard.as_ref().is_some_and(|p| p.epoch == expected_epoch) {
            *guard = None;
            self.pin_epoch.fetch_add(1, Ordering::AcqRel);
            true
        } else {
            false
        }
    }
}

impl fmt::Debug for UpstreamSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpstreamSpec")
            .field("url", &"<redacted>")
            .field("headers_count", &self.headers.len())
            .field("allow_private", &self.allow_private)
            .field("provider", &self.provider)
            .finish()
    }
}

/// Closed, secret-free error enum for upstream range fetches.
/// Never formats or retains `reqwest::Error` (which embeds URLs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamFault {
    Refused,
    Dns,
    Timeout,
    Connect,
    RateLimited { retry_after_secs: Option<u64> },
    ServiceUnavailable { retry_after_secs: Option<u64> },
    UpstreamGone(u16),
    RedirectRefused,
    RangeNotSatisfiable,
    NonPartialResponse,
    InvalidContentRange,
    TotalMismatch,
    ValidatorMismatch,
    TruncatedBody,
    OversizedBody,
    ProtocolViolation,
    BodyIo,
    UnexpectedStatus(u16),
    Cancelled,
}

impl UpstreamFault {
    /// True when the upstream file itself changed size, returned an invalid range offset, or
    /// mismatched strong validators — we must abort the downstream response rather than
    /// stitching bytes from two representations.
    pub fn is_hard_integrity_fault(self) -> bool {
        matches!(
            self,
            Self::TotalMismatch | Self::InvalidContentRange | Self::ValidatorMismatch
        )
    }

    /// True when the upstream link expired/revoked (`401`/`403`/`404`/`410`).
    pub fn is_gone(self) -> bool {
        matches!(self, Self::UpstreamGone(_))
    }
}

/// Why a session downgraded from parallel read-ahead to single-stream passthrough.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackReason {
    Disabled,
    BudgetExhausted,
    MaxStreamsReached,
    Superseded,
    RangeUnsupported,
    ValidatorMismatch,
    RateLimitCircuitOpen,
    RedirectRefused,
    ProtocolViolation,
    ScrubStorm,
    UpstreamGone,
    RetryBudgetExhausted,
    Shutdown,
}

/// Strictly parsed RFC 9110 `Content-Range: bytes <start>-<end>/<total>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedContentRange {
    pub start: u64,
    pub end: u64,
    pub total: u64,
}

impl ParsedContentRange {
    pub fn len(self) -> u64 {
        self.end - self.start + 1
    }

    pub fn is_empty(self) -> bool {
        false
    }
}

/// Parses `Content-Range: bytes <start>-<end>/<total>`.
/// Rejects `bytes */N`, `bytes a-b/*`, `end < start`, `end >= total`, or malformed tokens.
pub fn parse_content_range_strict(value: Option<&HeaderValue>) -> Option<ParsedContentRange> {
    let raw = value?.to_str().ok()?.trim();
    let rest = raw.strip_prefix("bytes ")?.trim();
    let (span, total_str) = rest.split_once('/')?;
    let total: u64 = total_str.trim().parse().ok()?;
    if total == 0 {
        return None;
    }
    let (start_str, end_str) = span.trim().split_once('-')?;
    let start: u64 = start_str.trim().parse().ok()?;
    let end: u64 = end_str.trim().parse().ok()?;
    if end < start || end >= total {
        return None;
    }
    Some(ParsedContentRange { start, end, total })
}

/// Parses `Retry-After` integer seconds or RFC 2822 HTTP-date, clamped to `1..=120s`.
pub fn parse_retry_after(value: Option<&HeaderValue>) -> Option<Duration> {
    let raw = value?.to_str().ok()?.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs.clamp(1, 120)));
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(raw) {
        let delta = dt.signed_duration_since(chrono::Utc::now()).num_seconds();
        if delta > 0 {
            return Some(Duration::from_secs((delta as u64).clamp(1, 120)));
        }
        return Some(Duration::from_secs(1));
    }
    None
}

/// Extracts a strong ETag (rejecting weak `W/` validators).
pub fn strong_etag(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::ETAG)?.to_str().ok()?.trim();
    if raw.is_empty() || raw.starts_with("W/") || raw.starts_with("w/") {
        return None;
    }
    Some(raw.to_string())
}

pub fn last_modified(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::LAST_MODIFIED)?
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Captured representation baseline for verifying that parallel `206` chunks and splices
/// belong to the exact same upstream file.
#[derive(Debug, Clone, Default)]
pub struct EntityBaseline {
    pub total_size: Option<u64>,
    pub strong_etag: Option<String>,
    pub last_modified: Option<String>,
}

impl EntityBaseline {
    pub fn record_from_headers(&mut self, total: u64, headers: &HeaderMap) {
        if self.total_size.is_none() && total > 0 {
            self.total_size = Some(total);
        }
        if self.strong_etag.is_none() {
            self.strong_etag = strong_etag(headers);
        }
        if self.last_modified.is_none() {
            self.last_modified = last_modified(headers);
        }
    }

    /// Validates a `206` response against the baseline, requested `[req_start, req_end]`, and
    /// optional already-advertised `expected_total`.
    pub fn verify_partial(
        &self,
        headers: &HeaderMap,
        req_start: u64,
        req_end: u64,
        expected_total: Option<u64>,
    ) -> Result<ParsedContentRange, UpstreamFault> {
        if let Some(enc) = headers
            .get(header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
        {
            let trimmed = enc.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("identity") {
                return Err(UpstreamFault::ProtocolViolation);
            }
        }
        if let Some(ct) = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            && ct.trim().to_ascii_lowercase().starts_with("multipart/")
        {
            return Err(UpstreamFault::ProtocolViolation);
        }

        let cr = parse_content_range_strict(headers.get(header::CONTENT_RANGE))
            .ok_or(UpstreamFault::InvalidContentRange)?;

        if let Some(base_total) = self.total_size
            && cr.total != base_total
        {
            return Err(UpstreamFault::TotalMismatch);
        }
        if let Some(exp_total) = expected_total
            && cr.total != exp_total
        {
            return Err(UpstreamFault::TotalMismatch);
        }

        let expected_end = req_end.min(cr.total - 1);
        if cr.start != req_start || cr.end != expected_end {
            return Err(UpstreamFault::InvalidContentRange);
        }

        if let Some(cl_hdr) = headers.get(header::CONTENT_LENGTH) {
            let cl: u64 = cl_hdr
                .to_str()
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .ok_or(UpstreamFault::ProtocolViolation)?;
            if cl != cr.len() {
                return Err(UpstreamFault::InvalidContentRange);
            }
        }

        if let (Some(base_etag), Some(got_etag)) = (&self.strong_etag, strong_etag(headers))
            && base_etag != &got_etag
        {
            return Err(UpstreamFault::ValidatorMismatch);
        }
        if let (Some(base_lm), Some(got_lm)) = (&self.last_modified, last_modified(headers))
            && base_lm != &got_lm
        {
            return Err(UpstreamFault::ValidatorMismatch);
        }

        Ok(cr)
    }

    /// Atomically verifies `headers` against any established baseline AND records newly learned
    /// validators if valid. Prevents TOCTOU races where two concurrent first responses with
    /// conflicting ETags could both pass!
    pub fn verify_and_record_partial(
        &mut self,
        headers: &HeaderMap,
        req_start: u64,
        req_end: u64,
        expected_total: Option<u64>,
    ) -> Result<ParsedContentRange, UpstreamFault> {
        let cr = self.verify_partial(headers, req_start, req_end, expected_total)?;
        self.record_from_headers(cr.total, headers);
        Ok(cr)
    }
}

/// Boxed async byte chunk stream returned by a [`RangeTransport`].
pub type RangeByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, UpstreamFault>> + Send>>;

/// Validated response envelope returned by [`RangeTransport::fetch_range`].
pub struct RangeResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub final_url: Option<String>,
    pub body: RangeByteStream,
}

/// Abstraction over the HTTP Range fetch edge.
/// Production uses [`ReqwestRangeTransport`] (built on `Upstream`'s SSRF-guarded HTTP/1.1
/// multi-socket clients); tests may supply custom transports.
pub trait RangeTransport: Send + Sync + 'static {
    fn fetch_range<'a>(
        &'a self,
        spec: &'a UpstreamSpec,
        start: u64,
        end: u64,
        pinned: Option<PinnedTarget>,
        header_timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<RangeResponse, UpstreamFault>> + Send + 'a>>;
}

/// Production transport backed by `watch::proxy::Upstream`'s SSRF-guarded clients.
///
/// Uses `http1_only` + `Policy::none()` for pinned URLs so parallel workers open distinct TCP
/// connections instead of multiplexing onto a single HTTP/2 socket, never follow unexpected
/// redirects, and strip auth headers if a pin ever crossed origins.
pub struct ReqwestRangeTransport {
    upstream: Arc<Upstream>,
}

impl ReqwestRangeTransport {
    pub fn new(upstream: Arc<Upstream>) -> Self {
        Self { upstream }
    }
}

impl RangeTransport for ReqwestRangeTransport {
    fn fetch_range<'a>(
        &'a self,
        spec: &'a UpstreamSpec,
        start: u64,
        end: u64,
        pinned: Option<PinnedTarget>,
        header_timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<RangeResponse, UpstreamFault>> + Send + 'a>> {
        Box::pin(async move {
            let (validated, no_redirect, strip_auth) = if let Some(target) = pinned {
                (target.url, true, target.cross_origin)
            } else {
                let v =
                    ValidatedUpstream::validate(spec.original_url(), spec.allow_private()).await?;
                (v, false, false)
            };

            let client = if no_redirect {
                self.upstream
                    .parallel_http1_no_redirect(spec.allow_private())
            } else {
                self.upstream.parallel_http1_client(spec.allow_private())
            };

            let mut req = client.get(validated.url().clone());
            for (k, v) in spec.headers() {
                if strip_auth && is_sensitive_auth_header(k) {
                    continue;
                }
                req = req.header(k.as_str(), v.as_str());
            }
            req = req.header(header::RANGE, format!("bytes={start}-{end}"));
            req = req.header(header::ACCEPT_ENCODING, "identity");

            let resp = match tokio::time::timeout(header_timeout, req.send()).await {
                Ok(Ok(r)) => r,
                Ok(Err(err)) => {
                    if err.is_timeout() {
                        return Err(UpstreamFault::Timeout);
                    }
                    if err.is_redirect() {
                        return Err(UpstreamFault::RedirectRefused);
                    }
                    if err.is_connect() {
                        return Err(UpstreamFault::Connect);
                    }
                    return Err(UpstreamFault::BodyIo);
                }
                Err(_) => return Err(UpstreamFault::Timeout),
            };

            let status =
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let headers = resp.headers().clone();
            let final_url = Some(resp.url().as_str().to_string());

            if status.is_redirection() {
                return Err(UpstreamFault::RedirectRefused);
            }
            if status == StatusCode::TOO_MANY_REQUESTS {
                let retry_after_secs =
                    parse_retry_after(headers.get(header::RETRY_AFTER)).map(|d| d.as_secs());
                return Err(UpstreamFault::RateLimited { retry_after_secs });
            }
            if status == StatusCode::SERVICE_UNAVAILABLE {
                let retry_after_secs =
                    parse_retry_after(headers.get(header::RETRY_AFTER)).map(|d| d.as_secs());
                return Err(UpstreamFault::ServiceUnavailable { retry_after_secs });
            }
            if matches!(
                status,
                StatusCode::UNAUTHORIZED
                    | StatusCode::FORBIDDEN
                    | StatusCode::NOT_FOUND
                    | StatusCode::GONE
            ) {
                return Err(UpstreamFault::UpstreamGone(status.as_u16()));
            }
            if status == StatusCode::RANGE_NOT_SATISFIABLE {
                return Err(UpstreamFault::RangeNotSatisfiable);
            }
            if status == StatusCode::OK {
                // Drop `resp` immediately without reading the body so the connection closes
                // rather than draining an entire multi-GB file!
                drop(resp);
                return Err(UpstreamFault::NonPartialResponse);
            }
            if status != StatusCode::PARTIAL_CONTENT {
                return Err(UpstreamFault::UnexpectedStatus(status.as_u16()));
            }

            Ok(RangeResponse {
                status,
                headers,
                final_url,
                body: response_body(resp),
            })
        })
    }
}

pub(crate) fn response_body(resp: reqwest::Response) -> RangeByteStream {
    Box::pin(futures::stream::unfold(resp, |mut resp| async move {
        match resp.chunk().await {
            Ok(Some(chunk)) => Some((Ok(chunk), resp)),
            Ok(None) => None,
            Err(err) => {
                let fault = if err.is_timeout() {
                    UpstreamFault::Timeout
                } else {
                    UpstreamFault::BodyIo
                };
                Some((Err(fault), resp))
            }
        }
    }))
}

/// Per-provider concurrency limiter and 429 circuit breaker shared across the whole brain.
///
/// Reserves 1 permit for frontier workers when `max_concurrency > 1` so speculative workers
/// on one stream can never starve the playback frontier of another stream.
pub struct ProviderLimiter {
    pub provider: String,
    pub max_concurrency: usize,
    active_lanes: AtomicUsize,
    sem: Arc<Semaphore>,
    state: Mutex<ProviderBreakerState>,
}

struct ProviderBreakerState {
    /// Hard Retry-After pause deadline enforced across ALL workers/reconnects for this provider.
    retry_after_until: Option<Instant>,
    /// Cooldown during which speculative parallelism stays clamped to 1 worker.
    parallel_cooldown_until: Option<Instant>,
    recent_429s: VecDeque<Instant>,
    last_429_at: Option<Instant>,
    disabled_until: Option<Instant>,
}

const PROVIDER_429_WINDOW: Duration = Duration::from_secs(10 * 60);
const PROVIDER_429_MERGE_WINDOW: Duration = Duration::from_secs(1);
const PROVIDER_DISABLE_DURATION: Duration = Duration::from_secs(60 * 60);

impl ProviderLimiter {
    fn new(provider: String, max_concurrency: usize) -> Self {
        let cap = max_concurrency.max(1);
        Self {
            provider,
            max_concurrency: cap,
            active_lanes: AtomicUsize::new(0),
            sem: Arc::new(Semaphore::new(cap)),
            state: Mutex::new(ProviderBreakerState {
                retry_after_until: None,
                parallel_cooldown_until: None,
                recent_429s: VecDeque::new(),
                last_429_at: None,
                disabled_until: None,
            }),
        }
    }

    pub(super) fn acquire_active_lane(&self) {
        self.active_lanes.fetch_add(1, Ordering::AcqRel);
    }

    pub(super) fn release_active_lane(&self) {
        let mut cur = self.active_lanes.load(Ordering::Acquire);
        loop {
            let next = cur.saturating_sub(1);
            match self.active_lanes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    fn active_lane_count(&self) -> usize {
        self.active_lanes.load(Ordering::Acquire).max(1)
    }

    fn worker_share(&self) -> usize {
        self.max_concurrency.div_ceil(self.active_lane_count())
    }

    pub fn parallel_allowed_now(&self, now: Instant) -> bool {
        let g = self.state.lock().expect("provider limiter lock");
        if g.disabled_until.is_some_and(|until| now < until) {
            return false;
        }
        if g.parallel_cooldown_until.is_some_and(|until| now < until) {
            return false;
        }
        true
    }

    /// Remaining global `Retry-After` wait before any request may be dispatched to this provider.
    pub fn retry_after_remaining(&self, now: Instant) -> Option<Duration> {
        let g = self.state.lock().expect("provider limiter lock");
        g.retry_after_until?
            .checked_duration_since(now)
            .filter(|wait| !wait.is_zero())
    }

    /// Remaining global `Retry-After` wait evaluated against the read-ahead clock.
    pub fn retry_after_remaining_now(&self) -> Option<Duration> {
        self.retry_after_remaining(clock::now())
    }

    /// Records a `429` for this provider, coalescing simultaneous burst responses within 1 s
    /// into a single rate-limit event so 4 parallel workers hitting one throttle don't
    /// falsely trigger the 3-in-10-min 1-hour ban.
    ///
    /// Returns `(retry_wait, is_new_event)`.
    pub fn record_rate_limit(
        &self,
        retry_after: Option<Duration>,
        now: Instant,
    ) -> (Duration, bool) {
        let mut g = self.state.lock().expect("provider limiter lock");
        let base_wait = retry_after.unwrap_or(Duration::from_secs(2));
        let deadline = now + base_wait;
        g.retry_after_until = Some(match g.retry_after_until {
            Some(prev) => prev.max(deadline),
            None => deadline,
        });
        let parallel_cooldown = base_wait.max(Duration::from_secs(5 * 60));
        let parallel_deadline = now + parallel_cooldown;
        g.parallel_cooldown_until = Some(match g.parallel_cooldown_until {
            Some(prev) => prev.max(parallel_deadline),
            None => parallel_deadline,
        });

        let is_new_event = g
            .last_429_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= PROVIDER_429_MERGE_WINDOW);
        if is_new_event {
            g.last_429_at = Some(now);
            while let Some(&front) = g.recent_429s.front() {
                if now.saturating_duration_since(front) > PROVIDER_429_WINDOW {
                    g.recent_429s.pop_front();
                } else {
                    break;
                }
            }
            g.recent_429s.push_back(now);
            if g.recent_429s.len() >= 3 {
                g.disabled_until = Some(now + PROVIDER_DISABLE_DURATION);
            }
        }
        (base_wait, is_new_event)
    }

    /// Acquires a concurrency permit. When multiple streams share this provider
    /// (`multi_stream == true`) and `max_concurrency > 1`, speculative workers leave 1 permit
    /// immediately available for another stream's frontier; a single active stream uses 100% of
    /// its `max_concurrency`.
    pub async fn acquire_permit(
        &self,
        is_frontier: bool,
        multi_stream: bool,
    ) -> Option<OwnedSemaphorePermit> {
        if !is_frontier
            && multi_stream
            && self.max_concurrency > 1
            && self.sem.available_permits() <= 1
        {
            return None;
        }
        self.sem.clone().acquire_owned().await.ok()
    }
}

/// Process-wide atomic telemetry counters for diagnostics and autoresearch.
/// Strictly allowlisted: never stores URLs, tokens, or upstream hostnames.
#[derive(Default)]
pub struct ReadAheadMetrics {
    pub active_streams: AtomicUsize,
    pub active_workers: AtomicUsize,
    pub peak_workers: AtomicUsize,
    pub sessions_armed: AtomicU64,
    pub cache_hits: AtomicU64,
    pub cache_misses: AtomicU64,
    pub origin_bytes: AtomicU64,
    pub delivered_bytes: AtomicU64,
    pub discarded_bytes: AtomicU64,
    pub buffered_bytes_ahead: AtomicU64,
    pub reserve_target_bytes: AtomicU64,
    pub reanchors: AtomicU64,
    pub probe_bypasses: AtomicU64,
    pub retries: AtomicU64,
    pub hedges: AtomicU64,
    pub rate_limits_429: AtomicU64,
    pub single_stream_fallbacks: AtomicU64,
    pub frontier_wait_us: AtomicU64,
    pub sustained_bps_x10: AtomicU64,
}

impl ReadAheadMetrics {
    pub fn record_worker_start(&self) {
        let cur = self.active_workers.fetch_add(1, Ordering::AcqRel) + 1;
        let mut peak = self.peak_workers.load(Ordering::Relaxed);
        while cur > peak {
            match self.peak_workers.compare_exchange_weak(
                peak,
                cur,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => peak = actual,
            }
        }
    }

    pub fn record_worker_stop(&self) {
        let mut cur = self.active_workers.load(Ordering::Acquire);
        loop {
            let next = cur.saturating_sub(1);
            match self.active_workers.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    pub fn dec_active_streams(&self) {
        let mut cur = self.active_streams.load(Ordering::Acquire);
        loop {
            let next = cur.saturating_sub(1);
            match self.active_streams.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }
}

/// Serializable, secret-free telemetry snapshot exposed to diagnostics & `doctor --json`.
#[derive(Debug, Clone, Serialize)]
pub struct ReadAheadTelemetrySnapshot {
    pub mode: ReadAheadMode,
    pub config_source: ReadAheadConfigSource,
    pub enabled: bool,
    pub max_workers: usize,
    pub chunk_kib: usize,
    pub max_stream_mib: usize,
    pub max_total_mib: usize,
    pub max_streams: usize,
    pub active_streams: usize,
    pub active_workers: usize,
    pub peak_workers: usize,
    pub reserved_bytes: u64,
    pub peak_reserved_bytes: u64,
    pub buffered_bytes_ahead: u64,
    pub reserve_target_bytes: u64,
    pub sessions_armed: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_hit_ratio: f64,
    pub origin_bytes: u64,
    pub delivered_bytes: u64,
    pub discarded_bytes: u64,
    pub reanchors: u64,
    pub probe_bypasses: u64,
    pub retries: u64,
    pub hedges: u64,
    pub rate_limits_429: u64,
    pub single_stream_fallbacks: u64,
    pub frontier_wait_us: u64,
    pub sustained_mbps: f64,
}

/// Per-LAN-session playback lane owning the active generation, per-stream RAM budget,
/// reusable `max_streams` admission permit (transferred cleanly across seeks!),
/// representation baseline, and scrub-storm / circuit-breaker state.
pub struct PlaybackLane {
    pub spec: Arc<UpstreamSpec>,
    pub stream_budget: Arc<StreamBudget>,
    pub provider_limiter: Arc<ProviderLimiter>,
    pub effective_max_workers: usize,
    pub avg_bitrate_bps: Option<u64>,
    pub baseline: Mutex<EntityBaseline>,
    viewer: OnceLock<sequential::Viewer>,
    ttfb_ewma_ms: AtomicU64,
    metrics: Arc<ReadAheadMetrics>,
    state: Mutex<LaneState>,
}

struct LaneState {
    main_seq: watch::Sender<u64>,
    sequential_seq: Option<u64>,
    next_gen_id: u64,
    active_gen: Option<(u64, Arc<Generation>)>,
    /// Owned `max_streams` slot permit held by this lane while it has an active generation;
    /// transferred directly to replacement generations on seeks so a seek NEVER fails
    /// admission even when `max_streams == 1`!
    stream_permit: Option<OwnedSemaphorePermit>,
    reanchor_times: VecDeque<Instant>,
    scrub_passthrough_until: Option<Instant>,
    session_429s: u32,
    last_session_429_at: Option<Instant>,
    session_clamped_to_one: bool,
    circuit_fallback: Option<FallbackReason>,
}

const SCRUB_STORM_LIMIT: usize = 6;
const SCRUB_STORM_WINDOW: Duration = Duration::from_secs(10);
const SCRUB_COOLDOWN: Duration = Duration::from_secs(3);

impl PlaybackLane {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        spec: Arc<UpstreamSpec>,
        global_budget: Arc<MemoryBudget>,
        provider_limiter: Arc<ProviderLimiter>,
        stream_bytes: u64,
        chunk_bytes: u64,
        effective_max_workers: usize,
        avg_bitrate_bps: Option<u64>,
        metrics: Arc<ReadAheadMetrics>,
    ) -> Self {
        let frontier_reserve = (chunk_bytes * 2).min(stream_bytes / 2);
        let stream_budget = Arc::new(StreamBudget::new(
            global_budget,
            stream_bytes,
            frontier_reserve,
        ));
        Self {
            spec,
            stream_budget,
            provider_limiter,
            effective_max_workers: effective_max_workers.max(1),
            avg_bitrate_bps,
            baseline: Mutex::new(EntityBaseline::default()),
            viewer: OnceLock::new(),
            ttfb_ewma_ms: AtomicU64::new(0),
            metrics,
            state: Mutex::new(LaneState {
                main_seq: watch::channel(0).0,
                sequential_seq: None,
                next_gen_id: 1,
                active_gen: None,
                stream_permit: None,
                reanchor_times: VecDeque::new(),
                scrub_passthrough_until: None,
                session_429s: 0,
                last_session_429_at: None,
                session_clamped_to_one: false,
                circuit_fallback: None,
            }),
        }
    }

    pub(super) fn record_ttfb(&self, elapsed: Duration) {
        let sample_ms = (elapsed.as_millis() as u64).clamp(1, 5_000);
        let mut cur = self.ttfb_ewma_ms.load(Ordering::Acquire);
        loop {
            let next = if cur == 0 {
                sample_ms
            } else {
                ((cur * 3 + sample_ms) / 4).max(1)
            };
            match self.ttfb_ewma_ms.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    pub(super) fn ttfb_ewma(&self) -> Option<Duration> {
        let ms = self.ttfb_ewma_ms.load(Ordering::Acquire);
        (ms > 0).then(|| Duration::from_millis(ms))
    }

    /// Atomically verifies `headers` against the lane's representation baseline and records any
    /// newly discovered total/strong-ETag/Last-Modified if valid.
    pub fn verify_and_record_partial(
        &self,
        headers: &HeaderMap,
        req_start: u64,
        req_end: u64,
        expected_total: Option<u64>,
    ) -> Result<ParsedContentRange, UpstreamFault> {
        self.baseline
            .lock()
            .expect("lane baseline lock")
            .verify_and_record_partial(headers, req_start, req_end, expected_total)
    }

    /// Returns the total size only if confirmed by an actual validated upstream `206`.
    pub fn confirmed_total(&self) -> Option<u64> {
        self.baseline.lock().expect("lane baseline lock").total_size
    }

    /// Apply the same provider deadline to ignition, probes, seeks and
    /// single-response splices as to explicit parallel fetches.
    pub(crate) fn observe_throttle(&self, response: &reqwest::Response) -> Option<Duration> {
        let retry = parse_retry_after(response.headers().get(header::RETRY_AFTER));
        let limited = response.status() == StatusCode::TOO_MANY_REQUESTS;
        if !limited && !(response.status() == StatusCode::SERVICE_UNAVAILABLE && retry.is_some()) {
            return None;
        }
        let now = clock::now();
        let (wait, new) = self.provider_limiter.record_rate_limit(retry, now);
        if limited {
            if new {
                self.metrics.rate_limits_429.fetch_add(1, Ordering::Relaxed);
            }
            self.record_session_429(now);
        }
        Some(
            self.provider_limiter
                .retry_after_remaining(now)
                .unwrap_or(wait),
        )
    }

    /// Assigns a fresh monotonic sequence number to a new main playback request so any older
    /// in-flight ignition pump knows it has been superseded and cannot clobber the newer seek.
    pub fn begin_main_request(&self) -> u64 {
        let g = self.state.lock().expect("lane state lock");
        let next = g.main_seq.borrow().wrapping_add(1).max(1);
        g.main_seq.send_replace(next);
        next
    }

    pub fn is_current_main(&self, seq: u64) -> bool {
        *self
            .state
            .lock()
            .expect("lane state lock")
            .main_seq
            .borrow()
            == seq
    }

    /// Subscribe before handing a response to a task. The subscription also
    /// marks a main response as live during ignition and slotless fallback.
    /// Probes have no sequence and never join or invalidate this group.
    pub(crate) fn superseded(&self, seq: Option<u64>) -> impl Future<Output = ()> + use<> {
        let watch = seq.map(|n| {
            let state = self.state.lock().expect("lane state lock");
            (n, state.main_seq.subscribe())
        });
        async move {
            if let Some((n, mut rx)) = watch {
                let _ = rx.wait_for(|current| *current != n).await;
            } else {
                std::future::pending().await
            }
        }
    }

    pub fn has_active_generation(&self) -> bool {
        let g = self.state.lock().expect("lane state lock");
        g.main_seq.receiver_count() > 0
            || g.sequential_seq.is_some()
            || g.active_gen
                .as_ref()
                .is_some_and(|(_, generation)| !generation.is_stopped())
    }

    pub fn active_cursor(&self) -> Option<u64> {
        let g = self.state.lock().expect("lane state lock");
        g.active_gen
            .as_ref()
            .filter(|(_, generation)| !generation.is_stopped())
            .map(|(_, generation)| generation.cursor())
    }

    pub fn fallback_reason(&self) -> Option<FallbackReason> {
        self.state.lock().expect("lane state lock").circuit_fallback
    }

    pub fn trip_fallback(&self, reason: FallbackReason) {
        let mut g = self.state.lock().expect("lane state lock");
        if g.circuit_fallback.is_none() {
            g.circuit_fallback = Some(reason);
        }
    }

    pub fn is_clamped_to_one(&self) -> bool {
        self.state
            .lock()
            .expect("lane state lock")
            .session_clamped_to_one
    }

    /// Records a session-level `429` (coalescing burst duplicates within 1 s).
    /// Returns `true` if the session circuit breaker just opened (2nd distinct 429 event).
    pub fn record_session_429(&self, now: Instant) -> bool {
        let mut g = self.state.lock().expect("lane state lock");
        g.session_clamped_to_one = true;
        let is_new = g
            .last_session_429_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= PROVIDER_429_MERGE_WINDOW);
        if is_new {
            g.last_session_429_at = Some(now);
            g.session_429s += 1;
        }
        if g.session_429s >= 2 {
            g.circuit_fallback = Some(FallbackReason::RateLimitCircuitOpen);
            true
        } else {
            false
        }
    }

    /// Checks whether a re-anchor triggers scrub-storm protection (>6 re-anchors in 10s).
    pub fn note_reanchor(&self, now: Instant) -> bool {
        let mut g = self.state.lock().expect("lane state lock");
        if let Some(until) = g.scrub_passthrough_until {
            if now < until {
                return true;
            }
            g.scrub_passthrough_until = None;
        }
        while let Some(&front) = g.reanchor_times.front() {
            if now.saturating_duration_since(front) > SCRUB_STORM_WINDOW {
                g.reanchor_times.pop_front();
            } else {
                break;
            }
        }
        g.reanchor_times.push_back(now);
        if g.reanchor_times.len() > SCRUB_STORM_LIMIT {
            g.scrub_passthrough_until = Some(now + SCRUB_COOLDOWN);
            return true;
        }
        false
    }

    /// Atomically verifies `expected_seq` (if given), reuses this lane's existing `stream_permit`
    /// OR acquires one via `admit`, cancels any superseded generation, and installs `generation`.
    pub(crate) fn install_generation_with_admission<F>(
        &self,
        generation: Arc<Generation>,
        expected_seq: Option<u64>,
        admit: F,
    ) -> Result<(u64, bool), FallbackReason>
    where
        F: FnOnce() -> Option<OwnedSemaphorePermit>,
    {
        let (id, prev) = {
            let mut g = self.state.lock().expect("lane state lock");
            if let Some(seq) = expected_seq
                && *g.main_seq.borrow() != seq
            {
                return Err(FallbackReason::Superseded);
            }
            if let Some(reason) = g.circuit_fallback {
                return Err(reason);
            }
            if g.stream_permit.is_none() {
                let Some(permit) = admit() else {
                    return Err(FallbackReason::MaxStreamsReached);
                };
                g.stream_permit = Some(permit);
                self.metrics.active_streams.fetch_add(1, Ordering::AcqRel);
            }
            let id = g.next_gen_id;
            g.next_gen_id += 1;
            let prev = g.active_gen.replace((id, generation));
            (id, prev)
        };
        let had_prev = if let Some((_, prev_gen)) = prev {
            self.metrics
                .discarded_bytes
                .fetch_add(prev_gen.cancel_and_drain(), Ordering::Relaxed);
            true
        } else {
            false
        };
        Ok((id, had_prev))
    }

    /// Detaches the generation if `gen_id` still matches the active slot, releasing the lane's
    /// `max_streams` permit back to the pool so other streams can use it immediately.
    pub fn detach_generation(&self, gen_id: u64) {
        let mut g = self.state.lock().expect("lane state lock");
        if g.active_gen.as_ref().is_some_and(|(id, _)| *id == gen_id) {
            g.active_gen = None;
            self.release_admission(&mut g.stream_permit);
        }
    }

    fn release_admission(&self, permit: &mut Option<OwnedSemaphorePermit>) {
        if let Some(permit) = permit.take() {
            self.metrics.dec_active_streams();
            drop(permit);
        }
    }

    /// Cancels and drains any active generation immediately (called on shutdown).
    pub fn cancel_active(&self) {
        let prev = {
            let mut g = self.state.lock().expect("lane state lock");
            let next = g.main_seq.borrow().wrapping_add(1).max(1);
            g.main_seq.send_replace(next);
            g.sequential_seq = None;
            self.release_admission(&mut g.stream_permit);
            g.active_gen.take()
        };
        if let Some((_, generation)) = prev {
            generation.cancel_and_drain();
        }
    }
}

/// Request classification for incoming LAN stream requests so small MKV `SeekHead`/`Cues`
/// probes never thrash or cancel an active sequential read-ahead window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestClass {
    /// Small bounded probe (<= 512 KiB), suffix probe, or near-EOF tail probe while a main
    /// playback generation is active — bypass the read-ahead ring!
    BypassProbe,
    /// Main sequential stream or real seek — eligible to anchor/re-anchor the read-ahead ring.
    MainPlayback,
}

pub const PROBE_MAX_BOUNDED_LEN: u64 = 512 * 1024;
pub const EOF_TAIL_PROBE_WINDOW: u64 = 2 * 1024 * 1024;

/// Classifies a LAN stream request as either a metadata/EOF probe (bypass) or main playback.
pub fn classify_request(
    start: u64,
    bounded_end: Option<u64>,
    total_size: Option<u64>,
    main_active: bool,
    is_suffix: bool,
) -> RequestClass {
    if is_suffix {
        return RequestClass::BypassProbe;
    }
    if let Some(end) = bounded_end {
        let len = end.saturating_sub(start).saturating_add(1);
        if len <= PROBE_MAX_BOUNDED_LEN {
            return RequestClass::BypassProbe;
        }
    }
    if main_active
        && let Some(total) = total_size
        && start < total
        && total > EOF_TAIL_PROBE_WINDOW
        && start >= total.saturating_sub(EOF_TAIL_PROBE_WINDOW)
    {
        return RequestClass::BypassProbe;
    }
    RequestClass::MainPlayback
}

/// Brain-wide parallel-range read-ahead service shared across all LAN ignition sessions.
pub struct ReadAheadService {
    config: ReadAheadConfig,
    transport: Arc<dyn RangeTransport>,
    global_budget: Arc<MemoryBudget>,
    stream_slots: Arc<Semaphore>,
    provider_limiters: Mutex<HashMap<String, Arc<ProviderLimiter>>>,
    metrics: Arc<ReadAheadMetrics>,
    shutdown_tx: watch::Sender<bool>,
    wan: Option<Arc<crate::wan::WanMonitor>>,
}

impl ReadAheadService {
    pub fn new(config: ReadAheadConfig, upstream: Arc<Upstream>) -> Self {
        Self::with_transport(config, Arc::new(ReqwestRangeTransport::new(upstream)))
    }

    pub fn with_wan(mut self, wan: Arc<crate::wan::WanMonitor>) -> Self {
        self.wan = Some(wan);
        self
    }

    pub fn wan(&self) -> Option<&Arc<crate::wan::WanMonitor>> {
        self.wan.as_ref()
    }

    pub fn with_transport(config: ReadAheadConfig, transport: Arc<dyn RangeTransport>) -> Self {
        let config = config.normalized();
        // Guarantee at least 1 full frontier chunk per admitted stream in the global frontier pool!
        let min_frontier_bytes = config
            .chunk_bytes()
            .saturating_mul(config.max_streams as u64);
        let global_budget = Arc::new(MemoryBudget::with_frontier_reserve(
            config.max_total_bytes(),
            min_frontier_bytes,
        ));
        let stream_slots = Arc::new(Semaphore::new(config.max_streams));
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            config,
            transport,
            global_budget,
            stream_slots,
            provider_limiters: Mutex::new(HashMap::new()),
            metrics: Arc::new(ReadAheadMetrics::default()),
            shutdown_tx,
            wan: None,
        }
    }

    pub fn config(&self) -> &ReadAheadConfig {
        &self.config
    }

    pub fn is_enabled(&self) -> bool {
        self.config.mode != ReadAheadMode::Off
    }

    pub fn uses_parallel_ranges(&self) -> bool {
        matches!(self.config.mode, ReadAheadMode::Auto | ReadAheadMode::On)
    }

    pub fn metrics(&self) -> &Arc<ReadAheadMetrics> {
        &self.metrics
    }

    pub fn global_budget(&self) -> &Arc<MemoryBudget> {
        &self.global_budget
    }

    pub fn transport(&self) -> &Arc<dyn RangeTransport> {
        &self.transport
    }

    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Cancels all active read-ahead workers immediately on brain shutdown.
    pub fn begin_shutdown(&self) {
        self.shutdown_tx.send_replace(true);
    }

    pub fn is_shutting_down(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    /// Returns the shared limiter for a named debrid provider, or an isolated per-session limiter
    /// (cap = 1) for unnamed/custom/ticketed addon sources so unrelated addons never block each other.
    pub fn provider_limiter(&self, provider: Option<&str>) -> Arc<ProviderLimiter> {
        let Some(raw) = provider.map(str::trim).filter(|s| !s.is_empty()) else {
            return Arc::new(ProviderLimiter::new("custom".to_string(), 1));
        };
        let key = raw.to_ascii_lowercase();
        let cap = self.config.effective_workers_for_provider(Some(&key));
        let mut map = self
            .provider_limiters
            .lock()
            .expect("provider limiters lock");
        map.entry(key.clone())
            .or_insert_with(|| Arc::new(ProviderLimiter::new(key, cap)))
            .clone()
    }

    pub fn create_lane(
        &self,
        spec: Arc<UpstreamSpec>,
        avg_bitrate_bps: Option<u64>,
    ) -> Arc<PlaybackLane> {
        let limiter = self.provider_limiter(spec.provider());
        let eff_workers = self.config.effective_workers_for_provider(spec.provider());
        Arc::new(PlaybackLane::new(
            spec,
            self.global_budget.clone(),
            limiter,
            self.config.max_stream_bytes(),
            self.config.chunk_bytes(),
            eff_workers,
            avg_bitrate_bps,
            self.metrics.clone(),
        ))
    }

    /// Attempts non-blocking admission for a read-ahead stream slot.
    pub fn try_admit_stream(&self) -> Option<OwnedSemaphorePermit> {
        if !self.is_enabled() || self.is_shutting_down() {
            return None;
        }
        let min_headroom = self.config.chunk_bytes();
        if self.global_budget.available_bytes() < min_headroom {
            self.metrics
                .single_stream_fallbacks
                .fetch_add(1, Ordering::Relaxed);
            return None;
        }
        match self.stream_slots.clone().try_acquire_owned() {
            Ok(permit) => Some(permit),
            Err(_) => {
                self.metrics
                    .single_stream_fallbacks
                    .fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Starts a read-ahead generation covering `[start_offset, end_offset]` (inclusive) on `lane`.
    pub fn start_stream(
        self: &Arc<Self>,
        lane: Arc<PlaybackLane>,
        start_offset: u64,
        end_offset: u64,
        total_size: u64,
        is_reanchor: bool,
    ) -> Result<controller::ReadAheadStream, FallbackReason> {
        self.start_stream_for_seq(
            lane,
            start_offset,
            end_offset,
            total_size,
            is_reanchor,
            None,
        )
    }

    /// Sequence-guarded variant of [`start_stream`] preventing an older ignition pump from
    /// overwriting a newer seek generation.
    pub fn start_stream_for_seq(
        self: &Arc<Self>,
        lane: Arc<PlaybackLane>,
        start_offset: u64,
        end_offset: u64,
        total_size: u64,
        is_reanchor: bool,
        expected_seq: Option<u64>,
    ) -> Result<controller::ReadAheadStream, FallbackReason> {
        if !self.uses_parallel_ranges() {
            return Err(FallbackReason::Disabled);
        }
        if self.is_shutting_down() {
            return Err(FallbackReason::Shutdown);
        }
        if let Some(reason) = lane.fallback_reason() {
            return Err(reason);
        }
        if start_offset > end_offset || end_offset >= total_size {
            return Err(FallbackReason::ProtocolViolation);
        }
        if is_reanchor && lane.note_reanchor(clock::now()) {
            self.metrics
                .single_stream_fallbacks
                .fetch_add(1, Ordering::Relaxed);
            return Err(FallbackReason::ScrubStorm);
        }

        let chunk_bytes = self.config.chunk_bytes();
        let generation = Arc::new(Generation::new(
            start_offset,
            end_offset,
            total_size,
            chunk_bytes,
            lane.stream_budget.clone(),
        ));
        let (gen_id, had_prev) =
            lane.install_generation_with_admission(generation.clone(), expected_seq, || {
                self.try_admit_stream()
            })?;

        // Double-check shutdown AFTER installing so a concurrent `begin_shutdown()` sweep can
        // never miss a newly installed generation.
        if self.is_shutting_down() {
            generation.cancel_and_drain();
            lane.detach_generation(gen_id);
            return Err(FallbackReason::Shutdown);
        }

        if had_prev {
            self.metrics.reanchors.fetch_add(1, Ordering::Relaxed);
        }
        self.metrics.sessions_armed.fetch_add(1, Ordering::Relaxed);

        let lease = ring::BodyLease::new(
            gen_id,
            generation.clone(),
            lane.clone(),
            self.metrics.clone(),
        );

        controller::spawn_generation_controller(
            self.clone(),
            lane,
            generation.clone(),
            is_reanchor,
        );

        Ok(controller::ReadAheadStream::new(
            generation,
            lease,
            self.metrics.clone(),
        ))
    }

    pub fn telemetry_snapshot(&self) -> ReadAheadTelemetrySnapshot {
        let hits = self.metrics.cache_hits.load(Ordering::Relaxed);
        let misses = self.metrics.cache_misses.load(Ordering::Relaxed);
        let total_lookups = hits + misses;
        let hit_ratio = if total_lookups > 0 {
            hits as f64 / total_lookups as f64
        } else {
            0.0
        };
        ReadAheadTelemetrySnapshot {
            mode: self.config.mode,
            config_source: self.config.source,
            enabled: self.is_enabled(),
            max_workers: self.config.max_workers,
            chunk_kib: self.config.chunk_kib,
            max_stream_mib: self.config.max_stream_mib,
            max_total_mib: self.config.max_total_mib,
            max_streams: self.config.max_streams,
            active_streams: self.metrics.active_streams.load(Ordering::Relaxed),
            active_workers: self.metrics.active_workers.load(Ordering::Relaxed),
            peak_workers: self.metrics.peak_workers.load(Ordering::Relaxed),
            reserved_bytes: self.global_budget.used_bytes(),
            peak_reserved_bytes: self.global_budget.peak_bytes(),
            buffered_bytes_ahead: self.metrics.buffered_bytes_ahead.load(Ordering::Relaxed),
            reserve_target_bytes: self.metrics.reserve_target_bytes.load(Ordering::Relaxed),
            sessions_armed: self.metrics.sessions_armed.load(Ordering::Relaxed),
            cache_hits: hits,
            cache_misses: misses,
            cache_hit_ratio: hit_ratio,
            origin_bytes: self.metrics.origin_bytes.load(Ordering::Relaxed),
            delivered_bytes: self.metrics.delivered_bytes.load(Ordering::Relaxed),
            discarded_bytes: self.metrics.discarded_bytes.load(Ordering::Relaxed),
            reanchors: self.metrics.reanchors.load(Ordering::Relaxed),
            probe_bypasses: self.metrics.probe_bypasses.load(Ordering::Relaxed),
            retries: self.metrics.retries.load(Ordering::Relaxed),
            hedges: self.metrics.hedges.load(Ordering::Relaxed),
            rate_limits_429: self.metrics.rate_limits_429.load(Ordering::Relaxed),
            single_stream_fallbacks: self.metrics.single_stream_fallbacks.load(Ordering::Relaxed),
            frontier_wait_us: self.metrics.frontier_wait_us.load(Ordering::Relaxed),
            sustained_mbps: (self.metrics.sustained_bps_x10.load(Ordering::Relaxed) as f64)
                / 10_000_000.0,
        }
    }
}
