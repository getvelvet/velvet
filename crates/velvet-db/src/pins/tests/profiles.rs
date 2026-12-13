use super::*;
use viewer::scope;

const A: &str = "profile:26c7e8c7-4ae0-47d8-94ed-d47025cb72b2";
const B: &str = "profile:7a53c264-5b6a-40d2-88f1-fc0c30832031";
const CUT: WatchCut = WatchCut::Default;

fn pack() -> Vec<PinFile> {
    vec![file(0, 1, 1), file(1, 2, 2)]
}

async fn install(db: &VelvetDb, id: i64, hash: &str) -> PinRevision {
    db.install_print_pin(id, None, spec(hash), pack())
        .await
        .unwrap()
        .pin
        .revision
}

async fn bind(db: &VelvetDb, id: i64, revision: PinRevision, playback: &str) -> Result<PinHit> {
    db.bind_print_pin(
        id,
        CUT,
        unit(1),
        revision,
        playback,
        PinBindMode::Provider("premiumize"),
    )
    .await
}

#[tokio::test]
async fn upgrade_5607_backfills_only_proven_learned_bindings_and_preserves_other_choices() {
    let dir = std::env::temp_dir().join(format!("velvet-5607-pins-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("velvet.db");
    let db = VelvetDb::open(&path).await.unwrap();
    let id = work(&db).await;
    let epoch = db.print_choice(id, CUT).await.unwrap().epoch;
    let learned = db
        .learn_print_pin(id, epoch, spec(HASH_A), pack())
        .await
        .unwrap()
        .pin
        .revision;
    let original = bind(&db, id, learned, "learned").await.unwrap();
    let manual = scope(A.into(), async {
        let revision = install(&db, id, HASH_A).await;
        bind(&db, id, revision, "manual").await.unwrap()
    })
    .await;
    let archived = scope(B.into(), async {
        let revision = install(&db, id, HASH_B).await;
        let hit = bind(&db, id, revision, "archive").await.unwrap();
        db.clear_print_pin(id, CUT, revision).await.unwrap();
        hit
    })
    .await;
    {
        let conn = db.lock_write_conn().await.unwrap();
        conn.execute("ALTER TABLE print_pin_bindings DROP COLUMN learned", ())
            .await
            .unwrap();
        let cookie = crate::read_integer_pragma(&conn, "PRAGMA schema_version")
            .await
            .unwrap();
        let stamp = (0x5607_i64 << 16) | i64::from(u16::try_from(cookie).unwrap());
        conn.execute(format!("PRAGMA user_version = {stamp}"), ())
            .await
            .unwrap();
    }
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert!(dir.join("velvet.db.pre-5607").exists());
    assert!(db.print_choice(id, CUT).await.unwrap().epoch.learned);
    let replacement = db
        .install_print_pin(id, Some(learned), spec(HASH_B), pack())
        .await
        .unwrap();
    assert!(
        !db.print_was_learned(replacement.pin.revision.pin_id)
            .await
            .unwrap()
    );
    assert!(db.print_was_learned(learned.pin_id).await.unwrap());
    assert_eq!(db.print_pin_binding(id, "learned").await.unwrap(), original);
    scope(A.into(), async {
        assert_fault(
            db.print_was_learned(learned.pin_id).await,
            PinFault::Missing,
        );
        assert_eq!(
            db.lookup_print_pin(id, CUT, unit(1))
                .await
                .unwrap()
                .selection(),
            manual.selection()
        );
        db.clear_print_pin(id, CUT, manual.pin.revision)
            .await
            .unwrap();
        assert!(
            !db.print_was_learned(manual.pin.revision.pin_id)
                .await
                .unwrap()
        );
        assert_eq!(db.print_pin_binding(id, "manual").await.unwrap(), manual);
    })
    .await;
    scope(B.into(), async {
        assert!(db.print_choice(id, CUT).await.unwrap().epoch.disabled);
        assert!(
            !db.print_was_learned(archived.pin.revision.pin_id)
                .await
                .unwrap()
        );
        assert_eq!(db.print_pin_binding(id, "archive").await.unwrap(), archived);
    })
    .await;
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn pre_profile_inventory_archived_binding_and_opt_out_upgrade_once_for_everyone() {
    let dir = std::env::temp_dir().join(format!("velvet-5606-pins-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("velvet.db");
    let db = VelvetDb::open(&path).await.unwrap();
    let id = work(&db).await;
    // Recreate the 0x5606 keys and a path-only pack with a nonzero revision.
    // The archived binding points to an older, explicitly cleared BD print.
    {
        let conn = db.lock_write_conn().await.unwrap();
        let now = timestamp();
        conn.execute_batch(format!(
            "DROP TABLE print_choices;
             CREATE TABLE print_choices (
                 work_id INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
                 cut TEXT NOT NULL, generation INTEGER NOT NULL, disabled INTEGER NOT NULL,
                 learned INTEGER NOT NULL, PRIMARY KEY (work_id, cut)
             );
             DROP INDEX print_pin_bindings_viewer;
             DROP INDEX print_pin_bindings_work;
             ALTER TABLE print_pin_bindings DROP COLUMN learned;
             ALTER TABLE print_pin_bindings DROP COLUMN viewer_id;
             CREATE INDEX print_pin_bindings_work ON print_pin_bindings(work_id, last_used_at);
             DROP TABLE print_pins;
             CREATE TABLE print_pins (
                 pin_id INTEGER PRIMARY KEY,
                 work_id INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
                 cut TEXT NOT NULL, scope TEXT NOT NULL, info_hash TEXT NOT NULL,
                 provider_id TEXT NOT NULL, release_group TEXT, curation_tier TEXT NOT NULL,
                 numbering_scheme TEXT NOT NULL, pinned_at TEXT NOT NULL, last_used_at TEXT NOT NULL,
                 revision INTEGER NOT NULL, UNIQUE (work_id, cut)
             );
             INSERT INTO print_pins VALUES
                (42, {id}, 'default', 'work', '{HASH_A}', 'premiumize', 'Test', 'best',
                 'cour_relative', '{now}', '{now}', 3);
             INSERT INTO print_pin_files VALUES
                (42, 'episode', NULL, 1, 1, 7, 'Pack/1.mkv', 10, NULL, 1.0, 'verified', 1);
             INSERT INTO print_pin_units VALUES (42, 'episode', -1, 1, 1, 7);
             INSERT INTO print_choices VALUES ({id}, 'default', 5, 0, 1), ({id}, 'bd', 9, 1, 0);
             INSERT INTO print_pin_bindings VALUES
                ('archive', {id}, 39, 0, 'bd', 'work', '{HASH_B}', 'premiumize', NULL,
                 'none', 'season_ep', '{now}', '{now}', 2, 'Pack/BD.mkv', 12, NULL,
                 'episode', 1, 1, 2, 1.0, 2, 1);
             UPDATE print_pin_sequence SET next_id = 51;"
        )).await.unwrap();
        let cookie = crate::read_integer_pragma(&conn, "PRAGMA schema_version")
            .await
            .unwrap();
        let stamp = (0x5606_i64 << 16) | i64::from(u16::try_from(cookie).unwrap());
        conn.execute(format!("PRAGMA user_version = {stamp}"), ())
            .await
            .unwrap();
    }
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert!(dir.join("velvet.db.pre-5606").exists());
    scope(A.into(), async {
        assert_fault(db.print_pin(id, CUT).await, PinFault::Missing);
        assert_fault(db.print_pin_binding(id, "archive").await, PinFault::Missing);
        assert!(
            !db.print_choice(id, WatchCut::Bd)
                .await
                .unwrap()
                .epoch
                .disabled
        );
        assert_eq!(install(&db, id, HASH_B).await.pin_id, 51);
    })
    .await;
    db.write_tx("rerun", async |conn| migrate(conn).await)
        .await
        .unwrap();
    let hit = db.lookup_print_pin(id, CUT, unit(1)).await.unwrap();
    assert_eq!(
        hit.pin.revision,
        PinRevision {
            pin_id: 42,
            revision: 3
        }
    );
    assert_eq!(hit.pin.spec.release_group.as_deref(), Some("Test"));
    assert_eq!(hit.file.file_path, "Pack/1.mkv");
    assert!(hit.file.path_only);
    let active = db.print_choice(id, CUT).await.unwrap().epoch;
    assert!(active.learned && !active.disabled && active.generation == 5);
    let cleared = db.print_choice(id, WatchCut::Bd).await.unwrap().epoch;
    assert!(cleared.disabled && cleared.active.is_none() && cleared.generation == 9);
    let bound = db.print_pin_binding(id, "archive").await.unwrap();
    assert_eq!(bound.pin.revision.pin_id, 39);
    assert!(!db.print_was_learned(39).await.unwrap());
    assert_eq!(bound.pin.spec.cut, WatchCut::Bd);
    assert!(bound.file.path_only);
    assert_eq!(bound.unit.unit, 2);
    assert_eq!(
        scope(A.into(), db.print_pin(id, CUT))
            .await
            .unwrap()
            .pin
            .spec
            .info_hash,
        HASH_B
    );
    db.clear_print_pin(id, CUT, hit.pin.revision).await.unwrap();
    assert!(db.delete_work(id).await.unwrap());
    assert_fault(db.print_pin_binding(id, "archive").await, PinFault::Missing);
    assert_fault(
        scope(A.into(), db.print_pin(id, CUT)).await,
        PinFault::Missing,
    );
    let conn = db.lock_conn().await.unwrap();
    for table in ["print_pin_files", "print_pin_units", "print_choices"] {
        let mut rows = conn
            .query(format!("SELECT 1 FROM {table}"), ())
            .await
            .unwrap();
        assert!(rows.next().await.unwrap().is_none(), "orphan in {table}");
    }
    drop(conn);
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn concurrent_learning_and_explicit_clears_are_per_viewer_and_cut() {
    let db = VelvetDb::open(":memory:").await.unwrap();
    let id = work(&db).await;
    let empty_a = scope(A.into(), db.print_choice(id, CUT))
        .await
        .unwrap()
        .epoch;
    let empty_b = scope(B.into(), db.print_choice(id, CUT))
        .await
        .unwrap()
        .epoch;
    // A late outcome must not be accepted under a different, equally empty viewer.
    assert_fault(
        scope(
            B.into(),
            db.learn_print_pin(id, empty_a, spec(HASH_A), pack()),
        )
        .await,
        PinFault::Conflict,
    );
    let (a, b) = tokio::join!(
        scope(
            A.into(),
            db.learn_print_pin(id, empty_a, spec(HASH_A), pack())
        ),
        scope(
            B.into(),
            db.learn_print_pin(id, empty_b, spec(HASH_B), pack())
        ),
    );
    let a = a.unwrap().pin.revision;
    let b = b.unwrap();
    assert_ne!(a.pin_id, b.pin.revision.pin_id);
    scope(A.into(), async {
        let mut bd = spec(HASH_B);
        bd.cut = WatchCut::Bd;
        let bd = db.install_print_pin(id, None, bd, pack()).await.unwrap();
        assert_eq!(db.recent_print_choices(CUT).await.unwrap(), [(id, a)]);
        assert_fault(
            db.clear_print_pin(id, CUT, b.pin.revision).await,
            PinFault::Conflict,
        );
        db.clear_print_pin(id, CUT, a).await.unwrap();
        let cleared = db.print_choice(id, CUT).await.unwrap().epoch;
        assert!(cleared.disabled && !cleared.learned && cleared.generation == 2);
        assert!(db.recent_print_choices(CUT).await.unwrap().is_empty());
        assert_fault(
            db.learn_print_pin(id, empty_a, spec(HASH_A), pack()).await,
            PinFault::Conflict,
        );
        assert_eq!(db.print_pin(id, WatchCut::Bd).await.unwrap(), bd);
    })
    .await;
    scope(B.into(), async {
        assert_eq!(db.print_pin(id, CUT).await.unwrap(), b);
        assert_eq!(
            db.recent_print_choices(CUT).await.unwrap(),
            [(id, b.pin.revision)]
        );
        let epoch = db.print_choice(id, CUT).await.unwrap().epoch;
        assert!(epoch.learned && !epoch.disabled && epoch.generation == 1);
        assert_fault(db.print_pin(id, WatchCut::Bd).await, PinFault::Missing);
    })
    .await;
    assert_eq!(
        db.print_choice(id, CUT).await.unwrap().epoch,
        ChoiceEpoch::default()
    );
}

#[tokio::test]
async fn a_playback_id_cannot_be_read_rebound_finished_or_reported_by_another_viewer() {
    let db = VelvetDb::open(":memory:").await.unwrap();
    let id = work(&db).await;
    let a = scope(A.into(), install(&db, id, HASH_A)).await;
    let hit = scope(A.into(), bind(&db, id, a, "start")).await.unwrap();
    scope(A.into(), db.clear_print_pin(id, CUT, a))
        .await
        .unwrap();
    scope(B.into(), async {
        let b = install(&db, id, HASH_B).await;
        assert_fault(db.print_pin_binding(id, "start").await, PinFault::Missing);
        assert_fault(bind(&db, id, b, "start").await, PinFault::Conflict);
        assert_fault(bind(&db, id, a, "start").await, PinFault::Conflict);
        assert_fault(
            db.finish_print_pin_play(id, "start").await,
            PinFault::Missing,
        );
        let from = PinNextFrom::Binding {
            pin_playback_id: "start".into(),
        };
        assert_fault(db.next_print_pin(id, CUT, from).await, PinFault::Missing);
        assert_fault(
            db.quarantine_print_file(
                id,
                PinFileReport::Binding("start"),
                FileDefect::WrongContent,
            )
            .await,
            PinFault::Missing,
        );
        bind(&db, id, b, "other").await.unwrap();
    })
    .await;
    scope(A.into(), async {
        assert_eq!(db.print_pin_binding(id, "start").await.unwrap(), hit);
        assert_eq!(bind(&db, id, a, "start").await.unwrap(), hit);
        assert_fault(db.print_pin_binding(id, "other").await, PinFault::Missing);
        db.finish_print_pin_play(id, "start").await.unwrap();
        assert!(db.print_choice(id, CUT).await.unwrap().epoch.disabled);
    })
    .await;
}

#[tokio::test]
async fn guest_cannot_read_change_or_create_personal_print_state() {
    let db = VelvetDb::open(":memory:").await.unwrap();
    let id = work(&db).await;
    let household = install(&db, id, HASH_A).await;
    let hit = bind(&db, id, household, "home").await.unwrap();
    let profile = scope(A.into(), install(&db, id, HASH_B)).await;
    scope(viewer::GUEST.into(), async {
        let choice = db.print_choice(id, CUT).await.unwrap();
        assert!(choice.pin.is_none() && choice.epoch.active.is_none() && choice.epoch.disabled);
        assert!(db.recent_print_choices(CUT).await.unwrap().is_empty());
        assert_fault(db.print_pin(id, CUT).await, PinFault::Missing);
        assert_fault(
            db.lookup_print_pin(id, CUT, unit(1)).await,
            PinFault::Missing,
        );
        assert_fault(db.print_pin_binding(id, "home").await, PinFault::Missing);
        assert_fault(
            db.finish_print_pin_play(id, "home").await,
            PinFault::Missing,
        );
        assert_fault(bind(&db, id, household, "home").await, PinFault::Missing);
        assert_fault(bind(&db, id, household, "guest").await, PinFault::Missing);
        assert_fault(
            db.clear_print_pin(id, CUT, household).await,
            PinFault::Missing,
        );
        assert_fault(
            db.install_print_pin(id, None, spec(HASH_B), pack()).await,
            PinFault::Missing,
        );
        assert_fault(
            db.learn_print_pin(id, ChoiceEpoch::default(), spec(HASH_B), pack())
                .await,
            PinFault::Missing,
        );
        assert_fault(
            db.quarantine_print_file(id, PinFileReport::Binding("home"), FileDefect::WrongContent)
                .await,
            PinFault::Missing,
        );
        assert_fault(
            db.forgive_print_file(id, &hit.identity()).await,
            PinFault::Missing,
        );
        assert!(db.delete_viewer_data(viewer::GUEST, "brain").await.is_err());
    })
    .await;
    assert_eq!(db.print_pin_binding(id, "home").await.unwrap(), hit);
    assert_eq!(
        scope(A.into(), db.print_pin(id, CUT))
            .await
            .unwrap()
            .pin
            .revision,
        profile
    );
    assert_eq!(
        db.print_choice(id, CUT).await.unwrap().epoch.active,
        Some(household)
    );
    let conn = db.lock_conn().await.unwrap();
    for table in ["print_pins", "print_choices", "print_pin_bindings"] {
        let mut rows = conn
            .query(
                format!("SELECT 1 FROM {table} WHERE viewer_id = 'guest'"),
                (),
            )
            .await
            .unwrap();
        assert!(
            rows.next().await.unwrap().is_none(),
            "guest rows in {table}"
        );
    }
}

#[tokio::test]
async fn only_matching_bytes_share_defects_and_forgiveness_across_viewers() {
    let db = VelvetDb::open(":memory:").await.unwrap();
    let id = work(&db).await;
    let a = scope(A.into(), install(&db, id, HASH_A)).await;
    let b = scope(B.into(), install(&db, id, HASH_A)).await;
    let mut other_size = pack();
    other_size[0].byte_length += 1;
    let other = db
        .install_print_pin(id, None, spec(HASH_A), other_size)
        .await
        .unwrap();
    let reported = scope(A.into(), async {
        let hit = bind(&db, id, a, "reported").await.unwrap();
        db.clear_print_pin(id, CUT, a).await.unwrap();
        db.quarantine_print_file(
            id,
            PinFileReport::Binding("reported"),
            FileDefect::CorruptContainer,
        )
        .await
        .unwrap();
        hit.identity()
    })
    .await;
    // Retiring the reporter deletes their archive, but cannot revive bad bytes.
    db.delete_viewer_data(A, "brain").await.unwrap();
    assert_eq!(db.print_pin(id, CUT).await.unwrap(), other);
    scope(B.into(), async {
        let current = db.print_choice(id, CUT).await.unwrap().epoch;
        assert_eq!(current.generation, 1);
        assert_eq!(current.active.unwrap().revision, b.revision + 1);
        assert_fault(
            db.lookup_print_pin(id, CUT, unit(1)).await,
            PinFault::Quarantined,
        );
        db.lookup_print_pin(id, CUT, unit(2)).await.unwrap();
        assert_eq!(db.print_defects(id, HASH_A, 1).await.unwrap().len(), 1);
        db.forgive_print_file(id, &reported).await.unwrap();
        db.lookup_print_pin(id, CUT, unit(1)).await.unwrap();
    })
    .await;
    assert!(db.print_defects(id, HASH_A, 1).await.unwrap().is_empty());
}

#[tokio::test]
async fn import_transfers_legacy_pins_and_deletion_fences_late_playback() {
    const LEGACY: &str = "viewer:Sam";
    let db = VelvetDb::open(":memory:").await.unwrap();
    let id = work(&db).await;
    let household = install(&db, id, HASH_B).await;
    let (archived, bd) = scope(LEGACY.into(), async {
        let revision = install(&db, id, HASH_A).await;
        let archived = bind(&db, id, revision, "archive").await.unwrap();
        db.clear_print_pin(id, CUT, revision).await.unwrap();
        let mut bd = spec(HASH_B);
        bd.cut = WatchCut::Bd;
        (
            archived,
            db.install_print_pin(id, None, bd, pack()).await.unwrap(),
        )
    })
    .await;
    // An existing opt-out alone makes the destination nonempty. A rejected
    // import must roll back the earlier inventory update and retirement.
    scope(B.into(), async {
        let revision = install(&db, id, HASH_B).await;
        db.clear_print_pin(id, CUT, revision).await.unwrap();
    })
    .await;
    let profile = |target: &str| crate::profiles::StoredProfile {
        profile: velvet_proto::profiles::Profile {
            id: target.into(),
            name: "Sam".into(),
            ..velvet_proto::profiles::Profile::everyone()
        },
        playback: Default::default(),
    };
    // Profile management is independent of the Guest scope. The destination
    // pin collision happens *after* the insert and must undo the whole import.
    assert!(
        scope(
            viewer::GUEST.into(),
            db.import_viewer_profile(&profile(B), LEGACY)
        )
        .await
        .is_err()
    );
    assert!(db.stored_profile(B).await.unwrap().is_none());
    assert!(!db.viewer_retired(LEGACY).await.unwrap());
    assert_eq!(
        scope(LEGACY.into(), db.print_pin(id, WatchCut::Bd))
            .await
            .unwrap(),
        bd
    );
    scope(
        viewer::GUEST.into(),
        db.import_viewer_profile(&profile(A), LEGACY),
    )
    .await
    .unwrap();
    assert_eq!(
        db.stored_profile(A).await.unwrap().unwrap().profile.name,
        "Sam"
    );
    assert_fault(
        scope(LEGACY.into(), db.print_pin_binding(id, "archive")).await,
        PinFault::Missing,
    );
    assert!(
        scope(
            LEGACY.into(),
            db.install_print_pin(id, None, spec(HASH_B), pack())
        )
        .await
        .is_err()
    );
    let empty = scope(A.into(), async {
        assert_eq!(db.print_pin(id, WatchCut::Bd).await.unwrap(), bd);
        assert_eq!(db.print_pin_binding(id, "archive").await.unwrap(), archived);
        assert!(db.print_choice(id, CUT).await.unwrap().epoch.disabled);
        db.print_choice(id, WatchCut::Extended).await.unwrap().epoch
    })
    .await;
    scope(viewer::GUEST.into(), db.delete_viewer_data(A, "brain"))
        .await
        .unwrap();
    assert!(db.stored_profile(A).await.unwrap().is_none());
    scope(A.into(), async {
        assert_fault(db.print_pin(id, WatchCut::Bd).await, PinFault::Missing);
        assert_fault(db.print_pin_binding(id, "archive").await, PinFault::Missing);
        assert!(!db.print_choice(id, CUT).await.unwrap().epoch.disabled);
        let mut late = spec(HASH_A);
        late.cut = WatchCut::Extended;
        assert!(db.learn_print_pin(id, empty, late, pack()).await.is_err());
        assert!(
            db.install_print_pin(id, None, spec(HASH_B), pack())
                .await
                .is_err()
        );
        assert!(db.finish_print_pin_play(id, "archive").await.is_err());
        assert!(
            db.recent_print_choices(WatchCut::Extended)
                .await
                .unwrap()
                .is_empty()
        );
    })
    .await;
    assert_eq!(
        db.print_choice(id, CUT).await.unwrap().epoch.active,
        Some(household)
    );
    assert!(
        scope(B.into(), db.print_choice(id, CUT))
            .await
            .unwrap()
            .epoch
            .disabled
    );
}
