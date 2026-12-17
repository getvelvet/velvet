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
use std::sync::atomic::{AtomicUsize, Ordering};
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
    AddonError, AioRoute, Classified, ClassifyFailure, FileIdentity, NetworkScope, PlaybackError,
    Refusal, SelfServed, ServedVia, StremioAddon, TicketEntry, Unsupported, aiostreams_route,
    base64_decode, content_range, declared_length, drain_map, drain_seq, lenient_visitor,
    link_reachable, link_scope, percent_decode, range_redirect_refusal, scope_allows_ip,
    strong_etag,
};
use crate::transport::{ByteStream, StreamError, StreamRequest, identity_encoded};
use crate::{HostContext, Inner, ResolvedPlayback};

/// Relays kept at once. Each holds two links and a little state.
pub(crate) const MAX_RELAYS: usize = 256;
/// A relay that a play holds lives this long after the last press of play
/// on it. One that nobody holds lives until its reuse window ends
/// ([`crate::PLAYBACK_REUSE`] from when it was made).
const RELAY_RETENTION: Duration = Duration::from_secs(6 * 60 * 60);
/// A relay nothing has touched for this long (no press of play, no range
/// opened for a viewer, none still being read) is not being watched, and
/// may make room for a new one when the registry is full.
const IDLE_GRACE: Duration = Duration::from_secs(10 * 60);
/// A relay asks its playback link for a new target at most this often, and
/// at most [`MAX_RELAY_REFRESHES`] times in its life. Each time can cost
/// what a press of play costs.
const REFRESH_INTERVAL: Duration = Duration::from_secs(10 * 60);
const MAX_RELAY_REFRESHES: u8 = 2;

// ---------------------------------------------------------------------------
// What the brain sees
// ---------------------------------------------------------------------------

/// What pressing play on an addon stream came to.
#[derive(Debug)]
pub enum AddonPlayback {
    /// A file on another host: its URL goes to the player.
    Direct(ResolvedPlayback),
    /// A stream the addon serves itself: the brain relays it, and its URL
    /// stays in the plugin host. The press holds the relay from the moment
    /// it is handed out: whoever plays it keeps the [`RelayHold`] for as
    /// long as the play lasts, and drops it when the play ends.
    Relay(AddonRelay, RelayHold),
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

/// Whether a relayed stream came from a Stremio addon or a credential-bearing
/// direct debrid provider (such as TorBox's `?token=<api_key>` CDN).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelayKind {
    Addon,
    Debrid,
}

/// A handle to a stream the brain can relay. It holds no URL: the bytes
/// are asked for with [`crate::PluginHost::open_relay`].
#[derive(Clone)]
pub struct AddonRelay {
    id: RelayId,
    relay_kind: RelayKind,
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

    pub fn relay_kind(&self) -> RelayKind {
        self.relay_kind
    }

    pub fn addon_id(&self) -> &str {
        &self.addon_id
    }

    /// The incarnation of the addon (or account generation of the debrid
    /// provider) this relay was made under. The relay is dead once the addon
    /// is removed/changed or the debrid credentials rotate.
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
            .field("relay_kind", &self.relay_kind)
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

/// A play's hold on a relay: proof that somebody is playing the file.
///
/// A press of play that is answered with a relay gets one
/// ([`AddonPlayback::Relay`]), taken in the same step that hands the relay
/// out. A relay that is held lives for six hours from its last press. Giving
/// the last hold back does not end the relay at once: it stays where a new
/// press of the same stream finds it until its reuse window ends, so that
/// stopping and pressing play again costs the addon nothing. After that, a
/// relay nobody holds is over.
///
/// Dropping the hold gives it back. That is the only way, so a play that
/// fails or is cancelled halfway through starting cannot keep one.
pub struct RelayHold {
    host: std::sync::Weak<Inner>,
    /// Weak: the links of a relay that has been retired leave memory
    /// whoever still holds this.
    entry: std::sync::Weak<RelayEntry>,
    id: RelayId,
    stop: watch::Receiver<bool>,
}

impl RelayHold {
    /// A signal that fires when the relay is retired: its addon was removed
    /// or changed, the host is shutting down, or its time is up.
    pub fn stop(&self) -> RelayStop {
        RelayStop(self.stop.clone())
    }
}

impl Drop for RelayHold {
    fn drop(&mut self) {
        if let Some(host) = self.host.upgrade() {
            host.relays().release(&self.id, &self.entry, Instant::now());
        }
    }
}

impl std::fmt::Debug for RelayHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RelayHold(..)")
    }
}

/// Fires when a relay is retired ([`RelayHold::stop`]). Whatever is being
/// read from the relay through the plugin host stops by itself then; this is
/// for what a caller keeps of its own, such as a response body it is still
/// waiting to hand to a slow client.
#[derive(Clone)]
pub struct RelayStop(watch::Receiver<bool>);

impl RelayStop {
    /// Resolves once the relay has been retired: at once if it already was.
    pub async fn stopped(&mut self) {
        stopped(&mut self.0).await;
    }
}

impl std::fmt::Debug for RelayStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RelayStop(..)")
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
pub struct RelayBody {
    stream: BoxStream<'static, Result<Bytes, RelayBodyError>>,
    // Keep the open admitted through the first poll result, even for a
    // one-chunk range. The host may shut down while the body is alive.
    start: Option<(std::sync::Weak<Inner>, Activity)>,
}

impl RelayBody {
    /// Report the caller's upstream read timeout before dropping the body.
    /// Cancellation and downstream stalls are not upstream failures.
    pub fn upstream_timed_out(&self, idle: Duration) {
        self.failed_start(PlaybackError::Addon(AddonError::Timeout(
            idle.as_millis() as u64
        )));
    }

    fn failed_start(&self, error: PlaybackError) {
        if let Some((host, active)) = &self.start
            && let Some(host) = host.upgrade()
        {
            host.charge_failed_start(active, error, None);
        }
    }
}

impl Stream for RelayBody {
    type Item = Result<Bytes, RelayBodyError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let next = self.stream.as_mut().poll_next(cx);
        if let Poll::Ready(result) = &next
            && let Some((_, active)) = &self.start
        {
            // A 206 alone doesn't start playback. From the first actual
            // bytes on, a failed range is a failed seek (rule 9).
            match result {
                Some(Ok(_)) => active.state().delivered = true,
                Some(Err(RelayBodyError::Stopped)) | None => {}
                Some(Err(_)) => self.failed_start(PlaybackError::Refused(Refusal::Failed)),
            }
            self.start = None;
        }
        next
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
///
/// # What holds for every relay
///
/// Range answers, refreshes and the registry all act on one relay at once.
/// Everything that can change is in [`RelayState`], behind one lock, and
/// these rules are what that lock keeps true. Each is enforced in one place.
///
/// 1. **An end is final.** `dead` is set once and never cleared. After
///    that no answer becomes a body, no refresh installs a target, and
///    nothing more is asked of the addon. Requests already out may still
///    come back: what they say is thrown away ([`RelayEntry::commit_range`],
///    [`RelayEntry::commit_refresh`]).
/// 2. **An answer is about the target it was asked of.** A range request
///    remembers the target version it went to ([`Asked`]). Its answer is
///    judged with the lock held, against that version: only an answer
///    about the current target can hand out bytes, pin a tag, end the
///    relay or ask for a refresh. An answer about a replaced target is
///    discarded, whatever it says, and the range is asked again of the
///    current one inside the caller's own deadline.
/// 3. **One file.** `total` never changes. `etag` is the first strong
///    validator any accepted answer carried, on a range or on a refresh,
///    and is set with the lock held, so of two first sightings one is
///    first. Every strong validator after it must be the same, or the
///    relay ends. Two different files are never joined.
/// 4. **One refresh, one answer.** At most one refresh is in flight.
///    `attempts` counts the ones started. Every range that was asked
///    before an attempt gets that attempt's answer when its own target
///    turns out stale: by waiting if the attempt is still flying, from
///    `last_failure` if it has landed (had it succeeded, rule 2 applies).
///    Only a range asked after the last attempt landed can start another,
///    and only when the ten minutes and the two-per-relay limit allow.
/// 5. **A refresh is counted when it is sent.** `refreshes` and
///    `refreshed` change at the moment the playback link is about to be
///    asked, after the wait for a resolve slot and every check that can
///    still say no. An attempt that ends before then costs the relay and
///    the title nothing.
/// 6. **Charged once.** A refresh the addon answered with a failure is
///    charged to the title's retry budget while its resolve slot is still
///    held. A relay that ends because its file changed charges the title
///    exactly once, at the moment it ends, whichever answer ended it.
/// 7. **Anything in use can be stopped.** Every open holds an [`Activity`]
///    from the moment it is admitted until its body is dropped, and a
///    refresh holds one while it flies. The registry never lets go of a
///    relay with activity to make room or because its six hours are up, so
///    removing the addon or dropping the host always finds it. A relay
///    that leaves the registry is always retired first.
/// 8. **A probe is not a viewer.** An open made to look at the file
///    ([`Purpose::Probe`]) reads the current target and nothing else: it
///    never starts a refresh, which can cost what a press of play costs,
///    and a stale target is simply its answer. Its end is not the relay's
///    last use, its bytes are not a viewer's, and its failure is nobody's
///    failed start.
/// 9. **A start that fails is charged once.** A relay that resolved and
///    then would not open is as expensive to retry as one that did not
///    resolve. The first time the addon's server refuses a viewer's range,
///    times out opening or reading it, or closes it without delivering a byte
///    to any viewer, that is counted against the title like a failed
///    resolve. `start_charged` makes it once: ranges asked at the
///    same moment, later retries, a refresh whose failure was counted and
///    a relay whose end was counted do not count again. What the brain
///    decided by itself (no room, no time left, a cancelled open, an addon
///    that is gone) and a connection failure before headers are never counted.
/// 10. **A relay lasts as long as somebody plays it, and a little longer.**
///     `holds` counts the plays on the relay ([`RelayHold`]). A press of
///     play takes its hold in the step that hands the relay out, and
///     giving one back is a step of the same kind: both happen with the
///     registry locked, so no press can be answered with a relay that a
///     release is taking away. While it is held, a relay lives six hours
///     from its last press. With no hold on it, it lives until `reuse_until`,
///     the end of the window in which its ticket hands it to a new press:
///     giving the last hold back inside that window keeps the relay for the
///     next press, which costs the addon nothing, and giving it back after
///     the window retires the relay at once. Nothing else ends a relay
///     because a viewer stopped.
///
/// Locks are taken in the order registry, then state. The state lock is
/// never held across an `await`, nor while the limits are locked.
/// Source-specific provenance and refresh parameters for a relayed file.
pub(crate) enum RelaySource {
    Addon {
        addon_id: String,
        incarnation: u64,
        /// Scope for asking `link` on refresh (may be `PrivateOptIn` even when
        /// `entry.scope` is `Public` for a cross-origin CDN redirect).
        link_scope: NetworkScope,
        /// Pinned IP for asking `link` on refresh (for named `PrivateOptIn` addons).
        link_pin: Option<IpAddr>,
        /// The playback link the stream was resolved from. Only a refresh asks
        /// it again; a seek never does.
        link: Url,
        /// What the link was listed as: the size it advertised, and the title
        /// and addon base a refresh is charged to, like the play that came first.
        advertised: Option<u64>,
        title: Arc<str>,
        addon_base: Arc<str>,
        /// True when this relay serves a validated cross-origin CDN redirect
        /// (e.g. TorBox `*.tb-cdn.*`) rather than same-origin addon media.
        cdn_redirect: bool,
    },
    Debrid {
        provider: String,
        account_generation: u64,
        /// Optional provider link expiry (Unix epoch seconds).
        expires_at_epoch: Option<u64>,
    },
}

impl RelaySource {
    fn relay_kind(&self) -> RelayKind {
        match self {
            Self::Addon { .. } => RelayKind::Addon,
            Self::Debrid { .. } => RelayKind::Debrid,
        }
    }

    fn source_id(&self) -> &str {
        match self {
            Self::Addon { addon_id, .. } => addon_id,
            Self::Debrid { provider, .. } => provider,
        }
    }

    fn incarnation(&self) -> u64 {
        match self {
            Self::Addon { incarnation, .. } => *incarnation,
            Self::Debrid {
                account_generation, ..
            } => *account_generation,
        }
    }
}

pub(crate) struct RelayEntry {
    id: RelayId,
    source: RelaySource,
    /// The scope its range requests are made under.
    scope: NetworkScope,
    /// The file's exact size, as the resolve found it. Every answer must
    /// carry it.
    total: NonZeroU64,
    /// Scrubbed of the credentials configured when play was pressed.
    filename: Option<String>,
    kind: SelfServedKind,
    /// The one address this relay's range requests may go to: the one that
    /// answered the resolve, for a same-origin addon on a private network that
    /// is named, not numbered. Always `None` for public CDN targets.
    pin: Option<IpAddr>,
    /// Until when a press of play on the ticket gets this relay again, and
    /// so until when the relay is kept with nobody holding it (rule 10).
    reuse_until: Instant,
    /// Set when the relay is retired: its bodies, its pending opens and its
    /// refresh stop.
    stop: watch::Sender<bool>,
    state: Mutex<RelayState>,
    /// Opens and refreshes in progress: [`Activity`] guards alive.
    activity: AtomicUsize,
}

/// What a refresh answers everyone who waited for it.
type RefreshAnswer = watch::Receiver<Option<Result<(), PlaybackError>>>;

/// See [`RelayEntry`] for what must hold between these.
struct RelayState {
    /// The last press of play on this relay: its six hours count from here.
    played: Instant,
    /// The plays on the relay right now (rule 10).
    holds: usize,
    /// The last time anything used the relay: a press of play, or the end
    /// of an open, a body or a refresh.
    last_active: Instant,
    /// Where the bytes are right now, and how many times that has changed.
    target: Arc<Url>,
    version: u64,
    /// SHA-256 of the first strong `ETag` an accepted answer carried.
    etag: Option<[u8; 32]>,
    /// Set once the file behind the relay is no longer the one it was made
    /// for.
    dead: Option<PlaybackError>,
    /// The refresh that is flying, if one is.
    flight: Option<RefreshAnswer>,
    /// Refreshes started, flying or landed, whether or not they got as far
    /// as asking the addon.
    attempts: u64,
    /// How the last refresh to land without a new target failed.
    last_failure: Option<PlaybackError>,
    /// Refreshes that asked the addon, and when the last of them was sent.
    refreshes: u8,
    refreshed: Option<Instant>,
    /// A viewer has had a byte of this file.
    delivered: bool,
    /// A failure of this relay has been counted against its title: a
    /// viewer's first range that would not open, a refresh that failed, or
    /// the file turning out to be another one.
    start_charged: bool,
}

impl RelayState {
    /// The refresh in flight, if its task is still there to answer.
    fn flying(&mut self) -> Option<RefreshAnswer> {
        let flying = self
            .flight
            .as_ref()
            .is_some_and(|answer| answer.borrow().is_none() && answer.has_changed().is_ok());
        if !flying {
            self.flight = None;
        }
        self.flight.clone()
    }

    /// End the relay: its file is not the one it was made for. True when
    /// this is what ended it.
    fn end(&mut self) -> bool {
        let first = self.dead.is_none();
        if first {
            self.dead = Some(PlaybackError::SourceChanged);
        }
        first
    }
}

impl std::fmt::Debug for RelayEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayEntry")
            .field("relay_kind", &self.source.relay_kind())
            .field("source_id", &self.source.source_id())
            .field("incarnation", &self.source.incarnation())
            .finish_non_exhaustive()
    }
}

/// What a range request was sent against. Its answer is judged by this,
/// however late it comes.
struct Asked {
    target: Arc<Url>,
    version: u64,
    /// Refreshes started when the request went out. None was flying then.
    attempts: u64,
}

/// What a range answer comes to, once it is held against the relay.
enum Commit {
    /// It stands: its body is the span's bytes.
    Bytes { framed: bool },
    /// It is about a target that has been replaced since: ask the new one.
    Obsolete,
    /// The current target no longer answers for the file.
    Stale(u16),
    /// It ended the relay, just now.
    Ended,
    /// The addon's server refused the range.
    Failed(PlaybackError),
    /// The relay was over already: the answer changes nothing.
    Over(PlaybackError),
}

/// What an open is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// Someone is playing the file.
    Viewer,
    /// The brain is looking at the file (rule 8 of [`RelayEntry`]).
    Probe,
}

/// How a stale target was dealt with ([`Inner::renew_target`]).
enum Renewed {
    /// The relay has a newer target to ask.
    Target,
    /// Nothing may renew it now, so the addon's stale answer stands.
    Refused(PlaybackError),
    /// A refresh answered for it, or the relay is over: nothing this open
    /// can be charged for.
    Failed(PlaybackError),
}

/// What a refresh's answer comes to.
enum RefreshCommit {
    /// The relay has a new target.
    Installed,
    /// It ended the relay, just now: the link leads to another file.
    Ended,
    /// The relay was over already, and stays as it was.
    Over(PlaybackError),
}

impl RelayEntry {
    fn state(&self) -> std::sync::MutexGuard<'_, RelayState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn retire(&self) {
        self.stop.send_replace(true);
    }

    fn retired(&self) -> bool {
        *self.stop.borrow()
    }

    /// Whether the relay's time is up (rule 10): six hours since its last
    /// press, or nobody holding it once its reuse window has ended.
    fn over(&self, now: Instant) -> bool {
        let state = self.state();
        now.saturating_duration_since(state.played) >= RELAY_RETENTION
            || (state.holds == 0 && now >= self.reuse_until)
    }

    /// Whether an open or a refresh is using the relay right now.
    fn in_use(&self) -> bool {
        self.activity.load(Ordering::SeqCst) > 0
    }

    /// End the relay because its file changed. True when this ended it.
    fn end(&self) -> bool {
        self.state().end()
    }

    /// Hold the head of a range answer against the relay (rules 1 to 3).
    fn commit_range(&self, asked: &Asked, head: RangeHead) -> Commit {
        let mut state = self.state();
        if let Some(error) = state.dead {
            return Commit::Over(error);
        }
        if state.version != asked.version {
            return Commit::Obsolete;
        }
        match head {
            RangeHead::Bytes { etag, framed } => match (state.etag, etag) {
                (Some(pinned), Some(sent)) if pinned != sent => {
                    state.end();
                    Commit::Ended
                }
                (pinned, sent) => {
                    state.etag = pinned.or(sent);
                    Commit::Bytes { framed }
                }
            },
            RangeHead::Stale(status) => Commit::Stale(status),
            RangeHead::Changed => {
                state.end();
                Commit::Ended
            }
            RangeHead::Failed(error) => Commit::Failed(error),
        }
    }

    /// Whether `self` matches the caller-held `AddonRelay` handle.
    fn matches_handle(&self, relay: &AddonRelay) -> bool {
        self.source.relay_kind() == relay.relay_kind
            && self.source.source_id() == relay.addon_id
            && self.source.incarnation() == relay.incarnation
    }

    pub(crate) fn is_live_with_snapshot(
        &self,
        routes: &crate::PluginRoutes,
        ctx: &HostContext,
    ) -> bool {
        match &self.source {
            RelaySource::Addon {
                addon_id,
                incarnation,
                cdn_redirect,
                ..
            } => {
                if !routes
                    .addons
                    .iter()
                    .any(|a| a.id == *addon_id && a.incarnation == *incarnation)
                {
                    return false;
                }
                if *cdn_redirect {
                    let target = self.state().target.clone();
                    return crate::addon_cdn_target_allowed_in_ctx(addon_id, ctx, &target);
                }
                true
            }
            RelaySource::Debrid {
                provider,
                account_generation,
                expires_at_epoch,
            } => crate::debrid_relay_live_in_ctx(
                routes,
                ctx,
                provider,
                *account_generation,
                *expires_at_epoch,
            ),
        }
    }

    pub(crate) fn is_live_with(&self, inner: &Inner) -> bool {
        self.is_live_with_snapshot(&inner.routes(), &inner.context())
    }

    /// Hold what a refresh found against the relay (rules 1 and 3), and
    /// install it as the new target when it is the same file.
    fn commit_refresh(&self, served: SelfServed) -> RefreshCommit {
        let mut state = self.state();
        if let Some(error) = state.dead {
            return RefreshCommit::Over(error);
        }
        // A relay retired meanwhile gets no new target.
        if self.retired() {
            return RefreshCommit::Over(PlaybackError::AddonChanged);
        }
        // A refresh must stay within the same source class (same-origin vs
        // cross-origin CDN redirect) and match the same file identity.
        let expect_cdn = matches!(
            self.source,
            RelaySource::Addon {
                cdn_redirect: true,
                ..
            }
        );
        let is_cdn = served.via == ServedVia::CdnRedirect;
        let same_tag = match (state.etag, served.identity.etag) {
            (Some(pinned), Some(now)) => pinned == now,
            _ => true,
        };
        let same_address = self.pin.is_none() || self.pin == served.peer;
        if expect_cdn != is_cdn
            || served.target_scope != self.scope
            || served.identity.total != self.total
            || !same_tag
            || !same_address
        {
            state.end();
            return RefreshCommit::Ended;
        }
        state.etag = state.etag.or(served.identity.etag);
        state.target = Arc::new(served.target);
        state.version += 1;
        RefreshCommit::Installed
    }

    /// The handle the brain holds, with the file name scrubbed against
    /// the credentials in force now as well.
    fn handle(&self, current: &Arc<HostContext>) -> AddonRelay {
        AddonRelay {
            id: self.id,
            relay_kind: self.source.relay_kind(),
            addon_id: self.source.source_id().to_owned(),
            incarnation: self.source.incarnation(),
            size: self.total,
            filename: self
                .filename
                .clone()
                .map(|name| crate::scrub_visible(name, &[current])),
            kind: self.kind,
        }
    }
}

/// Proof that something is using a relay: an open waiting for its answer, a
/// body being read, a refresh in flight. While one is alive the registry
/// keeps the relay where removing its addon or dropping the host can find
/// it and stop it (rule 7 of [`RelayEntry`]).
///
/// An open's guard is taken with the registry locked ([`Activity::admit`]).
/// More are cloned from one that is held. The end of the last one that is a
/// viewer's is the relay's last use: a probe keeps the relay findable while
/// it runs, and leaves no trace of having been there (rule 8).
struct Activity {
    entry: Arc<RelayEntry>,
    purpose: Purpose,
}

impl Activity {
    /// Only with the registry locked: that is what makes "no activity" a
    /// fact the registry can act on.
    fn admit(entry: Arc<RelayEntry>, purpose: Purpose) -> Self {
        entry.activity.fetch_add(1, Ordering::SeqCst);
        Self { entry, purpose }
    }
}

impl Clone for Activity {
    fn clone(&self) -> Self {
        // The count is at least one already, so the registry is not about
        // to let the relay go.
        self.entry.activity.fetch_add(1, Ordering::SeqCst);
        Self {
            entry: self.entry.clone(),
            purpose: self.purpose,
        }
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        // The time first: whoever then sees no activity also sees when it
        // ended.
        if self.purpose == Purpose::Viewer {
            self.entry.state().last_active = Instant::now();
        }
        self.entry.activity.fetch_sub(1, Ordering::SeqCst);
    }
}

impl std::ops::Deref for Activity {
    type Target = RelayEntry;

    fn deref(&self) -> &RelayEntry {
        &self.entry
    }
}

/// What a new relay is made from.
struct NewRelay {
    source: RelaySource,
    scope: NetworkScope,
    target: Url,
    identity: FileIdentity,
    filename: Option<String>,
    kind: SelfServedKind,
    pin: Option<IpAddr>,
    /// When play was pressed.
    played: Instant,
}

/// The files being played through the brain, bounded by its capacity.
///
/// A relay leaves when its time is up (six hours from its last press of
/// play while a play holds it, the end of its reuse window once nobody
/// does: rule 10 of [`RelayEntry`]), when its addon's incarnation ends, or
/// when the host shuts down. When the registry is full, a relay whose file
/// turned out to be another one makes room first, and after it the relay
/// that has gone longest without anyone touching it, once that is ten
/// minutes or more: a play that was abandoned without a word does not keep
/// its place for six hours. A relay in use, by an open waiting for its
/// answer, a body being read or a refresh in flight, is never let go to
/// make room, and not because its time is up either: it stays where it can
/// be stopped, and opens nothing new. With no room to make, a new play is
/// refused as busy.
///
/// Whatever the reason, a relay that leaves is retired first.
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

    /// Relays whose time is up leave the registry, unless they are in use:
    /// an open admitted in time may get its answer and read its body to
    /// the end, and must stay stoppable until then. Nothing new opens on
    /// it ([`Self::get`]).
    fn prune(&mut self, now: Instant) {
        self.entries.retain(|_, entry| {
            let keep = !entry.over(now) || entry.in_use();
            if !keep {
                entry.retire();
            }
            keep
        });
    }

    /// A relay that may make room: one that is over, else the one idle
    /// longest, if that is [`IDLE_GRACE`] or more. Never one in use.
    fn evictable(&self, now: Instant) -> Option<RelayId> {
        self.entries
            .values()
            .filter(|entry| !entry.in_use())
            .filter_map(|entry| {
                let state = entry.state();
                let rank = if state.dead.is_some() {
                    0
                } else if now.saturating_duration_since(state.last_active) >= IDLE_GRACE {
                    1
                } else {
                    return None;
                };
                Some((rank, state.last_active, entry.id))
            })
            .min_by_key(|(rank, last_active, _)| (*rank, *last_active))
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
            source: new.source,
            scope: new.scope,
            total: new.identity.total,
            filename: new.filename,
            kind: new.kind,
            pin: new.pin,
            reuse_until: now + crate::PLAYBACK_REUSE,
            stop: watch::Sender::new(false),
            state: Mutex::new(RelayState {
                played: new.played,
                holds: 0,
                // Nobody could have opened it before now.
                last_active: now,
                target: Arc::new(new.target),
                version: 0,
                etag: new.identity.etag,
                dead: None,
                flight: None,
                attempts: 0,
                last_failure: None,
                refreshes: 0,
                refreshed: None,
                delivered: false,
                start_charged: false,
            }),
            activity: AtomicUsize::new(0),
        });
        self.entries.insert(id, entry.clone());
        Ok(entry)
    }

    /// The relay behind `id`, while its time is not up.
    fn get(&mut self, id: &RelayId, now: Instant) -> Option<Arc<RelayEntry>> {
        self.prune(now);
        self.entries
            .get(id)
            .filter(|entry| !entry.over(now))
            .cloned()
    }

    /// A press of play at `pressed` on the relay `id`: take a hold on it,
    /// and start its six hours again. Preserve the reason an already
    /// resolved relay ended, including for a late joiner on the same play.
    /// Done with the registry locked, like [`Self::release`], which
    /// is what makes the two one step each (rule 10 of [`RelayEntry`]).
    fn press(
        &mut self,
        id: &RelayId,
        pressed: Instant,
        now: Instant,
    ) -> Result<Arc<RelayEntry>, PlaybackError> {
        let entry = self.get(id, now).ok_or(PlaybackError::Expired)?;
        {
            let mut state = entry.state();
            if let Some(error) = state.dead {
                return Err(error);
            }
            state.holds += 1;
            state.played = state.played.max(pressed);
            state.last_active = state.last_active.max(now);
        }
        Ok(entry)
    }

    /// Give back a hold on the relay `id`, when `held` is still the relay
    /// under that id. The last hold given back after the relay's reuse
    /// window has ended retires it there and then: whatever is still open
    /// on it stops, and its links leave memory. Inside the window it stays
    /// for the next press.
    fn release(&mut self, id: &RelayId, held: &std::sync::Weak<RelayEntry>, now: Instant) {
        let Some(entry) = self
            .entries
            .get(id)
            .filter(|entry| std::ptr::eq(Arc::as_ptr(entry), held.as_ptr()))
        else {
            return;
        };
        let vacant = {
            let mut state = entry.state();
            state.holds = state.holds.saturating_sub(1);
            state.holds == 0
        };
        if vacant
            && now >= entry.reuse_until
            && let Some(entry) = self.entries.remove(id)
        {
            entry.retire();
        }
    }

    /// Retire any relay for which `live` returns false. Their bodies,
    /// pending opens and refreshes stop immediately.
    pub(crate) fn retain_entries(&mut self, live: impl Fn(&RelayEntry) -> bool) {
        self.entries.retain(|_, entry| {
            let keep = live(entry);
            if !keep {
                entry.retire();
            }
            keep
        });
    }

    #[cfg(test)]
    pub(crate) fn retain(&mut self, live: impl Fn(&str, u64) -> bool) {
        self.retain_entries(|entry| match &entry.source {
            RelaySource::Addon {
                addon_id,
                incarnation,
                ..
            } => live(addon_id, *incarnation),
            RelaySource::Debrid { .. } => true,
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

/// What the head of an answer to a range request says, before it is held
/// against the relay ([`RelayEntry::commit_range`]).
enum RangeHead {
    /// The bytes that were asked for, of a file of the relay's size.
    Bytes {
        /// Its strong validator, if it has one.
        etag: Option<[u8; 32]>,
        /// It declared a length, and it was the span's.
        framed: bool,
    },
    /// The target no longer answers for the file (401, 403, 404 or 410).
    Stale(u16),
    /// Another file than the one the relay was made for.
    Changed,
    Failed(PlaybackError),
}

/// Judge the head of an answer to `Range: bytes=<span>` from `target`, for
/// a file of `total` bytes. Only a `206` for exactly that span of a file of
/// exactly that size, sent as is, carries bytes to relay. Nothing is
/// followed.
fn judge_range(
    target: &Url,
    total: NonZeroU64,
    span: RelaySpan,
    status: u16,
    headers: &[(String, String)],
) -> RangeHead {
    let failed = RangeHead::Failed(PlaybackError::Refused(Refusal::Failed));
    match status {
        206 => {
            if !identity_encoded(headers) {
                return failed;
            }
            let Some((first, last, sent_total)) = content_range(headers) else {
                return failed;
            };
            if sent_total != total {
                return RangeHead::Changed;
            }
            // Two tags, or one that cannot be read, is not "no tag".
            let Ok(etag) = strong_etag(headers) else {
                return failed;
            };
            if (first, last) != (span.first, span.last) {
                return failed;
            }
            // Two framings in one answer: which of them the bytes follow is
            // a guess, and a wrong guess reads another response's bytes.
            let chunked = headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("transfer-encoding"));
            // A declared length that disagrees with the span is a body
            // that would run short or long.
            match declared_length(headers) {
                Ok(None) => RangeHead::Bytes {
                    etag,
                    framed: false,
                },
                Ok(Some(length)) if length == span.byte_count() && !chunked => {
                    RangeHead::Bytes { etag, framed: true }
                }
                _ => failed,
            }
        }
        // A redirect in the middle of a stream is an error clip or an
        // attack. A known clip gives its reason; nothing is followed.
        301 | 302 | 303 | 307 | 308 => RangeHead::Failed(PlaybackError::Refused(
            range_redirect_refusal(target, headers),
        )),
        // The range was ignored.
        200 => RangeHead::Failed(PlaybackError::Unsupported(Unsupported::NotSeekable)),
        401 | 403 | 404 | 410 => RangeHead::Stale(status),
        // A span inside the file cannot be unsatisfiable for that file.
        416 => RangeHead::Changed,
        429 => RangeHead::Failed(PlaybackError::Refused(Refusal::RateLimited)),
        status => RangeHead::Failed(PlaybackError::Addon(AddonError::Status(status))),
    }
}

/// What a stale target means when nothing can renew it.
fn stale_error(status: u16) -> PlaybackError {
    match status {
        401 | 403 => PlaybackError::Refused(Refusal::Account),
        _ => PlaybackError::Refused(Refusal::SourceGone),
    }
}

/// The body of an open range: `upstream` cut to exactly the span's length.
/// The upstream request and the open's hold on the relay are let go the
/// moment the body ends, in whatever way, without waiting for the caller to
/// drop it.
///
/// `framed`: the answer declared a length, and it was the span's. Its body
/// cannot run long, so it ends with its last byte. A body with no declared
/// length is read one step further, to see that it really ends there.
fn relay_body(
    host: std::sync::Weak<Inner>,
    active: Activity,
    span: RelaySpan,
    framed: bool,
    upstream: ByteStream,
    stop: watch::Receiver<bool>,
) -> RelayBody {
    struct Reading {
        upstream: ByteStream,
        remaining: u64,
        framed: bool,
        stop: watch::Receiver<bool>,
        _active: Activity,
    }
    let start = (active.purpose == Purpose::Viewer).then(|| (host, active.clone()));
    let reading = Reading {
        upstream,
        remaining: span.byte_count(),
        framed,
        stop,
        _active: active,
    };
    let stream = Box::pin(futures::stream::unfold(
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
                        let done = reading.remaining == 0 && reading.framed;
                        return Some((Ok(chunk), (!done).then_some(reading)));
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
    ));
    RelayBody { stream, start }
}

impl Inner {
    pub(crate) fn incarnation_live(&self, addon_id: &str, incarnation: u64) -> bool {
        self.routes()
            .addons
            .iter()
            .any(|a| a.id == addon_id && a.incarnation == incarnation)
    }

    fn relays(&self) -> std::sync::MutexGuard<'_, RelayRegistry> {
        self.relays.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start a relay of what `ticket`'s link resolved to, for a play that
    /// was pressed at `played`. `Busy` when the registry is full of files
    /// that may be being watched.
    pub(crate) fn admit_relay(
        &self,
        addon: &StremioAddon,
        ticket: &TicketEntry,
        served: SelfServed,
        admitted: &Arc<HostContext>,
        played: Instant,
    ) -> Result<RelayId, PlaybackError> {
        let cdn_redirect = served.via == ServedVia::CdnRedirect;
        let scope = if cdn_redirect {
            NetworkScope::Public
        } else {
            link_scope(&addon.url, addon.scope, &served.target)
        };
        let orig_link_scope = link_scope(&addon.url, addon.scope, &ticket.url);
        // A named host under the private-network opt-in can be made to
        // resolve to another machine on the home network later. Its range
        // requests go to the address that answered just now, or nowhere.
        let named = matches!(served.target.host(), Some(url::Host::Domain(_)));
        let pin = if !cdn_redirect && scope == NetworkScope::PrivateOptIn && named {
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
        let link_named = matches!(ticket.url.host(), Some(url::Host::Domain(_)));
        let link_pin = if orig_link_scope == NetworkScope::PrivateOptIn && link_named {
            let peer = served
                .link_pin
                .ok_or(PlaybackError::Addon(AddonError::Network))?;
            if !scope_allows_ip(orig_link_scope, peer) {
                return Err(PlaybackError::Addon(AddonError::Blocked));
            }
            Some(peer)
        } else {
            None
        };
        let kind = if cdn_redirect {
            SelfServedKind::Cdn
        } else {
            self_served_kind(&ticket.url, &served.target)
        };
        let current = self.context();
        let new = NewRelay {
            source: RelaySource::Addon {
                addon_id: addon.id.clone(),
                incarnation: addon.incarnation,
                link_scope: orig_link_scope,
                link_pin,
                link: ticket.url.clone(),
                advertised: ticket.size_bytes,
                title: ticket.title.clone(),
                addon_base: ticket.addon_base.clone(),
                cdn_redirect,
            },
            scope,
            kind,
            target: served.target,
            identity: served.identity,
            filename: ticket
                .filename
                .clone()
                .map(|name| crate::scrub_visible(name, &[admitted, &current])),
            pin,
            played,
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
        let message = if cdn_redirect {
            "addon redirected to credentialed CDN; relay ready"
        } else {
            "addon serves this stream itself; relay ready"
        };
        tracing::info!(
            addon = %addon.id,
            total_bytes = entry.total.get(),
            kind = ?entry.kind,
            via = ?served.via,
            strong_etag = entry.state().etag.is_some(),
            pinned = entry.pin.is_some(),
            "{message}"
        );
        Ok(entry.id)
    }

    /// Admit a sealed direct-debrid CDN link (such as TorBox's `?token=` CDN)
    /// into the relay registry under Public scope so the credential-bearing URL
    /// never leaves `velvet-plugins`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn admit_debrid_relay(
        &self,
        provider: &str,
        account_generation: u64,
        target: Url,
        identity: FileIdentity,
        filename: Option<String>,
        expires_at_epoch: Option<u64>,
        admitted: &Arc<HostContext>,
    ) -> Result<AddonRelay, crate::DebridFailure> {
        let current = self.context();
        let now = Instant::now();
        let new = NewRelay {
            source: RelaySource::Debrid {
                provider: provider.to_owned(),
                account_generation,
                expires_at_epoch,
            },
            scope: NetworkScope::Public,
            target,
            identity,
            filename: filename.map(|name| crate::scrub_visible(name, &[admitted, &current])),
            kind: SelfServedKind::Cdn,
            pin: None,
            played: now,
        };
        let entry = {
            let mut relays = self.relays();
            if !self.debrid_relay_live(provider, account_generation, expires_at_epoch) {
                return Err(crate::DebridFailure::Host(
                    "debrid credential changed during resolve".into(),
                ));
            }
            relays.admit(new, now).map_err(|err| match err {
                PlaybackError::Busy => {
                    crate::DebridFailure::Host("media relay capacity reached".into())
                }
                _ => crate::DebridFailure::Host("failed to admit debrid relay".into()),
            })?
        };
        tracing::info!(
            provider = %provider,
            total_bytes = entry.total.get(),
            strong_etag = entry.state().etag.is_some(),
            "debrid CDN stream relay ready"
        );
        Ok(entry.handle(&current))
    }

    /// The relay `id` stands for, when it can still be played: known, not
    /// past its six hours, still the file it was made for, and its source
    /// still live.
    fn playable_relay(&self, id: &RelayId) -> Option<Arc<RelayEntry>> {
        let entry = self.relays().get(id, Instant::now())?;
        let alive = entry.state().dead.is_none();
        (alive && entry.is_live_with(self)).then_some(entry)
    }

    /// The handle of relay `id` for a press of play at `pressed`, and that
    /// press's hold on it, when it can still be played: its six hours
    /// start again from that press. The relay is checked and held in one
    /// step (rule 10 of [`RelayEntry`]).
    pub(crate) fn press_relay(
        self: &Arc<Self>,
        id: &RelayId,
        pressed: Instant,
    ) -> Result<(AddonRelay, RelayHold), PlaybackError> {
        let entry = {
            // With the registry held, like a new relay: a press for an
            // addon that is being removed either sees it gone here, or
            // holds a relay that the removal then sweeps.
            let mut relays = self.relays();
            let known = relays.entries.get(id).ok_or(PlaybackError::Expired)?;
            if !known.is_live_with(self) {
                return Err(PlaybackError::AddonChanged);
            }
            relays.press(id, pressed, Instant::now())?
        };
        let hold = self.hold_on(&entry);
        Ok((entry.handle(&self.context()), hold))
    }

    /// The hold of a press that `entry` has just counted.
    fn hold_on(self: &Arc<Self>, entry: &Arc<RelayEntry>) -> RelayHold {
        RelayHold {
            host: Arc::downgrade(self),
            entry: Arc::downgrade(entry),
            id: entry.id,
            stop: entry.stop.subscribe(),
        }
    }

    /// A hold on the relay `relay` stands for, for a play that starts on a
    /// file another press resolved: a phone catching what a TV is playing, or
    /// a TV opening a direct debrid relay from resolve/memo/staging.
    /// It is a press like any other, so the relay's six hours start again,
    /// and it is checked and held in one step with the registry locked,
    /// like [`Self::press_relay`]: a hold is never taken on a relay that a
    /// viewer who just stopped is taking away. `None` when the relay can no
    /// longer be played. The upstream is asked nothing.
    pub(crate) fn hold_relay(self: &Arc<Self>, relay: &AddonRelay) -> Option<RelayHold> {
        let entry = {
            let mut relays = self.relays();
            let known = relays.entries.get(&relay.id)?;
            if !known.matches_handle(relay) || !known.is_live_with(self) {
                return None;
            }
            let now = Instant::now();
            relays.press(&relay.id, now, now).ok()?
        };
        Some(self.hold_on(&entry))
    }

    pub(crate) fn relay_handle(&self, id: &RelayId) -> Option<AddonRelay> {
        let entry = self.playable_relay(id)?;
        Some(entry.handle(&self.context()))
    }

    pub(crate) fn relay_is_live(&self, relay: &AddonRelay) -> bool {
        self.playable_relay(&relay.id)
            .is_some_and(|entry| entry.matches_handle(relay))
    }

    /// Admit an open of the relay a handle stands for, or say why it no
    /// longer opens. The open counts as activity from here on.
    fn admit_open(&self, relay: &AddonRelay, purpose: Purpose) -> Result<Activity, PlaybackError> {
        // With the registry held, like a new relay: an open for an addon
        // that is being removed either sees it gone here, or is stopped
        // when the removal is published and the registry is swept.
        let mut relays = self.relays();
        let entry = relays
            .get(&relay.id, Instant::now())
            .filter(|entry| entry.matches_handle(relay))
            .ok_or_else(|| {
                if relay.relay_kind == RelayKind::Addon
                    && !self.incarnation_live(&relay.addon_id, relay.incarnation)
                {
                    PlaybackError::AddonChanged
                } else {
                    PlaybackError::Expired
                }
            })?;
        if !entry.is_live_with(self) {
            return Err(PlaybackError::AddonChanged);
        }
        Ok(Activity::admit(entry, purpose))
    }

    /// Why `relay` can no longer be played, if it cannot. See
    /// [`crate::PluginHost::relay_ended`].
    pub(crate) fn relay_ended(&self, relay: &AddonRelay) -> Option<PlaybackError> {
        if relay.relay_kind == RelayKind::Addon
            && !self.incarnation_live(&relay.addon_id, relay.incarnation)
        {
            return Some(PlaybackError::AddonChanged);
        }
        let Some(entry) = self.relays().get(&relay.id, Instant::now()) else {
            return Some(PlaybackError::Expired);
        };
        if !entry.matches_handle(relay) {
            return Some(PlaybackError::Expired);
        }
        if !entry.is_live_with(self) {
            return Some(PlaybackError::AddonChanged);
        }
        entry.state().dead
    }

    /// Count a failed resolve against a relay's title, unless its addon's
    /// incarnation has ended ([`Self::record_failed_resolve`] says why).
    /// Whatever failed about the relay has been counted from here on (rule
    /// 9 of [`RelayEntry`]).
    fn charge_relay(&self, entry: &RelayEntry) {
        entry.state().start_charged = true;
        let RelaySource::Addon {
            addon_id,
            incarnation,
            addon_base,
            title,
            ..
        } = &entry.source
        else {
            return;
        };
        let mut limits = self.playback_limits();
        if self.incarnation_live(addon_id, *incarnation) {
            limits.charge(addon_base, title, Instant::now());
        }
    }

    /// A viewer's range was refused by the addon's server, or not answered
    /// in time. On a relay nobody has had a byte of, that is a stream that
    /// resolved and then would not start: counted against its title once
    /// (rule 9 of [`RelayEntry`]). A rate limit also starts the addon's
    /// cool-down, for as long as its server asked for.
    fn charge_failed_start(
        &self,
        active: &Activity,
        error: PlaybackError,
        retry_after: Option<Duration>,
    ) {
        if active.purpose != Purpose::Viewer {
            return;
        }
        {
            let mut state = active.state();
            if state.delivered || state.start_charged || state.dead.is_some() {
                return;
            }
            state.start_charged = true;
        }
        let RelaySource::Addon {
            addon_id,
            incarnation,
            addon_base,
            title,
            ..
        } = &active.source
        else {
            return;
        };
        {
            let mut limits = self.playback_limits();
            if !self.incarnation_live(addon_id, *incarnation) {
                return;
            }
            limits.record_failed_start(addon_base, title, error, retry_after, Instant::now());
        }
        tracing::info!(addon = %addon_id, reason = %error, "addon relay would not start; counted against its title");
    }

    /// Open `span` of a relayed file for `purpose`, answered by `deadline`
    /// or not at all. See [`crate::PluginHost::open_relay`] and
    /// [`crate::PluginHost::probe_relay`].
    pub(crate) async fn open_relay(
        self: &Arc<Self>,
        relay: &AddonRelay,
        span: RelaySpan,
        deadline: Instant,
        purpose: Purpose,
    ) -> Result<OpenedRelay, PlaybackError> {
        let active = self.admit_open(relay, purpose)?;
        let total = active.total;
        if span.last >= total.get() {
            return Err(PlaybackError::Refused(Refusal::Failed));
        }
        let mut stop = active.stop.subscribe();
        // Each turn asks the current target once. A turn ends the open, or
        // finds that the target was replaced after it asked: a refresh this
        // open waited for, or one that landed while its answer was on the
        // way. A relay's target is replaced at most as often as it may
        // refresh, so that bounds the turns. No byte has been handed out
        // when a range is asked again.
        for _ in 0..=MAX_RELAY_REFRESHES {
            let asked = current_target(&active, deadline, &mut stop).await?;
            let (status, response) = match request_range(
                self,
                &active,
                &asked.target,
                span,
                deadline,
                &mut stop,
            )
            .await
            {
                Ok(answered) => answered,
                Err(unanswered) => {
                    if unanswered.upstream {
                        self.charge_failed_start(&active, unanswered.error, None);
                    }
                    return Err(unanswered.error);
                }
            };
            let head = judge_range(&asked.target, total, span, status, &response.headers);
            match active.commit_range(&asked, head) {
                Commit::Bytes { framed } => {
                    // The addon may have been removed while its server was
                    // answering.
                    if active.retired() {
                        return Err(PlaybackError::AddonChanged);
                    }
                    return Ok(OpenedRelay {
                        span,
                        total: total.get(),
                        body: relay_body(
                            Arc::downgrade(self),
                            active,
                            span,
                            framed,
                            response.body,
                            stop,
                        ),
                    });
                }
                Commit::Obsolete => drop(response),
                // A probe takes the stale answer as it is: asking the
                // playback link again is a viewer's to pay for (rule 8).
                Commit::Stale(status) if purpose == Purpose::Probe => {
                    return Err(stale_error(status));
                }
                Commit::Stale(status) => {
                    drop(response);
                    match self
                        .renew_target(&active, &asked, status, deadline, &mut stop)
                        .await
                    {
                        Renewed::Target => {}
                        Renewed::Refused(error) => {
                            self.charge_failed_start(&active, error, None);
                            return Err(error);
                        }
                        Renewed::Failed(error) => return Err(error),
                    }
                }
                Commit::Ended => {
                    // For good: whatever answers at this address now is not
                    // the file that was being played. Pressing play again
                    // goes back through the playback link, which can cost a
                    // download each time, so this counts as a failed
                    // resolve of the title.
                    self.charge_relay(&active);
                    match &active.source {
                        RelaySource::Addon { addon_id, .. } => {
                            tracing::warn!(
                                addon = %addon_id,
                                "the file behind an addon relay changed; relay ended"
                            );
                        }
                        RelaySource::Debrid { provider, .. } => {
                            tracing::warn!(
                                provider = %provider,
                                "the file behind a debrid relay changed; relay ended"
                            );
                        }
                    }
                    return Err(PlaybackError::SourceChanged);
                }
                Commit::Failed(error) => {
                    let wait = (status == 429)
                        .then(|| crate::addons::retry_after(&response.headers))
                        .flatten();
                    self.charge_failed_start(&active, error, wait);
                    return Err(error);
                }
                Commit::Over(error) => return Err(error),
            }
        }
        Err(PlaybackError::Refused(Refusal::Failed))
    }

    /// The target that answered `asked` with `status` (401, 403, 404 or
    /// 410) has gone stale: the link behind it may have a new one.
    ///
    /// One refresh serves everyone waiting on the relay, and every range
    /// that was asked before it gets its answer, a failure included (rule
    /// 4 of [`RelayEntry`]). A relay refreshes at most once in ten minutes
    /// and twice in its life; past that the stale answer stands.
    async fn renew_target(
        self: &Arc<Self>,
        active: &Activity,
        asked: &Asked,
        status: u16,
        deadline: Instant,
        stop: &mut watch::Receiver<bool>,
    ) -> Renewed {
        // Direct debrid relays fail closed on stale CDN links instead of
        // silently replaying a paid provider resolve from a range reader.
        if matches!(active.source, RelaySource::Debrid { .. }) {
            return Renewed::Refused(stale_error(status));
        }
        let answer = {
            let mut state = active.state();
            if let Some(error) = state.dead {
                return Renewed::Failed(error);
            }
            if state.version != asked.version {
                return Renewed::Target;
            }
            if let Some(flying) = state.flying() {
                flying
            } else if state.attempts != asked.attempts {
                // A refresh made since this range was asked has landed
                // without a new target. It was made for this very stale
                // target, so its answer is this range's too: not a second
                // refresh, and not the cool-down's answer either.
                return Renewed::Failed(
                    state
                        .last_failure
                        .unwrap_or(PlaybackError::Refused(Refusal::Failed)),
                );
            } else {
                let now = Instant::now();
                let recent = state
                    .refreshed
                    .is_some_and(|at| now.saturating_duration_since(at) < REFRESH_INTERVAL);
                if recent || state.refreshes >= MAX_RELAY_REFRESHES {
                    return Renewed::Refused(stale_error(status));
                }
                state.attempts += 1;
                let (tx, answer) = watch::channel(None);
                state.flight = Some(answer.clone());
                // Detached: a caller that gives up must not cancel what
                // the others are waiting for, and what the next seek
                // would otherwise pay for again.
                tokio::spawn(refresh_flight(
                    self.clone(),
                    Flight {
                        active: active.clone(),
                        tx,
                        landed: false,
                    },
                ));
                answer
            }
        };
        match await_refresh(answer, deadline, stop).await {
            Ok(()) => Renewed::Target,
            Err(error) => Renewed::Failed(error),
        }
    }

    /// One refresh: ask the playback link where the file is now, and hold
    /// what it says against the relay. `Ok` once the relay has a new
    /// target.
    ///
    /// What it costs is limited the way a press of play is: one resolve
    /// slot, the addon's rate-limit cool-down, and the title's retry
    /// budget. The slot is held until the answer is on the relay and in
    /// the addon's limits, so a play queued behind it sees what it learned.
    async fn refresh_target(
        &self,
        entry: &RelayEntry,
        deadline: Instant,
    ) -> Result<(), PlaybackError> {
        let RelaySource::Addon {
            addon_id,
            incarnation,
            link_scope: orig_link_scope,
            link_pin,
            link,
            advertised,
            title,
            addon_base,
            ..
        } = &entry.source
        else {
            return Err(PlaybackError::Expired);
        };
        let addon = self
            .routes()
            .addons
            .iter()
            .find(|a| a.id == *addon_id && a.incarnation == *incarnation)
            .cloned()
            .ok_or(PlaybackError::AddonChanged)?;
        let _slot = match tokio::time::timeout_at(deadline, self.playback_permits.acquire()).await {
            Ok(Ok(slot)) => slot,
            _ => return Err(PlaybackError::Busy),
        };
        // Asked again now that the slot is ours. The wait can have taken
        // the whole deadline, and the addon can have been removed, cooled
        // down or run out of budget meanwhile. None of these asks the addon
        // anything, so none of them is counted against anyone.
        if !self.incarnation_live(addon_id, *incarnation) {
            return Err(PlaybackError::AddonChanged);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(PlaybackError::Busy);
        }
        self.playback_limits().admit(addon_base, title, now)?;
        // Counted here, where the link is about to be asked, and not when
        // the wait began: the ten minutes run from this moment. Nothing
        // between here and the request can wait, so a refresh that is
        // cancelled or gives up before the request leaves nothing counted.
        let before = {
            let mut state = entry.state();
            if let Some(error) = state.dead {
                return Err(error);
            }
            let before = (state.refreshes, state.refreshed);
            state.refreshes += 1;
            state.refreshed = Some(now);
            before
        };
        let admitted = self.context();
        let transport = self.addon_transports.for_scope(*orig_link_scope);
        let public_transport = self.addon_transports.for_scope(NetworkScope::Public);
        let classified = crate::addons::classify_playback_with_cdn(
            transport.as_ref(),
            public_transport.as_ref(),
            &addon,
            link,
            *advertised,
            // Every request of a pinned relay's refresh goes to the address
            // its addon link is pinned to, or is not sent.
            *link_pin,
            deadline,
            |target| self.addon_cdn_target_allowed(addon_id, &admitted, target),
        )
        .await;
        let ended = match classified {
            // The classifier refuses an engine torrent before it follows
            // the redirect there. Asked again here, so that no target the
            // host has not allowed is ever installed.
            Ok(Classified::SelfServed(served))
                if served.via != ServedVia::CdnRedirect
                    && refused_engine_torrent(&addon, link, &served.target) =>
            {
                entry.end()
            }
            Ok(Classified::SelfServed(served)) => match entry.commit_refresh(served) {
                RefreshCommit::Installed => return Ok(()),
                RefreshCommit::Over(error) => return Err(error),
                RefreshCommit::Ended => true,
            },
            // The link was not asked after all.
            Err(failure) if failure.local => {
                let mut state = entry.state();
                (state.refreshes, state.refreshed) = before;
                return Err(failure.error);
            }
            // A file on another host now, something on the addon's origin
            // that is not this file and never will be, or the addon's own
            // engine about to stream what was playing as a torrent: not
            // the stream that was playing.
            Ok(Classified::Direct(_))
            | Err(ClassifyFailure {
                error:
                    PlaybackError::BaseUrlMismatch
                    | PlaybackError::Unsupported(_)
                    | PlaybackError::P2pRefused,
                ..
            }) => entry.end(),
            Err(failure) => {
                // Counted here, when it is the kind of failure that
                // counts: not again when the range that waited for it
                // fails (rule 9).
                if failure.error.memory().is_some() {
                    entry.state().start_charged = true;
                }
                self.record_failed_resolve(
                    addon_id,
                    *incarnation,
                    addon_base,
                    title,
                    failure.error,
                    failure.retry_after,
                );
                return Err(failure.error);
            }
        };
        // The link was asked and led to another file: a failed resolve of
        // the title, charged once, by whichever answer ended the relay.
        if ended {
            self.charge_relay(entry);
        }
        Err(PlaybackError::SourceChanged)
    }
}

/// A refresh in flight. However its task ends, the attempt lands: a task
/// that panics or is cancelled reads as an attempt that failed, and never
/// as one still flying.
struct Flight {
    active: Activity,
    tx: watch::Sender<Option<Result<(), PlaybackError>>>,
    landed: bool,
}

impl Flight {
    /// End the attempt with `answer`. A failure is kept for the ranges
    /// that were asked before the attempt and only now hear that their
    /// target is stale.
    fn land(&mut self, answer: Result<(), PlaybackError>) {
        self.landed = true;
        {
            let mut state = self.active.state();
            state.flight = None;
            if let Err(error) = answer {
                state.last_failure = Some(error);
            }
        }
        // The relay first, then the waiters: an open that arrives in
        // between finds the answer on the relay.
        let _ = self.tx.send(Some(answer));
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        if !self.landed {
            self.land(Err(PlaybackError::Refused(Refusal::Failed)));
        }
    }
}

/// The one refresh of a relay's target: ask, check, install, tell everyone
/// who waited.
async fn refresh_flight(inner: Arc<Inner>, mut flight: Flight) {
    let deadline = Instant::now() + crate::PLAYBACK_TIMEOUT;
    let mut stop = flight.active.stop.subscribe();
    let answer = tokio::select! {
        biased;
        _ = stopped(&mut stop) => Err(PlaybackError::AddonChanged),
        answer = inner.refresh_target(&flight.active, deadline) => answer,
    };
    match answer {
        Ok(()) => {
            tracing::info!(addon = %flight.active.source.source_id(), "addon relay target refreshed")
        }
        Err(error) => {
            tracing::info!(addon = %flight.active.source.source_id(), reason = %error, "addon relay target did not refresh")
        }
    }
    flight.land(answer);
}

/// Wait for a refresh's answer, as long as the caller's own `deadline`
/// allows.
async fn await_refresh(
    mut answer: RefreshAnswer,
    deadline: Instant,
    stop: &mut watch::Receiver<bool>,
) -> Result<(), PlaybackError> {
    let waited = tokio::select! {
        biased;
        _ = stopped(stop) => return Err(PlaybackError::AddonChanged),
        waited = tokio::time::timeout_at(deadline, answer.wait_for(|answer| answer.is_some())) => waited,
    };
    match waited {
        Ok(Ok(answer)) => (*answer).unwrap_or(Err(PlaybackError::Refused(Refusal::Failed))),
        // The refresh ended without an answer (shutdown).
        Ok(Err(_)) => Err(PlaybackError::Refused(Refusal::Failed)),
        // The addon is still working on it.
        Err(_) => Err(PlaybackError::Refused(Refusal::NotReady)),
    }
}

/// Where the relay's bytes are now, once any refresh in flight has landed.
/// A refresh that failed fails everyone who waited for it.
async fn current_target(
    entry: &RelayEntry,
    deadline: Instant,
    stop: &mut watch::Receiver<bool>,
) -> Result<Asked, PlaybackError> {
    loop {
        let flying = {
            let mut state = entry.state();
            if let Some(error) = state.dead {
                return Err(error);
            }
            match state.flying() {
                Some(flying) => flying,
                None => {
                    return Ok(Asked {
                        target: state.target.clone(),
                        version: state.version,
                        attempts: state.attempts,
                    });
                }
            }
        };
        await_refresh(flying, deadline, stop).await?;
    }
}

/// A range request that brought back no answer to judge.
struct Unanswered {
    error: PlaybackError,
    /// The addon's server was asked, and this is its doing: it did not
    /// answer in time, or answered in a way no byte can be taken from. Not
    /// so when the brain never sent the request, when the open was
    /// stopped, or when the network failed.
    upstream: bool,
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
) -> Result<(u16, crate::transport::StreamResponse), Unanswered> {
    let local = |error| Unanswered {
        error,
        upstream: false,
    };
    let upstream = |error| Unanswered {
        error,
        upstream: true,
    };
    let started = Instant::now();
    let budget = deadline.saturating_duration_since(started);
    let timed_out = PlaybackError::Addon(AddonError::Timeout(budget.as_millis() as u64));
    if budget.is_zero() {
        return Err(local(timed_out));
    }
    // The transport checks this too. A transport that is not ours might
    // not, and an address literal never reaches a resolver that filters.
    if !link_reachable(target, entry.scope) {
        return Err(local(PlaybackError::Addon(AddonError::Blocked)));
    }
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
        _ = stopped(stop) => return Err(local(PlaybackError::AddonChanged)),
        opened = tokio::time::timeout_at(deadline, opening) => opened,
    };
    match opened {
        Ok(Ok(response)) => Ok((response.status, response)),
        Ok(Err(StreamError::Timeout)) | Err(_) => Err(upstream(timed_out)),
        Ok(Err(StreamError::Blocked)) => Err(local(PlaybackError::Addon(AddonError::Blocked))),
        // The bytes would not be the file's.
        Ok(Err(StreamError::Encoded)) => Err(upstream(PlaybackError::Refused(Refusal::Failed))),
        Ok(Err(StreamError::Unsupported | StreamError::Network | StreamError::Body)) => {
            Err(local(PlaybackError::Addon(AddonError::Network)))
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
    /// A credential-bearing CDN (e.g. TorBox `*.tb-cdn.*`) relayed through the
    /// Brain so `?token=<api_key>` never reaches a client.
    Cdn,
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

/// Whether following `link` to `target` would have the addon's own engine
/// stream a torrent that the host has not allowed for `addon`.
///
/// This is the one place that decides it. The classifier asks before it
/// follows a redirect, so a refused torrent costs the engine no request;
/// admitting a relay and installing a refreshed target ask again, so that
/// nothing reaches a relay by another way.
pub(crate) fn refused_engine_torrent(addon: &StremioAddon, link: &Url, target: &Url) -> bool {
    !addon.allow_p2p_engine && self_served_kind(link, target) == SelfServedKind::Torrent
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
    const SECOND: Duration = Duration::from_secs(1);

    fn identity(total: u64) -> FileIdentity {
        FileIdentity {
            total: NonZeroU64::new(total).unwrap(),
            etag: None,
        }
    }

    fn new_relay(addon: &str, incarnation: u64) -> NewRelay {
        NewRelay {
            source: RelaySource::Addon {
                addon_id: addon.into(),
                incarnation,
                link_scope: NetworkScope::Public,
                link_pin: None,
                link: Url::parse(&format!("{AIO}/api/v1/debrid/playback/SENTINELauth/1")).unwrap(),
                advertised: None,
                title: Arc::from("movie/tt0133093"),
                addon_base: Arc::from(AIO),
                cdn_redirect: false,
            },
            scope: NetworkScope::Public,
            target: Url::parse(&format!("{AIO}/api/v1/engine/stream/SENTINELtoken/f.mkv")).unwrap(),
            identity: identity(5_000_000),
            filename: Some("SENTINELname.mkv".into()),
            kind: SelfServedKind::Usenet,
            pin: None,
            played: Instant::now(),
        }
    }

    /// A relay a press of play was just answered with: admitted, and held
    /// by that press, for good unless the test gives the hold back.
    fn admit(registry: &mut RelayRegistry, addon: &str, incarnation: u64) -> Arc<RelayEntry> {
        let now = Instant::now();
        let entry = registry.admit(new_relay(addon, incarnation), now).unwrap();
        registry.press(&entry.id, now, now).expect("just admitted")
    }

    /// Give back one hold on `entry`.
    fn let_go(registry: &mut RelayRegistry, entry: &Arc<RelayEntry>) {
        registry.release(&entry.id, &Arc::downgrade(entry), Instant::now());
    }

    /// The registry's side of a press of play, a stop and the reuse window
    /// (rule 10 of [`RelayEntry`]).
    #[tokio::test(start_paused = true)]
    async fn a_relay_is_kept_while_it_is_held_and_through_its_reuse_window() {
        let mut registry = RelayRegistry::new(8);
        let window = crate::PLAYBACK_REUSE;

        // Never held: gone when its window ends.
        let unheld = registry.admit(new_relay("aio", 1), Instant::now()).unwrap();
        // Held throughout.
        let held = admit(&mut registry, "aio", 1);
        // Let go inside the window, and pressed again inside it.
        let again = admit(&mut registry, "aio", 1);
        // Let go inside the window, for good.
        let left = admit(&mut registry, "aio", 1);
        // Held by two, let go by one.
        let shared = admit(&mut registry, "aio", 1);
        registry
            .press(&shared.id, Instant::now(), Instant::now())
            .unwrap();

        tokio::time::advance(window / 2).await;
        let_go(&mut registry, &again);
        let_go(&mut registry, &left);
        let_go(&mut registry, &shared);
        let now = Instant::now();
        for entry in [&unheld, &held, &again, &left, &shared] {
            assert!(registry.get(&entry.id, now).is_some(), "inside the window");
            assert!(!entry.retired());
        }
        assert!(registry.press(&again.id, now, now).is_ok());

        tokio::time::advance(window / 2).await;
        let now = Instant::now();
        assert!(registry.get(&unheld.id, now).is_none() && unheld.retired());
        assert!(registry.get(&left.id, now).is_none() && left.retired());
        for entry in [&held, &again, &shared] {
            assert!(registry.get(&entry.id, now).is_some(), "held");
        }
        assert!(
            matches!(
                registry.press(&left.id, now, now),
                Err(PlaybackError::Expired)
            ),
            "nothing presses a relay that is gone"
        );

        // After the window, the last hold given back retires the relay at
        // once. A hold that is not the last changes nothing, and neither
        // does one given back twice.
        let mut open = body_of(&again);
        let_go(&mut registry, &again);
        assert!(again.retired() && registry.len() == 2);
        assert_eq!(open.next().await, Some(Err(RelayBodyError::Stopped)));
        let_go(&mut registry, &again);
        // A hold for another relay under the same id is not this one's.
        let stranger = Arc::downgrade(&again);
        registry.release(&held.id, &stranger, Instant::now());
        assert!(!held.retired());
        assert_eq!(held.state().holds, 1);

        // Held, a relay still has only its six hours from the last press.
        tokio::time::advance(RELAY_RETENTION - window - SECOND).await;
        let now = Instant::now();
        assert!(registry.get(&held.id, now).is_some());
        tokio::time::advance(SECOND).await;
        let now = Instant::now();
        assert!(registry.get(&held.id, now).is_none() && held.retired());
        assert!(registry.get(&shared.id, now).is_none());
    }

    /// An open of `entry` that is waiting for its answer, as far as the
    /// registry can tell.
    fn open_of(entry: &Arc<RelayEntry>) -> Activity {
        Activity::admit(entry.clone(), Purpose::Viewer)
    }

    /// A body being read from `entry`, as far as the registry can tell.
    fn body_of(entry: &Arc<RelayEntry>) -> RelayBody {
        relay_body(
            std::sync::Weak::new(),
            open_of(entry),
            RelaySpan::new(0, 9).unwrap(),
            true,
            ByteStream::new(futures::stream::pending()),
            entry.stop.subscribe(),
        )
    }

    /// The registry is bounded. When it is full, the relay that has gone
    /// longest without anyone touching it makes room, once that is ten
    /// minutes: not only one that was never opened. A relay in use never
    /// does. (This test used to say that a relay opened even once is never
    /// evicted, which let 256 abandoned relays refuse every play for six
    /// hours.)
    #[tokio::test(start_paused = true)]
    async fn the_registry_is_bounded_and_makes_room_from_what_has_been_idle_longest() {
        let mut registry = RelayRegistry::new(3);
        let watched = admit(&mut registry, "aio", 1);
        tokio::time::advance(SECOND).await;
        let unopened = admit(&mut registry, "aio", 1);
        tokio::time::advance(SECOND).await;
        let reading = admit(&mut registry, "aio", 1);
        assert_ne!(watched.id, unopened.id);
        assert!(!format!("{registry:?} {watched:?}").contains("SENTINEL"));

        // One was read and let go just now, one is being read, one was
        // never opened.
        drop(body_of(&watched));
        let body = body_of(&reading);
        assert!(!watched.in_use() && reading.in_use());

        // Full, and nothing has been idle ten minutes: nothing may go.
        tokio::time::advance(IDLE_GRACE - 2 * SECOND).await;
        assert_eq!(
            registry
                .admit(new_relay("aio", 1), Instant::now())
                .unwrap_err(),
            PlaybackError::Busy
        );
        assert_eq!(registry.len(), 3);

        // A second later the unopened one has been idle ten minutes, and
        // makes room.
        tokio::time::advance(SECOND).await;
        let fourth = admit(&mut registry, "aio", 1);
        let now = Instant::now();
        assert!(registry.get(&unopened.id, now).is_none());
        assert!(unopened.retired(), "an evicted relay is retired");
        assert!(
            registry.get(&watched.id, now).is_some() && registry.get(&reading.id, now).is_some()
        );

        // Then the one that was opened once and left, and not before its
        // own ten minutes are up.
        assert_eq!(
            registry
                .admit(new_relay("aio", 1), Instant::now())
                .unwrap_err(),
            PlaybackError::Busy
        );
        tokio::time::advance(SECOND).await;
        let fifth = admit(&mut registry, "aio", 1);
        let now = Instant::now();
        assert!(registry.get(&watched.id, now).is_none() && watched.retired());

        // The one being read is never the one to go, however long that
        // takes. The other two are a second short of their ten minutes.
        tokio::time::advance(IDLE_GRACE - 2 * SECOND).await;
        assert_eq!(
            registry
                .admit(new_relay("aio", 1), Instant::now())
                .unwrap_err(),
            PlaybackError::Busy
        );
        assert!(!reading.retired());

        // A relay whose file changed goes first, unless a body from before
        // the change is still being read.
        fourth.state().last_active = Instant::now();
        fifth.state().last_active = Instant::now();
        assert!(reading.end());
        assert_eq!(
            registry
                .admit(new_relay("aio", 1), Instant::now())
                .unwrap_err(),
            PlaybackError::Busy
        );
        drop(body);
        tokio::time::advance(SECOND).await;
        let sixth = admit(&mut registry, "aio", 1);
        let now = Instant::now();
        assert!(registry.get(&reading.id, now).is_none());
        assert!(registry.get(&fourth.id, now).is_some() && registry.get(&sixth.id, now).is_some());

        // A press of play is activity too: of two relays idle equally
        // long, the one just pressed again stays.
        tokio::time::advance(IDLE_GRACE - SECOND).await;
        fifth.state().last_active = Instant::now();
        let seventh = admit(&mut registry, "aio", 1);
        let now = Instant::now();
        assert!(registry.get(&fourth.id, now).is_none());
        assert!(registry.get(&fifth.id, now).is_some() && registry.get(&seventh.id, now).is_some());
    }

    /// A probe is in use like any open, so its relay stays where it can be
    /// stopped. But its end is not the relay's last use: a relay that was
    /// only looked at is as idle as one nobody touched. A viewer's open is
    /// what counts.
    #[tokio::test(start_paused = true)]
    async fn a_probe_keeps_its_relay_findable_and_is_not_its_last_use() {
        for (purpose, last_use) in [(Purpose::Probe, false), (Purpose::Viewer, true)] {
            let mut registry = RelayRegistry::new(1);
            let entry = admit(&mut registry, "aio", 1);
            tokio::time::advance(IDLE_GRACE - SECOND).await;
            let open = Activity::admit(entry.clone(), purpose);
            tokio::time::advance(SECOND).await;
            // Ten minutes idle, but in use right now: it stays.
            assert_eq!(
                registry
                    .admit(new_relay("aio", 1), Instant::now())
                    .unwrap_err(),
                PlaybackError::Busy,
                "{purpose:?}"
            );
            drop(open);
            let made_room = registry.admit(new_relay("aio", 1), Instant::now()).is_ok();
            assert_eq!(made_room, !last_use, "{purpose:?}");
            assert_eq!(entry.retired(), !last_use, "{purpose:?}");
        }
    }

    /// Six hours after its play was pressed a relay opens nothing more. One
    /// that is in use then stays in the registry until it no longer is, so
    /// that removing its addon or dropping the host can still stop it: a
    /// pending open counts, not only a body.
    #[tokio::test(start_paused = true)]
    async fn a_relay_in_use_stays_findable_past_its_six_hours() {
        let mut registry = RelayRegistry::new(8);
        let idle = admit(&mut registry, "aio", 1);
        let pending = admit(&mut registry, "aio", 1);
        let reading = admit(&mut registry, "two", 1);
        let flying = admit(&mut registry, "aio", 1);
        // An open that has no answer yet, a body, and a refresh's hold.
        let open = open_of(&pending);
        let mut body = body_of(&reading);
        let refresh = open_of(&flying).clone();

        tokio::time::advance(RELAY_RETENTION).await;
        let now = Instant::now();
        for entry in [&idle, &pending, &reading, &flying] {
            assert!(registry.get(&entry.id, now).is_none(), "nothing new opens");
        }
        assert_eq!(registry.len(), 3, "kept only while in use");
        assert!(idle.retired(), "a relay that leaves is retired");
        assert!(!pending.retired() && !reading.retired() && !flying.retired());
        // Nor do they make room for a new play.
        let mut full = RelayRegistry::new(1);
        let only = admit(&mut full, "aio", 1);
        let held = open_of(&only);
        tokio::time::advance(RELAY_RETENTION).await;
        assert_eq!(
            full.admit(new_relay("aio", 1), Instant::now()).unwrap_err(),
            PlaybackError::Busy
        );
        drop(held);
        admit(&mut full, "aio", 1);
        assert!(only.retired());

        // Removing the addon finds and stops them.
        registry.retain(|addon, _| addon != "aio");
        assert!(pending.retired() && flying.retired() && !reading.retired());
        assert_eq!(registry.len(), 1);
        drop((open, refresh));

        // Dropping the host stops the rest.
        drop(registry);
        assert!(reading.retired());
        assert_eq!(body.next().await, Some(Err(RelayBodyError::Stopped)));
        assert!(!reading.in_use(), "let go at once");
    }

    #[tokio::test(start_paused = true)]
    async fn a_dead_incarnation_or_a_dropped_registry_retires_its_relays() {
        let mut registry = RelayRegistry::new(8);
        let old = admit(&mut registry, "aio", 1);
        let current = admit(&mut registry, "aio", 2);
        let other = admit(&mut registry, "two", 1);
        let mut body = body_of(&old);

        registry.retain(|addon, incarnation| (addon, incarnation) != ("aio", 1));
        assert_eq!(registry.len(), 2);
        assert!(old.retired() && !current.retired() && !other.retired());
        // The body of the retired relay stops by itself.
        assert_eq!(body.next().await, Some(Err(RelayBodyError::Stopped)));
        assert_eq!(body.next().await, None);
        assert!(!old.in_use(), "let go at once");

        let fresh = admit(&mut registry, "aio", 2);
        let mut kept = body_of(&fresh);
        drop(registry);
        assert!(fresh.retired() && current.retired() && other.retired());
        assert_eq!(kept.next().await, Some(Err(RelayBodyError::Stopped)));
    }

    /// A body whose answer declared the span's length ends with its last
    /// byte and lets its upstream go at once. One with no declared length
    /// is read a step further, and anything there is an overrun.
    #[tokio::test]
    async fn a_body_ends_with_its_last_byte_when_its_length_was_declared() {
        let mut registry = RelayRegistry::new(2);
        let entry = admit(&mut registry, "aio", 1);
        let chunks = |parts: &[&'static str]| {
            let parts: Vec<Result<Bytes, StreamError>> = parts
                .iter()
                .map(|part| Ok(Bytes::from_static(part.as_bytes())))
                .collect();
            // An upstream that never ends after what it has sent.
            ByteStream::new(futures::stream::iter(parts).chain(futures::stream::pending()))
        };
        let span = RelaySpan::new(0, 9).unwrap();
        let body = |framed: bool, parts: &[&'static str]| {
            relay_body(
                std::sync::Weak::new(),
                open_of(&entry),
                span,
                framed,
                chunks(parts),
                entry.stop.subscribe(),
            )
        };

        let mut framed = body(true, &["01234", "", "56789"]);
        assert_eq!(framed.next().await, Some(Ok(Bytes::from_static(b"01234"))));
        assert!(entry.in_use());
        assert_eq!(framed.next().await, Some(Ok(Bytes::from_static(b"56789"))));
        assert!(!entry.in_use(), "upstream let go");
        assert_eq!(framed.next().await, None, "without waiting for more");

        // Too much in one chunk, or after the span was complete.
        let mut long = body(true, &["01234", "567890"]);
        assert!(long.next().await.unwrap().is_ok());
        assert_eq!(long.next().await, Some(Err(RelayBodyError::Overrun)));
        assert_eq!(long.next().await, None);
        let mut trailing = body(false, &["0123456789", "x"]);
        assert!(trailing.next().await.unwrap().is_ok());
        assert_eq!(trailing.next().await, Some(Err(RelayBodyError::Overrun)));
        assert!(!entry.in_use());
    }

    fn tagged(tag: &str) -> [u8; 32] {
        strong_etag(&[("etag".to_string(), tag.to_string())])
            .unwrap()
            .unwrap()
    }

    #[test]
    fn a_range_answer_is_judged_by_its_status_span_total_tag_and_framing() {
        let target =
            Url::parse(&format!("{AIO}/api/v1/engine/stream/SENTINELtoken/f.mkv")).unwrap();
        let total = NonZeroU64::new(1000).unwrap();
        let span = RelaySpan::new(100, 199).unwrap();
        let judge = |status: u16, headers: &[(&str, &str)]| {
            let headers: Vec<(String, String)> = headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect();
            match judge_range(&target, total, span, status, &headers) {
                RangeHead::Bytes { etag, framed } => {
                    let tag = match etag {
                        Some(tag) if tag == tagged("\"v1\"") => "v1",
                        Some(_) => "another tag",
                        None => "no tag",
                    };
                    format!(
                        "bytes, {tag}, {}",
                        if framed { "framed" } else { "unframed" }
                    )
                }
                RangeHead::Stale(status) => format!("stale {status}"),
                RangeHead::Changed => "changed".to_string(),
                RangeHead::Failed(error) => format!("{error:?}"),
            }
        };
        let failed = "Refused(Failed)";
        const RANGE: (&str, &str) = ("Content-Range", "bytes 100-199/1000");
        const LENGTH: (&str, &str) = ("Content-Length", "100");

        for (headers, expected) in [
            (&[RANGE][..], "bytes, no tag, unframed"),
            (&[RANGE, LENGTH][..], "bytes, no tag, framed"),
            (
                &[RANGE, ("ETag", "\"v1\""), ("Content-Encoding", "identity")][..],
                "bytes, v1, unframed",
            ),
            // Which tag the relay is held to is decided with its state
            // locked, not here.
            (
                &[RANGE, ("ETag", "\"v2\"")][..],
                "bytes, another tag, unframed",
            ),
            // A weak tag says nothing either way.
            (
                &[RANGE, ("ETag", "W/\"v2\"")][..],
                "bytes, no tag, unframed",
            ),
            // A body with no length of its own, sent in chunks.
            (
                &[RANGE, ("Transfer-Encoding", "chunked")][..],
                "bytes, no tag, unframed",
            ),
        ] {
            assert_eq!(judge(206, headers), expected, "{headers:?}");
        }
        for (headers, expected) in [
            // Another file.
            (&[("Content-Range", "bytes 100-199/1001")][..], "changed"),
            // Another span of the right file, or no span at all.
            (&[("Content-Range", "bytes 0-99/1000")][..], failed),
            (&[("Content-Range", "bytes 100-198/1000")][..], failed),
            (&[("Content-Range", "bytes 100-199/*")][..], failed),
            (&[][..], failed),
            (&[RANGE, RANGE][..], failed),
            // A total no file has is not a total to compare.
            (
                &[("Content-Range", "bytes 100-199/1099511627777")][..],
                failed,
            ),
            (
                &[("Content-Range", "bytes 100-199/18446744073709551615")][..],
                failed,
            ),
            // A tag that cannot be read is not "no tag": two of them, one
            // without its quotes, one cut short.
            (&[RANGE, ("ETag", "\"v1\""), ("ETag", "\"v1\"")][..], failed),
            (&[RANGE, ("ETag", "\"v1\""), ("etag", "\"v2\"")][..], failed),
            (&[RANGE, ("ETag", "v1")][..], failed),
            (&[RANGE, ("ETag", "\"v1")][..], failed),
            (&[RANGE, ("ETag", "\"bad\u{FFFD}byte\"")][..], failed),
            // A body that would run short or long, or is not the bytes.
            (&[RANGE, ("Content-Length", "99")][..], failed),
            (&[RANGE, LENGTH, LENGTH][..], failed),
            (&[RANGE, ("Content-Length", "1e2")][..], failed),
            (&[RANGE, ("Content-Encoding", "gzip")][..], failed),
            (&[RANGE, ("Content-Encoding", "identity, gzip")][..], failed),
            // Two framings at once: the length is not to be believed.
            (
                &[RANGE, LENGTH, ("Transfer-Encoding", "chunked")][..],
                failed,
            ),
            (&[RANGE, ("transfer-encoding", "gzip"), LENGTH][..], failed),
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

    fn asked(entry: &RelayEntry) -> Asked {
        let state = entry.state();
        Asked {
            target: state.target.clone(),
            version: state.version,
            attempts: state.attempts,
        }
    }

    fn bytes(tag: Option<&str>) -> RangeHead {
        RangeHead::Bytes {
            etag: tag.map(tagged),
            framed: true,
        }
    }

    fn served(total: u64, tag: Option<&str>) -> SelfServed {
        SelfServed {
            target: Url::parse(&format!("{AIO}/api/v1/engine/stream/SENTINELnext/f.mkv")).unwrap(),
            identity: FileIdentity {
                total: NonZeroU64::new(total).unwrap(),
                etag: tag.map(tagged),
            },
            via: crate::addons::ServedVia::Redirect,
            target_scope: NetworkScope::Public,
            peer: None,
            link_pin: None,
        }
    }

    /// A relay resolved without a tag is held to the first strong one any
    /// accepted answer carries, on a range or on a refresh, and to no
    /// other after it.
    #[tokio::test]
    async fn the_first_strong_tag_an_answer_carries_is_the_one_the_relay_is_held_to() {
        let mut registry = RelayRegistry::new(8);

        // First seen on a range, then changed on a range.
        let entry = admit(&mut registry, "aio", 1);
        let now = asked(&entry);
        assert!(entry.state().etag.is_none());
        assert!(matches!(
            entry.commit_range(&now, bytes(None)),
            Commit::Bytes { .. }
        ));
        assert!(matches!(
            entry.commit_range(&now, bytes(Some("\"a\""))),
            Commit::Bytes { .. }
        ));
        assert_eq!(entry.state().etag, Some(tagged("\"a\"")));
        // An answer without a tag is still the file: its size says so.
        assert!(matches!(
            entry.commit_range(&now, bytes(None)),
            Commit::Bytes { .. }
        ));
        assert!(matches!(
            entry.commit_range(&now, bytes(Some("\"a\""))),
            Commit::Bytes { .. }
        ));
        assert!(matches!(
            entry.commit_range(&now, bytes(Some("\"b\""))),
            Commit::Ended
        ));
        assert_eq!(entry.state().dead, Some(PlaybackError::SourceChanged));
        let now = Instant::now();
        assert!(matches!(
            registry.press(&entry.id, now, now),
            Err(PlaybackError::SourceChanged)
        ));
        assert_eq!(entry.state().etag, Some(tagged("\"a\"")), "never replaced");

        // Two first sightings at once: whichever is held against the relay
        // first is the tag, and the other is another file.
        let entry = admit(&mut registry, "aio", 1);
        let (one, two) = (asked(&entry), asked(&entry));
        assert!(matches!(
            entry.commit_range(&one, bytes(Some("\"a\""))),
            Commit::Bytes { .. }
        ));
        assert!(matches!(
            entry.commit_range(&two, bytes(Some("\"b\""))),
            Commit::Ended
        ));

        // First seen on a refresh, then changed on a range.
        let entry = admit(&mut registry, "aio", 1);
        assert!(matches!(
            entry.commit_refresh(served(5_000_000, Some("\"a\""))),
            RefreshCommit::Installed
        ));
        assert_eq!(entry.state().etag, Some(tagged("\"a\"")));
        assert!(matches!(
            entry.commit_range(&asked(&entry), bytes(Some("\"b\""))),
            Commit::Ended
        ));

        // First seen on a range, then changed on a refresh.
        let entry = admit(&mut registry, "aio", 1);
        entry.commit_range(&asked(&entry), bytes(Some("\"a\"")));
        assert!(matches!(
            entry.commit_refresh(served(5_000_000, None)),
            RefreshCommit::Installed
        ));
        assert!(matches!(
            entry.commit_refresh(served(5_000_000, Some("\"b\""))),
            RefreshCommit::Ended
        ));
        assert_eq!(entry.state().version, 1, "the other file was not installed");
    }

    /// An answer is about the target it was asked of. Once that target has
    /// been replaced, nothing it says counts: not that the file changed,
    /// not that it is stale, not even its bytes. And once a relay has
    /// ended, no answer and no refresh brings it back.
    #[tokio::test]
    async fn an_answer_about_a_replaced_target_or_an_ended_relay_changes_nothing() {
        let mut registry = RelayRegistry::new(8);
        let entry = admit(&mut registry, "aio", 1);
        let old = asked(&entry);
        assert!(matches!(
            entry.commit_refresh(served(5_000_000, Some("\"a\""))),
            RefreshCommit::Installed
        ));
        for late in [
            RangeHead::Changed,
            RangeHead::Stale(403),
            bytes(Some("\"b\"")),
            bytes(Some("\"a\"")),
            RangeHead::Failed(PlaybackError::Addon(AddonError::Status(500))),
        ] {
            assert!(matches!(entry.commit_range(&old, late), Commit::Obsolete));
        }
        {
            let state = entry.state();
            assert_eq!((state.dead, state.version), (None, 1));
            assert_eq!(state.etag, Some(tagged("\"a\"")));
        }
        // The same answers about the target it has now do count.
        let now = asked(&entry);
        assert!(matches!(
            entry.commit_range(&now, RangeHead::Stale(403)),
            Commit::Stale(403)
        ));
        assert!(matches!(
            entry.commit_range(&now, RangeHead::Changed),
            Commit::Ended
        ));

        // Ended: a good answer about the current target is refused, a
        // refresh installs nothing, and it is not "ended" a second time.
        let over = PlaybackError::SourceChanged;
        assert!(
            matches!(entry.commit_range(&now, bytes(Some("\"a\""))), Commit::Over(error) if error == over)
        );
        assert!(
            matches!(entry.commit_range(&now, RangeHead::Changed), Commit::Over(error) if error == over)
        );
        assert!(
            matches!(entry.commit_refresh(served(5_000_000, Some("\"a\""))), RefreshCommit::Over(error) if error == over)
        );
        assert!(!entry.end(), "it ended once");
        assert_eq!(entry.state().version, 1);

        // A refresh that finds another size ends the relay, once.
        let entry = admit(&mut registry, "aio", 1);
        assert!(matches!(
            entry.commit_refresh(served(5_000_001, None)),
            RefreshCommit::Ended
        ));
        assert!(matches!(
            entry.commit_refresh(served(5_000_000, None)),
            RefreshCommit::Over(_)
        ));
        // A retired relay gets no new target.
        let entry = admit(&mut registry, "aio", 1);
        entry.retire();
        assert!(matches!(
            entry.commit_refresh(served(5_000_000, None)),
            RefreshCommit::Over(PlaybackError::AddonChanged)
        ));
        assert_eq!(entry.state().version, 0);
    }

    /// A refresh whose task is gone before it answered (a panic, a runtime
    /// shutting down) has still landed: nobody waits for it for ever, the
    /// ranges asked before it get a failure, and it has counted nothing
    /// against the relay.
    #[tokio::test]
    async fn a_refresh_that_never_answers_lands_as_a_failure() {
        let mut registry = RelayRegistry::new(2);
        let entry = admit(&mut registry, "aio", 1);
        let (tx, answer) = watch::channel(None);
        {
            let mut state = entry.state();
            state.attempts += 1;
            state.flight = Some(answer.clone());
        }
        let flight = Flight {
            active: open_of(&entry),
            tx,
            landed: false,
        };
        assert!(entry.state().flying().is_some() && entry.in_use());
        drop(flight);
        let failed = PlaybackError::Refused(Refusal::Failed);
        assert_eq!(*answer.borrow(), Some(Err(failed)));
        let mut state = entry.state();
        assert!(state.flying().is_none());
        assert_eq!(state.last_failure, Some(failed));
        assert_eq!((state.refreshes, state.refreshed), (0, None));
        drop(state);
        assert!(!entry.in_use());
    }

    // -----------------------------------------------------------------
    // An addon named on a private network
    // -----------------------------------------------------------------

    use crate::transport::{Lookup, ReqwestTransport};
    use std::net::SocketAddr;
    use std::sync::atomic::AtomicU32;

    /// Where `aio.home.test` is: the fake addon, except for the lookups
    /// numbered in `elsewhere`, which are answered with the IPv6 loopback.
    /// Nothing of the fake addon listens there.
    struct Rebinding {
        asked: AtomicUsize,
        elsewhere: Mutex<std::ops::Range<usize>>,
    }

    impl Rebinding {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                asked: AtomicUsize::new(0),
                elsewhere: Mutex::new(0..0),
            })
        }

        fn asked(&self) -> usize {
            self.asked.load(Ordering::SeqCst)
        }

        /// From now on the name points at another machine, for the next
        /// `lookups` lookups (and back at the addon after them).
        fn rebind_for(&self, lookups: usize) {
            let next = self.asked();
            *self.elsewhere.lock().unwrap() = next..next.saturating_add(lookups);
        }

        /// The name points at another machine after `lookups` more
        /// lookups, and stays there.
        fn rebind_after(&self, lookups: usize) {
            *self.elsewhere.lock().unwrap() = self.asked() + lookups..usize::MAX;
        }
    }

    impl Lookup for Rebinding {
        fn lookup(
            &self,
            _host: String,
        ) -> futures::future::BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
            let number = self.asked.fetch_add(1, Ordering::SeqCst);
            let addr = match self.elsewhere.lock().unwrap().contains(&number) {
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

    /// A one-stream AIOStreams on `127.0.0.1`: a listing, a playback link
    /// that redirects to the engine, and the engine serving ranges of the
    /// film from the token the link leads to now.
    struct TinyAio {
        port: u16,
        /// The engine token the playback link leads to. Older ones answer
        /// 403.
        version: Arc<AtomicU32>,
        /// Connections made to the same port on the IPv6 loopback, where a
        /// name that was made to point elsewhere leads. `None` on a machine
        /// without one: a request sent there is then refused, and fails.
        strayed: Option<Arc<AtomicUsize>>,
        tasks: Vec<tokio::task::JoinHandle<()>>,
    }

    impl Drop for TinyAio {
        fn drop(&mut self) {
            for task in &self.tasks {
                task.abort();
            }
        }
    }

    impl TinyAio {
        async fn start() -> Self {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let version = Arc::new(AtomicU32::new(1));
            let serving = version.clone();
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        return;
                    };
                    let version = serving.load(Ordering::SeqCst);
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
                            .and_then(|(a, b)| {
                                Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))
                            });
                        let current = format!("/api/v1/engine/stream/token-v{version}/Film.mkv");
                        let (status, headers, body) = if path.ends_with(".json") {
                            let body = format!(
                                r#"{{"streams":[{{"name":"AIO","description":"📄 Film.mkv\n💾 2 MB","url":"http://aio.home.test:{port}/play/1"}}]}}"#
                            );
                            ("200 OK", String::new(), body.into_bytes())
                        } else if path == "/play/1" {
                            ("302 Found", format!("Location: {current}\r\n"), Vec::new())
                        } else if let (true, Some((first, last))) = (path == current, range) {
                            (
                                "206 Partial Content",
                                format!("Content-Range: bytes {first}-{last}/{FILM_BYTES}\r\n"),
                                film(first, last),
                            )
                        } else if path.starts_with("/api/v1/engine/") {
                            ("403 Forbidden", String::new(), Vec::new())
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
            let mut tasks = vec![server];
            let strayed = match tokio::net::TcpListener::bind(("::1", port)).await {
                Ok(other) => {
                    let strayed = Arc::new(AtomicUsize::new(0));
                    let count = strayed.clone();
                    tasks.push(tokio::spawn(async move {
                        while other.accept().await.is_ok() {
                            count.fetch_add(1, Ordering::SeqCst);
                        }
                    }));
                    Some(strayed)
                }
                Err(_) => None,
            };
            Self {
                port,
                version,
                strayed,
                tasks,
            }
        }

        /// The engine's link expires: the target a relay was resolved to
        /// answers 403 from now on, and the playback link leads to a new
        /// one.
        fn expire(&self) {
            self.version.fetch_add(1, Ordering::SeqCst);
        }

        fn strayed(&self) -> usize {
            self.strayed
                .as_ref()
                .map_or(0, |strayed| strayed.load(Ordering::SeqCst))
        }

        /// A host with this addon configured by name under the
        /// private-network opt-in, on the production transport with
        /// `lookup` for a resolver.
        async fn host(&self, lookup: Arc<Rebinding>, dir: &std::path::Path) -> crate::PluginHost {
            let private: Arc<dyn crate::HttpTransport> = Arc::new(
                ReqwestTransport::for_addons_with_lookup(NetworkScope::PrivateOptIn, lookup)
                    .unwrap(),
            );
            std::fs::create_dir_all(dir).unwrap();
            let secrets = crate::SecretConfig {
                addons: [(
                    "home".to_string(),
                    crate::AddonSecret {
                        url: format!(
                            "http://aio.home.test:{}/SENTINELconfig0123456789",
                            self.port
                        ),
                        allow_private_network: true,
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            };
            crate::PluginHost::load_inner(
                dir,
                secrets,
                private.clone(),
                crate::AddonTransports {
                    public: private.clone(),
                    private,
                },
                crate::CompileCache::None,
            )
            .await
            .unwrap()
        }
    }

    fn scratch_dir(what: &str) -> std::path::PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "velvet-relay-{what}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ))
    }

    async fn scrape(host: &crate::PluginHost) -> Vec<velvet_proto::StreamCandidate> {
        let ids = velvet_proto::ExternalIds {
            imdb: Some("tt0133093".into()),
            ..Default::default()
        };
        host.scrape_all(
            &ids,
            velvet_proto::MediaKind::Movie,
            "Film",
            None,
            None,
            None,
        )
        .await
    }

    async fn read_range(
        host: &crate::PluginHost,
        relay: &AddonRelay,
        first: u64,
        last: u64,
    ) -> Result<Vec<u8>, PlaybackError> {
        let span = relay.span(first, last).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut opened = host.open_relay(relay, span, deadline).await?;
        let mut got = Vec::new();
        while let Some(chunk) = opened.body.next().await {
            got.extend_from_slice(&chunk.unwrap());
        }
        Ok(got)
    }

    /// An addon on a private network that is configured by name: its relay
    /// keeps talking to the address that answered the resolve. A name that
    /// is later made to point somewhere else (DNS rebinding) moves nothing.
    #[tokio::test]
    async fn a_relay_of_a_named_private_addon_stays_on_the_address_that_answered() {
        let aio = TinyAio::start().await;
        let lookup = Rebinding::new();
        let dir = scratch_dir("pin");
        let host = aio.host(lookup.clone(), &dir).await;
        let streams = scrape(&host).await;
        let ticket = &streams.first().expect("the addon's one stream").id;
        let AddonPlayback::Relay(relay, _hold) = host.resolve_playback(ticket).await.unwrap()
        else {
            panic!("expected a relay");
        };

        // The name now points at another machine.
        lookup.rebind_after(0);
        let asked = lookup.asked();
        for (first, last) in [
            (0, 999),
            (1_000_000, 1_000_999),
            (FILM_BYTES - 5, FILM_BYTES - 1),
        ] {
            assert_eq!(
                read_range(&host, &relay, first, last).await.unwrap(),
                film(first, last)
            );
        }
        assert_eq!(
            lookup.asked(),
            asked,
            "a pinned range never asks where the name is"
        );
        assert_eq!(aio.strayed(), 0);
        // Anything that does ask is sent to the other machine: the pin is
        // what kept the relay where it was.
        assert!(scrape(&host).await.is_empty());
        assert!(lookup.asked() > asked);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A refresh sends the playback link, which is a key to the addon's
    /// account. For a pinned relay every one of its requests goes to the
    /// address the relay is pinned to, so a name that has been made to
    /// point at another machine gets none of them: not all of them, and
    /// not just the first with the rest sent to the right place, which
    /// would even have passed for a successful refresh.
    #[tokio::test]
    async fn a_refresh_of_a_pinned_relay_never_follows_the_name_to_another_address() {
        // The name leads elsewhere for good, or for one lookup only.
        for lookups_elsewhere in [usize::MAX, 1] {
            let aio = TinyAio::start().await;
            let lookup = Rebinding::new();
            let dir = scratch_dir("refresh");
            let host = aio.host(lookup.clone(), &dir).await;
            let streams = scrape(&host).await;
            let ticket = &streams.first().expect("the addon's one stream").id;
            let AddonPlayback::Relay(relay, _hold) = host.resolve_playback(ticket).await.unwrap()
            else {
                panic!("expected a relay");
            };
            assert_eq!(read_range(&host, &relay, 0, 99).await.unwrap(), film(0, 99));

            lookup.rebind_for(lookups_elsewhere);
            let asked = lookup.asked();
            aio.expire();
            // Stale, refreshed through the playback link, and served by the
            // new target: all of it at the pinned address.
            assert_eq!(
                read_range(&host, &relay, 100, 199).await.unwrap(),
                film(100, 199),
                "{lookups_elsewhere}"
            );
            assert_eq!(
                lookup.asked(),
                asked,
                "{lookups_elsewhere}: no request of the refresh asked where the name is"
            );
            assert_eq!(
                aio.strayed(),
                0,
                "{lookups_elsewhere}: the other address was sent nothing"
            );
            assert!(host.relay_is_live(&relay));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The first resolve has no address to be pinned to yet. It takes the
    /// one its first request reached, and sends the requests after it
    /// there: a name that moves between the playback link and the redirect
    /// it answers with moves nothing.
    #[tokio::test]
    async fn the_hops_of_a_first_resolve_stay_on_the_address_the_first_one_reached() {
        let aio = TinyAio::start().await;
        let lookup = Rebinding::new();
        let dir = scratch_dir("latch");
        let host = aio.host(lookup.clone(), &dir).await;
        let streams = scrape(&host).await;
        let ticket = &streams.first().expect("the addon's one stream").id;

        // One more honest answer, for the playback link itself.
        lookup.rebind_after(1);
        let asked = lookup.asked();
        let AddonPlayback::Relay(relay, _hold) = host.resolve_playback(ticket).await.unwrap()
        else {
            panic!("expected a relay");
        };
        assert_eq!(
            lookup.asked(),
            asked + 1,
            "only the first request asked where the name is"
        );
        assert_eq!(aio.strayed(), 0);
        assert_eq!(read_range(&host, &relay, 0, 99).await.unwrap(), film(0, 99));
        assert_eq!(lookup.asked(), asked + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An answer that comes in for an addon whose incarnation has ended
    /// leaves nothing in the cost limits, where its secret base URL would
    /// stay until the brain restarts.
    #[tokio::test]
    async fn a_failure_of_an_addon_that_is_gone_is_not_recorded() {
        let aio = TinyAio::start().await;
        let dir = scratch_dir("limits");
        let host = aio.host(Rebinding::new(), &dir).await;
        let addon = host.inner.routes().addons[0].clone();
        let base: Arc<str> = Arc::from(addon.url.secret_str());
        let title: Arc<str> = Arc::from("movie/tt0133093");
        let limited = PlaybackError::Refused(Refusal::RateLimited);
        let record = |incarnation: u64| {
            host.inner.record_failed_resolve(
                &addon.id,
                incarnation,
                &base,
                &title,
                limited,
                Some(Duration::from_secs(300)),
            )
        };

        record(addon.incarnation);
        assert_eq!(host.inner.playback_limits().held(), (1, 1));
        // Removed: what it left behind is swept, and nothing new sticks.
        host.update_secrets(crate::SecretConfig::default());
        assert_eq!(host.inner.playback_limits().held(), (0, 0));
        record(addon.incarnation);
        assert_eq!(host.inner.playback_limits().held(), (0, 0));
        // Nor does it under a number that was never handed out.
        record(addon.incarnation + 100);
        assert_eq!(host.inner.playback_limits().held(), (0, 0));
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
