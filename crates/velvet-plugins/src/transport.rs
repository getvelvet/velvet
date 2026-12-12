//! Outbound HTTP transport behind the capability-gated host import.
//!
//! Policy (allowlist, credential injection, redaction) is enforced before a
//! request reaches a transport, so tests can swap in a deterministic mock
//! transport without weakening any of the checks.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use url::Url;
use velvet_proto::net::is_public_ip;

use crate::addons::{NetworkScope, scope_allows_ip};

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

    /// One request, no redirect followed, no body read: only the status and
    /// headers come back, with automatic content decoding off so
    /// `Content-Encoding` and `Content-Length` are seen as the server sent
    /// them. Every header value is kept (a repeated `Location` comes back
    /// twice; a value that is not text comes back with replacement
    /// characters instead of vanishing). Used to classify an addon playback
    /// link one hop at a time, where a body can be a whole film.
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
    /// `no_redirect` with automatic gzip decoding off as well, so a
    /// response's own `Content-Encoding` and `Content-Length` survive
    /// ([`HttpTransport::send_headers_no_redirect`]).
    head_only: reqwest::Client,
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
        let head_only = base_client_builder(resolver)
            .redirect(reqwest::redirect::Policy::none())
            .no_gzip()
            .build()?;
        Ok(Self {
            client,
            no_redirect,
            head_only,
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
        let head_only = base_client_builder(resolver)
            .redirect(reqwest::redirect::Policy::none())
            .no_gzip()
            .build()?;
        Ok(Self {
            client,
            no_redirect,
            head_only,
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
            builder.send().await.map_err(|e| {
                if refused_by_policy(&e) {
                    ADDON_POLICY_REFUSAL.to_string()
                } else {
                    e.without_url().to_string()
                }
            })
        })
    }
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
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| e.without_url().to_string())?
    {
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

/// Every header value, in order. Values that are not text are kept with
/// replacement characters, so a caller that counts or validates a header
/// (one `Location`, one `Content-Range`) cannot be fooled by a value that
/// would otherwise silently disappear.
fn response_headers_lossy(resp: &reqwest::Response) -> Vec<(String, String)> {
    resp.headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_string(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect()
}

impl HttpTransport for ReqwestTransport {
    fn send_headers_no_redirect(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let started = Self::start_on(self.head_only.clone(), req);
        Box::pin(async move {
            // Dropping the response without reading it closes the body
            // stream: a stalled or endless body costs nothing.
            let resp = started.await?;
            Ok(OutboundResponse {
                status: resp.status().as_u16(),
                headers: response_headers_lossy(&resp),
                body: Vec::new(),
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
        read_capped(
            Self::start_on(self.no_redirect.clone(), req),
            MAX_RESPONSE_BYTES,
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
