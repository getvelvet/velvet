//! Relays of streams an addon serves itself (`docs/AIOSTREAMS.md`, section
//! 3), driven through the plugin host.
//!
//! What matters most here is what the production transport does on the
//! wire, so most tests talk to a fake AIOStreams over real HTTP: it must
//! follow nothing, ask for exactly the range, and stop only its own request
//! when a caller goes away. Tests about minutes and hours use an in-memory
//! transport on a paused clock instead, since a paused clock and real
//! sockets do not mix.
//!
//! Sentinel values are planted in the addon URL, the playback link, the
//! resolved target, a `Location`, the file name and the file-info blob.
//! None may appear in an error or in the `Debug` output of a public type.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use velvet_plugins::{
    AddonError, AddonPlayback, AddonRelay, AddonSecret, ByteStream, HttpTransport, OpenedRelay,
    OutboundRequest, OutboundResponse, PlaybackError, PluginHost, Refusal, RelayBodyError, RelayId,
    RelaySpan, SecretConfig, SelfServedKind, StreamError, StreamRequest, StreamResponse,
    Unsupported,
};
use velvet_proto::{ExternalIds, MediaKind, StreamCandidate};

/// The addon's secret config segment.
const ADDON_SENTINEL: &str = "SENTINELaddonCONFIG0123456789abcdef";
/// In every playback link, where AIOStreams keeps the encrypted account.
const LINK_SENTINEL: &str = "SENTINELplaybackAUTH0123456789";
/// In every resolved target, where AIOStreams keeps the engine's token.
const TARGET_SENTINEL: &str = "SENTINELengineTOKEN0123456789";
/// In the `Location` of a redirect sent in the middle of a stream.
const LOCATION_SENTINEL: &str = "SENTINELlocationPATH0123456789";
/// In every file name.
const NAME_SENTINEL: &str = "SENTINELfileNAME";
/// In the file-info blob, where an NZB URL carries an indexer's key.
const BLOB_SENTINEL: &str = "SENTINELnzbAPIKEY0123456789";
/// In the file's `ETag`.
const ETAG_SENTINEL: &str = "SENTINELetagVALUE";

const FILM_BYTES: u64 = 4 * 1024 * 1024;

fn film_byte(at: u64) -> u8 {
    (at.wrapping_mul(2_654_435_761) >> 11) as u8
}

/// The bytes `first..=last` of the film every fake serves.
fn film(first: u64, last: u64) -> Vec<u8> {
    (first..=last).map(film_byte).collect()
}

/// What AIOStreams' `toUrlSafeBase64` does.
fn url_safe_base64(text: &str) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in text.as_bytes().chunks(3) {
        let n =
            chunk.iter().fold(0u32, |acc, b| (acc << 8) | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
        }
    }
    out
}

/// The file-info segment of the playback link of stream `name`: a Usenet
/// object with an NZB URL in it, a torrent object, or (for `hashed`) the
/// key AIOStreams leaves when its file-info store took the object.
fn file_info(name: &str) -> String {
    match name {
        "hashed" => "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08".into(),
        "torrent" => url_safe_base64(
            r#"{"type":"torrent","hash":"aa","sources":["udp://tracker.example.org:1337"]}"#,
        ),
        _ => url_safe_base64(&format!(
            r#"{{"type":"usenet","nzb":"https://indexer.example.net/api?t=get&apikey={BLOB_SENTINEL}","hash":"0123456789abcdef"}}"#
        )),
    }
}

/// The streams every fake lists for every title, by name.
const NAMES: [&str; 5] = ["film", "second", "torrent", "hashed", "proxy"];

fn listing(origin: &str, imdb: &str, names: &[String]) -> String {
    let streams: Vec<_> = names
        .iter()
        .map(|name| {
            // AIOStreams' proxy serves a file itself, from the link.
            let url = if name == "proxy" {
                format!("{origin}/api/v1/proxy/{LINK_SENTINEL}.{imdb}/proxy")
            } else {
                format!(
                    "{origin}/api/v1/debrid/playback/{LINK_SENTINEL}/-/{}/{imdb}/{name}",
                    file_info(name)
                )
            };
            json!({
                "name": "[RD+] Fake AIO\n2160p",
                "description": format!("📄 Film.{name}.{NAME_SENTINEL}.mkv\n💾 4 MB"),
                "url": url,
            })
        })
        .collect();
    json!({ "streams": streams }).to_string()
}

/// Where the engine has stream `name` of title `imdb` right now.
fn engine_path(imdb: &str, name: &str, version: u32) -> String {
    format!("/api/v1/engine/stream/{TARGET_SENTINEL}.{imdb}.{name}.v{version}/Film.mkv")
}

fn etag(name: &str) -> String {
    format!("\"{ETAG_SENTINEL}-{name}\"")
}

// ---------------------------------------------------------------------------
// A fake AIOStreams over real HTTP
// ---------------------------------------------------------------------------

/// How the engine answers a range request for one stream.
#[derive(Clone, Debug, PartialEq)]
enum Engine {
    /// The bytes asked for.
    Film,
    Redirect(String),
    /// A `206` for a span one byte further on.
    WrongSpan,
    /// A `206` for the right span of a file of another size.
    OtherTotal,
    /// The right bytes under another strong `ETag`, or under none.
    OtherTag,
    NoTag,
    Gzip,
    /// A `200` that ignored the range.
    WholeBody,
    /// A `Content-Length` longer than the span.
    WrongLength,
    /// A chunked body with five bytes too many.
    Overrun,
    /// A chunked body that ends, cleanly, halfway.
    ShortChunked,
    /// The right length declared, half of it sent, the connection closed.
    Dropped,
    /// The head and half the body, then nothing until the gate opens.
    Gated,
    /// Nothing at all until the gate opens.
    GatedHead,
    /// Nothing until the gate opens, and then a 403: an answer that comes
    /// late, about a target that has gone stale meanwhile.
    GatedStale,
    Status(u16),
}

/// What the playback link of one stream answers.
#[derive(Clone, Debug, PartialEq)]
enum Link {
    /// A redirect to where the engine has the stream now.
    Engine,
    /// The same, once the gate opens.
    Gated,
    /// A redirect to one of AIOStreams' error clips.
    Clip(&'static str),
    /// A redirect to a file of another size, or under another `ETag`.
    OtherSize,
    OtherTag,
    /// A redirect to the engine of an AIOStreams at another address.
    OtherOrigin,
    /// A redirect to a debrid CDN file.
    Cdn,
}

struct Shared {
    origin: String,
    /// Every request path, in order.
    hits: Mutex<Vec<String>>,
    /// How many requests have arrived.
    arrived: tokio::sync::watch::Sender<usize>,
    engine: Mutex<HashMap<String, Engine>>,
    link: Mutex<HashMap<String, Link>>,
    /// The engine token version each stream's playback link leads to.
    /// Older tokens answer 403.
    version: Mutex<HashMap<String, u32>>,
    /// Each permit lets one gated answer go on.
    gate: tokio::sync::Semaphore,
    /// Gated answers whose client went away before the gate opened.
    cancelled: tokio::sync::watch::Sender<usize>,
}

struct FakeAio {
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeAio {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn reply(socket: &mut TcpStream, status: &str, headers: &[(&str, String)], body: &[u8]) {
    let mut out = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    let _ = socket.write_all(out.as_bytes()).await;
    let _ = socket.write_all(body).await;
}

/// Resolves when the client has closed its side.
async fn closed(socket: &mut TcpStream) {
    let mut buf = [0u8; 64];
    loop {
        match socket.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

fn requested_range(head: &str) -> Option<(u64, u64)> {
    let line = head
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("range:"))?;
    let (first, last) = line.split_once('=')?.1.trim().split_once('-')?;
    Some((first.parse().ok()?, last.parse().ok()?))
}

impl FakeAio {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shared = Arc::new(Shared {
            origin: format!("http://{}", listener.local_addr().unwrap()),
            hits: Mutex::default(),
            arrived: tokio::sync::watch::Sender::new(0),
            engine: Mutex::default(),
            link: Mutex::default(),
            version: Mutex::default(),
            gate: tokio::sync::Semaphore::new(0),
            cancelled: tokio::sync::watch::Sender::new(0),
        });
        let task = tokio::spawn({
            let shared = shared.clone();
            async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        return;
                    };
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 16 * 1024];
                        let mut len = 0;
                        while !buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                            match socket.read(&mut buf[len..]).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => len += n,
                            }
                        }
                        let head = String::from_utf8_lossy(&buf[..len]).to_string();
                        shared.serve(head, socket).await;
                    });
                }
            }
        });
        Self { shared, task }
    }

    fn origin(&self) -> &str {
        &self.shared.origin
    }

    fn secret(&self) -> AddonSecret {
        self.secret_at(self.origin())
    }

    /// The addon as configured under another spelling of its address.
    fn secret_at(&self, origin: &str) -> AddonSecret {
        AddonSecret {
            url: format!("{origin}/{ADDON_SENTINEL}/manifest.json"),
            allow_private_network: true,
            ..Default::default()
        }
    }

    fn hits(&self, needle: &str) -> usize {
        self.shared
            .hits
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.contains(needle))
            .count()
    }

    /// Requests made to the playback link of stream `name`.
    fn asked(&self, name: &str) -> usize {
        self.shared
            .hits
            .lock()
            .unwrap()
            .iter()
            .filter(|path| {
                path.starts_with("/api/v1/debrid/playback/") && path.ends_with(&format!("/{name}"))
            })
            .count()
    }

    fn engine(&self, name: &str, mode: Engine) {
        self.shared
            .engine
            .lock()
            .unwrap()
            .insert(name.to_string(), mode);
    }

    fn link(&self, name: &str, answer: Link) {
        self.shared
            .link
            .lock()
            .unwrap()
            .insert(name.to_string(), answer);
    }

    /// The engine's link to stream `name` expires: the target it was
    /// resolved to answers 403 from now on, and the playback link leads to
    /// a new one.
    fn expire(&self, name: &str) {
        *self
            .shared
            .version
            .lock()
            .unwrap()
            .entry(name.to_string())
            .or_insert(1) += 1;
    }

    /// Wait until `count` requests have arrived in all.
    async fn arrived(&self, count: usize) {
        let mut arrived = self.shared.arrived.subscribe();
        tokio::time::timeout(Duration::from_secs(10), arrived.wait_for(|n| *n >= count))
            .await
            .expect("the request never arrived")
            .unwrap();
    }

    fn arrivals(&self) -> usize {
        *self.shared.arrived.borrow()
    }

    /// Wait until `count` gated answers have lost their client.
    async fn cancelled(&self, count: usize) {
        let mut cancelled = self.shared.cancelled.subscribe();
        tokio::time::timeout(Duration::from_secs(10), cancelled.wait_for(|n| *n >= count))
            .await
            .expect("the server never saw the client go")
            .unwrap();
    }

    fn open_gate(&self, answers: usize) {
        self.shared.gate.add_permits(answers);
    }
}

impl Shared {
    fn version(&self, name: &str) -> u32 {
        *self.version.lock().unwrap().get(name).unwrap_or(&1)
    }

    /// Wait at the gate. False when the client left first.
    async fn pass_gate(&self, socket: &mut TcpStream) -> bool {
        tokio::select! {
            permit = self.gate.acquire() => {
                permit.unwrap().forget();
                true
            }
            _ = closed(socket) => {
                self.cancelled.send_modify(|n| *n += 1);
                false
            }
        }
    }

    async fn serve(&self, head: String, mut socket: TcpStream) {
        let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
        self.hits.lock().unwrap().push(path.clone());
        self.arrived.send_modify(|n| *n += 1);
        let range = requested_range(&head);

        if let Some(imdb) = path
            .strip_prefix(&format!("/{ADDON_SENTINEL}/stream/movie/"))
            .and_then(|id| id.strip_suffix(".json"))
        {
            let names: Vec<String> = NAMES.iter().map(|name| name.to_string()).collect();
            // Links are on the address the addon was asked at, as
            // AIOStreams builds them from the address it is configured with.
            let asked_at = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("host")
                        .then(|| format!("http://{}", value.trim()))
                })
                .unwrap_or_else(|| self.origin.clone());
            let body = listing(&asked_at, imdb, &names);
            let headers = [("Content-Type", "application/json".to_string())];
            return reply(&mut socket, "200 OK", &headers, body.as_bytes()).await;
        }
        if let Some(rest) = path.strip_prefix("/api/v1/debrid/playback/") {
            // <auth>/<fallback>/<file info>/<imdb>/<name>
            let params: Vec<&str> = rest.split('/').collect();
            let (imdb, name) = (params[3], params[4]);
            let answer = self.link.lock().unwrap().get(name).cloned();
            let answer = answer.unwrap_or(Link::Engine);
            if answer == Link::Gated && !self.pass_gate(&mut socket).await {
                return;
            }
            let engine = engine_path(imdb, name, self.version(name));
            let flagged = |flag: &str| engine.replace("/Film.mkv", &format!(".{flag}/Film.mkv"));
            let location = match answer {
                Link::Engine | Link::Gated => engine,
                Link::Clip(clip) => format!("/static/{clip}.mp4"),
                Link::OtherSize => flagged("big"),
                Link::OtherTag => flagged("retagged"),
                Link::OtherOrigin => format!("https://aio-internal.example.net{engine}"),
                Link::Cdn => format!("https://cdn.example-debrid.com/{LOCATION_SENTINEL}/Film.mkv"),
            };
            return reply(&mut socket, "302 Found", &[("Location", location)], b"").await;
        }
        if let Some(rest) = path.strip_prefix("/api/v1/engine/stream/") {
            // <sentinel>.<imdb>.<name>.v<version>[.<flag>]
            let token: Vec<&str> = rest.split('/').next().unwrap().split('.').collect();
            let name = token[2];
            if token[3] != format!("v{}", self.version(name)) {
                return reply(&mut socket, "403 Forbidden", &[], b"expired").await;
            }
            return self
                .serve_film(name, token.get(4).copied(), range, socket)
                .await;
        }
        if path.starts_with("/api/v1/proxy/") {
            return self.serve_film("proxy", None, range, socket).await;
        }
        // Includes `/static/<clip>.mp4` and anything a redirect points at:
        // none of it is ever supposed to be asked for.
        reply(&mut socket, "404 Not Found", &[], b"").await;
    }

    /// A range of stream `name`. `flag` makes it another file: `big` is
    /// longer, `retagged` has another `ETag`.
    async fn serve_film(
        &self,
        name: &str,
        flag: Option<&str>,
        range: Option<(u64, u64)>,
        mut socket: TcpStream,
    ) {
        let mode = self
            .engine
            .lock()
            .unwrap()
            .get(name)
            .cloned()
            .unwrap_or(Engine::Film);
        let Some((first, last)) = range else {
            return reply(&mut socket, "400 Bad Request", &[], b"").await;
        };
        let body = film(first, last);
        let span = last - first + 1;
        let content_range = |first: u64, last: u64, total: u64| {
            ("Content-Range", format!("bytes {first}-{last}/{total}"))
        };
        let video = ("Content-Type", "video/x-matroska".to_string());
        let total = match flag {
            Some("big") => FILM_BYTES + 4096,
            _ => FILM_BYTES,
        };
        let tag = match flag {
            Some("retagged") => "\"another-file\"".to_string(),
            _ => etag(name),
        };
        let mut headers = vec![
            content_range(first, last, total),
            video.clone(),
            ("ETag", tag),
        ];
        let partial = "206 Partial Content";
        // A head with no length of its own: the body is chunked.
        let chunked_head = |headers: &[(&str, String)]| {
            let mut out = format!("HTTP/1.1 {partial}\r\nTransfer-Encoding: chunked\r\n");
            for (name, value) in headers {
                out.push_str(&format!("{name}: {value}\r\n"));
            }
            out + "\r\n"
        };
        let chunk = |bytes: &[u8]| {
            let mut out = format!("{:x}\r\n", bytes.len()).into_bytes();
            out.extend_from_slice(bytes);
            out.extend_from_slice(b"\r\n");
            out
        };
        match mode {
            Engine::Film => reply(&mut socket, partial, &headers, &body).await,
            Engine::Redirect(location) => {
                reply(&mut socket, "302 Found", &[("Location", location)], b"").await
            }
            Engine::WrongSpan => {
                headers[0] = content_range(first + 1, last + 1, FILM_BYTES);
                reply(&mut socket, partial, &headers, &body).await
            }
            Engine::OtherTotal => {
                headers[0] = content_range(first, last, FILM_BYTES + 4096);
                reply(&mut socket, partial, &headers, &body).await
            }
            Engine::OtherTag => {
                headers[2] = ("ETag", "\"another-file\"".to_string());
                reply(&mut socket, partial, &headers, &body).await
            }
            Engine::NoTag => {
                headers.truncate(2);
                reply(&mut socket, partial, &headers, &body).await
            }
            Engine::Gzip => {
                headers.push(("Content-Encoding", "gzip".to_string()));
                reply(&mut socket, partial, &headers, &body).await
            }
            Engine::WholeBody => {
                // The length of the whole film, and none of it sent.
                let out = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: video/x-matroska\r\nContent-Length: {FILM_BYTES}\r\n\r\n"
                );
                let _ = socket.write_all(out.as_bytes()).await;
            }
            Engine::WrongLength => {
                let mut longer = body.clone();
                longer.extend_from_slice(b"extra");
                reply(&mut socket, partial, &headers, &longer).await
            }
            Engine::Overrun => {
                let mut out = chunked_head(&headers).into_bytes();
                out.extend(chunk(&body));
                out.extend(chunk(b"extra"));
                out.extend_from_slice(b"0\r\n\r\n");
                let _ = socket.write_all(&out).await;
            }
            Engine::ShortChunked => {
                let mut out = chunked_head(&headers).into_bytes();
                out.extend(chunk(&body[..body.len() / 2]));
                out.extend_from_slice(b"0\r\n\r\n");
                let _ = socket.write_all(&out).await;
            }
            Engine::Dropped => {
                let mut out = format!("HTTP/1.1 {partial}\r\nContent-Length: {span}\r\n");
                for (name, value) in &headers {
                    out.push_str(&format!("{name}: {value}\r\n"));
                }
                out.push_str("\r\n");
                let _ = socket.write_all(out.as_bytes()).await;
                let _ = socket.write_all(&body[..body.len() / 2]).await;
            }
            Engine::Gated => {
                let mut out = format!("HTTP/1.1 {partial}\r\nContent-Length: {span}\r\n");
                for (name, value) in &headers {
                    out.push_str(&format!("{name}: {value}\r\n"));
                }
                out.push_str("\r\n");
                let half = body.len() / 2;
                let _ = socket.write_all(out.as_bytes()).await;
                let _ = socket.write_all(&body[..half]).await;
                if self.pass_gate(&mut socket).await {
                    let _ = socket.write_all(&body[half..]).await;
                }
            }
            Engine::GatedHead => {
                if self.pass_gate(&mut socket).await {
                    reply(&mut socket, partial, &headers, &body).await
                }
            }
            Engine::GatedStale => {
                if self.pass_gate(&mut socket).await {
                    reply(&mut socket, "403 Forbidden", &[], b"expired").await
                }
            }
            Engine::Status(status) => {
                let line = format!("{status} Scripted");
                reply(&mut socket, &line, &[], b"").await
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Host helpers
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A plugin directory with no components: addon behaviour needs no Wasm.
fn empty_plugin_dir() -> TempDir {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "velvet-addon-relay-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

fn with_addon(id: &str, secret: AddonSecret) -> SecretConfig {
    SecretConfig {
        addons: [(id.to_string(), secret)].into_iter().collect(),
        ..Default::default()
    }
}

/// A fake AIOStreams and a host with the production transports configured
/// for it as addon `aio`.
async fn fake_aio_host() -> (FakeAio, PluginHost, TempDir) {
    let aio = FakeAio::start().await;
    let dir = empty_plugin_dir();
    let host = PluginHost::load_from_dir(&dir.0, with_addon("aio", aio.secret()))
        .await
        .unwrap();
    (aio, host, dir)
}

/// A title nothing else in this process has scraped.
fn fresh_title() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    format!("tt{:07}", NEXT.fetch_add(1, Ordering::Relaxed))
}

async fn scrape(host: &PluginHost, imdb: &str) -> Vec<StreamCandidate> {
    let ids = ExternalIds {
        imdb: Some(imdb.to_string()),
        ..Default::default()
    };
    host.scrape_all(&ids, MediaKind::Movie, "Fake Film", None, None, None)
        .await
}

/// The ticketed stream id of the stream `name` of title `imdb`.
async fn ticket(host: &PluginHost, imdb: &str, name: &str) -> String {
    let streams = scrape(host, imdb).await;
    streams
        .iter()
        .find(|s| {
            PluginHost::is_playback_stream(&s.id) && s.raw_title.contains(&format!("Film.{name}."))
        })
        .unwrap_or_else(|| panic!("no ticket for {name}: {streams:#?}"))
        .id
        .clone()
}

fn relay_of(played: AddonPlayback) -> AddonRelay {
    match played {
        AddonPlayback::Relay(relay) => relay,
        AddonPlayback::Direct(file) => panic!("expected a relay, got {file:?}"),
    }
}

/// Press play on the stream `name` of a title nobody has played.
async fn play(host: &PluginHost, name: &str) -> AddonRelay {
    let id = ticket(host, &fresh_title(), name).await;
    relay_of(host.resolve_playback(&id).await.unwrap())
}

fn soon() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(10)
}

fn span(first: u64, last: u64) -> RelaySpan {
    RelaySpan::new(first, last).unwrap()
}

async fn open(
    host: &PluginHost,
    relay: &AddonRelay,
    first: u64,
    last: u64,
) -> Result<OpenedRelay, PlaybackError> {
    host.open_relay(relay, span(first, last), soon()).await
}

/// Read a body to its end, or to its error with what arrived before it.
async fn read(mut opened: OpenedRelay) -> (Vec<u8>, Option<RelayBodyError>) {
    let mut bytes = Vec::new();
    while let Some(chunk) = opened.body.next().await {
        match chunk {
            Ok(chunk) => bytes.extend_from_slice(&chunk),
            Err(err) => {
                assert!(
                    opened.body.next().await.is_none(),
                    "nothing follows an error"
                );
                return (bytes, Some(err));
            }
        }
    }
    (bytes, None)
}

/// The bytes `first..=last` of a relay, read to the end.
async fn bytes(host: &PluginHost, relay: &AddonRelay, first: u64, last: u64) -> Vec<u8> {
    let opened = open(host, relay, first, last).await.unwrap();
    assert_eq!((opened.span, opened.total), (span(first, last), FILM_BYTES));
    let (bytes, err) = read(opened).await;
    assert_eq!(err, None);
    bytes
}

/// Nothing shown names the addon, its links, where the file is, a redirect
/// target, the file's name or tag, or anything inside the file-info blob.
fn assert_names_nothing(origin: &str, shown: &str) {
    let port = origin.rsplit(':').next().unwrap();
    let blob = file_info("film");
    for planted in [
        ADDON_SENTINEL,
        LINK_SENTINEL,
        TARGET_SENTINEL,
        LOCATION_SENTINEL,
        NAME_SENTINEL,
        BLOB_SENTINEL,
        ETAG_SENTINEL,
        blob.as_str(),
        "SENTINEL",
        "127.0.0.1",
        "localhost",
        port,
        "://",
        "/api/",
        ".mkv",
        ".mp4",
        "static",
        "indexer",
    ] {
        assert!(!shown.contains(planted), "{planted} in {shown}");
    }
}

fn shown(err: PlaybackError) -> String {
    format!("{err} | {err:?} | {}", err.for_remote())
}

// ---------------------------------------------------------------------------
// Ranges, over real HTTP
// ---------------------------------------------------------------------------

/// One press of play asks the playback link once. Every range after that
/// goes to where the link led, and comes back as the file's own bytes.
#[tokio::test]
async fn a_play_and_twenty_seeks_ask_the_playback_link_once() {
    let (aio, host, _dir) = fake_aio_host().await;
    let relay = play(&host, "film").await;
    assert_eq!(relay.size().get(), FILM_BYTES);
    assert_eq!(relay.addon_id(), "aio");
    assert_eq!(relay.kind(), SelfServedKind::Usenet);
    assert_eq!(
        relay.filename(),
        Some(format!("Film.film.{NAME_SENTINEL}.mkv").as_str())
    );
    assert!(host.relay_is_live(&relay));
    assert_eq!(aio.asked("film"), 1);
    assert_eq!(
        aio.hits("/api/v1/engine/stream/"),
        1,
        "the classifier's one-byte probe"
    );

    // The first byte, the last byte, the whole file, and seeks around it.
    let last = FILM_BYTES - 1;
    assert_eq!(bytes(&host, &relay, 0, 0).await, film(0, 0));
    assert_eq!(bytes(&host, &relay, last, last).await, film(last, last));
    assert_eq!(bytes(&host, &relay, 0, last).await, film(0, last));
    assert_eq!(relay.full_span(), span(0, last));
    for seek in 0..17u64 {
        let first = seek * 246_713 + 17;
        let to = (first + 65_535 + seek).min(last);
        assert_eq!(
            bytes(&host, &relay, first, to).await,
            film(first, to),
            "{seek}"
        );
    }
    assert_eq!(aio.asked("film"), 1, "no seek goes back through the link");
    assert_eq!(aio.hits("/api/v1/engine/stream/"), 1 + 20);

    // A span outside the file is refused here, with no request.
    assert_eq!(relay.span(0, FILM_BYTES), None);
    assert_eq!(relay.span(last, last), Some(span(last, last)));
    assert_eq!(RelaySpan::new(5, 4), None);
    let err = open(&host, &relay, last, FILM_BYTES).await.unwrap_err();
    assert_eq!(err, PlaybackError::Refused(Refusal::Failed));
    assert_eq!(aio.hits("/api/v1/engine/stream/"), 1 + 20);

    // The brain finds the relay again by its id, and only by a whole one.
    let found = host.lookup_relay(&relay.id()).expect("a live relay");
    assert_eq!(
        (found.id(), found.size(), found.incarnation()),
        (relay.id(), relay.size(), relay.incarnation())
    );
    let hex = relay.id().to_hex();
    assert_eq!(hex.len(), 32);
    assert_eq!(RelayId::from_hex(&hex), Some(relay.id()));
    for bad in [&hex[..31], &hex.to_uppercase(), &format!("{hex}0"), ""] {
        assert_eq!(RelayId::from_hex(bad), None, "{bad}");
    }
    let unknown = RelayId::from_hex("00000000000000000000000000000000").unwrap();
    assert!(host.lookup_relay(&unknown).is_none());
}

/// The kind of a stream comes from its links. A link that serves the video
/// itself is its own target: its seeks go to the link.
#[tokio::test]
async fn the_kind_of_a_stream_is_read_from_its_links() {
    // The host allowed this addon's engine to stream torrents, so one plays.
    let aio = FakeAio::start().await;
    let dir = empty_plugin_dir();
    let allowed = AddonSecret {
        allow_p2p_engine: true,
        ..aio.secret()
    };
    let host = PluginHost::load_from_dir(&dir.0, with_addon("aio", allowed))
        .await
        .unwrap();
    for (name, kind) in [
        ("film", SelfServedKind::Usenet),
        ("torrent", SelfServedKind::Torrent),
        // AIOStreams' file-info store took the object: nothing to read.
        ("hashed", SelfServedKind::Unknown),
        ("proxy", SelfServedKind::Proxy),
    ] {
        let relay = play(&host, name).await;
        assert_eq!(relay.kind(), kind, "{name}");
        assert_eq!(bytes(&host, &relay, 100, 4195).await, film(100, 4195));
    }
    assert_eq!(
        aio.hits("/api/v1/proxy/"),
        2,
        "the probe and the one range, both to the proxy link itself"
    );
}

/// A torrent that AIOStreams' own engine would stream downloads, and may
/// upload, from wherever AIOStreams runs. It is refused unless the host
/// allowed it for the addon: nothing is kept for it, the answer is
/// remembered on its ticket, and it counts against the title's retry
/// budget like any other refused resolve. Streams of another kind, and ones
/// whose links do not say, play. Allowing it is a new incarnation of the
/// addon: what was made under the old setting ends, and a torrent plays.
#[tokio::test]
async fn an_engine_torrent_is_refused_unless_the_host_allows_it() {
    let (aio, host, _dir) = fake_aio_host().await;
    let title = fresh_title();
    let torrent = ticket(&host, &title, "torrent").await;
    let refused = host.resolve_playback(&torrent).await.unwrap_err();
    assert_eq!(refused, PlaybackError::P2pRefused);
    assert_names_nothing(aio.origin(), &shown(refused));
    assert_eq!(
        aio.hits("/api/v1/engine/stream/"),
        1,
        "the one byte the classifier asked for, and nothing after it"
    );
    // The ticket answers by itself from now on.
    assert_eq!(
        host.resolve_playback(&torrent).await.unwrap_err(),
        PlaybackError::P2pRefused
    );
    assert_eq!(aio.asked("torrent"), 1);

    // A Usenet stream of the same title plays, and so does one whose
    // file-info AIOStreams' store took: it cannot be told from Usenet.
    let usenet = relay_of(
        host.resolve_playback(&ticket(&host, &title, "film").await)
            .await
            .unwrap(),
    );
    assert_eq!(usenet.kind(), SelfServedKind::Usenet);
    let hashed = relay_of(
        host.resolve_playback(&ticket(&host, &title, "hashed").await)
            .await
            .unwrap(),
    );
    assert_eq!(hashed.kind(), SelfServedKind::Unknown);

    // The refusal was one of the two this title is allowed: one more failed
    // resolve, and the addon is not asked about the title for a while.
    aio.link("second", Link::Clip("download_failed"));
    assert_eq!(
        host.resolve_playback(&ticket(&host, &title, "second").await)
            .await
            .unwrap_err(),
        PlaybackError::Refused(Refusal::SourceGone)
    );
    let before = aio.arrivals();
    assert_eq!(
        host.resolve_playback(&ticket(&host, &title, "proxy").await)
            .await
            .unwrap_err(),
        PlaybackError::RetryPaused
    );
    assert_eq!(aio.arrivals(), before + 1, "only the listing was asked for");

    // The host allows the engine's torrents for this addon.
    host.update_secrets(with_addon(
        "aio",
        AddonSecret {
            allow_p2p_engine: true,
            ..aio.secret()
        },
    ));
    assert!(
        !host.relay_is_live(&usenet),
        "a relay made under the old setting ends with it"
    );
    assert_eq!(
        host.resolve_playback(&torrent).await.unwrap_err(),
        PlaybackError::Expired
    );
    let other_title = fresh_title();
    let relay = relay_of(
        host.resolve_playback(&ticket(&host, &other_title, "torrent").await)
            .await
            .unwrap(),
    );
    assert_eq!(relay.kind(), SelfServedKind::Torrent);
    assert!(relay.incarnation() > usenet.incarnation());
    assert_eq!(bytes(&host, &relay, 100, 4195).await, film(100, 4195));
}

/// A redirect in the middle of a stream is an error clip or an attack. A
/// known clip gives its reason. Nothing is followed or fetched, and the
/// relay goes on afterwards.
#[tokio::test]
async fn a_redirect_in_the_middle_of_a_stream_is_never_followed() {
    let (aio, host, _dir) = fake_aio_host().await;
    let relay = play(&host, "film").await;
    let elsewhere = format!("/{LOCATION_SENTINEL}/Film.mkv");
    let refused = |reason| PlaybackError::Refused(reason);
    for (location, expected) in [
        (elsewhere.clone(), refused(Refusal::Failed)),
        (
            format!("{}{elsewhere}", aio.origin()),
            refused(Refusal::Failed),
        ),
        (
            format!("https://cdn.example-debrid.com{elsewhere}"),
            refused(Refusal::Failed),
        ),
        (
            format!("http://169.254.169.254{elsewhere}"),
            refused(Refusal::Failed),
        ),
        // AIOStreams' own clips, recognized by where they live.
        ("/static/downloading.mp4".into(), refused(Refusal::NotReady)),
        (
            "/static/content_proxy_limit_reached.mp4".into(),
            refused(Refusal::RateLimited),
        ),
        (
            "/static/download_failed.mp4".into(),
            refused(Refusal::SourceGone),
        ),
        // A clip on another server is just another redirect.
        (
            "https://aio-internal.example.net/static/downloading.mp4".into(),
            refused(Refusal::Failed),
        ),
    ] {
        let before = aio.arrivals();
        aio.engine("film", Engine::Redirect(location.clone()));
        let err = open(&host, &relay, 1000, 1999).await.unwrap_err();
        assert_eq!(err, expected, "{location}");
        assert_names_nothing(aio.origin(), &shown(err));
        assert_eq!(
            aio.arrivals(),
            before + 1,
            "{location}: one request, nothing followed"
        );
    }
    assert_eq!(aio.hits(LOCATION_SENTINEL) + aio.hits("/static/"), 0);
    assert_eq!(aio.asked("film"), 1);

    // A failed seek is that seek's failure: the next one plays.
    assert!(host.relay_is_live(&relay));
    aio.engine("film", Engine::Film);
    assert_eq!(bytes(&host, &relay, 1000, 1999).await, film(1000, 1999));
}

/// Only a `206` for exactly the span asked for, sent as it is, carries
/// bytes. Anything else fails that one open, before a byte is handed out.
#[tokio::test]
async fn an_answer_that_is_not_the_span_asked_for_fails_cleanly() {
    let (aio, host, _dir) = fake_aio_host().await;
    let relay = play(&host, "film").await;
    let failed = PlaybackError::Refused(Refusal::Failed);
    for (mode, expected) in [
        (Engine::WrongSpan, failed),
        (Engine::Gzip, failed),
        (Engine::WrongLength, failed),
        (
            Engine::WholeBody,
            PlaybackError::Unsupported(Unsupported::NotSeekable),
        ),
        (
            Engine::Status(500),
            PlaybackError::Addon(AddonError::Status(500)),
        ),
        (
            Engine::Status(204),
            PlaybackError::Addon(AddonError::Status(204)),
        ),
        (
            Engine::Status(429),
            PlaybackError::Refused(Refusal::RateLimited),
        ),
    ] {
        aio.engine("film", mode.clone());
        let err = open(&host, &relay, 4096, 8191).await.unwrap_err();
        assert_eq!(err, expected, "{mode:?}");
        assert_names_nothing(aio.origin(), &shown(err));
        assert!(host.relay_is_live(&relay), "{mode:?}");
    }
    // A range answer without a tag is still the file: its size says so.
    aio.engine("film", Engine::NoTag);
    assert_eq!(bytes(&host, &relay, 4096, 8191).await, film(4096, 8191));
    assert_eq!(aio.asked("film"), 1);
}

/// A file of another size, or under another strong `ETag`, is another
/// file. The relay ends for good and asks nothing more; two files are
/// never joined. Pressing play again starts over.
#[tokio::test]
async fn a_changed_file_ends_the_relay() {
    for mode in [Engine::OtherTotal, Engine::OtherTag, Engine::Status(416)] {
        let (aio, host, _dir) = fake_aio_host().await;
        let title = fresh_title();
        let id = ticket(&host, &title, "film").await;
        let relay = relay_of(host.resolve_playback(&id).await.unwrap());
        assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));

        aio.engine("film", mode.clone());
        let err = open(&host, &relay, 100, 199).await.unwrap_err();
        assert_eq!(err, PlaybackError::SourceChanged, "{mode:?}");
        assert_names_nothing(aio.origin(), &shown(err));
        assert!(!host.relay_is_live(&relay));
        assert!(host.lookup_relay(&relay.id()).is_none());

        // Even if the first file came back, this relay is over.
        aio.engine("film", Engine::Film);
        let before = aio.arrivals();
        let err = open(&host, &relay, 100, 199).await.unwrap_err();
        assert_eq!(err, PlaybackError::SourceChanged);
        assert_eq!(aio.arrivals(), before, "{mode:?}: nothing is asked again");

        // The ticket still remembers that relay, but will not hand out a
        // dead one: this press resolves the link again.
        let again = relay_of(host.resolve_playback(&id).await.unwrap());
        assert_ne!(again.id(), relay.id());
        assert_eq!(aio.asked("film"), 2);
        assert_eq!(bytes(&host, &again, 100, 199).await, film(100, 199));
    }
}

/// A body that runs past its span, or stops short of it, ends in an error
/// after the bytes that were right. It never ends as if it were complete.
#[tokio::test]
async fn a_body_that_runs_long_or_short_ends_in_an_error() {
    let (aio, host, _dir) = fake_aio_host().await;
    let relay = play(&host, "film").await;
    let (first, last) = (10_000u64, 10_999u64);
    let whole = film(first, last);
    for (mode, expected) in [
        (Engine::Overrun, RelayBodyError::Overrun),
        (Engine::ShortChunked, RelayBodyError::Truncated),
        (Engine::Dropped, RelayBodyError::Upstream),
    ] {
        aio.engine("film", mode.clone());
        let before = aio.arrivals();
        let opened = open(&host, &relay, first, last).await.unwrap();
        let (got, err) = read(opened).await;
        assert_eq!(err, Some(expected), "{mode:?}");
        assert_eq!(
            aio.arrivals(),
            before + 1,
            "{mode:?}: nothing is asked again once a byte was handed out"
        );
        assert!(
            got.len() <= whole.len() && got == whole[..got.len()],
            "{mode:?}: what arrived is a true prefix ({} bytes)",
            got.len()
        );
        if expected != RelayBodyError::Overrun {
            assert_eq!(got.len(), whole.len() / 2, "{mode:?}");
        }
        let text = format!("{expected} | {expected:?}");
        assert_names_nothing(aio.origin(), &text);
        assert!(host.relay_is_live(&relay), "{mode:?}");
    }
    aio.engine("film", Engine::Film);
    assert_eq!(bytes(&host, &relay, first, last).await, whole);
}

/// A caller that goes away closes its own upstream request and nothing
/// else: another range of the same relay reads on to its end.
#[tokio::test]
async fn a_dropped_caller_cancels_only_its_own_range() {
    let (aio, host, _dir) = fake_aio_host().await;
    let relay = play(&host, "film").await;
    aio.engine("film", Engine::Gated);
    let mut kept = open(&host, &relay, 0, 1999).await.unwrap();
    let mut dropped = open(&host, &relay, 50_000, 51_999).await.unwrap();
    // Both have their first half; the server holds the rest.
    let mut kept_bytes = Vec::new();
    while kept_bytes.len() < 1000 {
        kept_bytes.extend_from_slice(&kept.body.next().await.unwrap().unwrap());
    }
    assert!(dropped.body.next().await.unwrap().is_ok());

    drop(dropped);
    aio.cancelled(1).await;
    // One gated answer is left waiting, and it is the kept one.
    aio.open_gate(1);
    let (rest, err) = read(kept).await;
    assert_eq!(err, None);
    kept_bytes.extend_from_slice(&rest);
    assert_eq!(kept_bytes, film(0, 1999));

    // The same for an open that is given up before its head arrives.
    aio.engine("film", Engine::GatedHead);
    let before = aio.arrivals();
    {
        let pending = open(&host, &relay, 0, 99);
        tokio::pin!(pending);
        tokio::select! {
            _ = &mut pending => panic!("the head is held back"),
            _ = aio.arrived(before + 1) => {}
        }
    }
    aio.cancelled(2).await;
    assert!(host.relay_is_live(&relay));
    aio.engine("film", Engine::Film);
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    assert_eq!(aio.asked("film"), 1);
}

/// Removing an addon stops what is being played through it at once: a body
/// being read, and an open still waiting. Adding the very same URL back is
/// another incarnation of the addon, and brings nothing back to life.
#[tokio::test]
async fn removing_and_re_adding_the_addon_stops_an_open_body_and_revives_nothing() {
    let (aio, host, _dir) = fake_aio_host().await;
    let title = fresh_title();
    let old_ticket = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&old_ticket).await.unwrap());

    // A body with half its bytes read, and an open waiting for its head.
    aio.engine("film", Engine::Gated);
    let mut reading = open(&host, &relay, 0, 1999).await.unwrap();
    assert!(reading.body.next().await.unwrap().is_ok());
    aio.engine("film", Engine::GatedHead);
    let before = aio.arrivals();
    let waiting = tokio::spawn({
        let (host, relay) = (host.clone(), relay.clone());
        async move { open(&host, &relay, 5000, 5999).await.map(|_| ()) }
    });
    aio.arrived(before + 1).await;

    // Another credential is reloaded: the same addon, nothing stops.
    host.update_secrets(SecretConfig {
        tmdb_api_key: Some("an-unrelated-key".into()),
        ..with_addon("aio", aio.secret())
    });
    assert!(host.relay_is_live(&relay) && !waiting.is_finished());

    host.update_secrets(SecretConfig::default());
    // Neither waits for the server, which is still holding both answers.
    let stopped = loop {
        match reading.body.next().await {
            Some(Ok(_)) => {}
            Some(Err(err)) => break err,
            None => panic!("a stopped body must not end as if complete"),
        }
    };
    assert_eq!(stopped, RelayBodyError::Stopped);
    assert_eq!(
        waiting.await.unwrap().unwrap_err(),
        PlaybackError::AddonChanged
    );
    aio.cancelled(2).await;
    assert!(!host.relay_is_live(&relay));
    assert!(host.lookup_relay(&relay.id()).is_none());

    // The same URL again.
    host.update_secrets(with_addon("aio", aio.secret()));
    aio.engine("film", Engine::Film);
    assert!(!host.relay_is_live(&relay));
    assert!(host.lookup_relay(&relay.id()).is_none());
    let before = aio.arrivals();
    let err = open(&host, &relay, 0, 99).await.unwrap_err();
    assert_eq!(err, PlaybackError::AddonChanged);
    assert_eq!(
        host.resolve_playback(&old_ticket).await.unwrap_err(),
        PlaybackError::Expired
    );
    assert_eq!(
        aio.arrivals(),
        before,
        "nothing from before the removal asks the addon anything"
    );

    // What the addon lists now plays, as a new relay.
    let new_ticket = ticket(&host, &title, "film").await;
    assert_ne!(new_ticket, old_ticket);
    let reborn = relay_of(host.resolve_playback(&new_ticket).await.unwrap());
    assert_ne!(reborn.id(), relay.id());
    assert!(reborn.incarnation() > relay.incarnation());
    assert_eq!(bytes(&host, &reborn, 0, 99).await, film(0, 99));
    assert!(!host.relay_is_live(&relay));
}

/// A relay whose viewer has stopped is retired: what is open stops at once,
/// nothing opens it again, and the addon itself is untouched. The next
/// press of play on the same stream asks the addon again, for a new relay.
#[tokio::test]
async fn a_retired_relay_stops_what_is_open_and_the_next_play_starts_another() {
    let (aio, host, _dir) = fake_aio_host().await;
    let title = fresh_title();
    let film_ticket = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&film_ticket).await.unwrap());
    let other = relay_of(
        host.resolve_playback(&ticket(&host, &title, "second").await)
            .await
            .unwrap(),
    );

    // A body with half its bytes read, and an open waiting for its head.
    aio.engine("film", Engine::Gated);
    let mut reading = open(&host, &relay, 0, 1999).await.unwrap();
    assert!(reading.body.next().await.unwrap().is_ok());
    aio.engine("film", Engine::GatedHead);
    let before = aio.arrivals();
    let waiting = tokio::spawn({
        let (host, relay) = (host.clone(), relay.clone());
        async move { open(&host, &relay, 5000, 5999).await.map(|_| ()) }
    });
    aio.arrived(before + 1).await;

    assert!(host.retire_relay(&relay));
    let stopped = loop {
        match reading.body.next().await {
            Some(Ok(_)) => {}
            Some(Err(err)) => break err,
            None => panic!("a stopped body must not end as if complete"),
        }
    };
    assert_eq!(stopped, RelayBodyError::Stopped);
    assert!(waiting.await.unwrap().is_err());
    aio.cancelled(2).await;
    assert!(!host.relay_is_live(&relay));
    assert!(host.lookup_relay(&relay.id()).is_none());
    assert!(
        !host.retire_relay(&relay),
        "there is nothing left to retire"
    );
    let before = aio.arrivals();
    assert_eq!(
        open(&host, &relay, 0, 99).await.unwrap_err(),
        PlaybackError::Expired
    );
    assert_eq!(aio.arrivals(), before, "a retired relay asks for nothing");

    // The addon's other relay plays on.
    assert!(host.relay_is_live(&other));
    assert_eq!(bytes(&host, &other, 0, 99).await, film(0, 99));

    // The same stream again: the addon is asked, and a new relay starts.
    aio.engine("film", Engine::Film);
    let again = relay_of(host.resolve_playback(&film_ticket).await.unwrap());
    assert_ne!(again.id(), relay.id());
    assert_eq!(aio.asked("film"), 2);
    assert_eq!(bytes(&host, &again, 0, 99).await, film(0, 99));
}

/// The planted values appear in no error and in no `Debug` output, of the
/// handle, the id, an open range, its body, or anything else a caller of
/// the plugin host can hold.
#[tokio::test]
async fn nothing_a_caller_can_print_names_a_link_a_target_or_a_file() {
    let (aio, host, _dir) = fake_aio_host().await;
    let id = ticket(&host, &fresh_title(), "film").await;
    let played = host.resolve_playback(&id).await.unwrap();
    let mut text = format!("{played:?}\n");
    let relay = relay_of(played);
    let opened = open(&host, &relay, 0, 4095).await.unwrap();
    text.push_str(&format!(
        "{relay:?}\n{:?}\n{:?}\n{opened:?}\n{:?}\n{:?}\n{:?}\n",
        relay.id(),
        relay.kind(),
        opened.span,
        opened.body,
        host.lookup_relay(&relay.id()),
    ));
    drop(opened);

    // Every way an open or a body can fail.
    for mode in [
        Engine::Redirect(format!("/{LOCATION_SENTINEL}/next.mkv")),
        Engine::Redirect("/static/downloading.mp4".into()),
        Engine::WrongSpan,
        Engine::Gzip,
        Engine::WholeBody,
        Engine::WrongLength,
        Engine::Status(503),
    ] {
        aio.engine("film", mode);
        let err = open(&host, &relay, 0, 4095).await.unwrap_err();
        text.push_str(&format!("{}\n", shown(err)));
    }
    for mode in [Engine::Overrun, Engine::ShortChunked, Engine::Dropped] {
        aio.engine("film", mode);
        let opened = open(&host, &relay, 0, 4095).await.unwrap();
        let (_, err) = read(opened).await;
        let err = err.unwrap();
        text.push_str(&format!("{err} | {err:?}\n"));
    }
    aio.engine("film", Engine::OtherTotal);
    let err = open(&host, &relay, 0, 4095).await.unwrap_err();
    text.push_str(&format!("{}\n{relay:?}\n", shown(err)));
    host.update_secrets(SecretConfig::default());
    let err = open(&host, &relay, 0, 4095).await.unwrap_err();
    text.push_str(&format!("{}\n", shown(err)));
    for err in [
        PlaybackError::Expired,
        PlaybackError::Busy,
        PlaybackError::SourceChanged,
    ] {
        text.push_str(&format!("{}\n", shown(err)));
    }
    for err in [
        RelayBodyError::Upstream,
        RelayBodyError::Truncated,
        RelayBodyError::Overrun,
        RelayBodyError::Stopped,
    ] {
        text.push_str(&format!("{err} | {err:?}\n"));
    }

    assert_names_nothing(aio.origin(), &text);
    // The id is never printed either.
    assert!(!text.contains(&relay.id().to_hex()), "{text}");
    // What the text does say is still useful.
    assert!(
        text.contains("AddonRelay") && text.contains("Usenet"),
        "{text}"
    );
}

// ---------------------------------------------------------------------------
// Refreshing a stale target
// ---------------------------------------------------------------------------

/// When the target a stream was resolved to goes stale, the playback link
/// is asked once for a new one, however many ranges were waiting on the old
/// one. A caller that gives up while waiting cancels nothing for the rest.
#[tokio::test]
async fn concurrent_stale_answers_cause_one_refresh() {
    let (aio, host, _dir) = fake_aio_host().await;
    let relay = play(&host, "film").await;
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));

    aio.expire("film");
    // The refresh is held at the playback link until every range has had
    // its stale answer.
    aio.link("film", Link::Gated);
    let before = aio.arrivals();
    let opens: Vec<_> = (0..6u64)
        .map(|n| {
            let (host, relay) = (host.clone(), relay.clone());
            tokio::spawn(async move {
                let (first, last) = (n * 10_000, n * 10_000 + 999);
                let opened = open(&host, &relay, first, last).await?;
                Ok::<_, PlaybackError>(read(opened).await)
            })
        })
        .collect();
    // Six stale answers, and one request to the playback link.
    aio.arrived(before + 7).await;
    assert_eq!(aio.asked("film"), 2);
    // One of the six gives up while the refresh is still out.
    opens[5].abort();
    aio.open_gate(1);
    for (n, opened) in opens.into_iter().enumerate().take(5) {
        let n = n as u64;
        let (got, err) = opened.await.unwrap().unwrap();
        assert_eq!(err, None);
        assert_eq!(got, film(n * 10_000, n * 10_000 + 999), "{n}");
    }
    assert_eq!(aio.asked("film"), 2, "one refresh for all of them");
    // The new target serves from now on, with no more questions.
    aio.link("film", Link::Engine);
    assert_eq!(
        bytes(&host, &relay, 50_000, 50_999).await,
        film(50_000, 50_999)
    );
    assert_eq!(aio.asked("film"), 2);
    assert!(host.relay_is_live(&relay));
}

/// An answer that comes late, about a target that has been replaced since
/// the question was asked, starts no refresh and replaces nothing: the
/// range is simply asked of the newer target.
#[tokio::test]
async fn a_late_answer_for_an_old_target_starts_nothing() {
    let (aio, host, _dir) = fake_aio_host().await;
    let relay = play(&host, "film").await;

    // One range is parked at the first target, which will answer it late.
    aio.engine("film", Engine::GatedStale);
    let before = aio.arrivals();
    let late = tokio::spawn({
        let (host, relay) = (host.clone(), relay.clone());
        async move {
            let opened = open(&host, &relay, 5000, 5999).await?;
            Ok::<_, PlaybackError>(read(opened).await)
        }
    });
    aio.arrived(before + 1).await;

    // Meanwhile the target goes stale, and another range has it refreshed.
    aio.engine("film", Engine::Film);
    aio.expire("film");
    assert_eq!(bytes(&host, &relay, 0, 999).await, film(0, 999));
    assert_eq!(aio.asked("film"), 2);

    // Now the first target answers the parked range: stale.
    aio.open_gate(1);
    let (got, err) = late.await.unwrap().unwrap();
    assert_eq!(err, None);
    assert_eq!(got, film(5000, 5999), "served by the newer target");
    assert_eq!(aio.asked("film"), 2, "the late answer started no refresh");
}

/// A refresh must find the same file on the addon's own origin. Another
/// size, another tag, another address or a debrid CDN link is another
/// source: the relay ends, and nothing of it is joined to what was played.
#[tokio::test]
async fn a_refresh_that_finds_another_file_ends_the_relay() {
    for answer in [
        Link::OtherSize,
        Link::OtherTag,
        Link::OtherOrigin,
        Link::Cdn,
    ] {
        let (aio, host, _dir) = fake_aio_host().await;
        let relay = play(&host, "film").await;
        assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
        aio.expire("film");
        aio.link("film", answer.clone());

        let err = open(&host, &relay, 100, 199).await.unwrap_err();
        assert_eq!(err, PlaybackError::SourceChanged, "{answer:?}");
        assert_names_nothing(aio.origin(), &shown(err));
        assert_eq!(aio.asked("film"), 2);
        assert!(!host.relay_is_live(&relay), "{answer:?}");
        assert!(host.lookup_relay(&relay.id()).is_none());

        // Over for good, without another question to anyone.
        aio.link("film", Link::Engine);
        let before = aio.arrivals();
        assert_eq!(
            open(&host, &relay, 100, 199).await.unwrap_err(),
            PlaybackError::SourceChanged
        );
        assert_eq!(aio.arrivals(), before, "{answer:?}");
    }
}

/// A refresh that is answered with an error clip fails with that clip's
/// reason, which may pass: the relay stays. It does not ask again inside
/// ten minutes, so until then the stale answer stands.
#[tokio::test]
async fn a_refresh_answered_with_a_clip_fails_with_its_reason() {
    let (aio, host, _dir) = fake_aio_host().await;
    let relay = play(&host, "film").await;
    aio.expire("film");
    aio.link("film", Link::Clip("downloading"));

    let err = open(&host, &relay, 0, 99).await.unwrap_err();
    assert_eq!(err, PlaybackError::Refused(Refusal::NotReady));
    assert_names_nothing(aio.origin(), &shown(err));
    assert_eq!(aio.asked("film"), 2);
    assert_eq!(aio.hits("/static/"), 0, "the clip is not fetched");
    assert!(host.relay_is_live(&relay));

    // The link would lead to the file again, but it is not asked: the
    // target's own answer is all there is to report.
    aio.link("film", Link::Engine);
    let err = open(&host, &relay, 0, 99).await.unwrap_err();
    assert_eq!(err, PlaybackError::Refused(Refusal::Account));
    assert_eq!(aio.asked("film"), 2);
    assert!(host.relay_is_live(&relay));
}

/// An addon on a private network that is configured by name plays through
/// the address that answered its resolve. (That a later answer for the
/// name moves nothing is proven next to the registry, where the resolver
/// can be scripted.)
#[tokio::test]
async fn an_addon_named_on_a_private_network_is_relayed() {
    let aio = FakeAio::start().await;
    let dir = empty_plugin_dir();
    let named = aio.origin().replace("127.0.0.1", "localhost");
    let host = PluginHost::load_from_dir(&dir.0, with_addon("aio", aio.secret_at(&named)))
        .await
        .unwrap();
    let relay = play(&host, "film").await;
    assert_eq!(relay.kind(), SelfServedKind::Usenet);
    for (first, last) in [(0, 4095), (FILM_BYTES - 4096, FILM_BYTES - 1)] {
        assert_eq!(bytes(&host, &relay, first, last).await, film(first, last));
    }
    assert_eq!(aio.asked("film"), 1);
}

// ---------------------------------------------------------------------------
// Minutes and hours, on a paused clock
// ---------------------------------------------------------------------------

const MOCK_BASE: &str = "https://aio.example.com";

/// A public AIOStreams answered from memory. For every title it lists the
/// streams in `names`. A playback link redirects to the engine, and the
/// engine serves the film.
#[derive(Clone)]
struct MemoryAio {
    names: Arc<Vec<String>>,
    /// Paths of buffered requests (listings, playback links, probes).
    sent: Arc<Mutex<Vec<String>>>,
    /// Paths of streamed requests (ranges).
    streamed: Arc<Mutex<Vec<String>>>,
    /// When set, a streamed body sends its first half and then waits here.
    gate: Arc<Mutex<Option<Arc<tokio::sync::Semaphore>>>>,
    /// The engine token version the playback links lead to. A range asked
    /// of an older one gets the stale status.
    version: Arc<Mutex<u32>>,
    stale_status: Arc<Mutex<u16>>,
    /// What a stream's playback link answers instead of leading to the
    /// engine.
    links: Arc<Mutex<HashMap<String, MemoryLink>>>,
    /// The address every buffered answer claims to come from.
    peer: Arc<Mutex<Option<IpAddr>>>,
    /// The address each streamed request was pinned to.
    pins: Arc<Mutex<Vec<Option<IpAddr>>>>,
}

#[derive(Clone)]
enum MemoryLink {
    Clip(&'static str),
    /// A status, with a `Retry-After`.
    Status(u16, &'static str),
}

impl MemoryAio {
    fn new(names: &[String]) -> Self {
        Self {
            names: Arc::new(names.to_vec()),
            sent: Arc::default(),
            streamed: Arc::default(),
            gate: Arc::default(),
            version: Arc::new(Mutex::new(1)),
            stale_status: Arc::new(Mutex::new(403)),
            links: Arc::default(),
            peer: Arc::default(),
            pins: Arc::default(),
        }
    }

    fn answer_from(&self, peer: &str) {
        *self.peer.lock().unwrap() = Some(peer.parse().unwrap());
    }

    /// Every target resolved so far goes stale.
    fn expire(&self) {
        *self.version.lock().unwrap() += 1;
    }

    fn stale_with(&self, status: u16) {
        *self.stale_status.lock().unwrap() = status;
    }

    fn link(&self, name: &str, answer: Option<MemoryLink>) {
        let mut links = self.links.lock().unwrap();
        match answer {
            Some(answer) => links.insert(name.to_string(), answer),
            None => links.remove(name),
        };
    }

    async fn host(&self) -> (PluginHost, TempDir) {
        self.host_with(false).await
    }

    async fn host_with(&self, allow_private_network: bool) -> (PluginHost, TempDir) {
        let dir = empty_plugin_dir();
        let secret = AddonSecret {
            url: format!("{MOCK_BASE}/{ADDON_SENTINEL}/manifest.json"),
            allow_private_network,
            ..Default::default()
        };
        let host = PluginHost::load_from_dir_with_transport(
            &dir.0,
            with_addon("aio", secret),
            Arc::new(self.clone()),
        )
        .await
        .unwrap();
        (host, dir)
    }

    /// Requests made to the playback link of stream `name`.
    fn asked(&self, name: &str) -> usize {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|path| {
                path.starts_with("/api/v1/debrid/playback/") && path.ends_with(&format!("/{name}"))
            })
            .count()
    }

    fn ranges(&self) -> usize {
        self.streamed.lock().unwrap().len()
    }

    /// From now on a streamed body stops halfway until the returned gate
    /// gets a permit.
    fn gate_bodies(&self) -> Arc<tokio::sync::Semaphore> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *self.gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    fn ungate_bodies(&self) {
        *self.gate.lock().unwrap() = None;
    }
}

impl HttpTransport for MemoryAio {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let path = req.url.path().to_string();
        self.sent.lock().unwrap().push(path.clone());
        let names = self.names.clone();
        let version = *self.version.lock().unwrap();
        let links = self.links.lock().unwrap().clone();
        Box::pin(async move {
            let head = |status: u16, headers: &[(&str, String)]| {
                Ok(OutboundResponse {
                    status,
                    headers: headers
                        .iter()
                        .map(|(n, v)| (n.to_string(), v.clone()))
                        .collect(),
                    body: Vec::new(),
                })
            };
            if let Some(imdb) = path
                .strip_prefix(&format!("/{ADDON_SENTINEL}/stream/movie/"))
                .and_then(|id| id.strip_suffix(".json"))
            {
                return Ok(OutboundResponse {
                    status: 200,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: listing(MOCK_BASE, imdb, &names).into_bytes(),
                });
            }
            if let Some(rest) = path.strip_prefix("/api/v1/debrid/playback/") {
                let params: Vec<&str> = rest.split('/').collect();
                return match links.get(params[4]) {
                    Some(MemoryLink::Clip(clip)) => {
                        head(302, &[("location", format!("/static/{clip}.mp4"))])
                    }
                    Some(MemoryLink::Status(status, retry_after)) => {
                        head(*status, &[("retry-after", retry_after.to_string())])
                    }
                    None => {
                        let location = engine_path(params[3], params[4], version);
                        head(302, &[("location", location)])
                    }
                };
            }
            if path.starts_with("/api/v1/engine/stream/") {
                return head(
                    206,
                    &[
                        ("content-range", format!("bytes 0-0/{FILM_BYTES}")),
                        ("content-type", "video/x-matroska".to_string()),
                    ],
                );
            }
            head(404, &[])
        })
    }

    fn send_headers_no_redirect_with_peer(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, Result<(OutboundResponse, Option<IpAddr>), String>> {
        let (sent, peer) = (self.send(req), *self.peer.lock().unwrap());
        Box::pin(async move {
            let mut response = sent.await?;
            response.body = Vec::new();
            Ok((response, peer))
        })
    }

    /// Answered as from the address it was held to, unless the mock was
    /// told to claim another.
    fn send_headers_no_redirect_pinned(
        &self,
        req: OutboundRequest,
        pin: IpAddr,
    ) -> BoxFuture<'static, Result<(OutboundResponse, Option<IpAddr>), String>> {
        let (sent, peer) = (self.send(req), *self.peer.lock().unwrap());
        Box::pin(async move {
            let mut response = sent.await?;
            response.body = Vec::new();
            Ok((response, peer.or(Some(pin))))
        })
    }

    fn open_stream(
        &self,
        req: StreamRequest,
    ) -> BoxFuture<'static, Result<StreamResponse, StreamError>> {
        self.pins.lock().unwrap().push(req.pin);
        self.streamed
            .lock()
            .unwrap()
            .push(req.url.path().to_string());
        let gate = self.gate.lock().unwrap().clone();
        let current = format!(".v{}/", *self.version.lock().unwrap());
        let stale_status = *self.stale_status.lock().unwrap();
        Box::pin(async move {
            // A target from before the last expiry.
            if !req.url.path().contains(&current) {
                return Ok(StreamResponse {
                    status: stale_status,
                    headers: Vec::new(),
                    peer: None,
                    body: ByteStream::empty(),
                });
            }
            let range = req
                .headers
                .iter()
                .find(|(name, _)| name == "range")
                .and_then(|(_, value)| value.strip_prefix("bytes="))
                .and_then(|value| value.split_once('-'))
                .and_then(|(first, last)| Some((first.parse().ok()?, last.parse().ok()?)));
            let Some((first, last)): Option<(u64, u64)> = range else {
                return Err(StreamError::Network);
            };
            let body = film(first, last);
            let half = body.len() / 2;
            let (head, tail) = (body[..half].to_vec(), body[half..].to_vec());
            let chunks = futures::stream::unfold(
                (Some(head), Some(tail), gate),
                |(head, tail, gate)| async move {
                    if let Some(head) = head {
                        return Some((Ok(head.into()), (None, tail, gate)));
                    }
                    let tail = tail?;
                    if let Some(gate) = &gate {
                        gate.acquire().await.unwrap().forget();
                    }
                    Some((Ok(tail.into()), (None, None, gate)))
                },
            );
            Ok(StreamResponse {
                status: 206,
                headers: vec![(
                    "content-range".into(),
                    format!("bytes {first}-{last}/{FILM_BYTES}"),
                )],
                peer: None,
                body: ByteStream::new(chunks),
            })
        })
    }
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| name.to_string()).collect()
}

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);

/// A named addon under the private-network opt-in is only relayed when its
/// range requests can be kept on the address that answered the resolve. A
/// transport that cannot say which address that was gets no relay.
#[tokio::test]
async fn a_named_private_addon_whose_address_is_unknown_is_not_relayed() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host_with(true).await;
    let id = ticket(&host, &fresh_title(), "film").await;
    let err = host.resolve_playback(&id).await.unwrap_err();
    assert_eq!(err, PlaybackError::Addon(AddonError::Network));
    assert_names_nothing(MOCK_BASE, &shown(err));
    assert_eq!(mock.ranges(), 0);

    // The same addon without the opt-in is held to public addresses by
    // its transport, and needs no pin.
    let (host, _dir) = mock.host().await;
    let relay = play(&host, "film").await;
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
}

/// A press of play inside ten minutes of the last one gets the same relay
/// without asking the addon. One after that asks again and gets a relay of
/// its own. The first viewer's keeps playing: the body it had open reads on
/// to its end.
#[tokio::test]
async fn a_second_play_after_ten_minutes_leaves_the_first_body_intact() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let id = ticket(&host, &fresh_title(), "film").await;
    let first = relay_of(host.resolve_playback(&id).await.unwrap());

    // The first viewer is in the middle of a range.
    let gate = mock.gate_bodies();
    let mut watching = open(&host, &first, 0, 1999).await.unwrap();
    let mut seen = watching.body.next().await.unwrap().unwrap().to_vec();
    mock.ungate_bodies();

    tokio::time::advance(9 * MINUTE).await;
    let same = relay_of(host.resolve_playback(&id).await.unwrap());
    assert_eq!(same.id(), first.id());
    assert_eq!(mock.asked("film"), 1, "reused without asking the addon");

    tokio::time::advance(2 * MINUTE).await;
    let second = relay_of(host.resolve_playback(&id).await.unwrap());
    assert_ne!(second.id(), first.id(), "a relay of its own");
    assert_eq!(mock.asked("film"), 2);
    assert!(host.relay_is_live(&first) && host.relay_is_live(&second));
    assert_eq!(bytes(&host, &second, 0, 99).await, film(0, 99));

    // The first viewer's body was not touched, and neither was its relay.
    gate.add_permits(1);
    let (rest, err) = read(watching).await;
    assert_eq!(err, None);
    seen.extend_from_slice(&rest);
    assert_eq!(seen, film(0, 1999));
    assert_eq!(bytes(&host, &first, 2000, 2999).await, film(2000, 2999));
    assert_eq!(mock.asked("film"), 2);
}

/// A relay lasts six hours from the last press of play on it. After that
/// it opens nothing, though a body opened in time reads on to its end.
#[tokio::test]
async fn a_relay_lives_six_hours_from_the_last_press_of_play() {
    let mock = MemoryAio::new(&names(&["film", "second"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let pressed_once = play(&host, "second").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());

    // Pressed again five minutes in: its six hours start over.
    tokio::time::advance(5 * MINUTE).await;
    assert_eq!(
        relay_of(host.resolve_playback(&id).await.unwrap()).id(),
        relay.id()
    );
    tokio::time::advance(6 * HOUR - 4 * MINUTE).await;
    assert!(!host.relay_is_live(&pressed_once), "six hours and a minute");
    assert!(
        host.relay_is_live(&relay),
        "five hours and fifty-six minutes"
    );
    let gate = mock.gate_bodies();
    let mut reading = open(&host, &relay, 0, 1999).await.unwrap();
    let mut seen = reading.body.next().await.unwrap().unwrap().to_vec();

    tokio::time::advance(5 * MINUTE).await;
    assert!(!host.relay_is_live(&relay));
    assert!(host.lookup_relay(&relay.id()).is_none());
    let before = mock.ranges();
    assert_eq!(
        open(&host, &relay, 0, 99).await.unwrap_err(),
        PlaybackError::Expired
    );
    assert_eq!(mock.ranges(), before, "an expired relay asks nothing");
    // The body that was open reads on.
    gate.add_permits(1);
    let (rest, err) = read(reading).await;
    assert_eq!(err, None);
    seen.extend_from_slice(&rest);
    assert_eq!(seen, film(0, 1999));
}

/// The registry holds 256 relays. With every one of them opened (a file
/// someone may be watching), the next play is refused as busy: nothing is
/// evicted to make room. The refused ticket then answers by itself for half
/// a minute, because asking the addon again may cost a download.
#[tokio::test]
async fn a_full_registry_refuses_a_new_play_before_evicting_a_watched_file() {
    const CAPACITY: usize = 256;
    let all: Vec<String> = (0..150).map(|n| format!("s{n}")).collect();
    let mock = MemoryAio::new(&all);
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let (one, two) = (fresh_title(), fresh_title());
    let tickets_of = |streams: Vec<StreamCandidate>| -> Vec<String> {
        streams
            .into_iter()
            .filter(|s| PluginHost::is_playback_stream(&s.id))
            .map(|s| s.id)
            .collect()
    };
    let mut tickets = tickets_of(scrape(&host, &one).await);
    tickets.extend(tickets_of(scrape(&host, &two).await));
    assert_eq!(tickets.len(), 300);

    let mut relays = Vec::new();
    for id in &tickets[..CAPACITY] {
        let relay = relay_of(host.resolve_playback(id).await.unwrap());
        assert_eq!(bytes(&host, &relay, 0, 9).await, film(0, 9));
        relays.push(relay);
    }
    let asked = || mock.sent.lock().unwrap().len();

    let before = asked();
    let refused = &tickets[CAPACITY];
    assert_eq!(
        host.resolve_playback(refused).await.unwrap_err(),
        PlaybackError::Busy
    );
    assert!(asked() > before, "the addon was asked before room ran out");
    assert!(relays.iter().all(|relay| host.relay_is_live(relay)));

    // Pressed again at once, and for half a minute: answered here.
    let before = asked();
    tokio::time::advance(Duration::from_secs(29)).await;
    assert_eq!(
        host.resolve_playback(refused).await.unwrap_err(),
        PlaybackError::Busy
    );
    assert_eq!(asked(), before, "the ticket answers by itself");

    // Hours later the registry is still full of files that were opened:
    // they outlast any number of new plays.
    tokio::time::advance(5 * HOUR).await;
    assert_eq!(
        host.resolve_playback(&tickets[CAPACITY + 1])
            .await
            .unwrap_err(),
        PlaybackError::Busy
    );
    assert!(relays.iter().all(|relay| host.relay_is_live(relay)));

    // Past their six hours they are gone, and there is room again. The
    // tickets are six hours old as well by now, so the search is run again:
    // the same links get the same ids.
    tokio::time::advance(HOUR + MINUTE).await;
    assert!(relays.iter().all(|relay| !host.relay_is_live(relay)));
    assert_eq!(
        host.resolve_playback(&tickets[CAPACITY + 2])
            .await
            .unwrap_err(),
        PlaybackError::Expired
    );
    scrape(&host, &two).await;
    let fresh = relay_of(host.resolve_playback(&tickets[CAPACITY + 2]).await.unwrap());
    assert!(host.relay_is_live(&fresh));
}

/// A relay nobody opened in the ten minutes after its play was pressed is
/// not being watched: when the registry is full, the stalest of those makes
/// room. One that was opened stays.
#[tokio::test]
async fn a_relay_nobody_opened_makes_room_when_the_registry_is_full() {
    const CAPACITY: usize = 256;
    let all: Vec<String> = (0..150).map(|n| format!("s{n}")).collect();
    let mock = MemoryAio::new(&all);
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let mut tickets = Vec::new();
    for title in [fresh_title(), fresh_title()] {
        tickets.extend(
            scrape(&host, &title)
                .await
                .into_iter()
                .filter(|s| PluginHost::is_playback_stream(&s.id))
                .map(|s| s.id),
        );
    }
    let mut relays = Vec::new();
    for id in &tickets[..CAPACITY] {
        relays.push(relay_of(host.resolve_playback(id).await.unwrap()));
        // A second apart, so "stalest" names one relay.
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    // Only the very first was ever opened.
    assert_eq!(bytes(&host, &relays[0], 0, 9).await, film(0, 9));

    // Inside the ten minutes nothing may be evicted: any of them might be
    // about to be opened.
    assert_eq!(
        host.resolve_playback(&tickets[CAPACITY]).await.unwrap_err(),
        PlaybackError::Busy
    );
    assert!(relays.iter().all(|relay| host.relay_is_live(relay)));

    // Ten minutes after the second relay's play was pressed, it is the
    // stalest one nobody opened.
    tokio::time::advance(10 * MINUTE - Duration::from_secs(CAPACITY as u64 - 1)).await;
    let admitted = relay_of(host.resolve_playback(&tickets[CAPACITY + 1]).await.unwrap());
    assert!(host.relay_is_live(&admitted));
    assert!(host.relay_is_live(&relays[0]), "the opened one stays");
    assert!(
        !host.relay_is_live(&relays[1]),
        "the stalest unopened one went"
    );
    assert!(relays[2..].iter().all(|relay| host.relay_is_live(relay)));
    assert_eq!(
        open(&host, &relays[1], 0, 9).await.unwrap_err(),
        PlaybackError::Expired
    );
}

/// A relay asks its playback link for a new target at most once in ten
/// minutes and twice in its life: each time can cost what a press of play
/// costs. Past that, a stale target's answer stands.
#[tokio::test]
async fn a_relay_refreshes_at_most_once_in_ten_minutes_and_twice_in_its_life() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let relay = play(&host, "film").await;
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    assert_eq!(mock.asked("film"), 1);
    let account = PlaybackError::Refused(Refusal::Account);
    let gone = PlaybackError::Refused(Refusal::SourceGone);

    // Stale: refreshed, and the range is served by the new target.
    mock.expire();
    assert_eq!(bytes(&host, &relay, 100, 199).await, film(100, 199));
    assert_eq!(mock.asked("film"), 2);

    // Stale again a minute later: too soon to ask again.
    tokio::time::advance(MINUTE).await;
    mock.expire();
    assert_eq!(open(&host, &relay, 0, 99).await.unwrap_err(), account);
    tokio::time::advance(8 * MINUTE + 59 * Duration::from_secs(1)).await;
    assert_eq!(open(&host, &relay, 0, 99).await.unwrap_err(), account);
    assert_eq!(mock.asked("film"), 2);
    assert!(host.relay_is_live(&relay), "stale is not gone");

    // Ten minutes after the first refresh, the second.
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(bytes(&host, &relay, 200, 299).await, film(200, 299));
    assert_eq!(mock.asked("film"), 3);

    // There is no third, however long it waits.
    mock.expire();
    mock.stale_with(404);
    for _ in 0..3 {
        tokio::time::advance(11 * MINUTE).await;
        assert_eq!(open(&host, &relay, 0, 99).await.unwrap_err(), gone);
    }
    assert_eq!(mock.asked("film"), 3);
}

/// Each of the four statuses that mean "this target is no longer good"
/// sends the relay back to its playback link.
#[tokio::test]
async fn any_stale_status_triggers_a_refresh() {
    for status in [401, 403, 404, 410] {
        let mock = MemoryAio::new(&names(&["film"]));
        let (host, _dir) = mock.host().await;
        let relay = play(&host, "film").await;
        mock.expire();
        mock.stale_with(status);
        assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99), "{status}");
        assert_eq!(mock.asked("film"), 2, "{status}");
    }
}

/// A refresh is limited the way a press of play is. While the addon cools
/// down after a rate limit it is not asked, and that costs the relay none
/// of its two refreshes.
#[tokio::test]
async fn a_refresh_waits_out_the_addons_rate_limit_cool_down() {
    let mock = MemoryAio::new(&names(&["film", "limited"]));
    mock.link("limited", Some(MemoryLink::Status(429, "120")));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let film_ticket = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&film_ticket).await.unwrap());
    let limited = PlaybackError::Refused(Refusal::RateLimited);

    // Another of the addon's links says it is rate limited, for 120 s.
    let other = ticket(&host, &title, "limited").await;
    assert_eq!(host.resolve_playback(&other).await.unwrap_err(), limited);

    mock.expire();
    for _ in 0..3 {
        assert_eq!(open(&host, &relay, 0, 99).await.unwrap_err(), limited);
        tokio::time::advance(30 * Duration::from_secs(1)).await;
    }
    assert_eq!(mock.asked("film"), 1, "answered here, the addon not asked");
    assert!(host.relay_is_live(&relay));

    // Cooled down: the refresh goes out, and the relay still has both.
    tokio::time::advance(31 * Duration::from_secs(1)).await;
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    assert_eq!(mock.asked("film"), 2);
    tokio::time::advance(10 * MINUTE).await;
    mock.expire();
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    assert_eq!(mock.asked("film"), 3);
}

/// A refresh that fails is a failed resolve for its title, like a failed
/// play: with another one inside five minutes, the title's budget is spent
/// and the addon is not asked about it again for a while.
#[tokio::test]
async fn a_failed_refresh_is_charged_to_the_titles_retry_budget() {
    let mock = MemoryAio::new(&names(&["film", "gone", "third"]));
    mock.link("gone", Some(MemoryLink::Clip("download_failed")));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let film_ticket = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&film_ticket).await.unwrap());
    let gone = PlaybackError::Refused(Refusal::SourceGone);

    // One failed play of the title.
    let failing = ticket(&host, &title, "gone").await;
    assert_eq!(host.resolve_playback(&failing).await.unwrap_err(), gone);

    // The relay's target goes stale and its refresh fails: the second.
    mock.expire();
    mock.link("film", Some(MemoryLink::Clip("download_failed")));
    assert_eq!(open(&host, &relay, 0, 99).await.unwrap_err(), gone);
    assert_eq!(mock.asked("film"), 2);

    // A third resolve for the title is answered without asking.
    let third = ticket(&host, &title, "third").await;
    assert_eq!(
        host.resolve_playback(&third).await.unwrap_err(),
        PlaybackError::RetryPaused
    );
    assert_eq!(mock.asked("third"), 0);
    assert!(
        host.relay_is_live(&relay),
        "a failed refresh is not a changed file"
    );
}

/// A refresh for a title whose retry budget is already spent is answered
/// here: the addon is not asked, and the relay keeps both of its refreshes
/// for when it may ask again.
#[tokio::test]
async fn a_refresh_is_paused_while_the_titles_retry_budget_is_spent() {
    let mock = MemoryAio::new(&names(&["film", "gone", "lost"]));
    mock.link("gone", Some(MemoryLink::Clip("download_failed")));
    mock.link("lost", Some(MemoryLink::Clip("no_matching_file")));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let film_ticket = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&film_ticket).await.unwrap());
    let gone = PlaybackError::Refused(Refusal::SourceGone);

    // Two failed plays of the title spend its budget.
    for name in ["gone", "lost"] {
        let id = ticket(&host, &title, name).await;
        assert_eq!(host.resolve_playback(&id).await.unwrap_err(), gone);
    }

    mock.expire();
    for _ in 0..2 {
        assert_eq!(
            open(&host, &relay, 0, 99).await.unwrap_err(),
            PlaybackError::RetryPaused
        );
    }
    assert_eq!(mock.asked("film"), 1, "the addon was not asked");
    assert!(host.relay_is_live(&relay));

    // The five minutes pass, and the relay has both refreshes left.
    tokio::time::advance(5 * MINUTE).await;
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    assert_eq!(mock.asked("film"), 2);
    tokio::time::advance(10 * MINUTE).await;
    mock.expire();
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    assert_eq!(mock.asked("film"), 3);
}

/// For an addon named on a private network, every range request carries the
/// address that answered the resolve. A refresh answered from that address
/// goes through; one answered from another is another source, and the relay
/// ends rather than follow the name to a different machine.
#[tokio::test]
async fn a_refresh_answered_from_another_address_ends_a_pinned_relay() {
    let mock = MemoryAio::new(&names(&["film"]));
    mock.answer_from("192.168.7.20");
    let (host, _dir) = mock.host_with(true).await;
    tokio::time::pause();
    let relay = play(&host, "film").await;
    let pinned: Option<IpAddr> = Some("192.168.7.20".parse().unwrap());
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));

    mock.expire();
    assert_eq!(bytes(&host, &relay, 100, 199).await, film(100, 199));
    assert_eq!(mock.asked("film"), 2);
    let pins = mock.pins.lock().unwrap().clone();
    assert_eq!(pins.len(), 3, "a range, a stale answer, the range again");
    assert!(pins.iter().all(|pin| *pin == pinned), "{pins:?}");

    // The name now leads to another machine on the home network.
    mock.answer_from("192.168.7.99");
    tokio::time::advance(10 * MINUTE).await;
    mock.expire();
    let err = open(&host, &relay, 0, 99).await.unwrap_err();
    assert_eq!(err, PlaybackError::SourceChanged);
    assert!(!host.relay_is_live(&relay));
    let pins = mock.pins.lock().unwrap().clone();
    assert!(
        pins.iter().all(|pin| *pin == pinned),
        "no range was ever asked of the other address: {pins:?}"
    );
}
