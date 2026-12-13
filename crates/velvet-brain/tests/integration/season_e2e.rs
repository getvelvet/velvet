//! Synthetic series through the production router, Wasm guests, provider
//! budget, ranker, play/outcome attribution, pin ledger and diagnostics.
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

use axum::{Extension, extract::ConnectInfo};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use velvet_brain::{BrainState, config::BrainConfig};
use velvet_plugins::{HttpTransport, OutboundRequest, OutboundResponse, SecretConfig};
use velvet_proto::{
    DeviceProfile, EntityAlias, EntityKind, MediaKind, WatchCut, WorkDomain, WorkRecord,
};

const GAP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FULL: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SHOW: &str = "series:4321";
const MOVIE: &str = "Story.2024.1080p.WEB-DL.H264.mkv";
const FIRST: &str = "screen-one";
const OTHER: &str = "screen-two";

fn file(ep: u16) -> String {
    format!("Season 1/Story.S01E{ep:02}.1080p.mkv")
}
fn bytes(ep: u16) -> u64 {
    1_000_000_000 + u64::from(ep)
}

fn source<'a>(plan: &'a Value, hash: &str) -> &'a Value {
    let index = plan["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .position(|c| c["info_hash"] == hash)
        .unwrap();
    plan["season_plan"]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["index"] == index)
        .unwrap()
}

fn fact(ep: u16, lang: &str, codec: &str) -> velvet_db::ReleaseFactsRow {
    velvet_db::ReleaseFactsRow {
        info_hash: FULL.to_owned(),
        file_idx: velvet_brain::preflight::file_key(MediaKind::Series, None, Some(1), Some(ep)),
        container: "mkv".into(),
        duration_ms: Some(1_440_000),
        vcodec: Some(codec.into()),
        width: Some(1920),
        height: Some(1080),
        bit_depth: Some(8),
        fps_num: Some(24_000),
        fps_den: Some(1_001),
        hdr: None,
        dv_profile: None,
        dv_bl_compat: None,
        dv_has_el: false,
        has_cues: 1,
        has_font_attachments: false,
        attachment_bytes: 0,
        has_ordered_chapters: false,
        os_file_hash: None,
        size_bytes: Some(bytes(ep) as i64),
        audio_tracks_json: json!([{"track_idx":1,"codec":"aac","lang":lang,"channels":2}])
            .to_string(),
        sub_tracks_json: "[]".into(),
        evidence: velvet_brain::preflight::EVIDENCE_TRACKS_COMPLETE,
        probed_at: chrono::Utc::now(),
    }
}

async fn advance(secs: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(secs)).await;
    tokio::time::resume();
}

#[derive(Default)]
struct Provider {
    scrapes: AtomicUsize,
    inventories: Mutex<Vec<String>>,
    mutations: AtomicUsize,
    sweeps: AtomicUsize,
    resolves: AtomicUsize,
    links: AtomicUsize,
    only_exact: AtomicBool,
    delay_ms: AtomicUsize,
    extra_packs: AtomicBool,
    indexed: AtomicBool,
    lower_quality: AtomicBool,
    unavailable: AtomicBool,
    native_ids: AtomicBool,
    mismatched_id: AtomicBool,
    gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    resolve_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    down: AtomicBool,
    partial: AtomicBool,
    changed: AtomicBool,
    selected: Mutex<Option<(String, u64)>>,
    selected_index: Mutex<Option<u32>>,
    paths: Mutex<Option<Vec<String>>>,
}

impl HttpTransport for Provider {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let path = req.url.path();
        let mut delay = 0;
        let mut status = 200;
        if req.method != "GET" {
            self.mutations.fetch_add(1, SeqCst);
        }
        let body = if path.contains("/stream/movie/") {
            self.scrapes.fetch_add(1, SeqCst);
            json!({"streams":[{
                "title":MOVIE, "infoHash":FULL, "fileIdx":7,
                "behaviorHints":{"filename":MOVIE, "videoSize":bytes(0)}
            }]})
        } else if path.contains("/stream/series/") {
            self.scrapes.fetch_add(1, SeqCst);
            let candidate = |hash: &str, seeds: usize| {
                let height = if hash == FULL && self.lower_quality.load(SeqCst) {
                    720
                } else {
                    1080
                };
                let mut entry = json!({
                    "title": format!("Story.S01.{height}p.WEB-DL.H264.AAC-GRP\n👤 {seeds} 💾 5.0 GB"),
                    "infoHash": hash,
                });
                if self.indexed.load(SeqCst) {
                    entry["fileIdx"] = json!(7);
                    entry["behaviorHints"] =
                        json!({"filename":"Story.S01E02.1080p.mkv","videoSize":bytes(2)});
                }
                entry
            };
            let mut streams = vec![candidate(GAP, 110), candidate(FULL, 5)];
            if self.extra_packs.load(SeqCst) {
                streams.extend(('c'..='f').map(|ch| candidate(&ch.to_string().repeat(40), 3)));
            }
            json!({"streams":streams})
        } else if path.ends_with("/checkcached") {
            let list = req.url.query_pairs().any(|(k, _)| k == "list_files");
            let mut data = json!({});
            for (k, v) in req.url.query_pairs() {
                if k != "hash" {
                    continue;
                }
                for h in v.split(',') {
                    assert!(matches!(h, GAP | FULL) || self.extra_packs.load(SeqCst));
                    if list {
                        self.inventories.lock().unwrap().push(h.into());
                        delay = self.delay_ms.load(SeqCst);
                        if self.down.load(SeqCst) {
                            status = 503;
                        }
                    }
                    let mut files: Vec<_> = (1..=6)
                        .filter(|&ep| ep != 3 || h == FULL)
                        .map(|ep| {
                            let changed = h == FULL && ep == 3 && self.changed.load(SeqCst);
                            json!({"name":file(ep),"size":bytes(ep)+u64::from(changed)})
                        })
                        .collect();
                    if let Some(paths) = self.paths.lock().unwrap().as_ref() {
                        files = paths
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| h == FULL || *i != 2)
                            .map(|(i, name)| json!({"name":name,"size":bytes((i+1) as u16)}))
                            .collect();
                    }
                    if list && self.unavailable.load(SeqCst) && h == FULL {
                        continue;
                    }
                    if self.native_ids.load(SeqCst) {
                        for (i, file) in files.iter_mut().enumerate() {
                            file["provider_file_id"] = json!((i + 1).to_string());
                        }
                    }
                    data[h] = json!({"files":files,"complete":!self.partial.load(SeqCst)});
                }
            }
            json!({"success":true,"data":data})
        } else if path.ends_with("/mylist") && req.url.query_pairs().any(|(k, _)| k == "offset") {
            // The existing availability oracle can refresh its account snapshot.
            self.sweeps.fetch_add(1, SeqCst);
            json!({"success":true,"data":[]})
        } else if path.ends_with("/mylist") {
            self.resolves.fetch_add(1, SeqCst);
            let (path, size) = self
                .selected
                .lock()
                .unwrap()
                .clone()
                .expect("no speculative resolve");
            let id = self.native_ids.load(SeqCst).then(|| {
                if self.mismatched_id.load(SeqCst) {
                    "wrong".to_string()
                } else {
                    (size - bytes(0)).to_string()
                }
            });
            json!({"success":true,"data":{"selected_path":path, "size":size, "provider_file_id":id,
                "selected_index": *self.selected_index.lock().unwrap(),
                "only_exact":self.only_exact.load(SeqCst)}})
        } else if path.ends_with("/requestdl") {
            self.links.fetch_add(1, SeqCst);
            json!({"success":true,"data":"https://fixture.invalid/stream.mkv"})
        } else {
            panic!("unexpected provider operation {path}")
        };
        let gate = if req.url.query_pairs().any(|(k, _)| k == "list_files") {
            self.gate.lock().unwrap().clone()
        } else if path.ends_with("/requestdl") {
            self.resolve_gate.lock().unwrap().clone()
        } else {
            None
        };
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.acquire().await.unwrap().forget();
            }
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay as u64)).await;
            }
            Ok(OutboundResponse {
                status,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(&body).unwrap(),
            })
        })
    }
}

struct Fixture {
    brain: Arc<BrainState>,
    provider: Arc<Provider>,
    client: reqwest::Client,
    root: String,
    work: i64,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    async fn open(dir: &Path) -> Option<Self> {
        let plugins = dir.join("plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        for name in ["scraper-v1-fixture", "debrid-v2-fixture"] {
            let component = crate::plugin_components::component("dist-test", name)?;
            std::fs::copy(component, plugins.join(format!("{name}.component.wasm"))).unwrap();
        }
        let provider = Arc::new(Provider::default());
        let config = BrainConfig {
            data_dir: dir.join("db"),
            plugins_dir: plugins,
            enable_mdns: Some(false),
            require_auth: false,
            ..Default::default()
        };
        let secret = SecretConfig {
            extra_slots: [("torbox".into(), "test-only".into())]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let brain = Arc::new(
            BrainState::new_with_plugin_transport(config, secret, provider.clone())
                .await
                .unwrap(),
        );
        let db = &brain.db;
        let work = if let Some(work) = db.resolve_legacy_media_id(SHOW).await.unwrap() {
            work
        } else {
            let id = db
                .create_work(&WorkRecord::new(
                    EntityKind::Series,
                    WorkDomain::Tv,
                    "Story",
                ))
                .await
                .unwrap();
            db.upsert_alias(&EntityAlias::new("tmdb", "tv", "4321", id))
                .await
                .unwrap();
            id
        };
        for profile in [
            DeviceProfile::fire_tv_aftdct31(FIRST),
            DeviceProfile::chromecast_sabrina(OTHER),
        ] {
            db.register_device(&profile).await.unwrap();
        }
        let episodes: Vec<_> = (1..=6).map(|ep| json!({
            "episode_number":ep, "season_number":1, "air_date": if ep <= 5 { "2022-01-01" } else { "2099-01-01" }
        })).collect();
        db.kv_set(
            "tmdb:tv:4321",
            &json!({"seasons":[{"season_number":1,"episode_count":6}]}).to_string(),
        )
        .await
        .unwrap();
        db.kv_set(
            "tmdb:tv:4321:s:1",
            &json!({"episodes":episodes}).to_string(),
        )
        .await
        .unwrap();
        db.kv_set("cinemeta:series:tt1004321", "[]").await.unwrap();
        let app = velvet_brain::http::create_router(brain.clone()).layer(Extension(ConnectInfo(
            "192.168.0.50:10442"
                .parse::<std::net::SocketAddr>()
                .unwrap(),
        )));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Some(Self {
            brain,
            provider,
            root,
            work,
            task,
            client: reqwest::Client::new(),
        })
    }

    fn resolve(&self, ep: u16, device: &str) -> reqwest::RequestBuilder {
        self.client.post(format!("{}/streams/resolve",self.root)).json(&json!({
            "kind":"series", "media_id":SHOW,"title":"Story","device_id":device,
            "season":1,"episode":ep,"ids":{"tmdb":4321,"imdb":"tt1004321"},"original_language":"en"
        }))
    }

    async fn picker(&self, ep: u16, device: &str) -> Value {
        self.resolve(ep, device)
            .header("x-velvet-picker", "1")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    fn play(&self, result: &Value, hash: &str, ep: u16, device: &str) -> reqwest::RequestBuilder {
        *self.provider.selected.lock().unwrap() = Some((file(ep), bytes(ep)));
        let index = result["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .position(|c| c["info_hash"] == hash)
            .unwrap();
        let candidate = &result["candidates"][index];
        let row = result["season_plan"]["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["index"] == index)
            .unwrap();
        assert!(row["choice"].is_string(), "{row}");
        self.client
            .post(format!("{}/streams/play", self.root))
            .json(&json!({
                "media_id":SHOW,"device_id":device,"season":1,"episode":ep,
                "candidate":candidate, "stream_id":candidate["id"], "info_hash":hash,
                "season_choice":row["choice"], "manual_choice":result["auto_play"]["info_hash"] != hash,
            }))
    }

    async fn start(&self, result: &Value, hash: &str, ep: u16, device: &str) -> Value {
        let response = self.play(result, hash, ep, device).send().await.unwrap();
        assert!(
            response.status().is_success(),
            "{:?}",
            response.text().await
        );
        response.json().await.unwrap()
    }

    async fn outcome(&self, body: Value) -> Value {
        self.client
            .post(format!("{}/playback/outcome", self.root))
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn ok(&self, play: &Value) -> Value {
        self.outcome(json!({"playback_id":play["playback_id"],"watched_secs":100,"duration_secs":1440,"result":"ok"})).await
    }

    async fn diagnostics(&self) -> Value {
        self.client
            .get(format!("{}/season-plans", self.root))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn pin(&self) -> Option<velvet_proto::pins::PrintPin> {
        self.brain
            .db
            .print_choice(self.work, WatchCut::Default)
            .await
            .unwrap()
            .pin
    }

    async fn install_indexed(&self, path: &str, size: u64) {
        let response = self
            .client
            .post(format!("{}/pins/{}/upsert", self.root, self.work))
            .json(&json!({
                "provider_id":"torbox","info_hash":FULL,"season_num":1,
                "files":[{"file_idx":7,"file_path":path,"byte_length":size}]
            }))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{}",
            response.text().await.unwrap()
        );
        self.provider.only_exact.store(true, SeqCst);
    }

    async fn clear(&self) {
        let expected = self.pin().await.unwrap().revision;
        self.client
            .post(format!("{}/pins/{}/clear", self.root, self.work))
            .json(&json!({"expected":expected}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn picker_prefers_an_unbroken_pack_then_learns_and_uses_its_exact_path() {
    let temp = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(temp.path()).await else {
        return;
    };
    let (a, b) = tokio::join!(f.picker(2, FIRST), f.picker(2, FIRST));
    let s = &a["season_plan"];
    assert_eq!(s["aired"], 5, "{a}");
    assert_eq!(s["remaining"], 4);
    assert_eq!(s["future"], 1);
    assert_eq!(a["auto_play"]["info_hash"], FULL, "{a}");
    assert_eq!(b["auto_play"]["info_hash"], FULL);
    assert_eq!(s["sources"][0]["files"], 5);
    assert_eq!(s["sources"][0]["run"], 4);
    assert_eq!(s["sources"][0]["likely"], 0);
    assert_eq!(s["sources"][1]["run"], 1);
    assert_eq!(s["sources"][1]["gaps"], json!([3]));
    assert!(f.pin().await.is_none());
    let diag = f.diagnostics().await;
    assert_eq!(diag["plans"][0]["remaining"], 4);
    for secret in ["Season 1/", "mkv", "https", "choice", FULL, FIRST, "Story"] {
        assert!(!diag.to_string().contains(secret), "{secret}");
    }
    let p = &f.provider;
    assert_eq!(p.scrapes.load(SeqCst), 1);
    assert_eq!(p.inventories.lock().unwrap().len(), 2);
    assert_eq!(p.resolves.load(SeqCst), 0);
    assert_eq!(p.mutations.load(SeqCst), 0);
    assert_eq!(p.links.load(SeqCst), 0);

    let play = f.start(&a, FULL, 2, FIRST).await;
    assert!(play["playback_id"].is_string());
    assert!(f.pin().await.is_none());
    assert_eq!(f.ok(&play).await["recorded"], true);
    let saved = f.pin().await.unwrap();
    assert_eq!(saved.spec.info_hash, FULL);
    assert_eq!(f.ok(&play).await["recorded"], false);
    let next = f.picker(3, FIRST).await;
    assert_eq!(
        next["season_plan"]["sources"][0]["remembered"], true,
        "{next}"
    );
    p.only_exact.store(true, SeqCst);
    let played = f.start(&next, FULL, 3, FIRST).await;
    assert_eq!(played["pin_hit"]["file"]["file_path"], file(3));
    assert_eq!(played["pin_hit"]["file"]["path_only"], true);
    assert_eq!(p.links.load(SeqCst), 2);
    assert_eq!(p.resolves.load(SeqCst), 2);
    assert_eq!(p.inventories.lock().unwrap().len(), 2);
    assert_eq!(p.mutations.load(SeqCst), 0);
    f.clear().await;
    assert!(f.pin().await.is_none());
    let binding = played["pin_playback_id"].as_str().unwrap();
    let resume = f.brain.db.print_pin_binding(f.work, binding).await.unwrap();
    assert_eq!(resume.file.file_path, file(3));
    assert_eq!(f.ok(&played).await["recorded"], true);
    assert!(f.pin().await.is_none());
    assert!(
        f.play(&next, FULL, 3, FIRST)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
            == 409
    );
    assert_eq!(p.resolves.load(SeqCst), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_other_screen_cannot_replace_a_switch_or_fill_a_cleared_slot() {
    let temp = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(temp.path()).await else {
        return;
    };
    let first = f.picker(2, FIRST).await;
    let second = f.picker(2, OTHER).await;
    let a = f.start(&first, FULL, 2, FIRST).await;
    let b = f.start(&second, GAP, 2, OTHER).await;
    assert_eq!(f.ok(&b).await["recorded"], true);
    assert_eq!(f.pin().await.unwrap().spec.info_hash, GAP);
    let next = f.picker(1, FIRST).await;
    let switch = f.start(&next, FULL, 1, FIRST).await;
    assert_eq!(f.pin().await.unwrap().spec.info_hash, GAP);
    assert_eq!(f.ok(&switch).await["recorded"], true);
    assert_eq!(f.pin().await.unwrap().spec.info_hash, FULL);
    f.clear().await;
    assert_eq!(f.ok(&a).await["recorded"], true);
    // Use an untouched episode to compare against the original ranking.
    // E2 just gained its ordinary model-specific playback boost on FIRST.
    let disabled = f.picker(4, FIRST).await;
    let s = &disabled["season_plan"];
    assert_eq!(s["forgotten"], true);
    assert_eq!(disabled["auto_play"]["info_hash"], GAP);
    assert!(
        s["sources"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["choice"].is_null())
    );
    assert!(f.pin().await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_newest_measured_claim_may_learn_even_if_the_next_play_failed() {
    let temp = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(temp.path()).await else {
        return;
    };
    let choices = f.picker(1, FIRST).await;
    let legacy = f.start(&choices, FULL, 1, FIRST).await;
    let accepted = f
        .outcome(json!({"playback_id":legacy["playback_id"],"result":"ok"}))
        .await;
    assert_eq!(accepted["recorded"], true);
    assert_eq!(accepted["plays_ok"], 1);
    assert!(f.pin().await.is_none());
    let hash = f.outcome(json!({
        "device_id":FIRST,"media_id":SHOW,"info_hash":FULL,"season":1,"episode":1,"result":"ok","watched_secs":100
    })).await;
    assert_eq!(hash["recorded"], true);
    assert!(f.pin().await.is_none());
    let a = f.start(&choices, FULL, 1, FIRST).await;
    let b = f.start(&choices, GAP, 1, FIRST).await;
    assert_eq!(
        f.outcome(json!({"playback_id":b["playback_id"],"result":"network_error"}))
            .await["recorded"],
        true
    );
    assert_eq!(f.ok(&a).await["recorded"], true);
    assert!(f.pin().await.is_none());
    let c = f.start(&choices, FULL, 1, FIRST).await;
    let quick = f
        .outcome(json!({"playback_id":c["playback_id"],"result":"ok","watched_secs":12}))
        .await;
    assert_eq!(quick["recorded"], false);
    assert!(f.pin().await.is_none());
    assert_eq!(
        f.outcome(
            json!({"playback_id":c["playback_id"],"result":"ok","watched_secs":110,"info_hash":GAP})
        )
        .await["recorded"],
        true
    );
    assert!(f.pin().await.is_none());
    assert!(
        f.brain
            .db
            .print_defects(f.work, GAP, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let d = f.start(&choices, FULL, 1, FIRST).await;
    assert_eq!(f.outcome(json!({"playback_id":d["playback_id"],"result":"ok","watched_secs":110,"drops_per_min":44})).await["recorded"],true);
    assert!(f.pin().await.is_none());
}

#[tokio::test]
async fn incomplete_unavailable_and_expired_inventory_never_becomes_a_pin() {
    let temp = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(temp.path()).await else {
        return;
    };
    f.provider.partial.store(true, SeqCst);
    let r = f.picker(2, FIRST).await;
    assert_eq!(r["auto_play"]["info_hash"], GAP);
    let row = &r["season_plan"]["sources"][0];
    assert_eq!(row["inventory"], "partial");
    assert_eq!(row["gaps"], json!([]));
    assert_eq!(row["unknown"], json!([3]));
    assert!(row["choice"].is_null());
    advance(25).await;
    f.provider.partial.store(false, SeqCst);
    f.provider.down.store(true, SeqCst);
    let failed = f.picker(2, FIRST).await;
    assert_eq!(failed["auto_play"]["info_hash"], GAP);
    assert_eq!(failed["season_plan"]["sources"][0]["inventory"], "unknown");
    advance(25).await;
    f.provider.down.store(false, SeqCst);
    let healthy = f.picker(2, FIRST).await;
    let a = f.start(&healthy, FULL, 2, FIRST).await;
    advance(310).await;
    assert_eq!(f.ok(&a).await["recorded"], true);
    assert!(f.pin().await.is_none());
    assert!(
        f.diagnostics().await["plans"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(f.provider.links.load(SeqCst), 1);
    assert_eq!(f.provider.mutations.load(SeqCst), 0);
}

#[tokio::test]
async fn track_and_screen_facts_limit_the_run_without_turning_a_network_dip_into_a_defect() {
    use velvet_db::{OutcomeReport, PlaybackOutcomeKind};
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let db = &f.brain.db;
    let mut unrelated = fact(5, "ja", "av1");
    unrelated.size_bytes = Some(111);
    for row in [
        fact(2, "en", "avc"),
        fact(3, "en", "av1"),
        fact(4, "ja", "avc"),
        unrelated,
    ] {
        db.upsert_release_facts(&row).await.unwrap();
    }
    let report = OutcomeReport {
        info_hash: FULL.into(),
        file_idx: fact(3, "en", "av1").file_idx,
        device_model: DeviceProfile::fire_tv_aftdct31(FIRST).model,
        kind: PlaybackOutcomeKind::NetworkError,
        ttff_ms: None,
        drops_per_min: None,
        error_code: None,
        at: chrono::Utc::now(),
    };
    for _ in 0..3 {
        db.record_release_outcome(&report).await.unwrap();
    }
    let first = f.picker(2, FIRST).await;
    let second = f.picker(2, OTHER).await;
    let a = source(&first, FULL);
    let b = source(&second, FULL);
    assert_eq!(a["files"], 5);
    assert_eq!(a["run"], 2, "{a}");
    assert_eq!(a["likely"], 2, "{a}");
    assert_eq!(a["missing_tracks"], json!([4]));
    assert_eq!(a["blocked"], json!([4]));
    assert_eq!(b["run"], 1, "{b}");
    assert_eq!(b["likely"], 1, "{b}");
    assert_eq!(b["blocked"], json!([3, 4]));
    assert_eq!(b["missing_tracks"], json!([4]));
    let decoder = OutcomeReport {
        kind: PlaybackOutcomeKind::DecoderError,
        ..report
    };
    for _ in 0..2 {
        db.record_release_outcome(&decoder).await.unwrap();
    }
    let reranked = f.picker(2, FIRST).await;
    assert_eq!(source(&reranked, FULL)["run"], 1);
    let no_audio = f.picker(4, FIRST).await;
    assert_ne!(no_audio["auto_play"]["info_hash"], FULL);
    assert_eq!(f.provider.inventories.lock().unwrap().len(), 2);
    assert_eq!(f.provider.links.load(SeqCst), 0);
    assert_eq!(f.provider.mutations.load(SeqCst), 0);
}

#[tokio::test]
async fn stale_and_mismatched_play_requests_do_not_roll_to_a_different_resolver() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let plan = f.picker(1, FIRST).await;
    for field in ["debrid_provider", "filename", "file_idx"] {
        let mut changed = plan.clone();
        changed["candidates"][0][field] = if field == "file_idx" {
            json!(4)
        } else {
            json!("different")
        };
        assert_eq!(
            f.play(&changed, FULL, 1, FIRST)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            409
        );
    }
    assert_eq!(
        f.play(&plan, FULL, 1, OTHER)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        409
    );
    assert_eq!(
        f.play(&plan, FULL, 2, FIRST)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        409
    );
    assert_eq!(f.provider.resolves.load(SeqCst), 0);
    assert_eq!(f.provider.links.load(SeqCst), 0);

    // A clean result from the wrong file is still an ordinary success for the
    // existing outcome handler. It never confirms our season selection.
    for (ep, path, size) in [
        (1, "Other/Story.S01E01.1080p.mkv".to_string(), bytes(1)),
        (2, file(2), bytes(2) + 1),
    ] {
        let req = f.play(&f.picker(ep, FIRST).await, FULL, ep, FIRST);
        *f.provider.selected.lock().unwrap() = Some((path, size));
        let play: Value = req
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(f.ok(&play).await["recorded"], true);
        assert!(f.pin().await.is_none());
    }
}

fn movie_request() -> Value {
    json!({"kind":"movie","media_id":"movie:8542","title":"Story","year":2024,
        "ids":{"tmdb":8542,"imdb":"tt1008542"},"original_language":"en"})
}

fn watch_movie(f: &Fixture) -> reqwest::RequestBuilder {
    f.client.post(format!("{}/watch", f.root)).json(&json!({
        "media":movie_request(),
        "screen":{"form":"desktop","mse":true,"audio_decode":["aac"],"containers":["mp4"]},
    }))
}

async fn assert_changed(response: reqwest::Response) {
    let status = response.status();
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(status, reqwest::StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "PIN_CONFLICT");
    assert!(body.get("direct_url").is_none());
    assert!(body.get("playback_id").is_none());
}

#[tokio::test]
async fn exact_movie_keeps_the_probed_index_across_tv_browser_and_heuristic_memo_hits() {
    use velvet_proto::profiles::{Profile, SourceMatching};
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    f.brain
        .db
        .store_profile(&velvet_db::profiles::StoredProfile {
            profile: Profile {
                source_matching: SourceMatching::Exact,
                ..Profile::everyone()
            },
            playback: Default::default(),
        })
        .await
        .unwrap();
    let mut row = fact(0, "eng", "avc");
    row.file_idx = 7;
    f.brain.db.upsert_release_facts(&row).await.unwrap();
    let mut request = movie_request();
    request["device_id"] = json!(FIRST);
    let list = f
        .client
        .post(format!("{}/streams/resolve", f.root))
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let c = &list["auto_play"];
    assert_eq!(c["file_idx"], 7, "{list}");
    assert_eq!(list["auto_fallback_indices"], json!([]));
    let play = |candidate: &Value, manual: bool| {
        f.client
            .post(format!("{}/streams/play", f.root))
            .json(&json!({
                "media_id":request["media_id"], "device_id":FIRST, "candidate":candidate,
                "stream_id":candidate["id"], "manual_choice":manual
            }))
            .send()
    };
    let p = &f.provider;
    *p.selected.lock().unwrap() = Some((format!("Movies/{MOVIE}"), bytes(0)));
    *p.selected_index.lock().unwrap() = Some(8);
    let mut replaced = c.clone();
    replaced["file_idx"] = json!(8);
    assert_changed(play(&replaced, false).await.unwrap()).await;
    assert_eq!(p.resolves.load(SeqCst), 0);
    // A successful manual Best(7) link must not be used for Exact(7).
    play(c, true).await.unwrap().error_for_status().unwrap();
    assert_changed(play(c, false).await.unwrap()).await;
    assert_changed(watch_movie(&f).send().await.unwrap()).await;
    assert_eq!(p.resolves.load(SeqCst), 3);
    assert_eq!(f.brain.watch.session_count(), 0);
    // Require the selector itself, then reuse just the verified result.
    advance(8).await;
    p.only_exact.store(true, SeqCst);
    *p.selected_index.lock().unwrap() = Some(7);
    for _ in 0..2 {
        play(c, false).await.unwrap().error_for_status().unwrap();
    }
    assert_eq!(p.resolves.load(SeqCst), 4);
    assert_eq!(p.mutations.load(SeqCst), 0);
}

async fn report_from_another_viewer(f: &Fixture, work: i64, episode: u16, path: String) {
    use velvet_proto::{
        UnitKind,
        pins::{FileDefect, PinFile, PinFileState, PinSpec, UnitSpan},
    };
    velvet_db::viewer::scope("viewer:reporter".into(), async {
        let db = &f.brain.db;
        let unit = u32::from(episode.max(1));
        let pin = db
            .install_print_pin(
                work,
                None,
                PinSpec {
                    cut: WatchCut::Default,
                    scope: Default::default(),
                    info_hash: FULL.into(),
                    provider_id: "torbox".into(),
                    release_group: None,
                    curation_tier: Default::default(),
                    numbering_scheme: Default::default(),
                },
                vec![PinFile {
                    file_idx: 7,
                    path_only: false,
                    provider_file_id: None,
                    file_path: path,
                    byte_length: bytes(episode),
                    confidence: 1.0,
                    state: PinFileState::Verified,
                    span: Some(UnitSpan {
                        unit_kind: if episode == 0 {
                            UnitKind::Film
                        } else {
                            UnitKind::Episode
                        },
                        season_num: (episode != 0).then_some(1),
                        unit_start: unit,
                        unit_end: unit,
                    }),
                }],
            )
            .await
            .unwrap();
        db.quarantine_print_file(
            work,
            velvet_db::pins::PinFileReport::Active {
                cut: WatchCut::Default,
                expected: pin.pin.revision,
                file_idx: 7,
            },
            FileDefect::WrongContent,
        )
        .await
        .unwrap();
    })
    .await;
}

#[tokio::test]
async fn queued_unbound_play_next_rechecks_other_viewers_defects_before_reusing_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let mut queued = f.picker(2, FIRST).await;
    let c = &queued["auto_play"];
    assert_eq!(c["info_hash"], FULL);
    assert_eq!(source(&queued, FULL)["remembered"], false);
    assert!(
        source(&queued, FULL)["choice"]
            .as_str()
            .unwrap()
            .starts_with("learn:")
    );
    f.start(&queued, FULL, 2, FIRST).await;
    report_from_another_viewer(&f, f.work, 2, file(2)).await;
    assert_changed(f.play(&queued, FULL, 2, FIRST).send().await.unwrap()).await;
    // Old clients can also submit the same candidate without its learning offer.
    assert_changed(
        f.client
            .post(format!("{}/streams/play", f.root))
            .json(&json!({
                "media_id":SHOW, "device_id":FIRST, "season":1, "episode":2, "candidate":c,
            }))
            .send()
            .await
            .unwrap(),
    )
    .await;
    queued["auto_play"] = Value::Null; // Fixture::play now submits a manual pick.
    f.start(&queued, FULL, 2, FIRST).await;
    assert_eq!(f.provider.resolves.load(SeqCst), 1);
    assert!(f.pin().await.is_none());
    // The report names one file, not the whole season.
    let sibling = f.picker(3, FIRST).await;
    assert_eq!(sibling["auto_play"]["info_hash"], FULL);
    f.start(&sibling, FULL, 3, FIRST).await;
    assert_eq!(f.provider.resolves.load(SeqCst), 2);
}

#[tokio::test]
async fn watch_here_rejects_a_file_quarantined_while_the_provider_was_resolving() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let db = &f.brain.db;
    let work = db
        .create_work(&WorkRecord::new(
            EntityKind::Movie,
            WorkDomain::Movie,
            "Story",
        ))
        .await
        .unwrap();
    db.upsert_alias(&EntityAlias::new("tmdb", "movie", "8542", work))
        .await
        .unwrap();
    let p = &f.provider;
    let path = format!("Movies/{MOVIE}");
    *p.selected.lock().unwrap() = Some((path.clone(), bytes(0)));
    *p.selected_index.lock().unwrap() = Some(7);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *p.resolve_gate.lock().unwrap() = Some(gate.clone());
    let watch = tokio::spawn(watch_movie(&f).send());
    tokio::time::timeout(Duration::from_secs(5), async {
        while p.links.load(SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    report_from_another_viewer(&f, work, 0, path).await;
    gate.add_permits(1);
    assert_changed(watch.await.unwrap().unwrap()).await;
    assert_eq!(f.brain.watch.session_count(), 0);
    assert_eq!(p.resolves.load(SeqCst), 1);
}

#[tokio::test]
async fn defect_and_forgiveness_invalidate_displayed_choices_without_clearing_the_pack() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let a = f.start(&f.picker(1, FIRST).await, FULL, 1, FIRST).await;
    assert_eq!(f.ok(&a).await["recorded"], true);
    let pin = f
        .brain
        .db
        .print_pin(f.work, WatchCut::Default)
        .await
        .unwrap();
    let old = f.picker(2, FIRST).await;
    let slot = pin
        .files
        .iter()
        .find(|p| p.file_path == file(2))
        .unwrap()
        .file_idx;
    let path = format!("{}/pins/{}", f.root, f.work);
    f.client
        .post(format!("{path}/quarantine"))
        .json(&json!({"reason":"wrong_content",
        "from":"active","expected":pin.pin.revision,"file_idx":slot}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(f.diagnostics().await["plans"], json!([]));
    let blocked = f.picker(2, FIRST).await;
    assert_eq!(source(&blocked, FULL)["blocked"], json!([2]));
    assert_eq!(blocked["auto_play"]["info_hash"], GAP);
    assert_eq!(
        f.play(&old, FULL, 2, FIRST)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        409
    );
    f.client
        .post(format!("{path}/forgive"))
        .json(&json!({"info_hash":FULL,
        "file_path":file(2),"byte_length":bytes(2)}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(f.diagnostics().await["plans"], json!([]));
    let fresh = f.picker(2, FIRST).await;
    assert_eq!(source(&fresh, FULL)["remembered"], true);
    assert_eq!(
        f.play(&old, FULL, 2, FIRST)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        409
    );
    assert_eq!(f.provider.resolves.load(SeqCst), 1);
    assert_eq!(f.provider.links.load(SeqCst), 1);
    assert_eq!(f.provider.mutations.load(SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn interactive_resolve_never_waits_for_a_blocked_inspection_or_fans_out_over_units() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let p = &f.provider;
    p.extra_packs.store(true, SeqCst);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *p.gate.lock().unwrap() = Some(gate.clone());
    let start = std::time::Instant::now();
    let ordinary = tokio::time::timeout(Duration::from_millis(1500), f.resolve(2, FIRST).send())
        .await
        .expect("the blocked inspections have a longer deadline")
        .unwrap();
    let mut response: Value = ordinary.error_for_status().unwrap().json().await.unwrap();
    let cold = start.elapsed();
    // An interactive deadline may elapse under contention. That response
    // must preserve ordinary playback. Use a successful repeat for the
    // separate provisional-learning assertions while the gate stays shut.
    assert_eq!(response["auto_play"]["info_hash"], GAP);
    assert_eq!(response["candidates"].as_array().unwrap().len(), 6);
    let repeats = futures::future::join_all((0..8).map(|_| f.resolve(2, FIRST).send())).await;
    for reply in repeats {
        let value: Value = reply
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(response["auto_play"]["id"], value["auto_play"]["id"]);
        if response["season_plan"].is_null() && value["season_plan"].is_object() {
            response = value;
        }
    }
    let reads = p.inventories.lock().unwrap().len();
    eprintln!(
        "interactive with inventory gate shut: {cold:?}, {} candidates, {reads} inspections, 8 repeats in {:?}",
        response["candidates"].as_array().unwrap().len(),
        start.elapsed() - cold
    );
    assert_eq!(response["candidates"].as_array().unwrap().len(), 6);
    assert_eq!(response["auto_play"]["info_hash"], GAP);
    assert_eq!(source(&response, GAP)["inventory"], "unknown");
    assert!((1..=3).contains(&reads));
    assert_eq!(p.scrapes.load(SeqCst), 1);
    assert_eq!(p.links.load(SeqCst), 0);
    assert_eq!(p.resolves.load(SeqCst), 0);
    assert_eq!(p.mutations.load(SeqCst), 0);
    // We can still launch the viewer's selected file. If the already running
    // inspection corroborates it by the sustained outcome, it can be learned.
    let inspecting = p.inventories.lock().unwrap()[0].clone();
    let started = std::time::Instant::now();
    let play = tokio::time::timeout(
        Duration::from_millis(1000),
        f.start(&response, &inspecting, 2, FIRST),
    )
    .await
    .unwrap();
    eprintln!(
        "actual play while inspection is still blocked: {:?}",
        started.elapsed()
    );
    assert!(f.pin().await.is_none());
    gate.add_permits(10);
    let observed = f.picker(2, FIRST).await;
    assert_eq!(source(&observed, &inspecting)["inventory"], "inspected");
    assert_eq!(f.ok(&play).await["recorded"], true);
    assert_eq!(f.pin().await.unwrap().spec.info_hash, inspecting);
    assert_eq!(p.resolves.load(SeqCst), 1);
    assert_eq!(p.links.load(SeqCst), 1);
    assert_eq!(p.mutations.load(SeqCst), 0);
}

#[tokio::test]
async fn a_different_provider_generation_cannot_inherit_an_inspection_or_a_pending_success() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let old = f.picker(2, FIRST).await;
    let started = f.start(&old, FULL, 2, FIRST).await;
    f.brain
        .update_secret_slot("torbox", Some("second-fixture".into()), false)
        .unwrap();
    assert_eq!(f.diagnostics().await["plans"], json!([]));
    assert_eq!(
        f.play(&old, FULL, 2, FIRST)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        409
    );
    advance(5).await; // let the ordinary per-provider rate limit refill
    let new = f.picker(2, FIRST).await;
    assert_ne!(source(&old, FULL)["choice"], source(&new, FULL)["choice"]);
    assert_eq!(f.provider.inventories.lock().unwrap().len(), 4);
    assert_eq!(f.ok(&started).await["recorded"], true);
    assert!(f.pin().await.is_none());
}

#[tokio::test]
async fn after_restart_a_saved_pin_is_an_exact_selection_even_when_inspection_is_down() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let play = f.start(&f.picker(2, FIRST).await, FULL, 2, FIRST).await;
    assert_eq!(f.ok(&play).await["recorded"], true);
    let id = f.pin().await.unwrap().revision;
    let weak = Arc::downgrade(&f.brain);
    drop(f);
    tokio::time::timeout(Duration::from_secs(3), async {
        while weak.strong_count() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let g = Fixture::open(dir.path()).await.unwrap();
    assert_eq!(g.pin().await.unwrap().revision, id);
    assert_eq!(
        g.diagnostics().await["remembered"][0]["expected"],
        json!(id)
    );
    g.provider.down.store(true, SeqCst);
    g.provider.only_exact.store(true, SeqCst);
    let next = g.picker(3, FIRST).await;
    let saved = source(&next, FULL);
    assert_eq!(saved["inventory"], "saved");
    assert_eq!(saved["remembered"], true);
    assert_eq!(next["auto_play"]["info_hash"], FULL);
    assert_eq!(saved["gaps"], json!([]));
    assert_eq!(g.provider.links.load(SeqCst), 0);
    let play = g.start(&next, FULL, 3, FIRST).await;
    assert_eq!(play["pin_hit"]["file"]["file_path"], file(3));
    assert_eq!(g.provider.resolves.load(SeqCst), 1);
    assert_eq!(g.provider.links.load(SeqCst), 1);
    assert_eq!(g.provider.mutations.load(SeqCst), 0);
}

#[tokio::test]
async fn an_indexed_pin_on_an_unordered_provider_keeps_its_local_key_but_plays_by_path() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    f.install_indexed(&file(2), bytes(2)).await;
    let plan = f.picker(2, FIRST).await;
    assert_eq!(source(&plan, FULL)["remembered"], true);
    let played = f.start(&plan, FULL, 2, FIRST).await;
    assert_eq!(played["pin_hit"]["file"]["file_idx"], 7);
    assert_eq!(played["pin_hit"]["file"]["file_path"], file(2));
    assert_eq!(f.provider.links.load(SeqCst), 1);
    assert_eq!(f.provider.mutations.load(SeqCst), 0);
}

#[tokio::test]
async fn a_combined_manual_pin_can_play_both_units_without_claiming_separate_files() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let path = "Season 1/Story.S01E01-E02.mkv";
    *f.provider.paths.lock().unwrap() = Some(vec![path.into(), file(3), file(4)]);
    f.install_indexed(path, bytes(1)).await;
    for ep in [1, 2] {
        let plan = f.picker(ep, FIRST).await;
        let row = source(&plan, FULL);
        assert_eq!(row["remembered"], true, "{row}");
        assert_eq!(row["run"], 0);
        assert_eq!(row["files"], 2);
        assert_eq!(plan["auto_play"]["info_hash"], FULL);
        let play = f.play(&plan, FULL, ep, FIRST);
        *f.provider.selected.lock().unwrap() = Some((path.into(), bytes(1)));
        let response = play
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(response["pin_hit"]["file"]["file_path"], path);
        assert_eq!(response["pin_hit"]["unit"]["unit"], ep);
    }
}

#[tokio::test]
async fn an_unknown_or_future_air_date_does_not_change_a_remembered_files_identity() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let play = f.start(&f.picker(1, FIRST).await, FULL, 1, FIRST).await;
    assert_eq!(f.ok(&play).await["recorded"], true);
    f.provider.only_exact.store(true, SeqCst);
    for date in [None, Some("2099-01-01")] {
        f.brain
            .db
            .kv_set(
                "tmdb:tv:4321:s:1",
                &json!({"episodes":[{"season_number":1,"episode_number":2,"air_date":date}]})
                    .to_string(),
            )
            .await
            .unwrap();
        let plan = f.picker(2, FIRST).await;
        let row = source(&plan, FULL);
        assert_eq!(row["remembered"], true, "{row}");
        assert_eq!(row["run"], 0);
        assert_eq!(row["files"], 0);
        assert_eq!(plan["auto_play"]["info_hash"], FULL);
        assert_eq!(
            f.start(&plan, FULL, 2, FIRST).await["pin_hit"]["file"]["file_path"],
            file(2)
        );
    }
    advance(310).await;
    f.provider.changed.store(true, SeqCst);
    let changed = f.picker(3, FIRST).await;
    let row = source(&changed, FULL);
    assert!(row["choice"].is_null());
    assert_eq!(row["blocked"], json!([3]));
}

#[tokio::test]
async fn expired_learning_can_play_normally_but_an_expired_exact_choice_never_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let plan = f.picker(1, FIRST).await;
    advance(310).await;
    assert_eq!(
        f.play(&plan, FULL, 1, OTHER).send().await.unwrap().status(),
        409
    );
    let old = f.start(&plan, FULL, 1, FIRST).await;
    assert!(old["pin_hit"].is_null());
    assert_eq!(f.ok(&old).await["recorded"], true);
    assert!(f.pin().await.is_none());
    let fresh = f.start(&f.picker(1, FIRST).await, FULL, 1, FIRST).await;
    assert_eq!(f.ok(&fresh).await["recorded"], true);
    let bound = f.picker(2, FIRST).await;
    assert_eq!(source(&bound, FULL)["remembered"], true);
    let links = f.provider.links.load(SeqCst);
    assert!(links > 0);
    advance(310).await;
    assert_eq!(
        f.play(&bound, FULL, 2, FIRST)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(f.provider.links.load(SeqCst), links);
}

#[tokio::test]
async fn after_restart_only_the_ordinary_learning_offer_can_degrade_to_a_plain_play() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let advisory = f.picker(1, FIRST).await;
    let play = f.start(&advisory, FULL, 1, FIRST).await;
    assert_eq!(f.ok(&play).await["recorded"], true);
    let bound = f.picker(2, FIRST).await;
    let revision = f.pin().await.unwrap().revision;
    let weak = Arc::downgrade(&f.brain);
    drop(f);
    tokio::time::timeout(Duration::from_secs(3), async {
        while weak.strong_count() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let f = Fixture::open(dir.path()).await.unwrap();
    assert_eq!(
        f.play(&bound, FULL, 2, FIRST)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        f.play(&advisory, GAP, 2, FIRST)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
    let mut bad = advisory.clone();
    let index = source(&bad, GAP)["index"].as_u64().unwrap() as usize;
    bad["candidates"][index]["filename"] = json!("Other.mkv");
    assert_eq!(
        f.play(&bad, GAP, 1, FIRST).send().await.unwrap().status(),
        409
    );
    assert_eq!(f.provider.resolves.load(SeqCst), 0);
    let ordinary = f.start(&advisory, GAP, 1, FIRST).await;
    assert!(ordinary["pin_hit"].is_null());
    assert_eq!(f.ok(&ordinary).await["recorded"], true);
    assert_eq!(f.pin().await.unwrap().revision, revision);
    assert_eq!(f.provider.links.load(SeqCst), 1);
}

#[tokio::test]
async fn same_hash_with_a_different_length_never_falls_back_to_a_guess() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let first = f.start(&f.picker(2, FIRST).await, FULL, 2, FIRST).await;
    assert_eq!(f.ok(&first).await["recorded"], true);
    let original = f.pin().await.unwrap().revision;
    advance(310).await;
    f.provider.changed.store(true, SeqCst);
    let plan = f.picker(3, FIRST).await;
    assert_eq!(source(&plan, FULL)["blocked"], json!([3]));
    assert!(source(&plan, FULL)["choice"].is_null());
    // The other print is also missing E3.
    assert!(plan["auto_play"].is_null());
    assert_eq!(f.pin().await.unwrap().revision, original);
    assert_eq!(f.provider.links.load(SeqCst), 1);
}

#[tokio::test]
async fn phone_to_tv_pick_survives_reordering_only_for_the_same_identity_and_never_routes_to_watch_here()
 {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let play = f.start(&f.picker(2, FIRST).await, FULL, 2, FIRST).await;
    assert_eq!(f.ok(&play).await["recorded"], true);
    let phone = f.picker(4, FIRST).await;
    let tv = f.picker(4, FIRST).await;
    let shown = source(&phone, FULL);
    assert!(shown["pick_id"].as_str().unwrap().starts_with("season:"));
    assert_eq!(shown["remembered"], true);
    assert_eq!(shown["pick_id"], source(&tv, FULL)["pick_id"]);
    assert_ne!(shown["choice"], source(&tv, FULL)["choice"]);
    assert_ne!(shown["pick_id"], source(&phone, GAP)["pick_id"]);
    let other = f.picker(4, OTHER).await;
    assert_ne!(shown["pick_id"], source(&other, FULL)["pick_id"]);
    assert!(!f.diagnostics().await.to_string().contains("pick_id"));
    let targets = [(SHOW, Some(1), Some(4))];
    let id = tv["auto_play"]["id"].as_str().unwrap();
    assert!(f.brain.watch.lookup_candidate(id, &targets).is_none());
    let before = f.provider.inventories.lock().unwrap().len();
    let browser: Value = f
        .client
        .post(format!("{}/streams/resolve", f.root))
        .json(&json!({
            "kind":"series", "media_id":SHOW,"title":"Story","season":1,"episode":4,
            "screen":{"form":"phone","mse":true,"audio_decode":["aac"]},
            "ids":{"tmdb":4321,"imdb":"tt1004321"},"original_language":"en"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(browser.get("season_plan").is_none());
    assert_eq!(browser["candidates"][0]["info_hash"], GAP);
    let browser_pick = || {
        f.brain
            .watch
            .lookup_candidate(id, &targets)
            .unwrap()
            .candidate
    };
    assert_eq!(browser_pick().info_hash.as_deref(), Some(FULL));
    let before_tv = browser_pick().filename;
    assert_ne!(before_tv, Some(file(4)));
    f.picker(4, FIRST).await;
    assert_eq!(browser_pick().filename, before_tv);
    assert_eq!(f.provider.inventories.lock().unwrap().len(), before);
    assert_eq!(f.provider.links.load(SeqCst), 1);
    f.clear().await;
    assert!(source(&f.picker(4, FIRST).await, FULL)["pick_id"].is_null());
}

#[tokio::test]
async fn mapped_anime_cour_uses_its_own_unit_and_stops_on_conflicting_show_coordinates() {
    use velvet_proto::{AliasSpan, WorkStatus};
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
    cour.status = Some(WorkStatus::Finished);
    cour.episode_count = Some(5);
    let db = &f.brain.db;
    let work = db.create_work(&cour).await.unwrap();
    let mut alias = EntityAlias::new("tmdb", "tv", "7771", work);
    alias.span = Some(AliasSpan {
        season: Some(1),
        ep_start: Some(13),
        ep_end: Some(17),
        work_ep_start: Some(1),
    });
    db.upsert_alias(&alias).await.unwrap();
    db.upsert_alias(&EntityAlias::new("anilist", "anime", "70001", work))
        .await
        .unwrap();
    let media = format!("work:{work}");
    let request = json!({"media_id":media,"kind":"anime","work_id":work,"season":1,"episode":2,"unit":2,
        "title":"Story","ids":{"imdb":"tt1004321"},"original_language":"ja","device_id":FIRST});
    let f = &f;
    let picker = |body: Value| async move {
        let response = f
            .client
            .post(format!("{}/streams/resolve", f.root))
            .header("x-velvet-picker", "1")
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let result = response.json::<Value>().await.unwrap();
        if body["episode"] != body["unit"] {
            assert_eq!(status, reqwest::StatusCode::BAD_REQUEST);
        } else {
            assert!(status.is_success(), "{body} -> {status} {result}");
        }
        result
    };
    let names: Vec<_> = (13..=17).map(file).collect();
    *f.provider.paths.lock().unwrap() = Some(names.clone());
    let r = picker(request.clone()).await;
    let s = &r["season_plan"];
    assert_eq!(s["work_id"], work, "{r}");
    assert_eq!(s["season"], Value::Null);
    assert_eq!(s["aired"], 5);
    assert_eq!(s["remaining"], 4);
    assert_eq!(source(&r, FULL)["run"], 4, "{s}");
    assert_eq!(source(&r, GAP)["gaps"], json!([3]));
    let row = source(&r, FULL);
    let candidate = &r["candidates"][row["index"].as_u64().unwrap() as usize];
    *f.provider.selected.lock().unwrap() = Some((file(14), bytes(2)));
    let play=f.client.post(format!("{}/streams/play",f.root)).json(&json!({
        "media_id":media,"device_id":FIRST,"season":1,"episode":2,"unit":2,
        "candidate":candidate,"stream_id":candidate["id"],"info_hash":FULL,"season_choice":row["choice"]
    })).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(f.ok(&play).await["recorded"], true);
    let pin = db.print_pin(work, WatchCut::Default).await.unwrap();
    let span = pin
        .files
        .iter()
        .find(|p| p.file_path == file(14))
        .unwrap()
        .span
        .unwrap();
    assert_eq!((span.season_num, span.unit_start), (None, 2));
    assert!(f.pin().await.is_none());
    let mut next = request.clone();
    next["episode"] = json!(3);
    next["unit"] = json!(3);
    let during_credits = picker(next).await;
    confirm_learned_next(f, work, &media, &during_credits).await;
    let native = picker(request.clone()).await;
    let selected = source(&native, FULL);
    let candidate = &native["candidates"][selected["index"].as_u64().unwrap() as usize];
    *f.provider.selected.lock().unwrap() = Some((file(14), bytes(2)));
    let response = f.client.post(format!("{}/streams/play",f.root)).json(&json!({
        "media_id":media, "device_id":FIRST, "unit":2,
        "candidate":candidate, "stream_id":candidate["id"],"info_hash":FULL,"season_choice":selected["choice"]
    })).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(response["pin_hit"]["file"]["file_path"], file(14));
    assert!(response["playback_id"].is_string());
    let link_count = f.provider.links.load(SeqCst);
    // A stored mode is inherited outside the client's cache key. Changing
    // it invalidates the old selection even with a fresh provider reading.
    let previous = picker(request.clone()).await;
    let query = serde_json::from_value(request.clone()).unwrap();
    assert!(f.brain.cached_season_plan(&query).await.is_some());
    let selected = source(&previous, FULL);
    assert_eq!(selected["remembered"], true);
    let c = &previous["candidates"][selected["index"].as_u64().unwrap() as usize];
    velvet_brain::anime::set_work_audio_mode(&f.brain, work, "dub")
        .await
        .unwrap();
    assert!(f.brain.cached_season_plan(&query).await.is_none());
    let stale = f
        .client
        .post(format!("{}/streams/play", f.root))
        .json(&json!({
            "media_id":media,"device_id":FIRST,"season":1,"episode":2,"unit":2,
            "candidate":c,"stream_id":c["id"],"info_hash":FULL,"season_choice":selected["choice"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);
    let fresh = picker(request.clone()).await;
    assert_eq!(source(&fresh, FULL)["remembered"], true);
    assert!(f.brain.cached_season_plan(&query).await.is_some());
    for (key, value) in [("unit", 3), ("season", 2)] {
        let mut conflicting = request.clone();
        conflicting[key] = json!(value);
        assert!(picker(conflicting).await["season_plan"].is_null());
    }
    let other = db.create_work(&cour).await.unwrap();
    alias.work_id = other;
    db.upsert_alias(&alias).await.unwrap();
    assert!(picker(request).await["season_plan"].is_null());
    assert_eq!(f.provider.links.load(SeqCst), link_count);
}

async fn confirm_learned_next(f: &Fixture, work: i64, media: &str, resolved: &Value) {
    let p = &f.provider;
    let chosen = &resolved["auto_play"];
    assert_eq!(chosen["filename"], file(15));
    assert!(chosen["file_idx"].is_null());
    let offer = &source(resolved, FULL)["choice"];
    assert!(offer.is_string());
    // Ordinary pre-resolution and the picker have not made a second link.
    assert_eq!(p.links.load(SeqCst), 1);
    p.only_exact.store(true, SeqCst);
    *p.selected.lock().unwrap() = Some((file(15), bytes(3)));
    advance(8).await;
    let target = json!({"unit_kind":"episode","unit":3});
    let staged = f
        .client
        .post(format!(
            "{}/pins/{work}/resolve?stage_for_play=true",
            f.root
        ))
        .header("x-velvet-prefetch", "1")
        .json(&json!({"intent":"credits_window","cut":"default","target":target}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(staged["stage_id"].is_string(), "{staged}");
    let hit: velvet_proto::pins::PinHit =
        serde_json::from_value(staged["pin_hit"].clone()).unwrap();
    assert!(hit.file.path_only);
    let commit = json!({"media_id":media,"device_id":FIRST,"season":1,"episode":3,"unit":3,
        "candidate":chosen,"stream_id":chosen["id"],"info_hash":FULL,"season_choice":offer,
        "confirm_pre_resolved":{"work_id":work,"stage_id":staged["stage_id"],"target":target,"selection":hit.selection()}
    });
    assert_eq!(p.links.load(SeqCst), 2);
    let launch = || {
        f.client
            .post(format!("{}/streams/play", f.root))
            .json(&commit)
            .send()
    };
    let result = launch().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(result["pin_hit"]["file"]["file_path"], file(15), "{result}");
    assert_eq!(result["pin_hit"]["unit"]["unit"], 3);
    assert!(result["playback_id"].is_string());
    assert_eq!(
        launch().await.unwrap().status(),
        reqwest::StatusCode::CONFLICT
    );
    assert_eq!(p.links.load(SeqCst), 2);
    assert_eq!(p.resolves.load(SeqCst), 2);
    assert_eq!(p.mutations.load(SeqCst), 0);
}

#[tokio::test]
async fn ambiguous_ranges_and_secondary_coordinates_are_unknown_and_alternate_cuts_stay_separate() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    *f.provider.paths.lock().unwrap() = Some(vec![
        file(1),
        "Story.S01E02-E03.mkv".into(),
        file(3),
        "Story.S01E04 - 017.mkv".into(),
        "Story.S01E05 [S02E03].mkv".into(),
    ]);
    let other_cut = f
        .client
        .post(format!("{}/streams/resolve", f.root))
        .json(&json!({
            "kind":"series","media_id":SHOW,"season":1,"episode":2,"title":"Story",
            "ids":{"tmdb":4321,"imdb":"tt1004321"},"cut":"directors_cut","device_id":FIRST
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(other_cut["season_plan"].is_null());
    assert_eq!(f.provider.inventories.lock().unwrap().len(), 0);
    let response = f.picker(2, FIRST).await;
    let row = source(&response, FULL);
    assert_eq!(row["files"], 1, "{row}");
    assert_eq!(row["unknown"], json!([2, 3, 4, 5]));
    assert_eq!(row["gaps"], json!([]));
    assert_eq!(row["run"], 0);
    assert!(row["choice"].is_null());
    assert_eq!(response["auto_play"]["info_hash"], GAP);
    assert_eq!(f.provider.resolves.load(SeqCst), 0);
}

#[tokio::test]
async fn unknown_dates_single_episodes_and_future_files_never_imply_a_full_season() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let db = &f.brain.db;
    db.kv_set("tmdb:tv:4321", "{}").await.unwrap();
    let partial = f.picker(2, FIRST).await;
    let plan = &partial["season_plan"];
    assert_eq!(plan["aired"], 5);
    assert_eq!(plan["remaining"], 4);
    assert_eq!(plan["schedule_unknown"], true);
    let row = source(&partial, FULL);
    assert_eq!(row["run"], 4);
    assert!(
        row["line"]
            .as_str()
            .unwrap()
            .contains("5 known aired files")
    );
    assert_eq!(partial["auto_play"]["info_hash"], GAP);

    let page = |dates: Vec<Option<&str>>| {
        let episodes: Vec<_> = dates
            .into_iter()
            .enumerate()
            .map(|(i, date)| {
                json!({
                    "season_number":1,"episode_number":i+1,"air_date":date
                })
            })
            .collect();
        json!({"episodes":episodes}).to_string()
    };
    db.kv_set(
        "tmdb:tv:4321",
        r#"{"seasons":[{"season_number":1,"episode_count":3}]}"#,
    )
    .await
    .unwrap();
    let past = Some("2022-01-01");
    let future = Some("2099-01-01");
    db.kv_set("tmdb:tv:4321:s:1", &page(vec![past, None, past]))
        .await
        .unwrap();
    let hole = f.picker(1, FIRST).await;
    assert_eq!(hole["season_plan"]["schedule_unknown"], true);
    assert_eq!(hole["season_plan"]["aired"], 2);
    assert_eq!(source(&hole, FULL)["run"], 1);
    assert_eq!(source(&hole, FULL)["gaps"], json!([]));
    db.kv_set("tmdb:tv:4321:s:1", &page(vec![past, future, future]))
        .await
        .unwrap();
    let one = f.picker(1, FIRST).await;
    assert_eq!(one["season_plan"]["aired"], 1);
    assert_eq!(one["season_plan"]["future"], 2);
    let row = source(&one, FULL);
    assert_eq!(row["files"], 1);
    assert!(!row["line"].as_str().unwrap().contains("1/1"));
    assert!(row["choice"].is_null());
    let future = f.picker(2, FIRST).await;
    assert_eq!(future["season_plan"]["remaining"], 0);
    assert_eq!(source(&future, FULL)["run"], 0);
    assert!(source(&future, FULL)["choice"].is_null());

    db.kv_set("tmdb:tv:4321:s:1", &page(vec![None, None, None]))
        .await
        .unwrap();
    let none = f.picker(2, FIRST).await;
    assert_eq!(none["season_plan"]["aired"], Value::Null);
    assert_eq!(source(&none, FULL)["line"], "Airing dates unknown");
    assert_eq!(source(&none, FULL)["files"], 0);
    assert_eq!(none["auto_play"]["info_hash"], GAP);
    assert_eq!(f.provider.inventories.lock().unwrap().len(), 2);
    assert_eq!(f.provider.links.load(SeqCst), 0);
    assert_eq!(f.provider.mutations.load(SeqCst), 0);
}

#[tokio::test]
async fn cached_decisions_follow_the_screen_and_policy_without_provider_replays() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    f.brain
        .db
        .upsert_release_facts(&fact(3, "en", "av1"))
        .await
        .unwrap();
    let first = f.picker(2, FIRST).await;
    let second = f.picker(2, OTHER).await;
    let query = |device: &str| -> velvet_proto::StreamResolveRequest {
        let req = f.resolve(2, device).build().unwrap();
        serde_json::from_slice(req.body().unwrap().as_bytes().unwrap()).unwrap()
    };
    let (a, b) = (query(FIRST), query(OTHER));
    let reads = f.provider.scrapes.load(SeqCst);
    for (req, response, run) in [(&a, &first, 4), (&b, &second, 1)] {
        let cached = f.brain.cached_season_plan(req).await.unwrap();
        let index = source(response, FULL)["index"].as_u64().unwrap() as usize;
        let row = cached.sources.iter().find(|s| s.index == index).unwrap();
        assert_eq!(row.run, run);
        assert!(row.choice.is_none() && row.pick_id.is_none());
    }
    let mut languages = a.clone();
    languages.preferred_subtitle_lang = Some("pt".into());
    assert!(f.brain.cached_season_plan(&languages).await.is_none());
    assert_eq!(f.provider.scrapes.load(SeqCst), reads);
    let played = f.start(&first, FULL, 2, FIRST).await;
    let patch = velvet_proto::DeviceProfilePatchRequest {
        supports_av1: Some(false),
        ..Default::default()
    };
    f.brain
        .update_device_profile(FIRST, patch)
        .await
        .unwrap()
        .unwrap();
    assert!(f.brain.cached_season_plan(&a).await.is_none());
    assert!(f.brain.cached_season_plan(&b).await.is_some());
    let changed = f.picker(2, FIRST).await;
    assert_eq!(source(&changed, FULL)["run"], 1);
    assert_eq!(f.ok(&played).await["recorded"], true);
    assert!(f.pin().await.is_none());
    let stale = f.play(&first, FULL, 2, FIRST).send().await.unwrap();
    assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(f.provider.inventories.lock().unwrap().len(), 2);
    assert_eq!(f.provider.links.load(SeqCst), 1);
}

#[tokio::test]
async fn first_progress_can_establish_the_work_but_only_a_claimed_clean_outcome_remembers_it() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let db = &f.brain.db;
    let media = "series:9700";
    for suffix in ["", ":s:1"] {
        let page = db
            .kv_get(&format!("tmdb:tv:4321{suffix}"))
            .await
            .unwrap()
            .unwrap();
        db.kv_set(&format!("tmdb:tv:9700{suffix}"), &page)
            .await
            .unwrap();
    }
    db.kv_set("cinemeta:series:tt1009700", "[]").await.unwrap();
    let request = json!({"media_id":media,"kind":"series","season":1,"episode":1,"title":"Story",
        "ids":{"imdb":"tt1009700","tmdb":9700},"original_language":"en","device_id":FIRST});
    let response = f
        .client
        .post(format!("{}/streams/resolve", f.root))
        .header("x-velvet-picker", "1")
        .json(&request)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(response["season_plan"]["work_id"], Value::Null);
    assert_eq!(source(&response, FULL)["run"], 5);
    assert_eq!(response["auto_play"]["info_hash"], FULL);
    assert!(db.resolve_legacy_media_id(media).await.unwrap().is_none());
    *f.provider.selected.lock().unwrap() = Some((file(1), bytes(1)));
    let play = f
        .client
        .post(format!("{}/streams/play", f.root))
        .json(&json!({
            "media_id":media,"device_id":FIRST,"season":1,"episode":1,"info_hash":FULL,
            "candidate":response["auto_play"],"stream_id":response["auto_play"]["id"],
            "season_choice":source(&response,FULL)["choice"]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let progress=f.client.post(format!("{}/progress",f.root)).json(&json!({
        "media_id":media,"kind":"series","title":"Story","device_id":FIRST,"season":1,"episode":1,
        "position_secs":45,"duration_secs":1440,"percent":3.125,"watched":false,"last_played":chrono::Utc::now(),
        "playback_id":play["playback_id"],"event_seq":1
    })).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(progress["applied"], true, "{progress}");
    let work = db.resolve_legacy_media_id(media).await.unwrap().unwrap();
    assert!(
        db.print_choice(work, WatchCut::Default)
            .await
            .unwrap()
            .pin
            .is_none()
    );
    // Two deliveries racing the same owner and attempt have one winner.
    let (one, two) = tokio::join!(f.ok(&play), f.ok(&play));
    assert_ne!(one["recorded"], two["recorded"]);
    let saved = db.print_pin(work, WatchCut::Default).await.unwrap();
    assert_eq!(saved.pin.spec.info_hash, FULL);
    assert_eq!(saved.files.len(), 5);
    assert!(f.pin().await.is_none());
    assert_eq!(f.provider.links.load(SeqCst), 1);
}

#[tokio::test]
async fn a_scraper_index_and_basename_cannot_replace_the_providers_exact_identity() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let p = &f.provider;
    p.indexed.store(true, SeqCst);
    let current = f.picker(2, FIRST).await;
    let chosen = &current["auto_play"];
    assert_eq!(chosen["info_hash"], FULL);
    assert_eq!(chosen["file_idx"], 7);
    assert_eq!(chosen["filename"], "Story.S01E02.1080p.mkv");
    let req = f.play(&current, FULL, 2, FIRST);
    *p.selected.lock().unwrap() = Some(("Other/Story.S01E02.1080p.mkv".into(), bytes(2)));
    let wrong = req
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(f.ok(&wrong).await["recorded"], true);
    assert!(f.pin().await.is_none());
    // The ordinary playback memo uses wall time and is shared by screens.
    // Force a fresh provider response for a second actual selection.
    f.brain.preflight.memo.clear();
    let verified = f.start(&f.picker(2, OTHER).await, FULL, 2, OTHER).await;
    assert_eq!(p.links.load(SeqCst), 2);
    assert_eq!(f.ok(&verified).await["recorded"], true);
    assert_eq!(f.pin().await.unwrap().spec.info_hash, FULL);
    let same = f.picker(2, OTHER).await;
    assert_eq!(source(&same, FULL)["remembered"], false);
    assert_eq!(
        same["candidates"][source(&same, FULL)["index"].as_u64().unwrap() as usize]["file_idx"],
        7
    );
    p.indexed.store(false, SeqCst);
    let next = f.picker(3, FIRST).await;
    assert_eq!(source(&next, FULL)["remembered"], true);
    assert_eq!(next["auto_play"]["filename"], file(3));
    assert!(next["auto_play"]["file_idx"].is_null());
}

#[tokio::test]
async fn changed_provider_ids_corrupt_inventories_and_cache_loss_cannot_reuse_an_old_pin() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    let p = &f.provider;
    p.native_ids.store(true, SeqCst);
    p.mismatched_id.store(true, SeqCst);
    let play = f.start(&f.picker(1, FIRST).await, FULL, 1, FIRST).await;
    assert_eq!(f.ok(&play).await["recorded"], true);
    assert!(f.pin().await.is_none());
    p.mismatched_id.store(false, SeqCst);
    let play = f.start(&f.picker(2, FIRST).await, FULL, 2, FIRST).await;
    assert_eq!(f.ok(&play).await["recorded"], true);
    let original = f.pin().await.unwrap().revision;
    let next = f.picker(3, FIRST).await;
    assert_eq!(source(&next, FULL)["remembered"], true);
    p.mismatched_id.store(true, SeqCst);
    assert_eq!(
        f.play(&next, FULL, 3, FIRST).send().await.unwrap().status(),
        reqwest::StatusCode::CONFLICT
    );
    assert_eq!(p.links.load(SeqCst), 3);
    p.mismatched_id.store(false, SeqCst);
    advance(310).await;
    *p.paths.lock().unwrap() = Some(vec![file(1), file(2), file(3), file(3), file(5)]);
    let corrupt = f.picker(3, FIRST).await;
    let row = source(&corrupt, FULL);
    assert_eq!(row["remembered"], false);
    assert!(row["choice"].is_null());
    assert_eq!(row["blocked"], json!([3]));
    advance(310).await;
    *p.paths.lock().unwrap() = None;
    p.unavailable.store(true, SeqCst);
    let unavailable = f.picker(4, FIRST).await;
    let row = source(&unavailable, FULL);
    assert_eq!(row["inventory"], "unavailable");
    assert!(row["choice"].is_null());
    assert_eq!(unavailable["auto_play"]["info_hash"], GAP);
    assert_eq!(f.pin().await.unwrap().revision, original);
    assert_eq!(p.links.load(SeqCst), 3);
}

#[tokio::test]
async fn longer_runs_and_a_learned_pin_cannot_cross_the_quality_floor() {
    let dir = tempfile::tempdir().unwrap();
    let Some(f) = Fixture::open(dir.path()).await else {
        return;
    };
    f.provider.lower_quality.store(true, SeqCst);
    let r = f.picker(2, FIRST).await;
    assert_eq!(source(&r, FULL)["run"], 4);
    assert_eq!(r["auto_play"]["info_hash"], GAP);
    let manual = f.start(&r, FULL, 2, FIRST).await;
    assert_eq!(f.ok(&manual).await["recorded"], true);
    assert_eq!(f.pin().await.unwrap().spec.info_hash, FULL);
    let next = f.picker(4, FIRST).await;
    assert_eq!(source(&next, FULL)["remembered"], true);
    assert_eq!(next["auto_play"]["info_hash"], GAP);
    assert_eq!(f.provider.links.load(SeqCst), 1);
}
