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
    OutboundRequest, OutboundResponse, PlaybackError, PluginHost, Refusal, RelayBodyError,
    RelayHold, RelayId, RelaySpan, SecretConfig, SelfServedKind, StreamError, StreamRequest,
    StreamResponse, Unsupported,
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
    /// The right bytes under two `ETag` headers, or under one that is not
    /// quoted.
    TwoTags,
    UnquotedTag,
    /// The right bytes under a strong `ETag` of two bytes that are not
    /// text: `0xff` and this one.
    BinaryTag(u8),
    /// The right span of a file two terabytes long.
    HugeTotal,
    /// A chunked body that also declares the span's length, and then
    /// sends five bytes more than that.
    BothLengths,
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
    /// A redirect to AIOStreams' own proxy, which serves the file itself
    /// and hides what is behind it.
    Proxy,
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
    /// The proxy's targets have expired: it answers 403.
    stale_proxy: std::sync::atomic::AtomicBool,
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
            stale_proxy: std::sync::atomic::AtomicBool::new(false),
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

    /// Whether the proxy's targets have expired: it answers 403 while they
    /// have, and the engine is not affected.
    fn stale_proxy(&self, stale: bool) {
        self.shared.stale_proxy.store(stale, Ordering::Relaxed);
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
                Link::Proxy => format!("/api/v1/proxy/{TARGET_SENTINEL}.{imdb}/{name}"),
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
        if let Some(rest) = path.strip_prefix("/api/v1/proxy/") {
            if self.stale_proxy.load(Ordering::Relaxed) {
                return reply(&mut socket, "403 Forbidden", &[], b"expired").await;
            }
            // <token>/<name>
            let name = rest.rsplit('/').next().unwrap_or("proxy");
            return self.serve_film(name, None, range, socket).await;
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
            Engine::TwoTags => {
                headers.push(("ETag", "\"a-second-tag\"".to_string()));
                reply(&mut socket, partial, &headers, &body).await
            }
            Engine::UnquotedTag => {
                headers[2] = ("ETag", "no-quotes-around-it".to_string());
                reply(&mut socket, partial, &headers, &body).await
            }
            Engine::BinaryTag(byte) => {
                headers.truncate(2);
                let mut out = format!("HTTP/1.1 {partial}\r\nContent-Length: {span}\r\n");
                for (name, value) in &headers {
                    out.push_str(&format!("{name}: {value}\r\n"));
                }
                let mut out = out.into_bytes();
                out.extend_from_slice(b"Connection: close\r\nETag: \"\xff");
                out.push(byte);
                out.extend_from_slice(b"\"\r\n\r\n");
                out.extend_from_slice(&body);
                let _ = socket.write_all(&out).await;
            }
            Engine::HugeTotal => {
                headers[0] = content_range(first, last, 2 << 40);
                reply(&mut socket, partial, &headers, &body).await
            }
            Engine::BothLengths => {
                headers.push(("Content-Length", span.to_string()));
                let mut out = chunked_head(&headers).into_bytes();
                out.extend(chunk(&body));
                out.extend(chunk(b"extra"));
                out.extend_from_slice(b"0\r\n\r\n");
                let _ = socket.write_all(&out).await;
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

/// The relay a press of play was answered with, held for good: a TV that
/// never says it stopped. Most tests here are about a relay somebody is
/// playing, and such a relay lives six hours from its last press. Tests
/// about what a stop does keep the hold instead ([`held_relay_of`]).
fn relay_of(played: AddonPlayback) -> AddonRelay {
    let (relay, hold) = held_relay_of(played);
    std::mem::forget(hold);
    relay
}

/// The relay a press of play was answered with, and that press's hold.
fn held_relay_of(played: AddonPlayback) -> (AddonRelay, RelayHold) {
    match played {
        AddonPlayback::Relay(relay, hold) => (relay, hold),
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
    assert_eq!(aio.asked("torrent"), 1, "the playback link was asked");
    assert_eq!(
        aio.hits("/api/v1/engine/stream/"),
        0,
        "the engine was not: one request could be what starts the download"
    );
    // The ticket answers by itself from now on.
    assert_eq!(
        host.resolve_playback(&torrent).await.unwrap_err(),
        PlaybackError::P2pRefused
    );
    assert_eq!(aio.asked("torrent"), 1);
    assert_eq!(aio.hits("/api/v1/engine/stream/"), 0);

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

/// A link made for a torrent can lead to AIOStreams' proxy, which hides what
/// is behind it: that is relayed. When the proxy's target goes stale and the
/// link then leads to the engine, the refresh is refused before the redirect
/// is followed, as a first resolve would be. The engine is never asked, and
/// the relay is over: it does not go on as an engine torrent the host never
/// allowed.
#[tokio::test]
async fn a_refresh_that_would_land_on_the_engine_with_a_torrent_asks_the_engine_nothing() {
    let (aio, host, _dir) = fake_aio_host().await;
    let title = fresh_title();
    aio.link("torrent", Link::Proxy);
    let id = ticket(&host, &title, "torrent").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());
    assert_eq!(relay.kind(), SelfServedKind::Proxy);
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));

    // The proxy's target expires, and the link now leads to the engine.
    aio.stale_proxy(true);
    aio.link("torrent", Link::Engine);
    let err = open(&host, &relay, 100, 199).await.unwrap_err();
    assert_eq!(err, PlaybackError::SourceChanged);
    assert_names_nothing(aio.origin(), &shown(err));
    assert_eq!(aio.asked("torrent"), 2, "the refresh asked the link");
    assert_eq!(
        aio.hits("/api/v1/engine/stream/"),
        0,
        "and stopped at its redirect to the engine"
    );
    assert!(!host.relay_is_live(&relay), "the relay is over");
    let before = aio.arrivals();
    assert_eq!(
        open(&host, &relay, 100, 199).await.unwrap_err(),
        PlaybackError::SourceChanged
    );
    assert_eq!(aio.arrivals(), before, "an ended relay asks for nothing");

    // The next press is refused the way a first one is, engine unasked.
    assert_eq!(
        host.resolve_playback(&id).await.unwrap_err(),
        PlaybackError::P2pRefused
    );
    assert_eq!(aio.hits("/api/v1/engine/stream/"), 0);

    // With the host's leave, the same refresh installs the engine target.
    let allowed = AddonSecret {
        allow_p2p_engine: true,
        ..aio.secret()
    };
    host.update_secrets(with_addon("aio", allowed));
    let title = fresh_title();
    aio.stale_proxy(false);
    aio.link("torrent", Link::Proxy);
    let id = ticket(&host, &title, "torrent").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());
    assert_eq!(relay.kind(), SelfServedKind::Proxy);
    aio.stale_proxy(true);
    aio.link("torrent", Link::Engine);
    assert_eq!(bytes(&host, &relay, 100, 199).await, film(100, 199));
    assert_eq!(
        aio.hits("/api/v1/engine/stream/"),
        2,
        "the refresh's one byte, and the range"
    );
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

/// A relay resolved from an answer without a tag is held to the first
/// strong tag a later answer carries, and to no other after it. (A tag
/// that first showed up after the resolve used to be compared with
/// nothing, so the file could change under the relay.)
#[tokio::test]
async fn a_tag_first_seen_on_a_range_is_the_one_the_relay_is_held_to() {
    let (aio, host, _dir) = fake_aio_host().await;
    aio.engine("film", Engine::NoTag);
    let relay = play(&host, "film").await;
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));

    // The first tag any answer carries.
    aio.engine("film", Engine::Film);
    assert_eq!(bytes(&host, &relay, 100, 199).await, film(100, 199));
    // An answer without one is still the file: its size says so.
    aio.engine("film", Engine::NoTag);
    assert_eq!(bytes(&host, &relay, 200, 299).await, film(200, 299));
    assert!(host.relay_is_live(&relay));

    // Another tag is another file.
    aio.engine("film", Engine::OtherTag);
    let err = open(&host, &relay, 300, 399).await.unwrap_err();
    assert_eq!(err, PlaybackError::SourceChanged);
    assert!(!host.relay_is_live(&relay));
    aio.engine("film", Engine::Film);
    let before = aio.arrivals();
    assert_eq!(
        open(&host, &relay, 300, 399).await.unwrap_err(),
        PlaybackError::SourceChanged
    );
    assert_eq!(aio.arrivals(), before, "nothing is asked again");
    assert_eq!(aio.asked("film"), 1);
}

/// An `ETag` that cannot be read as one tag is not "no tag". Two of them,
/// or one without its quotes, fail the answer they came with: that range
/// is not served, and a stream that starts that way is not relayed at all.
/// (Both used to pass as an answer that made no promise, and so matched
/// any file.)
#[tokio::test]
async fn an_answer_whose_tag_cannot_be_read_is_refused() {
    let (aio, host, _dir) = fake_aio_host().await;
    let relay = play(&host, "film").await;
    let failed = PlaybackError::Refused(Refusal::Failed);
    for mode in [Engine::TwoTags, Engine::UnquotedTag] {
        aio.engine("film", mode.clone());
        let err = open(&host, &relay, 4096, 8191).await.unwrap_err();
        assert_eq!(err, failed, "{mode:?}");
        assert_names_nothing(aio.origin(), &shown(err));
        assert!(
            host.relay_is_live(&relay),
            "{mode:?}: that answer's failure"
        );
    }
    aio.engine("film", Engine::Film);
    assert_eq!(bytes(&host, &relay, 4096, 8191).await, film(4096, 8191));

    for mode in [Engine::TwoTags, Engine::UnquotedTag] {
        aio.engine("second", mode.clone());
        let id = ticket(&host, &fresh_title(), "second").await;
        let err = host.resolve_playback(&id).await.map(|_| ()).unwrap_err();
        assert_eq!(err, failed, "{mode:?}");
    }
}

/// A tag is opaque bytes, and they need not be text. Two tags that differ
/// only in a byte that is not text are two tags. (Such bytes used to be
/// replaced on the way in, which made every such tag look like no tag at
/// all.)
#[tokio::test]
async fn tags_that_differ_in_a_byte_that_is_not_text_are_different_files() {
    let (aio, host, _dir) = fake_aio_host().await;
    aio.engine("film", Engine::BinaryTag(0xfe));
    let relay = play(&host, "film").await;
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    assert!(host.relay_is_live(&relay));

    aio.engine("film", Engine::BinaryTag(0xfd));
    let err = open(&host, &relay, 100, 199).await.unwrap_err();
    assert_eq!(err, PlaybackError::SourceChanged);
    assert!(!host.relay_is_live(&relay));
}

/// A total no file has is not a size to go by, at the resolve or on a
/// range.
#[tokio::test]
async fn a_total_past_a_terabyte_is_refused() {
    let (aio, host, _dir) = fake_aio_host().await;
    let relay = play(&host, "film").await;
    let failed = PlaybackError::Refused(Refusal::Failed);
    aio.engine("film", Engine::HugeTotal);
    let err = open(&host, &relay, 4096, 8191).await.unwrap_err();
    assert_eq!(err, failed);
    assert!(host.relay_is_live(&relay));
    aio.engine("film", Engine::Film);
    assert_eq!(bytes(&host, &relay, 4096, 8191).await, film(4096, 8191));

    aio.engine("second", Engine::HugeTotal);
    let id = ticket(&host, &fresh_title(), "second").await;
    let err = host.resolve_playback(&id).await.map(|_| ()).unwrap_err();
    assert_eq!(err, failed);
}

/// An answer that frames its body two ways at once, with a length and in
/// chunks, is not one whose length is believed. The production transport
/// keeps only the chunked framing (HTTP says it wins), so the relay reads
/// the body to its real end: bytes past the span are an overrun, not left
/// unread on the strength of the length. (The same head handed over with
/// both headers still in it is refused outright; `judge_range` has that
/// case.)
#[tokio::test]
async fn a_body_framed_two_ways_is_read_to_its_real_end() {
    let (aio, host, _dir) = fake_aio_host().await;
    let relay = play(&host, "film").await;
    aio.engine("film", Engine::BothLengths);
    let opened = open(&host, &relay, 4096, 8191).await.unwrap();
    let (got, err) = read(opened).await;
    assert_eq!(err, Some(RelayBodyError::Overrun));
    assert_eq!(got, film(4096, 8191), "the span's own bytes came first");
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

/// How the in-memory engine answers a range request.
#[derive(Clone, Debug, PartialEq)]
enum Range {
    /// The bytes asked for, under the file's tag if it has one.
    Film,
    /// Correct range headers and an immediate EOF.
    EmptyBody,
    /// Correct range headers, followed by a permanently silent body.
    IdleBody,
    /// The right bytes of a file of another size.
    OtherTotal,
    /// The right bytes under this tag.
    Tagged(&'static str),
    Redirect(&'static str),
    Status(u16),
    /// A 429 that asks to be left alone for this long.
    RateLimited(&'static str),
    /// No answer at all: the connection failed.
    Unreachable,
}

/// A public AIOStreams answered from memory. For every title it lists the
/// streams in `names`. A playback link redirects to the engine, and the
/// engine serves the film.
///
/// Answers can be held back and let go one at a time, so a test decides the
/// order things happen in without waiting for anything.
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
    /// The address each probe was held to (`None`: wherever the name
    /// leads).
    probe_pins: Arc<Mutex<Vec<Option<IpAddr>>>>,
    /// The strong tag the file is served under, on probes and ranges.
    tag: Arc<Mutex<Option<&'static str>>>,
    /// How the target the links lead to now answers a range.
    current: Arc<Mutex<Range>>,
    /// How a target that has been replaced does. `None`: with the stale
    /// status.
    replaced: Arc<Mutex<Option<Range>>>,
    /// This many of the next range requests get no answer until `parked`
    /// has a permit for them. What the answer is, is decided then.
    park: Arc<Mutex<usize>>,
    parked: Arc<tokio::sync::Semaphore>,
    /// When set, a playback link (or a listing) gets no answer until its
    /// gate has a permit. What the answer is, is decided then.
    link_gate: Arc<Mutex<Option<Arc<tokio::sync::Semaphore>>>>,
    listing_gate: Arc<Mutex<Option<Arc<tokio::sync::Semaphore>>>>,
    /// How many listings, playback links and ranges have been asked for.
    arrived: Arc<tokio::sync::watch::Sender<[usize; 3]>>,
}

#[derive(Clone)]
enum MemoryLink {
    Clip(&'static str),
    /// A status, with a `Retry-After`.
    Status(u16, &'static str),
    /// A redirect to a file of another size on the engine.
    OtherSize,
    /// A redirect to a debrid CDN file.
    Cdn,
}

const MEMORY_CDN: &str = "https://cdn.example-debrid.com/files/Film.mkv";
const LISTINGS: usize = 0;
const LINKS: usize = 1;
const RANGES: usize = 2;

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
            probe_pins: Arc::default(),
            tag: Arc::default(),
            current: Arc::new(Mutex::new(Range::Film)),
            replaced: Arc::default(),
            park: Arc::default(),
            parked: Arc::new(tokio::sync::Semaphore::new(0)),
            link_gate: Arc::default(),
            listing_gate: Arc::default(),
            arrived: Arc::new(tokio::sync::watch::Sender::new([0; 3])),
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

    fn tag(&self, tag: Option<&'static str>) {
        *self.tag.lock().unwrap() = tag;
    }

    /// How the target the links lead to now answers a range from now on.
    fn engine(&self, answer: Range) {
        *self.current.lock().unwrap() = answer;
    }

    /// How a target that has been replaced answers a range from now on.
    fn replaced_engine(&self, answer: Option<Range>) {
        *self.replaced.lock().unwrap() = answer;
    }

    /// The next `count` range requests are held back, unanswered.
    fn park(&self, count: usize) {
        *self.park.lock().unwrap() += count;
    }

    /// Answer `count` of the range requests held back, oldest first.
    fn unpark(&self, count: usize) {
        self.parked.add_permits(count);
    }

    /// From now on a playback link gets no answer until the returned gate
    /// gets a permit.
    fn gate_links(&self) -> Arc<tokio::sync::Semaphore> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *self.link_gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    fn ungate_links(&self) {
        *self.link_gate.lock().unwrap() = None;
    }

    /// The same for a listing.
    fn gate_listings(&self) -> Arc<tokio::sync::Semaphore> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *self.listing_gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    async fn host(&self) -> (PluginHost, TempDir) {
        self.host_with(false).await
    }

    fn secret(&self, allow_private_network: bool) -> AddonSecret {
        AddonSecret {
            url: format!("{MOCK_BASE}/{ADDON_SENTINEL}/manifest.json"),
            allow_private_network,
            ..Default::default()
        }
    }

    async fn host_with(&self, allow_private_network: bool) -> (PluginHost, TempDir) {
        let dir = empty_plugin_dir();
        let host = PluginHost::load_from_dir_with_transport(
            &dir.0,
            with_addon("aio", self.secret(allow_private_network)),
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

    /// Wait until `count` requests of `kind` have been asked for in all.
    /// Nothing here takes time: if the request never comes, the paused
    /// clock runs to the end of this wait and the test fails.
    async fn arrived(&self, kind: usize, count: usize) {
        let mut arrived = self.arrived.subscribe();
        tokio::time::timeout(
            Duration::from_secs(3600),
            arrived.wait_for(|seen| seen[kind] >= count),
        )
        .await
        .expect("the request never arrived")
        .unwrap();
    }

    fn arrivals(&self, kind: usize) -> usize {
        self.arrived.borrow()[kind]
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

    /// The answer to a buffered request, decided when it is given.
    fn answer(&self, path: &str) -> OutboundResponse {
        let head = |status: u16, headers: Vec<(&str, String)>| OutboundResponse {
            status,
            headers: headers
                .into_iter()
                .map(|(n, v)| (n.to_string(), v))
                .collect(),
            body: Vec::new(),
        };
        if let Some(imdb) = path
            .strip_prefix(&format!("/{ADDON_SENTINEL}/stream/movie/"))
            .and_then(|id| id.strip_suffix(".json"))
        {
            return OutboundResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: listing(MOCK_BASE, imdb, &self.names).into_bytes(),
            };
        }
        if let Some(rest) = path.strip_prefix("/api/v1/debrid/playback/") {
            let params: Vec<&str> = rest.split('/').collect();
            let engine = engine_path(params[3], params[4], *self.version.lock().unwrap());
            let location = match self.links.lock().unwrap().get(params[4]) {
                Some(MemoryLink::Clip(clip)) => format!("/static/{clip}.mp4"),
                Some(MemoryLink::Status(status, retry_after)) => {
                    return head(*status, vec![("retry-after", retry_after.to_string())]);
                }
                Some(MemoryLink::OtherSize) => engine.replace("/Film.mkv", ".big/Film.mkv"),
                Some(MemoryLink::Cdn) => MEMORY_CDN.to_string(),
                None => engine,
            };
            return head(302, vec![("location", location)]);
        }
        if path.starts_with("/api/v1/engine/stream/") {
            let total = match path.contains(".big/") {
                true => FILM_BYTES + 4096,
                false => FILM_BYTES,
            };
            let mut headers = vec![
                ("content-range", format!("bytes 0-0/{total}")),
                ("content-type", "video/x-matroska".to_string()),
            ];
            if let Some(tag) = *self.tag.lock().unwrap() {
                headers.push(("etag", tag.to_string()));
            }
            return head(206, headers);
        }
        head(404, Vec::new())
    }
}

impl HttpTransport for MemoryAio {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let path = req.url.path().to_string();
        self.sent.lock().unwrap().push(path.clone());
        let (kind, gate) = if path.starts_with("/api/v1/debrid/playback/") {
            (Some(LINKS), self.link_gate.lock().unwrap().clone())
        } else if path.ends_with(".json") {
            (Some(LISTINGS), self.listing_gate.lock().unwrap().clone())
        } else {
            (None, None)
        };
        if let Some(kind) = kind {
            self.arrived.send_modify(|seen| seen[kind] += 1);
        }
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
        self.probe_pins.lock().unwrap().push(None);
        let (sent, peer) = (self.send(req), *self.peer.lock().unwrap());
        Box::pin(async move { Ok((sent.await?, peer)) })
    }

    /// Answered as from the address it was held to, unless the mock was
    /// told to claim another.
    fn send_headers_no_redirect_pinned(
        &self,
        req: OutboundRequest,
        pin: IpAddr,
    ) -> BoxFuture<'static, Result<(OutboundResponse, Option<IpAddr>), String>> {
        self.probe_pins.lock().unwrap().push(Some(pin));
        let (sent, peer) = (self.send(req), *self.peer.lock().unwrap());
        Box::pin(async move { Ok((sent.await?, peer.or(Some(pin)))) })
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
        let parked = {
            let mut park = self.park.lock().unwrap();
            let parked = *park > 0;
            *park -= usize::from(parked);
            parked
        };
        self.arrived.send_modify(|seen| seen[RANGES] += 1);
        let gate = self.gate.lock().unwrap().clone();
        let this = self.clone();
        Box::pin(async move {
            if parked {
                this.parked.acquire().await.unwrap().forget();
            }
            let current = format!(".v{}/", *this.version.lock().unwrap());
            let answer = if req.url.path().contains(&current) {
                this.current.lock().unwrap().clone()
            } else {
                // A target from before the last expiry.
                let replaced = this.replaced.lock().unwrap().clone();
                replaced.unwrap_or(Range::Status(*this.stale_status.lock().unwrap()))
            };
            let headers = |headers: Vec<(&str, String)>| -> Vec<(String, String)> {
                headers
                    .into_iter()
                    .map(|(n, v)| (n.to_string(), v))
                    .collect()
            };
            let (total, tag) = match answer {
                Range::Status(status) => {
                    return Ok(StreamResponse {
                        status,
                        headers: Vec::new(),
                        peer: None,
                        body: ByteStream::empty(),
                    });
                }
                Range::Redirect(location) => {
                    return Ok(StreamResponse {
                        status: 302,
                        headers: headers(vec![("location", location.to_string())]),
                        peer: None,
                        body: ByteStream::empty(),
                    });
                }
                Range::RateLimited(wait) => {
                    return Ok(StreamResponse {
                        status: 429,
                        headers: headers(vec![("retry-after", wait.to_string())]),
                        peer: None,
                        body: ByteStream::empty(),
                    });
                }
                Range::Unreachable => return Err(StreamError::Network),
                Range::Film | Range::EmptyBody | Range::IdleBody => {
                    (FILM_BYTES, *this.tag.lock().unwrap())
                }
                Range::OtherTotal => (FILM_BYTES + 4096, *this.tag.lock().unwrap()),
                Range::Tagged(tag) => (FILM_BYTES, Some(tag)),
            };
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
            let mut sent = vec![("content-range", format!("bytes {first}-{last}/{total}"))];
            if let Some(tag) = tag {
                sent.push(("etag", tag.to_string()));
            }
            Ok(StreamResponse {
                status: 206,
                headers: headers(sent),
                peer: None,
                body: match answer {
                    Range::EmptyBody => ByteStream::empty(),
                    Range::IdleBody => ByteStream::new(futures::stream::pending()),
                    _ => ByteStream::new(chunks),
                },
            })
        })
    }
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| name.to_string()).collect()
}

/// Let every task that can run, run, without letting any time pass.
async fn settle() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

/// A range being opened and read in a task of its own: what arrived and
/// how it ended, or why it did not open.
type Reading = tokio::task::JoinHandle<Result<(Vec<u8>, Option<RelayBodyError>), PlaybackError>>;

/// An open of `first..=last` in a task of its own, read to its end, with
/// `wait` to get its answer.
fn spawn_open(
    host: &PluginHost,
    relay: &AddonRelay,
    first: u64,
    last: u64,
    wait: Duration,
) -> Reading {
    let (host, relay) = (host.clone(), relay.clone());
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + wait;
        let opened = host.open_relay(&relay, span(first, last), deadline).await?;
        Ok(read(opened).await)
    })
}

const SECOND: Duration = Duration::from_secs(1);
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

/// A viewer who stops gives the press's hold back. The relay is not retired
/// there and then: for the rest of the ten minutes in which its ticket is
/// answered from memory it stays, and pressing play again gets it back
/// without the addon being asked. That press holds it again, for six hours
/// more. Once nobody holds it and the ten minutes are over, it is retired:
/// what is open stops, nothing opens it, and the next press asks the addon.
/// (Stopping used to retire the relay at once, so stopping and pressing
/// play again cost a resolve every time.)
#[tokio::test]
async fn stopping_and_pressing_play_again_inside_ten_minutes_asks_the_addon_nothing() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let (relay, hold) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));

    // Three minutes in, the viewer stops.
    tokio::time::advance(3 * MINUTE).await;
    drop(hold);
    assert!(host.relay_is_live(&relay), "kept for the next press");
    assert_eq!(host.relay_ended(&relay), None);

    // Two minutes later, play is pressed again: the same relay, and the
    // addon is asked nothing.
    tokio::time::advance(2 * MINUTE).await;
    let (again, hold) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    assert_eq!(again.id(), relay.id());
    assert_eq!(mock.asked("film"), 1, "the addon was not asked");
    assert_eq!(bytes(&host, &again, 100, 199).await, film(100, 199));

    // Held again, it has its six hours back, counted from that press.
    tokio::time::advance(6 * HOUR - MINUTE).await;
    assert!(
        host.relay_is_live(&relay),
        "five hours and fifty-nine minutes"
    );
    // The viewer stops long after the ten minutes: retired there and then.
    let gate = mock.gate_bodies();
    let mut reading = open(&host, &relay, 0, 1999).await.unwrap();
    assert!(reading.body.next().await.unwrap().is_ok());
    let mut stop = hold.stop();
    drop(hold);
    stop.stopped().await;
    assert_eq!(
        reading.body.next().await,
        Some(Err(RelayBodyError::Stopped))
    );
    assert!(!host.relay_is_live(&relay));
    assert!(host.lookup_relay(&relay.id()).is_none());
    assert_eq!(host.relay_ended(&relay), Some(PlaybackError::Expired));
    let before = mock.ranges();
    assert_eq!(
        open(&host, &relay, 0, 99).await.unwrap_err(),
        PlaybackError::Expired
    );
    assert_eq!(mock.ranges(), before, "a retired relay asks for nothing");
    drop(gate);
    mock.ungate_bodies();

    // The next press asks the addon, for a new relay. (Six hours on, the
    // stream has to be listed again first.)
    let id = ticket(&host, &title, "film").await;
    let (next, _hold) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    assert_ne!(next.id(), relay.id());
    assert_eq!(mock.asked("film"), 2);
    assert_eq!(bytes(&host, &next, 0, 99).await, film(0, 99));
}

/// A relay nobody holds is gone when its ten minutes end, not before: a
/// press of play that nobody followed up, or a viewer who stopped and did
/// not come back.
#[tokio::test]
async fn a_relay_nobody_holds_is_gone_when_its_reuse_window_ends() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let id = ticket(&host, &fresh_title(), "film").await;
    let (relay, hold) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    drop(hold);

    tokio::time::advance(10 * MINUTE - SECOND).await;
    assert!(host.relay_is_live(&relay));
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    tokio::time::advance(SECOND).await;
    assert!(!host.relay_is_live(&relay), "the window is over");
    assert!(host.lookup_relay(&relay.id()).is_none());
    assert_eq!(
        open(&host, &relay, 0, 99).await.unwrap_err(),
        PlaybackError::Expired
    );
    let (next, _hold) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    assert_ne!(next.id(), relay.id());
    assert_eq!(
        mock.asked("film"),
        2,
        "after the window, the addon is asked"
    );
}

/// Two screens on one relay. The second pressed play inside the ten
/// minutes and got the first one's relay. When the first one stops, long
/// after those ten minutes, the relay stays: the second still holds it.
/// It is retired when the last of them stops. (The first to stop used to
/// take the file away from a screen that had not finished starting.)
#[tokio::test]
async fn a_relay_stays_while_any_of_its_viewers_holds_it() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let id = ticket(&host, &fresh_title(), "film").await;
    let (relay, first) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    tokio::time::advance(9 * MINUTE).await;
    let (same, second) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    assert_eq!(same.id(), relay.id());
    assert_eq!(mock.asked("film"), 1);

    // The second screen is in the middle of a range when the first stops.
    tokio::time::advance(2 * MINUTE).await;
    let gate = mock.gate_bodies();
    let mut watching = open(&host, &relay, 0, 1999).await.unwrap();
    let mut seen = watching.body.next().await.unwrap().unwrap().to_vec();
    drop(first);
    assert!(host.relay_is_live(&relay), "the second screen holds it");
    gate.add_permits(1);
    let (rest, err) = read(watching).await;
    assert_eq!(err, None);
    seen.extend_from_slice(&rest);
    assert_eq!(seen, film(0, 1999));
    mock.ungate_bodies();
    assert_eq!(bytes(&host, &relay, 2000, 2999).await, film(2000, 2999));

    // The last one stops.
    let mut stop = second.stop();
    drop(second);
    stop.stopped().await;
    assert!(!host.relay_is_live(&relay));
    assert_eq!(mock.asked("film"), 1, "nothing asked the addon again");
}

/// A hold says nothing once its relay is gone: giving it back after the
/// addon was removed, or after the host itself is gone, does nothing, and
/// it never counts against the relay a new press started.
#[tokio::test]
async fn a_hold_on_a_relay_that_is_gone_gives_nothing_back() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let (old, old_hold) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    let mut stop = old_hold.stop();

    // The addon is removed and added back: the relay is retired, and its
    // hold's signal says so.
    host.update_secrets(SecretConfig::default());
    stop.stopped().await;
    assert!(!host.relay_is_live(&old));
    host.update_secrets(with_addon("aio", mock.secret(false)));
    let id = ticket(&host, &title, "film").await;
    let (new, new_hold) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    drop(old_hold);
    tokio::time::advance(11 * MINUTE).await;
    assert!(host.relay_is_live(&new), "its own hold is untouched");

    drop(host);
    drop(new_hold);
}

/// A second viewer that starts on a relay somebody else resolved (a phone
/// catching what a TV plays) takes a hold of its own from the handle alone.
/// The addon is asked nothing, the relay then outlives the first viewer and
/// its ten minutes, and the hold counts as a press: the six hours start
/// again. A handle of a relay that is over gets no hold.
#[tokio::test]
async fn a_hold_taken_from_a_handle_keeps_the_relay_like_a_press() {
    let mock = MemoryAio::new(&names(&["film", "second"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let (relay, tv) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    let asked = (mock.asked("film"), mock.ranges());

    // Five hours in, a phone catches the TV's play.
    tokio::time::advance(5 * HOUR).await;
    let phone = host.hold_relay(&relay).expect("the relay is live");
    assert_eq!((mock.asked("film"), mock.ranges()), asked, "nothing asked");
    drop(tv);
    assert!(host.relay_is_live(&relay), "the phone holds it");
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));

    // Its six hours count from the catch, not from the TV's press.
    tokio::time::advance(6 * HOUR - SECOND).await;
    assert!(host.relay_is_live(&relay));
    tokio::time::advance(SECOND).await;
    assert!(!host.relay_is_live(&relay), "six hours after the catch");
    assert!(
        host.hold_relay(&relay).is_none(),
        "an ended relay is not held"
    );
    drop(phone);

    // Given back inside the reuse window the relay stays for the next
    // press, and given back after it the relay is retired at once.
    let id = ticket(&host, &title, "second").await;
    let (relay, first) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    let second = host.hold_relay(&relay).unwrap();
    drop(first);
    drop(second);
    assert!(host.relay_is_live(&relay), "inside its ten minutes");
    let third = host.hold_relay(&relay).unwrap();
    tokio::time::advance(11 * MINUTE).await;
    assert!(host.relay_is_live(&relay));
    let mut stop = third.stop();
    drop(third);
    stop.stopped().await;
    assert!(!host.relay_is_live(&relay));

    // A handle whose addon was removed and added back holds nothing.
    let id = ticket(&host, &title, "film").await;
    let (old, _held) = held_relay_of(host.resolve_playback(&id).await.unwrap());
    host.update_secrets(SecretConfig::default());
    host.update_secrets(with_addon("aio", mock.secret(false)));
    assert!(host.hold_relay(&old).is_none());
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

/// The registry holds 256 relays. Every one of these was opened once and
/// closed, the way a player that gave up leaves them. A new play is refused
/// as busy only while none of them has been idle ten minutes. After that
/// the one idle longest makes room, and then the next. One that is being
/// read right now is never the one to go, however long ago its play was
/// pressed.
///
/// (This test used to say the opposite: that a relay opened even once is
/// kept for its whole six hours. 256 abandoned relays then refused every
/// play, after asking the addon each time, until the six hours were up.)
///
/// A refused ticket answers by itself for half a minute, because asking
/// the addon again may cost a download.
#[tokio::test]
async fn a_full_registry_makes_room_from_the_relay_idle_longest_and_never_from_one_being_read() {
    const CAPACITY: usize = 256;
    const SECOND: Duration = Duration::from_secs(1);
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

    // Each opened once and closed, a second apart.
    let mut relays = Vec::new();
    for id in &tickets[..CAPACITY] {
        let relay = relay_of(host.resolve_playback(id).await.unwrap());
        assert_eq!(bytes(&host, &relay, 0, 9).await, film(0, 9));
        relays.push(relay);
        tokio::time::advance(SECOND).await;
    }
    // Someone is watching the very first one again.
    let gate = mock.gate_bodies();
    let mut watching = open(&host, &relays[0], 0, 1999).await.unwrap();
    let mut seen = watching.body.next().await.unwrap().unwrap().to_vec();
    mock.ungate_bodies();
    let asked = || mock.sent.lock().unwrap().len();

    // 256 seconds in, none has been idle ten minutes.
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
    tokio::time::advance(29 * SECOND).await;
    assert_eq!(
        host.resolve_playback(refused).await.unwrap_err(),
        PlaybackError::Busy
    );
    assert_eq!(asked(), before, "the ticket answers by itself");

    // Ten minutes after the second relay was closed, it is the one that
    // has been idle longest. The first was closed before it, but is being
    // read.
    tokio::time::advance(10 * MINUTE + SECOND - (CAPACITY as u32 + 29) * SECOND).await;
    let admitted = relay_of(host.resolve_playback(&tickets[CAPACITY + 1]).await.unwrap());
    assert!(host.relay_is_live(&admitted));
    assert!(!host.relay_is_live(&relays[1]), "idle longest: it went");
    assert_eq!(
        open(&host, &relays[1], 0, 9).await.unwrap_err(),
        PlaybackError::Expired
    );
    assert!(host.relay_is_live(&relays[0]), "being read: it stays");
    assert!(relays[2..].iter().all(|relay| host.relay_is_live(relay)));

    // A second later the next one has had its ten minutes.
    tokio::time::advance(SECOND).await;
    let next = relay_of(host.resolve_playback(&tickets[CAPACITY + 2]).await.unwrap());
    assert!(host.relay_is_live(&next) && host.relay_is_live(&admitted));
    assert!(!host.relay_is_live(&relays[2]));
    assert!(host.relay_is_live(&relays[0]));
    assert!(relays[3..].iter().all(|relay| host.relay_is_live(relay)));

    // The body being read was never touched.
    gate.add_permits(1);
    let (rest, err) = read(watching).await;
    assert_eq!(err, None);
    seen.extend_from_slice(&rest);
    assert_eq!(seen, film(0, 1999));
}

/// A relay nobody opened in the ten minutes after its play was pressed is
/// not being watched: when the registry is full, the stalest of those makes
/// room. One that was opened since stays: it was touched last.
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
    assert!(host.relay_is_live(&relays[0]), "the one opened last stays");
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
/// address that answered the resolve, and so does every request of a
/// refresh: none of them is sent wherever the name leads now. (That the
/// production transport then really sends them nowhere else is proven next
/// to the registry, where the resolver can be scripted.) A transport that
/// answers such a request from another address all the same is another
/// source, and the relay ends.
#[tokio::test]
async fn a_refresh_answered_from_another_address_ends_a_pinned_relay() {
    let mock = MemoryAio::new(&names(&["film"]));
    mock.answer_from("192.168.7.20");
    let (host, _dir) = mock.host_with(true).await;
    tokio::time::pause();
    let relay = play(&host, "film").await;
    let home: IpAddr = "192.168.7.20".parse().unwrap();
    let pinned = Some(home);
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    // The play's own first request went where the name led, and the one
    // after it to the address that answered.
    assert_eq!(*mock.probe_pins.lock().unwrap(), [None, pinned]);

    mock.expire();
    assert_eq!(bytes(&host, &relay, 100, 199).await, film(100, 199));
    assert_eq!(mock.asked("film"), 2);
    let pins = mock.pins.lock().unwrap().clone();
    assert_eq!(pins.len(), 3, "a range, a stale answer, the range again");
    assert!(pins.iter().all(|pin| *pin == pinned), "{pins:?}");
    assert_eq!(
        mock.probe_pins.lock().unwrap()[2..],
        [pinned, pinned],
        "both requests of the refresh were held to the relay's address"
    );

    // The name now leads to another machine on the home network, and this
    // transport answers from there even when held to the first.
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
    let probes = mock.probe_pins.lock().unwrap().clone();
    assert!(
        probes[1..].iter().all(|pin| *pin == pinned),
        "and no request of a refresh either: {probes:?}"
    );
}

// ---------------------------------------------------------------------------
// Answers that come late, refreshes that fail, and what they cost
// ---------------------------------------------------------------------------

/// A relay with one range held back at its first target, and a second
/// target that a refresh has installed since. The parked range's answer is
/// still to come, about a target that is no longer the relay's.
async fn refreshed_with_a_range_still_out(
    mock: &MemoryAio,
) -> (PluginHost, TempDir, AddonRelay, Reading) {
    let (host, dir) = mock.host().await;
    tokio::time::pause();
    let relay = play(&host, "film").await;
    mock.park(1);
    let before = mock.arrivals(RANGES);
    let late = spawn_open(&host, &relay, 5000, 5999, MINUTE);
    mock.arrived(RANGES, before + 1).await;

    mock.expire();
    assert_eq!(bytes(&host, &relay, 0, 999).await, film(0, 999));
    assert_eq!(mock.asked("film"), 2, "refreshed once");
    (host, dir, relay, late)
}

/// An answer is about the target it was asked of. One that comes in after
/// that target was replaced says nothing about the file the relay has now,
/// whatever it says: unsatisfiable, another size, another tag. It is thrown
/// away, and the range is asked of the target the relay has. (Any of these
/// used to end the refreshed relay for good.)
#[tokio::test]
async fn a_late_answer_about_a_replaced_target_cannot_end_the_relay() {
    for late_answer in [
        Range::Status(416),
        Range::OtherTotal,
        Range::Tagged("\"another-file\""),
        Range::Status(500),
        Range::Redirect("/static/download_failed.mp4"),
    ] {
        let mock = MemoryAio::new(&names(&["film"]));
        mock.tag(Some("\"the-film\""));
        let (host, _dir, relay, late) = refreshed_with_a_range_still_out(&mock).await;

        mock.replaced_engine(Some(late_answer.clone()));
        let before = mock.ranges();
        mock.unpark(1);
        let (got, err) = late.await.unwrap().unwrap();
        assert_eq!(err, None, "{late_answer:?}");
        assert_eq!(got, film(5000, 5999), "{late_answer:?}: the new target's");
        assert_eq!(
            mock.ranges(),
            before + 1,
            "{late_answer:?}: asked once more"
        );
        assert!(host.relay_is_live(&relay), "{late_answer:?}");
        assert_eq!(mock.asked("film"), 2, "{late_answer:?}: and no refresh");
        assert_eq!(bytes(&host, &relay, 100, 199).await, film(100, 199));
        tokio::time::resume();
    }
}

/// Once a relay has ended, no answer brings it back: not one that was
/// asked before it ended and is good in every way. No body is made from
/// it.
#[tokio::test]
async fn a_good_answer_that_comes_after_the_relay_ended_is_not_served() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir, relay, late) = refreshed_with_a_range_still_out(&mock).await;

    // The file behind the new target turns out to be another one.
    mock.engine(Range::OtherTotal);
    assert_eq!(
        open(&host, &relay, 100, 199).await.unwrap_err(),
        PlaybackError::SourceChanged
    );
    assert!(!host.relay_is_live(&relay));

    // Now the first target answers the parked range, with the right bytes.
    mock.replaced_engine(Some(Range::Film));
    mock.engine(Range::Film);
    let before = mock.ranges();
    mock.unpark(1);
    assert_eq!(
        late.await.unwrap().unwrap_err(),
        PlaybackError::SourceChanged
    );
    assert_eq!(mock.ranges(), before, "nothing more is asked");

    // The same when the answer is about the target the relay still had
    // when it ended.
    let (host, _dir) = mock.host().await;
    let relay = play(&host, "film").await;
    mock.park(1);
    let before = mock.arrivals(RANGES);
    let late = spawn_open(&host, &relay, 5000, 5999, MINUTE);
    mock.arrived(RANGES, before + 1).await;
    mock.engine(Range::Status(416));
    assert_eq!(
        open(&host, &relay, 100, 199).await.unwrap_err(),
        PlaybackError::SourceChanged
    );
    mock.engine(Range::Film);
    mock.unpark(1);
    assert_eq!(
        late.await.unwrap().unwrap_err(),
        PlaybackError::SourceChanged
    );
}

/// A range opened just inside a relay's six hours, whose answer is still
/// out when they pass, is in use: the relay stays where removing its addon
/// finds it. The open fails at once, without waiting for the answer or for
/// its own deadline. (The relay used to leave the registry unnoticed, and
/// nothing could stop the open any more.)
#[tokio::test]
async fn an_open_whose_answer_is_still_out_past_the_six_hours_stops_with_its_addon() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let relay = play(&host, "film").await;
    tokio::time::advance(6 * HOUR - Duration::from_secs(1)).await;
    mock.park(1);
    let before = mock.arrivals(RANGES);
    let pending = spawn_open(&host, &relay, 0, 1999, 10 * MINUTE);
    mock.arrived(RANGES, before + 1).await;

    // Past the six hours: nothing new opens, and the registry is swept.
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(!host.relay_is_live(&relay));
    assert!(host.lookup_relay(&relay.id()).is_none());
    assert_eq!(
        open(&host, &relay, 0, 99).await.unwrap_err(),
        PlaybackError::Expired
    );
    // A new play may come and go meanwhile: that sweeps it too.
    let another = play(&host, "film").await;
    assert_ne!(another.id(), relay.id());
    assert!(!pending.is_finished());

    host.update_secrets(SecretConfig::default());
    let stopped = tokio::time::timeout(Duration::from_secs(1), pending)
        .await
        .expect("the open is stopped, not left to its deadline")
        .unwrap();
    assert_eq!(stopped.unwrap_err(), PlaybackError::AddonChanged);
}

/// The same open, when its answer does arrive in time: the body reads, and
/// stops the moment the addon is removed.
#[tokio::test]
async fn a_body_opened_just_inside_the_six_hours_stops_with_its_addon() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let relay = play(&host, "film").await;
    tokio::time::advance(6 * HOUR - Duration::from_secs(1)).await;
    // Held back before its head, and again in the middle of its body.
    let _gate = mock.gate_bodies();
    mock.park(1);
    let before = mock.arrivals(RANGES);
    let pending = tokio::spawn({
        let (host, relay) = (host.clone(), relay.clone());
        async move {
            let deadline = tokio::time::Instant::now() + 10 * MINUTE;
            host.open_relay(&relay, span(0, 1999), deadline).await
        }
    });
    mock.arrived(RANGES, before + 1).await;
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(!host.relay_is_live(&relay), "past its six hours");

    mock.unpark(1);
    let mut opened = pending.await.unwrap().expect("opened in time");
    assert_eq!(opened.body.next().await.unwrap().unwrap(), film(0, 999));
    assert!(!host.relay_is_live(&relay));

    host.update_secrets(SecretConfig::default());
    let next = tokio::time::timeout(Duration::from_secs(1), opened.body.next())
        .await
        .expect("the body is stopped, not left waiting for its bytes");
    assert_eq!(next, Some(Err(RelayBodyError::Stopped)));
}

/// One refresh, one answer. Three ranges are out against a target that has
/// gone stale. The first to hear of it starts the refresh, the second joins
/// it, and the third only hears after the refresh has failed. All three get
/// the refresh's own answer. (The third used to get the cool-down's, as if
/// it were a new question.) A range asked after that is a new question.
#[tokio::test]
async fn every_range_asked_before_a_failed_refresh_gets_that_refreshs_answer() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let relay = play(&host, "film").await;
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    let not_ready = PlaybackError::Refused(Refusal::NotReady);

    mock.expire();
    mock.link("film", Some(MemoryLink::Clip("downloading")));
    let link_gate = mock.gate_links();
    let before = mock.arrivals(RANGES);
    mock.park(3);
    let mut opens = Vec::new();
    for n in 0..3u64 {
        opens.push(spawn_open(&host, &relay, n * 1000, n * 1000 + 99, MINUTE));
        mock.arrived(RANGES, before + 1 + n as usize).await;
    }

    // The first stale answer starts the refresh, which waits at the link.
    mock.unpark(1);
    mock.arrived(LINKS, 2).await;
    // The second arrives while it is out.
    mock.unpark(1);
    settle().await;
    assert!(opens.iter().all(|open| !open.is_finished()));
    // The refresh fails.
    link_gate.add_permits(1);
    let third = opens.pop().unwrap();
    for open in opens {
        assert_eq!(open.await.unwrap().unwrap_err(), not_ready);
    }
    // The third stale answer arrives only now.
    assert!(!third.is_finished());
    mock.unpark(1);
    assert_eq!(third.await.unwrap().unwrap_err(), not_ready);
    assert_eq!(mock.asked("film"), 2, "one refresh for the three of them");

    // A range asked from here on is a new question, and inside the ten
    // minutes the stale target's own answer is all there is.
    mock.link("film", None);
    mock.ungate_links();
    assert_eq!(
        open(&host, &relay, 0, 99).await.unwrap_err(),
        PlaybackError::Refused(Refusal::Account)
    );
    assert_eq!(mock.asked("film"), 2);
    assert!(host.relay_is_live(&relay));

    // A range that was asked before the failed refresh keeps getting its
    // answer however late its own comes: it never starts a refresh of its
    // own, not even once the ten minutes are over.
    mock.park(1);
    let before = mock.arrivals(RANGES);
    let slow = spawn_open(&host, &relay, 0, 99, HOUR);
    mock.arrived(RANGES, before + 1).await;
    tokio::time::advance(10 * MINUTE).await;
    mock.link("film", Some(MemoryLink::Clip("download_failed")));
    assert_eq!(
        open(&host, &relay, 0, 99).await.unwrap_err(),
        PlaybackError::Refused(Refusal::SourceGone),
        "the second refresh, started by a range asked after the first"
    );
    assert_eq!(mock.asked("film"), 3);
    mock.unpark(1);
    assert_eq!(
        slow.await.unwrap().unwrap_err(),
        PlaybackError::Refused(Refusal::SourceGone),
        "the answer of the refresh made since it was asked"
    );
    assert_eq!(mock.asked("film"), 3);
}

/// Everyone waiting on a refresh waits as long as their own deadline
/// allows. One who runs out of time is told the addon is still working;
/// the others get the refresh's answer when it comes.
#[tokio::test]
async fn waiters_on_one_refresh_each_keep_their_own_deadline() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let relay = play(&host, "film").await;
    mock.expire();
    mock.link("film", Some(MemoryLink::Clip("download_failed")));
    let link_gate = mock.gate_links();

    let patient = spawn_open(&host, &relay, 0, 99, 30 * Duration::from_secs(1));
    mock.arrived(LINKS, 2).await;
    let hurried = spawn_open(&host, &relay, 1000, 1099, 5 * Duration::from_secs(1));
    settle().await;
    tokio::time::advance(Duration::from_secs(6)).await;
    assert_eq!(
        hurried.await.unwrap().unwrap_err(),
        PlaybackError::Refused(Refusal::NotReady)
    );
    assert!(!patient.is_finished());

    link_gate.add_permits(1);
    assert_eq!(
        patient.await.unwrap().unwrap_err(),
        PlaybackError::Refused(Refusal::SourceGone)
    );
    assert_eq!(mock.asked("film"), 2);
}

/// A refresh belongs to the relay, not to whoever started it. The caller
/// that started it goes away: the one that joined still gets the new
/// target. Then everyone goes away: the refresh still lands, and the next
/// range finds its answer on the relay.
#[tokio::test]
async fn a_refresh_outlives_the_caller_that_started_it_and_every_other() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let relay = play(&host, "film").await;

    mock.expire();
    let link_gate = mock.gate_links();
    let starter = spawn_open(&host, &relay, 0, 99, MINUTE);
    mock.arrived(LINKS, 2).await;
    let joined = spawn_open(&host, &relay, 1000, 1099, MINUTE);
    settle().await;
    starter.abort();
    settle().await;
    link_gate.add_permits(1);
    let (got, err) = joined.await.unwrap().unwrap();
    assert_eq!((got, err), (film(1000, 1099), None));
    assert_eq!(mock.asked("film"), 2);

    // Ten minutes on the target is stale again, and this time nobody
    // waits for the refresh to answer.
    tokio::time::advance(10 * MINUTE).await;
    mock.expire();
    let alone = spawn_open(&host, &relay, 0, 99, MINUTE);
    mock.arrived(LINKS, 3).await;
    alone.abort();
    settle().await;
    assert!(host.relay_is_live(&relay), "in flight, with nobody waiting");
    link_gate.add_permits(1);
    settle().await;
    mock.ungate_links();
    // It landed: the range is served by the target it found, and the link
    // is not asked again.
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    assert_eq!(mock.asked("film"), 3);
}

/// What a title's retry budget looks like from outside: whether a play of
/// a link that fails is still sent to the addon, or answered here.
async fn failed_plays_until_paused(mock: &MemoryAio, host: &PluginHost, title: &str) -> usize {
    let mut sent = 0;
    for name in ["gone", "lost", "third"] {
        let id = ticket(host, title, name).await;
        match host.resolve_playback(&id).await.unwrap_err() {
            PlaybackError::RetryPaused => {
                assert_eq!(mock.asked(name), 0, "{name} was answered here");
                return sent;
            }
            PlaybackError::Refused(Refusal::SourceGone) => sent += 1,
            other => panic!("{name}: {other:?}"),
        }
    }
    sent
}

/// A mock whose streams `gone`, `lost` and `third` fail when played, for
/// [`failed_plays_until_paused`].
fn budget_mock() -> MemoryAio {
    let mock = MemoryAio::new(&names(&[
        "film", "gone", "lost", "third", "h1", "h2", "h3", "h4",
    ]));
    for name in ["gone", "lost", "third"] {
        mock.link(name, Some(MemoryLink::Clip("download_failed")));
    }
    mock
}

/// Starting from a title nothing has failed for. A refresh the addon
/// answers with a failure is one failed resolve of the title: one more may
/// be sent, and the one after that is answered here.
#[tokio::test]
async fn a_failed_refresh_leaves_the_title_one_more_attempt() {
    let mock = budget_mock();
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());
    mock.expire();
    mock.link("film", Some(MemoryLink::Clip("no_matching_file")));
    assert_eq!(
        open(&host, &relay, 0, 99).await.unwrap_err(),
        PlaybackError::Refused(Refusal::SourceGone)
    );
    // Asked again by more ranges: the same refresh is not charged again.
    for _ in 0..3 {
        assert!(open(&host, &relay, 0, 99).await.is_err());
    }
    assert_eq!(mock.asked("film"), 2);
    assert_eq!(failed_plays_until_paused(&mock, &host, &title).await, 1);
}

/// The same when the refresh is answered with another file: another size,
/// or a debrid CDN link. The link was asked, which may have cost a
/// download, and the relay is over. (This used to be charged to nobody.)
#[tokio::test]
async fn a_refresh_that_finds_another_file_is_charged_to_the_title_once() {
    for answer in [MemoryLink::OtherSize, MemoryLink::Cdn] {
        let mock = budget_mock();
        let (host, _dir) = mock.host().await;
        tokio::time::pause();
        let title = fresh_title();
        let id = ticket(&host, &title, "film").await;
        let relay = relay_of(host.resolve_playback(&id).await.unwrap());
        mock.expire();
        mock.link("film", Some(answer));
        for _ in 0..3 {
            assert_eq!(
                open(&host, &relay, 0, 99).await.unwrap_err(),
                PlaybackError::SourceChanged
            );
        }
        assert_eq!(mock.asked("film"), 2, "asked once, and never again");
        assert_eq!(failed_plays_until_paused(&mock, &host, &title).await, 1);
        tokio::time::resume();
    }
}

/// A relay that ends on a plain range, because the file there is now
/// another one, sends the player back to the playback link, which can cost
/// a download every time. So it counts as one failed resolve of the title,
/// once, however many ranges then find the relay over. An addon that keeps
/// swapping the file is asked twice, and then not again for a while.
#[tokio::test]
async fn a_relay_that_ends_on_a_range_is_charged_to_the_title_once() {
    for answer in [
        Range::Status(416),
        Range::OtherTotal,
        Range::Tagged("\"another-file\""),
    ] {
        let mock = budget_mock();
        mock.tag(Some("\"the-film\""));
        let (host, _dir) = mock.host().await;
        tokio::time::pause();
        let title = fresh_title();
        let id = ticket(&host, &title, "film").await;

        let relay = relay_of(host.resolve_playback(&id).await.unwrap());
        mock.engine(answer.clone());
        for _ in 0..3 {
            assert_eq!(
                open(&host, &relay, 0, 99).await.unwrap_err(),
                PlaybackError::SourceChanged,
                "{answer:?}"
            );
        }
        // Play again: the link is asked a second time, and the same thing
        // happens.
        let again = relay_of(host.resolve_playback(&id).await.unwrap());
        assert_ne!(again.id(), relay.id());
        assert_eq!(mock.asked("film"), 2);
        assert_eq!(
            open(&host, &again, 0, 99).await.unwrap_err(),
            PlaybackError::SourceChanged
        );
        // The third press is answered here.
        assert_eq!(
            host.resolve_playback(&id).await.unwrap_err(),
            PlaybackError::RetryPaused,
            "{answer:?}"
        );
        assert_eq!(mock.asked("film"), 2, "{answer:?}");
        // Five minutes later the title may be asked about again.
        tokio::time::advance(5 * MINUTE).await;
        mock.engine(Range::Film);
        let healed = relay_of(host.resolve_playback(&id).await.unwrap());
        assert_eq!(bytes(&host, &healed, 0, 99).await, film(0, 99));
        tokio::time::resume();
    }
}

// ---------------------------------------------------------------------------
// A stream that resolves and then will not start
// ---------------------------------------------------------------------------

/// A mock whose streams all resolve, for plays that fail later.
fn start_mock() -> MemoryAio {
    MemoryAio::new(&names(&["film", "second", "third", "fourth"]))
}

/// How many more plays of `title` the addon is asked about before the
/// title's retry budget answers for it: plays of streams that resolve and
/// then refuse their first range.
async fn failed_starts_until_paused(mock: &MemoryAio, host: &PluginHost, title: &str) -> usize {
    let mut sent = 0;
    for name in ["second", "third", "fourth"] {
        let id = ticket(host, title, name).await;
        let asked = mock.asked(name);
        match host.resolve_playback(&id).await {
            Err(PlaybackError::RetryPaused) => {
                assert_eq!(mock.asked(name), asked, "{name} was answered here");
                return sent;
            }
            Ok(played) => {
                let relay = relay_of(played);
                assert!(open(host, &relay, 0, 99).await.is_err(), "{name}");
                sent += 1;
            }
            Err(other) => panic!("{name}: {other:?}"),
        }
    }
    sent
}

/// A stream passes the classifier and then its first real range is refused.
/// The TV's player fails and moves to the next source, which does the same:
/// every resolve "succeeded", so nothing used to count, and each could cost
/// an indexer download. Two such starts for one title, and the third press
/// is answered here without the addon being asked.
#[tokio::test]
async fn a_third_press_is_paused_after_two_streams_that_would_not_start() {
    let mock = start_mock();
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    mock.engine(Range::Status(503));
    for name in ["film", "second"] {
        let id = ticket(&host, &title, name).await;
        let relay = relay_of(host.resolve_playback(&id).await.unwrap());
        assert_eq!(
            open(&host, &relay, 0, 99).await.unwrap_err(),
            PlaybackError::Addon(AddonError::Status(503)),
            "{name}"
        );
    }
    let third = ticket(&host, &title, "third").await;
    let links = mock.arrivals(LINKS);
    assert_eq!(
        host.resolve_playback(&third).await.unwrap_err(),
        PlaybackError::RetryPaused
    );
    assert_eq!(mock.arrivals(LINKS), links, "the addon was not asked");
    assert_eq!(mock.asked("third"), 0);

    // Another title is not held back, and this one is asked about again
    // once the window has passed.
    mock.engine(Range::Film);
    let other = play(&host, "film").await;
    assert_eq!(bytes(&host, &other, 0, 99).await, film(0, 99));
    tokio::time::advance(5 * MINUTE).await;
    let healed = relay_of(host.resolve_playback(&third).await.unwrap());
    assert_eq!(bytes(&host, &healed, 0, 99).await, film(0, 99));
}

/// Whatever the addon's server refuses a first range with, or if it does
/// not answer in time, the start is counted once per relay: not for each of
/// several ranges asked together, and not again when they are tried again.
#[tokio::test]
async fn a_start_that_fails_is_charged_once_however_many_ranges_failed() {
    let timeout = PlaybackError::Addon(AddonError::Timeout(10_000));
    for (answer, error) in [
        (
            Some(Range::Status(500)),
            PlaybackError::Addon(AddonError::Status(500)),
        ),
        (
            Some(Range::Status(200)),
            PlaybackError::Unsupported(Unsupported::NotSeekable),
        ),
        (
            Some(Range::Redirect("/static/download_failed.mp4")),
            PlaybackError::Refused(Refusal::SourceGone),
        ),
        (
            Some(Range::Redirect("https://elsewhere.example.net/Film.mkv")),
            PlaybackError::Refused(Refusal::Failed),
        ),
        // No answer by the deadline.
        (None, timeout),
    ] {
        let mock = start_mock();
        let (host, _dir) = mock.host().await;
        tokio::time::pause();
        let title = fresh_title();
        let id = ticket(&host, &title, "film").await;
        let relay = relay_of(host.resolve_playback(&id).await.unwrap());
        match &answer {
            Some(answer) => mock.engine(answer.clone()),
            None => mock.park(8),
        }

        // A player opens a few ranges at once when it starts.
        let together: Vec<Reading> = (0..3)
            .map(|n| spawn_open(&host, &relay, n * 1000, n * 1000 + 99, 10 * SECOND))
            .collect();
        for reading in together {
            assert_eq!(reading.await.unwrap().unwrap_err(), error, "{answer:?}");
        }
        // And tries again.
        for _ in 0..2 {
            let again = spawn_open(&host, &relay, 0, 99, 10 * SECOND);
            assert_eq!(again.await.unwrap().unwrap_err(), error, "{answer:?}");
        }
        assert!(host.relay_is_live(&relay), "the relay itself goes on");
        assert_eq!(mock.asked("film"), 1, "the playback link is not asked");

        // One of the title's two: one more failed start, and it is paused.
        *mock.park.lock().unwrap() = 0;
        mock.engine(Range::Status(500));
        assert_eq!(
            failed_starts_until_paused(&mock, &host, &title).await,
            1,
            "{answer:?}"
        );
        tokio::time::resume();
    }
}

#[tokio::test]
async fn a_viewer_receiving_headers_but_no_video_is_one_failed_start() {
    let mock = start_mock();
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    for (case, answer) in ["start", "cancel", "probe", "seek"]
        .into_iter()
        .flat_map(|case| [Range::EmptyBody, Range::IdleBody].map(|answer| (case, answer)))
    {
        let title = fresh_title();
        let id = ticket(&host, &title, "film").await;
        let relay = relay_of(host.resolve_playback(&id).await.unwrap());
        if case == "seek" {
            mock.engine(Range::Film);
            assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
        }
        mock.engine(answer.clone());
        for _ in 0..3 {
            let mut opened = if case == "probe" {
                host.probe_relay(&relay, span(100, 199), soon())
                    .await
                    .unwrap()
            } else {
                open(&host, &relay, 100, 199).await.unwrap()
            };
            if case == "cancel" {
                drop(opened);
            } else if answer == Range::IdleBody {
                let idle = 30 * SECOND;
                assert!(
                    tokio::time::timeout(idle, opened.body.next())
                        .await
                        .is_err()
                );
                opened.body.upstream_timed_out(idle);
            } else {
                assert_eq!(
                    read(opened).await,
                    (vec![], Some(RelayBodyError::Truncated))
                );
            }
        }
        mock.engine(Range::Status(500));
        let left = failed_starts_until_paused(&mock, &host, &title).await;
        assert_eq!(
            left,
            if case == "start" { 1 } else { 2 },
            "{case} {answer:?}"
        );
    }
}

/// What the brain decides by itself, and what says nothing about the
/// stream, is not a failed start: a range outside the file, an open that
/// was given up, an addon that could not be reached, a probe that failed,
/// and anything at all once a viewer has had a byte of the file.
#[tokio::test]
async fn only_the_addons_own_refusal_of_a_first_range_counts_as_a_failed_start() {
    let mock = start_mock();
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());

    // A span the file does not have.
    assert_eq!(
        open(&host, &relay, FILM_BYTES, FILM_BYTES + 9)
            .await
            .unwrap_err(),
        PlaybackError::Refused(Refusal::Failed)
    );
    // The player goes away while its range is still unanswered.
    mock.park(1);
    let before = mock.arrivals(RANGES);
    let given_up = spawn_open(&host, &relay, 0, 99, 10 * SECOND);
    mock.arrived(RANGES, before + 1).await;
    given_up.abort();
    assert!(given_up.await.unwrap_err().is_cancelled());
    mock.unpark(1);
    // The addon's server cannot be reached.
    mock.engine(Range::Unreachable);
    assert_eq!(
        open(&host, &relay, 0, 99).await.unwrap_err(),
        PlaybackError::Addon(AddonError::Network)
    );
    // The brain looks at the file and is refused.
    mock.engine(Range::Status(500));
    let probed = host.probe_relay(&relay, span(0, 99), soon()).await;
    assert_eq!(
        probed.unwrap_err(),
        PlaybackError::Addon(AddonError::Status(500))
    );
    assert_eq!(
        failed_starts_until_paused(&mock, &host, &title).await,
        2,
        "nothing so far was counted"
    );
    tokio::time::advance(5 * MINUTE).await;

    // A probe that reads the file is not a viewer having had a byte of it:
    // the viewer's first range can still fail to start.
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());
    mock.engine(Range::Film);
    let probed = host.probe_relay(&relay, span(0, 99), soon()).await.unwrap();
    assert_eq!(read(probed).await, (film(0, 99), None));
    mock.engine(Range::Status(500));
    assert!(open(&host, &relay, 0, 99).await.is_err());
    assert_eq!(failed_starts_until_paused(&mock, &host, &title).await, 1);
    tokio::time::advance(5 * MINUTE).await;

    // Once a viewer has had a byte, a range that fails is a seek that
    // failed: the playback is established, and nothing is counted.
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());
    mock.engine(Range::Film);
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    mock.engine(Range::Status(500));
    for _ in 0..3 {
        assert!(open(&host, &relay, 5000, 5099).await.is_err());
    }
    assert_eq!(failed_starts_until_paused(&mock, &host, &title).await, 2);
}

/// A first range answered with a rate limit is a failed start, and it also
/// starts the addon's cool-down, for as long as its server asked: plays of
/// its other streams are answered here until then.
#[tokio::test]
async fn a_rate_limited_start_cools_the_addon_down_for_as_long_as_it_asked() {
    let mock = start_mock();
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());
    mock.engine(Range::RateLimited("90"));
    assert_eq!(
        open(&host, &relay, 0, 99).await.unwrap_err(),
        PlaybackError::Refused(Refusal::RateLimited)
    );

    // Another title of the same addon, for a minute and a half.
    let other = ticket(&host, &fresh_title(), "film").await;
    let links = mock.arrivals(LINKS);
    tokio::time::advance(89 * SECOND).await;
    assert_eq!(
        host.resolve_playback(&other).await.unwrap_err(),
        PlaybackError::Refused(Refusal::RateLimited)
    );
    assert_eq!(mock.arrivals(LINKS), links, "answered here");
    tokio::time::advance(SECOND).await;
    mock.engine(Range::Film);
    let played = relay_of(host.resolve_playback(&other).await.unwrap());
    assert_eq!(bytes(&host, &played, 0, 99).await, film(0, 99));
    // It counted against its own title as well: one more, and it is paused.
    mock.engine(Range::Status(500));
    assert_eq!(failed_starts_until_paused(&mock, &host, &title).await, 1);
}

// ---------------------------------------------------------------------------
// Looking at a file without playing it
// ---------------------------------------------------------------------------

/// A probe reads the target the relay has, and never asks the playback link
/// for another: that can cost what a press of play costs, and looking at a
/// file is optional. A stale target is the probe's answer. A viewer's range
/// renews it as before.
#[tokio::test]
async fn a_probe_never_asks_the_playback_link_for_a_new_target() {
    let mock = start_mock();
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());
    let probed = host
        .probe_relay(&relay, span(0, 4095), soon())
        .await
        .unwrap();
    assert_eq!(read(probed).await, (film(0, 4095), None));

    for (status, refusal) in [
        (401, Refusal::Account),
        (403, Refusal::Account),
        (404, Refusal::SourceGone),
        (410, Refusal::SourceGone),
    ] {
        mock.expire();
        mock.stale_with(status);
        let err = host
            .probe_relay(&relay, span(0, 4095), soon())
            .await
            .unwrap_err();
        assert_eq!(err, PlaybackError::Refused(refusal), "{status}");
        assert_eq!(mock.asked("film"), 1, "{status}: the link was asked again");
        assert!(host.relay_is_live(&relay));
    }
    // Nothing was counted against the title, and no ten minutes started:
    // the viewer's range renews the target at once.
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    assert_eq!(mock.asked("film"), 2);
    mock.engine(Range::Status(500));
    assert_eq!(failed_starts_until_paused(&mock, &host, &title).await, 2);

    // A file that turns out to be another one ends the relay whoever was
    // looking, and that is said plainly.
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());
    assert_eq!(host.relay_ended(&relay), None);
    mock.engine(Range::OtherTotal);
    assert_eq!(
        host.probe_relay(&relay, span(0, 4095), soon())
            .await
            .unwrap_err(),
        PlaybackError::SourceChanged
    );
    assert_eq!(host.relay_ended(&relay), Some(PlaybackError::SourceChanged));
    assert!(!host.relay_is_live(&relay));
    // An addon that is gone, and a relay nobody knows.
    host.update_secrets(SecretConfig::default());
    assert_eq!(host.relay_ended(&relay), Some(PlaybackError::AddonChanged));
}

/// A refresh waits for a resolve slot inside its own deadline. When the
/// slot only comes free as that deadline passes, there is no time left to
/// ask the playback link, and it is not asked. That is the brain being
/// busy: it is not one of the relay's two refreshes, it starts no ten
/// minutes, and it costs the title nothing. (It used to be reported as the
/// addon not being ready, charged and counted, without a request sent.)
#[tokio::test]
async fn a_refresh_that_runs_out_of_time_before_it_is_sent_costs_nothing() {
    let mock = budget_mock();
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));

    // Four plays of another title take every resolve slot, and their
    // links do not answer.
    let other_title = fresh_title();
    let link_gate = mock.gate_links();
    let mut held = Vec::new();
    for (n, name) in ["h1", "h2", "h3", "h4"].into_iter().enumerate() {
        let id = ticket(&host, &other_title, name).await;
        let host = host.clone();
        held.push(tokio::spawn(
            async move { host.resolve_playback(&id).await },
        ));
        mock.arrived(LINKS, 2 + n).await;
    }

    // The relay's target goes stale. Its refresh queues for a slot.
    mock.expire();
    let started = tokio::time::Instant::now();
    let stale = spawn_open(&host, &relay, 0, 99, 2 * MINUTE);
    settle().await;
    assert!(!stale.is_finished());
    assert_eq!(mock.asked("film"), 1);

    // One slot comes free at the very moment the refresh's deadline
    // passes: the link of the play holding it answers then, and that play
    // gives its slot back before the refresh is looked at again. (The play
    // was pressed at the same moment, so it is out of time itself.)
    assert_eq!(tokio::time::Instant::now(), started, "no time has passed");
    link_gate.add_permits(1);
    tokio::time::advance(velvet_plugins::PLAYBACK_TIMEOUT).await;
    assert_eq!(stale.await.unwrap().unwrap_err(), PlaybackError::Busy);
    assert_eq!(mock.asked("film"), 1, "the link was not asked");
    for held in held {
        assert_eq!(
            held.await.unwrap().map(|_| ()).unwrap_err(),
            PlaybackError::Refused(Refusal::NotReady)
        );
    }
    mock.ungate_links();

    // No ten minutes started: the relay refreshes at once.
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    assert_eq!(mock.asked("film"), 2);
    // Not charged: the title has its whole budget.
    assert_eq!(failed_plays_until_paused(&mock, &host, &title).await, 2);
    // Not counted: the relay still has its second refresh.
    tokio::time::advance(10 * MINUTE).await;
    mock.expire();
    assert_eq!(bytes(&host, &relay, 0, 99).await, film(0, 99));
    assert_eq!(mock.asked("film"), 3);
}

// ---------------------------------------------------------------------------
// Work that outlives its addon
// ---------------------------------------------------------------------------

/// An addon removed while one of its links is being resolved gets nothing
/// back, whatever the link then answers: a debrid file that would have
/// been handed out is not, and a rate limit is not held against the same
/// URL when it is added again. (The file used to be returned, and the
/// cool-down used to be written back after the removal had swept it.)
#[tokio::test]
async fn a_resolve_that_outlives_its_addon_returns_nothing_and_leaves_no_trace() {
    let mock = MemoryAio::new(&names(&["cdn", "limited", "film"]));
    mock.link("cdn", Some(MemoryLink::Cdn));
    mock.link("limited", Some(MemoryLink::Status(429, "300")));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let configured = || with_addon("aio", mock.secret(false));

    for name in ["cdn", "limited", "film"] {
        let id = ticket(&host, &title, name).await;
        let link_gate = mock.gate_links();
        let before = mock.arrivals(LINKS);
        let playing = tokio::spawn({
            let (host, id) = (host.clone(), id.clone());
            async move { host.resolve_playback(&id).await }
        });
        mock.arrived(LINKS, before + 1).await;

        // Removed while the addon is working on its answer.
        host.update_secrets(SecretConfig::default());
        link_gate.add_permits(1);
        let answer = playing.await.unwrap();
        assert_eq!(
            answer.map(|_| ()).unwrap_err(),
            PlaybackError::AddonChanged,
            "{name}"
        );
        mock.ungate_links();
        host.update_secrets(configured());
    }

    // The same URL, configured again, starts clean: its links are asked,
    // not answered from a cool-down the removed addon left behind.
    let id = ticket(&host, &title, "cdn").await;
    let before = mock.asked("cdn");
    match host.resolve_playback(&id).await.unwrap() {
        AddonPlayback::Direct(file) => assert_eq!(file.direct_url().unwrap(), MEMORY_CDN),
        AddonPlayback::Relay(..) => panic!("a debrid file"),
    }
    assert_eq!(mock.asked("cdn"), before + 1);
}

/// A play that is still waiting for a resolve slot when its addon is
/// removed never asks the addon anything once it gets one.
#[tokio::test]
async fn a_resolve_still_waiting_for_a_slot_when_its_addon_goes_asks_nothing() {
    let mock = budget_mock();
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let link_gate = mock.gate_links();
    let mut held = Vec::new();
    for (n, name) in ["h1", "h2", "h3", "h4"].into_iter().enumerate() {
        let id = ticket(&host, &title, name).await;
        let host = host.clone();
        held.push(tokio::spawn(
            async move { host.resolve_playback(&id).await },
        ));
        mock.arrived(LINKS, 1 + n).await;
    }
    let id = ticket(&host, &title, "film").await;
    let queued = tokio::spawn({
        let host = host.clone();
        async move { host.resolve_playback(&id).await }
    });
    settle().await;
    assert!(!queued.is_finished());

    host.update_secrets(SecretConfig::default());
    link_gate.add_permits(4);
    assert_eq!(
        queued.await.unwrap().map(|_| ()).unwrap_err(),
        PlaybackError::AddonChanged
    );
    assert_eq!(mock.asked("film"), 0, "the removed addon was not asked");
    for held in held {
        assert_eq!(
            held.await.unwrap().map(|_| ()).unwrap_err(),
            PlaybackError::AddonChanged
        );
    }
}

/// A refresh in flight when its addon is removed stops there: the range
/// waiting for it fails at once, and nothing of it is held against the
/// same URL when it is added again.
#[tokio::test]
async fn a_refresh_that_outlives_its_addon_returns_nothing_and_leaves_no_trace() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let id = ticket(&host, &title, "film").await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());

    mock.expire();
    mock.link("film", Some(MemoryLink::Status(429, "300")));
    let link_gate = mock.gate_links();
    let waiting = spawn_open(&host, &relay, 0, 99, MINUTE);
    mock.arrived(LINKS, 2).await;

    host.update_secrets(SecretConfig::default());
    let stopped = tokio::time::timeout(Duration::from_secs(1), waiting)
        .await
        .expect("stopped with the addon, not left to its deadline")
        .unwrap();
    assert_eq!(stopped.unwrap_err(), PlaybackError::AddonChanged);
    // Whatever the link answers now, it is answering nobody.
    link_gate.add_permits(1);
    settle().await;
    mock.ungate_links();
    mock.link("film", None);
    assert!(!host.relay_is_live(&relay));

    host.update_secrets(with_addon("aio", mock.secret(false)));
    let id = ticket(&host, &title, "film").await;
    let reborn = relay_of(host.resolve_playback(&id).await.unwrap());
    assert_eq!(bytes(&host, &reborn, 0, 99).await, film(0, 99));
}

/// A search that is still out when its addon is removed mints no tickets
/// for it: nothing could ever play them, and their links would sit in
/// memory until they expired.
#[tokio::test]
async fn a_scrape_that_outlives_its_addon_mints_no_tickets() {
    let mock = MemoryAio::new(&names(&["film", "second"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let listing_gate = mock.gate_listings();
    let searching = tokio::spawn({
        let (host, title) = (host.clone(), title.clone());
        async move { scrape(&host, &title).await }
    });
    mock.arrived(LISTINGS, 1).await;

    host.update_secrets(SecretConfig::default());
    listing_gate.add_permits(1);
    let streams = searching.await.unwrap();
    assert!(
        streams
            .iter()
            .all(|s| !PluginHost::is_playback_stream(&s.id)),
        "{streams:#?}"
    );

    // Configured again, the same search mints them as usual.
    *mock.listing_gate.lock().unwrap() = None;
    host.update_secrets(with_addon("aio", mock.secret(false)));
    let streams = scrape(&host, &title).await;
    assert_eq!(
        streams
            .iter()
            .filter(|s| PluginHost::is_playback_stream(&s.id))
            .count(),
        2
    );
}

// ---------------------------------------------------------------------------
// A relay and the ticket it was played from
// ---------------------------------------------------------------------------

/// A ticket lives six hours from the last search, a relay six hours from
/// the last press of play. A relay played late in its ticket's life goes on
/// after the ticket has expired: its open body reads on, and new ranges
/// open.
#[tokio::test]
async fn a_relay_outlives_the_ticket_it_was_played_from() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let id = ticket(&host, &fresh_title(), "film").await;
    tokio::time::advance(5 * HOUR).await;
    let relay = relay_of(host.resolve_playback(&id).await.unwrap());
    let gate = mock.gate_bodies();
    let mut reading = open(&host, &relay, 0, 1999).await.unwrap();
    let mut seen = reading.body.next().await.unwrap().unwrap().to_vec();
    mock.ungate_bodies();

    // A minute short of the ticket's six hours it still plays.
    tokio::time::advance(HOUR - MINUTE).await;
    let later = relay_of(host.resolve_playback(&id).await.unwrap());
    assert_ne!(later.id(), relay.id(), "a relay of its own by now");
    assert_eq!(mock.asked("film"), 2);
    tokio::time::advance(2 * MINUTE).await;
    assert_eq!(
        host.resolve_playback(&id).await.unwrap_err(),
        PlaybackError::Expired,
        "the ticket is six hours and a minute old"
    );
    assert_eq!(mock.asked("film"), 2, "an expired ticket asks nothing");

    // The relay was pressed an hour ago, and plays on.
    assert!(host.relay_is_live(&relay));
    assert_eq!(bytes(&host, &relay, 2000, 2999).await, film(2000, 2999));
    gate.add_permits(1);
    let (rest, err) = read(reading).await;
    assert_eq!(err, None);
    seen.extend_from_slice(&rest);
    assert_eq!(seen, film(0, 1999));
}

/// A relay's six hours count from the press of play, not from the moment
/// the addon got round to answering it.
#[tokio::test]
async fn a_relays_six_hours_count_from_the_press_of_play() {
    let mock = MemoryAio::new(&names(&["film"]));
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let id = ticket(&host, &fresh_title(), "film").await;
    // The addon takes half a minute over the link.
    let link_gate = mock.gate_links();
    let playing = tokio::spawn({
        let host = host.clone();
        async move { host.resolve_playback(&id).await }
    });
    mock.arrived(LINKS, 1).await;
    tokio::time::advance(30 * Duration::from_secs(1)).await;
    link_gate.add_permits(1);
    let relay = relay_of(playing.await.unwrap().unwrap());

    tokio::time::advance(6 * HOUR - 31 * Duration::from_secs(1)).await;
    assert!(host.relay_is_live(&relay), "a second short of six hours");
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(!host.relay_is_live(&relay), "six hours after the press");
    assert_eq!(
        open(&host, &relay, 0, 99).await.unwrap_err(),
        PlaybackError::Expired
    );
}

/// A busy search can evict a ticket: the store holds 16,384 of them, oldest
/// out first. The file being played from that ticket keeps playing.
#[tokio::test]
async fn a_relay_outlives_a_ticket_that_a_busy_search_evicted() {
    const MAX_TICKETS: usize = 16_384;
    // The most link streams one listing may carry.
    let all: Vec<String> = (0..200).map(|n| format!("s{n}")).collect();
    let mock = MemoryAio::new(&all);
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let first = scrape(&host, &fresh_title()).await;
    let tickets: Vec<&String> = first
        .iter()
        .filter(|s| PluginHost::is_playback_stream(&s.id))
        .map(|s| &s.id)
        .collect();
    assert_eq!(tickets.len(), 200);
    let id = tickets[0];
    let relay = relay_of(host.resolve_playback(id).await.unwrap());
    let gate = mock.gate_bodies();
    let mut reading = open(&host, &relay, 0, 1999).await.unwrap();
    let mut seen = reading.body.next().await.unwrap().unwrap().to_vec();
    mock.ungate_bodies();

    // Searches for other titles fill the store past its bound.
    for _ in 0..MAX_TICKETS / 200 {
        assert_eq!(scrape(&host, &fresh_title()).await.len(), 200);
    }
    assert_eq!(
        host.resolve_playback(id).await.unwrap_err(),
        PlaybackError::Expired,
        "the ticket was evicted"
    );
    assert_eq!(mock.asked("s0"), 1);

    assert!(host.relay_is_live(&relay));
    assert_eq!(bytes(&host, &relay, 2000, 2999).await, film(2000, 2999));
    gate.add_permits(1);
    let (rest, err) = read(reading).await;
    assert_eq!(err, None);
    seen.extend_from_slice(&rest);
    assert_eq!(seen, film(0, 1999));
}
