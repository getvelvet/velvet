//! Outbound HTTP transport behind the capability-gated host import.
//!
//! Policy (allowlist, credential injection, redaction) is enforced before a
//! request reaches a transport, so tests can swap in a deterministic mock
//! transport without weakening any of the checks.

use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::{BoxStream, Stream};
use url::Url;
use velvet_proto::net::is_public_ip;

use crate::addons::{NetworkScope, link_reachable, scope_allows_ip};

/// Maximum response body handed back to a plugin.
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// A fully authorized request (credentials already injected).
#[derive(Clone)]
pub struct OutboundRequest {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

/// Prints the origin and header names only: the path/query may carry an
/// injected key or a custom addon's secret config, and header values may be
/// credentials.
impl std::fmt::Debug for OutboundRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboundRequest")
            .field("method", &self.method)
            .field("origin", &self.url.origin().ascii_serialization())
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("body_len", &self.body.as_ref().map(Vec::len))
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Error text an addon transport returns when its DNS resolver refused every
/// answer for the addon's network scope (a DNS-rebinding or split-horizon
/// target), so callers can report "blocked" instead of a generic failure.
pub const ADDON_POLICY_REFUSAL: &str = "address refused by the addon network policy";

/// True when `err` or any of its sources is the scoped resolver's refusal.
pub(crate) fn refused_by_policy(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(err);
    while let Some(e) = current {
        if e.to_string() == ADDON_POLICY_REFUSAL {
            return true;
        }
        current = e.source();
    }
    false
}

#[derive(Clone, Default)]
pub struct OutboundResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Prints the status, the header names and the body length only: a
/// `Location`, a cookie or a body can carry a key.
impl std::fmt::Debug for OutboundResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("OutboundResponse")
            .field("status", &self.status)
            .field("headers", &names)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// One `GET` whose response body is handed back unread
/// ([`HttpTransport::open_stream`]).
#[derive(Clone)]
pub struct StreamRequest {
    pub url: Url,
    /// Extra request headers (a `Range`). `Accept-Encoding: identity` is
    /// always sent, whatever is listed here.
    pub headers: Vec<(String, String)>,
    /// How long to wait for the response head. The body has no deadline:
    /// the caller applies its own idle timeout while reading it.
    pub head_timeout: Duration,
    /// Connect to this address only, whatever the name resolves to now. It
    /// must be one the transport's network scope allows.
    pub pin: Option<IpAddr>,
}

/// Prints the origin and header names only, like [`OutboundRequest`].
impl std::fmt::Debug for StreamRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamRequest")
            .field("origin", &self.url.origin().ascii_serialization())
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("head_timeout", &self.head_timeout)
            .field("pinned", &self.pin.is_some())
            .finish()
    }
}

/// The head of a streamed response and its unread body.
pub struct StreamResponse {
    pub status: u16,
    /// Every header value as sent (see
    /// [`HttpTransport::send_headers_no_redirect`]).
    pub headers: Vec<(String, String)>,
    /// The address that answered, when the transport knows it.
    pub peer: Option<IpAddr>,
    pub body: ByteStream,
}

/// Prints the status and the header names only.
impl std::fmt::Debug for StreamResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("StreamResponse")
            .field("status", &self.status)
            .field("headers", &names)
            .finish_non_exhaustive()
    }
}

/// A response body as it arrives. Its errors are fixed text.
pub struct ByteStream(BoxStream<'static, Result<Bytes, StreamError>>);

impl ByteStream {
    pub fn new<S>(stream: S) -> Self
    where
        S: Stream<Item = Result<Bytes, StreamError>> + Send + 'static,
    {
        Self(Box::pin(stream))
    }

    /// A body with nothing in it.
    pub fn empty() -> Self {
        Self::new(futures::stream::empty())
    }
}

impl Stream for ByteStream {
    type Item = Result<Bytes, StreamError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.as_mut().poll_next(cx)
    }
}

impl std::fmt::Debug for ByteStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ByteStream(..)")
    }
}

/// Why a streamed response could not be opened, or why its body stopped.
/// Fixed text: never a URL, a header value or a transport error string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamError {
    /// This transport does not stream.
    Unsupported,
    /// The address was refused by the network policy.
    Blocked,
    /// No response head arrived in time.
    Timeout,
    /// DNS, TLS, connection or protocol failure before the head.
    Network,
    /// The response body is encoded (`Content-Encoding` other than
    /// `identity`), so its bytes are not the file's.
    Encoded,
    /// The body broke off after the head.
    Body,
}

impl std::fmt::Display for StreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unsupported => "this transport does not stream responses",
            Self::Blocked => ADDON_POLICY_REFUSAL,
            Self::Timeout => "no response in time",
            Self::Network => "request failed (DNS, TLS, connection, or protocol)",
            Self::Encoded => "response body is encoded",
            Self::Body => "response body broke off",
        })
    }
}

impl std::error::Error for StreamError {}

/// Pluggable HTTP transport. Production uses [`ReqwestTransport`]; tests
/// supply a mock through [`crate::PluginHost::load_from_dir_with_transport`].
pub trait HttpTransport: Send + Sync + 'static {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>>;

    /// Like [`HttpTransport::send`] but returns only the status and headers
    /// (an empty body): used to read a redirect target without downloading
    /// what an addon's playback endpoint might stream. The default sends
    /// normally and discards the body.
    fn send_headers_only(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let sent = self.send(req);
        Box::pin(async move {
            sent.await.map(|mut response| {
                response.body = Vec::new();
                response
            })
        })
    }

    /// Like [`HttpTransport::send`] but never follows a redirect: a 3xx comes
    /// back as the response, so the caller authorizes (and meters) every hop
    /// itself. Used for every `velvet:provider@0.2.0` request. The default
    /// sends normally, which suits transports that never follow redirects
    /// (test mocks).
    fn send_no_redirect(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        self.send(req)
    }

    /// One redirect-free dispatch with a smaller body budget. Production
    /// enforces the cap while reading. Mocks check the buffered response.
    fn send_no_redirect_capped(
        &self,
        req: OutboundRequest,
        max_bytes: usize,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let sent = self.send_no_redirect(req);
        Box::pin(async move {
            let response = sent.await?;
            if response.body.len() > max_bytes {
                return Err(format!("response exceeds {max_bytes} bytes"));
            }
            Ok(response)
        })
    }

    /// One request, no redirect followed, no body read: only the status and
    /// headers come back, with automatic content decoding off so
    /// `Content-Encoding` and `Content-Length` are seen as the server sent
    /// them. Every header value is kept, and none loses a byte: a repeated
    /// `Location` comes back twice, and a value that is not text comes back
    /// with its other bytes escaped ([`header_text`]), never dropped and
    /// never replaced by something two different values would share. Used
    /// to classify an addon playback link one hop at a time, where a body
    /// can be a whole film.
    ///
    /// The default sends through [`HttpTransport::send_no_redirect`] and
    /// discards the body, which suits transports that answer from memory
    /// (test mocks). It never falls back to a redirect-following send.
    fn send_headers_no_redirect(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let sent = self.send_no_redirect(req);
        Box::pin(async move {
            sent.await.map(|mut response| {
                response.body = Vec::new();
                response
            })
        })
    }

    /// [`HttpTransport::send_headers_no_redirect`], plus the address that
    /// answered when the transport knows it. A relay of a stream served
    /// from a private address configured by name keeps talking to that
    /// address.
    ///
    /// The default goes through [`HttpTransport::send_headers_no_redirect`]
    /// and knows no address.
    fn send_headers_no_redirect_with_peer(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<(OutboundResponse, Option<IpAddr>), String>> {
        let sent = self.send_headers_no_redirect(req);
        Box::pin(async move { Ok((sent.await?, None)) })
    }

    /// [`HttpTransport::send_headers_no_redirect_with_peer`], sent to the
    /// address `pin` and nowhere else, whatever the name in the URL
    /// resolves to now. `pin` must be an address the transport's network
    /// scope allows. A relay's refresh uses it to ask the playback link
    /// again without following its name to another machine.
    ///
    /// The default refuses, with [`ADDON_POLICY_REFUSAL`]: a transport that
    /// cannot promise the address must not send the request anywhere.
    fn send_headers_no_redirect_pinned(
        &self,
        req: OutboundRequest,
        pin: IpAddr,
    ) -> BoxFuture<'static, Result<(OutboundResponse, Option<IpAddr>), String>> {
        drop((req, pin));
        Box::pin(async { Err(ADDON_POLICY_REFUSAL.to_string()) })
    }

    /// Open one response and hand back its head and its unread body: a
    /// `GET` with `Accept-Encoding: identity`, no redirect followed, no
    /// proxy, no cookies, no `Referer`, no retry and no content decoding,
    /// with DNS answers filtered by the transport's network scope. The URL
    /// itself is held to that scope too, whoever the caller is: a scheme,
    /// a login, a port or an address literal the scope does not allow is
    /// [`StreamError::Blocked`], with nothing sent. A successful response
    /// that declares any other `Content-Encoding` is
    /// [`StreamError::Encoded`]. `head_timeout` covers the wait for the head
    /// only; the body can run for hours. Used to relay byte ranges of a
    /// stream an addon serves itself.
    ///
    /// The default refuses. A transport that cannot promise all of the
    /// above must not stream, and nothing here falls back to a buffered or
    /// redirect-following send.
    fn open_stream(
        &self,
        req: StreamRequest,
    ) -> BoxFuture<'static, Result<StreamResponse, StreamError>> {
        drop(req);
        Box::pin(async { Err(StreamError::Unsupported) })
    }

    /// Like [`HttpTransport::send`] but fails with `response exceeds
    /// {max_bytes} bytes` as soon as the body grows past `max_bytes`, so a
    /// small-capped request (an addon manifest) never buffers more than its
    /// cap. The default checks after the transfer.
    fn send_capped(
        &self,
        req: OutboundRequest,
        max_bytes: usize,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let sent = self.send(req);
        Box::pin(async move {
            let response = sent.await?;
            if response.body.len() > max_bytes {
                return Err(format!("response exceeds {max_bytes} bytes"));
            }
            Ok(response)
        })
    }
}

/// Production transport: rustls reqwest client with a DNS resolver that
/// refuses private/loopback/link-local answers (DNS-rebinding SSRF guard) and
/// a redirect policy that only follows same-host https redirects.
#[derive(Clone)]
pub struct ReqwestTransport {
    client: reqwest::Client,
    /// The same client configuration with redirects and automatic retries
    /// disabled ([`HttpTransport::send_no_redirect`]).
    no_redirect: reqwest::Client,
    /// `no_redirect` with automatic content decoding off as well, so a
    /// response's own `Content-Encoding` and `Content-Length` survive
    /// ([`HttpTransport::send_headers_no_redirect`]). Streamed responses
    /// use it too: its requests carry no deadline of their own.
    head_only: reqwest::Client,
    /// What streaming needs beyond `head_only`. Only addon transports
    /// stream ([`HttpTransport::open_stream`]).
    streaming: Option<Arc<Streaming>>,
}

/// Clients for streamed requests pinned to one address
/// ([`StreamRequest::pin`]).
struct Streaming {
    scope: NetworkScope,
    /// `(host, address, client)`, most recently used last. Each client has
    /// its own connections, so none is ever reused for another address.
    pinned: Mutex<Vec<(String, IpAddr, reqwest::Client)>>,
}

/// Pinned clients kept. A relay keeps one address for its whole life, and
/// few relays run at once.
const MAX_PINNED_CLIENTS: usize = 16;

/// The redirect-free client with every automatic content decoding off: the
/// workspace only enables gzip today, and a feature added later must not
/// start rewriting media bytes.
fn undecoded_client<R: reqwest::dns::Resolve + 'static>(
    resolver: Arc<R>,
) -> reqwest::Result<reqwest::Client> {
    base_client_builder(resolver)
        .redirect(reqwest::redirect::Policy::none())
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
        .build()
}

impl Streaming {
    /// The client for a request to `url` pinned to `ip`.
    fn pinned_client(&self, url: &Url, ip: IpAddr) -> Result<reqwest::Client, StreamError> {
        if !scope_allows_ip(self.scope, ip) {
            return Err(StreamError::Blocked);
        }
        let Some(url::Host::Domain(host)) = url.host() else {
            // An address literal is its own pin; any other is a mistake.
            return Err(StreamError::Blocked);
        };
        let host = host.to_ascii_lowercase();
        let mut pinned = self.pinned.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = pinned.iter().position(|(h, i, _)| *h == host && *i == ip) {
            let kept = pinned.remove(at);
            let client = kept.2.clone();
            pinned.push(kept);
            return Ok(client);
        }
        let client = undecoded_client(Arc::new(PinnedResolver {
            scope: self.scope,
            host: host.clone(),
            ip,
        }))
        .map_err(|_| StreamError::Network)?;
        if pinned.len() >= MAX_PINNED_CLIENTS {
            pinned.remove(0);
        }
        pinned.push((host, ip, client.clone()));
        Ok(client)
    }
}

/// Maximum initial `Vec::with_capacity` hint from an untrusted
/// `Content-Length` header so a lying server cannot trigger a multi-MiB
/// allocation while streaming a tiny body.
pub(crate) const MAX_BODY_PREALLOC_BYTES: usize = 64 * 1024;

/// Shared hardened `reqwest::ClientBuilder` used by plugin transports (v1 & v2),
/// Stremio addons, and media-server adapters: pinned DNS resolver, no ambient
/// proxies, no `Referer`, and no automatic protocol retries.
pub(crate) fn base_client_builder<R: reqwest::dns::Resolve + 'static>(
    resolver: Arc<R>,
) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(concat!("Velvet/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(3))
        .dns_resolver(resolver)
        .no_proxy()
        .referer(false)
        .retry(reqwest::retry::never())
}

impl ReqwestTransport {
    pub fn new() -> anyhow::Result<Self> {
        let resolver = Arc::new(PublicOnlyResolver);
        let client = base_client_builder(resolver.clone())
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let allowed = attempt.previous().first().is_some_and(|first| {
                    redirect_hop_allowed(first, attempt.url(), attempt.previous().len())
                });
                if allowed {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .build()?;
        // One admitted dispatch is exactly one network attempt: no redirect
        // hops and no automatic protocol-NACK retries, so a prepaid request
        // allowance (and credentialed route policy) is a transport invariant.
        let no_redirect = base_client_builder(resolver.clone())
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let head_only = undecoded_client(resolver)?;
        Ok(Self {
            client,
            no_redirect,
            head_only,
            streaming: None,
        })
    }
}

impl ReqwestTransport {
    /// Transport for user-configured Stremio addons under `scope`: DNS
    /// answers are filtered by the scope (DNS-rebinding guard), proxies are
    /// bypassed so the resolver is always the one deciding, and redirects are
    /// only followed within the same origin (scheme, host and port).
    pub fn for_addons(scope: NetworkScope) -> anyhow::Result<Self> {
        Self::for_addons_with_lookup(scope, Arc::new(SystemLookup))
    }

    pub(crate) fn for_addons_with_lookup(
        scope: NetworkScope,
        lookup: Arc<dyn Lookup>,
    ) -> anyhow::Result<Self> {
        let resolver = Arc::new(ScopedResolver { scope, lookup });
        let client = base_client_builder(resolver.clone())
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let allowed = attempt.previous().first().is_some_and(|first| {
                    same_origin_hop_allowed(first, attempt.url(), attempt.previous().len())
                });
                if allowed {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .build()?;
        let no_redirect = base_client_builder(resolver.clone())
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let head_only = undecoded_client(resolver)?;
        Ok(Self {
            client,
            no_redirect,
            head_only,
            streaming: Some(Arc::new(Streaming {
                scope,
                pinned: Mutex::default(),
            })),
        })
    }
}

impl ReqwestTransport {
    fn start(&self, req: OutboundRequest) -> BoxFuture<'static, Result<reqwest::Response, String>> {
        Self::start_on(self.client.clone(), req)
    }

    fn start_on(
        client: reqwest::Client,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<reqwest::Response, String>> {
        Box::pin(async move {
            let method =
                reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|e| e.to_string())?;
            let mut builder = client.request(method, req.url).timeout(req.timeout);
            for (name, value) in &req.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            if let Some(body) = req.body {
                builder = builder.body(body);
            }
            builder
                .send()
                .await
                .map_err(|e| {
                    if refused_by_policy(&e) {
                        fetch_failure(crate::FetchFailure::Policy);
                        ADDON_POLICY_REFUSAL.to_string()
                    } else {
                        fetch_failure(if e.is_timeout() {
                            crate::FetchFailure::Timeout
                        } else {
                            crate::FetchFailure::Transport
                        });
                        e.without_url().to_string()
                    }
                })
                .inspect(|r| {
                    if r.remote_addr()
                        .is_some_and(|a| velvet_proto::net::is_public_ip(a.ip()))
                    {
                        let _ = RESPONSE_OBSERVER.try_with(|m| {
                            if let Some((observer, _, _)) = m.observer.get() {
                                observer.public_response()
                            }
                        });
                    }
                })
        })
    }
}

pub(crate) fn fetch_failure(failure: crate::FetchFailure) {
    let _ = RESPONSE_OBSERVER.try_with(|meter| meter.fail(failure));
}

/// Read a response body, failing as soon as it grows past `max_bytes`.
fn read_capped(
    started: BoxFuture<'static, Result<reqwest::Response, String>>,
    max_bytes: usize,
) -> BoxFuture<'static, Result<OutboundResponse, String>> {
    Box::pin(async move {
        let mut resp = started.await?;
        let status = resp.status().as_u16();
        let headers = response_headers(&resp);
        let _ = RESPONSE_OBSERVER.try_with(|meter| meter.observe(status, &headers));
        // A rate-limit answer's status and headers are the signal: an
        // oversized, broken or stalled body (read for at most a second) never
        // erases them; it only comes back empty.
        if matches!(status, 429 | 503) {
            let body =
                match tokio::time::timeout(RATE_LIMIT_BODY_WAIT, read_body(&mut resp, max_bytes))
                    .await
                {
                    Ok(Ok(body)) => body,
                    _ => Vec::new(),
                };
            return Ok(OutboundResponse {
                status,
                headers,
                body,
            });
        }
        let body = read_body(&mut resp, max_bytes).await?;
        Ok(OutboundResponse {
            status,
            headers,
            body,
        })
    })
}

/// Longest a 429/503 body is read before it is dropped (its headers kept).
const RATE_LIMIT_BODY_WAIT: Duration = Duration::from_secs(1);

tokio::task_local! {
    /// The guest call a request belongs to: its status and headers are
    /// reported the moment they arrive, so a rate limit survives even when
    /// the call itself is cancelled before the body (or the call) finishes.
    pub(crate) static RESPONSE_OBSERVER: Arc<crate::v2::CallMeter>;
}

/// Slack callers add to a request's own timeout for their outer guard: the
/// transport's timeout (and its 429/503 header-keeping path) always wins.
pub(crate) const TRANSPORT_GRACE: Duration = Duration::from_millis(1500);

pub(crate) fn body_prealloc_hint(content_length: Option<u64>, max_bytes: usize) -> usize {
    content_length.map_or(0, |n| {
        n.min(max_bytes as u64).min(MAX_BODY_PREALLOC_BYTES as u64) as usize
    })
}

async fn read_body(resp: &mut reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    // A declared length over the cap fails before any body is read.
    if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
        return Err(format!("response exceeds {max_bytes} bytes"));
    }
    // Cap initial pre-allocation from untrusted Content-Length headers; the
    // streaming loop still enforces `max_bytes` as chunks arrive.
    let mut body = Vec::with_capacity(body_prealloc_hint(resp.content_length(), max_bytes));
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        if e.is_timeout() {
            fetch_failure(crate::FetchFailure::Timeout);
        }
        e.without_url().to_string()
    })? {
        if body.len() + chunk.len() > max_bytes {
            return Err(format!("response exceeds {max_bytes} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn response_headers(resp: &reqwest::Response) -> Vec<(String, String)> {
    resp.headers()
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|v| (k.as_str().to_string(), v.to_string()))
        })
        .collect()
}

/// Marks an escaped byte in [`header_text`]. No header value can carry it:
/// HTTP allows no control character there but the tab.
const HEADER_ESCAPE: char = '\u{1}';

/// A header value as text, without losing a byte. Text stays as it is. A
/// byte that is not part of any text comes out as [`HEADER_ESCAPE`] and two
/// hex digits, so two values that differ in any byte differ as text too.
///
/// A lossy conversion would put the same replacement character in place of
/// every such byte. Two different `ETag`s would then look alike, and a
/// check that compares them would pass for another file.
pub(crate) fn header_text(value: &[u8]) -> String {
    fn escape(out: &mut String, byte: u8) {
        out.push(HEADER_ESCAPE);
        out.push_str(&format!("{byte:02x}"));
    }
    let mut out = String::with_capacity(value.len());
    for chunk in value.utf8_chunks() {
        for c in chunk.valid().chars() {
            // Never sent by a real server. Escaped all the same, so the
            // marker only ever means "an escaped byte follows".
            if c == HEADER_ESCAPE {
                escape(&mut out, HEADER_ESCAPE as u8);
            } else {
                out.push(c);
            }
        }
        for byte in chunk.invalid() {
            escape(&mut out, *byte);
        }
    }
    out
}

/// Every header value, in order, each as [`header_text`]: a caller that
/// counts, validates or compares a header (one `Location`, one
/// `Content-Range`, the same `ETag`) cannot be fooled by a value that
/// silently disappeared or lost the bytes that told it apart.
fn response_headers_as_sent(resp: &reqwest::Response) -> Vec<(String, String)> {
    resp.headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), header_text(v.as_bytes())))
        .collect()
}

/// True when the body is sent as is (no `Content-Encoding`, or `identity`).
pub(crate) fn identity_encoded(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        .all(|(_, value)| value.trim().eq_ignore_ascii_case("identity"))
}

/// A response's body as a stream of its chunks. Whatever goes wrong while
/// reading it is [`StreamError::Body`]: a reqwest error can name the URL.
fn body_stream(resp: reqwest::Response) -> ByteStream {
    ByteStream::new(futures::stream::unfold(Some(resp), |resp| async move {
        let mut resp = resp?;
        match resp.chunk().await {
            Ok(Some(chunk)) => Some((Ok(chunk), Some(resp))),
            Ok(None) => None,
            Err(_) => Some((Err(StreamError::Body), None)),
        }
    }))
}

/// The head of a response and the address it came from. Dropping the
/// response without reading it closes the body stream: a stalled or endless
/// body costs nothing.
fn head_and_peer(
    started: BoxFuture<'static, Result<reqwest::Response, String>>,
) -> BoxFuture<'static, Result<(OutboundResponse, Option<IpAddr>), String>> {
    Box::pin(async move {
        let resp = started.await?;
        let peer = resp.remote_addr().map(|addr| addr.ip());
        Ok((
            OutboundResponse {
                status: resp.status().as_u16(),
                headers: response_headers_as_sent(&resp),
                body: Vec::new(),
            },
            peer,
        ))
    })
}

impl HttpTransport for ReqwestTransport {
    fn send_headers_no_redirect(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let sent = self.send_headers_no_redirect_with_peer(req);
        Box::pin(async move { sent.await.map(|(response, _)| response) })
    }

    fn send_headers_no_redirect_with_peer(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<(OutboundResponse, Option<IpAddr>), String>> {
        head_and_peer(Self::start_on(self.head_only.clone(), req))
    }

    fn send_headers_no_redirect_pinned(
        &self,
        req: OutboundRequest,
        pin: IpAddr,
    ) -> BoxFuture<'static, Result<(OutboundResponse, Option<IpAddr>), String>> {
        let client = match &self.streaming {
            // Only an addon transport knows a scope to hold the pin to.
            Some(streaming) if link_reachable(&req.url, streaming.scope) => {
                streaming.pinned_client(&req.url, pin)
            }
            _ => Err(StreamError::Blocked),
        };
        match client {
            Ok(client) => head_and_peer(Self::start_on(client, req)),
            Err(StreamError::Blocked) => Box::pin(async { Err(ADDON_POLICY_REFUSAL.to_string()) }),
            Err(err) => Box::pin(async move { Err(err.to_string()) }),
        }
    }

    fn open_stream(
        &self,
        req: StreamRequest,
    ) -> BoxFuture<'static, Result<StreamResponse, StreamError>> {
        let client = match &self.streaming {
            None => Err(StreamError::Unsupported),
            // Checked here, not left to the caller. The resolver that
            // filters by scope is never asked about an address literal, and
            // nothing else looks at the scheme, the login or the port.
            Some(streaming) if !link_reachable(&req.url, streaming.scope) => {
                Err(StreamError::Blocked)
            }
            Some(streaming) => match req.pin {
                None => Ok(self.head_only.clone()),
                Some(ip) => streaming.pinned_client(&req.url, ip),
            },
        };
        Box::pin(async move {
            let mut builder = client?.get(req.url);
            for (name, value) in &req.headers {
                if !name.eq_ignore_ascii_case("accept-encoding") {
                    builder = builder.header(name.as_str(), value.as_str());
                }
            }
            // No request timeout: reqwest's would cut the body off as well.
            let sent = builder.header("accept-encoding", "identity").send();
            let resp = match tokio::time::timeout(req.head_timeout, sent).await {
                Ok(Ok(resp)) => resp,
                Ok(Err(err)) if refused_by_policy(&err) => return Err(StreamError::Blocked),
                Ok(Err(_)) => return Err(StreamError::Network),
                Err(_) => return Err(StreamError::Timeout),
            };
            let headers = response_headers_as_sent(&resp);
            if resp.status().is_success() && !identity_encoded(&headers) {
                return Err(StreamError::Encoded);
            }
            Ok(StreamResponse {
                status: resp.status().as_u16(),
                headers,
                peer: resp.remote_addr().map(|addr| addr.ip()),
                body: body_stream(resp),
            })
        })
    }

    fn send_headers_only(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let started = self.start(req);
        Box::pin(async move {
            // Dropping the response without reading it closes the body stream.
            let resp = started.await?;
            Ok(OutboundResponse {
                status: resp.status().as_u16(),
                headers: response_headers(&resp),
                body: Vec::new(),
            })
        })
    }

    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        // Errors are URL-stripped in `start`: the URL may carry an injected key.
        read_capped(self.start(req), MAX_RESPONSE_BYTES)
    }

    fn send_no_redirect(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        self.send_no_redirect_capped(req, MAX_RESPONSE_BYTES)
    }

    fn send_no_redirect_capped(
        &self,
        req: OutboundRequest,
        max_bytes: usize,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        read_capped(
            Self::start_on(self.no_redirect.clone(), req),
            max_bytes.min(MAX_RESPONSE_BYTES),
        )
    }

    fn send_capped(
        &self,
        req: OutboundRequest,
        max_bytes: usize,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        read_capped(self.start(req), max_bytes.min(MAX_RESPONSE_BYTES))
    }
}

/// Maximum redirect hops followed for a plugin request.
pub(crate) const MAX_REDIRECT_HOPS: usize = 3;

/// A redirect is followed only within the hop budget and only when the next
/// hop has the *same origin* as the authorized request: scheme, normalized
/// host and effective port all match (so `https://api.x` → `https://api.x:8443`
/// or → `http://api.x` stops), and it carries no userinfo. Because credentials
/// are only ever attached to the original authorized origin, stopping on any
/// mismatch means `Authorization`/key headers never travel cross-origin.
pub(crate) fn redirect_hop_allowed(original: &Url, next: &Url, previous_hops: usize) -> bool {
    if previous_hops > MAX_REDIRECT_HOPS {
        return false;
    }
    if next.scheme() != "https" || !next.username().is_empty() || next.password().is_some() {
        return false;
    }
    let host = |u: &Url| {
        u.host_str()
            .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
    };
    original.scheme() == next.scheme()
        && host(original).is_some()
        && host(original) == host(next)
        && original.port_or_known_default() == next.port_or_known_default()
}

/// Addon redirects: within the hop budget, same scheme + host + port, no
/// userinfo. Unlike [`redirect_hop_allowed`] this keeps `http` for
/// private-network addons (the original URL already passed the scope check).
/// Hosts compare without their one trailing root dot (`host..` is another
/// host).
pub(crate) fn same_origin_hop_allowed(original: &Url, next: &Url, previous_hops: usize) -> bool {
    if previous_hops > MAX_REDIRECT_HOPS || !next.username().is_empty() || next.password().is_some()
    {
        return false;
    }
    crate::addons::same_origin(original, next)
}

/// Name lookup behind [`ScopedResolver`] (swappable in tests to simulate DNS
/// rebinding without real DNS).
pub(crate) trait Lookup: Send + Sync + 'static {
    fn lookup(&self, host: String) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>>;
}

pub(crate) struct SystemLookup;

impl Lookup for SystemLookup {
    fn lookup(&self, host: String) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
        Box::pin(async move { Ok(tokio::net::lookup_host((host.as_str(), 0)).await?.collect()) })
    }
}

/// Resolver that only returns addresses the addon's [`NetworkScope`] allows.
pub(crate) struct ScopedResolver {
    pub(crate) scope: NetworkScope,
    pub(crate) lookup: Arc<dyn Lookup>,
}

impl reqwest::dns::Resolve for ScopedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let scope = self.scope;
        let lookup = self.lookup.lookup(name.as_str().to_string());
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = lookup
                .await?
                .into_iter()
                .filter(|a| scope_allows_ip(scope, a.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(ADDON_POLICY_REFUSAL.into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Resolver of a client pinned to one address: `host` is that address and
/// nothing else resolves. The address is held to the scope like any DNS
/// answer.
struct PinnedResolver {
    scope: NetworkScope,
    host: String,
    ip: IpAddr,
}

impl reqwest::dns::Resolve for PinnedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let allowed =
            name.as_str().eq_ignore_ascii_case(&self.host) && scope_allows_ip(self.scope, self.ip);
        let addr = SocketAddr::new(self.ip, 0);
        Box::pin(async move {
            if !allowed {
                return Err(ADDON_POLICY_REFUSAL.into());
            }
            Ok(Box::new(std::iter::once(addr)) as reqwest::dns::Addrs)
        })
    }
}

struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|a| is_public_ip(a.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(format!("{host} resolved only to non-public addresses").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_response_prints_no_header_value_and_no_body() {
        let response = OutboundResponse {
            status: 302,
            headers: vec![
                (
                    "location".into(),
                    "https://cdn.example.net/SENTINELtarget".into(),
                ),
                ("set-cookie".into(), "session=SENTINELcookie".into()),
            ],
            body: b"SENTINELbody".to_vec(),
        };
        let shown = format!("{response:?}");
        assert!(!shown.contains("SENTINEL"), "{shown}");
        assert!(
            shown.contains("302") && shown.contains("location") && shown.contains("set-cookie")
        );
    }

    // Full IP-range classification lives in `velvet_proto::tests::shared_ssrf_vectors_match_is_public_ip`.

    /// Minimal HTTP/1.1 server: answers each request with `respond(path)`.
    async fn serve(respond: fn(&str, u16) -> String) -> (u16, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let mut len = 0;
                    while !buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf[len..]).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => len += n,
                        }
                    }
                    let head = String::from_utf8_lossy(&buf[..len]).to_string();
                    let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let _ = socket.write_all(respond(&path, port).as_bytes()).await;
                });
            }
        });
        (port, task)
    }

    fn ok_json(path: &str, port: u16) -> String {
        match path {
            "/hop" => format!("HTTP/1.1 302 Found\r\nlocation: http://rebind.example.com:{port}/stream/movie/tt1.json\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"),
            "/cross" => "HTTP/1.1 302 Found\r\nlocation: http://other.example.com/x\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".into(),
            // Claims a huge body it never sends: only a headers-only read returns.
            "/huge" => "HTTP/1.1 200 OK\r\ncontent-type: video/x-matroska\r\ncontent-length: 100000000\r\n\r\npartial".into(),
            // A rate limit whose body is oversized and never completes.
            "/limited" => "HTTP/1.1 503 Service Unavailable\r\nretry-after: 30\r\ncontent-length: 100000000\r\n\r\npartial".into(),
            _ => "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}".into(),
        }
    }

    /// Resolves every name to loopback: simulates a DNS-rebinding attacker.
    struct Rebind;

    impl Lookup for Rebind {
        fn lookup(&self, _host: String) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
            Box::pin(async { Ok(vec!["127.0.0.1:0".parse().unwrap()]) })
        }
    }

    fn get(port: u16, path: &str) -> OutboundRequest {
        OutboundRequest {
            method: "GET".into(),
            url: Url::parse(&format!("http://rebind.example.com:{port}{path}")).unwrap(),
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(5),
        }
    }

    /// A 429 whose body never completes still comes back (status and
    /// Retry-After, empty body) at the request's own deadline.
    #[tokio::test]
    async fn a_rate_limit_keeps_its_headers_when_the_body_stalls() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let head = b"HTTP/1.1 429 Too Many Requests\r\nretry-after: 7\r\ncontent-length: 10\r\n\r\npar";
            socket.write_all(head).await.unwrap();
            // Stall, holding the connection open.
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(socket);
        });
        let transport =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, Arc::new(Rebind))
                .unwrap();
        let mut request = get(port, "/limited-stall");
        request.timeout = Duration::from_millis(400);
        let started = std::time::Instant::now();
        let resp = transport.send_no_redirect(request).await.unwrap();
        assert_eq!((resp.status, resp.body.len()), (429, 0));
        assert!(
            resp.headers
                .iter()
                .any(|(n, v)| n == "retry-after" && v == "7")
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(
            started.elapsed() < Duration::from_millis(400) + TRANSPORT_GRACE,
            "inside the callers' guard"
        );
        server.abort();
    }

    /// The call's meter learns of a rate limit when its headers arrive: a
    /// call cancelled while the body stalls still backs off.
    #[tokio::test]
    async fn a_rate_limit_reaches_the_meter_before_the_body_even_if_the_call_is_cancelled() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let head =
                b"HTTP/1.1 429 Too Many Requests\r\nretry-after: 9\r\ncontent-length: 10\r\n\r\np";
            socket.write_all(head).await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(socket);
        });
        let transport =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, Arc::new(Rebind))
                .unwrap();
        let meter = Arc::new(crate::v2::CallMeter::default());
        let call = RESPONSE_OBSERVER.scope(
            meter.clone(),
            transport.send_no_redirect(get(port, "/limited-cancel")),
        );
        // The enclosing call gives up long before the body (or the 5 s
        // request timeout) would end.
        assert!(
            tokio::time::timeout(Duration::from_millis(300), call)
                .await
                .is_err()
        );
        let seen = meter.snapshot();
        assert!(seen.rate_limited, "{seen:?}");
        assert_eq!(seen.retry_after, Some(Duration::from_secs(9)));
        server.abort();
    }

    #[tokio::test]
    async fn no_redirect_sends_return_the_redirect_and_capped_sends_stop_early() {
        let (port, server) = serve(ok_json).await;
        let transport =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, Arc::new(Rebind))
                .unwrap();
        // The ordinary send follows the same-origin hop...
        let followed = transport.send(get(port, "/hop")).await.unwrap();
        assert_eq!(followed.status, 200);
        // ...a v2 send hands the redirect back unfollowed.
        let raw = transport.send_no_redirect(get(port, "/hop")).await.unwrap();
        assert_eq!(raw.status, 302);
        assert!(
            raw.headers
                .iter()
                .any(|(n, v)| n == "location" && v.ends_with("/stream/movie/tt1.json"))
        );
        // A smaller body budget must not re-enable redirects.
        let hop = transport
            .send_no_redirect_capped(get(port, "/hop"), 1024)
            .await
            .unwrap();
        assert_eq!(hop.status, 302);
        assert_eq!(
            transport
                .send_no_redirect_capped(get(port, "/huge"), 1024)
                .await
                .unwrap_err(),
            "response exceeds 1024 bytes"
        );
        // A body declared over the cap fails before it is read.
        let err = transport
            .send_capped(get(port, "/huge"), 1024)
            .await
            .unwrap_err();
        // A rate limit keeps its status and Retry-After whatever its body does.
        let limited = transport
            .send_capped(get(port, "/limited"), 1024)
            .await
            .unwrap();
        assert_eq!((limited.status, limited.body.len()), (503, 0));
        assert!(
            limited
                .headers
                .iter()
                .any(|(n, v)| n == "retry-after" && v == "30")
        );
        let uncapped = transport
            .send_no_redirect(get(port, "/limited"))
            .await
            .unwrap();
        assert_eq!(
            (uncapped.status, uncapped.body.len()),
            (503, 0),
            "the same under the default cap"
        );
        assert_eq!(err, "response exceeds 1024 bytes");
        server.abort();
    }

    #[tokio::test]
    async fn addon_transport_pins_dns_answers_to_the_scope() {
        let (port, server) = serve(ok_json).await;
        let public =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::Public, Arc::new(Rebind))
                .unwrap();
        let err = public
            .send(get(port, "/stream/movie/tt1.json"))
            .await
            .unwrap_err();
        assert_eq!(
            err, ADDON_POLICY_REFUSAL,
            "a rebinding answer is reported as a policy refusal"
        );
        let private =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, Arc::new(Rebind))
                .unwrap();
        let resp = private
            .send(get(port, "/stream/movie/tt1.json"))
            .await
            .unwrap();
        assert_eq!((resp.status, resp.body.as_slice()), (200, &b"{}"[..]));
        server.abort();
    }

    #[tokio::test]
    async fn addon_transport_follows_only_same_origin_redirects() {
        let (port, server) = serve(ok_json).await;
        let private =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, Arc::new(Rebind))
                .unwrap();
        assert_eq!(private.send(get(port, "/hop")).await.unwrap().status, 200);
        assert_eq!(
            private.send(get(port, "/cross")).await.unwrap().status,
            302,
            "cross-origin redirect must stop"
        );
        server.abort();
    }

    #[tokio::test]
    async fn headers_only_reads_redirect_targets_without_downloading_bodies() {
        let (port, server) = serve(ok_json).await;
        let private =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, Arc::new(Rebind))
                .unwrap();
        let redirect = private
            .send_headers_only(get(port, "/cross"))
            .await
            .unwrap();
        assert_eq!(
            redirect.status, 302,
            "a cross-origin redirect is returned, not followed"
        );
        assert!(
            redirect
                .headers
                .iter()
                .any(|(k, v)| k == "location" && v == "http://other.example.com/x")
        );
        let started = std::time::Instant::now();
        let huge = private.send_headers_only(get(port, "/huge")).await.unwrap();
        assert_eq!((huge.status, huge.body.len()), (200, 0));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            private.send(get(port, "/huge")).await.is_err(),
            "a full read of the truncated body fails"
        );
        server.abort();
    }

    /// The classifier's request: one hop, the head only. A same-origin
    /// redirect comes back unfollowed, a body that never arrives does not
    /// hold the call, and the response's own encoding and repeated headers
    /// are visible.
    #[tokio::test]
    async fn headers_no_redirect_follows_nothing_reads_no_body_and_keeps_headers_as_sent() {
        fn respond(path: &str, port: u16) -> String {
            match path {
                "/hop" => format!("HTTP/1.1 302 Found\r\nlocation: http://rebind.example.com:{port}/next\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"),
                "/twice" => "HTTP/1.1 302 Found\r\nlocation: /a\r\nlocation: /b\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".into(),
                // A film-sized body that stalls after its first bytes.
                "/stall" => "HTTP/1.1 206 Partial Content\r\ncontent-type: video/x-matroska\r\ncontent-range: bytes 0-99999999/100000000\r\ncontent-length: 100000000\r\n\r\npartial".into(),
                "/gzip" => "HTTP/1.1 206 Partial Content\r\ncontent-encoding: gzip\r\ncontent-range: bytes 0-0/5000000\r\ncontent-length: 1\r\nconnection: close\r\n\r\nx".into(),
                _ => "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}".into(),
            }
        }
        let (port, server) = serve(respond).await;
        let transport =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, Arc::new(Rebind))
                .unwrap();
        let header = |resp: &OutboundResponse, name: &str| -> Vec<String> {
            resp.headers
                .iter()
                .filter(|(n, _)| n == name)
                .map(|(_, v)| v.clone())
                .collect()
        };

        let hop = transport
            .send_headers_no_redirect(get(port, "/hop"))
            .await
            .unwrap();
        assert_eq!(hop.status, 302, "a same-origin redirect is not followed");
        assert_eq!(header(&hop, "location").len(), 1);

        let twice = transport
            .send_headers_no_redirect(get(port, "/twice"))
            .await
            .unwrap();
        assert_eq!(header(&twice, "location"), ["/a", "/b"]);

        let started = std::time::Instant::now();
        let stalled = transport
            .send_headers_no_redirect(get(port, "/stall"))
            .await
            .unwrap();
        assert_eq!((stalled.status, stalled.body.len()), (206, 0));
        assert!(started.elapsed() < Duration::from_secs(2));

        let gzip = transport
            .send_headers_no_redirect(get(port, "/gzip"))
            .await
            .unwrap();
        assert_eq!(header(&gzip, "content-encoding"), ["gzip"]);
        assert_eq!(header(&gzip, "content-length"), ["1"]);
        // The ordinary clients decode gzip and drop both headers.
        let decoded = transport
            .send_headers_only(get(port, "/gzip"))
            .await
            .unwrap();
        assert!(header(&decoded, "content-encoding").is_empty());
        server.abort();
    }

    // -----------------------------------------------------------------
    // Streamed responses
    // -----------------------------------------------------------------

    /// A server whose `respond(request head, socket)` writes whatever it
    /// likes, so a test decides the framing and when the body moves.
    async fn serve_raw<F, Fut>(respond: F) -> (u16, tokio::task::JoinHandle<()>)
    where
        F: Fn(String, tokio::net::TcpStream) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let respond = Arc::new(respond);
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let respond = respond.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let mut len = 0;
                    while !buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                        match socket.read(&mut buf[len..]).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => len += n,
                        }
                    }
                    respond(String::from_utf8_lossy(&buf[..len]).to_string(), socket).await;
                });
            }
        });
        (port, task)
    }

    fn private_transport() -> ReqwestTransport {
        ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, Arc::new(Rebind))
            .unwrap()
    }

    #[tokio::test]
    async fn addon_scrapes_do_not_ask_for_privileged_aiostreams_metadata() {
        use tokio::io::AsyncWriteExt;
        let (port, server) = serve_raw(|head, mut socket| async move {
            let agent = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
                .map(|(_, value)| value.trim())
                .unwrap();
            assert!(!agent.starts_with("AIO"));
            assert!(agent.starts_with("Velvet/"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}")
                .await
                .unwrap();
        })
        .await;
        private_transport()
            .send(get(port, "/stream/movie/tt0111161.json"))
            .await
            .unwrap();
        server.abort();
    }

    fn stream_of(port: u16, path: &str) -> StreamRequest {
        StreamRequest {
            url: Url::parse(&format!("http://rebind.example.com:{port}{path}")).unwrap(),
            headers: Vec::new(),
            head_timeout: Duration::from_secs(5),
            pin: None,
        }
    }

    async fn read_all(mut body: ByteStream) -> Result<Vec<u8>, StreamError> {
        use futures::StreamExt;
        let mut out = Vec::new();
        while let Some(chunk) = body.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }

    fn request_path(head: &str) -> &str {
        head.split_whitespace().nth(1).unwrap_or("/")
    }

    /// The head comes back with the body unread, a redirect is handed back
    /// instead of followed, and the request carries only what it was given.
    #[tokio::test]
    async fn a_stream_returns_the_head_and_the_unread_body_and_follows_nothing() {
        use tokio::io::AsyncWriteExt;
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let (port, server) = serve_raw({
            let seen = seen.clone();
            move |head, mut socket| {
                seen.lock().unwrap().push(head.clone());
                async move {
                    let reply = match request_path(&head) {
                        "/hop" => "HTTP/1.1 302 Found\r\nlocation: /film\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string(),
                        _ => "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 2-5/10\r\ncontent-length: 4\r\nset-cookie: a=b\r\nconnection: close\r\n\r\ncdef".to_string(),
                    };
                    let _ = socket.write_all(reply.as_bytes()).await;
                }
            }
        })
        .await;
        let transport = private_transport();

        let mut request = stream_of(port, "/film");
        request.headers = vec![
            ("range".into(), "bytes=2-5".into()),
            // Never honoured: the bytes relayed must be the file's own.
            ("Accept-Encoding".into(), "gzip".into()),
        ];
        let opened = transport.open_stream(request).await.unwrap();
        assert_eq!(opened.status, 206);
        assert_eq!(opened.peer, Some("127.0.0.1".parse().unwrap()));
        assert!(
            opened
                .headers
                .iter()
                .any(|(n, v)| n == "content-range" && v == "bytes 2-5/10")
        );
        assert_eq!(read_all(opened.body).await.unwrap(), b"cdef");

        let hop = transport
            .open_stream(stream_of(port, "/hop"))
            .await
            .unwrap();
        assert_eq!(hop.status, 302, "handed back, not followed");
        // A second request: a cookie from the first is not replayed.
        let again = transport
            .open_stream(stream_of(port, "/film"))
            .await
            .unwrap();
        assert_eq!(again.status, 206);

        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 3, "one request each, the redirect not followed");
        let first = seen[0].to_ascii_lowercase();
        assert!(first.starts_with("get /film "), "{first}");
        assert!(first.contains("\r\nrange: bytes=2-5\r\n"), "{first}");
        assert!(
            first.contains("\r\naccept-encoding: identity\r\n"),
            "{first}"
        );
        assert!(first.contains("\r\nuser-agent: velvet/"), "{first}");
        for head in &seen {
            let head = head.to_ascii_lowercase();
            for absent in ["gzip", "\r\ncookie:", "\r\nreferer:", "\r\nauthorization:"] {
                assert!(!head.contains(absent), "{absent} in {head}");
            }
        }
        server.abort();
    }

    /// A successful body in any other encoding is refused. An encoded error
    /// page is still an error page: its status decides, its body is never
    /// used.
    #[tokio::test]
    async fn an_encoded_body_is_refused() {
        use tokio::io::AsyncWriteExt;
        let (port, server) = serve_raw(|head, mut socket| async move {
            let status = match request_path(&head) {
                "/gzip" => "206 Partial Content\r\ncontent-range: bytes 0-0/9000000",
                "/br" => "200 OK",
                "/identity" => "206 Partial Content\r\ncontent-range: bytes 0-0/9000000\r\ncontent-encoding: identity",
                _ => "404 Not Found",
            };
            let encoding = match request_path(&head) {
                "/br" => "\r\ncontent-encoding: br",
                "/identity" => "",
                _ => "\r\ncontent-encoding: gzip",
            };
            let reply = format!(
                "HTTP/1.1 {status}{encoding}\r\ncontent-length: 1\r\nconnection: close\r\n\r\nx"
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        })
        .await;
        let transport = private_transport();
        for path in ["/gzip", "/br"] {
            let err = transport
                .open_stream(stream_of(port, path))
                .await
                .unwrap_err();
            assert_eq!(err, StreamError::Encoded, "{path}");
        }
        let plain = transport
            .open_stream(stream_of(port, "/identity"))
            .await
            .unwrap();
        assert_eq!(read_all(plain.body).await.unwrap(), b"x");
        let missing = transport
            .open_stream(stream_of(port, "/missing"))
            .await
            .unwrap();
        assert_eq!(missing.status, 404);
        server.abort();
    }

    /// The deadline is for the head. A body that takes longer than it keeps
    /// arriving, and a head that never comes is a timeout.
    #[tokio::test]
    async fn the_head_deadline_does_not_cover_the_body() {
        use futures::StreamExt;
        use tokio::io::AsyncWriteExt;
        let release = Arc::new(tokio::sync::Notify::new());
        let (port, server) = serve_raw({
            let release = release.clone();
            move |head, mut socket| {
                let release = release.clone();
                async move {
                    if request_path(&head) == "/silent" {
                        release.notified().await;
                        return;
                    }
                    let head = "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 0-5/6\r\ncontent-length: 6\r\nconnection: close\r\n\r\nabc";
                    socket.write_all(head.as_bytes()).await.unwrap();
                    release.notified().await;
                    let _ = socket.write_all(b"def").await;
                }
            }
        })
        .await;
        let transport = private_transport();
        const HEAD_WAIT: Duration = Duration::from_millis(150);

        let mut request = stream_of(port, "/film");
        request.head_timeout = HEAD_WAIT;
        let mut opened = transport.open_stream(request).await.unwrap();
        assert_eq!(opened.body.next().await.unwrap().unwrap(), "abc");
        // Well past the head's deadline, the rest still arrives.
        tokio::time::sleep(HEAD_WAIT * 3).await;
        release.notify_one();
        assert_eq!(opened.body.next().await.unwrap().unwrap(), "def");
        assert!(opened.body.next().await.is_none());

        let mut request = stream_of(port, "/silent");
        request.head_timeout = HEAD_WAIT;
        let started = std::time::Instant::now();
        let err = transport.open_stream(request).await.unwrap_err();
        assert_eq!(err, StreamError::Timeout);
        assert!(started.elapsed() < Duration::from_secs(2));
        release.notify_one();
        server.abort();
    }

    /// A body that breaks off is one fixed error, with nothing of the
    /// request in it, after the bytes that did arrive.
    #[tokio::test]
    async fn a_broken_body_is_a_fixed_error() {
        use futures::StreamExt;
        use tokio::io::AsyncWriteExt;
        let (port, server) = serve_raw(|_, mut socket| async move {
            let reply = "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 0-99/100\r\ncontent-length: 100\r\n\r\nonly-this";
            let _ = socket.write_all(reply.as_bytes()).await;
            // Closing here leaves 91 promised bytes unsent.
        })
        .await;
        let transport = private_transport();
        let mut opened = transport
            .open_stream(stream_of(port, "/SENTINELpath?key=SENTINELquery"))
            .await
            .unwrap();
        let mut got = Vec::new();
        let err = loop {
            match opened.body.next().await {
                Some(Ok(chunk)) => got.extend_from_slice(&chunk),
                Some(Err(err)) => break err,
                None => panic!("a short body must not end cleanly"),
            }
        };
        assert_eq!(got, b"only-this");
        assert_eq!(err, StreamError::Body);
        assert!(
            opened.body.next().await.is_none(),
            "nothing after the error"
        );
        let shown = format!("{err} {err:?} {opened:?}");
        assert!(
            !shown.contains("SENTINEL") && !shown.contains("rebind") && !shown.contains("127."),
            "{shown}"
        );
        server.abort();
    }

    /// Counts lookups and answers with the IPv6 loopback, where the test
    /// server (bound to 127.0.0.1) does not listen.
    struct Elsewhere(std::sync::atomic::AtomicUsize);

    impl Lookup for Elsewhere {
        fn lookup(&self, _host: String) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(vec!["[::1]:0".parse().unwrap()]) })
        }
    }

    /// A pinned request goes to its address without asking the resolver,
    /// and a pin the scope forbids is refused before anything is sent.
    #[tokio::test]
    async fn a_pinned_stream_connects_to_its_address_only() {
        use tokio::io::AsyncWriteExt;
        let (port, server) = serve_raw(|_, mut socket| async move {
            let reply = "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 0-0/9000000\r\ncontent-length: 1\r\nconnection: close\r\n\r\nx";
            let _ = socket.write_all(reply.as_bytes()).await;
        })
        .await;
        let lookup = Arc::new(Elsewhere(Default::default()));
        let asked = || lookup.0.load(std::sync::atomic::Ordering::SeqCst);
        let transport =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, lookup.clone())
                .unwrap();
        let loopback: IpAddr = "127.0.0.1".parse().unwrap();

        for _ in 0..2 {
            let mut pinned = stream_of(port, "/film");
            pinned.pin = Some(loopback);
            let opened = transport.open_stream(pinned).await.unwrap();
            assert_eq!((opened.status, opened.peer), (206, Some(loopback)));
        }
        assert_eq!(asked(), 0, "a pinned request never resolves the name");

        // Link-local (cloud metadata) is outside even the private scope.
        let mut forbidden = stream_of(port, "/film");
        forbidden.pin = Some("169.254.169.254".parse().unwrap());
        assert_eq!(
            transport.open_stream(forbidden).await.unwrap_err(),
            StreamError::Blocked
        );
        // A public-only transport may not be pinned to a private address.
        let public =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::Public, lookup.clone()).unwrap();
        let mut private_pin = stream_of(port, "/film");
        private_pin.pin = Some(loopback);
        assert_eq!(
            public.open_stream(private_pin).await.unwrap_err(),
            StreamError::Blocked
        );
        assert_eq!(asked(), 0);

        // Unpinned, the same request follows the resolver (to nowhere), and
        // an answer the scope forbids is a refusal.
        assert_eq!(
            transport
                .open_stream(stream_of(port, "/film"))
                .await
                .unwrap_err(),
            StreamError::Network
        );
        assert_eq!(asked(), 1);
        assert_eq!(
            public
                .open_stream(stream_of(port, "/film"))
                .await
                .unwrap_err(),
            StreamError::Blocked
        );
        server.abort();
    }

    /// A server that counts the connections made to it and answers each
    /// request with one byte of a film.
    async fn counting_server() -> (
        u16,
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = connections.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = socket.read(&mut buf).await;
                    let reply = "HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 0-0/9000000\r\ncontent-length: 1\r\nconnection: close\r\n\r\nx";
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        (port, connections, task)
    }

    /// `open_stream` holds the URL to its own scope, whoever calls it and
    /// whether or not a pin comes with it. The resolver that filters by
    /// scope never sees an address literal, and nothing else looks at the
    /// scheme, the login or the port: so a URL the scope does not allow is
    /// refused here, before a name is looked up or a connection made.
    #[tokio::test]
    async fn a_stream_refuses_a_url_its_scope_does_not_allow_before_connecting() {
        let (port, connections, server) = counting_server().await;
        let lookup = Arc::new(Elsewhere(Default::default()));
        let public =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::Public, lookup.clone()).unwrap();
        let private =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, lookup.clone())
                .unwrap();
        let stream = |url: String| StreamRequest {
            url: Url::parse(&url).unwrap(),
            headers: Vec::new(),
            head_timeout: Duration::from_secs(5),
            pin: None,
        };
        let on_public = [
            // The cloud metadata address, and its other spellings.
            "https://169.254.169.254/latest/meta-data".to_string(),
            "https://[fd00:ec2::254]/latest".to_string(),
            "https://[::ffff:169.254.169.254]/latest".to_string(),
            // Loopback and the home network, as literals.
            format!("https://127.0.0.1:{port}/film"),
            format!("http://127.0.0.1:{port}/film"),
            format!("https://[::1]:{port}/film"),
            "https://192.168.1.20/film".to_string(),
            "https://localhost/film".to_string(),
            // Plain http, even to a public name.
            format!("http://rebind.example.com:{port}/film"),
            // A login, and a port that is none.
            "https://user:secret@cdn.example.com/film".to_string(),
            "https://user@cdn.example.com/film".to_string(),
            "https://cdn.example.com:0/film".to_string(),
        ];
        for url in &on_public {
            let started = std::time::Instant::now();
            let err = public.open_stream(stream(url.clone())).await.unwrap_err();
            assert_eq!(err, StreamError::Blocked, "{url}");
            assert!(started.elapsed() < Duration::from_secs(1), "{url}");
        }
        // The private-network opt-in allows http and the home network. It
        // still does not reach the metadata address, send a login or use
        // port 0.
        let on_private = [
            "http://169.254.169.254/latest/meta-data".to_string(),
            "http://[fe80::1]/film".to_string(),
            "http://100.100.100.200/latest".to_string(),
            format!("http://user:secret@127.0.0.1:{port}/film"),
            "http://127.0.0.1:0/film".to_string(),
            "ftp://127.0.0.1/film".to_string(),
        ];
        for url in &on_private {
            let err = private.open_stream(stream(url.clone())).await.unwrap_err();
            assert_eq!(err, StreamError::Blocked, "{url}");
        }
        // A pin does not excuse the URL it comes with.
        let mut pinned = stream(format!("http://user:secret@rebind.example.com:{port}/film"));
        pinned.pin = Some("127.0.0.1".parse().unwrap());
        assert_eq!(
            private.open_stream(pinned).await.unwrap_err(),
            StreamError::Blocked
        );
        let mut pinned = stream(format!("http://rebind.example.com:{port}/film"));
        pinned.pin = Some("127.0.0.1".parse().unwrap());
        assert_eq!(
            public.open_stream(pinned).await.unwrap_err(),
            StreamError::Blocked
        );

        let made = std::sync::atomic::Ordering::SeqCst;
        assert_eq!(connections.load(made), 0, "no connection was made");
        assert_eq!(lookup.0.load(made), 0, "and no name was looked up");

        // The same loopback address is fine where the scope allows it.
        let opened = private
            .open_stream(stream(format!("http://127.0.0.1:{port}/film")))
            .await
            .unwrap();
        assert_eq!(opened.status, 206);
        assert_eq!(connections.load(made), 1);
        server.abort();
    }

    /// A pinned probe goes to its address without asking the resolver, and
    /// is refused where a pinned stream would be.
    #[tokio::test]
    async fn a_pinned_probe_connects_to_its_address_only() {
        let (port, connections, server) = counting_server().await;
        let lookup = Arc::new(Elsewhere(Default::default()));
        let made = std::sync::atomic::Ordering::SeqCst;
        let private =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, lookup.clone())
                .unwrap();
        let loopback: IpAddr = "127.0.0.1".parse().unwrap();

        let (head, peer) = private
            .send_headers_no_redirect_pinned(get(port, "/play/1"), loopback)
            .await
            .unwrap();
        assert_eq!(
            (head.status, head.body.len(), peer),
            (206, 0, Some(loopback))
        );
        assert_eq!(
            lookup.0.load(made),
            0,
            "a pinned probe never resolves the name"
        );
        assert_eq!(connections.load(made), 1);

        // Unpinned, the same request follows the resolver, to nowhere.
        assert!(
            private
                .send_headers_no_redirect_with_peer(get(port, "/play/1"))
                .await
                .is_err()
        );
        assert_eq!(lookup.0.load(made), 1);

        // A pin the scope forbids, a URL it forbids, an address literal
        // (which is its own pin), and transports that hold no scope at all.
        let refused = |sent: Result<(OutboundResponse, Option<IpAddr>), String>| {
            assert_eq!(sent.unwrap_err(), ADDON_POLICY_REFUSAL);
        };
        refused(
            private
                .send_headers_no_redirect_pinned(
                    get(port, "/play/1"),
                    "169.254.169.254".parse().unwrap(),
                )
                .await,
        );
        let mut login = get(port, "/play/1");
        login.url = Url::parse(&format!("http://user:secret@rebind.example.com:{port}/")).unwrap();
        refused(
            private
                .send_headers_no_redirect_pinned(login, loopback)
                .await,
        );
        let mut literal = get(port, "/play/1");
        literal.url = Url::parse(&format!("http://127.0.0.1:{port}/play/1")).unwrap();
        refused(
            private
                .send_headers_no_redirect_pinned(literal, loopback)
                .await,
        );
        let public =
            ReqwestTransport::for_addons_with_lookup(NetworkScope::Public, lookup.clone()).unwrap();
        refused(
            public
                .send_headers_no_redirect_pinned(get(port, "/play/1"), loopback)
                .await,
        );
        refused(
            ReqwestTransport::new()
                .unwrap()
                .send_headers_no_redirect_pinned(get(port, "/play/1"), loopback)
                .await,
        );
        let buffered = BufferOnly(Default::default());
        refused(
            buffered
                .send_headers_no_redirect_pinned(get(port, "/play/1"), loopback)
                .await,
        );
        assert_eq!(buffered.0.load(made), 0, "nothing was sent");
        assert_eq!(connections.load(made), 1, "none of these connected");
        assert_eq!(lookup.0.load(made), 1);
        server.abort();
    }

    #[test]
    fn header_text_keeps_text_and_escapes_every_other_byte_one_to_one() {
        // Text, ASCII or not, is itself.
        for text in [
            "bytes 0-0/10",
            "\"abc\"",
            "W/\"é\"",
            "",
            "tab\there",
            "\u{FFFD}",
        ] {
            assert_eq!(header_text(text.as_bytes()), text);
        }
        // Anything else is escaped byte by byte, in place.
        assert_eq!(header_text(b"\"\xff\xfe\""), "\"\u{1}ff\u{1}fe\"");
        assert_eq!(header_text(b"a\xc3"), "a\u{1}c3", "a sequence cut short");
        assert_eq!(header_text(b"\xc3\xa9\xe9"), "é\u{1}e9");
        // Values that differ in any byte differ as text, where a lossy
        // conversion makes them the same.
        let values: [&[u8]; 7] = [
            b"\"\xff\"",
            b"\"\xfe\"",
            b"\"\xff\xff\"",
            b"\"\xc3\xa9\"",
            b"\"\xe9\"",
            b"\"\xef\xbf\xbd\"",
            b"\"\x01ff\"",
        ];
        for (n, one) in values.iter().enumerate() {
            for other in &values[n + 1..] {
                assert_ne!(header_text(one), header_text(other), "{one:?} {other:?}");
            }
        }
        assert_eq!(
            String::from_utf8_lossy(values[0]),
            String::from_utf8_lossy(values[1]),
            "what the lossy conversion did"
        );
        // The marker itself never passes for an escape it did not make.
        assert_eq!(header_text(b"\x01ff"), "\u{1}01ff");
        assert_ne!(header_text(b"\x01ff"), header_text(b"\xff"));
    }

    /// Header bytes that are not text reach the caller of a probe and of a
    /// stream alike: two `ETag`s that differ only in such a byte are still
    /// two tags, and a repeated one still comes back twice.
    #[tokio::test]
    async fn header_bytes_that_are_not_text_survive_a_probe_and_a_stream() {
        use tokio::io::AsyncWriteExt;
        let (port, server) = serve_raw(|head, mut socket| async move {
            let tag: &[u8] = match request_path(&head) {
                "/one" => b"etag: \"\xff\xfe\"\r\n",
                "/two" => b"etag: \"\xff\xfd\"\r\n",
                "/twice" => b"etag: \"a\"\r\nETag: \"a\"\r\n",
                _ => b"",
            };
            let mut reply =
                b"HTTP/1.1 206 Partial Content\r\ncontent-range: bytes 0-0/9000000\r\n".to_vec();
            reply.extend_from_slice(tag);
            reply.extend_from_slice(b"content-length: 1\r\nconnection: close\r\n\r\nx");
            let _ = socket.write_all(&reply).await;
        })
        .await;
        let transport = private_transport();
        let tags = |headers: &[(String, String)]| -> Vec<String> {
            headers
                .iter()
                .filter(|(name, _)| name == "etag")
                .map(|(_, value)| value.clone())
                .collect()
        };
        let mut seen = Vec::new();
        for path in ["/one", "/two", "/twice", "/none"] {
            let (probed, _) = transport
                .send_headers_no_redirect_with_peer(get(port, path))
                .await
                .unwrap();
            let streamed = transport.open_stream(stream_of(port, path)).await.unwrap();
            assert_eq!(tags(&probed.headers), tags(&streamed.headers), "{path}");
            seen.push((
                tags(&streamed.headers),
                crate::addons::strong_etag(&streamed.headers),
            ));
        }
        assert_eq!(seen[0].0, ["\"\u{1}ff\u{1}fe\""]);
        assert_eq!(seen[1].0, ["\"\u{1}ff\u{1}fd\""]);
        let (one, two) = (seen[0].1.unwrap(), seen[1].1.unwrap());
        assert!(
            one.is_some() && two.is_some() && one != two,
            "two different tags"
        );
        assert_eq!(seen[2].0.len(), 2, "a repeated tag comes back twice");
        assert!(seen[2].1.is_err(), "and is not a tag to go by");
        assert_eq!(seen[3].1, Ok(None));
        server.abort();
    }

    /// A transport that only buffers.
    struct BufferOnly(std::sync::atomic::AtomicUsize);

    impl HttpTransport for BufferOnly {
        fn send(
            &self,
            _req: OutboundRequest,
        ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async {
                Ok(OutboundResponse {
                    status: 206,
                    headers: vec![("content-range".into(), "bytes 0-0/9000000".into())],
                    body: b"x".to_vec(),
                })
            })
        }
    }

    /// Streaming is never improvised from a buffered send: a transport that
    /// does not implement it refuses, and so does the plugin transport.
    #[tokio::test]
    async fn a_transport_that_does_not_stream_refuses() {
        let buffered = BufferOnly(Default::default());
        let err = buffered
            .open_stream(stream_of(1, "/film"))
            .await
            .unwrap_err();
        assert_eq!(err, StreamError::Unsupported);
        assert_eq!(
            buffered.0.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "nothing was sent"
        );
        // The headers-only default still works, and knows no address.
        let (head, peer) = buffered
            .send_headers_no_redirect_with_peer(get(1, "/film"))
            .await
            .unwrap();
        assert_eq!((head.status, head.body.len(), peer), (206, 0, None));

        let plugins = ReqwestTransport::new().unwrap();
        let err = plugins
            .open_stream(stream_of(1, "/film"))
            .await
            .unwrap_err();
        assert_eq!(err, StreamError::Unsupported);
    }

    /// The classifier's probe reports who answered.
    #[tokio::test]
    async fn a_headers_only_probe_reports_the_address_that_answered() {
        let (port, server) = serve(ok_json).await;
        let (head, peer) = private_transport()
            .send_headers_no_redirect_with_peer(get(port, "/huge"))
            .await
            .unwrap();
        assert_eq!((head.status, head.body.len()), (200, 0));
        assert_eq!(peer, Some("127.0.0.1".parse().unwrap()));
        server.abort();
    }

    #[test]
    fn a_stream_request_prints_no_path_and_no_header_value() {
        let request = StreamRequest {
            url: Url::parse("https://aio.example.com/api/v1/engine/stream/SENTINELtoken/f.mkv")
                .unwrap(),
            headers: vec![("range".into(), "bytes=SENTINELrange".into())],
            head_timeout: Duration::from_secs(1),
            pin: Some("192.168.77.9".parse().unwrap()),
        };
        let shown = format!("{request:?}");
        assert!(
            !shown.contains("SENTINEL") && !shown.contains("192.168.77.9"),
            "{shown}"
        );
        assert!(shown.contains("https://aio.example.com") && shown.contains("range"));
    }

    #[test]
    fn outbound_request_debug_hides_path_query_and_header_values() {
        let req = OutboundRequest {
            method: "GET".into(),
            url: Url::parse("https://aio.example.com/stremio/SECRETBLOB/stream?apikey=KEY123")
                .unwrap(),
            headers: vec![("authorization".into(), "Bearer TOKEN456".into())],
            body: Some(b"x".to_vec()),
            timeout: Duration::from_secs(1),
        };
        let rendered = format!("{req:?}");
        for secret in ["SECRETBLOB", "KEY123", "TOKEN456"] {
            assert!(!rendered.contains(secret), "{rendered}");
        }
        assert!(rendered.contains("https://aio.example.com") && rendered.contains("authorization"));
    }

    #[test]
    fn same_origin_hops_keep_scheme_host_and_port() {
        let orig = Url::parse("http://192.168.1.20:8000/cfg/stream/movie/tt1.json").unwrap();
        assert!(same_origin_hop_allowed(
            &orig,
            &Url::parse("http://192.168.1.20:8000/other").unwrap(),
            1
        ));
        for bad in [
            "https://192.168.1.20:8000/x",
            "http://192.168.1.21:8000/x",
            "http://192.168.1.20:8001/x",
            "http://169.254.169.254/latest",
            "http://u:p@192.168.1.20:8000/x",
        ] {
            assert!(
                !same_origin_hop_allowed(&orig, &Url::parse(bad).unwrap(), 1),
                "{bad}"
            );
        }
        assert!(!same_origin_hop_allowed(
            &orig,
            &orig,
            MAX_REDIRECT_HOPS + 1
        ));
    }

    #[test]
    fn redirects_require_same_scheme_host_and_port() {
        let orig = Url::parse("https://api.real-debrid.com/rest/1.0/torrents/info/1").unwrap();
        let ok = Url::parse("https://API.real-debrid.com./rest/1.0/torrents/info/2").unwrap();
        let ok_port = Url::parse("https://api.real-debrid.com:443/x").unwrap();
        assert!(redirect_hop_allowed(&orig, &ok, 1));
        assert!(redirect_hop_allowed(&orig, &ok_port, 1));
        for bad in [
            "https://api.real-debrid.com:8443/x",
            "http://api.real-debrid.com/x",
            "https://evil.example.com/x",
            "https://user:pw@api.real-debrid.com/x",
            "https://real-debrid.com/x",
        ] {
            assert!(
                !redirect_hop_allowed(&orig, &Url::parse(bad).unwrap(), 1),
                "{bad} must stop"
            );
        }
        assert!(!redirect_hop_allowed(&orig, &ok, MAX_REDIRECT_HOPS + 1));
    }

    #[test]
    fn body_prealloc_hint_caps_untrusted_content_length() {
        assert_eq!(body_prealloc_hint(None, MAX_RESPONSE_BYTES), 0);
        assert_eq!(body_prealloc_hint(Some(128), MAX_RESPONSE_BYTES), 128);
        assert_eq!(body_prealloc_hint(Some(4096), 1024), 1024);
        assert_eq!(
            body_prealloc_hint(Some(MAX_RESPONSE_BYTES as u64), MAX_RESPONSE_BYTES),
            MAX_BODY_PREALLOC_BYTES
        );
        assert_eq!(
            body_prealloc_hint(Some(u64::MAX), MAX_RESPONSE_BYTES),
            MAX_BODY_PREALLOC_BYTES
        );
    }
}
