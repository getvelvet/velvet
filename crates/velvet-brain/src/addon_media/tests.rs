//! Plays of relayed addon streams: the set of them, their grants, the look
//! at a file with no usable name, and the media route.
//!
//! The addon is answered from memory and the clock is paused, so a test
//! decides the order things happen in and nothing here waits for anything.
//! An answer can be held back and let go: a range that gets no head, a body
//! that stops after its first chunk, a playback link that does not answer.
//! "At once" is checked as "no time passed". What the production transport
//! puts on the wire is checked in `tests/addon_relay_e2e.rs`, over real
//! sockets.

use std::net::IpAddr;
use std::sync::atomic::AtomicUsize;

use axum::body::Bytes;
use futures::future::BoxFuture;
use tokio::sync::Semaphore;
use velvet_plugins::{
    AddonPlayback, AddonSecret, ByteStream, HttpTransport, OutboundRequest, OutboundResponse,
    SecretConfig, StreamError, StreamRequest, StreamResponse,
};
use velvet_proto::{ExternalIds, MediaKind};

use super::*;

const BASE: &str = "https://aio.example.com";
const SECRET: &str = "SENTINELaddonCONFIG0123456789abcdef";
const FILM_BYTES: u64 = 4 * 1024 * 1024;
/// What the engine sends at a time.
const CHUNK: u64 = 64 * 1024;
const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// An addon answered from memory
// ---------------------------------------------------------------------------

/// How the engine answers a range.
#[derive(Clone, Copy, PartialEq)]
enum Engine {
    /// The bytes asked for.
    Film,
    Status(u16),
    /// The right span of a file of another size.
    OtherTotal,
}

/// A self-serving addon. For every title it lists the streams in `names`.
/// A playback link redirects to the engine, and the engine serves the film
/// in chunks.
#[derive(Clone)]
struct Aio(Arc<AioState>);

struct AioState {
    names: Vec<&'static str>,
    /// Paths of the playback links that were asked.
    links: Mutex<Vec<String>>,
    /// `(stream, first, last)` of every range that was asked.
    ranges: Mutex<Vec<(String, u64, u64)>>,
    engine: Mutex<Engine>,
    /// This many of the next ranges get no answer until `heads` has a
    /// permit for them.
    park: Mutex<usize>,
    heads: Semaphore,
    /// When set, a body stops after its first chunk until the gate has a
    /// permit.
    bodies: Mutex<Option<Arc<Semaphore>>>,
    /// When set, a playback link gets no answer until the gate has one.
    link_gate: Mutex<Option<Arc<Semaphore>>>,
    /// Range bodies that are open right now.
    open_bodies: Arc<AtomicUsize>,
}

/// Byte `at` of stream `name`. `bare` starts the way Matroska does, and
/// `junk` the way nothing does.
fn film_byte(name: &str, at: u64) -> u8 {
    match (name, at) {
        ("bare", 0..4) => [0x1A, 0x45, 0xDF, 0xA3][at as usize],
        _ => (at.wrapping_mul(2_654_435_761) >> 11) as u8 ^ name.len() as u8,
    }
}

fn film(name: &str, first: u64, last: u64) -> Vec<u8> {
    (first..=last).map(|at| film_byte(name, at)).collect()
}

/// How a stream is listed. `bare` and `junk` have no file name at all.
fn listed(name: &str) -> String {
    match name {
        "bare" | "junk" => format!("Film {name} 2160p\n💾 4 MB"),
        _ => format!("📄 Film.{name}.mkv\n💾 4 MB"),
    }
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
    fn new(names: &[&'static str]) -> Self {
        Self(Arc::new(AioState {
            names: names.to_vec(),
            links: Mutex::default(),
            ranges: Mutex::default(),
            engine: Mutex::new(Engine::Film),
            park: Mutex::new(0),
            heads: Semaphore::new(0),
            bodies: Mutex::default(),
            link_gate: Mutex::default(),
            open_bodies: Arc::default(),
        }))
    }

    fn secret(&self) -> AddonSecret {
        AddonSecret {
            url: format!("{BASE}/{SECRET}/manifest.json"),
            ..Default::default()
        }
    }

    fn engine(&self, answer: Engine) {
        *self.0.engine.lock().unwrap() = answer;
    }

    /// The next `count` ranges are held back, unanswered.
    fn park(&self, count: usize) {
        *self.0.park.lock().unwrap() += count;
    }

    /// Answer `count` of the ranges held back.
    fn unpark(&self, count: usize) {
        self.0.heads.add_permits(count);
    }

    /// From now on a body stops after its first chunk, until the returned
    /// gate gets a permit.
    fn hold_bodies(&self) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        *self.0.bodies.lock().unwrap() = Some(gate.clone());
        gate
    }

    fn free_bodies(&self) {
        *self.0.bodies.lock().unwrap() = None;
    }

    /// From now on a playback link gets no answer until the returned gate
    /// gets a permit.
    fn hold_links(&self) -> Arc<Semaphore> {
        let gate = Arc::new(Semaphore::new(0));
        *self.0.link_gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    fn free_links(&self) {
        *self.0.link_gate.lock().unwrap() = None;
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
            .strip_prefix(&format!("/{SECRET}/stream/movie/"))
            .and_then(|id| id.strip_suffix(".json"))
        {
            let streams: Vec<_> = self
                .0
                .names
                .iter()
                .map(|name| {
                    serde_json::json!({
                        "name": "[RD+] Memory AIO\n2160p",
                        "description": listed(name),
                        "url": format!("{BASE}/play/{imdb}/{name}"),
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
        if let Some(rest) = path.strip_prefix("/play/") {
            return head(302, &[("location", format!("/files/{rest}"))]);
        }
        if path.starts_with("/files/") {
            return head(
                206,
                &[
                    ("content-range", format!("bytes 0-0/{FILM_BYTES}")),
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
        let gate = if path.starts_with("/play/") {
            self.0.links.lock().unwrap().push(path.clone());
            self.0.link_gate.lock().unwrap().clone()
        } else {
            None
        };
        let this = self.clone();
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.acquire().await.unwrap().forget();
            }
            Ok(this.answer(&path))
        })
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
            let answer = *this.0.engine.lock().unwrap();
            let total = match answer {
                Engine::Status(status) => {
                    return Ok(StreamResponse {
                        status,
                        headers: Vec::new(),
                        peer: None,
                        body: ByteStream::empty(),
                    });
                }
                Engine::Film => FILM_BYTES,
                Engine::OtherTotal => FILM_BYTES + 4096,
            };
            let gate = this.0.bodies.lock().unwrap().clone();
            let open = OpenBody::new(&this.0.open_bodies);
            let chunks = futures::stream::unfold(
                (first, gate, open, name),
                move |(at, gate, open, name)| async move {
                    if at > last {
                        return None;
                    }
                    // Held back once, after the first chunk: the rest
                    // follows freely.
                    let gate = match gate {
                        Some(gate) if at != first => {
                            gate.acquire().await.unwrap().forget();
                            None
                        }
                        gate => gate,
                    };
                    let end = last.min(at + CHUNK - 1);
                    let chunk = Bytes::from(film(&name, at, end));
                    Some((Ok(chunk), (end + 1, gate, open, name)))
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

struct Fixture {
    aio: Aio,
    plugins: PluginHost,
    media: Arc<AddonMedia>,
    limits: RelayLimits,
    shutdown: watch::Sender<bool>,
    _dir: tempfile::TempDir,
}

/// A title nothing else in this process has listed.
fn fresh_title() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    format!("tt{:07}", 7_000_000 + NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Let every task that can run, run, without letting any time pass.
async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// A TV on an open LAN.
fn tv(device: &str) -> PlayBy<'_> {
    PlayBy {
        owner: None,
        device,
    }
}

impl Fixture {
    /// The clock is paused from here on.
    async fn new(names: &[&'static str]) -> Self {
        let aio = Aio::new(names);
        let dir = tempfile::tempdir().unwrap();
        let secrets = SecretConfig {
            addons: [("aio".to_string(), aio.secret())].into_iter().collect(),
            ..Default::default()
        };
        let plugins =
            PluginHost::load_from_dir_with_transport(dir.path(), secrets, Arc::new(aio.clone()))
                .await
                .unwrap();
        tokio::time::pause();
        Self {
            aio,
            plugins,
            media: Arc::new(AddonMedia::new().unwrap()),
            limits: RelayLimits::new(),
            shutdown: watch::Sender::new(false),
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
            .find(|stream| stream.raw_title.contains(name))
            .unwrap_or_else(|| panic!("no stream {name}: {streams:#?}"))
            .id
            .clone()
    }

    /// Press play, as `/streams/play` does it.
    async fn press(&self, ticket: &str, by: PlayBy<'_>) -> Result<StartedPlay, PlaybackError> {
        press(&self.plugins, &self.media, ticket, by).await
    }

    async fn request(&self, play: &StartedPlay, method: Method, range: Option<&str>) -> Response {
        let (path, query) = play.path.split_once('?').unwrap();
        let mut headers = HeaderMap::new();
        if let Some(range) = range {
            headers.insert(axum::http::header::RANGE, range.parse().unwrap());
        }
        self.media
            .serve(
                &self.plugins,
                &self.limits,
                self.shutdown.subscribe(),
                MediaRequest {
                    path,
                    query: Some(query),
                    method: &method,
                    headers: &headers,
                },
            )
            .await
    }

    async fn get(&self, play: &StartedPlay, range: &str) -> Response {
        self.request(play, Method::GET, Some(range)).await
    }

    /// Whether the play's grant still opens its file.
    async fn opens(&self, play: &StartedPlay) -> bool {
        let status = self.request(play, Method::HEAD, None).await.status();
        assert!(
            status == StatusCode::OK || status == StatusCode::NOT_FOUND,
            "{status}"
        );
        status == StatusCode::OK
    }

    fn plays(&self) -> usize {
        let set = self.media.plays();
        assert_eq!(set.plays.len(), set.by_grant.len());
        set.plays.len()
    }
}

/// Press play: resolve the ticket, then start the play with the hold the
/// press took, all inside the play's one deadline.
async fn press(
    plugins: &PluginHost,
    media: &Arc<AddonMedia>,
    ticket: &str,
    by: PlayBy<'_>,
) -> Result<StartedPlay, PlaybackError> {
    let deadline = Instant::now() + PLAY_DEADLINE;
    match plugins.resolve_playback(ticket).await? {
        AddonPlayback::Relay(relay, hold) => media.play(plugins, &relay, hold, by, deadline).await,
        AddonPlayback::Direct(file) => panic!("expected a relay, got {file:?}"),
    }
}

/// A press of play in a task of its own, as device `tv`.
fn spawn_press(
    fixture: &Fixture,
    ticket: &str,
) -> tokio::task::JoinHandle<Result<StartedPlay, PlaybackError>> {
    let (plugins, media, ticket) = (
        fixture.plugins.clone(),
        fixture.media.clone(),
        ticket.to_string(),
    );
    tokio::spawn(async move { press(&plugins, &media, &ticket, tv("tv")).await })
}

/// The relay id in a play's URL.
fn relay_of(play: &StartedPlay) -> RelayId {
    let id = play.path.strip_prefix(MEDIA_PREFIX).unwrap();
    RelayId::from_hex(id.split_once('?').unwrap().0).unwrap()
}

type BodyStream = futures::stream::BoxStream<'static, Result<Bytes, axum::Error>>;

/// A response's body, to be read a chunk at a time.
fn body_of(response: Response) -> BodyStream {
    Box::pin(response.into_body().into_data_stream())
}

/// Read a body to its end. `Err` with how much arrived when it broke off.
async fn drain(mut body: BodyStream) -> Result<usize, usize> {
    let mut read = 0;
    loop {
        match body.next().await {
            Some(Ok(chunk)) => read += chunk.len(),
            Some(Err(_)) => return Err(read),
            None => return Ok(read),
        }
    }
}

// ---------------------------------------------------------------------------
// What a file is served as
// ---------------------------------------------------------------------------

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

/// An EBML header with these elements in it.
fn ebml(elements: &[(&[u8], &[u8])]) -> Vec<u8> {
    let body: Vec<u8> = elements
        .iter()
        .flat_map(|(id, value)| {
            let mut element = id.to_vec();
            element.push(0x80 | value.len() as u8);
            element.extend_from_slice(value);
            element
        })
        .collect();
    let mut head = vec![0x1A, 0x45, 0xDF, 0xA3, 0x80 | body.len() as u8];
    head.extend(body);
    // What follows the header: a segment of unknown size.
    head.extend([
        0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    head
}

const EBML_VERSION: &[u8] = &[0x42, 0x86];
const DOC_TYPE: &[u8] = &[0x42, 0x82];
const DOC_TYPE_VERSION: &[u8] = &[0x42, 0x87];

/// WebM and Matroska begin with the same four bytes. The `DocType` in the
/// header says which it is, wherever in the header it comes. (Every EBML
/// file used to be called Matroska, and a WebM was served to a TV under a
/// type and a name it does not play it from.)
#[test]
fn a_webm_file_is_told_from_matroska_by_its_doctype() {
    let webm = ebml(&[
        (EBML_VERSION, &[1]),
        (DOC_TYPE, b"webm"),
        (DOC_TYPE_VERSION, &[4]),
    ]);
    assert_eq!(ebml_doc_type(&webm), Some(&b"webm"[..]));
    assert_eq!(MediaType::of_head(&webm), MediaType::Webm);
    assert_eq!(MediaType::Webm.mime(), "video/webm");
    assert_eq!(
        MediaType::Webm.file_name(None).as_deref(),
        Some("video.webm")
    );

    let matroska = ebml(&[(DOC_TYPE, b"matroska"), (EBML_VERSION, &[1])]);
    assert_eq!(ebml_doc_type(&matroska), Some(&b"matroska"[..]));
    assert_eq!(MediaType::of_head(&matroska), MediaType::Matroska);
    // Padded with a NUL, as a writer may leave it.
    let padded = ebml(&[(DOC_TYPE, b"webm\0")]);
    assert_eq!(MediaType::of_head(&padded), MediaType::Webm);
    // No `DocType` at all means Matroska, and so does one that is neither.
    assert_eq!(
        MediaType::of_head(&ebml(&[(EBML_VERSION, &[1])])),
        MediaType::Matroska
    );
    assert_eq!(
        MediaType::of_head(&ebml(&[(DOC_TYPE, b"WEBM")])),
        MediaType::Matroska
    );
    assert_eq!(
        MediaType::of_head(&ebml(&[(DOC_TYPE, b"webmx")])),
        MediaType::Matroska
    );

    // The header's size and an element's may be written in more bytes
    // than they need.
    let mut wide = vec![0x1A, 0x45, 0xDF, 0xA3, 0x40, 0x0A];
    wide.extend([0x42, 0x82, 0x10, 0x00, 0x00, 0x04]);
    wide.extend(b"webm");
    assert_eq!(MediaType::of_head(&wide), MediaType::Webm);

    // Other containers are told as before.
    assert_eq!(MediaType::of_head(b"\0\0\0\x20ftypisom"), MediaType::Mp4);
    assert_eq!(MediaType::of_head(b"RIFF\0\0\0\0AVI LIST"), MediaType::Avi);
    assert_eq!(
        MediaType::of_head(b"not a video at all"),
        MediaType::Unknown
    );
    assert_eq!(MediaType::of_head(b""), MediaType::Unknown);
}

/// A header that does not add up is read no further than it adds up, and
/// never past the bytes in hand. What began like EBML is still served as
/// Matroska: only a `DocType` that can be read makes it anything else.
#[test]
fn a_malformed_ebml_header_is_matroska_and_is_never_read_past_its_end() {
    const MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];
    let with = |rest: &[u8]| [&MAGIC[..], rest].concat();
    let webm_inside = [0x42, 0x82, 0x84, b'w', b'e', b'b', b'm'];
    for (what, head) in [
        ("nothing after the magic", with(&[])),
        ("a size that is no number", with(&[0x00])),
        ("a size cut short", with(&[0x40])),
        ("an empty header", with(&[0x80])),
        // The header is two bytes long: the `DocType` after it is not
        // the header's.
        (
            "a DocType past the header's end",
            with(&[&[0x82, 0xEC, 0x80][..], &webm_inside].concat()),
        ),
        (
            "a DocType longer than the header",
            with(&[0x84, 0x42, 0x82, 0x88, b'w']),
        ),
        (
            "a DocType longer than the bytes in hand",
            with(&[0xA0, 0x42, 0x82, 0x9F, b'w', b'e']),
        ),
        ("an element size cut short", with(&[0x83, 0x42, 0x82, 0x40])),
        ("an element id cut short", with(&[0x81, 0x42])),
        (
            "an element id of five bytes",
            with(&[0x88, 0x08, 0x42, 0x82, 0x84, b'w', b'e', b'b', b'm']),
        ),
        (
            "an element of unknown size",
            with(&[0x89, 0x42, 0x86, 0xFF, 0x42, 0x82, 0x84, b'w', b'e']),
        ),
        (
            "a size of eight bytes of ones",
            with(&[
                0x8A, 0x42, 0x82, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
            ]),
        ),
        ("a DocType of forty bytes", {
            let mut head = with(&[0xAB, 0x42, 0x82, 0xA8]);
            head.extend([b'w'; 40]);
            head
        }),
    ] {
        assert_eq!(ebml_doc_type(&head), None, "{what}");
        assert_eq!(MediaType::of_head(&head), MediaType::Matroska, "{what}");
    }
    // Every prefix of a good header is safe to read too.
    let webm = ebml(&[(EBML_VERSION, &[1]), (DOC_TYPE, b"webm")]);
    for cut in 0..webm.len() {
        let _ = MediaType::of_head(&webm[..cut]);
    }
    // And every one-byte corruption of it.
    for at in 4..webm.len() {
        for byte in [0x00, 0x01, 0x7F, 0x80, 0xFF] {
            let mut bent = webm.clone();
            bent[at] = byte;
            let media = MediaType::of_head(&bent);
            assert!(matches!(media, MediaType::Webm | MediaType::Matroska));
        }
    }
}

// ---------------------------------------------------------------------------
// Grants
// ---------------------------------------------------------------------------

fn relay_id(byte: u8) -> RelayId {
    RelayId::from_hex(&format!("{byte:02x}").repeat(16)).unwrap()
}

/// A grant is one spelling of bytes this brain signed for one relay. Change
/// any part of it, the relay it is shown for, or the brain it is shown to,
/// and it is no grant at all. All of that is decided from the request
/// alone: no relay and no play is looked up to check a signature.
#[test]
fn every_byte_of_a_grant_is_signed_and_only_by_the_brain_that_minted_it() {
    let tickets = AddonMediaTickets::new().unwrap();
    let relay = relay_id(0xa1);
    let grant = AddonGrant {
        media: MediaType::Matroska,
        incarnation: 7,
        expires_at: tickets.now() + 600,
        nonce: [0x5c; 16],
    };
    let token = tickets.mint(&relay, &grant);
    assert_eq!(token.len(), GRANT_BYTES * 2);
    let query = |token: &str| format!("t={token}");
    assert_eq!(tickets.verify(&relay, Some(&query(&token))), Some(grant));

    // Each field, set to another value that is valid by itself: another
    // version, another type, another incarnation, a later expiry, another
    // play's nonce. And the tag.
    let with = |at: usize, digits: &str| {
        let mut forged = token.clone();
        forged.replace_range(at..at + digits.len(), digits);
        assert_ne!(forged, token);
        forged
    };
    let later = hex::encode((grant.expires_at + 3600).to_be_bytes());
    // The key is random, so the tag is too: no fixed byte is sure to differ.
    let tag_at = GRANT_PAYLOAD_LEN * 2;
    let tag_byte = u8::from_str_radix(&token[tag_at..tag_at + 2], 16).unwrap();
    let other_tag = format!("{:02x}", tag_byte ^ 0xff);
    for (what, forged) in [
        ("the version", with(0, "02")),
        ("the version, to none", with(0, "00")),
        ("the type", with(2, "02")),
        ("the type, to unknown", with(2, "00")),
        ("the incarnation", with(4, "0000000000000008")),
        ("the expiry", with(20, &later)),
        ("the nonce", with(36, "5d")),
        ("the tag", with(tag_at, &other_tag)),
    ] {
        assert_eq!(
            tickets.verify(&relay, Some(&query(&forged))),
            None,
            "{what}"
        );
    }
    // Every single digit matters, wherever it is.
    for at in 0..token.len() {
        let digit = if &token[at..=at] == "0" { "1" } else { "0" };
        let forged = with(at, digit);
        assert_eq!(tickets.verify(&relay, Some(&query(&forged))), None, "{at}");
    }

    // Another relay, another spelling, anything beside it.
    assert_eq!(tickets.verify(&relay_id(0xa2), Some(&query(&token))), None);
    for query in [
        None,
        Some(String::new()),
        Some("t=".to_string()),
        Some(token.clone()),
        Some(format!("t={}", token.to_uppercase())),
        Some(format!("t={}", &token[2..])),
        Some(format!("t={token}00")),
        Some(format!("t={token}&x=1")),
        Some(format!("x=1&t={token}")),
        Some(format!("t={token}&t={token}")),
        Some(format!("token={token}")),
    ] {
        assert_eq!(tickets.verify(&relay, query.as_deref()), None, "{query:?}");
    }

    // Two brains do not accept each other's grants, for the same relay,
    // incarnation and nonce.
    let other = AddonMediaTickets::new().unwrap();
    let theirs = other.mint(&relay, &grant);
    assert_ne!(theirs, token);
    assert_eq!(tickets.verify(&relay, Some(&query(&theirs))), None);
    assert_eq!(other.verify(&relay, Some(&query(&token))), None);
    assert_eq!(other.verify(&relay, Some(&query(&theirs))), Some(grant));

    // Its time is part of it.
    tickets.clock_offset_secs.store(600, Ordering::Relaxed);
    assert_eq!(tickets.verify(&relay, Some(&query(&token))), None);
}

// ---------------------------------------------------------------------------
// The set of plays
// ---------------------------------------------------------------------------

/// Two screens on one relay. The second pressed play in the relay's last
/// moments of reuse, and is still looking at the file when those end and
/// the first screen stops. The second's press took its hold on the relay
/// before the look began, so the relay stays, and the URL it is answered
/// with opens. (The first to stop used to retire the relay under a screen
/// that had not finished starting, which then got a URL that opened
/// nothing.)
#[tokio::test]
async fn a_screen_that_stops_cannot_take_the_relay_from_one_that_is_still_starting() {
    let fixture = Fixture::new(&["bare"]).await;
    let ticket = fixture.ticket(&fresh_title(), "bare").await;
    let first = fixture.press(&ticket, tv("first")).await.unwrap();
    assert_eq!(first.media, MediaType::Matroska);
    assert_eq!(fixture.aio.ranges("bare"), [(0, 4095)]);

    // What the look found is forgotten, so the second screen looks again,
    // and its look gets no answer for now.
    fixture.media.sniffed().clear();
    fixture.aio.park(1);
    tokio::time::advance(10 * MINUTE - SECOND).await;
    let second = spawn_press(&fixture, &ticket);
    settle().await;
    assert!(!second.is_finished(), "still looking at the file");
    assert_eq!(fixture.aio.ranges("bare").len(), 2);
    assert_eq!(fixture.plays(), 2, "in the set before the look is over");

    // The ten minutes end, and the first screen stops.
    tokio::time::advance(2 * SECOND).await;
    assert!(fixture.media.release(first.lease_id, None));
    assert!(!fixture.opens(&first).await);
    settle().await;
    assert!(!second.is_finished());

    // The second screen's look comes back: its play is complete, and its
    // URL opens the file.
    fixture.aio.unpark(1);
    let second = second.await.unwrap().unwrap();
    assert_eq!(relay_of(&second), relay_of(&first), "the same relay");
    assert_eq!(fixture.aio.asked("bare"), 1, "the addon was asked once");
    let response = fixture.get(&second, "bytes=0-99").await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(drain(body_of(response)).await, Ok(100));

    // When it stops too, nobody holds the relay and its ten minutes are
    // over: the next press asks the addon.
    assert!(fixture.media.release(second.lease_id, None));
    let third = fixture.press(&ticket, tv("third")).await.unwrap();
    assert_ne!(relay_of(&third), relay_of(&first));
    assert_eq!(fixture.aio.asked("bare"), 2);
}

/// The set is bounded, and nothing that is playing makes room. One device
/// gets its share and is refused past it, with the busy answer and nothing
/// kept. A full set refuses everyone. Every play that was there keeps
/// working, and a play that ends makes room for one. (A full set used to
/// drop its oldest play silently: its release then did nothing, and its
/// grant went on opening the file.)
#[tokio::test]
async fn a_full_set_refuses_a_new_play_and_every_play_in_it_keeps_working() {
    let fixture = Fixture::new(&["film"]).await;
    let ticket = fixture.ticket(&fresh_title(), "film").await;
    let devices: Vec<String> = (0..MAX_PLAYS / MAX_PLAYS_PER_DEVICE)
        .map(|n| format!("tv:{n}"))
        .collect();

    // One device takes its share, and is refused one more.
    let mut plays = Vec::new();
    for _ in 0..MAX_PLAYS_PER_DEVICE {
        plays.push(fixture.press(&ticket, tv(&devices[0])).await.unwrap());
    }
    assert_eq!(
        fixture.press(&ticket, tv(&devices[0])).await.unwrap_err(),
        PlaybackError::Busy
    );
    assert_eq!(fixture.plays(), MAX_PLAYS_PER_DEVICE);
    // The others fill the set.
    for device in &devices[1..] {
        for _ in 0..MAX_PLAYS_PER_DEVICE {
            plays.push(fixture.press(&ticket, tv(device)).await.unwrap());
        }
    }
    assert_eq!(fixture.plays(), MAX_PLAYS);
    for device in ["tv:new", devices[3].as_str()] {
        assert_eq!(
            fixture.press(&ticket, tv(device)).await.unwrap_err(),
            PlaybackError::Busy,
            "{device}"
        );
    }
    assert_eq!(fixture.plays(), MAX_PLAYS, "nothing was evicted");
    assert_eq!(fixture.aio.asked("film"), 1, "and the addon asked nothing");

    // Every grant still opens its file: the oldest, the newest, and the
    // rest.
    for play in &plays {
        assert!(fixture.opens(play).await);
    }
    // The oldest can still be released, and that is what makes room.
    let oldest = plays.remove(0);
    assert!(fixture.media.release(oldest.lease_id, None));
    assert!(!fixture.opens(&oldest).await);
    let fits = fixture.press(&ticket, tv("tv:new")).await.unwrap();
    assert!(fixture.opens(&fits).await);
    assert_eq!(
        fixture.press(&ticket, tv("tv:new")).await.unwrap_err(),
        PlaybackError::Busy
    );

    // The plays that were refused kept no hold on the relay: once every
    // play has ended and the ten minutes are over, it is gone.
    for play in plays.iter().chain([&fits]) {
        assert!(fixture.media.release(play.lease_id, None));
    }
    assert_eq!(fixture.plays(), 0);
    tokio::time::advance(10 * MINUTE).await;
    assert!(fixture.plugins.lookup_relay(&relay_of(&fits)).is_none());
}

/// A released grant stays dead for as long as its relay lives, however
/// many plays are released after it: what a grant opens is read from the
/// set of plays, not from a list of released grants that could run over.
/// (The list held 16,384, and after that many releases a released grant
/// opened the file again while another viewer kept the relay alive.)
#[tokio::test]
async fn a_released_grant_stays_dead_however_many_releases_follow() {
    let fixture = Fixture::new(&["film"]).await;
    let ticket = fixture.ticket(&fresh_title(), "film").await;
    let watching = fixture.press(&ticket, tv("living-room")).await.unwrap();
    let released = fixture.press(&ticket, tv("bedroom")).await.unwrap();
    assert!(fixture.media.release(released.lease_id, None));
    assert!(!fixture.opens(&released).await);

    for _ in 0..16_500 {
        let play = fixture.press(&ticket, tv("bedroom")).await.unwrap();
        assert!(fixture.media.release(play.lease_id, None));
    }
    assert_eq!(fixture.aio.asked("film"), 1, "none of it asked the addon");
    assert!(!fixture.opens(&released).await, "still released");
    assert_eq!(
        fixture.get(&released, "bytes=0-99").await.status(),
        StatusCode::NOT_FOUND
    );
    assert!(fixture.opens(&watching).await, "the other viewer plays on");
    assert_eq!(fixture.plays(), 1);
}

/// Only who started a play may end it, by its lease or by the playback the
/// brain named it. Another device's release of somebody else's lease does
/// nothing.
#[tokio::test]
async fn only_the_caller_that_started_a_play_releases_it() {
    let fixture = Fixture::new(&["film"]).await;
    let ticket = fixture.ticket(&fresh_title(), "film").await;
    let by = |owner: &'static str| PlayBy {
        owner: Some(owner),
        device: owner,
    };
    let play = fixture.press(&ticket, by("tv:den")).await.unwrap();
    fixture.media.name_playback(play.lease_id, "playback-1");
    let open_lan = fixture.press(&ticket, tv("lan:10.0.0.9")).await.unwrap();

    for stranger in [Some("tv:kitchen"), Some("remote:den"), None] {
        assert!(!fixture.media.release(play.lease_id, stranger));
        fixture.media.release_playback("playback-1", stranger);
    }
    // An enrolled caller does not release an open-LAN play either.
    assert!(!fixture.media.release(open_lan.lease_id, Some("tv:den")));
    fixture.media.release_playback("playback-2", Some("tv:den"));
    assert!(fixture.opens(&play).await && fixture.opens(&open_lan).await);

    fixture.media.release_playback("playback-1", Some("tv:den"));
    assert!(!fixture.opens(&play).await);
    assert!(!fixture.media.release(play.lease_id, Some("tv:den")));
    assert!(fixture.media.release(open_lan.lease_id, None));
    assert_eq!(fixture.plays(), 0);
}

#[tokio::test]
async fn cancellation_before_the_playhead_accepts_a_grant_releases_only_that_play() {
    let fixture = Fixture::new(&["film"]).await;
    let ticket = fixture.ticket(&fresh_title(), "film").await;
    let first = fixture.press(&ticket, tv("living-room")).await.unwrap();
    let second = fixture.press(&ticket, tv("bedroom")).await.unwrap();
    let pending = fixture.media.pending_playback(&first);
    fixture.media.pending_playback(&second).commit("watching");
    drop(pending);
    assert!(!fixture.opens(&first).await);
    assert!(fixture.opens(&second).await);
    assert_eq!(fixture.aio.asked("film"), 1);
    fixture.media.release_playback("watching", None);
    assert_eq!(fixture.plays(), 0);
}

/// A press that is given up while its play is starting leaves nothing
/// behind: no place in the set, and no hold on the relay.
#[tokio::test]
async fn a_play_that_is_given_up_while_it_starts_leaves_nothing_behind() {
    let fixture = Fixture::new(&["bare"]).await;
    let ticket = fixture.ticket(&fresh_title(), "bare").await;
    fixture.aio.park(1);
    let pressing = spawn_press(&fixture, &ticket);
    settle().await;
    assert_eq!(fixture.plays(), 1, "looking at the file");
    let relay = fixture
        .media
        .plays()
        .plays
        .values()
        .next()
        .unwrap()
        .relay
        .clone();

    // The TV hangs up.
    pressing.abort();
    assert!(pressing.await.unwrap_err().is_cancelled());
    assert_eq!(fixture.plays(), 0);
    assert!(
        fixture.plugins.relay_is_live(&relay),
        "kept for a new press"
    );
    fixture.aio.unpark(1);
    tokio::time::advance(10 * MINUTE).await;
    assert!(!fixture.plugins.relay_is_live(&relay), "nobody held it");
}

// ---------------------------------------------------------------------------
// How a play's streams end
// ---------------------------------------------------------------------------

/// A stream that is waiting for the addon's server to send more, with its
/// first chunk read.
async fn blocked_read(fixture: &Fixture, play: &StartedPlay) -> BodyStream {
    let response = fixture.get(play, "bytes=0-1048575").await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let mut body = body_of(response);
    assert_eq!(body.next().await.unwrap().unwrap().len(), CHUNK as usize);
    settle().await;
    body
}

/// A stream whose client is not reading: its first chunk is in the queue,
/// its second is in hand, and the sender is waiting for room.
async fn blocked_send(fixture: &Fixture, play: &StartedPlay) -> Response {
    let response = fixture.get(play, "bytes=1048576-2097151").await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    settle().await;
    response
}

/// Releasing a play ends its streams where they are, and at once: one
/// that is waiting for the addon's server, and one whose client stopped
/// reading. Neither waits for the next chunk, the idle timer or the stall
/// timer, and both give back their slots and their upstream requests.
/// Another play on the same relay is not touched. (The release used to be
/// noticed only before the next upstream chunk was awaited. A sender
/// blocked on a client that was not reading held its upstream body and
/// its slots for two minutes.)
#[tokio::test]
async fn releasing_a_play_ends_its_blocked_read_and_its_blocked_send_at_once() {
    let fixture = Fixture::new(&["film"]).await;
    let ticket = fixture.ticket(&fresh_title(), "film").await;
    let play = fixture.press(&ticket, tv("den")).await.unwrap();
    let other = fixture.press(&ticket, tv("kitchen")).await.unwrap();

    let stalled = blocked_send(&fixture, &play).await;
    let gate = fixture.aio.hold_bodies();
    let mut reading = blocked_read(&fixture, &play).await;
    let others = blocked_read(&fixture, &other).await;
    // An open that has no answer yet.
    fixture.aio.park(1);
    let (pending_media, pending_plugins) = (fixture.media.clone(), fixture.plugins.clone());
    let pending = {
        let (path, shutdown) = (play.path.clone(), fixture.shutdown.subscribe());
        let limits = RelayLimits::new();
        tokio::spawn(async move {
            let (path, query) = path.split_once('?').unwrap();
            let request = MediaRequest {
                path,
                query: Some(query),
                method: &Method::GET,
                headers: &HeaderMap::new(),
            };
            pending_media
                .serve(&pending_plugins, &limits, shutdown, request)
                .await
                .status()
        })
    };
    settle().await;
    assert_eq!(fixture.aio.open_bodies(), 3);
    assert!(!pending.is_finished());

    let started = Instant::now();
    assert!(fixture.media.release(play.lease_id, None));
    // The blocked read ends, not as if it were complete.
    assert!(matches!(reading.next().await, None | Some(Err(_))));
    // The pending open is answered like any grant that opens nothing.
    assert_eq!(pending.await.unwrap(), StatusCode::NOT_FOUND);
    settle().await;
    assert_eq!(fixture.aio.open_bodies(), 1, "only the other play's");
    // The blocked send was let go too: its client finds one chunk, and
    // then a body that broke off.
    assert_eq!(drain(body_of(stalled)).await, Err(CHUNK as usize));
    assert_eq!(Instant::now(), started, "none of it waited for a timer");

    // The other play reads on to its end.
    gate.add_permits(1);
    assert_eq!(drain(others).await, Ok((1_048_576 - CHUNK) as usize));
    settle().await;
    fixture.limits.assert_idle();
    fixture.aio.free_bodies();
}

/// Removing the addon and stopping the brain reach a sender that is blocked
/// on a client that is not reading, too: it is not reading the upstream
/// then, so nothing the upstream says can end it.
#[tokio::test]
async fn removing_the_addon_or_stopping_the_brain_ends_a_blocked_send() {
    for stop in ["remove the addon", "stop the brain"] {
        let fixture = Fixture::new(&["film"]).await;
        let ticket = fixture.ticket(&fresh_title(), "film").await;
        let play = fixture.press(&ticket, tv("den")).await.unwrap();
        let stalled = blocked_send(&fixture, &play).await;
        assert_eq!(fixture.aio.open_bodies(), 1, "{stop}");

        let started = Instant::now();
        match stop {
            "remove the addon" => fixture.plugins.update_secrets(SecretConfig::default()),
            _ => {
                fixture.shutdown.send_replace(true);
            }
        }
        settle().await;
        assert_eq!(
            fixture.aio.open_bodies(),
            0,
            "{stop}: the upstream was let go"
        );
        fixture.limits.assert_idle();
        assert_eq!(Instant::now(), started, "{stop}: without waiting");
        assert_eq!(drain(body_of(stalled)).await, Err(CHUNK as usize), "{stop}");
        tokio::time::resume();
    }
}

/// A grant's expiry ends the streams that are open under it, there and
/// then. (A request opened just before the six hours could read on for as
/// long as it liked: only a release ended a stream.)
#[tokio::test]
async fn a_grant_past_its_expiry_ends_its_open_streams() {
    let fixture = Fixture::new(&["film"]).await;
    let ticket = fixture.ticket(&fresh_title(), "film").await;
    let play = fixture.press(&ticket, tv("den")).await.unwrap();
    tokio::time::advance(GRANT_TTL - MINUTE).await;
    assert!(fixture.opens(&play).await, "a minute before its time");

    let stalled = blocked_send(&fixture, &play).await;
    let gate = fixture.aio.hold_bodies();
    let mut reading = blocked_read(&fixture, &play).await;
    assert_eq!(fixture.aio.open_bodies(), 2);

    // (A timer fires on the millisecond after its time.)
    tokio::time::advance(MINUTE + Duration::from_millis(1)).await;
    settle().await;
    assert_eq!(fixture.aio.open_bodies(), 0, "both upstreams were let go");
    fixture.limits.assert_idle();
    assert!(matches!(reading.next().await, None | Some(Err(_))));
    assert_eq!(drain(body_of(stalled)).await, Err(CHUNK as usize));
    assert!(!fixture.opens(&play).await);
    assert_eq!(
        fixture.get(&play, "bytes=0-99").await.status(),
        StatusCode::NOT_FOUND
    );
    drop(gate);
}

// ---------------------------------------------------------------------------
// The look at a file with no usable name
// ---------------------------------------------------------------------------

/// Eight screens press play on one stream whose name does not say what it
/// is, at the same moment. The file is looked at once, and all eight get
/// what that look found. Later presses do not look again.
#[tokio::test]
async fn eight_plays_of_one_unnamed_stream_look_at_it_once() {
    let fixture = Fixture::new(&["bare"]).await;
    let ticket = fixture.ticket(&fresh_title(), "bare").await;
    fixture.aio.park(8);
    let pressing: Vec<_> = (0..8).map(|_| spawn_press(&fixture, &ticket)).collect();
    settle().await;
    assert!(pressing.iter().all(|press| !press.is_finished()));
    assert_eq!(
        fixture.aio.ranges("bare"),
        [(0, 4095)],
        "one look, with eight plays waiting for it"
    );
    assert_eq!(fixture.plays(), 8);

    fixture.aio.unpark(8);
    for press in pressing {
        let play = press.await.unwrap().unwrap();
        assert_eq!(play.media, MediaType::Matroska);
        assert_eq!(
            fixture.request(&play, Method::HEAD, None).await.headers()["content-type"],
            "video/x-matroska"
        );
    }
    let again = fixture.press(&ticket, tv("late")).await.unwrap();
    assert_eq!(again.media, MediaType::Matroska);
    assert_eq!(fixture.aio.ranges("bare").len(), 1, "remembered");
    assert_eq!(fixture.aio.asked("bare"), 1);
}

/// Bytes that are no container the brain knows are an answer too: the file
/// is served as plain bytes, and the look is not repeated.
#[tokio::test]
async fn a_file_that_is_no_known_container_is_served_as_bytes_after_one_look() {
    let fixture = Fixture::new(&["junk"]).await;
    let ticket = fixture.ticket(&fresh_title(), "junk").await;
    for _ in 0..3 {
        let play = fixture.press(&ticket, tv("den")).await.unwrap();
        assert_eq!(play.media, MediaType::Unknown);
        assert_eq!(play.media.mime(), "application/octet-stream");
    }
    assert_eq!(fixture.aio.ranges("junk"), [(0, 4095)], "looked at once");
}

/// A look that could not read the file, on a relay that goes on, tells
/// nothing: the play starts all the same, as plain bytes. It is not tried
/// again on every press, only after a minute. It never asks the playback
/// link for anything.
#[tokio::test]
async fn a_look_that_told_nothing_is_not_repeated_for_a_minute() {
    let fixture = Fixture::new(&["bare"]).await;
    let ticket = fixture.ticket(&fresh_title(), "bare").await;
    // The target has gone stale: a viewer's range would ask the playback
    // link for a new one. A look does not.
    fixture.aio.engine(Engine::Status(403));
    let play = fixture.press(&ticket, tv("den")).await.unwrap();
    assert_eq!(play.media, MediaType::Unknown);
    assert!(fixture.opens(&play).await, "the play started all the same");
    assert_eq!(fixture.aio.ranges("bare").len(), 1);
    assert_eq!(fixture.aio.asked("bare"), 1, "no refresh for a look");

    // Pressed again and again: no new look.
    fixture.aio.engine(Engine::Film);
    tokio::time::advance(SNIFF_RETRY - SECOND).await;
    for _ in 0..3 {
        let again = fixture.press(&ticket, tv("den")).await.unwrap();
        assert_eq!(again.media, MediaType::Unknown);
    }
    assert_eq!(fixture.aio.ranges("bare").len(), 1, "not repeated");

    // A minute on, the next press looks again.
    tokio::time::advance(SECOND).await;
    let later = fixture.press(&ticket, tv("den")).await.unwrap();
    assert_eq!(later.media, MediaType::Matroska);
    assert_eq!(fixture.aio.ranges("bare").len(), 2);
    assert_eq!(fixture.aio.asked("bare"), 1);
}

/// A look that finds the relay over fails the play, with the reason, and
/// keeps nothing for it: the file turned out to be another one, or the
/// addon was removed while the brain was looking. (Every failure of the
/// look used to read as "type unknown", and the play was answered with a
/// URL that could not open.)
#[tokio::test]
async fn a_look_that_finds_the_relay_over_fails_the_play() {
    // The first kilobytes come from a file of another size.
    let fixture = Fixture::new(&["bare"]).await;
    let ticket = fixture.ticket(&fresh_title(), "bare").await;
    fixture.aio.engine(Engine::OtherTotal);
    assert_eq!(
        fixture.press(&ticket, tv("den")).await.unwrap_err(),
        PlaybackError::SourceChanged
    );
    assert_eq!(fixture.plays(), 0);
    // Pressed again, the addon is asked for the stream again.
    fixture.aio.engine(Engine::Film);
    let play = fixture.press(&ticket, tv("den")).await.unwrap();
    assert_eq!(play.media, MediaType::Matroska);
    assert_eq!(fixture.aio.asked("bare"), 2);

    // The addon is removed while a play is looking at its file.
    let ticket = fixture.ticket(&fresh_title(), "bare").await;
    fixture.media.sniffed().clear();
    fixture.aio.park(1);
    let pressing = spawn_press(&fixture, &ticket);
    settle().await;
    assert!(!pressing.is_finished());
    fixture.plugins.update_secrets(SecretConfig::default());
    assert_eq!(
        pressing.await.unwrap().unwrap_err(),
        PlaybackError::AddonChanged
    );
    assert!(!fixture.opens(&play).await);
    // The play of the removed addon leaves the set when it is next looked
    // at: it can open nothing.
    assert_eq!(fixture.plays(), 0);
}

/// One deadline covers the resolve and the look. A resolve that used up
/// nearly all of it leaves the look only what is left, and the play is
/// answered in time, as plain bytes, with the look still running for
/// whoever presses next. With less than a second left, no look is started.
#[tokio::test]
async fn a_slow_resolve_shortens_or_skips_the_look_and_the_play_answers_in_time() {
    let fixture = Fixture::new(&["bare"]).await;
    let ticket = fixture.ticket(&fresh_title(), "bare").await;

    // The addon takes 39 seconds to answer, and then the file's first
    // bytes do not come.
    let links = fixture.aio.hold_links();
    fixture.aio.park(1);
    let pressed = Instant::now();
    let pressing = spawn_press(&fixture, &ticket);
    settle().await;
    tokio::time::advance(39 * SECOND).await;
    links.add_permits(1);
    fixture.aio.free_links();
    let play = pressing.await.unwrap().unwrap();
    // (A timer fires on the millisecond after its time.)
    assert!(
        pressed.elapsed() >= PLAY_DEADLINE
            && pressed.elapsed() <= PLAY_DEADLINE + Duration::from_millis(1),
        "answered at the deadline, not eight seconds after the resolve: {:?}",
        pressed.elapsed()
    );
    assert!(
        PLAY_DEADLINE < Duration::from_secs(45),
        "inside Android's limit"
    );
    assert_eq!(play.media, MediaType::Unknown);
    assert_eq!(fixture.aio.ranges("bare").len(), 1);
    assert!(fixture.opens(&play).await);

    // The look goes on, and the next press hears what it found.
    fixture.aio.unpark(1);
    let next = fixture.press(&ticket, tv("den")).await.unwrap();
    assert_eq!(next.media, MediaType::Matroska);
    assert_eq!(fixture.aio.ranges("bare").len(), 1, "the same look");

    // Half a second before the deadline, a look is not even started.
    let ticket = fixture.ticket(&fresh_title(), "bare").await;
    let AddonPlayback::Relay(relay, hold) =
        fixture.plugins.resolve_playback(&ticket).await.unwrap()
    else {
        panic!("expected a relay");
    };
    let before = fixture.aio.ranges("bare").len();
    let started = Instant::now();
    let deadline = started + Duration::from_millis(500);
    let play = fixture
        .media
        .play(&fixture.plugins, &relay, hold, tv("den"), deadline)
        .await
        .unwrap();
    assert_eq!(play.media, MediaType::Unknown);
    assert_eq!(fixture.aio.ranges("bare").len(), before, "no look");
    assert_eq!(Instant::now(), started);
    // Nothing was remembered: a press with time to spare looks.
    let unhurried = fixture.press(&ticket, tv("den")).await.unwrap();
    assert_eq!(unhurried.media, MediaType::Matroska);
}
