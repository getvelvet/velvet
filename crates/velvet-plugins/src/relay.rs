//! Relays of streams an addon serves itself (`docs/AIOSTREAMS.md`,
//! section 3).
//!
//! The link to such a stream is a key to whatever account the addon streams
//! from (a Usenet provider, the addon's own proxy), and it does not expire.
//! So it never leaves this crate: the brain gets handles and bytes, and no
//! type here can print a URL, a header value or a body.
//!
//! A relay is "a file someone is playing". It lives in its own bounded
//! registry under its own random id, apart from the candidate ticket it was
//! played from: a busy search can evict the ticket, and the file keeps
//! playing.

use std::collections::HashMap;
use std::net::IpAddr;
use std::num::NonZeroU64;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::{BoxStream, Stream};
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use tokio::sync::watch;
use tokio::time::Instant;
use url::Url;

use crate::addons::{
    AddonError, AioRoute, FileIdentity, NetworkScope, PlaybackError, Refusal, SelfServed,
    StremioAddon, TicketEntry, Unsupported, aiostreams_route, base64_decode, check_host,
    content_range, declared_length, drain_map, drain_seq, lenient_visitor, link_scope,
    percent_decode, range_redirect_refusal, scope_allows_ip, strong_etag_digest,
};
use crate::transport::{ByteStream, StreamError, StreamRequest, identity_encoded};
use crate::{HostContext, Inner, ResolvedPlayback};

/// Relays kept at once. Each holds two links and a little state.
pub(crate) const MAX_RELAYS: usize = 256;
/// A relay lives this long after the last press of play on it.
const RELAY_RETENTION: Duration = Duration::from_secs(6 * 60 * 60);
/// A relay nobody has opened this long after its play was pressed is not
/// being watched, and may make room for a new one.
const UNOPENED_GRACE: Duration = Duration::from_secs(10 * 60);

// ---------------------------------------------------------------------------
// What the brain sees
// ---------------------------------------------------------------------------

/// What pressing play on an addon stream came to.
#[derive(Debug, Clone)]
pub enum AddonPlayback {
    /// A file on another host: its URL goes to the player.
    Direct(ResolvedPlayback),
    /// A stream the addon serves itself: the brain relays it, and its URL
    /// stays in the plugin host.
    Relay(AddonRelay),
}

/// The id of an active relay: 128 random bits, unrelated to the candidate
/// ticket it was played from. By itself it opens nothing outside the brain
/// process; the brain still keeps it out of logs.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RelayId([u8; 16]);

impl RelayId {
    fn random() -> Option<Self> {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).ok()?;
        Some(Self(id))
    }

    /// 32 lowercase hex digits, for a URL path.
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The id `to_hex` wrote. Anything else is `None`.
    pub fn from_hex(text: &str) -> Option<Self> {
        let digits = text.as_bytes();
        if digits.len() != 32 {
            return None;
        }
        let nibble = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        };
        let mut id = [0u8; 16];
        for (byte, [high, low]) in id.iter_mut().zip(digits.as_chunks::<2>().0) {
            *byte = nibble(*high)? << 4 | nibble(*low)?;
        }
        Some(Self(id))
    }
}

/// Never the id: a log line is not where it belongs.
impl std::fmt::Debug for RelayId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RelayId(..)")
    }
}

/// A handle to a stream the brain can relay. It holds no URL: the bytes
/// are asked for with [`crate::PluginHost::open_relay`].
#[derive(Clone)]
pub struct AddonRelay {
    id: RelayId,
    addon_id: String,
    incarnation: u64,
    size: NonZeroU64,
    filename: Option<String>,
    kind: SelfServedKind,
}

impl AddonRelay {
    pub fn id(&self) -> RelayId {
        self.id
    }

    pub fn addon_id(&self) -> &str {
        &self.addon_id
    }

    /// The incarnation of the addon this relay was made under. The relay
    /// is dead once the addon is removed, re-added, re-pointed or
    /// re-scoped.
    pub fn incarnation(&self) -> u64 {
        self.incarnation
    }

    /// The file's exact size, as the addon's server reported it.
    pub fn size(&self) -> NonZeroU64 {
        self.size
    }

    /// The file name the addon listed, with configured credentials
    /// scrubbed out. It is the addon's text: treat it as untrusted.
    pub fn filename(&self) -> Option<&str> {
        self.filename.as_deref()
    }

    pub fn kind(&self) -> SelfServedKind {
        self.kind
    }

    /// The bytes `first..=last` of the file, when they are inside it.
    pub fn span(&self, first: u64, last: u64) -> Option<RelaySpan> {
        RelaySpan::new(first, last).filter(|span| span.last < self.size.get())
    }

    /// The whole file.
    pub fn full_span(&self) -> RelaySpan {
        RelaySpan {
            first: 0,
            last: self.size.get() - 1,
        }
    }
}

/// Neither the id nor the file name: an addon chooses the name, and can
/// put anything in it.
impl std::fmt::Debug for AddonRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddonRelay")
            .field("addon_id", &self.addon_id)
            .field("incarnation", &self.incarnation)
            .field("size", &self.size)
            .field("kind", &self.kind)
            .field("has_filename", &self.filename.is_some())
            .finish_non_exhaustive()
    }
}

/// A run of bytes in a file: `first..=last`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelaySpan {
    first: u64,
    last: u64,
}

impl RelaySpan {
    /// `first..=last`, when `first` is not past `last`.
    pub fn new(first: u64, last: u64) -> Option<Self> {
        // `u64::MAX` as a last byte would make the count overflow, and no
        // file is that long.
        (first <= last && last < u64::MAX).then_some(Self { first, last })
    }

    pub fn first(&self) -> u64 {
        self.first
    }

    pub fn last(&self) -> u64 {
        self.last
    }

    /// How many bytes the span covers. At least one.
    pub fn byte_count(&self) -> u64 {
        self.last - self.first + 1
    }
}

/// An open byte range of a relayed file.
#[derive(Debug)]
pub struct OpenedRelay {
    /// The span that was asked for, and is being served.
    pub span: RelaySpan,
    /// The file's exact size.
    pub total: u64,
    pub body: RelayBody,
}

/// The bytes of an open range, as they arrive: exactly as many as the span
/// covers, or an error. It stops when its addon is removed or changed, and
/// when the plugin host shuts down. Dropping it closes the upstream
/// request.
pub struct RelayBody(BoxStream<'static, Result<Bytes, RelayBodyError>>);

impl Stream for RelayBody {
    type Item = Result<Bytes, RelayBodyError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.as_mut().poll_next(cx)
    }
}

impl std::fmt::Debug for RelayBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RelayBody(..)")
    }
}

/// Why the bytes of an open range stopped. Fixed text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayBodyError {
    /// The addon's server broke the connection off.
    Upstream,
    /// The body ended before the span was complete.
    Truncated,
    /// The body went on past the end of the span.
    Overrun,
    /// The addon was removed or changed, or the host is shutting down.
    Stopped,
}

impl std::fmt::Display for RelayBodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Upstream => "the addon's stream broke off",
            Self::Truncated => "the addon's stream ended early",
            Self::Overrun => "the addon sent more than it was asked for",
            Self::Stopped => "the addon behind this stream was changed or removed",
        })
    }
}

impl std::error::Error for RelayBodyError {}

// ---------------------------------------------------------------------------
// The registry
// ---------------------------------------------------------------------------

/// A file someone is playing. Secret: holds the URL its bytes come from.
pub(crate) struct RelayEntry {
    id: RelayId,
    addon_id: String,
    incarnation: u64,
    /// The scope its range requests are made under.
    scope: NetworkScope,
    /// What every answer must match to be this file.
    identity: FileIdentity,
    /// Scrubbed of the credentials configured when play was pressed.
    filename: Option<String>,
    kind: SelfServedKind,
    /// The one address range requests may go to: the one that answered the
    /// resolve, for an addon on a private network that is named, not
    /// numbered. A name can be made to resolve elsewhere later.
    pin: Option<IpAddr>,
    /// Set when the relay is retired: its bodies and pending opens stop.
    stop: watch::Sender<bool>,
    state: Mutex<RelayState>,
    /// Bodies being read right now.
    bodies: AtomicUsize,
    /// Whether any range was ever opened.
    opened: AtomicBool,
}

struct RelayState {
    /// The last press of play on this relay.
    played: Instant,
    slot: Slot,
}

/// Where the bytes are right now.
enum Slot {
    Ready {
        target: Arc<Url>,
    },
    /// The file behind the relay is no longer the one it was made for.
    /// Nothing is asked of it again, and two files are never joined.
    Dead(PlaybackError),
}

impl std::fmt::Debug for RelayEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayEntry")
            .field("addon_id", &self.addon_id)
            .field("incarnation", &self.incarnation)
            .finish_non_exhaustive()
    }
}

impl RelayEntry {
    fn state(&self) -> std::sync::MutexGuard<'_, RelayState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn retire(&self) {
        self.stop.send_replace(true);
    }

    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.state().played) >= RELAY_RETENTION
    }

    /// The handle the brain holds, with the file name scrubbed against
    /// the credentials in force now as well.
    fn handle(&self, current: &Arc<HostContext>) -> AddonRelay {
        AddonRelay {
            id: self.id,
            addon_id: self.addon_id.clone(),
            incarnation: self.incarnation,
            size: self.identity.total,
            filename: self
                .filename
                .clone()
                .map(|name| crate::scrub_visible(name, &[current])),
            kind: self.kind,
        }
    }
}

/// What a new relay is made from.
struct NewRelay {
    addon_id: String,
    incarnation: u64,
    scope: NetworkScope,
    target: Url,
    identity: FileIdentity,
    filename: Option<String>,
    kind: SelfServedKind,
    pin: Option<IpAddr>,
}

/// The files being played through the brain, bounded by its capacity.
///
/// A relay leaves when its six hours are up, when its addon's incarnation
/// ends, or when the host shuts down. When the registry is full, a relay
/// that turned out to be another file, or one nobody ever opened in the
/// ten minutes after its play was pressed, makes room. A relay that was
/// opened is a file someone may be watching, paused or not: a new play is
/// refused as busy before one of those is touched.
///
/// Secret (holds links).
pub(crate) struct RelayRegistry {
    capacity: usize,
    entries: HashMap<RelayId, Arc<RelayEntry>>,
}

impl std::fmt::Debug for RelayRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayRegistry")
            .field("len", &self.entries.len())
            .finish()
    }
}

impl RelayRegistry {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: HashMap::new(),
        }
    }

    /// Relays past their six hours leave the registry. A body still being
    /// read finishes: it was opened in time.
    fn prune(&mut self, now: Instant) {
        self.entries.retain(|_, entry| !entry.expired(now));
    }

    /// A relay that may make room: one that is dead, else the stalest one
    /// that was never opened. Never one with a body being read.
    fn evictable(&self, now: Instant) -> Option<RelayId> {
        self.entries
            .values()
            .filter(|entry| entry.bodies.load(Ordering::SeqCst) == 0)
            .filter_map(|entry| {
                let state = entry.state();
                let rank = match state.slot {
                    Slot::Dead(_) => 0,
                    Slot::Ready { .. }
                        if !entry.opened.load(Ordering::SeqCst)
                            && now.saturating_duration_since(state.played) >= UNOPENED_GRACE =>
                    {
                        1
                    }
                    Slot::Ready { .. } => return None,
                };
                Some((rank, state.played, entry.id))
            })
            .min_by_key(|(rank, played, _)| (*rank, *played))
            .map(|(_, _, id)| id)
    }

    fn admit(&mut self, new: NewRelay, now: Instant) -> Result<Arc<RelayEntry>, PlaybackError> {
        self.prune(now);
        if self.entries.len() >= self.capacity
            && let Some(id) = self.evictable(now)
            && let Some(evicted) = self.entries.remove(&id)
        {
            evicted.retire();
        }
        if self.entries.len() >= self.capacity {
            return Err(PlaybackError::Busy);
        }
        // An id that is already taken is as good as no randomness at all.
        let id = RelayId::random()
            .filter(|id| !self.entries.contains_key(id))
            .ok_or(PlaybackError::Refused(Refusal::Failed))?;
        let entry = Arc::new(RelayEntry {
            id,
            addon_id: new.addon_id,
            incarnation: new.incarnation,
            scope: new.scope,
            identity: new.identity,
            filename: new.filename,
            kind: new.kind,
            pin: new.pin,
            stop: watch::Sender::new(false),
            state: Mutex::new(RelayState {
                played: now,
                slot: Slot::Ready {
                    target: Arc::new(new.target),
                },
            }),
            bodies: AtomicUsize::new(0),
            opened: AtomicBool::new(false),
        });
        self.entries.insert(id, entry.clone());
        Ok(entry)
    }

    fn get(&mut self, id: &RelayId, now: Instant) -> Option<Arc<RelayEntry>> {
        self.prune(now);
        self.entries.get(id).cloned()
    }

    /// Retire the relays of addon incarnations that are gone: `live(addon
    /// id, incarnation)` says which are still configured. Their bodies and
    /// pending opens stop.
    pub(crate) fn retain(&mut self, live: impl Fn(&str, u64) -> bool) {
        self.entries.retain(|_, entry| {
            let keep = live(&entry.addon_id, entry.incarnation);
            if !keep {
                entry.retire();
            }
            keep
        });
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// When the host goes, so does every stream through it.
impl Drop for RelayRegistry {
    fn drop(&mut self) {
        for entry in self.entries.values() {
            entry.retire();
        }
    }
}

/// Resolves once the relay is retired. A registry that is gone counts.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopped| *stopped).await;
}

// ---------------------------------------------------------------------------
// Opening a range
// ---------------------------------------------------------------------------

/// What the answer to a range request is.
enum RangeAnswer {
    /// The bytes that were asked for, of the file the relay was made for.
    Bytes,
    /// The target no longer answers for the file (401, 403, 404 or 410).
    Stale(u16),
    /// Another file than the one the relay was made for.
    Changed,
    Failed(PlaybackError),
}

/// Judge the head of an answer to `Range: bytes=<span>` from `target`.
/// Only a `206` for exactly that span of exactly that file, sent as is,
/// carries bytes to relay. Nothing is followed.
fn judge_range(
    target: &Url,
    identity: &FileIdentity,
    span: RelaySpan,
    status: u16,
    headers: &[(String, String)],
) -> RangeAnswer {
    let failed = RangeAnswer::Failed(PlaybackError::Refused(Refusal::Failed));
    match status {
        206 => {
            if !identity_encoded(headers) {
                return failed;
            }
            let Some((first, last, total)) = content_range(headers) else {
                return failed;
            };
            if total != identity.total {
                return RangeAnswer::Changed;
            }
            if let (Some(pinned), Some(sent)) = (identity.etag, strong_etag_digest(headers))
                && pinned != sent
            {
                return RangeAnswer::Changed;
            }
            if (first, last) != (span.first, span.last) {
                return failed;
            }
            // A declared length that disagrees with the span is a body
            // that would run short or long.
            match declared_length(headers) {
                Ok(None) => RangeAnswer::Bytes,
                Ok(Some(length)) if length == span.byte_count() => RangeAnswer::Bytes,
                _ => failed,
            }
        }
        // A redirect in the middle of a stream is an error clip or an
        // attack. A known clip gives its reason; nothing is followed.
        301 | 302 | 303 | 307 | 308 => RangeAnswer::Failed(PlaybackError::Refused(
            range_redirect_refusal(target, headers),
        )),
        // The range was ignored.
        200 => RangeAnswer::Failed(PlaybackError::Unsupported(Unsupported::NotSeekable)),
        401 | 403 | 404 | 410 => RangeAnswer::Stale(status),
        // A span inside the file cannot be unsatisfiable for that file.
        416 => RangeAnswer::Changed,
        429 => RangeAnswer::Failed(PlaybackError::Refused(Refusal::RateLimited)),
        status => RangeAnswer::Failed(PlaybackError::Addon(AddonError::Status(status))),
    }
}

/// What a stale target means when nothing can renew it.
fn stale_error(status: u16) -> PlaybackError {
    match status {
        401 | 403 => PlaybackError::Refused(Refusal::Account),
        _ => PlaybackError::Refused(Refusal::SourceGone),
    }
}

/// Counts a body being read against its relay until it is dropped.
struct OpenBody(Arc<RelayEntry>);

impl Drop for OpenBody {
    fn drop(&mut self) {
        self.0.bodies.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The body of an open range: `upstream` cut to exactly the span's length.
/// The upstream request is let go the moment the body ends, in whatever
/// way, without waiting for the caller to drop it.
fn relay_body(
    entry: Arc<RelayEntry>,
    span: RelaySpan,
    upstream: ByteStream,
    stop: watch::Receiver<bool>,
) -> RelayBody {
    struct Reading {
        upstream: ByteStream,
        remaining: u64,
        stop: watch::Receiver<bool>,
        _open: OpenBody,
    }
    entry.bodies.fetch_add(1, Ordering::SeqCst);
    entry.opened.store(true, Ordering::SeqCst);
    let reading = Reading {
        upstream,
        remaining: span.byte_count(),
        stop,
        _open: OpenBody(entry),
    };
    RelayBody(Box::pin(futures::stream::unfold(
        Some(reading),
        |reading| async move {
            let mut reading = reading?;
            loop {
                let next = tokio::select! {
                    biased;
                    _ = stopped(&mut reading.stop) => {
                        return Some((Err(RelayBodyError::Stopped), None));
                    }
                    next = reading.upstream.next() => next,
                };
                let error = match next {
                    Some(Ok(chunk)) if chunk.is_empty() => continue,
                    Some(Ok(chunk)) if chunk.len() as u64 > reading.remaining => {
                        RelayBodyError::Overrun
                    }
                    Some(Ok(chunk)) => {
                        reading.remaining -= chunk.len() as u64;
                        return Some((Ok(chunk), Some(reading)));
                    }
                    // Everything asked for has arrived: how the
                    // connection ends after that changes nothing.
                    Some(Err(_)) | None if reading.remaining == 0 => return None,
                    Some(Err(_)) => RelayBodyError::Upstream,
                    None => RelayBodyError::Truncated,
                };
                return Some((Err(error), None));
            }
        },
    )))
}

impl Inner {
    fn incarnation_live(&self, addon_id: &str, incarnation: u64) -> bool {
        self.routes()
            .addons
            .iter()
            .any(|a| a.id == addon_id && a.incarnation == incarnation)
    }

    fn relays(&self) -> std::sync::MutexGuard<'_, RelayRegistry> {
        self.relays.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start a relay of what `ticket`'s link resolved to. `Busy` when the
    /// registry is full of files that may be being watched.
    pub(crate) fn admit_relay(
        &self,
        addon: &StremioAddon,
        ticket: &TicketEntry,
        served: SelfServed,
        admitted: &Arc<HostContext>,
    ) -> Result<RelayId, PlaybackError> {
        let scope = link_scope(&addon.url, addon.scope, &served.target);
        // A named host under the private-network opt-in can be made to
        // resolve to another machine on the home network later. Its range
        // requests go to the address that answered just now, or nowhere.
        let named = matches!(served.target.host(), Some(url::Host::Domain(_)));
        let pin = if scope == NetworkScope::PrivateOptIn && named {
            let peer = served
                .peer
                .ok_or(PlaybackError::Addon(AddonError::Network))?;
            if !scope_allows_ip(scope, peer) {
                return Err(PlaybackError::Addon(AddonError::Blocked));
            }
            Some(peer)
        } else {
            None
        };
        let current = self.context();
        let new = NewRelay {
            addon_id: addon.id.clone(),
            incarnation: addon.incarnation,
            scope,
            kind: self_served_kind(&ticket.url, &served.target),
            target: served.target,
            identity: served.identity,
            filename: ticket
                .filename
                .clone()
                .map(|name| crate::scrub_visible(name, &[admitted, &current])),
            pin,
        };
        let entry = {
            // Checked with the registry held: a relay for an addon that is
            // being removed either sees it gone here, or is swept when the
            // removal is published.
            let mut relays = self.relays();
            if !self.incarnation_live(&addon.id, addon.incarnation) {
                return Err(PlaybackError::AddonChanged);
            }
            relays.admit(new, Instant::now())?
        };
        tracing::info!(
            addon = %addon.id,
            total_bytes = entry.identity.total.get(),
            kind = ?entry.kind,
            via = ?served.via,
            strong_etag = entry.identity.etag.is_some(),
            pinned = entry.pin.is_some(),
            "addon serves this stream itself; relay ready"
        );
        Ok(entry.id)
    }

    /// The relay `id` stands for, when it can still be played: known, not
    /// past its six hours, still the file it was made for, and its addon
    /// still the incarnation it was made under.
    fn playable_relay(&self, id: &RelayId) -> Option<Arc<RelayEntry>> {
        let entry = self.relays().get(id, Instant::now())?;
        let ready = matches!(entry.state().slot, Slot::Ready { .. });
        (ready && self.incarnation_live(&entry.addon_id, entry.incarnation)).then_some(entry)
    }

    /// Another press of play on relay `id`, when it can still be played:
    /// its six hours start again.
    pub(crate) fn replay_relay(&self, id: &RelayId) -> bool {
        match self.playable_relay(id) {
            Some(entry) => {
                entry.state().played = Instant::now();
                true
            }
            None => false,
        }
    }

    pub(crate) fn relay_handle(&self, id: &RelayId) -> Option<AddonRelay> {
        let entry = self.playable_relay(id)?;
        Some(entry.handle(&self.context()))
    }

    pub(crate) fn relay_is_live(&self, relay: &AddonRelay) -> bool {
        self.playable_relay(&relay.id).is_some_and(|entry| {
            entry.addon_id == relay.addon_id && entry.incarnation == relay.incarnation
        })
    }

    /// The entry a handle stands for, or why it no longer opens.
    fn relay_entry(&self, relay: &AddonRelay) -> Result<Arc<RelayEntry>, PlaybackError> {
        if !self.incarnation_live(&relay.addon_id, relay.incarnation) {
            return Err(PlaybackError::AddonChanged);
        }
        self.relays()
            .get(&relay.id, Instant::now())
            .filter(|entry| {
                entry.addon_id == relay.addon_id && entry.incarnation == relay.incarnation
            })
            .ok_or(PlaybackError::Expired)
    }

    /// Open `span` of a relayed file: one request to where the file is,
    /// answered by `deadline` or not at all. See
    /// [`crate::PluginHost::open_relay`].
    pub(crate) async fn open_relay(
        &self,
        relay: &AddonRelay,
        span: RelaySpan,
        deadline: Instant,
    ) -> Result<OpenedRelay, PlaybackError> {
        let entry = self.relay_entry(relay)?;
        let total = entry.identity.total.get();
        if span.last >= total {
            return Err(PlaybackError::Refused(Refusal::Failed));
        }
        let mut stop = entry.stop.subscribe();
        let target = match &entry.state().slot {
            Slot::Ready { target } => target.clone(),
            Slot::Dead(error) => return Err(*error),
        };
        let (status, response) =
            request_range(self, &entry, &target, span, deadline, &mut stop).await?;
        match judge_range(&target, &entry.identity, span, status, &response.headers) {
            RangeAnswer::Bytes => {}
            RangeAnswer::Stale(status) => return Err(stale_error(status)),
            RangeAnswer::Changed => {
                // For good: whatever answers at this address now is not
                // the file that was being played.
                let error = PlaybackError::SourceChanged;
                entry.state().slot = Slot::Dead(error);
                tracing::warn!(addon = %entry.addon_id, "the file behind an addon relay changed; relay ended");
                return Err(error);
            }
            RangeAnswer::Failed(error) => return Err(error),
        }
        // The addon may have been removed while its server was answering.
        if *stop.borrow() {
            return Err(PlaybackError::AddonChanged);
        }
        Ok(OpenedRelay {
            span,
            total,
            body: relay_body(entry, span, response.body, stop),
        })
    }
}

/// One range request to `target`, answered by `deadline`. The status comes
/// back beside the response so a caller can judge it and drop the body.
async fn request_range(
    inner: &Inner,
    entry: &RelayEntry,
    target: &Url,
    span: RelaySpan,
    deadline: Instant,
    stop: &mut watch::Receiver<bool>,
) -> Result<(u16, crate::transport::StreamResponse), PlaybackError> {
    let started = Instant::now();
    let budget = deadline.saturating_duration_since(started);
    let timed_out = PlaybackError::Addon(AddonError::Timeout(budget.as_millis() as u64));
    if budget.is_zero() {
        return Err(timed_out);
    }
    // An address literal never reaches the resolver that filters names.
    check_host(target, entry.scope).map_err(|_| PlaybackError::Addon(AddonError::Blocked))?;
    let request = StreamRequest {
        url: target.clone(),
        headers: vec![(
            "range".into(),
            format!("bytes={}-{}", span.first, span.last),
        )],
        head_timeout: budget,
        pin: entry.pin,
    };
    let opening = inner
        .addon_transports
        .for_scope(entry.scope)
        .open_stream(request);
    let opened = tokio::select! {
        biased;
        _ = stopped(stop) => return Err(PlaybackError::AddonChanged),
        opened = tokio::time::timeout_at(deadline, opening) => opened,
    };
    match opened {
        Ok(Ok(response)) => Ok((response.status, response)),
        Ok(Err(StreamError::Timeout)) | Err(_) => Err(timed_out),
        Ok(Err(StreamError::Blocked)) => Err(PlaybackError::Addon(AddonError::Blocked)),
        // The bytes would not be the file's.
        Ok(Err(StreamError::Encoded)) => Err(PlaybackError::Refused(Refusal::Failed)),
        Ok(Err(StreamError::Unsupported | StreamError::Network | StreamError::Body)) => {
            Err(PlaybackError::Addon(AddonError::Network))
        }
    }
}

// ---------------------------------------------------------------------------
// What kind of stream it is
// ---------------------------------------------------------------------------

/// What kind of stream an addon serves itself, as far as its links say.
///
/// Best effort, and only for AIOStreams: the kind is read from the playback
/// link, which AIOStreams replaces with an opaque key when its file-info
/// store is on and the link would otherwise be long.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SelfServedKind {
    /// AIOStreams' own engine streaming a Usenet release.
    Usenet,
    /// AIOStreams' own engine streaming a torrent, from the connection
    /// AIOStreams itself runs on.
    Torrent,
    /// AIOStreams' built-in proxy passing another server's file through.
    /// What is behind the proxy cannot be read.
    Proxy,
    /// Anything else: another addon, or a link that does not say.
    Unknown,
}

/// The kind of a stream that `link` resolved to `target` for.
pub(crate) fn self_served_kind(link: &Url, target: &Url) -> SelfServedKind {
    match aiostreams_route(target) {
        Some(AioRoute::Proxy) => SelfServedKind::Proxy,
        // One engine route serves Usenet and torrents alike, and its token
        // is encrypted: only the playback link that led here says which.
        Some(AioRoute::Engine) => match playback_link_type(link) {
            Some(LinkType::Usenet) => SelfServedKind::Usenet,
            Some(LinkType::Torrent) => SelfServedKind::Torrent,
            None => SelfServedKind::Unknown,
        },
        _ => SelfServedKind::Unknown,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkType {
    Usenet,
    Torrent,
}

/// The stream type an AIOStreams playback link was made for, when the link
/// carries it readably.
///
/// AIOStreams 2.39.0 builds the link as
/// `/api/v1/debrid/playback/<auth>/<fallback>/<file info>/<metadata>/<name>`
/// (older links have no `<fallback>` segment). `<file info>` is url-safe
/// base64 of a JSON object with a `type` of `usenet` or `torrent`, unless
/// AIOStreams swapped it for a SHA-256 key into its file-info store, which
/// it does by default once the base64 passes 500 characters. A key decodes
/// to nothing readable, and the answer is `None`.
///
/// Only `type` is read. The rest of the object can hold an NZB URL with an
/// indexer key: it is skipped as it is parsed and kept nowhere.
fn playback_link_type(link: &Url) -> Option<LinkType> {
    let mut segments = link.path().split('/').skip(1);
    for literal in ["api", "v1", "debrid", "playback"] {
        if !percent_decode(segments.next()?).eq_ignore_ascii_case(literal) {
            return None;
        }
    }
    // What is left are the route's parameters.
    let mut params: Vec<&str> = segments.collect();
    if params.last() == Some(&"") {
        params.pop();
    }
    let file_info = match params.len() {
        5 => params[2],
        4 => params[1],
        _ => return None,
    };
    let decoded = base64_decode(percent_decode(file_info).trim_end_matches('='))?;
    serde_json::from_slice::<FileInfoType>(&decoded).ok()?.0
}

/// The `type` of an AIOStreams file-info object. A duplicate key keeps the
/// last value, as `JSON.parse` does.
struct FileInfoType(Option<LinkType>);

impl<'de> Deserialize<'de> for FileInfoType {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<LinkType>;
            lenient_visitor!(Option<LinkType>);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|_| None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut found = None;
                while let Some(IsTypeKey(is_type)) = map.next_key()? {
                    if is_type {
                        found = map.next_value::<TypeValue>()?.0;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(found)
            }
        }
        d.deserialize_any(V).map(FileInfoType)
    }
}

/// Whether an object key is `type`. Keys are compared as they are read and
/// not copied.
struct IsTypeKey(bool);

impl<'de> Deserialize<'de> for IsTypeKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = bool;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object key")
            }
            fn visit_str<E: de::Error>(self, key: &str) -> Result<bool, E> {
                Ok(key == "type")
            }
        }
        d.deserialize_str(V).map(IsTypeKey)
    }
}

/// The value of `type`: one of the two words, or nothing.
struct TypeValue(Option<LinkType>);

impl<'de> Deserialize<'de> for TypeValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<LinkType>;
            lenient_visitor!(Option<LinkType>);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(match value {
                    "usenet" => Some(LinkType::Usenet),
                    "torrent" => Some(LinkType::Torrent),
                    _ => None,
                })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|_| None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map).map(|_| None)
            }
        }
        d.deserialize_any(V).map(TypeValue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AIO: &str = "https://aio.example.com";

    fn identity(total: u64) -> FileIdentity {
        FileIdentity {
            total: NonZeroU64::new(total).unwrap(),
            etag: None,
        }
    }

    fn new_relay(addon: &str, incarnation: u64) -> NewRelay {
        NewRelay {
            addon_id: addon.into(),
            incarnation,
            scope: NetworkScope::Public,
            target: Url::parse(&format!("{AIO}/api/v1/engine/stream/SENTINELtoken/f.mkv")).unwrap(),
            identity: identity(5_000_000),
            filename: Some("SENTINELname.mkv".into()),
            kind: SelfServedKind::Usenet,
            pin: None,
        }
    }

    /// A body being read from `entry`, as far as the registry can tell.
    fn body_of(entry: &Arc<RelayEntry>) -> RelayBody {
        relay_body(
            entry.clone(),
            RelaySpan::new(0, 9).unwrap(),
            ByteStream::new(futures::stream::pending()),
            entry.stop.subscribe(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn the_registry_is_bounded_and_never_evicts_a_file_that_was_opened() {
        const SECOND: Duration = Duration::from_secs(1);
        let mut registry = RelayRegistry::new(3);
        let admit =
            |registry: &mut RelayRegistry| registry.admit(new_relay("aio", 1), Instant::now());
        let opened = admit(&mut registry).unwrap();
        tokio::time::advance(SECOND).await;
        let unopened = admit(&mut registry).unwrap();
        tokio::time::advance(SECOND).await;
        let reading = admit(&mut registry).unwrap();
        assert_ne!(opened.id, unopened.id);
        assert!(!format!("{registry:?} {opened:?}").contains("SENTINEL"));

        // One was read and let go, one is being read, one was never opened.
        drop(body_of(&opened));
        let body = body_of(&reading);
        assert_eq!(
            (
                opened.bodies.load(Ordering::SeqCst),
                reading.bodies.load(Ordering::SeqCst)
            ),
            (0, 1)
        );

        // Full, and inside the ten minutes: nothing may go.
        assert_eq!(admit(&mut registry).unwrap_err(), PlaybackError::Busy);
        assert_eq!(registry.len(), 3);

        // After them, only the one nobody ever opened makes room.
        tokio::time::advance(UNOPENED_GRACE).await;
        let fourth = admit(&mut registry).unwrap();
        assert_eq!(registry.len(), 3);
        let now = Instant::now();
        assert!(registry.get(&unopened.id, now).is_none());
        assert!(*unopened.stop.borrow(), "an evicted relay is retired");
        assert!(
            registry.get(&opened.id, now).is_some() && registry.get(&reading.id, now).is_some()
        );

        // The newcomer is unopened too, but its own ten minutes have not
        // passed, and the others were opened: busy again.
        assert_eq!(admit(&mut registry).unwrap_err(), PlaybackError::Busy);

        // A relay whose file changed goes first, unless a body from before
        // the change is still being read.
        reading.state().slot = Slot::Dead(PlaybackError::SourceChanged);
        assert_eq!(admit(&mut registry).unwrap_err(), PlaybackError::Busy);
        drop(body);
        let fifth = admit(&mut registry).unwrap();
        let now = Instant::now();
        assert!(registry.get(&reading.id, now).is_none());
        assert!(registry.get(&fourth.id, now).is_some() && registry.get(&fifth.id, now).is_some());

        // Six hours after its play was pressed a relay is gone without
        // being retired: a body opened in time may still be read.
        tokio::time::advance(RELAY_RETENTION - UNOPENED_GRACE - 2 * SECOND).await;
        let now = Instant::now();
        assert!(registry.get(&opened.id, now).is_none());
        assert!(!*opened.stop.borrow());
        assert!(registry.get(&fourth.id, now).is_some());
        assert_eq!(registry.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_dead_incarnation_or_a_dropped_registry_retires_its_relays() {
        let mut registry = RelayRegistry::new(8);
        let now = Instant::now();
        let old = registry.admit(new_relay("aio", 1), now).unwrap();
        let current = registry.admit(new_relay("aio", 2), now).unwrap();
        let other = registry.admit(new_relay("two", 1), now).unwrap();
        let mut body = body_of(&old);

        registry.retain(|addon, incarnation| (addon, incarnation) != ("aio", 1));
        assert_eq!(registry.len(), 2);
        assert!(*old.stop.borrow() && !*current.stop.borrow() && !*other.stop.borrow());
        // The body of the retired relay stops by itself.
        assert_eq!(body.next().await, Some(Err(RelayBodyError::Stopped)));
        assert_eq!(body.next().await, None);
        assert_eq!(old.bodies.load(Ordering::SeqCst), 0, "let go at once");

        let mut kept = body_of(&current);
        drop(registry);
        assert!(*current.stop.borrow() && *other.stop.borrow());
        assert_eq!(kept.next().await, Some(Err(RelayBodyError::Stopped)));
    }

    #[test]
    fn a_range_answer_is_judged_by_its_status_span_total_tag_and_encoding() {
        let target =
            Url::parse(&format!("{AIO}/api/v1/engine/stream/SENTINELtoken/f.mkv")).unwrap();
        let tagged = |tag: &str| -> [u8; 32] {
            strong_etag_digest(&[("etag".to_string(), tag.to_string())]).unwrap()
        };
        let pinned = FileIdentity {
            total: NonZeroU64::new(1000).unwrap(),
            etag: Some(tagged("\"v1\"")),
        };
        let span = RelaySpan::new(100, 199).unwrap();
        let judge = |status: u16, headers: &[(&str, &str)]| {
            let headers: Vec<(String, String)> = headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect();
            match judge_range(&target, &pinned, span, status, &headers) {
                RangeAnswer::Bytes => "bytes".to_string(),
                RangeAnswer::Stale(status) => format!("stale {status}"),
                RangeAnswer::Changed => "changed".to_string(),
                RangeAnswer::Failed(error) => format!("{error:?}"),
            }
        };
        let failed = "Refused(Failed)";
        const RANGE: (&str, &str) = ("Content-Range", "bytes 100-199/1000");

        for headers in [
            &[RANGE][..],
            &[RANGE, ("Content-Length", "100")][..],
            &[RANGE, ("ETag", "\"v1\""), ("Content-Encoding", "identity")][..],
            // A weak tag says nothing either way.
            &[RANGE, ("ETag", "W/\"v2\"")][..],
        ] {
            assert_eq!(judge(206, headers), "bytes", "{headers:?}");
        }
        for (headers, expected) in [
            // Another file.
            (&[("Content-Range", "bytes 100-199/1001")][..], "changed"),
            (&[RANGE, ("ETag", "\"v2\"")][..], "changed"),
            // Another span of the right file, or no span at all.
            (&[("Content-Range", "bytes 0-99/1000")][..], failed),
            (&[("Content-Range", "bytes 100-198/1000")][..], failed),
            (&[("Content-Range", "bytes 100-199/*")][..], failed),
            (&[][..], failed),
            (&[RANGE, RANGE][..], failed),
            // A body that would run short or long, or is not the bytes.
            (&[RANGE, ("Content-Length", "99")][..], failed),
            (
                &[RANGE, ("Content-Length", "100"), ("Content-Length", "100")][..],
                failed,
            ),
            (&[RANGE, ("Content-Length", "1e2")][..], failed),
            (&[RANGE, ("Content-Encoding", "gzip")][..], failed),
            (&[RANGE, ("Content-Encoding", "identity, gzip")][..], failed),
        ] {
            assert_eq!(judge(206, headers), expected, "{headers:?}");
        }

        for (status, expected) in [
            (200, "Unsupported(NotSeekable)"),
            (401, "stale 401"),
            (403, "stale 403"),
            (404, "stale 404"),
            (410, "stale 410"),
            (416, "changed"),
            (429, "Refused(RateLimited)"),
            (500, "Addon(Status(500))"),
            (304, "Addon(Status(304))"),
            (300, "Addon(Status(300))"),
        ] {
            assert_eq!(judge(status, &[RANGE]), expected, "{status}");
        }
        // A redirect is never followed. Only a clip on the target's own
        // origin names a reason.
        for status in [301, 302, 303, 307, 308] {
            for (location, expected) in [
                ("/static/downloading.mp4", "Refused(NotReady)"),
                ("/static/403.mp4", "Refused(Account)"),
                ("/static/whatever.mp4", failed),
                ("/api/v1/engine/stream/other/f.mkv", failed),
                (
                    "https://elsewhere.example.net/static/downloading.mp4",
                    failed,
                ),
                ("http://aio.example.com/static/downloading.mp4", failed),
                ("", failed),
            ] {
                assert_eq!(
                    judge(status, &[("Location", location)]),
                    expected,
                    "{status} {location}"
                );
            }
            assert_eq!(judge(status, &[]), failed);
            let twice = [("Location", "/static/downloading.mp4"); 2];
            assert_eq!(judge(status, &twice), failed, "two targets is no target");
        }
    }

    // -----------------------------------------------------------------
    // An addon named on a private network
    // -----------------------------------------------------------------

    use crate::transport::{Lookup, ReqwestTransport};
    use std::net::SocketAddr;

    /// Where `aio.home.test` is: the fake addon at first, and after the
    /// flip the IPv6 loopback, where nothing listens.
    struct Rebinding {
        rebound: AtomicBool,
        asked: AtomicUsize,
    }

    impl Lookup for Rebinding {
        fn lookup(
            &self,
            _host: String,
        ) -> futures::future::BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let addr = match self.rebound.load(Ordering::SeqCst) {
                false => "127.0.0.1:0",
                true => "[::1]:0",
            };
            Box::pin(async move { Ok(vec![addr.parse().unwrap()]) })
        }
    }

    const FILM_BYTES: u64 = 2 * 1024 * 1024;

    fn film(first: u64, last: u64) -> Vec<u8> {
        (first..=last).map(|at| (at * 7 + at / 251) as u8).collect()
    }

    /// A one-stream AIOStreams: a listing, a playback link that redirects
    /// to the engine, and the engine serving ranges of the film.
    async fn tiny_aio() -> (u16, tokio::task::JoinHandle<()>) {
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
                    let path = head.split_whitespace().nth(1).unwrap_or("/");
                    let range = head
                        .lines()
                        .find(|line| line.to_ascii_lowercase().starts_with("range:"))
                        .and_then(|line| line.split_once('=')?.1.trim().split_once('-'))
                        .and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)));
                    let (status, headers, body) = if path.ends_with(".json") {
                        let body = format!(
                            r#"{{"streams":[{{"name":"AIO","description":"📄 Film.mkv\n💾 2 MB","url":"http://aio.home.test:{port}/play/1"}}]}}"#
                        );
                        ("200 OK", String::new(), body.into_bytes())
                    } else if path == "/play/1" {
                        (
                            "302 Found",
                            "Location: /api/v1/engine/stream/token/Film.mkv\r\n".into(),
                            Vec::new(),
                        )
                    } else if let (true, Some((first, last))) =
                        (path.starts_with("/api/v1/engine/"), range)
                    {
                        (
                            "206 Partial Content",
                            format!("Content-Range: bytes {first}-{last}/{FILM_BYTES}\r\n"),
                            film(first, last),
                        )
                    } else {
                        ("404 Not Found", String::new(), Vec::new())
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                });
            }
        });
        (port, task)
    }

    /// An addon on a private network that is configured by name: its relay
    /// keeps talking to the address that answered the resolve. A name that
    /// is later made to point somewhere else (DNS rebinding) moves nothing.
    #[tokio::test]
    async fn a_relay_of_a_named_private_addon_stays_on_the_address_that_answered() {
        let (port, server) = tiny_aio().await;
        let lookup = Arc::new(Rebinding {
            rebound: AtomicBool::new(false),
            asked: AtomicUsize::new(0),
        });
        let private: Arc<dyn crate::HttpTransport> = Arc::new(
            ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, lookup.clone())
                .unwrap(),
        );
        let dir = std::env::temp_dir().join(format!("velvet-relay-pin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let secrets = crate::SecretConfig {
            addons: [(
                "home".to_string(),
                crate::AddonSecret {
                    url: format!("http://aio.home.test:{port}/SENTINELconfig0123456789"),
                    allow_private_network: true,
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let host = crate::PluginHost::load_inner(
            &dir,
            secrets,
            private.clone(),
            crate::AddonTransports {
                public: private.clone(),
                private,
            },
            crate::CompileCache::None,
        )
        .await
        .unwrap();
        let ids = velvet_proto::ExternalIds {
            imdb: Some("tt0133093".into()),
            ..Default::default()
        };
        let scrape = || {
            host.scrape_all(
                &ids,
                velvet_proto::MediaKind::Movie,
                "Film",
                None,
                None,
                None,
            )
        };
        let streams = scrape().await;
        let ticket = &streams.first().expect("the addon's one stream").id;
        let AddonPlayback::Relay(relay) = host.resolve_playback(ticket).await.unwrap() else {
            panic!("expected a relay");
        };

        // The name now points at another machine.
        lookup.rebound.store(true, Ordering::SeqCst);
        let asked = lookup.asked.load(Ordering::SeqCst);
        let deadline = || Instant::now() + Duration::from_secs(10);
        for (first, last) in [
            (0, 999),
            (1_000_000, 1_000_999),
            (FILM_BYTES - 5, FILM_BYTES - 1),
        ] {
            let span = relay.span(first, last).unwrap();
            let mut opened = host.open_relay(&relay, span, deadline()).await.unwrap();
            let mut got = Vec::new();
            while let Some(chunk) = opened.body.next().await {
                got.extend_from_slice(&chunk.unwrap());
            }
            assert_eq!(got, film(first, last));
        }
        assert_eq!(
            lookup.asked.load(Ordering::SeqCst),
            asked,
            "a pinned range never asks where the name is"
        );
        // Anything that does ask is sent to the other machine: the pin is
        // what kept the relay where it was.
        assert!(scrape().await.is_empty());
        assert!(lookup.asked.load(Ordering::SeqCst) > asked);
        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// Planted where an NZB URL carries an indexer's API key.
    const NZB_SENTINEL: &str = "SENTINELindexerAPIKEY";

    /// What AIOStreams' `toUrlSafeBase64` does.
    fn url_safe_base64(text: &str) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in text.as_bytes().chunks(3) {
            let n = chunk.iter().fold(0u32, |acc, b| (acc << 8) | u32::from(*b))
                << (8 * (3 - chunk.len()));
            for i in 0..=chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            }
        }
        out
    }

    fn playback_link(file_info: &str) -> Url {
        Url::parse(&format!(
            "{AIO}/api/v1/debrid/playback/ENCRYPTEDauth/-/{file_info}/metadata-id/Film.2160p.mkv"
        ))
        .unwrap()
    }

    fn engine() -> Url {
        Url::parse(&format!(
            "{AIO}/api/v1/engine/stream/ENCRYPTEDtoken/Film.mkv"
        ))
        .unwrap()
    }

    fn usenet_info() -> String {
        format!(
            r#"{{"type":"usenet","nzb":"https://indexer.example.net/api?t=get&id=1&apikey={NZB_SENTINEL}","title":"Film.2160p","hash":"0123456789abcdef0123456789abcdef"}}"#
        )
    }

    #[test]
    fn the_stream_type_is_read_from_an_aiostreams_playback_link() {
        let torrent =
            r#"{"type":"torrent","hash":"aa","sources":["udp://tracker.example.org:1337"]}"#;
        for (info, expected) in [
            (usenet_info(), SelfServedKind::Usenet),
            (torrent.to_string(), SelfServedKind::Torrent),
            // Key order is whatever the addon wrote.
            (
                r#"{"title":"t","nested":{"type":"torrent"},"type":"usenet"}"#.to_string(),
                SelfServedKind::Usenet,
            ),
            // The last duplicate wins, as in `JSON.parse`.
            (
                r#"{"type":"usenet","type":"torrent"}"#.to_string(),
                SelfServedKind::Torrent,
            ),
        ] {
            let link = playback_link(&url_safe_base64(&info));
            assert_eq!(self_served_kind(&link, &engine()), expected, "{info}");
        }
        // The route before a fallback key was added to it, the engine's
        // older address, and a spelling the router still accepts.
        let legacy = Url::parse(&format!(
            "{AIO}/api/v1/debrid/playback/ENCRYPTEDauth/{}/metadata-id/Film.mkv",
            url_safe_base64(&usenet_info())
        ))
        .unwrap();
        let old_engine = Url::parse(&format!("{AIO}/api/v1/usenet/stream/token")).unwrap();
        assert_eq!(
            self_served_kind(&legacy, &old_engine),
            SelfServedKind::Usenet
        );
        let shouted = Url::parse(&format!(
            "{AIO}/API/v1/Debrid/PLAYBACK/auth/-/{}/m/f.mkv/",
            url_safe_base64(&usenet_info())
        ))
        .unwrap();
        assert_eq!(
            self_served_kind(&shouted, &engine()),
            SelfServedKind::Usenet
        );
    }

    #[test]
    fn a_link_that_does_not_say_is_unknown() {
        let nested_only = url_safe_base64(r#"{"info":{"type":"torrent"}}"#);
        let wrong_type = url_safe_base64(r#"{"type":["torrent"]}"#);
        let other_word = url_safe_base64(r#"{"type":"Torrent"}"#);
        let an_array = url_safe_base64(r#"["type","torrent"]"#);
        let cut_short = &url_safe_base64(&usenet_info())[..40];
        for file_info in [
            // The key AIOStreams leaves when its file-info store took the
            // object: a SHA-256 in hex.
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            nested_only.as_str(),
            wrong_type.as_str(),
            other_word.as_str(),
            an_array.as_str(),
            cut_short,
            "not*base64",
            "",
        ] {
            assert_eq!(
                self_served_kind(&playback_link(file_info), &engine()),
                SelfServedKind::Unknown,
                "{file_info}"
            );
        }
        let usenet = url_safe_base64(&usenet_info());
        // Too few or too many parameters is not the route.
        for link in [
            format!("{AIO}/api/v1/debrid/playback/auth/{usenet}/Film.mkv"),
            format!("{AIO}/api/v1/debrid/playback/auth/-/{usenet}/m/f.mkv/extra"),
            format!("{AIO}/other/api/v1/debrid/playback/auth/-/{usenet}/m/f.mkv"),
            format!("{AIO}/stremio/config/play/1"),
        ] {
            let link = Url::parse(&link).unwrap();
            assert_eq!(
                self_served_kind(&link, &engine()),
                SelfServedKind::Unknown,
                "{link}"
            );
        }
    }

    #[test]
    fn the_proxy_and_other_servers_are_told_by_where_the_video_is() {
        let usenet = playback_link(&url_safe_base64(&usenet_info()));
        let proxy = Url::parse(&format!("{AIO}/api/v1/proxy/ENCRYPTED/Film.mkv")).unwrap();
        // Behind the proxy the link's type says nothing about the bytes.
        assert_eq!(self_served_kind(&usenet, &proxy), SelfServedKind::Proxy);
        assert_eq!(self_served_kind(&proxy, &proxy), SelfServedKind::Proxy);
        // Not an AIOStreams route at all.
        let elsewhere = Url::parse(&format!("{AIO}/files/Film.mkv")).unwrap();
        assert_eq!(
            self_served_kind(&usenet, &elsewhere),
            SelfServedKind::Unknown
        );
        // An engine link with no playback link in front of it.
        assert_eq!(
            self_served_kind(&engine(), &engine()),
            SelfServedKind::Unknown
        );
    }
}
