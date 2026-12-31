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
//!
//! The second half is the same stream in Watch Here and in a TV-to-phone
//! handoff (section 5): the brain reads it through the plugin host for the
//! browser's file route, for `ffmpeg`, for its container probe and for
//! subtitles. Those tests give the fake real files to serve.

use std::collections::{BTreeMap, HashMap, HashSet};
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
fn listed(name: &str, total: u64) -> String {
    let megabytes = (total / MIB).max(1);
    match name {
        // A real MP4, for a browser to play as it is.
        "directmp4" => format!("📄 Film.directmp4.1080p.mp4\n💾 {megabytes} MB"),
        "baremkv" | "barewebm" | "badebml" | "bareunknown" => {
            format!("Film {name} 2160p\n💾 {megabytes} MB")
        }
        "baremp4" => format!("📄 Film.baremp4.2160p · {megabytes} MB\n💾 {megabytes} MB"),
        "sentinel" => format!("📄 {NAME_SENTINEL}.sentinel.2160p.mkv\n💾 {megabytes} MB"),
        _ => format!("📄 Film.{name}.2160p.mkv\n💾 {megabytes} MB"),
    }
}

fn listing(origin: &str, imdb: &str, names: &[(String, u64)]) -> String {
    let streams: Vec<_> = names
        .iter()
        .map(|(name, total)| {
            json!({
                "name": "[RD+] Fake AIO\n2160p",
                "description": listed(name, *total),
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
    /// Real files the fake serves, by stream name. Every other stream is
    /// made of [`film`]'s bytes.
    files: HashMap<String, Arc<Vec<u8>>>,
    /// When set, the engine answers the classifier's one byte and leaves
    /// every other range without an answer.
    silent: std::sync::atomic::AtomicBool,
    /// Streams whose engine takes this long over the first range that runs
    /// to the end of the file: a player's opening read of a file the addon
    /// has not fetched yet.
    cold: Mutex<HashMap<String, Duration>>,
    /// Whether the addon has a manifest and serves subtitles.
    subtitles: bool,
}

/// In the URL of the subtitle the fake lists.
const SUBTITLE_SENTINEL: &str = "SENTINELsubtitleKEY0123456789";
const SUBTITLE_SRT: &str = "1\r\n00:00:01,000 --> 00:00:03,000\r\nAn external line\r\n";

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
        Self::with_files(Vec::new(), false).await
    }

    /// A fake that also lists and serves `files`, each a real media file,
    /// and with `subtitles` has a manifest and a subtitle for every title.
    async fn with_files(files: Vec<(&str, Vec<u8>)>, subtitles: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shared = Arc::new(Shared {
            origin: format!("http://{}", listener.local_addr().unwrap()),
            heads: Mutex::default(),
            arrived: tokio::sync::watch::Sender::new(0),
            gated: Mutex::default(),
            gate: tokio::sync::Semaphore::new(0),
            cancelled: tokio::sync::watch::Sender::new(0),
            refused: Mutex::default(),
            files: files
                .into_iter()
                .map(|(name, bytes)| (name.to_string(), Arc::new(bytes)))
                .collect(),
            silent: std::sync::atomic::AtomicBool::new(false),
            cold: Mutex::default(),
            subtitles,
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

    /// From now on the engine answers no range but the classifier's.
    fn go_silent(&self, silent: bool) {
        self.shared.silent.store(silent, Ordering::SeqCst);
    }

    /// The engine takes `wait` over the next opening read of `name`.
    fn cold_start(&self, name: &str, wait: Duration) {
        self.shared
            .cold
            .lock()
            .unwrap()
            .insert(name.to_string(), wait);
    }

    /// Whether the opening read of `name` has been made to wait.
    fn warmed(&self, name: &str) -> bool {
        !self.shared.cold.lock().unwrap().contains_key(name)
    }

    /// The ranges asked of stream `name`, in order.
    fn ranges(&self, name: &str) -> Vec<(u64, u64)> {
        self.engine_heads(name)
            .iter()
            .filter_map(|head| requested_range(head))
            .collect()
    }

    /// Requests made to any playback link.
    fn links_asked(&self) -> usize {
        self.heads()
            .iter()
            .filter(|head| path_of(head).starts_with("/api/v1/debrid/playback/"))
            .count()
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
    /// The size of stream `name`.
    fn total(&self, name: &str) -> u64 {
        match self.files.get(name) {
            Some(file) => file.len() as u64,
            None => total_of(name),
        }
    }

    /// The bytes `first..=last` of stream `name`.
    fn bytes(&self, name: &str, first: u64, last: u64) -> Vec<u8> {
        match self.files.get(name) {
            Some(file) => file[first as usize..=last as usize].to_vec(),
            None => film(name, first, last),
        }
    }

    /// The streams listed for every title, with their sizes.
    fn names(&self) -> Vec<(String, u64)> {
        let mut names: Vec<(String, u64)> = NAMES
            .iter()
            .map(|name| (name.to_string(), total_of(name)))
            .collect();
        let mut files: Vec<_> = self.files.keys().cloned().collect();
        files.sort();
        names.extend(files.into_iter().map(|name| {
            let total = self.total(&name);
            (name, total)
        }));
        names
    }

    async fn serve(&self, head: String, mut socket: TcpStream) {
        let path = path_of(&head).to_string();
        self.heads.lock().unwrap().push(head.clone());
        self.arrived.send_modify(|n| *n += 1);

        let json_reply = |body: String| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        };
        if self.subtitles {
            if path == format!("/{ADDON_SENTINEL}/manifest.json") {
                let body = json!({
                    "id": "org.fake.aio", "version": "1.0.0", "name": "Fake AIO",
                    "resources": ["stream", "subtitles"], "types": ["movie"], "idPrefixes": ["tt"]
                });
                let _ = socket
                    .write_all(json_reply(body.to_string()).as_bytes())
                    .await;
                return;
            }
            if path.starts_with(&format!("/{ADDON_SENTINEL}/subtitles/movie/")) {
                let body = json!({"subtitles": [{
                    "id": "fake-en", "lang": "eng",
                    "url": format!("{}/subs/{SUBTITLE_SENTINEL}/film.srt", self.origin),
                }]});
                let _ = socket
                    .write_all(json_reply(body.to_string()).as_bytes())
                    .await;
                return;
            }
            if path == format!("/subs/{SUBTITLE_SENTINEL}/film.srt") {
                let out = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-subrip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{SUBTITLE_SRT}",
                    SUBTITLE_SRT.len()
                );
                let _ = socket.write_all(out.as_bytes()).await;
                return;
            }
        }
        if let Some(imdb) = path
            .strip_prefix(&format!("/{ADDON_SENTINEL}/stream/movie/"))
            .and_then(|id| id.strip_suffix(".json"))
        {
            let body = listing(&self.origin, imdb, &self.names());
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
        // No answer at all, for as long as the brain keeps asking.
        if (first, last) != (0, 0) && self.silent.load(Ordering::SeqCst) {
            closed(&mut socket).await;
            self.cancelled.send_modify(|n| *n += 1);
            return;
        }
        let total = self.total(name);
        // The addon is still fetching what a player asks for first. This
        // wait is the scenario itself, not a way to order the test.
        if last == total - 1 && first == 0 {
            let wait = self.cold.lock().unwrap().remove(name);
            if let Some(wait) = wait {
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = closed(&mut socket) => return,
                }
            }
        }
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
            if socket.write_all(&self.bytes(name, at, end)).await.is_err() {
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

/// The same, with real `files` for the fake to serve.
async fn aio_with_files_and_brain(
    files: Vec<(&str, Vec<u8>)>,
    subtitles: bool,
) -> (FakeAio, Brain) {
    let aio = FakeAio::with_files(files, subtitles).await;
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

// Registering a scoped subscriber updates tracing's process-wide callsite
// filters. As in the addon log tests, keep the captures from overlapping.
static LOG_CAPTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
                tracing_subscriber::filter::Targets::new().with_default(tracing::Level::TRACE),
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
    assert_eq!(played.body["stream_route"], "brain_online");
    assert_eq!(
        keys,
        [
            "direct_url",
            "filename",
            "headers",
            "lease_id",
            "playback_id",
            "size_bytes",
            "stream_route"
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
    let _capture = LOG_CAPTURE.lock().await;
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
    // Both tests exercise the same Host warning. Its first use on a
    // different thread can cache a disabled callsite while the scoped log
    // capture is active. Keep this request out of that capture window.
    let _capture = LOG_CAPTURE.lock().await;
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
    let _capture = LOG_CAPTURE.lock().await;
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
// Real files
// ---------------------------------------------------------------------------

/// Media files small enough to build by hand and real enough for the
/// brain's parsers: an MP4 a browser plays as it is, and a Matroska file
/// with an embedded subtitle track and the cues that find its lines.
mod media {
    fn bx(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        [
            ((payload.len() + 8) as u32).to_be_bytes().to_vec(),
            typ.to_vec(),
            payload.to_vec(),
        ]
        .concat()
    }

    fn full(typ: &[u8; 4], flags: u32, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0u8];
        p.extend(&flags.to_be_bytes()[1..]);
        p.extend_from_slice(payload);
        bx(typ, &p)
    }

    fn mvhd(timescale: u32, duration: u32) -> Vec<u8> {
        let mut p = vec![0u8; 8];
        p.extend(timescale.to_be_bytes());
        p.extend(duration.to_be_bytes());
        p.resize(96, 0);
        full(b"mvhd", 0, &p)
    }

    fn tkhd(id: u32) -> Vec<u8> {
        let mut p = vec![0u8; 8];
        p.extend(id.to_be_bytes());
        p.resize(72, 0);
        p.extend((1280u32 << 16).to_be_bytes());
        p.extend((720u32 << 16).to_be_bytes());
        full(b"tkhd", 3, &p)
    }

    fn mdhd(timescale: u32, lang: &[u8; 3]) -> Vec<u8> {
        let mut p = vec![0u8; 8];
        p.extend(timescale.to_be_bytes());
        p.extend((timescale * 60).to_be_bytes());
        let packed = (u16::from(lang[0] - 0x60) << 10)
            | (u16::from(lang[1] - 0x60) << 5)
            | u16::from(lang[2] - 0x60);
        p.extend(packed.to_be_bytes());
        p.extend([0, 0]);
        full(b"mdhd", 0, &p)
    }

    fn hdlr(handler: &[u8; 4]) -> Vec<u8> {
        let mut p = vec![0u8; 4];
        p.extend(handler);
        p.extend([0u8; 12]);
        p.extend(b"Handler\0");
        full(b"hdlr", 0, &p)
    }

    /// An `avc1` sample entry, 1280 by 720.
    fn visual() -> Vec<u8> {
        let mut p = vec![0u8; 6];
        p.extend(1u16.to_be_bytes());
        p.extend([0u8; 16]);
        p.extend(1280u16.to_be_bytes());
        p.extend(720u16.to_be_bytes());
        p.extend([0, 0x48, 0, 0, 0, 0x48, 0, 0, 0, 0, 0, 0, 0, 1]);
        p.extend([0u8; 32]);
        p.extend([0, 0x18, 0xFF, 0xFF]);
        bx(b"avc1", &p)
    }

    /// An `mp4a` sample entry: stereo AAC-LC at 48 kHz.
    fn audio() -> Vec<u8> {
        let asc = [0x11u8, 0x90];
        let mut dsi = vec![5, asc.len() as u8];
        dsi.extend(asc);
        let mut dcd = vec![
            4,
            (13 + dsi.len()) as u8,
            0x40,
            0x15,
            0,
            0,
            0,
            0,
            0x01,
            0xF4,
            0,
            0,
            0x01,
            0xF4,
            0,
        ];
        dcd.extend(&dsi);
        let mut es = vec![3, (3 + dcd.len() + 3) as u8, 0, 1, 0];
        es.extend(&dcd);
        es.extend([6, 1, 2]);
        let mut p = vec![0u8; 6];
        p.extend(1u16.to_be_bytes());
        p.extend([0u8; 8]);
        p.extend(2u16.to_be_bytes());
        p.extend(16u16.to_be_bytes());
        p.extend([0u8; 4]);
        p.extend((48000u32 << 16).to_be_bytes());
        p.extend(full(b"esds", 0, &es));
        bx(b"mp4a", &p)
    }

    fn trak(id: u32, handler: &[u8; 4], timescale: u32, lang: &[u8; 3], entry: Vec<u8>) -> Vec<u8> {
        let mut stsd = 1u32.to_be_bytes().to_vec();
        stsd.extend(entry);
        let stbl = bx(b"stbl", &full(b"stsd", 0, &stsd));
        let mdia = bx(
            b"mdia",
            &[mdhd(timescale, lang), hdlr(handler), bx(b"minf", &stbl)].concat(),
        );
        bx(b"trak", &[tkhd(id), mdia].concat())
    }

    /// H.264 and AAC in MP4, the index behind a megabyte and a half of
    /// media: about 1.5 MiB.
    pub fn mp4() -> Vec<u8> {
        let frames: Vec<u8> = (0..3 * 512 * 1024u32)
            .map(|at| (at.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        let moov = bx(
            b"moov",
            &[
                mvhd(1000, 5_400_000),
                trak(1, b"vide", 24000, b"und", visual()),
                trak(2, b"soun", 48000, b"eng", audio()),
            ]
            .concat(),
        );
        [
            bx(b"ftyp", b"isom\x00\x00\x02\x00isomiso2avc1mp41"),
            bx(b"mdat", &frames),
            moov,
        ]
        .concat()
    }

    fn id_bytes(id: u32) -> Vec<u8> {
        let bytes = id.to_be_bytes();
        let skip = bytes.iter().position(|&b| b != 0).unwrap_or(3);
        bytes[skip..].to_vec()
    }

    /// An EBML element with an eight-byte size.
    fn el(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = id_bytes(id);
        let mut size = (payload.len() as u64).to_be_bytes();
        size[0] = 0x01;
        out.extend_from_slice(&size);
        out.extend_from_slice(payload);
        out
    }

    fn uint(id: u32, value: u64) -> Vec<u8> {
        el(id, &value.to_be_bytes())
    }

    fn text(id: u32, value: &str) -> Vec<u8> {
        el(id, value.as_bytes())
    }

    fn track(number: u64, kind: u64, codec: &str, lang: &str, extra: &[Vec<u8>]) -> Vec<u8> {
        let mut body = [
            uint(0xD7, number),
            uint(0x83, kind),
            text(0x86, codec),
            text(0x22_B59C, lang),
        ]
        .concat();
        for element in extra {
            body.extend_from_slice(element);
        }
        el(0xAE, &body)
    }

    /// A subtitle line of track 3, as an ASS event in a block group.
    fn line(payload: &[u8]) -> Vec<u8> {
        let mut body = vec![0x80 | 3, 0x00, 0x00, 0x00];
        body.extend_from_slice(payload);
        el(0xA0, &el(0xA1, &body))
    }

    /// Matroska as a remux tool writes it: seek head, info, tracks (video,
    /// audio and an English ASS track), one cluster with two subtitle
    /// lines, at 0:05 and 2:10, the cues that address them, and padding to
    /// a size no addon's error clip has.
    pub fn subtitled_mkv() -> Vec<u8> {
        const INFO: u32 = 0x1549_A966;
        const TRACKS: u32 = 0x1654_AE6B;
        const CUES: u32 = 0x1C53_BB6B;
        let ass = "[Script Info]\nWrapStyle: 0\n\n[V4+ Styles]\nFormat: Name, Bold, Italic, Underline, Alignment\nStyle: Default,0,0,0,2\n";
        let info = el(INFO, &uint(0x2A_D7B1, 1_000_000));
        let tracks = el(
            TRACKS,
            &[
                track(1, 1, "V_MPEG4/ISO/AVC", "und", &[]),
                track(2, 2, "A_AAC", "jpn", &[]),
                track(
                    3,
                    17,
                    "S_TEXT/ASS",
                    "eng",
                    &[text(0x536E, "Full Subtitles"), el(0x63A2, ass.as_bytes())],
                ),
            ]
            .concat(),
        );
        let seek = |target: u32, at: u64| {
            el(
                0x4DBB,
                &[el(0x53AB, &id_bytes(target)), uint(0x53AC, at)].concat(),
            )
        };
        let seek_head = |info_at, tracks_at, cues_at| {
            el(
                0x114D_9B74,
                &[
                    seek(INFO, info_at),
                    seek(TRACKS, tracks_at),
                    seek(CUES, cues_at),
                ]
                .concat(),
            )
        };
        let info_at = seek_head(0, 0, 0).len() as u64;
        let tracks_at = info_at + info.len() as u64;
        let cluster_at = tracks_at + tracks.len() as u64;

        let mut cluster = uint(0xE7, 0);
        let first = cluster.len() as u64;
        cluster.extend(line(b"1,0,Default,,0,0,0,,First window line"));
        let second = cluster.len() as u64;
        cluster.extend(line(b"2,0,Default,,0,0,0,,Second window sign"));
        let cluster = el(0x1F43_B675, &cluster);

        let cue = |at_ms: u64, for_ms: u64, block: u64| {
            el(
                0xBB,
                &[
                    uint(0xB3, at_ms),
                    el(
                        0xB7,
                        &[
                            uint(0xF7, 3),
                            uint(0xF1, cluster_at),
                            uint(0xF0, block),
                            uint(0xB2, for_ms),
                        ]
                        .concat(),
                    ),
                ]
                .concat(),
            )
        };
        let cues = el(
            CUES,
            &[cue(5_000, 2_000, first), cue(130_000, 2_500, second)].concat(),
        );
        let cues_at = cluster_at + cluster.len() as u64;
        let padding = el(0xEC, &vec![0u8; 5 * 256 * 1024]);
        [
            el(0x1A45_DFA3, &text(0x4282, "matroska")),
            el(
                0x1853_8067,
                &[
                    seek_head(info_at, tracks_at, cues_at),
                    info,
                    tracks,
                    cluster,
                    cues,
                    padding,
                ]
                .concat(),
            ),
        ]
        .concat()
    }

    /// Twenty seconds of H.264 and stereo AAC in Matroska, made by the
    /// machine's own `ffmpeg`: a file a browser needs remuxed. `None` when
    /// there is no usable `ffmpeg` here.
    pub fn ffmpeg_mkv(dir: &std::path::Path) -> Option<Vec<u8>> {
        let out = dir.join("fixture.mkv");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-t",
                "20",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-b:v",
                "2500k",
                "-minrate",
                "2500k",
                "-g",
                "48",
                "-keyint_min",
                "48",
                "-sc_threshold",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-ac",
                "2",
            ])
            .arg(&out)
            .status()
            .ok()?;
        let bytes = status.success().then(|| std::fs::read(&out).ok())??;
        // Smaller than this and the addon classifier takes it for an
        // error clip.
        (bytes.len() > 5 * 256 * 1024).then_some(bytes)
    }
}

// ---------------------------------------------------------------------------
// Watch Here
// ---------------------------------------------------------------------------

/// A browser that plays H.264 and AAC through Media Source Extensions.
fn browser() -> Value {
    json!({
        "mse": true, "hevc": true, "hdr_display": false,
        "audio_decode": ["aac"], "containers": ["mp4", "hls_fmp4"], "max_height": 1080
    })
}

/// A response to a client names nothing outside the brain: no URL with a
/// scheme, nothing of the addon's, and no grant or media path of a TV's
/// play.
fn assert_no_outside_url(aio: &FakeAio, label: &str, shown: &str) {
    assert_names_no_address(aio, label, shown);
    for outside in ["://", MEDIA_PATH, "?t=", SUBTITLE_SENTINEL] {
        assert!(
            !shown.contains(outside),
            "{label} shows {outside:?}: {shown}"
        );
    }
}

impl Brain {
    /// Start Watch Here on `title`: on the stream picked by hand, or from
    /// the automatic queue.
    async fn watch(&self, title: &Title, stream_id: Option<&Value>) -> reqwest::Response {
        let mut media = json!({
            "media_id": title.media_id, "kind": "movie", "title": "Fake Film", "year": 2024,
            "ids": {"tmdb": title.tmdb, "imdb": title.imdb},
        });
        if let Some(stream_id) = stream_id {
            media["stream_id"] = stream_id.clone();
        }
        self.client
            .post(self.url("/api/v1/watch"))
            .json(&json!({ "media": media, "screen": browser() }))
            .send()
            .await
            .unwrap()
    }

    /// The session a start answered with, and the raw response.
    async fn watch_ok(&self, title: &Title, stream_id: Option<&Value>) -> (Value, String) {
        let response = self.watch(title, stream_id).await;
        let status = response.status();
        let text = response.text().await.unwrap();
        assert_eq!(status, StatusCode::OK, "{text}");
        (serde_json::from_str(&text).unwrap(), text)
    }

    /// `POST` to a control route of a Watch Here session.
    async fn control(&self, sid: &str, what: &str) -> reqwest::Response {
        self.client
            .post(self.url(&format!("/api/v1/watch/{sid}/{what}")))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
    }

    /// The WebVTT of a listed subtitle, from `from` seconds when given.
    async fn vtt(&self, sub: &Value, from: Option<u32>) -> String {
        let listed = sub["vtt_url"].as_str().unwrap();
        // A session's URLs carry its capability already.
        let join = if listed.contains('?') { '&' } else { '?' };
        let from = from.map_or(String::new(), |from| format!("{join}from={from}"));
        let url = self.url(&format!("{listed}{from}"));
        let response = self.client.get(url).send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert_eq!(status, StatusCode::OK, "{text}");
        text
    }

    /// The external-player ticket URL of session `sid`: its file route.
    async fn ticket(&self, sid: &str) -> String {
        let response = self.control(sid, "handoff").await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = response.json().await.unwrap();
        self.url(body["url"].as_str().unwrap())
    }
}

/// Watch Here plays a relayed MP4 as it is, from the session's own file
/// route: the session names no URL outside the brain, and the bytes come
/// through the plugin host. A start costs the addon one press of play and
/// a few looks at the file, and the stream then plays on a TV without the
/// addon being asked again. No response and no log line names the addon's
/// URL, its playback link or the file's target.
#[tokio::test]
async fn watch_here_plays_a_relayed_mp4_from_the_session_and_names_no_outside_url() {
    let _capture = LOG_CAPTURE.lock().await;
    let sink = LogSink::default();
    let _guard = sink.install();

    let file = media::mp4();
    let (aio, brain) = aio_with_files_and_brain(vec![("directmp4", file.clone())], false).await;
    let total = file.len() as u64;
    let title = fresh_title();
    let mut shown: Vec<(&str, String)> = Vec::new();
    let picked = brain.candidate(&title, "directmp4").await;

    let (session, text) = brain.watch_ok(&title, Some(&picked["id"])).await;
    assert_eq!(session["lane"], "direct", "{text}");
    let sid = session["sid"].as_str().unwrap().to_string();
    let path = session["url"].as_str().expect("a direct lane has a URL");
    assert!(
        path.starts_with(&format!("/api/v1/watch/{sid}/file?c=")),
        "the session's own file route: {path}"
    );
    assert_eq!(session["truth"], "Same print");
    shown.push(("the session", text));

    // What the start cost the addon: one press of play, the classifier's
    // one byte, and the container probe's looks (the head of the file,
    // then its index behind the media). No refresh, and nothing read as a
    // viewer.
    assert_eq!(aio.asked("directmp4"), 1);
    assert_eq!(aio.links_asked(), 1, "one resolve for one tap");
    let start = aio.ranges("directmp4");
    assert_eq!(start[0], (0, 0), "the classifier's byte");
    assert_eq!(start[1], (0, 65_535), "the probe's head");
    assert_eq!(
        start.len(),
        3,
        "a byte for the classifier and two looks for the probe: {start:?}"
    );
    let looked: u64 = start.iter().map(|(first, last)| last - first + 1).sum();
    assert!(looked < total / 2, "the probe read {looked} of {total}");

    // The file route: ranges, the whole file, and a `HEAD` from memory.
    let url = brain.url(path);
    let last = total - 1;
    for (range, first, end) in [
        ("bytes=1000-4999".to_string(), 1000, 4999),
        (format!("bytes={}-", last - 499), last - 499, last),
        ("bytes=-300".to_string(), last - 299, last),
    ] {
        let response = brain.get(&url, Some(&range)).await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(
            header_text(response.headers(), "content-range"),
            Some(format!("bytes {first}-{end}/{total}"))
        );
        assert_eq!(
            header_text(response.headers(), "content-type").as_deref(),
            Some("video/mp4")
        );
        assert_eq!(
            header_text(response.headers(), "cache-control").as_deref(),
            Some("private, no-store")
        );
        assert!(response.bytes().await.unwrap() == file[first as usize..=end as usize]);
    }
    let whole = brain.get(&url, None).await;
    assert_eq!(whole.status(), StatusCode::OK);
    assert_eq!(whole.content_length(), Some(total));
    assert!(whole.bytes().await.unwrap() == file[..]);
    let before = aio.arrivals();
    let head = brain.client.head(&url).send().await.unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(
        header_text(head.headers(), "content-length"),
        Some(total.to_string())
    );
    let outside = brain.get(&url, Some(&format!("bytes={total}-"))).await;
    assert_eq!(outside.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(aio.arrivals(), before, "answered from the pinned size");
    // Without the session's capability the route is not there at all.
    let bare = brain.url(&format!("/api/v1/watch/{sid}/file"));
    assert_eq!(brain.get(&bare, None).await.status(), StatusCode::NOT_FOUND);

    // The session's own description, and an external player's ticket.
    let info = brain
        .client
        .get(brain.url(&format!("/api/v1/watch/{sid}")))
        .send()
        .await
        .unwrap();
    assert_eq!(info.status(), StatusCode::OK);
    shown.push(("the session, asked again", info.text().await.unwrap()));
    let ticket = brain.ticket(&sid).await;
    let (status, _, bytes) = brain.range(&ticket, "bytes=64-1087").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, file[64..=1087]);

    // The same stream on a TV: the relay is the one this press made.
    let played = brain.play_candidate(&title, &picked).await;
    assert_eq!(aio.asked("directmp4"), 1, "the addon is not asked again");
    assert_eq!(played.body["filename"], "Film.directmp4.1080p.mp4");

    // The session ends: its routes are gone. The TV's play holds the
    // relay, so the file is still there for it.
    assert_eq!(
        brain.control(&sid, "end").await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(brain.get(&url, None).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        brain.get(&ticket, None).await.status(),
        StatusCode::NOT_FOUND
    );
    let (status, _, bytes) = brain.range(&played.url, "bytes=0-99").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, file[..100]);
    assert_eq!(aio.links_asked(), 1);

    for (label, text) in &shown {
        assert_no_outside_url(&aio, label, text);
    }
    let log = sink.text();
    assert!(log.contains("relay ready"), "the brain logged the start");
    assert_names_nothing("the log", &log);
    assert!(!log.contains("Film.directmp4"), "a file name in the log");
    assert!(!log.contains("?c="), "a session capability in the log");
}

/// One resolve per tap. The addon resolves a stream and then answers none
/// of the brain's looks at the file. The start does not move on to resolve
/// another source, which could cost its owner another download: it keeps
/// the stream it has, and plans a hand-off to an external player with what
/// is known. A second tap finds the same relay and the same answer, and
/// asks the addon nothing at all. The session plays once the addon
/// answers.
#[tokio::test]
async fn a_probe_that_times_out_keeps_its_source_and_resolves_no_other() {
    let (aio, brain) = aio_and_brain().await;
    brain
        .state
        .set_addon_probe_budget_for_tests(Duration::from_millis(400));
    aio.go_silent(true);
    let title = fresh_title();

    let (session, text) = brain.watch_ok(&title, None).await;
    assert_eq!(session["lane"], "handoff", "{text}");
    assert_eq!(session["handoff_reason"], "incompatible_media", "{text}");
    assert!(session["url"].is_null(), "{text}");
    assert_no_outside_url(&aio, "the session", &text);
    assert_eq!(aio.links_asked(), 1, "one resolve for one tap");
    let link = aio
        .heads()
        .into_iter()
        .find(|head| path_of(head).starts_with("/api/v1/debrid/playback/"))
        .unwrap();
    let name = path_of(&link).rsplit('/').next().unwrap().to_string();
    assert_eq!(
        aio.ranges(&name),
        [(0, 0), (0, 65_535)],
        "the classifier's byte, and one look that got no answer"
    );

    // Tapped again: the relay and what is known about it are reused.
    let before = aio.arrivals();
    let (again, text) = brain.watch_ok(&title, None).await;
    assert_eq!(again["lane"], "handoff", "{text}");
    assert_eq!(aio.links_asked(), 1);
    assert_eq!(
        aio.heads()[before..]
            .iter()
            .filter(|head| path_of(head).starts_with("/api/v1/engine/stream/"))
            .count(),
        0,
        "a probe that just failed is not repeated"
    );

    // A stream picked by hand is slow the same way, and is kept the same
    // way: it reports no error and falls through to nothing.
    let other = NAMES.iter().find(|other| **other != name).unwrap();
    let picked = brain.candidate(&title, other).await;
    let (by_hand, text) = brain.watch_ok(&title, Some(&picked["id"])).await;
    assert_eq!(by_hand["lane"], "handoff", "{text}");
    assert_eq!(aio.links_asked(), 2);

    // The addon answers again: the first session's file plays in an
    // external player, from the stream that tap resolved.
    aio.go_silent(false);
    let ticket = brain.ticket(session["sid"].as_str().unwrap()).await;
    let (status, _, bytes) = brain.range(&ticket, "bytes=64-1087").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, film(&name, 64, 1087));
    assert_eq!(
        aio.links_asked(),
        2,
        "playing asks the playback link nothing"
    );
}

/// A relayed Matroska file is remuxed for the browser by `ffmpeg`, which
/// reads it from the brain's loopback and nowhere else. The addon takes
/// twelve seconds over the opening read, as one that is still fetching the
/// file does: `ffmpeg` waits for it and the session starts, where a plain
/// URL's ten-second read timeout would have given up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relayed_mkv_is_remuxed_by_ffmpeg_through_a_twelve_second_cold_start() {
    let scratch = tempfile::tempdir().unwrap();
    let made = {
        let dir = scratch.path().to_path_buf();
        tokio::task::spawn_blocking(move || media::ffmpeg_mkv(&dir))
            .await
            .unwrap()
    };
    let Some(file) = made else {
        eprintln!("skipping: no usable ffmpeg/libx264 on this machine");
        return;
    };
    let total = file.len() as u64;
    let (aio, brain) = aio_with_files_and_brain(vec![("remuxmkv", file)], false).await;
    if brain.state.watch.probe().await.is_err() {
        eprintln!("skipping: the brain found no ffmpeg");
        return;
    }
    let title = fresh_title();
    let picked = brain.candidate(&title, "remuxmkv").await;
    let (session, text) = brain.watch_ok(&title, Some(&picked["id"])).await;
    assert_eq!(session["lane"], "remux", "{text}");
    assert_no_outside_url(&aio, "the session", &text);
    let sid = session["sid"].as_str().unwrap().to_string();
    let playlist_path = session["url"].as_str().unwrap();
    assert!(playlist_path.starts_with(&format!("/api/v1/watch/{sid}/index.m3u8?c=")));
    let looks = aio.ranges("remuxmkv");
    assert!(
        !looks.contains(&(0, total - 1)),
        "nothing has read the file as a viewer yet: {looks:?}"
    );

    aio.cold_start("remuxmkv", Duration::from_secs(12));
    let slow = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap();
    let playlist = slow
        .get(brain.url(playlist_path))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(playlist.starts_with("#EXTM3U"), "{playlist}");
    // The first segment's URIs, whichever kind of playlist this is.
    let uri = |wanted: &str| {
        let line = playlist
            .lines()
            .find(|line| line.contains(wanted))
            .unwrap_or_else(|| panic!("no {wanted} in {playlist}"));
        let uri = line
            .split_once("URI=\"")
            .map_or(line, |(_, rest)| rest.split('"').next().unwrap());
        brain.url(&format!("/api/v1/watch/{sid}/{uri}"))
    };
    let init = slow.get(uri("init.mp4")).send().await.unwrap();
    let status = init.status();
    let length = init.content_length();
    let bytes = init.bytes().await.unwrap();
    assert_eq!(length, Some(bytes.len() as u64));
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert_eq!(&bytes[4..8], b"ftyp", "an fMP4 init segment");
    let segment = slow.get(uri("0.m4s")).send().await.unwrap();
    assert_eq!(segment.status(), StatusCode::OK);
    assert!(!segment.bytes().await.unwrap().is_empty());

    assert!(aio.warmed("remuxmkv"), "the opening read was made to wait");
    assert!(
        aio.ranges("remuxmkv").contains(&(0, total - 1)),
        "ffmpeg's opening read went through the relay"
    );
    assert_eq!(aio.asked("remuxmkv"), 1, "and never back through the link");

    assert_eq!(
        brain.control(&sid, "end").await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(brain.state.watch.running_children().await, 0);
}

// ---------------------------------------------------------------------------
// Tracks and subtitles
// ---------------------------------------------------------------------------

/// The tracks and subtitle routes of a TV's play are how webOS gets every
/// subtitle it shows. For a relayed play they list the file's embedded
/// tracks, read by looks at the file, and the subtitles an ordinary search
/// by title finds; both serve their text. Nothing is read as a viewer, the
/// playback link is not asked again, and when the play's relay is over the
/// answer is the one an expired stream gets.
#[tokio::test]
async fn a_relayed_play_has_its_embedded_and_external_subtitles() {
    let (aio, brain) =
        aio_with_files_and_brain(vec![("cuesmkv", media::subtitled_mkv())], true).await;
    let title = fresh_title();
    // The title is one the brain knows by its IMDb id, as a browsed one is.
    let known: velvet_proto::MediaItem = serde_json::from_value(json!({
        "id": title.media_id, "ids": {"tmdb": title.tmdb, "imdb": title.imdb, "trakt": null},
        "kind": "movie", "title": "Fake Film", "year": 2024, "premiered": null, "overview": "",
        "rating": null, "mdblist_score": null, "runtime_mins": null, "certification": null,
        "director": null, "genres": [], "poster_path": null, "landscape_path": null,
        "backdrop_path": null, "clearlogo_path": null, "trailer_youtube_key": null,
        "palette": {"focus_rgb": [1, 2, 3], "ambient_rgb": [1, 2, 3], "on_focus_rgb": [1, 2, 3]},
        "progress": null
    }))
    .unwrap();
    brain.state.db.upsert_catalog_item(&known).await.unwrap();

    let played = brain.play(&title, "cuesmkv").await;
    let playback_id = played.body["playback_id"].as_str().unwrap().to_string();
    assert_eq!(aio.ranges("cuesmkv"), [(0, 0)], "the classifier's byte");
    let route = |rest: &str| brain.url(&format!("/api/v1/streams/{playback_id}/{rest}"));
    let mut shown: Vec<(&str, String)> = Vec::new();

    let response = brain
        .client
        .get(route("tracks?externals=1"))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{text}");
    let tracks: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(tracks["cues"], "present", "{text}");
    assert_eq!(tracks["externals_pending"], false, "{text}");
    let listed = tracks["subtitles"].as_array().unwrap();
    let of = |origin: &str| {
        listed
            .iter()
            .find(|sub| sub["origin"] == origin)
            .unwrap_or_else(|| panic!("no {origin} subtitle: {text}"))
    };
    let embedded = of("embedded");
    assert_eq!(embedded["lang"], "en");
    assert_eq!(embedded["progressive"], true);
    let external = of("online");
    assert_eq!(external["lang"], "en");
    shown.push(("the tracks", text.clone()));
    // The probe looked at the file's head and at its cues. Nothing was
    // read as a viewer, and the playback link was not asked.
    let looks = aio.ranges("cuesmkv");
    assert_eq!(looks[1], (0, 65_535));
    assert!(looks.len() <= 5, "{looks:?}");
    assert_eq!(aio.asked("cuesmkv"), 1);

    // The embedded track's lines, a window at a time.
    let first = brain.vtt(embedded, Some(0)).await;
    assert!(first.starts_with("WEBVTT"), "{first}");
    assert!(first.contains("First window line"), "{first}");
    assert!(!first.contains("Second window sign"), "{first}");
    let second = brain.vtt(embedded, Some(120)).await;
    assert!(second.contains("Second window sign"), "{second}");
    let window_looks = aio.ranges("cuesmkv").len() - looks.len();
    assert!(
        (1..=4).contains(&window_looks),
        "a subtitle window is a look or two: {window_looks}"
    );
    // The external one, fetched from the provider that listed it.
    let outside = brain.vtt(external, None).await;
    assert!(outside.contains("An external line"), "{outside}");
    shown.extend([
        ("an embedded window", first),
        ("another", second),
        ("the external subtitle", outside),
    ]);
    assert_eq!(aio.asked("cuesmkv"), 1);
    // The TV's own stream was not held up by any of it.
    let (status, _, _) = brain.range(&played.url, "bytes=0-99").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    for (label, text) in &shown {
        assert_no_outside_url(&aio, label, text);
    }

    // The same file in Watch Here: the session lists the embedded track
    // from its first answer and serves its lines, and finds the external
    // one when it is asked about itself. The relay is the TV play's, and
    // what the probe found is remembered: the start asks the playback link
    // nothing.
    let picked = brain.candidate(&title, "cuesmkv").await;
    let (session, text) = brain.watch_ok(&title, Some(&picked["id"])).await;
    assert_no_outside_url(&aio, "the session", &text);
    let sid = session["sid"].as_str().unwrap();
    let embedded = session["subtitles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|sub| sub["origin"] == "embedded")
        .unwrap_or_else(|| panic!("no embedded subtitle: {text}"));
    assert!(
        embedded["vtt_url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("/api/v1/watch/{sid}/subs/"))
    );
    let lines = brain.vtt(embedded, Some(0)).await;
    assert!(lines.contains("First window line"), "{lines}");
    let info = brain
        .client
        .get(brain.url(&format!("/api/v1/watch/{sid}")))
        .send()
        .await
        .unwrap();
    assert_eq!(info.status(), StatusCode::OK);
    let text = info.text().await.unwrap();
    assert_no_outside_url(&aio, "the session, asked again", &text);
    let info: Value = serde_json::from_str(&text).unwrap();
    let external = info["subtitles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|sub| sub["origin"] == "online")
        .unwrap_or_else(|| panic!("no external subtitle: {text}"));
    let outside = brain.vtt(external, None).await;
    assert!(outside.contains("An external line"), "{outside}");
    assert_eq!(aio.asked("cuesmkv"), 1);
    assert_eq!(aio.links_asked(), 1);

    // The addon is removed: the play's relay is over, and so are its
    // tracks, with the answer an expired stream gets.
    brain.configure(&SecretConfig::default());
    let gone = brain.client.get(route("tracks")).send().await.unwrap();
    assert_eq!(gone.status(), StatusCode::GONE);
    let text = gone.text().await.unwrap();
    assert!(text.contains("PLAYBACK_EXPIRED"), "{text}");
    assert_no_outside_url(&aio, "the refusal", &text);
}

// ---------------------------------------------------------------------------
// Handoff
// ---------------------------------------------------------------------------

/// A TV on the brain's hub, playing `playback_id` of `title` at ten minutes.
/// The TV is there for as long as what this returns is kept: its side of
/// the socket.
fn tv_playing(
    brain: &Brain,
    title: &Title,
    playback_id: &str,
) -> tokio::sync::mpsc::Receiver<String> {
    use velvet_proto::{DeviceProfile, NowPlayingState, RemoteEvent};
    let (conn, rx) = brain.state.hub.connect().unwrap();
    let mut profile = DeviceProfile::fire_tv_aftdct31("tv-lr");
    profile.name = "Living Room".into();
    brain
        .state
        .hub
        .handle_event(conn, RemoteEvent::RegisterDevice { profile });
    brain.state.hub.handle_event(
        conn,
        RemoteEvent::DeviceState {
            device_id: "tv-lr".into(),
            device_name: "Living Room".into(),
            screen: "player".into(),
            now_playing: Some(NowPlayingState {
                display_season: None,
                media_id: title.media_id.clone(),
                title: "Fake Film".into(),
                subtitle: None,
                position_secs: 600.0,
                duration_secs: 5400.0,
                paused: false,
                stream_badge: "1080p".into(),
                playback_id: Some(playback_id.to_string()),
                next_episode: None,
                skip_offer: None,
                audio_track: None,
                subtitle_track: None,
                season: None,
                episode: None,
            }),
            telemetry: None,
        },
    );
    rx
}

impl Brain {
    /// Plan a catch of what the TV plays, as this browser.
    async fn plan_catch(&self) -> Value {
        let response = self
            .client
            .post(self.url("/api/v1/plans"))
            .json(&json!({"intent": "catch", "from": "tv-lr", "screen": browser()}))
            .send()
            .await
            .unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert_eq!(status, StatusCode::OK, "{text}");
        serde_json::from_str(&text).unwrap()
    }

    /// Commit `plan`: the status, the answer and its raw text.
    async fn commit(&self, plan: &Value) -> (StatusCode, Value, String) {
        let plan_id = plan["plan_id"].as_str().unwrap();
        let response = self
            .client
            .post(self.url(&format!("/api/v1/plans/{plan_id}/commit")))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap(), text)
    }
}

/// A phone catches a relayed stream a TV is playing. The catch plays the
/// TV play's relay with a hold of its own: the addon's playback link is not
/// asked, the phone starts in the same file five seconds before the TV,
/// and it plays on after the TV has stopped. A plan whose relay ends before
/// the commit is answered as stale at once, and a plan made after that
/// offers nothing.
#[tokio::test]
async fn a_phone_catches_a_relayed_tv_play_on_its_relay_and_an_ended_relay_is_stale() {
    let file = media::mp4();
    let (aio, brain) = aio_with_files_and_brain(vec![("directmp4", file.clone())], false).await;
    let title = fresh_title();
    let played = brain.play(&title, "directmp4").await;
    let playback_id = played.body["playback_id"].as_str().unwrap();
    let _tv = tv_playing(&brain, &title, playback_id);
    let tv_ranges = aio.ranges("directmp4").len();

    let plan = brain.plan_catch().await;
    assert_eq!(plan["preview"]["lane"], "direct", "{plan}");
    assert_eq!(plan["preview"]["start_secs"], 595.0, "{plan}");
    let (status, commit, text) = brain.commit(&plan).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(commit["state"], "confirmed", "{text}");
    let watch = &commit["watch"];
    let sid = watch["sid"].as_str().unwrap().to_string();
    assert_eq!(watch["lane"], "direct");
    assert_eq!(watch["from_device"], "tv-lr");
    assert_eq!(watch["start_secs"], 595.0);
    let path = watch["url"].as_str().unwrap();
    assert!(path.starts_with(&format!("/api/v1/watch/{sid}/file?c=")));
    assert_no_outside_url(&aio, "the catch", &text);
    assert_no_outside_url(&aio, "the plan", &plan.to_string());
    // The catch asked the addon for nothing but looks at the file: the
    // probe's few ranges, once for the plan and the commit together.
    assert_eq!(aio.links_asked(), 1, "the TV's press was the only one");
    let looks = &aio.ranges("directmp4")[tv_ranges..];
    assert_eq!(looks.len(), 2, "the probe's two looks: {looks:?}");
    assert_eq!(looks[0], (0, 65_535));

    // It plays from the middle of the same file.
    let url = brain.url(path);
    let middle = file.len() / 2;
    let range = format!("bytes={middle}-{}", middle + 999);
    let (status, _, bytes) = brain.range(&url, &range).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, file[middle..middle + 1000]);

    // The TV stops and releases its play. The phone holds the relay.
    brain.release(&played.lease_id).await;
    assert_eq!(
        brain.get(&played.url, Some("bytes=0-9")).await.status(),
        StatusCode::NOT_FOUND
    );
    let (status, _, bytes) = brain.range(&url, "bytes=0-99").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, file[..100]);
    assert_eq!(aio.links_asked(), 1);

    // A second catch is planned, and the addon is removed before it is
    // committed: its relay has ended. The commit is stale, and says so
    // without waiting for anything.
    let plan = brain.plan_catch().await;
    assert_eq!(plan["preview"]["lane"], "direct", "{plan}");
    brain.configure(&SecretConfig::default());
    let committed = tokio::time::timeout(Duration::from_secs(10), brain.commit(&plan))
        .await
        .expect("a stale catch is answered, it does not hang");
    let (status, commit, text) = committed;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(commit["state"], "stale", "{text}");
    assert!(commit["watch"].is_null(), "{text}");
    assert_no_outside_url(&aio, "the stale commit", &text);
    // The first catch's stream ended with the relay, and its session is
    // swept with it.
    assert!(
        !brain
            .get(&url, Some("bytes=0-9"))
            .await
            .status()
            .is_success()
    );
    brain.state.watch.reap_once().await;
    assert!(brain.state.watch.session(&sid).is_none());
    // Planned now, there is nothing to catch on this screen.
    let plan = brain.plan_catch().await;
    assert_eq!(plan["preview"]["lane"], "unavailable", "{plan}");
    let (status, _, _) = brain.commit(&plan).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(aio.links_asked(), 1);
}

// ---------------------------------------------------------------------------
// Stopping a session's stream over the wire
// ---------------------------------------------------------------------------

/// A browser is in the middle of a range of the session's file when the
/// session ends: the stream stops there, short of what its head declared,
/// and the addon's connection is let go. The addon removed and the brain
/// shut down do the same.
#[tokio::test]
async fn a_session_stream_stops_when_the_session_the_addon_or_the_brain_goes() {
    for ending in ["session", "addon", "shutdown"] {
        let (aio, mut brain) = aio_and_brain().await;
        let title = fresh_title();
        let picked = brain.candidate(&title, "film").await;
        let (session, _) = brain.watch_ok(&title, Some(&picked["id"])).await;
        let sid = session["sid"].as_str().unwrap().to_string();
        let url = brain.ticket(&sid).await;

        aio.hold("film");
        let held = held_stream(&brain, &url).await;
        match ending {
            "session" => {
                assert_eq!(
                    brain.control(&sid, "end").await.status(),
                    StatusCode::NO_CONTENT
                );
            }
            "addon" => brain.configure(&SecretConfig::default()),
            _ => {
                let _ = brain.stop.take().unwrap().send(());
            }
        }
        aio.cancelled(1).await;
        assert_cut_short(held).await;
        if ending == "addon" {
            // Its relay is over: nothing more opens, and the sweep takes
            // the session and its hold.
            assert_eq!(
                brain.get(&url, Some("bytes=0-9")).await.status(),
                StatusCode::GONE
            );
            brain.state.watch.reap_once().await;
            assert!(brain.state.watch.session(&sid).is_none());
        }
        aio.let_go("film");
    }
}

// ---------------------------------------------------------------------------
// What is never shown
// ---------------------------------------------------------------------------

/// Watch Here plays a relayed stream, picked by hand or from the automatic
/// queue, and each tap resolves one source. No response and no log line
/// along the way names the addon's URL, its playback link, the resolved
/// target, a relay's id or a grant, but for the one field a TV's play
/// returns.
#[tokio::test]
async fn watch_here_plays_a_relayed_stream_and_nothing_names_it() {
    let _capture = LOG_CAPTURE.lock().await;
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

    // A source picked by hand. The fake's films are not media files, so
    // the probe learns nothing and the plan is a hand-off to an external
    // player, which plays the session's file route.
    let (session, text) = brain.watch_ok(&title, Some(&picked["id"])).await;
    assert_eq!(session["lane"], "handoff", "{text}");
    shown.push(("the picked watch response", text));
    assert_eq!(aio.asked("second"), 1);
    let ticket = brain.ticket(session["sid"].as_str().unwrap()).await;
    let (status, _, bytes) = brain.range(&ticket, "bytes=0-4095").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, film("second", 0, 4095));

    // The automatic queue: one source is resolved, and it is the one the
    // session plays. Every source of this addon would cost a resolve.
    let asked_before = aio.links_asked();
    let (session, text) = brain.watch_ok(&title, None).await;
    assert_eq!(session["lane"], "handoff", "{text}");
    shown.push(("the automatic watch response", text));
    assert!(
        aio.links_asked() - asked_before <= 1,
        "one tap, at most one resolve"
    );

    // The same stream on a TV, from the relay that press already made:
    // the addon is not asked again.
    let played = brain.play_candidate(&title, &picked).await;
    assert_eq!(aio.asked("second"), 1);
    let (id, grant) = played.capabilities();
    let (status, _, bytes) = brain.range(&played.url, "bytes=0-4095").await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, film("second", 0, 4095));

    // The TV play's tracks: nothing embedded could be read from a file
    // that is not one, and the answer says so without an error.
    let playback_id = played.body["playback_id"].as_str().unwrap();
    let tracks = brain
        .client
        .get(brain.url(&format!("/api/v1/streams/{playback_id}/tracks")))
        .send()
        .await
        .unwrap();
    assert_eq!(tracks.status(), StatusCode::OK);
    let text = tracks.text().await.unwrap();
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["subtitles"], json!([]), "{text}");
    assert!(!text.contains("WATCH_HERE_UNSUPPORTED_SOURCE"), "{text}");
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
    // Watch Here refuses the torrent the way a TV's play does.
    let response = brain.watch(&title, Some(&torrent["id"])).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = response.text().await.unwrap();
    assert!(text.contains("ADDON_P2P_REFUSED"), "{text}");
    shown.push(("a torrent refused to Watch Here", text));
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
