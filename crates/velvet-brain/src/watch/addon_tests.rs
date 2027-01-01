//! Watch Here on a stream the brain relays from an addon
//! (`docs/AIOSTREAMS.md`, section 5): the container probe and the subtitle
//! reader over the plugin host, the session's hold on its relay, what stops
//! an open stream, and what `ffmpeg` is given.
//!
//! The addon is answered from memory and the clock is paused, so a test
//! decides the order things happen in and nothing here waits for anything:
//! a range can be left without an answer and a body stopped after its first
//! chunk. "At once" is checked as "no time passed". What the production
//! transport puts on the wire, and the routes themselves, are checked in
//! `tests/addon_relay_e2e.rs`.

use std::net::IpAddr;
use std::sync::atomic::AtomicUsize;

use axum::body::Bytes;
use axum::http::{StatusCode, header};
use futures::StreamExt;
use futures::future::BoxFuture;
use tokio::sync::Semaphore;
use velvet_plugins::{
    AddonPlayback, AddonRelay, AddonSecret, ByteStream, HttpTransport, OutboundRequest,
    OutboundResponse, PluginHost, RelayHold, SecretConfig, StreamError, StreamRequest,
    StreamResponse,
};
use velvet_proto::{ExternalIds, MediaKind};

use super::lanes::{DirectVia, Lane, LanePlan};
use super::proxy::{self, ByteRange};
use super::*;
use crate::addon_media::AddonMedia;
use crate::addon_source::{AddonSources, PROBE_BUDGET};
use crate::preflight::mkv::subblocks::RangeSource as _;
use crate::relay::RelayLimits;

const BASE: &str = "https://aio.example.com";
/// The addon's secret config segment, the playback link's account and the
/// resolved target's token: none may reach anything the brain shows.
const ADDON_SENTINEL: &str = "SENTINELaddonCONFIG0123456789abcdef";
const LINK_SENTINEL: &str = "SENTINELplaybackAUTH0123456789";
const TARGET_SENTINEL: &str = "SENTINELengineTOKEN0123456789";
/// What the engine sends at a time.
const CHUNK: u64 = 64 * 1024;
const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// An addon answered from memory
// ---------------------------------------------------------------------------

/// A self-serving addon that lists one stream per file. A playback link
/// redirects to the engine, and the engine serves the file's real bytes.
#[derive(Clone)]
struct Aio(Arc<AioState>);

struct AioState {
    files: Vec<(&'static str, Arc<Vec<u8>>)>,
    /// Paths of the playback links that were asked.
    links: Mutex<Vec<String>>,
    /// `(stream, first, last)` of every range that was asked.
    ranges: Mutex<Vec<(String, u64, u64)>>,
    /// This many of the next ranges get no answer until `heads` has a
    /// permit for them.
    park: Mutex<usize>,
    heads: Semaphore,
    /// Hold a body after the given number of chunks until the gate opens.
    bodies: Mutex<Option<(u64, Arc<Semaphore>)>>,
    /// Range bodies that are open right now.
    open_bodies: Arc<AtomicUsize>,
}

/// Counts an open body until it is dropped.
struct OpenBody(Arc<AtomicUsize>);

impl OpenBody {
    fn new(open: &Arc<AtomicUsize>) -> Self {
        open.fetch_add(1, Ordering::SeqCst);
        Self(open.clone())
    }
}

impl Drop for OpenBody {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Aio {
    fn new(files: Vec<(&'static str, Vec<u8>)>) -> Self {
        Self(Arc::new(AioState {
            files: files
                .into_iter()
                .map(|(name, bytes)| (name, Arc::new(bytes)))
                .collect(),
            links: Mutex::default(),
            ranges: Mutex::default(),
            park: Mutex::new(0),
            heads: Semaphore::new(0),
            bodies: Mutex::default(),
            open_bodies: Arc::default(),
        }))
    }

    fn secret(&self) -> AddonSecret {
        AddonSecret {
            url: format!("{BASE}/{ADDON_SENTINEL}/manifest.json"),
            ..Default::default()
        }
    }

    fn file(&self, name: &str) -> Arc<Vec<u8>> {
        let found = self.0.files.iter().find(|(known, _)| *known == name);
        found.expect("a listed stream").1.clone()
    }

    /// The next `count` ranges are held back, unanswered.
    fn park(&self, count: usize) {
        *self.0.park.lock().unwrap() += count;
    }

    /// Answer `count` of the ranges held back.
    fn unpark(&self, count: usize) {
        self.0.heads.add_permits(count);
    }

    fn hold_bodies_after(&self, chunks: u64) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        *self.0.bodies.lock().unwrap() = Some((chunks, gate.clone()));
        gate
    }

    fn free_bodies(&self) {
        *self.0.bodies.lock().unwrap() = None;
    }

    /// How many times the playback link of stream `name` was asked.
    fn asked(&self, name: &str) -> usize {
        let links = self.0.links.lock().unwrap();
        links
            .iter()
            .filter(|path| path.ends_with(&format!("/{name}")))
            .count()
    }

    /// The ranges asked of stream `name`, in order.
    fn ranges(&self, name: &str) -> Vec<(u64, u64)> {
        let ranges = self.0.ranges.lock().unwrap();
        ranges
            .iter()
            .filter(|(stream, ..)| stream == name)
            .map(|(_, first, last)| (*first, *last))
            .collect()
    }

    fn open_bodies(&self) -> usize {
        self.0.open_bodies.load(Ordering::SeqCst)
    }

    /// The answer to a buffered request.
    fn answer(&self, path: &str) -> OutboundResponse {
        let head = |status: u16, headers: &[(&str, String)]| OutboundResponse {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.clone()))
                .collect(),
            body: Vec::new(),
        };
        if let Some(imdb) = path
            .strip_prefix(&format!("/{ADDON_SENTINEL}/stream/movie/"))
            .and_then(|id| id.strip_suffix(".json"))
        {
            let streams: Vec<_> = self
                .0
                .files
                .iter()
                .map(|(name, bytes)| {
                    // `bare` has no file name at all: only its bytes say
                    // what it is.
                    let megabytes = bytes.len().div_ceil(1024 * 1024);
                    let listed = match *name {
                        "bare" => format!("Film bare 1080p\n💾 {megabytes} MB"),
                        name if name.starts_with("mkv") => {
                            format!("📄 Film.{name}.1080p.mkv\n💾 {megabytes} MB")
                        }
                        name => format!("📄 Film.{name}.1080p.mp4\n💾 {megabytes} MB"),
                    };
                    serde_json::json!({
                        "name": "[RD+] Memory AIO\n1080p",
                        "description": listed,
                        "url": format!("{BASE}/play/{LINK_SENTINEL}/{imdb}/{name}"),
                    })
                })
                .collect();
            return OutboundResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::json!({ "streams": streams })
                    .to_string()
                    .into_bytes(),
            };
        }
        if let Some(rest) = path.strip_prefix(&format!("/play/{LINK_SENTINEL}/")) {
            return head(
                302,
                &[("location", format!("/files/{TARGET_SENTINEL}/{rest}"))],
            );
        }
        if path.starts_with("/files/") {
            let name = path.rsplit('/').next().unwrap_or_default();
            let total = self.file(name).len();
            return head(
                206,
                &[
                    ("content-range", format!("bytes 0-0/{total}")),
                    ("content-type", "video/x-matroska".to_string()),
                ],
            );
        }
        head(404, &[])
    }
}

impl HttpTransport for Aio {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let path = req.url.path().to_string();
        if path.starts_with("/play/") {
            self.0.links.lock().unwrap().push(path.clone());
        }
        let this = self.clone();
        Box::pin(async move { Ok(this.answer(&path)) })
    }

    fn send_headers_no_redirect_with_peer(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<(OutboundResponse, Option<IpAddr>), String>> {
        let sent = self.send(req);
        Box::pin(async move { Ok((sent.await?, None)) })
    }

    fn open_stream(
        &self,
        req: StreamRequest,
    ) -> BoxFuture<'static, Result<StreamResponse, StreamError>> {
        let name = req.url.path().rsplit('/').next().unwrap_or("").to_string();
        let range = req
            .headers
            .iter()
            .find(|(header, _)| header == "range")
            .and_then(|(_, value)| value.strip_prefix("bytes="))
            .and_then(|value| value.split_once('-'))
            .and_then(|(first, last)| Some((first.parse().ok()?, last.parse().ok()?)));
        let Some((first, last)): Option<(u64, u64)> = range else {
            return Box::pin(async { Err(StreamError::Network) });
        };
        self.0
            .ranges
            .lock()
            .unwrap()
            .push((name.clone(), first, last));
        let parked = {
            let mut park = self.0.park.lock().unwrap();
            let parked = *park > 0;
            *park -= usize::from(parked);
            parked
        };
        let this = self.clone();
        Box::pin(async move {
            if parked {
                this.0.heads.acquire().await.unwrap().forget();
            }
            let file = this.file(&name);
            let total = file.len() as u64;
            let gate = this.0.bodies.lock().unwrap().clone();
            let open = OpenBody::new(&this.0.open_bodies);
            let chunks = futures::stream::unfold(
                (first, gate, open, file),
                move |(at, gate, open, file)| async move {
                    if at > last {
                        return None;
                    }
                    let gate = match gate {
                        Some((chunks, gate)) if at - first >= chunks * CHUNK => {
                            gate.acquire().await.unwrap().forget();
                            None
                        }
                        gate => gate,
                    };
                    let end = last.min(at + CHUNK - 1);
                    let chunk = Bytes::copy_from_slice(&file[at as usize..=end as usize]);
                    Some((Ok(chunk), (end + 1, gate, open, file)))
                },
            );
            Ok(StreamResponse {
                status: 206,
                headers: vec![
                    (
                        "content-range".to_string(),
                        format!("bytes {first}-{last}/{total}"),
                    ),
                    ("content-length".to_string(), (last - first + 1).to_string()),
                ],
                peer: None,
                body: ByteStream::new(chunks),
            })
        })
    }
}

// ---------------------------------------------------------------------------
// A brain's worth of it
// ---------------------------------------------------------------------------

struct Rig {
    aio: Aio,
    plugins: PluginHost,
    sources: Arc<AddonSources>,
    limits: Arc<RelayLimits>,
    watch: Arc<WatchService>,
    _dir: tempfile::TempDir,
}

/// A title nothing else in this process has listed.
fn fresh_title() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    format!("tt{:07}", 6_000_000 + NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Let every task that can run, run, without letting any time pass.
async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// `elapsed` is `want`, to the millisecond a timer is kept to.
fn took(elapsed: Duration, want: Duration) -> bool {
    elapsed >= want && elapsed <= want + Duration::from_millis(2)
}

fn far() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(3600)
}

fn mp4() -> Vec<u8> {
    crate::preflight::mp4::local_fixture()
}

/// Matroska with `Cues`: a video keyframe grid and subtitle tracks.
fn mkv() -> Vec<u8> {
    crate::preflight::cues::indexed_fixture()
}

impl Rig {
    /// The clock is paused from here on.
    async fn new(files: Vec<(&'static str, Vec<u8>)>) -> Self {
        let rig = Self::unpaused(files).await;
        tokio::time::pause();
        rig
    }

    async fn unpaused(files: Vec<(&'static str, Vec<u8>)>) -> Self {
        let aio = Aio::new(files);
        let dir = tempfile::tempdir().unwrap();
        let secrets = SecretConfig {
            addons: [("aio".to_string(), aio.secret())].into_iter().collect(),
            ..Default::default()
        };
        let plugins =
            PluginHost::load_from_dir_with_transport(dir.path(), secrets, Arc::new(aio.clone()))
                .await
                .unwrap();
        let limits = Arc::new(RelayLimits::new());
        let sources = Arc::new(AddonSources::new(
            plugins.clone(),
            limits.clone(),
            Arc::new(AddonMedia::new().unwrap()),
        ));
        let watch = Arc::new(WatchService::new(&dir.path().join("data")).unwrap());
        Self {
            aio,
            plugins,
            sources,
            limits,
            watch,
            _dir: dir,
        }
    }

    /// The ticketed stream id of stream `name` of `title`.
    async fn ticket(&self, title: &str, name: &str) -> String {
        let ids = ExternalIds {
            imdb: Some(title.to_string()),
            ..Default::default()
        };
        let streams = self
            .plugins
            .scrape_all(&ids, MediaKind::Movie, "Memory Film", None, None, None)
            .await;
        streams
            .iter()
            .find(|stream| {
                stream.raw_title.contains(&format!("Film.{name}."))
                    || stream.raw_title.contains(&format!("Film {name} "))
            })
            .unwrap_or_else(|| panic!("no stream {name} among {}", streams.len()))
            .id
            .clone()
    }

    /// Press play on `ticket`: its relay, and the hold the press took.
    async fn press(&self, ticket: &str) -> (AddonRelay, RelayHold) {
        match self.plugins.resolve_playback(ticket).await.unwrap() {
            AddonPlayback::Relay(relay, hold) => (relay, hold),
            AddonPlayback::Direct(_) => panic!("expected a relay"),
        }
    }

    /// Press play on stream `name` of `title`.
    async fn resolve(&self, title: &str, name: &str) -> (AddonRelay, RelayHold) {
        let ticket = self.ticket(title, name).await;
        self.press(&ticket).await
    }

    /// The source record of a Watch Here start on `relay`.
    fn source(&self, relay: &AddonRelay) -> SourceRecord {
        SourceRecord::from_origin(
            uuid::Uuid::new_v4().simple().to_string(),
            SourceOrigin::Addon {
                relay: relay.clone(),
                addons: self.sources.clone(),
            },
            relay.filename().map(str::to_owned),
            Some(relay.size().get()),
            None,
            None,
            (Some("movie:1".into()), None, None),
        )
    }

    /// A session that plays `source` straight from its file route.
    fn session(&self, source: SourceRecord, hold: RelayHold) -> Arc<Session> {
        self.session_on(
            source,
            hold,
            Lane::Direct {
                via: DirectVia::Brain,
            },
        )
    }

    fn session_on(&self, source: SourceRecord, hold: RelayHold, lane: Lane) -> Arc<Session> {
        self.watch
            .create_session(NewSession {
                source,
                plan: LanePlan {
                    lane,
                    handoff_reason: None,
                    truth: "Same print".into(),
                    print: String::new(),
                    mime: None,
                },
                keyframes_ms: None,
                cue_index: None,
                start_secs: 0.0,
                meta: SessionMeta {
                    title: "Memory Film".into(),
                    media_id: "movie:1".into(),
                    duration_secs: Some(90.0),
                    ..Default::default()
                },
                owner_principal: "remote:test".into(),
                playback_id: uuid::Uuid::new_v4().simple().to_string(),
                audio_channels: Some(2),
                debrid_lease: None,
                addon_hold: Some(hold),
            })
            .unwrap()
    }

    /// The session's file route, as the browser asks it.
    async fn file(&self, session: &Arc<Session>, range: ByteRange) -> axum::response::Response {
        proxy::relay(
            self.watch.relay_ctx_for(session),
            &session.source,
            range,
            false,
            session.source.content_type(),
            |_| {},
        )
        .await
    }
}

/// Read a body to its end: what arrived, and whether it ended cleanly.
async fn drain(response: axum::response::Response) -> (Vec<u8>, bool) {
    let mut body = response.into_body().into_data_stream();
    let mut got = Vec::new();
    while let Some(chunk) = body.next().await {
        match chunk {
            Ok(chunk) => got.extend_from_slice(&chunk),
            Err(_) => return (got, false),
        }
    }
    (got, true)
}

// ---------------------------------------------------------------------------
// Serving
// ---------------------------------------------------------------------------

/// A 206 with a silent body costs a start. The shared relay must report
/// its upstream idle timeout to the plugin host before it drops the body.
#[tokio::test]
async fn a_silent_first_range_on_watch_here_counts_once_against_the_title() {
    let rig = Rig::new(vec![("one", mp4()), ("two", mp4()), ("three", mp4())]).await;
    let title = fresh_title();
    let _gate = rig.aio.hold_bodies_after(0);
    for name in ["one", "two"] {
        let (relay, hold) = rig.resolve(&title, name).await;
        let session = rig.session(rig.source(&relay), hold);
        for _ in 0..2 {
            let response = rig.file(&session, ByteRange::Span(0, 99)).await;
            assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
            let started = tokio::time::Instant::now();
            assert_eq!(drain(response).await, (vec![], false));
            assert!(took(started.elapsed(), proxy::RELAY_IDLE));
        }
    }
    let ticket = rig.ticket(&title, "three").await;
    assert!(matches!(
        rig.plugins.resolve_playback(&ticket).await,
        Err(velvet_plugins::PlaybackError::RetryPaused)
    ));
    assert_eq!(rig.aio.asked("three"), 0);
    assert_eq!(rig.aio.open_bodies(), 0);
    rig.limits.assert_idle();
}

/// A session on a relayed stream serves its bytes from its own file route,
/// by every kind of range, with headers the brain wrote. Its wire
/// description names that route and nothing outside the brain, whatever
/// the lane was planned as. A `HEAD` and a range outside the file ask the
/// addon nothing.
#[tokio::test]
async fn a_session_serves_a_relayed_file_from_its_own_route_and_names_no_other() {
    let rig = Rig::new(vec![("mp4", mp4())]).await;
    let (relay, hold) = rig.resolve(&fresh_title(), "mp4").await;
    let file = rig.aio.file("mp4");
    let total = file.len() as u64;
    // Planned for the CDN, as a plan on a LAN is: an addon's stream still
    // comes through the session.
    let session = rig.session_on(
        rig.source(&relay),
        hold,
        Lane::Direct {
            via: DirectVia::Cdn,
        },
    );
    let wire = serde_json::to_string(&session.wire()).unwrap();
    let url = session.wire().url.expect("a direct lane has a URL");
    assert!(
        url.starts_with(&format!("/api/v1/watch/{}/file?c=", session.sid)),
        "{url}"
    );
    for outside in ["://", "aio.example.com", "SENTINEL", "/play/", "/files/"] {
        assert!(!wire.contains(outside), "{outside} in {wire}");
    }

    let asked = rig.aio.ranges("mp4").len();
    let last = total - 1;
    for (range, first, end) in [
        (ByteRange::Full, 0, last),
        (ByteRange::Span(1000, 4999), 1000, 4999),
        (ByteRange::From(last - 499), last - 499, last),
        (ByteRange::Suffix(300), last - 299, last),
        (ByteRange::Span(last - 9, last + 5000), last - 9, last),
    ] {
        let response = rig.file(&session, range).await;
        let status = response.status();
        assert_eq!(
            status,
            if range == ByteRange::Full {
                StatusCode::OK
            } else {
                StatusCode::PARTIAL_CONTENT
            },
            "{range:?}"
        );
        let headers = response.headers().clone();
        assert_eq!(headers[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(
            headers[header::CONTENT_LENGTH],
            (end - first + 1).to_string()
        );
        if range != ByteRange::Full {
            assert_eq!(
                headers[header::CONTENT_RANGE],
                format!("bytes {first}-{end}/{total}")
            );
        }
        let (got, clean) = drain(response).await;
        assert!(
            clean && got == file[first as usize..=end as usize],
            "{range:?}"
        );
    }
    assert_eq!(
        rig.aio.ranges("mp4").len(),
        asked + 5,
        "one request a range"
    );

    // Answered from the size pinned at resolve time.
    let before = rig.aio.ranges("mp4").len();
    let head = proxy::relay(
        rig.watch.relay_ctx_for(&session),
        &session.source,
        ByteRange::Full,
        true,
        session.source.content_type(),
        |_| {},
    )
    .await;
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()[header::CONTENT_LENGTH], total.to_string());
    let outside = rig.file(&session, ByteRange::From(total)).await;
    assert_eq!(outside.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        outside.headers()[header::CONTENT_RANGE],
        format!("bytes */{total}")
    );
    assert_eq!(rig.aio.ranges("mp4").len(), before);
    assert_eq!(rig.aio.asked("mp4"), 1, "the playback link was asked once");
    rig.limits.assert_idle();
}

// ---------------------------------------------------------------------------
// Probing
// ---------------------------------------------------------------------------

/// The container probe reads a relayed file through looks at it: sparse
/// ranges, a handful of them, never a refresh. What it finds is remembered
/// by relay, so every later asker reads nothing, and what the first bytes
/// said is what the file is served as when its name does not say.
#[tokio::test]
async fn a_probe_reads_the_container_in_a_few_ranges_and_is_remembered() {
    let rig = Rig::new(vec![("mp4", mp4()), ("bare", mp4()), ("mkv", mkv())]).await;
    let title = fresh_title();

    let (relay, _hold) = rig.resolve(&title, "mp4").await;
    let probed = rig.sources.probe(&relay, far()).await.expect("an MP4");
    assert_eq!(probed.facts.container, Container::Mp4);
    assert!(probed.facts.verified && probed.facts.vcodec.is_some());
    assert_eq!(probed.facts.audio_tracks.len(), 1);
    assert_eq!(probed.facts.size_bytes, Some(relay.size().get()));
    let ranges = rig.aio.ranges("mp4");
    // The head, then the `moov` box behind a megabyte of `mdat`.
    assert_eq!(ranges[0], (0, crate::preflight::HEAD_WINDOW - 1));
    assert!(
        (2..=4).contains(&ranges.len()),
        "a handful of ranges: {ranges:?}"
    );
    let read: u64 = ranges.iter().map(|(first, last)| last - first + 1).sum();
    assert!(read < relay.size().get(), "never the whole file: {read}");
    // Asked again, by anyone: nothing is read.
    let again = rig.sources.probe(&relay, far()).await.unwrap();
    assert!(Arc::ptr_eq(&probed, &again));
    assert_eq!(rig.aio.ranges("mp4"), ranges);
    assert_eq!(rig.aio.asked("mp4"), 1, "a probe never asks the link again");

    // Matroska: the tracks, and the cues that give Watch Here its grid.
    let (relay, _hold) = rig.resolve(&title, "mkv").await;
    let (one, two) = tokio::join!(
        rig.sources.probe(&relay, far()),
        rig.sources.probe(&relay, far())
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert!(Arc::ptr_eq(&one, &two), "two askers, one read");
    assert_eq!(one.facts.container, Container::Mkv);
    assert_eq!(one.keyframes_ms, Some(vec![0, 64_000]));
    assert_eq!(one.cue_index.as_ref().unwrap().tracks.len(), 2);
    let ranges = rig.aio.ranges("mkv");
    assert!(ranges.len() <= 8, "{ranges:?}");
    assert_eq!(
        ranges.iter().filter(|range| range.0 == 0).count(),
        1,
        "the head was read once for both"
    );

    // A file with no name is unknown until something has looked at it,
    // and is what its bytes say from then on: never Matroska by default.
    let (relay, _hold) = rig.resolve(&title, "bare").await;
    let source = rig.source(&relay);
    assert_eq!(rig.sources.container(&relay), Container::Unknown);
    assert_eq!(source.content_type(), "application/octet-stream");
    assert!(!source.is_matroska());
    rig.sources.probe(&relay, far()).await.unwrap();
    assert_eq!(rig.sources.container(&relay), Container::Mp4);
    assert_eq!(source.content_type(), "video/mp4");
    assert_eq!(source.demuxer(), "mov");
    assert_eq!(rig.sources.free_probe_slots(), 4);
}

/// A probe the addon does not answer gives up at its ten seconds, having
/// asked once. It is not repeated for a minute, however many ask, and a
/// caller with less time gets its answer at its own time. Nothing remembered
/// is used for a relay that is over.
#[tokio::test]
async fn a_probe_that_is_not_answered_gives_up_and_is_not_repeated_for_a_minute() {
    let rig = Rig::new(vec![("mp4", mp4())]).await;
    let (relay, hold) = rig.resolve(&fresh_title(), "mp4").await;
    rig.aio.park(64);
    let started = tokio::time::Instant::now();

    // A caller that has three seconds gets its answer in three.
    let hurried = rig.sources.probe(&relay, started + 3 * SECOND).await;
    assert!(hurried.is_none());
    assert!(
        took(started.elapsed(), 3 * SECOND),
        "{:?}",
        started.elapsed()
    );
    // One that would wait an hour gets it when the probe's time is up.
    assert!(rig.sources.probe(&relay, far()).await.is_none());
    assert!(
        took(started.elapsed(), PROBE_BUDGET),
        "ten seconds for an addon source: {:?}",
        started.elapsed()
    );
    assert_eq!(rig.aio.ranges("mp4").len(), 1, "one probe, one request");
    settle().await;
    assert_eq!(rig.aio.open_bodies(), 0);
    assert_eq!(rig.sources.free_probe_slots(), 4, "its slot is free again");

    // For a minute nothing more is asked, and the answer is immediate.
    tokio::time::advance(58 * SECOND).await;
    let before = tokio::time::Instant::now();
    assert!(rig.sources.probe(&relay, far()).await.is_none());
    assert_eq!(before.elapsed(), Duration::ZERO);
    assert_eq!(rig.aio.ranges("mp4").len(), 1);
    assert!(
        rig.plugins.relay_is_live(&relay),
        "a failed look ends nothing"
    );
    assert_eq!(rig.aio.asked("mp4"), 1, "and refreshes nothing");

    // After it, the file answers: the probe is tried again and succeeds.
    tokio::time::advance(3 * SECOND).await;
    rig.aio.unpark(64);
    *rig.aio.0.park.lock().unwrap() = 0;
    let probed = rig.sources.probe(&relay, far()).await.expect("read");
    assert_eq!(probed.facts.container, Container::Mp4);

    // The addon is removed: what was found is not handed out any more.
    rig.plugins.update_secrets(SecretConfig::default());
    assert!(rig.sources.probe(&relay, far()).await.is_none());
    drop(hold);
}

/// Looks at a file and viewers of it wait in different places. With every
/// probe slot taken by ranges the addon is not answering, a viewer's range
/// opens and plays, and no playback slot is in use by a probe. With every
/// playback slot of the file taken, a look still reads.
#[tokio::test]
async fn probes_take_no_playback_slot_and_viewers_take_no_probe_slot() {
    let rig = Rig::new(vec![("mkv", mkv())]).await;
    let (relay, hold) = rig.resolve(&fresh_title(), "mkv").await;
    let file = rig.aio.file("mkv");
    let session = rig.session(rig.source(&relay), hold);
    let asked = rig.aio.ranges("mkv").len();

    // Six subtitle-window ranges, none answered: four hold the pool's
    // slots, and two wait for one without asking the addon anything.
    rig.aio.park(4);
    let reader = Arc::new(rig.sources.ranges(&relay));
    let looks: Vec<_> = (0..6u64)
        .map(|n| {
            let reader = reader.clone();
            tokio::spawn(async move { reader.read_range(n * 1000, 100).await })
        })
        .collect();
    settle().await;
    assert_eq!(rig.sources.free_probe_slots(), 0);
    assert_eq!(rig.aio.ranges("mkv").len(), asked + 4);
    rig.limits.assert_idle();

    // A viewer is not behind them.
    let response = rig.file(&session, ByteRange::Span(0, 9_999)).await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let (got, clean) = drain(response).await;
    assert!(clean && got == file[..10_000]);
    assert_eq!(rig.sources.free_probe_slots(), 0, "still waiting");

    // The looks are answered: every one reads its bytes.
    rig.aio.unpark(4);
    for (n, look) in looks.into_iter().enumerate() {
        let at = n * 1000;
        assert_eq!(look.await.unwrap().unwrap(), file[at..at + 100]);
    }
    assert_eq!(rig.sources.free_probe_slots(), 4);

    // Four viewers' ranges of this file are open: the file's share of the
    // playback slots. A fifth is refused, and a look is not.
    let gate = rig.aio.hold_bodies_after(1);
    let mut open = Vec::new();
    for _ in 0..4 {
        let response = rig.file(&session, ByteRange::Span(0, 199_999)).await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        open.push(response);
    }
    let refused = rig.file(&session, ByteRange::Span(0, 99)).await;
    assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
    rig.aio.free_bodies();
    assert_eq!(reader.read_range(5000, 64).await.unwrap(), file[5000..5064]);
    gate.add_permits(4);
    for response in open {
        let (got, clean) = drain(response).await;
        assert!(clean && got.len() == 200_000);
    }
    settle().await;
    rig.limits.assert_idle();
    assert_eq!(rig.aio.asked("mkv"), 1);
}

// ---------------------------------------------------------------------------
// The session's hold, and what ends a stream
// ---------------------------------------------------------------------------

/// A relay nobody holds ends with its ten-minute reuse window. A Watch
/// Here session holds its relay for as long as it plays, so the relay is
/// there long after those ten minutes, and it ends when the session does.
/// A session that ends inside the window leaves the relay for the next
/// press, which then asks the addon nothing.
#[tokio::test]
async fn a_session_keeps_its_relay_past_ten_minutes_and_gives_it_back_when_it_ends() {
    let rig = Rig::new(vec![("mp4", mp4()), ("second", mp4())]).await;
    let title = fresh_title();
    let file = rig.aio.file("mp4");
    let (relay, hold) = rig.resolve(&title, "mp4").await;
    let session = rig.session(rig.source(&relay), hold);

    tokio::time::advance(45 * MINUTE).await;
    assert!(rig.plugins.relay_is_live(&relay), "the session holds it");
    assert!(rig.watch.upstream_allowed(&session.source).await);
    let response = rig.file(&session, ByteRange::Span(100, 299)).await;
    let (got, clean) = drain(response).await;
    assert!(clean && got == file[100..300]);
    // The reaper leaves a session whose relay is live alone.
    rig.watch.reap_once().await;
    assert!(rig.watch.session(&session.sid).is_some());

    // The session ends: its hold goes back, and past its ten minutes an
    // unheld relay is retired at once.
    assert!(rig.watch.end_session(&session.sid).await);
    assert!(!rig.plugins.relay_is_live(&relay));
    assert!(!rig.watch.upstream_allowed(&session.source).await);
    let gone = rig.file(&session, ByteRange::Span(0, 99)).await;
    assert_ne!(gone.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(rig.aio.asked("mp4"), 1, "nothing asked the addon again");

    // Ended inside the window: the relay stays for the next press.
    let ticket = rig.ticket(&title, "second").await;
    let (relay, hold) = rig.press(&ticket).await;
    let session = rig.session(rig.source(&relay), hold);
    tokio::time::advance(3 * MINUTE).await;
    rig.watch.end_session(&session.sid).await;
    assert!(rig.plugins.relay_is_live(&relay), "inside its ten minutes");
    let (again, hold) = rig.press(&ticket).await;
    assert_eq!(again.id(), relay.id());
    assert_eq!(rig.aio.asked("second"), 1, "pressed again: nothing asked");
    // Evicted or shut down, a session gives its hold back the same way.
    let session = rig.session(rig.source(&again), hold);
    tokio::time::advance(20 * MINUTE).await;
    assert!(rig.plugins.relay_is_live(&again));
    rig.watch.shutdown().await;
    assert!(rig.watch.session(&session.sid).is_none());
    assert!(!rig.plugins.relay_is_live(&again));
}

/// A stream that is open when its session ends, when its addon is removed
/// or when the brain shuts down stops there and then: no time passes, the
/// client gets fewer bytes than it was promised, the addon's connection is
/// let go and every slot is free. After the addon is removed the session
/// itself is swept, with its hold.
#[tokio::test]
async fn ending_the_session_removing_the_addon_or_shutting_down_stops_a_stream_at_once() {
    for ending in ["session", "addon", "shutdown"] {
        let rig = Rig::new(vec![("mp4", mp4())]).await;
        let (relay, hold) = rig.resolve(&fresh_title(), "mp4").await;
        let session = rig.session(rig.source(&relay), hold);
        let gate = rig.aio.hold_bodies_after(1);

        let response = rig.file(&session, ByteRange::Span(0, 499_999)).await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "500000");
        let mut body = response.into_body().into_data_stream();
        let first = body.next().await.unwrap().unwrap();
        assert_eq!(first.len() as u64, CHUNK);
        settle().await;
        assert_eq!(rig.aio.open_bodies(), 1, "{ending}: the addon is serving");

        let before = tokio::time::Instant::now();
        match ending {
            "session" => assert!(rig.watch.end_session(&session.sid).await),
            "addon" => rig.plugins.update_secrets(SecretConfig::default()),
            _ => rig.watch.cancel_relays(),
        }
        let mut arrived = first.len();
        while let Some(Ok(chunk)) = body.next().await {
            arrived += chunk.len();
        }
        assert!(arrived < 500_000, "{ending}: {arrived} of 500000 arrived");
        settle().await;
        assert_eq!(before.elapsed(), Duration::ZERO, "{ending}: at once");
        assert_eq!(rig.aio.open_bodies(), 0, "{ending}: upstream let go");
        rig.limits.assert_idle();
        drop(gate);

        // Nothing new opens, and the addon is not asked.
        let asked = rig.aio.ranges("mp4").len();
        let again = rig.file(&session, ByteRange::Span(0, 99)).await;
        assert!(!again.status().is_success(), "{ending}: {}", again.status());
        assert_eq!(rig.aio.ranges("mp4").len(), asked);

        match ending {
            "session" => assert!(rig.watch.session(&session.sid).is_none()),
            // Its relay is over: the sweep takes the session with it.
            "addon" => {
                assert!(!rig.plugins.relay_is_live(&relay));
                rig.watch.reap_once().await;
                assert!(rig.watch.session(&session.sid).is_none());
            }
            _ => {
                rig.watch.shutdown().await;
                assert!(rig.watch.session(&session.sid).is_none());
            }
        }
        // The next brain is built with the clock running.
        tokio::time::resume();
    }
}

/// A catch of a TV's play takes a hold of its own on the TV play's relay,
/// from the remembered source alone: the addon is asked nothing. The relay
/// then outlives the TV's play. A relay that has ended gives no hold, which
/// is what makes a commit on it stale.
#[tokio::test]
async fn a_catch_holds_the_tv_plays_relay_and_an_ended_relay_gives_no_hold() {
    let rig = Rig::new(vec![("mp4", mp4())]).await;
    let (relay, tv_hold) = rig.resolve(&fresh_title(), "mp4").await;
    let remembered = rig.source(&relay);
    let asked = (rig.aio.asked("mp4"), rig.aio.ranges("mp4").len());

    tokio::time::advance(30 * MINUTE).await;
    let SourceOrigin::Addon {
        relay: known,
        addons,
    } = remembered.origin()
    else {
        panic!("an addon source");
    };
    let catch_hold = addons.hold(known).expect("the TV's relay is live");
    let session = rig.session(remembered.clone(), catch_hold);
    assert_eq!((rig.aio.asked("mp4"), rig.aio.ranges("mp4").len()), asked);

    // The TV stops. The phone plays on, from the middle of the same file.
    drop(tv_hold);
    assert!(rig.plugins.relay_is_live(&relay));
    let file = rig.aio.file("mp4");
    let middle = file.len() as u64 / 2;
    let response = rig
        .file(&session, ByteRange::Span(middle, middle + 999))
        .await;
    let (got, clean) = drain(response).await;
    assert!(clean && got == file[middle as usize..middle as usize + 1000]);
    assert_eq!(rig.aio.asked("mp4"), 1);

    // The phone stops too: the relay is over, and a second catch is stale.
    rig.watch.end_session(&session.sid).await;
    assert!(!rig.plugins.relay_is_live(&relay));
    assert!(addons.hold(known).is_none());
    assert!(addons.ended(known).is_some());
    assert!(!rig.watch.upstream_allowed(&remembered).await);
}

// ---------------------------------------------------------------------------
// What `ffmpeg` is given
// ---------------------------------------------------------------------------

/// A remux of a relayed stream starts `ffmpeg` on the brain's loopback URL
/// and nothing else: no argument names the addon, its link or the file's
/// target. It gets 25 s a read and its first output 30 s, where every other
/// source keeps 10 s and 15 s. A relay that is over starts no child at all.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ffmpeg_reads_the_loopback_with_longer_waits_and_is_told_nothing_of_the_addon() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::unpaused(vec![("mkv", mkv())]).await;
    let (relay, hold) = rig.resolve(&fresh_title(), "mkv").await;
    let dir = rig._dir.path();
    let log = dir.join("spawns.log");
    let script = dir.join("ffmpeg");
    // Logs its arguments and writes an event playlist, then idles.
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nfor last; do :; done\nd=$(dirname \"$last\")\nprintf 'i' > \"$d/init.mp4\"\nprintf 's' > \"$d/0.m4s\"\nprintf '#EXTM3U\\n#EXT-X-VERSION:7\\n#EXT-X-TARGETDURATION:4\\n#EXT-X-PLAYLIST-TYPE:EVENT\\n#EXT-X-MAP:URI=\"init.mp4\"\\n#EXTINF:4.0,\\n0.m4s\\n' > \"$last\"\nexec sleep 30\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    rig.watch.set_ffmpeg_for_tests(Some(FfmpegInfo {
        path: script,
        version: "fake".into(),
        supports_readrate_initial_burst: true,
    }));

    let remux = Lane::Remux {
        video: lanes::VideoCopy {
            tag_hvc1: false,
            strip_dv: false,
        },
        audio: lanes::AudioPlan::Aac { night: false },
        playlist: PlaylistKind::Event,
    };
    let source = rig.source(&relay);
    let session = rig.session_on(source, hold, remux);
    assert_eq!(
        rig.watch.startup_deadline(&session),
        Duration::from_secs(30)
    );
    let plain = rig
        .watch
        .create_session(NewSession {
            source: SourceRecord::new(
                "pb-plain".into(),
                "http://127.0.0.1:9/m.mkv".into(),
                Vec::new(),
                Some("m.mkv".into()),
                None,
                None,
                None,
                (None, None, None),
            ),
            plan: session.plan(),
            keyframes_ms: None,
            cue_index: None,
            start_secs: 0.0,
            meta: SessionMeta::default(),
            owner_principal: "remote:test".into(),
            playback_id: "plain".into(),
            audio_channels: Some(2),
            debrid_lease: None,
            addon_hold: None,
        })
        .unwrap();
    assert_eq!(rig.watch.startup_deadline(&plain), Duration::from_secs(15));

    let (_, playlist) = rig.watch.event_playlist(&session).await.unwrap();
    assert!(playlist.contains("0.m4s"));
    rig.watch.event_playlist(&plain).await.unwrap();
    let spawns = std::fs::read_to_string(&log).unwrap();
    let mut lines = spawns.lines();
    let (addon_argv, plain_argv) = (lines.next().unwrap(), lines.next().unwrap());
    assert!(addon_argv.contains("-rw_timeout 25000000"), "{addon_argv}");
    assert!(plain_argv.contains("-rw_timeout 10000000"), "{plain_argv}");
    assert!(addon_argv.contains("-i http://127.0.0.1:"), "{addon_argv}");
    assert!(addon_argv.contains(&format!("/src/{}?k=", session.sid)));
    assert!(addon_argv.contains("-protocol_whitelist http,tcp"));
    // Both jobs write in their own working directory, even with a relative
    // data_dir. Neither output should repeat the generation's path.
    for argv in [addon_argv, plain_argv] {
        assert!(argv.ends_with("-hls_segment_filename ./%d.m4s ./index.m3u8"));
    }
    for named in [
        "SENTINEL",
        "aio.example.com",
        "/play/",
        "/files/",
        "https://",
        &relay.id().to_hex(),
    ] {
        assert!(!spawns.contains(named), "{named} in {spawns}");
    }

    // The loopback serves the relay's bytes to whoever holds the token in
    // that URL, and only to them.
    let url = addon_argv
        .split_whitespace()
        .find(|arg| arg.starts_with("http://127.0.0.1:"))
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let read = client
        .get(url)
        .header(header::RANGE, "bytes=0-4095")
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(read.bytes().await.unwrap()[..], rig.aio.file("mkv")[..4096]);
    let wrong = client
        .get(format!("{url}x"))
        .header(header::RANGE, "bytes=0-9")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::NOT_FOUND);
    assert_eq!(rig.aio.asked("mkv"), 1);

    // The addon goes: the open generation is not respawned on a relay that
    // is over, and no child is started to find that out.
    rig.plugins.update_secrets(SecretConfig::default());
    let spawned = std::fs::read_to_string(&log).unwrap().lines().count();
    rig.watch.reposition(&session, Some(30.0)).await;
    assert_eq!(
        rig.watch.event_playlist(&session).await.unwrap_err(),
        WatchError::Failed
    );
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().lines().count(),
        spawned
    );
    rig.watch.shutdown().await;
    rig.limits.assert_idle();
}

/// A source's debug output shows its relay's addon, size and kind, and
/// never the file name the addon chose for it.
#[tokio::test]
async fn a_relayed_source_prints_no_name_and_nothing_of_the_addons() {
    let rig = Rig::new(vec![("mp4", mp4())]).await;
    let (relay, hold) = rig.resolve(&fresh_title(), "mp4").await;
    let source = rig.source(&relay);
    let session = rig.session(source.clone(), hold);
    let shown = format!("{source:?} {session:?} {:?}", session.wire());
    for named in [
        "SENTINEL",
        "aio.example.com",
        "Film.mp4",
        "://",
        &relay.id().to_hex(),
    ] {
        assert!(!shown.contains(named), "{named} in {shown}");
    }
    assert!(source.http().is_none() && source.addon_relay().is_some());
}

// ---------------------------------------------------------------------------
// The automatic queue, when the viewer's languages rule a source out (#197)
// ---------------------------------------------------------------------------

/// What a scripted source does when it is opened.
#[derive(Clone)]
enum Opens {
    /// Relay this stream's file, as the plugin host does for a TorBox link.
    File(&'static str),
    /// The account's monthly allowance is gone.
    MonthlyLimit,
    /// Some other failure, of this one source.
    Broken,
    /// This long passes, and then it is `File`.
    After(Duration, &'static str),
}

/// A brain whose viewer wants full English subtitles. `plain` has none and
/// `subbed` has them, both behind the same addon.
struct Queue {
    aio: Aio,
    state: Arc<crate::BrainState>,
    title: String,
    opened: Arc<Mutex<Vec<String>>>,
    /// How long the last start took, without the test's own preparations.
    took: Mutex<Duration>,
    _dir: tempfile::TempDir,
}

impl Queue {
    async fn new() -> Self {
        let aio = Aio::new(vec![
            ("plain", mp4()),
            ("subbed", crate::preflight::mp4::subtitled_fixture()),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::BrainConfig {
            data_dir: dir.path().join("data"),
            plugins_dir: dir.path().join("plugins"),
            secrets_path: dir.path().join("no-config"),
            enable_mdns: Some(false),
            prewarm_artwork: false,
            update_check: false,
            ..Default::default()
        };
        let secrets = SecretConfig {
            addons: [("aio".to_string(), aio.secret())].into_iter().collect(),
            ..Default::default()
        };
        let state =
            crate::BrainState::new_with_plugin_transport(config, secrets, Arc::new(aio.clone()))
                .await
                .unwrap();
        let state = Arc::new(state);
        crate::household::apply_playback_prefs_patch(
            &state,
            velvet_proto::PlaybackPrefsPatch {
                subtitle_lang: Some("en".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
        Self {
            aio,
            state,
            title: fresh_title(),
            opened: Arc::default(),
            took: Mutex::default(),
            _dir: dir,
        }
    }

    /// The addon's own ticket for stream `name`.
    async fn ticket(&self, name: &str) -> String {
        let ids = ExternalIds {
            imdb: Some(self.title.clone()),
            ..Default::default()
        };
        let streams = self
            .state
            .plugins
            .scrape_all(&ids, MediaKind::Movie, "Memory Film", None, None, None)
            .await;
        let named =
            |s: &&velvet_proto::StreamCandidate| s.raw_title.contains(&format!("Film.{name}."));
        streams.iter().find(named).unwrap().id.clone()
    }

    /// Start with these sources in this order. One without `Opens` is a
    /// custom addon's ticket, and goes through the real resolve.
    async fn start(
        &self,
        ranking: Duration,
        sources: &[(&str, &str, Option<Opens>)],
    ) -> (StatusCode, serde_json::Value) {
        self.opened.lock().unwrap().clear();
        let parsed = velvet_proto::ParsedRelease {
            resolution: 1080,
            codec: "AVC".into(),
            hdr: "SDR".into(),
            audio: "AAC".into(),
            channels: "2.0".into(),
            ..Default::default()
        };
        let candidates: Vec<_> = sources
            .iter()
            .enumerate()
            .map(|(n, (id, provider, opens))| {
                serde_json::json!({
                    "id": id, "provider": "fixture", "cached": true, "score": 100 - n,
                    "debrid_provider": opens.as_ref().map(|_| provider),
                    "info_hash": opens.as_ref().map(|_| format!("{n:040x}")),
                    "raw_title": "Film.1080p.WEB-DL.H264.mp4", "size_bytes": 1_000_000,
                    "seeders": 1, "filename": null, "file_idx": null, "direct_url": null,
                    "parsed": &parsed,
                    "optical_badge": "unknown",
                })
            })
            .collect();
        let ranked = serde_json::from_value(serde_json::json!({
            "elapsed_ms": 1, "original_language": "en", "candidates": candidates,
        }))
        .unwrap();
        let mut script = HashMap::new();
        for (id, _, opens) in sources {
            if let Some(opens) = opens {
                let file = match opens {
                    Opens::File(name) | Opens::After(_, name) => Some(self.ticket(name).await),
                    Opens::MonthlyLimit | Opens::Broken => None,
                };
                script.insert(id.to_string(), (opens.clone(), file));
            }
        }
        let (state, opened) = (self.state.clone(), self.opened.clone());
        let open = move |c: &velvet_proto::StreamCandidate| {
            opened.lock().unwrap().push(c.id.clone());
            let (state, hash) = (state.clone(), c.info_hash.clone());
            let (opens, file) = script[&c.id].clone();
            let out: BoxFuture<'static, _> = Box::pin(async move {
                match opens {
                    Opens::File(_) => {}
                    Opens::After(wait, _) => tokio::time::sleep(wait).await,
                    Opens::MonthlyLimit => {
                        return Err(crate::http::torbox_monthly_limit().into());
                    }
                    Opens::Broken => {
                        return Err(
                            crate::http::api_error(StatusCode::BAD_GATEWAY, "broken").into()
                        );
                    }
                }
                let opened = state.plugins.resolve_playback(&file.unwrap()).await;
                let Ok(AddonPlayback::Relay(relay, hold)) = opened else {
                    panic!("expected a relay");
                };
                // As `http::resolve_candidate_for_watch` returns TorBox.
                Ok(crate::http::WatchResolvedSource {
                    admission: Default::default(),
                    source: crate::playhead::ResolvedSource {
                        filename: relay.filename().map(str::to_owned),
                        size_bytes: Some(relay.size().get()),
                        origin: SourceOrigin::Addon {
                            relay,
                            addons: state.addon_sources.clone(),
                        },
                        info_hash: hash,
                        file_key: Some(-1),
                    },
                    reservation: None,
                    addon_hold: Some(hold),
                })
            });
            out
        };
        let script = routes::Script {
            ranked,
            ranking,
            open: Box::new(open),
        };
        let started = tokio::time::Instant::now();
        let answer = routes::scripted_start(&self.state, script).await;
        *self.took.lock().unwrap() = started.elapsed();
        answer
    }

    fn opened(&self) -> Vec<String> {
        self.opened.lock().unwrap().clone()
    }

    /// The file the session plays.
    fn played(&self, body: &serde_json::Value) -> String {
        let id = body["playback_id"].as_str().expect("a session");
        let source = self.state.watch.session_source_by_playback_id(id).unwrap();
        source.filename.unwrap()
    }
}

const SOON: Duration = Duration::ZERO;
const TORBOX: &str = "torbox";

/// The report itself: TorBox files are relayed too, and the first without
/// English subtitles ended the queue.
#[tokio::test]
async fn a_refused_torbox_copy_makes_way_for_the_next_one() {
    let q = Queue::new().await;
    let plain = || Some(Opens::File("plain"));
    let (status, body) = q
        .start(
            SOON,
            &[
                ("tb1", TORBOX, plain()),
                ("tb2", TORBOX, Some(Opens::File("subbed"))),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(q.played(&body), "Film.subbed.1080p.mp4");
    assert_eq!(q.opened(), ["tb1", "tb2"]);

    // None has them: each ready copy is looked at, past the usual three.
    let ids = ["a", "b", "c", "d", "e"];
    let sources: Vec<_> = ids.iter().map(|id| (*id, TORBOX, plain())).collect();
    let (status, body) = q.start(SOON, &sources).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "No source has English subtitles.");
    assert_eq!(q.opened(), ids);
}

/// A custom addon's ticket can cost an indexer download. A refusal never
/// leads to another one, from any addon, but free sources go on.
#[tokio::test]
async fn a_refusal_never_opens_another_ticket() {
    let q = Queue::new().await;
    let (first, second) = (q.ticket("plain").await, q.ticket("subbed").await);
    let other = second.replacen("aio", "other", 1);
    assert_eq!(
        PluginHost::playback_stream_addon(&other),
        Some("other"),
        "a ticket of another addon"
    );
    let subbed = || Some(Opens::File("subbed"));
    let plain = || Some(Opens::File("plain"));

    let tickets = [
        (first.as_str(), "", None),
        (second.as_str(), "", None),
        (other.as_str(), "", None),
    ];
    let (status, body) = q.start(SOON, &tickets).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body["error"], "None of the sources checked has English subtitles.",
        "two were never opened"
    );
    assert_eq!((q.aio.asked("plain"), q.aio.asked("subbed")), (1, 0));

    // The same, with a copy on the viewer's own account behind them.
    let mut sources = tickets.to_vec();
    sources.push(("tb", TORBOX, subbed()));
    let before = q.aio.asked("plain");
    let (status, body) = q.start(SOON, &sources).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(q.played(&body), "Film.subbed.1080p.mp4");
    assert_eq!(q.opened(), ["tb"]);
    assert!(q.aio.asked("plain") <= before + 1);

    // A ticket behind the shortlist only comes up because others were
    // refused, so it stays shut even as the first of the tap.
    let sources = [
        ("a", TORBOX, plain()),
        ("b", TORBOX, plain()),
        ("c", TORBOX, plain()),
        (other.as_str(), "", None),
    ];
    let (status, body) = q.start(SOON, &sources).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body["error"],
        "None of the sources checked has English subtitles."
    );

    // One that was in the shortlist anyway is still the tap's one ticket.
    let sources = [("a", TORBOX, plain()), (second.as_str(), "", None)];
    let (status, body) = q.start(SOON, &sources).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(q.played(&body), "Film.subbed.1080p.mp4");
}

/// Web Remote gives up at 45 seconds. Ranking, the refused source and its
/// replacements share one deadline well inside that.
#[tokio::test]
async fn replacements_share_the_taps_deadline() {
    let q = Queue::new().await;
    // Looks for a real program, which a paused clock would not wait for.
    q.state.watch.ffmpeg().await;
    tokio::time::pause();
    for (ranking, hang) in [(1, 3600), (19, 3600), (1, 33)] {
        let (status, body) = q
            .start(
                ranking * SECOND,
                &[
                    ("tb1", TORBOX, Some(Opens::After(SECOND, "plain"))),
                    ("tb2", TORBOX, Some(Opens::After(hang * SECOND, "subbed"))),
                    ("tb3", TORBOX, Some(Opens::File("subbed"))),
                ],
            )
            .await;
        let took = *q.took.lock().unwrap();
        assert!(
            took <= 36 * SECOND,
            "ranking {ranking}, hang {hang}: {took:?} {:?} {body}",
            q.opened()
        );
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(
            body["error"],
            "None of the sources checked has English subtitles."
        );
        assert_eq!(q.opened(), ["tb1", "tb2"]);
    }
    // Ranking and the refused source took all of it: nothing more is opened.
    let sources = [
        ("tb1", TORBOX, Some(Opens::After(15 * SECOND, "plain"))),
        ("tb2", TORBOX, Some(Opens::File("subbed"))),
    ];
    let (status, _) = q.start(20 * SECOND, &sources).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(q.opened(), ["tb1"]);
}

/// What the viewer has to act on isn't hidden behind a refusal, or behind a
/// lesser failure after it.
#[tokio::test]
async fn a_failure_to_open_is_reported_ahead_of_a_refusal() {
    let q = Queue::new().await;
    let sources = [
        ("tb1", TORBOX, Some(Opens::File("plain"))),
        ("tb2", TORBOX, Some(Opens::MonthlyLimit)),
        ("tb3", TORBOX, Some(Opens::File("subbed"))),
        ("rd1", "realdebrid", Some(Opens::Broken)),
    ];
    let (status, body) = q.start(SOON, &sources).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["code"], "TORBOX_MONTHLY_LIMIT", "{body}");
    assert_eq!(q.opened(), ["tb1", "tb2", "rd1"], "TorBox is out");

    let (status, body) = q
        .start(SOON, &[sources[0].clone(), sources[3].clone()])
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"], "broken");
}

/// A provider that is out, however many copies it lists, doesn't use up the
/// places of those behind it.
#[tokio::test]
async fn excluded_sources_do_not_hide_a_playable_one_behind_them() {
    let q = Queue::new().await;
    let ids: Vec<_> = (0..20).map(|n| format!("tb{n}")).collect();
    let mut sources: Vec<_> = ids
        .iter()
        .map(|id| (id.as_str(), TORBOX, Some(Opens::MonthlyLimit)))
        .collect();
    sources.push(("rd", "realdebrid", Some(Opens::File("subbed"))));
    let (status, body) = q.start(SOON, &sources).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(q.opened(), ["tb0", "rd"]);
}
