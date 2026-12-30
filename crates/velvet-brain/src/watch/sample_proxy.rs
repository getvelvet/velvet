//! A child-scoped, read-only projection of one authorized source. No session
//! read counters, playback prefetch, pace control or idle renewal.
use super::{
    SourceOrigin, SourceRecord, WatchService,
    proxy::{self, ByteRange},
};
use crate::preflight::{
    mkv::{
        audio::{Step, Tap},
        subblocks::{RangeSource, parse_content_range},
    },
    model::SparseBytes,
};
use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, Method, StatusCode, header},
    response::Response,
    routing::get,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::watch;

pub const LIMIT: u64 = 192 << 20;
const PAGE: usize = 512 << 10;
/// What may still be read upstream. Attempts at the same soundtrack share one, so starting
/// over never buys more.
pub struct Budget {
    bytes: AtomicU64,
    requests: AtomicU64,
}
impl Default for Budget {
    fn default() -> Self {
        Self::of(LIMIT)
    }
}
impl Budget {
    pub fn of(bytes: u64) -> Self {
        Self {
            bytes: bytes.into(),
            requests: 640.into(),
        }
    }
    pub fn bytes_left(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
    /// Charged before the read, so one cut off midway has paid in full.
    fn charge(&self, len: u64) -> Option<()> {
        let take = |left: &AtomicU64, n: u64| {
            left.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(n))
                .ok()
        };
        take(&self.requests, 1)?;
        take(&self.bytes, len).map(|_| ())
    }
    /// Pay for bytes read from this machine's own disk, which come in many small reads.
    fn spend(&self, len: u64) -> Option<()> {
        self.bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(len))
            .ok()
            .map(|_| ())
    }
}
/// The least worth reading at once. Next door a jump over a video frame is free, so small reads
/// pay. Across a network it costs a round trip, so the video is read through.
const LOCAL_READ: usize = 32 << 10;
const REMOTE_READ: usize = 1 << 20;
/// One window of the heaviest soundtrack stays well under this.
const MAX_COPY: usize = 48 << 20;

/// What a walk has read and not yet used.
#[derive(Default)]
struct Ahead {
    base: u64,
    bytes: Vec<u8>,
}
impl Ahead {
    /// Keep what is here from `at` on. What to read next, if `len` bytes are not all here.
    fn want(&mut self, at: u64, len: usize, least: usize, size: u64) -> Option<(u64, usize)> {
        match at.checked_sub(self.base).map(usize::try_from) {
            Some(Ok(used)) if used <= self.bytes.len() => drop(self.bytes.drain(..used)),
            _ => self.bytes.clear(),
        }
        self.base = at;
        let next = at + self.bytes.len() as u64;
        let missing = len.checked_sub(self.bytes.len()).filter(|n| *n > 0)?;
        let left = usize::try_from(size.saturating_sub(next)).unwrap_or(usize::MAX);
        Some((next, missing.max(least).min(left)))
    }
}

/// Gives up the reads of a job that was dropped, wherever they run.
pub struct Held(pub Arc<Reader>);
impl Drop for Held {
    fn drop(&mut self) {
        self.0.revoke();
    }
}

pub struct Reader {
    service: Arc<WatchService>,
    source: SourceRecord,
    pub size: u64,
    budget: Arc<Budget>,
    cache: Mutex<SparseBytes>,
    cancel: watch::Sender<bool>,
}
impl Reader {
    pub fn new(service: &Arc<WatchService>, src: &SourceRecord, size: u64) -> Arc<Self> {
        Self::within(service, src, size, Arc::default())
    }
    pub fn within(
        service: &Arc<WatchService>,
        src: &SourceRecord,
        size: u64,
        budget: Arc<Budget>,
    ) -> Arc<Self> {
        let mut source = src.clone();
        source.size_bytes = Some(size);
        let seed = service
            .probed_bytes(&source.source_id)
            .filter(|b| b.buffered_bytes() <= 8 << 20 && b.total_size.is_none_or(|v| v == size));
        Arc::new(Self {
            service: service.clone(),
            source,
            size,
            budget,
            cache: Mutex::new(seed.as_deref().cloned().unwrap_or_default()),
            cancel: watch::channel(false).0,
        })
    }
    pub fn revoke(&self) {
        self.cancel.send_replace(true);
    }
    pub async fn read(&self, at: u64, len: usize) -> Option<Vec<u8>> {
        if at >= self.size || len == 0 || *self.cancel.borrow() {
            return None;
        }
        let len = len.min((self.size - at) as usize).min(1 << 20);
        if let Some(bytes) = self.cache.lock().ok()?.get(at, len) {
            return Some(bytes.to_vec());
        }
        self.budget.charge(len as u64)?;
        let end = at + len as u64 - 1;
        let bytes = if let SourceOrigin::Addon { relay, addons } = self.source.origin() {
            addons.ranges(relay).read_range(at, len).await.ok()?
        } else {
            let ctx = proxy::RelayCtx {
                client: self
                    .service
                    .upstream
                    .parallel_http1_no_redirect(self.service.allows_private()),
                allow_private: self.service.allows_private(),
                shutdown: self.service.shutdown_rx(),
                session_cancel: self.cancel.subscribe(),
                lease_hold: None,
                source_stop: None,
                supervised_reader: true,
            };
            let reply = proxy::relay(
                ctx,
                &self.source,
                ByteRange::Span(at, end),
                false,
                "application/octet-stream",
                |_| {},
            )
            .await;
            if reply.status() != StatusCode::PARTIAL_CONTENT
                || parse_content_range(reply.headers().get(header::CONTENT_RANGE)?.to_str().ok()?)?
                    != (at, end, Some(self.size))
            {
                return None;
            }
            if let Some(tag) = reply.extensions().get::<proxy::EntityTag>() {
                let cell = self.service.sub_validator_for(&self.source.source_id);
                let mut validator = cell.lock().ok()?;
                if validator.get_or_insert_with(|| tag.0.clone()) != &tag.0 {
                    return None;
                }
            }
            axum::body::to_bytes(reply.into_body(), len)
                .await
                .ok()?
                .to_vec()
        };
        if bytes.len() != len {
            return None;
        }
        if at < 4 << 20 || self.size - at <= 4 << 20 {
            let mut cache = self.cache.lock().ok()?;
            if cache.buffered_bytes() + len as u64 <= 8 << 20 {
                cache.insert(at, bytes.clone());
            }
        }
        Some(bytes)
    }
    /// The start of the file, as far as it is known without reading it again.
    pub fn known_head(&self) -> Vec<u8> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let head = cache.available_from(0);
        head[..head.len().min(REMOTE_READ)].to_vec()
    }
    /// Run `tap` to its end and hand it back with what it copied.
    pub async fn copy(self: &Arc<Self>, mut tap: Tap) -> Option<(Tap, Vec<u8>)> {
        let (mut out, mut ahead) = (vec![], Ahead::default());
        if let SourceOrigin::Local(local) = self.source.origin() {
            let (size, budget) = (self.size, self.budget.clone());
            return local
                .scan(self.cancel.subscribe(), move |read| {
                    ahead.base = tap.at();
                    while let Step::Need { at, len } =
                        tap.walk(ahead.base, &ahead.bytes, &mut out)?
                    {
                        while let Some((at, len)) = ahead.want(at, len, LOCAL_READ, size) {
                            (len > 0).then_some(())?;
                            budget.spend(len as u64)?;
                            ahead.bytes.extend(read(at, len).ok()?);
                        }
                        (out.len() <= MAX_COPY).then_some(())?;
                    }
                    Some((tap, out))
                })
                .await;
        }
        ahead.base = tap.at();
        while let Step::Need { at, len } = tap.walk(ahead.base, &ahead.bytes, &mut out)? {
            while let Some((at, len)) = ahead.want(at, len, REMOTE_READ, self.size) {
                (len > 0).then_some(())?;
                ahead.bytes.extend(self.read(at, len).await?);
            }
            (out.len() <= MAX_COPY).then_some(())?;
        }
        Some((tap, out))
    }
    async fn page(&self, at: u64, len: usize) -> Option<Vec<u8>> {
        {
            let cache = self.cache.lock().ok()?;
            let cached = cache.available_from(at);
            if !cached.is_empty() {
                return Some(cached[..cached.len().min(len)].to_vec());
            }
        }
        self.read(at, len).await
    }
    pub async fn span(&self, at: u64, len: usize) -> Option<Vec<u8>> {
        if len > 16 << 20 || at.checked_add(len as u64)? > self.size {
            return None;
        }
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            out.extend(self.read(at + out.len() as u64, len - out.len()).await?);
        }
        Some(out)
    }
}

#[derive(Clone)]
pub struct Projection {
    pub reader: Arc<Reader>,
    pub prefix: Arc<[u8]>,
    pub base: u64,
}
impl Projection {
    async fn reply(self, method: Method, h: HeaderMap, revoked: watch::Receiver<bool>) -> Response {
        if *revoked.borrow() {
            return Response::builder()
                .status(StatusCode::GONE)
                .body(Body::empty())
                .unwrap();
        }
        let total = self.reader.size - self.base + self.prefix.len() as u64;
        let (at, end, status) = match crate::local::stream::request_range(&h) {
            Ok(ByteRange::Full) => (0, total - 1, StatusCode::OK),
            Ok(ByteRange::From(a)) if a < total => (a, total - 1, StatusCode::PARTIAL_CONTENT),
            Ok(ByteRange::Span(a, b)) if a <= b && a < total => {
                (a, b.min(total - 1), StatusCode::PARTIAL_CONTENT)
            }
            _ => return proxy::unsatisfiable(Some(total)),
        };
        let mut resp = Response::builder()
            .status(status)
            .header(header::CONTENT_LENGTH, end - at + 1)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CACHE_CONTROL, "private, no-store");
        if status == StatusCode::PARTIAL_CONTENT {
            resp = resp.header(header::CONTENT_RANGE, format!("bytes {at}-{end}/{total}"));
        }
        let body = if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from_stream(futures::stream::try_unfold(
                (self, at, revoked),
                move |(s, pos, mut revoked)| async move {
                    if pos > end || *revoked.borrow() {
                        return Ok(None);
                    }
                    let len = PAGE.min((end - pos + 1) as usize);
                    let prefix = s.prefix.len() as u64;
                    let data = if pos < prefix {
                        s.prefix[pos as usize..s.prefix.len().min(pos as usize + len)].to_vec()
                    } else {
                        let mut stop = s.reader.cancel.subscribe();
                        tokio::select! {
                            biased;
                            _=revoked.wait_for(|v|*v)=>return Ok(None),
                            _=stop.wait_for(|v|*v)=>return Ok(None),
                            page=s.reader.page(s.base+(pos-prefix),len)=>page.ok_or(std::io::ErrorKind::UnexpectedEof)?,
                        }
                    };
                    let next = pos + data.len() as u64;
                    Ok::<_, std::io::Error>(Some((Bytes::from(data), (s, next, revoked))))
                },
            ))
        };
        resp.body(body).unwrap()
    }
    pub async fn listen(self) -> Option<Grant> {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .ok()?;
        let path = format!("/{}", uuid::Uuid::new_v4().simple());
        let url = format!("http://{}{path}", listener.local_addr().ok()?);
        let (revoke, revoked) = watch::channel(false);
        let router = Router::new().route(
            &path,
            get(move |m: Method, h: HeaderMap| self.clone().reply(m, h, revoked.clone())),
        );
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Some(Grant { url, task, revoke })
    }
}
pub struct Grant {
    pub url: String,
    revoke: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Grant {
    fn drop(&mut self) {
        self.revoke.send_replace(true);
        self.task.abort();
    }
}
