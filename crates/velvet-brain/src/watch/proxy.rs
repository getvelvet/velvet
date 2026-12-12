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
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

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
    (code, headers, Body::from_stream(stream)).into_response()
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
