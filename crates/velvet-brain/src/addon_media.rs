//! Streams an addon serves itself, relayed to a TV (`docs/AIOSTREAMS.md`,
//! section 4).
//!
//! The plugin host holds the stream's links and hands this module a handle
//! and bytes. A TV gets a brain URL: the relay's random id in the path and
//! a signed grant in the query. Both are capabilities, and neither reaches
//! a log line, a span, an error body or `Debug` output.
//!
//! Every response header is written here. Nothing a client sends goes
//! upstream, and nothing the upstream sends but the bytes comes back.
//!
//! What a grant opens, and for how long, is decided by the set of plays
//! that are going on ([`PlaySet`]): that type says what holds.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow};
use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use axum::routing::get;
use futures::StreamExt;
use ring::hmac;
use tokio::sync::watch;
use tokio::time::Instant;
use velvet_plugins::{
    AddonError, AddonRelay, PlaybackError, PluginHost, Refusal, RelayHold, RelayId,
};

use crate::BrainState;
use crate::local::stream::request_range;
use crate::preflight::model::Container;
use crate::relay::{
    MediaHead, PlayEnd, Relay, RelayLimits, RelayPolicy, Span, allowlisted_video_mime,
    head_response, sandbox_status, unsatisfiable,
};

/// Where a relayed stream is served. The relay's id follows.
pub(crate) const MEDIA_PREFIX: &str = "/api/v1/addons/media/";
/// How long a grant opens its file: as long as the relay behind it lives
/// after a press of play.
const GRANT_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// A press of play on an addon stream is answered within this long, the
/// resolve and the look at the file together. Android's play request gives
/// up at 45 s, and the resolve alone may take 41 of them.
pub(crate) const PLAY_DEADLINE: Duration = Duration::from_secs(42);
/// The addon's server gets this long to answer a range with its head, a
/// refresh of the stream's link included. Android's player gives up at 30 s,
/// and the `ffmpeg` of a Watch Here session at 25 s.
pub(crate) const HEAD_WAIT: Duration = Duration::from_secs(20);
/// A client that takes nothing for this long loses its stream, and with it
/// the slot and the upstream connection. A paused player comes back with a
/// `Range` request.
pub(crate) const DOWNSTREAM_STALL: Duration = Duration::from_secs(120);
/// How much of a file with no usable name is read to tell what it is, and
/// how long that may take, the wait for a probe slot included.
const SNIFF_BYTES: u64 = 4096;
const SNIFF_WAIT: Duration = Duration::from_secs(8);
/// A play with less than this left before its deadline does not start a
/// look at the file: it would not be there to hear the answer.
const MIN_SNIFF_WAIT: Duration = Duration::from_secs(1);
/// A look that told nothing about a relay that is still live is not tried
/// again for this long: every press of play would otherwise repeat it.
const SNIFF_RETRY: Duration = Duration::from_secs(60);
/// Probes of this kind at once. They have their own small pool and take no
/// playback slot.
const SNIFF_SLOTS: usize = 2;
/// Plays going on at once, and how many of them one device may have. A
/// device that keeps pressing play on a stream it already resolved asks
/// the addon nothing, so nothing else would slow it down.
const MAX_PLAYS: usize = 1024;
const MAX_PLAYS_PER_DEVICE: usize = 64;
/// Files whose kind was read from their first bytes.
const MAX_SNIFFED: usize = 512;

const GRANT_VERSION: u8 = 1;
/// Version, media type, addon incarnation, expiry, nonce.
const GRANT_PAYLOAD_LEN: usize = 1 + 1 + 8 + 8 + 16;
const GRANT_BYTES: usize = GRANT_PAYLOAD_LEN + 32;
/// Apart from every other ticket the brain signs.
const GRANT_DOMAIN: &[u8] = b"velvet/addon-media/v1\0";

// ---------------------------------------------------------------------------
// What a relayed file is served as
// ---------------------------------------------------------------------------

/// The container of a relayed file, as far as the brain could tell. It
/// picks the `Content-Type`, which is never the upstream's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaType {
    Unknown,
    Matroska,
    Mp4,
    Webm,
    MpegTs,
    Avi,
}

impl MediaType {
    const KNOWN: [Self; 5] = [
        Self::Matroska,
        Self::Mp4,
        Self::Webm,
        Self::MpegTs,
        Self::Avi,
    ];

    fn byte(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Matroska => 1,
            Self::Mp4 => 2,
            Self::Webm => 3,
            Self::MpegTs => 4,
            Self::Avi => 5,
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        std::iter::once(Self::Unknown)
            .chain(Self::KNOWN)
            .find(|media| media.byte() == byte)
    }

    /// The extension a player infers this container from.
    fn extension(self) -> Option<&'static str> {
        match self {
            Self::Unknown => None,
            Self::Matroska => Some("mkv"),
            Self::Mp4 => Some("mp4"),
            Self::Webm => Some("webm"),
            Self::MpegTs => Some("ts"),
            Self::Avi => Some("avi"),
        }
    }

    /// From the allowlist every relayed source shares.
    pub(crate) fn mime(self) -> &'static str {
        allowlisted_video_mime(self.extension(), "")
    }

    /// What a file name's extension says, when it is a video extension.
    fn of_filename(name: &str) -> Self {
        let mime = allowlisted_video_mime(None, name);
        Self::KNOWN
            .into_iter()
            .find(|media| media.mime() == mime)
            .unwrap_or(Self::Unknown)
    }

    /// What a file's first bytes say it is. WebM and Matroska start the
    /// same way: the `DocType` in the header tells them apart.
    fn of_head(head: &[u8]) -> Self {
        match crate::preflight::sniff(head) {
            Container::Mkv if ebml_doc_type(head) == Some(b"webm") => Self::Webm,
            // `matroska` is what a header with no `DocType` means, and a
            // header that cannot be read still began the way EBML does.
            Container::Mkv => Self::Matroska,
            Container::Mp4 => Self::Mp4,
            Container::Ts => Self::MpegTs,
            Container::Avi => Self::Avi,
            Container::Unknown => Self::Unknown,
        }
    }

    /// The container the brain's own readers know this as. WebM is
    /// Matroska to them.
    pub(crate) fn container(self) -> Container {
        match self {
            Self::Unknown => Container::Unknown,
            Self::Matroska | Self::Webm => Container::Mkv,
            Self::Mp4 => Container::Mp4,
            Self::MpegTs => Container::Ts,
            Self::Avi => Container::Avi,
        }
    }

    /// The file name a play reports: the stream's own when its extension
    /// already says what the file is, and otherwise one that ends in the
    /// extension of what the file turned out to be. Android picks its
    /// extractor from this name.
    pub(crate) fn file_name(self, listed: Option<&str>) -> Option<String> {
        let listed = listed.map(str::trim).filter(|name| !name.is_empty());
        match (listed, self.extension()) {
            (Some(name), _) if Self::of_filename(name) != Self::Unknown => Some(name.to_owned()),
            (Some(name), Some(extension)) => Some(format!("{name}.{extension}")),
            (None, Some(extension)) => Some(format!("video.{extension}")),
            (name, None) => name.map(str::to_owned),
        }
    }
}

/// The longest `DocType` worth reading. The two that matter are `webm`
/// and `matroska`.
const MAX_DOC_TYPE: u64 = 32;

/// An EBML variable-length number at the start of `bytes`: its value, and
/// how many bytes it took. `marker` says whether the length marker is part
/// of the value, as it is in an element id.
fn ebml_vint(bytes: &[u8], marker: bool) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || bytes.len() < len {
        return None;
    }
    let lead = if marker {
        first
    } else {
        // (`len` of eight leaves nothing of the first byte.)
        first & (0xFFu16 >> len) as u8
    };
    let value = bytes[1..len]
        .iter()
        .fold(u64::from(lead), |value, byte| value << 8 | u64::from(*byte));
    Some((value, len))
}

/// The `DocType` of a file that begins with an EBML header, when the header
/// has one that can be read from `head`.
///
/// Bounded on every side: only the header's own elements are walked, never
/// past the header's declared length or the bytes in hand, and a `DocType`
/// longer than [`MAX_DOC_TYPE`] is not one. Anything that does not add up
/// is `None`, which reads as Matroska.
fn ebml_doc_type(head: &[u8]) -> Option<&[u8]> {
    const EBML: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
    const DOC_TYPE: u64 = 0x4282;
    let rest = head.strip_prefix(&EBML)?;
    let (header_len, used) = ebml_vint(rest, false)?;
    let rest = &rest[used..];
    let mut header = &rest[..rest.len().min(usize::try_from(header_len).ok()?)];
    while !header.is_empty() {
        let (id, used) = ebml_vint(header, true)?;
        // An element id is at most four bytes.
        if used > 4 {
            return None;
        }
        header = &header[used..];
        let (len, used) = ebml_vint(header, false)?;
        header = &header[used..];
        let len = usize::try_from(len)
            .ok()
            .filter(|len| *len <= header.len())?;
        let (value, after) = header.split_at(len);
        if id == DOC_TYPE {
            let value = value.strip_suffix(&[0]).unwrap_or(value);
            return (value.len() as u64 <= MAX_DOC_TYPE).then_some(value);
        }
        header = after;
    }
    None
}

// ---------------------------------------------------------------------------
// Grants
// ---------------------------------------------------------------------------

/// Signs and checks the grants that open a relayed stream.
///
/// A grant is for one play of one relay: it signs the relay's id, its
/// addon's incarnation, an expiry and the play's nonce, under a key made at
/// boot and a domain of its own. It also carries the media type the play
/// was promised. No URL goes in, and no hash of one: a hash of the addon's
/// secret URL would let anyone holding a grant test guesses of it offline,
/// which is why adapter tickets are not reused here.
///
/// Everything that is signed comes from the request itself: the relay's id
/// from the path and the rest from the grant. So a grant is checked before
/// anything is looked up, and a request with a bad one costs the same
/// whether or not its relay exists. (The addon's id used to be signed too,
/// which took a lookup of the relay first. The relay's id is random and
/// never reused, so the addon's adds nothing.)
pub(crate) struct AddonMediaTickets {
    key: hmac::Key,
    started: Instant,
    /// Seconds added to the clock. Only tests move it.
    clock_offset_secs: AtomicU64,
}

/// What a verified grant says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AddonGrant {
    pub(crate) media: MediaType,
    incarnation: u64,
    expires_at: u64,
    nonce: [u8; 16],
}

impl AddonMediaTickets {
    fn new() -> Result<Self> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|err| anyhow!("addon media grant key: {err}"))?;
        Ok(Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, &key),
            started: Instant::now(),
            clock_offset_secs: AtomicU64::new(0),
        })
    }

    /// Seconds on the clock grants expire by.
    fn now(&self) -> u64 {
        self.started.elapsed().as_secs() + self.clock_offset_secs.load(Ordering::Relaxed)
    }

    /// What is signed: the domain, then the relay the grant is for, closed
    /// by a byte its id cannot contain, then the payload.
    fn mac_input(relay: &RelayId, payload: &[u8]) -> Vec<u8> {
        let id = relay.to_hex();
        let mut msg = Vec::with_capacity(GRANT_DOMAIN.len() + id.len() + 1 + GRANT_PAYLOAD_LEN);
        msg.extend_from_slice(GRANT_DOMAIN);
        msg.extend_from_slice(id.as_bytes());
        msg.push(0);
        msg.extend_from_slice(payload);
        msg
    }

    /// `grant` for `relay`, as it goes in the URL.
    fn mint(&self, relay: &RelayId, grant: &AddonGrant) -> String {
        let mut raw = [0u8; GRANT_BYTES];
        raw[0] = GRANT_VERSION;
        raw[1] = grant.media.byte();
        raw[2..10].copy_from_slice(&grant.incarnation.to_be_bytes());
        raw[10..18].copy_from_slice(&grant.expires_at.to_be_bytes());
        raw[18..34].copy_from_slice(&grant.nonce);
        let tag = hmac::sign(
            &self.key,
            &Self::mac_input(relay, &raw[..GRANT_PAYLOAD_LEN]),
        );
        raw[GRANT_PAYLOAD_LEN..].copy_from_slice(tag.as_ref());
        hex::encode(raw)
    }

    /// The grant in `query`, when this brain signed it for `relay` and it
    /// has not expired. The query must be exactly one `t` parameter:
    /// nothing else rides along on a capability URL. Whether the play it
    /// was minted for is still going on is the play set's to say
    /// ([`AddonMedia::open`]).
    fn verify(&self, relay: &RelayId, query: Option<&str>) -> Option<AddonGrant> {
        let token = query?.strip_prefix("t=")?;
        // One spelling only, the one `mint` writes.
        let canonical = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        if token.len() != GRANT_BYTES * 2 || !token.bytes().all(canonical) {
            return None;
        }
        let mut raw = [0u8; GRANT_BYTES];
        hex::decode_to_slice(token, &mut raw).ok()?;
        let (payload, tag) = raw.split_at(GRANT_PAYLOAD_LEN);
        // Constant time, and before anything in the payload is believed.
        hmac::verify(&self.key, &Self::mac_input(relay, payload), tag).ok()?;
        if payload[0] != GRANT_VERSION {
            return None;
        }
        let grant = AddonGrant {
            media: MediaType::from_byte(payload[1])?,
            incarnation: u64::from_be_bytes(payload[2..10].try_into().ok()?),
            expires_at: u64::from_be_bytes(payload[10..18].try_into().ok()?),
            nonce: payload[18..34].try_into().ok()?,
        };
        (grant.expires_at > self.now()).then_some(grant)
    }
}

// ---------------------------------------------------------------------------
// Plays
// ---------------------------------------------------------------------------

/// One press of play that was answered with a relayed stream, or is about
/// to be.
struct Play {
    relay: AddonRelay,
    /// The hold its press took on the relay. It is given back when the play
    /// leaves the set, by being dropped with it.
    hold: RelayHold,
    /// The nonce of its grant: what a request under the grant finds the
    /// play by.
    nonce: [u8; 16],
    /// Who may release it, as for a debrid lease: an enrolled caller's own
    /// id, or `None` on an open LAN.
    owner: Option<String>,
    /// The device it counts against.
    device: String,
    /// The playback the brain named this play, once it has.
    playback_id: Option<String>,
    /// When its grant expires, on the grant clock.
    expires_at: u64,
    /// Set when the play leaves the set.
    ended: watch::Sender<bool>,
}

/// The plays of relayed addon streams that are going on. The one place that
/// says what a grant opens.
///
/// # What holds for every play
///
/// 1. **The set is the authority.** A grant opens a stream only while the
///    play it was minted for is in the set. That it is signed, unexpired
///    and for a live relay is needed too, and is not enough. There is no
///    list of released grants to consult or to overflow: a play that has
///    left cannot come back, because its lease id and its nonce are random
///    and never used twice.
/// 2. **A play in the set holds its relay.** The hold is the one its press
///    of play took in the plugin host, in the step that handed the relay
///    out and before anything slow. The play owns it from the moment it
///    enters the set, which is before the file is looked at, and it is
///    given back in the step the play leaves, whichever way it leaves:
///    released, expired, refused a place, given up halfway through
///    starting ([`StartingPlay`]), or because its relay is over. So two
///    screens can share a relay, the first to stop cannot take it from a
///    second that is still starting, and no play that failed keeps one.
/// 3. **Leaving the set ends the play's streams.** `ended` is set in the
///    same step. Every request under the play's grant waits on it wherever
///    it is waiting: for the addon's server to answer, for the next chunk,
///    or for a slow client to take the last one.
/// 4. **Nothing live is evicted.** When the set is full, or one device has
///    its share of it, a new play is refused as busy. The only plays that
///    leave unasked are ones that can open nothing any more: expired, or
///    on a relay that is over.
/// 5. **A grant's time is its play's.** The play leaves when its grant
///    expires, and a stream that is open then ends then, not at its next
///    chunk and not whenever its client stops reading.
///
/// What ends a relay is not decided here. The plugin host keeps a relay
/// while a play holds it, and for the rest of its ten-minute reuse window
/// after the last hold is given back, so that stopping and pressing play
/// again costs the addon nothing.
#[derive(Default)]
struct PlaySet {
    plays: HashMap<uuid::Uuid, Play>,
    /// Grant nonce to lease id.
    by_grant: HashMap<[u8; 16], uuid::Uuid>,
}

impl PlaySet {
    fn insert(&mut self, lease_id: uuid::Uuid, play: Play) {
        self.by_grant.insert(play.nonce, lease_id);
        self.plays.insert(lease_id, play);
    }

    /// Take the play `lease_id` out (rules 2 and 3). The caller drops it,
    /// which gives its hold back, once the set is unlocked.
    fn remove(&mut self, lease_id: uuid::Uuid) -> Option<Play> {
        let play = self.plays.remove(&lease_id)?;
        self.by_grant.remove(&play.nonce);
        play.ended.send_replace(true);
        Some(play)
    }

    /// Take out every play that can open nothing any more (rule 4):
    /// expired at `now`, or on a relay `live` says is over.
    fn prune(&mut self, now: u64, live: impl Fn(&AddonRelay) -> bool) -> Vec<Play> {
        let over: Vec<uuid::Uuid> = self
            .plays
            .iter()
            .filter(|(_, play)| play.expires_at <= now || !live(&play.relay))
            .map(|(lease_id, _)| *lease_id)
            .collect();
        over.into_iter()
            .filter_map(|lease_id| self.remove(lease_id))
            .collect()
    }

    fn of_device(&self, device: &str) -> usize {
        self.plays
            .values()
            .filter(|play| play.device == device)
            .count()
    }
}

/// Who pressed play.
#[derive(Clone, Copy)]
pub(crate) struct PlayBy<'a> {
    /// Who may release the play: an enrolled caller's own id, or `None` on
    /// an open LAN.
    pub(crate) owner: Option<&'a str>,
    /// The device the play counts against.
    pub(crate) device: &'a str,
}

/// A play that has its place in the set and no grant yet: the file may
/// still have to be looked at. Dropping it takes the play out again and
/// gives its hold back, so an error or a caller that went away leaves
/// nothing behind.
struct StartingPlay<'a> {
    media: &'a AddonMedia,
    lease_id: uuid::Uuid,
    relay: RelayId,
    grant: AddonGrant,
    finished: bool,
}

impl StartingPlay<'_> {
    /// The play is complete: mint the grant it is opened with.
    fn finish(mut self, media: MediaType) -> StartedPlay {
        self.finished = true;
        let grant = AddonGrant {
            media,
            ..self.grant
        };
        let token = self.media.tickets.mint(&self.relay, &grant);
        StartedPlay {
            path: format!("{MEDIA_PREFIX}{}?t={token}", self.relay.to_hex()),
            lease_id: self.lease_id,
            media,
        }
    }
}

impl Drop for StartingPlay<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.media.end(self.lease_id);
        }
    }
}

/// What `/streams/play` hands a TV for a relayed stream.
#[derive(Debug)]
pub(crate) struct StartedPlay {
    /// The media path and query, for the brain's own origin.
    pub(crate) path: String,
    /// What `/streams/release` takes to end the play.
    pub(crate) lease_id: uuid::Uuid,
    /// What the file is served as.
    pub(crate) media: MediaType,
}

/// Keep cancellation protection until the playhead has accepted the play.
/// The HTTP request can still go away after the grant has been minted.
pub(crate) struct PendingPlayback {
    media: Arc<AddonMedia>,
    lease: Option<uuid::Uuid>,
}

impl PendingPlayback {
    pub(crate) fn commit(mut self, playback_id: &str) {
        if let Some(lease) = self.lease.take() {
            self.media.name_playback(lease, playback_id);
        }
    }
}

impl Drop for PendingPlayback {
    fn drop(&mut self) {
        if let Some(lease) = self.lease {
            self.media.end(lease);
        }
    }
}

/// A request under a grant that opens its play's relay right now.
struct OpenPlay {
    relay: AddonRelay,
    media: MediaType,
    end: PlayEnd,
}

// ---------------------------------------------------------------------------
// What a file with no usable name is
// ---------------------------------------------------------------------------

/// What is known about a relayed file's first bytes.
enum Sniff {
    /// Being read now. Everyone who asks meanwhile waits for this answer.
    Flying(watch::Receiver<Option<Sniffed>>),
    /// Read: what the bytes said, which may be nothing the brain knows.
    Known(MediaType),
    /// It could not be read, on a relay that was still live. Not tried
    /// again before `until`.
    Failed { until: Instant },
}

/// What one look at a file came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sniffed {
    Known(MediaType),
    /// The bytes could not be read, and the relay goes on: the file is
    /// served as plain bytes.
    Inconclusive,
    /// The relay is over, and this is why.
    Ended(PlaybackError),
}

/// The brain's side of relayed addon streams: grants, the plays they were
/// given to, and what the files turned out to be.
pub(crate) struct AddonMedia {
    tickets: AddonMediaTickets,
    plays: Mutex<PlaySet>,
    sniffed: Mutex<HashMap<RelayId, Sniff>>,
    sniff_slots: tokio::sync::Semaphore,
    /// [`DOWNSTREAM_STALL`], in milliseconds. Only tests shorten it.
    stall_ms: AtomicU64,
}

impl AddonMedia {
    pub(crate) fn pending_playback(self: &Arc<Self>, play: &StartedPlay) -> PendingPlayback {
        PendingPlayback {
            media: self.clone(),
            lease: Some(play.lease_id),
        }
    }

    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            tickets: AddonMediaTickets::new()?,
            plays: Mutex::new(PlaySet::default()),
            sniffed: Mutex::new(HashMap::new()),
            sniff_slots: tokio::sync::Semaphore::new(SNIFF_SLOTS),
            stall_ms: AtomicU64::new(DOWNSTREAM_STALL.as_millis() as u64),
        })
    }

    fn plays(&self) -> std::sync::MutexGuard<'_, PlaySet> {
        self.plays.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn sniffed(&self) -> std::sync::MutexGuard<'_, HashMap<RelayId, Sniff>> {
        self.sniffed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start a play of `relay` for a press of play that has to be answered
    /// by `deadline`: `hold` is the hold that press took on the relay.
    ///
    /// The play enters the set first, with its hold, and only then is the
    /// file looked at, when its name does not say what it is. If that
    /// finds the relay over, or the caller goes away meanwhile, the play
    /// leaves the set again and the hold is given back.
    ///
    /// `Busy` when the set is full or the device has its share of it:
    /// nothing that is playing is ever evicted to make room.
    pub(crate) async fn play(
        self: &Arc<Self>,
        plugins: &PluginHost,
        relay: &AddonRelay,
        hold: RelayHold,
        by: PlayBy<'_>,
        deadline: Instant,
    ) -> Result<StartedPlay, PlaybackError> {
        self.play_with_lease(plugins, relay, hold, by, None, deadline)
            .await
    }

    pub(crate) async fn play_with_lease(
        self: &Arc<Self>,
        plugins: &PluginHost,
        relay: &AddonRelay,
        hold: RelayHold,
        by: PlayBy<'_>,
        lease_id: Option<uuid::Uuid>,
        deadline: Instant,
    ) -> Result<StartedPlay, PlaybackError> {
        let starting = self.begin(plugins, relay, hold, by, lease_id)?;
        let media = self.media_type(plugins, relay, deadline).await?;
        // Whatever the look said, a relay that ended while the play was
        // starting is not handed out: its URL would open nothing.
        if let Some(ended) = plugins.relay_ended(relay) {
            return Err(ended);
        }
        Ok(starting.finish(media))
    }

    /// Give a new play of `relay` its place in the set (rules 2 and 4 of
    /// [`PlaySet`]).
    fn begin(
        &self,
        plugins: &PluginHost,
        relay: &AddonRelay,
        hold: RelayHold,
        by: PlayBy<'_>,
        lease_id: Option<uuid::Uuid>,
    ) -> Result<StartingPlay<'_>, PlaybackError> {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| PlaybackError::Refused(Refusal::Failed))?;
        let lease_id = lease_id.unwrap_or_else(uuid::Uuid::new_v4);
        let now = self.tickets.now();
        let grant = AddonGrant {
            media: MediaType::Unknown,
            incarnation: relay.incarnation(),
            expires_at: now.saturating_add(GRANT_TTL.as_secs()),
            nonce,
        };
        let play = Play {
            relay: relay.clone(),
            hold,
            nonce,
            owner: by.owner.map(str::to_owned),
            device: by.device.to_owned(),
            playback_id: None,
            expires_at: grant.expires_at,
            ended: watch::Sender::new(false),
        };
        // Whatever leaves the set here is dropped once it is unlocked: a
        // hold is given back through the plugin host. That goes for the
        // new play too, when it is refused a place.
        let over;
        {
            let mut set = self.plays();
            over = set.prune(now, |relay| plugins.relay_is_live(relay));
            if set.plays.len() >= MAX_PLAYS || set.of_device(by.device) >= MAX_PLAYS_PER_DEVICE {
                return Err(PlaybackError::Busy);
            }
            set.insert(lease_id, play);
        }
        drop(over);
        Ok(StartingPlay {
            media: self,
            lease_id,
            relay: relay.id(),
            grant,
            finished: false,
        })
    }

    /// Take the play `lease_id` out of the set, whoever asks.
    pub(crate) fn end(&self, lease_id: uuid::Uuid) -> bool {
        let play = self.plays().remove(lease_id);
        play.is_some()
    }

    /// End the play `lease_id`, when `caller_owner` is who started it: its
    /// grant opens nothing from now on, its streams stop wherever they
    /// are, and its hold on the relay is given back. False when there is
    /// no such play of that caller's.
    pub(crate) fn release(&self, lease_id: uuid::Uuid, caller_owner: Option<&str>) -> bool {
        let play = {
            let mut set = self.plays();
            if set
                .plays
                .get(&lease_id)
                .is_none_or(|play| play.owner.as_deref() != caller_owner)
            {
                return false;
            }
            set.remove(lease_id)
        };
        play.is_some()
    }

    /// The playback the brain named the play `lease_id`: a report about
    /// that playback can end the play too ([`Self::release_playback`]).
    pub(crate) fn name_playback(&self, lease_id: uuid::Uuid, playback_id: &str) {
        if let Some(play) = self.plays().plays.get_mut(&lease_id) {
            play.playback_id = Some(playback_id.to_owned());
        }
    }

    /// End every play of `caller_owner`'s that was named `playback_id`, as
    /// [`Self::release`] ends one by its lease.
    pub(crate) fn release_playback(&self, playback_id: &str, caller_owner: Option<&str>) {
        let released: Vec<Play> = {
            let mut set = self.plays();
            let named: Vec<uuid::Uuid> = set
                .plays
                .iter()
                .filter(|(_, play)| {
                    play.playback_id.as_deref() == Some(playback_id)
                        && play.owner.as_deref() == caller_owner
                })
                .map(|(lease_id, _)| *lease_id)
                .collect();
            named
                .into_iter()
                .filter_map(|lease_id| set.remove(lease_id))
                .collect()
        };
        drop(released);
    }

    /// The play a request for the relay `id` under `query` belongs to, when
    /// its grant opens that relay right now (rule 1 of [`PlaySet`]).
    ///
    /// The grant's signature is checked first, from the request alone.
    /// Only a grant this brain signed for this relay gets as far as the
    /// set, and only then is anything asked about the relay.
    fn open(&self, plugins: &PluginHost, id: &RelayId, query: Option<&str>) -> Option<OpenPlay> {
        let grant = self.tickets.verify(id, query)?;
        let mut over = None;
        let open = {
            let mut set = self.plays();
            let lease_id = *set.by_grant.get(&grant.nonce)?;
            let play = set.plays.get(&lease_id)?;
            if play.relay.id() != *id
                || play.relay.incarnation() != grant.incarnation
                || play.expires_at != grant.expires_at
            {
                return None;
            }
            if plugins.relay_is_live(&play.relay) {
                let left = grant.expires_at.saturating_sub(self.tickets.now());
                Some(OpenPlay {
                    relay: play.relay.clone(),
                    media: grant.media,
                    end: PlayEnd {
                        ended: play.ended.subscribe(),
                        relay_stop: play.hold.stop(),
                        deadline: Instant::now() + Duration::from_secs(left),
                    },
                })
            } else {
                // Its relay is over: the play can open nothing any more.
                over = set.remove(lease_id);
                None
            }
        };
        drop(over);
        open
    }

    /// What `relay`'s file is: what its name's extension says, or else what
    /// its first bytes say. `Unknown` when neither tells, and when the
    /// bytes could not be read by `deadline` from a relay that goes on.
    /// An error when the look found the relay over: that play cannot start.
    ///
    /// The bytes come through the plugin host as a probe, from where the
    /// stream was resolved to and never through the addon's playback link.
    /// One look at a relay runs at a time and everyone who asks meanwhile
    /// shares its answer. What it read is remembered for as long as the
    /// relay is known, and that it read nothing for a minute.
    async fn media_type(
        self: &Arc<Self>,
        plugins: &PluginHost,
        relay: &AddonRelay,
        deadline: Instant,
    ) -> Result<MediaType, PlaybackError> {
        let named = relay
            .filename()
            .map_or(MediaType::Unknown, MediaType::of_filename);
        if named != MediaType::Unknown {
            return Ok(named);
        }
        let mut answer = {
            let mut sniffed = self.sniffed();
            let now = Instant::now();
            match sniffed.get(&relay.id()) {
                Some(Sniff::Known(media)) => return Ok(*media),
                Some(Sniff::Failed { until }) if now < *until => return Ok(MediaType::Unknown),
                // A look is running (its sender is alive and silent).
                Some(Sniff::Flying(answer))
                    if answer.borrow().is_none() && answer.has_changed().is_ok() =>
                {
                    answer.clone()
                }
                _ => {
                    // The resolve took nearly all the time this play has.
                    if deadline.saturating_duration_since(now) < MIN_SNIFF_WAIT {
                        return Ok(MediaType::Unknown);
                    }
                    if sniffed.len() >= MAX_SNIFFED {
                        let flying = |sniff: &Sniff| matches!(sniff, Sniff::Flying(_));
                        sniffed.retain(|id, sniff| {
                            flying(sniff) || plugins.lookup_relay(id).is_some()
                        });
                        if sniffed.len() >= MAX_SNIFFED {
                            sniffed.retain(|_, sniff| flying(sniff));
                        }
                    }
                    let (tx, answer) = watch::channel(None);
                    sniffed.insert(relay.id(), Sniff::Flying(answer.clone()));
                    // Detached: a play that gives up must not cancel what
                    // the others are waiting for.
                    tokio::spawn(self.clone().sniff(plugins.clone(), relay.clone(), tx));
                    answer
                }
            }
        };
        let waited = tokio::time::timeout_at(deadline, answer.wait_for(Option::is_some)).await;
        match waited
            .ok()
            .and_then(Result::ok)
            .and_then(|sniffed| *sniffed)
        {
            Some(Sniffed::Known(media)) => Ok(media),
            Some(Sniffed::Ended(error)) => Err(error),
            // This play is out of time, or the look told nothing, or it
            // was lost: the file is served as plain bytes.
            Some(Sniffed::Inconclusive) | None => Ok(MediaType::Unknown),
        }
    }

    /// What `relay`'s file is as far as is known right now, without
    /// looking: what its name's extension says, or else what a look at its
    /// first bytes found. `Unknown` when neither has told. Costs no
    /// request.
    pub(crate) fn known_type(&self, relay: &AddonRelay) -> MediaType {
        let named = relay
            .filename()
            .map_or(MediaType::Unknown, MediaType::of_filename);
        if named != MediaType::Unknown {
            return named;
        }
        match self.sniffed().get(&relay.id()) {
            Some(Sniff::Known(media)) => *media,
            _ => MediaType::Unknown,
        }
    }

    /// Remember what `head`, the first bytes of `relay`'s file, says it
    /// is. A reader that already has those bytes (the container probe of a
    /// Watch Here session) spares the next press of play its own look. A
    /// look that is running keeps its place: its waiters get its answer.
    pub(crate) fn note_head(&self, relay: &AddonRelay, head: &[u8]) {
        let mut sniffed = self.sniffed();
        let flying = matches!(
            sniffed.get(&relay.id()),
            Some(Sniff::Flying(answer)) if answer.borrow().is_none() && answer.has_changed().is_ok()
        );
        if !flying && (sniffed.len() < MAX_SNIFFED || sniffed.contains_key(&relay.id())) {
            sniffed.insert(relay.id(), Sniff::Known(MediaType::of_head(head)));
        }
    }

    /// One look at `relay`'s first bytes, for everyone waiting on `tx`.
    async fn sniff(
        self: Arc<Self>,
        plugins: PluginHost,
        relay: AddonRelay,
        tx: watch::Sender<Option<Sniffed>>,
    ) {
        let deadline = Instant::now() + SNIFF_WAIT;
        let sniffed = match self.read_head(&plugins, &relay, deadline).await {
            Some(head) => Sniffed::Known(MediaType::of_head(&head)),
            // Whatever went wrong with the read, a relay that is over is
            // the answer: a file that turned out to be another one, an
            // addon that was removed meanwhile.
            None => match plugins.relay_ended(&relay) {
                Some(ended) => Sniffed::Ended(ended),
                None => Sniffed::Inconclusive,
            },
        };
        // The memory first, then the waiters: a play that arrives in
        // between finds the answer here.
        {
            let mut memory = self.sniffed();
            match sniffed {
                Sniffed::Known(media) => memory.insert(relay.id(), Sniff::Known(media)),
                Sniffed::Inconclusive => memory.insert(
                    relay.id(),
                    Sniff::Failed {
                        until: Instant::now() + SNIFF_RETRY,
                    },
                ),
                Sniffed::Ended(_) => memory.remove(&relay.id()),
            };
        }
        let _ = tx.send(Some(sniffed));
    }

    /// The first few kilobytes of `relay`'s file, by `deadline`.
    async fn read_head(
        &self,
        plugins: &PluginHost,
        relay: &AddonRelay,
        deadline: Instant,
    ) -> Option<Vec<u8>> {
        let read = async {
            let _slot = self.sniff_slots.acquire().await.ok()?;
            let last = (relay.size().get() - 1).min(SNIFF_BYTES - 1);
            let span = relay.span(0, last)?;
            // A look at the file, not a viewer's range: it never asks the
            // playback link again, and its failure is nobody's failed start.
            let mut opened = plugins.probe_relay(relay, span, deadline).await.ok()?;
            let mut head = Vec::with_capacity(span.byte_count() as usize);
            // The body is exactly the span, or an error.
            while let Some(chunk) = opened.body.next().await {
                head.extend_from_slice(&chunk.ok()?);
            }
            Some(head)
        };
        tokio::time::timeout_at(deadline, read).await.ok().flatten()
    }

    fn downstream_stall(&self) -> Duration {
        Duration::from_millis(self.stall_ms.load(Ordering::Relaxed))
    }

    /// Test hooks: the grant clock, and how long a client may take nothing.
    /// Plays that the moved clock expires leave the set, as they do when
    /// a play is started after their time.
    pub(crate) fn advance_clock(&self, by: Duration) {
        self.tickets
            .clock_offset_secs
            .fetch_add(by.as_secs(), Ordering::Relaxed);
        let expired = self.plays().prune(self.tickets.now(), |_| true);
        drop(expired);
    }

    pub(crate) fn set_downstream_stall(&self, stall: Duration) {
        self.stall_ms
            .store(stall.as_millis() as u64, Ordering::Relaxed);
    }

    /// Answer a `GET` or `HEAD` for `path` under the grant in `query`.
    pub(crate) async fn serve(
        &self,
        plugins: &PluginHost,
        limits: &RelayLimits,
        shutdown: watch::Receiver<bool>,
        request: MediaRequest<'_>,
    ) -> Response {
        // Read from the raw path: an extractor's rejection would describe it.
        let Some(id) = request
            .path
            .strip_prefix(MEDIA_PREFIX)
            .and_then(RelayId::from_hex)
        else {
            return not_found();
        };
        let Some(play) = self.open(plugins, &id, request.query) else {
            return not_found();
        };
        let relay = &play.relay;
        // From here on the caller holds a grant. Nothing has been asked of
        // the addon yet, and nothing is for a `HEAD` or a range outside the
        // file: the size was pinned when the stream was resolved.
        let total = relay.size().get();
        let mime = play.media.mime();
        // A `HEAD` describes the whole file, whatever `Range` came with
        // it: a range is for a `GET`, and one that could not be served is
        // no reason to refuse to say how long the file is.
        if request.method == Method::HEAD {
            return head_response(mime, Some(total));
        }
        let asked = request_range(request.headers)
            .ok()
            .and_then(|range| Some((range, Span::normalize(range, total)?)));
        let Some((range, span)) = asked else {
            return unsatisfiable(Some(total));
        };
        let (first, last) = span.bounds();
        let Some(want) = relay.span(first, last) else {
            return unsatisfiable(Some(total));
        };
        let Some(permits) = limits.try_acquire_relay(relay) else {
            return sandbox_status(StatusCode::SERVICE_UNAVAILABLE);
        };
        let brain_stopping = shutdown.clone();
        let mut engine = Relay::for_play(
            permits,
            shutdown,
            play.end,
            RelayPolicy {
                pinned_size: Some(total),
                downstream_timeout: Some(self.downstream_stall()),
            },
        );
        // The only request made for this one: `GET`, a `Range` written here,
        // identity encoding and Velvet's own User-Agent, sent by the plugin
        // host to where the stream was resolved to. No header of the
        // client's is passed on. A range with no `Range` header opens the
        // whole file.
        let deadline = Instant::now() + HEAD_WAIT;
        let opening = plugins.open_relay(relay, want, deadline);
        let opened = match engine.until_cancelled(opening).await {
            // The brain is stopping, or the play is over: released,
            // expired, or without its relay. The second is a grant that
            // opens nothing, like any other.
            None if *brain_stopping.borrow() => {
                return sandbox_status(StatusCode::SERVICE_UNAVAILABLE);
            }
            None => return not_found(),
            Some(Ok(opened)) => opened,
            Some(Err(err)) => return open_failed(relay, err),
        };
        if opened.span != want || opened.total != total {
            return sandbox_status(StatusCode::BAD_GATEWAY);
        }
        // The plugin host ends the body itself when the relay is retired
        // or its addon changes, and the engine ends the stream when its
        // play does ([`PlayEnd`]).
        engine.respond(
            MediaHead {
                range,
                mime,
                span: Some(span),
                length: Some(span.len()),
            },
            opened.body,
            velvet_plugins::RelayBody::upstream_timed_out,
            || true,
            |_| {},
        )
    }
}

/// One request to the media route, as far as it matters.
pub(crate) struct MediaRequest<'a> {
    pub(crate) path: &'a str,
    pub(crate) query: Option<&'a str>,
    pub(crate) method: &'a Method,
    pub(crate) headers: &'a HeaderMap,
}

// ---------------------------------------------------------------------------
// The media route
// ---------------------------------------------------------------------------

/// `GET` and `HEAD /api/v1/addons/media/{relay_id}?t=<grant>`.
///
/// Mounted beside the adapter media routes: outside bearer auth (a player
/// cannot send one), CORS and compression, inside the trusted-host check
/// and the private-response headers.
pub(crate) fn media_routes() -> Router<Arc<BrainState>> {
    Router::new().route(
        "/api/v1/addons/media/{relay_id}",
        get(serve_media).head(serve_media),
    )
}

/// The path a request span shows for `path`, when it is a relayed stream's:
/// the relay's id is a capability and stays out of the log.
pub(crate) fn masked_path(path: &str) -> Option<&'static str> {
    path.starts_with(MEDIA_PREFIX)
        .then_some("/api/v1/addons/media/{relay}")
}

/// Every refusal that could tell a guesser anything is this one answer: an
/// id that is not one, a relay that is unknown, expired or retired, an
/// addon that is gone or changed, and a grant that is missing, forged,
/// expired, released, another relay's, or followed by anything else.
fn not_found() -> Response {
    sandbox_status(StatusCode::NOT_FOUND)
}

async fn serve_media(
    State(state): State<Arc<BrainState>>,
    uri: Uri,
    RawQuery(query): RawQuery,
    method: Method,
    headers: HeaderMap,
) -> Response {
    state
        .addon_media
        .serve(
            &state.plugins,
            // The one limiter for every relayed stream the brain serves,
            // adapters' and addons' alike.
            &state.adapters.relay_limits,
            state.watch.shutdown_rx(),
            MediaRequest {
                path: uri.path(),
                query: query.as_deref(),
                method: &method,
                headers: &headers,
            },
        )
        .await
}

/// Why a range did not open, as a status and nothing else. The reason goes
/// to the log by its fixed text, with the addon's id.
pub(crate) fn open_failed(relay: &AddonRelay, err: PlaybackError) -> Response {
    let err = err.for_remote();
    tracing::info!(addon = %relay.addon_id(), reason = %err, "addon relay range did not open");
    sandbox_status(match err {
        // The relay or its addon went while the request was on its way.
        PlaybackError::Expired | PlaybackError::AddonChanged => StatusCode::NOT_FOUND,
        PlaybackError::Busy => StatusCode::SERVICE_UNAVAILABLE,
        PlaybackError::Refused(Refusal::NotReady)
        | PlaybackError::Addon(AddonError::Timeout(_)) => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    })
}

#[cfg(test)]
mod tests;
