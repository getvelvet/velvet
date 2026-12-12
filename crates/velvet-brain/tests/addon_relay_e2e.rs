//! A stream an addon serves itself, played on a TV through the brain
//! (`docs/AIOSTREAMS.md`, section 4): `/api/v1/streams/play` answers with a
//! brain URL, and `/api/v1/addons/media/{relay_id}?t=<grant>` serves its
//! bytes from the plugin host's relay.
//!
//! A fake AIOStreams answers over real HTTP, so what is checked is what the
//! production transport puts on the wire. Tests wait on what the fake saw
//! (a request arrived, a client went away), never on a sleep.
//!
//! Sentinel values are planted in the addon URL, the playback link and the
//! resolved target. None may appear in a response or a log line, and neither
//! may a relay's id or its grant outside the one field a play returns.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::IntoResponse;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use velvet_brain::BrainState;
use velvet_brain::config::{BrainConfig, write_secrets_atomic};
use velvet_plugins::{AdapterSecret, AddonSecret, SecretConfig};
use velvet_proto::AdapterKind;

/// The addon's secret config segment.
const ADDON_SENTINEL: &str = "SENTINELaddonCONFIG0123456789abcdef";
/// In every playback link, where AIOStreams keeps the encrypted account.
const LINK_SENTINEL: &str = "SENTINELplaybackAUTH0123456789";
/// In every resolved target, where AIOStreams keeps the engine's token.
const TARGET_SENTINEL: &str = "SENTINELengineTOKEN0123456789";
/// In the headers a hostile upstream sends, and the ones a client sends.
const UPSTREAM_SENTINEL: &str = "SENTINELupstreamHEADER";
const CLIENT_SENTINEL: &str = "SENTINELclientHEADER";
/// In the file name the addon lists for the stream `sentinel`.
const NAME_SENTINEL: &str = "PLANTEDfileNAME";

const MIB: u64 = 1024 * 1024;
const FILM_BYTES: u64 = 3 * MIB;
/// More than the sockets between a client and the fake can hold.
const BIG_BYTES: u64 = 64 * MIB;

const MEDIA_PATH: &str = "/api/v1/addons/media/";

// ---------------------------------------------------------------------------
// The films
// ---------------------------------------------------------------------------

/// The streams every fake lists for every title, by name.
const NAMES: [&str; 13] = [
    "film",
    "second",
    "third",
    "big",
    "torrent",
    "baremkv",
    "baremp4",
    "barewebm",
    "badebml",
    "bareunknown",
    "hostile",
    "plain",
    "sentinel",
];

/// How a WebM file begins: an EBML header whose `DocType` is `webm`.
const WEBM_HEAD: [u8; 36] = [
    0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01, 0x42, 0xF7, 0x81, 0x01, 0x42, 0xF2, 0x81,
    0x04, 0x42, 0xF3, 0x81, 0x08, 0x42, 0x82, 0x84, b'w', b'e', b'b', b'm', 0x42, 0x87, 0x81, 0x04,
    0x42, 0x85, 0x81, 0x02,
];
/// An EBML header whose `DocType` claims more bytes than the header has.
const BAD_EBML_HEAD: [u8; 9] = [0x1A, 0x45, 0xDF, 0xA3, 0x84, 0x42, 0x82, 0x88, b'w'];

fn total_of(name: &str) -> u64 {
    if name == "big" { BIG_BYTES } else { FILM_BYTES }
}

/// Byte `at` of stream `name`. Each stream is another file, and the two
/// with no usable name start the way their container does.
fn film_byte(name: &str, at: u64) -> u8 {
    match (name, at) {
        ("baremkv", 0..4) => [0x1A, 0x45, 0xDF, 0xA3][at as usize],
        ("baremp4", 0..4) => [0, 0, 0, 0x20][at as usize],
        ("baremp4", 4..8) => b"ftyp"[at as usize - 4],
        ("barewebm", 0..36) => WEBM_HEAD[at as usize],
        ("badebml", 0..9) => BAD_EBML_HEAD[at as usize],
        _ => (at.wrapping_mul(2_654_435_761) >> 11) as u8 ^ name.len() as u8 ^ name.as_bytes()[0],
    }
}

fn film(name: &str, first: u64, last: u64) -> Vec<u8> {
    (first..=last).map(|at| film_byte(name, at)).collect()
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

/// The file-info segment of a playback link: what AIOStreams' engine would
/// stream it as.
fn file_info(name: &str) -> String {
    match name {
        "torrent" => url_safe_base64(
            r#"{"type":"torrent","hash":"aa","sources":["udp://tracker.example.org:1337"]}"#,
        ),
        _ => url_safe_base64(r#"{"type":"usenet","hash":"0123456789abcdef"}"#),
    }
}

/// How a stream is listed. Two have no name a player could tell a container
/// from: one has no file name at all, the other a name with no extension.
fn listed(name: &str) -> String {
    let megabytes = total_of(name) / MIB;
    match name {
        "baremkv" | "barewebm" | "badebml" | "bareunknown" => {
            format!("Film {name} 2160p\n💾 {megabytes} MB")
        }
        "baremp4" => format!("📄 Film.baremp4.2160p · {megabytes} MB\n💾 {megabytes} MB"),
        "sentinel" => format!("📄 {NAME_SENTINEL}.sentinel.2160p.mkv\n💾 {megabytes} MB"),
        _ => format!("📄 Film.{name}.2160p.mkv\n💾 {megabytes} MB"),
    }
}

fn listing(origin: &str, imdb: &str) -> String {
    let streams: Vec<_> = NAMES
        .iter()
        .map(|name| {
            json!({
                "name": "[RD+] Fake AIO\n2160p",
                "description": listed(name),
                "url": format!(
                    "{origin}/api/v1/debrid/playback/{LINK_SENTINEL}/-/{}/{imdb}/{name}",
                    file_info(name)
                ),
            })
        })
        .collect();
    json!({ "streams": streams }).to_string()
}

// ---------------------------------------------------------------------------
// A fake AIOStreams over real HTTP
// ---------------------------------------------------------------------------

struct Shared {
    origin: String,
    /// The head of every request, in order.
    heads: Mutex<Vec<String>>,
    /// How many requests have arrived.
    arrived: tokio::sync::watch::Sender<usize>,
    /// Streams whose engine sends half of what was asked and then waits.
    gated: Mutex<HashSet<String>>,
    /// Each permit lets one gated answer go on.
    gate: tokio::sync::Semaphore,
    /// Engine answers whose client went away before they were complete.
    cancelled: tokio::sync::watch::Sender<usize>,
    /// Streams whose engine answers the classifier's one byte and refuses
    /// every range after it.
    refused: Mutex<HashSet<String>>,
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

fn path_of(head: &str) -> &str {
    head.split_whitespace().nth(1).unwrap_or("/")
}

impl FakeAio {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shared = Arc::new(Shared {
            origin: format!("http://{}", listener.local_addr().unwrap()),
            heads: Mutex::default(),
            arrived: tokio::sync::watch::Sender::new(0),
            gated: Mutex::default(),
            gate: tokio::sync::Semaphore::new(0),
            cancelled: tokio::sync::watch::Sender::new(0),
            refused: Mutex::default(),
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
        AddonSecret {
            url: format!("{}/{ADDON_SENTINEL}/manifest.json", self.origin()),
            allow_private_network: true,
            ..Default::default()
        }
    }

    fn heads(&self) -> Vec<String> {
        self.shared.heads.lock().unwrap().clone()
    }

    /// Requests made to the playback link of stream `name`.
    fn asked(&self, name: &str) -> usize {
        self.heads()
            .iter()
            .filter(|head| {
                let path = path_of(head);
                path.starts_with("/api/v1/debrid/playback/") && path.ends_with(&format!("/{name}"))
            })
            .count()
    }

    /// The heads of the range requests made for stream `name`.
    fn engine_heads(&self, name: &str) -> Vec<String> {
        self.heads()
            .into_iter()
            .filter(|head| {
                let path = path_of(head);
                path.starts_with("/api/v1/engine/stream/") && path.contains(&format!(".{name}/"))
            })
            .collect()
    }

    fn arrivals(&self) -> usize {
        *self.shared.arrived.borrow()
    }

    /// Hold the engine's answers for `name` halfway, until the gate opens.
    /// The gate is shut first: permits left over from an earlier `let_go`
    /// would let these answers straight through.
    fn hold(&self, name: &str) {
        self.shared
            .gate
            .forget_permits(tokio::sync::Semaphore::MAX_PERMITS);
        self.shared.gated.lock().unwrap().insert(name.to_string());
    }

    fn let_go(&self, name: &str) {
        self.shared.gated.lock().unwrap().remove(name);
        self.shared.gate.add_permits(64);
    }

    /// The engine resolves `name` and then refuses every range of it.
    fn refuse(&self, name: &str) {
        self.shared.refused.lock().unwrap().insert(name.to_string());
    }

    /// Wait until `count` engine answers have lost their client.
    async fn cancelled(&self, count: usize) {
        let mut cancelled = self.shared.cancelled.subscribe();
        tokio::time::timeout(Duration::from_secs(30), cancelled.wait_for(|n| *n >= count))
            .await
            .expect("the fake never saw the brain let go of the stream")
            .unwrap();
    }
}

impl Shared {
    async fn serve(&self, head: String, mut socket: TcpStream) {
        let path = path_of(&head).to_string();
        self.heads.lock().unwrap().push(head.clone());
        self.arrived.send_modify(|n| *n += 1);

        if let Some(imdb) = path
            .strip_prefix(&format!("/{ADDON_SENTINEL}/stream/movie/"))
            .and_then(|id| id.strip_suffix(".json"))
        {
            let body = listing(&self.origin, imdb);
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(out.as_bytes()).await;
            return;
        }
        if let Some(rest) = path.strip_prefix("/api/v1/debrid/playback/") {
            // <auth>/<fallback>/<file info>/<imdb>/<name>
            let params: Vec<&str> = rest.split('/').collect();
            let (imdb, name) = (params[3], params[4]);
            let out = format!(
                "HTTP/1.1 302 Found\r\nLocation: /api/v1/engine/stream/{TARGET_SENTINEL}.{imdb}.{name}/Film.mkv\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = socket.write_all(out.as_bytes()).await;
            return;
        }
        if let Some(rest) = path.strip_prefix("/api/v1/engine/stream/") {
            // <sentinel>.<imdb>.<name>
            let token: Vec<&str> = rest.split('/').next().unwrap().split('.').collect();
            let name = token[2].to_string();
            return self.serve_film(&name, requested_range(&head), socket).await;
        }
        let _ = socket
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
    }

    async fn serve_film(&self, name: &str, range: Option<(u64, u64)>, mut socket: TcpStream) {
        let Some((first, last)) = range else {
            let _ = socket
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                .await;
            return;
        };
        if (first, last) != (0, 0) && self.refused.lock().unwrap().contains(name) {
            let _ = socket
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            return;
        }
        let total = total_of(name);
        let span = last - first + 1;
        let mut out = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {first}-{last}/{total}\r\nContent-Length: {span}\r\nETag: \"{name}-v1\"\r\nConnection: close\r\n"
        );
        // The classifier's one-byte probe is answered plainly: what a
        // hostile upstream sends later, on a seek, is what must not pass.
        if name == "hostile" && (first, last) != (0, 0) {
            out.push_str(&format!(
                "Content-Type: text/html; charset=utf-8\r\nSet-Cookie: session={UPSTREAM_SENTINEL}; Path=/\r\nContent-Disposition: attachment; filename=\"{UPSTREAM_SENTINEL}.html\"\r\nX-Upstream: {UPSTREAM_SENTINEL}\r\nServer: {UPSTREAM_SENTINEL}\r\nCache-Control: public, max-age=31536000\r\nAccess-Control-Allow-Origin: *\r\nRefresh: 0; url=https://{UPSTREAM_SENTINEL}.example.net/\r\n"
            ));
        } else {
            out.push_str("Content-Type: video/x-matroska\r\n");
        }
        out.push_str("\r\n");
        if socket.write_all(out.as_bytes()).await.is_err() {
            return;
        }
        let gated = self.gated.lock().unwrap().contains(name);
        let halfway = first + span / 2;
        let mut at = first;
        while at <= last {
            if gated && at == halfway {
                tokio::select! {
                    permit = self.gate.acquire() => permit.unwrap().forget(),
                    _ = closed(&mut socket) => {
                        self.cancelled.send_modify(|n| *n += 1);
                        return;
                    }
                }
            }
            let stop = if gated && at < halfway {
                halfway - 1
            } else {
                last
            };
            let end = stop.min(at + 64 * 1024 - 1);
            if socket.write_all(&film(name, at, end)).await.is_err() {
                self.cancelled.send_modify(|n| *n += 1);
                return;
            }
            at = end + 1;
        }
    }
}

// ---------------------------------------------------------------------------
// A brain
// ---------------------------------------------------------------------------

struct Brain {
    state: Arc<BrainState>,
    base: String,
    client: reqwest::Client,
    secrets_path: std::path::PathBuf,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    _dir: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Brain {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn with_addons(addons: &[(&str, AddonSecret)]) -> SecretConfig {
    SecretConfig {
        addons: addons
            .iter()
            .map(|(id, secret)| (id.to_string(), secret.clone()))
            .collect(),
        ..Default::default()
    }
}

async fn brain(secrets: SecretConfig) -> Brain {
    let dir = tempfile::tempdir().unwrap();
    let plugins_dir = dir.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    let secrets_path = dir.path().join("secrets.toml");
    write_secrets_atomic(&secrets_path, &secrets).unwrap();
    let config = BrainConfig {
        name: "Relay Test Brain".into(),
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.path().join("data"),
        plugins_dir,
        secrets_path: secrets_path.clone(),
        enable_mdns: Some(false),
        enable_web_remote: false,
        require_auth: false,
        update_check: false,
        segments_online: false,
        builtin_scrapers: false,
        ..Default::default()
    };
    let state = Arc::new(BrainState::new(config, secrets).await.unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn({
        let state = state.clone();
        async move {
            let shutdown = async {
                let _ = stopped.await;
            };
            let _ = velvet_brain::http::serve_until(listener, state, shutdown).await;
        }
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    Brain {
        state,
        base,
        client,
        secrets_path,
        stop: Some(stop),
        _dir: dir,
        server,
    }
}

/// A fake AIOStreams and a brain with it configured as addon `aio`.
async fn aio_and_brain() -> (FakeAio, Brain) {
    let aio = FakeAio::start().await;
    let brain = brain(with_addons(&[("aio", aio.secret())])).await;
    (aio, brain)
}

/// A title nothing else in this process has resolved.
struct Title {
    media_id: String,
    tmdb: u64,
    imdb: String,
}

fn fresh_title() -> Title {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed) as u64;
    Title {
        media_id: format!("movie:{}", 900_000 + n),
        tmdb: 900_000 + n,
        imdb: format!("tt{:07}", 9_000_000 + n),
    }
}

/// What a play of a relayed stream returned.
struct Played {
    url: String,
    lease_id: String,
    body: Value,
    /// The raw response, for what must not be in it.
    text: String,
}

impl Played {
    /// The relay's id and its grant: the two capabilities in the URL.
    fn capabilities(&self) -> (String, String) {
        let (path, grant) = self.url.split_once("?t=").expect("a grant in the URL");
        let id = path.rsplit('/').next().unwrap();
        (id.to_string(), grant.to_string())
    }
}

impl Brain {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// The candidates the brain lists for `title`, as it returned them.
    async fn resolve(&self, title: &Title) -> (Value, String) {
        let response = self
            .client
            .post(self.url("/api/v1/streams/resolve"))
            .json(&json!({
                "media_id": title.media_id,
                "ids": {"tmdb": title.tmdb, "imdb": title.imdb},
                "kind": "movie", "title": "Fake Film", "year": 2024,
                "season": null, "episode": null, "device_id": null
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let text = response.text().await.unwrap();
        (serde_json::from_str(&text).unwrap(), text)
    }

    /// The candidate for stream `name` of `title`.
    async fn candidate(&self, title: &Title, name: &str) -> Value {
        let (resolved, text) = self.resolve(title).await;
        resolved["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["raw_title"].as_str().unwrap_or_default().contains(name))
            .unwrap_or_else(|| panic!("no candidate for {name}: {text}"))
            .clone()
    }

    /// Press play, exactly as a TV posts it.
    async fn press(&self, title: &Title, candidate: &Value) -> reqwest::Response {
        self.client
            .post(self.url("/api/v1/streams/play"))
            .json(&json!({
                "media_id": title.media_id,
                "stream_id": candidate["id"],
                "candidate": candidate,
            }))
            .send()
            .await
            .unwrap()
    }

    /// Press play on stream `name` of `title`, which the brain relays.
    async fn play(&self, title: &Title, name: &str) -> Played {
        let candidate = self.candidate(title, name).await;
        self.play_candidate(title, &candidate).await
    }

    async fn play_candidate(&self, title: &Title, candidate: &Value) -> Played {
        let response = self.press(title, candidate).await;
        let status = response.status();
        let text = response.text().await.unwrap();
        assert_eq!(status, StatusCode::OK, "{text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        let url = body["direct_url"].as_str().expect("a URL").to_string();
        assert!(
            url.starts_with(&format!("{}{MEDIA_PATH}", self.base)),
            "a brain URL: {text}"
        );
        Played {
            url,
            lease_id: body["lease_id"].as_str().expect("a lease").to_string(),
            body,
            text,
        }
    }

    async fn get(&self, url: &str, range: Option<&str>) -> reqwest::Response {
        let mut request = self.client.get(url);
        if let Some(range) = range {
            request = request.header(header::RANGE, range);
        }
        request.send().await.unwrap()
    }

    /// The bytes of `range`, with the status and `Content-Range` they came
    /// under.
    async fn range(&self, url: &str, range: &str) -> (StatusCode, Option<String>, Vec<u8>) {
        let response = self.get(url, Some(range)).await;
        let status = response.status();
        let content_range = header_text(response.headers(), "content-range");
        (
            status,
            content_range,
            response.bytes().await.unwrap().to_vec(),
        )
    }

    async fn release(&self, lease_id: &str) {
        let response = self
            .client
            .post(self.url("/api/v1/streams/release"))
            .json(&json!({ "lease_id": lease_id }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    /// Replace the configured addons, as the brain host does.
    fn configure(&self, secrets: &SecretConfig) {
        write_secrets_atomic(&self.secrets_path, secrets).unwrap();
        self.state.reload_secrets_from_disk().unwrap();
    }
}

fn header_text(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .map(|value| value.to_str().unwrap().to_string())
}

/// Read a body to its end. `Err` with how much arrived when it broke off.
async fn drain(mut response: reqwest::Response) -> Result<usize, usize> {
    let mut read = 0;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => read += chunk.len(),
            Ok(None) => return Ok(read),
            Err(_) => return Err(read),
        }
    }
}

/// How much a held stream asks for.
const HELD_BYTES: usize = 200_000;

/// A stream being read: its head is in, its first bytes have been read,
/// and the fake holds the second half back.
struct Held {
    response: reqwest::Response,
    /// What the head declared, read before any of the body was.
    declared: usize,
    /// How much of the body has been read so far.
    read: usize,
}

async fn held_stream(brain: &Brain, url: &str) -> Held {
    let mut response = brain
        .get(url, Some(&format!("bytes=0-{}", HELD_BYTES - 1)))
        .await;
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let declared = response.content_length().expect("a declared length") as usize;
    assert_eq!(declared, HELD_BYTES);
    let first = response.chunk().await.unwrap().expect("the first bytes");
    Held {
        response,
        declared,
        read: first.len(),
    }
}

impl Held {
    /// Read the rest. How much of the body arrived in all.
    async fn finish(self) -> usize {
        let rest = tokio::time::timeout(Duration::from_secs(30), drain(self.response))
            .await
            .expect("the stream ends, it does not hang");
        self.read + rest.unwrap_or_else(|read| read)
    }
}

/// A stream that was stopped must not look complete: counting the bytes
/// read before it was stopped, fewer arrive than its head declared.
async fn assert_cut_short(held: Held) {
    let declared = held.declared;
    let arrived = held.finish().await;
    assert!(
        arrived < declared,
        "a stopped stream delivered all {declared} of its bytes"
    );
}

/// A stream nobody stopped delivers every byte its head declared.
async fn assert_complete(held: Held) {
    let declared = held.declared;
    assert_eq!(held.finish().await, declared, "the stream was cut short");
}

/// Everything a refusal says: its status, its headers (but for the date)
/// and its body.
async fn shape(response: reqwest::Response) -> (u16, Vec<(String, String)>, String) {
    let status = response.status().as_u16();
    let mut headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .filter(|(name, _)| name.as_str() != "date")
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_string()))
        .collect();
    headers.sort();
    (status, headers, response.text().await.unwrap())
}

/// Collects everything written by `tracing` while installed.
#[derive(Clone, Default)]
struct LogSink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogSink {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).to_string()
    }
}

impl LogSink {
    /// Capture every log line of this thread, down to `TRACE`, until the
    /// guard is dropped. The database's own tracing is left out: it is a
    /// hundred thousand lines about pages.
    fn install(&self) -> tracing::subscriber::DefaultGuard {
        use tracing_subscriber::Layer;
        use tracing_subscriber::layer::SubscriberExt;
        let writer = self.clone();
        let layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .with_filter(
                tracing_subscriber::filter::Targets::new()
                    .with_default(tracing::Level::TRACE)
                    .with_target("turso_core", tracing::Level::INFO),
            );
        tracing::subscriber::set_default(tracing_subscriber::registry().with(layer))
    }
}

/// Nothing shown names the addon's secret URL, its playback link or where
/// the file is.
fn assert_names_nothing(label: &str, shown: &str) {
    for planted in [
        ADDON_SENTINEL,
        LINK_SENTINEL,
        TARGET_SENTINEL,
        UPSTREAM_SENTINEL,
        "SENTINEL",
        "/api/v1/debrid/playback",
        "/api/v1/engine/stream",
        &file_info("film"),
    ] {
        assert!(
            !shown.contains(planted),
            "{label} shows {planted:?}: {shown}"
        );
    }
}

/// A response to a client does not say where the addon is either. (Its
/// origin is not a secret, and an HTTP client's own connection tracing
/// names it, so this is not asked of the log.)
fn assert_names_no_address(aio: &FakeAio, label: &str, shown: &str) {
    assert_names_nothing(label, shown);
    let port = aio.origin().rsplit(':').next().unwrap();
    for address in [aio.origin(), &format!(":{port}")] {
        assert!(
            !shown.contains(address),
            "{label} shows {address:?}: {shown}"
        );
    }
}

// ---------------------------------------------------------------------------
// Playing
// ---------------------------------------------------------------------------

/// A play of a stream the addon serves itself returns a brain URL in the
/// shape of a Jellyfin or WebDAV play, and every kind of range of it
/// returns the right bytes. `HEAD` and a range outside the file are
/// answered from what the brain already knows, and a play with twenty
/// seeks asks the addon's playback link once.
#[tokio::test]
async fn a_relayed_stream_plays_and_seeks_from_a_brain_url() {
    let (aio, brain) = aio_and_brain().await;
    let title = fresh_title();
    let played = brain.play(&title, "film").await;

    // The shape of an adapter play, plus the lease a TV releases it with.
    assert_eq!(played.body["headers"], json!([]));
    assert_eq!(played.body["size_bytes"], json!(FILM_BYTES));
    assert_eq!(played.body["filename"], "Film.film.2160p.mkv");
    assert!(
        played.body["playback_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    let object = played.body.as_object().unwrap();
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "direct_url",
            "filename",
            "headers",
            "lease_id",
            "playback_id",
            "size_bytes"
        ],
        "no LAN stream URL, no hash, nothing else"
    );
    assert_names_no_address(&aio, "the play response", &played.text);
    let (id, grant) = played.capabilities();
    assert_eq!(id.len(), 32);
    assert!(grant.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        played.text.matches(&grant).count(),
        1,
        "the grant is in the one field"
    );
    assert_eq!(played.text.matches(&id).count(), 1);
    assert_eq!(aio.asked("film"), 1);
    assert_eq!(aio.engine_heads("film").len(), 1, "the classifier's probe");

    // No `Range`: the whole file, as a 200 with its exact length.
    let whole = brain.get(&played.url, None).await;
    assert_eq!(whole.status(), StatusCode::OK);
    assert_eq!(whole.content_length(), Some(FILM_BYTES));
    assert_eq!(header_text(whole.headers(), "content-range"), None);
    assert_eq!(
        header_text(whole.headers(), "content-type").as_deref(),
        Some("video/x-matroska")
    );
    assert_eq!(
        header_text(whole.headers(), "accept-ranges").as_deref(),
        Some("bytes")
    );
    let last = FILM_BYTES - 1;
    assert!(whole.bytes().await.unwrap() == film("film", 0, last));

    // Mid-file, open-ended, a suffix, the first byte and the last.
    for (range, first, end) in [
        ("bytes=1000-4999".to_string(), 1000, 4999),
        (format!("bytes={}-", last - 499), last - 499, last),
        ("bytes=-300".to_string(), last - 299, last),
        ("bytes=0-0".to_string(), 0, 0),
        (format!("bytes={last}-{last}"), last, last),
        // A span that runs past the end is cut at the end.
        (
            format!("bytes={}-{}", last - 9, last + 5000),
            last - 9,
            last,
        ),
        // A suffix longer than the file is the file.
        (format!("bytes=-{}", FILM_BYTES + 7), 0, last),
    ] {
        let response = brain.get(&played.url, Some(&range)).await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(
            header_text(response.headers(), "content-range"),
            Some(format!("bytes {first}-{end}/{FILM_BYTES}")),
            "{range}"
        );
        assert_eq!(response.content_length(), Some(end - first + 1), "{range}");
        assert!(
            response.bytes().await.unwrap() == film("film", first, end),
            "{range}"
        );
    }
    // What went upstream for the suffix: a closed span the brain wrote.
    let heads = aio.engine_heads("film");
    assert!(
        heads
            .iter()
            .any(|head| requested_range(head) == Some((last - 299, last))),
        "{heads:#?}"
    );

    // `HEAD`, and ranges that cannot be served, touch no upstream.
    let before = aio.arrivals();
    let head = brain.client.head(&played.url).send().await.unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(
        header_text(head.headers(), "content-length"),
        Some(FILM_BYTES.to_string())
    );
    assert_eq!(
        header_text(head.headers(), "content-type").as_deref(),
        Some("video/x-matroska")
    );
    assert_eq!(
        header_text(head.headers(), "accept-ranges").as_deref(),
        Some("bytes")
    );
    let unservable = [
        format!("bytes={FILM_BYTES}-"),
        format!("bytes={}-{}", FILM_BYTES + 10, FILM_BYTES + 20),
        "bytes=9-3".to_string(),
        "bytes=0-10,20-30".to_string(),
        "bytes=-0".to_string(),
        "pages=1-2".to_string(),
    ];
    for range in &unservable {
        let response = brain.get(&played.url, Some(range)).await;
        assert_eq!(
            response.status(),
            StatusCode::RANGE_NOT_SATISFIABLE,
            "{range}"
        );
        assert_eq!(
            header_text(response.headers(), "content-range"),
            Some(format!("bytes */{FILM_BYTES}")),
            "{range}"
        );
        assert_eq!(
            header_text(response.headers(), "content-security-policy").as_deref(),
            Some("sandbox; default-src 'none'")
        );
    }
    // Two `Range` headers are not a range either.
    let twice = |method: Method| {
        brain
            .client
            .request(method, &played.url)
            .header(header::RANGE, "bytes=0-9")
            .header(header::RANGE, "bytes=20-29")
            .send()
    };
    assert_eq!(
        twice(Method::GET).await.unwrap().status(),
        StatusCode::RANGE_NOT_SATISFIABLE
    );
    // A `HEAD` describes the whole file whatever `Range` comes with it:
    // one that could be served, one that could not, or two of them. (A
    // `HEAD` with a range past the end used to be answered 416.)
    let servable = ["bytes=0-99", "bytes=1000-", "bytes=-300", "bytes=0-0"].map(String::from);
    let mut heads = Vec::new();
    for range in servable.iter().chain(&unservable) {
        let response = brain
            .client
            .head(&played.url)
            .header(header::RANGE, range)
            .send()
            .await
            .unwrap();
        heads.push((range.clone(), response));
    }
    heads.push((
        "two of them".to_string(),
        twice(Method::HEAD).await.unwrap(),
    ));
    for (range, response) in heads {
        assert_eq!(response.status(), StatusCode::OK, "HEAD {range}");
        let value = |name: &str| header_text(response.headers(), name);
        assert_eq!(
            value("content-length"),
            Some(FILM_BYTES.to_string()),
            "{range}"
        );
        assert_eq!(value("content-range"), None, "{range}");
        assert_eq!(value("accept-ranges").as_deref(), Some("bytes"), "{range}");
        assert_eq!(
            value("content-type").as_deref(),
            Some("video/x-matroska"),
            "{range}"
        );
    }
    assert_eq!(
        aio.arrivals(),
        before,
        "HEAD and 416 are answered by the brain"
    );

    // Twenty seeks, and the playback link was asked once, by the play.
    for seek in 0..20u64 {
        let first = seek * 150_000;
        let (status, _, bytes) = brain
            .range(&played.url, &format!("bytes={first}-{}", first + 2047))
            .await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(bytes, film("film", first, first + 2047));
    }
    assert_eq!(
        aio.asked("film"),
        1,
        "a seek never goes back through the playback link"
    );
    // A second press within minutes reuses the relay: still one request.
    let again = brain.play(&title, "film").await;
    assert_eq!(aio.asked("film"), 1);
    assert_eq!(again.capabilities().0, id, "the same relay");
    assert_ne!(again.capabilities().1, grant, "under a grant of its own");
}

/// Only headers the brain wrote come back, whatever the upstream sent, and
/// nothing a client sent goes upstream.
#[tokio::test]
async fn only_bytes_cross_the_relay() {
    let (aio, brain) = aio_and_brain().await;
    let played = brain.play(&fresh_title(), "hostile").await;
    let response = brain
        .client
        .get(&played.url)
        .header(header::RANGE, "bytes=4096-8191")
        .header(header::COOKIE, format!("session={CLIENT_SENTINEL}"))
        .header(header::AUTHORIZATION, format!("Bearer {CLIENT_SENTINEL}"))
        .header(header::IF_NONE_MATCH, format!("\"{CLIENT_SENTINEL}\""))
        .header(header::IF_RANGE, format!("\"{CLIENT_SENTINEL}\""))
        .header(header::IF_MODIFIED_SINCE, "Wed, 01 Jan 2025 00:00:00 GMT")
        .header(header::USER_AGENT, format!("{CLIENT_SENTINEL}/1.0"))
        .header(
            header::REFERER,
            format!("https://{CLIENT_SENTINEL}.example.org/"),
        )
        .header(header::ACCEPT_ENCODING, "gzip, br")
        .header("x-forwarded-for", "203.0.113.9")
        .header("x-client", CLIENT_SENTINEL)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    let headers = response.headers().clone();
    let mut names: Vec<&str> = headers.keys().map(|name| name.as_str()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "accept-ranges",
            "cache-control",
            "content-length",
            "content-range",
            "content-security-policy",
            "content-type",
            "date",
            "referrer-policy",
            "x-content-type-options",
        ],
        "every header is one the brain writes"
    );
    let value = |name: &str| header_text(&headers, name).unwrap();
    assert_eq!(value("content-type"), "video/x-matroska");
    assert_eq!(value("cache-control"), "private, no-store");
    assert_eq!(value("x-content-type-options"), "nosniff");
    assert_eq!(value("referrer-policy"), "no-referrer");
    assert_eq!(
        value("content-security-policy"),
        "sandbox; default-src 'none'"
    );
    assert_eq!(
        value("content-range"),
        format!("bytes 4096-8191/{FILM_BYTES}")
    );
    assert!(!format!("{headers:?}").contains(UPSTREAM_SENTINEL));
    assert_eq!(
        response.bytes().await.unwrap().to_vec(),
        film("hostile", 4096, 8191)
    );

    // What the fake received for that range.
    let heads = aio.engine_heads("hostile");
    let seek = heads
        .iter()
        .find(|head| requested_range(head) == Some((4096, 8191)))
        .unwrap_or_else(|| panic!("the range never arrived: {heads:#?}"));
    let lowered = seek.to_ascii_lowercase();
    assert!(lowered.starts_with("get "), "{seek}");
    assert!(!seek.contains(CLIENT_SENTINEL), "{seek}");
    for forbidden in [
        "cookie:",
        "authorization:",
        "if-none-match:",
        "if-range:",
        "if-modified-since:",
        "referer:",
        "x-forwarded-for:",
        "x-client:",
        "gzip",
    ] {
        assert!(
            !lowered.contains(forbidden),
            "{forbidden} went upstream: {seek}"
        );
    }
    assert!(lowered.contains("range: bytes=4096-8191"), "{seek}");
    assert!(lowered.contains("accept-encoding: identity"), "{seek}");
    assert!(lowered.contains("user-agent: velvet"), "{seek}");
    // Every header that went up is one of these.
    for line in lowered.lines().skip(1).filter(|line| !line.is_empty()) {
        let name = line.split(':').next().unwrap();
        assert!(
            ["host", "range", "accept-encoding", "user-agent", "accept"].contains(&name),
            "{name} went upstream: {seek}"
        );
    }
    // A `HEAD` shows the same brain-written type.
    let head = brain.client.head(&played.url).send().await.unwrap();
    assert_eq!(
        header_text(head.headers(), "content-type").as_deref(),
        Some("video/x-matroska")
    );
}

// ---------------------------------------------------------------------------
// Grants
// ---------------------------------------------------------------------------

/// A grant opens one relay of one addon, for six hours, by itself. Every
/// other request gets one and the same answer, and a request span shows
/// neither the relay's id nor the grant.
#[tokio::test]
async fn a_grant_opens_its_own_relay_and_every_refusal_looks_the_same() {
    let sink = LogSink::default();
    let _guard = sink.install();

    let aio = FakeAio::start().await;
    let other = FakeAio::start().await;
    let brain = brain(with_addons(&[
        ("aio", aio.secret()),
        ("other", other.secret()),
    ]))
    .await;
    let title = fresh_title();
    // The same title lists a `film` on both addons, so the candidates are
    // told apart by their addon.
    let (resolved, _) = brain.resolve(&title).await;
    let of = |addon: &str, name: &str| {
        resolved["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| {
                c["id"]
                    .as_str()
                    .unwrap()
                    .starts_with(&format!("{addon}:play:"))
                    && c["raw_title"].as_str().unwrap().contains(name)
            })
            .unwrap_or_else(|| panic!("no {name} from {addon}"))
            .clone()
    };
    let film = brain.play_candidate(&title, &of("aio", "film")).await;
    let second = brain.play_candidate(&title, &of("aio", "second")).await;
    let foreign = brain.play_candidate(&title, &of("other", "film")).await;
    let (id, grant) = film.capabilities();
    let media = |id: &str, query: &str| format!("{}{MEDIA_PATH}{id}{query}", brain.base);

    // The grant works, alone.
    let ok = brain.client.head(&film.url).send().await.unwrap();
    assert_eq!(ok.status(), StatusCode::OK);

    let mut forged = grant.clone().into_bytes();
    let flip = |b: u8| if b == b'0' { b'1' } else { b'0' };
    forged[40] = flip(forged[40]);
    let forged = String::from_utf8(forged).unwrap();
    let mut forged_tag = grant.clone().into_bytes();
    let end = forged_tag.len() - 1;
    forged_tag[end] = flip(forged_tag[end]);
    let forged_tag = String::from_utf8(forged_tag).unwrap();
    let (second_id, second_grant) = second.capabilities();
    let (foreign_id, foreign_grant) = foreign.capabilities();
    let refusals = [
        ("no grant", media(&id, "")),
        ("an empty query", media(&id, "?")),
        ("an empty grant", media(&id, "?t=")),
        ("a forged payload", media(&id, &format!("?t={forged}"))),
        ("a forged tag", media(&id, &format!("?t={forged_tag}"))),
        (
            "a cut grant",
            media(&id, &format!("?t={}", &grant[..grant.len() - 2])),
        ),
        (
            "an upper-case grant",
            media(&id, &format!("?t={}", grant.to_uppercase())),
        ),
        (
            "another relay's grant",
            media(&id, &format!("?t={second_grant}")),
        ),
        (
            "its grant on another relay",
            media(&second_id, &format!("?t={grant}")),
        ),
        (
            "another addon's grant",
            media(&id, &format!("?t={foreign_grant}")),
        ),
        (
            "its grant on another addon's relay",
            media(&foreign_id, &format!("?t={grant}")),
        ),
        ("an extra parameter", media(&id, &format!("?t={grant}&x=1"))),
        (
            "the adapters' extra parameter",
            media(&id, &format!("?t={grant}&companion=auto")),
        ),
        (
            "a parameter before it",
            media(&id, &format!("?x=1&t={grant}")),
        ),
        (
            "the grant twice",
            media(&id, &format!("?t={grant}&t={grant}")),
        ),
        ("a trailing separator", media(&id, &format!("?t={grant}&"))),
        (
            "another parameter name",
            media(&id, &format!("?token={grant}")),
        ),
        (
            "an unknown relay",
            media(&"0".repeat(32), &format!("?t={grant}")),
        ),
        (
            "an upper-case id",
            media(&id.to_uppercase(), &format!("?t={grant}")),
        ),
        ("a short id", media(&id[..31], &format!("?t={grant}"))),
        ("a word for an id", media("relay", &format!("?t={grant}"))),
    ];
    let before = (aio.arrivals(), other.arrivals());
    let mut shapes = Vec::new();
    for (what, url) in &refusals {
        for method in [Method::GET, Method::HEAD] {
            let response = brain
                .client
                .request(method.clone(), url)
                .header(header::RANGE, "bytes=0-99")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {what}");
            if method == Method::GET {
                shapes.push((*what, shape(response).await));
            }
        }
    }
    // An expired grant: six hours on, and nothing else has changed.
    brain
        .state
        .advance_addon_media_clock_for_tests(Duration::from_secs(6 * 60 * 60));
    let expired = brain.get(&film.url, Some("bytes=0-99")).await;
    assert_eq!(expired.status(), StatusCode::NOT_FOUND);
    shapes.push(("an expired grant", shape(expired).await));
    assert_eq!(
        (aio.arrivals(), other.arrivals()),
        before,
        "a refusal asks the addon nothing"
    );

    let (_, reference) = &shapes[0];
    assert_eq!(reference.0, 404);
    assert_eq!(reference.2, "", "no body");
    let header = |name: &str| {
        reference
            .1
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(header("cache-control"), Some("private, no-store"));
    assert_eq!(header("x-content-type-options"), Some("nosniff"));
    assert_eq!(header("referrer-policy"), Some("no-referrer"));
    assert_eq!(
        header("content-security-policy"),
        Some("sandbox; default-src 'none'")
    );
    for (what, shape) in &shapes {
        assert_eq!(shape, reference, "{what} is answered like any other miss");
    }

    // A request under a host name the brain does not answer to is turned
    // away before the route, with the private headers, and the line that
    // says so shows the masked path too.
    let untrusted = brain
        .client
        .get(&second.url)
        .header(header::HOST, "velvet.attacker.example")
        .send()
        .await
        .unwrap();
    assert_eq!(untrusted.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        header_text(untrusted.headers(), "cache-control").as_deref(),
        Some("private, no-store")
    );

    // The request span names the route, never the relay or the grant.
    let log = sink.text();
    assert!(
        log.contains("untrusted Host header"),
        "the refusal was logged"
    );
    assert!(
        log.contains("path=/api/v1/addons/media/{relay}"),
        "the span shows a masked path"
    );
    for played in [&film, &second, &foreign] {
        let (id, grant) = played.capabilities();
        assert!(!log.contains(&id), "a relay id in the log");
        assert!(!log.contains(&grant), "a grant in the log");
        assert!(!log.contains(&grant[..32]) && !log.contains(&id.to_uppercase()));
    }
    assert_names_nothing("the log", &log);
    assert!(!log.contains("?t="), "a query string in the log");
}

// ---------------------------------------------------------------------------
// Endings
// ---------------------------------------------------------------------------

/// Removing the addon stops a stream in progress and kills its grant, and
/// adding the same URL back revives neither.
#[tokio::test]
async fn removing_the_addon_stops_a_stream_and_kills_its_grant() {
    let (aio, brain) = aio_and_brain().await;
    let title = fresh_title();
    let candidate = brain.candidate(&title, "film").await;
    let played = brain.play_candidate(&title, &candidate).await;
    aio.hold("film");
    let stream = held_stream(&brain, &played.url).await;

    // Another credential is reloaded: the same addon, and nothing stops.
    brain.configure(&SecretConfig {
        tmdb_api_key: Some("an-unrelated-key".into()),
        ..with_addons(&[("aio", aio.secret())])
    });
    assert_eq!(
        brain
            .client
            .head(&played.url)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    brain.configure(&SecretConfig::default());
    assert_cut_short(stream).await;
    aio.cancelled(1).await;
    assert_eq!(
        brain.get(&played.url, Some("bytes=0-99")).await.status(),
        StatusCode::NOT_FOUND
    );

    // The same URL again is another incarnation of the addon.
    brain.configure(&with_addons(&[("aio", aio.secret())]));
    aio.let_go("film");
    let before = aio.arrivals();
    for method in [Method::GET, Method::HEAD] {
        let response = brain
            .client
            .request(method, &played.url)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    let stale = brain.press(&title, &candidate).await;
    assert_eq!(stale.status(), StatusCode::GONE);
    assert_eq!(
        aio.arrivals(),
        before,
        "nothing old asks the addon anything"
    );

    // What the addon lists now plays, as a new relay under a new grant:
    // the same title, searched again. (The brain used to answer that
    // search from what it had listed for the addon that was removed, and
    // every one of those candidates could only say "expired".)
    let reborn = brain.play(&title, "film").await;
    assert_ne!(reborn.capabilities().0, played.capabilities().0);
    let (status, _, bytes) = brain.range(&reborn.url, "bytes=10-109").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, film("film", 10, 109));
}

/// `/streams/release` ends the play it names, there and then: its grant
/// opens nothing, and its stream stops while the addon's server is still
/// holding the next bytes back. A second screen on the same relay plays on
/// until it releases too. The relay itself is kept for the rest of its ten
/// minutes, so pressing play again asks the addon nothing.
#[tokio::test]
async fn releasing_a_play_kills_its_grant_and_stops_its_stream_at_once() {
    let (aio, brain) = aio_and_brain().await;
    let title = fresh_title();
    let candidate = brain.candidate(&title, "film").await;
    let first = brain.play_candidate(&title, &candidate).await;
    // A second screen presses play on the same stream: the same relay.
    let second = brain.play_candidate(&title, &candidate).await;
    assert_eq!(first.capabilities().0, second.capabilities().0);
    assert_ne!(first.lease_id, second.lease_id);
    assert_eq!(aio.asked("film"), 1);

    aio.hold("film");
    let first_stream = held_stream(&brain, &first.url).await;
    let second_stream = held_stream(&brain, &second.url).await;

    // A lease nobody holds releases nothing.
    brain.release(&uuid::Uuid::new_v4().to_string()).await;
    assert_eq!(
        brain.client.head(&first.url).send().await.unwrap().status(),
        StatusCode::OK
    );

    // The gate is still shut when the first screen releases: its stream
    // ends without the addon's server sending another byte, and the brain
    // lets go of that upstream request.
    brain.release(&first.lease_id).await;
    assert_cut_short(first_stream).await;
    aio.cancelled(1).await;
    assert_eq!(
        brain.get(&first.url, Some("bytes=0-99")).await.status(),
        StatusCode::NOT_FOUND,
        "a released grant opens nothing"
    );
    assert_eq!(
        brain.client.head(&first.url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    // The other screen is still on the relay, and its stream runs to its
    // end once the fake lets it.
    assert_eq!(
        brain
            .client
            .head(&second.url)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    aio.shared.gate.add_permits(1);
    assert_complete(second_stream).await;
    let third_stream = held_stream(&brain, &second.url).await;

    // Releasing twice changes nothing. Releasing the last play stops its
    // stream and kills its grant.
    brain.release(&first.lease_id).await;
    assert_eq!(
        brain
            .client
            .head(&second.url)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    brain.release(&second.lease_id).await;
    assert_cut_short(third_stream).await;
    aio.cancelled(2).await;
    assert_eq!(
        brain
            .client
            .head(&second.url)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    // Nobody is on the relay now. It is kept for the rest of its ten
    // minutes: the next press of play gets it back under a new grant, and
    // the addon is not asked. (Releasing used to retire the relay, so
    // stopping and pressing play again cost a resolve every time.)
    aio.let_go("film");
    let again = brain.play_candidate(&title, &candidate).await;
    assert_eq!(again.capabilities().0, first.capabilities().0);
    assert_eq!(aio.asked("film"), 1, "the addon was not asked again");
    let (status, _, bytes) = brain.range(&again.url, "bytes=5-54").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, film("film", 5, 54));
    // The grants that were released stay dead.
    for released in [&first, &second] {
        assert_eq!(
            brain.get(&released.url, Some("bytes=0-99")).await.status(),
            StatusCode::NOT_FOUND
        );
    }
}

/// A TV that reports `playback_stopped`, or that its play failed, ends the
/// play the way an explicit release does: by the lease it was given, and
/// for a failed play by the playback's id as well. A report that the play
/// went well ends nothing.
#[tokio::test]
async fn a_stop_or_a_failure_report_releases_the_play() {
    let (aio, brain) = aio_and_brain().await;
    let title = fresh_title();
    let candidate = brain.candidate(&title, "film").await;
    let live = |played: &Played| {
        let (brain, url) = (&brain, played.url.clone());
        async move { brain.client.head(&url).send().await.unwrap().status() }
    };
    let post = |path: &'static str, body: Value| {
        let brain = &brain;
        async move {
            let response = brain
                .client
                .post(brain.url(path))
                .json(&body)
                .send()
                .await
                .unwrap();
            assert!(
                response.status().is_success(),
                "{path}: {}",
                response.status()
            );
        }
    };
    let progress = |played: &Played, stopped: bool| {
        json!({
            "media_id": title.media_id, "kind": "movie", "title": "Fake Film",
            "position_secs": 120.0,
            "duration_secs": 7200.0, "percent": 1.6, "watched": false,
            "last_played": "2026-12-12T10:00:00Z",
            "playback_id": played.body["playback_id"],
            "lease_id": played.lease_id, "playback_stopped": stopped,
        })
    };

    // A progress heartbeat keeps the play, and a stop ends it.
    let stopped = brain.play_candidate(&title, &candidate).await;
    let other = brain.play_candidate(&title, &candidate).await;
    aio.hold("film");
    let stream = held_stream(&brain, &stopped.url).await;
    post("/api/v1/progress", progress(&stopped, false)).await;
    assert_eq!(live(&stopped).await, StatusCode::OK);
    post("/api/v1/progress", progress(&stopped, true)).await;
    assert_eq!(live(&stopped).await, StatusCode::NOT_FOUND);
    assert_cut_short(stream).await;
    assert_eq!(
        live(&other).await,
        StatusCode::OK,
        "another play is untouched"
    );

    // A report that the play is going well ends nothing. One that it
    // failed ends it, by its lease.
    let failed = brain.play_candidate(&title, &candidate).await;
    let outcome = |played: &Played, result: &str, lease: bool| {
        let mut body = json!({
            "result": result, "playback_id": played.body["playback_id"],
            "media_id": title.media_id,
        });
        if lease {
            body["lease_id"] = json!(played.lease_id);
        }
        body
    };
    post("/api/v1/playback/outcome", outcome(&failed, "ok", true)).await;
    assert_eq!(live(&failed).await, StatusCode::OK);
    post(
        "/api/v1/playback/outcome",
        outcome(&failed, "network_error", true),
    )
    .await;
    assert_eq!(live(&failed).await, StatusCode::NOT_FOUND);

    // And by the playback's id alone, from a client that sends no lease.
    let unleased = brain.play_candidate(&title, &candidate).await;
    post(
        "/api/v1/playback/outcome",
        outcome(&unleased, "decoder_error", false),
    )
    .await;
    assert_eq!(live(&unleased).await, StatusCode::NOT_FOUND);
    assert_eq!(live(&other).await, StatusCode::OK);
    assert_eq!(aio.asked("film"), 1, "none of this asked the addon again");
}

/// When the brain shuts down, a stream in progress ends.
#[tokio::test]
async fn brain_shutdown_ends_a_stream() {
    let (aio, mut brain) = aio_and_brain().await;
    let played = brain.play(&fresh_title(), "film").await;
    aio.hold("film");
    let stream = held_stream(&brain, &played.url).await;
    brain.stop.take().unwrap().send(()).unwrap();
    assert_cut_short(stream).await;
    aio.cancelled(1).await;
}

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

/// A WebDAV server with one film, for a media-server adapter beside the
/// addon.
async fn spawn_webdav() -> (std::net::SocketAddr, Arc<Vec<u8>>) {
    use axum::routing::any;
    let media: Arc<Vec<u8>> = Arc::new((0..8192u32).map(|i| ((i * 31 + 7) % 251) as u8).collect());
    let served = media.clone();
    let app = axum::Router::new().fallback(any(
        move |method: Method, uri: axum::http::Uri, headers: HeaderMap| {
            let media = served.clone();
            async move {
                if method.as_str() == "PROPFIND" {
                    let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/Blade.Runner.2049.2017.%7Btmdb-335984%7D.2160p.WEB-DL.HEVC.mkv</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype/>
        <D:getcontentlength>8192</D:getcontentlength>
        <D:getetag>"br2049-v1"</D:getetag>
        <D:getlastmodified>Wed, 01 Jan 2025 00:00:00 GMT</D:getlastmodified>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#;
                    if uri.path().trim_end_matches('/') != "/dav" {
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    return (
                        StatusCode::MULTI_STATUS,
                        [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
                        xml,
                    )
                        .into_response();
                }
                if !uri.path().ends_with(".mkv") {
                    return StatusCode::NOT_FOUND.into_response();
                }
                let range = headers
                    .get(header::RANGE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.strip_prefix("bytes="))
                    .and_then(|span| span.split_once('-'))
                    .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)));
                match range {
                    Some((first, last)) if last < media.len() => (
                        StatusCode::PARTIAL_CONTENT,
                        [
                            (header::CONTENT_TYPE, "video/x-matroska".to_string()),
                            (
                                header::CONTENT_RANGE,
                                format!("bytes {first}-{last}/{}", media.len()),
                            ),
                        ],
                        media[first..=last].to_vec(),
                    )
                        .into_response(),
                    _ => (StatusCode::OK, media.to_vec()).into_response(),
                }
            }
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, media)
}

/// Press play on the film the WebDAV adapter `adapter` has, for its brain
/// URL.
async fn play_on_webdav(brain: &Brain) -> String {
    let (resolved, text) = brain
        .resolve(&Title {
            media_id: "movie:335984".into(),
            tmdb: 335984,
            imdb: "tt1856101".into(),
        })
        .await;
    let on_dav = resolved["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["provider"] == "WebDAV")
        .unwrap_or_else(|| panic!("no adapter candidate: {text}"))
        .clone();
    let play: Value = brain
        .client
        .post(brain.url("/api/v1/streams/play"))
        .json(&json!({
            "media_id": "movie:335984", "stream_id": on_dav["id"], "candidate": on_dav,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let url = play["direct_url"].as_str().expect("an adapter URL");
    assert!(url.contains("/api/v1/adapters/media/"));
    url.to_string()
}

fn webdav_adapter(dav: std::net::SocketAddr) -> AdapterSecret {
    AdapterSecret {
        kind: AdapterKind::Webdav,
        url: format!("http://{dav}/dav"),
        username: Some("viewer".into()),
        password: Some("not-a-real-password".into()),
        allow_private_network: true,
        enabled: true,
        ..Default::default()
    }
}

/// Addons share twenty-four of the brain's thirty-two streams. With three
/// addons at their eight each, a fourth addon's stream is refused at once,
/// and a media-server adapter still plays. (Four addons could take every
/// stream the brain has, and a Jellyfin or Plex play was refused.)
#[tokio::test]
async fn addon_relays_cannot_starve_an_adapter_stream() {
    let mut addons = Vec::new();
    for id in ["one", "two", "three", "four"] {
        addons.push((id, FakeAio::start().await));
    }
    let (dav, dav_media) = spawn_webdav().await;
    let configured: Vec<(&str, AddonSecret)> =
        addons.iter().map(|(id, aio)| (*id, aio.secret())).collect();
    let mut secrets = with_addons(&configured);
    secrets.adapters = BTreeMap::from([("dav".to_string(), webdav_adapter(dav))]);
    let brain = brain(secrets).await;
    brain.state.sync_adapter_bench("dav").await.unwrap();

    let title = fresh_title();
    let (resolved, _) = brain.resolve(&title).await;
    let of = |addon: &str, name: &str| {
        resolved["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| {
                c["id"]
                    .as_str()
                    .unwrap()
                    .starts_with(&format!("{addon}:play:"))
                    && c["raw_title"].as_str().unwrap().contains(name)
            })
            .unwrap_or_else(|| panic!("no {name} from {addon}"))
            .clone()
    };
    // Three addons, two files each, four streams a file.
    let mut held = Vec::new();
    for (id, aio) in &addons[..3] {
        for name in ["film", "second"] {
            let played = brain.play_candidate(&title, &of(id, name)).await;
            // Held from here on: the classifier's one byte went through.
            aio.hold(name);
            for _ in 0..4 {
                held.push(held_stream(&brain, &played.url).await);
            }
        }
    }
    assert_eq!(held.len(), 24);

    // The fourth addon has all eight of its own, and gets none: refused
    // at once, with nothing asked of it.
    let (_, fourth) = &addons[3];
    let played = brain.play_candidate(&title, &of("four", "film")).await;
    let before = fourth.arrivals();
    let response = brain.get(&played.url, Some("bytes=0-99")).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(fourth.arrivals(), before, "the addon was not asked");
    // A `HEAD` takes no slot.
    assert_eq!(
        brain
            .client
            .head(&played.url)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // The adapter plays: eight streams of it, all that are left.
    let adapter_url = play_on_webdav(&brain).await;
    for _ in 0..8 {
        let (status, _, bytes) = brain.range(&adapter_url, "bytes=100-227").await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(bytes, dav_media[100..=227]);
    }

    // An addon stream that ends makes room for the fourth addon.
    drop(held.pop());
    addons[2].1.cancelled(1).await;
    let (status, _, bytes) = brain.range(&played.url, "bytes=0-99").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, film("film", 0, 99));
}

/// One relayed file takes at most four streams, and one addon eight. A
/// stream past either limit is refused at once, with nothing asked of the
/// addon, and an adapter beside the addon still plays.
#[tokio::test]
async fn an_addons_streams_are_limited_apart_from_an_adapters() {
    let aio = FakeAio::start().await;
    let (dav, dav_media) = spawn_webdav().await;
    let mut secrets = with_addons(&[("aio", aio.secret())]);
    secrets.adapters = BTreeMap::from([(
        // The same id as the addon: an addon and an adapter are still two
        // sources.
        "aio".to_string(),
        webdav_adapter(dav),
    )]);
    let brain = brain(secrets).await;
    brain.state.sync_adapter_bench("aio").await.unwrap();

    let title = fresh_title();
    let first = brain.play(&title, "film").await;
    let second = brain.play(&title, "second").await;
    let third = brain.play(&title, "third").await;
    for name in ["film", "second", "third"] {
        aio.hold(name);
    }

    // Four streams of one file.
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(held_stream(&brain, &first.url).await);
    }
    let refused_quickly = |what: &'static str, url: String| {
        let (brain, aio) = (&brain, &aio);
        async move {
            let before = aio.arrivals();
            let asked = tokio::time::Instant::now();
            let response = brain.get(&url, Some("bytes=0-199999")).await;
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{what}");
            assert!(
                asked.elapsed() < Duration::from_secs(5),
                "{what}: not quickly"
            );
            assert_eq!(
                header_text(response.headers(), "content-security-policy").as_deref(),
                Some("sandbox; default-src 'none'")
            );
            assert_eq!(response.text().await.unwrap(), "");
            assert_eq!(aio.arrivals(), before, "{what}: the addon was not asked");
        }
    };
    refused_quickly("a fifth stream of one file", first.url.clone()).await;
    // A `HEAD` takes no slot.
    assert_eq!(
        brain.client.head(&first.url).send().await.unwrap().status(),
        StatusCode::OK
    );
    // Four of another file of the same addon: eight in all.
    for _ in 0..4 {
        held.push(held_stream(&brain, &second.url).await);
    }
    refused_quickly("a ninth stream on one addon", third.url.clone()).await;

    // The adapter of the same id plays through its own eight.
    let adapter_url = play_on_webdav(&brain).await;
    let (status, _, bytes) = brain.range(&adapter_url, "bytes=100-227").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, dav_media[100..=227]);

    // One stream ends, and its slot is there for the third file.
    drop(held.pop());
    aio.cancelled(1).await;
    let late = held_stream(&brain, &third.url).await;
    refused_quickly("a ninth stream, again", third.url.clone()).await;

    // Let everything run out: the streams complete, and all slots return.
    for name in ["film", "second", "third"] {
        aio.let_go(name);
    }
    assert_complete(late).await;
    for stream in held {
        assert_complete(stream).await;
    }
    // Every slot came back, not just one of them: the same eight streams
    // can be held open at once again, and no ninth.
    for name in ["film", "second"] {
        aio.hold(name);
    }
    let mut again = Vec::new();
    for _ in 0..4 {
        again.push(held_stream(&brain, &first.url).await);
    }
    refused_quickly("a fifth stream of one file, again", first.url.clone()).await;
    for _ in 0..4 {
        again.push(held_stream(&brain, &second.url).await);
    }
    refused_quickly("a ninth stream on one addon, once more", third.url.clone()).await;
}

/// Send a `GET` over a socket of its own and read the response head, and
/// nothing after it.
async fn raw_get(base: &str, url: &str) -> (TcpStream, String) {
    let host = base.strip_prefix("http://").unwrap();
    let target = url.strip_prefix(base).unwrap();
    let mut socket = TcpStream::connect(host).await.unwrap();
    socket
        .write_all(format!("GET {target} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(
            socket.read(&mut byte).await.unwrap(),
            1,
            "the head ended early"
        );
        head.push(byte[0]);
    }
    (socket, String::from_utf8(head).unwrap())
}

/// A client that stops reading loses its stream: the slot is free again
/// and the connection to the addon is closed, well before the player's
/// connection itself goes away.
#[tokio::test]
async fn a_client_that_stops_reading_frees_its_slot() {
    let (aio, brain) = aio_and_brain().await;
    // Two minutes outside tests.
    brain
        .state
        .set_addon_media_stall_for_tests(Duration::from_secs(1));
    let played = brain.play(&fresh_title(), "big").await;

    // Four clients ask for the whole file and read nothing past its head:
    // every slot the file has.
    let mut stalled = Vec::new();
    for _ in 0..4 {
        let (socket, head) = raw_get(&brain.base, &played.url).await;
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains(&format!("content-length: {BIG_BYTES}\r\n")),
            "{head}"
        );
        stalled.push(socket);
    }
    // The brain lets go of all four upstream requests by itself. Their
    // sockets are still open on this side: nothing here closed them.
    aio.cancelled(4).await;
    let (status, _, bytes) = brain.range(&played.url, "bytes=1000-1999").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT, "a slot is free again");
    assert_eq!(bytes, film("big", 1000, 1999));
    // All four are: four more streams start.
    aio.hold("big");
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(held_stream(&brain, &played.url).await);
    }
    drop(stalled);
}

// ---------------------------------------------------------------------------
// What the file is
// ---------------------------------------------------------------------------

/// A stream whose name does not say what it is has its first bytes read:
/// it is served as that container, and its play names a file a player can
/// tell the container from. The upstream's own type is never copied.
#[tokio::test]
async fn a_stream_with_no_usable_name_gets_its_type_from_its_bytes() {
    let (aio, brain) = aio_and_brain().await;
    let title = fresh_title();
    for (name, mime, filename) in [
        // No file name at all.
        ("baremkv", "video/x-matroska", "video.mkv".to_string()),
        // A name with no video extension keeps its name, and gains one.
        (
            "baremp4",
            "video/mp4",
            format!("Film.baremp4.2160p · {} MB.mp4", FILM_BYTES / MIB),
        ),
        // WebM begins the way Matroska does, and says what it is in its
        // header.
        ("barewebm", "video/webm", "video.webm".to_string()),
        // A header that does not add up is still how Matroska begins.
        ("badebml", "video/x-matroska", "video.mkv".to_string()),
    ] {
        let played = brain.play(&title, name).await;
        assert_eq!(played.body["filename"], json!(filename), "{name}");
        assert_eq!(played.body["size_bytes"], json!(FILM_BYTES));
        // The fake calls every file Matroska: the brain looked for itself.
        let head = brain.client.head(&played.url).send().await.unwrap();
        assert_eq!(
            header_text(head.headers(), "content-type").as_deref(),
            Some(mime),
            "{name}"
        );
        let response = brain.get(&played.url, Some("bytes=0-63")).await;
        assert_eq!(
            header_text(response.headers(), "content-type").as_deref(),
            Some(mime),
            "{name}"
        );
        assert_eq!(response.bytes().await.unwrap().to_vec(), film(name, 0, 63));
        // The look was one range of the resolved file, never the link.
        assert_eq!(aio.asked(name), 1, "{name}");
        let ranges: Vec<_> = aio
            .engine_heads(name)
            .iter()
            .map(|head| requested_range(head).unwrap())
            .collect();
        assert_eq!(ranges, [(0, 0), (0, 4095), (0, 63)], "{name}");
        // A second press does not look again.
        let again = brain.play(&title, name).await;
        assert_eq!(again.body["filename"], json!(filename));
        assert_eq!(aio.engine_heads(name).len(), 3, "{name}");
    }

    // A file with no name to go by and no container the brain knows: it
    // was looked at, and it is served as plain bytes, under no name.
    let unknown = brain.play(&title, "bareunknown").await;
    assert_eq!(unknown.body["filename"], Value::Null);
    assert_eq!(unknown.body["size_bytes"], json!(FILM_BYTES));
    let looked = |aio: &FakeAio| -> Vec<(u64, u64)> {
        let heads = aio.engine_heads("bareunknown");
        heads
            .iter()
            .map(|head| requested_range(head).unwrap())
            .collect()
    };
    assert_eq!(looked(&aio), [(0, 0), (0, 4095)], "the look happened");
    for method in [Method::HEAD, Method::GET] {
        let response = brain
            .client
            .request(method.clone(), &unknown.url)
            .header(header::RANGE, "bytes=0-63")
            .send()
            .await
            .unwrap();
        assert_eq!(
            header_text(response.headers(), "content-type").as_deref(),
            Some("application/octet-stream"),
            "{method}"
        );
    }
    // What the look found is remembered, also when it found nothing known.
    let again = brain.play(&title, "bareunknown").await;
    assert_eq!(again.body["filename"], Value::Null);
    assert_eq!(
        looked(&aio),
        [(0, 0), (0, 4095), (0, 63)],
        "not looked at again"
    );

    // A name with a video extension is believed, and nothing is read.
    let plain = brain.play(&title, "plain").await;
    assert_eq!(plain.body["filename"], "Film.plain.2160p.mkv");
    assert_eq!(
        aio.engine_heads("plain").len(),
        1,
        "only the classifier's probe"
    );
}

/// Every answer under the media path carries the sandbox policy and the
/// private headers, also the ones that are given before the route is
/// reached: a host name the brain does not answer to, a method the route
/// has no handler for, a path beside it. No answer to a request that names
/// a media route allows an origin, whoever asks.
#[tokio::test]
async fn every_answer_under_a_media_path_is_sandboxed_and_allows_no_origin() {
    let (_aio, brain) = aio_and_brain().await;
    let played = brain.play(&fresh_title(), "film").await;
    let (id, grant) = played.capabilities();
    let media = |rest: &str| format!("{}{MEDIA_PATH}{rest}", brain.base);
    let get = |url: String| brain.client.get(url);
    let cases: Vec<(&str, reqwest::RequestBuilder, StatusCode)> = vec![
        (
            "a range",
            get(played.url.clone()).header(header::RANGE, "bytes=0-99"),
            StatusCode::PARTIAL_CONTENT,
        ),
        ("a head", brain.client.head(&played.url), StatusCode::OK),
        (
            "a range outside the file",
            get(played.url.clone()).header(header::RANGE, format!("bytes={FILM_BYTES}-")),
            StatusCode::RANGE_NOT_SATISFIABLE,
        ),
        (
            "a forged grant",
            get(media(&format!("{id}?t={}", "0".repeat(grant.len())))),
            StatusCode::NOT_FOUND,
        ),
        (
            "a host the brain does not answer to",
            get(played.url.clone()).header(header::HOST, "velvet.attacker.example"),
            StatusCode::FORBIDDEN,
        ),
        (
            "a method the route does not have",
            brain.client.post(&played.url),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            "another one",
            brain.client.delete(&played.url),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            "a preflight",
            brain
                .client
                .request(Method::OPTIONS, &played.url)
                .header("access-control-request-method", "GET")
                .header("access-control-request-headers", "range"),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            "a path below a relay",
            get(media(&format!("{id}/extra?t={grant}"))),
            StatusCode::NOT_FOUND,
        ),
        (
            "the media path itself",
            get(format!("{}/api/v1/addons/media", brain.base)),
            StatusCode::NOT_FOUND,
        ),
        // The adapters' media path is answered the same way.
        (
            "an adapter stream nobody has",
            get(format!("{}/api/v1/adapters/media/nothing", brain.base)),
            StatusCode::NOT_FOUND,
        ),
        (
            "a method the adapters' route does not have",
            brain
                .client
                .post(format!("{}/api/v1/adapters/media/nothing", brain.base)),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            "a path below an adapter stream",
            get(format!("{}/api/v1/adapters/media/a/b", brain.base)),
            StatusCode::NOT_FOUND,
        ),
    ];
    let beside_the_routes = [
        "a path below a relay",
        "the media path itself",
        "a path below an adapter stream",
    ];
    // A page on the home network, a page anywhere, and no page at all.
    let origins = [
        None,
        Some("http://127.0.0.1:5173"),
        Some("https://evil.example"),
    ];
    for (what, request, status) in cases {
        for origin in origins {
            let mut request = request.try_clone().expect("no body to clone");
            if let Some(origin) = origin {
                request = request.header(header::ORIGIN, origin);
            }
            let response = request.send().await.unwrap();
            let label = format!("{what}, from {origin:?}");
            assert_eq!(response.status(), status, "{label}");
            let value = |name: &str| header_text(response.headers(), name);
            assert_eq!(
                value("content-security-policy").as_deref(),
                Some("sandbox; default-src 'none'"),
                "{label}"
            );
            assert_eq!(
                value("cache-control").as_deref(),
                Some("private, no-store"),
                "{label}"
            );
            assert_eq!(value("x-content-type-options").as_deref(), Some("nosniff"));
            assert_eq!(value("referrer-policy").as_deref(), Some("no-referrer"));
            // The media routes are mounted outside CORS. A path beside
            // them is answered by the API's own fallback, which is the
            // API's to say.
            if beside_the_routes.contains(&what) {
                continue;
            }
            for cors in [
                "access-control-allow-origin",
                "access-control-allow-credentials",
                "access-control-allow-headers",
                "access-control-allow-methods",
                "access-control-expose-headers",
            ] {
                assert_eq!(value(cors), None, "{label}: {cors}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// A stream that resolves and then will not start
// ---------------------------------------------------------------------------

/// A stream passes the classifier, and then the addon's server refuses its
/// first range. The player fails and moves to the next source, which does
/// the same. Each press cost the addon a resolve, so each counts: the third
/// press for the title is answered with `ADDON_RETRY_PAUSED`, and the addon
/// is not asked. The file name the addon listed appears in no log line.
#[tokio::test]
async fn a_third_press_is_paused_after_two_streams_that_would_not_start() {
    let sink = LogSink::default();
    let _guard = sink.install();

    let (aio, brain) = aio_and_brain().await;
    let title = fresh_title();
    for name in ["sentinel", "second"] {
        aio.refuse(name);
        let played = brain.play(&title, name).await;
        // A player opens a few ranges when it starts. Each fails, and the
        // start is counted once.
        for range in ["bytes=0-", "bytes=0-65535", "bytes=1000000-"] {
            let response = brain.get(&played.url, Some(range)).await;
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY, "{name} {range}");
            assert_eq!(
                header_text(response.headers(), "content-security-policy").as_deref(),
                Some("sandbox; default-src 'none'")
            );
            assert_eq!(response.text().await.unwrap(), "");
        }
    }
    let third = brain.candidate(&title, "third").await;
    let before = aio.arrivals();
    let paused = brain.press(&title, &third).await;
    assert_eq!(paused.status(), StatusCode::TOO_MANY_REQUESTS);
    let text = paused.text().await.unwrap();
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["code"], "ADDON_RETRY_PAUSED", "{text}");
    assert_eq!(
        body["error"],
        "This addon just failed twice for this title. Velvet paused retries for a few minutes."
    );
    assert_eq!(aio.arrivals(), before, "the addon was not asked");
    assert_eq!(aio.asked("third"), 0);
    // Another title is not held back.
    brain.play(&fresh_title(), "film").await;

    let log = sink.text();
    assert!(
        log.contains("addon relay range did not open"),
        "the failures were logged"
    );
    assert_names_nothing("the log", &log);
    assert!(!log.contains(NAME_SENTINEL) && !log.contains("sentinel.2160p"));
}

// ---------------------------------------------------------------------------
// Torrents from the addon's own engine
// ---------------------------------------------------------------------------

/// A torrent AIOStreams' own engine would stream is refused with
/// `ADDON_P2P_REFUSED` unless the brain host allowed it for the addon.
#[tokio::test]
async fn an_engine_torrent_is_refused_unless_the_host_allows_it() {
    let (aio, brain) = aio_and_brain().await;
    let title = fresh_title();
    let candidate = brain.candidate(&title, "torrent").await;
    for _ in 0..2 {
        let refused = brain.press(&title, &candidate).await;
        assert_eq!(refused.status(), StatusCode::CONFLICT);
        let text = refused.text().await.unwrap();
        assert_names_no_address(&aio, "the refusal", &text);
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["code"], "ADDON_P2P_REFUSED");
        assert_eq!(
            body["error"],
            "This stream would download a torrent on the addon's own connection. Velvet doesn't play those unless you allow it."
        );
        assert!(!text.contains(MEDIA_PATH), "no URL is handed out: {text}");
    }
    assert_eq!(aio.asked("torrent"), 1, "the refusal is remembered");
    assert_eq!(
        aio.engine_heads("torrent").len(),
        0,
        "the engine is never asked: one request could start the download"
    );
    // The addon's Usenet streams play all the same.
    brain.play(&title, "film").await;

    // `velvet-brain addon add aio --allow-p2p-engine`, on the brain host.
    brain.configure(&with_addons(&[(
        "aio",
        AddonSecret {
            allow_p2p_engine: true,
            ..aio.secret()
        },
    )]));
    let stale = brain.press(&title, &candidate).await;
    assert_eq!(stale.status(), StatusCode::GONE, "a new incarnation");
    // The same title, searched again from the same device: the candidates
    // are the new incarnation's, and the torrent plays. (The search used
    // to be answered from memory for two minutes, with the candidates of
    // the incarnation that had just ended.)
    let played = brain.play(&title, "torrent").await;
    let (status, _, bytes) = brain.range(&played.url, "bytes=64-1087").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, film("torrent", 64, 1087));
    assert!(!aio.engine_heads("torrent").is_empty());

    // Turned off again: the play that was allowed ends, and a new search
    // of the same title gives candidates that are refused as before, not
    // ones that have expired.
    brain.configure(&with_addons(&[("aio", aio.secret())]));
    assert_eq!(
        brain.get(&played.url, Some("bytes=0-99")).await.status(),
        StatusCode::NOT_FOUND
    );
    let engine_before = aio.engine_heads("torrent").len();
    let again = brain.candidate(&title, "torrent").await;
    assert_ne!(again["id"], candidate["id"]);
    let refused = brain.press(&title, &again).await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let body: Value = refused.json().await.unwrap();
    assert_eq!(body["code"], "ADDON_P2P_REFUSED");
    assert_eq!(aio.engine_heads("torrent").len(), engine_before);
}

// ---------------------------------------------------------------------------
// Watch Here, and what is never shown
// ---------------------------------------------------------------------------

/// Watch Here cannot read a relayed stream yet and says so, for a source
/// picked by hand and for an automatic one. No response and no log line
/// along the way names the addon's URL, its playback link, the resolved
/// target, a relay's id or a grant, but for the one field a play returns.
#[tokio::test]
async fn watch_here_answers_unsupported_and_nothing_names_the_stream() {
    let sink = LogSink::default();
    let _guard = sink.install();

    let (aio, brain) = aio_and_brain().await;
    let title = fresh_title();
    let mut shown: Vec<(&str, String)> = Vec::new();
    let (resolved, text) = brain.resolve(&title).await;
    shown.push(("the resolve response", text));
    let picked = resolved["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["raw_title"].as_str().unwrap().contains("second"))
        .unwrap()
        .clone();
    let media = json!({
        "media_id": title.media_id, "kind": "movie", "title": "Fake Film", "year": 2024,
        "ids": {"tmdb": title.tmdb, "imdb": title.imdb},
    });
    let screen = json!({
        "mse": true, "hevc": true, "hdr_display": false,
        "audio_decode": ["aac"], "containers": ["mp4", "hls_fmp4"], "max_height": 1080
    });

    // A source picked by hand reports its own answer.
    let mut by_hand = media.clone();
    by_hand["stream_id"] = picked["id"].clone();
    let response = brain
        .client
        .post(brain.url("/api/v1/watch"))
        .json(&json!({ "media": by_hand, "screen": screen }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = response.text().await.unwrap();
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["code"], "WATCH_HERE_UNSUPPORTED_SOURCE", "{text}");
    assert!(body.get("sid").is_none() && body.get("url").is_none());
    shown.push(("the picked watch response", text));
    assert_eq!(aio.asked("second"), 1);

    // The automatic queue: every source of this addon is one it serves
    // itself, so it tries one more of them and stops with the same answer.
    let asked_before = aio.arrivals();
    let response = brain
        .client
        .post(brain.url("/api/v1/watch"))
        .json(&json!({ "media": media, "screen": screen }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["code"], "WATCH_HERE_UNSUPPORTED_SOURCE", "{text}");
    shown.push(("the automatic watch response", text));
    let playback_links = aio.heads()[asked_before..]
        .iter()
        .filter(|head| path_of(head).starts_with("/api/v1/debrid/playback/"))
        .count();
    assert!(
        playback_links <= 2,
        "at most one more source of the addon was asked: {playback_links}"
    );

    // The stream Watch Here could not read still plays on a TV, from the
    // relay that press already made: the addon is not asked again.
    let played = brain.play_candidate(&title, &picked).await;
    assert_eq!(aio.asked("second"), 1);
    let (id, grant) = played.capabilities();
    let (status, _, bytes) = brain.range(&played.url, "bytes=0-4095").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, film("second", 0, 4095));

    // The brain's own subtitle routes for a TV's play do not read one yet.
    let playback_id = played.body["playback_id"].as_str().unwrap();
    let tracks = brain
        .client
        .get(brain.url(&format!("/api/v1/streams/{playback_id}/tracks")))
        .send()
        .await
        .unwrap();
    assert_eq!(tracks.status(), StatusCode::CONFLICT);
    let text = tracks.text().await.unwrap();
    assert!(text.contains("WATCH_HERE_UNSUPPORTED_SOURCE"), "{text}");
    shown.push(("the tracks response", text));

    // Refusals and failures along the way.
    let forged = format!(
        "{}{MEDIA_PATH}{id}?t={}",
        brain.base,
        "0".repeat(grant.len())
    );
    let response = brain.get(&forged, None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    shown.push(("a refused grant", response.text().await.unwrap()));
    let torrent = brain.candidate(&title, "torrent").await;
    let response = brain.press(&title, &torrent).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    shown.push(("a refused torrent", response.text().await.unwrap()));
    brain.release(&played.lease_id).await;
    let response = brain.get(&played.url, None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    shown.push(("a released grant", response.text().await.unwrap()));

    for (label, text) in &shown {
        assert_names_no_address(&aio, label, text);
        assert!(!text.contains(&id), "{label} shows a relay id: {text}");
        assert!(!text.contains(&grant), "{label} shows a grant: {text}");
        assert!(!text.contains("?t="), "{label} shows a grant: {text}");
    }
    assert_eq!(played.text.matches(&id).count(), 1);
    assert_eq!(played.text.matches(&grant).count(), 1);
    assert_names_no_address(&aio, "the play response", &played.text);

    let log = sink.text();
    assert!(
        log.contains("relay ready") && log.contains("path=/api/v1/addons/media/{relay}"),
        "the brain did log the play"
    );
    assert_names_nothing("the log", &log);
    assert!(!log.contains(&id), "a relay id in the log");
    assert!(!log.contains(&grant), "a grant in the log");
    assert!(!log.contains("?t="), "a query string in the log");
    assert!(!log.contains("Film.second"), "a file name in the log");
}
