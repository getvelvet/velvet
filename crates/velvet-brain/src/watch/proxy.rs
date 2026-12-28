//! Ranged byte relay for Watch Here: the `Direct` and `Handoff` lanes serve original bytes
//! through the brain, and the loopback-only internal listener feeds `ffmpeg` its input.
//!
//! Only server-owned sources are ever fetched (a URL the brain resolved itself); a client
//! never supplies one. Upstream URLs and headers carry debrid credentials and are never
//! logged, echoed or handed to `ffmpeg`'s argv.
//!
//! The initial upstream URL is checked before any byte is fetched, the same way every
//! redirect hop is: `http(s)` only, no userinfo, and neither an IP literal nor a resolved
//! address may be loopback, private, link-local, unspecified or multicast. An upstream
//! gets [`HEADER_WAIT`] to answer with headers and may then go quiet for at most
//! [`RELAY_IDLE`]; brain shutdown cancels every relay, whether it is still waiting for
//! headers or already streaming.

use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::preflight::model::SparseBytes;

use super::{SourceOrigin, SourceRecord};

/// One parsed single `Range`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    Full,
    From(u64),
    Span(u64, u64),
    Suffix(u64),
}

impl ByteRange {
    fn header(self) -> Option<String> {
        match self {
            Self::Full => None,
            Self::From(a) => Some(format!("bytes={a}-")),
            Self::Span(a, b) => Some(format!("bytes={a}-{b}")),
            Self::Suffix(n) => Some(format!("bytes=-{n}")),
        }
    }

    /// The first byte asked for, when it is absolute.
    fn start(self) -> Option<u64> {
        match self {
            Self::From(a) | Self::Span(a, _) => Some(a),
            _ => None,
        }
    }
}

/// A `Range` the relay will not serve (answered `416`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsatisfiable;

/// Parse a `Range` header: one `bytes=` range only. Multiple ranges, other units and
/// malformed values are unsatisfiable (`Err`).
pub fn parse_range(value: Option<&str>) -> Result<ByteRange, Unsatisfiable> {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(ByteRange::Full);
    };
    let spec = raw.strip_prefix("bytes=").ok_or(Unsatisfiable)?.trim();
    if spec.contains(',') {
        return Err(Unsatisfiable);
    }
    let (a, b) = spec.split_once('-').ok_or(Unsatisfiable)?;
    let digits = |s: &str| !s.is_empty() && s.len() <= 19 && s.bytes().all(|c| c.is_ascii_digit());
    match (a.trim(), b.trim()) {
        (a, "") if digits(a) => Ok(ByteRange::From(a.parse().map_err(|_| Unsatisfiable)?)),
        ("", n) if digits(n) => {
            let n: u64 = n.parse().map_err(|_| Unsatisfiable)?;
            if n == 0 {
                Err(Unsatisfiable)
            } else {
                Ok(ByteRange::Suffix(n))
            }
        }
        (a, b) if digits(a) && digits(b) => {
            let (a, b): (u64, u64) = (
                a.parse().map_err(|_| Unsatisfiable)?,
                b.parse().map_err(|_| Unsatisfiable)?,
            );
            if b < a {
                Err(Unsatisfiable)
            } else {
                Ok(ByteRange::Span(a, b))
            }
        }
        _ => Err(Unsatisfiable),
    }
}

/// An upstream that sends nothing for this long ends the relay.
pub const RELAY_IDLE: Duration = Duration::from_secs(30);
/// An upstream that has not answered with headers within this ends the relay (`504`).
pub const HEADER_WAIT: Duration = Duration::from_secs(10);
const RESOLVE_BUDGET: Duration = Duration::from_secs(3);

/// Why an upstream URL was refused before any fetch (never echoes the URL itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamRefused {
    Malformed,
    Scheme,
    Credentials,
    LocalHost,
    PrivateAddress,
    Unresolved,
}

/// Check an upstream URL before fetching it. `allow_private` (local fixtures only) skips
/// the address checks but never the scheme and userinfo ones.
pub async fn validate_upstream(
    raw: &str,
    allow_private: bool,
) -> Result<reqwest::Url, UpstreamRefused> {
    let url = reqwest::Url::parse(raw).map_err(|_| UpstreamRefused::Malformed)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(UpstreamRefused::Scheme);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(UpstreamRefused::Credentials);
    }
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or(UpstreamRefused::Malformed)?;
    let port = url
        .port_or_known_default()
        .ok_or(UpstreamRefused::Malformed)?;
    if allow_private {
        return Ok(url);
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return if velvet_proto::net::is_public_ip(ip) {
            Ok(url)
        } else {
            Err(UpstreamRefused::PrivateAddress)
        };
    }
    let name = bare.trim_end_matches('.').to_ascii_lowercase();
    if velvet_proto::net::is_local_hostname(&name) {
        return Err(UpstreamRefused::LocalHost);
    }
    let resolved = tokio::time::timeout(
        RESOLVE_BUDGET,
        tokio::net::lookup_host((name.as_str(), port)),
    )
    .await
    .map_err(|_| UpstreamRefused::Unresolved)?
    .map_err(|_| UpstreamRefused::Unresolved)?;
    let mut any = false;
    for addr in resolved {
        any = true;
        if !velvet_proto::net::is_public_ip(addr.ip()) {
            return Err(UpstreamRefused::PrivateAddress);
        }
    }
    if any {
        Ok(url)
    } else {
        Err(UpstreamRefused::Unresolved)
    }
}

/// What a relay runs with: the upstream client, whether local fixtures are allowed,
/// the brain's shutdown signal, and the owning session's cancellation/lease lifetime.
pub struct RelayCtx<'a> {
    pub client: &'a reqwest::Client,
    pub allow_private: bool,
    pub shutdown: tokio::sync::watch::Receiver<bool>,
    pub session_cancel: tokio::sync::watch::Receiver<bool>,
    pub(crate) lease_hold: Option<std::sync::Arc<super::DebridLease>>,
    /// Fires when the relay behind a session on an addon's stream is
    /// retired: its addon was removed or changed, or its time is up.
    pub(crate) source_stop: Option<velvet_plugins::RelayStop>,
    /// The reader is the session's own `ffmpeg`, which the brain supervises
    /// and stops itself: a relayed addon stream does not time it out for
    /// reading slowly, as it does a client that went away.
    pub(crate) supervised_reader: bool,
}

/// Headers every relayed media reply carries: never cached, never a Referer onward.
pub fn private_headers(headers: &mut HeaderMap) {
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
}

pub fn unsatisfiable(total: Option<u64>) -> Response {
    let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    if let Some(total) = total
        && let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}"))
    {
        response.headers_mut().insert(header::CONTENT_RANGE, value);
    }
    private_headers(response.headers_mut());
    response
}

/// Upstream clients: public-IP-only with per-hop validation in production, a plain
/// client for local fixtures.
///
/// Parallel read-ahead workers additionally use dedicated `http1_only()` clients so
/// concurrent `Range` fetches open distinct TCP connections instead of multiplexing onto
/// a single HTTP/2 pipe, with `Policy::none()` once the final CDN URL has been pinned.
pub struct Upstream {
    public: reqwest::Client,
    local: reqwest::Client,
    public_http1: reqwest::Client,
    public_http1_no_redirect: reqwest::Client,
    local_http1: reqwest::Client,
    local_http1_no_redirect: reqwest::Client,
}

impl Upstream {
    pub fn new() -> anyhow::Result<Self> {
        let ua = concat!("velvet-watch/", env!("VELVET_VERSION"));
        let public = velvet_artwork::public_client_builder()
            .user_agent(ua)
            .referer(false)
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http2_adaptive_window(true)
            .http2_initial_stream_window_size(Some(4 * 1024 * 1024))
            .http2_initial_connection_window_size(Some(8 * 1024 * 1024))
            .http2_keep_alive_interval(Some(Duration::from_secs(15)))
            .http2_keep_alive_timeout(Duration::from_secs(10))
            .http2_keep_alive_while_idle(true)
            .no_gzip()
            .build()?;
        let public_http1 = velvet_artwork::public_client_builder()
            .user_agent(ua)
            .referer(false)
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http1_only()
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(60))
            .no_gzip()
            .build()?;
        let public_http1_no_redirect = velvet_artwork::public_client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(ua)
            .referer(false)
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http1_only()
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(60))
            .no_gzip()
            .build()?;
        let local = reqwest::Client::builder()
            .referer(false)
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .no_gzip()
            .build()?;
        let local_http1 = reqwest::Client::builder()
            .referer(false)
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http1_only()
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(60))
            .no_gzip()
            .build()?;
        let local_http1_no_redirect = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http1_only()
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(60))
            .no_gzip()
            .build()?;
        Ok(Self {
            public,
            local,
            public_http1,
            public_http1_no_redirect,
            local_http1,
            local_http1_no_redirect,
        })
    }

    pub fn client(&self, allow_private: bool) -> &reqwest::Client {
        if allow_private {
            &self.local
        } else {
            &self.public
        }
    }

    pub fn parallel_http1_client(&self, allow_private: bool) -> &reqwest::Client {
        if allow_private {
            &self.local_http1
        } else {
            &self.public_http1
        }
    }

    pub fn parallel_http1_no_redirect(&self, allow_private: bool) -> &reqwest::Client {
        if allow_private {
            &self.local_http1_no_redirect
        } else {
            &self.public_http1_no_redirect
        }
    }
}

fn copy_header(from: &reqwest::header::HeaderMap, to: &mut HeaderMap, name: header::HeaderName) {
    if let Some(value) = from.get(name.as_str())
        && let Ok(value) = HeaderValue::from_bytes(value.as_bytes())
    {
        to.insert(name, value);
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

/// Internal only, never copied into the loopback or client-facing headers.
#[derive(Clone)]
pub(super) struct EntityTag(pub String);

/// Relay `range` of `source`. `HEAD` asks the origin for one byte to learn the size and
/// answers without a body. `on_bytes` is told how many body bytes went out (idle tracking).
pub async fn relay(
    ctx: RelayCtx<'_>,
    source: &SourceRecord,
    range: ByteRange,
    head: bool,
    content_type: &'static str,
    on_bytes: impl Fn(u64) + Send + Sync + 'static,
) -> Response {
    let (url, headers) = match source.origin() {
        SourceOrigin::Local(local) => {
            return crate::local::stream::relay(local.clone(), range, head, Some(ctx), on_bytes)
                .await;
        }
        SourceOrigin::Adapter { source, adapters } => {
            return crate::adapters::proxy::relay_for_service(
                adapters, source, range, head, ctx, on_bytes,
            )
            .await;
        }
        // An addon's stream has no URL here: the plugin host opens the
        // range, and the shared relay engine streams it. The browser's file
        // route and `ffmpeg`'s loopback input both come through this.
        SourceOrigin::Addon { relay, addons } => {
            return addons
                .relay(relay, range, head, content_type, ctx, on_bytes)
                .await;
        }
        SourceOrigin::Http { url, headers } => (url, headers),
    };
    if let (Some(total), Some(start)) = (source.size_bytes, range.start())
        && start >= total
    {
        return unsatisfiable(Some(total));
    }
    // Checked before any fetch: IP literals never pass through the public-only resolver.
    let Ok(url) = validate_upstream(url, ctx.allow_private).await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let mut shutdown = ctx.shutdown;
    let mut session_cancel = ctx.session_cancel;
    let lease_hold = ctx.lease_hold;
    if *shutdown.borrow() || *session_cancel.borrow() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let ask = if head { ByteRange::Span(0, 0) } else { range };
    let mut request = ctx.client.get(url);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    if let Some(value) = ask.header() {
        request = request.header(reqwest::header::RANGE, value);
    }
    // The header wait is bounded and cancellable too: a CDN that accepts the connection and
    // never answers can't hold a request (or the brain's shutdown / session teardown) open.
    let upstream = tokio::select! {
        biased;
        _ = shutdown.wait_for(|stop| *stop) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        _ = session_cancel.wait_for(|stop| *stop) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        sent = tokio::time::timeout(HEADER_WAIT, request.send()) => match sent {
            Ok(Ok(response)) => response,
            // Never the URL: reqwest errors print it.
            Ok(Err(_)) => return StatusCode::BAD_GATEWAY.into_response(),
            Err(_) => return StatusCode::GATEWAY_TIMEOUT.into_response(),
        },
    };
    let status = upstream.status();
    if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        return unsatisfiable(total_from_content_range(
            upstream.headers().get(reqwest::header::CONTENT_RANGE),
        ));
    }
    if !status.is_success() {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    private_headers(&mut headers);
    if head {
        let total =
            total_from_content_range(upstream.headers().get(reqwest::header::CONTENT_RANGE))
                .or(source.size_bytes)
                .or_else(|| upstream.content_length());
        if let Some(total) = total
            && let Ok(value) = HeaderValue::from_str(&total.to_string())
        {
            headers.insert(header::CONTENT_LENGTH, value);
        }
        return (StatusCode::OK, headers).into_response();
    }
    let partial = status == reqwest::StatusCode::PARTIAL_CONTENT;
    if range != ByteRange::Full && !partial {
        // An origin that ignores Range would hand a seeking player the whole file from 0.
        return unsatisfiable(source.size_bytes);
    }
    copy_header(upstream.headers(), &mut headers, header::CONTENT_LENGTH);
    if partial {
        copy_header(upstream.headers(), &mut headers, header::CONTENT_RANGE);
    }
    let validator = upstream
        .headers()
        .get(header::ETAG)
        .or_else(|| upstream.headers().get(header::LAST_MODIFIED))
        .and_then(|v| v.to_str().ok())
        .map(|s| EntityTag(s.to_owned()));
    let stream = futures::stream::unfold(
        (
            Some(upstream),
            on_bytes,
            shutdown,
            session_cancel,
            lease_hold,
        ),
        |(upstream, on_bytes, mut shutdown, mut session_cancel, lease_hold)| async move {
            let mut upstream = upstream?;
            let next = tokio::select! {
                biased;
                // Brain shutdown or session close: end the body now so no upstream fetch outlives teardown or its route lease.
                _ = shutdown.wait_for(|stop| *stop) => return None,
                _ = session_cancel.wait_for(|stop| *stop) => return None,
                next = tokio::time::timeout(RELAY_IDLE, upstream.chunk()) => next,
            };
            match next {
                Ok(Ok(Some(bytes))) => {
                    on_bytes(bytes.len() as u64);
                    Some((
                        Ok::<_, std::io::Error>(bytes),
                        (
                            Some(upstream),
                            on_bytes,
                            shutdown,
                            session_cancel,
                            lease_hold,
                        ),
                    ))
                }
                Ok(Ok(None)) => None,
                Ok(Err(_)) => Some((
                    Err(std::io::Error::other("upstream read failed")),
                    (None, on_bytes, shutdown, session_cancel, lease_hold),
                )),
                Err(_) => Some((
                    Err(std::io::Error::other("upstream went quiet")),
                    (None, on_bytes, shutdown, session_cancel, lease_hold),
                )),
            }
        },
    );
    let code = if partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let mut response = (code, headers, Body::from_stream(stream)).into_response();
    if let Some(tag) = validator {
        response.extensions_mut().insert(tag);
    }
    response
}

/// While lead pacing is engaged on a loopback `ffmpeg` relay, trickle 1 KiB every 2 s
/// (512 B/s): stays well inside `ffmpeg`'s `-rw_timeout` (10 s or more) while halting scratch disk
/// growth identically on Linux, macOS, and Windows.
const PACE_TRICKLE_BYTES: usize = 1024;
pub(crate) const PACE_TRICKLE_INTERVAL: Duration = Duration::from_secs(2);

pub(crate) fn pace_response(
    response: Response,
    pace: tokio::sync::watch::Receiver<bool>,
    shutdown: tokio::sync::watch::Receiver<bool>,
    session_cancel: tokio::sync::watch::Receiver<bool>,
    trickle_interval: Duration,
) -> Response {
    if !response.status().is_success() {
        return response;
    }
    let (parts, body) = response.into_parts();
    let stream = pace_data_stream(
        body.into_data_stream(),
        pace,
        shutdown,
        session_cancel,
        trickle_interval,
    );
    Response::from_parts(parts, Body::from_stream(stream))
}

pub(crate) fn pace_data_stream<S, E>(
    stream: S,
    pace: tokio::sync::watch::Receiver<bool>,
    shutdown: tokio::sync::watch::Receiver<bool>,
    session_cancel: tokio::sync::watch::Receiver<bool>,
    trickle_interval: Duration,
) -> impl futures::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send + 'static
where
    S: futures::Stream<Item = Result<axum::body::Bytes, E>> + Unpin + Send + 'static,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    futures::stream::unfold(
        (
            stream,
            axum::body::Bytes::new(),
            pace,
            shutdown,
            session_cancel,
            false,
        ),
        move |(
            mut stream,
            mut pending,
            mut pace,
            mut shutdown,
            mut session_cancel,
            mut wait_before_next,
        )| async move {
            loop {
                if wait_before_next && *pace.borrow() {
                    tokio::select! {
                        biased;
                        _ = shutdown.wait_for(|s| *s) => return None,
                        _ = session_cancel.wait_for(|s| *s) => return None,
                        res = pace.wait_for(|p| !*p) => {
                            if res.is_err() {
                                return None;
                            }
                        }
                        _ = tokio::time::sleep(trickle_interval) => {}
                    }
                }
                wait_before_next = false;

                if pending.is_empty() {
                    let next = tokio::select! {
                        biased;
                        _ = shutdown.wait_for(|s| *s) => return None,
                        _ = session_cancel.wait_for(|s| *s) => return None,
                        item = futures::StreamExt::next(&mut stream) => item,
                    };
                    match next {
                        Some(Ok(bytes)) if bytes.is_empty() => continue,
                        Some(Ok(bytes)) => pending = bytes,
                        Some(Err(err)) => {
                            return Some((
                                Err(std::io::Error::other(err)),
                                (stream, pending, pace, shutdown, session_cancel, false),
                            ));
                        }
                        None => return None,
                    }
                }

                if *pace.borrow() {
                    let take = pending.len().min(PACE_TRICKLE_BYTES);
                    let chunk = pending.split_to(take);
                    return Some((
                        Ok(chunk),
                        (stream, pending, pace, shutdown, session_cancel, true),
                    ));
                }
                let chunk = std::mem::take(&mut pending);
                return Some((
                    Ok(chunk),
                    (stream, pending, pace, shutdown, session_cancel, false),
                ));
            }
        },
    )
}

/// TTL for session startup RAM caches (probed bytes + cut-through prefetch spans).
pub(crate) const READ_CACHE_TTL: Duration = Duration::from_secs(90);
/// Maximum prefetch span size for Watch Here remux startup (4.5 MiB).
pub(crate) const WATCH_REMUX_PREFETCH_LEN: u64 = 4_608 * 1024;
/// Maximum prefetch span size for Watch Here direct MP4 startup (1 MiB).
pub(crate) const WATCH_DIRECT_PREFETCH_LEN: u64 = 1024 * 1024;

/// Unadopted speculative probe-span TTL (if a candidate is rejected or never admitted).
const UNADOPTED_SPAN_TTL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WatchSpanProgress {
    bytes_ready: u64,
    done: bool,
    failed: bool,
}

struct WatchSpanBuf {
    chunks: Vec<Bytes>,
    /// Cumulative end byte offset of each entry in `chunks` for O(log N) lookup.
    chunk_ends: Vec<u64>,
    bytes_ready: u64,
    done: bool,
    failed: bool,
}

/// Cut-through, offset-addressed byte span populated incrementally by an upstream HTTP Range fetch.
pub(crate) struct WatchSpan {
    start: u64,
    max_len: u64,
    created: Instant,
    adopted: std::sync::atomic::AtomicBool,
    buf: Mutex<WatchSpanBuf>,
    progress_tx: tokio::sync::watch::Sender<WatchSpanProgress>,
    cancel_tx: tokio::sync::watch::Sender<bool>,
}

impl WatchSpan {
    fn new(start: u64, max_len: u64, adopted: bool) -> Arc<Self> {
        let initial = WatchSpanProgress {
            bytes_ready: 0,
            done: false,
            failed: false,
        };
        Arc::new(Self {
            start,
            max_len,
            created: Instant::now(),
            adopted: std::sync::atomic::AtomicBool::new(adopted),
            buf: Mutex::new(WatchSpanBuf {
                chunks: Vec::new(),
                chunk_ends: Vec::new(),
                bytes_ready: 0,
                done: false,
                failed: false,
            }),
            progress_tx: tokio::sync::watch::channel(initial).0,
            cancel_tx: tokio::sync::watch::channel(false).0,
        })
    }

    /// Hand an already-open byte-0 probe `reqwest::Response` directly into a live `WatchSpan`
    /// without closing the upstream connection or paying a second WAN TTFB.
    pub(crate) fn spawn_from_live_response(
        start: u64,
        max_len: u64,
        initial_bytes: Vec<u8>,
        upstream: reqwest::Response,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Arc<Self> {
        let span = Self::new(start, max_len, false);
        if !initial_bytes.is_empty() {
            span.push_chunk(Bytes::from(initial_bytes));
        }
        if span.progress().bytes_ready >= span.max_len {
            span.finish(false);
            return span;
        }
        let pump_span = span.clone();
        tokio::spawn(async move {
            let mut shutdown = shutdown;
            let mut span_cancel = pump_span.cancel_tx.subscribe();
            let mut upstream = upstream;
            loop {
                if !pump_span.adopted.load(std::sync::atomic::Ordering::Acquire)
                    && pump_span.created.elapsed() > UNADOPTED_SPAN_TTL
                {
                    pump_span.finish(false);
                    return;
                }
                let wait_dur = if pump_span.adopted.load(std::sync::atomic::Ordering::Acquire) {
                    RELAY_IDLE
                } else {
                    UNADOPTED_SPAN_TTL
                        .saturating_sub(pump_span.created.elapsed())
                        .max(Duration::from_millis(50))
                };
                let next = tokio::select! {
                    biased;
                    _ = shutdown.wait_for(|s| *s) => { pump_span.finish(false); return; }
                    _ = span_cancel.wait_for(|s| *s) => { pump_span.finish(false); return; }
                    chunk = tokio::time::timeout(wait_dur, upstream.chunk()) => chunk,
                };
                match next {
                    Ok(Ok(Some(bytes))) => {
                        pump_span.push_chunk(bytes);
                        if pump_span.progress().bytes_ready >= pump_span.max_len {
                            pump_span.finish(false);
                            return;
                        }
                    }
                    Ok(Ok(None)) => {
                        pump_span.finish(false);
                        return;
                    }
                    Err(_) if !pump_span.adopted.load(std::sync::atomic::Ordering::Acquire) => {
                        pump_span.finish(false);
                        return;
                    }
                    _ => {
                        pump_span.finish(pump_span.progress().bytes_ready == 0);
                        return;
                    }
                }
            }
        });
        span
    }

    pub(crate) fn mark_adopted(&self) {
        self.adopted
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn is_expired_unadopted(&self) -> bool {
        !self.adopted.load(std::sync::atomic::Ordering::Acquire)
            && self.created.elapsed() > UNADOPTED_SPAN_TTL
    }

    fn push_chunk(&self, chunk: Bytes) {
        let snap = {
            let mut g = self.buf.lock().unwrap_or_else(|e| e.into_inner());
            if g.done || g.failed || chunk.is_empty() {
                return;
            }
            let remaining = self.max_len.saturating_sub(g.bytes_ready) as usize;
            if remaining == 0 {
                return;
            }
            let slice = if chunk.len() > remaining {
                chunk.slice(..remaining)
            } else {
                chunk
            };
            g.bytes_ready += slice.len() as u64;
            let end = g.bytes_ready;
            g.chunks.push(slice);
            g.chunk_ends.push(end);
            WatchSpanProgress {
                bytes_ready: g.bytes_ready,
                done: g.done,
                failed: g.failed,
            }
        };
        self.progress_tx.send_replace(snap);
    }

    fn finish(&self, failed: bool) {
        let snap = {
            let mut g = self.buf.lock().unwrap_or_else(|e| e.into_inner());
            g.done = true;
            if failed {
                g.failed = true;
            }
            WatchSpanProgress {
                bytes_ready: g.bytes_ready,
                done: g.done,
                failed: g.failed,
            }
        };
        self.progress_tx.send_replace(snap);
    }

    pub(crate) fn clear(&self) {
        self.cancel_tx.send_replace(true);
        let snap = {
            let mut g = self.buf.lock().unwrap_or_else(|e| e.into_inner());
            g.chunks.clear();
            g.chunks.shrink_to_fit();
            g.chunk_ends.clear();
            g.chunk_ends.shrink_to_fit();
            g.bytes_ready = 0;
            g.done = true;
            g.failed = true;
            WatchSpanProgress {
                bytes_ready: 0,
                done: true,
                failed: true,
            }
        };
        self.progress_tx.send_replace(snap);
    }

    fn progress(&self) -> WatchSpanProgress {
        *self.progress_tx.borrow()
    }

    /// Return up to `max_bytes` starting at `rel_start` (relative to `self.start`), in O(log N).
    fn copy_slice(&self, rel_start: u64, max_bytes: u64) -> Bytes {
        if max_bytes == 0 {
            return Bytes::new();
        }
        let g = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        if rel_start >= g.bytes_ready || g.chunks.is_empty() {
            return Bytes::new();
        }
        let idx = g.chunk_ends.partition_point(|&end| end <= rel_start);
        let Some(chunk) = g.chunks.get(idx) else {
            return Bytes::new();
        };
        let chunk_start = if idx == 0 { 0 } else { g.chunk_ends[idx - 1] };
        let chunk_end = g.chunk_ends[idx];
        let in_chunk = (rel_start - chunk_start) as usize;
        let take = ((chunk_end - rel_start).min(max_bytes)) as usize;
        chunk.slice(in_chunk..in_chunk + take)
    }
}

/// Validate that a `206` / `200` upstream response matches the requested `expected_start`
/// offset and has no transparent content-encoding that would shift byte offsets.
fn valid_range_response(resp: &reqwest::Response, expected_start: u64) -> bool {
    if resp
        .headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
    {
        return false;
    }
    match resp.status() {
        reqwest::StatusCode::PARTIAL_CONTENT => {
            let Some(raw) = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
            else {
                return false;
            };
            let Some(rest) = raw.trim().strip_prefix("bytes ") else {
                return false;
            };
            let Some((range_part, _)) = rest.split_once('/') else {
                return false;
            };
            let Some((a, b)) = range_part.split_once('-') else {
                return false;
            };
            match (a.trim().parse::<u64>(), b.trim().parse::<u64>()) {
                (Ok(start), Ok(end)) => start == expected_start && end >= start,
                _ => false,
            }
        }
        reqwest::StatusCode::OK => expected_start == 0,
        _ => false,
    }
}

/// Per-session RAM read cache combining probed container bytes (`SparseBytes`: head + MKV `Cues`)
/// and cut-through prefetch spans (`WatchSpan`) so `ffmpeg` loopback reads and Direct MP4 fetches
/// hit memory at 0 ms and splice seamlessly into in-flight upstream bytes.
pub(crate) struct WatchReadCache {
    created: Instant,
    probed: Mutex<Option<Arc<SparseBytes>>>,
    spans: Mutex<Vec<Arc<WatchSpan>>>,
}

impl WatchReadCache {
    pub(crate) fn new(probed: Option<Arc<SparseBytes>>) -> Self {
        Self {
            created: Instant::now(),
            probed: Mutex::new(probed),
            spans: Mutex::new(Vec::new()),
        }
    }

    /// Drop expired spans and (once past `READ_CACHE_TTL` with no live spans) release probed bytes,
    /// without nuking freshly created seek spans.
    pub(crate) fn prune_expired(&self) {
        let mut expired = Vec::new();
        {
            let mut spans = self.spans.lock().unwrap_or_else(|e| e.into_inner());
            let mut i = 0;
            while i < spans.len() {
                if spans[i].created.elapsed() > READ_CACHE_TTL || spans[i].progress().failed {
                    expired.push(spans.remove(i));
                } else {
                    i += 1;
                }
            }
        }
        for span in expired {
            span.clear();
        }
        if self.created.elapsed() > READ_CACHE_TTL {
            let has_spans = !self
                .spans
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty();
            if !has_spans {
                *self.probed.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
    }

    /// Adopt an already-streaming byte-0 probe span into this session's read cache.
    pub(crate) fn adopt_span(&self, span: Arc<WatchSpan>) {
        if span.progress().failed {
            return;
        }
        span.mark_adopted();
        let evicted = {
            let mut spans = self.spans.lock().unwrap_or_else(|e| e.into_inner());
            let mut old = Vec::new();
            while spans.len() >= 2 {
                old.push(spans.remove(0));
            }
            spans.push(span);
            old
        };
        for s in evicted {
            s.clear();
        }
    }

    /// Drop cached probe bytes and cancel/clear all cut-through spans.
    pub(crate) fn clear(&self) {
        *self.probed.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let spans = std::mem::take(&mut *self.spans.lock().unwrap_or_else(|e| e.into_inner()));
        for span in spans {
            span.clear();
        }
    }

    fn probed(&self) -> Option<Arc<SparseBytes>> {
        self.probed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn find_span(&self, offset: u64) -> Option<Arc<WatchSpan>> {
        let spans = self.spans.lock().unwrap_or_else(|e| e.into_inner());
        spans
            .iter()
            .find(|s| {
                let p = s.progress();
                !p.failed && s.start <= offset && offset < s.start.saturating_add(s.max_len)
            })
            .cloned()
    }

    /// Launch a background cut-through prefetch of `[start, start + len)` for an HTTP source.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_prefetch(
        self: &Arc<Self>,
        client: reqwest::Client,
        allow_private: bool,
        url: String,
        headers: Vec<(String, String)>,
        total_size: Option<u64>,
        start: u64,
        len: u64,
        shutdown: tokio::sync::watch::Receiver<bool>,
        session_cancel: tokio::sync::watch::Receiver<bool>,
        lease_hold: Option<Arc<super::DebridLease>>,
    ) {
        if len == 0 || *shutdown.borrow() || *session_cancel.borrow() {
            return;
        }
        let max_len = match total_size {
            Some(total) if start >= total => return,
            Some(total) => len.min(total - start),
            None => len,
        };
        if max_len == 0 {
            return;
        }
        // Skip if probed bytes already cover the entire requested span.
        if let Some(probed) = self.probed()
            && (probed.available_from(start).len() as u64) >= max_len
        {
            return;
        }
        let (span, evicted) = {
            let mut spans = self.spans.lock().unwrap_or_else(|e| e.into_inner());
            let mut evicted = Vec::new();
            let mut i = 0;
            while i < spans.len() {
                if spans[i].progress().failed || spans[i].created.elapsed() > READ_CACHE_TTL {
                    evicted.push(spans.remove(i));
                } else {
                    i += 1;
                }
            }
            if spans.iter().any(|s| {
                !s.progress().failed
                    && s.start <= start
                    && start < s.start.saturating_add(s.max_len)
            }) {
                for s in evicted {
                    s.clear();
                }
                return;
            }
            while spans.len() >= 2 {
                evicted.push(spans.remove(0));
            }
            let span = WatchSpan::new(start, max_len, true);
            spans.push(span.clone());
            (span, evicted)
        };
        for s in evicted {
            s.clear();
        }
        let end = start + max_len - 1;
        tokio::spawn(async move {
            let _lease = lease_hold;
            let mut shutdown = shutdown;
            let mut session_cancel = session_cancel;
            let mut span_cancel = span.cancel_tx.subscribe();
            let Ok(validated) = validate_upstream(&url, allow_private).await else {
                span.finish(true);
                return;
            };
            if *shutdown.borrow() || *session_cancel.borrow() || *span_cancel.borrow() {
                span.finish(true);
                return;
            }
            let mut req = client
                .get(validated)
                .header(reqwest::header::RANGE, format!("bytes={start}-{end}"));
            for (name, value) in &headers {
                req = req.header(name.as_str(), value.as_str());
            }
            let upstream = tokio::select! {
                biased;
                _ = shutdown.wait_for(|s| *s) => { span.finish(true); return; }
                _ = session_cancel.wait_for(|s| *s) => { span.finish(true); return; }
                _ = span_cancel.wait_for(|s| *s) => { span.finish(true); return; }
                sent = tokio::time::timeout(HEADER_WAIT, req.send()) => match sent {
                    Ok(Ok(resp)) => resp,
                    _ => { span.finish(true); return; }
                },
            };
            if !valid_range_response(&upstream, start) {
                span.finish(true);
                return;
            }
            let mut upstream = upstream;
            loop {
                let next = tokio::select! {
                    biased;
                    _ = shutdown.wait_for(|s| *s) => { span.finish(false); return; }
                    _ = session_cancel.wait_for(|s| *s) => { span.finish(false); return; }
                    _ = span_cancel.wait_for(|s| *s) => { span.finish(false); return; }
                    chunk = tokio::time::timeout(RELAY_IDLE, upstream.chunk()) => chunk,
                };
                match next {
                    Ok(Ok(Some(bytes))) => {
                        span.push_chunk(bytes);
                        if span.progress().bytes_ready >= span.max_len {
                            span.finish(false);
                            return;
                        }
                    }
                    Ok(Ok(None)) => {
                        span.finish(false);
                        return;
                    }
                    _ => {
                        span.finish(span.progress().bytes_ready == 0);
                        return;
                    }
                }
            }
        });
    }
}

/// Relay `range` of `source`, serving probed RAM bytes (`SparseBytes`) and cut-through
/// prefetch spans (`WatchSpan`) at 0 ms before lazily splicing to upstream only if the
/// reader advances past cached memory.
///
/// When `grace_after_probed` is true (e.g. `ffmpeg` loopback on a mid-movie seek where
/// `ffmpeg` reads only the first ~5 KiB header and immediately closes the socket to seek
/// to `Cues`), yields a brief 10 ms cancellable pause when stepping off the end of a
/// probed RAM window with no prefetch span so kernel loopback buffering doesn't fire a
/// phantom WAN range request right before `ffmpeg` closes the connection.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn relay_cached(
    ctx: RelayCtx<'_>,
    source: &SourceRecord,
    cache: &Arc<WatchReadCache>,
    range: ByteRange,
    head: bool,
    content_type: &'static str,
    grace_after_probed: bool,
    superseded: Option<tokio::sync::watch::Receiver<u64>>,
    on_bytes: impl Fn(u64) + Send + Sync + 'static,
) -> Response {
    if head {
        return relay(ctx, source, range, head, content_type, on_bytes).await;
    }
    let Some(http_src) = source.http() else {
        return relay(ctx, source, range, head, content_type, on_bytes).await;
    };
    let probed = cache.probed();
    let total = probed
        .as_ref()
        .and_then(|p| p.total_size)
        .or(source.size_bytes);
    let Some(total) = total.filter(|&t| t > 0) else {
        return relay(ctx, source, range, head, content_type, on_bytes).await;
    };
    let (req_start, req_end, partial) = match range {
        ByteRange::Full => (0, total - 1, false),
        ByteRange::From(a) if a < total => (a, total - 1, true),
        ByteRange::Span(a, b) if a < total => (a, b.min(total - 1), true),
        ByteRange::From(_) | ByteRange::Span(_, _) => return unsatisfiable(Some(total)),
        ByteRange::Suffix(_) => {
            return relay(ctx, source, range, head, content_type, on_bytes).await;
        }
    };
    let has_probed = probed
        .as_ref()
        .is_some_and(|p| !p.available_from(req_start).is_empty());
    let has_span = cache.find_span(req_start).is_some();
    if !has_probed && !has_span {
        return relay(ctx, source, range, head, content_type, on_bytes).await;
    }
    if *ctx.shutdown.borrow() || *ctx.session_cancel.borrow() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }

    let content_len = req_end - req_start + 1;
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    private_headers(&mut headers);
    if let Ok(v) = HeaderValue::from_str(&content_len.to_string()) {
        headers.insert(header::CONTENT_LENGTH, v);
    }
    if partial && let Ok(v) = HeaderValue::from_str(&format!("bytes {req_start}-{req_end}/{total}"))
    {
        headers.insert(header::CONTENT_RANGE, v);
    }

    let client = ctx.client.clone();
    let allow_private = ctx.allow_private;
    let url = http_src.url.to_string();
    let req_headers = http_src.headers.to_vec();
    let shutdown = ctx.shutdown;
    let session_cancel = ctx.session_cancel;
    let lease_hold = ctx.lease_hold;
    let cache = cache.clone();

    struct CachedStreamState<F> {
        cursor: u64,
        req_end: u64,
        total: u64,
        cache: Arc<WatchReadCache>,
        active_span: Option<(
            Arc<WatchSpan>,
            tokio::sync::watch::Receiver<WatchSpanProgress>,
        )>,
        upstream: Option<reqwest::Response>,
        client: reqwest::Client,
        allow_private: bool,
        url: String,
        req_headers: Vec<(String, String)>,
        shutdown: tokio::sync::watch::Receiver<bool>,
        session_cancel: tokio::sync::watch::Receiver<bool>,
        _lease_hold: Option<Arc<super::DebridLease>>,
        grace_after_probed: bool,
        served_from_probed: bool,
        superseded: Option<tokio::sync::watch::Receiver<u64>>,
        on_bytes: F,
    }

    let state = CachedStreamState {
        cursor: req_start,
        req_end,
        total,
        cache,
        active_span: None,
        upstream: None,
        client,
        allow_private,
        url,
        req_headers,
        shutdown,
        session_cancel,
        _lease_hold: lease_hold,
        grace_after_probed,
        served_from_probed: false,
        superseded,
        on_bytes,
    };

    let stream = futures::stream::unfold(state, |mut st| async move {
        loop {
            if st.cursor > st.req_end {
                return None;
            }
            if *st.shutdown.borrow() || *st.session_cancel.borrow() {
                return None;
            }

            // 1. If we already spliced to an upstream response, keep draining it.
            if let Some(upstream) = st.upstream.as_mut() {
                let next = tokio::select! {
                    biased;
                    _ = st.shutdown.wait_for(|s| *s) => return None,
                    _ = st.session_cancel.wait_for(|s| *s) => return None,
                    next = tokio::time::timeout(RELAY_IDLE, upstream.chunk()) => next,
                };
                match next {
                    Ok(Ok(Some(mut bytes))) => {
                        let rem = (st.req_end - st.cursor + 1) as usize;
                        if bytes.len() > rem {
                            bytes.truncate(rem);
                        }
                        if bytes.is_empty() {
                            continue;
                        }
                        let n = bytes.len() as u64;
                        st.cursor += n;
                        (st.on_bytes)(n);
                        return Some((Ok::<_, std::io::Error>(bytes), st));
                    }
                    Ok(Ok(None)) => return None,
                    Ok(Err(_)) => {
                        st.upstream = None;
                        st.cursor = st.req_end.saturating_add(1);
                        return Some((Err(std::io::Error::other("upstream read failed")), st));
                    }
                    Err(_) => {
                        st.upstream = None;
                        st.cursor = st.req_end.saturating_add(1);
                        return Some((Err(std::io::Error::other("upstream went quiet")), st));
                    }
                }
            }

            // 2. Serve immediately from probed SparseBytes if available at `cursor`.
            if st.active_span.is_none()
                && let Some(probed) = st.cache.probed()
            {
                let avail = probed.available_from(st.cursor);
                if !avail.is_empty() {
                    let rem = (st.req_end - st.cursor + 1) as usize;
                    let take = avail.len().min(rem).min(16 * 1024);
                    let chunk = Bytes::copy_from_slice(&avail[..take]);
                    st.cursor += take as u64;
                    st.served_from_probed = true;
                    (st.on_bytes)(take as u64);
                    return Some((Ok::<_, std::io::Error>(chunk), st));
                }
            }

            // 3. Serve cut-through chunks from a matching WatchSpan if present.
            if st.active_span.is_none()
                && let Some(span) = st.cache.find_span(st.cursor)
            {
                let rx = span.progress_tx.subscribe();
                st.active_span = Some((span, rx));
            }
            if let Some((span, rx)) = st.active_span.as_mut() {
                let span_end = span.start.saturating_add(span.max_len);
                if st.cursor >= span.start && st.cursor < span_end {
                    let rel = st.cursor - span.start;
                    let rem = (st.req_end - st.cursor + 1).min(span_end - st.cursor);
                    let slice = span.copy_slice(rel, rem);
                    if !slice.is_empty() {
                        let n = slice.len() as u64;
                        st.cursor += n;
                        (st.on_bytes)(n);
                        return Some((Ok::<_, std::io::Error>(slice), st));
                    }
                    let prog = *rx.borrow_and_update();
                    if prog.bytes_ready > rel {
                        continue;
                    }
                    if !prog.done && !prog.failed {
                        let changed = tokio::select! {
                            biased;
                            _ = st.shutdown.wait_for(|s| *s) => return None,
                            _ = st.session_cancel.wait_for(|s| *s) => return None,
                            res = tokio::time::timeout(RELAY_IDLE, rx.changed()) => res,
                        };
                        match changed {
                            Ok(Ok(())) => continue,
                            _ => {
                                st.active_span = None;
                            }
                        }
                    } else {
                        st.active_span = None;
                    }
                } else {
                    st.active_span = None;
                }
            }

            // 4. Reader advanced past RAM cache & prefetch span: lazily splice to upstream!
            if st.grace_after_probed && st.served_from_probed {
                st.served_from_probed = false;
                if let Some(sup) = st.superseded.as_mut() {
                    if sup.has_changed().unwrap_or(false) {
                        return None;
                    }
                    tokio::select! {
                        biased;
                        _ = st.shutdown.wait_for(|s| *s) => return None,
                        _ = st.session_cancel.wait_for(|s| *s) => return None,
                        _ = sup.changed() => return None,
                        _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                    }
                } else {
                    tokio::select! {
                        biased;
                        _ = st.shutdown.wait_for(|s| *s) => return None,
                        _ = st.session_cancel.wait_for(|s| *s) => return None,
                        _ = tokio::time::sleep(Duration::from_millis(12)) => {}
                    }
                }
            }
            let Ok(validated) = validate_upstream(&st.url, st.allow_private).await else {
                st.cursor = st.req_end.saturating_add(1);
                return Some((Err(std::io::Error::other("upstream refused")), st));
            };
            let range_hdr = if st.req_end + 1 == st.total {
                format!("bytes={}-", st.cursor)
            } else {
                format!("bytes={}-{}", st.cursor, st.req_end)
            };
            let mut req = st
                .client
                .get(validated)
                .header(reqwest::header::RANGE, range_hdr);
            for (name, value) in &st.req_headers {
                req = req.header(name.as_str(), value.as_str());
            }
            let sent = tokio::select! {
                biased;
                _ = st.shutdown.wait_for(|s| *s) => return None,
                _ = st.session_cancel.wait_for(|s| *s) => return None,
                sent = tokio::time::timeout(HEADER_WAIT, req.send()) => sent,
            };
            match sent {
                Ok(Ok(resp)) if valid_range_response(&resp, st.cursor) => {
                    st.upstream = Some(resp);
                }
                _ => {
                    st.cursor = st.req_end.saturating_add(1);
                    return Some((Err(std::io::Error::other("upstream splice failed")), st));
                }
            }
        }
    });

    let code = if partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    (code, headers, Body::from_stream(stream)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn upstreams_on_loopback_or_private_addresses_are_refused_before_any_fetch() {
        for bad in [
            "http://127.0.0.1/movie.mkv",
            "http://10.0.0.8:8080/movie.mkv",
            "https://192.168.1.1/admin",
            "http://169.254.169.254/latest/meta-data",
            "http://0.0.0.0/x",
            "http://224.0.0.1/x",
            "http://[::1]/x",
            "http://[fe80::1]/x",
            "http://[::ffff:127.0.0.1]/x",
            "http://localhost/x",
            "http://nas.local/x",
        ] {
            assert!(validate_upstream(bad, false).await.is_err(), "{bad}");
        }
        assert_eq!(
            validate_upstream("file:///etc/passwd", false)
                .await
                .unwrap_err(),
            UpstreamRefused::Scheme
        );
        assert_eq!(
            validate_upstream("https://u:p@93.184.215.14/x", false)
                .await
                .unwrap_err(),
            UpstreamRefused::Credentials
        );
        assert!(
            validate_upstream("https://93.184.215.14/movie.mkv", false)
                .await
                .is_ok()
        );
        // Local fixtures may use loopback, never another scheme.
        assert!(
            validate_upstream("http://127.0.0.1:9/x", true)
                .await
                .is_ok()
        );
        assert!(validate_upstream("ftp://127.0.0.1/x", true).await.is_err());

        // The relay refuses before it connects: a loopback "CDN" sees no request at all.
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        let app = axum::Router::new().route(
            "/m.mkv",
            axum::routing::get(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { "bytes" }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let source = SourceRecord::new(
            "pb".into(),
            format!("http://{addr}/m.mkv"),
            Vec::new(),
            None,
            None,
            None,
            None,
            (None, None, None),
        );
        let upstream = Upstream::new().unwrap();
        let (_tx, rx) = tokio::sync::watch::channel(false);
        let (_ctx, srx) = tokio::sync::watch::channel(false);
        let ctx = RelayCtx {
            client: upstream.client(false),
            allow_private: false,
            shutdown: rx,
            session_cancel: srx,
            lease_hold: None,
            source_stop: None,
            supervised_reader: false,
        };
        let reply = relay(
            ctx,
            &source,
            ByteRange::Full,
            false,
            "video/x-matroska",
            |_| {},
        )
        .await;
        assert_eq!(reply.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "nothing was fetched"
        );
    }

    /// A CDN that accepts the connection and never sends headers: shutdown ends the wait.
    #[tokio::test]
    async fn shutdown_ends_a_relay_still_waiting_for_upstream_headers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let held = tokio::spawn(async move {
            let mut open = Vec::new();
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                open.push(socket); // read nothing, answer nothing
            }
        });
        let source = SourceRecord::new(
            "pb".into(),
            format!("http://{addr}/m.mkv"),
            Vec::new(),
            None,
            None,
            None,
            None,
            (None, None, None),
        );
        let upstream = Upstream::new().unwrap();
        let (stop, rx) = tokio::sync::watch::channel(false);
        let (_ctx, srx) = tokio::sync::watch::channel(false);
        let ctx = RelayCtx {
            client: upstream.client(true),
            allow_private: true,
            shutdown: rx,
            session_cancel: srx,
            lease_hold: None,
            source_stop: None,
            supervised_reader: false,
        };
        let stopper = async {
            tokio::time::sleep(Duration::from_millis(150)).await;
            stop.send_replace(true);
            std::time::Instant::now()
        };
        let both = async {
            tokio::join!(
                async {
                    relay(
                        ctx,
                        &source,
                        ByteRange::Full,
                        false,
                        "video/x-matroska",
                        |_| {},
                    )
                    .await
                    .status()
                },
                stopper
            )
        };
        let (status, stopped_at) = tokio::time::timeout(Duration::from_secs(2), both)
            .await
            .expect("shutdown ends the header wait");
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "it was still waiting when shutdown came"
        );
        assert!(
            stopped_at.elapsed() < Duration::from_secs(1),
            "{:?}",
            stopped_at.elapsed()
        );
        held.abort();
    }

    #[test]
    fn only_single_byte_ranges_parse() {
        assert_eq!(parse_range(None), Ok(ByteRange::Full));
        assert_eq!(parse_range(Some("bytes=0-")), Ok(ByteRange::From(0)));
        assert_eq!(
            parse_range(Some("bytes=10-19")),
            Ok(ByteRange::Span(10, 19))
        );
        assert_eq!(parse_range(Some("bytes=-500")), Ok(ByteRange::Suffix(500)));
        for bad in [
            "bytes=0-1,5-9",
            "items=0-1",
            "bytes=9-1",
            "bytes=-0",
            "bytes=a-b",
            "bytes=-",
            "bytes=99999999999999999999-",
        ] {
            assert_eq!(parse_range(Some(bad)), Err(Unsatisfiable), "{bad}");
        }
    }

    #[tokio::test]
    async fn pace_data_stream_throttles_when_paced_and_wakes_immediately_on_resume_or_cancel() {
        use futures::StreamExt;

        let payload = axum::body::Bytes::from(vec![b'x'; PACE_TRICKLE_BYTES * 3 + 17]);
        let input = futures::stream::iter(vec![Ok::<_, std::io::Error>(payload.clone())]);
        let (pace_tx, pace_rx) = tokio::sync::watch::channel(true);
        let (_stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);

        let mut paced = Box::pin(pace_data_stream(
            input,
            pace_rx,
            stop_rx,
            cancel_rx,
            Duration::from_secs(30),
        ));
        // First trickle slice yields immediately, capped to PACE_TRICKLE_BYTES.
        let first = paced.next().await.unwrap().unwrap();
        assert_eq!(first.len(), PACE_TRICKLE_BYTES);

        // While paced, the next slice waits rather than flooding the consumer.
        assert!(
            tokio::time::timeout(Duration::from_millis(40), paced.next())
                .await
                .is_err(),
            "paced stream must hold back bytes while throttled"
        );

        // Unpacing wakes immediately (well before the 30 s trickle interval) and flushes remainder.
        pace_tx.send_replace(false);
        let rest = tokio::time::timeout(Duration::from_millis(200), paced.next())
            .await
            .expect("unpacing must wake immediately")
            .unwrap()
            .unwrap();
        assert_eq!(first.len() + rest.len(), payload.len());
        assert!(paced.next().await.is_none());

        // Session cancellation ends a sleeping paced stream immediately.
        let input2 = futures::stream::iter(vec![Ok::<_, std::io::Error>(payload)]);
        let (_pace_tx2, pace_rx2) = tokio::sync::watch::channel(true);
        let (_stop_tx2, stop_rx2) = tokio::sync::watch::channel(false);
        let (cancel_tx2, cancel_rx2) = tokio::sync::watch::channel(false);
        let mut paced2 = Box::pin(pace_data_stream(
            input2,
            pace_rx2,
            stop_rx2,
            cancel_rx2,
            Duration::from_secs(30),
        ));
        let _ = paced2.next().await.unwrap().unwrap();
        cancel_tx2.send_replace(true);
        let ended = tokio::time::timeout(Duration::from_millis(200), paced2.next())
            .await
            .expect("cancel must wake sleeping paced stream");
        assert!(ended.is_none());
    }
}
