//! Media response framing and streaming shared by brain-owned relay sources.
//! Callers open the upstream and interpret its status. Only parsed numbers and
//! server-selected media types cross the response header boundary.
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::{Stream, StreamExt, stream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::time::timeout;

use crate::watch::proxy::{self, ByteRange, RELAY_IDLE, RelayCtx};

const MAX_GLOBAL_RELAYS: usize = 32;
const MAX_PER_SOURCE: usize = 8;
/// Streams relayed for addons, all of them together. Four addons at their
/// eight would otherwise take every slot the brain has, and a Jellyfin or
/// Plex play would be refused: this leaves media-server adapters eight.
const MAX_ADDON_RELAYS: usize = 24;
/// One relayed addon file: a player holds a few ranges of it open at once
/// (the stream, a seek, a chapter or cue read), and one leaked grant must
/// not be able to fill its addon's eight.
const MAX_PER_ADDON_FILE: usize = 4;

/// Each source family gets its own variant. IDs are stable across generations.
#[derive(PartialEq, Eq, Hash)]
pub(crate) enum RelayKey {
    Adapter(String),
    /// A configured addon, by id: the same string as an adapter's id is
    /// another source.
    Addon(String),
    /// A credential-bearing debrid provider relayed by the brain (e.g. TorBox).
    Debrid(String),
    /// One file an addon or debrid provider is relaying, under its source limit as well.
    AddonFile(velvet_plugins::RelayId),
    #[cfg(test)]
    Other(String),
}

impl RelayKey {
    fn limit(&self) -> usize {
        match self {
            Self::AddonFile(_) => MAX_PER_ADDON_FILE,
            _ => MAX_PER_SOURCE,
        }
    }
}

pub(crate) struct RelayLimits {
    global: Arc<Semaphore>,
    /// The part of `global` that addons may use between them.
    addons: Arc<Semaphore>,
    sources: Mutex<HashMap<RelayKey, Weak<Semaphore>>>,
}

pub(crate) struct RelayPermits {
    _global: OwnedSemaphorePermit,
    _addons: Option<OwnedSemaphorePermit>,
    _source: OwnedSemaphorePermit,
    _file: Option<OwnedSemaphorePermit>,
}

impl RelayLimits {
    pub(crate) fn new() -> Self {
        Self {
            global: Arc::new(Semaphore::new(MAX_GLOBAL_RELAYS)),
            addons: Arc::new(Semaphore::new(MAX_ADDON_RELAYS)),
            sources: Mutex::new(HashMap::new()),
        }
    }

    /// One of `key`'s slots, when it has one free.
    fn slot(&self, key: RelayKey) -> Option<OwnedSemaphorePermit> {
        let mut sources = self.sources.lock().unwrap_or_else(|e| e.into_inner());
        sources.retain(|_, s| s.strong_count() != 0);
        let source = sources
            .get(&key)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let source = Arc::new(Semaphore::new(key.limit()));
                sources.insert(key, Arc::downgrade(&source));
                source
            });
        source.try_acquire_owned().ok()
    }

    pub(crate) fn try_acquire(&self, key: RelayKey) -> Option<RelayPermits> {
        let global = self.global.clone().try_acquire_owned().ok()?;
        Some(RelayPermits {
            _global: global,
            _addons: None,
            _source: self.slot(key)?,
            _file: None,
        })
    }

    /// A slot for one stream of the file `relay` of addon `addon_id`: one
    /// of the brain's, one of those addons share, one of the addon's and
    /// one of the file's, or none.
    #[cfg(test)]
    pub(crate) fn try_acquire_addon(
        &self,
        addon_id: &str,
        relay: velvet_plugins::RelayId,
    ) -> Option<RelayPermits> {
        let global = self.global.clone().try_acquire_owned().ok()?;
        let addons = self.addons.clone().try_acquire_owned().ok()?;
        let source = self.slot(RelayKey::Addon(addon_id.to_owned()))?;
        Some(RelayPermits {
            _global: global,
            _addons: Some(addons),
            _source: source,
            _file: Some(self.slot(RelayKey::AddonFile(relay))?),
        })
    }

    /// A slot for one stream of `relay`, isolating addon and debrid source
    /// namespaces while sharing the non-adapter relay ceiling so library
    /// adapters always retain their reserved capacity.
    pub(crate) fn try_acquire_relay(
        &self,
        relay: &velvet_plugins::AddonRelay,
    ) -> Option<RelayPermits> {
        let global = self.global.clone().try_acquire_owned().ok()?;
        let addons = self.addons.clone().try_acquire_owned().ok()?;
        let source_key = match relay.relay_kind() {
            velvet_plugins::RelayKind::Addon => RelayKey::Addon(relay.addon_id().to_owned()),
            velvet_plugins::RelayKind::Debrid => RelayKey::Debrid(relay.addon_id().to_owned()),
        };
        let source = self.slot(source_key)?;
        Some(RelayPermits {
            _global: global,
            _addons: Some(addons),
            _source: source,
            _file: Some(self.slot(RelayKey::AddonFile(relay.id()))?),
        })
    }
}

/// Server-controlled Content-Type allowlist (never copies upstream Content-Type,
/// preventing stored XSS on Brain's origin).
pub fn allowlisted_video_mime(container: Option<&str>, filename: &str) -> &'static str {
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase());
    let hint = container
        .map(|c| c.trim().to_ascii_lowercase())
        .or(ext)
        .unwrap_or_default();
    match hint.as_str() {
        "mkv" | "matroska" => "video/x-matroska",
        "mp4" | "m4v" | "mov" | "qt" => "video/mp4",
        "webm" => "video/webm",
        "ts" | "m2ts" | "mpegts" => "video/mp2t",
        "avi" => "video/x-msvideo",
        _ => "application/octet-stream",
    }
}

pub(crate) fn sandbox_headers(headers: &mut HeaderMap) {
    proxy::private_headers(headers);
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
}

pub(crate) fn sandbox_status(status: StatusCode) -> Response {
    let mut resp = status.into_response();
    sandbox_headers(resp.headers_mut());
    resp
}

pub(crate) fn unsatisfiable(total: Option<u64>) -> Response {
    let mut response = proxy::unsatisfiable(total);
    sandbox_headers(response.headers_mut());
    response
}

fn media_headers(mime: &'static str, length: Option<u64>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    sandbox_headers(&mut headers);
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    if let Some(len) = length {
        headers.insert(header::CONTENT_LENGTH, len.into());
    }
    headers
}

pub(crate) fn head_response(mime: &'static str, total: Option<u64>) -> Response {
    (StatusCode::OK, media_headers(mime, total)).into_response()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    start: u64,
    end: u64,
    pub total: u64,
}

impl Span {
    pub(crate) fn normalize(range: ByteRange, total: u64) -> Option<Self> {
        let last = total.checked_sub(1)?;
        let (start, end) = match range {
            ByteRange::Full => (0, last),
            ByteRange::From(start) => (start, last),
            ByteRange::Span(start, end) => (start, end.min(last)),
            ByteRange::Suffix(len) => (total.saturating_sub(len), last),
        };
        (start <= end).then_some(Self { start, end, total })
    }

    pub(crate) fn len(self) -> u64 {
        self.end - self.start + 1
    }

    /// The first and last byte, inclusive.
    pub(crate) fn bounds(self) -> (u64, u64) {
        (self.start, self.end)
    }
}

/// Adapters accept an unsolicited partial reply to Full and a shorter end
/// for From. Pinned sources additionally require the exact normalized span.
pub(crate) fn validate_content_range(
    value: Option<&HeaderValue>,
    requested: ByteRange,
) -> Option<Span> {
    let raw = value?.to_str().ok()?.trim().strip_prefix("bytes ")?;
    let (span, total) = raw.split_once('/')?;
    let (start, end) = span.split_once('-')?;
    let actual = Span {
        start: start.trim().parse().ok()?,
        end: end.trim().parse().ok()?,
        total: total.trim().parse().ok()?,
    };
    if actual.start > actual.end || actual.end >= actual.total {
        return None;
    }
    let expected = Span::normalize(requested, actual.total)?;
    match requested {
        ByteRange::Full => Some(actual),
        ByteRange::From(_) if actual.start == expected.start => Some(actual),
        _ => (actual == expected).then_some(actual),
    }
}

pub(crate) struct MediaHead {
    pub range: ByteRange,
    pub mime: &'static str,
    pub span: Option<Span>,
    pub length: Option<u64>,
}

impl MediaHead {
    fn frame(&self, pinned_size: Option<u64>) -> Option<(StatusCode, HeaderMap, Option<u64>)> {
        let mut length = self.length;
        let mut partial = self.span;
        if let Some(span) = self.span {
            if length.is_some_and(|len| len != span.len()) {
                return None;
            }
            length = Some(span.len());
            if let Some(size) = pinned_size {
                if span != Span::normalize(self.range, size)? {
                    return None;
                }
                if self.range == ByteRange::Full {
                    partial = None;
                }
            }
        } else if self.range != ByteRange::Full || (pinned_size.is_some() && pinned_size != length)
        {
            return None;
        }
        let mut headers = media_headers(self.mime, length);
        let status = if let Some(Span { start, end, total }) = partial {
            headers.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")).ok()?,
            );
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        };
        Some((status, headers, length))
    }
}

pub(crate) struct RelayPolicy {
    pub pinned_size: Option<u64>,
    pub downstream_timeout: Option<Duration>,
}

/// What ends a relayed stream before its bytes do. Every one of these
/// reaches the stream wherever it is waiting: for the upstream to answer,
/// for its next chunk, or for a slow client to take the last one.
struct WatchControl {
    shutdown: watch::Receiver<bool>,
    /// The Watch Here session or the play the stream belongs to, set when
    /// that ends. `None` for a source with neither.
    session_cancel: Option<watch::Receiver<bool>>,
    /// The relay the bytes come from being retired.
    source_stop: Option<velvet_plugins::RelayStop>,
    /// When what the stream was opened under runs out.
    deadline: Option<tokio::time::Instant>,
    _lease: Option<Arc<crate::watch::DebridLease>>,
}

impl WatchControl {
    /// Resolves when the stream has to end. A sender that is gone counts:
    /// whatever owned it is over.
    async fn ended(&mut self) {
        let session = async {
            match &mut self.session_cancel {
                Some(cancel) => {
                    let _ = cancel.wait_for(|stop| *stop).await;
                }
                None => std::future::pending().await,
            }
        };
        let source = async {
            match &mut self.source_stop {
                Some(stop) => stop.stopped().await,
                None => std::future::pending().await,
            }
        };
        let expiry = async {
            match self.deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = self.shutdown.wait_for(|stop| *stop) => {}
            () = session => {}
            () = source => {}
            () = expiry => {}
        }
    }

    /// The same signals for a task of its own, without the lease: that
    /// stays with the stream.
    fn watcher(&self) -> Self {
        Self {
            shutdown: self.shutdown.clone(),
            session_cancel: self.session_cancel.clone(),
            source_stop: self.source_stop.clone(),
            deadline: self.deadline,
            _lease: None,
        }
    }
}

/// What ends the streams of one play of a relayed addon stream, besides the
/// brain shutting down.
pub(crate) struct PlayEnd {
    /// Set when the play is released, expires or loses its relay.
    pub ended: watch::Receiver<bool>,
    /// The relay behind the play being retired.
    pub relay_stop: velvet_plugins::RelayStop,
    /// When the play's grant expires.
    pub deadline: tokio::time::Instant,
}

pub(crate) struct Relay {
    _permits: RelayPermits,
    control: Option<WatchControl>,
    policy: RelayPolicy,
}

impl Relay {
    pub(crate) fn new(
        permits: RelayPermits,
        ctx: Option<RelayCtx<'_>>,
        policy: RelayPolicy,
    ) -> Self {
        Self {
            _permits: permits,
            control: ctx.map(|ctx| WatchControl {
                shutdown: ctx.shutdown,
                session_cancel: Some(ctx.session_cancel),
                // A session on a relayed addon stream holds its relay: when
                // that is retired, a sender blocked on a slow client ends
                // too. The session's own lifetime is its deadline.
                source_stop: ctx.source_stop,
                deadline: None,
                _lease: ctx.lease_hold,
            }),
            policy,
        }
    }

    /// A relay for one play of a stream outside any Watch Here session. It
    /// ends when the play does, when the relay behind it is retired, when
    /// the play's grant expires, and when the brain shuts down.
    pub(crate) fn for_play(
        permits: RelayPermits,
        shutdown: watch::Receiver<bool>,
        play: PlayEnd,
        policy: RelayPolicy,
    ) -> Self {
        Self {
            _permits: permits,
            control: Some(WatchControl {
                shutdown,
                session_cancel: Some(play.ended),
                source_stop: Some(play.relay_stop),
                deadline: Some(play.deadline),
                _lease: None,
            }),
            policy,
        }
    }

    pub(crate) async fn until_cancelled<F: Future>(&mut self, work: F) -> Option<F::Output> {
        let Some(control) = &mut self.control else {
            return Some(work.await);
        };
        tokio::select! {
            biased;
            () = control.ended() => None,
            result = work => Some(result),
        }
    }

    pub(crate) fn respond<
        E: Send + 'static,
        S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    >(
        self,
        head: MediaHead,
        upstream: S,
        on_upstream_idle: fn(&S, Duration),
        live: impl Fn() -> bool + Send + 'static,
        on_bytes: impl Fn(u64) + Send + 'static,
    ) -> Response {
        let Some((status, headers, expected)) = head.frame(self.policy.pinned_size) else {
            return sandbox_status(StatusCode::BAD_GATEWAY);
        };
        let downstream_timeout = self.policy.downstream_timeout;
        // The stream itself watches for its end while it reads. The task
        // that hands chunks to the client watches too, for the time it is
        // waiting on the client and not reading at all.
        let watcher = self.control.as_ref().map(WatchControl::watcher);
        let state = (self, Box::pin(upstream), 0u64, live, on_bytes);
        let chunks = stream::try_unfold(
            state,
            move |(mut relay, mut upstream, streamed, live, on_bytes)| async move {
                if !live() {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "stream revoked",
                    ));
                }
                let Some(next) = relay
                    .until_cancelled(timeout(RELAY_IDLE, upstream.next()))
                    .await
                else {
                    return Ok(None);
                };
                let Some(chunk) = next.map_err(|_| {
                    on_upstream_idle(upstream.as_ref().get_ref(), RELAY_IDLE);
                    io::Error::other("upstream idle timeout")
                })?
                else {
                    if expected.is_some_and(|len| streamed < len) {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "upstream truncated advertised range",
                        ));
                    }
                    return Ok(None);
                };
                let bytes = chunk.map_err(|_| io::Error::other("upstream read failed"))?;
                let n = bytes.len() as u64;
                let streamed = streamed
                    .checked_add(n)
                    .filter(|count| expected.is_none_or(|len| *count <= len))
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "upstream exceeded advertised length",
                        )
                    })?;
                on_bytes(n);
                Ok(Some((bytes, (relay, upstream, streamed, live, on_bytes))))
            },
        );
        let body = match downstream_timeout {
            None => Body::from_stream(chunks),
            Some(wait) => bounded_body(chunks, wait, watcher),
        };
        (status, headers, body).into_response()
    }
}

/// An unpolled body cannot time itself out. Only opt-in sources use a
/// one-chunk queue, reserving capacity before starting the upstream idle timer.
///
/// While the queue is full the sender is not reading the upstream, so
/// nothing the upstream says can end it: it holds the upstream body and its
/// slots until the client takes a chunk, for as long as `wait`. `control`
/// ends that wait at once when the stream is over for another reason.
fn bounded_body(
    chunks: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
    wait: Duration,
    control: Option<WatchControl>,
) -> Body {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        tokio::pin!(chunks);
        let ended = async {
            match control {
                Some(mut control) => control.ended().await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(ended);
        loop {
            let slot = tokio::select! {
                biased;
                () = &mut ended => break,
                slot = timeout(wait, tx.reserve()) => match slot {
                    Ok(Ok(slot)) => slot,
                    _ => break,
                },
            };
            let item = tokio::select! {
                _ = tx.closed() => break,
                item = chunks.next() => item,
            };
            let done = !matches!(item, Some(Ok(_)));
            slot.send(item);
            if done {
                break;
            }
        }
    });
    // A clean EOF is explicit. A disconnected sender means the reader stalled.
    Body::from_stream(stream::try_unfold(rx, |mut rx| async move {
        let item = rx
            .recv()
            .await
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "downstream stalled"))?;
        Ok::<_, io::Error>(item.transpose()?.map(|bytes| (bytes, rx)))
    }))
}

#[cfg(test)]
impl RelayLimits {
    pub(crate) fn assert_idle(&self) {
        assert_eq!(self.global.available_permits(), MAX_GLOBAL_RELAYS);
        assert_eq!(self.addons.available_permits(), MAX_ADDON_RELAYS);
        assert!(
            self.sources
                .lock()
                .unwrap()
                .values()
                .all(|s| s.strong_count() == 0)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_namespaces_have_independent_eights_and_share_thirty_two() {
        let limits = RelayLimits::new();
        let mut held = Vec::new();
        for name in ["a", "b"] {
            for key in [RelayKey::Adapter, RelayKey::Other] {
                for _ in 0..8 {
                    held.push(limits.try_acquire(key(name.into())).unwrap());
                }
                assert!(limits.try_acquire(key(name.into())).is_none());
            }
        }
        assert!(limits.try_acquire(RelayKey::Adapter("c".into())).is_none());
        held.pop();
        assert!(limits.try_acquire(RelayKey::Adapter("c".into())).is_some());
        drop(held);
        limits.assert_idle();
    }

    /// An addon and an adapter of the same id are two sources. One relayed
    /// file takes at most four of its addon's eight, and a refusal at any
    /// of the three limits holds on to nothing.
    #[test]
    fn an_addon_has_its_own_eight_and_each_of_its_files_four() {
        use velvet_plugins::RelayId;
        let file = |n: u8| RelayId::from_hex(&format!("{n:02x}").repeat(16)).unwrap();
        let limits = RelayLimits::new();
        let mut held = Vec::new();
        for _ in 0..8 {
            held.push(
                limits
                    .try_acquire(RelayKey::Adapter("home".into()))
                    .unwrap(),
            );
        }
        for n in [1, 2] {
            for _ in 0..4 {
                held.push(limits.try_acquire_addon("home", file(n)).unwrap());
            }
            assert!(limits.try_acquire_addon("home", file(n)).is_none());
        }
        // The addon's eight are taken: a third file gets none, and another
        // addon is not held back by it.
        assert!(limits.try_acquire_addon("home", file(3)).is_none());
        assert_eq!(limits.global.available_permits(), 16);
        held.push(limits.try_acquire_addon("other", file(3)).unwrap());
        // A file that ran out gave its addon's slot and the brain's back.
        let mut fives = Vec::new();
        for _ in 0..4 {
            fives.push(limits.try_acquire_addon("third", file(4)).unwrap());
        }
        assert!(limits.try_acquire_addon("third", file(4)).is_none());
        assert_eq!(limits.global.available_permits(), 11);
        for _ in 0..4 {
            fives.push(limits.try_acquire_addon("third", file(5)).unwrap());
        }
        drop((held, fives));
        limits.assert_idle();
    }

    /// Addons share twenty-four of the brain's thirty-two streams, so
    /// however many of them are at their own eight, a media-server adapter
    /// still plays. A stream refused at the shared limit keeps nothing.
    #[test]
    fn addon_relays_leave_room_for_an_adapter() {
        use velvet_plugins::RelayId;
        let file = |n: u8| RelayId::from_hex(&format!("{n:02x}").repeat(16)).unwrap();
        let limits = RelayLimits::new();
        let mut held = Vec::new();
        // Three addons, two files each, four streams a file.
        for addon in 0..3u8 {
            for part in 0..2u8 {
                for _ in 0..4 {
                    let relay = file(addon * 2 + part);
                    held.push(
                        limits
                            .try_acquire_addon(&format!("addon-{addon}"), relay)
                            .unwrap(),
                    );
                }
            }
        }
        // A fourth addon has all of its own eight left, and gets none.
        assert!(limits.try_acquire_addon("addon-3", file(9)).is_none());
        assert_eq!(limits.global.available_permits(), 8);
        // Adapters get what is left: all eight of them.
        let mut adapters = Vec::new();
        for _ in 0..8 {
            adapters.push(
                limits
                    .try_acquire(RelayKey::Adapter("jellyfin".into()))
                    .unwrap(),
            );
        }
        assert!(
            limits
                .try_acquire(RelayKey::Adapter("plex".into()))
                .is_none()
        );
        // An addon stream that ends makes room for an addon stream.
        held.pop();
        assert!(
            limits
                .try_acquire(RelayKey::Adapter("plex".into()))
                .is_some()
        );
        held.push(limits.try_acquire_addon("addon-3", file(9)).unwrap());
        drop((held, adapters));
        limits.assert_idle();
    }

    #[test]
    fn pin_requires_the_exact_representation_and_reframes_full_as_ok() {
        let mut head = MediaHead {
            range: ByteRange::Full,
            mime: "video/mp4",
            span: Span::normalize(ByteRange::Full, 8),
            length: Some(8),
        };
        let (status, headers, _) = head.frame(Some(8)).unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_LENGTH], "8");
        assert!(!headers.contains_key(header::CONTENT_RANGE));
        assert!(head.frame(Some(9)).is_none());
        head.span = Span::normalize(ByteRange::From(1), 8);
        head.length = Some(7);
        assert!(head.frame(Some(8)).is_none());
        assert_eq!(head.frame(None).unwrap().0, StatusCode::PARTIAL_CONTENT);
        head.range = ByteRange::Suffix(7);
        assert_eq!(head.frame(Some(8)).unwrap().0, StatusCode::PARTIAL_CONTENT);
        head.span = None;
        head.range = ByteRange::Full;
        assert!(head.frame(Some(8)).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn opt_in_stall_timeout_releases_an_unpolled_response() {
        let limits = RelayLimits::new();
        let permits = limits.try_acquire(RelayKey::Other("a".into())).unwrap();
        let wait = Duration::from_secs(120);
        let relay = Relay::new(
            permits,
            None,
            RelayPolicy {
                pinned_size: Some(2),
                downstream_timeout: Some(wait),
            },
        );
        let response = relay.respond(
            MediaHead {
                range: ByteRange::Full,
                mime: "video/mp4",
                span: None,
                length: Some(2),
            },
            stream::iter([
                Ok::<_, ()>(Bytes::from_static(b"a")),
                Ok(Bytes::from_static(b"b")),
            ]),
            |_, _| panic!("a downstream stall is not an upstream timeout"),
            || true,
            |_| {},
        );
        tokio::task::yield_now().await;
        assert_eq!(limits.global.available_permits(), 31);
        tokio::time::advance(wait).await;
        tokio::task::yield_now().await;
        limits.assert_idle();
        assert!(
            axum::body::to_bytes(response.into_body(), 10)
                .await
                .is_err()
        );
    }
}
