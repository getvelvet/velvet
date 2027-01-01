//! Offline fixtures shared between the interactive resolver and Radar.
use super::*;
use crate::local::inventory_tests::{generations, monitor};
use crate::season::radar::{
    self as evidence,
    tests::{brain, disk, publish, request},
};
use std::collections::BTreeMap;
use velvet_db::adapters::AdapterUnit;
use velvet_plugins::AdapterSecret;
use velvet_proto::{
    AliasSpan, EntityAlias, EntityKind, WorkDomain, WorkRecord, WorkStatus, radar::Mode,
};

const ADAPTER: &str = "den";

fn configure(state: &BrainState) -> (AdapterSecret, AdapterScope) {
    configure_as(state, AdapterKind::Jellyfin)
}

fn configure_as(state: &BrainState, kind: AdapterKind) -> (AdapterSecret, AdapterScope) {
    let secret = AdapterSecret {
        kind,
        url: "https://fixture.invalid".into(),
        enabled: true,
        ..Default::default()
    };
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), secret.clone())].into());
    let scope = AdapterScope {
        library_entries: vec![],
        adapter_id: ADAPTER.into(),
        kind: kind.as_str().into(),
        server_id: None,
        server_name: None,
        server_version: None,
        status: "ok".into(),
        last_sync_at: Some(Utc::now().to_rfc3339()),
        sync_ms: None,
        item_count: 0,
        matched_count: 0,
        unmatched_count: 0,
        libraries: vec![],
        last_error: None,
        scope_key: super::super::compute_scope_key(&secret),
    };
    (secret, scope)
}

fn item(state: &BrainState, key: &str, unit: u16) -> AdapterItemUpdate {
    let fixture = disk(unit);
    let file = fixture.file;
    let uid = state.adapters.mint_item_uid(ADAPTER, key);
    let variant = state.adapters.mint_variant_uid(ADAPTER, "video", key);
    let facts_hash = super::super::variant_facts_hash(&variant, "original");
    AdapterItemUpdate {
        item: AdapterItem {
            videos: Vec::new(),
            certification: None,
            library_keys: vec![],
            item_uid: uid.clone(),
            adapter_id: ADAPTER.into(),
            upstream_id: key.into(),
            parent_upstream_id: None,
            media_kind: file.media_kind.clone(),
            title: file.title.clone(),
            norm_title: "story".into(),
            year: file.year,
            overview: String::new(),
            genres: vec![],
            runtime_mins: None,
            tmdb_id: file.tmdb_id,
            imdb_id: file.imdb_id.clone(),
            tvdb_id: None,
            work_id: None,
            match_state: 1,
            poster_path: None,
            backdrop_path: None,
            landscape_path: None,
            clearlogo_path: None,
            poster_has_title: false,
            art_tag: None,
            date_added: None,
            missing_since: None,
        },
        units: fixture
            .units
            .iter()
            .map(|u| AdapterUnit {
                season: u.season,
                episode: u.episode,
                abs_episode: u.abs_episode,
            })
            .collect(),
        variants: vec![AdapterVariantUpdate {
            variant: AdapterVariant {
                variant_uid: variant,
                item_uid: uid,
                adapter_id: ADAPTER.into(),
                locator_kind: "video".into(),
                locator_value: key.into(),
                filename: crate::local::filename(&file).into(),
                container: Some("mkv".into()),
                size_bytes: file.revision.size_bytes,
                duration_ms: Some(1_500_000),
                bitrate_bps: None,
                revision: "original".into(),
                facts_hash,
                missing_since: None,
            },
            sidecars: vec![],
            facts: None,
        }],
    }
}

const FRENCH: &str = r#"[{"track_idx":2,"codec":"srt","lang":"fr"}]"#;
const ENGLISH: &str = r#"[{"track_idx":2,"codec":"srt","lang":"en"}]"#;

fn movie_with_tracks(state: &BrainState, key: &str) -> AdapterItemUpdate {
    let mut row = item(state, key, 0);
    let mut facts = disk(0).facts.unwrap();
    facts
        .info_hash
        .clone_from(&row.variants[0].variant.facts_hash);
    facts.sub_tracks_json = FRENCH.into();
    row.variants[0].facts = Some(facts);
    row
}

async fn index(
    state: &BrainState,
    scope: &AdapterScope,
    rows: &[AdapterItemUpdate],
) -> Result<(), AdapterError> {
    let items = rows.iter().map(|r| r.item.item_uid.clone()).collect();
    let variants = rows
        .iter()
        .flat_map(|r| &r.variants)
        .map(|v| v.variant.variant_uid.clone())
        .collect();
    let mut publication = Publication::begin(state, ADAPTER, Trigger::Requested).await?;
    publication.catalog = Some(fixture_catalog(publication.runtime.secret.kind));
    let lock = state.adapters.publish_lock(ADAPTER);
    let _guard = lock.lock().await;
    publication.success(scope, rows, &items, &variants).await
}

fn fixture_catalog(kind: AdapterKind) -> CatalogIdentity {
    match kind {
        AdapterKind::Webdav => CatalogIdentity::Webdav,
        _ => CatalogIdentity::Server {
            id: "fixture".into(),
            user: (kind == AdapterKind::Jellyfin).then(|| "viewer".into()),
        },
    }
}

async fn fail_catalog(state: &BrainState) {
    let mut publication = Publication::begin(state, ADAPTER, Trigger::Requested)
        .await
        .unwrap();
    publication.catalog = Some(fixture_catalog(publication.runtime.secret.kind));
    publication
        .failure(
            "unreachable",
            "catalog unavailable",
            &AdapterError::Status(503),
            true,
        )
        .await;
}

#[tokio::test]
async fn empty_picker_retries_only_the_copy_matching_the_gathered_imdb_id() {
    use crate::preflight::budget::Priority;
    use crate::season::Mode as Planning;
    use std::sync::Arc;

    // Without local roots or scrapers a sparse TMDb card still hydrates.
    let dir = tempfile::tempdir().unwrap();
    let config = crate::BrainConfig {
        data_dir: dir.path().join("data"),
        plugins_dir: dir.path().join("plugins"),
        secrets_path: dir.path().join("no-config"),
        builtin_scrapers: false,
        update_check: false,
        prewarm_artwork: false,
        ..Default::default()
    };
    let state = Arc::new(BrainState::new(config, Default::default()).await.unwrap());
    let (_, scope) = configure(&state);
    let mut right = item(&state, "imdb-only", 0);
    let mut wrong = item(&state, "conflict", 0);
    let mut card = crate::adapters::media_item_from_adapter(&right.item, Default::default());
    state.db.upsert_catalog_item(&card).await.unwrap();
    state
        .db
        .kv_set("hydrated:movie:4321", crate::HYDRATION_MARKER_WITH_IMDB)
        .await
        .unwrap();
    right.item.tmdb_id = None;
    wrong.item.imdb_id = Some("tt9999999".into());
    let uid = right.variants[0].variant.variant_uid.clone();
    index(&state, &scope, &[right, wrong]).await.unwrap();
    let mut req = request(0);
    req.ids.imdb = None;
    let healthy = state.resolve_streams(req.clone()).await.unwrap();
    assert_eq!(healthy.candidates.len(), 1);
    assert_eq!(healthy.candidates[0].id, format!("adapter:{uid}"));
    fail_catalog(&state).await;

    for (priority, planning) in [
        (Priority::Background, Planning::Picker),
        (Priority::Interactive, Planning::Off),
    ] {
        let result = state
            .resolve_streams_with_priority(req.clone(), None, priority, planning)
            .await
            .unwrap();
        assert!(result.candidates.is_empty());
    }
    // A second lookup of the catalog after ranking would pick the wrong file.
    card.ids.imdb = Some("tt9999999".into());
    let retry = state
        .resolve_ranked(
            req,
            None,
            Priority::Interactive,
            Planning::Picker,
            || async {
                state.db.upsert_catalog_item(&card).await.unwrap();
            },
        )
        .await
        .unwrap();
    assert_eq!(retry.candidates.len(), 1);
    assert_eq!(retry.candidates[0].id, healthy.candidates[0].id);
    assert_eq!(retry.candidates[0].veto, 0);
    assert!(retry.candidates[0].veto_line.is_some());
    assert!(retry.auto_play.is_none());
    assert_eq!(retry.auto_fallback_indices, Some(vec![]));
    assert!(
        state
            .adapters
            .load_source(&state.db, &uid)
            .await
            .unwrap()
            .is_none()
    );
    let chosen = state
        .adapters
        .load_selection(&state.db, &uid, true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chosen.variant_uid, uid);
    assert_eq!(chosen.revision, "original");
}

#[tokio::test]
async fn failed_identity_probes_revoke_manual_retry_until_a_successful_sync() {
    // Fail the Plex root, both Jellyfin system-info paths, and the WebDAV
    // root PROPFIND with the same status as the earlier catalog outage.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app =
        axum::Router::new().fallback(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for kind in [
        AdapterKind::Plex,
        AdapterKind::Jellyfin,
        AdapterKind::Webdav,
    ] {
        let (_dir, state) = brain().await;
        let (mut config, mut scope) = configure_as(&state, kind);
        config.url = format!("http://{addr}/");
        config.allow_private_network = true;
        config.token = Some("fixture".into());
        scope.scope_key = crate::adapters::compute_scope_key(&config);
        state
            .adapters
            .replace_configs(&[(ADAPTER.into(), config)].into());
        let rows = [item(&state, "film", 0)];
        let uid = &rows[0].variants[0].variant.variant_uid;
        index(&state, &scope, &rows).await.unwrap();
        fail_catalog(&state).await;
        let req = request(0);
        let retry = || state.retained_adapter_candidates(&req);
        assert_eq!(retry().await.unwrap().len(), 1);
        assert_eq!(
            sync_adapter(&state, ADAPTER).await.unwrap_err(),
            AdapterError::Status(503)
        );
        assert!(retry().await.unwrap().is_empty());
        assert!(
            state
                .adapters
                .load_selection(&state.db, uid, true)
                .await
                .unwrap()
                .is_none()
        );
        fail_catalog(&state).await;
        assert!(retry().await.unwrap().is_empty());

        index(&state, &scope, &rows).await.unwrap();
        fail_catalog(&state).await;
        state.adapters.describe_all(&state.db, false).await;
        assert_eq!(retry().await.unwrap().len(), 1);
        state.adapters.describe_all(&state.db, true).await;
        assert!(retry().await.unwrap().is_empty());
        fail_catalog(&state).await;
        assert!(retry().await.unwrap().is_empty());
    }
    server.abort();
}

#[tokio::test]
async fn changed_identity_retires_manual_retry_before_a_stalled_catalog_or_cancellation() {
    use axum::Json;
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::Notify;

    for (kind, id, user, expected) in [
        (AdapterKind::Jellyfin, "other", "viewer", false),
        (AdapterKind::Jellyfin, "fixture", "other", false),
        (AdapterKind::Plex, "other", "", false),
        (AdapterKind::Jellyfin, "fixture", "viewer", true),
        (AdapterKind::Plex, "fixture", "", true),
    ] {
        let page = Arc::new(Notify::new());
        let signal = Arc::clone(&page);
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let signal = Arc::clone(&signal);
            async move {
                match uri.path() {
                    "/" => Json(json!({"MediaContainer":{"machineIdentifier":id}})),
                    "/library/sections" => Json(json!({"MediaContainer":{"Directory":[
                        {"key":"1","type":"movie","title":"Film"}
                    ]}})),
                    "/System/Info" => Json(json!({"Id":id})),
                    "/Users/Me" => Json(json!({"Id":user})),
                    path if path.ends_with("/Views") => Json(json!({"Items":[]})),
                    path if path.ends_with("/Items") || path.ends_with("/all") => {
                        signal.notify_one();
                        std::future::pending().await
                    }
                    path => panic!("unexpected catalog route {path}"),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (_dir, state) = brain().await;
        let (mut config, mut scope) = configure_as(&state, kind);
        config.url = format!("http://{addr}/");
        config.allow_private_network = true;
        config.token = Some("fixture".into());
        scope.scope_key = crate::adapters::compute_scope_key(&config);
        state
            .adapters
            .replace_configs(&[(ADAPTER.into(), config)].into());
        let rows = [item(&state, "film", 0)];
        let uid = &rows[0].variants[0].variant.variant_uid;
        let selectable = || async {
            state
                .adapters
                .load_selection(&state.db, uid, true)
                .await
                .unwrap()
                .is_some()
        };
        index(&state, &scope, &rows).await.unwrap();
        fail_catalog(&state).await;
        assert!(selectable().await);
        {
            let crawl = sync_adapter(&state, ADAPTER);
            tokio::pin!(crawl);
            tokio::select! {
                res = &mut crawl => panic!("crawl unexpectedly completed: {res:?}"),
                _ = page.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("no catalog page for {kind:?}"),
            }
            assert_eq!(
                selectable().await,
                expected,
                "{kind:?} {id} {user} while waiting"
            );
        }
        assert_eq!(
            selectable().await,
            expected,
            "{kind:?} {id} {user} after cancellation"
        );
        fail_catalog(&state).await;
        assert_eq!(
            selectable().await,
            expected,
            "another failure cannot revive a revoked copy"
        );
        server.abort();
    }
}

#[tokio::test]
async fn a_late_user_probe_cannot_revoke_the_next_publication() {
    use axum::{Json, extract::State};
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::Notify;

    let waiting = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let (signal, release) = (waiting.clone(), resume.clone());
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let (signal, release) = (signal.clone(), release.clone());
        async move {
            match uri.path() {
                "/System/Info" => Json(json!({"Id":"fixture"})),
                "/Users/Me" => {
                    signal.notify_one();
                    release.notified().await;
                    Json(json!({"Id":"other-viewer"}))
                }
                path if path.ends_with("/Views") => Json(json!({"Items":[]})),
                path => panic!("unexpected diagnostic path {path}"),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (_dir, state) = brain().await;
    let (mut config, mut scope) = configure(&state);
    config.url = format!("http://{addr}/");
    config.allow_private_network = true;
    config.token = Some("fixture".into());
    scope.scope_key = crate::adapters::compute_scope_key(&config);
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), config)].into());
    let rows = [item(&state, "film", 0)];
    let uid = &rows[0].variants[0].variant.variant_uid;
    index(&state, &scope, &rows).await.unwrap();
    let probe = state.adapters.describe_all(&state.db, true);
    tokio::pin!(probe);
    tokio::select! {
        _ = &mut probe => panic!("probe should be waiting for the old user"),
        _ = waiting.notified() => {},
        _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("no user lookup"),
    }
    // A new successful sync using this same configured runtime wins over
    // both the old probe's intermediate observation and its final reply.
    index(&state, &scope, &rows).await.unwrap();
    resume.notify_one();
    probe.await;
    fail_catalog(&state).await;
    assert!(
        state
            .adapters
            .load_selection(&state.db, uid, true)
            .await
            .unwrap()
            .is_some()
    );

    // A new explicit Check of the saved connection observes the changed
    // user again. This time it is authoritative for the latest publication.
    resume.notify_one();
    let Ok(Json(result)) = crate::adapters::validate_adapter(
        State(state.clone()),
        Ok(Json(velvet_proto::SetupAdapterValidateRequest {
            id: Some(ADAPTER.to_owned()),
            ..Default::default()
        })),
    )
    .await
    else {
        panic!("saved adapter check failed")
    };
    assert!(result.valid);
    assert!(
        state
            .adapters
            .load_selection(&state.db, uid, true)
            .await
            .unwrap()
            .is_none()
    );
    server.abort();
}

#[tokio::test]
async fn changed_credentials_or_server_require_a_fresh_publication_before_retry() {
    let (_dir, state) = brain().await;
    let (mut config, scope) = configure(&state);
    let rows = [item(&state, "film", 0)];
    let uid = &rows[0].variants[0].variant.variant_uid;
    let can_choose = || async {
        state
            .adapters
            .load_selection(&state.db, uid, true)
            .await
            .unwrap()
            .is_some()
    };
    index(&state, &scope, &rows).await.unwrap();
    // A new token can have the same persisted scope and still change access.
    config.token = Some("fixture".into());
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), config.clone())].into());
    fail_catalog(&state).await;
    assert!(!can_choose().await);

    index(&state, &scope, &rows).await.unwrap();
    fail_catalog(&state).await;
    fail_catalog(&state).await;
    assert!(can_choose().await);
    // A late failure from an older generation cannot revoke the current one.
    let stale = Publication::begin(&state, ADAPTER, Trigger::Requested)
        .await
        .unwrap();
    state.adapters.bump_generation(ADAPTER);
    stale
        .failure("invalid", "oversized probe", &AdapterError::TooLarge, false)
        .await;
    assert!(can_choose().await);
    let mut changed = Publication::begin(&state, ADAPTER, Trigger::Requested)
        .await
        .unwrap();
    changed.catalog = Some(CatalogIdentity::Server {
        id: "replacement".into(),
        user: Some("viewer".into()),
    });
    changed
        .failure(
            "invalid",
            "catalog too large",
            &AdapterError::TooLarge,
            false,
        )
        .await;
    assert!(!can_choose().await);
    fail_catalog(&state).await;
    assert!(!can_choose().await);

    index(&state, &scope, &rows).await.unwrap();
    fail_catalog(&state).await;
    assert!(can_choose().await);
    config.url = "https://replacement.invalid".into();
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), config)].into());
    assert!(!can_choose().await);
    fail_catalog(&state).await;
    assert!(!can_choose().await);
}

#[tokio::test]
async fn server_inventory_invalidates_only_changed_titles_after_commit() {
    let (_dir, state) = brain().await;
    let (_, scope) = configure(&state);
    let ids = ["movie:4321", "movie:7777", "movie:8888", "movie:9999"];
    for id in ids {
        monitor(&state, id, None).await;
    }
    let mut rows = [item(&state, "first", 0), item(&state, "second", 0)];
    rows[1].item.tmdb_id = Some(7777);
    rows[1].item.imdb_id = None;
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(generations(&state, ids).await, [1, 1, 0, 0]);
    rows[0].item.poster_path = Some("poster.webp".into());
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(generations(&state, ids).await, [1, 1, 0, 0]);

    // Failure retains both files. Only the transition out of "ok" changes
    // availability. The same files must wake both monitors on recovery.
    for status in ["unreachable", "invalid"] {
        Publication::begin(&state, ADAPTER, Trigger::Requested)
            .await
            .unwrap()
            .failure(status, "offline", &AdapterError::Network, false)
            .await;
        assert_eq!(generations(&state, ids).await, [2, 2, 0, 0]);
    }
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(generations(&state, ids).await, [3, 3, 0, 0]);

    // The upstream match can change without the video revision changing.
    rows[0].item.tmdb_id = Some(8888);
    rows[0].item.imdb_id = None;
    state.db.set_adapter_sync_failpoint(Some(0));
    assert!(index(&state, &scope, &rows).await.is_err());
    state.db.set_adapter_sync_failpoint(None);
    assert_eq!(generations(&state, ids).await, [3, 3, 0, 0]);
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(generations(&state, ids).await, [4, 3, 1, 0]);
    index(&state, &scope, &rows[..1]).await.unwrap();
    assert_eq!(generations(&state, ids).await, [4, 4, 1, 0]);

    // Simulate a restart with existing rows and no in-memory snapshot.
    state.adapters.replace_configs(&Default::default());
    configure(&state);
    Publication::begin(&state, ADAPTER, Trigger::Requested)
        .await
        .unwrap()
        .failure("invalid", "partial", &AdapterError::InvalidResponse, false)
        .await;
    assert_eq!(generations(&state, ids).await, [4, 4, 2, 0]);
    index(&state, &scope, &rows[..1]).await.unwrap();
    assert_eq!(generations(&state, ids).await, [4, 4, 3, 0]);
}

#[tokio::test]
async fn first_scan_after_restart_detects_reassigned_files_and_sidecars_without_revision_changes() {
    let (_dir, state) = brain().await;
    let (_, scope) = configure(&state);
    let ids = ["movie:4321", "movie:7777", "movie:8888", "movie:9999"];
    for id in ids {
        monitor(&state, id, None).await;
    }
    let mut rows = [
        item(&state, "first", 0),
        item(&state, "second", 0),
        item(&state, "third", 0),
    ];
    rows[1].item.tmdb_id = Some(8888);
    rows[1].item.imdb_id = None;
    rows[1].variants[0]
        .sidecars
        .push(velvet_db::adapters::AdapterSidecar {
            idx: 1,
            locator_value: "fr.srt".into(),
            format: "srt".into(),
            lang: Some("fr".into()),
            forced: false,
            sdh: false,
            is_default: false,
            revision: "v1".into(),
        });
    rows[2].item.tmdb_id = Some(9999);
    rows[2].item.imdb_id = None;
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(generations(&state, ids).await, [1, 0, 1, 1]);
    let restart = || {
        state.adapters.replace_configs(&Default::default());
        configure(&state);
    };
    restart();
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(generations(&state, ids).await, [1, 0, 1, 1]);
    restart();
    rows[0].item.tmdb_id = Some(7777);
    rows[0].item.imdb_id = None;
    rows[1].variants[0].sidecars[0].forced = true;
    rows[2].item.poster_path = Some("new-poster.webp".into());
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(generations(&state, ids).await, [2, 1, 2, 1]);
}

#[tokio::test]
async fn plex_track_corrections_at_fixed_revision_wake_only_the_changed_title() {
    let (_dir, state) = brain().await;
    let (_, scope) = configure_as(&state, AdapterKind::Plex);
    let ids = ["movie:4321", "movie:7777"];
    for id in ids {
        monitor(&state, id, None).await;
    }
    let mut rows = [
        movie_with_tracks(&state, "first"),
        item(&state, "second", 0),
    ];
    rows[1].item.tmdb_id = Some(7777);
    rows[1].item.imdb_id = None;
    let scan = async |rows: &[AdapterItemUpdate], restart: bool, expected: i64| {
        if restart {
            state.adapters.replace_configs(&Default::default());
            configure_as(&state, AdapterKind::Plex);
        }
        index(&state, &scope, rows).await.unwrap();
        assert_eq!(generations(&state, ids).await, [expected, 1]);
    };
    scan(&rows, false, 1).await;
    // Plex's part ID, key, size and duration can all stay fixed while
    // subtitles disappear or their language is corrected.
    for (restart, subtitles, expected) in [
        (false, FRENCH, 1),
        (false, "[]", 2),
        (false, "[]", 2),
        (false, FRENCH, 3),
        (true, FRENCH, 3),
        (true, ENGLISH, 4),
        (true, ENGLISH, 4),
    ] {
        let facts = rows[0].variants[0].facts.as_mut().unwrap();
        facts.probed_at += chrono::Duration::seconds(1);
        facts.sub_tracks_json = subtitles.into();
        scan(&rows, restart, expected).await;
    }
    rows[0].item.poster_path = Some("new.webp".into());
    rows[0].variants[0].facts.as_mut().unwrap().probed_at += chrono::Duration::seconds(1);
    scan(&rows, true, 4).await;
    rows[0].variants[0]
        .facts
        .as_mut()
        .unwrap()
        .audio_tracks_json = r#"[{"track_idx":1,"codec":"aac","lang":"ja","channels":2}]"#.into();
    scan(&rows, false, 5).await;
    rows[0].variants[0].facts.as_mut().unwrap().evidence = 0;
    scan(&rows, true, 6).await;
    rows[0].variants[0].facts.as_mut().unwrap().height = Some(720);
    scan(&rows, false, 7).await;
    rows[0].item.parent_upstream_id = Some("other-edition".into());
    scan(&rows, true, 8).await;
    scan(&rows, false, 8).await;
}

#[tokio::test]
async fn inventory_reflects_the_winning_probe_and_final_variant_once() {
    let (_dir, state) = brain().await;
    let (_, scope) = configure(&state);
    let ids = ["movie:4321"];
    monitor(&state, ids[0], None).await;
    let mut rows = [movie_with_tracks(&state, "first")];
    index(&state, &scope, &rows).await.unwrap();
    let facts = rows[0].variants[0].facts.as_mut().unwrap();
    facts.probed_at -= chrono::Duration::seconds(1);
    facts.sub_tracks_json = "[]".into();
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(generations(&state, ids).await, [1]);

    // Retry the identical correction with a timestamp that can win.
    rows[0].variants[0].facts.as_mut().unwrap().probed_at += chrono::Duration::seconds(2);
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(generations(&state, ids).await, [2]);
    let mut earlier = rows[0].clone();
    earlier.variants[0].facts.as_mut().unwrap().sub_tracks_json = FRENCH.into();
    index(&state, &scope, &[earlier, rows[0].clone()])
        .await
        .unwrap();
    assert_eq!(generations(&state, ids).await, [2]);

    // Omitting a probe leaves the last measured row in place.
    rows[0].variants[0].facts = None;
    index(&state, &scope, &rows).await.unwrap();
    state.adapters.replace_configs(&Default::default());
    configure(&state);
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(generations(&state, ids).await, [2]);
}

#[tokio::test]
async fn reassignment_retires_a_warm_resolve_only_after_commit() {
    let (_dir, state) = brain().await;
    state.plugins.set_builtin_scrapers(false);
    let (_, scope) = configure(&state);
    let mut rows = [item(&state, "first", 0), item(&state, "second", 0)];
    rows[1].item.tmdb_id = Some(7777);
    rows[1].item.imdb_id = None;
    index(&state, &scope, &rows).await.unwrap();
    let resolve = async || {
        let response = state.resolve_streams(request(0)).await.unwrap();
        assert_eq!(response.candidates.len(), 1);
        response.candidates[0].id.clone()
    };
    let first = resolve().await;
    rows[0].item.poster_path = Some("new.webp".into());
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(resolve().await, first);
    assert_eq!(state.prefetch.stats().cache_hits, 1);

    rows[0].item.tmdb_id = Some(7777);
    rows[0].item.imdb_id = None;
    rows[1].item.tmdb_id = Some(4321);
    rows[1].item.imdb_id = Some("tt1004321".into());
    state.db.set_adapter_sync_failpoint(Some(1));
    assert!(index(&state, &scope, &rows).await.is_err());
    state.db.set_adapter_sync_failpoint(None);
    assert_eq!(resolve().await, first);
    assert_eq!(state.prefetch.stats().cache_hits, 2);
    index(&state, &scope, &rows).await.unwrap();
    assert_eq!(
        resolve().await,
        format!("adapter:{}", rows[1].variants[0].variant.variant_uid)
    );
    assert_eq!(state.prefetch.stats().cache_hits, 2);
}

#[tokio::test]
async fn native_cour_resolves_the_same_owned_episode_as_radar_without_scrapers() {
    let (_dir, state) = brain().await;
    state.plugins.set_builtin_scrapers(false);
    let (_, scope) = configure(&state);
    let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
    cour.episode_count = Some(14);
    cour.status = Some(WorkStatus::Finished);
    let work = state.db.create_work(&cour).await.unwrap();
    let mut link = EntityAlias::new("tmdb", "tv", "4321", work);
    link.span = Some(AliasSpan {
        season: Some(1),
        ep_start: Some(13),
        ep_end: Some(26),
        work_ep_start: Some(1),
    });
    state.db.upsert_alias(&link).await.unwrap();
    state
        .db
        .upsert_alias(&EntityAlias::new("anilist", "anime", "70001", work))
        .await
        .unwrap();

    // Both databases allow absolute episode OR season/episode and a match
    // on any one external ID. Neither fallback can overrule the mapping.
    let mut wrong = disk(2);
    wrong.units[0].abs_episode = Some(2);
    let mut conflict = disk(15);
    conflict.units[0].episode = 14;
    conflict.file.rel_path = "Other.S01E14.mkv".into();
    conflict.file.work_id = Some(work + 1);
    let mut mislabeled = disk(13);
    mislabeled.units[0].episode = 14;
    let mut combined = disk(12);
    combined.file.rel_path = "Combined.mkv".into();
    combined.units.extend(disk(14).units);
    publish(&state, &[wrong, disk(14), conflict, mislabeled, combined]).await;
    let mut wrong = item(&state, "wrong", 2);
    wrong.units[0].abs_episode = Some(2);
    let mut conflict = item(&state, "conflict", 14);
    conflict.item.work_id = Some(work);
    conflict.item.tmdb_id = Some(9999);
    let mut mislabeled = item(&state, "mislabeled", 13);
    mislabeled.units[0].episode = 14;
    index(
        &state,
        &scope,
        &[wrong, item(&state, "right", 14), conflict, mislabeled],
    )
    .await
    .unwrap();

    let mut req = request(2);
    req.media_id = "al:70001".into();
    req.kind = MediaKind::Anime;
    req.unit = Some(2);
    req.ids.tmdb = None;
    let obs = evidence::observe(&state, &req, &[2], Mode::Copy)
        .await
        .unwrap();
    assert_eq!(obs.file_count(), 2);
    req.ids.imdb = None;
    for media_id in ["al:70001".into(), format!("work:{work}")] {
        req.media_id = media_id;
        let resolved = state.resolve_streams(req.clone()).await.unwrap();
        assert_eq!(resolved.candidates.len(), 2);
        assert!(resolved.candidates.iter().any(crate::local::is_candidate));
        assert!(
            resolved
                .candidates
                .iter()
                .any(crate::adapters::is_candidate)
        );
        for c in resolved.candidates {
            assert!(c.filename.unwrap().contains("S01E14"));
        }
    }
    for invalid in 0..7 {
        let mut bad = req.clone();
        match invalid {
            0 => bad.work_id = Some(work + 1),
            1 => bad.ids.tmdb = Some(9999),
            2 => bad.ids.imdb = Some("tt9999999".into()),
            3 => bad.unit = Some(1),
            4 => {
                bad.kind = MediaKind::Series;
                bad.ids.tmdb = Some(4321);
            }
            5 => bad.season = Some(2),
            _ => {
                bad.unit = Some(15);
                bad.episode = Some(15);
            }
        }
        assert!(state.local_candidates(&bad).await.unwrap().is_empty());
        assert!(state.adapter_candidates(&bad).await.unwrap().is_empty());
    }
    let other = state.db.create_work(&cour).await.unwrap();
    link.work_id = other;
    state.db.upsert_alias(&link).await.unwrap();
    assert!(state.local_candidates(&req).await.unwrap().is_empty());
    assert!(state.adapter_candidates(&req).await.unwrap().is_empty());
}

#[tokio::test]
async fn queued_adapter_and_probed_winner_require_the_current_variant_and_cour_unit() {
    use crate::anime_crosswalk::test_cour;
    use crate::http::{WatchChoice, resolve_candidate_for_watch};
    use axum::http::StatusCode;

    let (_dir, state) = brain().await;
    let (_, scope) = configure(&state);
    let (work, mut req) = test_cour::setup(&state).await;
    let mut rows = [item(&state, "first", 14), item(&state, "second", 15)];
    index(&state, &scope, &rows).await.unwrap();
    req.media_id = format!("work:{work}");
    let current = async || state.adapter_candidates(&req).await.unwrap().pop().unwrap();
    let watch = async |candidate: &velvet_proto::StreamCandidate, choice| {
        resolve_candidate_for_watch(
            &state,
            Some(candidate),
            None,
            &req.media_id,
            req.season,
            req.episode,
            choice,
        )
        .await
        .map_err(|e| e.error.status())
    };
    let auto = WatchChoice::Automatic(Some(work));
    let queued = current().await;
    let probing = watch(&queued, auto).await.unwrap();
    assert!(probing.admission.check(&state).await.is_ok());
    test_cour::remap(&state, work, 14).await;
    assert!(
        probing
            .admission
            .check(&state)
            .await
            .is_err_and(|e| e.status() == StatusCode::CONFLICT)
    );
    assert!(
        watch(&queued, auto)
            .await
            .is_err_and(|s| s == StatusCode::CONFLICT)
    );
    assert!(watch(&queued, WatchChoice::Manual).await.is_ok());
    let next = current().await;
    assert_ne!(next.id, queued.id);
    let probing = watch(&next, auto).await.unwrap();
    // Same item and episode, new revision under the same variant UID.
    let variant = &mut rows[1].variants[0].variant;
    variant.revision = "replaced".into();
    variant.facts_hash = super::super::variant_facts_hash(&variant.variant_uid, &variant.revision);
    index(&state, &scope, &rows).await.unwrap();
    assert!(
        probing
            .admission
            .check(&state)
            .await
            .is_err_and(|e| e.status() == StatusCode::CONFLICT)
    );
    assert!(
        watch(&next, auto)
            .await
            .is_err_and(|s| s == StatusCode::CONFLICT)
    );
    assert!(watch(&current().await, auto).await.is_ok());
}

#[tokio::test]
async fn side_stories_resolve_only_directly_indexed_work_units_on_disk_and_server() {
    let (_dir, state) = brain().await;
    state.plugins.set_builtin_scrapers(false);
    let (_, scope) = configure(&state);
    for kind in [EntityKind::Ova, EntityKind::Special] {
        let mut record = WorkRecord::new(kind, WorkDomain::Anime, "Story");
        record.episode_count = Some(2);
        record.status = Some(WorkStatus::Finished);
        let work = state.db.create_work(&record).await.unwrap();
        let al = (70000 + work).to_string();
        for alias in [
            EntityAlias::new("anilist", "anime", &al, work),
            EntityAlias::new("tmdb", "tv", "4321", work),
            EntityAlias::new("imdb", "tv", "tt1004321", work),
        ] {
            state.db.upsert_alias(&alias).await.unwrap();
        }
        let mut own = disk(2);
        own.file.work_id = Some(work);
        own.file.tmdb_id = None;
        own.file.imdb_id = None;
        let mut main = disk(3);
        main.units[0].episode = 2;
        main.file.rel_path = "Main.S01E02.mkv".into();
        let mut conflict = disk(4);
        conflict.units[0].episode = 2;
        conflict.file.rel_path = "Other.S01E02.mkv".into();
        conflict.file.work_id = Some(work);
        conflict.file.tmdb_id = Some(9999);
        publish(&state, &[own, main, conflict]).await;
        let mut own = item(&state, "side", 2);
        own.item.work_id = Some(work);
        own.item.tmdb_id = None;
        own.item.imdb_id = None;
        let mut conflict = item(&state, "other", 2);
        conflict.item.work_id = Some(work);
        conflict.item.imdb_id = Some("tt9999999".into());
        index(&state, &scope, &[own, item(&state, "main", 2), conflict])
            .await
            .unwrap();

        let mut req = request(2);
        req.kind = MediaKind::Anime;
        req.unit = Some(2);
        for media in [format!("work:{work}"), format!("al:{al}")] {
            req.media_id = media;
            let playable = state.resolve_streams(req.clone()).await.unwrap().candidates;
            assert_eq!(playable.len(), 2);
            assert!(playable.iter().any(crate::local::is_candidate));
            let side = playable
                .iter()
                .find(|c| crate::adapters::is_candidate(c))
                .unwrap();
            assert!(
                crate::http::resolve_candidate_for_watch(
                    &state,
                    Some(side),
                    None,
                    &req.media_id,
                    req.season,
                    req.episode,
                    crate::http::WatchChoice::Automatic(Some(work)),
                )
                .await
                .is_ok()
            );
            assert!(
                evidence::observe_local(&state, &req, &[1, 2], Mode::Season)
                    .await
                    .is_err()
            );
        }
        req.work_id = Some(work + 1);
        assert!(state.local_candidates(&req).await.unwrap().is_empty());
        assert!(state.adapter_candidates(&req).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn tmdb_only_rematch_and_removal_wake_native_monitors_and_retire_the_cached_cour() {
    use velvet_proto::radar::Request;
    let (_dir, state) = brain().await;
    state.plugins.set_builtin_scrapers(false);
    let (_, scope) = configure(&state);
    let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
    cour.episode_count = Some(3);
    cour.status = Some(WorkStatus::Finished);
    let work = state.db.create_work(&cour).await.unwrap();
    let work_key = format!("work:{work}");
    let ids = ["al:70001", work_key.as_str(), "movie:4321"];
    // Enroll before linking the cour. The AniList request has no work ID,
    // and a different viewer follows the same cour through its work card.
    for (viewer, id, work_id) in [
        (velvet_proto::profiles::EVERYONE, ids[0], None),
        ("profile:morgan", ids[1], Some(work)),
    ] {
        velvet_db::viewer::scope(viewer.to_owned(), async {
            let watch = Request {
                media_id: id.into(),
                title: "Story".into(),
                kind: MediaKind::Anime,
                mode: Mode::Copy,
                season: Some(1),
                episode: Some(2),
                work_id,
            };
            let (key, _) = state
                .db
                .set_saved(id, watch.kind, &watch.title, work_id, true)
                .await
                .unwrap();
            assert!(state.db.monitor_title(&key, &watch).await.unwrap());
        })
        .await;
    }
    monitor(&state, ids[2], None).await;
    state
        .db
        .upsert_alias(&EntityAlias::new("anilist", "anime", "70001", work))
        .await
        .unwrap();
    let mut link = EntityAlias::new("tmdb", "tv", "4321", work);
    link.span = Some(AliasSpan {
        season: Some(1),
        ep_start: Some(13),
        ep_end: Some(15),
        work_ep_start: Some(1),
    });
    state.db.upsert_alias(&link).await.unwrap();
    let mut row = item(&state, "parent", 14);
    row.item.imdb_id = None;
    index(&state, &scope, std::slice::from_ref(&row))
        .await
        .unwrap();
    assert_eq!(generations(&state, ids).await, [1, 1, 0]);
    let mut req = request(2);
    req.kind = MediaKind::Anime;
    req.unit = Some(2);
    req.ids = Default::default();
    for id in &ids[..2] {
        req.media_id = (*id).into();
        assert_eq!(
            evidence::observe_local(&state, &req, &[2], Mode::Copy)
                .await
                .unwrap()
                .file_count(),
            1
        );
        assert_eq!(
            state
                .resolve_streams(req.clone())
                .await
                .unwrap()
                .candidates
                .len(),
            1
        );
    }
    row.item.tmdb_id = Some(9000);
    index(&state, &scope, std::slice::from_ref(&row))
        .await
        .unwrap();
    assert_eq!(generations(&state, ids).await, [2, 2, 0]);
    for id in &ids[..2] {
        req.media_id = (*id).into();
        assert!(
            state
                .resolve_streams(req.clone())
                .await
                .unwrap()
                .candidates
                .is_empty()
        );
    }
    row.item.tmdb_id = Some(4321);
    index(&state, &scope, &[row]).await.unwrap();
    index(&state, &scope, &[]).await.unwrap();
    assert_eq!(generations(&state, ids).await, [4, 4, 0]);
}

#[tokio::test]
async fn retained_files_leave_cached_and_in_flight_resolves_until_the_server_recovers() {
    let (_dir, state) = brain().await;
    state.plugins.set_builtin_scrapers(false);
    let (mut config, scope) = configure(&state);
    let rows = [item(&state, "film", 0)];
    let variant = &rows[0].variants[0].variant.variant_uid;
    index(&state, &scope, &rows).await.unwrap();
    publish(&state, &[disk(0)]).await;
    let req = request(0);
    let mut direct = req.clone();
    direct.media_id = format!("adapter:{}", rows[0].item.item_uid);
    let has_server = |response: &velvet_proto::StreamResolveResponse| {
        response
            .candidates
            .iter()
            .any(crate::adapters::is_candidate)
    };
    for _ in 0..2 {
        assert!(has_server(
            &state.resolve_streams(req.clone()).await.unwrap()
        ));
    }
    assert_eq!(state.prefetch.stats().cache_hits, 1);
    assert_eq!(state.adapter_candidates(&direct).await.unwrap().len(), 1);
    let mut other = req.clone();
    other.device_id = Some("cast".into());
    let mut failure = Some(fail_catalog(&state));
    let response = state
        .resolve_ranked(
            other,
            None,
            crate::preflight::budget::Priority::Interactive,
            crate::season::Mode::Interactive,
            || {
                let once = failure.take();
                async move {
                    if let Some(failure) = once {
                        failure.await;
                    }
                }
            },
        )
        .await
        .unwrap();
    assert!(!has_server(&response));
    assert!(response.candidates.iter().any(crate::local::is_candidate));
    assert!(
        !state
            .db
            .adapter_candidates_for_item(&rows[0].item.item_uid)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(state.adapter_candidates(&direct).await.unwrap().is_empty());
    assert!(state.adapter_candidates(&req).await.unwrap().is_empty());
    assert_eq!(
        state.retained_adapter_candidates(&req).await.unwrap().len(),
        1
    );
    assert!(
        state
            .adapters
            .load_source(&state.db, variant)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!has_server(
        &state.resolve_streams(req.clone()).await.unwrap()
    ));
    assert_eq!(
        evidence::observe_local(&state, &req, &[0], Mode::Copy)
            .await
            .unwrap()
            .file_count(),
        1
    );
    index(&state, &scope, &rows).await.unwrap();
    assert!(
        state
            .adapters
            .load_source(&state.db, variant)
            .await
            .unwrap()
            .is_some()
    );
    assert!(has_server(
        &state.resolve_streams(req.clone()).await.unwrap()
    ));
    assert_eq!(
        evidence::observe_local(&state, &req, &[0], Mode::Copy)
            .await
            .unwrap()
            .file_count(),
        2
    );
    // Repointing a live adapter can briefly leave its old rows on disk.
    config.url = "https://replacement.invalid".into();
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), config)].into());
    assert!(state.adapter_candidates(&direct).await.unwrap().is_empty());
    assert!(
        state
            .adapters
            .load_source(&state.db, variant)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn jellyfin_sync_persists_official_rating_view_entries_inheritance_and_digest_updates() {
    use axum::{Json, extract::Query, routing::get};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use velvet_proto::profiles::{AdapterLibraryEntry, MaturityCeiling, Profile};

    let phase = Arc::new(AtomicUsize::new(0));
    let phase_srv = Arc::clone(&phase);
    let view_phase = Arc::clone(&phase);
    let movies_ready = Arc::new(tokio::sync::Notify::new());
    let app = axum::Router::new()
        .route(
            "/System/Info",
            get(|| async { Json(json!({ "Id": "jf-srv", "ServerName": "Home JF", "Version": "10.10" })) }),
        )
        .route("/Users/Me", get(|| async { Json(json!({ "Id": "u1" })) }))
        .route(
            "/{root}/{uid}/Views",
            get(move |Query(q): Query<HashMap<String, String>>| {
                // The user hides Movies from My Media between syncs. Jellyfin
                // still makes the library available to this account.
                let visible = view_phase.load(Ordering::Acquire) == 0;
                async move {
                    let mut views = vec![json!({ "Id": "view_kids", "Name": "Kids", "CollectionType": "mixed" })];
                    if visible || q.get("IncludeHidden").is_some_and(|v| v == "true") {
                        views.push(json!({ "Id": "view_movies", "Name": "Movies", "CollectionType": "movies" }));
                        for kind in ["Playlists", "boxsets", "folders", "music", "books", "photos", "livetv"] {
                            views.push(json!({ "Id": kind, "Name": kind, "CollectionType": kind }));
                        }
                    }
                    views.push(json!({ "Id": "view_empty", "Name": "Empty", "Type": "CollectionFolder" }));
                    Json(json!({ "TotalRecordCount": views.len(), "Items": views }))
                }
            }),
        )
        .route(
            "/{root}/{uid}/Items",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let phase_srv = Arc::clone(&phase_srv);
                let phase = phase_srv.load(Ordering::Acquire);
                let movies_ready = Arc::clone(&movies_ready);
                async move {
                    let parent = q.get("ParentId").map(String::as_str).unwrap_or("");
                    let types = q.get("IncludeItemTypes").map(String::as_str).unwrap_or("");
                    if types == "Series" {
                        // Force the second view to finish first. Both list the
                        // same series with different metadata.
                        if phase == 0 && parent == "view_movies" {
                            movies_ready.notify_one();
                            return Json(json!({
                                "Items": [{"Id":"series1", "Type":"Series", "OfficialRating":"TV-MA",
                                    "ProviderIds":{"Tmdb":"112233"}}],
                                "TotalRecordCount": 1
                            }));
                        }
                        if parent == "view_kids" {
                            if phase == 0 {
                                movies_ready.notified().await;
                            }
                            return Json(json!({
                                "Items": [{
                                    "Id": "series1",
                                    "Name": "Bluey",
                                    "Type": "Series",
                                    "OfficialRating": "TV-PG",
                                    "ProviderIds": { "Tmdb": "82728" }
                                }],
                                "TotalRecordCount": 1
                            }));
                        }
                        return Json(json!({ "Items": [], "TotalRecordCount": 0 }));
                    }
                    let m1_rating = if phase != 0 { "PG-13" } else if parent=="view_movies" {"R"} else {"PG"};
                    let mut m1 = json!({
                        "Id": "movie1",
                        "Name": if parent == "view_kids" { "Shared Adventure" } else { "Alternate Title" },
                        "Type": "Movie",
                        "ProductionYear": 2024,
                        "OfficialRating": m1_rating,
                        "ProviderIds": { "Tmdb": "10101" },
                        "MediaSources": [{ "Id": "ms1", "Path": "/m/shared.mkv", "Size": 1000, "Container": "mkv" }]
                    });
                    match parent {
                        "view_kids" => {
                            let mut items = vec![
                                json!({
                                    "Id": "ep1",
                                    "Name": "Magic Xylophone",
                                    "SeriesId": "series1",
                                    "SeriesName": "Bluey",
                                    "Type": "Episode",
                                    "ParentIndexNumber": 1,
                                    "IndexNumber": 1,
                                    "OfficialRating": "US:NR",
                                    "MediaSources": [{ "Id": "ms_e1", "Path": "/s/e1.mkv", "Size": 500, "Container": "mkv" }]
                                }),
                                json!({
                                    "Id": "ep2",
                                    "Name": "Special Episode",
                                    "SeriesId": "series1",
                                    "SeriesName": "Bluey",
                                    "Type": "Episode",
                                    "ParentIndexNumber": 1,
                                    "IndexNumber": 2,
                                    "OfficialRating": "TV-PG",
                                    "MediaSources": [{ "Id": "ms_e2", "Path": "/s/e2.mkv", "Size": 500, "Container": "mkv" }]
                                }),
                            ];
                            if phase == 0 {
                                items.insert(0, m1);
                            } else {
                                let start = q["StartIndex"].parse::<usize>().unwrap();
                                if phase == 2 && start == 1 {
                                    // A same-size change to Movies while paging Kids.
                                    phase_srv.store(3, Ordering::Release);
                                }
                                return Json(json!({ "TotalRecordCount": items.len(), "Items": [items[start]] }));
                            }
                            Json(json!({ "TotalRecordCount": items.len(), "Items": items }))
                        }
                        "view_movies" if phase >= 2 => {
                            assert_eq!(phase, 3, "started a second video view before finishing Kids");
                            if q["StartIndex"] == "1" {
                                m1["Id"] = json!("movie2");
                            }
                            Json(json!({ "Items": [m1], "TotalRecordCount": 2 }))
                        }
                        "view_movies" => Json(json!({ "Items": [m1], "TotalRecordCount": 1 })),
                        "view_empty" => Json(json!({ "Items": [], "TotalRecordCount": 0 })),
                        _ => panic!("unexpected video request for {parent}"),
                    }
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (_dir, state) = brain().await;
    let secret = AdapterSecret {
        kind: AdapterKind::Jellyfin,
        url: format!("http://{addr}"),
        token: Some("tok".into()),
        allow_private_network: true,
        enabled: true,
        ..Default::default()
    };
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), secret.clone())].into());

    let receipt = sync_adapter(&state, ADAPTER).await.unwrap();
    assert_eq!(receipt.scanned, 3);

    let scope = state.db.adapter_scope(ADAPTER).await.unwrap().unwrap();
    assert_eq!(scope.libraries, vec!["Kids", "Movies", "Empty"]);
    assert_eq!(
        scope.library_entries,
        vec![
            AdapterLibraryEntry {
                key: "view_kids".into(),
                name: "Kids".into()
            },
            AdapterLibraryEntry {
                key: "view_movies".into(),
                name: "Movies".into()
            },
            AdapterLibraryEntry {
                key: "view_empty".into(),
                name: "Empty".into()
            },
        ]
    );

    let m1_uid = state.adapters.mint_item_uid(ADAPTER, "movie1");
    let ep1_uid = state.adapters.mint_item_uid(ADAPTER, "ep1");
    let ep2_uid = state.adapters.mint_item_uid(ADAPTER, "ep2");

    let m1 = state.db.adapter_item(&m1_uid).await.unwrap().unwrap();
    assert_eq!(m1.title, "Shared Adventure");
    assert_eq!(m1.certification.as_deref(), Some("R"));
    assert_eq!(m1.library_keys, vec!["view_kids", "view_movies"]);
    let variant = state
        .adapters
        .mint_variant_uid(ADAPTER, "jellyfin_source", "movie1:ms1");
    let source = format!("adapter:{variant}");
    let allowed = async |profile: &Profile| {
        state
            .source_allowed(profile, &source, "movie:10101")
            .await
            .unwrap()
    };
    let mut viewer = Profile::everyone();
    viewer.source_policy.allowed_adapter_libraries = Some(vec![format!("{ADAPTER}/view_kids")]);
    viewer.max_maturity = Some(MaturityCeiling::Pg13);
    assert!(!allowed(&viewer).await);
    viewer.max_maturity = Some(MaturityCeiling::R);
    assert!(allowed(&viewer).await);

    // MediaItem projection carries persisted certification.
    let card = crate::adapters::media_item_from_adapter(&m1, Default::default());
    assert_eq!(card.certification.as_deref(), Some("R"));

    let ep1 = state.db.adapter_item(&ep1_uid).await.unwrap().unwrap();
    assert_eq!(ep1.tmdb_id, Some(82728));
    assert_eq!(ep1.certification.as_deref(), Some("TV-MA"));
    assert_eq!(ep1.library_keys, vec!["view_kids"]);

    let ep2 = state.db.adapter_item(&ep2_uid).await.unwrap().unwrap();
    assert_eq!(ep2.certification.as_deref(), Some("TV-PG"));
    assert_eq!(ep2.library_keys, vec!["view_kids"]);

    // The film now belongs only to the hidden library. Its changed rating
    // and membership must be saved even though the file revision is unchanged.
    phase.store(1, Ordering::Release);
    let updated = sync_adapter(&state, ADAPTER).await.unwrap();
    assert_eq!(updated.scanned, 3);
    let updated_scope = state.db.adapter_scope(ADAPTER).await.unwrap().unwrap();
    assert_eq!(updated_scope.library_entries, scope.library_entries);

    let m1_updated = state.db.adapter_item(&m1_uid).await.unwrap().unwrap();
    assert_eq!(m1_updated.certification.as_deref(), Some("PG-13"));
    assert_eq!(m1_updated.library_keys, vec!["view_movies"]);
    viewer.max_maturity = Some(MaturityCeiling::Pg13);
    assert!(!allowed(&viewer).await);
    viewer.source_policy.allowed_adapter_libraries = Some(vec![format!("{ADAPTER}/view_movies")]);
    assert!(allowed(&viewer).await);

    // With one HTTP slot, both views must finish. Movies must use a
    // consistent pair of pages even when its total stays the same.
    phase.store(2, Ordering::Release);
    let slots = tokio::sync::Semaphore::new(1);
    let (_, items, complete) = tokio::time::timeout(
        Duration::from_secs(5),
        jellyfin::sync_inventory(&state.adapters.http, &secret, "fixture", &slots),
    )
    .await
    .expect("single-slot crawl stalled")
    .unwrap();
    assert!(complete);
    assert_eq!(
        items
            .iter()
            .map(|i| i.upstream_id.as_str())
            .collect::<Vec<_>>(),
        ["ep1", "ep2", "movie1", "movie2"]
    );
    assert_eq!(slots.available_permits(), 1);

    // The hidden library can still be selected by name without importing Kids.
    phase.store(1, Ordering::Release);
    let movies = AdapterSecret {
        libraries: vec!["Movies".into()],
        ..secret
    };
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), movies)].into());
    assert_eq!(sync_adapter(&state, ADAPTER).await.unwrap().scanned, 1);

    server.abort();
}

/// `S01E01-E03.mkv` is one Jellyfin item that names its last episode.
#[tokio::test]
async fn jellyfin_sync_indexes_every_episode_of_a_combined_file() {
    use axum::{Json, extract::Query, routing::get};
    use serde_json::json;
    use velvet_db::adapters::AdapterShowKey;

    let episode = |n: i64, end: serde_json::Value, played: bool| {
        json!({
            "Id": format!("ep{n}"), "Type": "Episode", "SeriesId": "show", "SeriesName": "Story",
            "ParentIndexNumber": 1, "IndexNumber": n, "IndexNumberEnd": end,
            "UserData": { "Played": played, "PlaybackPositionTicks": 0 },
            "MediaSources": [{ "Id": format!("ms{n}"), "Path": format!("/s/{n}.mkv"), "Size": 500 }]
        })
    };
    let items = json!([
        episode(1, json!(3), true),
        episode(10, json!(null), false),
        // Backwards, and too long to be believed.
        episode(20, json!(19), false),
        episode(30, json!(50), false),
        episode(60, json!(79), false),
    ]);
    let app = axum::Router::new()
        .route(
            "/System/Info",
            get(|| async { Json(json!({ "Id": "jf" })) }),
        )
        .route("/Users/Me", get(|| async { Json(json!({ "Id": "u1" })) }))
        .route(
            "/{root}/{uid}/Views",
            get(|| async { Json(json!({ "Items": [{ "Id": "tv", "Name": "TV" }] })) }),
        )
        .route(
            "/{root}/{uid}/Items",
            get(move |Query(q): Query<HashMap<String, String>>| {
                let items = if q.get("IncludeItemTypes").is_some_and(|t| t == "Series") {
                    json!([{ "Id": "show", "Type": "Series", "ProviderIds": { "Tmdb": "91" } }])
                } else {
                    items.clone()
                };
                async move {
                    let total = items.as_array().unwrap().len();
                    Json(json!({ "Items": items, "TotalRecordCount": total }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (_dir, state) = brain().await;
    let secret = AdapterSecret {
        kind: AdapterKind::Jellyfin,
        url: format!("http://{addr}"),
        token: Some("tok".into()),
        allow_private_network: true,
        import_watch_state: true,
        enabled: true,
        ..Default::default()
    };
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), secret)].into());
    sync_adapter(&state, ADAPTER).await.unwrap();
    server.abort();
    let units: Vec<_> = state
        .db
        .adapter_series_units(AdapterShowKey::Tmdb(91), &[ADAPTER.into()], None)
        .await
        .unwrap()
        .into_iter()
        .map(|(item, unit)| (item.upstream_id, unit.season, unit.episode))
        .collect();
    let want: Vec<_> = [("ep1", 1..=3), ("ep10", 10..=10), ("ep20", 20..=20)]
        .into_iter()
        .chain([("ep30", 30..=30), ("ep60", 60..=79)])
        .flat_map(|(id, range)| range.map(move |e| (id.to_owned(), 1, e)))
        .collect();
    assert_eq!(units, want);
    // Finishing the file finished all of it.
    let mut watched: Vec<_> = state
        .db
        .series_watch_progress(91)
        .await
        .unwrap()
        .into_iter()
        .filter(|p| p.watched)
        .filter_map(|p| p.episode)
        .collect();
    watched.sort_unstable();
    assert_eq!(watched, [1, 2, 3]);
}

#[tokio::test]
async fn plex_sync_persists_json_and_xml_content_rating_section_keys_and_multi_section_dedup() {
    use axum::{Json, http::header, response::IntoResponse, routing::get};
    use serde_json::json;
    use velvet_proto::profiles::AdapterLibraryEntry;

    let app = axum::Router::new()
        .route(
            "/",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "machineIdentifier": "px-srv",
                        "friendlyName": "Home Plex",
                        "version": "1.40"
                    }
                }))
            }),
        )
        .route(
            "/library/sections",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "Directory": [
                            { "key": "1", "title": "Kids Movies", "type": "movie" },
                            { "key": "2", "title": "All Movies", "type": "movie" },
                            { "key": "3", "title": "Kids Shows", "type": "show" }
                        ]
                    }
                }))
            }),
        )
        .route(
            "/library/sections/1/all",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "totalSize": 1,
                        "Metadata": [{
                            "ratingKey": "101",
                            "type": "movie",
                            "title": "Shared Kids Film",
                            "year": 2023,
                            "contentRating": "PG",
                            "Guid": [{ "id": "tmdb://55501" }],
                            "Media": [{ "id": 1, "Part": [{ "id": 10, "key": "/library/parts/10/file.mkv", "file": "/k/film.mkv", "size": 1000 }] }]
                        }]
                    }
                }))
            }),
        )
        .route(
            "/library/sections/2/all",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "totalSize": 1,
                        "Metadata": [{
                            "ratingKey": "101",
                            "type": "movie",
                            "title": "Shared Kids Film",
                            "year": 2023,
                            "contentRating": "R",
                            "Guid": [{ "id": "tmdb://55501" }],
                            "Media": [{ "id": 1, "Part": [{ "id": 10, "key": "/library/parts/10/file.mkv", "file": "/k/film.mkv", "size": 1000 }] }]
                        }]
                    }
                }))
            }),
        )
        .route(
            "/library/sections/3/all",
            get(|| async {
                let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<MediaContainer totalSize="1">
  <Directory ratingKey="200" key="/library/metadata/200/children" type="show" title="Animated Series" contentRating="TV-MA">
    <Guid id="tmdb://55502" />
  </Directory>
</MediaContainer>"#;
                ([(header::CONTENT_TYPE, "application/xml")], xml).into_response()
            }),
        )
        .route(
            "/library/sections/3/allLeaves",
            get(|| async {
                let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<MediaContainer totalSize="2">
  <Video ratingKey="201" grandparentRatingKey="200" grandparentTitle="Animated Series" type="episode" title="Episode One" contentRating="NR" parentIndex="1" index="1">
    <Media id="21"><Part id="210" key="/library/parts/210/file.mkv" file="/s/e1.mkv" size="500" /></Media>
  </Video>
  <Video ratingKey="202" grandparentRatingKey="200" grandparentTitle="Animated Series" type="episode" title="Episode Two" parentIndex="1" index="2" contentRating="TV-PG">
    <Media id="22"><Part id="220" key="/library/parts/220/file.mkv" file="/s/e2.mkv" size="500" /></Media>
  </Video>
</MediaContainer>"#;
                ([(header::CONTENT_TYPE, "application/xml")], xml).into_response()
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (_dir, state) = brain().await;
    let secret = AdapterSecret {
        kind: AdapterKind::Plex,
        url: format!("http://{addr}"),
        token: Some("tok".into()),
        allow_private_network: true,
        enabled: true,
        ..Default::default()
    };
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), secret)].into());

    let receipt = sync_adapter(&state, ADAPTER).await.unwrap();
    assert_eq!(receipt.scanned, 3);

    let scope = state.db.adapter_scope(ADAPTER).await.unwrap().unwrap();
    assert_eq!(
        scope.libraries,
        vec!["Kids Movies", "All Movies", "Kids Shows"]
    );
    assert_eq!(
        scope.library_entries,
        vec![
            AdapterLibraryEntry {
                key: "1".into(),
                name: "Kids Movies".into()
            },
            AdapterLibraryEntry {
                key: "2".into(),
                name: "All Movies".into()
            },
            AdapterLibraryEntry {
                key: "3".into(),
                name: "Kids Shows".into()
            },
        ]
    );

    let m_uid = state.adapters.mint_item_uid(ADAPTER, "101");
    let e1_uid = state.adapters.mint_item_uid(ADAPTER, "201");
    let e2_uid = state.adapters.mint_item_uid(ADAPTER, "202");

    let movie = state.db.adapter_item(&m_uid).await.unwrap().unwrap();
    assert_eq!(movie.certification.as_deref(), Some("R"));
    assert_eq!(movie.library_keys, vec!["1", "2"]);

    let ep1 = state.db.adapter_item(&e1_uid).await.unwrap().unwrap();
    assert_eq!(ep1.certification.as_deref(), Some("TV-MA"));
    assert_eq!(ep1.library_keys, vec!["3"]);

    let ep2 = state.db.adapter_item(&e2_uid).await.unwrap().unwrap();
    assert_eq!(ep2.certification.as_deref(), Some("TV-PG"));
    assert_eq!(ep2.library_keys, vec!["3"]);

    server.abort();
}

#[tokio::test]
async fn webdav_sync_persists_top_level_folder_entries_and_item_library_keys() {
    use axum::{http::StatusCode, response::IntoResponse};
    use velvet_proto::profiles::AdapterLibraryEntry;

    let app = axum::Router::new().fallback(|method: axum::http::Method, uri: axum::http::Uri| async move {
        if method == axum::http::Method::GET {
            // Byte-truth probes: these fixtures have no media bytes.
            return StatusCode::NOT_FOUND.into_response();
        }
        let body = match uri.path() {
            "/dav/" => r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response><d:href>/dav/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
  <d:response><d:href>/dav/Kids/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
  <d:response><d:href>/dav/Movies/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
  <d:response><d:href>/dav/Loose%20(2024).mkv</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>1000</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#,
            "/dav/Kids/" => r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response><d:href>/dav/Kids/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
  <d:response><d:href>/dav/Kids/Toy%20Story%20(1995).mkv</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>2000</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#,
            "/dav/Movies/" => r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response><d:href>/dav/Movies/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
  <d:response><d:href>/dav/Movies/Dune%20(2021).mkv</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>3000</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#,
            other => panic!("unexpected webdav path {other}"),
        };
        (StatusCode::MULTI_STATUS, body).into_response()
    });

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (_dir, state) = brain().await;
    let secret = AdapterSecret {
        kind: AdapterKind::Webdav,
        url: format!("http://{addr}/dav/"),
        allow_private_network: true,
        enabled: true,
        ..Default::default()
    };
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), secret)].into());

    let receipt = sync_adapter(&state, ADAPTER).await.unwrap();
    assert_eq!(receipt.scanned, 3);

    let scope = state.db.adapter_scope(ADAPTER).await.unwrap().unwrap();
    assert_eq!(scope.libraries, vec!["Kids", "Movies"]);
    assert_eq!(
        scope.library_entries,
        vec![
            AdapterLibraryEntry {
                key: "Kids".into(),
                name: "Kids".into()
            },
            AdapterLibraryEntry {
                key: "Movies".into(),
                name: "Movies".into()
            },
        ]
    );

    let kids_uid = state
        .adapters
        .mint_item_uid(ADAPTER, "Kids/Toy Story (1995).mkv");
    let movies_uid = state
        .adapters
        .mint_item_uid(ADAPTER, "Movies/Dune (2021).mkv");
    let loose_uid = state.adapters.mint_item_uid(ADAPTER, "Loose (2024).mkv");

    let kids = state.db.adapter_item(&kids_uid).await.unwrap().unwrap();
    assert_eq!(kids.library_keys, vec!["Kids"]);
    assert_eq!(kids.certification, None);

    let movies = state.db.adapter_item(&movies_uid).await.unwrap().unwrap();
    assert_eq!(movies.library_keys, vec!["Movies"]);
    assert_eq!(movies.certification, None);

    let loose = state.db.adapter_item(&loose_uid).await.unwrap().unwrap();
    assert!(loose.library_keys.is_empty());
    assert_eq!(loose.certification, None);

    server.abort();
}

/// A LAN WebDAV fixture: `files` are served by `PROPFIND` and Range `GET`;
/// a `None` body answers every `GET` with 500. Counts Range `GET`s.
async fn webdav_fixture(
    files: Vec<(&'static str, Option<Vec<u8>>, usize)>,
) -> (
    std::net::SocketAddr,
    Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
    use axum::response::IntoResponse;
    use std::sync::atomic::AtomicUsize;

    let gets = Arc::new(AtomicUsize::new(0));
    let files = Arc::new(files);
    let counter = gets.clone();
    let app = axum::Router::new().fallback(
        move |method: Method, uri: Uri, headers: HeaderMap| {
            let files = files.clone();
            let gets = counter.clone();
            async move {
                if method != Method::GET {
                    let mut body = String::from(
                        r#"<?xml version="1.0" encoding="utf-8"?><d:multistatus xmlns:d="DAV:"><d:response><d:href>/dav/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
                    );
                    for (name, _, len) in files.iter() {
                        body.push_str(&format!(
                            r#"<d:response><d:href>/dav/{name}</d:href><d:propstat><d:prop><d:resourcetype/><d:getetag>"{name}-v1"</d:getetag><d:getcontentlength>{len}</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
                        ));
                    }
                    body.push_str("</d:multistatus>");
                    return (StatusCode::MULTI_STATUS, body).into_response();
                }
                gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let name = uri.path().trim_start_matches("/dav/");
                let Some((_, Some(bytes), _)) = files.iter().find(|(n, _, _)| *n == name) else {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                };
                let (start, end) = headers
                    .get(header::RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("bytes="))
                    .and_then(|v| v.split_once('-'))
                    .map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()))
                    .expect("probe reads are ranged");
                let end = end.min(bytes.len() - 1);
                (
                    StatusCode::PARTIAL_CONTENT,
                    [(
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{}", bytes.len()),
                    )],
                    bytes[start..=end].to_vec(),
                )
                    .into_response()
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, gets, server)
}

fn webdav_secret(addr: std::net::SocketAddr) -> AdapterSecret {
    AdapterSecret {
        kind: AdapterKind::Webdav,
        url: format!("http://{addr}/dav/"),
        allow_private_network: true,
        enabled: true,
        ..Default::default()
    }
}

async fn webdav_facts(state: &BrainState, name: &str) -> Option<velvet_db::ReleaseFactsRow> {
    let variant_uid = state
        .adapters
        .mint_variant_uid(ADAPTER, "webdav_path", name);
    let variant = state
        .db
        .adapter_variant(&variant_uid)
        .await
        .unwrap()
        .unwrap()
        .variant;
    assert_eq!(
        variant.facts_hash,
        super::super::variant_facts_hash(&variant_uid, &variant.revision)
    );
    state
        .db
        .release_facts(&[(variant.facts_hash.clone(), 0)])
        .await
        .unwrap()
        .into_values()
        .next()
}

#[tokio::test]
async fn webdav_sync_probes_byte_truth_once_per_revision() {
    use std::sync::atomic::Ordering::SeqCst;

    let mkv = crate::preflight::cues::indexed_fixture();
    let mp4 = crate::preflight::mp4::local_fixture();
    let (mkv_len, mp4_len) = (mkv.len(), mp4.len());
    let (addr, gets, server) = webdav_fixture(vec![
        ("Arrival.2016.2160p.mkv", Some(mkv), mkv_len),
        ("Heat.1995.720p.mp4", Some(mp4), mp4_len),
        ("Old.1950.avi", Some(vec![0; 64]), 64),
    ])
    .await;
    let (_dir, state) = brain().await;
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), webdav_secret(addr))].into());

    let receipt = sync_adapter(&state, ADAPTER).await.unwrap();
    assert_eq!(receipt.scanned, 3);
    assert!(
        gets.load(SeqCst) >= 2,
        "both supported containers were probed"
    );

    let mkv = webdav_facts(&state, "Arrival.2016.2160p.mkv")
        .await
        .unwrap();
    assert_eq!(mkv.container, "mkv");
    assert_eq!(mkv.vcodec.as_deref(), Some("hevc"));
    assert_eq!(mkv.size_bytes, Some(mkv_len as i64));
    assert!(
        mkv.audio_tracks_json.contains("truehd"),
        "{}",
        mkv.audio_tracks_json
    );
    assert!(mkv.evidence & crate::preflight::EVIDENCE_TRACKS_COMPLETE != 0);

    let mp4 = webdav_facts(&state, "Heat.1995.720p.mp4").await.unwrap();
    assert_eq!(mp4.container, "mp4");
    assert_eq!(mp4.vcodec.as_deref(), Some("avc"));
    assert_eq!((mp4.width, mp4.height), (Some(1280), Some(720)));
    assert_eq!(mp4.size_bytes, Some(mp4_len as i64));

    assert!(webdav_facts(&state, "Old.1950.avi").await.is_none());

    // Same revisions: settled facts are reused without a single Range request.
    gets.store(0, SeqCst);
    sync_adapter(&state, ADAPTER).await.unwrap();
    assert_eq!(gets.load(SeqCst), 0);
    assert_eq!(
        webdav_facts(&state, "Arrival.2016.2160p.mkv")
            .await
            .unwrap()
            .vcodec
            .as_deref(),
        Some("hevc")
    );

    server.abort();
}

#[tokio::test]
async fn webdav_probe_failures_leave_facts_empty_without_failing_sync() {
    let mp4 = crate::preflight::mp4::local_fixture();
    let mp4_len = mp4.len();
    let (addr, _gets, server) = webdav_fixture(vec![
        ("Broken.2001.mkv", None, 4096),
        ("Junk.2002.mkv", Some(vec![0x5A; 128 * 1024]), 128 * 1024),
        ("Heat.1995.720p.mp4", Some(mp4), mp4_len),
    ])
    .await;
    let (_dir, state) = brain().await;
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), webdav_secret(addr))].into());

    let receipt = sync_adapter(&state, ADAPTER).await.unwrap();
    assert_eq!(receipt.state, AdapterSyncState::Ok);
    assert_eq!(receipt.scanned, 3);
    assert!(webdav_facts(&state, "Broken.2001.mkv").await.is_none());
    assert!(webdav_facts(&state, "Junk.2002.mkv").await.is_none());
    assert!(webdav_facts(&state, "Heat.1995.720p.mp4").await.is_some());

    server.abort();
}

#[tokio::test]
async fn webdav_probe_failures_back_off_so_later_files_are_not_starved() {
    use std::sync::atomic::Ordering::SeqCst;

    let mp4 = crate::preflight::mp4::local_fixture();
    let mp4_len = mp4.len();
    // Fill the entire LAN per-sync budget (24) with permanently failing files
    // ahead of one valid MP4. Sync 1 hits the budget and records backoff; sync 2
    // skips the backed-off revisions and probes file #25.
    const BROKEN_NAMES: [&str; 24] = [
        "Broken.01.2001.mkv",
        "Broken.02.2001.mkv",
        "Broken.03.2001.mkv",
        "Broken.04.2001.mkv",
        "Broken.05.2001.mkv",
        "Broken.06.2001.mkv",
        "Broken.07.2001.mkv",
        "Broken.08.2001.mkv",
        "Broken.09.2001.mkv",
        "Broken.10.2001.mkv",
        "Broken.11.2001.mkv",
        "Broken.12.2001.mkv",
        "Broken.13.2001.mkv",
        "Broken.14.2001.mkv",
        "Broken.15.2001.mkv",
        "Broken.16.2001.mkv",
        "Broken.17.2001.mkv",
        "Broken.18.2001.mkv",
        "Broken.19.2001.mkv",
        "Broken.20.2001.mkv",
        "Broken.21.2001.mkv",
        "Broken.22.2001.mkv",
        "Broken.23.2001.mkv",
        "Broken.24.2001.mkv",
    ];
    let mut fixture_refs: Vec<(&'static str, Option<Vec<u8>>, usize)> = BROKEN_NAMES
        .iter()
        .map(|&name| (name, None, 4096))
        .collect();
    fixture_refs.push(("Heat.1995.720p.mp4", Some(mp4), mp4_len));
    let (addr, gets, server) = webdav_fixture(fixture_refs).await;
    let (_dir, state) = brain().await;
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), webdav_secret(addr))].into());

    let first = sync_adapter(&state, ADAPTER).await.unwrap();
    assert_eq!(first.state, AdapterSyncState::Ok);
    assert_eq!(first.scanned, 25);
    assert!(
        webdav_facts(&state, "Heat.1995.720p.mp4").await.is_none(),
        "file #25 was beyond sync 1's 24-probe cap"
    );

    gets.store(0, SeqCst);
    let second = sync_adapter(&state, ADAPTER).await.unwrap();
    assert_eq!(second.state, AdapterSyncState::Ok);
    assert!(
        webdav_facts(&state, "Heat.1995.720p.mp4").await.is_some(),
        "sync 2 skipped the 24 backed-off failures and probed file #25"
    );
    assert!(
        gets.load(SeqCst) <= 4,
        "only file #25 should have issued Range GETs on sync 2, got {}",
        gets.load(SeqCst)
    );

    // Reconfiguring the adapter clears its failure backoff so previously failed
    // files are eligible for probing immediately on the next sync.
    let mut updated = webdav_secret(addr);
    updated.username = Some("reconfigured".into());
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), updated)].into());
    gets.store(0, SeqCst);
    sync_adapter(&state, ADAPTER).await.unwrap();
    assert!(
        gets.load(SeqCst) > 0,
        "reconfigured WebDAV adapter must clear probe failure backoff"
    );

    server.abort();
}

/// The state goes away while a server does not answer, in the middle of a
/// batch. Neither the request nor the rest of the batch may hold it up.
#[tokio::test]
async fn dropping_the_state_cancels_a_stalled_scrobble_and_closes_the_database() {
    let (requested, mut requests) = mpsc::unbounded_channel();
    let app = axum::Router::new().fallback(move || {
        let requested = requested.clone();
        async move {
            requested.send(()).unwrap();
            std::future::pending::<()>().await;
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (_dir, state) = brain().await;
    let (_, mut scope) = configure(&state);
    let secret = AdapterSecret {
        url: format!("http://{addr}"),
        token: Some("token".into()),
        user_id: Some("viewer".into()),
        allow_private_network: true,
        sync_watch_state: true,
        timeout_ms: Some(velvet_plugins::MAX_ADAPTER_TIMEOUT_MS),
        ..state.adapters.active_runtime(ADAPTER).unwrap().0
    };
    scope.scope_key = super::super::compute_scope_key(&secret);
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), secret)].into());
    let rows = [1, 2, 3].map(|unit| item(&state, &format!("episode{unit}"), unit));
    index(&state, &scope, &rows).await.unwrap();

    state
        .adapters
        .enqueue_scrobble(ScrobbleEvent::BatchWatched {
            items: [1, 2, 3]
                .map(|unit| ("series:4321".into(), MediaKind::Series, Some(1), Some(unit)))
                .into(),
            watched: true,
        });
    let deadline = Duration::from_secs(5);
    tokio::time::timeout(deadline, requests.recv())
        .await
        .expect("the worker sent no request")
        .unwrap();

    // A relayed stream can keep the service, and with it the queue, alive.
    let adapters = state.adapters.clone();
    let queue = adapters.scrobble_tx.read().unwrap().clone().unwrap();
    assert!(!queue.is_closed());
    let lock = std::fs::File::open(state.config.data_dir.join("velvet.db.lock")).unwrap();
    assert!(lock.try_lock().is_err());
    drop(Arc::into_inner(state).expect("something else holds the state"));
    // At once: the worker has not been polled since.
    assert!(lock.try_lock().is_ok(), "the database is still open");
    tokio::time::timeout(deadline, queue.closed())
        .await
        .expect("the worker still waits for the server");
    assert!(requests.try_recv().is_err(), "the batch went on");
    server.abort();
}

#[tokio::test]
async fn parts_of_one_episode_on_a_server_play_in_order() {
    let (_dir, state) = brain().await;
    let (_, scope) = configure(&state);
    let rows: Vec<_> = [(1, 1), (2, 2), (3, 6)]
        .map(|(part, gb): (u16, i64)| {
            let mut row = item(&state, &format!("part-{part}"), 8);
            row.variants[0].variant.filename = format!("Story - S01E08 - pt{part}.mkv");
            row.variants[0].variant.size_bytes = gb * 1_000_000_000;
            row
        })
        .into();
    // A server lists its items in any order.
    for order in [[0, 1, 2], [2, 1, 0]] {
        let listed = order.map(|i: usize| rows[i].clone());
        index(&state, &scope, &listed).await.unwrap();
        state.prefetch.clear_resolve_cache();
        let r = state.resolve_streams(request(8)).await.unwrap();
        let want: Vec<_> = rows
            .iter()
            .map(|r| format!("adapter:{}", r.variants[0].variant.variant_uid))
            .collect();
        let ids: Vec<_> = r.candidates.iter().map(|c| c.id.clone()).collect();
        assert_eq!(ids, want);
        assert_eq!(r.auto_play.unwrap().id, want[0]);
        let parts = r.episode_parts[0].parts.iter();
        let listed: Vec<_> = parts.map(|p| p.candidate_id.clone()).collect();
        assert_eq!(listed, want);
    }
}

/// Nobody asked for a background sync, so a server that is briefly away
/// during one must not take its library from the household.
#[tokio::test]
async fn a_passing_failure_in_the_background_keeps_the_library() {
    use axum::{Json, http::StatusCode, response::IntoResponse};
    use serde_json::json;
    use std::sync::Mutex;

    // The path that fails, its status, and the server and user who answer.
    type Answer = (&'static str, StatusCode, &'static str, &'static str);
    let answer: Arc<Mutex<Answer>> =
        Arc::new(Mutex::new(("", StatusCode::OK, "fixture", "viewer")));
    let shared = answer.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let (path, status, server, user) = *shared.lock().unwrap();
        async move {
            if uri.path().contains(path) && !path.is_empty() {
                return status.into_response();
            }
            match uri.path() {
                "/System/Info" => Json(json!({"Id": server})),
                "/Users/Me" => Json(json!({"Id": user})),
                _ => Json(json!({"Items": [], "TotalRecordCount": 0})),
            }
            .into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let online = format!("http://{}/", listener.local_addr().unwrap());
    let served = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // Nothing listens here any more.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let offline = format!("http://{}/", closed.local_addr().unwrap());
    drop(closed);

    let (probe, catalog) = ("/System/Info", "/Items");
    for (url, failing, background, kept) in [
        (
            &offline,
            ("", StatusCode::OK, "fixture", "viewer"),
            true,
            true,
        ),
        (
            &online,
            (probe, StatusCode::BAD_GATEWAY, "fixture", "viewer"),
            true,
            true,
        ),
        (
            &online,
            (probe, StatusCode::SERVICE_UNAVAILABLE, "fixture", "viewer"),
            true,
            true,
        ),
        (
            &online,
            (catalog, StatusCode::GATEWAY_TIMEOUT, "fixture", "viewer"),
            true,
            true,
        ),
        (
            &online,
            (catalog, StatusCode::TOO_MANY_REQUESTS, "fixture", "viewer"),
            true,
            true,
        ),
        // A person asked, and sees why it failed.
        (
            &online,
            (
                catalog,
                StatusCode::SERVICE_UNAVAILABLE,
                "fixture",
                "viewer",
            ),
            false,
            false,
        ),
        (
            &offline,
            ("", StatusCode::OK, "fixture", "viewer"),
            false,
            false,
        ),
        // The account or the server is no longer the one that was indexed.
        (
            &online,
            (probe, StatusCode::UNAUTHORIZED, "fixture", "viewer"),
            true,
            false,
        ),
        (
            &online,
            (catalog, StatusCode::FORBIDDEN, "fixture", "viewer"),
            true,
            false,
        ),
        (
            &online,
            (catalog, StatusCode::SERVICE_UNAVAILABLE, "other", "viewer"),
            true,
            false,
        ),
        (
            &online,
            (catalog, StatusCode::SERVICE_UNAVAILABLE, "fixture", "other"),
            true,
            false,
        ),
        (
            &online,
            (
                "/Users/Me",
                StatusCode::SERVICE_UNAVAILABLE,
                "other",
                "viewer",
            ),
            true,
            false,
        ),
    ] {
        let case = format!("{failing:?} background={background}");
        *answer.lock().unwrap() = failing;
        let (_dir, state) = brain().await;
        let (mut config, mut scope) = configure(&state);
        config.url.clone_from(url);
        config.allow_private_network = true;
        config.token = Some("fixture".into());
        scope.scope_key = crate::adapters::compute_scope_key(&config);
        scope.server_id = Some("fixture".into());
        state
            .adapters
            .replace_configs(&[(ADAPTER.into(), config)].into());
        let rows = [item(&state, "episode", 8)];
        let uid = &rows[0].variants[0].variant.variant_uid;
        index(&state, &scope, &rows).await.unwrap();
        let runtime = state.adapters.enabled_runtime(ADAPTER).unwrap();
        let snapshot = runtime.inventory.lock().unwrap().clone().unwrap();

        let trigger = if background {
            Trigger::Background
        } else {
            Trigger::Requested
        };
        let result = sync_locked(&state, ADAPTER, trigger, &mut Default::default()).await;
        assert!(result.is_err(), "{case}");

        // The failure is on record either way.
        let receipt = state.adapters.sync_receipt(ADAPTER).unwrap();
        assert_eq!(receipt.state, AdapterSyncState::Error, "{case}");
        let (health, _) = state.health.snapshot("server:den");
        assert_ne!(health.state, velvet_proto::HealthState::Healthy, "{case}");
        assert!(health.observed_at.is_some(), "{case}");

        let status = state
            .db
            .adapter_scope(ADAPTER)
            .await
            .unwrap()
            .unwrap()
            .status;
        assert_eq!(status == "ok", kept, "{case}");
        let now = runtime.inventory.lock().unwrap().clone().unwrap();
        assert_eq!(Arc::ptr_eq(&now, &snapshot), kept, "{case}");
        let r = state.resolve_streams(request(8)).await.unwrap();
        let pick = r.auto_play.map(|c| c.id);
        assert_eq!(pick, kept.then(|| format!("adapter:{uid}")), "{case}");
        let source = state.adapters.load_source(&state.db, uid).await.unwrap();
        assert_eq!(source.is_some(), kept, "{case}");
        if kept {
            // A later outage can still offer the copy for a manual try.
            assert!(!runtime.can_retry(), "{case}");
            fail_catalog(&state).await;
            assert!(runtime.can_retry(), "{case}");
            // And it still does after the schedule found the server away.
            let _ = sync_locked(&state, ADAPTER, trigger, &mut Default::default()).await;
            assert!(runtime.can_retry(), "{case}");
            let chosen = state.adapters.load_selection(&state.db, uid, true).await;
            assert!(chosen.unwrap().is_some(), "{case}");
        }
    }
    served.abort();
}

#[tokio::test]
async fn an_incomplete_scan_in_the_background_keeps_the_library() {
    for (trigger, kept) in [(Trigger::Background, true), (Trigger::Requested, false)] {
        let (_dir, state) = brain().await;
        let (_, mut scope) = configure(&state);
        scope.server_id = Some("fixture".into());
        index(&state, &scope, &[item(&state, "episode", 8)])
            .await
            .unwrap();
        let fail = async |server: &str| {
            let mut scan = Publication::begin(&state, ADAPTER, trigger).await.unwrap();
            scan.catalog = Some(CatalogIdentity::Server {
                id: server.into(),
                user: Some("viewer".into()),
            });
            scan.failure("invalid", "partial", &AdapterError::InvalidResponse, true)
                .await;
            state
                .db
                .adapter_scope(ADAPTER)
                .await
                .unwrap()
                .unwrap()
                .status
                == "ok"
        };
        assert_eq!(fail("fixture").await, kept);
        if kept {
            // After a restart only the database knows which server it was.
            let runtime = state.adapters.enabled_runtime(ADAPTER).unwrap();
            *runtime.retry() = ManualRetry::default();
            assert!(fail("fixture").await);
            assert!(!fail("other").await);
        }
    }
}

/// One server holds many folders and libraries.
#[tokio::test]
async fn parts_on_a_server_are_joined_only_within_a_folder_or_library() {
    // The upstream key, which is the path on WebDAV, the show and the library.
    type Place = (&'static str, &'static str, &'static str);
    let cases: [(AdapterKind, [Place; 2], bool); 7] = [
        (
            AdapterKind::Webdav,
            [("TV/Story/1.mkv", "", "TV"), ("TV/Story/2.mkv", "", "TV")],
            true,
        ),
        (
            AdapterKind::Webdav,
            [("TV/A/1.mkv", "", "TV"), ("TV/B/2.mkv", "", "TV")],
            false,
        ),
        (
            AdapterKind::Webdav,
            [("1.mkv", "", ""), ("2.mkv", "", "")],
            true,
        ),
        (
            AdapterKind::Jellyfin,
            [("1", "show", "tv"), ("2", "show", "tv")],
            true,
        ),
        (
            AdapterKind::Jellyfin,
            [("1", "show", "tv"), ("2", "show", "archive")],
            false,
        ),
        (
            AdapterKind::Plex,
            [("1", "show", "1"), ("2", "other", "1")],
            false,
        ),
        (
            AdapterKind::Plex,
            [("1", "show", "1"), ("2", "show", "2")],
            false,
        ),
    ];
    for (kind, places, joined) in cases {
        let (_dir, state) = brain().await;
        let (_, scope) = configure_as(&state, kind);
        let rows = [1, 2].map(|part: usize| {
            let (key, show, library) = places[part - 1];
            let mut row = item(&state, key, 8);
            row.item.parent_upstream_id = Some(show.into()).filter(|s: &String| !s.is_empty());
            row.item.library_keys = vec![library.into()];
            let variant = &mut row.variants[0].variant;
            variant.filename = format!("Story - S01E08 - pt{part}.mkv");
            variant.size_bytes = part as i64 * 2_000_000_000;
            if kind == AdapterKind::Webdav {
                variant.locator_kind = webdav::LOCATOR_KIND.into();
            }
            row
        });
        index(&state, &scope, &rows).await.unwrap();
        let r = state.resolve_streams(request(8)).await.unwrap();
        assert_eq!(r.candidates.len(), 2);
        assert_eq!(!r.episode_parts.is_empty(), joined, "{kind:?} {places:?}");
    }
}

/// Answers a probe as some server, and then the path that fails.
async fn flaky_server(
    kind: AdapterKind,
    id: Option<&'static str>,
) -> (String, tokio::task::JoinHandle<()>) {
    use axum::{Json, http::StatusCode, response::IntoResponse};
    use serde_json::json;

    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| async move {
        match (kind, uri.path()) {
            (AdapterKind::Jellyfin, path) if path.starts_with("/System/Info") => {
                Json(json!({"Id": id})).into_response()
            }
            (AdapterKind::Plex, "/") => {
                Json(json!({"MediaContainer": {"machineIdentifier": id}})).into_response()
            }
            _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

/// Index one episode from the server `fixture` at this address.
async fn index_from(state: &BrainState, kind: AdapterKind, url: &str) -> (AdapterSecret, String) {
    let (mut config, mut scope) = configure_as(state, kind);
    config.url = url.into();
    config.allow_private_network = true;
    config.token = Some("fixture".into());
    scope.scope_key = crate::adapters::compute_scope_key(&config);
    scope.server_id = Some("fixture".into());
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), config.clone())].into());
    let row = item(state, "episode", 8);
    let uid = row.variants[0].variant.variant_uid.clone();
    index(state, &scope, &[row]).await.unwrap();
    (config, uid)
}

/// What a restart does to the adapters: same secrets, nothing in memory.
fn restart(state: &BrainState, config: &AdapterSecret) {
    state.adapters.replace_configs(&BTreeMap::new());
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), config.clone())].into());
}

async fn sync_in_background(state: &BrainState, uid: &str) -> bool {
    let result = sync_locked(state, ADAPTER, Trigger::Background, &mut Default::default()).await;
    assert!(result.unwrap_err().is_transient());
    let source = state.adapters.load_source(&state.db, uid).await.unwrap();
    source.is_some()
}

#[tokio::test]
async fn after_a_restart_another_server_is_noticed_before_the_probe_ends() {
    for kind in [AdapterKind::Jellyfin, AdapterKind::Plex] {
        for (id, kept) in [
            (Some("fixture"), true),
            (Some("other"), false),
            (Some(" "), false),
            (None, false),
        ] {
            let (_dir, state) = brain().await;
            let (url, server) = flaky_server(kind, id).await;
            let (config, uid) = index_from(&state, kind, &url).await;
            restart(&state, &config);
            let runtime = state.adapters.enabled_runtime(ADAPTER).unwrap();
            assert!(runtime.retry().published.is_none());
            assert_eq!(
                sync_in_background(&state, &uid).await,
                kept,
                "{kind:?} {id:?}"
            );
            server.abort();
        }
    }
}

#[tokio::test]
async fn a_passing_failure_after_new_credentials_withdraws_the_old_library() {
    // Nothing listens here any more.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", closed.local_addr().unwrap());
    drop(closed);
    for kind in [
        AdapterKind::Jellyfin,
        AdapterKind::Plex,
        AdapterKind::Webdav,
    ] {
        // Changed in the running Brain, and while it was off.
        for restarted in [false, true] {
            let (_dir, state) = brain().await;
            let (mut config, uid) = index_from(&state, kind, &url).await;
            restart(&state, &config);
            assert!(sync_in_background(&state, &uid).await, "same credentials");

            let old = config.clone();
            config.token = Some("rotated".into());
            assert_eq!(
                crate::adapters::compute_scope_key(&old),
                crate::adapters::compute_scope_key(&config)
            );
            if restarted {
                restart(&state, &config);
            } else {
                state
                    .adapters
                    .replace_configs(&[(ADAPTER.into(), config.clone())].into());
            }
            assert!(!sync_in_background(&state, &uid).await, "{kind:?}");

            // A good sync with the new token is trusted from then on.
            let mut scope = state.db.adapter_scope(ADAPTER).await.unwrap().unwrap();
            scope.status = "ok".into();
            index(&state, &scope, &[item(&state, "episode", 8)])
                .await
                .unwrap();
            assert!(sync_in_background(&state, &uid).await, "{kind:?}");
            restart(&state, &config);
            assert!(sync_in_background(&state, &uid).await, "{kind:?}");
            // The old token is the changed one now.
            restart(&state, &old);
            assert!(!sync_in_background(&state, &uid).await, "{kind:?}");

            let mark = state.db.kv_get("adapter:den:synced-config").await;
            let mark = mark.unwrap().unwrap();
            assert!(!mark.contains("rotated") && mark.len() == 64);
        }
    }
}

async fn library_page(state: &Arc<BrainState>, feed: &str) -> Vec<(String, String)> {
    let filter = Default::default();
    let page = crate::library::fetch_library_feed_page(state, feed, 1, None, Some("az"), &filter);
    let items = page.await.unwrap().items;
    items
        .into_iter()
        .map(|card| (card.title, card.id))
        .collect()
}

fn card_titles(page: &[(String, String)]) -> Vec<&str> {
    page.iter().map(|(title, _)| title.as_str()).collect()
}

async fn folder_files(state: &BrainState, id: &str) -> Vec<(String, String, Option<u32>)> {
    let profile = velvet_proto::profiles::Profile::everyone();
    let sort = crate::library::LibrarySort::Az;
    let sheet = crate::library::collection(state, &profile, id, sort).await;
    let items = sheet.unwrap().expect("a folder").items;
    items
        .into_iter()
        .map(|item| (item.title, item.filename, item.duration_secs))
        .collect()
}

fn lan_server(kind: AdapterKind, addr: std::net::SocketAddr) -> AdapterSecret {
    AdapterSecret {
        kind,
        url: format!("http://{addr}"),
        token: Some("tok".into()),
        allow_private_network: true,
        enabled: true,
        ..Default::default()
    }
}

/// Jellyfin files home videos as `Video`, and a clip called like a film as a
/// `Movie` with its ids. Neither is a film of the household.
#[tokio::test]
async fn jellyfin_home_and_music_videos_are_folders_apart_from_films() {
    use axum::{Json, extract::Query, routing::get};
    use serde_json::json;

    let source = |id: &str, path: &str| {
        json!([{ "Id": format!("ms-{id}"), "Path": path, "Size": 1000, "Container": "mp4",
                 "RunTimeTicks": 900_000_000_i64 }])
    };
    let video = move |id: &str, name: &str, kind: &str, path: &str| {
        json!({ "Id": id, "Name": name, "Type": kind, "Path": path,
                "RunTimeTicks": 900_000_000_i64,
                "ProviderIds": { "Tmdb": "5" }, "MediaSources": source(id, path) })
    };
    let app = axum::Router::new()
        .route(
            "/System/Info",
            get(|| async { Json(json!({ "Id": "jf" })) }),
        )
        .route("/Users/Me", get(|| async { Json(json!({ "Id": "u1" })) }))
        .route(
            "/{root}/{uid}/Views",
            get(|| async {
                Json(json!({ "Items": [
                    { "Id": "films", "Name": "Films", "CollectionType": "movies" },
                    { "Id": "home", "Name": "Home Videos", "CollectionType": "homevideos" },
                    { "Id": "clips", "Name": "Music Videos", "CollectionType": "musicvideos" },
                ] }))
            }),
        )
        .route(
            "/{root}/{uid}/Items",
            get(move |Query(q): Query<HashMap<String, String>>| async move {
                let parent = q.get("ParentId").map_or("", String::as_str);
                let types = q.get("IncludeItemTypes").map_or("", String::as_str);
                let items = match (parent, types) {
                    (_, "Series") => vec![],
                    ("films", "Movie,Episode") => vec![video("m1", "Dune", "Movie", "/m/Dune.mkv")],
                    // What is at the top of the library, folders and files.
                    ("home", "") => vec![
                        json!({ "Id": "d1", "Name": "Italy", "Type": "Folder", "Path": "/videos/Italy" }),
                        json!({ "Id": "v9", "Name": "Loose", "Type": "Video", "Path": "/videos/Loose.mp4" }),
                    ],
                    ("home", "Video,MusicVideo,Movie,Episode") => vec![
                        video("v1", "Clip 10", "Video", "/videos/Italy/Clip 10.mp4"),
                        video("v2", "Clip 2", "Movie", "/videos/Italy/Rome/Clip 2.mp4"),
                        video("v3", "Italy again", "Video", "/videos/Italy again.mp4"),
                    ],
                    ("clips", "") => vec![],
                    ("clips", _) => vec![video("c1", "Song", "MusicVideo", "/clips/Song.mp4")],
                    other => panic!("unexpected request: {other:?}"),
                };
                let total = items.len();
                Json(json!({ "Items": items, "TotalRecordCount": total }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (_dir, state) = brain().await;
    let mut secret = lan_server(AdapterKind::Jellyfin, addr);
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), secret.clone())].into());
    sync_adapter(&state, ADAPTER).await.unwrap();

    let movies = library_page(&state, "library:all").await;
    assert_eq!(movies, [("Dune".to_owned(), "movie:5".to_owned())]);
    let shelf = library_page(&state, "library:collections").await;
    assert_eq!(card_titles(&shelf), ["Italy", "Italy again", "Song"]);
    assert!(shelf[0].1.starts_with("collection:adapter:den:home:"));
    assert!(shelf[1].1.starts_with("adapter:"));
    assert_eq!(
        folder_files(&state, &shelf[0].1).await,
        [
            ("Clip 2".to_owned(), "Clip 2.mp4".to_owned(), Some(90)),
            ("Clip 10".to_owned(), "Clip 10.mp4".to_owned(), Some(90)),
        ]
    );
    let profile = velvet_proto::profiles::Profile::everyone();
    let summary = async || {
        crate::library::discovery_summary(&state, &profile)
            .await
            .unwrap()
    };
    assert!(summary().await.has_collections);

    // A tab only moves things. It must not stop what is playing.
    let (_, generation) = state.adapters.active_runtime(ADAPTER).unwrap();
    secret.tab_libraries = vec!["home videos".into(), "films".into(), "Gone".into()];
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), secret)].into());
    assert_eq!(
        state.adapters.active_runtime(ADAPTER).unwrap().1,
        generation
    );
    let tabs: Vec<_> = summary()
        .await
        .custom_tabs
        .into_iter()
        .map(|tab| (tab.label, tab.feed))
        .collect();
    let tab = |label: &str, key: &str| (label.to_owned(), format!("library:custom:den.{key}"));
    assert_eq!(tabs, [tab("Films", "films"), tab("Home Videos", "home")]);
    assert!(library_page(&state, "library:all").await.is_empty());
    let shelf = library_page(&state, "library:collections").await;
    assert_eq!(card_titles(&shelf), ["Song"]);
    let own = library_page(&state, "library:custom:den.home").await;
    assert_eq!(card_titles(&own), ["Italy", "Italy again"]);
    let films = library_page(&state, "library:custom:den.films").await;
    assert_eq!(card_titles(&films), ["Dune"]);

    // Losing access to the library is the same as having no such folder.
    let mut kid = velvet_proto::profiles::Profile::everyone();
    kid.source_policy.allowed_adapter_libraries = Some(vec![format!("{ADAPTER}/films")]);
    let sort = crate::library::LibrarySort::Az;
    let sheet = crate::library::collection(&state, &kid, &own[0].1, sort).await;
    assert!(sheet.unwrap().is_none());
    server.abort();
}

/// Plex has "Other Videos" as a movie library without an agent.
#[tokio::test]
async fn plex_other_videos_are_folders_apart_from_films() {
    use axum::{Json, extract::Path, http::header, response::IntoResponse, routing::get};
    use serde_json::json;

    let sections_json = json!({ "MediaContainer": { "Directory": [
        { "key": "1", "title": "Films", "type": "movie", "agent": "tv.plex.agents.movie",
          "Location": [{ "id": 1, "path": "/films" }] },
        { "key": "2", "title": "Home", "type": "movie", "agent": "com.plexapp.agents.none",
          "Location": [{ "id": 2, "path": "/old" }, { "id": 3, "path": "/videos/" }] },
    ] } })
    .to_string();
    let sections_xml = r#"<MediaContainer size="2">
      <Directory key="1" title="Films" type="movie" agent="tv.plex.agents.movie"><Location id="1" path="/films"/></Directory>
      <Directory key="2" title="Home" type="movie" agent="com.plexapp.agents.none"><Location id="2" path="/old"/><Location id="3" path="/videos/"/></Directory>
    </MediaContainer>"#
        .to_owned();
    for (kind, sections) in [
        ("application/json", sections_json),
        ("application/xml", sections_xml),
    ] {
        let item = |key: u32, title: &str, file: &str| {
            json!({ "ratingKey": key.to_string(), "type": "movie", "title": title,
                    "Guid": [{ "id": "tmdb://5" }], "duration": 90_000,
                    "Media": [{ "id": key, "duration": 90_000, "Part": [{ "id": key,
                        "key": format!("/library/parts/{key}/file.mp4"), "file": file, "size": 1000 }] }] })
        };
        let app = axum::Router::new()
            .route(
                "/",
                get(|| async { Json(json!({ "MediaContainer": { "machineIdentifier": "px" } })) }),
            )
            .route(
                "/library/sections",
                get(move || async move { ([(header::CONTENT_TYPE, kind)], sections).into_response() }),
            )
            .route(
                "/library/sections/{section}/all",
                get(move |Path(section): Path<String>| async move {
                    let items = if section == "1" {
                        vec![item(1, "Dune", "/films/Dune/Dune.mkv")]
                    } else {
                        vec![
                            item(2, "Clip 10", "/videos/Italy/Clip 10.mp4"),
                            item(3, "Clip 2", "/videos/Italy/Rome/Clip 2.mp4"),
                            item(4, "Loose", "/videos/Loose.mp4"),
                        ]
                    };
                    Json(json!({ "MediaContainer": { "totalSize": items.len(), "Metadata": items } }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (_dir, state) = brain().await;
        state
            .adapters
            .replace_configs(&[(ADAPTER.into(), lan_server(AdapterKind::Plex, addr))].into());
        sync_adapter(&state, ADAPTER).await.unwrap();
        let movies = library_page(&state, "library:movies").await;
        assert_eq!(
            movies,
            [("Dune".to_owned(), "movie:5".to_owned())],
            "{kind}"
        );
        let shelf = library_page(&state, "library:collections").await;
        assert_eq!(card_titles(&shelf), ["Italy", "Loose"], "{kind}");
        let files = folder_files(&state, &shelf[0].1).await;
        assert_eq!(files.len(), 2, "{kind}");
        assert_eq!(files[0], ("Clip 2".into(), "Clip 2.mp4".into(), Some(90)));
        server.abort();
    }
}

async fn serve(app: axum::Router) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, server)
}

/// What the Library shows for a server with one file in Films and in two
/// libraries of home videos, whichever of them the server lists first.
async fn assert_each_library_keeps_its_word(state: &Arc<BrainState>, order: &[&str]) {
    for feed in ["library:all", "library:movies"] {
        let films = library_page(state, feed).await;
        let dune = ("Dune".to_owned(), "movie:5".to_owned());
        assert_eq!(films, [dune], "{feed} {order:?}");
    }
    let shelf = library_page(state, "library:collections").await;
    assert_eq!(card_titles(&shelf), ["Attic", "Italy"], "{order:?}");
    for (title, id) in &shelf {
        let files = folder_files(state, id).await;
        assert_eq!(files.len(), 1, "{title} {order:?}");
        assert_eq!(files[0].1, "Dune.mkv");
    }
}

const ORDERS: [[&str; 3]; 3] = [
    ["films", "home", "attic"],
    ["home", "attic", "films"],
    ["attic", "films", "home"],
];

#[tokio::test]
async fn a_jellyfin_film_in_home_video_libraries_is_each_in_any_crawl_order() {
    use axum::{Json, extract::Query, routing::get};
    use serde_json::json;
    for order in ORDERS {
        let views: Vec<_> = order
            .iter()
            .map(|id| {
                let kind = if *id == "films" {
                    "movies"
                } else {
                    "homevideos"
                };
                json!({ "Id": id, "Name": id, "CollectionType": kind })
            })
            .collect();
        let app = axum::Router::new()
            .route("/System/Info", get(|| async { Json(json!({ "Id": "jf" })) }))
            .route("/Users/Me", get(|| async { Json(json!({ "Id": "u1" })) }))
            .route(
                "/{root}/{uid}/Views",
                get(move || async move { Json(json!({ "Items": views })) }),
            )
            .route(
                "/{root}/{uid}/Items",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    let parent = q.get("ParentId").map_or("", String::as_str);
                    let types = q.get("IncludeItemTypes").map_or("", String::as_str);
                    let film = json!({
                        "Id": "m1", "Name": "Dune", "Type": "Movie", "Path": "/v/Dune.mkv",
                        "ProviderIds": { "Tmdb": "5" },
                        "MediaSources": [{ "Id": "ms1", "Path": "/v/Dune.mkv", "Size": 1000 }],
                    });
                    let folder = |id: &str, name: &str, path: &str| {
                        json!({ "Id": id, "Name": name, "Type": "Folder", "Path": path })
                    };
                    let items = match (parent, types) {
                        (_, "Series") => vec![],
                        ("home", "") => vec![folder("d1", "Italy", "/v")],
                        ("attic", "") => vec![folder("d2", "Attic", "/v/")],
                        _ => vec![film],
                    };
                    Json(json!({ "TotalRecordCount": items.len(), "Items": items }))
                }),
            );
        let (addr, server) = serve(app).await;
        let (_dir, state) = brain().await;
        let secret = lan_server(AdapterKind::Jellyfin, addr);
        state
            .adapters
            .replace_configs(&[(ADAPTER.into(), secret)].into());
        sync_adapter(&state, ADAPTER).await.unwrap();
        assert_each_library_keeps_its_word(&state, &order).await;
        server.abort();
    }
}

#[tokio::test]
async fn a_plex_film_in_home_video_libraries_is_each_in_any_crawl_order() {
    use axum::{Json, extract::Path, routing::get};
    use serde_json::json;
    for order in ORDERS {
        let sections: Vec<_> = order
            .iter()
            .map(|id| {
                let (key, agent, path) = match *id {
                    "films" => ("1", "tv.plex.agents.movie", "/v"),
                    "home" => ("2", "com.plexapp.agents.none", "/v"),
                    _ => ("3", "com.plexapp.agents.none", "/v/Italy"),
                };
                json!({ "key": key, "title": id, "type": "movie", "agent": agent,
                        "Location": [{ "id": 1, "path": path }] })
            })
            .collect();
        let app =
            axum::Router::new()
                .route(
                    "/",
                    get(|| async {
                        Json(json!({ "MediaContainer": { "machineIdentifier": "px" } }))
                    }),
                )
                .route(
                    "/library/sections",
                    get(move || async move {
                        Json(json!({ "MediaContainer": { "Directory": sections } }))
                    }),
                )
                .route(
                    "/library/sections/{section}/all",
                    get(|Path(_): Path<String>| async move {
                        Json(json!({ "MediaContainer": { "totalSize": 1, "Metadata": [{
                        "ratingKey": "9", "type": "movie", "title": "Dune",
                        "Guid": [{ "id": "tmdb://5" }],
                        "Media": [{ "id": 9, "Part": [{ "id": 9, "key": "/library/parts/9/file.mkv",
                            "file": "/v/Italy/Attic/Dune.mkv", "size": 1000 }] }],
                    }] } }))
                    }),
                );
        let (addr, server) = serve(app).await;
        let (_dir, state) = brain().await;
        let secret = lan_server(AdapterKind::Plex, addr);
        state
            .adapters
            .replace_configs(&[(ADAPTER.into(), secret)].into());
        sync_adapter(&state, ADAPTER).await.unwrap();
        assert_each_library_keeps_its_word(&state, &order).await;
        server.abort();
    }
}

/// Folders are told apart by what the server knows them as, and only folders
/// count. Two long names can look alike once they are shortened for display.
#[tokio::test]
async fn jellyfin_folders_with_the_same_shown_name_stay_apart() {
    use axum::{Json, extract::Query, routing::get};
    use serde_json::json;
    let long = |end: &str| format!("{} {end}", "Holiday ".repeat(9).trim());
    let (first, second) = (long("one"), long("two"));
    let app = axum::Router::new()
        .route(
            "/System/Info",
            get(|| async { Json(json!({ "Id": "jf" })) }),
        )
        .route("/Users/Me", get(|| async { Json(json!({ "Id": "u1" })) }))
        .route(
            "/{root}/{uid}/Views",
            get(|| async {
                Json(json!({ "Items": [
                    { "Id": "home", "Name": "Home", "CollectionType": "homevideos" },
                ] }))
            }),
        )
        .route(
            "/{root}/{uid}/Items",
            get(move |Query(q): Query<HashMap<String, String>>| async move {
                let entry = |id: &str, name: &str, kind: &str, path: &str| {
                    json!({ "Id": id, "Name": name, "Type": kind, "Path": path,
                            "MediaSources": [{ "Id": format!("s{id}"), "Path": path, "Size": 9 }] })
                };
                let items = match q.get("IncludeItemTypes").map_or("", String::as_str) {
                    "Series" => vec![],
                    "" => vec![
                        entry("d1", &first, "Folder", &format!(r"C:\Videos\{first}")),
                        entry("d2", &second, "Folder", &format!(r"C:\Videos\{second}\")),
                        entry("d3", "Everything", "Folder", "/"),
                        entry("d4", "Nothing", "Folder", " "),
                        entry("d5", "Box", "BoxSet", r"C:\Videos"),
                    ],
                    _ => vec![
                        entry("v1", "a", "Video", &format!(r"C:\Videos\{first}\a.mp4")),
                        entry("v2", "b", "Video", &format!("c:/videos/{second}/b.mp4")),
                        entry("v3", "Loose", "Video", r"C:\Videos\Loose.mp4"),
                    ],
                };
                Json(json!({ "TotalRecordCount": items.len(), "Items": items }))
            }),
        );
    let (addr, server) = serve(app).await;
    let (_dir, state) = brain().await;
    let secret = lan_server(AdapterKind::Jellyfin, addr);
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), secret)].into());
    sync_adapter(&state, ADAPTER).await.unwrap();
    let shelf = library_page(&state, "library:collections").await;
    let shown = card_titles(&shelf);
    assert_eq!(shown.len(), 3, "{shown:?}");
    assert_eq!(shown[0], shown[1]);
    assert_eq!(shown[2], "Loose");
    assert_ne!(shelf[0].1, shelf[1].1);
    let mut files = Vec::new();
    for (_, id) in &shelf[..2] {
        files.extend(folder_files(&state, id).await);
    }
    files.sort();
    let titles: Vec<_> = files.iter().map(|file| file.0.as_str()).collect();
    assert_eq!(titles, ["a", "b"]);
    server.abort();
}
