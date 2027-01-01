use super::*;
use crate::http::test_playback_outcome;

#[tokio::test]
async fn decoder_veto_and_recovery_recheck_only_affected_rooms_and_viewers() -> anyhow::Result<()> {
    let (_dir, state) = brain().await;
    let den = DeviceProfile::fire_tv_aftdct31("den");
    state.db.register_device(&den).await?;
    for device in [
        DeviceProfile::fire_tv_aftdct31("fire"),
        den,
        DeviceProfile::chromecast_sabrina("cast"),
    ] {
        assert!(state.hub.register_disconnected_device(device));
    }
    let other = "profile:morgan";
    state
        .db
        .store_profile(&velvet_db::profiles::StoredProfile {
            profile: Profile {
                id: other.into(),
                name: "Morgan".into(),
                ..Profile::everyone()
            },
            playback: Default::default(),
        })
        .await?;
    dated_season(&state, "Ended").await;
    publish(&state, &[disk(0), disk(1)]).await;
    let key = follow(&state, "movie:4321", None).await;
    viewer::scope(other.into(), follow(&state, "movie:4321", None)).await;
    let unrelated = follow(&state, "series:4321", None).await;
    for _ in 0..2 {
        worker::tick(&state).await?;
    }
    let deadline = Utc::now().timestamp() + 86400;
    let watches = state.db.radar_due(i64::MAX, 8).await?;
    assert_eq!(watches.len(), 3);
    for watch in &watches {
        assert!(state.db.radar_schedule(watch, deadline, 4).await?);
    }
    let movie = async |id: &str, screen: &str| {
        let fingerprint = policy(
            &state,
            &preferences(&state, id).await.unwrap(),
            screen,
            false,
        );
        let entry = viewer::scope(id.into(), state.db.radar_entries(screen, &fingerprint))
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.request.kind == MediaKind::Movie)
            .unwrap();
        let hint = state
            .radar
            .hint(id, &key, screen, &fingerprint, &request(0))
            .is_some();
        (entry, hint)
    };
    for id in [EVERYONE, other] {
        for screen in ["fire", "den", "cast"] {
            let (entry, hint) = movie(id, screen).await;
            assert!(entry.newly_ready && hint, "{id} {screen}: {entry:?}");
        }
    }
    // The other profile's result must still be withdrawn after plan eviction.
    state.radar.discard(other, &key);
    let (_phone, mut messages) = state.hub.connect().unwrap();
    let _devices = messages.try_recv().unwrap();
    let mut notifications = || {
        let mut ids = Vec::new();
        while let Ok(raw) = messages.try_recv() {
            let message: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(message["type"], "radar_changed");
            ids.push(message["viewer_id"].as_str().unwrap().to_owned());
        }
        ids.sort();
        ids
    };

    // A legacy player sends no title, hash or device. Only the claimed
    // attempt knows which library revision and decoder were actually used.
    let uid = disk(0).file.uid;
    let attempt = || state.preflight.register_attempt(&uid, 0, "AFTDCT31");
    let failure = || json!({"playback_id":attempt(),"result":"decoder_error"});
    let report = |body| test_playback_outcome(&state, body);
    let first = failure();
    assert_eq!(report(first.clone()).await["decoder_fails"], 1);
    assert_eq!(report(first).await["recorded"], false);
    assert_eq!(
        report(json!({"playback_id":attempt(),"result":"network_error"})).await["decoder_fails"],
        1
    );
    assert!(notifications().is_empty());
    assert!(movie(EVERYONE, "fire").await.0.newly_ready);

    assert_eq!(report(failure()).await["decoder_fails"], 2);
    assert_eq!(notifications(), [EVERYONE, other]);
    // No tick yet. Playback can pause the worker for hours.
    for id in [EVERYONE, other] {
        for screen in ["fire", "den"] {
            let (entry, hint) = movie(id, screen).await;
            assert!(!entry.newly_ready && !hint);
            assert_eq!(entry.assessment.checked_at, 0);
        }
        assert!(movie(id, "cast").await.0.newly_ready);
    }
    assert!(movie(EVERYONE, "cast").await.1);
    let fire = policy(&state, &preferences(&state, EVERYONE).await?, "fire", false);
    assert!(
        state
            .radar
            .hint(EVERYONE, &unrelated, "fire", &fire, &request(1))
            .is_some()
    );
    let samples = state.db.radar_samples("fire", &fire).await?;
    assert_eq!(samples.len(), 1);
    assert!(!samples[0].movie);

    worker::tick(&state).await?;
    let blocked = movie(EVERYONE, "fire").await.0;
    assert_eq!(blocked.assessment.state, Readiness::Waiting);
    assert!(blocked.assessment.checked_at > 0);
    assert_eq!(notifications(), [EVERYONE, other]);
    assert_eq!(report(failure()).await["decoder_fails"], 3);
    let ok = attempt();
    assert_eq!(
        report(json!({"playback_id":ok,"result":"ok","watched_secs":1})).await["recorded"],
        false
    );
    assert!(notifications().is_empty());
    assert_eq!(
        movie(EVERYONE, "fire").await.0.assessment,
        blocked.assessment
    );
    assert_eq!(
        report(json!({"playback_id":ok,"result":"ok","watched_secs":100})).await["decoder_fails"],
        0
    );
    assert_eq!(notifications(), [EVERYONE, other]);
    worker::tick(&state).await?;
    for id in [EVERYONE, other] {
        for screen in ["fire", "den"] {
            let (entry, hint) = movie(id, screen).await;
            assert!(entry.newly_ready && hint);
        }
    }
    assert!(state.db.radar_due(deadline - 1, 8).await?.is_empty());
    let due = state.db.radar_due(deadline, 8).await?;
    assert_eq!(due.len(), 3);
    assert!(due.iter().all(|job| job.misses == 4));
    Ok(())
}
