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
    assert!(db.apply_fenced_progress(play(old, 200.0, 2)).await.is_err());
    assert_personal(&db, A, 180.0, true).await;
    assert!(db.delete_viewer_data(HOUSEHOLD_VIEWER).await.is_err());
    let key = PlayheadKey::of_progress(A, &episode(0.0));
    assert_eq!(
        db.playhead(&key).await.unwrap().unwrap().position_secs,
        Some(180.0)
    );
    db.delete_viewer_data(A).await.unwrap();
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

#[tokio::test]
async fn stamped_5606_upgrade_keeps_everyone_and_independent_named_resumes() {
    let dir = TestDir::new();
    let db = dir.open().await;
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
              VALUES ('viewer:alex','show:41',1,4,1,'old-player','2026-03-04T00:00:00Z',143.0,'2026-03-04T00:03:00Z');
        "#).await.unwrap();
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
        })
        .await;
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
