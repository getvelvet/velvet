//! Offline fixtures shared between the interactive resolver and Radar.
use super::*;
use crate::local::inventory_tests::{generations, monitor};
use crate::season::radar::{
    self as evidence,
    tests::{brain, disk, publish, request},
};
use velvet_db::adapters::AdapterUnit;
use velvet_plugins::AdapterSecret;
use velvet_proto::{
    AliasSpan, EntityAlias, EntityKind, WorkDomain, WorkRecord, WorkStatus, radar::Mode,
};

const ADAPTER: &str = "den";

fn configure(state: &BrainState) -> (AdapterSecret, AdapterScope) {
    let secret = AdapterSecret {
        kind: AdapterKind::Jellyfin,
        url: "https://fixture.invalid".into(),
        enabled: true,
        ..Default::default()
    };
    state
        .adapters
        .replace_configs(&[(ADAPTER.into(), secret.clone())].into());
    let scope = AdapterScope {
        adapter_id: ADAPTER.into(),
        kind: "jellyfin".into(),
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
    let publication = Publication::begin(state, ADAPTER).await?;
    let lock = state.adapters.publish_lock(ADAPTER);
    let _guard = lock.lock().await;
    publication.success(scope, rows, &items, &variants).await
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
        Publication::begin(&state, ADAPTER)
            .await
            .unwrap()
            .failure(status, "offline")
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
    Publication::begin(&state, ADAPTER)
        .await
        .unwrap()
        .failure("invalid", "partial")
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
async fn native_cour_resolves_the_same_owned_episode_as_radar_without_scrapers() {
    let (_dir, state) = brain().await;
    state.plugins.set_builtin_scrapers(false);
    let (_, scope) = configure(&state);
    let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
    cour.episode_count = Some(3);
    cour.status = Some(WorkStatus::Finished);
    let work = state.db.create_work(&cour).await.unwrap();
    let mut link = EntityAlias::new("tmdb", "tv", "4321", work);
    link.span = Some(AliasSpan {
        season: Some(1),
        ep_start: Some(13),
        ep_end: Some(15),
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
                bad.unit = Some(4);
                bad.episode = Some(4);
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
