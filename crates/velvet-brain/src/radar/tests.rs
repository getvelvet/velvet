mod outcomes;

use super::*;
use crate::season::radar::{
    test_hint,
    tests::{brain, default_subtitles, disk, publish, request, torrent},
};
use serde_json::{Value, json};
use velvet_proto::{
    DeviceProfile, StreamResolveResponse,
    profiles::SourceMatching::{Balanced, Exact, Flexible},
    radar::Confidence,
    season::{SeasonPlan, SeasonSource},
};

#[tokio::test]
async fn radar_keeps_legacy_approvals_until_the_policy_changes() {
    let (_dir, state) = brain().await;
    for (mode, kept) in [("on", true), ("forced_only", false), ("off", false)] {
        default_subtitles(&state, mode).await;
        let (p, dialogue_optional) = criteria(&state, EVERYONE).await.unwrap();
        let legacy = json!([
            p.source_matching,
            p.audio_mode,
            p.audio_language,
            p.subtitle_language,
            null,
            state.plugins.provider_generation()
        ]);
        let legacy = crate::sha256_hex(legacy.to_string().as_bytes());
        let current = policy(&state, &p, "offline", dialogue_optional);
        assert_eq!(current == legacy, kept, "{mode}");
    }
    let mut p = Profile::everyone();
    let legacy = crate::sha256_hex(
        json!([
            p.source_matching,
            p.audio_mode,
            p.audio_language,
            p.subtitle_language,
            null,
            state.plugins.provider_generation()
        ])
        .to_string()
        .as_bytes(),
    );
    assert_eq!(policy(&state, &p, "offline", false), legacy);
    p.is_kids = true;
    assert_ne!(policy(&state, &p, "offline", false), legacy);
    p.is_kids = false;
    p.policy_rev = 2;
    assert_ne!(policy(&state, &p, "offline", false), legacy);
}

async fn follow(state: &BrainState, media_id: &str, saved_work: Option<i64>) -> String {
    let series = media_id.starts_with("series:");
    let request = Request {
        media_id: media_id.into(),
        title: "Story".into(),
        kind: if series {
            MediaKind::Series
        } else {
            MediaKind::Movie
        },
        mode: Mode::Copy,
        season: series.then_some(1),
        episode: series.then_some(1),
        work_id: None,
    };
    let (key, _) = state
        .db
        .set_saved(media_id, request.kind, &request.title, saved_work, true)
        .await
        .unwrap();
    assert!(state.db.monitor_title(&key, &request).await.unwrap());
    key
}

#[tokio::test]
async fn unresolved_episode_metadata_is_not_a_fourth_source_miss() {
    let (_dir, state) = brain().await;
    assert!(
        state
            .hub
            .register_disconnected_device(DeviceProfile::fire_tv_aftdct31("fire"))
    );
    follow(&state, "series:4321", None).await;
    let job = state.db.radar_due(0, 1).await.unwrap().remove(0);
    assert!(state.db.radar_schedule(&job, 0, 3).await.unwrap());
    worker::tick(&state).await.unwrap();
    let due = state
        .db
        .radar_due(Utc::now().timestamp() + 3600, 1)
        .await
        .unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].misses, 3);
}

#[tokio::test]
async fn inventory_sweeps_rotate_without_moving_deadlines_or_displacing_provider_jobs() {
    let (_dir, state) = brain().await;
    publish(&state, &[disk(0)]).await;
    assert!(
        state
            .hub
            .register_disconnected_device(DeviceProfile::fire_tv_aftdct31("fire"))
    );
    let hot = follow(&state, "movie:4321", None).await;
    let cold = follow(&state, "movie:50", None).await;
    let due = follow(&state, "movie:51", None).await;
    let deadline = Utc::now().timestamp() + 1200;
    for job in state.db.radar_due(0, 3).await.unwrap() {
        if job.key != due {
            assert!(state.db.radar_schedule(&job, deadline, 4).await.unwrap());
        }
    }
    state
        .refresh_radar_inventory(&[hot.clone(), cold.clone()])
        .await;
    worker::tick(&state).await.unwrap();
    let fingerprint = policy(
        &state,
        &preferences(&state, EVERYONE).await.unwrap(),
        "fire",
        false,
    );
    let checked = |id: &str| {
        let id = id.to_owned();
        let db = &state.db;
        let policy = &fingerprint;
        async move {
            db.radar_entries("fire", policy)
                .await
                .unwrap()
                .into_iter()
                .find(|entry| entry.request.media_id == id)
                .unwrap()
                .assessment
                .checked_at
                > 0
        }
    };
    assert!(checked(&due).await);
    assert!(!checked(&hot).await && !checked(&cold).await);
    worker::tick(&state).await.unwrap();
    assert!(checked(&hot).await && !checked(&cold).await);
    state
        .refresh_radar_inventory(std::slice::from_ref(&hot))
        .await;
    worker::tick(&state).await.unwrap();
    assert!(!checked(&hot).await && checked(&cold).await);
    worker::tick(&state).await.unwrap();
    assert!(checked(&hot).await && checked(&cold).await);
    assert!(
        state
            .db
            .radar_due(deadline - 1, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let jobs = state.db.radar_due(deadline, 10).await.unwrap();
    assert_eq!(jobs.len(), 2);
    assert!(jobs.iter().all(|job| job.misses == 4));
    assert!(
        state
            .db
            .radar_missing(&["fire".into()], deadline - 1, 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let samples = state.db.radar_samples("fire", &fingerprint).await.unwrap();
    assert!(
        samples.len() <= 1,
        "local-only checks are not full measurements"
    );
}

#[tokio::test]
async fn registering_and_editing_one_tv_keeps_the_other_approval_hint_and_measurement() {
    use crate::{ClientAccess, DeviceRegistration};
    let (_dir, state) = brain().await;
    publish(&state, &[disk(0)]).await;
    assert!(
        state
            .hub
            .register_disconnected_device(DeviceProfile::fire_tv_aftdct31("fire"))
    );
    let key = follow(&state, "movie:4321", None).await;
    worker::tick(&state).await.unwrap();
    let prefs = preferences(&state, EVERYONE).await.unwrap();
    let fire = policy(&state, &prefs, "fire", false);
    let hint = |screen: &str, fingerprint: &str| {
        state
            .radar
            .hint(EVERYONE, &key, screen, fingerprint, &request(0))
            .map(|(_, rev, generation)| (rev, generation))
    };
    let original = hint("fire", &fire).unwrap();
    assert!(matches!(
        state
            .register_device(
                DeviceProfile::fire_tv_aftdct31("den"),
                None,
                &ClientAccess::OpenLan
            )
            .await
            .unwrap(),
        DeviceRegistration::Registered(_)
    ));
    assert!(state.db.radar_entries("fire", &fire).await.unwrap()[0].newly_ready);
    assert_eq!(hint("fire", &fire).as_ref(), Some(&original));
    worker::tick(&state).await.unwrap();
    let den = policy(&state, &prefs, "den", false);
    assert!(hint("den", &den).is_some());
    state
        .update_device_profile(
            "den",
            velvet_proto::DeviceProfilePatchRequest {
                name: Some("Upstairs".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert!(hint("den", &den).is_none());
    assert!(!state.db.radar_entries("den", &den).await.unwrap()[0].newly_ready);
    assert_eq!(hint("fire", &fire).as_ref(), Some(&original));
    assert!(state.db.radar_entries("fire", &fire).await.unwrap()[0].newly_ready);
    worker::tick(&state).await.unwrap();
    assert!(hint("den", &policy(&state, &prefs, "den", false)).is_some());
    assert_eq!(hint("fire", &fire).as_ref(), Some(&original));
    assert_eq!(
        state.db.radar_samples("fire", &fire).await.unwrap().len(),
        1
    );
    assert!(
        state
            .db
            .radar_due(Utc::now().timestamp(), 1)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn paused_inventory_invalidation_is_immediate_coalesced_and_scoped_to_affected_viewers() {
    let (_dir, state) = brain().await;
    let (tv, _tv_messages) = state.hub.connect().unwrap();
    assert!(
        state
            .hub
            .register_device(tv, DeviceProfile::fire_tv_aftdct31("fire"))
    );
    state.hub.handle_event(tv, velvet_proto::RemoteEvent::DeviceState {
        device_id: "fire".into(), device_name: "Fire TV".into(), screen: "player".into(),
        now_playing: Some(serde_json::from_value(json!({
            "media_id":"movie:4321","title":"Story","position_secs":2.0,"duration_secs":90.0,
            "paused":false,"stream_badge":"HD"
        })).unwrap()),
        telemetry: None,
    });
    let other = "profile:morgan";
    let untouched = "profile:pat";
    let local = "local:00000000000000000000000000000001";
    let adapter = "adapter:library:one";
    for viewer in [EVERYONE, other] {
        viewer::scope(viewer.to_owned(), async {
            follow(&state, "series:4321", None).await;
            follow(&state, "movie:21", Some(42)).await;
            follow(&state, local, None).await;
            follow(&state, adapter, None).await;
            follow(&state, "movie:4321", None).await;
        })
        .await;
    }
    viewer::scope(untouched.to_owned(), follow(&state, "movie:4321", None)).await;
    let jobs = state.db.radar_due(0, 20).await.unwrap();
    assert_eq!(jobs.len(), 11);
    let ready = Assessment {
        state: Readiness::Ready,
        confidence: Confidence::Confirmed,
        found: 1,
        total: 1,
        checked_at: Utc::now().timestamp(),
        summary: "Ready".into(),
    };
    let deadline = Utc::now().timestamp() + 3600;
    for job in &jobs {
        assert!(
            state
                .db
                .radar_publish(job, "fire", "en", &ready, None)
                .await
                .unwrap()
        );
        assert!(state.db.radar_schedule(job, deadline, 3).await.unwrap());
    }
    let (_phone, mut messages) = state.hub.connect().unwrap();
    let _devices = messages.try_recv().unwrap();
    // The last discovery may be seven hours old while another TV is playing.
    // Both screens expire together without making another provider request.
    let expired = Assessment {
        checked_at: Utc::now().timestamp() - worker::FRESH - 1,
        ..ready.clone()
    };
    let expires_at = expired.checked_at + worker::FRESH + 1;
    for screen in ["fire", "den"] {
        state
            .radar
            .record(&jobs[0], screen, "en".into(), &expired, Vec::new());
    }
    let cached = state.radar.home_epoch(expires_at - 1).unwrap();
    assert_eq!(
        state.radar.home_epoch(expires_at),
        None,
        "bypass stale Home even before the tick"
    );
    assert!(!worker::tick(&state).await.unwrap());
    assert_ne!(
        state.radar.home_epoch(expires_at).unwrap(),
        cached,
        "a same-minute refresh must miss the old Home cache"
    );
    let event: Value = serde_json::from_str(&messages.try_recv().unwrap()).unwrap();
    assert_eq!(
        event,
        json!({"type":"radar_changed","viewer_id":jobs[0].viewer})
    );
    assert!(!worker::tick(&state).await.unwrap());
    assert!(messages.try_recv().is_err());
    state
        .refresh_radar_inventory(&[
            "tv:4321".into(),
            "anime:4321".into(),
            "work:42".into(),
            local.into(),
            adapter.into(),
            "work:42".into(),
        ])
        .await;
    let mut notified = Vec::new();
    while let Ok(raw) = messages.try_recv() {
        let event: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(event["type"], "radar_changed");
        notified.push(event["viewer_id"].as_str().unwrap().to_owned());
    }
    notified.sort();
    assert_eq!(notified, [EVERYONE, other]);
    assert!(
        !worker::tick(&state).await.unwrap(),
        "playback pauses discovery"
    );
    assert!(
        state
            .db
            .radar_due(deadline - 1, 20)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        state
            .db
            .radar_missing(&["fire".into()], deadline - 1, 0, 20)
            .await
            .unwrap()
            .len(),
        8
    );
    for viewer in [EVERYONE, other, untouched] {
        let entries = viewer::scope(viewer.to_owned(), state.db.radar_entries("fire", "en"))
            .await
            .unwrap();
        for entry in entries {
            assert_eq!(entry.newly_ready, entry.request.media_id == "movie:4321");
        }
    }
    for job in &jobs {
        let unchanged = job.request.media_id == "movie:4321";
        assert_eq!(
            state
                .db
                .radar_publish(job, "fire", "en", &ready, None)
                .await
                .unwrap(),
            unchanged
        );
    }
    state.reassess_radar(Some(other)).await;
    assert_eq!(
        serde_json::from_str::<Value>(&messages.try_recv().unwrap()).unwrap(),
        json!({"type":"radar_changed","viewer_id":other})
    );
    assert!(messages.try_recv().is_err());
    state.radar.configuration_changed();
    assert!(!worker::tick(&state).await.unwrap());
    let mut viewers = Vec::new();
    while let Ok(raw) = messages.try_recv() {
        let event: Value = serde_json::from_str(&raw).unwrap();
        viewers.push(event["viewer_id"].as_str().unwrap().to_owned());
    }
    assert_eq!(viewers, [EVERYONE, other, untouched]);
}

#[tokio::test]
async fn opt_in_to_one_movie_publish_by_screen_then_dismiss_refresh_and_unsave() {
    let (_dir, state) = brain().await;
    let mut movie = disk(0);
    movie.facts.as_mut().unwrap().vcodec = Some("av1".into());
    for tv in [
        DeviceProfile::fire_tv_aftdct31("fire"),
        DeviceProfile::chromecast_sabrina("cast"),
    ] {
        assert!(state.hub.register_disconnected_device(tv));
    }
    let addr = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", addr.local_addr().unwrap());
    let server = tokio::spawn(crate::http::serve(addr, state.clone()));
    let client = reqwest::Client::new();
    let post = |uri: &str, body: Value| {
        client
            .post(format!("{base}/{uri}"))
            .header("x-velvet-device", "fire")
            .json(&body)
    };
    let get = |uri: &str, device: &str| {
        client
            .get(format!("{base}/{uri}"))
            .header("x-velvet-device", device)
    };
    let title = "movie:4321";
    let copy = json!({"mode":"copy","kind":"movie","media_id":title,"title":"Story"});
    let invalid = json!({"mode":"season","kind":"movie","media_id":title,"title":"Story"});
    assert_eq!(
        post("radar", invalid).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert!(!state.db.is_saved(title, None));
    let saved = json!({"saved":true,"kind":"movie","media_id":title,"title":"Story"});
    post("saved", saved)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(!state.db.has_monitors().await.unwrap());
    let initial = post("radar", copy.clone())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Radar>()
        .await
        .unwrap();
    assert_eq!(initial.items.len(), 1);
    assert_eq!(initial.items[0].assessment.state, Readiness::Waiting);
    let revision = &initial.items[0].revision;
    assert!(!revision.is_empty());
    let dismiss = json!({"mode":"dismiss","media_id":title,"revision":revision});
    assert_eq!(
        post("radar", dismiss.clone())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    publish(&state, &[movie]).await;
    assert!(!worker::tick(&state).await.unwrap());
    let read = |device: &'static str| {
        let req = get("radar", device);
        async move {
            req.send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Radar>()
                .await
                .unwrap()
        }
    };
    let ready = read("fire").await;
    assert_eq!(
        ready.items[0].assessment.confidence,
        Confidence::Confirmed,
        "{ready:?}"
    );
    assert!(ready.items[0].newly_ready);
    assert_eq!(&ready.items[0].revision, revision);
    assert!(!read("cast").await.items[0].newly_ready);
    let no_tv = client
        .get(format!("{base}/radar"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Radar>()
        .await
        .unwrap();
    assert!(!no_tv.items[0].newly_ready);
    let sample = get("radar/measurements", "fire")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(sample["movies"]["evaluated"], 1);
    assert_eq!(sample["movies"]["exact"]["confirmed"], 1);
    assert_eq!(sample["movies"]["balanced"]["confirmed"], 1);
    assert_eq!(sample["movies"]["flexible"]["confirmed"], 1);
    assert_eq!(sample["seasons"]["evaluated"], 0);
    assert!(!sample.to_string().contains(title));
    let text = serde_json::to_string(&ready).unwrap();
    assert!(!text.contains("Private/") && !text.contains("loc:"));
    let home = get("home", "fire")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(
        home["rails"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["id"] != "newly_ready_movies"),
        "Newly Ready no longer injects a separate Home rail: {home}"
    );
    let saved_fire = get("feed/saved_movies", "fire")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(
        saved_fire["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == title),
        "graduated movie should appear in Saved Movies on fire: {saved_fire}"
    );
    let radar_fire = get("feed/radar_movies", "fire")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(
        radar_fire["items"].as_array().unwrap().is_empty(),
        "graduated movie leaves Radar waiting room on fire: {radar_fire}"
    );
    let saved_cast = get("feed/saved_movies", "cast")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(
        saved_cast["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["id"] != title),
        "still-waiting movie stays out of Saved Movies on cast: {saved_cast}"
    );
    let radar_cast = get("feed/radar_movies", "cast")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert!(
        radar_cast["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == title),
        "still-waiting movie stays in Radar waiting room on cast: {radar_cast}"
    );
    assert_eq!(
        post("radar", json!({"mode":"dismiss","media_id":title}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(
            "radar",
            json!({"mode":"dismiss","media_id":title,"revision":"stale"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::CONFLICT
    );
    assert!(read("fire").await.items[0].newly_ready);
    post("radar", dismiss.clone())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(!read("fire").await.items[0].newly_ready);
    assert_eq!(
        post("radar", dismiss.clone())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    state.refresh_radar(None).await;
    assert_eq!(
        read("fire").await.items[0].assessment.state,
        Readiness::Waiting
    );
    worker::tick(&state).await.unwrap();
    let refresh = read("fire").await;
    assert_eq!(
        refresh.items[0].assessment.confidence,
        Confidence::Confirmed
    );
    assert!(!refresh.items[0].newly_ready);
    assert_eq!(&refresh.items[0].revision, revision);
    post("radar", json!({"mode":"stop","media_id":title}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(read("fire").await.items.is_empty());
    assert!(state.db.is_saved(title, None));
    // Restarting from `cast` (which cannot decode AV1) enrolls a fresh monitor revision.
    client
        .post(format!("{base}/radar"))
        .header("x-velvet-device", "cast")
        .json(&copy)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    worker::tick(&state).await.unwrap();
    let restarted = read("fire").await;
    assert_ne!(&restarted.items[0].revision, revision);
    assert_eq!(
        post("radar", dismiss).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert!(read("fire").await.items[0].newly_ready);
    post(
        "saved",
        json!({"saved":false,"kind":"movie","media_id":title}),
    )
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    assert!(!state.db.has_monitors().await.unwrap());
    server.abort();
}

#[tokio::test]
async fn a_native_movie_part_is_a_single_copy_never_a_whole_season() {
    use velvet_proto::{EntityKind, WorkDomain, WorkRecord};
    let (_dir, state) = brain().await;
    let addr = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1/radar", addr.local_addr().unwrap());
    let server = tokio::spawn(crate::http::serve(addr, state.clone()));
    let client = reqwest::Client::new();
    for (entity, mode, expected) in [
        (EntityKind::Cour, "copy", StatusCode::BAD_REQUEST),
        (EntityKind::Movie, "season", StatusCode::BAD_REQUEST),
        (EntityKind::Movie, "copy", StatusCode::OK),
    ] {
        let wid = state
            .db
            .create_work(&WorkRecord::new(entity, WorkDomain::Anime, "Beyond"))
            .await
            .unwrap();
        let id = format!("work:{wid}");
        let response = client
            .post(&url)
            .json(&json!({
                "mode":mode,"media_id":id,"work_id":wid,"kind":"movie","title":"Beyond"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        assert_eq!(state.db.is_saved(&id, Some(wid)), expected.is_success());
        if expected.is_success() {
            let result = response.json::<Radar>().await.unwrap();
            let request = &result.items[0].request;
            assert_eq!(request.work_id, Some(wid));
            assert_eq!((request.season, request.episode), (None, None));
        }
    }
    server.abort();
}

#[tokio::test]
async fn same_observed_file_is_not_a_match_when_this_viewer_requires_another_language() {
    let (_dir, state) = brain().await;
    publish(&state, &[disk(0)]).await;
    assert!(
        state
            .hub
            .register_disconnected_device(DeviceProfile::fire_tv_aftdct31("fire"))
    );
    let p = Profile {
        id: format!("profile:{}", uuid::Uuid::new_v4()),
        name: "Morgan".into(),
        audio_language: Some("ja".into()),
        ..Profile::everyone()
    };
    state
        .db
        .store_profile(&velvet_db::profiles::StoredProfile {
            profile: p.clone(),
            playback: Default::default(),
        })
        .await
        .unwrap();
    let m = Request {
        media_id: "movie:4321".into(),
        kind: MediaKind::Movie,
        title: "Story".into(),
        mode: Mode::Copy,
        work_id: None,
        season: None,
        episode: None,
    };
    for id in [EVERYONE, p.id.as_str()] {
        viewer::scope(id.to_owned(), async {
            let (key, _) = state
                .db
                .set_saved(&m.media_id, m.kind, &m.title, None, true)
                .await
                .unwrap();
            assert!(state.db.monitor_title(&key, &m).await.unwrap());
        })
        .await;
    }
    assert!(!worker::tick(&state).await.unwrap());
    assert!(
        state
            .db
            .radar_due(Utc::now().timestamp(), 10)
            .await
            .unwrap()
            .is_empty()
    );
    let entries = state
        .db
        .radar_entries("fire", &policy(&state, &Profile::everyone(), "fire", false))
        .await
        .unwrap();
    assert!(entries[0].newly_ready, "{entries:?}");
    viewer::scope(p.id.clone(), async {
        let entries = state
            .db
            .radar_entries("fire", &policy(&state, &p, "fire", false))
            .await
            .unwrap();
        assert!(!entries[0].newly_ready);
        let mut req = request(0);
        req.preferred_audio_lang = None;
        let profile = play::prepare(&state, &mut req).await.unwrap().unwrap();
        assert_eq!(profile.id, p.id);
        assert_eq!(req.preferred_audio_lang.as_deref(), Some("ja"));
    })
    .await
}

#[tokio::test]
async fn turning_full_subtitles_on_or_off_rechecks_radar_at_once() {
    let (_dir, state) = brain().await;
    publish(&state, &[disk(0)]).await;
    assert!(
        state
            .hub
            .register_disconnected_device(DeviceProfile::fire_tv_aftdct31("fire"))
    );
    crate::household::apply_playback_prefs_patch(
        &state,
        velvet_proto::PlaybackPrefsPatch {
            audio_lang: Some("en".into()),
            subtitle_lang: Some("fr".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    follow(&state, "movie:4321", None).await;
    let assessed = async || {
        let (prefs, dialogue_optional) = criteria(&state, EVERYONE).await.unwrap();
        let entries = state
            .db
            .radar_entries("fire", &policy(&state, &prefs, "fire", dialogue_optional))
            .await
            .unwrap();
        (entries[0].assessment.clone(), entries[0].newly_ready)
    };
    let due = async || {
        let now = Utc::now().timestamp();
        !state.db.radar_due(now, 1).await.unwrap().is_empty()
    };
    worker::tick(&state).await.unwrap();
    let (before, ready) = assessed().await;
    assert!(before.checked_at > 0 && !ready, "{before:?}");

    // The old verdict is withdrawn with the change, not at its next check.
    default_subtitles(&state, "off").await;
    assert_eq!(assessed().await.0.checked_at, 0);
    assert!(due().await);
    worker::tick(&state).await.unwrap();
    assert!(assessed().await.1);

    // Neither mode asks for dialogue, so nothing needs another look.
    default_subtitles(&state, "forced_only").await;
    assert!(assessed().await.1 && !due().await);

    default_subtitles(&state, "on").await;
    assert_eq!(assessed().await.0.checked_at, 0);
    worker::tick(&state).await.unwrap();
    let (after, ready) = assessed().await;
    assert!(after.checked_at > 0 && !ready, "{after:?}");
}

/// Change the saved setting without the invalidation that goes with it.
async fn store_default_subtitles(state: &BrainState, mode: &str) {
    let mut prefs = crate::household::load_playback_prefs(state).await.unwrap();
    prefs.subtitle_default = mode.into();
    let raw = serde_json::to_string(&prefs).unwrap();
    let key = crate::household::PLAYBACK_PREFS_KEY;
    state.db.kv_set(key, &raw).await.unwrap();
}

#[tokio::test]
async fn a_verdict_from_the_other_subtitle_setting_is_unusable_even_before_a_recheck() {
    for (made, now) in [("on", "off"), ("off", "on"), ("forced_only", "on")] {
        let (_dir, state) = brain().await;
        publish(&state, &[disk(0)]).await;
        assert!(
            state
                .hub
                .register_disconnected_device(DeviceProfile::fire_tv_aftdct31("fire"))
        );
        store_default_subtitles(&state, made).await;
        let key = follow(&state, "movie:4321", None).await;
        worker::tick(&state).await.unwrap();
        let usable = async || {
            let (prefs, dialogue_optional) = criteria(&state, EVERYONE).await.unwrap();
            let current = policy(&state, &prefs, "fire", dialogue_optional);
            let entry = state.db.radar_entries("fire", &current).await.unwrap();
            let samples = state.db.radar_samples("fire", &current).await.unwrap();
            let hint = state
                .radar
                .hint(EVERYONE, &key, "fire", &current, &request(0));
            [entry[0].newly_ready, !samples.is_empty(), hint.is_some()]
        };
        assert_eq!(usable().await, [true; 3], "{made}");
        store_default_subtitles(&state, now).await;
        assert_eq!(usable().await, [false; 3], "{made} then {now}");
        store_default_subtitles(&state, made).await;
        assert_eq!(usable().await, [true; 3], "nothing was withdrawn");
    }
}

#[tokio::test]
async fn an_upgrade_rechecks_a_miss_that_demanded_subtitles_the_viewer_has_off() {
    let (_dir, state) = brain().await;
    publish(&state, &[disk(0)]).await;
    assert!(
        state
            .hub
            .register_disconnected_device(DeviceProfile::fire_tv_aftdct31("fire"))
    );
    let stored = |id: &str, mode: &str| {
        let profile = Profile {
            id: id.into(),
            name: id.into(),
            ..Profile::everyone()
        };
        let playback = velvet_proto::PlaybackPrefs {
            audio_lang: "en".into(),
            subtitle_lang: "fr".into(),
            subtitle_default: mode.into(),
            ..Default::default()
        };
        velvet_db::profiles::StoredProfile {
            profile,
            playback: Default::default(),
        }
        .with_playback(playback)
    };
    let deadline = Utc::now().timestamp() + 86400;
    // Older releases never marked a policy. `new` was judged by this one.
    let viewers = [
        ("profile:on", "on", false, false),
        ("profile:forced", "forced_only", false, true),
        ("profile:off", "off", false, true),
        ("profile:seen", "off", false, true),
        ("profile:new", "off", true, false),
    ];
    for (id, mode, marked, _) in viewers {
        let stored = stored(id, mode);
        state.db.store_profile(&stored).await.unwrap();
        viewer::scope(id.into(), async {
            let key = follow(&state, "movie:4321", None).await;
            let job = state.db.radar_due(0, 1).await.unwrap().remove(0);
            let fingerprint = policy(&state, &stored.profile, "fire", marked);
            let mut result = Assessment {
                checked_at: deadline - 86400,
                total: 1,
                ..Default::default()
            };
            if id == "profile:seen" {
                result.state = Readiness::Ready;
                result.confidence = Confidence::Confirmed;
                let db = &state.db;
                assert!(
                    db.radar_publish(&job, "fire", &fingerprint, &result, None)
                        .await
                        .unwrap()
                );
                assert!(
                    db.radar_dismiss(id, &key, &job.revision, "fire", &fingerprint)
                        .await
                        .unwrap()
                );
                result.state = Readiness::Found;
                result.confidence = Confidence::Unknown;
            }
            assert!(
                state
                    .db
                    .radar_publish(&job, "fire", &fingerprint, &result, None)
                    .await
                    .unwrap()
            );
            assert!(state.db.radar_schedule(&job, deadline, 4).await.unwrap());
        })
        .await;
    }
    let due = async || {
        let now = Utc::now().timestamp();
        let jobs = state.db.radar_due(now, 10).await.unwrap();
        assert!(jobs.iter().all(|job| job.misses == 4));
        jobs.into_iter()
            .map(|job| job.viewer)
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert!(due().await.is_empty());
    state.recheck_radar_after_restart().await.unwrap();
    let woken = viewers.iter().filter(|v| v.3).map(|v| v.0.to_owned());
    assert_eq!(due().await, woken.collect());

    worker::tick(&state).await.unwrap();
    assert!(due().await.is_empty());
    for (id, _, _, wakes) in viewers {
        viewer::scope(id.into(), async {
            let (prefs, dialogue_optional) = criteria(&state, id).await.unwrap();
            let current = policy(&state, &prefs, "fire", dialogue_optional);
            let entry = state.db.radar_entries("fire", &current).await.unwrap();
            let ready = entry[0].assessment.state == Readiness::Ready;
            assert_eq!(ready, wakes, "{id} {entry:?}");
            assert_eq!(entry[0].newly_ready, wakes && id != "profile:seen", "{id}");
            if !wakes {
                assert_eq!(entry[0].assessment.checked_at, deadline - 86400, "{id}");
            }
        })
        .await;
    }
}

#[test]
fn both_players_receive_the_track_choice_used_for_ranking() {
    let mut req = request(1);
    req.kind = MediaKind::Anime;
    let tracks =
        |r: &velvet_proto::StreamResolveRequest| BrainState::playback_languages(r, Some("ja"));
    req.audio_mode = Some("dub".into());
    assert_eq!(tracks(&req), ("dub", Some("en".into()), None));
    req.preferred_subtitle_lang = Some("fre".into());
    assert_eq!(tracks(&req), ("dub", Some("fr".into()), Some("fr".into())));
    req.preferred_audio_lang = Some("eng".into());
    req.audio_mode = Some("dual".into());
    assert_eq!(tracks(&req), ("dual", Some("en".into()), Some("fr".into())));
    req.audio_mode = Some("sub".into());
    assert_eq!(tracks(&req), ("sub", Some("ja".into()), Some("fr".into())));
    req.audio_mode = Some("original".into());
    req.preferred_audio_lang = None;
    req.preferred_subtitle_lang = None;
    assert_eq!(tracks(&req), ("original", Some("ja".into()), None));
}

#[test]
fn use_a_fresh_matching_file_for_next_and_preserve_pins_manual_order_and_vetoes() {
    let first = torrent(2, "0000000000000000000000000000000000000001");
    let next = torrent(2, "0000000000000000000000000000000000000002");
    let hint = test_hint(2, &next);
    let mut response = StreamResolveResponse {
        resolve_status: None,
        degraded_providers: Vec::new(),
        audio_mode: None,
        preferred_audio_lang: None,
        preferred_subtitle_lang: None,
        elapsed_ms: 1,
        season_plan: None,
        auto_play: Some(first.clone()),
        episode_parts: Vec::new(),
        continuations: Vec::new(),
        auto_fallback_indices: None,
        candidates: vec![first.clone(), next.clone()],
        original_language: None,
    };
    play::choose(&mut response, Balanced, Some(&hint), None);
    assert_eq!(response.auto_play.as_ref().unwrap().id, next.id);
    assert_eq!(response.candidates[0].id, first.id);
    response.season_plan = Some(SeasonPlan {
        sources: vec![SeasonSource {
            remembered: true,
            index: 0,
            ..Default::default()
        }],
        ..Default::default()
    });
    play::choose(&mut response, Flexible, Some(&hint), None);
    assert_eq!(response.auto_play.as_ref().unwrap().id, first.id);
    response.season_plan = None;
    response.candidates[1].veto = 1;
    play::choose(&mut response, Exact, Some(&hint), None);
    assert!(response.auto_play.is_none());
    assert_eq!(response.auto_fallback_indices, Some(Vec::new()));
    assert_eq!(response.candidates.len(), 2);
}

async fn dated_season(state: &BrainState, status: &str) {
    let episodes = (1..=3)
        .map(|episode| json!({
            "season_number":1, "episode_number":episode, "air_date":"2021-01-01", "episode_type":"standard",
        }))
        .collect::<Vec<_>>();
    state
        .db
        .kv_set(
            "tmdb:tv:4321",
            &json!({
                "id":4321, "original_language":"en", "status":status,
                "seasons":[{"season_number":1, "episode_count":3}]
            })
            .to_string(),
        )
        .await
        .unwrap();
    state
        .db
        .kv_set(
            "tmdb:tv:4321:s:1",
            &json!({"episodes":episodes}).to_string(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn two_rooms_follow_the_same_show_for_different_episodes_and_languages() -> anyhow::Result<()>
{
    let (_dir, state) = brain().await;
    let (a, _a_rx) = state.hub.connect().unwrap();
    let (b, _b_rx) = state.hub.connect().unwrap();
    assert!(
        state
            .hub
            .register_device(a, DeviceProfile::fire_tv_aftdct31("fire"))
    );
    assert!(
        state
            .hub
            .register_device(b, DeviceProfile::chromecast_sabrina("cast"))
    );
    dated_season(&state, "Ended").await;
    let mut second = disk(2);
    second.facts.as_mut().unwrap().audio_tracks_json =
        r#"[{"track_idx":1,"codec":"aac","lang":"eng","channels":2},{"track_idx":2,"codec":"aac","lang":"fra","channels":2}]"#.into();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/api/v1", listener.local_addr()?);
    let server = tokio::spawn(crate::http::serve(listener, state.clone()));
    let client = reqwest::Client::new();
    let post = |device: &str, path: &str, body: Value| {
        client
            .post(format!("{base}/{path}"))
            .header("x-velvet-device", device)
            .json(&body)
    };
    let select = async |device: &str, id: &str| -> anyhow::Result<()> {
        post(
            device,
            "profiles/select",
            json!({"device_id":device,"profile_id":id}),
        )
        .send()
        .await?
        .error_for_status()?;
        Ok(())
    };
    let enroll = async |device: &str,
                        name: &str,
                        language: &str,
                        mode: &str|
           -> anyhow::Result<String> {
        let profile = post(
            device,
            "profiles",
            json!({"name":name,"audio_language":language}),
        )
        .send()
        .await?
        .error_for_status()?
        .json::<Profile>()
        .await?;
        select(device, &profile.id).await?;
        if mode == "copy" {
            // A completed first episode under a legacy title spelling.
            viewer::scope(
                profile.id.clone(),
                state
                    .db
                    .upsert_watch_progress(&velvet_proto::WatchProgress {
                        media_id: "tv:4321".into(),
                        kind: MediaKind::Series,
                        title: "Story".into(),
                        season: Some(1),
                        episode: Some(1),
                        position_secs: 1500.,
                        duration_secs: Some(1500.),
                        percent: 100.,
                        watched: true,
                        last_played: Utc::now(),
                    }),
            )
            .await?;
        }
        post(device,"radar",json!({"media_id":"series:4321","kind":"series","title":"Story","mode":mode,"season":1}))
            .header("x-velvet-profile",&profile.id).send().await?.error_for_status()?;
        Ok(profile.id)
    };
    let read = async |device: &str, profile: &str| -> anyhow::Result<velvet_proto::radar::Entry> {
        let mut radar = client
            .get(format!("{base}/radar"))
            .header("x-velvet-device", device)
            .header("x-velvet-profile", profile)
            .send()
            .await?
            .error_for_status()?
            .json::<Radar>()
            .await?;
        assert_eq!(radar.items.len(), 1);
        Ok(radar.items.remove(0))
    };
    let sam = enroll("fire", "Sam", "fr", "copy").await?;
    let lee = enroll("cast", "Lee", "en", "season").await?;
    assert!(!state.db.is_saved("series:4321", None));
    publish(&state, &[disk(1), second, disk(3)]).await;
    for _ in 0..2 {
        worker::tick(&state).await?;
    }
    let single = read("fire", &sam).await?;
    let season = read("cast", &lee).await?;
    assert_eq!(single.request.episode, Some(2));
    assert_eq!(season.assessment.total, 3);
    assert!(
        single.newly_ready && season.newly_ready,
        "{single:?} {season:?}"
    );
    // Graduated arrivals surface in Saved TV with exact episode targeting
    // rather than injecting a separate Home rail.
    let arrival = async |device: &str, profile: &str| -> anyhow::Result<velvet_proto::MediaItem> {
        let home = client
            .get(format!("{base}/home"))
            .header("x-velvet-device", device)
            .header("x-velvet-profile", profile)
            .send()
            .await?
            .error_for_status()?
            .json::<velvet_proto::HomeSnapshot>()
            .await?;
        assert!(
            home.rails.iter().all(|r| r.id != "newly_ready_tv"),
            "Newly Ready no longer injects a separate Home rail"
        );
        let saved = client
            .get(format!("{base}/feed/saved_tv"))
            .header("x-velvet-device", device)
            .header("x-velvet-profile", profile)
            .send()
            .await?
            .error_for_status()?
            .json::<velvet_proto::FeedPageResponse>()
            .await?;
        assert_eq!(saved.items.len(), 1);
        Ok(saved.items.into_iter().next().unwrap())
    };
    let card = arrival("fire", &sam).await?;
    assert_eq!(card.up_next.map(|n| (n.season, n.episode)), Some((1, 2)));
    assert!(
        card.progress.is_none(),
        "Sam's E1 progress is not the E2 bookmark"
    );
    let card = arrival("cast", &lee).await?;
    assert_eq!(card.up_next.map(|n| (n.season, n.episode)), Some((1, 1)));
    assert!(card.progress.is_none());
    // The finale is gone. Only Lee's full-season promise should change.
    state
        .db
        .apply_local_scan(&[], &[], &[disk(3).file.file_id])
        .await?;
    state.refresh_radar_inventory(&["series:4321".into()]).await;
    for _ in 0..2 {
        worker::tick(&state).await?;
    }
    select("fire", &lee).await?;
    let incomplete = read("fire", &lee).await?;
    assert_eq!(incomplete.assessment.found, 2);
    assert!(!incomplete.newly_ready);
    select("cast", &sam).await?;
    let moved = read("cast", &sam).await?;
    assert_eq!(moved.revision, single.revision);
    assert!(moved.newly_ready, "{moved:?}");
    server.abort();
    Ok(())
}

#[tokio::test]
async fn arrival_chooses_the_followed_season_and_only_its_own_resume_point() -> anyhow::Result<()> {
    let (_dir, state) = brain().await;
    let db = &state.db;
    db.set_saved("series:4321", MediaKind::Series, "Story", None, true)
        .await?;
    let first = Utc::now() - chrono::Duration::minutes(6);
    for (i, (id, season, episode, seconds)) in [
        ("tv:4321", 2, 1, 1500.),
        ("anime:4321", 2, 2, 1500.),
        ("series:4321", 2, 2, 315.),
        ("tv:4321", 1, 5, 800.),
    ]
    .into_iter()
    .enumerate()
    {
        db.upsert_watch_progress(&velvet_proto::WatchProgress {
            media_id: id.into(),
            kind: MediaKind::Series,
            title: "Story".into(),
            season: Some(season),
            episode: Some(episode),
            position_secs: seconds,
            duration_secs: Some(1500.),
            percent: (seconds / 15.) as f32,
            watched: seconds == 1500.,
            last_played: first + chrono::Duration::minutes(i as i64),
        })
        .await?;
    }
    let item = db.saved_items("all", 1, 1).await?.0.remove(0);
    assert_eq!(item.progress.as_ref().unwrap().position_secs, 800.);
    let mut arrival = velvet_proto::radar::Entry {
        request: Request {
            media_id: "series:4321".into(),
            title: "Story".into(),
            kind: MediaKind::Series,
            mode: Mode::Season,
            season: Some(2),
            episode: None,
            work_id: None,
        },
        assessment: Assessment {
            total: 3,
            ..Default::default()
        },
        revision: "first".into(),
        newly_ready: true,
        newly_found: false,
        arrived: true,
    };
    let card = progress::arrival_card(&state, &arrival, item.clone())
        .await
        .unwrap();
    assert_eq!(card.up_next.map(|n| (n.season, n.episode)), Some((2, 2)));
    assert_eq!(card.progress.unwrap().position_secs, 315.);
    // An explicit follow stays on its chosen episode, even when another
    // episode in this very season has an unfinished bookmark.
    arrival.request.mode = Mode::Copy;
    arrival.request.episode = Some(3);
    let card = progress::arrival_card(&state, &arrival, item)
        .await
        .unwrap();
    assert_eq!(card.up_next.map(|n| (n.season, n.episode)), Some((2, 3)));
    assert!(card.progress.is_none());
    Ok(())
}

#[tokio::test]
async fn native_arrival_uses_the_monitored_cour_over_the_saved_parent() -> anyhow::Result<()> {
    use velvet_proto::{AliasSpan, EntityAlias, EntityKind, WorkDomain, WorkRecord};
    let (_dir, state) = brain().await;
    let db = &state.db;
    let wid = db
        .create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "Story 2",
        ))
        .await?;
    db.upsert_alias(&EntityAlias::new("anilist", "anime", "70001", wid))
        .await?;
    let mut alias = EntityAlias::new("tmdb", "tv", "4321", wid);
    alias.provenance = "crosswalk".into();
    alias.span = Some(AliasSpan {
        season: Some(1),
        ep_start: Some(13),
        ep_end: Some(15),
        work_ep_start: Some(1),
    });
    db.upsert_alias(&alias).await?;
    db.set_saved("anime:4321", MediaKind::Anime, "Story", Some(wid), true)
        .await?;
    for (ep, pos) in [(13, 1500.), (14, 423.), (2, 555.)] {
        db.upsert_watch_progress(&velvet_proto::WatchProgress {
            media_id: "anime:4321".into(),
            kind: MediaKind::Anime,
            title: "Story".into(),
            season: Some(1),
            episode: Some(ep),
            position_secs: pos,
            duration_secs: Some(1500.),
            percent: (pos / 15.) as f32,
            watched: pos == 1500.,
            last_played: Utc::now(),
        })
        .await?;
    }
    let item = db.saved_items("all", 1, 1).await?.0.remove(0);
    assert_eq!(item.id, "anime:4321");
    for id in ["al:70001".to_string(), format!("work:{wid}")] {
        let arrival = velvet_proto::radar::Entry {
            request: Request {
                media_id: id.clone(),
                title: "Story 2".into(),
                kind: MediaKind::Anime,
                mode: Mode::Season,
                season: Some(1),
                episode: None,
                work_id: Some(wid),
            },
            assessment: Assessment {
                total: 3,
                ..Default::default()
            },
            revision: "cour-2".into(),
            newly_ready: true,
            newly_found: false,
            arrived: true,
        };
        let card = progress::arrival_card(&state, &arrival, item.clone())
            .await
            .unwrap();
        assert_eq!(card.id, id);
        assert_eq!(card.work_id, Some(wid));
        assert_eq!(card.title, "Story 2");
        assert_eq!(card.ids, velvet_proto::ExternalIds::default());
        assert_eq!(card.up_next.map(|n| (n.season, n.episode)), Some((1, 2)));
        let progress = card.progress.unwrap();
        assert_eq!(progress.media_id, id);
        assert_eq!(progress.position_secs, 423.);
    }
    Ok(())
}

#[tokio::test]
async fn closed_season_requires_every_file_and_recovers_without_reannouncing_after_dismissal() {
    let (_dir, state) = brain().await;
    let screen = "fire";
    assert!(
        state
            .hub
            .register_disconnected_device(DeviceProfile::fire_tv_aftdct31(screen))
    );
    dated_season(&state, "Returning Series").await;
    let watch = Request {
        media_id: "series:4321".into(),
        title: "Story".into(),
        kind: MediaKind::Series,
        mode: Mode::Season,
        season: Some(1),
        episode: None,
        work_id: None,
    };
    let (key, _) = state
        .db
        .set_saved(&watch.media_id, watch.kind, &watch.title, None, true)
        .await
        .unwrap();
    assert!(state.db.monitor_title(&key, &watch).await.unwrap());
    let fingerprint = policy(
        &state,
        &preferences(&state, EVERYONE).await.unwrap(),
        screen,
        false,
    );
    let entries = || state.db.radar_entries(screen, &fingerprint);
    publish(&state, &[disk(1), disk(2), disk(3)]).await;
    assert!(!worker::tick(&state).await.unwrap());
    let waiting = entries().await.unwrap().remove(0);
    assert_eq!(waiting.assessment.state, Readiness::Waiting, "{waiting:?}");
    assert!(!waiting.newly_ready);

    dated_season(&state, "Ended").await;
    state.refresh_radar(None).await;
    worker::tick(&state).await.unwrap();
    let ready = entries().await.unwrap().remove(0);
    assert_eq!(
        ready.assessment.confidence,
        Confidence::Confirmed,
        "{ready:?}"
    );
    assert_eq!(ready.assessment.total, 3);
    assert!(ready.newly_ready);
    assert!(
        state
            .radar
            .hint(EVERYONE, &key, screen, &fingerprint, &request(2))
            .is_some()
    );

    state
        .db
        .apply_local_scan(&[], &[], &[disk(2).file.file_id])
        .await
        .unwrap();
    state.refresh_radar(None).await;
    assert!(!entries().await.unwrap()[0].newly_ready);
    assert!(
        state
            .radar
            .hint(EVERYONE, &key, screen, &fingerprint, &request(2))
            .is_none()
    );
    worker::tick(&state).await.unwrap();
    let incomplete = entries().await.unwrap().remove(0);
    assert_eq!(incomplete.assessment.found, 2, "{incomplete:?}");
    assert_ne!(incomplete.assessment.state, Readiness::Ready);

    publish(&state, &[disk(2)]).await;
    state.refresh_radar(None).await;
    worker::tick(&state).await.unwrap();
    assert!(entries().await.unwrap()[0].newly_ready);
    assert!(
        state
            .db
            .radar_dismiss(EVERYONE, &key, &ready.revision, screen, &fingerprint)
            .await
            .unwrap()
    );
    state.db.recheck_ready_after_restart().await.unwrap();
    worker::tick(&state).await.unwrap();
    let restored = entries().await.unwrap().remove(0);
    assert_eq!(restored.assessment.state, Readiness::Ready);
    assert!(!restored.newly_ready);
}

#[tokio::test]
async fn graduation_threshold_respects_source_matching_and_partitions_saved_and_radar()
-> anyhow::Result<()> {
    let (_dir, state) = brain().await;
    let screen = "fire";
    assert!(
        state
            .hub
            .register_disconnected_device(DeviceProfile::fire_tv_aftdct31(screen))
    );
    let addr = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/api/v1", addr.local_addr()?);
    let server = tokio::spawn(crate::http::serve(addr, state.clone()));
    let client = reqwest::Client::new();
    let fetch_ids = |feed: &str| {
        let client = client.clone();
        let url = format!("{base}/feed/{feed}");
        async move {
            let page = client
                .get(url)
                .header("x-velvet-device", screen)
                .send()
                .await?
                .error_for_status()?
                .json::<velvet_proto::FeedPageResponse>()
                .await?;
            Ok::<Vec<String>, anyhow::Error>(page.items.into_iter().map(|i| i.id).collect())
        }
    };

    // Save an older playable movie, a waiting movie, a brand-new waiting series (S1),
    // and an ongoing series (S2 on Radar while S1 is already playable).
    let (m_wait_key, _) = state
        .db
        .set_saved("movie:9001", MediaKind::Movie, "Waiting Film", None, true)
        .await?;
    let (s_new_key, _) = state
        .db
        .set_saved(
            "series:9002",
            MediaKind::Series,
            "Brand New Show",
            None,
            true,
        )
        .await?;
    let (s_mix_key, _) = state
        .db
        .set_saved("series:9003", MediaKind::Series, "Ongoing Show", None, true)
        .await?;
    // Ensure a newer regular saved movie sits ahead of `movie:9001` in saved_at order.
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    state
        .db
        .set_saved("movie:9000", MediaKind::Movie, "Playable Film", None, true)
        .await?;

    state
        .db
        .monitor_title(
            &m_wait_key,
            &Request {
                media_id: "movie:9001".into(),
                title: "Waiting Film".into(),
                kind: MediaKind::Movie,
                mode: Mode::Copy,
                season: None,
                episode: None,
                work_id: None,
            },
        )
        .await?;
    state
        .db
        .monitor_title(
            &s_new_key,
            &Request {
                media_id: "series:9002".into(),
                title: "Brand New Show".into(),
                kind: MediaKind::Series,
                mode: Mode::Season,
                season: Some(1),
                episode: None,
                work_id: None,
            },
        )
        .await?;
    state
        .db
        .monitor_title(
            &s_mix_key,
            &Request {
                media_id: "series:9003".into(),
                title: "Ongoing Show".into(),
                kind: MediaKind::Series,
                mode: Mode::Season,
                season: Some(2),
                episode: None,
                work_id: None,
            },
        )
        .await?;

    // Waiting state:
    // - Waiting movie is strictly in radar_movies, excluded from saved_movies.
    // - Brand-new S1 show (found == 0, no progress) is strictly in radar_tv, excluded from saved_tv.
    // - Mixed-state S2 show appears in BOTH saved_tv and radar_tv.
    assert_eq!(fetch_ids("saved_movies").await?, vec!["movie:9000"]);
    assert_eq!(fetch_ids("radar_movies").await?, vec!["movie:9001"]);
    assert_eq!(fetch_ids("saved_tv").await?, vec!["series:9003"]);
    let radar_tv = fetch_ids("radar_tv").await?;
    assert!(radar_tv.contains(&"series:9002".to_string()));
    assert!(radar_tv.contains(&"series:9003".to_string()));

    // Mark `movie:9001` as Ready with Likely confidence for Everyone's policy (Balanced).
    let stored_balanced = crate::profiles::everyone(&state).await?;
    assert_eq!(
        stored_balanced.profile.source_matching,
        SourceMatching::Balanced
    );
    let fp_balanced = policy(&state, &stored_balanced.profile, screen, false);
    let watch = state
        .db
        .radar_due(Utc::now().timestamp() + 3600, 16)
        .await?
        .into_iter()
        .find(|m| m.key == m_wait_key)
        .expect("waiting movie monitor");
    let rev = watch.revision.clone();
    let likely = Assessment {
        state: Readiness::Ready,
        confidence: Confidence::Likely,
        summary: "Likely match available".into(),
        found: 1,
        total: 1,
        checked_at: Utc::now().timestamp(),
    };
    state
        .db
        .radar_publish(&watch, screen, &fp_balanced, &likely, None)
        .await?;

    // Under Balanced, Likely graduates: `movie:9001` leaves radar_movies and jumps to slot 0 of saved_movies!
    assert!(fetch_ids("radar_movies").await?.is_empty());
    assert_eq!(
        fetch_ids("saved_movies").await?,
        vec!["movie:9001", "movie:9000"]
    );
    let radar_res = client
        .get(format!("{base}/radar"))
        .header("x-velvet-device", screen)
        .send()
        .await?
        .error_for_status()?
        .json::<velvet_proto::radar::Radar>()
        .await?;
    let entry = radar_res
        .items
        .iter()
        .find(|e| e.request.media_id == "movie:9001")
        .unwrap();
    assert!(
        entry.newly_ready,
        "Balanced should mark Likely as newly_ready"
    );

    // Under Exact, the same Likely result stays in Radar and does NOT graduate.
    let mut stored_exact = stored_balanced.clone();
    stored_exact.profile.source_matching = SourceMatching::Exact;
    state.db.store_profile(&stored_exact).await?;
    let fp_exact = policy(&state, &stored_exact.profile, screen, false);
    state
        .db
        .radar_publish(&watch, screen, &fp_exact, &likely, None)
        .await?;
    assert_eq!(fetch_ids("radar_movies").await?, vec!["movie:9001"]);
    assert_eq!(fetch_ids("saved_movies").await?, vec!["movie:9000"]);
    let exact_res = client
        .get(format!("{base}/radar"))
        .header("x-velvet-device", screen)
        .send()
        .await?
        .error_for_status()?
        .json::<velvet_proto::radar::Radar>()
        .await?;
    assert!(
        !exact_res
            .items
            .iter()
            .find(|e| e.request.media_id == "movie:9001")
            .unwrap()
            .newly_ready,
        "Exact must not graduate Likely"
    );

    // Switch back to Balanced (and re-publish for its policy) and dismiss the Likely arrival —
    // clears newly_ready and restores normal order!
    state.db.store_profile(&stored_balanced).await?;
    state
        .db
        .radar_publish(&watch, screen, &fp_balanced, &likely, None)
        .await?;
    client
        .post(format!("{base}/radar"))
        .header("x-velvet-device", screen)
        .json(&json!({"mode":"dismiss","media_id":"movie:9001","revision":rev}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        fetch_ids("saved_movies").await?,
        vec!["movie:9000", "movie:9001"]
    );
    assert!(fetch_ids("radar_movies").await?.is_empty());

    server.abort();
    Ok(())
}

#[tokio::test]
async fn already_available_movie_short_circuits_enrollment_and_saves_without_monitoring()
-> anyhow::Result<()> {
    let (_dir, state) = brain().await;
    let mut movie = disk(0);
    movie.facts.as_mut().unwrap().vcodec = Some("av1".into());
    publish(&state, &[movie]).await;
    for tv in [
        DeviceProfile::fire_tv_aftdct31("fire"),
        DeviceProfile::chromecast_sabrina("cast"),
    ] {
        assert!(state.hub.register_disconnected_device(tv));
    }
    let addr = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/api/v1", addr.local_addr()?);
    let server = tokio::spawn(crate::http::serve(addr, state.clone()));
    let client = reqwest::Client::new();

    let copy = json!({"mode":"copy","kind":"movie","media_id":"movie:4321","title":"Story"});
    // Compatible TV (fire supports AV1): saves without starting a monitor.
    let res: Radar = client
        .post(format!("{base}/radar"))
        .header("x-velvet-device", "fire")
        .json(&copy)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(res.outcome.as_deref(), Some("already_available"));
    assert!(res.items.is_empty());
    assert!(res.coverage.as_ref().is_some_and(|c| c.tier == "confirm"));
    assert!(state.db.is_saved("movie:4321", None));
    assert!(!state.db.has_monitors().await?);

    // Incompatible TV (cast cannot decode AV1): enrolls on Radar normally.
    let enrolled: Radar = client
        .post(format!("{base}/radar"))
        .header("x-velvet-device", "cast")
        .json(&copy)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(enrolled.outcome.is_none());
    assert_eq!(enrolled.items.len(), 1);
    assert!(state.db.has_monitors().await?);

    server.abort();
    Ok(())
}

#[tokio::test]
async fn source_found_arrival_and_progress_keep_movies_in_saved_without_staleness_flicker()
-> anyhow::Result<()> {
    let (_dir, state) = brain().await;
    let screen = "fire";
    assert!(
        state
            .hub
            .register_disconnected_device(DeviceProfile::fire_tv_aftdct31(screen))
    );
    let addr = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/api/v1", addr.local_addr()?);
    let server = tokio::spawn(crate::http::serve(addr, state.clone()));
    let client = reqwest::Client::new();
    let fetch_ids = |feed: &str, dev: &str| {
        let client = client.clone();
        let url = format!("{base}/feed/{feed}");
        let dev = dev.to_owned();
        async move {
            let mut req = client.get(url);
            if !dev.is_empty() {
                req = req.header("x-velvet-device", dev);
            }
            let page = req
                .send()
                .await?
                .error_for_status()?
                .json::<velvet_proto::FeedPageResponse>()
                .await?;
            Ok::<Vec<String>, anyhow::Error>(page.items.into_iter().map(|i| i.id).collect())
        }
    };

    // A movie with existing watch progress stays in saved_movies even while Waiting on Radar.
    let (watched_key, _) = state
        .db
        .set_saved("movie:9101", MediaKind::Movie, "Half Watched", None, true)
        .await?;
    state
        .db
        .upsert_watch_progress(&velvet_proto::WatchProgress {
            media_id: "movie:9101".into(),
            kind: MediaKind::Movie,
            title: "Half Watched".into(),
            season: None,
            episode: None,
            position_secs: 600.,
            duration_secs: Some(3600.),
            percent: 16.6,
            watched: false,
            last_played: Utc::now(),
        })
        .await?;
    state
        .db
        .monitor_title(
            &watched_key,
            &Request {
                media_id: "movie:9101".into(),
                title: "Half Watched".into(),
                kind: MediaKind::Movie,
                mode: Mode::Copy,
                season: None,
                episode: None,
                work_id: None,
            },
        )
        .await?;
    assert_eq!(fetch_ids("saved_movies", screen).await?, vec!["movie:9101"]);

    // An actionable Source found arrival moves a movie out of radar_movies and to the top of saved_movies.
    let (pm_key, _) = state
        .db
        .set_saved(
            "movie:9102",
            MediaKind::Movie,
            "Premiumize Drop",
            None,
            true,
        )
        .await?;
    state
        .db
        .monitor_title(
            &pm_key,
            &Request {
                media_id: "movie:9102".into(),
                title: "Premiumize Drop".into(),
                kind: MediaKind::Movie,
                mode: Mode::Copy,
                season: None,
                episode: None,
                work_id: None,
            },
        )
        .await?;
    let watch = state
        .db
        .radar_due(Utc::now().timestamp() + 3600, 16)
        .await?
        .into_iter()
        .find(|m| m.key == pm_key)
        .expect("pm monitor");
    let profile = crate::profiles::everyone(&state).await?.profile;
    let fp = policy(&state, &profile, screen, false);
    let found = Assessment {
        state: Readiness::Found,
        confidence: Confidence::Unknown,
        summary: "Copy found on Premiumize · Audio and picture checked when you play.".into(),
        found: 1,
        total: 1,
        checked_at: Utc::now().timestamp(),
    };
    state
        .db
        .radar_publish_with_sources(
            &watch,
            screen,
            &fp,
            &found,
            None,
            velvet_db::radar::Sources {
                actionable_found: true,
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(
        fetch_ids("saved_movies", screen).await?,
        vec!["movie:9102", "movie:9101"]
    );
    assert_eq!(fetch_ids("radar_movies", screen).await?, vec!["movie:9101"]);

    // Even with no TV selected (empty device header), durable `arrived` keeps movie:9102 in saved_movies.
    let no_tv_saved = fetch_ids("saved_movies", "").await?;
    assert!(no_tv_saved.contains(&"movie:9102".to_string()));

    // Dismissing Source found clears newly_found while keeping movie:9102 in saved_movies.
    client
        .post(format!("{base}/radar"))
        .header("x-velvet-device", screen)
        .json(&json!({"mode":"dismiss","media_id":"movie:9102","revision":watch.revision,"milestone":"found"}))
        .send()
        .await?
        .error_for_status()?;
    let after_dismiss: Radar = client
        .get(format!("{base}/radar"))
        .header("x-velvet-device", screen)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let pm_entry = after_dismiss
        .items
        .iter()
        .find(|e| e.request.media_id == "movie:9102")
        .unwrap();
    assert!(!pm_entry.newly_found);
    assert!(pm_entry.arrived);
    assert!(
        fetch_ids("saved_movies", screen)
            .await?
            .contains(&"movie:9102".to_string())
    );

    // Another TV ("cast") whose live verdict is a non-actionable Found (including
    // prefixed partial-season summaries) does NOT inherit fire's durable `arrived_at`.
    let cast_fp = policy(&state, &profile, "cast", false);
    let non_actionable = Assessment {
        state: Readiness::Found,
        confidence: Confidence::Unknown,
        summary: "5 of 8 episodes found · Waiting for a playable copy for this TV.".into(),
        found: 5,
        total: 8,
        checked_at: Utc::now().timestamp(),
    };
    state
        .db
        .radar_publish_with_sources(
            &watch,
            "cast",
            &cast_fp,
            &non_actionable,
            None,
            velvet_db::radar::Sources::default(),
        )
        .await?;
    assert!(
        !fetch_ids("saved_movies", "cast")
            .await?
            .contains(&"movie:9102".to_string()),
        "TV with non-actionable Found must not inherit another TV's arrival"
    );

    // Same-revision Ready upgrade racing an unacknowledged Found-milestone HTTP dismiss
    // preserves newly_ready (while acknowledging only found_acknowledged).
    let (race_key, _) = state
        .db
        .set_saved("movie:9103", MediaKind::Movie, "Race Film", None, true)
        .await?;
    state
        .db
        .monitor_title(
            &race_key,
            &Request {
                media_id: "movie:9103".into(),
                title: "Race Film".into(),
                kind: MediaKind::Movie,
                mode: Mode::Copy,
                season: None,
                episode: None,
                work_id: None,
            },
        )
        .await?;
    let race_watch = state
        .db
        .radar_due(Utc::now().timestamp() + 3600, 16)
        .await?
        .into_iter()
        .find(|m| m.key == race_key)
        .expect("race monitor");
    state
        .db
        .radar_publish_with_sources(
            &race_watch,
            screen,
            &fp,
            &found,
            None,
            velvet_db::radar::Sources {
                actionable_found: true,
                ..Default::default()
            },
        )
        .await?;
    let ready = Assessment {
        state: Readiness::Ready,
        confidence: Confidence::Confirmed,
        summary: "1080p copy · Confirmed for this TV.".into(),
        found: 1,
        total: 1,
        checked_at: Utc::now().timestamp(),
    };
    state
        .db
        .radar_publish(&race_watch, screen, &fp, &ready, None)
        .await?;
    client
        .post(format!("{base}/radar"))
        .header("x-velvet-device", screen)
        .json(&json!({"mode":"dismiss","media_id":"movie:9103","revision":race_watch.revision,"milestone":"found"}))
        .send()
        .await?
        .error_for_status()?;
    let after_race: Radar = client
        .get(format!("{base}/radar"))
        .header("x-velvet-device", screen)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let raced = after_race
        .items
        .iter()
        .find(|e| e.request.media_id == "movie:9103")
        .unwrap();
    assert!(
        raced.newly_ready,
        "found-milestone dismiss must not swallow a Ready arrival on the same revision"
    );

    server.abort();
    Ok(())
}

#[tokio::test]
async fn already_available_copy_stops_existing_monitor_for_same_title() -> anyhow::Result<()> {
    let (_dir, state) = brain().await;
    let screen = "fire";
    assert!(
        state
            .hub
            .register_disconnected_device(DeviceProfile::fire_tv_aftdct31(screen))
    );
    let addr = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/api/v1", addr.local_addr()?);
    let server = tokio::spawn(crate::http::serve(addr, state.clone()));
    let client = reqwest::Client::new();

    // Start a Season monitor for a series whose S01E01 is already owned locally.
    dated_season(&state, "Story").await;
    publish(&state, &[disk(1)]).await;
    let (key, _) = state
        .db
        .set_saved("series:4321", MediaKind::Series, "Story", None, true)
        .await?;
    state
        .db
        .monitor_title(
            &key,
            &Request {
                media_id: "series:4321".into(),
                title: "Story".into(),
                kind: MediaKind::Series,
                mode: Mode::Season,
                season: Some(1),
                episode: None,
                work_id: None,
            },
        )
        .await?;

    // Request Copy mode for S01E01: already_available must stop the old Season monitor.
    let reply: Radar = client
        .post(format!("{base}/radar"))
        .header("x-velvet-device", screen)
        .json(&json!({
            "mode": "copy",
            "media_id": "series:4321",
            "title": "Story",
            "kind": "series",
            "season": 1,
            "episode": 1
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(reply.outcome.as_deref(), Some("already_available"));
    assert!(
        reply
            .items
            .iter()
            .all(|e| e.request.media_id != "series:4321"),
        "existing Season monitor should have been stopped by already_available Copy"
    );

    server.abort();
    Ok(())
}

#[tokio::test]
async fn unknown_or_current_year_without_premiere_is_not_treated_as_digitally_released()
-> anyhow::Result<()> {
    let (_dir, state) = brain().await;
    let req = Request {
        media_id: "movie:98765".into(),
        title: "Undated Film".into(),
        kind: MediaKind::Movie,
        mode: Mode::Copy,
        season: None,
        episode: None,
        work_id: None,
    };
    let undated = schedule::cached_target(&state, &req).await.unwrap();
    assert!(
        !undated.digital_released,
        "unknown year and missing premiere must not presume digital release"
    );
    Ok(())
}
