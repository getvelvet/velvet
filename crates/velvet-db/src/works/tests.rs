//! Foundation 1 tests: identity, aliases, titles, tags, graph, receipts,
//! the legacy bridge, reconcile, and cancellation recovery.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Duration, TimeZone, Utc};
use velvet_proto::{
    AliasSpan, AliasState, EdgeKind, EdgeNodeKind, EntityAlias, EntityEdge, EntityKind,
    HOUSEHOLD_VIEWER, MediaItem, MediaKind, TitleKind, UnitKind, WatchCut, WatchProgress,
    WatchReceipt, WorkDomain, WorkRecord, WorkTag, WorkTitle,
};

use super::api::{pick_next_unit, reindex_tokens};
use super::*;
use crate::VelvetDb;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

async fn open(name: &str) -> (VelvetDb, std::path::PathBuf) {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "velvet-works-{name}-{}-{nanos}-{n}",
        std::process::id()
    ));
    (VelvetDb::open(&path).await.unwrap(), path)
}

fn cleanup(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

fn at(minute: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 1, 12, 0, 0).unwrap() + Duration::minutes(minute)
}

#[tokio::test]
async fn rating_migration_preserves_the_timestamp_and_rejects_a_delayed_score() {
    let (db, path) = open("ratings-withdrawal").await;
    let work = db
        .create_work(&WorkRecord::new(
            EntityKind::Movie,
            WorkDomain::Movie,
            "Film",
        ))
        .await
        .unwrap();
    {
        let conn = db.lock_conn().await.unwrap();
        conn.execute_batch(
            "DROP TABLE work_ratings;
             CREATE TABLE work_ratings (
                 work_id INTEGER NOT NULL REFERENCES works(work_id) ON DELETE CASCADE,
                 source TEXT NOT NULL, score_100 INTEGER NOT NULL, votes INTEGER,
                 observed_at TEXT NOT NULL, PRIMARY KEY (work_id, source)
             );",
        )
        .await
        .unwrap();
        write_work_rating(&conn, work, "anilist", Some(86), &at(1).to_rfc3339())
            .await
            .unwrap();
    }
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert_eq!(db.work_rating(work, "anilist").await.unwrap(), Some(86));
    {
        let conn = db.lock_conn().await.unwrap();
        write_work_rating(&conn, work, "anilist", None, &at(3).to_rfc3339())
            .await
            .unwrap();
        write_work_rating(&conn, work, "anilist", Some(90), &at(2).to_rfc3339())
            .await
            .unwrap();
        let mut rows = conn.query(
            "SELECT score_100, observed_at FROM work_ratings WHERE work_id = ?1 AND source = 'anilist'",
            (work,),
        ).await.unwrap();
        let row = rows.next().await.unwrap().unwrap();
        assert!(matches!(row.get_value(0).unwrap(), TursoValue::Null));
        assert_eq!(row.get::<String>(1).unwrap(), at(3).to_rfc3339());
    }
    assert_eq!(db.work_rating(work, "anilist").await.unwrap(), None);
    drop(db);
    cleanup(&path);
}

fn ep(
    media_id: &str,
    kind: MediaKind,
    season: u16,
    episode: u16,
    percent: f32,
    minute: i64,
) -> WatchProgress {
    WatchProgress {
        media_id: media_id.into(),
        kind,
        title: "Show".into(),
        season: Some(season),
        episode: Some(episode),
        position_secs: f64::from(percent) * 14.4,
        duration_secs: Some(1440.0),
        percent,
        watched: percent >= 100.0,
        last_played: at(minute),
    }
}

fn film(media_id: &str, percent: f32, minute: i64) -> WatchProgress {
    WatchProgress {
        media_id: media_id.into(),
        kind: MediaKind::Movie,
        title: "Film".into(),
        season: None,
        episode: None,
        position_secs: f64::from(percent) * 72.0,
        duration_secs: Some(7200.0),
        percent,
        watched: false,
        last_played: at(minute),
    }
}

fn receipt(
    work_id: i64,
    kind: UnitKind,
    units: Option<(u32, u32)>,
    percent: f32,
    minute: i64,
) -> WatchReceipt {
    WatchReceipt {
        viewer_id: HOUSEHOLD_VIEWER.into(),
        work_id,
        unit_kind: kind,
        season: None,
        unit_start: units.map(|u| u.0),
        unit_end: units.map(|u| u.1),
        cut: WatchCut::Default,
        position_secs: f64::from(percent) * 14.4,
        duration_secs: Some(1440.0),
        percent,
        watched: false,
        source_print: None,
        last_played: at(minute),
    }
}

async fn scalar(db: &VelvetDb, sql: &str) -> i64 {
    let conn = db.conn.lock().await;
    let mut rows = conn.query(sql, ()).await.unwrap();
    let row = rows.next().await.unwrap().unwrap();
    col_i64(&row, 0).unwrap()
}

async fn legacy_work(db: &VelvetDb, media_id: &str) -> i64 {
    db.resolve_legacy_media_id(media_id)
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("no work for {media_id}"))
}

/// Household projected receipts of a work as (season, episode, percent, raw watched, minute-ish).
async fn projection(
    db: &VelvetDb,
    work_id: i64,
) -> Vec<(Option<u16>, Option<u32>, f32, bool, DateTime<Utc>)> {
    let mut out: Vec<_> = db
        .watch_receipts_for_work(HOUSEHOLD_VIEWER, work_id)
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.cut == WatchCut::Default && UnitCoord::of_receipt(r).to_legacy().is_some())
        .map(|r| (r.season, r.unit_start, r.percent, r.watched, r.last_played))
        .collect();
    out.sort_by_key(|a| (a.0, a.1));
    out
}

async fn new_work(
    db: &VelvetDb,
    kind: EntityKind,
    domain: WorkDomain,
    title: &str,
    episodes: Option<u32>,
) -> i64 {
    let mut w = WorkRecord::new(kind, domain, title);
    w.episode_count = episodes;
    db.create_work(&w).await.unwrap()
}

fn catalog_item(id: &str, kind: MediaKind, genres: &[&str]) -> MediaItem {
    serde_json::from_value(serde_json::json!({
        "id": id, "ids": {"tmdb": id.split_once(':').and_then(|(_, r)| r.parse::<u64>().ok())},
        "kind": kind, "title": "Catalog Show", "year": null, "premiered": null, "overview": "",
        "rating": null, "mdblist_score": null, "runtime_mins": null, "certification": null,
        "director": null, "genres": genres, "poster_path": null, "landscape_path": null,
        "backdrop_path": null, "clearlogo_path": null, "trailer_youtube_key": null,
        "palette": {"focus_rgb": [1, 2, 3], "ambient_rgb": [1, 2, 3], "on_focus_rgb": [1, 2, 3]},
        "progress": null
    }))
    .unwrap()
}

// ---------------------------------------------------------------------------
// Schema & engine facts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn parental_evidence_matches_catalog_show_spellings_and_unambiguous_aliases() -> Result<()> {
    let (db, path) = open("parental-work").await;
    let wid = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "Example", None).await;
    assert!(db.set_work_certification(wid, Some(" R ")).await?);
    assert_eq!(db.work_certification(wid).await?.as_deref(), Some("R"));
    db.upsert_alias(&EntityAlias::new("tmdb", "movie", "7", wid))
        .await?;
    db.upsert_alias(&EntityAlias::new("imdb", "movie", "tt77", wid))
        .await?;
    let mut item = catalog_item("anime:7", MediaKind::Anime, &[]);
    item.certification = Some("TV-PG".into());
    db.upsert_catalog_item(&item).await?;
    let page = db
        .resolve_titles_parental_evidence_batch(&[
            ("movie:7", None),
            ("series:7:1:2", None),
            ("imdb:tt77", None),
            ("anime:7", None),
            ("missing", Some(wid)),
            ("movie:99", None),
        ])
        .await?;
    assert_eq!(
        page.iter()
            .map(|p| p.certification.as_deref())
            .collect::<Vec<_>>(),
        [
            Some("R"),
            Some("TV-PG"),
            Some("R"),
            Some("TV-PG"),
            Some("R"),
            None
        ]
    );
    assert_eq!(
        db.resolve_title_parental_evidence("missing", Some(&format!("work:{wid}")))
            .await?,
        page[4]
    );
    let other = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "Other", None).await;
    db.upsert_alias(&EntityAlias::new("tmdb", "movie", "7", other))
        .await?;
    assert_eq!(
        db.resolve_title_parental_evidence("movie:7", None).await?,
        TitleParentalEvidence::default()
    );
    assert!(db.set_work_certification(wid, None).await?);
    assert!(db.work_certification(wid).await?.is_none());
    drop(db);
    cleanup(&path);
    Ok(())
}

#[tokio::test]
async fn parental_evidence_collects_conflicting_certifications_independent_of_library_order()
-> Result<()> {
    for (kids_lib, adult_lib) in [("a-kids", "z-adult"), ("z-kids", "a-adult")] {
        let (db, path) = open(&format!("parental-conflict-{kids_lib}")).await;
        let mut catalog = catalog_item("movie:501", MediaKind::Movie, &[]);
        catalog.certification = Some("G".into());
        db.upsert_catalog_item(&catalog).await?;

        {
            let conn = db.lock_write_conn().await?;
            for (idx, (id, cert, rel)) in [
                (kids_lib, "G", "kids/Movie.mkv"),
                (adult_lib, "R", "adult/Movie.mkv"),
            ]
            .into_iter()
            .enumerate()
            {
                conn.execute(
                    "INSERT INTO local_libraries (library_id, root_path, kind, status)
                     VALUES (?1, ?2, 'movies', 'online')",
                    (id, format!("/media/{id}")),
                )
                .await?;
                conn.execute(
                    "INSERT INTO local_files (
                        file_id, uid, library_id, rel_path, dev, ino, size_bytes, mtime_ns,
                        probed_fp, media_kind, title, year, tmdb_id, match_state, indexed_at,
                        certification
                     ) VALUES (?1, ?2, ?3, ?4, 1, ?5, 1000, 1, 1, 'movie', 'Conflict Film', 2025, 501, 1, '2026-01-01T00:00:00Z', ?6)",
                    (
                        format!("file-{id}"),
                        format!("loc:{id}"),
                        id,
                        rel,
                        (idx + 1) as i64,
                        cert,
                    ),
                )
                .await?;
            }
        }

        let evidence = db
            .resolve_title_parental_evidence("movie:501", None)
            .await?;
        assert!(
            evidence.certifications.iter().any(|c| c == "G")
                && evidence.certifications.iter().any(|c| c == "R"),
            "expected both G and R for ({kids_lib}, {adult_lib}), got {:?}",
            evidence.certifications
        );
        assert!(evidence.local_libraries.iter().any(|l| l == kids_lib));
        assert!(evidence.local_libraries.iter().any(|l| l == adult_lib));
        drop(db);
        cleanup(&path);
    }
    Ok(())
}

#[tokio::test]
async fn parental_alias_queries_bind_full_lookup_and_work_indexes_and_guard_imdb_ambiguity()
-> Result<()> {
    let (db, path) = open("parental-alias-plan").await;
    {
        let conn = db.lock_conn().await?;
        let page_sql = super::parental::parental_page_sql(2);
        let page_params: Vec<crate::sqlite::Value> =
            (0..14).map(|_| crate::sqlite::Value::Null).collect();
        let mut rows = conn
            .query(format!("EXPLAIN QUERY PLAN {page_sql}"), page_params)
            .await?;
        let mut page_plan = String::new();
        while let Some(row) = rows.next().await? {
            if let crate::sqlite::Value::Text(detail) = row.get_value(3)? {
                page_plan.push_str(&detail);
                page_plan.push('\n');
            }
        }
        assert!(
            page_plan.contains("idx_entity_aliases_lookup (namespace=? AND entity_kind=? AND external_id=? AND state=?)"),
            "parental_page_sql should bind full lookup index prefix, got:\n{page_plan}"
        );

        let backing_sql = super::parental::read_backing_sql(2, None);
        let backing_params: Vec<crate::sqlite::Value> =
            (0..20).map(|_| crate::sqlite::Value::Null).collect();
        let mut rows = conn
            .query(format!("EXPLAIN QUERY PLAN {backing_sql}"), backing_params)
            .await?;
        let mut backing_plan = String::new();
        while let Some(row) = rows.next().await? {
            if let crate::sqlite::Value::Text(detail) = row.get_value(3)? {
                backing_plan.push_str(&detail);
                backing_plan.push('\n');
            }
        }
        assert!(
            backing_plan.contains("idx_entity_aliases_work (work_id=?)"),
            "read_backing_sql should probe idx_entity_aliases_work by work_id, got:\n{backing_plan}"
        );
        assert!(
            !backing_plan.contains("idx_entity_aliases_identity"),
            "read_backing_sql must not scan idx_entity_aliases_identity, got:\n{backing_plan}"
        );
    }

    // Ambiguous IMDb ID confirmed on both a movie work and a TV work must not
    // collapse onto either work; an unambiguous IMDb TV alias resolves cleanly.
    let movie_work = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Shared Film",
        None,
    )
    .await;
    let tv_work = new_work(&db, EntityKind::Series, WorkDomain::Tv, "Shared Show", None).await;
    let solo_tv = new_work(&db, EntityKind::Series, WorkDomain::Tv, "Solo Show", None).await;
    db.set_work_certification(movie_work, Some("G")).await?;
    db.set_work_certification(tv_work, Some("R")).await?;
    db.set_work_certification(solo_tv, Some("TV-14")).await?;
    db.upsert_alias(&EntityAlias::new("imdb", "movie", "tt900", movie_work))
        .await?;
    db.upsert_alias(&EntityAlias::new("imdb", "tv", "tt900", tv_work))
        .await?;
    db.upsert_alias(&EntityAlias::new("imdb", "tv", "tt901", solo_tv))
        .await?;

    let ambiguous = db
        .resolve_title_parental_evidence("imdb:tt900", None)
        .await?;
    assert_eq!(ambiguous, TitleParentalEvidence::default());

    let unique_tv = db
        .resolve_title_parental_evidence("imdb:tt901", None)
        .await?;
    assert_eq!(unique_tv.certification.as_deref(), Some("TV-14"));
    assert_eq!(unique_tv.certifications, vec!["TV-14".to_string()]);

    drop(db);
    cleanup(&path);
    Ok(())
}

#[tokio::test]
async fn bundled_sqlite_meets_wal_reset_floor_and_enforces_foreign_keys() {
    assert!(
        crate::sqlite::version_number() >= crate::sqlite::MIN_SQLITE_VERSION,
        "bundled SQLite {} must be >= {}",
        crate::sqlite::version_number(),
        crate::sqlite::MIN_SQLITE_VERSION,
    );
    let (db, path) = open("engine").await;
    {
        let conn = db.conn.lock().await;
        let mut mode_rows = conn.query("PRAGMA journal_mode", ()).await.unwrap();
        assert_eq!(
            mode_rows
                .next()
                .await
                .unwrap()
                .unwrap()
                .get::<String>(0)
                .unwrap()
                .to_ascii_lowercase(),
            "wal"
        );
        let mut rows = conn.query("PRAGMA foreign_keys", ()).await.unwrap();
        assert_eq!(
            rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
            1
        );
    }
    // FK enforcement: a receipt for a missing work is rejected by SQL.
    let conn = db.conn.lock().await;
    let err = conn
        .execute(
            "INSERT INTO watch_receipts (work_id, unit_kind, position_secs, duration_secs, percent, last_played) \
             VALUES (424242, 'film', 0, 0, 0, '2026-01-01T00:00:00+00:00')",
            (),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().to_lowercase().contains("foreign key"),
        "{err}"
    );
    drop(conn);
    cleanup(&path);
}

#[tokio::test]
async fn schema_stamp_detects_ddl_on_an_already_migrated_database() {
    let (db, path) = open("schema-stamp").await;
    {
        let conn = db.lock_conn().await.unwrap();
        let stamp = crate::read_integer_pragma(&conn, "PRAGMA user_version")
            .await
            .unwrap();
        assert_eq!(Some(stamp), crate::schema_stamp(&conn).await.unwrap());
        conn.execute("DROP INDEX idx_work_titles_norm", ())
            .await
            .unwrap();
        assert_ne!(Some(stamp), crate::schema_stamp(&conn).await.unwrap());
    }
    let db = VelvetDb::open(&path).await.unwrap();
    assert_eq!(
        scalar(
            &db,
            "SELECT count(*) FROM sqlite_schema WHERE name='idx_work_titles_norm'"
        )
        .await,
        1
    );
    let conn = db.lock_conn().await.unwrap();
    let stamp = crate::read_integer_pragma(&conn, "PRAGMA user_version")
        .await
        .unwrap();
    assert_eq!(Some(stamp), crate::schema_stamp(&conn).await.unwrap());
    cleanup(&path);
}

#[tokio::test]
async fn migration_is_idempotent_and_queries_hit_their_indexes() {
    let (db, path) = open("indexes").await;
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    let db_again = VelvetDb::open(&path).await;
    assert!(db_again.is_ok(), "re-migration must be idempotent");
    drop(db_again);
    let conn = db.conn.lock().await;
    let mut names = Vec::new();
    let mut rows = conn
        .query("SELECT name FROM sqlite_schema WHERE type = 'index'", ())
        .await
        .unwrap();
    while let Some(row) = rows.next().await.unwrap() {
        names.push(row.get::<String>(0).unwrap());
    }
    drop(rows);
    for want in [
        "idx_entity_aliases_lookup",
        "idx_entity_aliases_work",
        "idx_entity_aliases_identity",
        "idx_entity_aliases_legacy",
        "idx_work_titles_norm",
        "idx_work_title_tokens_work",
        "idx_work_tags_slug_rank",
        "idx_entity_edges_dst",
        "idx_watch_receipts_viewer_recent",
        "idx_watch_receipts_work",
    ] {
        assert!(names.iter().any(|n| n == want), "missing {want}: {names:?}");
    }
    let plan = |sql: &'static str| {
        let conn = &conn;
        async move {
            let mut rows = conn
                .query(format!("EXPLAIN QUERY PLAN {sql}"), ())
                .await
                .unwrap();
            let mut out = String::new();
            while let Some(row) = rows.next().await.unwrap() {
                out.push_str(&format!("{:?} ", row.get_value(3).unwrap()));
            }
            out
        }
    };
    let p = plan("SELECT alias_id FROM entity_aliases WHERE namespace = 'tmdb' AND entity_kind = 'tv' AND external_id = '1'").await;
    assert!(
        p.contains("idx_entity_aliases_lookup") || p.contains("idx_entity_aliases_identity"),
        "{p}"
    );
    let p = plan("SELECT work_id FROM watch_receipts WHERE viewer_id = 'household' ORDER BY last_played DESC LIMIT 5").await;
    assert!(p.contains("idx_watch_receipts_viewer_recent"), "{p}");
    let p = plan("SELECT work_id FROM work_tags WHERE tag_slug = 'mecha' AND is_spoiler = 0 AND rank >= 50 ORDER BY rank DESC").await;
    assert!(p.contains("idx_work_tags_slug_rank"), "{p}");
    let p =
        plan("SELECT work_id FROM work_title_tokens WHERE token >= 'fri' AND token < 'frj'").await;
    assert!(p.contains("sqlite_autoindex_work_title_tokens"), "{p}");
    let p =
        plan("SELECT work_id FROM work_titles WHERE norm_title >= 'fri' AND norm_title < 'frj'")
            .await;
    assert!(p.contains("idx_work_titles_norm"), "{p}");
    let p = plan("SELECT src_id FROM entity_edges WHERE dst_kind = 'work' AND dst_id = '1' AND edge_kind = 'part_of_franchise'").await;
    assert!(p.contains("idx_entity_edges_dst"), "{p}");
    drop(conn);
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Aliases & resolution
// ---------------------------------------------------------------------------

#[tokio::test]
async fn crosswalk_swaps_are_atomic_and_report_only_changed_confirmed_owners() {
    let db = VelvetDb::open(":memory:").await.unwrap();
    let first = new_work(&db, EntityKind::Cour, WorkDomain::Anime, "Story", Some(12)).await;
    let next = new_work(
        &db,
        EntityKind::Cour,
        WorkDomain::Anime,
        "Story II",
        Some(12),
    )
    .await;
    let link = |work, start| {
        let mut a = EntityAlias::new("tmdb", "tv", "4321", work);
        a.provenance = "crosswalk".into();
        a.span = Some(AliasSpan {
            season: Some(1),
            ep_start: Some(start),
            ep_end: Some(start + 11),
            work_ep_start: Some(1),
        });
        a
    };
    let initial = [link(first, 1)];
    assert_eq!(
        db.reconcile_anime_crosswalk(4321, &initial).await.unwrap(),
        [first].into()
    );
    let before = db.aliases_for_external("tmdb", "tv", "4321").await.unwrap();
    assert!(
        db.reconcile_anime_crosswalk(4321, &[link(next, 1), link(i64::MAX, 13)])
            .await
            .is_err()
    );
    assert_eq!(
        db.aliases_for_external("tmdb", "tv", "4321").await.unwrap(),
        before
    );
    assert!(
        db.reconcile_anime_crosswalk(4321, &initial)
            .await
            .unwrap()
            .is_empty()
    );
    let replacement = [link(next, 1)];
    assert_eq!(
        db.reconcile_anime_crosswalk(4321, &replacement)
            .await
            .unwrap(),
        [first, next].into()
    );

    let mut contested = link(first, 13);
    contested.provenance = "user".into();
    contested.state = AliasState::Contested;
    contested.span.as_mut().unwrap().work_ep_start = None;
    db.upsert_alias(&contested).await.unwrap();
    assert!(
        db.reconcile_anime_crosswalk(4321, &[link(next, 1), link(first, 13)])
            .await
            .unwrap()
            .is_empty()
    );
    let links = db.aliases_for_external("tmdb", "tv", "4321").await.unwrap();
    assert_eq!(links.len(), 2);
    assert!(
        links
            .iter()
            .any(|a| a.provenance == "user" && a.state == AliasState::Contested)
    );
}

#[tokio::test]
async fn one_tmdb_show_spans_several_cours_without_duplicate_aliases() {
    let (db, path) = open("spans").await;
    let franchise = new_work(
        &db,
        EntityKind::Franchise,
        WorkDomain::Anime,
        "Attack on Titan",
        None,
    )
    .await;
    let cour1 = new_work(
        &db,
        EntityKind::Cour,
        WorkDomain::Anime,
        "Attack on Titan",
        Some(25),
    )
    .await;
    let cour2 = new_work(
        &db,
        EntityKind::Cour,
        WorkDomain::Anime,
        "Attack on Titan Season 2",
        Some(12),
    )
    .await;
    let span = |s, a, b| {
        Some(AliasSpan {
            season: Some(s),
            ep_start: Some(a),
            ep_end: Some(b),
            work_ep_start: None,
        })
    };
    let mut coarse = EntityAlias::new("tmdb", "tv", "1429", franchise);
    coarse.provenance = "tmdb".into();
    let mut a1 = EntityAlias::new("tmdb", "tv", "1429", cour1);
    a1.span = span(1, 1, 25);
    a1.provenance = "arm".into();
    let mut a2 = EntityAlias::new("tmdb", "tv", "1429", cour2);
    a2.span = span(2, 1, 12);
    a2.provenance = "arm".into();
    let ids: Vec<i64> = futures_lite(&db, &[coarse.clone(), a1.clone(), a2.clone()]).await;
    // Idempotent: identical mappings (span JSON re-ordered) never duplicate.
    let again = futures_lite(&db, &[coarse, a1.clone(), a2]).await;
    assert_eq!(ids, again);
    assert_eq!(
        scalar(
            &db,
            "SELECT COUNT(*) FROM entity_aliases WHERE namespace = 'tmdb'"
        )
        .await,
        3
    );
    {
        let conn = db.conn.lock().await;
        // The DB itself enforces identity uniqueness (COALESCE(span_json, '')).
        let err = conn
            .execute(
                "INSERT INTO entity_aliases (namespace, entity_kind, external_id, work_id, span_json, updated_at) \
                 VALUES ('tmdb', 'tv', '1429', ?1, NULL, 'x')",
                (franchise,),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("UNIQUE"), "{err}");
    }

    let hint = |s, e| Some(EpisodeHint::new(Some(s), Some(e)));
    assert_eq!(
        db.resolve_work_id("tmdb", "tv", "1429", hint(1, 7))
            .await
            .unwrap(),
        Some(cour1)
    );
    assert_eq!(
        db.resolve_work_id("tmdb", "tv", "1429", hint(2, 3))
            .await
            .unwrap(),
        Some(cour2)
    );
    // Outside every span: the whole-show alias answers.
    assert_eq!(
        db.resolve_work_id("tmdb", "tv", "1429", hint(3, 1))
            .await
            .unwrap(),
        Some(franchise)
    );
    // No hint: the unspanned whole-show alias is the honest answer.
    assert_eq!(
        db.resolve_work_id("tmdb", "tv", "1429", None)
            .await
            .unwrap(),
        Some(franchise)
    );
    // Work-relative translation: TMDb S1E30 of a span starting at 25 → cour episode 6.
    let cour3 = new_work(&db, EntityKind::Cour, WorkDomain::Anime, "Part 2", Some(23)).await;
    let mut a3 = EntityAlias::new("tmdb", "tv", "1429", cour3);
    a3.span = span(1, 26, 48);
    db.upsert_alias(&a3).await.unwrap();
    // Narrow cour 1 to 1..=25 already; S1E30 belongs to cour3 only.
    match db
        .resolve_work("tmdb", "tv", "1429", hint(1, 30))
        .await
        .unwrap()
    {
        Resolution::Resolved(r) => {
            assert_eq!(r.work_id, cour3);
            assert_eq!(r.relative_unit, Some(5));
        }
        other => panic!("{other:?}"),
    }
    // Cour-only external ids without a hint are ambiguous, never guessed.
    let mut b1 = EntityAlias::new("anilist", "anime", "16498", cour1);
    b1.span = span(1, 1, 25);
    let mut b2 = b1.clone();
    b2.work_id = cour2;
    b2.span = span(1, 26, 37);
    db.upsert_alias(&b1).await.unwrap();
    db.upsert_alias(&b2).await.unwrap();
    assert!(
        matches!(db.resolve_work("anilist", "anime", "16498", None).await.unwrap(), Resolution::Ambiguous(v) if v.len() == 2)
    );
    assert_eq!(
        db.resolve_work_id("anilist", "anime", "16498", hint(1, 30))
            .await
            .unwrap(),
        Some(cour2)
    );
    // Validation.
    let mut bad = EntityAlias::new("tmdb", "tv", "1", cour1);
    bad.span = span(1, 9, 3);
    assert!(db.upsert_alias(&bad).await.is_err(), "inverted span");
    assert!(
        db.upsert_alias(&EntityAlias::new("legacy", "work", "movie:1", cour1))
            .await
            .is_err(),
        "reserved namespace"
    );
    assert!(
        db.upsert_alias(&EntityAlias::new("TMDB", "tv", "1", cour1))
            .await
            .is_err(),
        "vocabulary"
    );
    assert!(
        db.upsert_alias(&EntityAlias::new("tmdb", "tv", "1", 999_999))
            .await
            .is_err(),
        "missing work"
    );
    assert_eq!(db.get_aliases_for_work(cour1).await.unwrap().len(), 2);
    cleanup(&path);
}

async fn futures_lite(db: &VelvetDb, aliases: &[EntityAlias]) -> Vec<i64> {
    let mut out = Vec::new();
    for a in aliases {
        out.push(db.upsert_alias(a).await.unwrap());
    }
    out
}

#[tokio::test]
async fn alias_state_precedence_user_stickiness_and_ambiguity() {
    let (db, path) = open("precedence").await;
    let a = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "Inception", None).await;
    let b = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Inception (dupe)",
        None,
    )
    .await;
    let c = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Inception (other)",
        None,
    )
    .await;
    let alias = |work, state, confidence: f64, provenance: &str| {
        let mut x = EntityAlias::new("imdb", "movie", "tt1375666", work);
        x.state = state;
        x.confidence = confidence;
        x.provenance = provenance.into();
        x
    };
    let mut upper = alias(a, AliasState::Contested, 1.0, "fribb");
    upper.external_id = " TT1375666 ".into();
    db.upsert_alias(&upper).await.unwrap();
    assert_eq!(
        db.resolve_work_id("imdb", "movie", "tt1375666", None)
            .await
            .unwrap(),
        Some(a),
        "contested is a last resort"
    );
    db.upsert_alias(&alias(b, AliasState::Proposed, 0.4, "arm"))
        .await
        .unwrap();
    assert_eq!(
        db.resolve_work_id("imdb", "movie", "tt1375666", None)
            .await
            .unwrap(),
        Some(b),
        "proposed beats contested"
    );
    db.upsert_alias(&alias(c, AliasState::Confirmed, 0.2, "seed"))
        .await
        .unwrap();
    assert_eq!(
        db.resolve_work_id("imdb", "movie", "TT1375666", None)
            .await
            .unwrap(),
        Some(c),
        "confirmed beats proposed"
    );
    // Equal support for two different works is ambiguous.
    db.upsert_alias(&alias(b, AliasState::Confirmed, 0.2, "seed"))
        .await
        .unwrap();
    assert!(matches!(
        db.resolve_work("imdb", "movie", "tt1375666", None)
            .await
            .unwrap(),
        Resolution::Ambiguous(_)
    ));
    // Higher confidence settles it.
    db.upsert_alias(&alias(b, AliasState::Confirmed, 0.9, "seed"))
        .await
        .unwrap();
    assert_eq!(
        db.resolve_work_id("imdb", "movie", "tt1375666", None)
            .await
            .unwrap(),
        Some(b)
    );
    // A user decision wins over automated ones at the same state …
    db.upsert_alias(&alias(c, AliasState::Confirmed, 0.5, "user"))
        .await
        .unwrap();
    assert_eq!(
        db.resolve_work_id("imdb", "movie", "tt1375666", None)
            .await
            .unwrap(),
        Some(c)
    );
    // … and is sticky: an automated re-import cannot overwrite it.
    let id = db
        .upsert_alias(&alias(c, AliasState::Contested, 1.0, "arm"))
        .await
        .unwrap();
    let stored = db
        .get_aliases_for_work(c)
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.alias_id == id)
        .unwrap();
    assert_eq!(
        (stored.state, stored.provenance.as_str()),
        (AliasState::Confirmed, "user")
    );
    assert_eq!(
        db.resolve_work_id("imdb", "movie", "tt0000000", None)
            .await
            .unwrap(),
        None
    );
    cleanup(&path);
}

#[tokio::test]
async fn resolve_legacy_media_id_handles_every_spelling() {
    let (db, path) = open("legacy-ids").await;
    db.upsert_watch_progress(&film("movie:27205", 40.0, 1))
        .await
        .unwrap();
    db.upsert_watch_progress(&ep("series:95479", MediaKind::Series, 1, 1, 50.0, 2))
        .await
        .unwrap();
    db.upsert_watch_progress(&film("tt0468569", 30.0, 3))
        .await
        .unwrap();
    let movie = legacy_work(&db, "movie:27205").await;
    let show = legacy_work(&db, "series:95479").await;
    for spelling in ["anime:95479", "tv:95479", " series:95479 "] {
        assert_eq!(
            db.resolve_legacy_media_id(spelling).await.unwrap(),
            Some(show),
            "{spelling}"
        );
    }
    assert_eq!(
        db.resolve_legacy_media_id("tt0468569").await.unwrap(),
        Some(legacy_work(&db, "tt0468569").await)
    );
    // Seed aliases make TMDb / IMDb ids resolve to the same works.
    assert_eq!(
        db.resolve_work_id("tmdb", "movie", "27205", None)
            .await
            .unwrap(),
        Some(movie)
    );
    assert_eq!(
        db.resolve_work_id("tmdb", "tv", "95479", None)
            .await
            .unwrap(),
        Some(show)
    );
    assert_eq!(
        db.resolve_work_id("imdb", "movie", "tt0468569", None)
            .await
            .unwrap(),
        Some(legacy_work(&db, "tt0468569").await)
    );
    // Bare numbers: unique TMDb kind resolves; a movie+show collision is ambiguous.
    assert_eq!(
        db.resolve_legacy_media_id("27205").await.unwrap(),
        Some(movie)
    );
    db.upsert_watch_progress(&ep("series:27205", MediaKind::Series, 1, 1, 50.0, 4))
        .await
        .unwrap();
    assert_eq!(db.resolve_legacy_media_id("27205").await.unwrap(), None);
    // Unknowns.
    for unknown in ["", "movie:999", "series:abc", "anilist:1"] {
        assert_eq!(
            db.resolve_legacy_media_id(unknown).await.unwrap(),
            None,
            "{unknown:?}"
        );
    }
    // A native work aliased to TMDb resolves from a never-played legacy id.
    let native = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "Native", None).await;
    db.upsert_alias(&EntityAlias::new("tmdb", "movie", "603", native))
        .await
        .unwrap();
    assert_eq!(
        db.resolve_legacy_media_id("movie:603").await.unwrap(),
        Some(native)
    );
    // First play of that title adopts the native work instead of duplicating it.
    db.upsert_watch_progress(&film("movie:603", 20.0, 5))
        .await
        .unwrap();
    assert_eq!(legacy_work(&db, "movie:603").await, native);
    // Two spellings of one IMDb title never share a work (one key's
    // projection must never clobber another's): the second gets its own.
    db.upsert_watch_progress_batch(&[film("movie:tt0111161", 10.0, 6), film("tt0111161", 20.0, 7)])
        .await
        .unwrap();
    let (a, b) = (
        legacy_work(&db, "movie:tt0111161").await,
        legacy_work(&db, "tt0111161").await,
    );
    assert_ne!(a, b);
    assert_eq!(projection(&db, a).await.len(), 1);
    assert_eq!(projection(&db, b).await.len(), 1);
    {
        let conn = db.conn.lock().await;
        let err = conn
            .execute(
                "INSERT INTO entity_aliases (namespace, entity_kind, external_id, work_id, updated_at) \
                 VALUES ('legacy', 'work', 'movie:other', ?1, 'x')",
                (a,),
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("UNIQUE"),
            "one legacy key per work: {err}"
        );
    }
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Titles & search
// ---------------------------------------------------------------------------

#[tokio::test]
async fn multilingual_titles_fold_and_recall_locally() {
    let (db, path) = open("titles").await;
    let aot = new_work(
        &db,
        EntityKind::Series,
        WorkDomain::Anime,
        "Attack on Titan",
        None,
    )
    .await;
    let frieren = new_work(
        &db,
        EntityKind::Series,
        WorkDomain::Anime,
        "Frieren: Beyond Journey's End",
        None,
    )
    .await;
    let rezero = new_work(
        &db,
        EntityKind::Series,
        WorkDomain::Anime,
        "Re:ZERO -Starting Life in Another World-",
        None,
    )
    .await;
    let apothecary = new_work(
        &db,
        EntityKind::Series,
        WorkDomain::Anime,
        "The Apothecary Diaries",
        None,
    )
    .await;
    let dune = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Dune: Part Two",
        None,
    )
    .await;
    let title = |kind, lang: &str, t: &str| WorkTitle {
        work_id: 0,
        title_kind: kind,
        lang: Some(lang.into()),
        title: t.into(),
        norm_title: String::new(),
    };
    assert_eq!(
        db.upsert_work_titles(
            aot,
            &[
                title(TitleKind::Romaji, "ja", "Shingeki no Kyōjin"),
                title(TitleKind::Native, "ja", "進撃の巨人")
            ]
        )
        .await
        .unwrap(),
        2
    );
    // Idempotent.
    assert_eq!(
        db.upsert_work_titles(aot, &[title(TitleKind::Romaji, "ja", "Shingeki no Kyōjin")])
            .await
            .unwrap(),
        0
    );
    db.upsert_work_titles(
        frieren,
        &[
            title(TitleKind::Romaji, "ja", "Sōsō no Furīren"),
            title(TitleKind::Native, "ja", "葬送のフリーレン"),
        ],
    )
    .await
    .unwrap();
    db.upsert_work_titles(rezero, &[title(TitleKind::Synonym, "en", "ＲＥ：ＺＥＲＯ")])
        .await
        .unwrap();
    let stored = db.work_titles(aot).await.unwrap();
    assert!(
        stored.iter().any(|t| t.norm_title == "shingeki no kyojin"),
        "{stored:?}"
    );

    let top = |q: &'static str| {
        let db = db.clone();
        async move { db.search_works(q, None, 5).await.unwrap() }
    };
    let first = |hits: &[WorkSearchHit]| hits.first().map(|h| h.work.work_id);
    assert_eq!(first(&top("kyojin").await), Some(aot), "macron folding");
    assert_eq!(
        first(&top("SHINGEKI KYO").await),
        Some(aot),
        "multi-word prefix AND"
    );
    assert_eq!(first(&top("巨人").await), Some(aot), "CJK substring");
    assert_eq!(
        first(&top("フリーレン").await),
        Some(frieren),
        "katakana substring"
    );
    assert_eq!(first(&top("furiren").await), Some(frieren));
    assert_eq!(
        first(&top("journeys end").await),
        Some(frieren),
        "apostrophes dropped"
    );
    assert_eq!(first(&top("rezero").await), Some(rezero), "compact form");
    assert_eq!(first(&top("re zero").await), Some(rezero));
    assert_eq!(
        first(&top("apothecary").await),
        Some(apothecary),
        "leading article ignored"
    );
    let exact = top("Dune: Part Two").await;
    assert_eq!(
        (first(&exact), exact[0].tier),
        (Some(dune), MatchTier::Exact)
    );
    assert_eq!(top("dune pa").await[0].tier, MatchTier::Prefix);
    assert!(top("titan xyz").await.is_empty(), "AND semantics");
    assert!(top("   ").await.is_empty());
    assert!(
        db.search_works("attack", Some(WorkDomain::Movie), 5)
            .await
            .unwrap()
            .is_empty(),
        "domain filter"
    );
    let hit = &top("進撃").await[0];
    assert_eq!(
        (hit.title_kind, hit.matched_title.as_str()),
        (Some(TitleKind::Native), "進撃の巨人")
    );
    assert_eq!(
        db.works_by_normalized_title("SHINGEKI no kyojin")
            .await
            .unwrap(),
        vec![aot]
    );
    // Renames re-index tokens; removed titles stop matching.
    assert!(
        db.remove_work_title(aot, TitleKind::Native, "進撃の巨人")
            .await
            .unwrap()
    );
    assert!(top("巨人").await.is_empty());
    let mut renamed = db.get_work(dune).await.unwrap().unwrap();
    renamed.canonical_title = "Dune: Messiah".into();
    assert!(db.update_work(&renamed).await.unwrap());
    assert_eq!(first(&top("messiah").await), Some(dune));
    assert!(top("dune part two").await.is_empty());
    cleanup(&path);
}

#[tokio::test]
async fn title_search_recalls_a_large_library_in_under_5ms() {
    let (db, path) = open("search-perf").await;
    let n: i64 = if cfg!(debug_assertions) { 1_000 } else { 5_000 };
    let words = [
        "attack", "titan", "demon", "slayer", "frieren", "journey", "spy", "family", "jujutsu",
        "kaisen", "chainsaw", "man", "dungeon", "meshi", "blue", "lock", "solo", "leveling",
        "oshi", "ko",
    ];
    let natives = [
        "進撃", "鬼滅", "葬送", "呪術", "推し", "迷宮", "青い", "怪獣",
    ];
    {
        let conn = db.conn.lock().await;
        conn.execute("BEGIN", ()).await.unwrap();
        for id in 1..=n {
            let pick = |k: i64| words[((id * 7 + k * 13) % words.len() as i64) as usize];
            let canonical = format!("{} {} {}", pick(0), pick(1), id);
            conn.execute(
                "INSERT INTO works (work_id, entity_kind, domain, canonical_title, sort_title, updated_at) \
                 VALUES (?1, 'series', 'anime', ?2, ?3, 'now')",
                (id, canonical.clone(), sort_title_for(&canonical)),
            )
            .await
            .unwrap();
            let titles = [
                ("romaji", format!("{} no {} {}", pick(2), pick(3), id)),
                (
                    "native",
                    format!(
                        "{}の{}{}",
                        natives[(id % 8) as usize],
                        natives[((id / 8) % 8) as usize],
                        id
                    ),
                ),
                ("synonym", format!("{}{}", pick(4), id)),
            ];
            for (kind, t) in titles {
                conn.execute(
                    "INSERT INTO work_titles (work_id, title_kind, title, norm_title) VALUES (?1, ?2, ?3, ?4)",
                    (id, kind, t.clone(), normalize_title(&t)),
                )
                .await
                .unwrap();
            }
            reindex_tokens(&conn, id).await.unwrap();
        }
        conn.execute("COMMIT", ()).await.unwrap();
    }
    let pick = |id: i64, k: i64| words[((id * 7 + k * 13) % words.len() as i64) as usize];
    let canonical_q = format!("{} {}", pick(42, 0), pick(42, 1));
    let romaji_q = format!("{} no {}", pick(77, 2), pick(77, 3));
    let exact_q = format!("{}{}", pick(n - 1, 4), n - 1);
    let numbered_q = format!("{} {} {}", pick(n / 2, 0), pick(n / 2, 1), n / 2);
    let queries = [
        canonical_q.as_str(),
        romaji_q.as_str(),
        exact_q.as_str(),
        numbered_q.as_str(),
        "進撃の",
        "葬送",
        "chainsaw",
        "blu",
        "kai",
    ];
    for q in queries {
        let hits = db.search_works(q, None, 20).await.unwrap();
        assert!(!hits.is_empty(), "{q} found nothing");
    }
    let exact = db.search_works(&exact_q, None, 5).await.unwrap();
    assert_eq!(
        (exact[0].work.work_id, exact[0].tier),
        (n - 1, MatchTier::Exact)
    );
    assert_eq!(
        db.search_works(&numbered_q, None, 5).await.unwrap()[0]
            .work
            .work_id,
        n / 2
    );
    let mut samples = Vec::new();
    for _ in 0..3 {
        for q in queries {
            let start = Instant::now();
            let hits = db.search_works(q, None, 20).await.unwrap();
            let took = start.elapsed();
            samples.push(took);
            if std::env::var_os("F1_SEARCH_DEBUG").is_some() {
                println!("  {q:?}: {took:?}");
            }
            assert!(hits.len() <= 20);
        }
    }
    samples.sort();
    let p50 = samples[samples.len() / 2];
    let p95 = samples[samples.len() * 95 / 100];
    println!(
        "title search over {n} works x 4 titles: p50={p50:?} p95={p95:?} max={:?}",
        samples.last().unwrap()
    );
    if std::env::var_os("VELVET_PERF_GATES").is_some() {
        assert!(
            p95.as_micros() < 5_000,
            "title search p95 {p95:?} (p50 {p50:?})"
        );
    }
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Tags
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tags_are_weighted_and_spoiler_aware() {
    let (db, path) = open("tags").await;
    let a = new_work(&db, EntityKind::Series, WorkDomain::Anime, "A", None).await;
    let b = new_work(&db, EntityKind::Series, WorkDomain::Anime, "B", None).await;
    let tag = |slug: &str, rank, spoiler| WorkTag {
        work_id: 0,
        tag_slug: slug.into(),
        tag_name: slug.to_uppercase(),
        category: Some("theme".into()),
        rank,
        is_spoiler: spoiler,
    };
    assert_eq!(
        db.upsert_work_tags(a, &[tag("mecha", 90, false), tag("time-skip", 80, true)])
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        db.upsert_work_tags(a, &[tag("mecha", 90, false)])
            .await
            .unwrap(),
        0,
        "idempotent"
    );
    db.upsert_work_tags(b, &[tag("mecha", 60, false), tag("time-skip", 95, true)])
        .await
        .unwrap();
    let safe: Vec<String> = db
        .work_tags(a, false)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.tag_slug)
        .collect();
    assert_eq!(safe, ["mecha"]);
    let all: Vec<String> = db
        .work_tags(a, true)
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.tag_slug)
        .collect();
    assert_eq!(all, ["mecha", "time-skip"]);
    assert_eq!(
        db.works_with_tag("mecha", 50, false, 10).await.unwrap(),
        vec![(a, 90), (b, 60)]
    );
    assert_eq!(
        db.works_with_tag("mecha", 70, false, 10).await.unwrap(),
        vec![(a, 90)]
    );
    assert!(
        db.works_with_tag("time-skip", 0, false, 10)
            .await
            .unwrap()
            .is_empty(),
        "spoilers hidden"
    );
    assert_eq!(
        db.works_with_tag("time-skip", 0, true, 10).await.unwrap(),
        vec![(b, 95), (a, 80)]
    );
    assert!(
        db.upsert_work_tags(a, &[tag("Bad Slug", 50, false)])
            .await
            .is_err()
    );
    assert!(
        db.upsert_work_tags(a, &[tag("x", 101, false)])
            .await
            .is_err()
    );
    assert!(db.remove_work_tag(a, "mecha").await.unwrap());
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Graph
// ---------------------------------------------------------------------------

#[test]
fn spine_order_condenses_cycles_without_reordering_their_successors() {
    // A <-> B -> C with C's priority best: C must still follow the cycle.
    let nodes = [(1, (5, 2000, 1)), (2, (6, 2001, 2)), (3, (0, 1990, 3))];
    let (order, broken) = order_spine(&nodes, &[(1, 2), (2, 1), (2, 3)]);
    assert_eq!(order, [1, 2, 3]);
    assert!(broken);
    // Acyclic: ordinals decide among independent nodes, chain edges win.
    let nodes = [(10, (2, 0, 10)), (11, (1, 0, 11)), (12, (3, 0, 12))];
    assert_eq!(order_spine(&nodes, &[]).0, [11, 10, 12]);
    assert_eq!(order_spine(&nodes, &[(12, 11)]).0, [10, 12, 11]);
    let (order, broken) = order_spine(&[(7, (0, 0, 7))], &[(7, 7)]);
    assert_eq!((order, broken), (vec![7], true));
    assert_eq!(order_spine(&[], &[]).0, Vec::<i64>::new());
}

#[tokio::test]
async fn franchise_spine_is_cycle_safe_across_cour_film_cour() {
    let (db, path) = open("spine").await;
    let f = new_work(
        &db,
        EntityKind::Franchise,
        WorkDomain::Anime,
        "Demon Slayer",
        None,
    )
    .await;
    let cour1 = new_work(
        &db,
        EntityKind::Cour,
        WorkDomain::Anime,
        "Tanjiro Kamado, Unwavering Resolve Arc",
        Some(26),
    )
    .await;
    let film_w = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Anime,
        "Mugen Train",
        None,
    )
    .await;
    let cour2 = new_work(
        &db,
        EntityKind::Cour,
        WorkDomain::Anime,
        "Entertainment District Arc",
        Some(11),
    )
    .await;
    let cour3 = new_work(
        &db,
        EntityKind::Cour,
        WorkDomain::Anime,
        "Swordsmith Village Arc",
        Some(11),
    )
    .await;
    let ova = new_work(
        &db,
        EntityKind::Ova,
        WorkDomain::Anime,
        "Side Story OVA",
        None,
    )
    .await;
    for (w, ordinal) in [(cour1, 1), (film_w, 2), (cour2, 3)] {
        db.upsert_edge(
            &EntityEdge::between_works(w, EdgeKind::PartOfFranchise, f).with_ordinal(ordinal),
        )
        .await
        .unwrap();
    }
    db.upsert_edge(&EntityEdge::between_works(
        film_w,
        EdgeKind::SequelTo,
        cour1,
    ))
    .await
    .unwrap();
    db.upsert_edge(&EntityEdge::between_works(
        cour2,
        EdgeKind::SequelTo,
        film_w,
    ))
    .await
    .unwrap();
    // Untagged continuation reached through the chain, expressed as a prequel.
    db.upsert_edge(&EntityEdge::between_works(
        cour2,
        EdgeKind::PrequelTo,
        cour3,
    ))
    .await
    .unwrap();
    // Bad data: a cycle back to the start.
    db.upsert_edge(&EntityEdge::between_works(cour1, EdgeKind::SequelTo, cour3))
        .await
        .unwrap();
    // Side stories are relations, not spine entries.
    db.upsert_edge(&EntityEdge::between_works(
        ova,
        EdgeKind::SideStoryOf,
        cour1,
    ))
    .await
    .unwrap();

    for from in [f, cour2, film_w] {
        let spine = db.franchise_spine(from).await.unwrap();
        let ids: Vec<i64> = spine.entries.iter().map(|e| e.work.work_id).collect();
        assert_eq!(ids, [cour1, film_w, cour2, cour3], "from {from}");
        assert!(spine.cycle_broken);
        assert!(!spine.truncated);
        assert_eq!(spine.franchise.as_ref().map(|w| w.work_id), Some(f));
        assert_eq!(spine.entries[1].ordinal, Some(2));
        assert_eq!(spine.entries[3].ordinal, None);
    }
    // Lone work: a spine of itself.
    let lone = db.franchise_spine(ova).await.unwrap();
    assert_eq!(
        lone.entries
            .iter()
            .map(|e| e.work.work_id)
            .collect::<Vec<_>>(),
        [ova]
    );
    assert!(lone.franchise.is_none() && !lone.cycle_broken);
    assert_eq!(
        db.franchise_spine(987_654).await.unwrap(),
        FranchiseSpine::default()
    );

    let relations = db.work_relations(cour1).await.unwrap();
    let kinds: Vec<EdgeKind> = relations.iter().map(|e| e.edge_kind).collect();
    assert!(
        kinds.contains(&EdgeKind::SideStoryOf) && kinds.contains(&EdgeKind::SequelTo),
        "{kinds:?}"
    );
    cleanup(&path);
}

#[tokio::test]
async fn credits_and_edge_validation() {
    let (db, path) = open("credits").await;
    let w = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Spirited Away",
        None,
    )
    .await;
    let other = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "Other", None).await;
    let person = |id: &str| (EdgeNodeKind::Person, id.to_string());
    let credit = |kind, (nk, id): (EdgeNodeKind, String), ordinal| {
        EntityEdge::new(EdgeNodeKind::Work, w.to_string(), kind, nk, id).with_ordinal(ordinal)
    };
    db.upsert_edge(&credit(EdgeKind::DirectedBy, person("tmdb:608"), 0))
        .await
        .unwrap();
    db.upsert_edge(&credit(EdgeKind::ScoredBy, person("tmdb:1259"), 0))
        .await
        .unwrap();
    db.upsert_edge(&credit(
        EdgeKind::ProducedBy,
        (EdgeNodeKind::Studio, "ghibli".into()),
        0,
    ))
    .await
    .unwrap();
    db.upsert_edge(
        &EntityEdge::new(
            EdgeNodeKind::Person,
            "tmdb:19587",
            EdgeKind::ActedIn,
            EdgeNodeKind::Work,
            w.to_string(),
        )
        .with_ordinal(1),
    )
    .await
    .unwrap();
    db.upsert_edge(
        &EntityEdge::new(
            EdgeNodeKind::Person,
            "tmdb:19588",
            EdgeKind::ActedIn,
            EdgeNodeKind::Work,
            format!(" {w} "),
        )
        .with_ordinal(0),
    )
    .await
    .unwrap();
    let credits = db.work_credits(w).await.unwrap();
    let summary: Vec<(EdgeKind, String)> = credits
        .iter()
        .map(|e| {
            (
                e.edge_kind,
                if e.edge_kind == EdgeKind::ActedIn {
                    e.src_id.clone()
                } else {
                    e.dst_id.clone()
                },
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (EdgeKind::DirectedBy, "tmdb:608".into()),
            (EdgeKind::ActedIn, "tmdb:19588".into()),
            (EdgeKind::ActedIn, "tmdb:19587".into()),
            (EdgeKind::ScoredBy, "tmdb:1259".into()),
            (EdgeKind::ProducedBy, "ghibli".into()),
        ]
    );
    // Upsert is idempotent and updates ordinal.
    db.upsert_edge(&credit(EdgeKind::DirectedBy, person("tmdb:608"), 3))
        .await
        .unwrap();
    assert_eq!(
        db.edges_from(EdgeNodeKind::Work, &w.to_string(), &[EdgeKind::DirectedBy])
            .await
            .unwrap()[0]
            .ordinal,
        Some(3)
    );
    // Validation.
    assert!(
        db.upsert_edge(&EntityEdge::new(
            EdgeNodeKind::Person,
            "p",
            EdgeKind::DirectedBy,
            EdgeNodeKind::Work,
            w.to_string()
        ))
        .await
        .is_err()
    );
    assert!(
        db.upsert_edge(&EntityEdge::between_works(w, EdgeKind::SequelTo, w))
            .await
            .is_err(),
        "self relation"
    );
    assert!(
        db.upsert_edge(&EntityEdge::between_works(w, EdgeKind::SequelTo, 999_999))
            .await
            .is_err(),
        "missing work"
    );
    assert!(
        db.upsert_edge(&EntityEdge::between_works(
            w,
            EdgeKind::PartOfFranchise,
            other
        ))
        .await
        .is_err(),
        "non-franchise target"
    );
    assert!(
        db.upsert_edge(&EntityEdge::new(
            EdgeNodeKind::Work,
            "x",
            EdgeKind::SequelTo,
            EdgeNodeKind::Work,
            "1"
        ))
        .await
        .is_err()
    );
    assert!(
        db.remove_edge(&credit(EdgeKind::DirectedBy, person("tmdb:608"), 0))
            .await
            .unwrap()
    );
    assert!(
        db.edges_to(EdgeNodeKind::Person, "tmdb:608", &[])
            .await
            .unwrap()
            .is_empty()
    );
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Receipts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn merged_receipts_cover_units_and_next_unit_walks_cour_film_cour() {
    let (db, path) = open("next-unit").await;
    let f = new_work(
        &db,
        EntityKind::Franchise,
        WorkDomain::Anime,
        "Franchise",
        None,
    )
    .await;
    let cour1 = new_work(&db, EntityKind::Cour, WorkDomain::Anime, "Cour 1", Some(4)).await;
    let canon_film = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Anime,
        "Canon Film",
        None,
    )
    .await;
    let cour2 = new_work(&db, EntityKind::Cour, WorkDomain::Anime, "Cour 2", Some(3)).await;
    for (w, o) in [(cour1, 1), (canon_film, 2), (cour2, 3)] {
        db.upsert_edge(&EntityEdge::between_works(w, EdgeKind::PartOfFranchise, f).with_ordinal(o))
            .await
            .unwrap();
    }
    db.upsert_edge(&EntityEdge::between_works(
        canon_film,
        EdgeKind::SequelTo,
        cour1,
    ))
    .await
    .unwrap();
    db.upsert_edge(&EntityEdge::between_works(
        cour2,
        EdgeKind::SequelTo,
        canon_film,
    ))
    .await
    .unwrap();
    db.upsert_edge(&EntityEdge::between_works(cour1, EdgeKind::SequelTo, cour2))
        .await
        .unwrap(); // bad data: a cycle
    let next = |policy| {
        let db = db.clone();
        async move {
            db.next_unwatched_unit(HOUSEHOLD_VIEWER, f, policy)
                .await
                .unwrap()
        }
    };
    let at_unit =
        |n: Option<NextUnit>| n.map(|n| (n.work.work_id, n.unit_kind, n.unit, n.resume.is_some()));
    assert_eq!(
        at_unit(next(NextUnitPolicy::Frontier).await),
        Some((cour1, UnitKind::Episode, Some(1), false))
    );

    // A merged double episode 1..=2 satisfies both.
    assert_eq!(
        db.upsert_watch_receipt(&receipt(cour1, UnitKind::Episode, Some((1, 2)), 100.0, 1))
            .await
            .unwrap(),
        1
    );
    assert!(
        db.unit_watched(HOUSEHOLD_VIEWER, cour1, UnitKind::Episode, None, 1)
            .await
            .unwrap()
    );
    assert!(
        db.unit_watched(HOUSEHOLD_VIEWER, cour1, UnitKind::Episode, None, 2)
            .await
            .unwrap()
    );
    assert!(
        !db.unit_watched(HOUSEHOLD_VIEWER, cour1, UnitKind::Episode, None, 3)
            .await
            .unwrap()
    );
    assert!(
        !db.unit_watched(HOUSEHOLD_VIEWER, cour1, UnitKind::Recap, None, 1)
            .await
            .unwrap()
    );
    assert!(
        !db.unit_watched("guest", cour1, UnitKind::Episode, None, 1)
            .await
            .unwrap(),
        "audience-aware"
    );
    assert_eq!(
        at_unit(next(NextUnitPolicy::Frontier).await),
        Some((cour1, UnitKind::Episode, Some(3), false))
    );
    // A recap of episode 3 never satisfies it.
    db.upsert_watch_receipt(&receipt(cour1, UnitKind::Recap, Some((3, 3)), 100.0, 2))
        .await
        .unwrap();
    assert!(
        !db.unit_watched(HOUSEHOLD_VIEWER, cour1, UnitKind::Episode, None, 3)
            .await
            .unwrap()
    );
    // Partial episode 3 resumes; anime watched at 88%.
    db.upsert_watch_receipt(&receipt(cour1, UnitKind::Episode, Some((3, 3)), 40.0, 3))
        .await
        .unwrap();
    let n = next(NextUnitPolicy::Frontier).await.unwrap();
    assert_eq!(
        (n.unit, n.resume.as_ref().map(|r| r.percent)),
        (Some(3), Some(40.0))
    );
    db.upsert_watch_receipt(&receipt(cour1, UnitKind::Episode, Some((3, 3)), 88.5, 4))
        .await
        .unwrap();
    // Skip episode 4, watch the canon film: frontier policy moves on, first-incomplete returns.
    let mut movie_receipt = receipt(canon_film, UnitKind::Film, None, 95.0, 5);
    movie_receipt.cut = WatchCut::Theatrical;
    db.upsert_watch_receipt(&movie_receipt).await.unwrap();
    assert_eq!(
        at_unit(next(NextUnitPolicy::Frontier).await),
        Some((cour2, UnitKind::Episode, Some(1), false))
    );
    assert_eq!(
        at_unit(next(NextUnitPolicy::FirstIncomplete).await),
        Some((cour1, UnitKind::Episode, Some(4), false))
    );
    // Merged partial in cour 2 reports its whole range.
    db.upsert_watch_receipt(&receipt(cour2, UnitKind::Episode, Some((1, 2)), 30.0, 6))
        .await
        .unwrap();
    let n = next(NextUnitPolicy::Frontier).await.unwrap();
    let resume = n.resume.unwrap();
    assert_eq!(
        (n.work.work_id, n.unit, resume.unit_start, resume.unit_end),
        (cour2, Some(1), Some(1), Some(2))
    );
    // Older writes never regress a receipt.
    assert_eq!(
        db.upsert_watch_receipt(&receipt(cour2, UnitKind::Episode, Some((1, 2)), 10.0, 0))
            .await
            .unwrap(),
        0
    );
    for (units, minute) in [((1, 2), 7), ((3, 3), 8)] {
        db.upsert_watch_receipt(&receipt(
            cour2,
            UnitKind::Episode,
            Some(units),
            100.0,
            minute,
        ))
        .await
        .unwrap();
    }
    assert_eq!(next(NextUnitPolicy::Frontier).await, None, "caught up");
    let recent = db.recent_watch_receipts(HOUSEHOLD_VIEWER, 2).await.unwrap();
    assert_eq!(
        recent.iter().map(|r| r.last_played).collect::<Vec<_>>(),
        [at(8), at(7)]
    );
    // Validation.
    assert!(
        db.upsert_watch_receipt(&receipt(cour1, UnitKind::Episode, Some((3, 1)), 1.0, 9))
            .await
            .is_err()
    );
    assert!(
        db.upsert_watch_receipt(&receipt(cour1, UnitKind::Film, Some((1, 1)), 1.0, 9))
            .await
            .is_err()
    );
    assert!(
        db.upsert_watch_receipt(&receipt(cour1, UnitKind::Episode, None, 1.0, 9))
            .await
            .is_err()
    );
    assert!(
        db.upsert_watch_receipt(&receipt(cour1, UnitKind::Episode, Some((1, 1)), 120.0, 9))
            .await
            .is_err()
    );
    assert!(
        db.upsert_watch_receipt(&receipt(424_242, UnitKind::Film, None, 1.0, 9))
            .await
            .is_err()
    );
    cleanup(&path);
}

#[test]
fn seasonal_series_next_unit_is_speculative_and_frontier_based() {
    let mut series = WorkRecord::new(EntityKind::Series, WorkDomain::Tv, "Show");
    series.work_id = 1;
    let r = |season, unit, percent: f32, watched, minute| WatchReceipt {
        season: Some(season),
        watched,
        percent,
        ..receipt(1, UnitKind::Episode, Some((unit, unit)), percent, minute)
    };
    let mut receipts = HashMap::new();
    assert_eq!(
        pick_next_unit(
            std::slice::from_ref(&series),
            &receipts,
            NextUnitPolicy::Frontier
        )
        .map(|n| (n.season, n.unit, n.speculative)),
        Some((Some(1), Some(1), true))
    );
    receipts.insert(
        1,
        vec![
            r(2, 3, 100.0, true, 5),
            r(1, 9, 40.0, false, 1),
            r(2, 1, 100.0, true, 3),
        ],
    );
    let n = pick_next_unit(
        std::slice::from_ref(&series),
        &receipts,
        NextUnitPolicy::Frontier,
    )
    .unwrap();
    assert_eq!((n.season, n.unit, n.speculative), (Some(2), Some(4), true));
    let n = pick_next_unit(
        std::slice::from_ref(&series),
        &receipts,
        NextUnitPolicy::FirstIncomplete,
    )
    .unwrap();
    // The first gap: S1E1..E8 were never played (speculative: no receipt).
    assert_eq!(
        (n.season, n.unit, n.resume.is_some(), n.speculative),
        (Some(1), Some(1), false, true)
    );
    // Once S1E1..=E8 are watched, the partial S1E9 is the first gap and resumes.
    let mut filled = receipts[&1].clone();
    filled.push(WatchReceipt {
        unit_start: Some(1),
        unit_end: Some(8),
        ..r(1, 1, 100.0, true, 4)
    });
    let filled = HashMap::from([(1, filled)]);
    let n = pick_next_unit(
        std::slice::from_ref(&series),
        &filled,
        NextUnitPolicy::FirstIncomplete,
    )
    .unwrap();
    assert_eq!(
        (n.season, n.unit, n.resume.map(|r| r.percent), n.speculative),
        (Some(1), Some(9), Some(40.0), false)
    );
}

#[tokio::test]
async fn domain_thresholds_are_88_for_anime_and_90_otherwise_and_promotion_flips_borderline_rows() {
    let (db, path) = open("thresholds").await;
    db.upsert_watch_progress(&ep("series:7", MediaKind::Series, 1, 1, 89.0, 1))
        .await
        .unwrap();
    db.upsert_watch_progress(&ep("anime:8", MediaKind::Anime, 1, 1, 88.0, 2))
        .await
        .unwrap();
    db.upsert_watch_progress(&film("movie:9", 89.9, 3))
        .await
        .unwrap();
    let watched = |media_id: &'static str| {
        let db = db.clone();
        async move {
            let w = legacy_work(&db, media_id).await;
            db.watch_receipts_for_work(HOUSEHOLD_VIEWER, w)
                .await
                .unwrap()[0]
                .watched
        }
    };
    assert!(!watched("series:7").await, "tv needs 90%");
    assert!(watched("anime:8").await, "anime needs 88%");
    assert!(!watched("movie:9").await, "movies need 90%");
    let w7 = legacy_work(&db, "series:7").await;
    assert_eq!(
        db.get_work(w7).await.unwrap().unwrap().domain,
        WorkDomain::Tv
    );
    // Catalog metadata reveals anime: the work is promoted atomically …
    db.upsert_catalog_item(&catalog_item("series:7", MediaKind::Series, &["Anime"]))
        .await
        .unwrap();
    assert_eq!(
        db.get_work(w7).await.unwrap().unwrap().domain,
        WorkDomain::Anime
    );
    assert!(
        watched("series:7").await,
        "borderline 89% row flips without a rewrite"
    );
    // … and the legacy exact read keeps its own (row-kind) semantics.
    assert!(
        !db.watch_progress("series:7", Some(1), Some(1))
            .await
            .unwrap()
            .unwrap()
            .watched
    );
    // Promotion via an anime spelling, and via the batch/rail catalog paths.
    db.upsert_watch_progress(&ep("series:10", MediaKind::Series, 1, 1, 50.0, 4))
        .await
        .unwrap();
    db.upsert_watch_progress(&ep("anime:10", MediaKind::Anime, 1, 2, 50.0, 5))
        .await
        .unwrap();
    assert_eq!(
        db.get_work(legacy_work(&db, "series:10").await)
            .await
            .unwrap()
            .unwrap()
            .domain,
        WorkDomain::Anime
    );
    db.upsert_watch_progress(&ep("series:11", MediaKind::Series, 1, 1, 50.0, 6))
        .await
        .unwrap();
    db.upsert_catalog_items(&[catalog_item("anime:11", MediaKind::Anime, &[])])
        .await
        .unwrap();
    assert_eq!(
        db.get_work(legacy_work(&db, "series:11").await)
            .await
            .unwrap()
            .unwrap()
            .domain,
        WorkDomain::Anime
    );
    // Never demoted, and movies are never touched.
    db.upsert_catalog_item(&catalog_item("series:11", MediaKind::Series, &["Drama"]))
        .await
        .unwrap();
    assert_eq!(
        db.get_work(legacy_work(&db, "series:11").await)
            .await
            .unwrap()
            .unwrap()
            .domain,
        WorkDomain::Anime
    );
    // Catalog evidence present at first play decides the domain immediately.
    db.upsert_catalog_item(&catalog_item(
        "series:12",
        MediaKind::Series,
        &["Animation", "Anime"],
    ))
    .await
    .unwrap();
    db.upsert_watch_progress(&ep("series:12", MediaKind::Series, 1, 1, 88.5, 7))
        .await
        .unwrap();
    assert!(watched("series:12").await);
    // Promotions survive a reopen (index reloaded from disk).
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert_eq!(
        read(&db.cache.works).get("show:7").map(|w| w.domain),
        Some(WorkDomain::Anime)
    );
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Legacy bridge
// ---------------------------------------------------------------------------

#[tokio::test]
async fn dual_write_keeps_the_projection_in_lockstep_with_legacy_history() {
    let (db, path) = open("lockstep").await;
    // Single upserts.
    db.upsert_watch_progress(&ep("series:42", MediaKind::Series, 1, 1, 100.0, 1))
        .await
        .unwrap();
    let w = legacy_work(&db, "series:42").await;
    assert_eq!(
        projection(&db, w).await,
        [(Some(1), Some(1), 100.0, true, at(1))]
    );
    // Alias spellings collapse onto one work: newest wins …
    db.upsert_watch_progress(&ep("anime:42", MediaKind::Anime, 1, 1, 30.0, 2))
        .await
        .unwrap();
    assert_eq!(
        projection(&db, w).await,
        [(Some(1), Some(1), 30.0, false, at(2))]
    );
    assert_eq!(
        db.get_work(w).await.unwrap().unwrap().domain,
        WorkDomain::Anime
    );
    // … and on a timestamp tie `series:` beats `anime:` beats `tv:` (episode-detail rule).
    db.upsert_watch_progress(&ep("tv:42", MediaKind::Series, 1, 2, 70.0, 3))
        .await
        .unwrap();
    db.upsert_watch_progress(&ep("series:42", MediaKind::Series, 1, 2, 60.0, 3))
        .await
        .unwrap();
    db.upsert_watch_progress(&ep("anime:42", MediaKind::Anime, 1, 2, 50.0, 3))
        .await
        .unwrap();
    assert_eq!(
        projection(&db, w).await[1],
        (Some(1), Some(2), 60.0, false, at(3))
    );
    // Stale writes change neither store.
    assert_eq!(
        db.upsert_watch_progress(&ep("series:42", MediaKind::Series, 1, 2, 99.0, 0))
            .await
            .unwrap(),
        0
    );
    assert_eq!(projection(&db, w).await[1].2, 60.0);
    // Season 0 → special; season-less episodes and whole-work rows keep exact coordinates.
    db.upsert_watch_progress(&ep("series:42", MediaKind::Series, 0, 3, 100.0, 4))
        .await
        .unwrap();
    let mut seasonless = ep("series:42", MediaKind::Series, 1, 7, 10.0, 5);
    seasonless.season = None;
    db.upsert_watch_progress(&seasonless).await.unwrap();
    let mut whole = ep("series:42", MediaKind::Series, 2, 1, 5.0, 6);
    whole.episode = None;
    whole.duration_secs = Some(0.0);
    db.upsert_watch_progress(&whole).await.unwrap();
    type Coords = (UnitKind, Option<u16>, Option<u32>, Option<f64>);
    let kinds: Vec<Coords> = db
        .watch_receipts_for_work(HOUSEHOLD_VIEWER, w)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.unit_kind, r.season, r.unit_start, r.duration_secs))
        .collect();
    assert!(
        kinds.contains(&(UnitKind::Special, Some(0), Some(3), Some(1440.0))),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&(UnitKind::Episode, None, Some(7), Some(1440.0))),
        "{kinds:?}"
    );
    assert!(
        kinds.contains(&(UnitKind::Film, Some(2), None, Some(0.0))),
        "Some(0.0) duration is lossless: {kinds:?}"
    );

    // Batch upserts project in the same transaction (new titles included).
    let batch: Vec<WatchProgress> = (1..=40u16)
        .map(|e| {
            ep(
                &format!("series:{}", 500 + e % 4),
                MediaKind::Series,
                1,
                e,
                100.0,
                10 + i64::from(e),
            )
        })
        .chain([film("movie:77", 40.0, 60), film("movie:77", 45.0, 61)])
        .collect();
    assert_eq!(db.upsert_watch_progress_batch(&batch).await.unwrap(), 41);
    for show in 500..504 {
        assert_eq!(
            projection(&db, legacy_work(&db, &format!("series:{show}")).await)
                .await
                .len(),
            10
        );
    }
    assert_eq!(
        projection(&db, legacy_work(&db, "movie:77").await).await,
        [(None, None, 45.0, false, at(61))]
    );

    // Native receipts (another viewer, another cut, a merged range) live beside the projection.
    let mut guest = receipt(w, UnitKind::Episode, Some((1, 1)), 20.0, 70);
    guest.season = Some(1);
    guest.viewer_id = "native-viewer".into();
    db.upsert_watch_receipt(&guest).await.unwrap();
    let mut bd = guest.clone();
    bd.viewer_id = HOUSEHOLD_VIEWER.into();
    bd.cut = WatchCut::Bd;
    db.upsert_watch_receipt(&bd).await.unwrap();
    let mut merged = bd.clone();
    merged.cut = WatchCut::Default;
    merged.unit_end = Some(2);
    db.upsert_watch_receipt(&merged).await.unwrap();
    let progress_rows_before = scalar(
        &db,
        "SELECT COUNT(*) FROM watch_progress WHERE media_id LIKE '%:42'",
    )
    .await;

    // Removal clears the projection with the legacy rows, leaves native receipts, and Undo restores it.
    let removed = db.remove_history("anime:42").await.unwrap();
    assert_eq!(removed.removed_rows as i64, progress_rows_before);
    assert!(projection(&db, w).await.is_empty());
    assert_eq!(
        db.watch_receipts_for_work("native-viewer", w)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        db.watch_receipts_for_work(HOUSEHOLD_VIEWER, w)
            .await
            .unwrap()
            .len(),
        2,
        "bd + merged survive"
    );
    // A stale heartbeat cannot resurrect it in either store.
    assert_eq!(
        db.upsert_watch_progress(&ep("series:42", MediaKind::Series, 1, 1, 100.0, 1))
            .await
            .unwrap(),
        0
    );
    assert!(projection(&db, w).await.is_empty());
    db.restore_history(&removed.removal_id)
        .await
        .unwrap()
        .unwrap();
    let restored = projection(&db, w).await;
    assert_eq!(restored.len(), 5, "{restored:?}");
    assert_eq!(
        restored
            .iter()
            .find(|r| r.0 == Some(1) && r.1 == Some(2))
            .unwrap()
            .2,
        60.0,
        "tie rule after Undo"
    );
    // Removing a title that has only native receipts keeps the TV's Undo contract (0 rows, no token).
    let native_only = new_work(&db, EntityKind::Cour, WorkDomain::Anime, "Native", Some(12)).await;
    db.upsert_watch_receipt(&receipt(
        native_only,
        UnitKind::Episode,
        Some((1, 1)),
        50.0,
        80,
    ))
    .await
    .unwrap();
    assert_eq!(
        db.delete_watch_receipts(HOUSEHOLD_VIEWER, native_only)
            .await
            .unwrap(),
        1
    );
    // delete_watch_receipts never touches the legacy projection.
    assert_eq!(
        db.delete_watch_receipts(HOUSEHOLD_VIEWER, w).await.unwrap(),
        2
    );
    assert_eq!(projection(&db, w).await.len(), 5);
    // Reopen: nothing to repair.
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert!(db.reconcile_works().await.unwrap().is_clean());
    cleanup(&path);
}

#[tokio::test]
async fn failed_batches_leave_receipts_and_the_work_index_untouched() {
    let (db, path) = open("rollback").await;
    {
        let conn = db.conn.lock().await;
        conn.execute(
            "CREATE TRIGGER fail_row BEFORE INSERT ON watch_progress WHEN NEW.media_id = 'movie:boom' \
             BEGIN SELECT RAISE(ABORT, 'forced'); END",
            (),
        )
        .await
        .unwrap();
    }
    let ok = film("movie:1", 30.0, 1);
    assert!(
        db.upsert_watch_progress_batch(&[ok.clone(), film("movie:boom", 1.0, 2)])
            .await
            .is_err()
    );
    assert_eq!(
        db.resolve_legacy_media_id("movie:1").await.unwrap(),
        None,
        "index must not see rolled-back works"
    );
    assert_eq!(scalar(&db, "SELECT COUNT(*) FROM works").await, 0);
    assert_eq!(scalar(&db, "SELECT COUNT(*) FROM watch_receipts").await, 0);
    // A later success creates exactly one work.
    db.upsert_watch_progress_batch(&[ok]).await.unwrap();
    assert_eq!(scalar(&db, "SELECT COUNT(*) FROM works").await, 1);
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert!(db.reconcile_works().await.unwrap().is_clean());
    cleanup(&path);
}

#[tokio::test]
async fn backfill_on_open_honors_tombstones_and_preserves_undo_snapshots() {
    let (db, path) = open("backfill").await;
    db.upsert_watch_progress_batch(&[
        ep("series:1", MediaKind::Series, 1, 1, 100.0, 1),
        ep("anime:1", MediaKind::Anime, 1, 2, 88.5, 2),
        ep("series:2", MediaKind::Series, 1, 1, 50.0, 3),
        film("movie:3", 40.0, 4),
        film("movie:4", 70.0, 5),
    ])
    .await
    .unwrap();
    let removed = db.remove_history("series:2").await.unwrap();
    let removed_movie = db.remove_history("movie:4").await.unwrap();
    let removals_before = scalar(&db, "SELECT COUNT(*) FROM history_removals").await;
    let tombstones_before = scalar(&db, "SELECT COUNT(*) FROM history_tombstones").await;
    {
        let conn = db.conn.lock().await;
        // A stale row that bypassed the tombstone (e.g. written by an old build).
        conn.execute(
            "INSERT INTO watch_progress (media_id, kind, title, season, episode, position_secs, duration_secs, \
             percent, watched, last_played) VALUES ('series:2', 'series', 'Show', 1, 9, 1, 1, 10, 0, ?1)",
            (at(0).to_rfc3339(),),
        )
        .await
        .unwrap();
        // Emulate a pre-Foundation-1 database.
        for table in [
            "watch_receipts",
            "work_title_tokens",
            "work_titles",
            "work_tags",
            "entity_edges",
            "entity_aliases",
            "works",
        ] {
            conn.execute(&format!("DROP TABLE {table}"), ())
                .await
                .unwrap();
        }
    }
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert_eq!(
        scalar(&db, "SELECT COUNT(*) FROM history_removals").await,
        removals_before,
        "undo snapshots untouched"
    );
    assert_eq!(
        scalar(&db, "SELECT COUNT(*) FROM history_tombstones").await,
        tombstones_before
    );
    let show1 = legacy_work(&db, "anime:1").await;
    assert_eq!(
        db.get_work(show1).await.unwrap().unwrap().domain,
        WorkDomain::Anime
    );
    let p = projection(&db, show1).await;
    assert_eq!(p.len(), 2);
    assert!(
        db.watch_receipts_for_work(HOUSEHOLD_VIEWER, show1)
            .await
            .unwrap()[1]
            .watched,
        "88.5% anime"
    );
    assert_eq!(
        db.resolve_legacy_media_id("series:2").await.unwrap(),
        None,
        "a fully removed title needs no work"
    );
    assert_eq!(
        projection(&db, legacy_work(&db, "movie:3").await)
            .await
            .len(),
        1
    );
    // Undo after backfill restores both stores.
    db.restore_history(&removed_movie.removal_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        projection(&db, legacy_work(&db, "movie:4").await).await,
        [(None, None, 70.0, false, at(5))]
    );
    db.restore_history(&removed.removal_id)
        .await
        .unwrap()
        .unwrap();
    let show2 = legacy_work(&db, "series:2").await;
    assert_eq!(
        projection(&db, show2).await.len(),
        2,
        "restored row + the stale row now that the tombstone is lifted"
    );
    // Re-opening a populated database is a no-op.
    for _ in 0..2 {
        drop(db.clone());
        let again = VelvetDb::open(&path).await.unwrap();
        assert!(again.reconcile_works().await.unwrap().is_clean());
    }
    let works = scalar(&db, "SELECT COUNT(*) FROM works").await;
    assert_eq!(works, 4);
    assert_eq!(
        scalar(
            &db,
            "SELECT COUNT(*) FROM entity_aliases WHERE namespace = 'legacy'"
        )
        .await,
        4
    );
    cleanup(&path);
}

#[tokio::test]
async fn reconcile_heals_down_level_writes_and_is_otherwise_a_no_op() {
    let (db, path) = open("heal").await;
    db.upsert_watch_progress_batch(&[
        ep("series:5", MediaKind::Series, 1, 1, 100.0, 1),
        ep("series:5", MediaKind::Series, 1, 2, 40.0, 2),
        film("movie:6", 10.0, 3),
    ])
    .await
    .unwrap();
    let show = legacy_work(&db, "series:5").await;
    assert!(db.reconcile_works().await.unwrap().is_clean());
    {
        let conn = db.conn.lock().await;
        // What a pre-F1 binary would do: update in place, insert, and delete.
        conn.execute("UPDATE watch_progress SET percent = 55, last_played = ?1 WHERE media_id = 'series:5' AND episode = 2", (at(9).to_rfc3339(),))
            .await
            .unwrap();
        conn.execute(
            "INSERT INTO watch_progress (media_id, kind, title, season, episode, position_secs, duration_secs, percent, \
             watched, last_played) VALUES ('anime:5', 'anime', 'Show', 1, 3, 1, NULL, 20, 0, ?1)",
            (at(10).to_rfc3339(),),
        )
        .await
        .unwrap();
        conn.execute("DELETE FROM watch_progress WHERE media_id = 'movie:6'", ())
            .await
            .unwrap();
        conn.execute(
            "INSERT INTO watch_progress (media_id, kind, title, season, episode, position_secs, duration_secs, percent, \
             watched, last_played) VALUES ('movie:8', 'movie', 'New', -1, -1, 1, 100, 5, 0, ?1)",
            (at(11).to_rfc3339(),),
        )
        .await
        .unwrap();
        // Same-timestamp payload replacement.
        conn.execute("UPDATE watch_progress SET position_secs = 777 WHERE media_id = 'series:5' AND episode = 1", ()).await.unwrap();
    }
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    let p = projection(&db, show).await;
    assert_eq!(
        p.iter().map(|r| (r.1, r.2)).collect::<Vec<_>>(),
        [(Some(1), 100.0), (Some(2), 55.0), (Some(3), 20.0)]
    );
    assert_eq!(
        db.get_work(show).await.unwrap().unwrap().domain,
        WorkDomain::Anime,
        "anime row promotes on reconcile"
    );
    let pos = db
        .watch_receipts_for_work(HOUSEHOLD_VIEWER, show)
        .await
        .unwrap()[0]
        .position_secs;
    assert_eq!(pos, 777.0);
    assert!(
        projection(&db, legacy_work(&db, "movie:6").await)
            .await
            .is_empty()
    );
    assert_eq!(
        projection(&db, legacy_work(&db, "movie:8").await)
            .await
            .len(),
        1
    );
    assert!(db.reconcile_works().await.unwrap().is_clean());
    cleanup(&path);
}

#[tokio::test]
async fn household_default_receipts_on_legacy_works_route_through_watch_history() {
    let (db, path) = open("routing").await;
    db.upsert_watch_progress(&ep("series:9", MediaKind::Series, 1, 1, 30.0, 1))
        .await
        .unwrap();
    let w = legacy_work(&db, "series:9").await;
    let mut r = receipt(w, UnitKind::Episode, Some((2, 2)), 95.0, 2);
    r.season = Some(1);
    r.source_print = Some("abc123:0".into());
    assert_eq!(db.upsert_watch_receipt(&r).await.unwrap(), 1);
    // Legacy readers see it under the title's existing spelling.
    let legacy = db
        .watch_progress("series:9", Some(1), Some(2))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (legacy.percent, legacy.kind, legacy.duration_secs),
        (95.0, MediaKind::Series, Some(1440.0))
    );
    assert_eq!(db.series_watch_progress(9).await.unwrap().len(), 2);
    let stored = db
        .watch_receipts_for_work(HOUSEHOLD_VIEWER, w)
        .await
        .unwrap();
    assert!(
        stored.iter().all(|x| x.source_print.is_none()),
        "the projection never carries provenance"
    );
    // Tombstones gate routed writes too.
    db.remove_history("series:9").await.unwrap();
    r.last_played = at(3);
    assert_eq!(db.upsert_watch_receipt(&r).await.unwrap(), 0);
    r.last_played = Utc::now() + Duration::minutes(5);
    assert_eq!(db.upsert_watch_receipt(&r).await.unwrap(), 1);
    assert!(
        db.watch_progress("series:9", Some(1), Some(2))
            .await
            .unwrap()
            .is_some()
    );
    // An anime-domain title without rows derives the anime spelling.
    db.upsert_watch_progress(&ep("anime:10", MediaKind::Anime, 1, 1, 30.0, 1))
        .await
        .unwrap();
    let a = legacy_work(&db, "anime:10").await;
    let removed = db.remove_history("anime:10").await.unwrap();
    assert_eq!(removed.removed_rows, 1);
    let mut ra = receipt(a, UnitKind::Episode, Some((4, 4)), 50.0, 0);
    ra.season = Some(1);
    ra.last_played = Utc::now() + Duration::minutes(5);
    db.upsert_watch_receipt(&ra).await.unwrap();
    assert_eq!(
        db.watch_progress("anime:10", Some(1), Some(4))
            .await
            .unwrap()
            .unwrap()
            .kind,
        MediaKind::Anime
    );
    cleanup(&path);
}

#[tokio::test]
async fn delete_work_cascades_and_legacy_works_are_protected() {
    let (db, path) = open("delete").await;
    let w = new_work(&db, EntityKind::Cour, WorkDomain::Anime, "Doomed", Some(12)).await;
    let other = new_work(&db, EntityKind::Cour, WorkDomain::Anime, "Other", Some(12)).await;
    db.upsert_alias(&EntityAlias::new("anilist", "anime", "1", w))
        .await
        .unwrap();
    db.upsert_work_titles(
        w,
        &[WorkTitle {
            work_id: w,
            title_kind: TitleKind::Romaji,
            lang: None,
            title: "Doomu".into(),
            norm_title: String::new(),
        }],
    )
    .await
    .unwrap();
    db.upsert_work_tags(
        w,
        &[WorkTag {
            work_id: w,
            tag_slug: "x".into(),
            tag_name: "X".into(),
            category: None,
            rank: 1,
            is_spoiler: false,
        }],
    )
    .await
    .unwrap();
    db.upsert_edge(&EntityEdge::between_works(other, EdgeKind::SequelTo, w))
        .await
        .unwrap();
    db.upsert_watch_receipt(&receipt(w, UnitKind::Episode, Some((1, 1)), 10.0, 1))
        .await
        .unwrap();
    assert!(db.delete_work(w).await.unwrap());
    for table in [
        "entity_aliases",
        "work_titles",
        "work_title_tokens",
        "work_tags",
        "watch_receipts",
    ] {
        assert_eq!(
            scalar(
                &db,
                &format!("SELECT COUNT(*) FROM {table} WHERE work_id = {w}")
            )
            .await,
            0,
            "{table}"
        );
    }
    assert_eq!(
        scalar(
            &db,
            &format!("SELECT COUNT(*) FROM entity_edges WHERE dst_id = '{w}'")
        )
        .await,
        0
    );
    assert!(!db.delete_work(w).await.unwrap());
    // Legacy-backed works are owned by watch history.
    db.upsert_watch_progress(&film("movie:1", 10.0, 1))
        .await
        .unwrap();
    assert!(
        db.delete_work(legacy_work(&db, "movie:1").await)
            .await
            .is_err()
    );
    let legacy_alias = scalar(
        &db,
        "SELECT alias_id FROM entity_aliases WHERE namespace = 'legacy'",
    )
    .await;
    assert!(
        !db.delete_alias(legacy_alias).await.unwrap(),
        "legacy aliases are bridge-owned"
    );
    cleanup(&path);
}

#[tokio::test]
async fn cancelled_holders_are_recovered_on_the_next_lock() {
    let (db, path) = open("cancel").await;
    db.upsert_watch_progress(&film("movie:1", 10.0, 1))
        .await
        .unwrap();
    // 1. A future dropped mid-transaction leaves BEGIN open on the shared connection.
    {
        let conn = db.conn.lock().await;
        conn.execute("BEGIN IMMEDIATE", ()).await.unwrap();
        conn.execute(
            "INSERT INTO brain_kv (key, value, updated_at) VALUES ('ghost', 'x', 'now')",
            (),
        )
        .await
        .unwrap();
    }
    // The next call rolls it back and works normally (BEGIN would otherwise fail).
    db.upsert_watch_progress(&film("movie:2", 20.0, 2))
        .await
        .unwrap();
    assert_eq!(db.kv_get("ghost").await.unwrap(), None);
    // 2. A COMMIT that completed but whose cache publish never ran.
    {
        let conn = db.conn.lock().await;
        db.cache
            .publishing
            .store(true, std::sync::atomic::Ordering::Release);
        conn.execute(
            "INSERT INTO watch_progress (media_id, kind, title, season, episode, position_secs, duration_secs, percent, \
             watched, last_played) VALUES ('movie:3', 'movie', 'Late', -1, -1, 1, 100, 5, 0, ?1)",
            (at(3).to_rfc3339(),),
        )
        .await
        .unwrap();
    }
    assert!(
        db.watch_progress("movie:3", None, None)
            .await
            .unwrap()
            .is_none(),
        "cache not yet published"
    );
    let _ = db.history_items("movies", 1, 10).await.unwrap(); // takes the lock → reload
    assert!(
        db.watch_progress("movie:3", None, None)
            .await
            .unwrap()
            .is_some(),
        "reloaded from disk"
    );
    assert!(
        !db.cache
            .publishing
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert_eq!(scalar(&db, "SELECT COUNT(*) FROM works").await, 2);
    // The next open reconciles the late row into the projection.
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert_eq!(
        projection(&db, legacy_work(&db, "movie:3").await)
            .await
            .len(),
        1
    );
    cleanup(&path);
}

#[tokio::test]
async fn hot_paths_stay_memory_only_and_dual_writes_stay_fast() {
    let (db, path) = open("hot").await;
    let rows: Vec<WatchProgress> = (0..200u16)
        .flat_map(|s| {
            (1..=6).map(move |e| {
                ep(
                    &format!("series:{}", 1000 + s),
                    MediaKind::Series,
                    1,
                    e,
                    100.0,
                    i64::from(s * 10 + e),
                )
            })
        })
        .collect();
    db.upsert_watch_progress_batch(&rows).await.unwrap();
    let mut hb = rows[5].clone();
    let mut samples = Vec::new();
    for i in 0..200 {
        hb.position_secs += 1.0;
        hb.percent = 50.0;
        hb.last_played = at(100_000 + i);
        let start = Instant::now();
        db.upsert_watch_progress(&hb).await.unwrap();
        samples.push(start.elapsed());
    }
    samples.sort();
    let p50 = samples[samples.len() / 2];
    println!(
        "dual-write heartbeat p50={p50:?} p95={:?}",
        samples[samples.len() * 95 / 100]
    );
    if std::env::var_os("VELVET_PERF_GATES").is_some() {
        assert!(p50.as_micros() < 1_000, "dual-write heartbeat p50 {p50:?}");
    }
    let w = legacy_work(&db, "series:1000").await;
    assert_eq!(projection(&db, w).await.last().unwrap().2, 50.0);
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Review hardening regressions (batch 1)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn legacy_seeds_never_compete_with_curated_mappings_and_spans_carry_work_offsets() {
    let (db, path) = open("seeds").await;
    // A curated franchise already owns the coarse TMDb id.
    let franchise = new_work(
        &db,
        EntityKind::Franchise,
        WorkDomain::Anime,
        "Curated",
        None,
    )
    .await;
    db.upsert_alias(&EntityAlias::new("tmdb", "tv", "777", franchise))
        .await
        .unwrap();
    db.upsert_watch_progress(&ep("series:777", MediaKind::Series, 1, 1, 50.0, 1))
        .await
        .unwrap();
    let legacy = legacy_work(&db, "series:777").await;
    assert_ne!(
        legacy, franchise,
        "a franchise is not a series: no adoption"
    );
    let seed = db
        .get_aliases_for_work(legacy)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.namespace == "tmdb")
        .unwrap();
    assert_eq!(
        seed.state,
        AliasState::Proposed,
        "the seed defers to the curated mapping"
    );
    assert_eq!(
        db.resolve_work_id("tmdb", "tv", "777", None).await.unwrap(),
        Some(franchise)
    );
    // An unmapped id still gets a confirmed seed.
    db.upsert_watch_progress(&film("movie:778", 10.0, 2))
        .await
        .unwrap();
    let movie = legacy_work(&db, "movie:778").await;
    assert_eq!(
        db.get_aliases_for_work(movie)
            .await
            .unwrap()
            .iter()
            .find(|a| a.namespace == "tmdb")
            .unwrap()
            .state,
        AliasState::Confirmed
    );

    // One 24-episode work spanning TMDb S1 (12) + S2 (12).
    let cour = new_work(
        &db,
        EntityKind::Cour,
        WorkDomain::Anime,
        "Long Cour",
        Some(24),
    )
    .await;
    for (season, offset) in [(1, None), (2, Some(13))] {
        let mut alias = EntityAlias::new("tmdb", "tv", "9000", cour);
        alias.span = Some(AliasSpan {
            season: Some(season),
            ep_start: Some(1),
            ep_end: Some(12),
            work_ep_start: offset,
        });
        db.upsert_alias(&alias).await.unwrap();
    }
    match db
        .resolve_work(
            "tmdb",
            "tv",
            "9000",
            Some(EpisodeHint::new(Some(2), Some(1))),
        )
        .await
        .unwrap()
    {
        Resolution::Resolved(r) => assert_eq!((r.work_id, r.relative_unit), (cour, Some(13))),
        other => panic!("{other:?}"),
    }
    let mut bad = EntityAlias::new("tmdb", "tv", "9001", cour);
    bad.span = Some(AliasSpan {
        season: Some(1),
        ep_start: None,
        ep_end: None,
        work_ep_start: Some(3),
    });
    assert!(
        db.upsert_alias(&bad).await.is_err(),
        "work_ep_start needs ep_start"
    );
    // `show:` keys resolve like their spellings.
    assert_eq!(
        db.resolve_legacy_media_id("show:777").await.unwrap(),
        Some(legacy)
    );
    cleanup(&path);
}

#[tokio::test]
async fn only_legacy_readable_shapes_route_into_watch_history() {
    let (db, path) = open("route-shapes").await;
    db.upsert_watch_progress(&ep("series:31", MediaKind::Series, 1, 1, 30.0, 1))
        .await
        .unwrap();
    let w = legacy_work(&db, "series:31").await;
    // Season-less episode and seasonal film are legacy-owned but not writable natively.
    let seasonless = receipt(w, UnitKind::Episode, Some((2, 2)), 40.0, 2);
    assert!(db.upsert_watch_receipt(&seasonless).await.is_err());
    let mut seasonal_film = receipt(w, UnitKind::Film, None, 40.0, 2);
    seasonal_film.season = Some(1);
    assert!(db.upsert_watch_receipt(&seasonal_film).await.is_err());
    // The same coordinates for another viewer are native and fine.
    let mut guest = seasonless.clone();
    guest.viewer_id = "native-viewer".into();
    assert_eq!(db.upsert_watch_receipt(&guest).await.unwrap(), 1);
    // Specials route as season 0.
    let mut special = receipt(w, UnitKind::Special, Some((1, 1)), 100.0, 3);
    special.season = Some(0);
    assert_eq!(db.upsert_watch_receipt(&special).await.unwrap(), 1);
    assert!(
        db.watch_progress("series:31", Some(0), Some(1))
            .await
            .unwrap()
            .is_some()
    );
    // Receipt timestamps are fixed-width UTC (text order == time order).
    let raw = {
        let conn = db.conn.lock().await;
        let mut rows = conn
            .query(
                "SELECT last_played FROM watch_receipts WHERE viewer_id = 'native-viewer'",
                (),
            )
            .await
            .unwrap();
        rows.next()
            .await
            .unwrap()
            .unwrap()
            .get::<String>(0)
            .unwrap()
    };
    assert_eq!((raw.len(), raw.ends_with('Z')), (30, true), "{raw}");
    cleanup(&path);
}

#[test]
fn specials_never_move_a_seasonal_frontier() {
    let mut series = WorkRecord::new(EntityKind::Series, WorkDomain::Tv, "Show");
    series.work_id = 1;
    let mut special = receipt(1, UnitKind::Special, Some((3, 3)), 100.0, 9);
    special.season = Some(0);
    special.watched = true;
    let receipts = HashMap::from([(1, vec![special])]);
    let next = pick_next_unit(
        std::slice::from_ref(&series),
        &receipts,
        NextUnitPolicy::Frontier,
    )
    .unwrap();
    assert_eq!(
        (next.season, next.unit, next.speculative),
        (Some(1), Some(1), true)
    );
}

#[tokio::test]
async fn tokenizer_version_bumps_rebuild_title_tokens_once() {
    let (db, path) = open("tokenizer").await;
    let w = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Princess Mononoke",
        None,
    )
    .await;
    let version = |db: VelvetDb| async move { db.kv_get("works.tokenizer_version").await.unwrap() };
    assert_eq!(
        version(db.clone()).await.as_deref(),
        Some(TOKENIZER_VERSION)
    );
    {
        // Simulate tokens built by an older tokenizer.
        let conn = db.conn.lock().await;
        conn.execute("DELETE FROM work_title_tokens WHERE work_id = ?1", (w,))
            .await
            .unwrap();
        conn.execute(
            "UPDATE brain_kv SET value = '0' WHERE key = 'works.tokenizer_version'",
            (),
        )
        .await
        .unwrap();
    }
    assert!(
        db.search_works("mononoke", None, 5)
            .await
            .unwrap()
            .is_empty()
    );
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert_eq!(
        db.search_works("mononoke", None, 5).await.unwrap()[0]
            .work
            .work_id,
        w
    );
    assert_eq!(
        version(db.clone()).await.as_deref(),
        Some(TOKENIZER_VERSION)
    );
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Review hardening regressions (batch 2)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn adoption_never_takes_over_native_household_receipts() {
    let (db, path) = open("adopt-guard").await;
    let native = new_work(
        &db,
        EntityKind::Series,
        WorkDomain::Tv,
        "Native Series",
        None,
    )
    .await;
    db.upsert_alias(&EntityAlias::new("tmdb", "tv", "4242", native))
        .await
        .unwrap();
    for (ep, minute) in [(1, 1), (2, 2)] {
        let mut r = receipt(native, UnitKind::Episode, Some((ep, ep)), 100.0, minute);
        r.season = Some(1);
        r.source_print = Some(format!("hash:{ep}"));
        r.watched = true;
        db.upsert_watch_receipt(&r).await.unwrap();
    }
    db.upsert_watch_progress(&ep("series:4242", MediaKind::Series, 1, 1, 10.0, 0))
        .await
        .unwrap();
    let legacy = legacy_work(&db, "series:4242").await;
    assert_ne!(
        legacy, native,
        "a work holding native household receipts is never adopted"
    );
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    let kept = db
        .watch_receipts_for_work(HOUSEHOLD_VIEWER, native)
        .await
        .unwrap();
    assert_eq!(kept.len(), 2, "reconcile leaves the native work alone");
    assert!(kept.iter().all(|r| r.source_print.is_some() && r.watched));
    cleanup(&path);
}

#[tokio::test]
async fn stale_writes_never_touch_either_store_even_with_foreign_offsets() {
    let (db, path) = open("offsets").await;
    {
        // A legacy row stored with a non-UTC offset (12:30 UTC written as 10:30-02:00).
        let conn = db.conn.lock().await;
        conn.execute(
            "INSERT INTO watch_progress (media_id, kind, title, season, episode, position_secs, duration_secs, \
             percent, watched, last_played) VALUES ('movie:91', 'movie', 'Offset', -1, -1, 100, 7200, 33, 0, \
             '2026-10-01T10:30:00-02:00')",
            (),
        )
        .await
        .unwrap();
    }
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    let w = legacy_work(&db, "movie:91").await;
    // 12:00 UTC is older than 12:30 UTC, although its text sorts after "10:30-02:00".
    let mut stale = film("movie:91", 80.0, 0);
    stale.last_played = Utc.with_ymd_and_hms(2026, 10, 1, 12, 0, 0).unwrap();
    assert_eq!(db.upsert_watch_progress(&stale).await.unwrap(), 0);
    assert_eq!(
        db.watch_progress("movie:91", None, None)
            .await
            .unwrap()
            .unwrap()
            .percent,
        33.0
    );
    assert_eq!(projection(&db, w).await[0].2, 33.0);
    assert_eq!(
        scalar(
            &db,
            "SELECT CAST(percent AS INTEGER) FROM watch_progress WHERE media_id = 'movie:91'"
        )
        .await,
        33,
        "disk untouched"
    );
    cleanup(&path);
}

#[tokio::test]
async fn deleted_work_ids_are_never_reassigned() {
    let (db, path) = open("ids").await;
    let a = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "A", None).await;
    assert!(db.delete_work(a).await.unwrap());
    let b = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "B", None).await;
    assert!(b > a, "native ids are monotonic ({a} then {b})");
    assert!(db.delete_work(b).await.unwrap());
    db.upsert_watch_progress(&film("movie:5", 10.0, 1))
        .await
        .unwrap();
    let c = legacy_work(&db, "movie:5").await;
    assert!(c > b, "legacy creation shares the allocator ({b} then {c})");
    // A delayed write for the deleted work fails instead of attaching to another title.
    assert!(
        db.upsert_alias(&EntityAlias::new("tmdb", "movie", "1", a))
            .await
            .is_err()
    );
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    let d = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "D", None).await;
    assert!(d > c, "the sequence survives reopen");
    cleanup(&path);
}

#[tokio::test]
async fn show_spellings_project_live_and_removal_matches_reconcile() {
    let (db, path) = open("show-spelling").await;
    db.upsert_watch_progress(&ep("show:42", MediaKind::Series, 1, 1, 40.0, 1))
        .await
        .unwrap();
    let w = legacy_work(&db, "series:42").await;
    assert_eq!(
        projection(&db, w).await.len(),
        1,
        "projected live, not only after reopen"
    );
    db.upsert_watch_progress(&ep("series:42", MediaKind::Series, 1, 2, 50.0, 2))
        .await
        .unwrap();
    let removed = db.remove_history("series:42").await.unwrap();
    assert_eq!(
        removed.removed_rows, 1,
        "legacy removal semantics unchanged (show:42 is not an alias)"
    );
    assert!(
        projection(&db, w).await.is_empty(),
        "the surviving show:42 row is tombstoned"
    );
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert!(
        db.reconcile_works().await.unwrap().is_clean(),
        "live and reopen agree"
    );
    db.restore_history(&removed.removal_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(projection(&db, w).await.len(), 2);
    cleanup(&path);
}

#[tokio::test]
async fn resolution_is_independent_of_batching_and_never_hides_ambiguity() {
    let (db, path) = open("resolution").await;
    // Two spellings of one IMDb title in one batch: one confirmed seed only.
    db.upsert_watch_progress_batch(&[film("movie:tt0111161", 10.0, 1), film("tt0111161", 20.0, 2)])
        .await
        .unwrap();
    let first = legacy_work(&db, "movie:tt0111161").await;
    assert_eq!(
        db.resolve_work_id("imdb", "movie", "tt0111161", None)
            .await
            .unwrap(),
        Some(first)
    );
    // A single confirmed cour beside a proposed whole-show seed resolves to the cour.
    let cour = new_work(
        &db,
        EntityKind::Cour,
        WorkDomain::Anime,
        "Only Cour",
        Some(12),
    )
    .await;
    let mut span = EntityAlias::new("tmdb", "tv", "5150", cour);
    span.span = Some(AliasSpan {
        season: Some(1),
        ep_start: Some(1),
        ep_end: Some(12),
        work_ep_start: None,
    });
    db.upsert_alias(&span).await.unwrap();
    db.upsert_watch_progress(&ep("series:5150", MediaKind::Series, 1, 1, 10.0, 3))
        .await
        .unwrap();
    assert_eq!(
        db.resolve_work_id("tmdb", "tv", "5150", None)
            .await
            .unwrap(),
        Some(cour)
    );
    // A bare TMDb id whose movie side is ambiguous is ambiguous overall.
    let m1 = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "M1", None).await;
    let m2 = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "M2", None).await;
    let show = new_work(&db, EntityKind::Series, WorkDomain::Tv, "S", None).await;
    for (kind, work) in [("movie", m1), ("movie", m2), ("tv", show)] {
        db.upsert_alias(&EntityAlias::new("tmdb", kind, "8080", work))
            .await
            .unwrap();
    }
    assert_eq!(db.resolve_legacy_media_id("8080").await.unwrap(), None);
    cleanup(&path);
}

#[test]
fn next_unit_handles_gaps_long_merged_ranges_and_huge_counts() {
    let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Cour");
    cour.work_id = 1;
    cour.episode_count = Some(u32::MAX);
    let watched = |start, end| WatchReceipt {
        watched: true,
        ..receipt(1, UnitKind::Episode, Some((start, end)), 100.0, 1)
    };
    let receipts = HashMap::from([(1, vec![watched(1, 65)])]);
    let n = pick_next_unit(
        std::slice::from_ref(&cour),
        &receipts,
        NextUnitPolicy::Frontier,
    )
    .unwrap();
    assert_eq!(n.unit, Some(66), "a long merged range counts in full");
    let receipts = HashMap::from([(1, vec![watched(3, 3)])]);
    assert_eq!(
        pick_next_unit(
            std::slice::from_ref(&cour),
            &receipts,
            NextUnitPolicy::FirstIncomplete
        )
        .unwrap()
        .unit,
        Some(1)
    );
    assert_eq!(
        pick_next_unit(
            std::slice::from_ref(&cour),
            &receipts,
            NextUnitPolicy::Frontier
        )
        .unwrap()
        .unit,
        Some(4)
    );
    let receipts = HashMap::from([(1, vec![watched(1, u32::MAX)])]);
    assert_eq!(
        pick_next_unit(
            std::slice::from_ref(&cour),
            &receipts,
            NextUnitPolicy::Frontier
        ),
        None
    );
    // Seasonal: only S1E3 watched → first gap S1E1.
    let mut series = WorkRecord::new(EntityKind::Series, WorkDomain::Tv, "Show");
    series.work_id = 2;
    let s1e3 = WatchReceipt {
        season: Some(1),
        watched: true,
        ..receipt(2, UnitKind::Episode, Some((3, 3)), 100.0, 1)
    };
    let receipts = HashMap::from([(2, vec![s1e3])]);
    let n = pick_next_unit(
        std::slice::from_ref(&series),
        &receipts,
        NextUnitPolicy::FirstIncomplete,
    )
    .unwrap();
    assert_eq!((n.season, n.unit), (Some(1), Some(1)));
}

#[tokio::test]
async fn franchise_caps_and_kind_changes_keep_the_graph_valid() {
    let (db, path) = open("franchise-cap").await;
    let f = new_work(&db, EntityKind::Franchise, WorkDomain::Anime, "Huge", None).await;
    let n = MAX_SPINE_WORKS as i64 + 1;
    {
        let conn = db.conn.lock().await;
        conn.execute("BEGIN", ()).await.unwrap();
        for i in 0..n {
            let id = 10_000 + i;
            conn.execute(
                "INSERT INTO works (work_id, entity_kind, domain, canonical_title, sort_title, updated_at) \
                 VALUES (?1, 'ova', 'anime', 'x', 'x', 'now')",
                (id,),
            )
            .await
            .unwrap();
            conn.execute(
                "INSERT INTO entity_edges (src_kind, src_id, edge_kind, dst_kind, dst_id, ordinal) \
                 VALUES ('work', ?1, 'part_of_franchise', 'work', ?2, ?3)",
                (id.to_string(), f.to_string(), i),
            )
            .await
            .unwrap();
        }
        conn.execute("COMMIT", ()).await.unwrap();
    }
    let spine = db.franchise_spine(f).await.unwrap();
    assert!(spine.truncated);
    assert_eq!(spine.entries.len(), MAX_SPINE_WORKS);
    assert_eq!(
        spine.entries[0].ordinal,
        Some(0),
        "the first members in franchise order are kept"
    );
    // A franchise with members cannot stop being one; a member cannot become one.
    let mut demoted = db.get_work(f).await.unwrap().unwrap();
    demoted.entity_kind = EntityKind::Movie;
    assert!(db.update_work(&demoted).await.is_err());
    let mut promoted = db.get_work(10_000).await.unwrap().unwrap();
    promoted.entity_kind = EntityKind::Franchise;
    assert!(db.update_work(&promoted).await.is_err());
    cleanup(&path);
}

#[tokio::test]
async fn search_ranks_distinct_works_and_ignores_custom_sort_titles() {
    let (db, path) = open("search-rank").await;
    let busy = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Godzilla Minus One",
        None,
    )
    .await;
    db.upsert_work_titles(
        busy,
        &[
            WorkTitle {
                work_id: 0,
                title_kind: TitleKind::Alt,
                lang: None,
                title: "Godzilla -1.0".into(),
                norm_title: String::new(),
            },
            WorkTitle {
                work_id: 0,
                title_kind: TitleKind::Romaji,
                lang: None,
                title: "Gojira -1.0".into(),
                norm_title: String::new(),
            },
        ],
    )
    .await
    .unwrap();
    let other = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Godzilla vs. Kong",
        None,
    )
    .await;
    let hits = db.search_works("godzilla", None, 2).await.unwrap();
    let tiers: Vec<(i64, MatchTier)> = hits.iter().map(|h| (h.work.work_id, h.tier)).collect();
    assert_eq!(tiers.len(), 2);
    assert!(
        tiers.contains(&(busy, MatchTier::Prefix)) && tiers.contains(&(other, MatchTier::Prefix)),
        "{tiers:?}"
    );
    // A custom sort title does not hide the canonical exact match.
    let mut godfather = WorkRecord::new(EntityKind::Movie, WorkDomain::Movie, "The Godfather");
    godfather.sort_title = "Godfather, The (1972)".into();
    let gf = db.create_work(&godfather).await.unwrap();
    let hit = &db.search_works("the godfather", None, 3).await.unwrap()[0];
    assert_eq!(
        (hit.work.work_id, hit.tier, hit.title_kind),
        (gf, MatchTier::Exact, None)
    );
    cleanup(&path);
}

#[tokio::test]
async fn sparse_catalog_writes_promote_from_the_merged_item() {
    let (db, path) = open("sparse-catalog").await;
    // Catalog evidence stored under a bare legacy key decides the domain at creation.
    db.upsert_catalog_item(&catalog_item("tt0903747", MediaKind::Anime, &[]))
        .await
        .unwrap();
    db.upsert_watch_progress(&ep("tt0903747", MediaKind::Series, 1, 1, 88.5, 1))
        .await
        .unwrap();
    assert_eq!(
        db.get_work(legacy_work(&db, "tt0903747").await)
            .await
            .unwrap()
            .unwrap()
            .domain,
        WorkDomain::Anime
    );
    // A stored anime catalog item (written by an old build) + a sparse update.
    db.upsert_watch_progress(&ep("series:61", MediaKind::Series, 1, 1, 50.0, 2))
        .await
        .unwrap();
    let w = legacy_work(&db, "series:61").await;
    {
        let conn = db.conn.lock().await;
        let payload =
            serde_json::to_string(&catalog_item("series:61", MediaKind::Anime, &["Anime"]))
                .unwrap();
        conn.execute(
            "INSERT INTO catalog_items (id, kind, payload, updated_at) VALUES ('series:61', 'anime', ?1, 'now')",
            (payload,),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        db.get_work(w).await.unwrap().unwrap().domain,
        WorkDomain::Tv
    );
    db.upsert_catalog_item(&catalog_item("series:61", MediaKind::Series, &[]))
        .await
        .unwrap();
    assert_eq!(
        db.get_work(w).await.unwrap().unwrap().domain,
        WorkDomain::Anime
    );
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Review hardening regressions (batch 3)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_id_sequence_is_seeded_from_works_created_before_it_existed() {
    let (db, path) = open("seq-seed").await;
    let a = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "Before", None).await;
    {
        // Emulate a database whose works predate the sequence table.
        let conn = db.conn.lock().await;
        conn.execute("DELETE FROM work_id_sequence", ())
            .await
            .unwrap();
    }
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert!(
        db.delete_work(a).await.unwrap(),
        "deleted before any new allocation"
    );
    let b = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "After", None).await;
    assert!(b > a, "{a} must never be handed out again (got {b})");
    assert!(
        db.upsert_alias(&EntityAlias::new("tmdb", "movie", "77", a))
            .await
            .is_err()
    );
    cleanup(&path);
}

#[tokio::test]
async fn search_limits_never_change_the_winner_or_the_tier() {
    let (db, path) = open("search-limit").await;
    let mut d1 = WorkRecord::new(EntityKind::Movie, WorkDomain::Movie, "Dune");
    d1.sort_title = "zzz dune 2021".into();
    let d1 = db.create_work(&d1).await.unwrap();
    let mut d2 = WorkRecord::new(EntityKind::Movie, WorkDomain::Movie, "Dune");
    d2.sort_title = "aaa dune 1984".into();
    let d2 = db.create_work(&d2).await.unwrap();
    let first = |limit| {
        let db = db.clone();
        async move {
            db.search_works("dune", None, limit).await.unwrap()[0]
                .work
                .work_id
        }
    };
    assert_eq!(first(1).await, d2, "tie-break by sort title, inside SQL");
    assert_eq!(first(2).await, d2);
    assert_ne!(d1, d2);
    // Long titles sharing their first 64 bytes stay distinguishable.
    let stem = "a very long title that keeps going and going past sixty four bytes of text";
    let long_a = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        &format!("{stem} alpha"),
        None,
    )
    .await;
    let _long_b = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        &format!("{stem} beta"),
        None,
    )
    .await;
    let hit = &db
        .search_works(&format!("{stem} alpha"), None, 1)
        .await
        .unwrap()[0];
    assert_eq!((hit.work.work_id, hit.tier), (long_a, MatchTier::Exact));
    // "The" prefixes an alternative title that starts with "The".
    let batman = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Batman 2022",
        None,
    )
    .await;
    db.upsert_work_titles(
        batman,
        &[WorkTitle {
            work_id: 0,
            title_kind: TitleKind::Alt,
            lang: None,
            title: "The Batman".into(),
            norm_title: String::new(),
        }],
    )
    .await
    .unwrap();
    let hits = db.search_works("the", None, 10).await.unwrap();
    let hit = hits
        .iter()
        .find(|h| h.work.work_id == batman)
        .expect("found");
    assert_eq!(
        (hit.tier, hit.matched_title.as_str()),
        (MatchTier::Prefix, "The Batman")
    );
    cleanup(&path);
}

#[test]
fn frontier_resumes_a_started_later_season_before_extrapolating() {
    let mut series = WorkRecord::new(EntityKind::Series, WorkDomain::Tv, "Show");
    series.work_id = 1;
    let rc = |season, start, end, percent: f32, watched| WatchReceipt {
        season: Some(season),
        watched,
        ..receipt(1, UnitKind::Episode, Some((start, end)), percent, 1)
    };
    for s1_end in [10, u32::MAX] {
        let receipts = HashMap::from([(
            1,
            vec![rc(1, 1, s1_end, 100.0, true), rc(2, 1, 1, 30.0, false)],
        )]);
        let n = pick_next_unit(
            std::slice::from_ref(&series),
            &receipts,
            NextUnitPolicy::Frontier,
        )
        .unwrap();
        assert_eq!(
            (n.season, n.unit, n.resume.map(|r| r.percent), n.speculative),
            (Some(2), Some(1), Some(30.0), false),
            "S1 watched through {s1_end}"
        );
    }
    // A known partial next episode in the same season still comes first.
    let receipts = HashMap::from([(
        1,
        vec![
            rc(1, 1, 10, 100.0, true),
            rc(1, 11, 11, 20.0, false),
            rc(2, 1, 1, 30.0, false),
        ],
    )]);
    let n = pick_next_unit(
        std::slice::from_ref(&series),
        &receipts,
        NextUnitPolicy::Frontier,
    )
    .unwrap();
    assert_eq!((n.season, n.unit), (Some(1), Some(11)));
}

#[tokio::test]
async fn movie_catalog_items_are_never_anime_evidence_for_a_series() {
    let (db, path) = open("movie-evidence").await;
    db.upsert_catalog_item(&catalog_item("600", MediaKind::Movie, &["Anime"]))
        .await
        .unwrap();
    db.upsert_watch_progress(&ep("600", MediaKind::Series, 1, 1, 89.0, 1))
        .await
        .unwrap();
    let w = legacy_work(&db, "600").await;
    assert_eq!(
        db.get_work(w).await.unwrap().unwrap().domain,
        WorkDomain::Tv
    );
    assert!(
        !db.watch_receipts_for_work(HOUSEHOLD_VIEWER, w)
            .await
            .unwrap()[0]
            .watched,
        "89% tv is not watched"
    );
    cleanup(&path);
}

#[tokio::test]
async fn a_complete_capped_spine_is_not_reported_as_truncated() {
    let (db, path) = open("spine-exact-cap").await;
    let f = new_work(&db, EntityKind::Franchise, WorkDomain::Anime, "Exact", None).await;
    {
        let conn = db.conn.lock().await;
        conn.execute("BEGIN", ()).await.unwrap();
        for i in 0..MAX_SPINE_WORKS as i64 {
            let id = 20_000 + i;
            conn.execute(
                "INSERT INTO works (work_id, entity_kind, domain, canonical_title, sort_title, updated_at) \
                 VALUES (?1, 'ova', 'anime', 'x', 'x', 'now')",
                (id,),
            )
            .await
            .unwrap();
            conn.execute(
                "INSERT INTO entity_edges (src_kind, src_id, edge_kind, dst_kind, dst_id, ordinal) \
                 VALUES ('work', ?1, 'part_of_franchise', 'work', ?2, ?3)",
                (id.to_string(), f.to_string(), i),
            )
            .await
            .unwrap();
        }
        conn.execute("COMMIT", ()).await.unwrap();
    }
    let last = 20_000 + MAX_SPINE_WORKS as i64 - 1;
    for from in [f, last] {
        let spine = db.franchise_spine(from).await.unwrap();
        assert_eq!(
            (spine.entries.len(), spine.truncated),
            (MAX_SPINE_WORKS, false),
            "from {from}"
        );
    }
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Review hardening regressions (batch 4)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_and_stripped_title_forms_never_steal_each_others_slots() {
    let (db, path) = open("title-forms").await;
    let a_man = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "A Man", None).await;
    let arrival = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "Arrival", None).await;
    // "The A" strips to "a", which prefixes the full titles "a man" and
    // "arrival": every limit agrees on the same ranked list (shorter first).
    let full = db.search_works("The A", None, 10).await.unwrap();
    let ranked: Vec<(i64, MatchTier)> = full.iter().map(|h| (h.work.work_id, h.tier)).collect();
    assert_eq!(
        ranked,
        [(a_man, MatchTier::Prefix), (arrival, MatchTier::Prefix)]
    );
    for limit in [1, 2] {
        let hits = db.search_works("The A", None, limit).await.unwrap();
        let got: Vec<(i64, MatchTier)> = hits.iter().map(|h| (h.work.work_id, h.tier)).collect();
        assert_eq!(got, ranked[..limit], "limit {limit}");
    }
    // Two maximal titles that differ only in their final byte stay distinct.
    let stem = "x".repeat(MAX_TITLE_BYTES - 1);
    let (ta, tb) = (format!("{stem}a"), format!("{stem}b"));
    let host_a = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "Host A", None).await;
    let host_b = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "Host B", None).await;
    for (host, title) in [(host_a, &ta), (host_b, &tb)] {
        db.upsert_work_titles(
            host,
            &[WorkTitle {
                work_id: 0,
                title_kind: TitleKind::Alt,
                lang: None,
                title: title.clone(),
                norm_title: String::new(),
            }],
        )
        .await
        .unwrap();
    }
    let canon_b = new_work(&db, EntityKind::Movie, WorkDomain::Movie, &tb, None).await;
    for limit in [1, 2, 3] {
        let hits = db.search_works(&ta, None, limit).await.unwrap();
        assert_eq!(
            (hits[0].work.work_id, hits[0].tier),
            (host_a, MatchTier::Exact),
            "limit {limit}"
        );
    }
    let hits = db.search_works(&tb, None, 1).await.unwrap();
    assert_eq!(hits[0].tier, MatchTier::Exact);
    assert!([host_b, canon_b].contains(&hits[0].work.work_id));
    // Over-long canonical titles are rejected on write.
    let too_long = WorkRecord::new(
        EntityKind::Movie,
        WorkDomain::Movie,
        "y".repeat(MAX_TITLE_BYTES + 1),
    );
    assert!(db.create_work(&too_long).await.is_err());
    cleanup(&path);
}

#[test]
fn frontier_prefers_known_progress_later_in_the_current_season() {
    let mut series = WorkRecord::new(EntityKind::Series, WorkDomain::Tv, "Show");
    series.work_id = 1;
    let rc = |season, start, end, percent: f32, watched| WatchReceipt {
        season: Some(season),
        watched,
        ..receipt(1, UnitKind::Episode, Some((start, end)), percent, 1)
    };
    let receipts = HashMap::from([(
        1,
        vec![
            rc(1, 1, 10, 100.0, true),
            rc(1, 12, 12, 40.0, false),
            rc(2, 1, 1, 30.0, false),
        ],
    )]);
    let n = pick_next_unit(
        std::slice::from_ref(&series),
        &receipts,
        NextUnitPolicy::Frontier,
    )
    .unwrap();
    assert_eq!(
        (n.season, n.unit, n.resume.map(|r| r.percent), n.speculative),
        (Some(1), Some(12), Some(40.0), false)
    );
}

// ---------------------------------------------------------------------------
// Review hardening regressions (batch 5)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_interrupted_tokenizer_upgrade_is_rebuilt_on_the_next_open() {
    let (db, path) = open("tokenizer-interrupted").await;
    let w = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "Arrival", None).await;
    {
        // Tokens from an older tokenizer committed, version stamp never written.
        let conn = db.conn.lock().await;
        conn.execute("DELETE FROM work_title_tokens WHERE work_id = ?1", (w,))
            .await
            .unwrap();
        conn.execute(
            "INSERT INTO work_title_tokens (token, work_id) VALUES ('arrival', ?1)",
            (w,),
        )
        .await
        .unwrap();
        conn.execute(
            "DELETE FROM brain_kv WHERE key = 'works.tokenizer_version'",
            (),
        )
        .await
        .unwrap();
    }
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    let hit = &db.search_works("The A", None, 1).await.unwrap()[0];
    assert_eq!(
        (hit.work.work_id, hit.tier),
        (w, MatchTier::Prefix),
        "whole-title tokens rebuilt"
    );
    assert_eq!(
        db.kv_get("works.tokenizer_version")
            .await
            .unwrap()
            .as_deref(),
        Some(TOKENIZER_VERSION)
    );
    cleanup(&path);
}

#[tokio::test]
async fn existing_long_titles_stay_editable_and_legacy_titles_are_never_blank() {
    let (db, path) = open("title-bounds").await;
    let long = "z".repeat(MAX_TITLE_BYTES + 1);
    let w = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "placeholder",
        None,
    )
    .await;
    {
        // A title stored before the bound existed.
        let conn = db.conn.lock().await;
        conn.execute(
            "UPDATE works SET canonical_title = ?2 WHERE work_id = ?1",
            (w, long.clone()),
        )
        .await
        .unwrap();
    }
    let mut edit = db.get_work(w).await.unwrap().unwrap();
    edit.year = Some(2016);
    assert!(
        db.update_work(&edit).await.unwrap(),
        "unrelated edits keep working"
    );
    edit.canonical_title = format!("{long}!");
    assert!(
        db.update_work(&edit).await.is_err(),
        "a new over-long title is rejected"
    );
    // A whitespace-padded legacy title keeps its printable part.
    let mut padded = film("movie:4242", 10.0, 1);
    padded.title = format!("{}Dune", " ".repeat(MAX_TITLE_BYTES));
    db.upsert_watch_progress(&padded).await.unwrap();
    let legacy = db
        .get_work(legacy_work(&db, "movie:4242").await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(legacy.canonical_title, "Dune");
    let mut blank = film("movie:4243", 10.0, 2);
    blank.title = " ".repeat(2000);
    db.upsert_watch_progress(&blank).await.unwrap();
    let fallback = db
        .get_work(legacy_work(&db, "movie:4243").await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fallback.canonical_title, "movie:4243");
    let mut year_only = legacy.clone();
    year_only.year = Some(2021);
    assert!(db.update_work(&year_only).await.unwrap());
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Review hardening regressions (batch 6)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_empty_episode_hint_resolves_exactly_like_no_hint() {
    let (db, path) = open("empty-hint").await;
    let show = new_work(
        &db,
        EntityKind::Series,
        WorkDomain::Anime,
        "Whole Show",
        None,
    )
    .await;
    let cour1 = new_work(&db, EntityKind::Cour, WorkDomain::Anime, "Cour 1", Some(12)).await;
    let cour2 = new_work(&db, EntityKind::Cour, WorkDomain::Anime, "Cour 2", Some(12)).await;
    db.upsert_alias(&EntityAlias::new("tmdb", "tv", "31", show))
        .await
        .unwrap();
    for (work, start) in [(cour1, 1), (cour2, 13)] {
        let mut a = EntityAlias::new("tmdb", "tv", "31", work);
        a.span = Some(AliasSpan {
            season: Some(1),
            ep_start: Some(start),
            ep_end: Some(start + 11),
            work_ep_start: None,
        });
        db.upsert_alias(&a).await.unwrap();
        let mut only_spans = EntityAlias::new("anilist", "anime", "32", work);
        only_spans.span = a.span;
        db.upsert_alias(&only_spans).await.unwrap();
    }
    for (ns, kind, ext) in [("tmdb", "tv", "31"), ("anilist", "anime", "32")] {
        let none = db.resolve_work(ns, kind, ext, None).await.unwrap();
        let empty = db
            .resolve_work(ns, kind, ext, Some(EpisodeHint::default()))
            .await
            .unwrap();
        assert_eq!(none, empty, "{ns}");
    }
    assert_eq!(
        db.resolve_work_id("tmdb", "tv", "31", Some(EpisodeHint::new(None, None)))
            .await
            .unwrap(),
        Some(show)
    );
    assert!(matches!(
        db.resolve_work("anilist", "anime", "32", Some(EpisodeHint::default()))
            .await
            .unwrap(),
        Resolution::Ambiguous(_)
    ));
    cleanup(&path);
}

#[tokio::test]
async fn articles_match_across_title_and_query_forms() {
    let (db, path) = open("article-forms").await;
    let the_a_team = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "The A-Team",
        None,
    )
    .await;
    let _team_america = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Team America",
        None,
    )
    .await;
    let hit = &db.search_works("A-Team", None, 1).await.unwrap()[0];
    assert_eq!((hit.work.work_id, hit.tier), (the_a_team, MatchTier::Exact));

    let (db2, path2) = open("article-forms-2").await;
    let a_team = new_work(&db2, EntityKind::Movie, WorkDomain::Movie, "A-Team", None).await;
    let _returns = new_work(
        &db2,
        EntityKind::Movie,
        WorkDomain::Movie,
        "The A-Team Returns",
        None,
    )
    .await;
    let hit = &db2.search_works("The A-Team", None, 1).await.unwrap()[0];
    assert_eq!((hit.work.work_id, hit.tier), (a_team, MatchTier::Exact));

    // Double articles: an exact match outranks a shorter prefix of a more
    // aggressively stripped query, at every limit.
    let (db3, path3) = open("article-forms-3").await;
    let exact = new_work(
        &db3,
        EntityKind::Movie,
        WorkDomain::Movie,
        "The A Team",
        None,
    )
    .await;
    let _teams = new_work(&db3, EntityKind::Movie, WorkDomain::Movie, "Teams", None).await;
    for limit in [1, 2] {
        let hit = &db3.search_works("A Team", None, limit).await.unwrap()[0];
        assert_eq!(
            (hit.work.work_id, hit.tier),
            (exact, MatchTier::Exact),
            "limit {limit}"
        );
    }
    cleanup(&path);
    cleanup(&path2);
    cleanup(&path3);
}

#[tokio::test]
async fn tokenizer_upgrades_renormalize_stored_title_keys() {
    let (db, path) = open("renormalize").await;
    let w = new_work(
        &db,
        EntityKind::Series,
        WorkDomain::Anime,
        "Placeholder",
        None,
    )
    .await;
    db.upsert_work_titles(
        w,
        &[WorkTitle {
            work_id: 0,
            title_kind: TitleKind::Romaji,
            lang: None,
            title: "Shingeki no Kyōjin".into(),
            norm_title: String::new(),
        }],
    )
    .await
    .unwrap();
    {
        // A key normalized by an older tokenizer, under an older version stamp.
        let conn = db.conn.lock().await;
        conn.execute(
            "UPDATE work_titles SET norm_title = 'stale key' WHERE work_id = ?1",
            (w,),
        )
        .await
        .unwrap();
        conn.execute(
            "UPDATE brain_kv SET value = '0' WHERE key = 'works.tokenizer_version'",
            (),
        )
        .await
        .unwrap();
    }
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert_eq!(
        db.work_titles(w).await.unwrap()[0].norm_title,
        "shingeki no kyojin"
    );
    assert_eq!(
        db.works_by_normalized_title("Shingeki no Kyojin")
            .await
            .unwrap(),
        vec![w]
    );
    cleanup(&path);
}

#[tokio::test]
async fn blank_titles_from_earlier_builds_are_repaired_on_open() {
    let (db, path) = open("blank-repair").await;
    db.upsert_watch_progress(&film("movie:808", 10.0, 1))
        .await
        .unwrap();
    let w = legacy_work(&db, "movie:808").await;
    let nbsp = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "placeholder",
        None,
    )
    .await;
    {
        // Blank titles (ASCII and Unicode whitespace) written by an earlier
        // build, stamped with that build's tokenizer version.
        let conn = db.conn.lock().await;
        conn.execute(
            "UPDATE works SET canonical_title = '   ' WHERE work_id = ?1",
            (w,),
        )
        .await
        .unwrap();
        conn.execute(
            "UPDATE works SET canonical_title = ?2 WHERE work_id = ?1",
            (nbsp, "\t\u{a0}\u{3000}"),
        )
        .await
        .unwrap();
        conn.execute(
            "UPDATE brain_kv SET value = '5' WHERE key = 'works.tokenizer_version'",
            (),
        )
        .await
        .unwrap();
    }
    drop(db);
    let db = VelvetDb::open(&path).await.unwrap();
    assert_eq!(
        db.get_work(nbsp).await.unwrap().unwrap().canonical_title,
        format!("work {nbsp}")
    );
    let repaired = db.get_work(w).await.unwrap().unwrap();
    assert_eq!(repaired.canonical_title, "movie:808");
    assert_eq!(
        db.search_works("movie 808", None, 1).await.unwrap()[0]
            .work
            .work_id,
        w
    );
    let mut year_only = repaired;
    year_only.year = Some(1999);
    assert!(db.update_work(&year_only).await.unwrap());
    // A whitespace-only media id and title still yield a printable title.
    let mut ghost = film("   ", 10.0, 2);
    ghost.title = "   ".into();
    db.upsert_watch_progress(&ghost).await.unwrap();
    let ghost_work = read(&db.cache.works)
        .get("   ")
        .expect("legacy work")
        .work_id;
    assert_eq!(
        db.get_work(ghost_work)
            .await
            .unwrap()
            .unwrap()
            .canonical_title,
        format!("work {ghost_work}")
    );
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Review hardening regressions (batch 7)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn search_snapshot_tracks_commits_across_handles_and_ignores_rollbacks() {
    let (a, path) = open("search-snapshot").await;
    let b = VelvetDb::open(&path).await.unwrap();
    let dune = new_work(&a, EntityKind::Movie, WorkDomain::Movie, "The Dune", None).await;
    new_work(
        &a,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Desert Dune",
        None,
    )
    .await;
    for query in ["dune", "the dune", "des du", "dun", "desertdune", "?!"] {
        assert_eq!(
            b.search_works(query, None, 8).await.unwrap(),
            b.search_works_sql(query, None, 8).await.unwrap(),
            "{query}"
        );
    }
    let before = b.search_works("dune", None, 8).await.unwrap();
    #[cfg(any(unix, windows))]
    assert!(b.cache.search.has_wal_snapshot());
    {
        let conn = a.lock_conn().await.unwrap();
        conn.execute("BEGIN IMMEDIATE", ()).await.unwrap();
        conn.execute("UPDATE works SET year = 2042 WHERE work_id = ?1", (dune,))
            .await
            .unwrap();
        assert_eq!(b.search_works("dune", None, 8).await.unwrap(), before);
        conn.execute("ROLLBACK", ()).await.unwrap();
        crate::run_pragma(&conn, "PRAGMA wal_checkpoint(TRUNCATE)")
            .await
            .unwrap();
    }
    assert_eq!(b.search_works("dune", None, 8).await.unwrap(), before);
    let mut work = a.get_work(dune).await.unwrap().unwrap();
    work.year = Some(2042);
    work.canonical_title = "The Moon".into();
    a.update_work(&work).await.unwrap();
    assert_eq!(b.search_works("dune", None, 8).await.unwrap().len(), 1);
    let hits = b.search_works("moon", None, 8).await.unwrap();
    assert_eq!(
        (hits[0].work.work_id, hits[0].work.year),
        (dune, Some(2042))
    );
    cleanup(&path);
}

#[tokio::test]
async fn legacy_ownership_is_checked_on_disk_across_handles() {
    let (a, path) = open("two-handles").await;
    let b = VelvetDb::open(&path).await.unwrap();
    a.upsert_watch_progress(&film("movie:515", 10.0, 1))
        .await
        .unwrap();
    let w = legacy_work(&a, "movie:515").await;
    // Handle B never saw the adoption in its cache; the delete still refuses.
    assert!(b.delete_work(w).await.is_err());
    assert!(a.get_work(w).await.unwrap().is_some());
    assert_eq!(projection(&a, w).await.len(), 1);
    cleanup(&path);
}

#[tokio::test]
async fn limits_above_the_cap_never_downgrade_exact_matches() {
    let (db, path) = open("search-cap").await;
    let n = SEARCH_CANDIDATE_CAP as i64 + 1;
    {
        let conn = db.conn.lock().await;
        conn.execute("BEGIN", ()).await.unwrap();
        for id in 1..=n {
            conn.execute(
                "INSERT INTO works (work_id, entity_kind, domain, canonical_title, sort_title, updated_at) \
                 VALUES (?1, 'movie', 'movie', 'Twin', 'twin', 'now')",
                (id,),
            )
            .await
            .unwrap();
            reindex_tokens(&conn, id).await.unwrap();
        }
        conn.execute("COMMIT", ()).await.unwrap();
    }
    let hits = db.search_works("twin", None, n as usize).await.unwrap();
    assert_eq!(
        hits.len(),
        SEARCH_CANDIDATE_CAP,
        "clamped to the documented cap"
    );
    assert!(hits.iter().all(|h| h.tier == MatchTier::Exact));
    cleanup(&path);
}

// ---------------------------------------------------------------------------
// Wave 3A: crew/collection graph, Detail connections, recall
// ---------------------------------------------------------------------------

mod wave3a {
    use velvet_proto::ConnectionRole;
    use velvet_proto::lenses::{
        CreditEvidence, CreditRole, EvidenceAlias, EvidenceIds, WorkEvidence, WorkRef,
    };

    use super::*;

    fn film_ev(tmdb: u64, title: &str, year: u16) -> WorkEvidence {
        WorkEvidence {
            ids: EvidenceIds {
                tmdb: Some(tmdb),
                ..Default::default()
            },
            kind: EntityKind::Movie,
            domain: WorkDomain::Movie,
            title: title.into(),
            titles: vec![],
            year: Some(year),
            runtime_mins: Some(120),
            episode_count: None,
            status: None,
            season: None,
            season_year: None,
            next_airing_at: None,
            next_airing_episode: None,
            original_language: Some("en".into()),
            overview: None,
            genres: vec![],
            tags: vec![],
            poster_url: None,
            backdrop_url: None,
            aliases: vec![],
            rating: None,
            confidence: 1.0,
        }
    }

    fn credit(
        tmdb: u64,
        role: CreditRole,
        entity: &str,
        name: &str,
        ordinal: u32,
    ) -> CreditEvidence {
        CreditEvidence {
            subject: WorkRef {
                primary: EvidenceAlias {
                    namespace: "tmdb".into(),
                    kind: "movie".into(),
                    id: tmdb.to_string(),
                    span: None,
                    confidence: 1.0,
                },
                corroborating: EvidenceIds::default(),
                kind: Some(EntityKind::Movie),
            },
            role,
            entity_id: entity.into(),
            name: name.into(),
            character: None,
            ordinal: Some(ordinal),
        }
    }

    const VILLENEUVE: &str = "tmdb:person:137427";
    const ZIMMER: &str = "tmdb:person:947";
    const DEAKINS: &str = "tmdb:person:151";
    const LEGENDARY: &str = "tmdb:company:923";
    const DUNE: &str = "tmdb:collection:726871";

    /// Arrival, Blade Runner 2049, Dune, Dune: Part Two, and an unrelated
    /// film, with the Wave 3A roles a TMDb hydration writes.
    async fn seed(db: &VelvetDb) -> HashMap<&'static str, i64> {
        let films = [
            (329865, "Arrival", 2016),
            (335984, "Blade Runner 2049", 2017),
            (438631, "Dune", 2021),
            (693134, "Dune: Part Two", 2024),
            (120, "The Fellowship of the Ring", 2001),
        ];
        let works: Vec<WorkEvidence> = films.iter().map(|(id, t, y)| film_ev(*id, t, *y)).collect();
        let mut credits = Vec::new();
        for (id, _, _) in &films[..4] {
            credits.push(credit(
                *id,
                CreditRole::Director,
                VILLENEUVE,
                "Denis Villeneuve",
                0,
            ));
        }
        credits.push(credit(
            335984,
            CreditRole::Composer,
            ZIMMER,
            "Hans Zimmer",
            0,
        ));
        credits.push(credit(
            438631,
            CreditRole::Composer,
            ZIMMER,
            "Hans Zimmer",
            0,
        ));
        credits.push(credit(
            693134,
            CreditRole::Composer,
            ZIMMER,
            "Hans Zimmer",
            0,
        ));
        credits.push(credit(
            335984,
            CreditRole::Cinematographer,
            DEAKINS,
            "Roger Deakins",
            0,
        ));
        credits.push(credit(
            438631,
            CreditRole::Studio,
            LEGENDARY,
            "Legendary Pictures",
            0,
        ));
        credits.push(credit(
            693134,
            CreditRole::Studio,
            LEGENDARY,
            "Legendary Pictures",
            0,
        ));
        credits.push(credit(
            438631,
            CreditRole::Collection,
            DUNE,
            "Dune Collection",
            0,
        ));
        credits.push(credit(
            693134,
            CreditRole::Collection,
            DUNE,
            "Dune Collection",
            0,
        ));
        // A one-off composer: never a connection (fewer than two titles).
        credits.push(credit(
            329865,
            CreditRole::Composer,
            "tmdb:person:1",
            "Jóhann Jóhannsson",
            0,
        ));
        // Writers and cast stay in the graph but never get a searchable name.
        credits.push(credit(
            438631,
            CreditRole::Writer,
            "tmdb:person:2",
            "Eric Roth",
            1,
        ));
        let report = db
            .import_evidence("tmdb", &works, &credits, &[])
            .await
            .unwrap();
        assert_eq!(report.created, 5);
        assert_eq!(report.edges as usize, credits.len());
        let mut ids = HashMap::new();
        for (id, title, _) in films {
            let wid = db
                .resolve_work_id("tmdb", "movie", &id.to_string(), None)
                .await
                .unwrap()
                .unwrap();
            ids.insert(title, wid);
        }
        ids
    }

    #[tokio::test]
    async fn detail_connections_keep_high_signal_roles_in_fixed_order() {
        let (db, path) = open("w3a-connections").await;
        let ids = seed(&db).await;

        let dune2 = db.work_connections(ids["Dune: Part Two"]).await.unwrap();
        let got: Vec<(ConnectionRole, &str, u32, &str)> = dune2
            .iter()
            .map(|c| (c.role, c.name.as_str(), c.titles, c.caption.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (
                    ConnectionRole::DirectedBy,
                    "Denis Villeneuve",
                    4,
                    "DIRECTED BY"
                ),
                (ConnectionRole::ScoredBy, "Hans Zimmer", 3, "MUSIC BY"),
                (
                    ConnectionRole::ProducedBy,
                    "Legendary Pictures",
                    2,
                    "STUDIO"
                ),
                (
                    ConnectionRole::InCollection,
                    "Dune Collection",
                    2,
                    "PART OF"
                ),
            ]
        );

        // Arrival: the composer has one known title, so only the director
        // survives; a provider count lifts him onto the strip.
        let arrival = db.work_connections(ids["Arrival"]).await.unwrap();
        assert_eq!(arrival.len(), 1);
        assert_eq!(arrival[0].role, ConnectionRole::DirectedBy);
        db.set_entity_provider_titles(
            EdgeNodeKind::Person,
            "tmdb:person:1",
            "Jóhann Jóhannsson",
            14,
        )
        .await
        .unwrap();
        let arrival = db.work_connections(ids["Arrival"]).await.unwrap();
        assert_eq!(
            arrival
                .iter()
                .map(|c| (c.role, c.titles))
                .collect::<Vec<_>>(),
            [
                (ConnectionRole::DirectedBy, 4),
                (ConnectionRole::ScoredBy, 14)
            ]
        );

        // Cinematographers never take a strip slot.
        let br = db.work_connections(ids["Blade Runner 2049"]).await.unwrap();
        assert!(br.iter().all(|c| c.role != ConnectionRole::ShotBy));
        assert!(
            db.work_connections(ids["The Fellowship of the Ring"])
                .await
                .unwrap()
                .is_empty()
        );
        cleanup(&path);
    }

    #[tokio::test]
    async fn connection_members_pick_the_dominant_role_and_respect_an_explicit_one() {
        let (db, path) = open("w3a-members").await;
        let ids = seed(&db).await;
        let wall = db
            .connection_members(EdgeNodeKind::Person, VILLENEUVE, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (wall.role, wall.name.as_str()),
            (ConnectionRole::DirectedBy, "Denis Villeneuve")
        );
        let mut got: Vec<i64> = wall.works.iter().map(|w| w.work_id).collect();
        got.sort_unstable();
        let mut want = vec![
            ids["Arrival"],
            ids["Blade Runner 2049"],
            ids["Dune"],
            ids["Dune: Part Two"],
        ];
        want.sort_unstable();
        assert_eq!(got, want);

        let deakins = db
            .connection_members(EdgeNodeKind::Person, DEAKINS, Some(ConnectionRole::ShotBy))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(deakins.works.len(), 1);
        // A studio role on a person is a mismatch, and unknown nodes are None.
        assert!(
            db.connection_members(
                EdgeNodeKind::Person,
                VILLENEUVE,
                Some(ConnectionRole::ProducedBy)
            )
            .await
            .unwrap()
            .is_none()
        );
        assert!(
            db.connection_members(EdgeNodeKind::Person, "tmdb:person:999999", None)
                .await
                .unwrap()
                .is_none()
        );
        cleanup(&path);
    }

    #[tokio::test]
    async fn recall_jumps_to_entities_and_their_works_and_skips_spoiler_tags() {
        let (db, path) = open("w3a-recall").await;
        let ids = seed(&db).await;

        let hits = db.recall("villeneuve", 12).await.unwrap();
        let lead = &hits.entities[0];
        assert_eq!(
            lead.label,
            "Director \u{b7} Denis Villeneuve \u{2014} 4 titles"
        );
        assert_eq!(lead.id, VILLENEUVE);
        assert_eq!(hits.works.len(), 4, "his films follow the hop");
        assert!(hits.works.iter().all(|w| w.via == RecallVia::Entity));
        // Newest first.
        assert_eq!(hits.works[0].work.work_id, ids["Dune: Part Two"]);

        let hits = db.recall("deakins", 12).await.unwrap();
        assert_eq!(hits.entities[0].role, ConnectionRole::ShotBy);
        assert_eq!(
            hits.entities[0].label,
            "Cinematographer \u{b7} Roger Deakins"
        );
        let hits = db.recall("legend", 12).await.unwrap();
        assert_eq!(hits.entities[0].label, "Studio \u{b7} Legendary Pictures");
        let hits = db.recall("hans zim", 12).await.unwrap();
        assert_eq!(hits.entities[0].id, ZIMMER);
        // Writers have no searchable name.
        assert!(
            db.recall("eric roth", 12)
                .await
                .unwrap()
                .entities
                .is_empty()
        );

        // Title matches lead, then entity works.
        let hits = db.recall("dune", 12).await.unwrap();
        assert!(matches!(hits.works[0].via, RecallVia::Title(_)));
        assert_eq!(hits.entities[0].id, DUNE);
        assert_eq!(hits.entities[0].label, "Collection \u{b7} Dune Collection");

        // Spoiler-safe tags only.
        let fellowship = ids["The Fellowship of the Ring"];
        db.upsert_work_tags(
            fellowship,
            &[
                WorkTag {
                    work_id: fellowship,
                    tag_slug: "found-family".into(),
                    tag_name: "Found Family".into(),
                    category: None,
                    rank: 90,
                    is_spoiler: false,
                },
                WorkTag {
                    work_id: fellowship,
                    tag_slug: "wizard-falls".into(),
                    tag_name: "Wizard Falls".into(),
                    category: None,
                    rank: 95,
                    is_spoiler: true,
                },
            ],
        )
        .await
        .unwrap();
        let hits = db.recall("found fam", 12).await.unwrap();
        assert_eq!(hits.works.len(), 1);
        assert_eq!(
            (hits.works[0].work.work_id, hits.works[0].via),
            (fellowship, RecallVia::Tag)
        );
        assert!(
            db.recall("wizard falls", 12)
                .await
                .unwrap()
                .works
                .is_empty()
        );
        let other = VelvetDb::open(&path).await.unwrap();
        for query in [
            "Villeneuve",
            "Denis Vi",
            "denisvilleneuve",
            "deakins",
            "legend",
            "dune",
            "found fam",
            "wizard falls",
            "!?",
        ] {
            for limit in [0, 1, 3, 12] {
                assert_eq!(
                    other.recall(query, limit).await.unwrap(),
                    db.recall_sql(query, limit).await.unwrap(),
                    "{query}/{limit}"
                );
            }
        }
        db.set_entity_provider_titles(EdgeNodeKind::Person, VILLENEUVE, "Denis Villeneuve", 42)
            .await
            .unwrap();
        let hops = other.recall("villeneuve", 12).await.unwrap().entities;
        assert_eq!(hops[0].titles, 42);
        cleanup(&path);
    }

    #[tokio::test]
    async fn names_backfill_from_existing_edges_on_open() {
        let (db, path) = open("w3a-backfill").await;
        let w = new_work(&db, EntityKind::Movie, WorkDomain::Movie, "Sicario", None).await;
        let mut edge = EntityEdge::new(
            EdgeNodeKind::Work,
            w.to_string(),
            EdgeKind::DirectedBy,
            EdgeNodeKind::Person,
            VILLENEUVE,
        );
        edge.metadata = serde_json::json!({"provenance": "tmdb", "name": "Denis Villeneuve"});
        db.upsert_edge(&edge).await.unwrap();
        {
            let conn = db.conn.lock().await;
            conn.execute("DELETE FROM entity_names", ()).await.unwrap();
            conn.execute("DELETE FROM entity_name_tokens", ())
                .await
                .unwrap();
        }
        drop(db);
        let db = VelvetDb::open(&path).await.unwrap();
        assert_eq!(
            db.entity_name(EdgeNodeKind::Person, VILLENEUVE)
                .await
                .unwrap(),
            Some(("Denis Villeneuve".to_string(), 0))
        );
        assert_eq!(db.recall("denis", 5).await.unwrap().entities.len(), 1);
        cleanup(&path);
    }

    #[tokio::test]
    async fn recall_answers_a_large_graph_in_under_50ms() {
        let (db, path) = open("w3a-recall-perf").await;
        let n: i64 = if cfg!(debug_assertions) { 600 } else { 3_000 };
        {
            let conn = db.conn.lock().await;
            conn.execute("BEGIN", ()).await.unwrap();
            for id in 1..=n {
                let title = format!("Feature {id}");
                conn.execute(
                    "INSERT INTO works (work_id, entity_kind, domain, canonical_title, sort_title, updated_at) \
                     VALUES (?1, 'movie', 'movie', ?2, ?3, 'now')",
                    (id, title.clone(), sort_title_for(&title)),
                )
                .await
                .unwrap();
                let person = format!("tmdb:person:{}", id % 97);
                conn.execute(
                    "INSERT INTO entity_edges (src_kind, src_id, edge_kind, dst_kind, dst_id) VALUES ('work', ?1, 'directed_by', 'person', ?2)",
                    (id.to_string(), person.clone()),
                )
                .await
                .unwrap();
                reindex_tokens(&conn, id).await.unwrap();
                if id <= 97 {
                    graph::tx_upsert_entity_name(
                        &conn,
                        EdgeNodeKind::Person,
                        &person,
                        &format!("Director Number{id}"),
                    )
                    .await
                    .unwrap();
                }
            }
            conn.execute("COMMIT", ()).await.unwrap();
        }
        let _ = db.recall("director", 12).await.unwrap();
        let queries = [
            "director number4",
            "feature 12",
            "number9",
            "featu",
            "dir",
            "villeneuve",
        ];
        let mut samples = Vec::new();
        for _ in 0..3 {
            for q in queries {
                let started = Instant::now();
                let hits = db.recall(q, 12).await.unwrap();
                let took = started.elapsed();
                samples.push(took);
                if std::env::var_os("F1_SEARCH_DEBUG").is_some() {
                    println!("  recall {q:?}: {took:?}");
                }
                assert!(hits.works.len() <= 12 && hits.entities.len() <= MAX_RECALL_HOPS);
                if q != "villeneuve" {
                    assert!(
                        !hits.works.is_empty() || !hits.entities.is_empty(),
                        "{q} recalled nothing"
                    );
                }
            }
        }
        samples.sort();
        let p95 = samples[samples.len() * 95 / 100];
        println!(
            "recall over {n} works + {n} credit edges: p50={:?} p95={p95:?} max={:?}",
            samples[samples.len() / 2],
            samples.last().unwrap()
        );
        if std::env::var_os("VELVET_PERF_GATES").is_some() {
            assert!(p95.as_millis() < 50, "recall p95 {p95:?}");
        }
        cleanup(&path);
    }
}

/// The original one-item-at-a-time adapter/local identity rules, used as the
/// reference for [`VelvetDb::resolve_identities`].
async fn reference_identity(db: &VelvetDb, q: &IdentityQuery) -> IdentityMatch {
    let mut work = None;
    if let Some(tmdb) = q.tmdb {
        work = db
            .resolve_work_id("tmdb", q.entity, &tmdb.to_string(), q.hint)
            .await
            .unwrap();
    }
    if let Some(imdb) = q.imdb.as_deref() {
        let imdb_work = db
            .resolve_work_id("imdb", q.entity, imdb, q.hint)
            .await
            .unwrap();
        if work.is_some() && imdb_work.is_some() && work != imdb_work {
            return IdentityMatch {
                conflict: true,
                ..IdentityMatch::default()
            };
        }
        work = work.or(imdb_work);
    }
    if work.is_none()
        && let Some(tvdb) = q.tvdb
    {
        work = db
            .resolve_work_id("tvdb", q.entity, &tvdb.to_string(), q.hint)
            .await
            .unwrap();
    }
    if work.is_none() && q.tmdb.is_none() && q.imdb.is_none() {
        let found = db
            .local_title_works(&q.title, q.domain, q.year)
            .await
            .unwrap();
        if found.len() == 1 {
            work = Some(found[0]);
        }
    }
    let mut tmdb = q.tmdb;
    let mut imdb = q.imdb.clone();
    if let Some(wid) = work {
        let aliases = db.get_aliases_for_work(wid).await.unwrap();
        let unambiguous = |ns: &str| {
            let mut ids = aliases
                .iter()
                .filter(|a| {
                    a.namespace == ns
                        && a.entity_kind == q.entity
                        && a.span.is_none()
                        && a.state == velvet_proto::works::AliasState::Confirmed
                })
                .map(|a| a.external_id.as_str());
            let first = ids.next()?;
            ids.all(|id| id == first).then_some(first)
        };
        tmdb = tmdb
            .or_else(|| unambiguous("tmdb").and_then(|s| s.parse().ok().filter(|&n: &i64| n > 0)));
        if imdb.is_none() {
            imdb = unambiguous("imdb").map(str::to_owned);
        }
    }
    IdentityMatch {
        work_id: work,
        tmdb,
        imdb,
        conflict: false,
    }
}

#[tokio::test]
async fn batched_identity_resolution_matches_per_item_rules() {
    let (db, path) = open("batched-identity").await;
    let mut film = WorkRecord::new(EntityKind::Movie, WorkDomain::Movie, "Bench Film");
    film.year = Some(2001);
    let film = db.create_work(&film).await.unwrap();
    let other = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Other Film",
        None,
    )
    .await;
    let twin_a = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Twin Title",
        None,
    )
    .await;
    let _twin_b = new_work(
        &db,
        EntityKind::Movie,
        WorkDomain::Movie,
        "Twin Title",
        None,
    )
    .await;
    let show = new_work(&db, EntityKind::Series, WorkDomain::Tv, "Bench Show", None).await;
    let cour1 = new_work(
        &db,
        EntityKind::Cour,
        WorkDomain::Anime,
        "Bench Anime",
        Some(12),
    )
    .await;
    let cour2 = new_work(
        &db,
        EntityKind::Cour,
        WorkDomain::Anime,
        "Bench Anime 2",
        Some(12),
    )
    .await;
    let span = |s, a, b| {
        Some(AliasSpan {
            season: Some(s),
            ep_start: Some(a),
            ep_end: Some(b),
            work_ep_start: None,
        })
    };
    let mut spanned1 = EntityAlias::new("tmdb", "tv", "900", cour1);
    spanned1.span = span(1, 1, 12);
    let mut spanned2 = EntityAlias::new("tmdb", "tv", "900", cour2);
    spanned2.span = span(2, 1, 12);
    let mut proposed = EntityAlias::new("imdb", "movie", "tt0000777", other);
    proposed.state = velvet_proto::works::AliasState::Proposed;
    futures_lite(
        &db,
        &[
            EntityAlias::new("tmdb", "movie", "500", film),
            EntityAlias::new("imdb", "movie", "tt0000500", film),
            EntityAlias::new("imdb", "movie", "tt0000999", other),
            proposed,
            EntityAlias::new("tmdb", "movie", "501", twin_a),
            EntityAlias::new("tmdb", "tv", "700", show),
            EntityAlias::new("tvdb", "tv", "800", show),
            EntityAlias::new("imdb", "tv", "tt0000700", show),
            spanned1,
            spanned2,
        ],
    )
    .await;

    let q = |entity: &'static str,
             domain: &'static str,
             tmdb: Option<i64>,
             imdb: Option<&str>,
             tvdb: Option<i64>,
             title: &str,
             year: Option<i64>,
             hint: Option<(u16, u32)>| IdentityQuery {
        entity,
        domain,
        tmdb,
        imdb: imdb.map(str::to_owned),
        tvdb,
        title: title.into(),
        year,
        hint: hint.map(|(s, e)| EpisodeHint::new(Some(s), Some(e))),
    };
    let base = vec![
        q(
            "movie",
            "movie",
            Some(500),
            None,
            None,
            "Whatever",
            None,
            None,
        ),
        q(
            "movie",
            "movie",
            None,
            Some("TT0000500"),
            None,
            "Whatever",
            None,
            None,
        ),
        q(
            "movie",
            "movie",
            Some(500),
            Some("tt0000999"),
            None,
            "Bench Film",
            None,
            None,
        ),
        q(
            "movie",
            "movie",
            Some(500),
            Some("tt0000500"),
            None,
            "Bench Film",
            None,
            None,
        ),
        q(
            "movie",
            "movie",
            None,
            None,
            None,
            "Bench Film",
            Some(2001),
            None,
        ),
        q(
            "movie",
            "movie",
            None,
            None,
            None,
            "Bench Film",
            Some(1999),
            None,
        ),
        q("movie", "movie", None, None, None, "Twin Title", None, None),
        q(
            "movie",
            "movie",
            None,
            Some("tt0000777"),
            None,
            "Other Film",
            None,
            None,
        ),
        q(
            "movie",
            "movie",
            Some(999_999),
            None,
            None,
            "Bench Film",
            Some(2001),
            None,
        ),
        q(
            "tv",
            "tv",
            Some(700),
            None,
            None,
            "Bench Show",
            None,
            Some((1, 1)),
        ),
        q("tv", "tv", None, None, Some(800), "Nope", None, None),
        q("tv", "tv", Some(123), None, Some(800), "Nope", None, None),
        q(
            "tv",
            "anime",
            Some(900),
            None,
            None,
            "Bench Anime",
            None,
            Some((2, 3)),
        ),
        q(
            "tv",
            "anime",
            Some(900),
            None,
            None,
            "Bench Anime",
            None,
            Some((1, 5)),
        ),
        q(
            "tv",
            "anime",
            Some(900),
            None,
            None,
            "Bench Anime",
            None,
            None,
        ),
        q(
            "movie",
            "movie",
            Some(700),
            None,
            None,
            "Bench Show",
            None,
            None,
        ),
    ];
    // Repeat past one lock chunk to cover chunking and in-chunk dedup.
    let queries: Vec<_> = base.iter().cycle().take(base.len() * 40).cloned().collect();
    let batched = db.resolve_identities(&queries).await.unwrap();
    assert_eq!(batched.len(), queries.len());
    for (q, got) in queries.iter().zip(&batched) {
        assert_eq!(got, &reference_identity(&db, q).await, "{q:?}");
    }
    assert_eq!(batched[0].work_id, Some(film));
    assert_eq!(
        batched[1].tmdb,
        Some(500),
        "imdb hit fills tmdb from the confirmed alias"
    );
    assert!(batched[2].conflict);
    assert_eq!(batched[4].work_id, Some(film));
    assert_eq!(batched[6].work_id, None, "ambiguous title never guesses");
    assert_eq!(batched[10].work_id, Some(show));
    assert_eq!(batched[12].work_id, Some(cour2));
    cleanup(&path);
}
