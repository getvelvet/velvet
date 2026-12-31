//! Wave 3B over the wire: the overnight TV → phone → TV lease story, the catch with its
//! first-frame claim and Undo, Tonight's audience, media capabilities and hand-off
//! tickets, path traversal, and `Plan → Commit` idempotency, replay and staleness.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;
use velvet_plugins::SecretConfig;
use velvet_proto::profiles::Profile;
use velvet_proto::{DeviceProfile, NowPlayingState, RemoteEvent};

use crate::BrainState;
use crate::config::BrainConfig;
use crate::watch::lanes::{DirectVia, Lane, LanePlan};
use crate::watch::{NewSession, SessionMeta, SourceRecord};

const MOVIE: &str = "movie:603";

async fn server() -> (String, Arc<BrainState>, PathBuf) {
    server_with(SecretConfig::default()).await
}

async fn server_with(secrets: SecretConfig) -> (String, Arc<BrainState>, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "velvet-handoff-test-{}-{}",
        std::process::id(),
        Uuid::new_v4().simple()
    ));
    let config = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.clone(),
        plugins_dir: dir.join("plugins"),
        secrets_path: dir.join("secrets.toml"),
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new(config, secrets)
            .await
            .unwrap()
            .with_local_preflight(),
    );
    state.initialize().await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = state.clone();
    tokio::spawn(async move {
        let _ = super::serve(listener, served).await;
    });
    (format!("http://{addr}"), state, dir)
}

#[tokio::test]
async fn mkv_resume_reuses_only_the_resolved_remote_files_cached_cues() {
    use crate::preflight::{
        cues,
        model::{Container, ContainerFacts, SparseBytes},
    };
    use crate::watch::{ProbedSource, lanes::SourceFacts};

    let (base, state, dir) = server().await;
    let url = "https://cdn.invalid/movie.mkv";
    let hash = "ab".repeat(20);
    let (file, offset) = cues::resume_fixture();
    let size = file.len() as u64;
    let mut bytes = SparseBytes::new(Some(size));
    bytes.insert(0, file);
    let cues::CueStep::Done(index) = cues::read_cues(&bytes) else {
        panic!("fixture lacks cues")
    };
    let facts = ContainerFacts {
        container: Container::Mkv,
        size_bytes: Some(size),
        ..Default::default()
    };
    let probe = Arc::new(ProbedSource {
        facts: SourceFacts::from_container(&facts, None),
        keyframes_ms: None,
        cue_index: Some(Arc::new(index)),
    });
    let client = reqwest::Client::new();
    for (cached_size, expected) in [(size + 1, false), (size, true)] {
        state
            .watch
            .remember_probed_content(url, Some(cached_size), probe.clone(), None);
        state.preflight.memo.publish(
            (
                Some("fixture".into()),
                hash.clone(),
                velvet_plugins::FileSelector::Best(None),
                true,
                state.plugins.provider_generation(),
            ),
            velvet_plugins::ResolvedPlayback::direct(
                url.into(),
                vec![],
                Some("movie.mkv".into()),
                Some(size),
                None,
                None,
                false,
            ),
        );
        let (status, reply) = post(
            &client,
            format!("{base}/api/v1/streams/play"),
            json!({"debrid_id":"fixture","info_hash":hash,"start_position_ms":75000}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        if expected {
            assert_eq!(
                reply["mkv_resume"],
                json!({"time_ms":64000, "cluster_offset":offset})
            );
        } else {
            assert!(reply.get("mkv_resume").is_none());
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// 256 KiB of known bytes behind a ranged server (the "CDN").
async fn cdn() -> (String, Vec<u8>) {
    let bytes: Vec<u8> = (0..256 * 1024u32).map(|i| (i % 251) as u8).collect();
    let served = Arc::new(bytes.clone());
    let app = Router::new().route(
        "/print.mkv",
        get(move |headers: HeaderMap| {
            let bytes = served.clone();
            async move {
                let total = bytes.len() as u64;
                match crate::watch::proxy::parse_range(
                    headers.get(header::RANGE).and_then(|v| v.to_str().ok()),
                ) {
                    Ok(crate::watch::proxy::ByteRange::Span(a, b)) if a < total => {
                        let b = b.min(total - 1);
                        (
                            StatusCode::PARTIAL_CONTENT,
                            [(header::CONTENT_RANGE, format!("bytes {a}-{b}/{total}"))],
                            bytes[a as usize..=b as usize].to_vec(),
                        )
                            .into_response()
                    }
                    Ok(crate::watch::proxy::ByteRange::From(a)) if a < total => (
                        StatusCode::PARTIAL_CONTENT,
                        [(
                            header::CONTENT_RANGE,
                            format!("bytes {a}-{}/{total}", total - 1),
                        )],
                        bytes[a as usize..].to_vec(),
                    )
                        .into_response(),
                    Ok(crate::watch::proxy::ByteRange::Full) => {
                        (StatusCode::OK, bytes.to_vec()).into_response()
                    }
                    _ => (
                        StatusCode::RANGE_NOT_SATISFIABLE,
                        [(header::CONTENT_RANGE, format!("bytes */{total}"))],
                    )
                        .into_response(),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/print.mkv"), bytes)
}

/// An in-process TV on the hub: its id and the messages the brain sends it.
struct Tv {
    conn: Uuid,
    rx: mpsc::Receiver<String>,
}

fn tv(state: &BrainState, id: &str, name: &str) -> Tv {
    let (conn, rx) = state.hub.connect().unwrap();
    let mut profile = DeviceProfile::fire_tv_aftdct31(id);
    profile.name = name.into();
    state
        .hub
        .handle_event(conn, RemoteEvent::RegisterDevice { profile });
    Tv { conn, rx }
}

fn now_playing(position: f64, playback_id: Option<&str>, paused: bool) -> NowPlayingState {
    NowPlayingState {
        display_season: None,
        media_id: MOVIE.into(),
        title: "The Matrix".into(),
        subtitle: None,
        position_secs: position,
        duration_secs: 8160.0,
        paused,
        stream_badge: "4K".into(),
        playback_id: playback_id.map(str::to_owned),
        next_episode: None,
        skip_offer: None,
        audio_track: None,
        subtitle_track: None,
        season: None,
        episode: None,
    }
}

fn report(state: &BrainState, tv: &Tv, id: &str, np: Option<NowPlayingState>, screen: &str) {
    state.hub.handle_event(
        tv.conn,
        RemoteEvent::DeviceState {
            device_id: id.into(),
            device_name: "Living Room".into(),
            screen: screen.into(),
            now_playing: np,
            telemetry: None,
        },
    );
}

/// The next message of `kind` the TV received (skipping device lists and the like).
async fn next_of(rx: &mut mpsc::Receiver<String>, kind: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let raw = rx.recv().await.expect("hub closed");
            let value: Value = serde_json::from_str(&raw).unwrap();
            if value["type"] == kind {
                return value;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind} message"))
}

/// The next `playhead_moved` naming `playback_id` (earlier moves are skipped).
async fn moved_to(rx: &mut mpsc::Receiver<String>, playback_id: &str) -> Value {
    loop {
        let moved = next_of(rx, "playhead_moved").await;
        if moved["playback_id"] == playback_id {
            return moved;
        }
    }
}

fn progress(position: f64, extra: Value) -> Value {
    let mut body = json!({
        "media_id": MOVIE,
        "kind": "movie",
        "title": "The Matrix",
        "season": null,
        "episode": null,
        "position_secs": position,
        "duration_secs": 8160.0,
        "percent": (position / 8160.0 * 100.0),
        "watched": false,
        "last_played": chrono::Utc::now().to_rfc3339(),
    });
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    body
}

async fn post(client: &reqwest::Client, url: String, body: Value) -> (StatusCode, Value) {
    let response = client.post(url).json(&body).send().await.unwrap();
    let status = response.status();
    let value = response.json::<Value>().await.unwrap_or(Value::Null);
    (status, value)
}

async fn stored_position(state: &BrainState) -> f64 {
    state
        .db
        .watch_progress(MOVIE, None, None)
        .await
        .unwrap()
        .unwrap()
        .position_secs
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overnight_tv_to_phone_to_tv_never_clobbers_the_phone_playhead() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, _) = cdn().await;
    let mut lr = tv(&state, "tv-lr", "Living Room");

    // 1. The TV plays (a model the brain has never benchmarked still gets an id).
    let (status, play) = post(
        &client,
        format!("{base}/api/v1/streams/play"),
        json!({"media_id": MOVIE, "direct_url": "https://cdn.example/m.mkv", "device_id": "tv-lr"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{play}");
    let tv_id = play["playback_id"].as_str().unwrap().to_string();
    assert!(!tv_id.is_empty());
    let (_, applied) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(
            4320.0,
            json!({"playback_id": tv_id, "event_seq": 1, "device_id": "tv-lr"}),
        ),
    )
    .await;
    assert_eq!(applied["applied"], true, "{applied}");
    assert_eq!(stored_position(&state).await, 4320.0);

    // A brain-resolved print stands behind that play (as a debrid resolve would leave it).
    state.watch.remember_source(SourceRecord::new(
        tv_id.clone(),
        print,
        Vec::new(),
        Some("print.mkv".into()),
        Some(256 * 1024),
        None,
        None,
        (Some(MOVIE.into()), None, None),
    ));
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(4330.0, Some(&tv_id), false)),
        "player",
    );

    // 2. The phone catches at 1:12 and takes the playhead on its first frame.
    let (status, plan) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "catch", "from": "tv-lr", "screen": {"mse": true, "audio_decode": ["aac"]}, "idempotency_key": "catch-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(
        plan["preview"]["start_secs"], 4325.0,
        "five seconds before the TV"
    );
    assert_eq!(plan["risk"], "medium");
    assert!(
        plan["effects"][1]
            .as_str()
            .unwrap()
            .contains("Pauses Living Room")
    );
    let plan_id = plan["plan_id"].as_str().unwrap();
    let (status, commit) = post(
        &client,
        format!("{base}/api/v1/plans/{plan_id}/commit"),
        json!({"idempotency_key": "catch-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{commit}");
    assert_eq!(commit["state"], "confirmed");
    let watch = &commit["watch"];
    let sid = watch["sid"].as_str().unwrap();
    let phone_id = watch["playback_id"].as_str().unwrap().to_string();
    assert_eq!(watch["from_device"], "tv-lr");
    // Nothing changes on the TV until the phone's first frame.
    assert!(
        lr.rx
            .try_recv()
            .map_or(true, |m| !m.contains("playback_control"))
    );
    let (status, lease) = post(
        &client,
        format!("{base}/api/v1/watch/{sid}/claim"),
        json!({"position_secs": 4325.0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lease}");
    assert_eq!(lease["epoch"], 2);
    let moved = moved_to(&mut lr.rx, &phone_id).await;
    assert!(moved.get("owner_device").is_none(), "a phone is not a TV");
    let pause = next_of(&mut lr.rx, "playback_control").await;
    assert_eq!(pause["action"], "pause");

    // 3. The phone watches on to 1:48 in bed.
    let (_, applied) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(6480.0, json!({"playback_id": phone_id, "event_seq": 1})),
    )
    .await;
    assert_eq!(applied["applied"], true, "{applied}");

    // 4. Morning: the TV wakes and reports its stale 1:12 (fenced and unfenced). Never a 4xx.
    let (status, stale) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(
            4320.0,
            json!({"playback_id": tv_id, "event_seq": 2, "device_id": "tv-lr"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stale["applied"], false);
    assert_eq!(stale["reason"], "superseded");
    let (status, legacy) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(4320.0, json!({"device_id": "tv-lr"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(legacy["reason"], "superseded");
    // A history batch import cannot reach back over it either.
    let mut old = progress(4320.0, json!({}));
    old["last_played"] = json!((chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339());
    let (status, _) = post(
        &client,
        format!("{base}/api/v1/progress/batch"),
        json!([old]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        stored_position(&state).await,
        6480.0,
        "1:48 survives the night"
    );
    // Reordered phone reports are dropped too — as stale: the phone still holds the lease.
    let (_, reordered) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(6000.0, json!({"playback_id": phone_id, "event_seq": 1})),
    )
    .await;
    assert_eq!(reordered["applied"], false);
    assert_eq!(
        reordered["reason"], "stale",
        "an owner's late report never reads as a lost lease"
    );
    assert_eq!(stored_position(&state).await, 6480.0);

    // The TV starting it again is a new play: a new id, the lease moves back.
    let (_, again) = post(
        &client,
        format!("{base}/api/v1/streams/play"),
        json!({"media_id": MOVIE, "direct_url": "https://cdn.example/m.mkv", "device_id": "tv-lr"}),
    )
    .await;
    let back_id = again["playback_id"].as_str().unwrap();
    assert_ne!(back_id, tv_id);
    let moved = moved_to(&mut lr.rx, back_id).await;
    assert_eq!(moved["owner_device"], "tv-lr");
    assert_eq!(moved["epoch"], 3);
    let (_, applied) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(
            6485.0,
            json!({"playback_id": back_id, "event_seq": 1, "device_id": "tv-lr"}),
        ),
    )
    .await;
    assert_eq!(applied["applied"], true);
    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_tv_build_still_saves_progress_under_its_own_lease() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    // It plays with its device_id, then reports with neither a device_id nor a playback_id.
    let (status, play) = post(
        &client,
        format!("{base}/api/v1/streams/play"),
        json!({"media_id": MOVIE, "direct_url": "https://cdn.example/m.mkv", "device_id": "old-tv"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{play}");
    let (status, legacy) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(1200.0, json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(legacy["applied"], true, "{legacy}");
    assert_eq!(stored_position(&state).await, 1200.0);
    // A legacy report naming another TV is still fenced off this one's lease.
    let (_, other) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(1300.0, json!({"device_id": "den-tv"})),
    )
    .await;
    assert_eq!(other["reason"], "superseded", "{other}");
    assert_eq!(stored_position(&state).await, 1200.0);
    let _ = std::fs::remove_dir_all(dir);
}

/// One `/streams/play` of the test movie by `device`, with extra fences.
async fn tv_play(client: &reqwest::Client, base: &str, extra: Value) -> (StatusCode, Value) {
    let mut body = json!({
        "media_id": MOVIE, "direct_url": "https://cdn.example/m.mkv", "device_id": "tv-lr"
    });
    for (k, v) in extra.as_object().unwrap() {
        body[k] = v.clone();
    }
    post(client, format!("{base}/api/v1/streams/play"), body).await
}

async fn held_by(state: &BrainState) -> velvet_db::Playhead {
    let key = velvet_db::PlayheadKey::for_media("household", MOVIE, None, None);
    state.db.playhead(&key).await.unwrap().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_strict_play_never_retires_a_newer_play_on_the_same_tv() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let _lr = tv(&state, "tv-lr", "Living Room");
    let id = |reply: &Value| reply["playback_id"].as_str().unwrap().to_string();
    let (_, a) = tv_play(&client, &base, json!({})).await;
    let strict =
        |of: &str| json!({"expected_playback_id": of, "strict_expected_playback_id": true});
    let (status, b) = tv_play(&client, &base, strict(&id(&a))).await;
    assert_eq!(status, StatusCode::OK, "{b}");
    let (_, c) = tv_play(&client, &base, json!({})).await;

    // B's rollback arrives after pick C on the same TV: refused before anything resolves.
    let (status, refused) = tv_play(&client, &base, strict(&id(&b))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "SUPERSEDED");
    assert_eq!(held_by(&state).await.playback_id, id(&c));
    // The same fence without `strict` keeps its outage-recovery meaning: same TV, so it plays.
    let (status, lenient) = tv_play(&client, &base, json!({"expected_playback_id": id(&b)})).await;
    assert_eq!(status, StatusCode::OK, "{lenient}");

    // A rollback that passed the first check still loses to C inside the transaction.
    let caller = crate::playhead::principal(
        &state,
        None,
        &HeaderMap::new(),
        Some("127.0.0.1".parse().unwrap()),
    );
    let raced = crate::playhead::after_play(
        &state,
        &caller,
        crate::playhead::PlayStarted {
            media_id: Some(MOVIE),
            season: None,
            episode: None,
            claimed_device: Some("tv-lr"),
            attempt_id: None,
            source: None,
            expected_playback_id: Some(&id(&b)),
            strict_expected: true,
            switch_seq: None,
        },
    )
    .await;
    assert!(matches!(
        raced,
        Err(crate::playhead::AfterPlayError::Superseded { .. })
    ));
    assert_eq!(held_by(&state).await.playback_id, id(&lenient));

    // Another TV naming the right id does not own the lease either.
    let mut other = strict(&id(&lenient));
    other["device_id"] = json!("tv-den");
    let (status, _) = tv_play(&client, &base, other).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let _ = std::fs::remove_dir_all(dir);
}

/// A plays. C is picked and cancelled, D is picked and starts, and only then does the Brain
/// finish resolving C. D keeps the unit, its lease and its reports.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_cancelled_switch_never_retires_the_one_picked_after_it() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let _lr = tv(&state, "tv-lr", "Living Room");
    let id = |reply: &Value| reply["playback_id"].as_str().unwrap().to_string();
    let a = id(&tv_play(&client, &base, json!({})).await.1);
    let switch = |seq: u64| json!({"expected_playback_id": a, "strict_expected_playback_id": true, "switch_seq": seq});
    // The reply to the first switch is lost: A plays on and the next pick simply follows it.
    let (status, lost) = tv_play(&client, &base, switch(1)).await;
    assert_eq!(status, StatusCode::OK, "{lost}");
    let (status, d) = tv_play(&client, &base, switch(3)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "never a 409 against this TV itself: {d}"
    );
    let (status, refused) = tv_play(&client, &base, switch(2)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");

    // C had already passed the first check when D arrived: the transaction refuses it too.
    let caller = crate::playhead::principal(
        &state,
        None,
        &HeaderMap::new(),
        Some("127.0.0.1".parse().unwrap()),
    );
    let raced = crate::playhead::after_play(
        &state,
        &caller,
        crate::playhead::PlayStarted {
            media_id: Some(MOVIE),
            season: None,
            episode: None,
            claimed_device: Some("tv-lr"),
            attempt_id: None,
            source: None,
            expected_playback_id: Some(&a),
            strict_expected: true,
            switch_seq: Some(2),
        },
    )
    .await;
    assert!(matches!(
        raced,
        Err(crate::playhead::AfterPlayError::Superseded { .. })
    ));
    let held = held_by(&state).await;
    assert_eq!(held.playback_id, id(&d));
    assert_eq!(held.prev_playback_id.as_deref(), Some(a.as_str()));
    let (_, ack) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(
            610.0,
            json!({"playback_id": id(&d), "event_seq": 1, "device_id": "tv-lr"}),
        ),
    )
    .await;
    assert_eq!(ack["applied"], true);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_switches_leave_the_playing_source_its_lease_and_its_reports() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let _lr = tv(&state, "tv-lr", "Living Room");
    let (_, play) = tv_play(&client, &base, json!({})).await;
    let a = play["playback_id"].as_str().unwrap().to_string();
    let beat = |id: &str, seq: i64| {
        let body = progress(
            600.0 + seq as f64,
            json!({"playback_id": id, "event_seq": seq, "device_id": "tv-lr"}),
        );
        post(&client, format!("{base}/api/v1/progress"), body)
    };
    assert_eq!(beat(&a, 5).await.1["applied"], true);
    let strict = json!({"expected_playback_id": a, "strict_expected_playback_id": true});
    for seq in [6, 8] {
        let (status, switch) = tv_play(&client, &base, strict.clone()).await;
        assert_eq!(status, StatusCode::OK, "{switch}");
        let b = switch["playback_id"].as_str().unwrap();
        let late = beat(&a, seq).await.1;
        assert_eq!(
            (&late["applied"], &late["reason"]),
            (&json!(false), &json!("stale"))
        );
        assert!(held_by(&state).await.receipt_at.is_none());
        // The replaced play is no longer read for its soundtrack, unless it is given back.
        let sampled = |id: &str| state.watch.speech.authorized(id);
        assert!(!sampled(&a) && sampled(b));
        // Another TV cannot drop it; this one can, with no reservation to release.
        for (device, holder) in [("tv-den", b), ("tv-lr", a.as_str())] {
            let released = client
                .post(format!("{base}/api/v1/streams/release"))
                .json(&json!({"abandoned_playback_id": b, "device_id": device}))
                .send()
                .await
                .unwrap();
            assert_eq!(released.status(), StatusCode::NO_CONTENT);
            assert_eq!(held_by(&state).await.playback_id, holder);
            assert_eq!((sampled(&a), sampled(b)), (holder == a, holder == b));
        }
        assert_eq!(
            beat(&a, seq).await.1["applied"],
            true,
            "A reports as before"
        );
    }
    assert_eq!(held_by(&state).await.last_event_seq, Some(8));

    // Once the replacement reports, A's late report is superseded and nothing goes back.
    let (_, switch) = tv_play(&client, &base, strict).await;
    let b = switch["playback_id"].as_str().unwrap();
    assert_eq!(beat(b, 9).await.1["applied"], true);
    assert_eq!(beat(&a, 10).await.1["reason"], "superseded");
    let empty = client
        .post(format!("{base}/api/v1/streams/release"))
        .json(&json!({"abandoned_playback_id": b, "device_id": "tv-lr"}))
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), StatusCode::NO_CONTENT);
    assert_eq!(held_by(&state).await.playback_id, b);

    // So is one that arrives after another screen took the unit from an unstarted switch.
    let (_, pending) = tv_play(&client, &base, json!({})).await;
    assert_ne!(pending["playback_id"], *b);
    tv_play(&client, &base, json!({"device_id": "tv-den"})).await;
    assert_eq!(beat(b, 11).await.1["reason"], "superseded");
    let status = client
        .post(format!("{base}/api/v1/streams/release"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_second_of_two_switches_gives_the_screen_back_to_what_plays() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let _lr = tv(&state, "tv-lr", "Living Room");
    let id = |reply: &Value| reply["playback_id"].as_str().unwrap().to_string();
    let a = id(&tv_play(&client, &base, json!({})).await.1);
    // The answer to the first switch never reaches the TV, so the second is made from A too.
    let switch = |seq: u64| json!({"expected_playback_id": a, "strict_expected_playback_id": true, "switch_seq": seq});
    let b = id(&tv_play(&client, &base, switch(1)).await.1);
    let c = id(&tv_play(&client, &base, switch(2)).await.1);
    let sampled = || [&a, &b, &c].map(|id| state.watch.speech.authorized(id));
    assert_eq!(sampled(), [false, false, true]);
    let released = client
        .post(format!("{base}/api/v1/streams/release"))
        .json(&json!({"abandoned_playback_id": c, "device_id": "tv-lr"}))
        .send()
        .await
        .unwrap();
    assert_eq!(released.status(), StatusCode::NO_CONTENT);
    assert_eq!(held_by(&state).await.playback_id, a);
    assert_eq!(sampled(), [true, false, false]);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn late_progress_for_one_title_never_revives_it_under_another() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let _lr = tv(&state, "tv-lr", "Living Room");
    let a = lan_play(&state, "tv-lr", "movie:603").await;
    let b = lan_play(&state, "tv-lr", "movie:604").await;
    let sampled = || [&a, &b].map(|id| state.watch.speech.authorized(id));
    let beat = async |id: &str, media: &str, seq: i64| {
        let body =
            json!({"media_id": media, "playback_id": id, "event_seq": seq, "device_id": "tv-lr"});
        lan_progress(&state, body).await
    };
    assert_eq!(sampled(), [false, true]);
    // It still owns that title, so the position is saved. The screen shows something else.
    assert_eq!(beat(&a, "movie:603", 1).await["applied"], true);
    assert_eq!(sampled(), [false, true]);
    assert_eq!(beat(&b, "movie:604", 2).await["applied"], true);
    assert_eq!(sampled(), [false, true]);
}

async fn lan_play(state: &Arc<BrainState>, device: &str, media: &str) -> String {
    let caller = crate::playhead::principal(
        state,
        None,
        &HeaderMap::new(),
        Some("127.0.0.1".parse().unwrap()),
    );
    crate::playhead::after_play(
        state,
        &caller,
        crate::playhead::PlayStarted {
            media_id: Some(media),
            season: None,
            episode: None,
            claimed_device: Some(device),
            attempt_id: None,
            source: None,
            expected_playback_id: None,
            strict_expected: false,
            switch_seq: None,
        },
    )
    .await
    .unwrap()
}

async fn lan_progress(state: &Arc<BrainState>, extra: Value) -> Value {
    let response = crate::playhead::progress(
        super::State(state.clone()),
        None,
        Some(super::Extension(super::ConnectInfo(
            "127.0.0.1:7420".parse().unwrap(),
        ))),
        HeaderMap::new(),
        super::Json(serde_json::from_value(progress(1200.0, extra)).unwrap()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn legacy_stop_accepts_a_lan_play_replayed_by_one_tv_for_the_same_viewer() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let _fire = tv(&state, "fire", "Fire");
    let lee = named_profile(&state, "Lee").await;
    for (media, prior_tv, viewer, accepted) in [
        ("movie:100", "", Profile::everyone(), true),
        ("movie:101", "cast", Profile::everyone(), false),
        ("movie:102", "", lee, false),
    ] {
        // Auto play can precede a named TV play on the same LAN peer.
        // An empty device resolves to the peer's synthetic screen.
        lan_play(&state, prior_tv, media).await;
        assert!(state.hub.set_audience("fire", viewer.audience()));
        let id = lan_play(&state, "fire", media).await;
        let stop = json!({"media_id":media, "playback_stopped":true});
        let reply = lan_progress(&state, stop).await;
        assert_eq!(reply["applied"], accepted, "{media}: {reply}");
        let head = state.db.playhead_by_playback(&id).await.unwrap().unwrap();
        assert_eq!(head.receipt_at.is_some(), accepted, "{media}");
    }
    // Check the same decisions without help from the recent-play cache.
    let state = restart(state).await;
    for (media, accepted) in [
        ("movie:100", true),
        ("movie:101", false),
        ("movie:102", false),
    ] {
        let stop = json!({"media_id":media, "playback_stopped":true});
        let reply = lan_progress(&state, stop).await;
        assert_eq!(reply["applied"], accepted, "{media}: {reply}");
    }
}

async fn restart(state: Arc<BrainState>) -> Arc<BrainState> {
    let config = state.config.clone();
    drop(state);
    let fresh = Arc::new(
        BrainState::new(config, SecretConfig::default())
            .await
            .unwrap(),
    );
    fresh.initialize().await.unwrap();
    fresh
}

async fn named_profile(state: &BrainState, name: &str) -> Profile {
    let profile = Profile {
        id: format!("profile:{}", Uuid::new_v4()),
        name: name.into(),
        ..Profile::everyone()
    };
    state
        .db
        .store_profile(&velvet_db::profiles::StoredProfile {
            profile: profile.clone(),
            playback: Default::default(),
        })
        .await
        .unwrap();
    profile
}

async fn direct_outcome(state: &Arc<BrainState>, watched_secs: u64) -> Value {
    super::playback_outcome(
        super::State(state.clone()),
        None,
        Some(super::Extension(super::ConnectInfo(
            "127.0.0.1:7420".parse().unwrap(),
        ))),
        HeaderMap::new(),
        super::Json(
            serde_json::from_value(json!({
                "device_id":"fire", "media_id":"movie:35", "result":"ok",
                "info_hash":"a".repeat(40), "file_idx":0, "watched_secs":watched_secs,
            }))
            .unwrap(),
        ),
    )
    .await
    .map_err(|err| err.status())
    .unwrap()
    .0
}

// Android v0.2.0 created a local UUID for direct URLs. It sent the UUID
// on the first player state but omitted it on the later HTTP report.
async fn legacy_direct_start(state: &BrainState, tv: &Tv, uuid: &str) {
    let mut playing = now_playing(0.0, Some(uuid), false);
    playing.media_id = "movie:35".into();
    state
        .handle_remote_event(
            tv.conn,
            RemoteEvent::DeviceState {
                device_id: "fire".into(),
                device_name: "Fire".into(),
                screen: "player".into(),
                now_playing: Some(playing),
                telemetry: None,
            },
            Some("127.0.0.1".parse().unwrap()),
        )
        .await;
}

#[tokio::test]
async fn legacy_direct_start_as_guest_before_the_first_http_report_survives_restart() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let fire = tv(&state, "fire", "Fire");
    let lee = named_profile(&state, "Lee").await;
    state.db.set_profile_default("fire", &lee.id).await.unwrap();
    assert!(state.hub.set_audience("fire", Profile::guest().audience()));
    let id = Uuid::new_v4().to_string();
    legacy_direct_start(&state, &fire, &id).await;
    let state = restart(state).await;
    assert!(state.db.playback_retired(&id).await.unwrap());
    let fire = tv(&state, "fire", "Fire");
    // Reconnection repeats the same state under the restored room default.
    legacy_direct_start(&state, &fire, &id).await;
    for report in [
        json!({"media_id":"movie:35","device_id":"fire"}),
        json!({"media_id":"movie:35"}),
        json!({"media_id":"movie:35","device_id":"fire","playback_id":id}),
    ] {
        let reply = lan_progress(&state, report).await;
        assert_eq!(reply["applied"], false, "{reply}");
    }
    assert!(state.db.playhead_by_playback(&id).await.unwrap().is_none());
    assert!(state.db.title_watch_progress("movie:35").is_empty());
    velvet_db::viewer::scope(lee.id, async {
        assert!(state.db.title_watch_progress("movie:35").is_empty());
    })
    .await;
}

#[tokio::test]
async fn legacy_direct_start_after_an_older_guard_cannot_borrow_a_newer_tv_lease() {
    for deleted in [false, true] {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let fire = tv(&state, "fire", "Fire");
        let lee = named_profile(&state, "Lee").await;
        let sam = named_profile(&state, "Sam").await;
        state.db.set_profile_default("fire", &sam.id).await.unwrap();
        let direct = if deleted {
            // The deleted play never made it into the live peer cache.
            let old = named_profile(&state, "Old").await;
            assert!(state.hub.set_audience("fire", old.audience()));
            legacy_direct_start(&state, &fire, &Uuid::new_v4().to_string()).await;
            report(&state, &fire, "fire", None, "home");
            state
                .db
                .delete_viewer_data(&old.id, &state.identity_fingerprint())
                .await
                .unwrap();
            Profile::everyone()
        } else {
            assert!(state.hub.set_audience("fire", Profile::guest().audience()));
            lan_play(&state, "fire", "movie:34").await;
            let _cast = tv(&state, "cast", "Cast");
            assert!(state.hub.set_audience("cast", lee.audience()));
            lan_play(&state, "cast", "movie:35").await;
            lee
        };
        assert!(state.hub.set_audience("fire", sam.audience()));
        let sam_play = lan_play(&state, "fire", "movie:35").await;
        assert!(state.hub.set_audience("fire", direct.audience()));
        let id = Uuid::new_v4().to_string();
        legacy_direct_start(&state, &fire, &id).await;
        report(&state, &fire, "fire", None, "home");

        let mut state = state;
        for reboot in [false, true] {
            if reboot {
                state = restart(state).await;
                let fire = tv(&state, "fire", "Fire");
                assert_eq!(
                    crate::playhead::tv_viewer(&state, Some("fire")).as_deref(),
                    Some(sam.id.as_str())
                );
                legacy_direct_start(&state, &fire, &id).await;
                report(&state, &fire, "fire", None, "home");
            }
            for packet in [
                json!({"media_id":"movie:35","device_id":"fire","playback_stopped":true}),
                json!({"media_id":"movie:35","playback_stopped":true}),
                json!({"media_id":"movie:35","device_id":"fire","playback_id":id}),
            ] {
                let reply = lan_progress(&state, packet).await;
                assert_eq!(
                    reply["applied"], false,
                    "deleted={deleted} reboot={reboot}: {reply}"
                );
            }
        }
        let head = state
            .db
            .playhead_by_playback(&sam_play)
            .await
            .unwrap()
            .unwrap();
        assert!(head.receipt_at.is_none());
        assert!(state.db.title_watch_progress("movie:35").is_empty());
        let identified = json!({"media_id":"movie:35","device_id":"fire","playback_id":sam_play});
        assert_eq!(lan_progress(&state, identified).await["applied"], true);
    }
}

#[tokio::test]
async fn legacy_direct_start_recovers_the_announcing_tv_and_original_person_only() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let fire = tv(&state, "fire", "Fire");
    let other = tv(&state, "cast", "Cast");
    let sam = named_profile(&state, "Sam").await;
    assert!(state.hub.set_audience("fire", sam.audience()));
    let id = Uuid::new_v4().to_string();
    legacy_direct_start(&state, &other, &id).await;
    assert!(state.db.playhead_by_playback(&id).await.unwrap().is_none());
    legacy_direct_start(&state, &fire, &id).await;
    let lease = state.db.playhead_by_playback(&id).await.unwrap().unwrap();
    assert_eq!(lease.key.viewer_id, sam.id);
    assert!(lease.receipt_at.is_none());
    let state = restart(state).await;
    let fire = tv(&state, "fire", "Fire");
    legacy_direct_start(&state, &fire, &id).await;
    let reply = lan_progress(&state, json!({"media_id":"movie:35","device_id":"fire"})).await;
    assert_eq!(reply["applied"], true, "{reply}");
    assert!(state.db.title_watch_progress("movie:35").is_empty());
    velvet_db::viewer::scope(sam.id, async {
        assert_eq!(
            state.db.title_watch_progress("movie:35")[0].position_secs,
            1200.0
        );
    })
    .await;
}

#[tokio::test]
async fn legacy_direct_start_cannot_borrow_another_viewers_idle_lease() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let fire = tv(&state, "fire", "Fire");
    let sam = named_profile(&state, "Sam").await;
    let lee = named_profile(&state, "Lee").await;
    assert!(state.hub.set_audience("fire", sam.audience()));
    let old = lan_play(&state, "fire", "movie:35").await;
    assert!(state.hub.set_audience("fire", lee.audience()));
    legacy_direct_start(&state, &fire, &Uuid::new_v4().to_string()).await;
    let packet = json!({"media_id":"movie:35","device_id":"fire"});
    // There is no way to distinguish Lee's progress from a late Sam stop.
    let reply = lan_progress(&state, packet.clone()).await;
    assert_eq!(reply["applied"], false, "{reply}");
    let state = restart(state).await;
    assert_eq!(lan_progress(&state, packet).await["applied"], false);
    assert!(
        state
            .db
            .playhead_by_playback(&old)
            .await
            .unwrap()
            .unwrap()
            .receipt_at
            .is_none()
    );
}

#[tokio::test]
async fn legacy_direct_start_while_another_room_owns_the_unit_stays_rejected() {
    for previous in [false, true] {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let fire = tv(&state, "fire", "Fire");
        let _cast = tv(&state, "cast", "Cast");
        let lee = named_profile(&state, "Lee").await;
        let sam = named_profile(&state, "Sam").await;
        assert!(state.hub.set_audience("cast", lee.audience()));
        let original = lan_play(&state, "cast", "movie:35").await;
        if previous {
            assert!(state.hub.set_audience("fire", sam.audience()));
            lan_play(&state, "fire", "movie:35").await;
        }
        assert!(state.hub.set_audience("fire", lee.audience()));
        let id = Uuid::new_v4().to_string();
        legacy_direct_start(&state, &fire, &id).await;
        assert!(state.db.playback_retired(&id).await.unwrap());
        let late = json!({"media_id":"movie:35","device_id":"fire","playback_stopped":true});
        report(&state, &fire, "fire", None, "home");
        assert_eq!(lan_progress(&state, late.clone()).await["applied"], false);
        let state = restart(state).await;
        let fire = tv(&state, "fire", "Fire");
        legacy_direct_start(&state, &fire, &id).await;
        assert_eq!(lan_progress(&state, late).await["applied"], false);
        assert!(state.db.playhead_by_playback(&id).await.unwrap().is_none());
        assert_eq!(
            state
                .db
                .playhead_by_playback(&original)
                .await
                .unwrap()
                .unwrap()
                .owner_device
                .as_deref(),
            Some("cast")
        );
        assert!(state.db.title_watch_progress("movie:35").is_empty());
    }
}

#[tokio::test]
async fn deleting_an_unregistered_direct_play_still_blocks_cached_peer_only_stops() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let fire = tv(&state, "fire", "Fire");
    let lee = named_profile(&state, "Lee").await;
    let sam = named_profile(&state, "Sam").await;
    assert!(state.hub.set_audience("fire", lee.audience()));
    let lee_play = lan_play(&state, "fire", "movie:35").await;
    lan_play(&state, "fire", "movie:36").await;
    assert!(state.hub.set_audience("fire", sam.audience()));
    legacy_direct_start(&state, &fire, &Uuid::new_v4().to_string()).await;
    report(&state, &fire, "fire", None, "home");
    state
        .db
        .delete_viewer_data(&sam.id, &state.identity_fingerprint())
        .await
        .unwrap();
    assert!(state.hub.set_audience("fire", lee.audience()));
    let late = json!({"media_id":"movie:35","playback_stopped":true});
    let reply = lan_progress(&state, late).await;
    assert_eq!(reply["applied"], false, "{reply}");
    assert!(
        state
            .db
            .playhead_by_playback(&lee_play)
            .await
            .unwrap()
            .unwrap()
            .receipt_at
            .is_none()
    );
    let other = lan_progress(&state, json!({"media_id":"movie:36"})).await;
    assert_eq!(other["applied"], true, "{other}");
    let fresh =
        json!({"media_id":"movie:35","device_id":"fire","playback_id":lee_play,"event_seq":1});
    assert_eq!(lan_progress(&state, fresh).await["applied"], true);
}

#[tokio::test]
async fn undo_cannot_unmute_a_legacy_stop_after_an_overlapping_viewer_is_deleted() {
    for (during_catch, lee_tv) in [(false, "fire"), (true, "fire"), (true, "cast")] {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let fire = tv(&state, "fire", "Fire");
        let _cast = tv(&state, "cast", "Cast");
        let lee = named_profile(&state, "Lee").await;
        let sam = named_profile(&state, "Sam").await;
        assert!(state.hub.set_audience(lee_tv, lee.audience()));
        let id = lan_play(&state, lee_tv, "movie:35").await;
        let key = state
            .db
            .playhead_by_playback(&id)
            .await
            .unwrap()
            .unwrap()
            .key;
        assert!(state.hub.set_audience("fire", sam.audience()));
        legacy_direct_start(&state, &fire, &Uuid::new_v4().to_string()).await;
        report(&state, &fire, "fire", None, "home");
        assert!(state.hub.set_audience("fire", lee.audience()));
        let brain = state.identity_fingerprint();
        if !during_catch {
            state.db.delete_viewer_data(&sam.id, &brain).await.unwrap();
        }
        // The old peer still has Lee's play in RAM. During Catch its only
        // matching SQL claim is retired, since the phone is elsewhere.
        let phone = velvet_db::LeaseOwner {
            device: Some("screen:lan:127.0.0.2".into()),
            peer: Some("127.0.0.2".into()),
            name: "Phone".into(),
        };
        state
            .db
            .acquire_playhead(&key, &phone, "catch", None)
            .await
            .unwrap();
        if during_catch {
            state.db.delete_viewer_data(&sam.id, &brain).await.unwrap();
        }
        let restored = state
            .db
            .restore_previous_playhead("catch")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.playback_id, id);
        let mut state = state;
        for reboot in [false, true] {
            if reboot {
                state = restart(state).await;
            }
            let stop = json!({"media_id":"movie:35","playback_stopped":true});
            let reply = lan_progress(&state, stop).await;
            assert_eq!(
                reply["applied"], false,
                "{lee_tv} during={during_catch} reboot={reboot}: {reply}"
            );
            let stop = json!({"media_id":"movie:35","device_id":"fire","playback_stopped":true});
            assert_eq!(lan_progress(&state, stop).await["applied"], false);
        }
        assert_eq!(state.db.playhead(&key).await.unwrap().unwrap(), restored);
        assert!(state.db.title_watch_progress("movie:35").is_empty());
        let valid = json!({"media_id":"movie:35","device_id":lee_tv,"playback_id":id});
        assert_eq!(lan_progress(&state, valid).await["applied"], true);
        if lee_tv == "fire" {
            // A new personal ID really does supersede the old mute.
            let _fire = tv(&state, "fire", "Fire");
            assert!(state.hub.set_audience("fire", lee.audience()));
            lan_play(&state, "fire", "movie:35").await;
        }
        let named = json!({"media_id":"movie:35","device_id":lee_tv});
        assert_eq!(lan_progress(&state, named).await["applied"], true);
    }
}

#[tokio::test]
async fn legacy_guest_direct_progress_or_outcome_alone_guards_both_report_paths() {
    // A pre-profile Android TV plays a direct URL. No /streams/play, no
    // now-playing state and no second report before Brain restarts.
    for first_outcome in [None, Some(120), Some(2)] {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let _fire = tv(&state, "fire", "Fire");
        let lee = named_profile(&state, "Lee").await;
        state.db.set_profile_default("fire", &lee.id).await.unwrap();
        assert!(state.hub.set_audience("fire", Profile::guest().audience()));
        let direct = json!({"media_id":"movie:35","device_id":"fire"});
        if let Some(seconds) = first_outcome {
            assert_eq!(direct_outcome(&state, seconds).await["recorded"], false);
        } else {
            assert_eq!(
                lan_progress(&state, direct.clone()).await["reason"],
                "guest"
            );
        }
        let state = restart(state).await;
        assert_eq!(
            crate::playhead::tv_viewer(&state, Some("fire")),
            Some(lee.id.clone())
        );
        for report in [direct, json!({"media_id":"movie:35","playback_id":"  "})] {
            let reply = lan_progress(&state, report).await;
            assert_eq!(reply["reason"], "guest", "{reply}");
            assert_eq!(reply["applied"], false);
        }
        let outcome = direct_outcome(&state, 120).await;
        assert_eq!(outcome["reason"], "guest", "{outcome}");
        assert_eq!(outcome["recorded"], false);
        assert!(
            state
                .db
                .release_outcomes("AFTDCT31", &[("a".repeat(40), 0)])
                .await
                .unwrap()
                .is_empty()
        );
        assert!(state.db.title_watch_progress("movie:35").is_empty());
        velvet_db::viewer::scope(lee.id, async {
            assert!(state.db.title_watch_progress("movie:35").is_empty());
        })
        .await;
    }
}

#[tokio::test]
async fn a_direct_guest_report_cannot_replay_the_other_tvs_cached_play() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let _fire = tv(&state, "fire", "Fire");
    lan_play(&state, "cast", MOVIE).await;
    assert!(state.hub.set_audience("fire", Profile::guest().audience()));
    assert_eq!(
        lan_progress(&state, json!({"device_id":"fire"})).await["reason"],
        "guest"
    );
    // Same peer and title. Only the identified TV can still write.
    assert_eq!(lan_progress(&state, json!({})).await["reason"], "guest");
    assert!(state.db.title_watch_progress(MOVIE).is_empty());
    assert_eq!(
        lan_progress(&state, json!({"device_id":"cast"})).await["applied"],
        true
    );
}

#[tokio::test]
async fn anonymous_guest_stop_cannot_borrow_an_overlapping_play_after_catch_and_undo() {
    for during_catch in [false, true] {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let _cast = tv(&state, "cast", "Cast");
        let _fire = tv(&state, "fire", "Fire");
        let lee = named_profile(&state, "Lee").await;
        assert!(state.hub.set_audience("cast", lee.audience()));
        assert!(state.hub.set_audience("fire", Profile::guest().audience()));
        let id = lan_play(&state, "cast", "movie:35").await;
        let key = state
            .db
            .playhead_by_playback(&id)
            .await
            .unwrap()
            .unwrap()
            .key;
        let phone = velvet_db::LeaseOwner {
            device: Some("screen:lan:127.0.0.1".into()),
            peer: Some("127.0.0.1".into()),
            name: "Phone".into(),
        };
        if !during_catch {
            lan_play(&state, "fire", "movie:35").await;
        }
        state
            .db
            .acquire_playhead(&key, &phone, "catch", None)
            .await
            .unwrap();
        if during_catch {
            lan_play(&state, "fire", "movie:35").await;
        }
        let restored = state
            .db
            .restore_previous_playhead("catch")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.playback_id, id);
        let state = restart(state).await;
        let stop = json!({"media_id":"movie:35","playback_stopped":true});
        let reply = lan_progress(&state, stop).await;
        assert_eq!(reply["applied"], false, "during={during_catch}: {reply}");
        assert_eq!(state.db.playhead(&key).await.unwrap().unwrap(), restored);
        // The other TV's explicit identity still disambiguates the peer.
        let normal = json!({"media_id":"movie:35","device_id":"cast","playback_id":id});
        assert_eq!(lan_progress(&state, normal).await["applied"], true);
    }
}

#[tokio::test]
async fn legacy_guest_does_not_become_everyone_or_the_tv_default_after_restart() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let _fire = tv(&state, "fire", "Fire");
    let profile = named_profile(&state, "Lee").await;
    state
        .db
        .set_profile_default("fire", &profile.id)
        .await
        .unwrap();
    assert!(state.hub.set_audience("fire", Profile::guest().audience()));
    let guest = lan_play(&state, "fire", "movie:35").await;
    let state = restart(state).await;
    assert!(!state.watch.guest_play(&guest));
    for extra in [
        json!({"media_id":"movie:35"}),
        json!({"media_id":"movie:35","device_id":"fire"}),
        json!({"media_id":"movie:35","playback_id":"  ","playback_stopped":true}),
    ] {
        let reply = lan_progress(&state, extra).await;
        assert_eq!(reply["reason"], "guest", "{reply}");
        assert_eq!(reply["applied"], false);
    }
    assert!(state.db.title_watch_progress("movie:35").is_empty());
    velvet_db::viewer::scope(profile.id.clone(), async {
        assert!(state.db.title_watch_progress("movie:35").is_empty());
    })
    .await;

    // Another TV sharing the peer still works, as does a known legacy play.
    assert_eq!(
        lan_progress(&state, json!({"device_id":"cast"})).await["applied"],
        true
    );
    lan_play(&state, "cast", "movie:36").await;
    assert_eq!(
        lan_progress(&state, json!({"media_id":"movie:36"})).await["applied"],
        true
    );
    assert_eq!(
        lan_progress(&state, json!({"media_id":"movie:35"})).await["applied"],
        false
    );

    // A fresh play in the same room can resume, with or without device_id.
    let personal = lan_play(&state, "fire", "movie:35").await;
    for extra in [
        json!({"media_id":"movie:35"}),
        json!({"media_id":"movie:35","device_id":"fire"}),
    ] {
        assert_eq!(lan_progress(&state, extra).await["applied"], true);
    }
    assert!(state.db.title_watch_progress("movie:35").is_empty());
    velvet_db::viewer::scope(profile.id, async {
        assert_eq!(
            state.db.title_watch_progress("movie:35")[0].position_secs,
            1200.0
        );
    })
    .await;
    let sequenced =
        json!({"media_id":"movie:35","device_id":"fire","playback_id":personal,"event_seq":3});
    assert_eq!(lan_progress(&state, sequenced).await["applied"], true);
    assert_eq!(
        lan_progress(&state, json!({"media_id":"movie:35"})).await["reason"],
        "stale"
    );
}

#[tokio::test]
async fn only_a_successful_legacy_guest_switch_guards_a_play_across_restart() {
    check_legacy_guest_switch(true, false).await;
    check_legacy_guest_switch(false, false).await;
    check_legacy_guest_switch(false, true).await;
}

async fn check_legacy_guest_switch(reports_playback_id: bool, via_lee: bool) {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let fire = tv(&state, "fire", "Fire");
    let id = lan_play(&state, "fire", MOVIE).await;
    report(
        &state,
        &fire,
        "fire",
        Some(now_playing(
            100.0,
            reports_playback_id.then_some(id.as_str()),
            false,
        )),
        "player",
    );
    let switch = |headers| {
        super::set_audience(
            super::State(state.clone()),
            None,
            super::AxumPath("fire".to_owned()),
            headers,
            super::Json(serde_json::from_value(json!({"audience":{"kind":"guest"}})).unwrap()),
        )
    };
    let mut scoped = HeaderMap::new();
    scoped.insert("x-velvet-profile", "household".parse().unwrap());
    assert!(matches!(switch(scoped).await, Err(err) if err.status() == StatusCode::CONFLICT));
    assert_eq!(
        lan_progress(&state, json!({"device_id":"fire"})).await["applied"],
        true
    );
    if via_lee {
        // Everyone still owns the play. A temporary name changes the
        // audience but has no lease from which to recover this TV's peer.
        let _ = super::set_audience(
            super::State(state.clone()),
            None,
            super::AxumPath("fire".to_owned()),
            HeaderMap::new(),
            super::Json(
                serde_json::from_value(json!({"audience":{"kind":"viewer","name":"Lee"}})).unwrap(),
            ),
        )
        .await
        .map_err(|err| err.status())
        .unwrap();
        assert_eq!(
            crate::playhead::tv_viewer(&state, Some("fire")).as_deref(),
            Some("viewer:lee")
        );
    }
    assert!(switch(HeaderMap::new()).await.is_ok());
    if !reports_playback_id {
        // Even a recovery from the live play cache is muted when the
        // legacy TV gave the hub no ID in its now-playing state.
        assert_eq!(
            lan_progress(&state, json!({"position_secs":1700.0})).await["reason"],
            "guest"
        );
        assert_eq!(stored_position(&state).await, 1200.0);
    }
    // In the ID-bearing case there was no Guest report before restart.
    // The old lease cannot authorize an anonymous Guest update.
    let state = restart(state).await;
    for extra in [
        json!({"position_secs":1800.0}),
        json!({"device_id":"fire","position_secs":1800.0}),
    ] {
        assert_eq!(lan_progress(&state, extra).await["reason"], "guest");
    }
    assert_eq!(stored_position(&state).await, 1200.0);
    let identified = json!({"device_id":"fire","playback_id":id,"event_seq":1});
    assert_eq!(lan_progress(&state, identified).await["applied"], true);
    lan_play(&state, "fire", MOVIE).await;
    assert_eq!(lan_progress(&state, json!({})).await["applied"], true);
}

#[tokio::test]
async fn legacy_progress_recovers_the_original_viewer_by_tv_or_peer_after_restart() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let _fire = tv(&state, "fire", "Fire");
    let lee = named_profile(&state, "Lee").await;
    let sam = named_profile(&state, "Sam").await;
    state.db.set_profile_default("fire", &lee.id).await.unwrap();
    assert!(state.hub.set_audience("fire", sam.audience()));
    // A same-owner replay leaves a retired ID, not a second possible viewer.
    lan_play(&state, "fire", "movie:34").await;
    let id = lan_play(&state, "fire", "movie:34").await;
    let state = restart(state).await;
    assert_eq!(
        crate::playhead::tv_viewer(&state, Some("fire")),
        Some(lee.id.clone())
    );
    let reports = [
        json!({"media_id":"movie:34","device_id":"fire","position_secs":1300.0}),
        json!({"media_id":"movie:34","position_secs":1400.0}),
    ];
    for report in &reports {
        let reply = lan_progress(&state, report.clone()).await;
        assert_eq!(reply["applied"], true, "{reply}");
        velvet_db::viewer::scope(sam.id.clone(), async {
            assert_eq!(
                state.db.title_watch_progress("movie:34")[0].position_secs,
                report["position_secs"].as_f64().unwrap()
            );
        })
        .await;
    }
    // Even a zero-based sequence floor must survive an anonymous replay.
    let sequenced = json!({"media_id":"movie:34","device_id":"fire","playback_id":id,
        "event_seq":0,"position_secs":1500.0});
    assert_eq!(lan_progress(&state, sequenced).await["applied"], true);
    for report in &reports {
        assert_eq!(
            lan_progress(&state, report.clone()).await["reason"],
            "stale"
        );
    }
    // Same device and title, two viewers. Neither the default nor the
    // most recent play can distinguish an anonymous packet from Sam's.
    let newer = lan_play(&state, "fire", "movie:34").await;
    let state = restart(state).await;
    for report in reports {
        assert_eq!(
            lan_progress(&state, report).await["reason"],
            "profile_changed"
        );
    }
    assert!(state.db.title_watch_progress("movie:34").is_empty());
    velvet_db::viewer::scope(lee.id, async {
        assert!(state.db.title_watch_progress("movie:34").is_empty());
    })
    .await;
    velvet_db::viewer::scope(sam.id, async {
        assert_eq!(
            state.db.title_watch_progress("movie:34")[0].position_secs,
            1500.0
        );
    })
    .await;
    let identified = json!({"media_id":"movie:34","device_id":"fire","playback_id":newer});
    assert_eq!(lan_progress(&state, identified).await["applied"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undo_gives_the_playhead_back_and_guest_night_saves_nothing_until_the_tv_sleeps() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, _) = cdn().await;
    let mut lr = tv(&state, "tv-lr", "Living Room");
    let (_, play) = post(
        &client,
        format!("{base}/api/v1/streams/play"),
        json!({"media_id": MOVIE, "direct_url": "https://x.example/a.mkv", "device_id": "tv-lr"}),
    )
    .await;
    let tv_id = play["playback_id"].as_str().unwrap().to_string();
    // The first play announces its owner too.
    assert_eq!(moved_to(&mut lr.rx, &tv_id).await["epoch"], 1);
    state.watch.remember_source(SourceRecord::new(
        tv_id.clone(),
        print,
        Vec::new(),
        None,
        None,
        None,
        None,
        (Some(MOVIE.into()), None, None),
    ));
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(600.0, Some(&tv_id), false)),
        "player",
    );

    let (_, plan) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "catch", "from": "tv-lr"}),
    )
    .await;
    let (_, commit) = post(
        &client,
        format!(
            "{base}/api/v1/plans/{}/commit",
            plan["plan_id"].as_str().unwrap()
        ),
        json!({}),
    )
    .await;
    let sid = commit["watch"]["sid"].as_str().unwrap().to_string();
    post(
        &client,
        format!("{base}/api/v1/watch/{sid}/claim"),
        json!({"position_secs": 595.0}),
    )
    .await;
    next_of(&mut lr.rx, "playback_control").await;

    // Undo inside the toast: the TV owns it again under its own id, and resumes.
    let (status, undone) = post(
        &client,
        format!("{base}/api/v1/watch/{sid}/release"),
        json!({"undo": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{undone}");
    assert_eq!(undone["lease"]["playback_id"], tv_id.as_str());
    let moved = moved_to(&mut lr.rx, &tv_id).await;
    assert_eq!(moved["owner_device"], "tv-lr");
    assert_eq!(moved["epoch"], 3, "catch then undo: two changes of hands");
    let resume = next_of(&mut lr.rx, "playback_control").await;
    assert_eq!(resume["action"], "play");
    let (_, applied) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(
            610.0,
            json!({"playback_id": tv_id, "event_seq": 5, "device_id": "tv-lr"}),
        ),
    )
    .await;
    assert_eq!(applied["applied"], true);
    assert!(
        state.watch.session(&sid).is_none(),
        "release ends the phone's session"
    );

    // Guest night on the TV: nothing tonight is saved to history.
    let (status, _) = post(
        &client,
        format!("{base}/api/v1/devices/tv-lr/audience"),
        json!({"audience": {"kind": "guest"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        state.hub.device("tv-lr").unwrap().audience.unwrap().kind,
        velvet_proto::AudienceKind::Guest
    );
    let (_, guest) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(
            900.0,
            json!({"playback_id": tv_id, "event_seq": 6, "device_id": "tv-lr"}),
        ),
    )
    .await;
    assert_eq!(guest["applied"], false);
    assert_eq!(guest["reason"], "guest");
    assert_eq!(stored_position(&state).await, 610.0);
    // The TV sleeps: Guest night ends, and a sleeping TV cannot be given an audience.
    state.hub.disconnect(lr.conn);
    assert!(state.hub.device("tv-lr").unwrap().audience.is_none());
    let (status, _) = post(
        &client,
        format!("{base}/api/v1/devices/tv-lr/audience"),
        json!({"audience": {"kind": "guest"}}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, applied) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(
            905.0,
            json!({"playback_id": tv_id, "event_seq": 7, "device_id": "tv-lr"}),
        ),
    )
    .await;
    assert_eq!(applied["applied"], true);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn tonight_decays_at_four_in_the_morning() {
    use chrono::{Local, TimeZone};
    let at = |d: u32, h: u32, m: u32| {
        Local
            .with_ymd_and_hms(2026, 12, d, h, m, 0)
            .single()
            .unwrap()
    };
    assert!(!crate::remote::audience_expired(at(1, 21, 0), at(2, 3, 59)));
    assert!(crate::remote::audience_expired(at(1, 21, 0), at(2, 4, 0)));
    assert!(!crate::remote::audience_expired(at(2, 1, 0), at(2, 3, 0)));
    assert!(crate::remote::audience_expired(at(2, 1, 0), at(2, 4, 30)));
    assert!(!crate::remote::audience_expired(at(2, 5, 0), at(2, 23, 0)));
}

fn direct_session(state: &BrainState, print: &str) -> Arc<crate::watch::Session> {
    state
        .watch
        .create_session(NewSession {
            source: SourceRecord::new(
                "src-1".into(),
                print.into(),
                Vec::new(),
                Some("print.mkv".into()),
                Some(256 * 1024),
                None,
                None,
                (Some(MOVIE.into()), None, None),
            ),
            plan: LanePlan {
                lane: Lane::Direct {
                    via: DirectVia::Brain,
                },
                handoff_reason: None,
                truth: "Same print".into(),
                print: "1080p".into(),
                mime: None,
            },
            keyframes_ms: None,
            cue_index: None,
            start_secs: 0.0,
            meta: SessionMeta {
                title: "The Matrix".into(),
                media_id: MOVIE.into(),
                ..Default::default()
            },
            owner_principal: "lan:127.0.0.1".into(),
            playback_id: "pb-direct".into(),
            audio_channels: None,
            debrid_lease: None,
            addon_hold: None,
        })
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn media_needs_the_session_capability_and_tickets_only_open_the_file() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, bytes) = cdn().await;
    let session = direct_session(&state, &print);
    let sid = session.sid.clone();
    let file = format!("{base}/api/v1/watch/{sid}/file");
    let cap = session.capability().to_string();
    let wire = session.wire();
    assert!(
        wire.url.as_deref().unwrap().contains("/file?c="),
        "the capability rides in the query"
    );
    assert!(
        !wire.url.as_deref().unwrap().contains(&print),
        "the upstream never reaches the client"
    );

    // No capability, a wrong one, another session's: all look like nothing is there.
    assert_eq!(
        client.get(&file).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(format!("{file}?c=nope"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(format!("{base}/api/v1/watch/feedface/file?c={cap}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    // With it: ranged, private, never cached, no Referer onward.
    let reply = client
        .get(format!("{file}?c={cap}"))
        .header(header::RANGE, "bytes=100-199")
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(reply.headers()["referrer-policy"], "no-referrer");
    assert_eq!(
        reply.headers()[header::CONTENT_RANGE],
        "bytes 100-199/262144"
    );
    assert_eq!(reply.bytes().await.unwrap().as_ref(), &bytes[100..200]);
    assert!(
        session.bytes_served() >= 100,
        "media bytes renew the idle clock"
    );
    let head = client.head(format!("{file}?c={cap}")).send().await.unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(head.headers()[header::CONTENT_LENGTH], "262144");
    let past = client
        .get(format!("{file}?c={cap}"))
        .header(header::RANGE, "bytes=999999-")
        .send()
        .await
        .unwrap();
    assert_eq!(past.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let multi = client
        .get(format!("{file}?c={cap}"))
        .header(header::RANGE, "bytes=0-1,5-9")
        .send()
        .await
        .unwrap();
    assert_eq!(multi.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    // The cookie works as well as the query (and is minted only through the bearer route).
    let lease = client
        .post(format!("{base}/api/v1/watch/{sid}/lease"))
        .send()
        .await
        .unwrap();
    assert_eq!(lease.status(), StatusCode::NO_CONTENT);
    let cookie = lease.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
            && cookie.contains(&format!("Path=/api/v1/watch/{sid}/"))
    );
    let pair = cookie.split(';').next().unwrap().to_string();
    let with_cookie = client
        .get(&file)
        .header(header::COOKIE, pair)
        .header(header::RANGE, "bytes=0-9")
        .send()
        .await
        .unwrap();
    assert_eq!(with_cookie.status(), StatusCode::PARTIAL_CONTENT);

    // A hand-off ticket: replayable ranges on /file, nothing else, revocable.
    let (status, ticket) = post(
        &client,
        format!("{base}/api/v1/watch/{sid}/handoff"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let url = ticket["url"].as_str().unwrap();
    assert!(
        url.starts_with(&format!("/api/v1/watch/{sid}/file?c=")),
        "the ticket lives in the query, never the path"
    );
    assert!(
        ticket["players"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p.as_str().unwrap().starts_with("infuse://"))
    );
    let ticketed = format!("{base}{url}");
    for _ in 0..2 {
        let r = client
            .get(&ticketed)
            .header(header::RANGE, "bytes=10-19")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::PARTIAL_CONTENT);
    }
    let t = url.split("c=").nth(1).unwrap();
    assert_eq!(
        client
            .get(format!("{base}/api/v1/watch/{sid}/index.m3u8?c={t}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(format!("{base}/api/v1/watch/{sid}/subs/0.vtt?c={t}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let (status, _) = post(
        &client,
        format!("{base}/api/v1/watch/{sid}/handoff/revoke"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        client.get(&ticketed).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(format!("{file}?c={cap}"))
            .header(header::RANGE, "bytes=0-0")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PARTIAL_CONTENT,
        "revoking tickets leaves the session"
    );

    // Path traversal and odd names never reach the scratch directory.
    for path in [
        format!("seg/..%2F..%2Fetc%2Fpasswd?c={cap}"),
        format!("seg/1.m4s.tmp?c={cap}"),
        format!("seg/-1.m4s?c={cap}"),
        format!("ev/..%2F1/0.m4s?c={cap}"),
        format!("ev/1/..%2F..%2Findex.m3u8?c={cap}"),
        format!("subs/..%2F0.vtt?c={cap}"),
        format!("subs/9999.vtt?c={cap}"),
    ] {
        let status = client
            .get(format!("{base}/api/v1/watch/{sid}/{path}"))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }

    // Ending the session kills every capability.
    let (status, _) = post(&client, format!("{base}/api/v1/watch/{sid}/end"), json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        client
            .get(format!("{file}?c={cap}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_catch_never_relays_a_client_supplied_url() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let lr = tv(&state, "tv-lr", "Living Room");
    // The TV played a URL a client handed it: the brain mints a lease but keeps no source.
    let (_, play) = post(&client, format!("{base}/api/v1/streams/play"), json!({"media_id": MOVIE, "direct_url": "http://169.254.169.254/latest/meta-data", "device_id": "tv-lr"})).await;
    let tv_id = play["playback_id"].as_str().unwrap().to_string();
    assert!(state.watch.source(&tv_id).is_none());
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(60.0, Some(&tv_id), false)),
        "player",
    );
    let (_, plan) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "catch", "from": "tv-lr"}),
    )
    .await;
    assert_eq!(plan["preview"]["lane"], "unavailable");
    let (status, refused) = post(
        &client,
        format!(
            "{base}/api/v1/plans/{}/commit",
            plan["plan_id"].as_str().unwrap()
        ),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(state.watch.session_count(), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plans_are_idempotent_replayable_and_refuse_stale_commits() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let mut lr = tv(&state, "tv-lr", "Living Room");
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(100.0, Some("p"), false)),
        "player",
    );

    // The same request under the same key is the same plan; a different one is refused.
    let stop = json!({"intent": "stop", "to": "tv-lr", "idempotency_key": "stop-1"});
    let (_, a) = post(&client, format!("{base}/api/v1/plans"), stop.clone()).await;
    let (_, again) = post(&client, format!("{base}/api/v1/plans"), stop.clone()).await;
    assert_eq!(a["plan_id"], again["plan_id"]);
    assert_eq!(a["effects"][0], "Stops Living Room");
    let (status, clash) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "stop", "to": "tv-bedroom", "idempotency_key": "stop-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{clash}");
    let (status, _) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "stop", "to": "tv-lr", "idempotency_key": "x".repeat(129)}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Commit: dispatched after the commit, confirmed by the TV within 8 s.
    let plan_id = a["plan_id"].as_str().unwrap().to_string();
    let hub_state = state.clone();
    let conn = lr.conn;
    let mut rx = std::mem::replace(&mut lr.rx, mpsc::channel(1).1);
    let confirmer = tokio::spawn(async move {
        let stop = next_of(&mut rx, "playback_control").await;
        assert_eq!(stop["action"], "stop");
        hub_state.hub.handle_event(
            conn,
            RemoteEvent::DeviceState {
                device_id: "tv-lr".into(),
                device_name: "Living Room".into(),
                screen: "home".into(),
                now_playing: None,
                telemetry: None,
            },
        );
        rx
    });
    let (status, committed) = post(
        &client,
        format!("{base}/api/v1/plans/{plan_id}/commit"),
        json!({"idempotency_key": "stop-1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(committed["state"], "confirmed");
    lr.rx = confirmer.await.unwrap();
    // A retry replays: same command, nothing sent twice.
    let (_, replay) = post(
        &client,
        format!("{base}/api/v1/plans/{plan_id}/commit"),
        json!({"idempotency_key": "stop-1"}),
    )
    .await;
    assert_eq!(replay["command_id"], committed["command_id"]);
    assert_eq!(replay["replayed"], true);
    assert!(
        lr.rx
            .try_recv()
            .map_or(true, |m| !m.contains("playback_control"))
    );
    let status_reply: Value = client
        .get(format!("{base}/api/v1/plans/{plan_id}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_reply["state"], "committed");
    assert_eq!(status_reply["commit_state"], "confirmed");
    let (status, _) = post(
        &client,
        format!("{base}/api/v1/plans/{plan_id}/commit"),
        json!({"idempotency_key": "other"}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a different key is a different request"
    );

    // The room moved between plan and commit: 409 with the difference, nothing sent.
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(5.0, Some("q"), false)),
        "player",
    );
    let (_, b) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "stop", "to": "tv-lr"}),
    )
    .await;
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(5.0, Some("r"), false)),
        "player",
    );
    let (status, stale) = post(
        &client,
        format!(
            "{base}/api/v1/plans/{}/commit",
            b["plan_id"].as_str().unwrap()
        ),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(stale["state"], "stale");
    assert!(
        stale["diff"][0]
            .as_str()
            .unwrap()
            .contains("changed what it is showing"),
        "{stale}"
    );

    // Plans belong to their principal; unknown ones are simply not there.
    assert_eq!(
        client
            .get(format!("{base}/api/v1/plans/nope"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    // An offline TV: the plan says so, and the commit sends nothing.
    let (_, off) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "play", "to": "tv-attic", "media": {"media_id": MOVIE}}),
    )
    .await;
    assert_eq!(off["preconditions"]["online"], false);
    assert_eq!(off["effects"][0], "The TV is off");
    let (_, sent) = post(
        &client,
        format!(
            "{base}/api/v1/plans/{}/commit",
            off["plan_id"].as_str().unwrap()
        ),
        json!({}),
    )
    .await;
    assert_eq!(sent["state"], "stale");
    let _ = std::fs::remove_dir_all(dir);
}

// ---------------------------------------------------------------- governor sign-off fixes

async fn post_raw(
    client: &reqwest::Client,
    url: String,
    body: Value,
    bearer: Option<&str>,
) -> (StatusCode, reqwest::header::HeaderMap, Value) {
    let mut request = client.post(url).json(&body);
    if let Some(token) = bearer {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let value = response.json::<Value>().await.unwrap_or(Value::Null);
    (status, headers, value)
}

/// Capability-bearing replies are never cached and never leak a Referer.
fn assert_private(headers: &reqwest::header::HeaderMap, what: &str) {
    assert_eq!(
        headers
            .get(header::CACHE_CONTROL)
            .map(|v| v.to_str().unwrap()),
        Some("private, no-store"),
        "{what}"
    );
    assert_eq!(
        headers.get("referrer-policy").map(|v| v.to_str().unwrap()),
        Some("no-referrer"),
        "{what}"
    );
}

/// No `kind` message reaches the TV within `ms`.
async fn none_of(rx: &mut mpsc::Receiver<String>, kind: &str, ms: u64) {
    let found = tokio::time::timeout(Duration::from_millis(ms), async {
        loop {
            let Some(raw) = rx.recv().await else {
                return false;
            };
            let value: Value = serde_json::from_str(&raw).unwrap();
            if value["type"] == kind {
                return true;
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(!found, "unexpected {kind}");
}

fn playing(
    media_id: &str,
    season: Option<u16>,
    episode: Option<u16>,
    playback_id: Option<&str>,
) -> NowPlayingState {
    NowPlayingState {
        media_id: media_id.into(),
        season,
        episode,
        ..now_playing(600.0, playback_id, false)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tv_credentials_only_act_on_their_own_room() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let code = crate::identity::load_tv_pair_code(&dir).unwrap();
    let token = state
        .exchange_pairing(
            "127.0.0.1".parse().unwrap(),
            &code,
            "Living Room",
            velvet_db::EnrolledRole::Tv("tv-lr".into()),
        )
        .await
        .unwrap();
    let lr = tv(&state, "tv-lr", "Living Room");
    let den = tv(&state, "tv-den", "Den");
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(100.0, Some("p-lr"), false)),
        "player",
    );
    report(
        &state,
        &den,
        "tv-den",
        Some(now_playing(100.0, Some("p-den"), false)),
        "player",
    );
    let t = Some(token.as_str());
    for body in [
        json!({"intent": "stop", "to": "tv-den"}),
        json!({"intent": "play", "to": "tv-den", "media": {"media_id": MOVIE}}),
        json!({"intent": "throw", "to": "tv-den", "media": {"media_id": MOVIE}}),
        json!({"intent": "catch", "from": "tv-den"}),
    ] {
        let (status, _, reply) =
            post_raw(&client, format!("{base}/api/v1/plans"), body.clone(), t).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body} → {reply}");
    }
    let (status, _, _) = post_raw(
        &client,
        format!("{base}/api/v1/devices/tv-den/audience"),
        json!({"audience": {"kind": "guest"}}),
        t,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a TV can't set another room's audience"
    );
    assert!(state.hub.device("tv-den").unwrap().audience.is_none());
    // Its own room is fine.
    let (status, _, own) = post_raw(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "stop", "to": "tv-lr"}),
        t,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{own}");
    let (status, _, _) = post_raw(
        &client,
        format!("{base}/api/v1/devices/tv-lr/audience"),
        json!({"audience": {"kind": "guest"}}),
        t,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // A plan another caller made for the den is not the TV's to commit or read: refused
    // as another room's (403) before ownership is looked at, never a bare 404.
    let (_, _, den_plan) = post_raw(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "stop", "to": "tv-den"}),
        None,
    )
    .await;
    let den_id = den_plan["plan_id"].as_str().unwrap();
    let (status, headers, reply) = post_raw(
        &client,
        format!("{base}/api/v1/plans/{den_id}/commit"),
        json!({}),
        t,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reply}");
    assert_private(&headers, "cross-room commit");
    let read = client
        .get(format!("{base}/api/v1/plans/{den_id}"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::FORBIDDEN);
    assert_private(read.headers(), "cross-room status");
    assert!(
        state
            .db
            .get_plan(den_id)
            .await
            .unwrap()
            .unwrap()
            .command_id
            .is_none(),
        "nothing was committed"
    );
    // A plan in its own room that another caller made is simply not found.
    let (_, _, lr_plan) = post_raw(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "stop", "to": "tv-lr"}),
        None,
    )
    .await;
    let lr_id = lr_plan["plan_id"].as_str().unwrap();
    let (status, headers, _) = post_raw(
        &client,
        format!("{base}/api/v1/plans/{lr_id}/commit"),
        json!({}),
        t,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_private(&headers, "foreign plan");
    // A bad bearer is refused before any route runs, and that 401 is private too.
    let (status, headers, _) = post_raw(
        &client,
        format!("{base}/api/v1/plans/{den_id}/commit"),
        json!({}),
        Some("not-a-token"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_private(&headers, "401 commit");
    let denied = client
        .get(format!("{base}/api/v1/watch/feedface"))
        .bearer_auth("not-a-token")
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    assert_private(denied.headers(), "401 watch");
    let (status, headers, _) = post_raw(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "stop", "to": "tv-lr"}),
        Some("not-a-token"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_private(&headers, "401 plans");
    let _ = std::fs::remove_dir_all(dir);
}

/// A commit whose request is cancelled while it waits for the room's commit lock still
/// runs to completion once the lock frees: committed, dispatched and its result stored
/// (the lock, the transaction and the dispatch are one detached task).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_commit_request_still_commits_dispatches_and_records() {
    use axum::Extension;
    use axum::extract::{ConnectInfo, Path, State};
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let mut lr = tv(&state, "tv-lr", "Living Room");
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(100.0, Some("p1"), false)),
        "player",
    );
    let (status, plan) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "stop", "to": "tv-lr"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    let plan_id = plan["plan_id"].as_str().unwrap().to_string();

    let held = state.hub.commit_lock("tv-lr").lock_owned().await;
    let handler = super::super::plans::commit_plan(
        State(state.clone()),
        None,
        Some(Extension(ConnectInfo("127.0.0.1:5555".parse().unwrap()))),
        HeaderMap::new(),
        Path(plan_id.clone()),
        None,
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(200), handler)
            .await
            .is_err(),
        "the request is cancelled mid-wait"
    );
    assert!(
        state
            .db
            .get_plan(&plan_id)
            .await
            .unwrap()
            .unwrap()
            .command_id
            .is_none(),
        "nothing committed while the lock is held"
    );
    drop(held);

    let control = next_of(&mut lr.rx, "playback_control").await;
    assert_eq!(
        control["action"], "stop",
        "the dispatch ran with nobody waiting for it"
    );
    report(&state, &lr, "tv-lr", None, "home");
    let recorded = async {
        loop {
            let stored = state.db.get_plan(&plan_id).await.unwrap().unwrap();
            if stored.result_json.is_some() {
                return stored;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let stored = tokio::time::timeout(Duration::from_secs(10), recorded)
        .await
        .expect("the result is stored");
    assert_eq!(stored.commit_state.as_deref(), Some("confirmed"));
    let _ = std::fs::remove_dir_all(dir);
}

/// A throw that also hands the TV its audience: the audience change moves the room, so the
/// confirmation baseline is taken after it, and a TV already showing the title confirms
/// only with a fresh `playback_id` (the play it was sent), never on the spot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_throw_confirms_only_on_the_tvs_new_play_not_on_its_own_audience_change() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, _) = cdn().await;
    let mut lr = tv(&state, "tv-lr", "Living Room");
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(100.0, Some("p1"), false)),
        "player",
    );
    assert!(state.hub.set_audience(
        "tv-lr",
        velvet_proto::Audience {
            profile_id: None,
            kind: velvet_proto::AudienceKind::Guest,
            name: None
        }
    ));
    let session = direct_session(&state, &print);
    let (status, plan) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "throw", "to": "tv-lr", "session": session.sid}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    let plan_id = plan["plan_id"].as_str().unwrap().to_string();
    let hub_state = state.clone();
    let conn = lr.conn;
    let mut rx = std::mem::replace(&mut lr.rx, mpsc::channel(1).1);
    let responder = tokio::spawn(async move {
        next_of(&mut rx, "play_media").await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        report(
            &hub_state,
            &Tv { conn, rx },
            "tv-lr",
            Some(now_playing(4.0, Some("p2"), false)),
            "player",
        );
    });
    let started = std::time::Instant::now();
    let (status, committed) = post(
        &client,
        format!("{base}/api/v1/plans/{plan_id}/commit"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(committed["state"], "confirmed");
    assert!(
        started.elapsed() >= Duration::from_millis(550),
        "confirmed before the TV played it: {:?}",
        started.elapsed()
    );
    assert!(
        state.hub.device("tv-lr").unwrap().audience.is_none(),
        "the TV took the session's audience"
    );
    responder.await.unwrap();
    assert!(state.watch.end_session(&session.sid).await);
    let (status, replay) = post(
        &client,
        format!("{base}/api/v1/plans/{plan_id}/commit"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["replayed"], true);
    assert_eq!(replay["command_id"], committed["command_id"]);
    let _ = std::fs::remove_dir_all(dir);
}

/// A play of a native anime franchise id at spine season N confirms when the TV reports the
/// spine's Nth part under its own wire unit (`al:<id>` or `work:<id>`, wire season 1, the
/// planned episode; a film part with neither).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_anime_play_by_franchise_season_confirms_on_the_mapped_wire_unit() {
    use velvet_proto::works::{
        EdgeKind, EntityAlias, EntityEdge, EntityKind, WorkDomain, WorkRecord,
    };
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let work = |kind, title: &str| WorkRecord::new(kind, WorkDomain::Anime, title);
    let franchise = state
        .db
        .create_work(&work(EntityKind::Franchise, "Saga"))
        .await
        .unwrap();
    let cour1 = state
        .db
        .create_work(&work(EntityKind::Cour, "Saga Part 1"))
        .await
        .unwrap();
    let film = state
        .db
        .create_work(&work(EntityKind::Movie, "Saga the Movie"))
        .await
        .unwrap();
    let cour2 = state
        .db
        .create_work(&work(EntityKind::Cour, "Saga Part 2"))
        .await
        .unwrap();
    for (w, ordinal) in [(cour1, 1), (film, 2), (cour2, 3)] {
        state
            .db
            .upsert_edge(
                &EntityEdge::between_works(w, EdgeKind::PartOfFranchise, franchise)
                    .with_ordinal(ordinal),
            )
            .await
            .unwrap();
    }
    state
        .db
        .upsert_edge(&EntityEdge::between_works(film, EdgeKind::SequelTo, cour1))
        .await
        .unwrap();
    state
        .db
        .upsert_edge(&EntityEdge::between_works(cour2, EdgeKind::SequelTo, film))
        .await
        .unwrap();
    state
        .db
        .upsert_alias(&EntityAlias::new("anilist", "anime", "111", cour1))
        .await
        .unwrap();
    state
        .db
        .upsert_alias(&EntityAlias::new("anilist", "anime", "222", cour2))
        .await
        .unwrap();

    let mut lr = tv(&state, "tv-lr", "Living Room");
    report(&state, &lr, "tv-lr", None, "home");
    let cases = [
        (
            json!({"media_id": "al:111", "season": 3, "episode": 4}),
            playing("al:222", Some(1), Some(4), Some("p-cour2")),
        ),
        (
            json!({"media_id": format!("work:{cour1}"), "season": 2, "episode": 1}),
            playing(&format!("work:{film}"), None, None, Some("p-film")),
        ),
    ];
    for (media, wire) in cases {
        let (status, plan) = post(
            &client,
            format!("{base}/api/v1/plans"),
            json!({"intent": "play", "to": "tv-lr", "media": media}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        let plan_id = plan["plan_id"].as_str().unwrap().to_string();
        let hub_state = state.clone();
        let conn = lr.conn;
        let mut rx = std::mem::replace(&mut lr.rx, mpsc::channel(1).1);
        let (want_id, want_season, want_ep) = (wire.media_id.clone(), wire.season, wire.episode);
        let responder = tokio::spawn(async move {
            let sent = next_of(&mut rx, "play_media").await;
            let tv = Tv { conn, rx };
            report(&hub_state, &tv, "tv-lr", Some(wire), "player");
            (sent, tv.rx)
        });
        let started = std::time::Instant::now();
        let (status, committed) = post(
            &client,
            format!("{base}/api/v1/plans/{plan_id}/commit"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{committed}");
        assert_eq!(committed["state"], "confirmed", "{media}");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{media} waited for a confirmation that came at once"
        );
        let (sent, rx) = responder.await.unwrap();
        assert_eq!(
            sent["media_id"], want_id,
            "cold TVs receive the resolved part's wire media_id directly"
        );
        assert_eq!(sent["season"].as_u64(), want_season.map(u64::from));
        assert_eq!(sent["episode"].as_u64(), want_ep.map(u64::from));
        lr.rx = rx;
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Throwing a caught anime part back to the TV preserves that part's wire coordinates
/// (`al:222` S1E4) instead of mapping wire season 1 to franchise position 1 (`al:111`),
/// and refuses confirmation from the wrong part. A direct play naming `al:222` S1E4 also
/// stays on `al:222`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn throwing_a_caught_anime_part_preserves_its_wire_unit_for_dispatch_and_confirmation() {
    use velvet_proto::works::{
        EdgeKind, EntityAlias, EntityEdge, EntityKind, WorkDomain, WorkRecord,
    };
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, _) = cdn().await;
    let work = |kind, title: &str| WorkRecord::new(kind, WorkDomain::Anime, title);
    let franchise = state
        .db
        .create_work(&work(EntityKind::Franchise, "Saga"))
        .await
        .unwrap();
    let cour1 = state
        .db
        .create_work(&work(EntityKind::Cour, "Saga Part 1"))
        .await
        .unwrap();
    let film = state
        .db
        .create_work(&work(EntityKind::Movie, "Saga the Movie"))
        .await
        .unwrap();
    let cour2 = state
        .db
        .create_work(&work(EntityKind::Cour, "Saga Part 2"))
        .await
        .unwrap();
    for (w, ordinal) in [(cour1, 1), (film, 2), (cour2, 3)] {
        state
            .db
            .upsert_edge(
                &EntityEdge::between_works(w, EdgeKind::PartOfFranchise, franchise)
                    .with_ordinal(ordinal),
            )
            .await
            .unwrap();
    }
    state
        .db
        .upsert_edge(&EntityEdge::between_works(film, EdgeKind::SequelTo, cour1))
        .await
        .unwrap();
    state
        .db
        .upsert_edge(&EntityEdge::between_works(cour2, EdgeKind::SequelTo, film))
        .await
        .unwrap();
    state
        .db
        .upsert_alias(&EntityAlias::new("anilist", "anime", "111", cour1))
        .await
        .unwrap();
    state
        .db
        .upsert_alias(&EntityAlias::new("anilist", "anime", "222", cour2))
        .await
        .unwrap();

    let mut lr = tv(&state, "tv-lr", "Living Room");
    let (status, play) = post(
        &client,
        format!("{base}/api/v1/streams/play"),
        json!({"media_id": "al:222", "season": 1, "episode": 4, "direct_url": "https://cdn.example/c2e4.mkv", "device_id": "tv-lr"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{play}");
    let tv_id = play["playback_id"].as_str().unwrap().to_string();
    state.watch.remember_source(SourceRecord::new(
        tv_id.clone(),
        print,
        Vec::new(),
        Some("c2e4.mkv".into()),
        None,
        None,
        None,
        (Some("al:222".into()), Some(1), Some(4)),
    ));
    report(
        &state,
        &lr,
        "tv-lr",
        Some(playing("al:222", Some(1), Some(4), Some(&tv_id))),
        "player",
    );

    let (status, catch_plan) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "catch", "from": "tv-lr"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{catch_plan}");
    let (status, caught) = post(
        &client,
        format!(
            "{base}/api/v1/plans/{}/commit",
            catch_plan["plan_id"].as_str().unwrap()
        ),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{caught}");
    let sid = caught["watch"]["sid"].as_str().unwrap().to_string();
    assert_eq!(caught["watch"]["media_id"], "al:222");
    assert_eq!(caught["watch"]["season"], 1);
    assert_eq!(caught["watch"]["episode"], 4);

    // Throw the caught session back to the TV: must dispatch al:222 S1E4, ignore al:111 S1E4,
    // and confirm only once the TV reports al:222 S1E4 with a fresh playback_id.
    let (status, throw_plan) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "throw", "to": "tv-lr", "session": sid, "start_secs": 420.0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{throw_plan}");
    let throw_id = throw_plan["plan_id"].as_str().unwrap().to_string();

    let hub_state = state.clone();
    let conn = lr.conn;
    let mut rx = std::mem::replace(&mut lr.rx, mpsc::channel(1).1);
    let responder = tokio::spawn(async move {
        let sent = next_of(&mut rx, "play_media").await;
        let tv = Tv { conn, rx };
        // Wrong part (cour1) must NOT confirm the throw.
        report(
            &hub_state,
            &tv,
            "tv-lr",
            Some(playing("al:111", Some(1), Some(4), Some("p-wrong"))),
            "player",
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
        // Right part (cour2) confirms immediately.
        let right_at = std::time::Instant::now();
        report(
            &hub_state,
            &tv,
            "tv-lr",
            Some(playing("al:222", Some(1), Some(4), Some("p-right"))),
            "player",
        );
        (sent, right_at, tv.rx)
    });

    let (status, committed) = post(
        &client,
        format!("{base}/api/v1/plans/{throw_id}/commit"),
        json!({}),
    )
    .await;
    let confirmed_at = std::time::Instant::now();
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(committed["state"], "confirmed", "{committed}");
    let (sent, right_at, rx) = responder.await.unwrap();
    assert_eq!(
        sent["media_id"], "al:222",
        "must dispatch the caught part, never spine position 1"
    );
    assert_eq!(sent["season"], 1);
    assert_eq!(sent["episode"], 4);
    assert!(
        confirmed_at >= right_at,
        "wrong part al:111 must not confirm the throw before al:222 arrives"
    );
    lr.rx = rx;

    // A direct play naming a concrete later part with wire season 1 also preserves al:222.
    let (status, direct_plan) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "play", "to": "tv-lr", "media": {"media_id": "al:222", "season": 1, "episode": 4}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{direct_plan}");
    let direct_id = direct_plan["plan_id"].as_str().unwrap().to_string();
    let hub_state = state.clone();
    let conn = lr.conn;
    let mut rx = std::mem::replace(&mut lr.rx, mpsc::channel(1).1);
    let responder = tokio::spawn(async move {
        let sent = next_of(&mut rx, "play_media").await;
        let tv = Tv { conn, rx };
        report(
            &hub_state,
            &tv,
            "tv-lr",
            Some(playing("al:222", Some(1), Some(4), Some("p-direct"))),
            "player",
        );
        (sent, tv.rx)
    });
    let (status, committed) = post(
        &client,
        format!("{base}/api/v1/plans/{direct_id}/commit"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(committed["state"], "confirmed", "{committed}");
    let (sent, _rx) = responder.await.unwrap();
    assert_eq!(sent["media_id"], "al:222");
    assert_eq!(sent["season"], 1);
    assert_eq!(sent["episode"], 4);

    let _ = std::fs::remove_dir_all(dir);
}

/// The anime franchise part: the TV reports its franchise id with wire season 1, but the
/// play leased the wire unit. The catch must lease (and supersede) that unit, so Undo works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_anime_franchise_catch_supersedes_the_wire_unit_and_undo_restores_it() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, _) = cdn().await;
    let mut lr = tv(&state, "tv-lr", "Living Room");
    let (status, play) = post(
        &client,
        format!("{base}/api/v1/streams/play"),
        json!({"media_id": "al:5114", "season": 1, "episode": 3, "direct_url": "https://cdn.example/a.mkv", "device_id": "tv-lr"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{play}");
    let tv_id = play["playback_id"].as_str().unwrap().to_string();
    // The print behind it, remembered without its media (the lease names the unit).
    state.watch.remember_source(SourceRecord::new(
        tv_id.clone(),
        print,
        Vec::new(),
        Some("print.mkv".into()),
        None,
        None,
        None,
        (None, None, None),
    ));
    report(
        &state,
        &lr,
        "tv-lr",
        Some(playing("anime:31964", Some(1), Some(3), Some(&tv_id))),
        "player",
    );

    let (_, plan) = post(&client, format!("{base}/api/v1/plans"), json!({"intent": "catch", "from": "tv-lr", "screen": {"mse": true, "audio_decode": ["aac"]}})).await;
    let (status, commit) = post(
        &client,
        format!(
            "{base}/api/v1/plans/{}/commit",
            plan["plan_id"].as_str().unwrap()
        ),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{commit}");
    let watch = &commit["watch"];
    assert_eq!(
        watch["media_id"], "al:5114",
        "the wire unit, not the franchise"
    );
    assert_eq!(watch["season"], 1);
    assert_eq!(watch["episode"], 3);
    let sid = watch["sid"].as_str().unwrap().to_string();
    let phone_id = watch["playback_id"].as_str().unwrap().to_string();
    let (status, lease) = post(
        &client,
        format!("{base}/api/v1/watch/{sid}/claim"),
        json!({"position_secs": 595.0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lease}");
    assert_eq!(lease["epoch"], 2, "the TV's lease was superseded");
    let caught = state
        .db
        .playhead_by_playback(&phone_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        caught.prev_playback_id.as_deref(),
        Some(tv_id.as_str()),
        "Undo knows what to restore"
    );
    assert!(
        state
            .db
            .playhead_by_playback(&tv_id)
            .await
            .unwrap()
            .is_none(),
        "the TV's lease is retired"
    );
    assert_eq!(
        next_of(&mut lr.rx, "playback_control").await["action"],
        "pause"
    );
    let (status, undone) = post(
        &client,
        format!("{base}/api/v1/watch/{sid}/release"),
        json!({"undo": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(undone["lease"]["playback_id"], tv_id.as_str());
    assert_eq!(
        next_of(&mut lr.rx, "playback_control").await["action"],
        "play"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_claim_never_pauses_another_title_and_a_repeat_claim_never_takes_the_lease_back() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, _) = cdn().await;
    let mut lr = tv(&state, "tv-lr", "Living Room");
    let play_body =
        json!({"media_id": MOVIE, "direct_url": "https://cdn.example/m.mkv", "device_id": "tv-lr"});
    let (_, play) = post(
        &client,
        format!("{base}/api/v1/streams/play"),
        play_body.clone(),
    )
    .await;
    let tv_id = play["playback_id"].as_str().unwrap().to_string();
    state.watch.remember_source(SourceRecord::new(
        tv_id.clone(),
        print,
        Vec::new(),
        Some("print.mkv".into()),
        None,
        None,
        None,
        (Some(MOVIE.into()), None, None),
    ));
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(600.0, Some(&tv_id), false)),
        "player",
    );
    let (_, plan) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "catch", "from": "tv-lr"}),
    )
    .await;
    let (status, headers, commit) = post_raw(
        &client,
        format!(
            "{base}/api/v1/plans/{}/commit",
            plan["plan_id"].as_str().unwrap()
        ),
        json!({}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_private(&headers, "plan commit");
    let sid = commit["watch"]["sid"].as_str().unwrap().to_string();

    // Before the phone's first frame, the TV moved on to another film.
    report(
        &state,
        &lr,
        "tv-lr",
        Some(playing("movie:999", None, None, Some("p-other"))),
        "player",
    );
    let (status, headers, lease) = post_raw(
        &client,
        format!("{base}/api/v1/watch/{sid}/claim"),
        json!({"position_secs": 595.0}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lease}");
    assert_private(&headers, "claim");
    none_of(&mut lr.rx, "playback_control", 400).await;

    // The TV plays the caught film again: a new id, the lease moves back to it.
    let (_, again) = post(&client, format!("{base}/api/v1/streams/play"), play_body).await;
    let back_id = again["playback_id"].as_str().unwrap().to_string();
    // A repeated claim (a retry, a second tab) is refused and takes nothing back.
    let (status, _, refused) = post_raw(
        &client,
        format!("{base}/api/v1/watch/{sid}/claim"),
        json!({"position_secs": 700.0}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["reason"], "superseded");
    let current = state
        .db
        .playhead_by_playback(&back_id)
        .await
        .unwrap()
        .expect("the TV keeps the lease");
    assert_eq!(current.owner_device.as_deref(), Some("tv-lr"));
    none_of(&mut lr.rx, "playback_control", 200).await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plans_and_watch_controls_are_private_and_audience_changes_make_plans_stale() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let mut lr = tv(&state, "tv-lr", "Living Room");
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(100.0, Some("p"), false)),
        "player",
    );

    let (status, headers, plan) = post_raw(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "stop", "to": "tv-lr"}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_private(&headers, "plan create");
    let plan_id = plan["plan_id"].as_str().unwrap().to_string();
    let status_reply = client
        .get(format!("{base}/api/v1/plans/{plan_id}"))
        .send()
        .await
        .unwrap();
    assert_private(status_reply.headers(), "plan status");

    // Tonight's audience changed between plan and commit: the plan is stale.
    let before = state.hub.device("tv-lr").unwrap().room_rev;
    let (status, _) = post(
        &client,
        format!("{base}/api/v1/devices/tv-lr/audience"),
        json!({"audience": {"kind": "guest"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        state.hub.device("tv-lr").unwrap().room_rev > before,
        "an audience change moves the room"
    );
    let (status, headers, stale) = post_raw(
        &client,
        format!("{base}/api/v1/plans/{plan_id}/commit"),
        json!({}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_private(&headers, "stale commit");
    // Setting the same audience again moves nothing.
    let same = state.hub.device("tv-lr").unwrap().room_rev;
    post(
        &client,
        format!("{base}/api/v1/devices/tv-lr/audience"),
        json!({"audience": {"kind": "guest"}}),
    )
    .await;
    assert_eq!(state.hub.device("tv-lr").unwrap().room_rev, same);

    // 4 AM: the sweep decays it, bumps the room and tells every screen.
    post(
        &client,
        format!("{base}/api/v1/devices/tv-lr/audience"),
        json!({"audience": {"kind": "viewer", "name": "Sam"}}),
    )
    .await;
    while lr.rx.try_recv().is_ok() {}
    let swept = state.hub.device("tv-lr").unwrap().room_rev;
    state.hub.backdate_audience_for_tests("tv-lr", 30);
    assert_eq!(state.hub.expire_audiences(), 1);
    assert!(state.hub.device("tv-lr").unwrap().audience.is_none());
    assert!(state.hub.device("tv-lr").unwrap().room_rev > swept);
    let list = next_of(&mut lr.rx, "device_list").await;
    assert!(
        list["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d.get("audience").is_none_or(Value::is_null)),
        "{list}"
    );
    assert_eq!(state.hub.expire_audiences(), 0, "nothing left to decay");

    // Watch control and ticket replies are private too.
    let (print, _) = cdn().await;
    let session = direct_session(&state, &print);
    let sid = session.sid.clone();
    let (status, headers, _) = post_raw(
        &client,
        format!("{base}/api/v1/watch/{sid}/handoff"),
        json!({}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_private(&headers, "handoff ticket");
    let info = client
        .get(format!("{base}/api/v1/watch/{sid}"))
        .send()
        .await
        .unwrap();
    assert_private(info.headers(), "session info");
    let (_, headers, _) = post_raw(
        &client,
        format!("{base}/api/v1/watch/{sid}/resume"),
        json!({"position_secs": 10.0}),
        None,
    )
    .await;
    assert_private(&headers, "resume");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_play_confirms_only_once_the_planned_episode_is_on() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let mut lr = tv(&state, "tv-lr", "Living Room");
    report(&state, &lr, "tv-lr", None, "home");
    let (_, plan) = post(&client, format!("{base}/api/v1/plans"), json!({"intent": "play", "to": "tv-lr", "media": {"media_id": "series:1399", "season": 2, "episode": 5}})).await;
    let plan_id = plan["plan_id"].as_str().unwrap().to_string();
    let hub_state = state.clone();
    let conn = lr.conn;
    let mut rx = std::mem::replace(&mut lr.rx, mpsc::channel(1).1);
    let confirmer = tokio::spawn(async move {
        next_of(&mut rx, "play_media").await;
        let tv = Tv { conn, rx };
        // The wrong episode of the right show plays first: not a confirmation.
        report(
            &hub_state,
            &tv,
            "tv-lr",
            Some(playing("series:1399", Some(2), Some(4), Some("p1"))),
            "player",
        );
        tokio::time::sleep(Duration::from_millis(900)).await;
        report(
            &hub_state,
            &tv,
            "tv-lr",
            Some(playing("tv:1399", Some(2), Some(5), Some("p2"))),
            "player",
        );
    });
    let started = std::time::Instant::now();
    let (status, committed) = post(
        &client,
        format!("{base}/api/v1/plans/{plan_id}/commit"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(committed["state"], "confirmed");
    assert!(
        started.elapsed() >= Duration::from_millis(850),
        "confirmed on the wrong episode after {:?}",
        started.elapsed()
    );
    confirmer.await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_keyed_catch_replays_after_the_tv_stops_and_commit_keys_must_match() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, _) = cdn().await;
    let lr = tv(&state, "tv-lr", "Living Room");
    state.watch.remember_source(SourceRecord::new(
        "p-tv".into(),
        print,
        Vec::new(),
        Some("print.mkv".into()),
        None,
        None,
        None,
        (Some(MOVIE.into()), None, None),
    ));
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(600.0, Some("p-tv"), false)),
        "player",
    );
    let catch = json!({"intent": "catch", "from": "tv-lr", "idempotency_key": "catch-k"});
    let (status, first) = post(&client, format!("{base}/api/v1/plans"), catch.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    // The TV stopped; the phone's retry (timed out the first time) still gets its plan.
    report(&state, &lr, "tv-lr", None, "home");
    let (status, retry) = post(&client, format!("{base}/api/v1/plans"), catch).await;
    assert_eq!(status, StatusCode::OK, "{retry}");
    assert_eq!(retry["plan_id"], first["plan_id"]);
    let (status, _) = post(&client, format!("{base}/api/v1/plans"), json!({"intent": "catch", "from": "tv-lr", "night_mix": true, "idempotency_key": "catch-k"})).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "another payload under the key"
    );
    // A plan made without a key can't be committed under one.
    let (_, unkeyed) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "stop", "to": "tv-lr"}),
    )
    .await;
    let (status, refused) = post(
        &client,
        format!(
            "{base}/api/v1/plans/{}/commit",
            unkeyed["plan_id"].as_str().unwrap()
        ),
        json!({"idempotency_key": "made-up"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_catch_never_offers_or_relays_a_source_on_a_private_address() {
    let (base, state, dir) = server().await;
    state.watch.set_allow_private(false);
    let client = reqwest::Client::new();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = hits.clone();
    let app = Router::new().route(
        "/print.mkv",
        get(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { "bytes" }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let print = format!("http://{}/print.mkv", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let lr = tv(&state, "tv-lr", "Living Room");
    state.watch.remember_source(SourceRecord::new(
        "p-tv".into(),
        print.clone(),
        Vec::new(),
        Some("print.mkv".into()),
        None,
        None,
        None,
        (Some(MOVIE.into()), None, None),
    ));
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(600.0, Some("p-tv"), false)),
        "player",
    );
    let (_, plan) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "catch", "from": "tv-lr", "screen": {"mse": true}}),
    )
    .await;
    assert_eq!(plan["preview"]["lane"], "unavailable", "{plan}");
    // Even a session already holding such a source never relays it.
    let session = direct_session(&state, &print);
    let reply = client
        .get(format!(
            "{base}/api/v1/watch/{}/file?c={}",
            session.sid,
            session.capability()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(
        hits.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the private address was never fetched"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// An open `/file` relay (a paused phone, a stalled CDN) never holds the brain open:
/// shutdown cancels it and the server returns well inside the drain grace.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_cancels_open_relays_and_returns_promptly() {
    let dir = std::env::temp_dir().join(format!(
        "velvet-handoff-shutdown-{}-{}",
        std::process::id(),
        Uuid::new_v4().simple()
    ));
    let config = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.clone(),
        plugins_dir: dir.join("plugins"),
        secrets_path: dir.join("secrets.toml"),
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new(config, SecretConfig::default())
            .await
            .unwrap()
            .with_local_preflight(),
    );
    state.initialize().await.unwrap();
    // A CDN that sends one chunk, then nothing, forever.
    let app = Router::new().route(
        "/slow.mkv",
        get(|| async {
            let first = futures::stream::once(async {
                Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![7u8; 4096]))
            });
            axum::body::Body::from_stream(futures::StreamExt::chain(
                first,
                futures::stream::pending(),
            ))
        }),
    );
    let cdn_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow = format!("http://{}/slow.mkv", cdn_listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(cdn_listener, app).await.unwrap() });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let served = tokio::spawn(super::serve_until(listener, state.clone(), async move {
        let _ = stopped.await;
    }));
    let session = direct_session(&state, &slow);
    let mut reply = reqwest::Client::new()
        .get(format!(
            "{base}/api/v1/watch/{}/file?c={}",
            session.sid,
            session.capability()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    assert!(
        reply.chunk().await.unwrap().is_some(),
        "the relay is streaming"
    );
    let started = std::time::Instant::now();
    stop.send(()).unwrap();
    let result = tokio::time::timeout(super::SHUTDOWN_GRACE + Duration::from_secs(3), served)
        .await
        .expect("shutdown never stalls");
    assert!(result.unwrap().is_ok());
    assert!(
        started.elapsed() < super::SHUTDOWN_GRACE,
        "the relay was cancelled, not waited out: {:?}",
        started.elapsed()
    );
    assert!(!dir.join("watch").exists(), "scratch swept");
    let _ = std::fs::remove_dir_all(dir);
}

/// A stalled client (a request body that never finishes) holds the drain for at most the
/// grace, then its connection is severed; an upgraded WebSocket the drain never waits for
/// is severed too. The server returns within grace + severing, and both clients see their
/// connections close: no connection task outlives the brain.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_severs_stalled_clients_and_websockets_within_its_grace() {
    use futures::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = std::env::temp_dir().join(format!(
        "velvet-handoff-sever-{}-{}",
        std::process::id(),
        Uuid::new_v4().simple()
    ));
    let config = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.clone(),
        plugins_dir: dir.join("plugins"),
        secrets_path: dir.join("secrets.toml"),
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new(config, SecretConfig::default())
            .await
            .unwrap()
            .with_local_preflight(),
    );
    state.initialize().await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let served = tokio::spawn(super::serve_until(listener, state.clone(), async move {
        let _ = stopped.await;
    }));

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/remote"))
        .await
        .unwrap();
    // A body promised and never sent: the handler waits on it.
    let mut stalled = tokio::net::TcpStream::connect(addr).await.unwrap();
    stalled
        .write_all(format!("POST /api/v1/plans HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: 4096\r\n\r\n{{\"kind\":").as_bytes())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let started = std::time::Instant::now();
    stop.send(()).unwrap();
    let ws_closed = tokio::spawn(async move {
        loop {
            match ws.next().await {
                None
                | Some(Err(_))
                | Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) => {
                    return std::time::Instant::now();
                }
                Some(Ok(_)) => {}
            }
        }
    });
    let budget = super::SHUTDOWN_GRACE + super::SEVER_GRACE + Duration::from_secs(1);
    let result = tokio::time::timeout(budget, served)
        .await
        .expect("the server returns within grace + severing");
    assert!(result.unwrap().is_ok());
    let returned = started.elapsed();
    assert!(
        returned >= super::SHUTDOWN_GRACE - Duration::from_millis(100),
        "the stalled request kept its grace: {returned:?}"
    );

    let mut rest = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(1), stalled.read_to_end(&mut rest)).await;
    assert!(
        read.is_ok(),
        "the stalled client's connection was closed, not left open"
    );
    let ws_closed_at = tokio::time::timeout(Duration::from_secs(1), ws_closed)
        .await
        .expect("the WebSocket was severed")
        .unwrap();
    assert!(
        ws_closed_at.duration_since(started) <= budget,
        "the WebSocket closed with the server"
    );
    assert!(!dir.join("watch").exists(), "scratch swept");
    let _ = std::fs::remove_dir_all(dir);
}

/// A device id in the body is only taken at its word from an open-LAN peer: an enrolled
/// remote's credential speaks for no TV, so it can neither write under the TV's lease nor
/// take a lease as the TV, whatever `device_id` it claims.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_enrolled_remote_cannot_speak_for_a_tv_by_claiming_its_device_id() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (_, play) = post(
        &client,
        format!("{base}/api/v1/streams/play"),
        json!({"media_id": MOVIE, "direct_url": "https://cdn.example/m.mkv", "device_id": "tv-lr"}),
    )
    .await;
    let tv_id = play["playback_id"].as_str().unwrap().to_string();
    let (_, applied) = post(
        &client,
        format!("{base}/api/v1/progress"),
        progress(
            600.0,
            json!({"playback_id": tv_id, "event_seq": 1, "device_id": "tv-lr"}),
        ),
    )
    .await;
    assert_eq!(applied["applied"], true, "{applied}");

    let remote = "a".repeat(64);
    let current_code = state.pairing_info().pair_code;
    assert!(
        state
            .db
            .enroll_device(
                &crate::sha256_hex(remote.as_bytes()),
                "Phone",
                &velvet_db::EnrolledRole::Remote,
                &current_code,
            )
            .await
            .unwrap()
    );
    let spoof = progress(
        60.0,
        json!({"playback_id": tv_id, "event_seq": 2, "device_id": "tv-lr"}),
    );
    let (status, _, reply) = post_raw(
        &client,
        format!("{base}/api/v1/progress"),
        spoof,
        Some(&remote),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["applied"], false, "{reply}");
    assert_eq!(
        reply["reason"], "superseded",
        "the remote is not the TV that holds the lease"
    );
    assert_eq!(stored_position(&state).await, 600.0);

    let (status, _, played) = post_raw(
        &client,
        format!("{base}/api/v1/streams/play"),
        json!({"media_id": MOVIE, "direct_url": "https://cdn.example/m.mkv", "device_id": "tv-lr"}),
        Some(&remote),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{played}");
    let key = velvet_db::PlayheadKey::for_media(velvet_db::HOUSEHOLD_VIEWER, MOVIE, None, None);
    let lease = state.db.playhead(&key).await.unwrap().unwrap();
    assert_eq!(lease.playback_id, played["playback_id"].as_str().unwrap());
    assert!(
        lease
            .owner_device
            .as_deref()
            .is_some_and(|d| d.starts_with("screen:remote:")),
        "{:?}",
        lease.owner_device
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The TV restarts the title between the catch's commit and the phone's first frame: the
/// delayed claim finds a lease that is no longer the one the catch was planned against and
/// is refused (`409 superseded`) without taking it, broadcasting or pausing the TV.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delayed_first_claim_never_takes_a_lease_the_tv_restarted() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, _) = cdn().await;
    let mut lr = tv(&state, "tv-lr", "Living Room");
    let (_, play) = post(
        &client,
        format!("{base}/api/v1/streams/play"),
        json!({"media_id": MOVIE, "direct_url": "https://cdn.example/m.mkv", "device_id": "tv-lr"}),
    )
    .await;
    let tv_id = play["playback_id"].as_str().unwrap().to_string();
    state.watch.remember_source(SourceRecord::new(
        tv_id.clone(),
        print,
        Vec::new(),
        Some("print.mkv".into()),
        Some(256 * 1024),
        None,
        None,
        (Some(MOVIE.into()), None, None),
    ));
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(4330.0, Some(&tv_id), false)),
        "player",
    );
    let (status, plan) = post(&client, format!("{base}/api/v1/plans"), json!({"intent": "catch", "from": "tv-lr", "screen": {"mse": true, "audio_decode": ["aac"]}})).await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    let plan_id = plan["plan_id"].as_str().unwrap();
    let (status, commit) = post(
        &client,
        format!("{base}/api/v1/plans/{plan_id}/commit"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{commit}");
    let sid = commit["watch"]["sid"].as_str().unwrap().to_string();

    // The TV starts it again before the phone's first frame: same owner, a new lease id.
    let (_, again) = post(
        &client,
        format!("{base}/api/v1/streams/play"),
        json!({"media_id": MOVIE, "direct_url": "https://cdn.example/m.mkv", "device_id": "tv-lr"}),
    )
    .await;
    let restarted = again["playback_id"].as_str().unwrap().to_string();
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(10.0, Some(&restarted), false)),
        "player",
    );
    while lr.rx.try_recv().is_ok() {}

    let (status, refused) = post(
        &client,
        format!("{base}/api/v1/watch/{sid}/claim"),
        json!({"position_secs": 4325.0}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "SUPERSEDED");
    assert_eq!(refused["owner_name"], "Living Room");
    none_of(&mut lr.rx, "playhead_moved", 300).await;
    none_of(&mut lr.rx, "playback_control", 100).await;
    let key = velvet_db::PlayheadKey::for_media(velvet_db::HOUSEHOLD_VIEWER, MOVIE, None, None);
    assert_eq!(
        state.db.playhead(&key).await.unwrap().unwrap().playback_id,
        restarted,
        "the restarted TV keeps its lease"
    );
    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// A named viewer's playhead is theirs: when the phone catches Sam's movie from the Living
/// Room, only the Living Room (whose lease it was, playing for Sam) hears `playhead_moved`,
/// carrying the replaced id and the viewer. The Den, playing the same movie for the
/// household, and every other screen hear nothing; a household catch still reaches all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_named_viewers_playhead_moved_never_reaches_the_households_tvs() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, _) = cdn().await;
    let mut lr = tv(&state, "tv-lr", "Living Room");
    let mut den = tv(&state, "tv-den", "Den");
    let (_, mut phone_rx) = state.hub.connect().unwrap();
    assert!(state.hub.set_audience(
        "tv-lr",
        velvet_proto::Audience {
            profile_id: None,
            kind: velvet_proto::AudienceKind::Viewer,
            name: Some("Sam".into())
        }
    ));
    let play = |device: &'static str| {
        let client = client.clone();
        let base = base.clone();
        async move {
            let (_, played) = post(&client, format!("{base}/api/v1/streams/play"), json!({"media_id": MOVIE, "direct_url": "https://cdn.example/m.mkv", "device_id": device})).await;
            played["playback_id"].as_str().unwrap().to_string()
        }
    };
    let lr_id = play("tv-lr").await;
    let den_id = play("tv-den").await;
    state.watch.remember_source(SourceRecord::new(
        lr_id.clone(),
        print,
        Vec::new(),
        Some("print.mkv".into()),
        Some(256 * 1024),
        None,
        None,
        (Some(MOVIE.into()), None, None),
    ));
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(4330.0, Some(&lr_id), false)),
        "player",
    );
    report(
        &state,
        &den,
        "tv-den",
        Some(now_playing(900.0, Some(&den_id), false)),
        "player",
    );
    while lr.rx.try_recv().is_ok() {}
    while den.rx.try_recv().is_ok() {}
    while phone_rx.try_recv().is_ok() {}

    let (_, plan) = post(&client, format!("{base}/api/v1/plans"), json!({"intent": "catch", "from": "tv-lr", "screen": {"mse": true, "audio_decode": ["aac"]}})).await;
    let plan_id = plan["plan_id"].as_str().unwrap();
    let (status, commit) = post(
        &client,
        format!("{base}/api/v1/plans/{plan_id}/commit"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{commit}");
    let sid = commit["watch"]["sid"].as_str().unwrap().to_string();
    let phone_id = commit["watch"]["playback_id"].as_str().unwrap().to_string();
    let (status, lease) = post(
        &client,
        format!("{base}/api/v1/watch/{sid}/claim"),
        json!({"position_secs": 4325.0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lease}");

    let moved = moved_to(&mut lr.rx, &phone_id).await;
    assert_eq!(moved["viewer_id"], "viewer:sam");
    assert_eq!(moved["prev_playback_id"], lr_id.as_str());
    none_of(&mut den.rx, "playhead_moved", 300).await;
    none_of(&mut phone_rx, "playhead_moved", 50).await;

    // The household's own playhead still goes to every screen.
    state
        .hub
        .set_audience("tv-lr", velvet_proto::Audience::default());
    let lr_household = play("tv-lr").await;
    let moved = moved_to(&mut den.rx, &lr_household).await;
    assert_eq!(moved["viewer_id"], "household");
    assert_eq!(
        moved["prev_playback_id"],
        den_id.as_str(),
        "the Den's lease is the one replaced"
    );
    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// The Living Room started a film by its IMDb id. Once the TMDb id is known the Den takes the
/// lease by that, and the Living Room is told under the id it is playing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_displaced_tv_is_told_under_the_id_it_plays() {
    const IMDB: &str = "movie:tt0133093";
    let (base, state, dir) = server().await;
    state.db.link_imdb_titles(true);
    let client = reqwest::Client::new();
    let mut lr = tv(&state, "tv-lr", "Living Room");
    let _den = tv(&state, "tv-den", "Den");
    let play = async |media: &str, device: &str| {
        let body = json!({"media_id": media, "direct_url": "https://cdn.example/m.mkv", "device_id": device});
        let (status, played) = post(&client, format!("{base}/api/v1/streams/play"), body).await;
        assert_eq!(status, StatusCode::OK, "{played}");
        played["playback_id"].as_str().unwrap().to_string()
    };
    let lr_id = play(IMDB, "tv-lr").await;
    let playing = NowPlayingState {
        media_id: IMDB.into(),
        ..now_playing(4330.0, Some(&lr_id), false)
    };
    report(&state, &lr, "tv-lr", Some(playing), "player");
    let imdb = velvet_db::imdb::ImdbKind::Movie;
    let known = state.db.remember_imdb_title(imdb, "tt0133093", 603);
    known.await.unwrap();

    let den_id = play(MOVIE, "tv-den").await;
    let moved = moved_to(&mut lr.rx, &den_id).await;
    assert_eq!(moved["prev_playback_id"], lr_id.as_str());
    assert_eq!(moved["media_id"], IMDB);

    // A screen that is on another title by now says nothing about this one.
    play(IMDB, "tv-lr").await;
    let elsewhere = NowPlayingState {
        media_id: "movie:8".into(),
        ..now_playing(5.0, None, false)
    };
    report(&state, &lr, "tv-lr", Some(elsewhere), "player");
    let den_id = play(MOVIE, "tv-den").await;
    let moved = moved_to(&mut lr.rx, &den_id).await;
    assert_eq!(moved["media_id"], MOVIE);
    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #76: Direct Play Here works with ZERO registered TVs, serves a real ranged MP4
/// privately, fences its playhead claim on first frame, rejects TV credentials and stale
/// stream ids, deduplicates idempotency keys, ignores undo (no source TV), and cleanly
/// throws to a TV that comes online mid-session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_watch_starts_with_zero_tvs_fences_lease_and_throws_when_tv_wakes() {
    use velvet_proto::{MediaKind, ParsedRelease, StreamCandidate};
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, raw_bytes) = cdn().await;

    // Seed a server-owned candidate in the resolve cache (simulating Choose Source).
    let mut cand = StreamCandidate {
        id: "cand:matrix-mp4".into(),
        provider: "fixture".into(),
        debrid_provider: None,
        raw_title: "The.Matrix.1999.1080p.WEB-DL.H264.AAC2.0.mp4".into(),
        filename: Some("matrix.mp4".into()),
        info_hash: None,
        file_idx: None,
        direct_url: Some(print.clone()),
        size_bytes: 512 * 1024,
        seeders: 42,
        cached: true,
        parsed: ParsedRelease {
            resolution: 1080,
            codec: "AVC".into(),
            hdr: "SDR".into(),
            audio: "AAC".into(),
            channels: "2.0".into(),
            is_webdl: true,
            ..Default::default()
        },
        score: 900,
        optical_badge: velvet_proto::OpticalAudioBadge::Unknown,
        veto: 0,
        why: 0,
        provenance: None,
        veto_line: None,
        print: None,
        release_group: None,
    };
    state.watch.remember_candidates(
        MOVIE,
        None,
        None,
        "The Matrix",
        MediaKind::Movie,
        std::slice::from_ref(&cand),
    );

    let screen = json!({
        "mse": true,
        "hevc": true,
        "hdr_display": false,
        "audio_decode": ["aac"],
        "containers": ["mp4", "hls_fmp4"],
        "max_height": 1080
    });

    // 1. Expired/unknown stream_id returns 410 PLAYBACK_EXPIRED (never trusts client URLs).
    let (status, gone) = post(
        &client,
        format!("{base}/api/v1/watch"),
        json!({
            "media": { "media_id": MOVIE, "stream_id": "cand:missing" },
            "screen": screen,
            "direct_url": "https://evil.example/payload.mp4"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{gone}");
    assert_eq!(gone["code"], "PLAYBACK_EXPIRED");

    // 2. Start Watch Here with ZERO TVs online, using an idempotency key.
    let start_body = json!({
        "media": { "media_id": MOVIE, "stream_id": "cand:matrix-mp4", "title": "The Matrix" },
        "screen": screen,
        "start_secs": 120.0,
        "idempotency_key": "watch-key-1"
    });
    let resp = client
        .post(format!("{base}/api/v1/watch"))
        .json(&start_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    assert_eq!(
        resp.headers()
            .get("referrer-policy")
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    let watch: Value = resp.json().await.unwrap();
    let sid = watch["sid"].as_str().unwrap().to_string();
    let playback_id = watch["playback_id"].as_str().unwrap().to_string();
    assert!(
        watch["from_device"].is_null(),
        "TV-less watch has no from_device"
    );
    assert_eq!(
        state.watch.running_children().await,
        0,
        "zero ffmpeg children at start"
    );

    // 3. Same idempotency key replays the exact same session; different payload conflicts (409).
    let (status, replay) = post(&client, format!("{base}/api/v1/watch"), start_body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["sid"], sid);
    let (status, conflict) = post(
        &client,
        format!("{base}/api/v1/watch"),
        json!({
            "media": { "media_id": MOVIE, "stream_id": "cand:matrix-mp4", "title": "The Matrix" },
            "screen": screen,
            "start_secs": 999.0,
            "idempotency_key": "watch-key-1"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["code"], "IDEMPOTENCY_CONFLICT");

    // 4. Ranged bytes serve privately over Brain (/file?c=...) with 206 Partial Content.
    let (status, ticket) = post(
        &client,
        format!("{base}/api/v1/watch/{sid}/handoff"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ticket}");
    let file_url = format!("{base}{}", ticket["url"].as_str().unwrap());
    let ranged = client
        .get(&file_url)
        .header("range", "bytes=0-127")
        .send()
        .await
        .unwrap();
    assert_eq!(ranged.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(ranged.bytes().await.unwrap().as_ref(), &raw_bytes[..128]);

    // 5. Before first-frame claim, DB has NO playhead lease yet; claim takes epoch 1.
    let key = velvet_db::PlayheadKey::for_media(velvet_db::HOUSEHOLD_VIEWER, MOVIE, None, None);
    assert!(
        state.db.playhead(&key).await.unwrap().is_none(),
        "start must not steal playhead before first frame"
    );
    let (status, lease) = post(
        &client,
        format!("{base}/api/v1/watch/{sid}/claim"),
        json!({"position_secs": 120.0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lease}");
    assert_eq!(lease["playback_id"], playback_id);
    assert_eq!(lease["epoch"], 1);

    // 6. A TV wakes up mid-session: Throw from the TV-less Watch session dispatches & confirms!
    let mut lr = tv(&state, "tv-lr", "Living Room");
    let (status, throw_plan) = post(
        &client,
        format!("{base}/api/v1/plans"),
        json!({"intent": "throw", "to": "tv-lr", "session": sid, "start_secs": 145.0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{throw_plan}");
    let throw_id = throw_plan["plan_id"].as_str().unwrap().to_string();
    let hub_state = state.clone();
    let conn = lr.conn;
    let mut rx = std::mem::replace(&mut lr.rx, mpsc::channel(1).1);
    let responder = tokio::spawn(async move {
        let sent = next_of(&mut rx, "play_media").await;
        let tv = Tv { conn, rx };
        report(
            &hub_state,
            &tv,
            "tv-lr",
            Some(now_playing(145.0, Some("tv-p1"), false)),
            "player",
        );
        (sent, tv.rx)
    });
    let (status, committed) = post(
        &client,
        format!("{base}/api/v1/plans/{throw_id}/commit"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(committed["state"], "confirmed", "{committed}");
    let (sent, rx) = responder.await.unwrap();
    assert_eq!(sent["media_id"], MOVIE);
    lr.rx = rx;

    // 7. While that live TV holds the lease and is actively playing MOVIE, starting a new
    //    Play Here on MOVIE returns 409 PLAYING_ELSEWHERE so the client can offer Catch.
    let (status, tv_play) = post(
        &client,
        format!("{base}/api/v1/streams/play"),
        json!({"media_id": MOVIE, "direct_url": "https://cdn.example/m.mkv", "device_id": "tv-lr"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tv_play}");
    let tv_pid = tv_play["playback_id"].as_str().unwrap().to_string();
    report(
        &state,
        &lr,
        "tv-lr",
        Some(now_playing(200.0, Some(&tv_pid), false)),
        "player",
    );
    let (status, elsewhere) = post(
        &client,
        format!("{base}/api/v1/watch"),
        json!({
            "media": { "media_id": MOVIE, "stream_id": "cand:matrix-mp4" },
            "screen": screen
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{elsewhere}");
    assert_eq!(elsewhere["code"], "PLAYING_ELSEWHERE");
    assert_eq!(elsewhere["owner_device"], "tv-lr");

    // 8. Guest night starts cleanly without conflicting or writing to household playhead,
    //    and release { undo: true } on a TV-less session is a safe no-op on the lease.
    cand.id = "cand:matrix-guest".into();
    state.watch.remember_candidates(
        MOVIE,
        None,
        None,
        "The Matrix",
        MediaKind::Movie,
        std::slice::from_ref(&cand),
    );
    let (status, guest_watch) = post(
        &client,
        format!("{base}/api/v1/watch"),
        json!({
            "media": { "media_id": MOVIE, "stream_id": "cand:matrix-guest" },
            "screen": screen,
            "audience": { "kind": "guest" }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{guest_watch}");
    let guest_sid = guest_watch["sid"].as_str().unwrap().to_string();
    let (status, guest_lease) = post(
        &client,
        format!("{base}/api/v1/watch/{guest_sid}/claim"),
        json!({"position_secs": 30.0}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{guest_lease}");
    assert_eq!(guest_lease["epoch"], 0);
    let (status, rel) = post(
        &client,
        format!("{base}/api/v1/watch/{guest_sid}/release"),
        json!({"undo": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rel}");
    assert!(rel["lease"].is_null());
    assert_eq!(
        state.db.playhead(&key).await.unwrap().unwrap().playback_id,
        tv_pid,
        "household TV lease untouched"
    );

    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stage1_candidate_binding_idempotency_and_close_races_hold() {
    use velvet_proto::{MediaKind, ParsedRelease, StreamCandidate};
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, _) = cdn().await;

    let make_cand = |id: &str| StreamCandidate {
        id: id.into(),
        provider: "fixture".into(),
        debrid_provider: None,
        raw_title: "Show.S01.1080p.WEB-DL".into(),
        filename: Some("ep.mp4".into()),
        info_hash: None,
        file_idx: None,
        direct_url: Some(print.clone()),
        size_bytes: 256 * 1024,
        seeders: 10,
        cached: true,
        parsed: ParsedRelease {
            resolution: 1080,
            codec: "AVC".into(),
            hdr: "SDR".into(),
            audio: "AAC".into(),
            channels: "2.0".into(),
            is_webdl: true,
            ..Default::default()
        },
        score: 800,
        optical_badge: velvet_proto::OpticalAudioBadge::Unknown,
        veto: 0,
        why: 0,
        provenance: None,
        veto_line: None,
        print: None,
        release_group: None,
    };

    // P1-1: same stream_id across two episodes of a season pack must NOT overwrite S1E1.
    let mut ep1 = make_cand("pack:1");
    ep1.filename = Some("Show.S01E01.mp4".into());
    let mut ep2 = make_cand("pack:1");
    ep2.filename = Some("Show.S01E02.mp4".into());
    state.watch.remember_candidates(
        "series:100",
        Some(1),
        Some(1),
        "Show",
        MediaKind::Series,
        &[ep1],
    );
    state.watch.remember_candidates(
        "series:100",
        Some(1),
        Some(2),
        "Show",
        MediaKind::Series,
        &[ep2],
    );
    let found_e1 = state
        .watch
        .lookup_candidate("pack:1", &[("series:100", Some(1), Some(1))])
        .unwrap();
    let found_e2 = state
        .watch
        .lookup_candidate("pack:1", &[("series:100", Some(1), Some(2))])
        .unwrap();
    assert_eq!(
        found_e1.candidate.filename.as_deref(),
        Some("Show.S01E01.mp4")
    );
    assert_eq!(
        found_e2.candidate.filename.as_deref(),
        Some("Show.S01E02.mp4")
    );
    assert!(
        state
            .watch
            .lookup_candidate("pack:1", &[("series:100", Some(2), Some(1))])
            .is_none()
    );

    let screen = json!({
        "mse": true,
        "hevc": true,
        "hdr_display": false,
        "audio_decode": ["aac"],
        "containers": ["mp4", "hls_fmp4"],
        "max_height": 1080
    });

    // P1-1: an addon playback ticket not bound to the requested title is rejected with 410.
    let (status, ticket_gone) = post(
        &client,
        format!("{base}/api/v1/watch"),
        json!({
            "media": { "media_id": MOVIE, "stream_id": "addon:demo:deadbeef" },
            "screen": screen
        }),
    )
    .await;
    assert_eq!(status, StatusCode::GONE, "{ticket_gone}");

    // P1-2: conflicting episode vs unit returns 400.
    let (status, bad_coords) = post(
        &client,
        format!("{base}/api/v1/watch"),
        json!({
            "media": { "media_id": "work:42", "season": 1, "episode": 1, "unit": 2 },
            "screen": screen
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_coords}");

    // P1-4: in-flight start key is never evicted under capacity pressure.
    let leader = state
        .watch
        .begin_start_idempotency("lan:1", "in-flight", "hash-a");
    let crate::watch::StartIdempotency::Leader(guard) = leader else {
        panic!("expected leader");
    };
    for i in 0..140 {
        let k = format!("ready-{i}");
        if let crate::watch::StartIdempotency::Leader(g) =
            state.watch.begin_start_idempotency("lan:1", &k, "h")
        {
            g.finish(format!("sid-{i}"));
        }
    }
    assert!(
        matches!(
            state
                .watch
                .begin_start_idempotency("lan:1", "in-flight", "hash-a"),
            crate::watch::StartIdempotency::Follow(_)
        ),
        "in-flight key must survive capacity pressure"
    );
    drop(guard);

    // P1-6: claiming a session after end_session cannot acquire a playhead lease.
    let session = direct_session(&state, &print);
    let sid = session.sid.clone();
    assert!(state.watch.end_session(&sid).await);
    let principal = crate::playhead::Principal {
        id: "lan:127.0.0.1".into(),
        tv: None,
        peer: None,
        name: "Phone".into(),
    };
    let claim_err = crate::playhead::claim_for_session(&state, &session, &principal, 10.0)
        .await
        .expect_err("closed session must reject queued claim");
    assert_eq!(claim_err.status(), StatusCode::NOT_FOUND);
    let key = velvet_db::PlayheadKey::for_media(velvet_db::HOUSEHOLD_VIEWER, MOVIE, None, None);
    assert!(
        state.db.playhead(&key).await.unwrap().is_none(),
        "closed session wrote no playhead"
    );

    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

/// What every playback link of the fake addons answers in one scenario.
#[derive(Clone, Copy, PartialEq)]
enum AddonMood {
    /// 403: the addon's account was rejected.
    Account,
    /// A redirect to the "download failed" clip: this source is gone.
    Gone,
    /// A redirect to the "downloading" clip: not ready yet.
    Downloading,
    /// Addon `aio` rejects the account; addon `two` answers 404.
    Mixed,
}

/// Two fake Stremio addons on one server (`/aio-…` and `/two-…` configs),
/// listing link-only streams for The Matrix. Returns the secrets that
/// configure them and the names of the playback links requested, in order.
async fn fake_addons(mood: AddonMood) -> (SecretConfig, Arc<std::sync::Mutex<Vec<String>>>) {
    use axum::extract::Path;
    const AIO: &str = "aio-SENTINELconfig0123456789abcdef";
    const TWO: &str = "two-SENTINELconfig9876543210fedcba";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let asked: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let listing_origin = origin.clone();
    let app = Router::new()
        .route(
            "/{config}/stream/movie/{id}",
            get(move |Path((config, _id)): Path<(String, String)>| {
                let origin = listing_origin.clone();
                async move {
                    let names: &[&str] = match (config.starts_with("aio"), mood) {
                        (true, AddonMood::Mixed) => &["a", "b"],
                        (true, _) => &["a", "b", "c"],
                        (false, AddonMood::Mixed) => &["x"],
                        (false, _) => &[],
                    };
                    let streams: Vec<Value> = names
                        .iter()
                        .map(|name| {
                            json!({
                                "name": "[RD+] Fake\n1080p",
                                "description": format!(
                                    "📄 The.Matrix.1999.1080p.WEB-DL.x264-GRP{name}.mp4\n💾 4 GB"
                                ),
                                "url": format!("{origin}/{config}/playback/{name}"),
                            })
                        })
                        .collect();
                    axum::Json(json!({ "streams": streams }))
                }
            }),
        )
        .route(
            "/{config}/playback/{name}",
            get({
                let asked = asked.clone();
                move |Path((config, name)): Path<(String, String)>| {
                    let asked = asked.clone();
                    async move {
                        asked.lock().unwrap().push(name);
                        let clip = |clip: &str| {
                            (
                                StatusCode::FOUND,
                                [(header::LOCATION, format!("/static/{clip}.mp4"))],
                            )
                                .into_response()
                        };
                        match (mood, config.starts_with("aio")) {
                            (AddonMood::Account, _) | (AddonMood::Mixed, true) => {
                                StatusCode::FORBIDDEN.into_response()
                            }
                            (AddonMood::Mixed, false) => StatusCode::NOT_FOUND.into_response(),
                            (AddonMood::Gone, _) => clip("download_failed"),
                            (AddonMood::Downloading, _) => clip("downloading"),
                        }
                    }
                }
            }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let addon = |config: &str| velvet_plugins::AddonSecret {
        url: format!("{origin}/{config}/manifest.json"),
        allow_private_network: true,
        ..Default::default()
    };
    let secrets = SecretConfig {
        addons: [
            ("aio".to_string(), addon(AIO)),
            ("two".to_string(), addon(TWO)),
        ]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    (secrets, asked)
}

/// Watch Here's source loop decides from what a failure means, not from
/// its HTTP status (`docs/AIOSTREAMS.md` section 2): an addon-wide failure
/// rules out the addon's other sources, any other addon failure allows one
/// more, other addons go on, and a source picked by hand reports its own
/// error without falling through.
#[tokio::test]
async fn watch_here_follows_the_addon_failure_policy_for_automatic_and_picked_sources() {
    let matrix = json!({
        "media_id": MOVIE, "kind": "movie", "title": "The Matrix", "year": 1999,
        "ids": { "tmdb": 603, "imdb": "tt0133093" }
    });
    let screen = json!({
        "mse": true,
        "hevc": true,
        "hdr_display": false,
        "audio_decode": ["aac"],
        "containers": ["mp4", "hls_fmp4"],
        "max_height": 1080
    });
    let client = reqwest::Client::new();
    let asked_of = |asked: &Arc<std::sync::Mutex<Vec<String>>>| asked.lock().unwrap().clone();

    // Automatic source selection: no stream id.
    for (mood, status, code, expected_requests) in [
        // The account is rejected: the addon's two other sources are not
        // even asked. (A status rule tried them all on a 502.)
        (AddonMood::Account, 502, "ADDON_ACCOUNT", 1),
        // A dead release: one more from the addon, never a third, and the
        // answer is the source's own error.
        (AddonMood::Gone, 502, "ADDON_SOURCE_GONE", 2),
        // Not ready is 409, which is not "the brain is busy": one more.
        (AddonMood::Downloading, 409, "ADDON_NOT_READY", 2),
    ] {
        let (secrets, asked) = fake_addons(mood).await;
        let (base, state, dir) = server_with(secrets).await;
        state.plugins.set_builtin_scrapers(false);
        let (got, body) = post(
            &client,
            format!("{base}/api/v1/watch"),
            json!({ "media": matrix, "screen": screen }),
        )
        .await;
        assert_eq!(
            (got.as_u16(), body["code"].as_str()),
            (status, Some(code)),
            "{body}"
        );
        assert_eq!(
            asked_of(&asked).len(),
            expected_requests,
            "{code}: {:?}",
            asked_of(&asked)
        );
        let text = body.to_string();
        assert!(
            !text.contains("SENTINEL") && !text.contains("/static/"),
            "{text}"
        );
        state.watch.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    // An addon that is ruled out does not take other addons with it.
    let (secrets, asked) = fake_addons(AddonMood::Mixed).await;
    let (base, state, dir) = server_with(secrets).await;
    state.plugins.set_builtin_scrapers(false);
    let (got, body) = post(
        &client,
        format!("{base}/api/v1/watch"),
        json!({ "media": matrix, "screen": screen }),
    )
    .await;
    assert!(got.is_client_error() || got.is_server_error(), "{body}");
    let asked = asked_of(&asked);
    assert_eq!(
        asked.iter().filter(|name| *name != "x").count(),
        1,
        "one of addon aio's two sources, then none: {asked:?}"
    );
    assert_eq!(
        asked.iter().filter(|name| *name == "x").count(),
        1,
        "addon two's source is still tried: {asked:?}"
    );
    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);

    // A source picked by hand: its own error, and no other source is asked.
    let (secrets, asked) = fake_addons(AddonMood::Gone).await;
    let (base, state, dir) = server_with(secrets).await;
    state.plugins.set_builtin_scrapers(false);
    let (got, resolved) = post(
        &client,
        format!("{base}/api/v1/streams/resolve"),
        json!({
            "media_id": MOVIE, "ids": { "tmdb": 603, "imdb": "tt0133093" }, "kind": "movie",
            "title": "The Matrix", "year": 1999, "season": null, "episode": null, "device_id": null
        }),
    )
    .await;
    assert_eq!(got, StatusCode::OK, "{resolved}");
    let picked = resolved["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["raw_title"].as_str().unwrap_or_default().contains("GRPb"))
        .unwrap_or_else(|| panic!("no candidate b: {resolved}"))["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(picked.starts_with("aio:play:"), "{picked}");
    let mut media = matrix.clone();
    media["stream_id"] = json!(picked);
    let (got, body) = post(
        &client,
        format!("{base}/api/v1/watch"),
        json!({ "media": media, "screen": screen }),
    )
    .await;
    assert_eq!(
        (got.as_u16(), body["code"].as_str()),
        (502, Some("ADDON_SOURCE_GONE")),
        "{body}"
    );
    assert_eq!(asked_of(&asked), ["b"], "the pick, and nothing after it");
    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inline_specials_keep_their_host_when_caught_and_thrown_back() {
    let (base, state, dir) = server().await;
    let client = reqwest::Client::new();
    let (print, _) = cdn().await;
    let mut lr = tv(&state, "tv-lr", "Living Room");
    let (status,play)=post(&client,format!("{base}/api/v1/streams/play"),
        json!({"media_id":"series:9","season":0,"episode":4,"direct_url":"https://cdn.example/special.mkv","device_id":"tv-lr"})).await;
    assert_eq!(status, StatusCode::OK, "{play}");
    let pid = play["playback_id"].as_str().unwrap();
    state.watch.remember_source(SourceRecord::new(
        pid.to_owned(),
        print,
        Vec::new(),
        Some("special.mkv".into()),
        None,
        None,
        None,
        (Some("series:9".into()), Some(0), Some(4)),
    ));
    let special = |pid: &str| NowPlayingState {
        display_season: Some(2),
        ..playing("series:9", Some(0), Some(4), Some(pid))
    };
    report(&state, &lr, "tv-lr", Some(special(pid)), "player");
    let commit = async |body| {
        let (status, plan) = post(&client, format!("{base}/api/v1/plans"), body).await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        let (status, result) = post(
            &client,
            format!(
                "{base}/api/v1/plans/{}/commit",
                plan["plan_id"].as_str().unwrap()
            ),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        result
    };
    let caught = commit(json!({"intent":"catch","from":"tv-lr"})).await;
    let session = &caught["watch"];
    assert_eq!(session["season"], 0);
    assert_eq!(session["display_season"], 2);
    let (result, sent) = tokio::join!(
        commit(json!({"intent":"throw","session":session["sid"],"to":"tv-lr"})),
        async {
            let sent = next_of(&mut lr.rx, "play_media").await;
            report(&state, &lr, "tv-lr", Some(special("new")), "player");
            sent
        }
    );
    assert_eq!(result["state"], "confirmed");
    assert_eq!(sent["season"], 0);
    assert_eq!(sent["episode"], 4);
    assert_eq!(sent["display_season"], 2);
    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
