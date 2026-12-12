//! Custom addon log hygiene, in its own test binary: capturing `tracing`
//! output with a scoped subscriber is only reliable when no other test in
//! the process races the callsite interest cache.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::json;
use velvet_plugins::{
    AddonSecret, HttpTransport, OutboundRequest, OutboundResponse, PluginHost, SecretConfig,
};
use velvet_proto::{ExternalIds, MediaKind, ProviderStatus};

const ADDON_SECRET: &str = "eyJkZWJyaWRBcGlLZXkiOiJTRUNSRVQtUkQta2V5LTk5In0";

type Handler = dyn Fn(&OutboundRequest) -> (u64, u16, Vec<u8>) + Send + Sync;

#[derive(Clone)]
struct MockTransport {
    handler: Arc<Handler>,
    log: Arc<Mutex<Vec<OutboundRequest>>>,
}

impl MockTransport {
    fn new(
        handler: impl Fn(&OutboundRequest) -> (u64, u16, Vec<u8>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            handler: Arc::new(handler),
            log: Arc::default(),
        }
    }
    fn requests(&self) -> Vec<OutboundRequest> {
        self.log.lock().unwrap().clone()
    }
}

impl HttpTransport for MockTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        self.log.lock().unwrap().push(req.clone());
        let (delay, status, body) = (self.handler)(&req);
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            Ok(OutboundResponse {
                status,
                headers: Vec::new(),
                body,
            })
        })
    }
}

fn addon(url: &str) -> AddonSecret {
    AddonSecret {
        url: url.into(),
        ..Default::default()
    }
}

fn assert_no_addon_secret(label: &str, text: &str) {
    assert!(
        !text.contains(ADDON_SECRET),
        "{label} leaked the addon URL secret: {text}"
    );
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

/// One scoped subscriber at a time: the tests below must not overlap.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn addon_failures_and_config_problems_never_log_urls() {
    let _serial = SERIAL.lock().await;
    let sink = LogSink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let dir = std::env::temp_dir().join(format!("velvet-addon-logs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mock = MockTransport::new(|req| match req.url.host_str() {
        Some("down.example.com") => (
            0,
            500,
            format!("{{\"error\":\"bad key {ADDON_SECRET}\"}}").into_bytes(),
        ),
        Some("junk.example.com") => (0, 200, format!("not json {ADDON_SECRET}").into_bytes()),
        Some("slow.example.com") => (3_000, 200, json!({"streams": []}).to_string().into_bytes()),
        _ => (0, 404, b"{}".to_vec()),
    });
    let secrets = SecretConfig {
        addons: [
            (
                "down",
                addon(&format!("https://down.example.com/{ADDON_SECRET}")),
            ),
            (
                "junk",
                addon(&format!("https://junk.example.com/{ADDON_SECRET}")),
            ),
            (
                "slow",
                AddonSecret {
                    timeout_ms: Some(500),
                    ..addon(&format!("https://slow.example.com/{ADDON_SECRET}"))
                },
            ),
            // Config problems: plain http without opt-in, loopback, a query, an IP literal.
            (
                "plain",
                addon(&format!("http://plain.example.com/{ADDON_SECRET}")),
            ),
            ("loop", addon(&format!("https://127.0.0.1/{ADDON_SECRET}"))),
            (
                "query",
                addon(&format!("https://q.example.com/x?key={ADDON_SECRET}")),
            ),
            (
                "lan",
                addon(&format!("https://192.168.1.4:8443/{ADDON_SECRET}")),
            ),
        ]
        .into_iter()
        .map(|(id, a)| (id.to_string(), a))
        .collect(),
        ..Default::default()
    };
    let host = PluginHost::load_from_dir_with_transport(&dir, secrets, Arc::new(mock.clone()))
        .await
        .unwrap();
    let ids = ExternalIds {
        imdb: Some("tt0133093".into()),
        ..Default::default()
    };
    let streams = host
        .scrape_all(&ids, MediaKind::Movie, "x", None, None, None)
        .await;
    assert!(streams.is_empty());
    let probed = host.probe_addons().await;
    let hosts: Vec<String> = mock
        .requests()
        .iter()
        .map(|r| r.url.host_str().unwrap().to_string())
        .collect();
    assert!(
        hosts.iter().all(
            |h| ["down.example.com", "junk.example.com", "slow.example.com"].contains(&h.as_str())
        ),
        "{hosts:?}"
    );
    drop(_guard);

    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("custom addon skipped") && logs.contains("scraper failed"),
        "{logs}"
    );
    assert!(
        logs.contains("down: HTTP 500") && logs.contains("timed out after 500 ms"),
        "{logs}"
    );
    assert_no_addon_secret("logs", &logs);
    assert_no_addon_secret("probe listing", &serde_json::to_string(&probed).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
    let status = |id: &str| probed.iter().find(|a| a.id == id).unwrap().status;
    assert_eq!(status("down"), ProviderStatus::Unreachable);
    assert_eq!(status("junk"), ProviderStatus::Invalid);
    assert_eq!(status("plain"), ProviderStatus::Invalid);
    assert_eq!(status("loop"), ProviderStatus::Invalid);
}

/// Manifest refreshes, `kitsu:` routing, subtitle searches and subtitle
/// fetches (Foundation 3B) log addon ids and fixed texts only, and nothing a
/// caller gets back (subtitles, tickets, errors) carries the URL. A file
/// that downloads fine but echoes the URL in its cues is flagged by the
/// source's secret check (the brain refuses to serve or cache it; the
/// router-level test is `velvet-brain`'s `addon_subtitles_e2e`).
#[tokio::test]
async fn manifest_and_subtitle_paths_never_log_addon_urls() {
    let _serial = SERIAL.lock().await;
    let sink = LogSink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let dir = std::env::temp_dir().join(format!("velvet-addon-logs-3b-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let echo = format!("{{\"error\":\"bad key {ADDON_SECRET}\"}}").into_bytes();
    let mock = MockTransport::new(move |req| {
        let path = req.url.path().to_string();
        match (req.url.host_str().unwrap_or_default(), path.as_str()) {
            ("anime.example.com", p) if p.ends_with("/manifest.json") => (
                0,
                200,
                json!({"resources": ["stream", {"name": "subtitles", "idPrefixes": ["kitsu"]}], "idPrefixes": ["tt", "kitsu"]})
                    .to_string()
                    .into_bytes(),
            ),
            ("anime.example.com", p) if p.contains("/subtitles/series/kitsu:8671:6.json") => (
                0,
                200,
                json!({"subtitles": [
                    {"id": "1", "lang": "eng", "url": format!("https://anime.example.com/{ADDON_SECRET}/sub/1.srt")},
                    {"id": "2", "lang": "eng", "url": format!("https://anime.example.com/{ADDON_SECRET}/sub/2.srt")},
                    {"id": "3", "lang": "eng", "url": format!("https://anime.example.com/{ADDON_SECRET}/sub/3.srt")}
                ]})
                .to_string()
                .into_bytes(),
            ),
            ("anime.example.com", p) if p.ends_with("/sub/1.srt") => (0, 200, b"1\n00:00:01,000 --> 00:00:02,000\nHi\n".to_vec()),
            ("anime.example.com", p) if p.ends_with("/sub/3.srt") => {
                (0, 200, format!("1\n00:00:01,000 --> 00:00:02,000\nconfig={ADDON_SECRET}\n").into_bytes())
            }
            ("anime.example.com", _) => (0, 500, echo.clone()),
            ("down.example.com", _) => (0, 500, echo.clone()),
            ("junk.example.com", _) => (0, 200, format!("not json {ADDON_SECRET}").into_bytes()),
            _ => (0, 404, b"{}".to_vec()),
        }
    });
    let secrets = SecretConfig {
        addons: [
            (
                "anime",
                addon(&format!("https://anime.example.com/{ADDON_SECRET}")),
            ),
            (
                "down",
                addon(&format!("https://down.example.com/{ADDON_SECRET}")),
            ),
            (
                "junk",
                addon(&format!("https://junk.example.com/{ADDON_SECRET}")),
            ),
        ]
        .into_iter()
        .map(|(id, a)| (id.to_string(), a))
        .collect(),
        ..Default::default()
    };
    let host = PluginHost::load_from_dir_with_transport(&dir, secrets, Arc::new(mock.clone()))
        .await
        .unwrap();
    let ids = ExternalIds {
        tmdb: Some(1429),
        imdb: None,
        trakt: None,
    };
    let mut kitsu =
        velvet_plugins::ScrapeTarget::new(&ids, MediaKind::Anime, "x", None, Some(1), Some(30));
    kitsu.anime.kitsu = Some(8671);
    kitsu.relative_episode = Some(6);
    // Cold manifests (one good, one failing, one junk), then a kitsu scrape
    // the addon answers with an echoing 500.
    assert!(host.scrape_all_target(&kitsu).await.is_empty());
    let mut with_imdb = kitsu.clone();
    with_imdb.ids.imdb = Some("tt2560140".into());
    assert!(host.scrape_all_target(&with_imdb).await.is_empty());
    let found = host.addon_subtitles(&kitsu, &["en".to_string()]).await;
    assert_eq!(found.len(), 3);
    let source = host.addon_subtitle_source();
    let clean = host
        .fetch_addon_subtitle(&found[0].ticket)
        .await
        .unwrap()
        .unwrap();
    assert!(!source.reveals_secret(&clean), "an ordinary file is served");
    let failed = host
        .fetch_addon_subtitle(&found[1].ticket)
        .await
        .unwrap_err();
    let echoed = host
        .fetch_addon_subtitle(&found[2].ticket)
        .await
        .unwrap()
        .unwrap();
    assert!(
        source.reveals_secret(&echoed),
        "a successful download that echoes the addon config is flagged"
    );
    let probed = host.probe_addons().await;
    // Let detached manifest tasks finish logging.
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(_guard);

    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    for expected in [
        "addon manifest refresh failed",
        "addon subtitle fetch failed",
        "scraper failed",
        "HTTP 500",
    ] {
        assert!(logs.contains(expected), "missing {expected:?}: {logs}");
    }
    assert_no_addon_secret("logs", &logs);
    assert_no_addon_secret("subtitles", &format!("{found:?}"));
    assert_no_addon_secret("subtitle fetch error", &format!("{failed} {failed:?}"));
    assert_no_addon_secret("probe listing", &serde_json::to_string(&probed).unwrap());
    let kitsu_paths = mock
        .requests()
        .iter()
        .filter(|r| r.url.path().ends_with("/stream/series/kitsu:8671:6.json"))
        .count();
    assert!(kitsu_paths >= 1, "the kitsu pair was used");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A scripted addon whose playback links answer with headers (the shared
/// mock above only has bodies).
#[derive(Clone)]
struct PlaybackMock;

const PLAY_TARGET: &str = "SENTINELtargetPATH9876543210";

impl HttpTransport for PlaybackMock {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let path = req.url.path().to_string();
        Box::pin(async move {
            let head = |status: u16, headers: &[(&str, &str)]| {
                Ok(OutboundResponse {
                    status,
                    headers: headers
                        .iter()
                        .map(|(n, v)| (n.to_string(), v.to_string()))
                        .collect(),
                    body: Vec::new(),
                })
            };
            let elsewhere = format!(
                "https://aio-internal.example.net/api/v1/usenet/stream/{PLAY_TARGET}/f.mkv"
            );
            let leak = format!("https://cdn.example-debrid.com/{ADDON_SECRET}/f.mkv");
            let lan = format!("http://192.168.77.1/{PLAY_TARGET}/f.mkv");
            match path.rsplit('/').next().unwrap_or_default() {
                "tt0133093.json" => {
                    let streams: Vec<_> = ["clip", "usenet", "mismatch", "leak", "lan", "gone"]
                        .iter()
                        .map(|name| {
                            json!({
                                "name": "[RD+] AIO\n2160p",
                                "description": format!("📄 Film.{name}.mkv\n💾 20 GB"),
                                "url": format!("https://aio.example.com/{ADDON_SECRET}/play/{name}"),
                            })
                        })
                        .collect();
                    Ok(OutboundResponse {
                        status: 200,
                        headers: Vec::new(),
                        body: json!({ "streams": streams }).to_string().into_bytes(),
                    })
                }
                "clip" => head(302, &[("location", "/static/download_failed.mp4")]),
                "usenet" => head(
                    206,
                    &[
                        ("content-type", "video/x-matroska"),
                        ("content-range", "bytes 0-0/21474836480"),
                    ],
                ),
                "mismatch" => head(302, &[("location", &elsewhere)]),
                "leak" => head(302, &[("location", &leak)]),
                "lan" => head(302, &[("location", &lan)]),
                "gone" => head(410, &[]),
                _ => head(404, &[]),
            }
        })
    }
}

/// A play that fails logs the addon's id and a fixed reason: never the
/// link, the redirect target, the host it named, or a clip name.
#[tokio::test]
async fn failed_plays_log_the_addon_and_a_fixed_reason_only() {
    let _serial = SERIAL.lock().await;
    let sink = LogSink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let dir = std::env::temp_dir().join(format!("velvet-addon-logs-play-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let secrets = SecretConfig {
        addons: [(
            "aio".to_string(),
            addon(&format!("https://aio.example.com/{ADDON_SECRET}")),
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let host = PluginHost::load_from_dir_with_transport(&dir, secrets, Arc::new(PlaybackMock))
        .await
        .unwrap();
    let ids = ExternalIds {
        imdb: Some("tt0133093".into()),
        ..Default::default()
    };
    let streams = host
        .scrape_all(&ids, MediaKind::Movie, "x", None, None, None)
        .await;
    let mut errors = String::new();
    for name in ["clip", "usenet", "mismatch", "leak", "lan", "gone"] {
        let id = &streams
            .iter()
            .find(|s| s.raw_title.contains(&format!("Film.{name}.mkv")))
            .unwrap_or_else(|| panic!("no stream {name}: {streams:#?}"))
            .id;
        // The stream the addon serves itself resolves, to a relay.
        match host.resolve_playback(id).await {
            Ok(played) => {
                assert_eq!(name, "usenet");
                errors.push_str(&format!("{played:?}\n"));
            }
            Err(err) => errors.push_str(&format!("{err} {err:?}\n")),
        }
    }
    drop(_guard);

    let logs = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    for expected in [
        "addon playback link did not resolve",
        "addon serves this stream itself",
        "this source is missing or incomplete",
        "addon=aio",
    ] {
        assert!(logs.contains(expected), "missing {expected:?}: {logs}");
    }
    for (label, text) in [("logs", &logs), ("errors", &errors)] {
        assert_no_addon_secret(label, text);
        for planted in [
            PLAY_TARGET,
            "aio-internal",
            "example-debrid",
            "192.168.77.1",
            "download_failed",
            "/play/",
        ] {
            assert!(!text.contains(planted), "{label} leaked {planted}: {text}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
