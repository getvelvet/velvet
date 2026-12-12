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

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use axum::routing::get;
use futures::StreamExt;
use ring::hmac;
use velvet_plugins::{AddonError, AddonRelay, PlaybackError, PluginHost, Refusal, RelayId};

use crate::BrainState;
use crate::local::stream::request_range;
use crate::preflight::model::Container;
use crate::relay::{
    MediaHead, Relay, RelayLimits, RelayPolicy, Span, allowlisted_video_mime, head_response,
    sandbox_status, unsatisfiable,
};

/// Where a relayed stream is served. The relay's id follows.
pub(crate) const MEDIA_PREFIX: &str = "/api/v1/addons/media/";
/// How long a grant opens its file: as long as the relay behind it lives
/// after a press of play.
const GRANT_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// The addon's server gets this long to answer a range with its head, a
/// refresh of the stream's link included. Android's player gives up at 30 s.
const HEAD_WAIT: Duration = Duration::from_secs(20);
/// A client that takes nothing for this long loses its stream, and with it
/// the slot and the upstream connection. A paused player comes back with a
/// `Range` request.
const DOWNSTREAM_STALL: Duration = Duration::from_secs(120);
/// How much of a file with no usable name is read to tell what it is, and
/// how long that may take, the wait for a probe slot included.
const SNIFF_BYTES: u64 = 4096;
const SNIFF_WAIT: Duration = Duration::from_secs(8);
/// Probes of this kind at once. They have their own small pool and take no
/// playback slot.
const SNIFF_SLOTS: usize = 2;
/// Plays remembered for `/streams/release`, and released grants remembered
/// until they would have expired anyway.
const MAX_PLAYS: usize = 1024;
const MAX_REVOKED_GRANTS: usize = 16_384;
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

    fn of_container(container: Container) -> Self {
        match container {
            Container::Mkv => Self::Matroska,
            Container::Mp4 => Self::Mp4,
            Container::Ts => Self::MpegTs,
            Container::Avi => Self::Avi,
            Container::Unknown => Self::Unknown,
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

// ---------------------------------------------------------------------------
// Grants
// ---------------------------------------------------------------------------

/// Signs and checks the grants that open a relayed stream.
///
/// A grant is for one relay: it signs the relay's id, its addon's id and
/// incarnation, an expiry and a nonce, under a key made at boot and a domain
/// of its own. It also carries the media type the play was promised. No URL
/// goes in, and no hash of one: a hash of the addon's secret URL would let
/// anyone holding a grant test guesses of it offline, which is why adapter
/// tickets are not reused here.
pub(crate) struct AddonMediaTickets {
    key: hmac::Key,
    started: Instant,
    /// Nonces of released grants, with their expiry.
    revoked: Mutex<HashMap<[u8; 16], u64>>,
    /// Seconds added to the clock. Only tests move it.
    clock_offset_secs: AtomicU64,
}

/// What a verified grant says.
#[derive(Clone, Copy)]
pub(crate) struct AddonGrant {
    pub(crate) media: MediaType,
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
            revoked: Mutex::new(HashMap::new()),
            clock_offset_secs: AtomicU64::new(0),
        })
    }

    fn now(&self) -> u64 {
        self.started.elapsed().as_secs() + self.clock_offset_secs.load(Ordering::Relaxed)
    }

    /// What is signed: the domain, then the addon and the relay the grant
    /// is for, each closed by a byte neither can contain, then the payload.
    fn mac_input(relay: &AddonRelay, payload: &[u8]) -> Vec<u8> {
        let (addon, id) = (relay.addon_id(), relay.id().to_hex());
        let mut msg = Vec::with_capacity(GRANT_DOMAIN.len() + addon.len() + id.len() + 2 + 34);
        msg.extend_from_slice(GRANT_DOMAIN);
        msg.extend_from_slice(addon.as_bytes());
        msg.push(0);
        msg.extend_from_slice(id.as_bytes());
        msg.push(0);
        msg.extend_from_slice(payload);
        msg
    }

    /// A grant for `relay`, as it goes in the URL, and what it says.
    fn mint(&self, relay: &AddonRelay, media: MediaType) -> Option<(String, AddonGrant)> {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).ok()?;
        let grant = AddonGrant {
            media,
            expires_at: self.now().saturating_add(GRANT_TTL.as_secs()),
            nonce,
        };
        let mut raw = [0u8; GRANT_BYTES];
        raw[0] = GRANT_VERSION;
        raw[1] = media.byte();
        raw[2..10].copy_from_slice(&relay.incarnation().to_be_bytes());
        raw[10..18].copy_from_slice(&grant.expires_at.to_be_bytes());
        raw[18..34].copy_from_slice(&nonce);
        let tag = hmac::sign(
            &self.key,
            &Self::mac_input(relay, &raw[..GRANT_PAYLOAD_LEN]),
        );
        raw[GRANT_PAYLOAD_LEN..].copy_from_slice(tag.as_ref());
        Some((hex::encode(raw), grant))
    }

    /// The grant in `query`, when it opens `relay` now. The query must be
    /// exactly one `t` parameter: nothing else rides along on a capability
    /// URL.
    fn verify(&self, relay: &AddonRelay, query: Option<&str>) -> Option<AddonGrant> {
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
            expires_at: u64::from_be_bytes(payload[10..18].try_into().ok()?),
            nonce: payload[18..34].try_into().ok()?,
        };
        let incarnation = u64::from_be_bytes(payload[2..10].try_into().ok()?);
        (incarnation == relay.incarnation()
            && grant.expires_at > self.now()
            && !self.is_revoked(&grant.nonce))
        .then_some(grant)
    }

    fn is_revoked(&self, nonce: &[u8; 16]) -> bool {
        self.revoked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(nonce)
    }

    /// End a grant this service minted, before its time.
    fn revoke(&self, grant: &AddonGrant) {
        let now = self.now();
        if grant.expires_at <= now {
            return;
        }
        let mut revoked = self.revoked.lock().unwrap_or_else(|e| e.into_inner());
        revoked.retain(|_, expires_at| *expires_at > now);
        if revoked.len() >= MAX_REVOKED_GRANTS
            && let Some(soonest) = revoked
                .iter()
                .min_by_key(|(_, expires_at)| **expires_at)
                .map(|(nonce, _)| *nonce)
        {
            revoked.remove(&soonest);
        }
        revoked.insert(grant.nonce, grant.expires_at);
    }
}

// ---------------------------------------------------------------------------
// Plays
// ---------------------------------------------------------------------------

/// One press of play that was answered with a relayed stream.
struct Play {
    relay: AddonRelay,
    grant: AddonGrant,
    /// Who may release it, as for a debrid lease: an enrolled caller's own
    /// id, or `None` on an open LAN.
    owner: Option<String>,
}

/// What `/streams/play` hands a TV for a relayed stream.
pub(crate) struct StartedPlay {
    /// The media path and query, for the brain's own origin.
    pub(crate) path: String,
    /// What `/streams/release` takes to end the play.
    pub(crate) lease_id: uuid::Uuid,
}

/// The brain's side of relayed addon streams: grants, the plays they were
/// given to, and what the files turned out to be.
pub(crate) struct AddonMedia {
    tickets: AddonMediaTickets,
    plays: Mutex<HashMap<uuid::Uuid, Play>>,
    sniffed: Mutex<HashMap<RelayId, MediaType>>,
    sniffs: tokio::sync::Semaphore,
    /// [`DOWNSTREAM_STALL`], in milliseconds. Only tests shorten it.
    stall_ms: AtomicU64,
}

impl AddonMedia {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            tickets: AddonMediaTickets::new()?,
            plays: Mutex::new(HashMap::new()),
            sniffed: Mutex::new(HashMap::new()),
            sniffs: tokio::sync::Semaphore::new(SNIFF_SLOTS),
            stall_ms: AtomicU64::new(DOWNSTREAM_STALL.as_millis() as u64),
        })
    }

    /// Record a play of `relay` and mint its grant. `None` only when the
    /// system has no randomness to give.
    pub(crate) fn start_play(
        &self,
        relay: &AddonRelay,
        media: MediaType,
        owner: Option<&str>,
    ) -> Option<StartedPlay> {
        let (token, grant) = self.tickets.mint(relay, media)?;
        let lease_id = uuid::Uuid::new_v4();
        let now = self.tickets.now();
        let mut plays = self.plays.lock().unwrap_or_else(|e| e.into_inner());
        plays.retain(|_, play| play.grant.expires_at > now);
        // Full: the play nearest its end can no longer be released early.
        // Its grant still ends with its relay, its addon or its six hours.
        if plays.len() >= MAX_PLAYS
            && let Some(oldest) = plays
                .iter()
                .min_by_key(|(_, play)| play.grant.expires_at)
                .map(|(id, _)| *id)
        {
            plays.remove(&oldest);
        }
        plays.insert(
            lease_id,
            Play {
                relay: relay.clone(),
                grant,
                owner: owner.map(str::to_owned),
            },
        );
        Some(StartedPlay {
            path: format!("{MEDIA_PREFIX}{}?t={token}", relay.id().to_hex()),
            lease_id,
        })
    }

    /// End the play `lease_id`, when `caller_owner` is who started it: its
    /// grant opens nothing from now on. Returns the relay behind it when no
    /// other play is still on that relay, for the caller to retire.
    pub(crate) fn release(
        &self,
        lease_id: uuid::Uuid,
        caller_owner: Option<&str>,
    ) -> Option<AddonRelay> {
        let mut plays = self.plays.lock().unwrap_or_else(|e| e.into_inner());
        if plays.get(&lease_id)?.owner.as_deref() != caller_owner {
            return None;
        }
        let play = plays.remove(&lease_id)?;
        self.tickets.revoke(&play.grant);
        let now = self.tickets.now();
        // Two screens that pressed play on one stream within minutes share
        // its relay: the first to stop must not take the other's file away.
        let shared = plays
            .values()
            .any(|other| other.relay.id() == play.relay.id() && other.grant.expires_at > now);
        (!shared).then_some(play.relay)
    }

    /// What `relay`'s file is: what its name's extension says, or else what
    /// its first bytes say. `Unknown` when neither tells.
    ///
    /// The bytes come through the plugin host like any range of the file,
    /// from where the stream was resolved to and never through the addon's
    /// playback link.
    pub(crate) async fn media_type(&self, plugins: &PluginHost, relay: &AddonRelay) -> MediaType {
        let named = relay
            .filename()
            .map_or(MediaType::Unknown, MediaType::of_filename);
        if named != MediaType::Unknown {
            return named;
        }
        let known = |sniffed: &HashMap<RelayId, MediaType>| sniffed.get(&relay.id()).copied();
        if let Some(media) = known(&self.sniffed.lock().unwrap_or_else(|e| e.into_inner())) {
            return media;
        }
        let deadline = tokio::time::Instant::now() + SNIFF_WAIT;
        let Some(head) = self.read_head(plugins, relay, deadline).await else {
            // Not remembered: the next play looks again.
            return MediaType::Unknown;
        };
        let media = MediaType::of_container(crate::preflight::sniff(&head));
        let mut sniffed = self.sniffed.lock().unwrap_or_else(|e| e.into_inner());
        if sniffed.len() >= MAX_SNIFFED {
            sniffed.retain(|id, _| plugins.lookup_relay(id).is_some());
            if sniffed.len() >= MAX_SNIFFED {
                sniffed.clear();
            }
        }
        sniffed.insert(relay.id(), media);
        media
    }

    /// The first few kilobytes of `relay`'s file, by `deadline`.
    async fn read_head(
        &self,
        plugins: &PluginHost,
        relay: &AddonRelay,
        deadline: tokio::time::Instant,
    ) -> Option<Vec<u8>> {
        let read = async {
            let _slot = self.sniffs.acquire().await.ok()?;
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

    /// Whether the play behind this grant was released while its stream
    /// was running.
    fn is_released(&self, grant: &AddonGrant) -> bool {
        self.tickets.is_revoked(&grant.nonce)
    }

    fn downstream_stall(&self) -> Duration {
        Duration::from_millis(self.stall_ms.load(Ordering::Relaxed))
    }

    /// Test hooks: the grant clock, and how long a client may take nothing.
    pub(crate) fn advance_clock(&self, by: Duration) {
        self.tickets
            .clock_offset_secs
            .fetch_add(by.as_secs(), Ordering::Relaxed);
    }

    pub(crate) fn set_downstream_stall(&self, stall: Duration) {
        self.stall_ms
            .store(stall.as_millis() as u64, Ordering::Relaxed);
    }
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
    // Read from the raw path: an extractor's rejection would describe it.
    let Some(id) = uri
        .path()
        .strip_prefix(MEDIA_PREFIX)
        .and_then(RelayId::from_hex)
    else {
        return not_found();
    };
    let Some(relay) = state.plugins.lookup_relay(&id) else {
        return not_found();
    };
    let media = &state.addon_media;
    let Some(grant) = media.tickets.verify(&relay, query.as_deref()) else {
        return not_found();
    };
    // From here on the caller holds a grant. Nothing has been asked of the
    // addon yet, and nothing is for a `HEAD` or a range outside the file:
    // the size was pinned when the stream was resolved.
    let total = relay.size().get();
    let asked = request_range(&headers)
        .ok()
        .and_then(|range| Some((range, Span::normalize(range, total)?)));
    let Some((range, span)) = asked else {
        return unsatisfiable(Some(total));
    };
    let mime = grant.media.mime();
    if method == Method::HEAD {
        return head_response(mime, Some(total));
    }
    let (first, last) = span.bounds();
    let Some(want) = relay.span(first, last) else {
        return unsatisfiable(Some(total));
    };
    let Some(permits) = relay_limits(&state).try_acquire_addon(relay.addon_id(), relay.id()) else {
        return sandbox_status(StatusCode::SERVICE_UNAVAILABLE);
    };
    let mut engine = Relay::until_shutdown(
        permits,
        state.watch.shutdown_rx(),
        RelayPolicy {
            pinned_size: Some(total),
            downstream_timeout: Some(media.downstream_stall()),
        },
    );
    // The only request made for this one: `GET`, a `Range` written here,
    // identity encoding and Velvet's own User-Agent, sent by the plugin
    // host to where the stream was resolved to. No header of the client's
    // is passed on. A range with no `Range` header opens the whole file.
    let deadline = tokio::time::Instant::now() + HEAD_WAIT;
    let opening = state.plugins.open_relay(&relay, want, deadline);
    let opened = match engine.until_cancelled(opening).await {
        None => return sandbox_status(StatusCode::SERVICE_UNAVAILABLE),
        Some(Ok(opened)) => opened,
        Some(Err(err)) => return open_failed(&relay, err),
    };
    if opened.span != want || opened.total != total {
        return sandbox_status(StatusCode::BAD_GATEWAY);
    }
    // The plugin host ends the body itself when the relay is retired or its
    // addon changes. A released play on a relay someone else still watches
    // ends here.
    let live = {
        let media = media.clone();
        move || !media.is_released(&grant)
    };
    engine.respond(
        MediaHead {
            range,
            mime,
            span: Some(span),
            length: Some(span.len()),
        },
        opened.body,
        live,
        |_| {},
    )
}

/// The one limiter for every relayed stream the brain serves, adapters'
/// and addons' alike.
fn relay_limits(state: &BrainState) -> &RelayLimits {
    &state.adapters.relay_limits
}

/// Why a range did not open, as a status and nothing else. The reason goes
/// to the log by its fixed text, with the addon's id.
fn open_failed(relay: &AddonRelay, err: PlaybackError) -> Response {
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
mod tests {
    use super::*;

    #[test]
    fn a_media_type_is_told_by_a_video_extension_and_names_one() {
        for (name, media) in [
            ("Film.2024.2160p.mkv", MediaType::Matroska),
            ("Film.MP4", MediaType::Mp4),
            ("film.m4v", MediaType::Mp4),
            ("clip.webm", MediaType::Webm),
            ("show.m2ts", MediaType::MpegTs),
            ("old.avi", MediaType::Avi),
            ("Film.2024.2160p.mkv · 22 GB", MediaType::Unknown),
            ("Film", MediaType::Unknown),
            ("page.html", MediaType::Unknown),
        ] {
            assert_eq!(MediaType::of_filename(name), media, "{name}");
        }
        for media in std::iter::once(MediaType::Unknown).chain(MediaType::KNOWN) {
            assert_eq!(MediaType::from_byte(media.byte()), Some(media));
        }
        assert_eq!(MediaType::from_byte(6), None);
        assert_eq!(MediaType::Unknown.mime(), "application/octet-stream");
        assert_eq!(MediaType::Matroska.mime(), "video/x-matroska");
        assert_eq!(MediaType::Mp4.mime(), "video/mp4");

        // A name that already says what the file is stays as it is.
        let name = |media: MediaType, listed| media.file_name(listed);
        assert_eq!(
            name(MediaType::Matroska, Some("Film.mkv")).as_deref(),
            Some("Film.mkv")
        );
        assert_eq!(
            name(MediaType::Mp4, Some("Film.mkv · 22 GB")).as_deref(),
            Some("Film.mkv · 22 GB.mp4")
        );
        assert_eq!(
            name(MediaType::Matroska, None).as_deref(),
            Some("video.mkv")
        );
        assert_eq!(
            name(MediaType::Mp4, Some("  ")).as_deref(),
            Some("video.mp4")
        );
        assert_eq!(
            name(MediaType::Unknown, Some("Film")).as_deref(),
            Some("Film")
        );
        assert_eq!(name(MediaType::Unknown, None), None);
    }

    #[test]
    fn a_span_inside_the_file_is_the_only_one_served() {
        use crate::watch::proxy::ByteRange;
        let bounds = |range| Span::normalize(range, 100).map(Span::bounds);
        assert_eq!(bounds(ByteRange::Full), Some((0, 99)));
        assert_eq!(bounds(ByteRange::From(40)), Some((40, 99)));
        assert_eq!(bounds(ByteRange::Span(10, 500)), Some((10, 99)));
        assert_eq!(bounds(ByteRange::Suffix(30)), Some((70, 99)));
        assert_eq!(bounds(ByteRange::Suffix(500)), Some((0, 99)));
        assert_eq!(bounds(ByteRange::From(100)), None);
        assert_eq!(bounds(ByteRange::Span(100, 200)), None);
    }
}
