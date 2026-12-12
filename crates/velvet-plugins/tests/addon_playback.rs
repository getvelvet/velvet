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
    AddonError, AddonSecret, HttpTransport, OutboundRequest, OutboundResponse, PlaybackError,
    PluginHost, Refusal, SecretConfig, Unsupported,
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

/// The ticketed stream id of play `name` for title `imdb`.
async fn ticket(host: &PluginHost, imdb: &str, name: &str) -> String {
    let streams = scrape(host, imdb).await;
    streams
        .iter()
        .find(|s| {
            PluginHost::is_playback_stream(&s.id)
                && s.raw_title.contains(&format!("Fake.Film.{name}.mkv"))
        })
        .unwrap_or_else(|| panic!("no ticket for {name}: {streams:#?}"))
        .id
        .clone()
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
        let played = host.resolve_playback(&id).await.unwrap();
        assert_eq!(played.direct_url, CDN, "{name}");
        assert_eq!(
            played.filename.as_deref(),
            Some(format!("Fake.Film.{name}.mkv").as_str())
        );
        assert_eq!(aio.hits(&format!("/play/{title}/{name}")), 1, "{name}");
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
                host.resolve_playback(&working).await.unwrap().direct_url,
                CDN,
                "{clip}"
            );
        }
    }
}

#[tokio::test]
async fn answers_that_are_not_a_hand_off_fail_only_their_own_link() {
    let failed = PlaybackError::Refused(Refusal::Failed);
    for (name, expected) in [
        (
            "usenet",
            PlaybackError::Unsupported(Unsupported::SelfServed),
        ),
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
// A scripted public addon (no sockets)
// ---------------------------------------------------------------------------

/// Where a scripted playback link goes.
#[derive(Clone)]
struct Scripted {
    status: u16,
    headers: Vec<(String, String)>,
    delay: Duration,
}

impl Scripted {
    fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            delay: Duration::ZERO,
        }
    }
    fn redirect(location: &str) -> Self {
        Self::status(302).header("location", location)
    }
    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }
}

type Script = dyn Fn(&str) -> Scripted + Send + Sync;

/// A public addon at `https://aio.example.com/<ADDON_SENTINEL>`, answered
/// from memory. For every title it lists the streams named in `names`, with
/// links `…/play/<imdb>/<name>`; `script(name)` answers a playback link.
#[derive(Clone)]
struct MockAio {
    names: Arc<Vec<&'static str>>,
    script: Arc<Script>,
    log: Arc<Mutex<Vec<OutboundRequest>>>,
}

const MOCK_BASE: &str = "https://aio.example.com";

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

    fn secret() -> AddonSecret {
        AddonSecret {
            url: format!("{MOCK_BASE}/{ADDON_SENTINEL}/manifest.json"),
            ..Default::default()
        }
    }

    async fn host(&self) -> (PluginHost, TempDir) {
        let dir = empty_plugin_dir();
        let host = PluginHost::load_from_dir_with_transport(
            &dir.0,
            with_addon("aio", Self::secret()),
            Arc::new(self.clone()),
        )
        .await
        .unwrap();
        (host, dir)
    }

    /// Requests made to playback links (not scrapes or manifests).
    fn plays(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.url.path().contains("/play/"))
            .map(|r| r.url.path().rsplit('/').next().unwrap().to_string())
            .collect()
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
        let path = req.url.path().to_string();
        let own = req.url.host_str() == Some("aio.example.com");
        let prefix = format!("/{ADDON_SENTINEL}");
        let rest = path.strip_prefix(&prefix).unwrap_or("").to_string();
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
            if let Some(name) = rest
                .strip_prefix("/play/")
                .and_then(|p| p.split('/').nth(1))
            {
                let scripted = script(name);
                tokio::time::sleep(scripted.delay).await;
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
    let id = ticket(&host, &fresh_title(), "cdn").await;
    assert_eq!(host.resolve_playback(&id).await.unwrap().direct_url, target);
    assert_eq!(host.resolve_playback(&id).await.unwrap().direct_url, target);
    assert_eq!(mock.plays(), ["cdn"], "the second play reuses the first");

    // The same string becomes a configured credential.
    host.update_secrets(SecretConfig {
        realdebrid_api_key: Some(LATER_KEY.into()),
        ..with_addon("aio", MockAio::secret())
    });
    let err = host.resolve_playback(&id).await.unwrap_err();
    assert_eq!(err, PlaybackError::LeaksSecret);
    assert!(!format!("{err} {err:?}").contains(LATER_KEY));
}
