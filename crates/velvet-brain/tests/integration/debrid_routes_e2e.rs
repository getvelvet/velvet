use std::{
    net::SocketAddr,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use axum::{Extension, extract::ConnectInfo};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use velvet_brain::{BrainState, config::BrainConfig};
use velvet_plugins::{HttpTransport, OutboundRequest, OutboundResponse, SecretConfig};
use velvet_proto::{EntityKind, WorkDomain, WorkRecord};

use crate::plugin_components;

const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const KEY: &str = "torbox-test-api-key";
const TORBOX_URL: &str = "https://torbox-cdn.example/episode.mkv";
const TORBOX_TOKEN_CDN_BASE: &str = "https://nexus-042.cnam.tb-cdn.io/dld/abc123/Pack/E01.mkv";
const PM_URL: &str = "https://pm-cdn.example/episode.mkv";
const SECOND_FILM_URL: &str = "https://rd-cdn.example/film-2.mkv";
const RD_URL: &str = "https://rd-cdn.example/episode.mkv";

fn synthetic_mkv_bytes(len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    // EBML header magic so container sniffing recognizes Matroska if invoked.
    for (i, b) in [0x1Au8, 0x45, 0xDF, 0xA3].into_iter().enumerate() {
        if i < bytes.len() {
            bytes[i] = b;
        }
    }
    for (i, b) in bytes.iter_mut().enumerate().skip(4) {
        *b = ((i.wrapping_mul(31) ^ 0x5A) & 0xFF) as u8;
    }
    bytes
}

#[derive(Default)]
struct Providers {
    requests: Mutex<Vec<String>>,
    rd_down: AtomicBool,
    account_empty: AtomicBool,
    wrong_hash: AtomicBool,
    uncached: AtomicBool,
    leak: AtomicBool,
    torbox_token_cdn: AtomicBool,
    torbox_evil_token_host: AtomicBool,
    torbox_rd_token: AtomicBool,
    monthly: AtomicBool,
    rate_link: AtomicBool,
    trilogy_pack: AtomicBool,
    pending_row: AtomicBool,
    stale_ref: AtomicBool,
    placeholder_link: AtomicBool,
    cleanup_failures: AtomicUsize,
    hold_create: AtomicBool,
    create_started: Arc<tokio::sync::Notify>,
    complete_create: Arc<tokio::sync::Notify>,
    cleanup_attempted: Arc<tokio::sync::Notify>,
}

impl HttpTransport for Providers {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let path = req.url.path();
        let method = req.method.as_str();
        let query = |name: &str| {
            req.url
                .query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        self.requests.lock().unwrap().push(path.to_string());
        if req.url.host_str() == Some("nexus-042.cnam.tb-cdn.io")
            && path == "/dld/abc123/Pack/E01.mkv"
        {
            let ok_token = query("token").as_deref() == Some(KEY);
            let bytes = synthetic_mkv_bytes(500);
            return Box::pin(async move {
                if !ok_token {
                    return Ok(OutboundResponse {
                        status: 403,
                        headers: vec![],
                        body: b"forbidden".to_vec(),
                    });
                }
                Ok(OutboundResponse {
                    status: 206,
                    headers: vec![
                        ("content-type".into(), "video/x-matroska".into()),
                        ("content-range".into(), "bytes 0-0/500".into()),
                        ("etag".into(), "\"tb-e01-v1\"".into()),
                    ],
                    body: vec![bytes[0]],
                })
            });
        }
        let trilogy = self.trilogy_pack.load(Ordering::Relaxed);
        let torbox_row = || {
            let files = if trilogy {
                json!([{"id":29,"name":"Trilogy/Film I.mkv","size":500},
                       {"id":17,"name":"Trilogy/Film II.mkv","size":400}])
            } else {
                json!([{"id":29,"name":"Pack/E01.mkv","size":500}])
            };
            json!({
                "id": 42, "hash": if self.wrong_hash.load(Ordering::Relaxed) { "b".repeat(40) } else { HASH.to_owned() },
                "download_finished": !self.pending_row.load(Ordering::Relaxed), "files": files,
            })
        };
        let torbox = |data| (200, json!({"success": true, "data": data}));
        let (status, body) = match (method, path) {
            ("POST", "/api/transfer/directdl") => (
                200,
                json!({"status":"success","content":[
                    {"path":"Other/E01.mkv","size":500,"link":"https://pm-cdn.example/other"},
                    {"path":"Pack/E01.mkv","size":500,"link":PM_URL}
                ]}),
            ),
            ("GET", "/rest/1.0/user") if self.rd_down.load(Ordering::Relaxed) => {
                (503, json!({ "error": "upstream outage" }))
            }
            ("GET", "/rest/1.0/user") => (200, json!({})),
            ("POST", "/rest/1.0/torrents/addMagnet") => (201, json!({"id":"ABC"})),
            ("GET", "/rest/1.0/torrents/info/ABC") if trilogy => (
                200,
                json!({
                    "hash": HASH, "status": "downloaded",
                    "files": [{"id":1,"path":"/Trilogy/Film I.mkv","bytes":500,"selected":0},
                              {"id":2,"path":"/Trilogy/Film II.mkv","bytes":400,"selected":1}],
                    "links": ["https://real-debrid.example/selected-file"]
                }),
            ),
            ("GET", "/rest/1.0/torrents/info/ABC") => (
                200,
                json!({
                    "hash": HASH, "status": "downloaded", "files": [{"id":7,"path":"/Pack/E01.mkv","bytes":500,"selected":1}],
                    "links": ["https://real-debrid.example/selected-file"]
                }),
            ),
            ("POST", "/rest/1.0/torrents/selectFiles/ABC") => {
                let expected = if trilogy { b"files=2" } else { b"files=7" };
                assert_eq!(req.body.as_deref(), Some(expected.as_slice()));
                (204, Value::Null)
            }
            ("POST", "/rest/1.0/unrestrict/link") if trilogy => (
                200,
                json!({"download": SECOND_FILM_URL, "filename": "Film II.mkv", "filesize": 400}),
            ),
            ("POST", "/rest/1.0/unrestrict/link") => (
                200,
                json!({
                    "download": RD_URL, "filename":"E01.mkv", "filesize": 500
                }),
            ),
            ("DELETE", "/rest/1.0/torrents/delete/ABC") => (204, Value::Null),
            ("GET", "/v1/api/torrents/checkcached") => {
                assert_eq!(query("format").as_deref(), Some("object"));
                if let Some(files) = query("list_files") {
                    assert_eq!(files, "true");
                }
                torbox(json!({ HASH: {"files": [{"name":"Pack/E01.mkv","size":500}]} }))
            }
            ("GET", "/v1/api/torrents/mylist") => {
                assert!(
                    req.headers
                        .iter()
                        .any(|(name, value)| name == "authorization"
                            && value == &format!("Bearer {KEY}"))
                );
                if query("id").is_some() {
                    assert_eq!(query("id").as_deref(), Some("42"));
                    assert_eq!(query("bypass_cache").as_deref(), Some("true"));
                    if self.stale_ref.swap(false, Ordering::Relaxed) {
                        torbox(Value::Null)
                    } else {
                        torbox(torbox_row())
                    }
                } else if self.account_empty.load(Ordering::Relaxed) {
                    torbox(json!([]))
                } else {
                    torbox(json!([torbox_row()]))
                }
            }
            ("POST", "/v1/api/torrents/createtorrent") => {
                let body = std::str::from_utf8(req.body.as_deref().unwrap()).unwrap();
                assert!(body.contains("name=\"add_only_if_cached\"\r\n\r\ntrue\r\n"));
                assert!(body.contains(&format!("magnet:?xt=urn:btih:{HASH}")));
                assert!(
                    req.headers.iter().any(|(k, v)| k == "content-type"
                        && v.starts_with("multipart/form-data; boundary="))
                );
                if self.monthly.load(Ordering::Relaxed) {
                    (403, json!({"success":false,"error":"MONTHLY_LIMIT"}))
                } else if self.uncached.load(Ordering::Relaxed) {
                    (404, json!({"success":false,"error":"DOWNLOAD_NOT_CACHED"}))
                } else {
                    torbox(json!({"torrent_id": 42, "hash": HASH}))
                }
            }
            ("GET", "/v1/api/torrents/requestdl") => {
                for (name, value) in [
                    ("torrent_id", "42"),
                    ("file_id", "29"),
                    ("redirect", "false"),
                    ("zip_link", "false"),
                    ("token", KEY),
                ] {
                    assert_eq!(query(name).as_deref(), Some(value));
                }
                if self.leak.load(Ordering::Relaxed) {
                    torbox(json!(format!("{TORBOX_URL}?echo=%74{}", &KEY[1..])))
                } else if self.torbox_evil_token_host.load(Ordering::Relaxed) {
                    torbox(json!(format!(
                        "https://evil.example/Pack/E01.mkv?token={KEY}"
                    )))
                } else if self.torbox_rd_token.load(Ordering::Relaxed) {
                    torbox(json!(format!(
                        "{TORBOX_TOKEN_CDN_BASE}?token=realdebrid-test-key"
                    )))
                } else if self.torbox_token_cdn.load(Ordering::Relaxed) {
                    torbox(json!(format!("{TORBOX_TOKEN_CDN_BASE}?token={KEY}")))
                } else if self.placeholder_link.load(Ordering::Relaxed) {
                    torbox(json!(
                        "https://torbox-cdn.example/pack/TORRENT_NOT_DOWNLOADED.MP4?other=1"
                    ))
                } else if self.rate_link.load(Ordering::Relaxed) {
                    (429, json!({"success":false,"error":"COOLDOWN_LIMIT"}))
                } else {
                    torbox(json!(TORBOX_URL))
                }
            }
            ("POST", "/v1/api/torrents/controltorrent") => {
                assert!(
                    req.headers
                        .iter()
                        .any(|(k, v)| k == "authorization" && v == &format!("Bearer {KEY}"))
                );
                assert_eq!(
                    serde_json::from_slice::<Value>(req.body.as_deref().unwrap()).unwrap(),
                    json!({"operation":"delete","torrent_id":42})
                );
                self.cleanup_attempted.notify_one();
                if self
                    .cleanup_failures
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |remaining| {
                        remaining.checked_sub(1)
                    })
                    .is_ok()
                {
                    (503, json!({"success": false}))
                } else {
                    torbox(Value::Null)
                }
            }
            // The hostile Real-Debrid fixture may probe its noncredentialed test host.
            ("GET", "/etag") => (200, json!({})),
            _ => panic!("unexpected provider request: {method} {path}"),
        };
        let create = (path == "/v1/api/torrents/createtorrent"
            && self.hold_create.load(Ordering::Relaxed))
        .then(|| (self.create_started.clone(), self.complete_create.clone()));
        Box::pin(async move {
            if let Some((started, complete)) = create {
                started.notify_one();
                complete.notified().await;
            }
            Ok(OutboundResponse {
                status,
                headers: vec![],
                body: serde_json::to_vec(&body).unwrap(),
            })
        })
    }

    fn open_stream(
        &self,
        req: velvet_plugins::StreamRequest,
    ) -> BoxFuture<'static, Result<velvet_plugins::StreamResponse, velvet_plugins::StreamError>>
    {
        let url = req.url.clone();
        let range = req
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("range"))
            .map(|(_, v)| v.clone());
        Box::pin(async move {
            if url.host_str() != Some("nexus-042.cnam.tb-cdn.io")
                || url.path() != "/dld/abc123/Pack/E01.mkv"
            {
                return Err(velvet_plugins::StreamError::Blocked);
            }
            let ok_token = url.query_pairs().any(|(k, v)| k == "token" && v == KEY);
            if !ok_token {
                return Ok(velvet_plugins::StreamResponse {
                    status: 403,
                    headers: vec![],
                    body: velvet_plugins::ByteStream::empty(),
                    peer: None,
                });
            }
            let all = synthetic_mkv_bytes(500);
            let (first, last) = range
                .as_deref()
                .and_then(|r| r.strip_prefix("bytes="))
                .and_then(|s| s.split_once('-'))
                .map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()))
                .unwrap_or((0, all.len() - 1));
            let slice = all[first..=last].to_vec();
            Ok(velvet_plugins::StreamResponse {
                status: 206,
                headers: vec![
                    ("content-type".into(), "video/x-matroska".into()),
                    (
                        "content-range".into(),
                        format!("bytes {first}-{last}/{}", all.len()),
                    ),
                    ("content-length".into(), slice.len().to_string()),
                    ("etag".into(), "\"tb-e01-v1\"".into()),
                ],
                body: velvet_plugins::ByteStream::new(futures::stream::iter(vec![
                    Ok(slice.into()),
                ])),
                peer: None,
            })
        })
    }
}

impl Providers {
    fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

async fn brain(
    dir: &Path,
    providers: &Arc<Providers>,
    components: &[(&str, &str)],
) -> Option<Arc<BrainState>> {
    let plugins_dir = dir.join("plugins");
    std::fs::create_dir(&plugins_dir).unwrap();
    for (group, plugin) in components {
        let file = plugin_components::component(group, plugin)?;
        std::fs::copy(file, plugins_dir.join(format!("{plugin}.component.wasm"))).unwrap();
    }
    let secrets = SecretConfig {
        realdebrid_api_key: components
            .iter()
            .any(|(_, plugin)| plugin.starts_with("realdebrid") || *plugin == "debrid-v2-probe")
            .then_some("realdebrid-test-key".into()),
        premiumize_api_key: components
            .iter()
            .any(|(_, plugin)| *plugin == "premiumize")
            .then_some("premiumize-test-key".into()),
        extra_slots: components
            .iter()
            .filter(|(_, plugin)| matches!(*plugin, "torbox" | "debrid-v2-fixture"))
            .map(|_| ("torbox".into(), KEY.into()))
            .collect(),
        ..Default::default()
    };
    let config = BrainConfig {
        data_dir: dir.join("data"),
        plugins_dir,
        ..Default::default()
    };
    Some(Arc::new(
        BrainState::new_with_plugin_transport(config, secrets, providers.clone())
            .await
            .unwrap(),
    ))
}

async fn serve(state: Arc<BrainState>) -> (String, tokio::task::JoinHandle<()>) {
    let app = velvet_brain::http::create_router(state).layer(Extension(ConnectInfo(
        "192.168.0.50:10442".parse::<SocketAddr>().unwrap(),
    )));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    (
        base,
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
    )
}

#[tokio::test]
async fn auto_play_fails_over_from_rd_503_and_remote_play_respects_an_active_lan_stream() {
    auto_play_fails_over_from_rd_503_and_remote_play_respects_an_active_lan_stream_with((
        "pack", "torbox",
    ))
    .await;
}

#[tokio::test]
async fn fixture_auto_play_fails_over_and_respects_route_classes() {
    auto_play_fails_over_from_rd_503_and_remote_play_respects_an_active_lan_stream_with((
        "dist-test",
        "debrid-v2-fixture",
    ))
    .await;
}

async fn assert_route_conflict(response: reqwest::Response, message: &str) {
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    assert_eq!(status, 502, "{body}");
    assert_eq!(body["code"], "UPSTREAM_ERROR");
    assert_eq!(body["error"], message);
}

async fn auto_play_fails_over_from_rd_503_and_remote_play_respects_an_active_lan_stream_with(
    multi_ip: (&str, &str),
) {
    let dir = tempfile::tempdir().unwrap();
    let providers = Arc::new(Providers::default());
    providers.rd_down.store(true, Ordering::Relaxed);
    let Some(state) = brain(
        dir.path(),
        &providers,
        &[("dist-test", "debrid-v2-probe"), multi_ip],
    )
    .await
    else {
        return;
    };
    state
        .db
        .register_device(&velvet_proto::DeviceProfile::fire_tv_aftdct31("tv"))
        .await
        .unwrap();
    let (base, task) = serve(state.clone()).await;
    let client = reqwest::Client::new();
    let candidate = json!({
        "id":"candidate","provider":"fixture","debrid_provider":"realdebrid","raw_title":"A test", "info_hash":HASH,
        "size_bytes":500,"seeders":1,"cached":true,"parsed":velvet_proto::ParsedRelease::default(),
        "score":100,"optical_badge":"unknown",
    });
    let auto = json!({"candidate": candidate, "media_id": "movie:100"});
    let explicit = json!({"debrid_id":"realdebrid", "info_hash":HASH, "media_id":"movie:100", "device_id":"tv"});
    let play = |body: &Value| {
        client
            .post(format!("{base}/api/v1/streams/play"))
            .json(body)
    };

    assert_eq!(play(&explicit).send().await.unwrap().status(), 502);
    assert_eq!(providers.take_requests(), ["/rest/1.0/user"]);

    let response: Value = play(&auto)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["direct_url"], TORBOX_URL);
    assert_eq!(
        providers.take_requests(),
        [
            "/rest/1.0/user",
            "/v1/api/torrents/mylist",
            "/v1/api/torrents/requestdl"
        ]
    );

    let response: Value = play(&auto)
        .header("x-forwarded-for", "203.0.113.5")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["direct_url"], TORBOX_URL);
    assert_eq!(
        providers.take_requests(),
        ["/v1/api/torrents/mylist", "/v1/api/torrents/requestdl"]
    );

    providers.rd_down.store(false, Ordering::Relaxed);
    assert!(play(&explicit).send().await.unwrap().status().is_success());
    assert!(!providers.take_requests().is_empty());
    let blocked = play(&explicit)
        .header("x-forwarded-for", "203.0.113.5")
        .send()
        .await
        .unwrap();
    assert_route_conflict(blocked, "a stream is playing at home").await;
    assert!(providers.take_requests().is_empty());
    let now = chrono::Utc::now();
    state
        .db
        .upsert_debrid_cache_states(&[velvet_db::CacheStateRow {
            provider_id: "torbox".into(),
            info_hash: HASH.into(),
            state: velvet_db::CacheState::Unavailable,
            observed_at: now,
            expires_at: now + chrono::Duration::minutes(10),
        }])
        .await
        .unwrap();
    let miss = play(&auto)
        .header("x-forwarded-for", "203.0.113.5")
        .send()
        .await
        .unwrap();
    assert_route_conflict(miss, "a stream is playing at home").await;
    assert!(
        providers.take_requests().is_empty(),
        "fresh misses also bypass memoized links"
    );

    let progress = client
        .post(format!("{base}/api/v1/progress"))
        .json(&json!({
            "media_id":"movie:100","kind":"movie","title":"A test",
            "position_secs":50,"duration_secs":100,"percent":50,"watched":false,
            "last_played":now,"playback_stopped":true,
        }))
        .send()
        .await
        .unwrap();
    assert!(progress.status().is_success());
    let remote = || play(&explicit).header("x-forwarded-for", "203.0.113.5");
    let remote_play: Value = remote()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    providers.take_requests();
    assert_route_conflict(
        play(&explicit).send().await.unwrap(),
        "a stream is playing away from home",
    )
    .await;
    assert!(providers.take_requests().is_empty());

    let release = client
        .post(format!("{base}/api/v1/streams/release"))
        .json(&json!({"lease_id": remote_play["lease_id"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(release.status(), 204);
    let saved = state
        .db
        .watch_progress("movie:100", None, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.position_secs, 50.0);

    let lan_play: Value = play(&explicit)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let outcome = client
        .post(format!("{base}/api/v1/playback/outcome"))
        .json(&json!({"playback_id": lan_play["playback_id"], "result":"decoder_error"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(outcome["recorded"], true);
    assert!(remote().send().await.unwrap().status().is_success());
    task.abort();
}

#[tokio::test]
async fn indexed_two_video_trilogy_fails_over_to_the_provider_that_can_read_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let providers = Arc::new(Providers::default());
    providers.trilogy_pack.store(true, Ordering::Relaxed);
    let Some(state) = brain(
        dir.path(),
        &providers,
        &[("pack", "torbox"), ("pack", "realdebrid")],
    )
    .await
    else {
        return;
    };
    let (base, task) = serve(state).await;
    let response: Value = reqwest::Client::new()
        .post(format!("{base}/api/v1/streams/play"))
        .header("x-forwarded-for", "203.0.113.5")
        .json(&json!({"info_hash": HASH, "file_idx": 1, "media_id": "movie:100"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["direct_url"], SECOND_FILM_URL);
    assert_eq!(response["filename"], "Film II.mkv");
    let paths = providers.take_requests();
    assert_eq!(paths.first().unwrap(), "/v1/api/torrents/mylist");
    assert!(!paths.iter().any(|path| path.ends_with("/requestdl")));
    assert!(paths.iter().any(|path| path.ends_with("/unrestrict/link")));
    task.abort();
}

#[tokio::test]
async fn a_cancelled_torbox_create_cleans_the_record_returned_after_cancellation() {
    a_cancelled_torbox_create_cleans_the_record_returned_after_cancellation_with((
        "pack", "torbox",
    ))
    .await;
}

#[tokio::test]
async fn fixture_cancelled_create_settles_before_the_next_resolve() {
    a_cancelled_torbox_create_cleans_the_record_returned_after_cancellation_with((
        "dist-test",
        "debrid-v2-fixture",
    ))
    .await;
}

async fn a_cancelled_torbox_create_cleans_the_record_returned_after_cancellation_with(
    multi_ip: (&str, &str),
) {
    let dir = tempfile::tempdir().unwrap();
    let providers = Arc::new(Providers::default());
    providers.account_empty.store(true, Ordering::Relaxed);
    providers.hold_create.store(true, Ordering::Relaxed);
    let Some(state) = brain(dir.path(), &providers, &[multi_ip]).await else {
        return;
    };
    let state_after_cancel = state.clone();
    let resolve = tokio::spawn(async move {
        state
            .plugins
            .resolve_debrid_on("torbox", HASH, &velvet_plugins::FileSelector::Best(None))
            .await
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        providers.create_started.notified(),
    )
    .await
    .unwrap();
    resolve.abort();
    assert!(resolve.await.unwrap_err().is_cancelled());
    state_after_cancel
        .plugins
        .reload_components(&dir.path().join("plugins"))
        .await
        .unwrap();
    let mut next = tokio::spawn(async move {
        state_after_cancel
            .plugins
            .resolve_debrid_on("torbox", HASH, &velvet_plugins::FileSelector::Best(None))
            .await
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), &mut next)
            .await
            .is_err()
    );
    assert_eq!(
        *providers.requests.lock().unwrap(),
        ["/v1/api/torrents/mylist", "/v1/api/torrents/createtorrent"]
    );
    providers.account_empty.store(false, Ordering::Relaxed);
    providers.hold_create.store(false, Ordering::Relaxed);
    providers.complete_create.notify_one();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        providers.cleanup_attempted.notified(),
    )
    .await
    .unwrap();
    let next = tokio::time::timeout(std::time::Duration::from_secs(5), next)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.result.unwrap().direct_url().unwrap(), TORBOX_URL);
    assert_eq!(
        &providers.take_requests()[..4],
        [
            "/v1/api/torrents/mylist",
            "/v1/api/torrents/createtorrent",
            "/v1/api/torrents/controltorrent",
            "/v1/api/torrents/mylist",
        ]
    );
}

#[tokio::test]
async fn torbox_retries_cleanup_then_the_host_cleans_any_record_still_tracked() {
    torbox_retries_cleanup_then_the_host_cleans_any_record_still_tracked_with(("pack", "torbox"))
        .await;
}

#[tokio::test]
async fn fixture_host_cleans_the_record_after_guest_retries() {
    torbox_retries_cleanup_then_the_host_cleans_any_record_still_tracked_with((
        "dist-test",
        "debrid-v2-fixture",
    ))
    .await;
}

async fn torbox_retries_cleanup_then_the_host_cleans_any_record_still_tracked_with(
    multi_ip: (&str, &str),
) {
    let dir = tempfile::tempdir().unwrap();
    let providers = Arc::new(Providers::default());
    providers.account_empty.store(true, Ordering::Relaxed);
    providers.placeholder_link.store(true, Ordering::Relaxed);
    providers.cleanup_failures.store(2, Ordering::Relaxed);
    let Some(state) = brain(dir.path(), &providers, &[multi_ip]).await else {
        return;
    };
    let failed = state
        .plugins
        .resolve_debrid_on("torbox", HASH, &velvet_plugins::FileSelector::Best(None))
        .await;
    assert_eq!(
        failed.result.unwrap_err(),
        velvet_plugins::DebridFailure::NotCached
    );
    assert_eq!(failed.meter.op("cleanup"), 2);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let deletes = providers
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|path| path.ends_with("/controltorrent"))
                .count();
            if deletes == 3 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn torbox_creates_cache_only_and_rejects_hash_drift_and_credential_echoes() {
    let dir = tempfile::tempdir().unwrap();
    let providers = Arc::new(Providers::default());
    providers.account_empty.store(true, Ordering::Relaxed);
    let Some(state) = brain(dir.path(), &providers, &[("pack", "torbox")]).await else {
        return;
    };
    let selector = velvet_plugins::FileSelector::Best(None);
    let resolve = || state.plugins.resolve_debrid_on("torbox", HASH, &selector);

    let mut ok = resolve().await;
    ok.retain_created();
    let file = ok.result.unwrap();
    assert_eq!(file.direct_url().unwrap(), TORBOX_URL);
    assert!(file.expires_at_epoch.unwrap() > chrono::Utc::now().timestamp() as u64);
    assert!(!file.account_scoped);
    assert_eq!(ok.meter.requests, 4);
    providers.take_requests();

    providers.wrong_hash.store(true, Ordering::Relaxed);
    let drift = resolve().await;
    assert!(
        drift
            .result
            .unwrap_err()
            .to_string()
            .contains("does not match requested hash")
    );
    assert_eq!(
        providers.take_requests(),
        [
            "/v1/api/torrents/mylist",
            "/v1/api/torrents/createtorrent",
            "/v1/api/torrents/mylist",
            "/v1/api/torrents/controltorrent"
        ]
    );
    providers.wrong_hash.store(false, Ordering::Relaxed);

    providers.leak.store(true, Ordering::Relaxed);
    let leak = resolve().await.result.unwrap_err().to_string();
    assert!(leak.contains("configured credential"));
    assert!(!leak.contains(KEY));
    assert_eq!(
        providers.take_requests().last().unwrap(),
        "/v1/api/torrents/controltorrent"
    );
    providers.leak.store(false, Ordering::Relaxed);

    providers.uncached.store(true, Ordering::Relaxed);
    let miss = resolve().await;
    assert_eq!(
        miss.result.unwrap_err(),
        velvet_plugins::DebridFailure::NotCached
    );
    assert_eq!(
        providers.take_requests(),
        ["/v1/api/torrents/mylist", "/v1/api/torrents/createtorrent"]
    );
    providers.uncached.store(false, Ordering::Relaxed);

    providers.rate_link.store(true, Ordering::Relaxed);
    let cooldown = resolve().await;
    assert!(matches!(
        cooldown.result,
        Err(velvet_plugins::DebridFailure::RateLimited { .. })
    ));
    assert!(cooldown.meter.rate_limited);
    assert_eq!(cooldown.meter.requests, 5);
    assert_eq!(
        providers.take_requests().last().unwrap(),
        "/v1/api/torrents/controltorrent"
    );
    providers.rate_link.store(false, Ordering::Relaxed);

    providers.monthly.store(true, Ordering::Relaxed);
    let limit = resolve().await;
    assert!(matches!(
        limit.result,
        Err(velvet_plugins::DebridFailure::RateLimited { .. })
    ));
    assert!(limit.meter.monthly_limit);
    assert_eq!(limit.meter.requests, 2);
}

#[tokio::test]
async fn core_v2_fixture_retains_typed_cache_inventory_and_account_references() {
    use velvet_plugins::{CacheAnswer, FileSelector};

    let dir = tempfile::tempdir().unwrap();
    let providers = Arc::new(Providers::default());
    let Some(state) = brain(
        dir.path(),
        &providers,
        &[("dist-test", "debrid-v2-fixture")],
    )
    .await
    else {
        return;
    };
    let (inventory, meter) = state.plugins.inspect_debrid("torbox", HASH).await;
    let inventory = inventory.unwrap();
    assert_eq!(inventory.cache, CacheAnswer::Ready);
    assert!(inventory.complete);
    assert_eq!(inventory.files[0].file_path, "Pack/E01.mkv");
    assert_eq!(inventory.files[0].provider_file_id.as_deref(), Some("29"));
    assert_eq!(meter.requests, 1);

    let check = state
        .plugins
        .check_debrid_cache_by_provider(&[HASH.into(), "b".repeat(40)])
        .await;
    assert_eq!(
        check.outcomes[0].1.as_ref().unwrap(),
        &[CacheAnswer::Ready, CacheAnswer::Unavailable]
    );
    let page = state
        .plugins
        .debrid_account_hashes("torbox", None, None)
        .await
        .result
        .unwrap();
    assert_eq!(page.hashes[0].account_ref.as_deref(), Some("42"));

    let selector = FileSelector::Best(None);
    let resolved = state
        .plugins
        .resolve_existing_debrid_on("torbox", HASH, &selector)
        .await
        .result
        .unwrap();
    assert!(resolved.account_scoped);
    assert_eq!(resolved.direct_url().unwrap(), TORBOX_URL);
    assert_eq!(
        providers.take_requests(),
        [
            "/v1/api/torrents/checkcached",
            "/v1/api/torrents/checkcached",
            "/v1/api/torrents/mylist",
            "/v1/api/torrents/mylist",
            "/v1/api/torrents/requestdl",
        ]
    );
}

#[tokio::test]
async fn torbox_readds_a_stale_account_ref_but_never_plays_a_pending_row() {
    let dir = tempfile::tempdir().unwrap();
    let providers = Arc::new(Providers::default());
    let Some(state) = brain(dir.path(), &providers, &[("pack", "torbox")]).await else {
        return;
    };
    assert!(
        state
            .plugins
            .debrid_account_hashes("torbox", None, None)
            .await
            .result
            .is_ok()
    );
    providers.take_requests();
    let selector = velvet_plugins::FileSelector::Best(None);
    providers.stale_ref.store(true, Ordering::Relaxed);
    let mut outcome = state
        .plugins
        .resolve_debrid_on("torbox", HASH, &selector)
        .await;
    outcome.retain_created();
    let result = outcome.result.unwrap();
    assert!(!result.account_scoped);
    assert_eq!(
        providers.take_requests(),
        [
            "/v1/api/torrents/mylist",
            "/v1/api/torrents/createtorrent",
            "/v1/api/torrents/mylist",
            "/v1/api/torrents/requestdl",
        ]
    );

    providers.pending_row.store(true, Ordering::Relaxed);
    let failed = state
        .plugins
        .resolve_debrid_on("torbox", HASH, &selector)
        .await;
    assert_eq!(
        failed.result.unwrap_err(),
        velvet_plugins::DebridFailure::NotCached
    );
    assert_eq!(providers.take_requests(), ["/v1/api/torrents/mylist"]);
}

#[tokio::test]
async fn stock_providers_resolve_pins_by_full_path_and_size() {
    for provider in ["realdebrid", "premiumize", "torbox"] {
        let dir = tempfile::tempdir().unwrap();
        let providers = Arc::new(Providers::default());
        let Some(state) = brain(dir.path(), &providers, &[("pack", provider)]).await else {
            return;
        };
        let work = state
            .db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "A sample cour",
            ))
            .await
            .unwrap();
        let (base, task) = serve(state).await;
        let client = reqwest::Client::new();
        let post = |route: &str, body: Value| {
            client
                .post(format!("{base}/api/v1/pins/{work}/{route}"))
                .json(&body)
                .send()
        };
        let installed: velvet_proto::pins::PinUpsertResponse = post(
            "upsert",
            json!({
                "provider_id":provider,"info_hash":HASH,"numbering_scheme":"cour_relative",
                "files":[{"file_idx":0,"file_path":"Pack/E01.mkv","byte_length":500,
                          "provider_file_id": if provider == "realdebrid" { Some("7") } else { None }}]
            }),
        )
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
        let target = json!({"unit_kind":"episode","unit":1});
        if provider == "torbox" {
            providers.account_empty.store(true, Ordering::Relaxed);
            let cold = post(
                "resolve",
                json!({"intent":"credits_window", "target": target}),
            )
            .await
            .unwrap();
            assert_eq!(cold.status(), 502);
            assert_eq!(
                providers.take_requests(),
                ["/v1/api/torrents/checkcached", "/v1/api/torrents/mylist"]
            );
            providers.account_empty.store(false, Ordering::Relaxed);
        }
        let reply: Value = post(
            "resolve",
            json!({
                "intent":"start","target":target,"expected":installed.inventory.pin.revision,
                "pin_playback_id":"9fcb6f72-679f-49de-8d22-ecc5ca55f86b",
            }),
        )
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(reply["primary"]["provider_id"], provider);
        assert_eq!(
            reply["primary"]["direct_url"],
            match provider {
                "torbox" => TORBOX_URL,
                "premiumize" => PM_URL,
                _ => RD_URL,
            }
        );
        assert_eq!(reply["pin_hit"]["file"]["file_path"], "Pack/E01.mkv");
        if provider == "torbox" {
            assert_eq!(
                providers.take_requests(),
                [
                    "/v1/api/torrents/checkcached",
                    "/v1/api/torrents/mylist",
                    "/v1/api/torrents/requestdl"
                ]
            );
        }
        task.abort();
    }
}

#[tokio::test]
async fn torbox_live_token_cdn_link_is_sealed_relayed_and_never_leaks_to_clients() {
    use velvet_plugins::FileSelector;

    let dir = tempfile::tempdir().unwrap();
    let providers = Arc::new(Providers::default());
    providers.torbox_token_cdn.store(true, Ordering::Relaxed);
    let Some(state) = brain(
        dir.path(),
        &providers,
        &[("dist-test", "debrid-v2-fixture")],
    )
    .await
    else {
        return;
    };

    // 1. Direct plugin host resolve returns a sealed/relayed target, never a raw direct URL.
    let selector = FileSelector::Exact {
        file_idx: None,
        provider_file_id: Some("29".into()),
        file_path: Some("Pack/E01.mkv".into()),
        byte_length: Some(500),
    };
    let resolved = state
        .plugins
        .resolve_debrid_on("torbox", HASH, &selector)
        .await
        .result
        .expect("live TorBox ?token= CDN link should resolve as a protected relay");
    assert!(
        resolved.direct_url().is_none(),
        "credential-bearing TorBox CDN link must never be exposed as direct_url"
    );
    assert!(resolved.relay().is_some());
    let dbg = format!("{resolved:?}");
    assert!(!dbg.contains(KEY) && !dbg.contains("tb-cdn.io"), "{dbg}");

    // 2. End-to-end TV play (`POST /api/v1/streams/play`) returns a Brain media URL,
    //    no `lan_stream_url`, empty headers, and zero credential/CDN exposure.
    let (base, task) = serve(state.clone()).await;
    let client = reqwest::Client::new();
    let play_resp: Value = client
        .post(format!("{base}/api/v1/streams/play"))
        .json(&json!({
            "info_hash": HASH,
            "debrid_id": "torbox",
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let raw_play_json = play_resp.to_string();
    assert!(
        !raw_play_json.contains(KEY) && !raw_play_json.contains("tb-cdn.io"),
        "play JSON must not leak TorBox key or CDN URL: {raw_play_json}"
    );
    assert!(
        play_resp.get("lan_stream_url").is_none(),
        "relayed TorBox playback skips LAN ignition"
    );
    assert_eq!(play_resp["headers"], json!([]));
    let media_url = play_resp["direct_url"].as_str().unwrap();
    assert!(
        media_url.starts_with(&format!("{base}/api/v1/addons/media/")) && media_url.contains("?t="),
        "expected Brain media relay URL, got {media_url}"
    );
    let lease_id = play_resp["lease_id"]
        .as_str()
        .expect("relayed debrid play must return a lease_id")
        .to_owned();

    // 3. HEAD and ranged GET serve exact bytes with sandbox/private headers.
    let head = client.head(media_url).send().await.unwrap();
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers().get("content-length").unwrap(), "500");
    assert_eq!(
        head.headers().get("content-security-policy").unwrap(),
        "sandbox; default-src 'none'"
    );
    let part = client
        .get(media_url)
        .header("range", "bytes=0-99")
        .send()
        .await
        .unwrap();
    assert_eq!(part.status(), 206);
    let expected = synthetic_mkv_bytes(500);
    assert_eq!(part.bytes().await.unwrap().as_ref(), &expected[0..100]);

    let tail = client
        .get(media_url)
        .header("range", "bytes=100-499")
        .send()
        .await
        .unwrap();
    assert_eq!(tail.status(), 206);
    assert_eq!(tail.bytes().await.unwrap().as_ref(), &expected[100..500]);

    // 4. Releasing the lease revokes the media grant immediately.
    let rel = client
        .post(format!("{base}/api/v1/streams/release"))
        .json(&json!({ "lease_id": lease_id }))
        .send()
        .await
        .unwrap();
    assert!(rel.status().is_success());
    let after_release = client.get(media_url).send().await.unwrap();
    assert_eq!(after_release.status(), 404);

    // 5. Print Pin resolve (`start` and staged `credits_window` -> `confirm_pre_resolved`)
    //    never exposes the TorBox API key or tb-cdn.io URL.
    let work = state
        .db
        .create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "TorBox pin test",
        ))
        .await
        .unwrap();
    let installed: velvet_proto::pins::PinUpsertResponse = client
        .post(format!("{base}/api/v1/pins/{work}/upsert"))
        .json(&json!({
            "provider_id": "torbox",
            "info_hash": HASH,
            "numbering_scheme": "cour_relative",
            "files": [{"file_idx": 0, "file_path": "Pack/E01.mkv", "byte_length": 500, "provider_file_id": "29"}],
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let pin_reply: Value = client
        .post(format!("{base}/api/v1/pins/{work}/resolve"))
        .json(&json!({
            "intent": "start",
            "target": {"unit_kind": "episode", "unit": 1},
            "expected": installed.inventory.pin.revision,
            "pin_playback_id": "9fcb6f72-679f-49de-8d22-ecc5ca55f86b",
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let raw_pin_json = pin_reply.to_string();
    assert!(
        !raw_pin_json.contains(KEY) && !raw_pin_json.contains("tb-cdn.io"),
        "pin resolve JSON leaked secret or CDN URL: {raw_pin_json}"
    );
    let pin_media_url = pin_reply["primary"]["direct_url"].as_str().unwrap();
    assert!(pin_media_url.starts_with(&format!("{base}/api/v1/addons/media/")));
    let pin_bytes = client
        .get(pin_media_url)
        .header("range", "bytes=0-31")
        .send()
        .await
        .unwrap();
    assert_eq!(pin_bytes.status(), 206);
    assert_eq!(pin_bytes.bytes().await.unwrap().as_ref(), &expected[0..32]);

    // 6. Rotating credentials immediately retires active TorBox relays.
    state.plugins.update_secrets(SecretConfig {
        extra_slots: [("torbox".into(), "torbox-rotated-new-key".into())]
            .into_iter()
            .collect(),
        ..Default::default()
    });
    let after_rotate = client.get(pin_media_url).send().await.unwrap();
    assert_eq!(after_rotate.status(), 404);

    // Restore key and verify negative security cases stay rejected.
    state.plugins.update_secrets(SecretConfig {
        realdebrid_api_key: Some("realdebrid-test-key".into()),
        extra_slots: [("torbox".into(), KEY.into())].into_iter().collect(),
        ..Default::default()
    });

    providers.torbox_token_cdn.store(false, Ordering::Relaxed);
    providers
        .torbox_evil_token_host
        .store(true, Ordering::Relaxed);
    let evil_err = state
        .plugins
        .resolve_debrid_on("torbox", HASH, &selector)
        .await
        .result
        .unwrap_err()
        .to_string();
    assert!(evil_err.contains("configured credential"), "{evil_err}");
    assert!(!evil_err.contains(KEY));
    providers
        .torbox_evil_token_host
        .store(false, Ordering::Relaxed);

    providers.torbox_rd_token.store(true, Ordering::Relaxed);
    let rd_err = state
        .plugins
        .resolve_debrid_on("torbox", HASH, &selector)
        .await
        .result
        .unwrap_err()
        .to_string();
    assert!(rd_err.contains("configured credential"), "{rd_err}");
    assert!(!rd_err.contains("realdebrid-test-key"));
    providers.torbox_rd_token.store(false, Ordering::Relaxed);

    task.abort();
}

#[tokio::test]
async fn aiostreams_torbox_cdn_redirect_plays_and_streams_through_brain() {
    const TB_KEY: &str = "tb-aio-secret-0123456789abcdef";
    const ADDON_CFG: &str = "SENTINELaioENCconfig0123456789";
    const SIZE: usize = 2 * 1024 * 1024;
    let tb_cdn_url =
        format!("https://nexus-042.cnam.tb-cdn.io/dld/xyz/Movie.2024.mkv?token={TB_KEY}");

    struct FakeAioTorBox {
        tb_cdn_url: String,
    }

    impl HttpTransport for FakeAioTorBox {
        fn send(
            &self,
            req: OutboundRequest,
        ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
            let url = req.url.clone();
            let tb_cdn_url = self.tb_cdn_url.clone();
            Box::pin(async move {
                if url.host_str() == Some("aio.example.com") {
                    if url.path().ends_with("/manifest.json") {
                        return Ok(OutboundResponse {
                            status: 200,
                            headers: vec![("content-type".into(), "application/json".into())],
                            body: br#"{"id":"aio","name":"AIO","resources":["stream"],"types":["movie"]}"#.to_vec(),
                        });
                    }
                    if url.path().ends_with("/stream/movie/tt0133093.json") {
                        return Ok(OutboundResponse {
                            status: 200,
                            headers: vec![("content-type".into(), "application/json".into())],
                            body: json!({
                                "streams": [{
                                    "name": "[TB+] AIO\n2160p",
                                    "description": "📄 Movie.2024.2160p.mkv\n💾 2 MB",
                                    "url": format!("https://aio.example.com/{ADDON_CFG}/api/v1/debrid/playback/1"),
                                }]
                            })
                            .to_string()
                            .into_bytes(),
                        });
                    }
                    if url.path().ends_with("/api/v1/debrid/playback/1") {
                        return Ok(OutboundResponse {
                            status: 302,
                            headers: vec![("location".into(), tb_cdn_url)],
                            body: Vec::new(),
                        });
                    }
                }
                if url.as_str() == tb_cdn_url {
                    let bytes = synthetic_mkv_bytes(64);
                    return Ok(OutboundResponse {
                        status: 206,
                        headers: vec![
                            ("content-type".into(), "video/x-matroska".into()),
                            ("content-range".into(), format!("bytes 0-0/{SIZE}")),
                            ("etag".into(), "\"aio-tb-v1\"".into()),
                        ],
                        body: vec![bytes[0]],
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
            req: velvet_plugins::StreamRequest,
        ) -> BoxFuture<'static, Result<velvet_plugins::StreamResponse, velvet_plugins::StreamError>>
        {
            let expected = self.tb_cdn_url.clone();
            Box::pin(async move {
                if req.url.as_str() != expected {
                    return Err(velvet_plugins::StreamError::Blocked);
                }
                let range = req
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("range"))
                    .map(|(_, v)| v.as_str())
                    .unwrap_or("bytes=0-63");
                let (first, last) = range
                    .strip_prefix("bytes=")
                    .and_then(|s| s.split_once('-'))
                    .map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()))
                    .unwrap();
                let len = last - first + 1;
                let mut chunk = synthetic_mkv_bytes(first + len);
                let slice = chunk.split_off(first);
                Ok(velvet_plugins::StreamResponse {
                    status: 206,
                    headers: vec![
                        ("content-type".into(), "video/x-matroska".into()),
                        (
                            "content-range".into(),
                            format!("bytes {first}-{last}/{SIZE}"),
                        ),
                        ("content-length".into(), slice.len().to_string()),
                        ("etag".into(), "\"aio-tb-v1\"".into()),
                    ],
                    body: velvet_plugins::ByteStream::new(futures::stream::iter(vec![Ok(
                        slice.into()
                    )])),
                    peer: None,
                })
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let plugins_dir = dir.path().join("plugins");
    std::fs::create_dir(&plugins_dir).unwrap();
    // Explicitly NO TorBox entry in secrets.toml (reproducing Issue #82 case 2).
    let secrets = SecretConfig {
        addons: [(
            "aio".into(),
            velvet_plugins::AddonSecret {
                url: format!("https://aio.example.com/{ADDON_CFG}/manifest.json"),
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let cfg = BrainConfig {
        data_dir: dir.path().to_owned(),
        plugins_dir,
        ..Default::default()
    };
    let transport = Arc::new(FakeAioTorBox {
        tb_cdn_url: tb_cdn_url.clone(),
    });
    let state = Arc::new(
        BrainState::new_with_plugin_transport(cfg, secrets, transport)
            .await
            .unwrap(),
    );
    let (base, task) = serve(state.clone()).await;
    let client = reqwest::Client::new();

    // Scrape produces an opaque ticketed stream.
    let resolved: Value = client
        .post(format!("{base}/api/v1/streams/resolve"))
        .json(&json!({
            "media_id": "movie:603",
            "ids": { "tmdb": 603, "imdb": "tt0133093" },
            "kind": "movie",
            "title": "The Matrix",
            "year": 1999,
            "season": null,
            "episode": null,
            "device_id": null,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let stream_id = resolved["candidates"][0]["id"].as_str().unwrap().to_owned();
    assert!(stream_id.starts_with("aio:play:"), "{stream_id}");

    // Play returns a Brain media URL, never leaking TB_KEY or tb-cdn.io.
    let play: Value = client
        .post(format!("{base}/api/v1/streams/play"))
        .json(&json!({ "stream_id": stream_id }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let raw = play.to_string();
    assert!(!raw.contains(TB_KEY) && !raw.contains("tb-cdn.io"), "{raw}");
    assert!(play.get("lan_stream_url").is_none());
    let media_url = play["direct_url"].as_str().unwrap();
    assert!(media_url.starts_with(&format!("{base}/api/v1/addons/media/")));
    let lease_id = play["lease_id"].as_str().unwrap();

    // Streaming bytes through Brain works.
    let resp = client
        .get(media_url)
        .header("range", "bytes=0-63")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 206);
    assert_eq!(
        resp.bytes().await.unwrap().as_ref(),
        &synthetic_mkv_bytes(64)
    );

    // Releasing revokes the grant.
    client
        .post(format!("{base}/api/v1/streams/release"))
        .json(&json!({ "lease_id": lease_id }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(client.get(media_url).send().await.unwrap().status(), 404);

    task.abort();
}
