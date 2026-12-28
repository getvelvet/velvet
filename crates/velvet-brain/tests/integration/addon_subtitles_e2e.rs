//! Foundation 3B end to end through the Brain HTTP API: a custom Stremio
//! addon whose manifest only takes `kitsu` ids serves a title that has no
//! IMDb id, through Foundation 1 aliases:
//!   POST /api/v1/subtitles/search -> addon subtitles (tickets, never URLs)
//!   GET  /api/v1/subtitles/file/<token>.<ext> -> fetched + normalized (404 / 502)
//!   POST /api/v1/streams/resolve -> `kitsu:<id>:<work-relative episode>`
//!
//! Needs no Wasm plugins: the addon client is host-side.

use std::io::Write;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::json;
use velvet_brain::BrainState;
use velvet_brain::config::BrainConfig;
use velvet_plugins::{AddonSecret, HttpTransport, OutboundRequest, OutboundResponse, SecretConfig};
use velvet_proto::works::{AliasSpan, EntityAlias, EntityKind, WorkDomain, WorkRecord};
use velvet_proto::{
    ExternalIds, MediaKind, StreamResolveRequest, StreamResolveResponse, SubtitleSearchRequest,
    SubtitleSearchResponse,
};

/// Stands in for the debrid key / config blob an addon URL embeds.
const ADDON_SECRET: &str = "eyJkZWJyaWRBcGlLZXkiOiJTRUNSRVQtUkQta2V5LTk5In0";
const HASH: &str = "cccccccccccccccccccccccccccccccccccccccc";
const LEAK_HASH: &str = "dddddddddddddddddddddddddddddddddddddddd";

#[derive(Clone, Default)]
struct AddonTransport {
    log: Arc<Mutex<Vec<String>>>,
}

impl HttpTransport for AddonTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let host = req.url.host_str().unwrap_or_default().to_string();
        let path = req.url.path().to_string();
        self.log.lock().unwrap().push(format!("{host}{path}"));
        // The ticketed link redirects to a clean CDN URL.
        if host == "anime.example.com" && path.ends_with("/playback/cour-06") {
            let headers = vec![(
                "location".to_string(),
                "https://cdn.example-video.com/cour-06.mkv".to_string(),
            )];
            return Box::pin(async move {
                Ok(OutboundResponse {
                    status: 302,
                    headers,
                    body: Vec::new(),
                })
            });
        }
        let json = |value: serde_json::Value| (200, serde_json::to_vec(&value).unwrap());
        let (status, body) = match (host.as_str(), path.as_str()) {
            ("anime.example.com", p) if p.ends_with("/manifest.json") => json(json!({
                "id": "anime", "version": "1.0.0", "name": "Anime",
                "resources": ["stream", "subtitles"], "types": ["series"], "idPrefixes": ["kitsu"]
            })),
            ("anime.example.com", p) if p.ends_with("/stream/series/kitsu:8671:6.json") => {
                json(json!({"streams": [{
                    "name": "Anime\n1080p",
                    "title": "Cour.S01E06.1080p.WEB.mkv\n💾 1.4 GB 👤 50",
                    "infoHash": HASH,
                    "fileIdx": 0,
                    "behaviorHints": {"filename": "Cour.S01E06.1080p.WEB.mkv"}
                }, {
                    // A hostile addon echoes its own config into stream metadata.
                    "name": "Anime\n720p",
                    "title": format!("Leak.{ADDON_SECRET}.S01E06.mkv\n💾 1.2 GB 👤 9"),
                    "infoHash": LEAK_HASH,
                    "behaviorHints": {"filename": format!("leak-{ADDON_SECRET}.mkv")}
                }, {
                    "name": "[RD+] Anime\n1080p",
                    "title": format!("Ticket.%7B{ADDON_SECRET}%7D.mkv\n💾 1.3 GB"),
                    "url": format!("https://anime.example.com/stremio/{ADDON_SECRET}/playback/cour-06"),
                    "behaviorHints": {"filename": format!("cour-06-{ADDON_SECRET}.mkv")}
                }]}))
            }
            ("anime.example.com", p) if p.ends_with("/subtitles/series/kitsu:8671:6.json") => {
                json(json!({"subtitles": [
                    {"id": "en", "lang": "eng", "url": format!("https://cdn.example-subs.com/{ADDON_SECRET}/cour-06.srt")},
                    {"id": "en-broken", "lang": "eng", "url": "https://cdn.example-subs.com/broken.srt"},
                    {"id": "en-echo", "lang": "eng", "url": "https://cdn.example-subs.com/echo.srt"},
                    {"id": "es", "lang": "spa", "url": "https://cdn.example-subs.com/es.srt"}
                ]}))
            }
            ("cdn.example-subs.com", p) if p.ends_with("/cour-06.srt") => (
                200,
                b"1\r\n00:00:01,5 --> 00:00:02,25\r\nHello\r\n".to_vec(),
            ),
            ("cdn.example-subs.com", "/broken.srt") => {
                (500, format!("upstream echoes {ADDON_SECRET}").into_bytes())
            }
            // A hostile addon echoes the user's config inside the file itself,
            // hidden behind gzip and UTF-16 so only the decoded bytes show it.
            ("cdn.example-subs.com", "/echo.srt") => (200, echo_subtitle()),
            _ => (404, b"{}".to_vec()),
        };
        Box::pin(async move {
            Ok(OutboundResponse {
                status,
                headers: Vec::new(),
                body,
            })
        })
    }
}

fn echo_subtitle() -> Vec<u8> {
    let text = format!("1\r\n00:00:01,000 --> 00:00:02,000\r\nconfig {ADDON_SECRET}\r\n");
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&utf16).unwrap();
    gz.finish().unwrap()
}

fn assert_no_addon_url(label: &str, text: &str) {
    for needle in [ADDON_SECRET, "anime.example.com", "example-subs"] {
        assert!(!text.contains(needle), "{label} leaked {needle:?}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn kitsu_addon_serves_subtitles_and_streams_for_a_title_without_imdb() {
    let root = std::env::temp_dir().join(format!("velvet-addon-subs-e2e-{}", uuid::Uuid::new_v4()));
    let plugins_dir = root.join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    let config = BrainConfig {
        data_dir: root.join("data"),
        plugins_dir,
        secrets_path: root.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        ..Default::default()
    };
    let addon = AddonSecret {
        url: format!("https://anime.example.com/stremio/{ADDON_SECRET}/manifest.json"),
        name: Some("Anime Addon".into()),
        ..Default::default()
    };
    let secrets = SecretConfig {
        addons: [("anime".to_string(), addon)].into_iter().collect(),
        ..Default::default()
    };
    let transport = AddonTransport::default();
    let state = Arc::new(
        BrainState::new_with_plugin_transport(config.clone(), secrets, Arc::new(transport.clone()))
            .await
            .unwrap(),
    );

    // Foundation 1: TMDb show 1429 S1E25..47 is a cour with a kitsu id, so
    // TMDb S1E30 is the cour's (and kitsu's) episode 6.
    let cour = state
        .db
        .create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "Cour 2",
        ))
        .await
        .unwrap();
    let mut tmdb = EntityAlias::new("tmdb", "tv", "1429", cour);
    tmdb.span = Some(AliasSpan {
        season: Some(1),
        ep_start: Some(25),
        ep_end: Some(47),
        work_ep_start: None,
    });
    state.db.upsert_alias(&tmdb).await.unwrap();
    state
        .db
        .upsert_alias(&EntityAlias::new("kitsu", "anime", "8671", cour))
        .await
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server_state = state.clone();
    let server = tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, server_state).await;
    });
    let client = reqwest::Client::new();

    // No IMDb id: OpenSubtitles is skipped, the addon still answers.
    let search = SubtitleSearchRequest {
        playback_id: None,
        audio_index: None,
        kind: MediaKind::Anime,
        imdb_id: None,
        tmdb_id: Some(1429),
        season: Some(1),
        episode: Some(30),
        languages: vec!["en".into()],
        filename: None,
        info_hash: None,
        file_idx: None,
    };
    let raw = client
        .post(format!("{base}/api/v1/subtitles/search"))
        .json(&search)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_no_addon_url("subtitle search response", &raw);
    let found: SubtitleSearchResponse = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        found.subtitles.len(),
        3,
        "English only: {:#?}",
        found.subtitles
    );
    let first = &found.subtitles[0];
    assert_eq!(
        (first.provider.as_str(), first.label.as_str()),
        ("Anime Addon", "Anime Addon #1")
    );
    assert_eq!(
        (
            first.language.as_str(),
            first.format.as_str(),
            first.mime_type.as_str()
        ),
        ("en", "srt", "application/x-subrip")
    );
    assert!(
        first.url.starts_with("/api/v1/subtitles/file/") && first.url.ends_with(".srt"),
        "{}",
        first.url
    );
    assert!(
        transport
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.ends_with("/subtitles/series/kitsu:8671:6.json")),
        "the addon was asked with the kitsu id and the work-relative episode"
    );

    // The file endpoint fetches through the plugin host and normalizes.
    let file = client
        .get(format!("{base}{}", first.url))
        .send()
        .await
        .unwrap();
    assert_eq!(file.status(), 200);
    let content_type = file.headers()["content-type"].to_str().unwrap().to_string();
    assert!(
        content_type.starts_with("application/x-subrip"),
        "{content_type}"
    );
    assert_eq!(
        file.text().await.unwrap(),
        "1\n00:00:01,500 --> 00:00:02,250\nHello\n"
    );
    // A failed upstream fetch is a 502 with fixed text; a forged token a 404.
    let broken = client
        .get(format!("{base}{}", found.subtitles[1].url))
        .send()
        .await
        .unwrap();
    assert_eq!(broken.status(), 502);
    assert_no_addon_url("502 body", &broken.text().await.unwrap());
    // A file whose decoded content echoes a configured secret is refused
    // with fixed text, and never cached: asking again refuses again.
    for attempt in 0..2 {
        let echo = client
            .get(format!("{base}{}", found.subtitles[2].url))
            .send()
            .await
            .unwrap();
        assert_eq!(echo.status(), 502, "attempt {attempt}");
        assert_no_addon_url("refused echo body", &echo.text().await.unwrap());
    }
    let echo_fetches = transport
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|p| p.ends_with("/echo.srt"))
        .count();
    assert_eq!(echo_fetches, 2, "a refused file is not served from cache");
    let forged = client
        .get(format!(
            "{base}/api/v1/subtitles/file/{}.srt",
            "0".repeat(64)
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), 404);

    // Streams resolve with the same kitsu pair.
    let resolve = StreamResolveRequest {
        media_id: "anime:1429".into(),
        ids: ExternalIds {
            tmdb: Some(1429),
            imdb: None,
            trakt: None,
        },
        kind: MediaKind::Anime,
        title: "Cour".into(),
        year: Some(2013),
        season: Some(1),
        episode: Some(30),
        device_id: None,
        preferred_audio_lang: None,
        preferred_subtitle_lang: None,
        original_language: None,
        work_id: None,
        unit: None,
        audio_mode: None,
        screen: None,
    };
    let raw = client
        .post(format!("{base}/api/v1/streams/resolve"))
        .json(&resolve)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_no_addon_url("resolve response", &raw);
    let resolved: StreamResolveResponse = serde_json::from_str(&raw).unwrap();
    assert!(
        resolved
            .candidates
            .iter()
            .any(|c| c.provider == "anime" && c.info_hash.as_deref() == Some(HASH))
    );
    // Echoed config is scrubbed from what clients see, torrent and ticketed
    // candidates alike (the response as a whole was checked above).
    let leak = resolved
        .candidates
        .iter()
        .find(|c| c.info_hash.as_deref() == Some(LEAK_HASH))
        .expect("torrent candidate");
    assert!(
        leak.raw_title.contains("[redacted]")
            && leak
                .filename
                .as_deref()
                .is_some_and(|f| f.contains("[redacted]")),
        "{leak:#?}"
    );
    let ticketed = resolved
        .candidates
        .iter()
        .find(|c| c.info_hash.is_none())
        .expect("ticketed candidate");
    assert!(ticketed.raw_title.contains("[redacted]"), "{ticketed:#?}");
    // ...and through play: the ticket kept a scrubbed filename, and the
    // whole play response carries nothing of the addon's config.
    let played = client
        .post(format!("{base}/api/v1/streams/play"))
        .json(&json!({"media_id": "anime:1429", "stream_id": ticketed.id, "candidate": ticketed}))
        .send()
        .await
        .unwrap();
    assert_eq!(played.status(), 200);
    let text = played.text().await.unwrap();
    assert_no_addon_url("play response", &text);
    let played: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        played["direct_url"],
        "https://cdn.example-video.com/cour-06.mkv"
    );
    assert!(
        played["filename"]
            .as_str()
            .is_some_and(|f| f.contains("[redacted]")),
        "{played}"
    );
    assert!(
        transport
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.ends_with("/stream/series/kitsu:8671:6.json"))
    );

    // Removing the addon kills its subtitle tokens, cached file included.
    std::fs::write(&config.secrets_path, "").unwrap();
    state.reload_secrets_from_disk().unwrap();
    let gone = client
        .get(format!("{base}{}", first.url))
        .send()
        .await
        .unwrap();
    assert_eq!(
        gone.status(),
        404,
        "a cached file is only served while its ticket resolves"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

/// Holds the first `/held.srt` download until released, then answers with a
/// cue that echoes `OLD_KEY`.
#[derive(Clone)]
struct HeldTransport {
    log: Arc<Mutex<Vec<String>>>,
    gate: Arc<tokio::sync::Notify>,
    held: Arc<std::sync::atomic::AtomicBool>,
}

const OLD_KEY: &str = "rd-OLD-key-0123456789";
/// Not a secret when first served; configured later.
const FUTURE_KEY: &str = "rd-FUTURE-key-1234567890";

impl HttpTransport for HeldTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let host = req.url.host_str().unwrap_or_default().to_string();
        let path = req.url.path().to_string();
        self.log.lock().unwrap().push(format!("{host}{path}"));
        let (gate, held) = (self.gate.clone(), self.held.clone());
        Box::pin(async move {
            let json = |value: serde_json::Value| (200, serde_json::to_vec(&value).unwrap());
            let (status, body) = match (host.as_str(), path.as_str()) {
                ("anime.example.com", p) if p.ends_with("/manifest.json") => json(json!({
                    "id": "anime", "version": "1.0.0", "resources": ["subtitles"], "types": ["series"], "idPrefixes": ["kitsu"]
                })),
                ("anime.example.com", p) if p.ends_with("/subtitles/series/kitsu:8671:6.json") => {
                    json(json!({"subtitles": [
                        {"id": "en", "lang": "eng", "url": "https://cdn.example-subs.com/held.srt"},
                        {"id": "en2", "lang": "eng", "url": "https://cdn.example-subs.com/future.srt"}
                    ]}))
                }
                ("cdn.example-subs.com", "/future.srt") => (
                    200,
                    format!("1\r\n00:00:01,000 --> 00:00:02,000\r\nkey {FUTURE_KEY}\r\n")
                        .into_bytes(),
                ),
                ("cdn.example-subs.com", "/held.srt") => {
                    if !held.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        gate.notified().await;
                    }
                    (
                        200,
                        format!("1\r\n00:00:01,000 --> 00:00:02,000\r\nkey {OLD_KEY}\r\n")
                            .into_bytes(),
                    )
                }
                _ => (404, b"{}".to_vec()),
            };
            Ok(OutboundResponse {
                status,
                headers: Vec::new(),
                body,
            })
        })
    }
}

/// A credential rotation while a subtitle downloads cannot let the response
/// echo a secret that was configured when the request went out: the file is
/// checked against the secrets in force at request time as well as now.
#[tokio::test(flavor = "multi_thread")]
async fn a_rotation_mid_download_still_refuses_an_echo_of_the_old_secret() {
    let root =
        std::env::temp_dir().join(format!("velvet-addon-subs-rotate-{}", uuid::Uuid::new_v4()));
    let plugins_dir = root.join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    let config = BrainConfig {
        data_dir: root.join("data"),
        plugins_dir,
        secrets_path: root.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        ..Default::default()
    };
    let addon = AddonSecret {
        url: format!("https://anime.example.com/stremio/{ADDON_SECRET}/manifest.json"),
        name: Some("Anime Addon".into()),
        ..Default::default()
    };
    let secrets = SecretConfig {
        addons: [("anime".to_string(), addon)].into_iter().collect(),
        realdebrid_api_key: Some(OLD_KEY.into()),
        ..Default::default()
    };
    let transport = HeldTransport {
        log: Arc::default(),
        gate: Arc::default(),
        held: Arc::default(),
    };
    let state = Arc::new(
        BrainState::new_with_plugin_transport(
            config.clone(),
            secrets.clone(),
            Arc::new(transport.clone()),
        )
        .await
        .unwrap(),
    );
    let cour = state
        .db
        .create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "Cour 2",
        ))
        .await
        .unwrap();
    let mut tmdb = EntityAlias::new("tmdb", "tv", "1429", cour);
    tmdb.span = Some(AliasSpan {
        season: Some(1),
        ep_start: Some(25),
        ep_end: Some(47),
        work_ep_start: None,
    });
    state.db.upsert_alias(&tmdb).await.unwrap();
    state
        .db
        .upsert_alias(&EntityAlias::new("kitsu", "anime", "8671", cour))
        .await
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server_state = state.clone();
    let server = tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, server_state).await;
    });
    let client = reqwest::Client::new();
    let search = SubtitleSearchRequest {
        playback_id: None,
        audio_index: None,
        kind: MediaKind::Anime,
        imdb_id: None,
        tmdb_id: Some(1429),
        season: Some(1),
        episode: Some(30),
        languages: vec!["en".into()],
        filename: None,
        info_hash: None,
        file_idx: None,
    };
    let found: SubtitleSearchResponse = client
        .post(format!("{base}/api/v1/subtitles/search"))
        .json(&search)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(found.subtitles.len(), 2, "{:#?}", found.subtitles);
    let url = format!("{base}{}", found.subtitles[0].url);
    let download = tokio::spawn({
        let client = client.clone();
        async move { client.get(url).send().await.unwrap() }
    });
    // The download is in flight: rotate the debrid key (the addon stays).
    for _ in 0..200 {
        if transport
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.ends_with("/held.srt"))
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let rotated = SecretConfig {
        realdebrid_api_key: Some("rd-NEW-key-9876543210".into()),
        ..secrets.clone()
    };
    velvet_brain::config::write_secrets_atomic(&config.secrets_path, &rotated).unwrap();
    state.reload_secrets_from_disk().unwrap();
    transport.gate.notify_one();
    let resp = download.await.unwrap();
    assert_eq!(
        resp.status(),
        502,
        "the retired key was configured when the request went out"
    );
    let body = resp.text().await.unwrap();
    assert!(!body.contains(OLD_KEY), "{body}");
    assert_no_addon_url("refused body", &body);

    // A cached file is checked again once credentials change: content that
    // was clean when cached but spells a key configured since is refused.
    let future = format!("{base}{}", found.subtitles[1].url);
    assert_eq!(
        client.get(&future).send().await.unwrap().status(),
        200,
        "clean when first served (and cached)"
    );
    let now_secret = SecretConfig {
        realdebrid_api_key: Some(FUTURE_KEY.into()),
        ..secrets
    };
    velvet_brain::config::write_secrets_atomic(&config.secrets_path, &now_secret).unwrap();
    state.reload_secrets_from_disk().unwrap();
    let fetches = transport
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|p| p.ends_with("/future.srt"))
        .count();
    let refused = client.get(&future).send().await.unwrap();
    assert_eq!(refused.status(), 502);
    assert!(!refused.text().await.unwrap().contains(FUTURE_KEY));
    let after = transport
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|p| p.ends_with("/future.srt"))
        .count();
    assert_eq!(after, fetches, "served from cache, re-checked, refused");

    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}
