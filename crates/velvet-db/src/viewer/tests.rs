use chrono::{Duration, Utc};
use std::{fs, path::PathBuf};
use velvet_proto::{MediaKind, WatchProgress};

use super::*;
use crate::{FenceOutcome, FencedProgress, LeaseOwner, PlayheadKey, ProgressFence};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("velvet-viewer-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    async fn open(&self) -> VelvetDb {
        VelvetDb::open(self.0.join("velvet.db")).await.unwrap()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const A: &str = "profile:one";
const B: &str = "profile:two";
const MEDIA: &str = "series:41";

fn episode(pos: f64) -> WatchProgress {
    WatchProgress {
        media_id: MEDIA.into(),
        kind: MediaKind::Series,
        title: "The example".into(),
        season: Some(1),
        episode: Some(4),
        position_secs: pos,
        duration_secs: Some(1000.0),
        percent: (pos / 10.0) as f32,
        watched: false,
        last_played: Utc::now(),
    }
}

fn play(viewer: &str, pos: f64, number: i64) -> FencedProgress {
    FencedProgress {
        part_bookmark: None,
        viewer_id: viewer.into(),
        progress: episode(pos),
        fence: ProgressFence::Lease {
            playback_id: format!("play-{viewer}"),
            event_seq: Some(number),
        },
        writer: LeaseOwner {
            device: Some(format!("device-{viewer}")),
            peer: None,
            name: "TV".into(),
        },
        timer_bookmark_secs: None,
        stopped: false,
        received_at: Utc::now(),
    }
}

async fn position(db: &VelvetDb) -> Option<f64> {
    db.latest_media_progress("anime:41", MediaKind::Anime)
        .await
        .unwrap()
        .map(|p| p.position_secs)
}

async fn save(db: &VelvetDb, wanted: bool) -> Result<()> {
    db.set_saved(MEDIA, MediaKind::Series, "The example", None, wanted)
        .await
        .map(|_| ())
}

async fn assert_personal(db: &VelvetDb, id: &str, pos: f64, saved: bool) {
    scope(id.into(), async {
        assert_eq!(position(db).await, Some(pos));
        assert_eq!(db.is_saved("tv:41", None), saved);
        assert_eq!(
            db.saved_items("all", 1, 10).await.unwrap().0.len(),
            usize::from(saved)
        );
        let (history, _) = db.history_items("tv", 1, 10).await.unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].progress.as_ref().unwrap().position_secs, pos);
        let cards = db.continue_watching_items().await.unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].progress.as_ref().unwrap().position_secs, pos);
        assert_eq!(cards[0].saved, saved);
        let work = db.resolve_legacy_media_id(MEDIA).await.unwrap().unwrap();
        let receipts = db.watch_receipts_for_work(id, work).await.unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].position_secs, pos);
        assert_eq!(receipts[0].viewer_id, id);
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_viewers_one_episode_concurrent_personal_cards_and_undo() {
    let dir = TestDir::new();
    let db = dir.open().await;
    db.upsert_watch_progress(&episode(50.0)).await.unwrap();
    // Simultaneous receipts for the same unit, after the selected audience
    // has changed. An in-flight writer must always use its original identity.
    let update = |viewer: &'static str, other: &'static str, pos| {
        let db = db.clone();
        tokio::spawn(scope(other.to_string(), async move {
            let result = db
                .apply_fenced_progress(play(viewer, pos, 1))
                .await
                .unwrap();
            assert!(matches!(result, FenceOutcome::Applied { changed: 1, .. }));
            assert_eq!(current(), other);
            scope(viewer.into(), save(&db, true)).await.unwrap();
        }))
    };
    let (a, b) = tokio::join!(update(A, B, 260.0), update(B, A, 380.0));
    a.unwrap();
    b.unwrap();
    scope(B.into(), save(&db, false)).await.unwrap();
    assert_personal(&db, A, 260.0, true).await;
    assert_personal(&db, B, 380.0, false).await;
    assert_personal(&db, HOUSEHOLD_VIEWER, 50.0, false).await;
    let removed = scope(A.into(), db.remove_history("tv:41")).await.unwrap();
    assert!(scope(A.into(), position(&db)).await.is_none());
    assert!(
        scope(B.into(), db.restore_history(&removed.removal_id))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        db.restore_history(&removed.removal_id)
            .await
            .unwrap()
            .is_none()
    );
    let mut late = episode(111.0);
    late.last_played -= Duration::seconds(5);
    assert_eq!(
        scope(A.into(), db.upsert_watch_progress(&late))
            .await
            .unwrap(),
        0
    );
    drop(db);
    let db = dir.open().await;
    assert!(
        scope(A.into(), db.restore_history(&removed.removal_id))
            .await
            .unwrap()
            .is_some()
    );
    assert_personal(&db, A, 260.0, true).await;
    assert_personal(&db, B, 380.0, false).await;
    assert_personal(&db, HOUSEHOLD_VIEWER, 50.0, false).await;
    let removed = scope(
        A.into(),
        db.delete_watch_progress_units("tv:41", &[(Some(1), Some(4))]),
    )
    .await
    .unwrap();
    assert_eq!(removed.len(), 1);
    assert!(scope(A.into(), position(&db)).await.is_none());
    assert_personal(&db, B, 380.0, false).await;
}

#[tokio::test]
async fn timer_exempts_only_its_owner_even_at_the_same_episode_and_timestamp() {
    let dir = TestDir::new();
    let db = dir.open().await;
    let mut stopped = play(A, 970.0, 1);
    stopped.timer_bookmark_secs = Some(430.0);
    let mut finished = play(B, 970.0, 1);
    finished.received_at = stopped.received_at;
    db.apply_fenced_progress(stopped).await.unwrap();
    db.apply_fenced_progress(finished).await.unwrap();
    drop(db);
    let db = dir.open().await;
    for (id, watched) in [(A, false), (B, true)] {
        scope(id.into(), async {
            let row = db
                .latest_media_progress("anime:41", MediaKind::Anime)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.watched, watched);
            assert_eq!(
                db.continue_watching_items().await.unwrap().is_empty(),
                watched
            );
            let work = db.resolve_legacy_media_id(MEDIA).await.unwrap().unwrap();
            let receipts = db.watch_receipts_for_work(id, work).await.unwrap();
            assert_eq!(receipts[0].watched, watched);
        })
        .await;
    }
}

#[tokio::test]
async fn a_warm_card_loses_every_personal_field_when_the_viewer_changes() {
    let dir = TestDir::new();
    let db = dir.open().await;
    db.upsert_watch_progress(&episode(55.0)).await.unwrap();
    save(&db, true).await.unwrap();
    let mut items = db.continue_watching_items().await.unwrap();
    assert!(items[0].progress.is_some());
    assert!(items[0].saved);
    items[0].watched = true;
    items[0].print_ready = Some("4K".into());
    scope(B.into(), db.attach_latest_progress(&mut items))
        .await
        .unwrap();
    assert!(items[0].progress.is_none());
    assert!(!items[0].watched);
    assert!(!items[0].saved);
    assert!(items[0].print_ready.is_none());
    db.attach_latest_progress(&mut items).await.unwrap();
    assert!(items[0].progress.is_some());
    assert!(items[0].saved);
}

#[tokio::test]
async fn import_delete_and_guest_cannot_resurrect_personal_data() {
    let dir = TestDir::new();
    let db = dir.open().await;
    let old = "viewer:old";
    db.apply_fenced_progress(play(old, 180.0, 1)).await.unwrap();
    scope(old.into(), save(&db, true)).await.unwrap();
    scope(B.into(), db.upsert_watch_progress(&episode(400.0)))
        .await
        .unwrap();
    assert!(db.move_viewer_data(old, B).await.is_err());
    assert!(!db.viewer_retired(old).await.unwrap());
    assert_personal(&db, old, 180.0, true).await;
    db.move_viewer_data(old, A).await.unwrap();
    assert!(db.viewer_retired(old).await.unwrap());
    let marker = GuestMarker::device("brain", &format!("device-{old}"));
    assert!(!db.legacy_guest_active(&marker).await.unwrap());
    assert!(db.apply_fenced_progress(play(old, 200.0, 2)).await.is_err());
    assert_personal(&db, A, 180.0, true).await;
    assert!(
        db.delete_viewer_data(HOUSEHOLD_VIEWER, "brain")
            .await
            .is_err()
    );
    let key = PlayheadKey::of_progress(A, &episode(0.0));
    assert_eq!(
        db.playhead(&key).await.unwrap().unwrap().position_secs,
        Some(180.0)
    );
    db.delete_viewer_data(A, "brain").await.unwrap();
    assert!(db.legacy_guest_active(&marker).await.unwrap());
    assert!(db.playhead(&key).await.unwrap().is_none());
    assert!(scope(A.into(), position(&db)).await.is_none());
    assert!(!scope(A.into(), async { db.is_saved(MEDIA, None) }).await);
    // A late packet might get sent *after* the room switched to Everyone.
    let mut late = play(old, 900.0, 3);
    late.viewer_id = HOUSEHOLD_VIEWER.into();
    let key = PlayheadKey::of_progress(HOUSEHOLD_VIEWER, &late.progress);
    assert!(
        db.acquire_playhead(&key, &late.writer, &format!("play-{old}"), None)
            .await
            .is_err()
    );
    assert!(matches!(
        db.apply_fenced_progress(late).await.unwrap(),
        FenceOutcome::Superseded { .. }
    ));
    drop(db);
    let db = dir.open().await;
    for id in [old, A, GUEST] {
        scope(id.into(), async {
            assert!(save(&db, true).await.is_err());
            assert!(db.upsert_watch_progress(&episode(72.0)).await.is_err());
            assert!(db.apply_fenced_progress(play(id, 120.0, 2)).await.is_err());
            assert!(db.remove_history(MEDIA).await.is_err());
            assert!(db.delete_watch_receipts(id, 1).await.is_err());
            assert!(db.recent_watch_receipts(id, 10).await.unwrap().is_empty());
            assert!(position(&db).await.is_none());
        })
        .await;
    }
    assert_personal(&db, B, 400.0, false).await;
    assert!(position(&db).await.is_none());
}

fn profile(id: &str, name: &str) -> StoredProfile {
    StoredProfile {
        profile: velvet_proto::profiles::Profile {
            id: id.into(),
            name: name.into(),
            ..velvet_proto::profiles::Profile::everyone()
        },
        playback: Default::default(),
    }
}

#[tokio::test]
async fn deleting_a_viewer_guards_displaced_and_current_owners_in_one_commit() {
    let dir = TestDir::new();
    let db = dir.open().await;
    db.store_profile(&profile(A, "Sam")).await.unwrap();
    let key = PlayheadKey::of_progress(A, &episode(0.0));
    let den = LeaseOwner {
        device: Some("den".into()),
        peer: Some("192.0.2.7".into()),
        name: "Den TV".into(),
    };
    let fire = LeaseOwner {
        device: Some("fire".into()),
        peer: Some("192.0.2.8".into()),
        name: "Fire TV".into(),
    };
    db.acquire_playhead(&key, &den, "first", None)
        .await
        .unwrap();
    db.acquire_playhead(&key, &fire, "last", None)
        .await
        .unwrap();
    let markers = [
        GuestMarker::device("brain", "den"),
        GuestMarker::peer("brain", "192.0.2.7".parse().unwrap()),
        GuestMarker::device("brain", "fire"),
        GuestMarker::peer("brain", "192.0.2.8".parse().unwrap()),
    ];

    // Force a failure after both claims have been scrubbed. Neither the
    // retirement nor its refusal markers may leak out of the rollback.
    db.lock_write_conn()
        .await
        .unwrap()
        .execute_batch(
            "CREATE TABLE keep_profile (id TEXT REFERENCES household_profiles(id));
             INSERT INTO keep_profile SELECT id FROM household_profiles;",
        )
        .await
        .unwrap();
    assert!(db.delete_viewer_data(A, "brain").await.is_err());
    assert!(!db.viewer_retired(A).await.unwrap());
    assert_eq!(
        db.legacy_play(&key, &den).await.unwrap(),
        LegacyPlay::Superseded
    );
    assert!(matches!(
        db.legacy_play(&key, &fire).await.unwrap(),
        LegacyPlay::Current { .. }
    ));
    for marker in &markers {
        assert!(!db.legacy_guest_active(marker).await.unwrap());
    }
    db.lock_write_conn()
        .await
        .unwrap()
        .execute("DROP TABLE keep_profile", ())
        .await
        .unwrap();
    db.delete_viewer_data(A, "brain").await.unwrap();
    drop(db);

    let db = dir.open().await;
    for owner in [&den, &fire] {
        assert_eq!(
            db.legacy_play(&key, owner).await.unwrap(),
            LegacyPlay::Unknown
        );
    }
    for marker in &markers {
        assert!(db.legacy_guest_active(marker).await.unwrap());
    }
    for id in ["first", "last"] {
        assert!(db.playback_retired(id).await.unwrap());
    }
    let conn = db.lock_conn().await.unwrap();
    let mut rows = conn
        .query(
            "SELECT 1 FROM playhead_retired WHERE viewer_id <> '' OR title_key <> ''
             OR season_num <> -1 OR unit_num <> -1 OR owner_device IS NOT NULL
             OR owner_peer IS NOT NULL OR owner_name <> '' OR last_event_seq IS NOT NULL",
            (),
        )
        .await
        .unwrap();
    assert!(rows.next().await.unwrap().is_none());
}

#[tokio::test]
async fn deletion_only_guards_the_viewers_own_anonymous_report_paths() {
    let dir = TestDir::new();
    let db = dir.open().await;
    let tv = crate::EnrolledRole::Tv("bound".into());
    db.enroll_device("test-hash", "TV", &tv, "").await.unwrap();
    let ip = |n| std::net::IpAddr::from([192, 0, 2, n]);
    for (id, viewer, device, addr) in [
        ("p1", A, Some("bound"), ip(1)),
        ("p2", A, Some("screen:remote:example"), ip(2)),
        ("p3", A, Some("screen:lan:192.0.2.3"), ip(3)),
        ("p4", A, None, ip(4)),
        ("p5", B, Some("other-tv"), ip(5)),
    ] {
        let key = PlayheadKey::of_progress(viewer, &episode(0.0));
        let owner = LeaseOwner {
            device: device.map(str::to_owned),
            peer: Some(addr.to_string()),
            ..Default::default()
        };
        db.acquire_playhead(&key, &owner, id, None).await.unwrap();
    }
    db.delete_viewer_data(A, "brain").await.unwrap();
    // Enrolled devices never need an IP fallback. An enrolled remote
    // cannot speak as a TV, and the other viewer's TV is unrelated.
    for marker in [
        GuestMarker::device("brain", "bound"),
        GuestMarker::peer("brain", ip(3)),
        GuestMarker::peer("brain", ip(4)),
    ] {
        assert!(db.legacy_guest_active(&marker).await.unwrap());
    }
    for marker in [
        GuestMarker::peer("brain", ip(1)),
        GuestMarker::peer("brain", ip(2)),
        GuestMarker::peer("brain", ip(5)),
        GuestMarker::device("brain", "screen:remote:example"),
        GuestMarker::device("brain", "screen:lan:192.0.2.3"),
        GuestMarker::device("brain", "other-tv"),
    ] {
        assert!(!db.legacy_guest_active(&marker).await.unwrap());
    }
}

#[tokio::test]
async fn forgetting_a_tv_is_atomic_and_preserves_the_viewer_and_other_screens() {
    use crate::device_override_key;
    use std::collections::HashSet;
    use velvet_proto::{DeviceProfile, radar::Request};

    let dir = TestDir::new();
    let db = dir.open().await;
    db.store_profile(&profile(A, "Sam")).await.unwrap();
    let tv = device_override_key("tv");
    let office = device_override_key("tv-office");
    for screen in ["tv", "tv-office"] {
        db.register_device(&DeviceProfile::fire_tv_aftdct31(screen))
            .await
            .unwrap();
        db.set_profile_default(screen, A).await.unwrap();
        db.kv_set(&device_override_key(screen), "{}").await.unwrap();
    }
    let job = scope(A.into(), async {
        let request: Request = serde_json::from_value(serde_json::json!({
            "mode":"copy","kind":"movie","media_id":"movie:33","title":"Story"
        }))
        .unwrap();
        let (key, _) = db
            .set_saved(&request.media_id, request.kind, &request.title, None, true)
            .await
            .unwrap();
        assert!(db.monitor_title(&key, &request).await.unwrap());
        db.radar_due(0, 1).await.unwrap().remove(0)
    })
    .await;
    for screen in ["tv", "tv-office"] {
        assert!(
            db.radar_publish(&job, screen, "en", &Default::default(), None)
                .await
                .unwrap()
        );
    }

    // Force the last delete to fail after the screen-specific rows were cleared.
    db.lock_write_conn()
        .await
        .unwrap()
        .execute_batch(
            "CREATE TABLE keep_tv (id TEXT REFERENCES devices(device_id));
             INSERT INTO keep_tv VALUES ('tv');",
        )
        .await
        .unwrap();
    assert!(db.delete_device("tv").await.is_err());
    assert!(db.get_device("tv").await.unwrap().is_some());
    assert_eq!(db.profile_defaults().await.unwrap().len(), 2);
    assert_eq!(db.radar_checked_screens(&job).await.unwrap().len(), 2);
    assert!(db.kv_get(&tv).await.unwrap().is_some());
    db.lock_write_conn()
        .await
        .unwrap()
        .execute("DROP TABLE keep_tv", ())
        .await
        .unwrap();

    assert!(db.delete_device("tv").await.unwrap());
    assert!(!db.delete_device("tv").await.unwrap());
    assert!(db.get_device("tv").await.unwrap().is_none());
    assert!(db.set_profile_default("tv", A).await.is_err());
    assert!(db.kv_get(&tv).await.unwrap().is_none());
    assert!(db.kv_get(&office).await.unwrap().is_some());
    assert_eq!(
        db.profile_defaults().await.unwrap(),
        [("tv-office".to_owned(), A.to_owned())]
    );
    assert_eq!(
        db.radar_checked_screens(&job).await.unwrap(),
        HashSet::from(["tv-office".to_owned()])
    );
    assert!(db.stored_profile(A).await.unwrap().is_some());
    scope(A.into(), async {
        assert!(db.is_saved("movie:33", None));
        assert_eq!(db.radar_entries("tv-office", "en").await.unwrap().len(), 1);
    })
    .await;
}

#[tokio::test]
async fn profile_import_is_create_only_and_atomic_even_during_guest_night() {
    let dir = TestDir::new();
    let db = dir.open().await;
    let old = "viewer:lee";
    db.apply_fenced_progress(play(old, 130.0, 1)).await.unwrap();
    scope(old.into(), save(&db, true)).await.unwrap();
    scope(old.into(), db.set_viewer_preference("audio:41", "dub"))
        .await
        .unwrap();
    scope(GUEST.into(), async {
        db.store_profile(&profile(B, "Kai")).await.unwrap();
        assert!(
            db.import_viewer_profile(&profile(B, "Lee"), old)
                .await
                .is_err()
        );
        assert!(
            db.import_viewer_profile(&profile(A, "Kai"), old)
                .await
                .is_err()
        );
        assert!(db.stored_profile(A).await.unwrap().is_none());
        assert_eq!(
            db.stored_profile(B).await.unwrap().unwrap().profile.name,
            "Kai"
        );
        assert!(!db.viewer_retired(old).await.unwrap());
        assert_personal(&db, old, 130.0, true).await;
        db.import_viewer_profile(&profile(A, "Lee"), old)
            .await
            .unwrap();
        assert!(db.viewer_retired(old).await.unwrap());
        let marker = GuestMarker::device("brain", &format!("device-{old}"));
        assert!(!db.legacy_guest_active(&marker).await.unwrap());
        assert!(
            db.import_viewer_profile(&profile("profile:extra", "Alex"), old)
                .await
                .is_err()
        );
        assert!(db.stored_profile("profile:extra").await.unwrap().is_none());
        assert!(db.set_viewer_preference("audio:41", "sub").await.is_err());
        assert!(save(&db, true).await.is_err());
    })
    .await;
    drop(db);
    let db = dir.open().await;
    assert_personal(&db, A, 130.0, true).await;
    assert_eq!(db.stored_profiles().await.unwrap().len(), 2);
    assert_eq!(
        db.kv_get(&crate::profiles::viewer_key(A, "audio:41"))
            .await
            .unwrap()
            .as_deref(),
        Some("dub")
    );
    scope(GUEST.into(), db.delete_viewer_data(A, "brain"))
        .await
        .unwrap();
    assert!(db.stored_profile(A).await.unwrap().is_none());
    assert!(db.stored_profile(B).await.unwrap().is_some());
    assert!(scope(A.into(), position(&db)).await.is_none());
}

#[tokio::test]
async fn guest_playback_rejection_survives_restart_without_history_or_lease_replacement() {
    let dir = TestDir::new();
    let db = dir.open().await;
    let guest = "opaque-guest-play";
    scope(GUEST.into(), db.retire_guest_playback(guest))
        .await
        .unwrap();
    assert!(db.playhead_by_playback(guest).await.unwrap().is_none());
    assert!(scope(GUEST.into(), position(&db)).await.is_none());
    let original = format!("play-{A}");
    db.apply_fenced_progress(play(A, 99.0, 1)).await.unwrap();
    db.retire_guest_playback(&original).await.unwrap();
    assert!(!db.playback_retired(&original).await.unwrap());
    let key = PlayheadKey::of_progress(A, &episode(0.0));
    let owner = play(A, 0.0, 1).writer;
    db.acquire_playhead(&key, &owner, "next", None)
        .await
        .unwrap();
    assert!(db.playback_retired(&original).await.unwrap());
    db.retire_guest_playback(&original).await.unwrap();
    drop(db);
    let db = dir.open().await;
    assert!(db.playback_retired(guest).await.unwrap());
    // A repeated Guest call cannot overwrite a real owner's retirement.
    db.acquire_playhead(&key, &owner, &original, None)
        .await
        .unwrap();
    for viewer in [HOUSEHOLD_VIEWER, B] {
        let mut late = play(viewer, 50.0, 1);
        let key = PlayheadKey::of_progress(viewer, &late.progress);
        assert!(
            db.acquire_playhead(&key, &late.writer, guest, None)
                .await
                .is_err()
        );
        late.fence = ProgressFence::Lease {
            playback_id: guest.into(),
            event_seq: Some(1),
        };
        assert!(matches!(
            db.apply_fenced_progress(late).await.unwrap(),
            FenceOutcome::Superseded { .. }
        ));
        assert!(scope(viewer.into(), position(&db)).await.is_none());
    }
    {
        let conn = db.lock_write_conn().await.unwrap();
        assert_eq!(conn.execute(
            "UPDATE playhead_retired SET retired_at='2000-01-01T00:00:00Z'
             WHERE playback_id=?1 AND viewer_id='' AND title_key='' AND season_num=-1 AND unit_num=-1
               AND owner_device IS NULL AND owner_peer IS NULL AND owner_name='' AND last_event_seq IS NULL",
            [guest],
        ).await.unwrap(), 1);
    }
    db.retire_guest_playback(guest).await.unwrap();
    assert_eq!(db.prune_retired_playheads().await.unwrap(), 1);
    assert!(!db.playback_retired(guest).await.unwrap());
}

#[tokio::test]
async fn legacy_guest_markers_are_opaque_expiring_and_cannot_move_a_playhead() {
    let dir = TestDir::new();
    let db = dir.open().await;
    let device = GuestMarker::device("brain", "living-room");
    let peer = GuestMarker::peer("brain", "192.0.2.42".parse().unwrap());
    let markers = [device.clone(), peer.clone()];
    db.guard_guest_playback(Some("random-play"), &markers)
        .await
        .unwrap();
    db.guard_guest_playback(None, &markers).await.unwrap();
    drop(db);
    let db = dir.open().await;
    assert!(db.playback_retired("random-play").await.unwrap());
    assert!(db.legacy_guest_active(&device).await.unwrap());
    assert!(db.legacy_guest_active(&peer).await.unwrap());
    assert!(
        !db.legacy_guest_active(&GuestMarker::device("brain", "192.0.2.42"))
            .await
            .unwrap()
    );
    assert!(
        !db.legacy_guest_active(&GuestMarker::device("elsewhere", "living-room"))
            .await
            .unwrap()
    );
    {
        let conn = db.lock_conn().await.unwrap();
        let mut rows = conn
            .query(
                "SELECT playback_id FROM playhead_retired WHERE viewer_id='' AND title_key=''
             AND season_num=-1 AND unit_num=-1 AND owner_device IS NULL AND owner_peer IS NULL
             AND owner_name='' AND last_event_seq IS NULL",
                (),
            )
            .await
            .unwrap();
        let mut keys = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            keys.push(row.get::<String>(0).unwrap());
        }
        assert_eq!(keys.len(), 3);
        assert!(keys.iter().all(|k| k == "random-play"
            || (k.len() > 64 && !k.contains("living-room") && !k.contains("192.0.2.42"))));
    }
    let mut late = play(HOUSEHOLD_VIEWER, 300.0, 1);
    late.writer.device = None;
    late.writer.peer = Some("192.0.2.42".into());
    late.fence = ProgressFence::UnscopedLegacy {
        marker: GuestMarker::muted_play("brain", "unregistered"),
        recovered_id: Some("unregistered".into()),
    };
    assert!(matches!(
        db.apply_fenced_progress(late.clone()).await.unwrap(),
        FenceOutcome::Superseded { .. }
    ));
    late.fence = ProgressFence::UnscopedLegacy {
        marker: peer.clone(),
        recovered_id: None,
    };
    assert!(matches!(
        db.apply_fenced_progress(late.clone()).await.unwrap(),
        FenceOutcome::Guest
    ));
    assert!(position(&db).await.is_none());
    {
        let conn = db.lock_write_conn().await.unwrap();
        conn.execute(
            "UPDATE playhead_retired SET retired_at=?1 WHERE playback_id=?2",
            (
                (Utc::now() - Duration::hours(13)).to_rfc3339(),
                peer.key.as_str(),
            ),
        )
        .await
        .unwrap();
    }
    assert!(matches!(
        db.apply_fenced_progress(late).await.unwrap(),
        FenceOutcome::Applied { .. }
    ));
    assert_eq!(position(&db).await, Some(300.0));
    assert!(db.legacy_guest_active(&device).await.unwrap());
}

#[tokio::test]
async fn guarded_direct_reconnect_keeps_no_title_and_mutes_the_displaced_play_for_twelve_hours() {
    let dir = TestDir::new();
    let db = dir.open().await;
    let tv = LeaseOwner {
        device: Some("fire".into()),
        peer: Some("192.0.2.7".into()),
        ..Default::default()
    };
    let marker = GuestMarker::device("brain", "fire");
    let peer = GuestMarker::peer("brain", "192.0.2.7".parse().unwrap());
    let key = PlayheadKey::of_progress(A, &episode(0.0));
    db.guard_guest_playback(None, std::slice::from_ref(&marker))
        .await
        .unwrap();
    db.acquire_playhead(&key, &tv, "personal", None)
        .await
        .unwrap();
    let phone = LeaseOwner {
        peer: Some("192.0.2.8".into()),
        ..Default::default()
    };
    db.acquire_playhead(&key, &phone, "catch", None)
        .await
        .unwrap();
    drop(db);

    // A reconnect under a different default could be Guest. Its UUID
    // must neither take a lease nor persist that viewer or the title.
    let db = dir.open().await;
    let other = PlayheadKey {
        viewer_id: B.into(),
        ..key.clone()
    };
    db.observe_direct_tv_play(&other, &tv, "local", &marker)
        .await
        .unwrap();
    assert!(db.playhead(&other).await.unwrap().is_none());
    {
        let conn = db.lock_conn().await.unwrap();
        let mut rows = conn
            .query(
                "SELECT playback_id FROM playhead_retired WHERE playback_id = 'local'
             AND viewer_id = '' AND title_key = '' AND season_num = -1 AND unit_num = -1
             AND owner_device IS NULL AND owner_peer IS NULL AND owner_name = ''",
                (),
            )
            .await
            .unwrap();
        assert!(rows.next().await.unwrap().is_some());
    }
    let undo = db
        .restore_previous_playhead("catch")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(undo.playback_id, "personal");
    let mut late = play(A, 300.0, 1);
    for guard in [marker, peer, GuestMarker::muted_play("brain", "personal")] {
        late.writer = tv.clone();
        if !matches!(guard.scope, GuestScope::Device(_)) {
            late.writer.device = None;
        }
        late.fence = ProgressFence::UnscopedLegacy {
            marker: guard,
            recovered_id: Some("personal".into()),
        };
        assert!(matches!(
            db.apply_fenced_progress(late.clone()).await.unwrap(),
            FenceOutcome::Guest
        ));
    }
    assert!(scope(A.into(), position(&db)).await.is_none());
    // The opaque rows outlive the 12h guard, but cannot block a write after it.
    db.lock_write_conn()
        .await
        .unwrap()
        .execute(
            "UPDATE playhead_retired SET retired_at=?1 WHERE playback_id LIKE 'guest:%'",
            [(Utc::now() - Duration::hours(13)).to_rfc3339()],
        )
        .await
        .unwrap();
    assert!(matches!(
        db.apply_fenced_progress(late).await.unwrap(),
        FenceOutcome::Applied { .. }
    ));
    assert_eq!(scope(A.into(), position(&db)).await, Some(300.0));
}

#[tokio::test]
async fn stamped_5606_upgrade_keeps_everyone_and_independent_named_resumes() {
    let dir = TestDir::new();
    let db = dir.open().await;
    let movie = db
        .create_work(&velvet_proto::WorkRecord::new(
            velvet_proto::EntityKind::Movie,
            velvet_proto::WorkDomain::Movie,
            "A work film",
        ))
        .await
        .unwrap();
    // Representative 0x5606 tables. Stamp the actual cookie *after* DDL so
    // the migration must be triggered even when all sentinels still exist.
    {
        let conn = db.lock_write_conn().await.unwrap();
        conn.execute_batch(r#"
            DROP TABLE watch_progress;
            DROP TABLE history_tombstones;
            DROP TABLE saved_items;
            ALTER TABLE history_removals DROP COLUMN viewer_id;
            DROP TABLE retired_viewers;
            CREATE TABLE watch_progress (
                media_id TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL,
                season INTEGER NOT NULL, episode INTEGER NOT NULL, position_secs REAL NOT NULL,
                duration_secs REAL, percent REAL NOT NULL, watched INTEGER NOT NULL,
                timer_stopped INTEGER NOT NULL, last_played TEXT NOT NULL,
                PRIMARY KEY (media_id, season, episode)
            );
            CREATE INDEX idx_watch_progress_media_played ON watch_progress(media_id, last_played DESC);
            CREATE TABLE history_tombstones (title_key TEXT PRIMARY KEY, cleared_through TEXT NOT NULL, removal_id TEXT);
            CREATE TABLE saved_items (canonical_key TEXT PRIMARY KEY, media_id TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL, work_id INTEGER, saved_at TEXT NOT NULL);
            CREATE INDEX idx_saved_items_saved_at ON saved_items(saved_at DESC);
            CREATE INDEX idx_saved_items_kind_saved_at ON saved_items(kind, saved_at DESC);
            INSERT INTO watch_progress VALUES ('series:41','series','Example',1,4,200.0,1000.0,20.0,0,0,'2026-03-02T00:00:00Z');
            INSERT INTO saved_items VALUES ('show:41','series:41','series','Example',NULL,'2026-03-03T00:00:00Z');
            INSERT INTO history_tombstones VALUES ('movie:9','2026-03-01T00:00:00Z',NULL);
            INSERT INTO playheads (viewer_id,title_key,season_num,unit_num,epoch,playback_id,acquired_at,position_secs,receipt_at)
              VALUES ('viewer:alex','show:41',1,4,1,'old-player','2026-03-04T00:00:00Z',143.0,'2026-03-04T00:03:00Z'),
                     ('viewer:lee','adapter:film',-1,-1,2,'resumed','2026-03-04T00:04:00Z',233.0,NULL),
                     ('viewer:lee','adapter:missing',-1,-1,1,'film','2026-03-04T00:05:00Z',82.0,NULL),
                     ('viewer:lee','adapter:episode',2,3,1,'episode','2026-03-04T00:06:00Z',183.0,NULL),
                     ('viewer:lee','local:clip',-1,-1,1,'unused','2026-03-04T00:07:00Z',0.0,NULL);
            INSERT INTO adapter_items (item_uid,adapter_id,upstream_id,media_kind,title,norm_title,
                                       overview,genres_json,match_state,indexed_at)
              VALUES ('film','test','1','movie','A library film','a library film','','[]',0,'2026-03-01T00:00:00Z');
        "#).await.unwrap();
        conn.execute("INSERT INTO playheads (viewer_id,title_key,epoch,playback_id,acquired_at,position_secs,receipt_at)
                      VALUES ('viewer:lee',?1,1,'work-play','2026-03-04T00:08:00Z',150.0,'2026-03-04T00:09:00Z')",
                      [format!("work:{movie}")]).await.unwrap();
        let cookie = crate::read_integer_pragma(&conn, "PRAGMA schema_version")
            .await
            .unwrap();
        let stamp = (0x5606_i64 << 16) | cookie;
        conn.execute(format!("PRAGMA user_version = {stamp}"), ())
            .await
            .unwrap();
        assert!(crate::migration_rows_present(&conn).await.unwrap());
    }
    drop(db);
    let old = "viewer:alex";
    for _ in 0..2 {
        let db = dir.open().await;
        assert!(dir.0.join("velvet.db.pre-5606").exists());
        assert_personal(&db, HOUSEHOLD_VIEWER, 200.0, true).await;
        assert!(db.history_tombstone("movie:9").is_some());
        assert_personal(&db, old, 143.0, false).await;
        scope(old.into(), async {
            assert!(db.history_tombstone("movie:9").is_none());
            let old = db
                .watch_progress(MEDIA, Some(1), Some(4))
                .await
                .unwrap()
                .unwrap();
            assert!(old.duration_secs.is_none());
            assert_eq!(old.percent, 0.0);
            assert!(!old.watched);
            assert_eq!(
                old.last_played,
                "2026-03-04T00:03:00Z"
                    .parse::<chrono::DateTime<Utc>>()
                    .unwrap()
            );
        })
        .await;
        scope("viewer:lee".into(), async {
            let library = db
                .watch_progress("adapter:film", None, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(library.kind, MediaKind::Movie);
            assert_eq!(library.title, "A library film");
            assert_eq!(library.position_secs, 233.0);
            assert_eq!(
                library.last_played,
                "2026-03-04T00:04:00Z"
                    .parse::<chrono::DateTime<Utc>>()
                    .unwrap()
            );
            assert!(library.duration_secs.is_none() && !library.watched);
            assert_eq!(library.percent, 0.0);
            let native = db
                .watch_progress(&format!("work:{movie}"), None, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(native.kind, MediaKind::Movie);
            assert_eq!(native.title, "A work film");
            assert_eq!(
                db.watch_progress("adapter:missing", None, None)
                    .await
                    .unwrap()
                    .unwrap()
                    .kind,
                MediaKind::Movie
            );
            assert_eq!(
                db.watch_progress("adapter:episode", Some(2), Some(3))
                    .await
                    .unwrap()
                    .unwrap()
                    .kind,
                MediaKind::Series
            );
            assert!(
                db.watch_progress("local:clip", None, None)
                    .await
                    .unwrap()
                    .is_none()
            );
        })
        .await;
        assert!(db.title_watch_progress("adapter:film").is_empty());
        let conn = db.lock_conn().await.unwrap();
        let stamp = crate::read_integer_pragma(&conn, "PRAGMA user_version")
            .await
            .unwrap();
        assert_eq!(stamp >> 16, crate::SCHEMA_EPOCH);
    }
}

#[tokio::test]
async fn shared_catalog_clears_private_card_data_and_keeps_imports_with_everyone() {
    let dir = TestDir::new();
    let db = dir.open().await;
    scope(A.into(), async {
        db.upsert_watch_progress(&episode(300.0)).await.unwrap();
        save(&db, true).await.unwrap();
        let mut card = db.saved_items("all", 1, 1).await.unwrap().0.remove(0);
        card.print_ready = Some("4K".into());
        card.watched = true;
        db.upsert_catalog_item(&card).await.unwrap();
        assert!(
            db.import_adapter_watch_state(&episode(700.0), true)
                .await
                .unwrap()
        );
        assert_eq!(position(&db).await, Some(300.0));
    })
    .await;
    assert_eq!(position(&db).await, Some(700.0));
    for id in [GUEST, B] {
        scope(id.into(), async {
            let card = db.get_catalog_item(MEDIA).await.unwrap().unwrap();
            assert!(
                !card.saved
                    && !card.watched
                    && card.progress.is_none()
                    && card.print_ready.is_none()
            );
            assert!(db.continue_watching_items().await.unwrap().is_empty());
            assert!(db.history_items("tv", 1, 10).await.unwrap().0.is_empty());
        })
        .await;
    }
}

fn split(viewer: &str, number: i64) -> FencedProgress {
    let mut write = play(viewer, 115.0, number);
    write.part_bookmark = Some(velvet_proto::PartBookmark {
        candidate_id: "local:second".into(),
        start_secs: 0.0,
    });
    write
}

async fn bookmark_count(db: &VelvetDb) -> i64 {
    db.lock_conn()
        .await
        .unwrap()
        .query("SELECT count(*) FROM part_bookmarks", ())
        .await
        .unwrap()
        .next()
        .await
        .unwrap()
        .unwrap()
        .get(0)
        .unwrap()
}

#[tokio::test]
async fn split_bookmark_survives_restart_and_only_an_accepted_write_can_replace_it() -> Result<()> {
    let dir = TestDir::new();
    let db = dir.open().await;
    db.apply_fenced_progress(split(A, 2)).await?;
    drop(db);
    let db = dir.open().await;
    assert!(matches!(
        db.apply_fenced_progress(play(A, 80.0, 1)).await?,
        FenceOutcome::OutOfOrder
    ));
    let mut late = play(A, 80.0, 3);
    late.writer.device = Some("other".into());
    assert!(matches!(
        db.apply_fenced_progress(late).await?,
        FenceOutcome::Superseded { .. }
    ));
    assert!(db.apply_fenced_progress(split(GUEST, 1)).await.is_err());
    for viewer in [GUEST, B, HOUSEHOLD_VIEWER] {
        assert!(
            scope(viewer.into(), db.resume_part(MEDIA, Some(1), 4))
                .await?
                .is_none()
        );
    }
    let saved = scope(A.into(), db.resume_part("anime:41", Some(1), 4))
        .await?
        .unwrap();
    assert_eq!(saved.candidate_id, "local:second");
    assert_eq!((saved.bookmark_secs, saved.start_secs), (115.0, 0.0));
    assert!(
        scope(A.into(), db.resume_part(MEDIA, Some(1), 5))
            .await?
            .is_none()
    );

    // A failed bookmark write rolls back both the position and the sequence floor.
    let mut bad = split(A, 3);
    bad.progress.position_secs = 90.0;
    bad.part_bookmark.as_mut().unwrap().start_secs = f64::INFINITY;
    assert!(db.apply_fenced_progress(bad).await.is_err());
    assert_eq!(scope(A.into(), position(&db)).await, Some(115.0));
    db.apply_fenced_progress(play(A, 115.0, 3)).await?;
    assert_eq!(bookmark_count(&db).await, 0);
    db.apply_fenced_progress(split(A, 4)).await?;
    let mut done = split(A, 5);
    done.progress.watched = true;
    db.apply_fenced_progress(done).await?;
    assert_eq!(bookmark_count(&db).await, 0);
    Ok(())
}

#[tokio::test]
async fn split_bookmarks_follow_edits_history_and_viewer_deletion() -> Result<()> {
    let dir = TestDir::new();
    let db = dir.open().await;
    db.apply_fenced_progress(split(B, 1)).await?;
    for operation in 1..=5 {
        db.apply_fenced_progress(split(A, operation)).await?;
        assert_eq!(bookmark_count(&db).await, 2);
        scope(A.into(), async {
            let mut row = episode(115.0);
            row.media_id = "tv:41".into();
            match operation {
                1 => {
                    db.upsert_watch_progress(&row).await?;
                }
                2 => {
                    assert_eq!(db.upsert_watch_progress_batch(&[row]).await?, 1);
                }
                3 => {
                    db.delete_watch_progress_units("anime:41", &[(Some(1), Some(4))])
                        .await?;
                }
                4 => {
                    let removal = db.remove_history("tv:41").await?;
                    assert_eq!(bookmark_count(&db).await, 1);
                    db.restore_history(&removal.removal_id).await?;
                    assert_eq!(
                        db.resume_part(MEDIA, Some(1), 4).await?.unwrap().start_secs,
                        0.0
                    );
                    db.remove_history("tv:41").await?;
                }
                _ => db.delete_viewer_data(A, "brain").await?,
            }
            Ok::<_, anyhow::Error>(())
        })
        .await?;
        assert_eq!(bookmark_count(&db).await, 1, "operation {operation}");
    }
    assert!(
        scope(B.into(), db.resume_part(MEDIA, Some(1), 4))
            .await?
            .is_some()
    );
    Ok(())
}

async fn native_split(db: &VelvetDb) -> Result<(i64, FencedProgress)> {
    use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
    let work = db
        .create_work(&WorkRecord::new(
            EntityKind::Cour,
            WorkDomain::Anime,
            "Cour",
        ))
        .await?;
    db.upsert_alias(&EntityAlias::new("anilist", "anime", "123", work))
        .await?;
    let mut write = split(HOUSEHOLD_VIEWER, 1);
    write.progress.media_id = "al:123".into();
    write.progress.kind = MediaKind::Anime;
    Ok((work, write))
}

#[tokio::test]
async fn removing_work_history_keeps_anilist_progress_and_its_part_together() -> Result<()> {
    let dir = TestDir::new();
    let db = dir.open().await;
    let (work, write) = native_split(&db).await?;
    db.apply_fenced_progress(write).await?;
    db.remove_history(&format!("work:{work}")).await?;
    assert!(
        db.watch_progress("al:123", Some(1), Some(4))
            .await?
            .is_some()
    );
    assert!(db.resume_part("al:123", Some(1), 4).await?.is_some());
    db.remove_history("al:123").await?;
    assert_eq!(bookmark_count(&db).await, 0);
    Ok(())
}

#[tokio::test]
async fn a_timer_stop_past_the_watched_cutoff_keeps_the_native_part() -> Result<()> {
    let dir = TestDir::new();
    let db = dir.open().await;
    let (work, mut write) = native_split(&db).await?;
    write.progress.position_secs = 900.0;
    write.progress.percent = 90.0;
    write.timer_bookmark_secs = Some(900.0);
    db.apply_fenced_progress(write).await?;
    let work_id = format!("work:{work}");
    assert!(db.resume_part(&work_id, Some(1), 4).await?.is_some());
    db.lock_write_conn()
        .await?
        .execute("UPDATE watch_receipts SET timer_stopped=0", ())
        .await?;
    assert!(db.resume_part(&work_id, Some(1), 4).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn native_split_shares_one_bookmark_with_or_without_season_one() -> Result<()> {
    let dir = TestDir::new();
    let db = dir.open().await;
    let (work, mut write) = native_split(&db).await?;
    let work_id = format!("work:{work}");
    write.progress.season = None;
    db.apply_fenced_progress(write).await?;
    assert!(db.resume_part(&work_id, Some(1), 4).await?.is_some());
    assert!(db.resume_part(&work_id, Some(2), 4).await?.is_none());
    let mut replacement = split(HOUSEHOLD_VIEWER, 2);
    replacement.progress.media_id = work_id.clone();
    replacement.progress.kind = MediaKind::Anime;
    replacement.part_bookmark.as_mut().unwrap().start_secs = 12.0;
    db.apply_fenced_progress(replacement).await?;
    assert_eq!(bookmark_count(&db).await, 1);
    assert_eq!(
        db.resume_part("al:123", None, 4).await?.unwrap().start_secs,
        12.0
    );
    db.delete_watch_progress_units(&work_id, &[(None, Some(4))])
        .await?;
    assert_eq!(bookmark_count(&db).await, 0);
    Ok(())
}

#[tokio::test]
async fn split_bookmarks_share_native_work_aliases_and_check_the_current_receipt() -> Result<()> {
    use velvet_proto::EntityAlias;
    let dir = TestDir::new();
    let db = dir.open().await;
    let (work, write) = native_split(&db).await?;
    let work_id = format!("work:{work}");
    db.apply_fenced_progress(write).await?;
    drop(db);
    let db = dir.open().await;
    assert!(db.resume_part(&work_id, Some(1), 4).await?.is_some());
    for (position, watched, want) in [(116.0, 0, true), (116.1, 0, false), (115.0, 1, false)] {
        db.lock_write_conn()
            .await?
            .execute(
                "UPDATE watch_receipts SET position_secs=?1, watched=?2 WHERE work_id=?3",
                (position, watched as i64, work),
            )
            .await?;
        assert_eq!(db.resume_part("al:123", Some(1), 4).await?.is_some(), want);
    }
    let mut crosswalk = EntityAlias::new("tmdb", "tv", "41", work);
    crosswalk.provenance = "crosswalk".into();
    db.upsert_alias(&crosswalk).await?;
    db.lock_write_conn()
        .await?
        .execute("UPDATE watch_receipts SET watched=0", ())
        .await?;
    assert!(db.resume_part(&work_id, Some(1), 4).await?.is_some());
    db.upsert_watch_progress(&episode(90.0)).await?;
    assert!(db.resume_part(&work_id, Some(1), 4).await?.is_none());
    let mut row = episode(115.0);
    row.media_id = work_id;
    row.kind = MediaKind::Anime;
    db.upsert_watch_progress(&row).await?;
    assert_eq!(bookmark_count(&db).await, 0);
    Ok(())
}

#[tokio::test]
async fn split_bookmark_can_advance_at_the_same_position_but_not_on_a_stale_clock() -> Result<()> {
    let dir = TestDir::new();
    let db = dir.open().await;
    let mut report = split(HOUSEHOLD_VIEWER, 1);
    report.fence = ProgressFence::Legacy;
    let mut first = report.clone();
    first.part_bookmark = None;
    db.apply_fenced_progress(first.clone()).await?;
    db.apply_fenced_progress(report).await?;
    let mut stale = first.clone();
    stale.progress.last_played -= Duration::seconds(1);
    db.apply_fenced_progress(stale).await?;
    assert!(db.resume_part(MEDIA, Some(1), 4).await?.is_some());
    db.lock_write_conn()
        .await?
        .execute("UPDATE watch_progress SET position_secs = 80", ())
        .await?;
    assert!(db.resume_part(MEDIA, Some(1), 4).await?.is_none());
    db.apply_fenced_progress(first).await?;
    assert_eq!(bookmark_count(&db).await, 0);
    Ok(())
}

#[tokio::test]
async fn split_bookmark_migration_preserves_560e_progress_and_backs_up_before_ddl() -> Result<()> {
    let dir = TestDir::new();
    let db = dir.open().await;
    db.apply_fenced_progress(play(A, 55.0, 1)).await?;
    db.lock_write_conn()
        .await?
        .execute_batch("DROP TABLE part_bookmarks; PRAGMA user_version=0x560e0000;")
        .await?;
    drop(db);
    let db = dir.open().await;
    assert!(dir.0.join("velvet.db.pre-560e").is_file());
    assert_eq!(scope(A.into(), position(&db)).await, Some(55.0));
    assert_eq!(bookmark_count(&db).await, 0);
    db.apply_fenced_progress(split(A, 2)).await?;
    assert_eq!(bookmark_count(&db).await, 1);
    Ok(())
}
