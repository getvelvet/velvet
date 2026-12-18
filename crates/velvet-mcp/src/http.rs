//! Opt-in MCP Streamable HTTP transport (`POST /mcp`, stateless, loopback-by-default).
//!
//! Security model:
//! - Inbound authentication is mandatory (`Authorization: Bearer <token>`), checked in
//!   constant time via precomputed SHA-256 digests before any request body is read or
//!   any Brain request runs.
//! - `Origin` is validated on every `/mcp` request (absent or strict loopback only) to
//!   block cross-origin browser requests and DNS-rebinding attacks while allowing
//!   non-browser clients and gateways through reverse proxies that preserve external
//!   `Host` headers.
//! - Every `/mcp` response carries `Cache-Control: no-store` and no permissive CORS headers.
//! - Connections are bounded, header/body/request reads are time-bounded, and graceful
//!   shutdown severs stalled clients after its drain grace expires.
//! - Closing a connection is a bounded RFC 9112 §9.6 lingering close: FIN first, then
//!   unread request bytes are discarded (never buffered) for at most [`LINGER_TIMEOUT`] /
//!   [`LINGER_MAX_BYTES`], so early 413/408 responses reach clients that are still
//!   transmitting instead of being destroyed by a TCP RST (Windows `WSAECONNABORTED`).

use crate::{HttpProtocolVersion, McpConfig, McpServer, RpcOutcome, is_loopback};
use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::{
    Router,
    body::Body,
    extract::{ConnectInfo, DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::Response,
    routing::any,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    future::Future,
    io,
    net::{Ipv4Addr, SocketAddr},
    path::Path,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll, ready},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{Notify, OwnedSemaphorePermit, Semaphore, watch},
    time::{Instant, Sleep},
};
use url::Url;

pub const MCP_ENDPOINT_PATH: &str = "/mcp";
pub const MAX_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
pub const MIN_MCP_TOKEN_LEN: usize = 32;
pub const MAX_MCP_TOKEN_LEN: usize = 1024;
pub const MAX_MCP_TOKEN_FILE_BYTES: u64 = 4096;

/// Upper bound on how long a closing connection keeps discarding unread request bytes
/// after sending FIN. Fixed from the moment of shutdown; trickled bytes never extend it.
const LINGER_TIMEOUT: Duration = Duration::from_secs(2);
/// Upper bound on unread request bytes discarded during a lingering close: enough to
/// absorb an oversized body rejected from its `Content-Length` header plus socket buffers.
const LINGER_MAX_BYTES: usize = 2 * MAX_HTTP_BODY_BYTES;
const LINGER_SCRATCH_BYTES: usize = 8 * 1024;

const DEFAULT_MAX_CONNECTIONS: usize = 128;
const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 64;
const DEFAULT_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_IDLE_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(60);
const DEFAULT_BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const SEVER_GRACE: Duration = Duration::from_secs(1);

const MCP_PROTOCOL_VERSION_HEADER: &str = "mcp-protocol-version";
const BEARER_CHALLENGE: &str = r#"Bearer realm="velvet-mcp""#;

/// Tunable bounds and timeouts for the MCP Streamable HTTP server.
#[derive(Debug, Clone, Copy)]
pub struct HttpServerOptions {
    pub max_connections: usize,
    pub max_concurrent_requests: usize,
    pub header_read_timeout: Duration,
    pub idle_keepalive_timeout: Duration,
    pub body_read_timeout: Duration,
    pub request_timeout: Duration,
    pub shutdown_grace: Duration,
}

impl Default for HttpServerOptions {
    fn default() -> Self {
        Self {
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_concurrent_requests: DEFAULT_MAX_CONCURRENT_REQUESTS,
            header_read_timeout: DEFAULT_HEADER_READ_TIMEOUT,
            idle_keepalive_timeout: DEFAULT_IDLE_KEEPALIVE_TIMEOUT,
            body_read_timeout: DEFAULT_BODY_READ_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
        }
    }
}

/// Pre-hashed inbound MCP HTTP bearer token.
///
/// Storing only the SHA-256 digest avoids retaining the plaintext secret in memory
/// and eliminates length side channels during constant-time comparison.
#[derive(Clone)]
pub struct McpHttpToken {
    digest: [u8; 32],
}

impl std::fmt::Debug for McpHttpToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("McpHttpToken([REDACTED])")
    }
}

impl McpHttpToken {
    /// Validate and hash an inbound MCP HTTP bearer token.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        ensure!(
            !trimmed.is_empty(),
            "MCP HTTP bearer token must not be empty"
        );
        ensure!(
            trimmed.len() >= MIN_MCP_TOKEN_LEN,
            "MCP HTTP bearer token must be at least {MIN_MCP_TOKEN_LEN} characters (for example: openssl rand -hex 32)"
        );
        ensure!(
            trimmed.len() <= MAX_MCP_TOKEN_LEN,
            "MCP HTTP bearer token must be at most {MAX_MCP_TOKEN_LEN} characters"
        );
        ensure!(
            trimmed.bytes().all(is_token_byte),
            "MCP HTTP bearer token must contain only visible ASCII characters without whitespace"
        );
        Ok(Self {
            digest: Sha256::digest(trimmed.as_bytes()).into(),
        })
    }

    /// Constant-time comparison against a presented bearer token.
    pub fn matches(&self, candidate: &str) -> bool {
        let digest: [u8; 32] = Sha256::digest(candidate.as_bytes()).into();
        bool::from(self.digest.ct_eq(&digest))
    }

    /// Ensure the inbound MCP token is independent of outbound Brain credentials.
    pub fn ensure_distinct_from_outbound(
        &self,
        config: &McpConfig,
        resolved_admin: Option<&str>,
    ) -> Result<()> {
        for candidate in [
            config.bearer_token.as_deref(),
            config.setup_token.as_deref(),
            config.admin_token.as_deref(),
            resolved_admin,
        ]
        .into_iter()
        .flatten()
        {
            if self.matches(candidate) {
                bail!(
                    "VELVET_MCP_TOKEN / mcp.token must be a dedicated token, distinct from outbound Brain credentials"
                );
            }
        }
        Ok(())
    }
}

fn is_token_byte(b: u8) -> bool {
    (0x21..=0x7E).contains(&b)
}

pub type McpTokenFileReader = fn(&Path) -> Result<Option<String>>;

/// Read `<data_dir>/mcp.token` on Unix without following symlinks and requiring
/// an owner-only regular file (`0600`).
#[cfg(unix)]
pub fn read_mcp_token_file(path: &Path) -> Result<Option<String>> {
    use std::io::{ErrorKind, Read};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) if err.raw_os_error() == Some(libc::ELOOP) => {
            bail!(
                "MCP token file {} must be a regular file, not a symlink",
                path.display()
            );
        }
        Err(err) => {
            return Err(err)
                .with_context(|| format!("could not open MCP token file {}", path.display()));
        }
    };
    let meta = file
        .metadata()
        .with_context(|| format!("could not inspect MCP token file {}", path.display()))?;
    if !meta.is_file() {
        bail!("MCP token file {} must be a regular file", path.display());
    }
    // SAFETY: geteuid has no preconditions and returns the effective UID of this process.
    let euid = unsafe { libc::geteuid() };
    if meta.uid() != euid {
        bail!(
            "MCP token file {} must be owned by the current user (or set VELVET_MCP_TOKEN instead)",
            path.display()
        );
    }
    let mode = meta.permissions().mode() & 0o7777;
    if !matches!(mode, 0o600 | 0o400) {
        bail!(
            "MCP token file {} must have permissions 0600 or 0400 (found {:04o}); fix with: chmod 600 {}",
            path.display(),
            mode,
            path.display()
        );
    }
    if meta.len() > MAX_MCP_TOKEN_FILE_BYTES {
        bail!(
            "MCP token file {} exceeds {} bytes",
            path.display(),
            MAX_MCP_TOKEN_FILE_BYTES
        );
    }
    let mut raw = String::new();
    file.take(MAX_MCP_TOKEN_FILE_BYTES + 1)
        .read_to_string(&mut raw)
        .map_err(|_| anyhow!("MCP token file {} must contain valid UTF-8", path.display()))?;
    if raw.len() as u64 > MAX_MCP_TOKEN_FILE_BYTES {
        bail!(
            "MCP token file {} exceeds {} bytes",
            path.display(),
            MAX_MCP_TOKEN_FILE_BYTES
        );
    }
    Ok(Some(raw))
}

#[cfg(not(unix))]
pub fn read_mcp_token_file(path: &Path) -> Result<Option<String>> {
    bail!(
        "reading MCP token file {} requires a host-supplied private file ACL validator; set VELVET_MCP_TOKEN instead",
        path.display()
    );
}

/// Resolve the required inbound MCP HTTP bearer token from `VELVET_MCP_TOKEN`
/// (takes precedence when non-empty) or `<data_dir>/mcp.token`.
pub fn resolve_mcp_http_token(
    env_value: Option<OsString>,
    token_path: Option<&Path>,
    file_reader: McpTokenFileReader,
) -> Result<McpHttpToken> {
    if let Some(raw_env) = env_value {
        let env_str = raw_env
            .into_string()
            .map_err(|_| anyhow!("VELVET_MCP_TOKEN must be valid UTF-8"))?;
        if !env_str.trim().is_empty() {
            return McpHttpToken::parse(&env_str).context("invalid VELVET_MCP_TOKEN");
        }
    }
    if let Some(path) = token_path {
        if let Some(raw_file) = file_reader(path)? {
            return McpHttpToken::parse(&raw_file)
                .with_context(|| format!("invalid token in {}", path.display()));
        }
        bail!(
            "MCP HTTP mode requires a bearer token: set VELVET_MCP_TOKEN or create {} (mode 0600 / private ACL, at least {} visible ASCII characters, e.g. `(umask 077; openssl rand -hex 32 > {})`)",
            path.display(),
            MIN_MCP_TOKEN_LEN,
            path.display()
        );
    }
    bail!(
        "MCP HTTP mode requires a bearer token: set VELVET_MCP_TOKEN (at least {} visible ASCII characters, e.g. `openssl rand -hex 32`)",
        MIN_MCP_TOKEN_LEN
    );
}

/// Parse an `--http ADDR` bind address and enforce loopback-only binding unless
/// `allow_non_loopback` is explicitly set.
pub fn parse_http_bind_addr(raw: &str, allow_non_loopback: bool) -> Result<SocketAddr> {
    ensure!(!raw.is_empty(), "--http address must not be empty");
    ensure!(
        !raw.contains(char::is_whitespace),
        "--http address must not contain whitespace"
    );
    ensure!(
        !raw.contains("://"),
        "expected HOST:PORT for --http (for example 127.0.0.1:7421), not a URL"
    );

    let addr = if let Some((host, port_str)) = raw.split_once(':')
        && host.eq_ignore_ascii_case("localhost")
    {
        let port: u16 = port_str
            .parse()
            .context("invalid port in --http localhost:<port>")?;
        SocketAddr::from((Ipv4Addr::LOCALHOST, port))
    } else {
        raw.parse::<SocketAddr>().context(
            "invalid --http bind address; use IP:PORT (for example 127.0.0.1:7421, [::1]:7421) or localhost:PORT",
        )?
    };

    if !is_socket_loopback(addr) && !allow_non_loopback {
        bail!(
            "refusing to bind MCP HTTP listener to non-loopback address {addr} without --allow-non-loopback; bind to 127.0.0.1:<port>, [::1]:<port>, or localhost:<port> behind a TLS proxy/tunnel, or pass --allow-non-loopback explicitly"
        );
    }
    Ok(addr)
}

pub fn is_socket_loopback(addr: SocketAddr) -> bool {
    let url = match addr {
        SocketAddr::V4(v4) => format!("http://{}:{}", v4.ip(), v4.port()),
        SocketAddr::V6(v6) => format!("http://[{}]:{}", v6.ip(), v6.port()),
    };
    Url::parse(&url).is_ok_and(|u| is_loopback(&u)) && addr.ip().to_canonical().is_loopback()
}

#[derive(Clone)]
struct HttpState {
    server: Arc<McpServer>,
    token: McpHttpToken,
    inflight: Arc<Semaphore>,
    body_read_timeout: Duration,
    request_timeout: Duration,
}

/// Build the Streamable HTTP Axum router serving `/mcp` with default options.
pub fn router(server: Arc<McpServer>, token: McpHttpToken) -> Router {
    router_with_options(server, token, HttpServerOptions::default())
}

/// Build the Streamable HTTP Axum router serving `/mcp` with explicit limits/timeouts.
pub fn router_with_options(
    server: Arc<McpServer>,
    token: McpHttpToken,
    options: HttpServerOptions,
) -> Router {
    let state = HttpState {
        server,
        token,
        inflight: Arc::new(Semaphore::new(options.max_concurrent_requests.max(1))),
        body_read_timeout: options.body_read_timeout,
        request_timeout: options.request_timeout,
    };
    Router::new()
        .route(MCP_ENDPOINT_PATH, any(handle_mcp))
        .layer(DefaultBodyLimit::disable())
        .fallback(handle_not_found)
        .with_state(state)
}

/// Serve the MCP Streamable HTTP endpoint with default limits until `shutdown` resolves.
pub async fn serve_http_with_shutdown<F>(
    listener: TcpListener,
    server: Arc<McpServer>,
    token: McpHttpToken,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    serve_http_with_options(
        listener,
        server,
        token,
        HttpServerOptions::default(),
        shutdown,
    )
    .await
}

/// Serve the MCP Streamable HTTP endpoint with explicit limits and bounded graceful drain.
pub async fn serve_http_with_options<F>(
    listener: TcpListener,
    server: Arc<McpServer>,
    token: McpHttpToken,
    options: HttpServerOptions,
    shutdown: F,
) -> Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let (sever_tx, sever_rx) = watch::channel(false);
    let shutdown_begun = Arc::new(Notify::new());
    let graceful = {
        let begun = shutdown_begun.clone();
        async move {
            shutdown.await;
            begun.notify_one();
        }
    };

    let bounded = BoundedSeveringListener::new(
        listener,
        sever_rx,
        Arc::new(Semaphore::new(options.max_connections.max(1))),
        options.header_read_timeout,
        options.idle_keepalive_timeout,
    );
    let app = router_with_options(server, token, options)
        .into_make_service_with_connect_info::<ConnTracker>();
    let served_fut = std::future::IntoFuture::into_future(
        axum::serve(bounded, app).with_graceful_shutdown(graceful),
    );
    tokio::pin!(served_fut);

    let grace_expired = async {
        shutdown_begun.notified().await;
        tokio::time::sleep(options.shutdown_grace).await;
    };

    let result = tokio::select! {
        res = &mut served_fut => res.context("MCP HTTP server failed"),
        () = grace_expired => {
            sever_tx.send_replace(true);
            match tokio::time::timeout(SEVER_GRACE, &mut served_fut).await {
                Ok(res) => res.context("MCP HTTP server failed"),
                Err(_) => Ok(()),
            }
        }
    };
    sever_tx.send_replace(true);
    result
}

type Cut = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Protocol-agnostic per-connection activity state shared between [`ManagedStream`]
/// and Axum request handlers so header/idle timeouts never depend on raw-byte
/// HTTP framing heuristics and never fire while any request is in flight.
#[derive(Debug, Clone, Default)]
struct ConnTracker {
    in_flight: Arc<AtomicUsize>,
    handled_any: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

impl ConnTracker {
    fn enter(&self) -> InFlightGuard {
        self.handled_any.store(true, Ordering::Release);
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        InFlightGuard {
            tracker: self.clone(),
        }
    }

    fn is_in_flight(&self) -> bool {
        self.in_flight.load(Ordering::Acquire) > 0
    }

    fn has_handled_any(&self) -> bool {
        self.handled_any.load(Ordering::Acquire)
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

struct InFlightGuard {
    tracker: ConnTracker,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.tracker.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.tracker.generation.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl
    axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, BoundedSeveringListener>>
    for ConnTracker
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, BoundedSeveringListener>) -> Self {
        stream.remote_addr().clone()
    }
}

struct BoundedSeveringListener {
    inner: TcpListener,
    sever: watch::Receiver<bool>,
    connections: Arc<Semaphore>,
    header_read_timeout: Duration,
    idle_keepalive_timeout: Duration,
}

impl BoundedSeveringListener {
    fn new(
        inner: TcpListener,
        sever: watch::Receiver<bool>,
        connections: Arc<Semaphore>,
        header_read_timeout: Duration,
        idle_keepalive_timeout: Duration,
    ) -> Self {
        Self {
            inner,
            sever,
            connections,
            header_read_timeout,
            idle_keepalive_timeout,
        }
    }
}

impl axum::serve::Listener for BoundedSeveringListener {
    type Io = ManagedStream;
    type Addr = ConnTracker;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let permit = self
            .connections
            .clone()
            .acquire_owned()
            .await
            .expect("connection semaphore is never closed");
        let (io, _addr) = <TcpListener as axum::serve::Listener>::accept(&mut self.inner).await;
        let _ = io.set_nodelay(true);
        let tracker = ConnTracker::default();
        (
            ManagedStream::new(
                io,
                self.sever.clone(),
                permit,
                tracker.clone(),
                self.header_read_timeout,
                self.idle_keepalive_timeout,
            ),
            tracker,
        )
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        let _ = self.inner.local_addr()?;
        Ok(ConnTracker::default())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdlePhase {
    /// Waiting for request headers (initial or next keep-alive request): header_read_timeout applies.
    ReadingHeaders,
    /// Between completed requests on a keep-alive connection: idle_keepalive_timeout applies.
    IdleKeepAlive,
}

struct ManagedStream {
    io: TcpStream,
    sever: watch::Receiver<bool>,
    _permit: OwnedSemaphorePermit,
    tracker: ConnTracker,
    read_cut: Option<Cut>,
    write_cut: Option<Cut>,
    severed: bool,
    header_read_timeout: Duration,
    idle_keepalive_timeout: Duration,
    seen_generation: u64,
    phase: IdlePhase,
    deadline: Option<Pin<Box<Sleep>>>,
    /// Set once the write half has been shut down; drives the bounded lingering close.
    linger: Option<Linger>,
}

/// Bounded lingering-close state (RFC 9112 §9.6). Closing a TCP socket that still has
/// unread request bytes makes the kernel send RST instead of FIN; Windows Winsock then
/// discards the already-received response and reports `WSAECONNABORTED` (10053), so an
/// early 413/408 would never reach a client that is still uploading. After FIN, discard
/// (never buffer) incoming bytes until the client closes, the byte budget is spent, the
/// fixed deadline passes, or the server severs connections for shutdown.
struct Linger {
    deadline: Pin<Box<Sleep>>,
    remaining: usize,
}

fn cut_future(sever: &watch::Receiver<bool>) -> Cut {
    let mut sever = sever.clone();
    Box::pin(async move {
        let _ = sever.wait_for(|cut| *cut).await;
    })
}

fn aborted() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "MCP HTTP server is shutting down",
    )
}

impl ManagedStream {
    fn new(
        io: TcpStream,
        sever: watch::Receiver<bool>,
        permit: OwnedSemaphorePermit,
        tracker: ConnTracker,
        header_read_timeout: Duration,
        idle_keepalive_timeout: Duration,
    ) -> Self {
        Self {
            io,
            sever,
            _permit: permit,
            tracker,
            read_cut: None,
            write_cut: None,
            severed: false,
            header_read_timeout,
            idle_keepalive_timeout,
            seen_generation: 0,
            phase: IdlePhase::ReadingHeaders,
            deadline: Some(Box::pin(tokio::time::sleep(header_read_timeout))),
            linger: None,
        }
    }

    /// Discard unread request bytes after FIN until EOF/error, budget, deadline, or sever.
    fn poll_linger(&mut self, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.is_severed(false, cx) {
            return Poll::Ready(());
        }
        let Self { io, linger, .. } = self;
        let Some(linger) = linger.as_mut() else {
            return Poll::Ready(());
        };
        if linger.remaining == 0 || linger.deadline.as_mut().poll(cx).is_ready() {
            linger.remaining = 0;
            return Poll::Ready(());
        }
        let mut scratch = [0u8; LINGER_SCRATCH_BYTES];
        loop {
            let mut buf = ReadBuf::new(&mut scratch);
            match Pin::new(&mut *io).poll_read(cx, &mut buf) {
                Poll::Ready(Ok(())) if !buf.filled().is_empty() => {
                    linger.remaining = linger.remaining.saturating_sub(buf.filled().len());
                    if linger.remaining == 0 {
                        return Poll::Ready(());
                    }
                }
                // Clean EOF from the client, or the connection is already gone.
                Poll::Ready(_) => {
                    linger.remaining = 0;
                    return Poll::Ready(());
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn is_severed(&mut self, write: bool, cx: &mut TaskContext<'_>) -> bool {
        if self.severed {
            return true;
        }
        let Self {
            sever,
            read_cut,
            write_cut,
            severed,
            ..
        } = self;
        let slot = if write { write_cut } else { read_cut };
        let cut = slot.get_or_insert_with(|| cut_future(sever));
        if cut.as_mut().poll(cx).is_ready() {
            *severed = true;
            *slot = None;
        }
        *severed
    }

    fn sync_deadline_with_tracker(&mut self) {
        if self.tracker.is_in_flight() {
            // While any request is executing in Axum, handler-level timeouts
            // (body_read_timeout / request_timeout) govern the connection.
            self.deadline = None;
            return;
        }
        let generation = self.tracker.generation();
        if generation != self.seen_generation {
            self.seen_generation = generation;
            self.phase = IdlePhase::IdleKeepAlive;
            self.deadline = Some(Box::pin(tokio::time::sleep_until(
                Instant::now() + self.idle_keepalive_timeout,
            )));
        } else if self.deadline.is_none() {
            let timeout = if self.tracker.has_handled_any() {
                self.phase = IdlePhase::IdleKeepAlive;
                self.idle_keepalive_timeout
            } else {
                self.phase = IdlePhase::ReadingHeaders;
                self.header_read_timeout
            };
            self.deadline = Some(Box::pin(tokio::time::sleep_until(Instant::now() + timeout)));
        }
    }
}

impl AsyncRead for ManagedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.is_severed(false, cx) {
            return Poll::Ready(Err(aborted()));
        }
        this.sync_deadline_with_tracker();

        let before = buf.filled().len();
        match Pin::new(&mut this.io).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let newly_read = buf.filled().len() - before;
                if newly_read > 0
                    && !this.tracker.is_in_flight()
                    && this.phase == IdlePhase::IdleKeepAlive
                {
                    // First bytes of a subsequent request arrived on a keep-alive
                    // socket: bound header completion to header_read_timeout without
                    // resetting the deadline on trickle bytes.
                    this.phase = IdlePhase::ReadingHeaders;
                    this.deadline = Some(Box::pin(tokio::time::sleep_until(
                        Instant::now() + this.header_read_timeout,
                    )));
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(err)) => Poll::Ready(Err(err)),
            Poll::Pending => {
                if !this.tracker.is_in_flight()
                    && let Some(sleep) = this.deadline.as_mut()
                    && sleep.as_mut().poll(cx).is_ready()
                {
                    let msg = if this.phase == IdlePhase::ReadingHeaders {
                        "HTTP header read timed out"
                    } else {
                        "HTTP keep-alive connection timed out"
                    };
                    return Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, msg)));
                }
                Poll::Pending
            }
        }
    }
}

impl AsyncWrite for ManagedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if this.is_severed(true, cx) {
            return Poll::Ready(Err(aborted()));
        }
        Pin::new(&mut this.io).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if this.is_severed(true, cx) {
            return Poll::Ready(Err(aborted()));
        }
        Pin::new(&mut this.io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.is_severed(true, cx) {
            return Poll::Ready(Err(aborted()));
        }
        Pin::new(&mut this.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.severed {
            return Poll::Ready(Ok(()));
        }
        if this.linger.is_none() {
            ready!(Pin::new(&mut this.io).poll_shutdown(cx))?;
            this.linger = Some(Linger {
                deadline: Box::pin(tokio::time::sleep(LINGER_TIMEOUT)),
                remaining: LINGER_MAX_BYTES,
            });
        }
        this.poll_linger(cx).map(Ok)
    }
}

async fn handle_not_found(req: Request) -> Response {
    let _in_flight = req
        .extensions()
        .get::<ConnectInfo<ConnTracker>>()
        .map(|ConnectInfo(t)| t.enter());
    no_store_response(StatusCode::NOT_FOUND, Body::empty())
}

async fn handle_mcp(State(state): State<HttpState>, req: Request) -> Response {
    let _in_flight = req
        .extensions()
        .get::<ConnectInfo<ConnTracker>>()
        .map(|ConnectInfo(t)| t.enter());
    let method = req.method().clone();
    let headers = req.headers();

    // 1. Origin validation (DNS-rebinding / cross-origin browser defense) runs before auth/body.
    if !origin_allowed(headers) {
        return json_error_response(
            StatusCode::FORBIDDEN,
            json!({"error": "forbidden_origin"}),
            None,
        );
    }

    // 2. Mandatory inbound bearer authentication (constant-time) runs before protocol/method/body/Brain.
    if !bearer_authorized(headers, &state.token) {
        return unauthorized_response();
    }

    // 3. Validate optional MCP-Protocol-Version header before method dispatch
    // (per MCP 2025-06-18 / 2025-11-25, unsupported protocol version headers get 400 on all requests).
    let protocol_version = match protocol_version_from_headers(headers) {
        Ok(version) => version,
        Err(()) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                json!({"error": "unsupported_protocol_version"}),
                None,
            );
        }
    };

    // 4. Stateless Streamable HTTP: only POST accepts JSON-RPC messages.
    // GET (SSE stream) and DELETE (session termination) are explicitly unsupported -> 405.
    if method != Method::POST {
        return method_not_allowed_response();
    }

    // 5. Validate Content-Type (must be application/json, UTF-8 if charset given).
    if !content_type_is_json(headers) {
        return json_error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            json!({"error": "unsupported_media_type"}),
            None,
        );
    }

    // 6. Validate Accept (must permit application/json with q > 0, or be omitted).
    if !accepts_json(headers) {
        return json_error_response(
            StatusCode::NOT_ACCEPTABLE,
            json!({"error": "not_acceptable"}),
            None,
        );
    }

    // 7. Reject oversized or malformed Content-Length before allocating/reading body.
    match check_content_length(headers) {
        Ok(()) => {}
        Err(status) => {
            let code = if status == StatusCode::PAYLOAD_TOO_LARGE {
                "payload_too_large"
            } else {
                "invalid_content_length"
            };
            return json_error_response(status, json!({"error": code}), None);
        }
    }

    // 8. Bound concurrent in-flight MCP HTTP requests.
    let Ok(_permit) = state.inflight.clone().try_acquire_owned() else {
        return json_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "server_busy"}),
            Some((header::RETRY_AFTER, HeaderValue::from_static("1"))),
        );
    };

    // 9. Read request body with explicit 8 MiB limit and read timeout.
    let bytes = match tokio::time::timeout(
        state.body_read_timeout,
        axum::body::to_bytes(req.into_body(), MAX_HTTP_BODY_BYTES),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(err)) => {
            if is_length_limit_error(&err) {
                return json_error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    json!({"error": "payload_too_large"}),
                    None,
                );
            }
            return json_error_response(
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid_request_body"}),
                None,
            );
        }
        Err(_) => {
            return json_error_response(
                StatusCode::REQUEST_TIMEOUT,
                json!({"error": "request_timeout"}),
                None,
            );
        }
    };

    let Ok(text) = std::str::from_utf8(&bytes) else {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            None,
        );
    };

    // 10. Dispatch through shared MCP JSON-RPC engine with an overall execution deadline.
    let outcome = match tokio::time::timeout(
        state.request_timeout,
        state.server.handle_http_json(text, protocol_version),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(_) => {
            return json_error_response(
                StatusCode::GATEWAY_TIMEOUT,
                json!({"error": "request_execution_timeout"}),
                None,
            );
        }
    };

    match outcome {
        RpcOutcome::NoReply => no_store_response(StatusCode::ACCEPTED, Body::empty()),
        RpcOutcome::ProtocolError(err) => json_error_response(StatusCode::BAD_REQUEST, err, None),
        RpcOutcome::Reply(reply) => json_error_response(StatusCode::OK, reply, None),
    }
}

fn is_length_limit_error(err: &axum::Error) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = cur {
        if e.to_string().contains("length limit exceeded") {
            return true;
        }
        cur = e.source();
    }
    false
}

fn no_store_response(status: StatusCode, body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn json_error_response(
    status: StatusCode,
    payload: serde_json::Value,
    extra_header: Option<(header::HeaderName, HeaderValue)>,
) -> Response {
    let body = serde_json::to_vec(&payload).expect("JSON value");
    let mut response = no_store_response(status, Body::from(body));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Some((name, value)) = extra_header {
        response.headers_mut().insert(name, value);
    }
    response
}

fn unauthorized_response() -> Response {
    json_error_response(
        StatusCode::UNAUTHORIZED,
        json!({"error": "unauthorized"}),
        Some((
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static(BEARER_CHALLENGE),
        )),
    )
}

fn method_not_allowed_response() -> Response {
    let mut response = no_store_response(StatusCode::METHOD_NOT_ALLOWED, Body::empty());
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST"));
    response
}

fn origin_allowed(headers: &HeaderMap) -> bool {
    let mut iter = headers.get_all(header::ORIGIN).iter();
    let Some(first) = iter.next() else {
        return true;
    };
    if iter.next().is_some() {
        return false;
    }
    let Ok(raw) = first.to_str() else {
        return false;
    };
    is_strict_loopback_origin(raw)
}

fn is_strict_loopback_origin(raw: &str) -> bool {
    if raw.is_empty()
        || raw
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return false;
    }
    let rest = if raw.len() >= 7 && raw[..7].eq_ignore_ascii_case("http://") {
        &raw[7..]
    } else if raw.len() >= 8 && raw[..8].eq_ignore_ascii_case("https://") {
        &raw[8..]
    } else {
        return false;
    };
    if rest.is_empty() || rest.contains(['/', '?', '#', '@']) {
        return false;
    }
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && is_loopback(&url)
}

fn bearer_authorized(headers: &HeaderMap, expected: &McpHttpToken) -> bool {
    let mut iter = headers.get_all(header::AUTHORIZATION).iter();
    let Some(first) = iter.next() else {
        return false;
    };
    if iter.next().is_some() {
        return false;
    }
    let Ok(raw) = first.to_str() else {
        return false;
    };
    let Some((scheme, rest)) = raw.split_once(' ') else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("bearer") {
        return false;
    }
    let candidate = rest.trim_start_matches(' ');
    if candidate.is_empty() || !candidate.bytes().all(is_token_byte) {
        return false;
    }
    expected.matches(candidate)
}

fn protocol_version_from_headers(headers: &HeaderMap) -> Result<HttpProtocolVersion, ()> {
    let mut iter = headers.get_all(MCP_PROTOCOL_VERSION_HEADER).iter();
    let Some(first) = iter.next() else {
        // MCP Streamable HTTP spec: absent header implies 2025-03-26.
        return Ok(HttpProtocolVersion::V2025_03_26);
    };
    if iter.next().is_some() {
        return Err(());
    }
    let version = first.to_str().map_err(|_| ())?.trim();
    match version {
        "2025-03-26" => Ok(HttpProtocolVersion::V2025_03_26),
        "2025-06-18" => Ok(HttpProtocolVersion::V2025_06_18),
        "2025-11-25" => Ok(HttpProtocolVersion::V2025_11_25),
        _ => Err(()),
    }
}

fn content_type_is_json(headers: &HeaderMap) -> bool {
    let mut iter = headers.get_all(header::CONTENT_TYPE).iter();
    let Some(first) = iter.next() else {
        return false;
    };
    if iter.next().is_some() {
        return false;
    }
    let Ok(raw) = first.to_str() else {
        return false;
    };
    let mut parts = raw.split(';');
    let Some(media_type) = parts.next().map(str::trim) else {
        return false;
    };
    if !media_type.eq_ignore_ascii_case("application/json") {
        return false;
    }
    for param in parts {
        let param = param.trim();
        if param.is_empty() {
            continue;
        }
        let Some((key, val)) = param.split_once('=') else {
            return false;
        };
        if key.trim().eq_ignore_ascii_case("charset") {
            let unquoted = val.trim().trim_matches('"');
            if !unquoted.eq_ignore_ascii_case("utf-8") {
                return false;
            }
        }
    }
    true
}

fn accepts_json(headers: &HeaderMap) -> bool {
    let values: Vec<_> = headers.get_all(header::ACCEPT).iter().collect();
    if values.is_empty() {
        return true;
    }
    // RFC 9110 specificity: application/json (3) > application/* (2) > */* (1).
    let mut best_specificity: u8 = 0;
    let mut best_q: u16 = 0;
    for value in values {
        let Ok(raw) = value.to_str() else {
            return false;
        };
        for item in raw.split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            let mut parts = item.split(';');
            let media_range = parts.next().unwrap_or("").trim();
            let specificity = if media_range.eq_ignore_ascii_case("application/json") {
                3
            } else if media_range.eq_ignore_ascii_case("application/*") {
                2
            } else if media_range == "*/*" {
                1
            } else {
                0
            };
            if specificity == 0 {
                continue;
            }
            let mut q: u16 = 1000;
            let mut valid = true;
            for param in parts {
                let param = param.trim();
                if let Some((key, val)) = param.split_once('=')
                    && key.trim().eq_ignore_ascii_case("q")
                {
                    match parse_qvalue_thousandths(val.trim()) {
                        Some(parsed) => q = parsed,
                        None => {
                            valid = false;
                            break;
                        }
                    }
                }
            }
            if !valid {
                continue;
            }
            if specificity > best_specificity {
                best_specificity = specificity;
                best_q = q;
            } else if specificity == best_specificity && q > best_q {
                best_q = q;
            }
        }
    }
    best_specificity > 0 && best_q > 0
}

/// Strict RFC 9110 §12.4.2 qvalue parser returning thousandths (`0..=1000`):
/// `qvalue = ( "0" [ "." 0*3DIGIT ] ) / ( "1" [ "." 0*3("0") ] )`
fn parse_qvalue_thousandths(raw: &str) -> Option<u16> {
    let bytes = raw.as_bytes();
    match bytes {
        [b'0'] => Some(0),
        [b'1'] => Some(1000),
        [b'0', b'.', frac @ ..] if frac.len() <= 3 && frac.iter().all(u8::is_ascii_digit) => {
            let mut val: u16 = 0;
            let mut scale: u16 = 100;
            for &d in frac {
                val += u16::from(d - b'0') * scale;
                scale /= 10;
            }
            Some(val)
        }
        [b'1', b'.', frac @ ..] if frac.len() <= 3 && frac.iter().all(|&b| b == b'0') => Some(1000),
        _ => None,
    }
}

fn check_content_length(headers: &HeaderMap) -> Result<(), StatusCode> {
    let mut iter = headers.get_all(header::CONTENT_LENGTH).iter();
    let Some(first) = iter.next() else {
        return Ok(());
    };
    if iter.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let raw = first.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
    let len: usize = raw.trim().parse().map_err(|_| StatusCode::BAD_REQUEST)?;
    if len > MAX_HTTP_BODY_BYTES {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(())
}

/// Cross-platform shutdown signal for standalone `velvet-mcp --http`:
/// `SIGINT` / `SIGTERM` (Unix) or Ctrl-C / Ctrl-Break / Close / Shutdown / Logoff (Windows).
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(windows)]
    let terminate = async {
        async fn wait_opt<F: Future>(fut: Option<F>) {
            match fut {
                Some(f) => {
                    f.await;
                }
                None => std::future::pending::<()>().await,
            }
        }
        let mut ctrl_break = tokio::signal::windows::ctrl_break().ok();
        let mut ctrl_close = tokio::signal::windows::ctrl_close().ok();
        let mut ctrl_shutdown = tokio::signal::windows::ctrl_shutdown().ok();
        let mut ctrl_logoff = tokio::signal::windows::ctrl_logoff().ok();
        tokio::select! {
            () = wait_opt(ctrl_break.as_mut().map(|s| s.recv())) => {},
            () = wait_opt(ctrl_close.as_mut().map(|s| s.recv())) => {},
            () = wait_opt(ctrl_shutdown.as_mut().map(|s| s.recv())) => {},
            () = wait_opt(ctrl_logoff.as_mut().map(|s| s.recv())) => {},
        }
    };
    #[cfg(not(any(unix, windows)))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_validation_and_constant_time_compare() {
        let valid = "a".repeat(32);
        let token = McpHttpToken::parse(&format!("  {valid}\r\n")).unwrap();
        assert!(token.matches(&valid));
        assert!(!token.matches(&"a".repeat(31)));
        assert!(!token.matches(&"b".repeat(32)));
        assert!(!token.matches(""));
        assert_eq!(format!("{token:?}"), "McpHttpToken([REDACTED])");

        assert!(McpHttpToken::parse("").is_err());
        assert!(McpHttpToken::parse("   \n").is_err());
        assert!(McpHttpToken::parse(&"a".repeat(31)).is_err());
        assert!(McpHttpToken::parse(&"a".repeat(1025)).is_err());
        assert!(McpHttpToken::parse(&format!("{} {}", "a".repeat(20), "b".repeat(20))).is_err());
        assert!(McpHttpToken::parse(&format!("{}\x07", "a".repeat(32))).is_err());
        assert!(McpHttpToken::parse(&format!("{}é", "a".repeat(32))).is_err());
    }

    #[test]
    fn empty_env_var_falls_back_to_token_file_while_short_env_fails_closed() {
        let valid = "d".repeat(40);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.token");
        std::fs::write(&path, &valid).unwrap();

        let resolved = resolve_mcp_http_token(Some(OsString::from("   ")), Some(&path), |p| {
            Ok(Some(std::fs::read_to_string(p)?))
        })
        .unwrap();
        assert!(resolved.matches(&valid));

        // Non-empty invalid env value must fail closed instead of falling back
        assert!(
            resolve_mcp_http_token(Some(OsString::from("too-short")), Some(&path), |p| {
                Ok(Some(std::fs::read_to_string(p)?))
            })
            .is_err()
        );
    }

    #[test]
    fn bind_addr_enforces_loopback_default_and_explicit_opt_in() {
        assert_eq!(
            parse_http_bind_addr("127.0.0.1:7421", false).unwrap(),
            "127.0.0.1:7421".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            parse_http_bind_addr("[::1]:7421", false).unwrap(),
            "[::1]:7421".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            parse_http_bind_addr("localhost:7421", false).unwrap(),
            "127.0.0.1:7421".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            parse_http_bind_addr("LOCALHOST:0", false).unwrap(),
            "127.0.0.1:0".parse::<SocketAddr>().unwrap()
        );
        assert!(parse_http_bind_addr("0.0.0.0:7421", false).is_err());
        assert!(parse_http_bind_addr("[::]:7421", false).is_err());
        assert!(parse_http_bind_addr("192.168.1.50:7421", false).is_err());
        assert!(parse_http_bind_addr("http://127.0.0.1:7421", false).is_err());
        assert!(parse_http_bind_addr("example.com:7421", true).is_err());

        assert_eq!(
            parse_http_bind_addr("0.0.0.0:7421", true).unwrap(),
            "0.0.0.0:7421".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            parse_http_bind_addr("[::]:7421", true).unwrap(),
            "[::]:7421".parse::<SocketAddr>().unwrap()
        );
    }

    #[test]
    fn strict_origin_check_allows_only_loopback_origins() {
        for ok in [
            "http://127.0.0.1",
            "http://127.0.0.1:7421",
            "https://127.0.0.1:8443",
            "http://[::1]:7421",
            "http://localhost:3000",
            "https://LOCALHOST",
            "http://[::ffff:127.0.0.1]:7421",
        ] {
            assert!(is_strict_loopback_origin(ok), "expected allowed: {ok}");
        }
        for bad in [
            "",
            "null",
            "http://evil.example",
            "https://evil.example:7421",
            "http://localhost.evil.com",
            "http://localhost.:7421",
            "http://127.0.0.1.nip.io",
            "http://127.0.0.1:7421/",
            "http://127.0.0.1:7421/mcp",
            "http://user@127.0.0.1:7421",
            "http://127.0.0.1:7421?a=1",
            "http://127.0.0.1:7421#frag",
            "file://localhost",
            "javascript:alert(1)",
        ] {
            assert!(!is_strict_loopback_origin(bad), "expected rejected: {bad}");
        }
    }

    #[test]
    fn accept_header_respects_rfc9110_specificity_and_qvalue_grammar() {
        assert_eq!(parse_qvalue_thousandths("0"), Some(0));
        assert_eq!(parse_qvalue_thousandths("0."), Some(0));
        assert_eq!(parse_qvalue_thousandths("0.000"), Some(0));
        assert_eq!(parse_qvalue_thousandths("0.5"), Some(500));
        assert_eq!(parse_qvalue_thousandths("0.05"), Some(50));
        assert_eq!(parse_qvalue_thousandths("0.005"), Some(5));
        assert_eq!(parse_qvalue_thousandths("1"), Some(1000));
        assert_eq!(parse_qvalue_thousandths("1."), Some(1000));
        assert_eq!(parse_qvalue_thousandths("1.000"), Some(1000));
        for bad_q in [
            "", ".5", "+1", "-0.5", "1e-1", "1.001", "0.1234", "1.0000", "NaN",
        ] {
            assert_eq!(parse_qvalue_thousandths(bad_q), None, "bad q: {bad_q}");
        }

        let check = |vals: &[&str]| {
            let mut h = HeaderMap::new();
            for v in vals {
                h.append(header::ACCEPT, HeaderValue::from_str(v).unwrap());
            }
            accepts_json(&h)
        };
        assert!(check(&[]));
        assert!(check(&["application/json"]));
        assert!(check(&["application/json, text/event-stream"]));
        assert!(check(&["text/event-stream, application/json;q=0.8"]));
        assert!(check(&["*/*"]));
        assert!(check(&["application/*"]));
        assert!(!check(&["text/event-stream"]));
        assert!(!check(&["text/html"]));
        assert!(!check(&["application/json;q=0, */*;q=1"]));
        assert!(!check(&["application/*;q=0, */*;q=1"]));
        assert!(check(&["application/json;q=0.5, application/*;q=0"]));
        // Invalid RFC 9110 qvalues are ignored rather than accepted
        assert!(!check(&["application/json;q=.5"]));
        assert!(!check(&["application/json;q=+1"]));
        assert!(!check(&["application/json;q=1e-1"]));
    }

    #[test]
    fn content_type_accepts_json_with_utf8_charset_and_rejects_others() {
        let check = |val: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_str(val).unwrap());
            content_type_is_json(&h)
        };
        assert!(check("application/json"));
        assert!(check("APPLICATION/JSON; charset=utf-8"));
        assert!(check("application/json; charset=\"UTF-8\""));
        assert!(!check("text/plain"));
        assert!(!check("application/json; charset=iso-8859-1"));
        assert!(!check("application/json-rpc"));
    }

    #[cfg(unix)]
    #[test]
    fn mcp_token_file_requires_0600_regular_file_and_rejects_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.token");
        assert!(read_mcp_token_file(&missing).unwrap().is_none());

        let file = dir.path().join("mcp.token");
        let valid = "c".repeat(64);
        std::fs::write(&file, format!("{valid}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_mcp_token_file(&file).is_err());

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            read_mcp_token_file(&file).unwrap().as_deref(),
            Some(format!("{valid}\n").as_str())
        );

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert_eq!(
            read_mcp_token_file(&file).unwrap().as_deref(),
            Some(format!("{valid}\n").as_str())
        );
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();

        let link = dir.path().join("link.token");
        symlink(&file, &link).unwrap();
        assert!(read_mcp_token_file(&link).is_err());
    }
}
