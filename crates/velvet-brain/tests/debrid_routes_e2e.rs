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

#[path = "../../../testdata/plugin_components.rs"]
mod plugin_components;

const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const KEY: &str = "torbox-test-api-key";
const TORBOX_URL: &str = "https://torbox-cdn.example/episode.mkv";
const PM_URL: &str = "https://pm-cdn.example/episode.mkv";
const SECOND_FILM_URL: &str = "https://rd-cdn.example/film-2.mkv";
const RD_URL: &str = "https://rd-cdn.example/episode.mkv";

#[derive(Default)]
struct Providers {
    requests: Mutex<Vec<String>>,
    rd_down: AtomicBool,
    account_empty: AtomicBool,
    wrong_hash: AtomicBool,
    uncached: AtomicBool,
    leak: AtomicBool,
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
    assert_eq!(blocked.status(), 502);
    assert!(
        blocked
            .text()
            .await
            .unwrap()
            .contains("a stream is playing at home")
    );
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
    assert_eq!(miss.status(), 502);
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
    assert_eq!(play(&explicit).send().await.unwrap().status(), 502);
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
    assert_eq!(next.result.unwrap().direct_url, TORBOX_URL);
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
    assert_eq!(file.direct_url, TORBOX_URL);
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
    assert_eq!(resolved.direct_url, TORBOX_URL);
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
