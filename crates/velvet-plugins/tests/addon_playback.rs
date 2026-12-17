//! Per-link playback failures (`docs/AIOSTREAMS.md`, sections 1 and 2),
//! driven through the plugin host.
//!
//! Most tests talk to a fake AIOStreams over real HTTP with the production
//! addon transport, because what matters is what that transport does: it
//! must follow nothing by itself, read no body, and see the response's own
//! headers. Sentinel values are planted in the addon URL, the playback
//! links and the redirect targets, and must appear in no error.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use velvet_plugins::{
    AddonError, AddonPlayback, AddonSecret, HttpTransport, OutboundRequest, OutboundResponse,
    PlaybackError, PluginHost, Refusal, ResolvedPlayback, SecretConfig, Unsupported,
};
use velvet_proto::{ExternalIds, MediaKind, StreamCandidate};

/// The addon's secret config segment. It is part of every playback link.
const ADDON_SENTINEL: &str = "SENTINELaddonCONFIG0123456789abcdef";
/// Planted in redirect targets that must be refused, never shown.
const TARGET_SENTINEL: &str = "SENTINELtargetPATH9876543210";
const CDN: &str = "https://abc.download.example-debrid.com/d/XYZ/Fake.Film.2160p.mkv";
const FILM_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// AIOStreams' error clips and the reason each one stands for.
const CLIPS: [(&str, Refusal); 13] = [
    ("downloading", Refusal::NotReady),
    ("429", Refusal::RateLimited),
    ("store_limit_exceeded", Refusal::RateLimited),
    ("content_proxy_limit_reached", Refusal::RateLimited),
    ("401", Refusal::Account),
    ("403", Refusal::Account),
    ("payment_required", Refusal::Account),
    ("download_failed", Refusal::SourceGone),
    ("no_matching_file", Refusal::SourceGone),
    ("unavailable_for_legal_reasons", Refusal::SourceGone),
    ("200", Refusal::NotAVideo),
    ("500", Refusal::Failed),
    ("a_clip_velvet_has_never_seen", Refusal::Failed),
];

// ---------------------------------------------------------------------------
// A fake AIOStreams
// ---------------------------------------------------------------------------

/// What one playback link answers.
#[derive(Clone)]
struct Answer {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: String,
    /// Hold the connection open after the head, sending nothing more: a
    /// body that never arrives.
    stall: bool,
}

impl Answer {
    fn new(status: &'static str) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: String::new(),
            stall: false,
        }
    }
    fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
    fn redirect(status: &'static str, location: impl Into<String>) -> Self {
        Self::new(status).header("Location", location)
    }
    fn partial(total: u64) -> Self {
        Self {
            body: "v".into(),
            ..Self::new("206 Partial Content")
                .header("Content-Type", "video/x-matroska")
                .header("Content-Range", format!("bytes 0-0/{total}"))
        }
    }
    fn stalled(mut self) -> Self {
        self.stall = true;
        self
    }
}

/// The streams the fake addon lists for every title, by name. Each name is
/// also the last path segment of its playback link.
fn plays(origin: &str) -> Vec<(String, Answer)> {
    let own = |path: &str| format!("{origin}/{ADDON_SENTINEL}{path}");
    let mut plays: Vec<(String, Answer)> = vec![
        ("cdn".into(), Answer::redirect("302 Found", CDN)),
        (
            "r301".into(),
            Answer::redirect("301 Moved Permanently", CDN),
        ),
        ("r303".into(), Answer::redirect("303 See Other", CDN)),
        (
            "r307".into(),
            Answer::redirect("307 Temporary Redirect", CDN),
        ),
        (
            "r308".into(),
            Answer::redirect("308 Permanent Redirect", CDN),
        ),
        // Three same-origin hops, then the hand-off.
        (
            "hops".into(),
            Answer::redirect("302 Found", own("/hop/hops/1")),
        ),
        // Four same-origin hops: one more than is ever followed.
        (
            "toomany".into(),
            Answer::redirect("302 Found", own("/hop/toomany/1")),
        ),
        // The addon's own Usenet engine: a film it serves itself. The
        // declared body never arrives.
        (
            "usenet".into(),
            Answer::partial(FILM_BYTES)
                .header("Content-Length", "5000000000")
                .stalled(),
        ),
        // A whole-body answer that ignored the range, and never arrives.
        (
            "noseek".into(),
            Answer::new("200 OK")
                .header("Content-Type", "video/x-matroska")
                .header("Content-Length", FILM_BYTES.to_string())
                .stalled(),
        ),
        // Comet serves its error clip as a plain 200.
        (
            "clip200".into(),
            Answer::new("200 OK")
                .header("Content-Type", "video/mp4")
                .header("Content-Length", "24000")
                .stalled(),
        ),
        ("tiny206".into(), Answer::partial(31_000)),
        (
            "gzip206".into(),
            Answer::partial(FILM_BYTES).header("Content-Encoding", "gzip"),
        ),
        (
            "playlist206".into(),
            Answer::new("206 Partial Content")
                .header("Content-Type", "application/vnd.apple.mpegurl")
                .header("Content-Range", format!("bytes 0-0/{FILM_BYTES}")),
        ),
        (
            "s429".into(),
            Answer::new("429 Too Many Requests").header("Retry-After", "120"),
        ),
        ("s403".into(), Answer::new("403 Forbidden")),
        ("s404".into(), Answer::new("404 Not Found")),
        (
            "twolocations".into(),
            Answer::redirect("302 Found", CDN).header("Location", CDN),
        ),
        (
            "leak".into(),
            Answer::redirect(
                "302 Found",
                format!("https://cdn.example-debrid.com/{ADDON_SENTINEL}/f.mkv"),
            ),
        ),
        (
            "lan".into(),
            Answer::redirect(
                "302 Found",
                format!("http://192.168.77.1/{TARGET_SENTINEL}/f.mkv"),
            ),
        ),
        (
            "otherport".into(),
            Answer::redirect(
                "302 Found",
                format!("http://127.0.0.1:1/{TARGET_SENTINEL}/f.mkv"),
            ),
        ),
    ];
    for (clip, _) in CLIPS {
        plays.push((
            format!("clip-{clip}"),
            Answer::redirect("302 Found", format!("/static/{clip}.mp4")),
        ));
    }
    plays
}

struct FakeAio {
    origin: String,
    /// Every request path, in order.
    hits: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeAio {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeAio {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let hits: Arc<Mutex<Vec<String>>> = Arc::default();
        let plays = Arc::new(plays(&origin));
        let task = tokio::spawn({
            let (origin, hits) = (origin.clone(), hits.clone());
            async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        return;
                    };
                    let (origin, hits, plays) = (origin.clone(), hits.clone(), plays.clone());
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
                        let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                        hits.lock().unwrap().push(path.clone());
                        let answer = route(&origin, &plays, &path);
                        let mut out = format!("HTTP/1.1 {}\r\n", answer.status);
                        for (name, value) in &answer.headers {
                            out.push_str(&format!("{name}: {value}\r\n"));
                        }
                        if answer.stall {
                            out.push_str("\r\nxx");
                            let _ = socket.write_all(out.as_bytes()).await;
                            tokio::time::sleep(Duration::from_secs(60)).await;
                        } else {
                            out.push_str(&format!(
                                "Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                                answer.body.len(),
                                answer.body
                            ));
                            let _ = socket.write_all(out.as_bytes()).await;
                        }
                    });
                }
            }
        });
        Self { origin, hits, task }
    }

    fn hits(&self, needle: &str) -> usize {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|path| path.contains(needle))
            .count()
    }

    fn secret(&self) -> AddonSecret {
        AddonSecret {
            url: format!("{}/{ADDON_SENTINEL}/manifest.json", self.origin),
            allow_private_network: true,
            ..Default::default()
        }
    }
}

fn route(origin: &str, plays: &[(String, Answer)], path: &str) -> Answer {
    let Some(rest) = path.strip_prefix(&format!("/{ADDON_SENTINEL}")) else {
        // Includes `/static/<clip>.mp4`: a clip is recognized, never fetched.
        return Answer::new("404 Not Found");
    };
    // `/stream/movie/<imdb>.json`: the same list for every title, with the
    // title in each link so no two titles share a ticket.
    if let Some(imdb) = rest
        .strip_prefix("/stream/movie/")
        .and_then(|id| id.strip_suffix(".json"))
    {
        let streams: Vec<_> = plays
            .iter()
            .map(|(name, _)| {
                json!({
                    "name": "[RD+] Fake AIO\n2160p",
                    "description": format!("📄 Fake.Film.{name}.mkv\n💾 20 GB"),
                    "url": format!("{origin}/{ADDON_SENTINEL}/play/{imdb}/{name}"),
                })
            })
            .collect();
        return Answer {
            body: json!({ "streams": streams }).to_string(),
            ..Answer::new("200 OK").header("Content-Type", "application/json")
        };
    }
    if let Some(name) = rest
        .strip_prefix("/play/")
        .and_then(|p| p.split('/').nth(1))
    {
        return plays
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, answer)| answer.clone())
            .unwrap_or_else(|| Answer::new("404 Not Found"));
    }
    if let Some(hop) = rest.strip_prefix("/hop/") {
        let (chain, step) = hop.split_once('/').unwrap_or((hop, "0"));
        let step: u32 = step.parse().unwrap_or(0);
        let last = if chain == "hops" { 3 } else { u32::MAX };
        return if step >= last {
            Answer::redirect("302 Found", CDN)
        } else {
            Answer::redirect(
                "302 Found",
                format!("/{ADDON_SENTINEL}/hop/{chain}/{}", step + 1),
            )
        };
    }
    Answer::new("404 Not Found")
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
        "velvet-addon-playback-{}-{}",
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

/// The ticketed stream id of addon `aio`'s play `name` for title `imdb`.
async fn ticket(host: &PluginHost, imdb: &str, name: &str) -> String {
    ticket_of(host, "aio", imdb, name).await
}

async fn ticket_of(host: &PluginHost, addon: &str, imdb: &str, name: &str) -> String {
    let streams = scrape(host, imdb).await;
    streams
        .iter()
        .find(|s| {
            PluginHost::is_playback_stream(&s.id)
                && s.id.starts_with(&format!("{addon}:"))
                && s.raw_title.contains(&format!("Fake.Film.{name}.mkv"))
        })
        .unwrap_or_else(|| panic!("no {addon} ticket for {name}: {streams:#?}"))
        .id
        .clone()
}

/// The file a play was handed: these links lead to another host.
fn direct(played: AddonPlayback) -> ResolvedPlayback {
    match played {
        AddonPlayback::Direct(file) => file,
        AddonPlayback::Relay(relay, _) => panic!("expected a file, got {relay:?}"),
    }
}

/// Error text and `Debug` output carry no URL, host, key or clip name.
fn assert_fixed_text(aio: &FakeAio, err: PlaybackError) {
    let shown = format!("{err} | {err:?} | {}", err.for_remote());
    let port = aio.origin.rsplit(':').next().unwrap();
    for planted in [
        ADDON_SENTINEL,
        TARGET_SENTINEL,
        "127.0.0.1",
        port,
        "://",
        ".mp4",
        ".mkv",
        "static",
        "download.example-debrid",
        "192.168.77.1",
    ] {
        assert!(!shown.contains(planted), "{planted} in {shown}");
    }
}

// ---------------------------------------------------------------------------
// Classifier, over real HTTP
// ---------------------------------------------------------------------------

#[tokio::test]
async fn every_redirect_status_and_three_hops_end_at_the_file_which_is_never_fetched() {
    let (aio, host, _dir) = fake_aio_host().await;
    let title = fresh_title();
    for name in ["cdn", "r301", "r303", "r307", "r308", "hops"] {
        let id = ticket(&host, &title, name).await;
        // The CDN host does not exist: any request to it would fail the play.
        let played = direct(host.resolve_playback(&id).await.unwrap());
        assert_eq!(played.direct_url().unwrap(), CDN, "{name}");
        assert_eq!(
            played.filename.as_deref(),
            Some(format!("Fake.Film.{name}.mkv").as_str())
        );
        assert_eq!(aio.hits(&format!("/play/{title}/{name}")), 1, "{name}");
        // Printed, a play shows where the file is but not the link to it:
        // the path is the download capability. Nor the file's name, which
        // is whatever the addon listed.
        let shown = format!("{played:?}");
        assert!(shown.contains("abc.download.example-debrid.com"), "{shown}");
        assert!(!shown.contains("/d/XYZ"), "{shown}");
        assert!(!shown.contains("Fake.Film"), "{shown}");
    }
    assert_eq!(
        aio.hits("/hop/hops/"),
        3,
        "one request to the link and exactly three follows"
    );
}

#[tokio::test]
async fn a_clip_redirect_names_its_reason_is_never_fetched_and_costs_one_request() {
    for (clip, reason) in CLIPS {
        let (aio, host, _dir) = fake_aio_host().await;
        let title = fresh_title();
        let failing = ticket(&host, &title, &format!("clip-{clip}")).await;
        let working = ticket(&host, &title, "cdn").await;

        let err = host.resolve_playback(&failing).await.unwrap_err();
        assert_eq!(err, PlaybackError::Refused(reason), "{clip}");
        assert_fixed_text(&aio, err);
        assert_eq!(aio.hits("/static/"), 0, "{clip}: the clip is not fetched");
        assert_eq!(aio.hits(&format!("/play/{title}/clip-{clip}")), 1);

        // One failed play disables nothing: the addon's links are still
        // listed, and (unless the addon said it is rate limited) the next
        // one plays at once.
        let listed = scrape(&host, &title).await;
        assert!(
            listed.iter().any(|s| s.id == failing) && listed.iter().any(|s| s.id == working),
            "{clip}: {listed:#?}"
        );
        if reason != Refusal::RateLimited {
            assert_eq!(
                direct(host.resolve_playback(&working).await.unwrap())
                    .direct_url()
                    .unwrap(),
                CDN,
                "{clip}"
            );
        }
    }
}

/// A stream the addon serves itself resolves to a relay handle: its link
/// is never handed out, and the body that never arrives is never read.
#[tokio::test]
async fn a_stream_the_addon_serves_itself_resolves_to_a_relay_without_reading_it() {
    let (aio, host, _dir) = fake_aio_host().await;
    let title = fresh_title();
    let id = ticket(&host, &title, "usenet").await;
    let started = Instant::now();
    let played = host.resolve_playback(&id).await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a body that never arrives must not hold the resolve ({:?})",
        started.elapsed()
    );
    let AddonPlayback::Relay(relay, _hold) = &played else {
        panic!("expected a relay: {played:?}");
    };
    assert_eq!(relay.size().get(), FILM_BYTES);
    assert_eq!(relay.filename(), Some("Fake.Film.usenet.mkv"));
    assert!(host.relay_is_live(relay));
    assert_eq!(aio.hits(&format!("/play/{title}/usenet")), 1);
    let shown = format!("{played:?} {:?}", relay.id());
    let port = aio.origin.rsplit(':').next().unwrap();
    for planted in [ADDON_SENTINEL, "127.0.0.1", port, "://", ".mkv", "/play/"] {
        assert!(!shown.contains(planted), "{planted} in {shown}");
    }
    // Pressed again, the same relay comes back and the addon is not asked.
    let AddonPlayback::Relay(again, _hold) = host.resolve_playback(&id).await.unwrap() else {
        panic!("expected the relay again");
    };
    assert_eq!(again.id(), relay.id());
    assert_eq!(aio.hits(&format!("/play/{title}/usenet")), 1);
}

#[tokio::test]
async fn answers_that_are_not_a_hand_off_fail_only_their_own_link() {
    let failed = PlaybackError::Refused(Refusal::Failed);
    for (name, expected) in [
        (
            "noseek",
            PlaybackError::Unsupported(Unsupported::NotSeekable),
        ),
        ("clip200", failed),
        ("tiny206", failed),
        ("gzip206", failed),
        ("playlist206", failed),
        ("s429", PlaybackError::Refused(Refusal::RateLimited)),
        ("s403", PlaybackError::Refused(Refusal::Account)),
        ("s404", PlaybackError::Addon(AddonError::Status(404))),
        ("twolocations", PlaybackError::UnsafeTarget),
        ("leak", PlaybackError::LeaksSecret),
        ("lan", PlaybackError::UnsafeTarget),
        ("otherport", PlaybackError::NoRedirect),
        ("toomany", PlaybackError::NoRedirect),
    ] {
        let (aio, host, _dir) = fake_aio_host().await;
        let title = fresh_title();
        let id = ticket(&host, &title, name).await;
        let started = Instant::now();
        let err = host.resolve_playback(&id).await.unwrap_err();
        assert_eq!(err, expected, "{name}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{name}: a body that never arrives must not hold the resolve ({:?})",
            started.elapsed()
        );
        assert_fixed_text(&aio, err);
        assert_eq!(aio.hits(&format!("/play/{title}/{name}")), 1, "{name}");
        if name == "toomany" {
            assert_eq!(
                aio.hits("/hop/toomany/"),
                3,
                "three follows, never a fourth"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Scripted public addons (no sockets)
// ---------------------------------------------------------------------------

/// Where a scripted playback link goes.
#[derive(Clone)]
struct Scripted {
    status: u16,
    headers: Vec<(String, String)>,
    delay: Duration,
    /// Fail in the transport instead of answering.
    unreachable: bool,
}

impl Scripted {
    fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            delay: Duration::ZERO,
            unreachable: false,
        }
    }
    fn redirect(location: &str) -> Self {
        Self::status(302).header("location", location)
    }
    fn clip(name: &str) -> Self {
        Self::redirect(&format!("/static/{name}.mp4"))
    }
    fn unreachable() -> Self {
        Self {
            unreachable: true,
            ..Self::status(0)
        }
    }
    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
    fn after(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

type Script = dyn Fn(&str) -> Scripted + Send + Sync;

/// Public addons at `https://aio.example.com/<config>`, answered from
/// memory. For every title each lists the streams named in `names`, with
/// links `…/<config>/play/<imdb>/<name>`; `script(name)` answers a playback
/// link.
#[derive(Clone)]
struct MockAio {
    names: Arc<Vec<&'static str>>,
    script: Arc<Script>,
    log: Arc<Mutex<Vec<OutboundRequest>>>,
}

const MOCK_BASE: &str = "https://aio.example.com";
/// The config segment of a second addon on the same host.
const SECOND_CONFIG: &str = "SENTINELsecondCONFIG9876543210fedcba";

impl MockAio {
    fn new(
        names: &[&'static str],
        script: impl Fn(&str) -> Scripted + Send + Sync + 'static,
    ) -> Self {
        Self {
            names: Arc::new(names.to_vec()),
            script: Arc::new(script),
            log: Arc::default(),
        }
    }

    fn secret(config: &str) -> AddonSecret {
        AddonSecret {
            url: format!("{MOCK_BASE}/{config}/manifest.json"),
            ..Default::default()
        }
    }

    /// A host with addon `aio`, and addon `two` under another config.
    async fn host(&self) -> (PluginHost, TempDir) {
        let dir = empty_plugin_dir();
        let secrets = SecretConfig {
            addons: [
                ("aio".to_string(), Self::secret(ADDON_SENTINEL)),
                ("two".to_string(), Self::secret(SECOND_CONFIG)),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let host =
            PluginHost::load_from_dir_with_transport(&dir.0, secrets, Arc::new(self.clone()))
                .await
                .unwrap();
        (host, dir)
    }

    /// Requests made to addon `aio`'s playback link `name` for `title`.
    fn asked(&self, title: &str, name: &str) -> usize {
        self.asked_of(ADDON_SENTINEL, title, name)
    }

    fn asked_of(&self, config: &str, title: &str, name: &str) -> usize {
        let path = format!("/{config}/play/{title}/{name}");
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == path)
            .count()
    }

    fn hosts(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.url.host_str().unwrap_or_default().to_string())
            .collect()
    }
}

impl HttpTransport for MockAio {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        self.log.lock().unwrap().push(req.clone());
        let own = req.url.host_str() == Some("aio.example.com");
        let mut segments = req.url.path().trim_start_matches('/').splitn(2, '/');
        let config = segments.next().unwrap_or_default().to_string();
        let rest = format!("/{}", segments.next().unwrap_or_default());
        let (names, script) = (self.names.clone(), self.script.clone());
        Box::pin(async move {
            if !own {
                return Err("no such host".to_string());
            }
            if let Some(imdb) = rest
                .strip_prefix("/stream/movie/")
                .and_then(|id| id.strip_suffix(".json"))
            {
                let streams: Vec<_> = names
                    .iter()
                    .map(|name| {
                        json!({
                            "name": "[RD+] Fake AIO\n2160p",
                            "description": format!("📄 Fake.Film.{name}.mkv\n💾 20 GB"),
                            "url": format!("{MOCK_BASE}/{config}/play/{imdb}/{name}"),
                        })
                    })
                    .collect();
                return Ok(OutboundResponse {
                    status: 200,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: json!({ "streams": streams }).to_string().into_bytes(),
                });
            }
            if let Some(name) = rest
                .strip_prefix("/play/")
                .and_then(|p| p.split('/').nth(1))
            {
                let scripted = script(name);
                tokio::time::sleep(scripted.delay).await;
                if scripted.unreachable {
                    return Err("connection reset".to_string());
                }
                return Ok(OutboundResponse {
                    status: scripted.status,
                    headers: scripted.headers,
                    body: Vec::new(),
                });
            }
            Ok(OutboundResponse {
                status: 404,
                headers: Vec::new(),
                body: b"{}".to_vec(),
            })
        })
    }
}

/// AIOStreams whose own `BASE_URL` is not the address Velvet was given:
/// the stream lives on another host, on one of AIOStreams' own routes.
#[tokio::test]
async fn a_stream_on_another_host_than_the_addon_is_a_mismatch_that_names_nothing() {
    const ELSEWHERE: &str = "aio-internal.example.net";
    let mock = MockAio::new(&["usenet", "proxy", "clip"], |name| {
        let path = match name {
            "usenet" => format!("/api/v1/usenet/stream/{TARGET_SENTINEL}/Fake.Film.mkv"),
            "proxy" => format!("/api/v1/proxy/{TARGET_SENTINEL}"),
            _ => "/static/downloading.mp4".to_string(),
        };
        Scripted::redirect(&format!("https://{ELSEWHERE}{path}"))
    });
    let (host, _dir) = mock.host().await;
    for name in ["usenet", "proxy", "clip"] {
        let id = ticket(&host, &fresh_title(), name).await;
        let err = host.resolve_playback(&id).await.unwrap_err();
        assert_eq!(err, PlaybackError::BaseUrlMismatch, "{name}");
        let shown = format!("{err} | {err:?} | {}", err.for_remote());
        for planted in [
            ELSEWHERE,
            "example.net",
            TARGET_SENTINEL,
            ADDON_SENTINEL,
            "usenet",
        ] {
            assert!(!shown.contains(planted), "{planted} in {shown}");
        }
    }
    assert!(
        mock.hosts().iter().all(|h| h == "aio.example.com"),
        "the other host is never contacted: {:?}",
        mock.hosts()
    );
}

/// A resolved file is reused for a few minutes without asking the addon
/// again, but never without checking it against the credentials in force
/// now.
#[tokio::test]
async fn a_cached_target_is_checked_against_the_current_secrets_before_reuse() {
    const LATER_KEY: &str = "LATERconfiguredKEY0123456789";
    let target = format!("https://cdn.example-debrid.com/dl/{LATER_KEY}/Fake.Film.mkv");
    let mock = MockAio::new(&["cdn"], {
        let target = target.clone();
        move |_| Scripted::redirect(&target)
    });
    let (host, _dir) = mock.host().await;
    let title = fresh_title();
    let id = ticket(&host, &title, "cdn").await;
    assert_eq!(
        direct(host.resolve_playback(&id).await.unwrap())
            .direct_url()
            .unwrap(),
        target
    );
    assert_eq!(
        direct(host.resolve_playback(&id).await.unwrap())
            .direct_url()
            .unwrap(),
        target
    );
    assert_eq!(
        mock.asked(&title, "cdn"),
        1,
        "the second play reuses the first"
    );

    // The same string becomes a configured credential.
    host.update_secrets(SecretConfig {
        realdebrid_api_key: Some(LATER_KEY.into()),
        ..with_addon("aio", MockAio::secret(ADDON_SENTINEL))
    });
    let err = host.resolve_playback(&id).await.unwrap_err();
    assert_eq!(err, PlaybackError::LeaksSecret);
    assert!(!format!("{err} {err:?}").contains(LATER_KEY));
    assert_eq!(mock.asked(&title, "cdn"), 1, "refused without asking again");
}

/// A ticket belongs to one incarnation of its addon. Reloading something
/// else leaves it alone. Removing the addon, re-pointing it or changing its
/// private-network setting ends it, and adding the very same URL back does
/// not bring it back: a URL comparison could not tell those two addons
/// apart.
#[tokio::test]
async fn an_addon_removed_and_added_back_with_the_same_url_revives_no_ticket() {
    let mock = MockAio::new(&["cdn"], |_| Scripted::redirect(CDN));
    let (host, _dir) = mock.host().await;
    let title = fresh_title();
    let both = |aio: AddonSecret| SecretConfig {
        addons: [
            ("aio".to_string(), aio),
            ("two".to_string(), MockAio::secret(SECOND_CONFIG)),
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let only_two = || with_addon("two", MockAio::secret(SECOND_CONFIG));
    let old = ticket(&host, &title, "cdn").await;
    let neighbour = ticket_of(&host, "two", &title, "cdn").await;
    assert_eq!(
        direct(host.resolve_playback(&old).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN
    );

    // Another credential is reloaded, then the addon gets a new label and
    // timeout: the same addon, the same ticket.
    host.update_secrets(SecretConfig {
        tmdb_api_key: Some("an-unrelated-key".into()),
        ..both(MockAio::secret(ADDON_SENTINEL))
    });
    host.update_secrets(both(AddonSecret {
        name: Some("Renamed".into()),
        timeout_ms: Some(9_000),
        ..MockAio::secret(ADDON_SENTINEL)
    }));
    assert_eq!(
        direct(host.resolve_playback(&old).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN
    );
    assert_eq!(ticket(&host, &title, "cdn").await, old, "ids are stable");

    // Removed, then added back with the same URL.
    host.update_secrets(only_two());
    assert_eq!(
        host.resolve_playback(&old).await.unwrap_err(),
        PlaybackError::Expired
    );
    host.update_secrets(both(MockAio::secret(ADDON_SENTINEL)));
    assert_eq!(
        host.resolve_playback(&old).await.unwrap_err(),
        PlaybackError::Expired,
        "the same URL again revives nothing"
    );
    // The addon that is configured now lists the link under a new id, and
    // listing it does not revive the old one either.
    let reborn = ticket(&host, &title, "cdn").await;
    assert_ne!(reborn, old);
    assert_eq!(
        direct(host.resolve_playback(&reborn).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN
    );
    assert_eq!(
        host.resolve_playback(&old).await.unwrap_err(),
        PlaybackError::Expired
    );

    // The same URL with the private-network setting switched on is another
    // addon as far as its tickets go.
    host.update_secrets(both(AddonSecret {
        allow_private_network: true,
        ..MockAio::secret(ADDON_SENTINEL)
    }));
    assert_eq!(
        host.resolve_playback(&reborn).await.unwrap_err(),
        PlaybackError::Expired
    );
    // None of this touched the other addon.
    assert_eq!(
        direct(host.resolve_playback(&neighbour).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN
    );
}

// ---------------------------------------------------------------------------
// What a failed play may cost (section 2), on a paused clock
// ---------------------------------------------------------------------------

const SECOND: Duration = Duration::from_secs(1);

/// The paused clock fires timers on whole milliseconds, so a deadline is
/// met within one of them.
fn assert_took_the_whole_deadline(started: tokio::time::Instant, what: &str) {
    let took = started.elapsed();
    let deadline = velvet_plugins::PLAYBACK_TIMEOUT;
    assert!(
        took >= deadline && took <= deadline + Duration::from_millis(5),
        "{what}: {took:?}"
    );
}

fn refused(reason: Refusal) -> PlaybackError {
    PlaybackError::Refused(reason)
}

#[tokio::test]
async fn diagnostics_count_completed_presses_without_probing_or_remembering_links() {
    let mock = MockAio::new(&["wait", "cdn"], |name| match name {
        "wait" => Scripted::clip("downloading"),
        _ => Scripted::redirect(CDN),
    });
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();
    let wait = ticket(&host, &title, "wait").await;
    let cdn = ticket(&host, &title, "cdn").await;
    for _ in 0..7 {
        assert_eq!(
            host.resolve_playback(&wait).await.unwrap_err(),
            refused(Refusal::NotReady)
        );
    }
    tokio::time::advance(Duration::from_secs(5)).await;
    host.resolve_playback(&cdn).await.unwrap();
    assert_eq!(mock.asked(&title, "wait"), 1);
    let before = mock.hosts();
    let listing = host.diagnose_addons(0).await;
    assert_eq!(mock.hosts(), before);
    let plays = &listing.iter().find(|a| a.id == "aio").unwrap().recent_plays;
    assert_eq!(plays.len(), 6);
    assert_eq!(json!(plays[0]), json!({"code":"RESOLVED","age_secs":0}));
    for play in &plays[1..] {
        assert_eq!(json!(play), json!({"code":"ADDON_NOT_READY","age_secs":5}));
    }
    assert!(
        listing
            .iter()
            .find(|a| a.id == "two")
            .unwrap()
            .recent_plays
            .is_empty()
    );
    assert!(
        host.custom_addons()
            .iter()
            .all(|a| a.recent_plays.is_empty())
    );
    tokio::time::advance(Duration::from_secs(3595)).await;
    assert_eq!(host.diagnose_addons(0).await[0].recent_plays.len(), 1);
    host.update_secrets(SecretConfig::default());
    host.update_secrets(with_addon("aio", MockAio::secret(ADDON_SENTINEL)));
    assert!(host.diagnose_addons(0).await[0].recent_plays.is_empty());
}

#[tokio::test]
async fn plays_of_one_ticket_share_a_single_attempt_and_its_answer() {
    let mock = MockAio::new(&["gone", "cdn", "slow"], |name| match name {
        "gone" => Scripted::clip("download_failed").after(Duration::from_millis(300)),
        _ => Scripted::redirect(CDN).after(Duration::from_millis(300)),
    });
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let title = fresh_title();

    // Six presses while the addon is still answering: one request, and
    // everyone gets its failure.
    let gone = ticket(&host, &title, "gone").await;
    let answers = futures::future::join_all((0..6).map(|_| host.resolve_playback(&gone))).await;
    for answer in answers {
        assert_eq!(answer.unwrap_err(), refused(Refusal::SourceGone));
    }
    assert_eq!(mock.asked(&title, "gone"), 1);

    // The same for a play that works.
    let cdn = ticket(&host, &title, "cdn").await;
    let answers = futures::future::join_all((0..6).map(|_| host.resolve_playback(&cdn))).await;
    for answer in answers {
        assert_eq!(direct(answer.unwrap()).direct_url().unwrap(), CDN);
    }
    assert_eq!(mock.asked(&title, "cdn"), 1);

    // A caller that gives up does not cancel the attempt: the next press
    // joins it instead of paying for another.
    let slow = ticket(&host, &title, "slow").await;
    let gave_up =
        tokio::time::timeout(Duration::from_millis(50), host.resolve_playback(&slow)).await;
    assert!(gave_up.is_err(), "still in flight");
    assert_eq!(
        direct(host.resolve_playback(&slow).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN
    );
    assert_eq!(mock.asked(&title, "slow"), 1);
}

#[tokio::test]
async fn a_failure_is_repeated_from_memory_for_as_long_as_its_reason_says() {
    for (name, expected, seconds) in [
        ("clip-downloading", refused(Refusal::NotReady), 30),
        ("clip-download_failed", refused(Refusal::SourceGone), 60),
        ("clip-500", refused(Refusal::Failed), 60),
        ("s404", PlaybackError::Addon(AddonError::Status(404)), 60),
        ("lan", PlaybackError::UnsafeTarget, 60),
        ("loop", PlaybackError::NoRedirect, 60),
        ("clip-401", refused(Refusal::Account), 120),
        ("clip-429", refused(Refusal::RateLimited), 120),
    ] {
        let mock = MockAio::new(&[name], |name| match name {
            "s404" => Scripted::status(404),
            "lan" => Scripted::redirect("http://192.168.77.1/f.mkv"),
            "loop" => Scripted::redirect("#again"),
            clip => Scripted::clip(clip.trim_start_matches("clip-")),
        });
        let (host, _dir) = mock.host().await;
        tokio::time::pause();
        let title = fresh_title();
        let id = ticket(&host, &title, name).await;

        assert_eq!(host.resolve_playback(&id).await.unwrap_err(), expected);
        assert_eq!(mock.asked(&title, name), 1, "{name}");
        tokio::time::advance(Duration::from_secs(seconds) - SECOND).await;
        assert_eq!(host.resolve_playback(&id).await.unwrap_err(), expected);
        assert_eq!(mock.asked(&title, name), 1, "{name}: answered from memory");
        tokio::time::advance(2 * SECOND).await;
        assert_eq!(host.resolve_playback(&id).await.unwrap_err(), expected);
        assert_eq!(
            mock.asked(&title, name),
            2,
            "{name}: asked again after {seconds} s"
        );
        tokio::time::resume();
    }
}

#[tokio::test]
async fn an_answer_that_cannot_change_lasts_as_long_as_the_ticket() {
    let mock = MockAio::new(&["noseek", "mismatch", "action"], |name| match name {
        "noseek" => Scripted::status(200)
            .header("content-type", "video/x-matroska")
            .header("content-length", "21474836480"),
        "mismatch" => {
            Scripted::redirect("https://aio-internal.example.net/api/v1/usenet/stream/x/f.mkv")
        }
        _ => Scripted::clip("200"),
    });
    for (name, expected) in [
        (
            "noseek",
            PlaybackError::Unsupported(Unsupported::NotSeekable),
        ),
        ("mismatch", PlaybackError::BaseUrlMismatch),
        ("action", refused(Refusal::NotAVideo)),
    ] {
        let (host, _dir) = mock.host().await;
        tokio::time::pause();
        let title = fresh_title();
        let id = ticket(&host, &title, name).await;
        assert_eq!(host.resolve_playback(&id).await.unwrap_err(), expected);
        // Five hours on (tickets live six), the addon is still not asked.
        tokio::time::advance(Duration::from_secs(5 * 60 * 60)).await;
        assert_eq!(host.resolve_playback(&id).await.unwrap_err(), expected);
        assert_eq!(mock.asked(&title, name), 1, "{name}");
        tokio::time::resume();
    }
}

#[tokio::test]
async fn a_rate_limited_addon_cools_down_and_only_its_unresolved_links_wait() {
    for (retry_after, cool_down) in [
        (None, 30),
        (Some("120"), 120),
        // Clamped to 10-300 s.
        (Some("1"), 10),
        (Some("86400"), 300),
        // An HTTP date counts too: one already past is no wait (the
        // minimum), one far ahead is capped.
        (Some("Wed, 21 Oct 2026 07:28:00 GMT"), 10),
        (Some("Wed, 21 Oct 2099 07:28:00 GMT"), 300),
    ] {
        let mock = MockAio::new(&["limited", "cdn", "earlier"], move |name| match name {
            "limited" => match retry_after {
                Some(value) => Scripted::status(429).header("retry-after", value),
                None => Scripted::status(429),
            },
            _ => Scripted::redirect(CDN),
        });
        let (host, _dir) = mock.host().await;
        tokio::time::pause();
        let (title, other_title) = (fresh_title(), fresh_title());
        let earlier = ticket(&host, &title, "earlier").await;
        let limited = ticket(&host, &title, "limited").await;
        // Another title, so only the cool-down can hold it back.
        let waiting = ticket(&host, &other_title, "cdn").await;
        let neighbour = ticket_of(&host, "two", &other_title, "cdn").await;

        host.resolve_playback(&earlier).await.unwrap();
        assert_eq!(
            host.resolve_playback(&limited).await.unwrap_err(),
            refused(Refusal::RateLimited)
        );

        // The addon's unresolved links answer here, without asking it.
        assert_eq!(
            host.resolve_playback(&waiting).await.unwrap_err(),
            refused(Refusal::RateLimited),
            "{retry_after:?}"
        );
        assert_eq!(mock.asked(&other_title, "cdn"), 0);
        // A link resolved before the limit still plays, and another addon
        // is not involved.
        assert_eq!(
            direct(host.resolve_playback(&earlier).await.unwrap())
                .direct_url()
                .unwrap(),
            CDN
        );
        assert_eq!(
            direct(host.resolve_playback(&neighbour).await.unwrap())
                .direct_url()
                .unwrap(),
            CDN
        );

        tokio::time::advance(Duration::from_secs(cool_down) - SECOND).await;
        assert_eq!(
            host.resolve_playback(&waiting).await.unwrap_err(),
            refused(Refusal::RateLimited),
            "{retry_after:?}: still cooling down"
        );
        assert_eq!(mock.asked(&other_title, "cdn"), 0);
        tokio::time::advance(2 * SECOND).await;
        assert_eq!(
            direct(host.resolve_playback(&waiting).await.unwrap())
                .direct_url()
                .unwrap(),
            CDN,
            "{retry_after:?}: asked again after {cool_down} s"
        );
        assert_eq!(mock.asked(&other_title, "cdn"), 1);
        tokio::time::resume();
    }
}

#[tokio::test]
async fn a_third_failing_play_of_one_title_is_answered_without_asking_the_addon() {
    let mock = MockAio::new(
        &["gone1", "gone2", "gone3", "cdn", "earlier"],
        |name| match name {
            "cdn" | "earlier" => Scripted::redirect(CDN),
            _ => Scripted::clip("download_failed"),
        },
    );
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let (title, other_title) = (fresh_title(), fresh_title());
    let earlier = ticket(&host, &title, "earlier").await;
    let gone: Vec<String> = futures::future::join_all(
        ["gone1", "gone2", "gone3"].map(|name| ticket(&host, &title, name)),
    )
    .await;
    let cdn = ticket(&host, &title, "cdn").await;
    let gone = |n: usize| host.resolve_playback(&gone[n - 1]);
    host.resolve_playback(&earlier).await.unwrap();

    // Two dead releases, a minute apart.
    assert_eq!(gone(1).await.unwrap_err(), refused(Refusal::SourceGone));
    tokio::time::advance(60 * SECOND).await;
    assert_eq!(gone(2).await.unwrap_err(), refused(Refusal::SourceGone));

    // The third source of this title, and any other, is answered locally.
    let paused = gone(3).await.unwrap_err();
    assert_eq!(paused, PlaybackError::RetryPaused);
    assert!(!format!("{paused} {paused:?}").contains(ADDON_SENTINEL));
    assert_eq!(
        host.resolve_playback(&cdn).await.unwrap_err(),
        PlaybackError::RetryPaused
    );
    assert_eq!(mock.asked(&title, "gone3") + mock.asked(&title, "cdn"), 0);
    // What is already known is still said or played: the pause only stops
    // new requests to the addon.
    tokio::time::advance(30 * SECOND).await;
    assert_eq!(gone(2).await.unwrap_err(), refused(Refusal::SourceGone));
    assert_eq!(
        direct(host.resolve_playback(&earlier).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN
    );
    // Another title from this addon, and this title from another addon,
    // are not paused.
    let elsewhere = ticket(&host, &other_title, "cdn").await;
    assert_eq!(
        direct(host.resolve_playback(&elsewhere).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN
    );
    let neighbour = ticket_of(&host, "two", &title, "cdn").await;
    assert_eq!(
        direct(host.resolve_playback(&neighbour).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN
    );

    // Just inside five minutes of the first failure: still paused.
    tokio::time::advance(208 * SECOND).await; // 4 min 58 s after the first
    assert_eq!(gone(3).await.unwrap_err(), PlaybackError::RetryPaused);
    assert_eq!(mock.asked(&title, "gone3"), 0);
    // The first failure leaves the window: one more resolve is allowed. It
    // fails too, which makes two inside the window again.
    tokio::time::advance(4 * SECOND).await; // 5 min 2 s after the first
    assert_eq!(gone(3).await.unwrap_err(), refused(Refusal::SourceGone));
    assert_eq!(mock.asked(&title, "gone3"), 1);
    assert_eq!(
        host.resolve_playback(&cdn).await.unwrap_err(),
        PlaybackError::RetryPaused
    );
    // And once the second has left it too, the working source plays.
    tokio::time::advance(60 * SECOND).await;
    assert_eq!(
        direct(host.resolve_playback(&cdn).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN
    );
}

#[tokio::test]
async fn a_timed_out_resolve_spends_the_budget_and_a_network_error_does_not() {
    let mock = MockAio::new(
        &["slow1", "slow2", "cdn", "down1", "down2", "down3"],
        |name| match name {
            "cdn" => Scripted::redirect(CDN),
            down if down.starts_with("down") => Scripted::unreachable(),
            _ => Scripted::redirect(CDN).after(Duration::from_secs(3600)),
        },
    );
    let (host, _dir) = mock.host().await;
    tokio::time::pause();

    // An addon that does not answer by the deadline is "not ready", at the
    // deadline. Two of those for one title pause it.
    let title = fresh_title();
    for name in ["slow1", "slow2"] {
        let id = ticket(&host, &title, name).await;
        let started = tokio::time::Instant::now();
        assert_eq!(
            host.resolve_playback(&id).await.unwrap_err(),
            refused(Refusal::NotReady)
        );
        assert_took_the_whole_deadline(started, name);
    }
    let cdn = ticket(&host, &title, "cdn").await;
    assert_eq!(
        host.resolve_playback(&cdn).await.unwrap_err(),
        PlaybackError::RetryPaused
    );
    assert_eq!(mock.asked(&title, "cdn"), 0);

    // Requests that never reached the addon say nothing about the title:
    // they are not remembered and do not count.
    let title = fresh_title();
    for name in ["down1", "down2", "down3", "down1"] {
        let id = ticket(&host, &title, name).await;
        assert_eq!(
            host.resolve_playback(&id).await.unwrap_err(),
            PlaybackError::Addon(AddonError::Network)
        );
    }
    assert_eq!(mock.asked(&title, "down1"), 2, "asked again each time");
    let cdn = ticket(&host, &title, "cdn").await;
    assert_eq!(
        direct(host.resolve_playback(&cdn).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN
    );
}

#[tokio::test]
async fn with_every_resolve_slot_taken_a_play_still_gets_an_answer_by_the_deadline() {
    let mock = MockAio::new(&["slow"], |_| {
        Scripted::redirect(CDN).after(Duration::from_secs(3600))
    });
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let slots = velvet_plugins::MAX_CONCURRENT_PLAYBACK_RESOLVES;
    let titles: Vec<String> = (0..slots + 1).map(|_| fresh_title()).collect();
    let mut ids = Vec::new();
    for title in &titles {
        ids.push(ticket(&host, title, "slow").await);
    }

    let started = tokio::time::Instant::now();
    let answers = futures::future::join_all(ids.iter().map(|id| host.resolve_playback(id))).await;
    assert_took_the_whole_deadline(started, "the wait for a slot shares the one deadline");
    let errors: Vec<PlaybackError> = answers.into_iter().map(|a| a.unwrap_err()).collect();
    assert_eq!(errors[..slots], vec![refused(Refusal::NotReady); slots]);
    // The play that never got a slot never reached the addon: the brain
    // was busy, which is not held against the link or the title.
    assert_eq!(errors[slots], PlaybackError::Busy);
    assert_eq!(mock.asked(&titles[slots], "slow"), 0);
    assert_eq!(
        host.resolve_playback(&ids[slots]).await.unwrap_err(),
        refused(Refusal::NotReady)
    );
    assert_eq!(mock.asked(&titles[slots], "slow"), 1);
}

#[tokio::test]
async fn a_play_queued_behind_a_rate_limit_is_answered_without_asking_the_addon() {
    let mock = MockAio::new(&["limited", "cdn"], |name| match name {
        "limited" => Scripted::status(429).after(Duration::from_secs(5)),
        _ => Scripted::redirect(CDN),
    });
    let (host, _dir) = mock.host().await;
    tokio::time::pause();
    let slots = velvet_plugins::MAX_CONCURRENT_PLAYBACK_RESOLVES;
    // Every slot is taken by a play the addon will rate limit. One more
    // play, of another title, waits for a slot.
    let mut ids = Vec::new();
    for _ in 0..slots {
        ids.push(ticket(&host, &fresh_title(), "limited").await);
    }
    let queued_title = fresh_title();
    ids.push(ticket(&host, &queued_title, "cdn").await);

    let answers = futures::future::join_all(ids.iter().map(|id| host.resolve_playback(id))).await;
    let errors: Vec<PlaybackError> = answers.into_iter().map(|a| a.unwrap_err()).collect();
    assert_eq!(errors, vec![refused(Refusal::RateLimited); slots + 1]);
    // It got its slot after the cool-down began, so the addon never heard
    // from it.
    assert_eq!(mock.asked(&queued_title, "cdn"), 0);

    // The brain's own answer is not held against the link: it plays once
    // the cool-down ends.
    tokio::time::advance(Duration::from_secs(31)).await;
    assert_eq!(
        direct(host.resolve_playback(&ids[slots]).await.unwrap())
            .direct_url()
            .unwrap(),
        CDN
    );
    assert_eq!(mock.asked(&queued_title, "cdn"), 1);
}

#[tokio::test]
async fn torbox_cdn_redirect_is_relayed_with_and_without_configured_torbox_secret() {
    use futures::StreamExt;
    use velvet_plugins::{ByteStream, SelfServedKind, StreamError, StreamRequest, StreamResponse};

    const TB_KEY: &str = "tb-live-secret-0123456789abcdef";
    const RD_KEY: &str = "rd-other-secret-0123456789abcdef";
    const SIZE: u64 = 20 * 1024 * 1024;
    let tb_url =
        format!("https://nexus-042.cnam.tb-cdn.io/dld/abc123/Fake.Film.mkv?token={TB_KEY}");
    let rd_smuggle =
        format!("https://nexus-042.cnam.tb-cdn.io/dld/abc123/Fake.Film.mkv?token={RD_KEY}");
    let path_leak = format!("https://nexus-042.cnam.tb-cdn.io/{RD_KEY}/Fake.Film.mkv?token=opaque");
    let non_tb = "https://cdn.other-host.example/dld/abc123/Fake.Film.mkv?token=opaque";
    let tb_redirect_chain =
        format!("https://nexus-099.cnam.tb-cdn.io/dld/redirect/Fake.Film.mkv?token={TB_KEY}");

    #[derive(Clone)]
    struct TorBoxAddonTransport {
        tb_url: String,
        rd_smuggle: String,
        path_leak: String,
        non_tb: String,
        tb_redirect_chain: String,
        cdn_hits: Arc<AtomicUsize>,
    }

    impl HttpTransport for TorBoxAddonTransport {
        fn send(
            &self,
            req: OutboundRequest,
        ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
            let url = req.url.clone();
            let this = self.clone();
            Box::pin(async move {
                if url.host_str() == Some("aio.example.com") {
                    if let Some(imdb) = url
                        .path()
                        .split("/stream/movie/")
                        .nth(1)
                        .and_then(|s| s.strip_suffix(".json"))
                    {
                        let streams: Vec<_> = [
                            "tb",
                            "rd_smuggle",
                            "path_leak",
                            "non_tb",
                            "tb_redir",
                        ]
                        .into_iter()
                        .map(|name| {
                            json!({
                                "name": "[TB+] AIO\n2160p",
                                "description": format!("📄 Fake.Film.{name}.mkv\n💾 20 MB"),
                                "url": format!("{MOCK_BASE}/{ADDON_SENTINEL}/play/{imdb}/{name}"),
                            })
                        })
                        .collect();
                        return Ok(OutboundResponse {
                            status: 200,
                            headers: vec![("content-type".into(), "application/json".into())],
                            body: json!({ "streams": streams }).to_string().into_bytes(),
                        });
                    }
                    let loc = match url.path().rsplit('/').next().unwrap_or("") {
                        "tb" => &this.tb_url,
                        "rd_smuggle" => &this.rd_smuggle,
                        "path_leak" => &this.path_leak,
                        "non_tb" => &this.non_tb,
                        "tb_redir" => &this.tb_redirect_chain,
                        _ => {
                            return Ok(OutboundResponse {
                                status: 404,
                                headers: vec![],
                                body: vec![],
                            });
                        }
                    };
                    return Ok(OutboundResponse {
                        status: 302,
                        headers: vec![("location".into(), loc.clone())],
                        body: Vec::new(),
                    });
                }
                this.cdn_hits.fetch_add(1, Ordering::Relaxed);
                if url.as_str() == this.tb_redirect_chain {
                    return Ok(OutboundResponse {
                        status: 302,
                        headers: vec![("location".into(), this.tb_url.clone())],
                        body: Vec::new(),
                    });
                }
                if url.as_str() == this.tb_url {
                    return Ok(OutboundResponse {
                        status: 206,
                        headers: vec![
                            ("content-type".into(), "video/x-matroska".into()),
                            ("content-range".into(), format!("bytes 0-0/{SIZE}")),
                            ("etag".into(), "\"tb-v1\"".into()),
                        ],
                        body: vec![0x1A],
                    });
                }
                Ok(OutboundResponse {
                    status: 404,
                    headers: vec![],
                    body: vec![],
                })
            })
        }

        fn open_stream(
            &self,
            req: StreamRequest,
        ) -> BoxFuture<'static, Result<StreamResponse, StreamError>> {
            let expected = self.tb_url.clone();
            Box::pin(async move {
                if req.url.as_str() != expected {
                    return Err(StreamError::Blocked);
                }
                assert!(
                    req.pin.is_none(),
                    "public CDN stream must not use a LAN pin"
                );
                let range = req
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("range"))
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("bytes=0-15");
                let (first, last) = range
                    .strip_prefix("bytes=")
                    .and_then(|s| s.split_once('-'))
                    .map(|(a, b)| (a.parse::<u64>().unwrap(), b.parse::<u64>().unwrap()))
                    .unwrap();
                let len = (last - first + 1) as usize;
                let payload = vec![0x5Au8; len];
                Ok(StreamResponse {
                    status: 206,
                    headers: vec![
                        ("content-type".into(), "video/x-matroska".into()),
                        (
                            "content-range".into(),
                            format!("bytes {first}-{last}/{SIZE}"),
                        ),
                        ("content-length".into(), len.to_string()),
                        ("etag".into(), "\"tb-v1\"".into()),
                    ],
                    body: ByteStream::new(futures::stream::iter(vec![Ok(payload.into())])),
                    peer: None,
                })
            })
        }
    }

    // Exercise BOTH: TorBox absent from secrets.toml (Issue #82 case 2) AND TorBox present.
    for with_torbox_secret in [false, true] {
        let dir = empty_plugin_dir();
        let transport = TorBoxAddonTransport {
            tb_url: tb_url.clone(),
            rd_smuggle: rd_smuggle.clone(),
            path_leak: path_leak.clone(),
            non_tb: non_tb.to_string(),
            tb_redirect_chain: tb_redirect_chain.clone(),
            cdn_hits: Arc::default(),
        };
        let mut secrets = SecretConfig {
            realdebrid_api_key: Some(RD_KEY.into()),
            ..with_addon("aio", MockAio::secret(ADDON_SENTINEL))
        };
        if with_torbox_secret {
            secrets.extra_slots.insert("torbox".into(), TB_KEY.into());
        }
        let host = PluginHost::load_from_dir_with_transport(
            &dir.0,
            secrets.clone(),
            Arc::new(transport.clone()),
        )
        .await
        .unwrap();
        // Scrape a fresh title per case so per-title failure budget (2 per title)
        // does not short-circuit subsequent assertions with RetryPaused.
        let ticket_for = |tag: &'static str| {
            let host = host.clone();
            async move {
                let title = fresh_title();
                let streams = host
                    .scrape_all(
                        &ExternalIds {
                            imdb: Some(title),
                            ..Default::default()
                        },
                        MediaKind::Movie,
                        "Fake",
                        None,
                        None,
                        None,
                    )
                    .await;
                streams
                    .iter()
                    .find(|s| s.filename.as_deref().is_some_and(|f| f.contains(tag)))
                    .expect(tag)
                    .id
                    .clone()
            }
        };

        // 1. Negative checks MUST fail with LeaksSecret WITHOUT touching any CDN.
        for bad in ["rd_smuggle", "path_leak", "non_tb"] {
            let err = host
                .resolve_playback(&ticket_for(bad).await)
                .await
                .unwrap_err();
            assert_eq!(err, PlaybackError::LeaksSecret, "case {bad}");
            assert!(!format!("{err} {err:?}").contains(RD_KEY));
            assert!(!format!("{err} {err:?}").contains(TB_KEY));
        }
        assert_eq!(
            transport.cdn_hits.load(Ordering::Relaxed),
            0,
            "refused redirects must never be contacted"
        );

        // 2. CDN returning a second redirect is refused (no redirect chaining).
        assert_eq!(
            host.resolve_playback(&ticket_for("tb_redir").await)
                .await
                .unwrap_err(),
            PlaybackError::UnsafeTarget
        );

        // 3. Valid TorBox CDN redirect resolves to a protected relay and streams bytes.
        let AddonPlayback::Relay(relay, _hold) = host
            .resolve_playback(&ticket_for("tb.").await)
            .await
            .unwrap()
        else {
            panic!("TorBox CDN redirect must be relayed, never Direct");
        };
        assert_eq!(relay.kind(), SelfServedKind::Cdn);
        assert_eq!(relay.size().get(), SIZE);
        let dbg = format!("{relay:?}");
        assert!(!dbg.contains(TB_KEY) && !dbg.contains("tb-cdn.io"), "{dbg}");

        let span = relay.span(0, 63).unwrap();
        let mut opened = host
            .open_relay(
                &relay,
                span,
                tokio::time::Instant::now() + Duration::from_secs(5),
            )
            .await
            .unwrap();
        let mut got = Vec::new();
        while let Some(chunk) = opened.body.next().await {
            got.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(got, vec![0x5Au8; 64]);

        // 4. If TB_KEY later becomes a non-TorBox secret, the relay is retired immediately.
        let mut rotated = secrets;
        rotated.realdebrid_api_key = Some(TB_KEY.into());
        host.update_secrets(rotated);
        assert!(!host.relay_is_live(&relay));
    }
}
