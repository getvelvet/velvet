//! Per-test databases and synthetic inventory only. Even the optional Wasm
//! test dispatches every request through a recording transport.
mod losses;

use std::collections::HashSet;
use std::sync::Mutex;

use futures::future::BoxFuture;
use serde_json::json;
use velvet_db::{
    OutcomeReport, PlaybackOutcomeKind, ReleaseFactsRow,
    local::{FileRevision, LocalFile, LocalFileUpdate, LocalLibrary, LocalSidecar, LocalUnit},
};
use velvet_plugins::{
    CacheAnswer, HttpTransport, InventoryFile, OutboundRequest, OutboundResponse, ScrapeTarget,
    SecretConfig, TorrentInventory,
};
use velvet_proto::{
    AliasSpan, DeviceProfile, EntityAlias, EntityKind, OpticalAudioBadge, WorkDomain, WorkRecord,
    WorkStatus,
    profiles::SourceMatching::{Balanced, Exact, Flexible},
    radar::{Confidence, State},
};

use super::*;
use crate::{
    config::BrainConfig,
    local::{LocalLibraryConfig, LocalLibraryKind},
};

const HASH: &str = "abcdef0123456789abcdef0123456789abcdef01";
const OTHER: &str = "0123456789abcdef0123456789abcdef01234567";

struct Offline;
impl HttpTransport for Offline {
    fn send(
        &self,
        _: OutboundRequest,
    ) -> BoxFuture<'static, std::result::Result<OutboundResponse, String>> {
        panic!("an index-only test tried to contact a provider");
    }
}

fn library_fixture() -> (tempfile::TempDir, BrainConfig) {
    // The system temp directory can be inside a protected media root (Windows
    // AppData or Linux /var/tmp). Keep the fixture under Cargo's test workspace
    // there while preserving the native per-user temp dir on Darwin.
    let scratch = if cfg!(target_os = "macos") {
        tempfile::tempdir().unwrap()
    } else {
        let target = std::env::current_dir().unwrap().join("target");
        std::fs::create_dir_all(&target).unwrap();
        tempfile::tempdir_in(target).unwrap()
    };
    let dir = scratch.path();
    let config = BrainConfig {
        data_dir: dir.join("data"),
        plugins_dir: dir.join("plugins"),
        secrets_path: dir.join("no-config"),
        enable_mdns: Some(false),
        prewarm_artwork: false,
        update_check: false,
        local_libraries: vec![LocalLibraryConfig {
            id: "library".into(),
            name: "Fixture".into(),
            path: dir.join("media"),
            kind: LocalLibraryKind::Mixed,
            enabled: true,
            removable: false,
            sentinel: None,
            nfo_precedence: Default::default(),
            own_tab: false,
        }],
        ..Default::default()
    };
    (scratch, config)
}

pub(crate) async fn brain() -> (tempfile::TempDir, Arc<BrainState>) {
    let (dir, cfg) = library_fixture();
    let b = Arc::new(
        BrainState::new_with_plugin_transport(cfg, SecretConfig::default(), Arc::new(Offline))
            .await
            .unwrap(),
    );
    b.db.register_device(&DeviceProfile::fire_tv_aftdct31("fire"))
        .await
        .unwrap();
    b.db.register_device(&DeviceProfile::chromecast_sabrina("cast"))
        .await
        .unwrap();
    (dir, b)
}

pub(crate) async fn default_subtitles(b: &BrainState, mode: &str) {
    let patch = velvet_proto::PlaybackPrefsPatch {
        subtitle_default: Some(mode.into()),
        ..Default::default()
    };
    crate::household::apply_playback_prefs_patch(b, patch)
        .await
        .unwrap()
        .unwrap();
}

/// Judge with the viewer's own subtitle setting, as the worker does.
pub(super) async fn evaluate(
    b: &BrainState,
    obs: &Observation,
    r: &StreamResolveRequest,
    matching: SourceMatching,
) -> Result<Evaluation> {
    let prefs = crate::household::load_playback_prefs(b).await?;
    let dialogue_optional = !preflight::wants_dialogue_subtitles(&prefs);
    super::evaluate(b, obs, r, matching, dialogue_optional).await
}

pub(crate) fn request(unit: u16) -> StreamResolveRequest {
    let series = unit != 0;
    StreamResolveRequest {
        media_id: if series { "series:4321" } else { "movie:4321" }.into(),
        kind: if series {
            MediaKind::Series
        } else {
            MediaKind::Movie
        },
        ids: ExternalIds {
            tmdb: Some(4321),
            imdb: Some("tt1004321".into()),
            trakt: None,
        },
        title: "Story".into(),
        year: Some(2024),
        work_id: None,
        episode: series.then_some(unit),
        season: series.then_some(1),
        unit: None,
        original_language: Some("en".into()),
        preferred_audio_lang: None,
        preferred_subtitle_lang: None,
        audio_mode: Some("original".into()),
        device_id: Some("fire".into()),
        screen: None,
    }
}

fn size(unit: u16) -> u64 {
    1_000_000_000 + u64::from(unit)
}

pub(crate) fn facts(hash: &str, index: i64, unit: u16) -> ReleaseFactsRow {
    ReleaseFactsRow {
        info_hash: hash.into(),
        file_idx: index,
        container: "mkv".into(),
        duration_ms: Some(1_500_000),
        vcodec: Some("avc".into()),
        width: Some(1920),
        height: Some(1080),
        bit_depth: Some(8),
        fps_num: None,
        fps_den: None,
        hdr: Some("sdr".into()),
        dv_profile: None,
        dv_bl_compat: None,
        dv_has_el: false,
        has_cues: 1,
        has_font_attachments: false,
        attachment_bytes: 0,
        has_ordered_chapters: false,
        os_file_hash: None,
        size_bytes: Some(size(unit) as i64),
        audio_tracks_json: r#"[{"track_idx":1,"codec":"aac","lang":"eng","channels":2}]"#.into(),
        sub_tracks_json: "[]".into(),
        evidence: preflight::EVIDENCE_TRACKS_COMPLETE,
        probed_at: Utc::now(),
    }
}

fn name(unit: u16) -> String {
    if unit == 0 {
        "Story.2024.1080p.WEB-DL.H264.mkv".into()
    } else {
        format!("Story.S01E{unit:02}.1080p.WEB-DL.H264.mkv")
    }
}

pub(crate) fn disk(unit: u16) -> LocalFileUpdate {
    let id = u64::from(unit) + 1;
    let mut f = LocalFileUpdate {
        file: LocalFile {
            certification: None,
            file_id: format!("{id:032x}"),
            uid: format!("loc:{id:016x}"),
            library_id: "library".into(),
            rel_path: format!("Private/{}", name(unit)),
            revision: FileRevision {
                dev: 1,
                ino: id as i64,
                size_bytes: size(unit) as i64,
                mtime_ns: 1,
            },
            os_hash: None,
            probed_fp: 1,
            media_kind: request(unit).kind.as_str().into(),
            title: "Story".into(),
            year: Some(2024),
            tmdb_id: Some(4321),
            imdb_id: Some("tt1004321".into()),
            work_id: None,
            match_state: 1,
            missing_since: None,
            ..LocalFile::default()
        },
        units: Vec::new(),
        sidecars: Vec::new(),
        facts: None,
    };
    if unit != 0 {
        f.units.push(LocalUnit {
            season: 1,
            episode: i64::from(unit),
            abs_episode: None,
            ..Default::default()
        });
    }
    f.facts = Some(facts(&f.file.uid, 0, unit));
    f
}

pub(crate) async fn publish(b: &BrainState, files: &[LocalFileUpdate]) {
    let library = LocalLibrary {
        library_id: "library".into(),
        root_path: b.config.local_libraries[0]
            .path
            .to_string_lossy()
            .into_owned(),
        kind: "mixed".into(),
        root: Some((1, 1)),
        sentinel_stamp: None,
        status: "online".into(),
        last_scan_at: None,
        scan_ms: None,
    };
    b.db.apply_local_scan(&[library], files, &[]).await.unwrap();
}

pub(crate) fn torrent(unit: u16, hash: &str) -> StreamCandidate {
    let filename = name(unit);
    StreamCandidate {
        id: format!("torrentio:{hash}:{unit}"),
        provider: "torrentio".into(),
        debrid_provider: Some("torbox".into()),
        raw_title: filename.clone(),
        filename: Some(filename.clone()),
        info_hash: Some(hash.into()),
        file_idx: Some(unit.into()),
        direct_url: None,
        size_bytes: size(unit),
        seeders: 5,
        cached: true,
        parsed: velvet_ranker::parse_release(&filename, None),
        score: 500,
        optical_badge: OpticalAudioBadge::Unknown,
        veto: 0,
        why: 0,
        provenance: None,
        veto_line: None,
        release_group: Some("GROUP".into()),
        print: None,
    }
}

fn inventory(units: &[u16]) -> TorrentInventory {
    TorrentInventory {
        cache: CacheAnswer::Ready,
        complete: true,
        files: units
            .iter()
            .map(|&unit| InventoryFile {
                file_idx: Some(unit.into()),
                file_path: format!("Private/{}", name(unit)),
                byte_length: size(unit),
                provider_file_id: Some(format!("f{unit}")),
            })
            .collect(),
    }
}

async fn add(
    b: &BrainState,
    o: &mut Observation,
    r: &StreamResolveRequest,
    hash: &str,
    inv: &TorrentInventory,
) {
    let mut target = Target::load(b, r).await;
    if let Some(t) = &mut target {
        t.aired.extend(&o.units);
    }
    let mut c = torrent(r.episode.unwrap_or(0), hash);
    c.file_idx = None;
    c.filename = None;
    c.raw_title = if target.is_some() {
        "Story.S01.WEB-DL"
    } else {
        "Story.2024.1080p"
    }
    .into();
    let q = ScrapeTarget::new(&r.ids, r.kind, &r.title, r.year, r.season, r.episode);
    let pack = inventory::Pack {
        generation: o.generation,
        hash: hash.into(),
        provider: "torbox".into(),
    };
    providers::add_inventory(o, target.as_ref(), &q, &pack, &c, None, inv);
}

async fn check(
    b: &BrainState,
    o: &Observation,
    r: &StreamResolveRequest,
    policy: SourceMatching,
    expected: State,
) -> (Assessment, Vec<Hint>) {
    let result = plan(b, o, r, policy).await.unwrap();
    let (a, hints) = &result;
    assert_eq!(a.state, expected, "{policy:?} {a:?}");
    assert!(a.checked_at > 0 && a.summary.len() <= 320 && !a.summary.is_empty());
    let public = serde_json::to_string(a).unwrap();
    for forbidden in [
        "Private", HASH, OTHER, "loc:", "adp:", "torbox", "http", ".mkv",
    ] {
        assert!(!public.contains(forbidden));
    }
    if expected == State::Ready {
        assert_eq!(a.found, a.total);
        assert_ne!(a.confidence, Confidence::Unknown);
        assert!(hints.iter().map(|h| h.unit).eq(o.units.iter().copied()));
    } else {
        assert!(hints.is_empty());
        assert_eq!(a.confidence, Confidence::Unknown);
    }
    result
}

#[tokio::test]
async fn profile_library_selection_precedes_the_copy_cap() {
    let (dir, mut cfg) = library_fixture();
    let mut roots = Vec::new();
    let mut files = Vec::new();
    for n in 0..5 {
        let mut root = cfg.local_libraries[0].clone();
        root.id = format!("library{n}");
        root.path = dir.path().join(&root.id);
        roots.push(LocalLibrary {
            library_id: root.id.clone(),
            root_path: root.path.to_string_lossy().into_owned(),
            kind: "mixed".into(),
            root: Some((1, n + 1)),
            status: "online".into(),
            sentinel_stamp: None,
            last_scan_at: None,
            scan_ms: None,
        });
        let mut file = disk(0);
        file.file.library_id = root.id.clone();
        file.file.file_id = format!("{:032x}", n + 1);
        file.file.uid = format!("loc:{:016x}", n + 1);
        file.file.revision.ino = n + 1;
        file.facts = None;
        files.push(file);
        cfg.local_libraries.push(root);
    }
    let b = Arc::new(
        BrainState::new_with_plugin_transport(cfg, SecretConfig::default(), Arc::new(Offline))
            .await
            .unwrap(),
    );
    b.db.apply_local_scan(&roots, &files, &[]).await.unwrap();
    let mut p = velvet_proto::profiles::Profile::everyone();
    p.source_policy.allowed_local_libraries = Some(vec!["library4".into()]);
    let obs = observe_for_profile(&b, &request(0), &[0], Mode::Copy, false, &p)
        .await
        .unwrap();
    assert_eq!(obs.file_count(), 1);
    assert_eq!(obs.files[0].hint.hash, files[4].file.uid);
    assert!(!obs.unknown);
}

#[tokio::test]
async fn local_only_evidence_can_plan_a_play_but_never_settles_discovery() {
    let (_dir, b) = brain().await;
    let r = request(0);
    publish(&b, &[disk(0)]).await;
    let local = observe_local(&b, &r, &[0], Mode::Copy).await.unwrap();
    assert!(local.deferred());
    assert!(!local.reusable(&b, &r, &[0], Mode::Copy));
    let (_, hints) = check(&b, &local, &r, Exact, State::Ready).await;
    assert!(!hints[0].uses_source("torbox", &hints[0].hash));
    let full = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    assert!(!full.deferred());
    assert!(full.reusable(&b, &r, &[0], Mode::Copy));
    assert!(observe_local(&b, &r, &[1], Mode::Copy).await.is_err());
}

#[tokio::test]
async fn loss_matches_all_episodes_of_a_pack_only_on_the_supplier_that_lost_it() {
    let (_dir, b) = brain().await;
    let r = request(2);
    let mut o = observe(&b, &r, &[1, 2], Mode::Season).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[1, 2])).await;
    assert_eq!(o.file_count(), 2);
    assert!(o.uses_source("torbox", HASH));
    assert!(!o.uses_source("torbox", OTHER));
    assert!(!o.uses_source("realdebrid", HASH));
    for file in &o.files {
        assert!(file.hint.uses_source("torbox", HASH));
        assert!(!file.hint.uses_source("realdebrid", HASH));
        assert!(!file.hint.uses_source("torbox", OTHER));
    }
}

#[tokio::test]
async fn one_movie_observation_is_reduced_per_tv_and_viewer_with_real_disk_ids() {
    let (_dir, b) = brain().await;
    let mut f = disk(0);
    f.facts.as_mut().unwrap().vcodec = Some("av1".into());
    f.sidecars.push(LocalSidecar {
        rel_path: "Private/en.srt".into(),
        format: "srt".into(),
        lang: Some("en".into()),
        forced: false,
        sdh: false,
        is_default: false,
        size_bytes: 99,
        mtime_ns: 2,
    });
    publish(&b, &[f]).await;
    let mut r = request(0);
    r.device_id = Some("cast".into());
    r.preferred_audio_lang = Some("ja".into());
    let obs = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    assert_eq!(obs.files.len(), 1);
    check(&b, &obs, &r, Flexible, State::Waiting).await;
    r.preferred_audio_lang = None;
    check(&b, &obs, &r, Flexible, State::Waiting).await;
    r.device_id = Some("fire".into());
    r.preferred_subtitle_lang = Some("eng".into());
    let (a, hints) = check(&b, &obs, &r, Exact, State::Ready).await;
    assert_eq!(a.confidence, Confidence::Confirmed);
    let mut c = b.local_candidates(&r).await.unwrap().pop().unwrap();
    c.score = 1;
    assert!(hints[0].matches(&c));
    c.info_hash = Some("loc:bbbbbbbbbbbbbbbb".into());
    assert!(!hints[0].matches(&c));
    r.preferred_subtitle_lang = Some("de".into());
    check(&b, &obs, &r, Flexible, State::Waiting).await;
    r.device_id = None;
    check(&b, &obs, &r, Exact, State::Found).await;
    r.device_id = Some("not-enrolled".into());
    check(&b, &obs, &r, Balanced, State::Found).await;
    r.media_id = "movie:7".into();
    assert!(plan(&b, &obs, &r, Balanced).await.is_err());
}

#[tokio::test]
async fn indexed_season_supplies_missing_context_but_cannot_rescue_contradictory_labels() {
    let (_dir, b) = brain().await;
    let r = request(2);
    for (path, possible, exact) in [
        ("Story/Season 01/E02.mkv", true, true),
        ("Story/Season 01/E03.mkv", false, false),
        ("Story/Season 01/Chapter.mkv", true, true),
        ("Story.1x02.S01E02.mkv", true, true),
        ("Story [S01E02].mkv", true, true),
        ("Story (1x02) [1920x1080] [E0F12345].mkv", true, true),
        ("Story [E02v2] [1080p].mkv", true, true),
        ("Story [1x02] (S01E02).mkv", true, true),
        ("Story.S01E02 [1x03].mkv", false, false),
        ("Story.1x02 (S02E02).mkv", false, false),
        ("Story [1x02] [E03].mkv", false, false),
        ("Story - 02 [1x03].mkv", false, false),
        ("Story [S01E01-E03].mkv", true, false),
        ("Story [S01E01-E03] [E04].mkv", false, false),
        ("Story.1x01.1x03.mkv", false, false),
        ("Story.E01.E03.mkv", false, false),
        ("Story.S01E01.1x03.mkv", false, false),
        ("Story.S01E01-E03.mkv", true, false),
        ("Story.1x01-03.mkv", true, false),
        ("Story.S01E01E02.mkv", true, false),
    ] {
        let mut file = disk(2);
        file.file.rel_path = path.into();
        publish(&b, &[file]).await;
        let o = observe_local(&b, &r, &[2], Mode::Copy).await.unwrap();
        assert_eq!(o.file_count(), usize::from(exact), "{path}");
        assert_eq!(
            b.local_candidates(&r).await.unwrap().len(),
            usize::from(possible),
            "{path}"
        );
    }
}

#[tokio::test]
async fn a_finished_split_cour_uses_the_index_even_when_show_numbers_overlap_its_local_run() {
    let (_dir, b) = brain().await;
    b.plugins.set_builtin_scrapers(false);
    let mut req = request(2);
    req.kind = MediaKind::Anime;
    req.unit = Some(2);
    for (start, end) in [(1, 12), (13, 26)] {
        let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
        cour.episode_count = Some(end - start + 1);
        cour.status = Some(WorkStatus::Finished);
        let work = b.db.create_work(&cour).await.unwrap();
        let mut link = EntityAlias::new("tmdb", "tv", "4321", work);
        link.span = Some(AliasSpan {
            season: Some(1),
            ep_start: Some(start),
            ep_end: Some(end),
            work_ep_start: Some(1),
        });
        b.db.upsert_alias(&link).await.unwrap();
        req.media_id = format!("work:{work}");
    }
    let files: Vec<_> = (13..=26).map(disk).collect();
    publish(&b, &files).await;
    let units: Vec<_> = (1..=14).collect();
    let obs = observe_local(&b, &req, &units, Mode::Season).await.unwrap();
    let (_, hints) = check(&b, &obs, &req, Exact, State::Ready).await;
    let playback = b.resolve_streams(req.clone()).await.unwrap().candidates;
    assert_eq!(playback.len(), 1);
    assert!(hints[1].matches(&playback[0]));
    assert_eq!(playback[0].filename.as_deref(), Some(name(14).as_str()));

    // Unindexed pack names lack the independent coordinate evidence.
    let target = Target::load(&b, &req).await.unwrap();
    assert!(
        target
            .map_span(pins::episode_span(&name(14)).unwrap().0)
            .is_none()
    );
    for label in ["S01E02", "1x15", "S02E14", "E14", "S01E14 [1x02]"] {
        let mut file = disk(14);
        file.file.rel_path = format!("Story.{label}.mkv");
        publish(&b, &[file]).await;
        let obs = observe_local(&b, &req, &[2], Mode::Copy).await.unwrap();
        assert_eq!(obs.file_count(), 0, "{label}");
        assert!(
            b.local_candidates(&req).await.unwrap().is_empty(),
            "{label}"
        );
    }
}

/// TMDb has two seasons of three, the files one of five and one of one. TMDb's
/// S02E01 is the file S01E04, never the file S02E01.
#[tokio::test]
async fn renumbered_files_are_planned_as_the_episodes_they_are() {
    let (_dir, b) = brain().await;
    b.plugins.set_builtin_scrapers(false);
    let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
    cour.episode_count = Some(6);
    cour.status = Some(WorkStatus::Finished);
    let work = b.db.create_work(&cour).await.unwrap();
    for (season, unit) in [(1, 1), (2, 4)] {
        let mut link = EntityAlias::new("tmdb", "tv", "4321", work);
        link.span = Some(AliasSpan {
            season: Some(season),
            ep_start: Some(1),
            ep_end: Some(3),
            work_ep_start: Some(unit),
        });
        b.db.upsert_alias(&link).await.unwrap();
    }
    b.db.kv_set(
        "tmdb:tv:4321",
        r#"{"seasons":[{"season_number":1,"episode_count":3},{"season_number":2,"episode_count":3}]}"#,
    )
    .await
    .unwrap();
    let mut files: Vec<_> = (1..=6).map(disk).collect();
    files[5].file.rel_path = "Private/Story.S02E01.mkv".into();
    (files[5].units[0].season, files[5].units[0].episode) = (2, 1);
    publish(&b, &files).await;
    let mut req = request(1);
    req.media_id = format!("work:{work}");
    req.kind = MediaKind::Anime;
    for unit in 1..=6u16 {
        req.episode = Some(unit);
        req.unit = Some(unit.into());
        let obs = observe_local(&b, &req, &[unit], Mode::Copy).await.unwrap();
        assert_eq!(obs.file_count(), 1, "{unit}");
        let file = &files[usize::from(unit) - 1].file;
        assert_eq!(obs.files[0].hint.hash, file.uid, "{unit}");
        let playback = b.local_candidates(&req).await.unwrap();
        assert_eq!(playback.len(), 1, "{unit}");
        assert_eq!(
            playback[0].filename.as_deref(),
            Some(crate::local::filename(file))
        );
    }
}

#[tokio::test]
async fn incomplete_and_contradictory_indexes_do_not_skip_the_requested_episode() {
    let (_dir, b) = brain().await;
    let mut multi = disk(2);
    multi.units.push(LocalUnit {
        season: 1,
        episode: 3,
        abs_episode: None,
        ..Default::default()
    });
    let mut conflict = disk(4);
    conflict.file.imdb_id = Some("tt99999".into());
    let mut wrong = disk(5);
    wrong.file.rel_path = name(7);
    publish(&b, &[disk(1), multi, conflict, wrong]).await;
    let r = request(2);
    let o = observe(&b, &r, &[2], Mode::Copy).await.unwrap();
    check(&b, &o, &r, Flexible, State::Waiting).await;
    let o = observe(&b, &r, &[1, 2, 3, 4, 5], Mode::Season)
        .await
        .unwrap();
    let (a, _) = check(&b, &o, &r, Flexible, State::Found).await;
    assert_eq!((a.found, a.total), (1, 5));
    for units in [&[][..], &[1, 3], &[1, 2, 2], &[1, 3, 2], &[0, 1, 2]] {
        assert!(observe(&b, &r, units, Mode::Season).await.is_err());
    }
    assert!(observe(&b, &r, &[3], Mode::Copy).await.is_err());
    assert!(observe(&b, &r, &[1, 2], Mode::Copy).await.is_err());
}

#[tokio::test]
async fn comparison_freezes_the_same_evidence_and_only_issues_the_selected_hints() {
    let (_dir, b) = brain().await;
    let mut r = request(1);
    let mut obs = observe(&b, &r, &[1, 2, 3], Mode::Season).await.unwrap();
    add(&b, &mut obs, &r, HASH, &inventory(&[1, 2, 3])).await;
    b.db.upsert_release_facts(&facts(HASH, 1, 1)).await.unwrap();
    let (active, hints, before) = compare(&b, &obs, &r, Balanced).await.unwrap();
    assert_eq!(active, before[1]);
    assert!(hints.is_empty());
    assert_eq!(
        before.each_ref().map(|a| a.state),
        [State::Found, State::Found, State::Ready]
    );
    assert_eq!(before[2].confidence, Confidence::Likely);
    assert!(before.iter().all(|a| a.checked_at == obs.checked_at));
    let (active, hints, same) = compare(&b, &obs, &r, Flexible).await.unwrap();
    assert_eq!(same, before);
    assert_eq!(active, same[2]);
    assert!(hints.iter().map(|h| h.unit).eq([1, 2, 3]));

    // One more measured sibling changes Balanced on the next check. The
    // previously returned assessments still describe the earlier evidence.
    b.db.upsert_release_facts(&facts(HASH, 2, 2)).await.unwrap();
    let (active, hints, after) = compare(&b, &obs, &r, Exact).await.unwrap();
    assert_eq!(active, after[0]);
    assert!(hints.is_empty());
    assert_eq!(
        after.each_ref().map(|a| a.state),
        [State::Found, State::Ready, State::Ready]
    );
    assert_eq!(before[1].state, State::Found);
    assert_eq!(after[1].confidence, Confidence::Likely);
    r.device_id = None;
    let (active, hints, unassigned) = compare(&b, &obs, &r, Flexible).await.unwrap();
    assert!(hints.is_empty());
    assert!(
        unassigned
            .iter()
            .all(|a| a == &active && a.state == State::Found)
    );
}

#[tokio::test]
async fn exact_needs_one_edition_balanced_can_fill_a_gap_flexible_can_change_quality() {
    let (_dir, b) = brain().await;
    let r = request(1);
    let mut other = disk(2);
    other.file.rel_path = format!("Elsewhere/{}", name(2));
    publish(&b, &[disk(1), other, disk(3)]).await;
    let obs = observe(&b, &r, &[1, 2, 3], Mode::Season).await.unwrap();
    let (a, _) = check(&b, &obs, &r, Exact, State::Found).await;
    assert_eq!(a.found, 3);
    check(&b, &obs, &r, Balanced, State::Ready).await;
    let mut lower = facts(&disk(2).file.uid, 0, 2);
    lower.height = Some(720);
    lower.width = Some(1280);
    b.db.upsert_release_facts(&lower).await.unwrap();
    check(&b, &obs, &r, Balanced, State::Found).await;
    let (a, _) = check(&b, &obs, &r, Flexible, State::Ready).await;
    assert!(a.summary.contains("varies"));
    let (active, hints, alternatives) = compare(&b, &obs, &r, Balanced).await.unwrap();
    assert_eq!(alternatives[2], a);
    assert_eq!(active.state, State::Found);
    assert!(hints.is_empty());
    assert_eq!(alternatives[2].confidence, Confidence::Confirmed);
}

#[tokio::test]
async fn a_confirmed_gap_fill_stays_ready_when_an_unmeasured_sibling_appears() {
    let (_dir, b) = brain().await;
    let r = request(1);
    let mut o = observe(&b, &r, &[1, 2, 3], Mode::Season).await.unwrap();
    for (pack, episodes) in [(HASH, &[1, 2][..]), (OTHER, &[3][..])] {
        add(&b, &mut o, &r, pack, &inventory(episodes)).await;
        for &n in episodes {
            b.db.upsert_release_facts(&facts(pack, i64::from(n), n))
                .await
                .unwrap();
        }
    }
    let (before, _) = check(&b, &o, &r, Balanced, State::Ready).await;
    assert_eq!(before.confidence, Confidence::Confirmed);

    // The first pack acquires E3. We know its size but haven't measured its
    // tracks yet. A viewer should keep their confirmed E3 until then.
    let mut fresh = observe(&b, &r, &[1, 2, 3], Mode::Season).await.unwrap();
    add(&b, &mut fresh, &r, HASH, &inventory(&[1, 2, 3])).await;
    add(&b, &mut fresh, &r, OTHER, &inventory(&[3])).await;
    for policy in [Balanced, Flexible] {
        let (a, h) = check(&b, &fresh, &r, policy, State::Ready).await;
        assert_eq!(a.confidence, Confidence::Confirmed, "{policy:?}");
        assert_eq!(h[2].hash, OTHER);
    }
    check(&b, &fresh, &r, Exact, State::Found).await;
    b.db.upsert_release_facts(&facts(HASH, 3, 3)).await.unwrap();
    for policy in [Exact, Balanced, Flexible] {
        let (_, h) = check(&b, &fresh, &r, policy, State::Ready).await;
        assert!(h.iter().all(|hint| hint.hash == HASH));
    }
}

#[tokio::test]
async fn a_coherent_complete_pack_wins_and_inference_is_never_transitive() {
    let (_dir, b) = brain().await;
    let r = request(1);
    let mut o = observe(&b, &r, &[1, 2, 3], Mode::Season).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[1, 2, 3])).await;
    assert_eq!(o.files.len(), 3);
    for policy in [Exact, Balanced, Flexible] {
        check(&b, &o, &r, policy, State::Found).await;
    }
    for n in 1..=3 {
        b.db.upsert_release_facts(&facts(HASH, i64::from(n), n))
            .await
            .unwrap();
        let (a, _) = check(&b, &o, &r, Flexible, State::Ready).await;
        assert_eq!(
            a.confidence,
            if n == 3 {
                Confidence::Confirmed
            } else {
                Confidence::Likely
            }
        );
        check(
            &b,
            &o,
            &r,
            Balanced,
            if n >= 2 { State::Ready } else { State::Found },
        )
        .await;
        check(
            &b,
            &o,
            &r,
            Exact,
            if n == 3 { State::Ready } else { State::Found },
        )
        .await;
    }
    // A higher-quality but incomplete source cannot split a coherent release.
    add(&b, &mut o, &r, OTHER, &inventory(&[1, 3])).await;
    for n in [1, 3] {
        let mut uhd = facts(OTHER, i64::from(n), n);
        uhd.height = Some(2160);
        uhd.width = Some(3840);
        b.db.upsert_release_facts(&uhd).await.unwrap();
    }
    let (_, hints) = check(&b, &o, &r, Flexible, State::Ready).await;
    assert!(hints.iter().all(|h| h.hash == HASH));
    let mut misstated = facts(HASH, 2, 2);
    misstated.size_bytes = Some(5);
    b.db.upsert_release_facts(&misstated).await.unwrap();
    check(&b, &o, &r, Flexible, State::Found).await;
}

#[test]
fn fresh_hints_require_a_playable_matching_file_never_only_the_pack() {
    let c = torrent(2, HASH);
    let hint = test_hint(2, &c);
    assert!(hint.matches(&c));
    assert!(!hint.matches(&torrent(1, HASH)));
    assert!(!hint.matches(&torrent(2, OTHER)));
    for mutate in [
        (|c: &mut StreamCandidate| c.veto = 1) as fn(&mut StreamCandidate),
        |c| c.score = -1,
        |c| c.cached = false,
        |c| c.file_idx = Some(4),
        |c| c.filename = Some(name(4)),
        |c| {
            c.file_idx = None;
            c.filename = None;
        },
        |c| c.debrid_provider = Some("different".into()),
        |c| c.direct_url = Some("https://invalid.example/stream".into()),
        |c| c.raw_title = "Story.S01E02.HDCAM.mkv".into(),
        |c| c.raw_title = name(3),
        |c| c.size_bytes += 1,
    ] {
        let mut changed = c.clone();
        mutate(&mut changed);
        assert!(!hint.matches(&changed));
    }
}

#[tokio::test]
async fn unknown_tracks_do_not_hide_other_language_conflicts_in_radar_or_playback() {
    use velvet_db::profiles::StoredProfile;
    use velvet_proto::{PlaybackPrefs, profiles::Profile};

    let (_dir, b) = brain().await;
    for require_audio in [false, true] {
        let mut file = disk(0);
        let row = file.facts.as_mut().unwrap();
        let mut r = request(0);
        if require_audio {
            r.preferred_audio_lang = Some("fr".into());
            row.sub_tracks_json = r#"[{"track_idx":3,"codec":"srt","lang":"und"}]"#.into();
        } else {
            r.preferred_subtitle_lang = Some("fr".into());
            row.audio_tracks_json =
                r#"[{"track_idx":1,"codec":"aac","lang":"eng"},{"track_idx":2,"codec":"aac"}]"#
                    .into();
        }
        publish(&b, &[file]).await;
        let obs = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
        for policy in [Exact, Balanced, Flexible] {
            let (assessment, _) = check(&b, &obs, &r, policy, State::Waiting).await;
            assert_eq!(assessment.found, 0);
            assert!(assessment.summary.contains("audio or subtitles"));

            let profile = StoredProfile {
                profile: Profile {
                    source_matching: policy,
                    ..Profile::everyone()
                },
                playback: PlaybackPrefs::default(),
            }
            .with_playback(PlaybackPrefs {
                audio_lang: r
                    .preferred_audio_lang
                    .clone()
                    .unwrap_or_else(|| "original".into()),
                subtitle_lang: r
                    .preferred_subtitle_lang
                    .clone()
                    .unwrap_or_else(|| "device_default".into()),
                ..Default::default()
            });
            b.db.store_profile(&profile).await.unwrap();
            let resolved = b.resolve_streams(r.clone()).await.unwrap();
            assert!(resolved.auto_play.is_none());
            assert_eq!(
                resolved.candidates.len(),
                1,
                "manual choice remains available"
            );
            assert_eq!(
                resolved.candidates[0].veto,
                velvet_ranker::VETO_NO_TARGET_SUB_OR_AUDIO
            );
        }
    }
}

#[tokio::test]
async fn base32_probes_cannot_hide_the_screens_decoder_veto() {
    let (_dir, b) = brain().await;
    let mut r = request(0);
    let mut o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[0])).await;
    let base32 = "vpg66ajdivtytk6n54asgrlhrgv433yb";
    b.db.upsert_release_facts(&facts(base32, 0, 0))
        .await
        .unwrap();
    check(&b, &o, &r, Exact, State::Ready).await;
    for _ in 0..2 {
        b.db.record_release_outcome(&OutcomeReport {
            info_hash: base32.into(),
            file_idx: 0,
            device_model: "AFTDCT31".into(),
            kind: PlaybackOutcomeKind::DecoderError,
            ttff_ms: None,
            drops_per_min: None,
            error_code: None,
            at: Utc::now(),
        })
        .await
        .unwrap();
    }
    for policy in [Exact, Balanced, Flexible] {
        check(&b, &o, &r, policy, State::Waiting).await;
    }
    r.device_id = Some("cast".into());
    check(&b, &o, &r, Exact, State::Ready).await;
}

#[tokio::test]
async fn episode_outcomes_follow_the_served_file_across_btih_aliases() -> Result<()> {
    use crate::http::test_playback_outcome;
    let (_dir, b) = brain().await;
    assert!(
        b.hub
            .register_disconnected_device(DeviceProfile::fire_tv_aftdct31("fire"))
    );
    let r = request(2);
    let mut obs = observe(&b, &r, &[2], Mode::Copy).await?;
    add(&b, &mut obs, &r, HASH, &inventory(&[1, 2])).await;
    b.db.upsert_release_facts(&facts(HASH, 2, 2)).await?;
    let (key, _) =
        b.db.set_saved(&r.media_id, r.kind, &r.title, None, true)
            .await?;
    let watch = velvet_proto::radar::Request {
        media_id: r.media_id.clone(),
        kind: r.kind,
        title: r.title.clone(),
        mode: Mode::Copy,
        work_id: None,
        season: r.season,
        episode: r.episode,
    };
    assert!(b.db.monitor_title(&key, &watch).await?);
    let job = b.db.radar_due(0, 1).await?.remove(0);
    let assess = async |expected| -> Result<()> {
        let evaluation = evaluate(&b, &obs, &r, Exact).await?;
        assert_eq!(evaluation.active.state, expected);
        assert!(
            b.db.radar_publish_with_sources(
                &job,
                "fire",
                "en",
                &evaluation.active,
                Some(evaluation.policies.map(|p| p.confidence)),
                evaluation.sources,
            )
            .await?
        );
        Ok(())
    };
    let entries = || b.db.radar_entries("fire", "en");
    assess(State::Ready).await?;
    let alias = velvet_db::alternate_btih(HASH)
        .unwrap()
        .to_ascii_uppercase();
    let fail = async |hash: &str, file| {
        let pid = b.preflight.register_attempt(hash, file, " AFTDCT31 ");
        // The client's requested index can differ from what was served.
        let body = json!({"playback_id":pid,"result":"decoder_error","file_idx":1});
        test_playback_outcome(&b, body).await
    };
    for hash in [&alias[..], HASH] {
        assert_eq!(fail(hash, 1).await["recorded"], true);
    }
    assert!(
        entries().await?[0].newly_ready,
        "another file in the same pack"
    );

    // A play without a confirmed index can add a matching episode probe
    // after the original indexed assessment was already published.
    let episode = preflight::file_key(r.kind, None, r.season, r.episode);
    let ok = json!({"result":"ok","info_hash":HASH,"device_id":"fire",
        "media_id":r.media_id,"season":1,"episode":2,"watched_secs":100});
    // An index-free episode report alone doesn't identify the opened file.
    // Require the same length proof as a fresh assessment, even if the newer
    // probe is stored under the other spelling of the hash.
    let mut matching = facts(HASH, episode, 2);
    let mut unknown = matching.clone();
    unknown.size_bytes = None;
    let mut sibling = facts(&alias, episode, 1);
    sibling.probed_at = matching.probed_at + chrono::Duration::seconds(1);
    for probes in [&[][..], &[&unknown], &[&matching, &sibling]] {
        for probe in probes {
            b.db.upsert_release_facts(probe).await?;
        }
        assert_eq!(fail(HASH, episode).await["decoder_fails"], 1);
        assert_eq!(fail(&alias, episode).await["decoder_fails"], 2);
        assert!(entries().await?[0].newly_ready, "no proof for this file");
        assert_eq!(b.db.radar_samples("fire", "en").await?.len(), 1);
        assert_eq!(
            evaluate(&b, &obs, &r, Exact).await?.active.state,
            State::Ready
        );
        assert_eq!(
            test_playback_outcome(&b, ok.clone()).await["decoder_fails"],
            0
        );
        assert!(entries().await?[0].newly_ready);
    }

    // The canonical hex row wins ties on both the read and write paths.
    matching.probed_at = sibling.probed_at;
    b.db.upsert_release_facts(&matching).await?;
    assert_eq!(fail(HASH, episode).await["decoder_fails"], 1);
    assert_eq!(fail(&alias, episode).await["decoder_fails"], 2);
    assert_eq!(entries().await?[0].assessment.checked_at, 0);
    assert!(b.db.radar_samples("fire", "en").await?.is_empty());
    assess(State::Waiting).await?;
    assert_eq!(test_playback_outcome(&b, ok).await["decoder_fails"], 0);
    assert_eq!(entries().await?[0].assessment.checked_at, 0);
    assess(State::Ready).await?;
    assert!(entries().await?[0].newly_ready);
    Ok(())
}

#[tokio::test]
async fn verified_audio_subtitle_and_playback_vetoes_always_win_over_quality() {
    let (_dir, b) = brain().await;
    let mut r = request(0);
    r.original_language = Some("ja".into());
    r.audio_mode = Some("sub".into());
    r.preferred_subtitle_lang = Some("en".into());
    let mut o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[0])).await;
    let mut f = facts(HASH, 0, 0);
    f.audio_tracks_json = r#"[{"track_idx":1,"codec":"aac","lang":"jpn","channels":2},{"track_idx":2,"codec":"aac","lang":"eng","is_commentary":true}]"#.into();
    f.sub_tracks_json = r#"[{"track_idx":3,"codec":"srt","lang":"eng","is_forced":true}]"#.into();
    b.db.upsert_release_facts(&f).await.unwrap();
    check(&b, &o, &r, Flexible, State::Waiting).await;
    f.sub_tracks_json = r#"[{"track_idx":3,"codec":"srt","lang":"eng"}]"#.into();
    b.db.upsert_release_facts(&f).await.unwrap();
    check(&b, &o, &r, Exact, State::Ready).await;
    r.audio_mode = Some("dub".into());
    r.preferred_audio_lang = Some("en".into());
    check(&b, &o, &r, Flexible, State::Waiting).await;
    r.audio_mode = Some("dual".into());
    check(&b, &o, &r, Balanced, State::Ready).await;
    for mutate in [
        (|f: &mut ReleaseFactsRow| f.has_cues = 0) as fn(&mut ReleaseFactsRow),
        |f| f.has_ordered_chapters = true,
        |f| f.evidence |= preflight::EVIDENCE_STEREO_3D,
        |f| f.duration_ms = Some(60_000),
        |f| f.bit_depth = Some(10),
        |f| f.container = "avi".into(),
    ] {
        let mut bad = f.clone();
        mutate(&mut bad);
        b.db.upsert_release_facts(&bad).await.unwrap();
        check(&b, &o, &r, Flexible, State::Waiting).await;
    }
    b.db.upsert_release_facts(&f).await.unwrap();
    for _ in 0..2 {
        b.db.record_release_outcome(&OutcomeReport {
            info_hash: HASH.into(),
            file_idx: 0,
            device_model: "AFTDCT31".into(),
            kind: PlaybackOutcomeKind::DecoderError,
            ttff_ms: None,
            drops_per_min: None,
            error_code: None,
            at: Utc::now(),
        })
        .await
        .unwrap();
    }
    check(&b, &o, &r, Flexible, State::Waiting).await;
    r.device_id = Some("cast".into());
    check(&b, &o, &r, Exact, State::Ready).await;
}

const JAPANESE: &str = r#"[{"track_idx":1,"codec":"aac","lang":"jpn","channels":2}]"#;
const ITALIAN: &str = r#"[{"track_idx":1,"codec":"aac","lang":"ita","channels":2}]"#;

#[tokio::test]
async fn missing_dialogue_only_holds_back_a_viewer_with_full_subtitles_on() {
    let (_dir, b) = brain().await;
    let mut r = request(0);
    r.original_language = Some("ja".into());
    r.preferred_subtitle_lang = Some("en".into());
    let mut o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[0])).await;
    let mut f = facts(HASH, 0, 0);
    for (mode, expected) in [
        ("on", State::Waiting),
        ("forced_only", State::Ready),
        ("off", State::Ready),
        ("on", State::Waiting),
    ] {
        default_subtitles(&b, mode).await;
        for audio_mode in ["original", "sub", "dual"] {
            r.audio_mode = Some(audio_mode.into());
            r.preferred_audio_lang = None;
            f.audio_tracks_json = JAPANESE.into();
            b.db.upsert_release_facts(&f).await.unwrap();
            let (a, _) = check(&b, &o, &r, Exact, expected).await;
            if expected == State::Ready {
                assert_eq!(a.confidence, Confidence::Confirmed);
            } else {
                assert!(a.summary.contains("audio or subtitles"), "{a:?}");
            }

            // The soundtrack is still held to what the viewer would play.
            f.audio_tracks_json = ITALIAN.into();
            b.db.upsert_release_facts(&f).await.unwrap();
            check(&b, &o, &r, Flexible, State::Waiting).await;
        }
        // So is a saved audio language, whatever the original is.
        f.audio_tracks_json = JAPANESE.into();
        b.db.upsert_release_facts(&f).await.unwrap();
        for audio_mode in ["original", "dub"] {
            r.audio_mode = Some(audio_mode.into());
            r.preferred_audio_lang = Some("fr".into());
            check(&b, &o, &r, Flexible, State::Waiting).await;
        }
    }

    // Without a known original, an unreadable language proves nothing.
    default_subtitles(&b, "off").await;
    r.original_language = None;
    r.audio_mode = Some("original".into());
    r.preferred_audio_lang = None;
    f.audio_tracks_json = r#"[{"track_idx":1,"codec":"aac","channels":2}]"#.into();
    b.db.upsert_release_facts(&f).await.unwrap();
    check(&b, &o, &r, Flexible, State::Found).await;
    f.audio_tracks_json = ITALIAN.into();
    b.db.upsert_release_facts(&f).await.unwrap();
    check(&b, &o, &r, Flexible, State::Waiting).await;
}

#[tokio::test]
async fn an_untagged_subtitle_only_leaves_a_viewer_who_needs_dialogue_unsure() {
    let (_dir, b) = brain().await;
    let mut r = request(0);
    r.preferred_subtitle_lang = Some("fr".into());
    let mut o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[0])).await;
    let mut f = facts(HASH, 0, 0);
    f.sub_tracks_json =
        r#"[{"track_idx":2,"codec":"srt","lang":"eng"},{"track_idx":3,"codec":"srt"}]"#.into();
    b.db.upsert_release_facts(&f).await.unwrap();
    check(&b, &o, &r, Exact, State::Found).await;
    for mode in ["forced_only", "off"] {
        default_subtitles(&b, mode).await;
        let (a, _) = check(&b, &o, &r, Exact, State::Ready).await;
        assert_eq!(a.confidence, Confidence::Confirmed, "{mode}");
    }
    // The audio still has to be known, and the track list read in full.
    let untagged_audio = r#"[{"track_idx":1,"codec":"aac","lang":"eng","channels":2},{"track_idx":4,"codec":"aac","channels":2}]"#;
    for (audio, evidence) in [(untagged_audio, f.evidence), (&f.audio_tracks_json, 0)] {
        let mut f = f.clone();
        f.audio_tracks_json = audio.into();
        f.evidence = evidence;
        b.db.upsert_release_facts(&f).await.unwrap();
        check(&b, &o, &r, Exact, State::Found).await;
    }
}

#[tokio::test]
async fn a_sidecar_nobody_needs_does_not_stop_an_episode_vouching_for_its_edition() {
    let (_dir, b) = brain().await;
    let mut r = request(1);
    r.original_language = Some("ja".into());
    r.preferred_subtitle_lang = Some("en".into());
    let mut files = [disk(1), disk(2), disk(3)];
    for f in &mut files[..2] {
        f.facts.as_mut().unwrap().audio_tracks_json = JAPANESE.into();
        f.sidecars.push(LocalSidecar {
            rel_path: f.file.rel_path.replace(".mkv", ".en.srt"),
            format: "srt".into(),
            lang: Some("en".into()),
            forced: false,
            sdh: false,
            is_default: false,
            size_bytes: 99,
            mtime_ns: 2,
        });
    }
    files[2].facts = None;
    publish(&b, &files).await;
    let o = observe(&b, &r, &[1, 2, 3], Mode::Season).await.unwrap();
    // With dialogue wanted, each match rests on a sidecar E3 may not have.
    for (mode, expected) in [
        ("on", State::Found),
        ("forced_only", State::Ready),
        ("off", State::Ready),
    ] {
        default_subtitles(&b, mode).await;
        for policy in [Balanced, Flexible] {
            check(&b, &o, &r, policy, expected).await;
        }
        check(&b, &o, &r, Exact, State::Found).await;
    }
}

#[tokio::test]
async fn an_unprobed_copy_is_likely_once_no_dialogue_subtitle_is_left_to_verify() {
    let (_dir, b) = brain().await;
    // A saved subtitle language, then one a foreign original implies.
    for (original, saved) in [("en", Some("en")), ("ko", None)] {
        let mut r = request(0);
        r.original_language = Some(original.into());
        r.preferred_subtitle_lang = saved.map(str::to_owned);
        let mut o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
        o.set_digital_released(true);
        add(&b, &mut o, &r, HASH, &inventory(&[0])).await;
        for (mode, expected) in [
            ("on", State::Found),
            ("forced_only", State::Ready),
            ("off", State::Ready),
        ] {
            default_subtitles(&b, mode).await;
            let (a, _) = check(&b, &o, &r, Balanced, expected).await;
            assert_ne!(a.confidence, Confidence::Confirmed);
        }
        // An audio language that isn't the original still has to be read.
        r.preferred_audio_lang = Some("fr".into());
        check(&b, &o, &r, Balanced, State::Found).await;
    }
}

#[tokio::test]
async fn an_anime_raw_is_a_match_once_full_subtitles_are_off() {
    let (_dir, b) = brain().await;
    let mut r = request(1);
    r.kind = MediaKind::Anime;
    r.media_id = "anime:4321".into();
    r.original_language = Some("ja".into());
    r.audio_mode = Some("sub".into());
    r.preferred_subtitle_lang = Some("en".into());
    let mut inv = inventory(&[1]);
    inv.files[0].file_path = "Story.S01E01.1080p.RAW.WEB-DL.H264.mkv".into();
    let mut o = observe(&b, &r, &[1], Mode::Copy).await.unwrap();
    add(&b, &mut o, &r, HASH, &inv).await;
    assert_eq!(o.file_count(), 1);
    // By name alone a raw is only ruled out while dialogue is wanted.
    let (a, _) = check(&b, &o, &r, Balanced, State::Waiting).await;
    assert!(a.summary.contains("audio or subtitles"), "{a:?}");
    default_subtitles(&b, "off").await;
    let (a, _) = check(&b, &o, &r, Balanced, State::Found).await;
    assert!(a.summary.contains("Play once to confirm"), "{a:?}");

    let mut f = facts(HASH, 1, 1);
    f.audio_tracks_json = JAPANESE.into();
    b.db.upsert_release_facts(&f).await.unwrap();
    for (mode, expected) in [
        ("off", State::Ready),
        ("forced_only", State::Ready),
        ("on", State::Waiting),
    ] {
        default_subtitles(&b, mode).await;
        check(&b, &o, &r, Exact, expected).await;
    }
    default_subtitles(&b, "off").await;
    r.audio_mode = Some("dub".into());
    check(&b, &o, &r, Flexible, State::Waiting).await;
    r.audio_mode = Some("sub".into());
    f.audio_tracks_json = ITALIAN.into();
    b.db.upsert_release_facts(&f).await.unwrap();
    check(&b, &o, &r, Flexible, State::Waiting).await;
}

#[tokio::test]
async fn partial_video_or_track_evidence_is_distinct_from_a_confirmed_match() {
    let (_dir, b) = brain().await;
    let r = request(0);
    let mut o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[0])).await;
    // Unprobed clean digital Copy-mode release: Exact holds at Found, while
    // Balanced/Flexible can graduate via guarded metadata Likely once released.
    check(&b, &o, &r, Exact, State::Found).await;
    let (a, _) = check(&b, &o, &r, Flexible, State::Ready).await;
    assert_eq!(a.confidence, Confidence::Likely);
    // Before digital release, even Flexible holds at Found without facts.
    o.set_digital_released(false);
    check(&b, &o, &r, Flexible, State::Found).await;
    o.set_digital_released(true);
    let mut f = facts(HASH, 0, 0);
    f.evidence = 0;
    b.db.upsert_release_facts(&f).await.unwrap();
    check(&b, &o, &r, Exact, State::Found).await;
    let (a, _) = check(&b, &o, &r, Balanced, State::Ready).await;
    assert_eq!(a.confidence, Confidence::Likely);
    f.evidence = preflight::EVIDENCE_TRACKS_COMPLETE;
    f.vcodec = None;
    b.db.upsert_release_facts(&f).await.unwrap();
    check(&b, &o, &r, Balanced, State::Found).await;
    let (a, _) = check(&b, &o, &r, Flexible, State::Ready).await;
    assert_eq!(a.confidence, Confidence::Likely);
    f.audio_tracks_json = "[1]".into();
    b.db.upsert_release_facts(&f).await.unwrap();
    check(&b, &o, &r, Flexible, State::Found).await;
}

#[tokio::test]
async fn cache_only_hit_release_detected_and_reminder_floor_produce_actionable_found_milestones() {
    let (_dir, b) = brain().await;
    let r = request(0);

    // 1. Premiumize cache-only hit (no inspect): actionable Source found after digital release.
    let mut obs = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    obs.cache_only_hits.push(CacheOnlyHit {
        provider: "premiumize".into(),
        hash: HASH.into(),
        label: "Story.2024.1080p.WEB-DL.H264.mkv".into(),
        filename: None,
        episode_identified: true,
    });
    obs.unknown = true;
    obs.set_digital_released(false);
    let pre = evaluate(&b, &obs, &r, Balanced).await.unwrap();
    assert_eq!(pre.active.state, State::Found);
    assert!(!pre.sources.actionable_found);
    assert!(pre.active.summary.contains("Waiting for digital release"));

    obs.set_digital_released(true);
    let post = evaluate(&b, &obs, &r, Balanced).await.unwrap();
    assert_eq!(post.active.state, State::Found);
    assert!(post.sources.actionable_found);
    assert!(post.active.summary.contains("Premiumize"));
    assert_eq!(post.sources.active, vec![source_tag("premiumize", HASH)]);

    // 2. Real-Debrid release detected (unknown cache, no deferred hourly loop).
    let mut rd_obs = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    rd_obs.release_detected = true;
    rd_obs.can_verify_sources = false;
    rd_obs.set_digital_released(true);
    let rd = evaluate(&b, &rd_obs, &r, Balanced).await.unwrap();
    assert_eq!(rd.active.state, State::Found);
    assert!(rd.sources.actionable_found);
    assert!(rd.active.summary.contains("Release detected"));

    // 3. Addon-only / Usenet household reminder floor when no verifiable source is configured.
    let mut remind_obs = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    remind_obs.can_verify_sources = false;
    remind_obs.deferred = false;
    remind_obs.set_digital_released(true);
    let remind = evaluate(&b, &remind_obs, &r, Balanced).await.unwrap();
    assert_eq!(remind.active.state, State::Found);
    assert!(remind.sources.actionable_found);
    assert!(remind.active.summary.contains("Out now"));

    // 4. Guarded metadata Likely rejects explicit subtitle requirements and low-bitrate fakes.
    let mut req_sub = request(0);
    req_sub.preferred_subtitle_lang = Some("en".into());
    let mut sub_obs = observe(&b, &req_sub, &[0], Mode::Copy).await.unwrap();
    add(&b, &mut sub_obs, &req_sub, HASH, &inventory(&[0])).await;
    let sub_eval = evaluate(&b, &sub_obs, &req_sub, Balanced).await.unwrap();
    assert_eq!(sub_eval.active.state, State::Found);
    assert!(sub_eval.sources.actionable_found);
}

#[tokio::test]
async fn balanced_hint_keeps_the_measured_tier_when_indexed_filename_disagrees() {
    let (_dir, b) = brain().await;
    let r = request(2);
    let key = preflight::file_key(r.kind, None, Some(1), Some(2));
    let mut measured = facts(HASH, key, 2);
    measured.height = Some(2160);
    measured.width = Some(3840);
    b.db.upsert_release_facts(&measured).await.unwrap();
    let mut obs = observe(&b, &r, &[2], Mode::Copy).await.unwrap();
    add(&b, &mut obs, &r, HASH, &inventory(&[1, 2])).await;
    let (_, hints) = check(&b, &obs, &r, Balanced, State::Ready).await;
    assert_eq!(hints[0].quality.unwrap().height, 2160);
    assert!(hints[0].path.contains("1080p"));
}

#[tokio::test]
async fn synthetic_keys_require_a_unique_matching_length_and_a_complete_inventory() {
    let (_dir, b) = brain().await;
    let r = request(2);
    let key = preflight::file_key(r.kind, None, Some(1), Some(2));
    b.db.upsert_release_facts(&facts(HASH, key, 2))
        .await
        .unwrap();
    let mut base = inventory(&[1, 2]);
    for f in &mut base.files {
        f.file_idx = None;
    }
    let mut cases = Vec::new();
    cases.push((base.clone(), State::Ready, false));
    let mut repeated = base.clone();
    repeated.files[0].byte_length = size(2);
    cases.push((repeated, State::Found, false));
    let mut wrong = base.clone();
    wrong.files[1].file_path = "Story.S02E02.mkv".into();
    cases.push((wrong, State::Waiting, false));
    let mut duplicate = base.clone();
    duplicate.files[0].file_path = "Story.S01E02.other.mkv".into();
    cases.push((duplicate, State::Found, false));
    let mut combined = base.clone();
    combined.files[0].file_path = "Story.S01E01-E02.mkv".into();
    cases.push((combined, State::Found, false));
    let mut partial = base.clone();
    partial.complete = false;
    cases.push((partial, State::Found, true));
    let mut unknown = base.clone();
    unknown.cache = CacheAnswer::Unknown;
    cases.push((unknown, State::Found, true));
    let mut pending = base.clone();
    pending.cache = CacheAnswer::Pending;
    cases.push((pending, State::Waiting, true));
    let mut unavailable = base;
    unavailable.cache = CacheAnswer::Unavailable;
    cases.push((unavailable, State::Waiting, false));
    for (inv, expected, deferred) in cases {
        let mut o = observe(&b, &r, &[2], Mode::Copy).await.unwrap();
        add(&b, &mut o, &r, HASH, &inv).await;
        assert_eq!(o.deferred(), deferred);
        let losses = o.take_losses();
        assert_eq!(
            losses.contains(&("torbox".into(), HASH.into())),
            inv.cache == CacheAnswer::Unavailable
        );
        assert!(o.take_losses().is_empty());
        assert_eq!(o.reusable(&b, &r, &[2], Mode::Copy), !deferred);
        check(&b, &o, &r, Exact, expected).await;
    }
}

#[tokio::test]
async fn movies_reject_another_year_or_episode_collections_samples_and_camera_copies() {
    let (_dir, b) = brain().await;
    let r = request(0);
    b.db.upsert_release_facts(&facts(HASH, 0, 0)).await.unwrap();
    for wrong in [
        "Different.2024.1080p.mkv",
        "Story.1999.1080p.mkv",
        "Story.2024/Story.1994.1080p.mkv",
        "Story.S01E02.mkv",
        "Story.2024.1080p.HDCAM.mkv",
        "Story.2024.1080p.TS.x264.mkv",
        "Samples/Story.2024.1080p.mkv",
        "../Story.2024.1080p.mkv",
    ] {
        let mut inv = inventory(&[0]);
        inv.files[0].file_path = wrong.into();
        let mut o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
        add(&b, &mut o, &r, HASH, &inv).await;
        check(&b, &o, &r, Flexible, State::Waiting).await;
    }
    let mut o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[0, 1])).await;
    check(&b, &o, &r, Flexible, State::Waiting).await;
}

#[tokio::test]
async fn native_cour_is_not_the_first_episodes_of_its_parent_show() {
    let (_dir, b) = brain().await;
    let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
    cour.episode_count = Some(3);
    cour.status = Some(WorkStatus::Finished);
    let work = b.db.create_work(&cour).await.unwrap();
    let mut alias = EntityAlias::new("tmdb", "tv", "4321", work);
    alias.span = Some(AliasSpan {
        season: Some(1),
        ep_start: Some(13),
        ep_end: Some(15),
        work_ep_start: Some(1),
    });
    b.db.upsert_alias(&alias).await.unwrap();
    b.db.upsert_alias(&EntityAlias::new("anilist", "anime", "70001", work))
        .await
        .unwrap();
    let mut r = request(2);
    r.media_id = "al:70001".into();
    r.kind = MediaKind::Anime;
    r.work_id = Some(work);
    r.unit = Some(2);
    let t = Target::load(&b, &r).await.unwrap();
    assert_eq!(coordinates(&t, 2), Some((1, 14)));
    assert!(observe(&b, &r, &[1, 2], Mode::Season).await.is_err());
    let mut o = observe(&b, &r, &[1, 2, 3], Mode::Season).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[1, 2, 3])).await;
    assert!(o.files.is_empty());
    add(&b, &mut o, &r, HASH, &inventory(&[13, 14, 15])).await;
    assert_eq!(o.files.len(), 3);
    for n in 13..=15 {
        b.db.upsert_release_facts(&facts(HASH, i64::from(n), n))
            .await
            .unwrap();
    }
    let (_, hints) = check(&b, &o, &r, Exact, State::Ready).await;
    assert!(hints[1].matches(&torrent(14, HASH)));
    assert!(!hints[1].matches(&torrent(2, HASH)));
    for (name, matches) in [
        ("Story.1x13.1x15.mkv", false),
        ("Story.E13.E15.mkv", false),
        ("Story.1x13-15.mkv", false),
        ("Story.1x14.mkv", true),
        ("Story - 02.mkv", true),
        ("Chapter.mkv", true),
    ] {
        let mut file = disk(14);
        file.file.rel_path = name.into();
        publish(&b, &[file]).await;
        let observed = observe_local(&b, &r, &[2], Mode::Copy).await.unwrap();
        assert_eq!(observed.file_count(), usize::from(matches), "{name}");
        assert_eq!(
            b.local_candidates(&r).await.unwrap().len(),
            usize::from(matches),
            "{name}"
        );
    }
    r.unit = Some(1);
    assert!(observe(&b, &r, &[2], Mode::Copy).await.is_err());
}

mod plugin_components {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/plugin_components.rs"
    ));
}

#[tokio::test]
async fn setup_supplier_changes_retire_observations_but_failed_and_identical_reloads_do_not() {
    use crate::plugin_install::{InstallPolicy, reload_live, remove_plugin_live};
    let Some(fixture) = plugin_components::component("dist-test", "scraper-v1-fixture") else {
        return;
    };
    let (_dir, b) = brain().await;
    let r = request(0);
    let before = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    std::fs::create_dir_all(&b.config.plugins_dir).unwrap();
    let filename = "scraper-v1-fixture.component.wasm";
    let path = b.config.plugins_dir.join(filename);
    let mut bytes = std::fs::read(fixture).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let names = [filename.to_string()].into();
    reload_live(&b, Some(&names)).await.unwrap();
    assert!(!before.reusable(&b, &r, &[0], Mode::Copy));
    assert!(plan(&b, &before, &r, Exact).await.is_err());

    let installed = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    reload_live(&b, None).await.unwrap();
    let missing = ["missing.component.wasm".to_string()].into();
    assert!(reload_live(&b, Some(&missing)).await.is_err());
    assert!(installed.reusable(&b, &r, &[0], Mode::Copy));

    // A valid custom section changes the component without changing its
    // advertised plugin ID, version or filename.
    bytes.extend_from_slice(b"\0\x02\x01x");
    std::fs::write(&path, bytes).unwrap();
    reload_live(&b, None).await.unwrap();
    assert!(!installed.reusable(&b, &r, &[0], Mode::Copy));
    let replaced = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    remove_plugin_live(&b, "scraper-v1-fixture", InstallPolicy::HttpSetup)
        .await
        .unwrap();
    assert!(!replaced.reusable(&b, &r, &[0], Mode::Copy));
    assert!(plan(&b, &replaced, &r, Exact).await.is_err());
    assert!(!before.reusable(&b, &r, &[0], Mode::Copy));
}

#[tokio::test]
async fn removing_a_configured_supplier_invalidates_its_previously_playable_pack() {
    use crate::plugin_install::{InstallPolicy, reload_live, remove_plugin_live};
    let Some(fixture) = plugin_components::component("dist-test", "debrid-v2-fixture") else {
        return;
    };
    let (_dir, b) = brain().await;
    b.plugins.update_secrets(SecretConfig {
        extra_slots: [("torbox".into(), "test-only".into())].into(),
        ..Default::default()
    });
    std::fs::create_dir_all(&b.config.plugins_dir).unwrap();
    std::fs::copy(fixture, b.config.plugins_dir.join("torbox.component.wasm")).unwrap();
    reload_live(&b, None).await.unwrap();
    assert_eq!(b.plugins.debrid_provider_ids(), ["torbox"]);
    let r = request(1);
    let mut o = observe(&b, &r, &[1], Mode::Copy).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[1])).await;
    b.db.upsert_release_facts(&facts(HASH, 1, 1)).await.unwrap();
    check(&b, &o, &r, Exact, State::Ready).await;

    remove_plugin_live(&b, "torbox", InstallPolicy::HttpSetup)
        .await
        .unwrap();
    assert!(b.plugins.debrid_provider_ids().is_empty());
    assert!(!o.reusable(&b, &r, &[1], Mode::Copy));
    assert!(plan(&b, &o, &r, Exact).await.is_err());
}

#[derive(Default)]
struct RecordReads(Mutex<Vec<&'static str>>, std::sync::atomic::AtomicBool);

impl HttpTransport for RecordReads {
    fn send(
        &self,
        req: OutboundRequest,
    ) -> BoxFuture<'static, std::result::Result<OutboundResponse, String>> {
        let path = req.url.path();
        let mut calls = self.0.lock().unwrap();
        assert_eq!(req.method, "GET");
        assert!(req.body.is_none());
        let body = if path.ends_with("/stream/movie/tt1004321.json") {
            calls.push("movie");
            json!({"streams":[]})
        } else if path.ends_with("/stream/series/tt1004321:1:2.json") {
            calls.push("anchor");
            assert!(
                req.headers
                    .iter()
                    .all(|(k, _)| k.eq_ignore_ascii_case("accept"))
            );
            json!({"streams":[{"name":"Torrentio\n1080p","title":"Story.S01.1080p.WEB-DL.H264.AAC-GRP\n👤 50 💾 5.0 GB",
                  "infoHash": HASH }]})
        } else if path.ends_with("/checkcached") {
            let list = req.url.query_pairs().any(|(k, _)| k == "list_files");
            assert!(req.url.query_pairs().any(|(k, v)| k == "hash" && v == HASH));
            calls.push(if list { "inspect" } else { "cache" });
            let files: Vec<_> = (1..=12)
                .map(|n| json!({"name":name(n), "size": size(n)}))
                .collect();
            if self.1.load(std::sync::atomic::Ordering::Relaxed) {
                assert!(!list, "definitive misses must not trigger inspection");
                json!({"success":true, "data":{}})
            } else {
                json!({"success":true,"data":{(HASH):{"files":files,"complete":true}}})
            }
        } else {
            calls.push("unexpected");
            panic!("no account, link, mutation or unrelated search is allowed");
        };
        Box::pin(async move {
            Ok(OutboundResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(&body).unwrap(),
            })
        })
    }
}

async fn approved_sources() -> Option<(tempfile::TempDir, Arc<BrainState>, Arc<RecordReads>)> {
    let scraper = plugin_components::component("pack", "torrentio")?;
    let debrid = plugin_components::component("dist-test", "debrid-v2-fixture")?;
    let (dir, cfg) = library_fixture();
    std::fs::create_dir(&cfg.plugins_dir).unwrap();
    std::fs::copy(scraper, cfg.plugins_dir.join("torrentio.component.wasm")).unwrap();
    std::fs::copy(
        debrid,
        cfg.plugins_dir.join("debrid-v2-fixture.component.wasm"),
    )
    .unwrap();
    let recorder = Arc::new(RecordReads::default());
    let b = Arc::new(
        BrainState::new_with_plugin_transport(
            cfg,
            SecretConfig {
                extra_slots: [("torbox".into(), "test-only".into())].into(),
                ..Default::default()
            },
            recorder.clone(),
        )
        .await
        .unwrap(),
    );
    b.db.register_device(&DeviceProfile::fire_tv_aftdct31("fire"))
        .await
        .unwrap();
    Some((dir, b, recorder))
}

#[tokio::test]
async fn a_tmdb_movie_without_imdb_defers_discovery_but_keeps_a_local_copy() {
    let Some((_dir, b, recorder)) = approved_sources().await else {
        return;
    };
    let mut movie = request(0);
    movie.ids.imdb = None;
    let skipped = observe(&b, &movie, &[0], Mode::Copy).await.unwrap();
    assert!(skipped.deferred());
    assert!(!skipped.reusable(&b, &movie, &[0], Mode::Copy));
    check(&b, &skipped, &movie, Exact, State::Waiting).await;
    assert!(recorder.0.lock().unwrap().is_empty());

    let identified = request(0);
    let empty = observe(&b, &identified, &[0], Mode::Copy).await.unwrap();
    assert!(!empty.deferred(), "a successful empty lookup is a miss");
    check(&b, &empty, &identified, Exact, State::Waiting).await;

    publish(&b, &[disk(0)]).await;
    let local = observe(&b, &movie, &[0], Mode::Copy).await.unwrap();
    assert!(local.deferred());
    check(&b, &local, &movie, Exact, State::Ready).await;

    b.plugins.update_secrets(SecretConfig::default());
    let unconfigured = observe(&b, &movie, &[0], Mode::Copy).await.unwrap();
    assert!(!unconfigured.deferred());
    assert_eq!(*recorder.0.lock().unwrap(), ["movie"]);
}

#[tokio::test]
async fn approved_wasm_only_reads_the_anchor_cache_and_inventory_once_for_twelve_episodes() {
    let Some((_dir, b, recorder)) = approved_sources().await else {
        return;
    };
    let r = request(2);
    let units: Vec<_> = (1..=12).collect();
    for &n in &units {
        let key = preflight::file_key(r.kind, None, Some(1), Some(n));
        b.db.upsert_release_facts(&facts(HASH, key, n))
            .await
            .unwrap();
    }
    let local = observe_local(&b, &r, &units, Mode::Season).await.unwrap();
    assert!(!local.reusable(&b, &r, &units, Mode::Season));
    assert!(recorder.0.lock().unwrap().is_empty());
    let o = observe(&b, &r, &units, Mode::Season).await.unwrap();
    assert!(!o.deferred());
    assert!(o.uses_source("torbox", HASH));
    assert_eq!(*recorder.0.lock().unwrap(), ["anchor", "cache", "inspect"]);
    for policy in [Exact, Balanced, Flexible] {
        let (a, _) = check(&b, &o, &r, policy, State::Ready).await;
        assert_eq!((a.found, a.total), (12, 12));
    }
    assert!(
        b.db.fresh_debrid_cache_states(&[HASH.into()], Utc::now())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(*recorder.0.lock().unwrap(), ["anchor", "cache", "inspect"]);
    assert_eq!(
        b.preflight.budget.available(),
        b.preflight.budget.config().permits
    );
    recorder.1.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut missing = observe(&b, &r, &units, Mode::Season).await.unwrap();
    assert!(!missing.deferred());
    assert_eq!(
        missing.take_losses().into_iter().collect::<Vec<_>>(),
        [("torbox".to_owned(), HASH.to_owned())]
    );
    assert!(missing.take_losses().is_empty(), "misses are consumed once");
    // Background work may not consume a reserved slot or a provider in cooldown.
    b.preflight
        .budget
        .penalize("torbox", std::time::Duration::from_secs(120));
    let waiting = observe(&b, &r, &units, Mode::Season).await.unwrap();
    assert!(waiting.deferred());
    assert!(!waiting.reusable(&b, &r, &units, Mode::Season));
    check(&b, &waiting, &r, Flexible, State::Found).await;
    assert_eq!(
        *recorder.0.lock().unwrap(),
        ["anchor", "cache", "inspect", "anchor", "cache", "anchor"]
    );
    b.plugins.update_secrets(SecretConfig::default());
    assert!(plan(&b, &o, &r, Exact).await.is_err());
}

#[tokio::test]
async fn a_quarantined_file_cannot_be_reinstated_by_new_sibling_evidence() {
    use velvet_db::pins::PinFileReport;
    use velvet_proto::{
        WatchCut,
        pins::{FileDefect, PinFile, PinFileState, PinSpec},
    };
    let (_dir, b) = brain().await;
    let work =
        b.db.create_work(&WorkRecord::new(
            EntityKind::Series,
            WorkDomain::Tv,
            "Story",
        ))
        .await
        .unwrap();
    b.db.upsert_alias(&EntityAlias::new("tmdb", "tv", "4321", work))
        .await
        .unwrap();
    let r = request(1);
    let mut o = observe(&b, &r, &[1, 2, 3], Mode::Season).await.unwrap();
    let inv = inventory(&[1, 2, 3]);
    add(&b, &mut o, &r, HASH, &inv).await;
    let pin_files = inv
        .files
        .iter()
        .map(|f| PinFile {
            file_idx: f.file_idx.unwrap(),
            path_only: false,
            file_path: f.file_path.clone(),
            byte_length: f.byte_length,
            provider_file_id: f.provider_file_id.clone(),
            span: Some(pins::episode_span(&f.file_path).unwrap().0),
            confidence: 1.,
            state: PinFileState::Verified,
        })
        .collect();
    let pin =
        b.db.install_print_pin(
            work,
            None,
            PinSpec {
                cut: WatchCut::Default,
                scope: Default::default(),
                info_hash: HASH.into(),
                provider_id: "torbox".into(),
                release_group: None,
                curation_tier: Default::default(),
                numbering_scheme: Default::default(),
            },
            pin_files,
        )
        .await
        .unwrap()
        .pin;
    for n in 1..=3 {
        b.db.upsert_release_facts(&facts(HASH, i64::from(n), n))
            .await
            .unwrap();
    }
    check(&b, &o, &r, Exact, State::Ready).await;
    b.db.quarantine_print_file(
        work,
        PinFileReport::Active {
            cut: WatchCut::Default,
            expected: pin.revision,
            file_idx: 2,
        },
        FileDefect::CorruptContainer,
    )
    .await
    .unwrap();
    for policy in [Exact, Balanced, Flexible] {
        let (a, _) = check(&b, &o, &r, policy, State::Found).await;
        assert_eq!(a.found, 2);
    }
}

#[tokio::test]
async fn adapter_candidates_use_the_variant_revision_not_the_item_or_a_display_name() {
    use velvet_db::adapters::{
        AdapterItem, AdapterItemUpdate, AdapterScope, AdapterVariant, AdapterVariantUpdate,
    };
    let (_dir, b) = brain().await;
    let adapter = "living-room";
    let cfg = velvet_plugins::AdapterSecret {
        kind: velvet_proto::AdapterKind::Jellyfin,
        url: "https://fixture.invalid".into(),
        enabled: true,
        ..Default::default()
    };
    b.adapters.replace_configs(&[(adapter.into(), cfg)].into());
    let item = b.adapters.mint_item_uid(adapter, "item");
    let variant = b.adapters.mint_variant_uid(adapter, "video", "movie-file");
    let hash = adapters::variant_facts_hash(&variant, "revision-1");
    let scope = AdapterScope {
        library_entries: vec![],
        adapter_id: adapter.into(),
        kind: "jellyfin".into(),
        server_id: None,
        server_name: None,
        server_version: None,
        status: "ok".into(),
        last_sync_at: Some(Utc::now().to_rfc3339()),
        sync_ms: None,
        item_count: 1,
        matched_count: 1,
        unmatched_count: 0,
        libraries: vec![],
        last_error: None,
        scope_key: b.adapters.expected_scope_keys()[adapter].clone(),
    };
    let update = AdapterItemUpdate {
        item: AdapterItem {
            videos: Vec::new(),
            certification: None,
            library_keys: vec![],
            item_uid: item.clone(),
            adapter_id: adapter.into(),
            upstream_id: "item".into(),
            parent_upstream_id: None,
            media_kind: "movie".into(),
            title: "Story".into(),
            norm_title: "story".into(),
            year: Some(2024),
            overview: String::new(),
            genres: vec![],
            runtime_mins: None,
            tmdb_id: Some(4321),
            imdb_id: None,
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
        units: vec![],
        variants: vec![AdapterVariantUpdate {
            variant: AdapterVariant {
                variant_uid: variant.clone(),
                item_uid: item.clone(),
                adapter_id: adapter.into(),
                locator_kind: "video".into(),
                locator_value: "movie-file".into(),
                filename: name(0),
                container: Some("mkv".into()),
                size_bytes: size(0) as i64,
                duration_ms: Some(1_500_000),
                bitrate_bps: None,
                revision: "revision-1".into(),
                facts_hash: hash.clone(),
                missing_since: None,
            },
            sidecars: vec![],
            facts: Some(facts(&hash, 0, 0)),
        }],
    };
    b.db.publish_adapter_sync(
        &scope,
        &[update],
        &HashSet::from([item]),
        &HashSet::from([variant.clone()]),
        true,
    )
    .await
    .unwrap();
    let r = request(0);
    let o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    let (_, hints) = check(&b, &o, &r, Exact, State::Ready).await;
    let mut c = b.adapter_candidates(&r).await.unwrap().pop().unwrap();
    c.score = 1;
    assert!(hints[0].matches(&c));
    c.info_hash = Some(adapters::variant_facts_hash(&variant, "revision-2"));
    assert!(!hints[0].matches(&c));
    b.adapters.replace_configs(&Default::default());
    let gone = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    check(&b, &gone, &r, Flexible, State::Waiting).await;
}

#[tokio::test]
async fn future_and_conflicting_episode_coordinates_never_start_discovery() {
    let (_dir, b) = brain().await;
    let r = request(2);
    b.db.kv_set(
        "tmdb:tv:4321",
        &json!({"seasons":[{"season_number":1,"episode_count":3}]}).to_string(),
    )
    .await
    .unwrap();
    b.db.kv_set(
        "tmdb:tv:4321:s:1",
        &json!({"episodes":[
            {"episode_number":1, "air_date":"2020-01-01"},
            {"episode_number":2, "air_date":"2099-01-01"}
        ]})
        .to_string(),
    )
    .await
    .unwrap();
    assert!(observe(&b, &r, &[1, 2, 3], Mode::Season).await.is_err());
    assert!(observe(&b, &r, &[2], Mode::Copy).await.is_err());
    assert!(observe(&b, &request(1), &[1], Mode::Copy).await.is_ok());
    let mut wrong = request(1);
    wrong.ids.tmdb = Some(222);
    assert!(observe(&b, &wrong, &[1], Mode::Copy).await.is_err());
    let mut wrong = request(0);
    wrong.media_id = "series:4321".into();
    assert!(observe(&b, &wrong, &[0], Mode::Copy).await.is_err());
    assert!(observe(&b, &request(0), &[0], Mode::Season).await.is_err());
}

#[tokio::test]
async fn a_partial_track_scan_cannot_hide_a_disputed_measured_codec() {
    let (_dir, b) = brain().await;
    let r = request(1);
    let mut o = observe(&b, &r, &[1], Mode::Copy).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[1])).await;
    b.db.upsert_release_facts(&facts(HASH, 1, 1)).await.unwrap();
    let key = preflight::file_key(r.kind, None, Some(1), Some(1));
    let mut partial = facts(HASH, key, 1);
    partial.evidence = 0;
    partial.vcodec = Some("hevc".into());
    b.db.upsert_release_facts(&partial).await.unwrap();
    let (_, hints, comparison) = compare(&b, &o, &r, Flexible).await.unwrap();
    assert!(hints.is_empty());
    assert!(comparison.iter().all(|a| a.state == State::Waiting));
    partial.vcodec = Some("avc".into());
    b.db.upsert_release_facts(&partial).await.unwrap();
    let (_, hints, comparison) = compare(&b, &o, &r, Exact).await.unwrap();
    assert_eq!(hints.len(), 1);
    assert!(
        comparison
            .iter()
            .all(|a| a.confidence == Confidence::Confirmed)
    );
}

/// Record one playback outcome for the Fire TV and count the published
/// screen decisions it withdrew.
async fn outcome(b: &BrainState, hash: &str, index: i64, kind: PlaybackOutcomeKind) -> usize {
    let report = OutcomeReport {
        info_hash: hash.into(),
        file_idx: index,
        device_model: "AFTDCT31".into(),
        kind,
        ttff_ms: None,
        drops_per_min: None,
        error_code: None,
        at: Utc::now(),
    };
    let (_, withdrawn) =
        b.db.record_release_outcome_with_radar(&report)
            .await
            .unwrap();
    withdrawn.map_or(0, |w| w.len())
}

#[tokio::test]
async fn rejected_packs_cannot_withdraw_another_packs_partial_coverage() -> Result<()> {
    use PlaybackOutcomeKind::{DecoderError, Ok as Played};
    let (_dir, b) = brain().await;
    let mut r = request(1);
    r.preferred_audio_lang = Some("en".into());
    let mut o = observe(&b, &r, &[1, 2], Mode::Season).await?;
    add(&b, &mut o, &r, HASH, &inventory(&[1])).await;
    add(&b, &mut o, &r, OTHER, &inventory(&[2])).await;
    b.db.upsert_release_facts(&facts(HASH, 1, 1)).await?;
    let mut other = facts(OTHER, 2, 2);
    other.audio_tracks_json = r#"[{"track_idx":1,"codec":"aac","lang":"ita","channels":2}]"#.into();
    b.db.upsert_release_facts(&other).await?;

    let (key, _) =
        b.db.set_saved(&r.media_id, r.kind, &r.title, None, true)
            .await?;
    let watch = velvet_proto::radar::Request {
        media_id: r.media_id.clone(),
        kind: r.kind,
        title: r.title.clone(),
        mode: Mode::Season,
        work_id: None,
        season: r.season,
        episode: None,
    };
    assert!(b.db.monitor_title(&key, &watch).await?);
    let job = b.db.radar_due(0, 1).await?.remove(0);
    let published = async || -> Result<i64> {
        Ok(b.db.radar_entries("fire", "en").await?[0]
            .assessment
            .checked_at)
    };
    let publish = async |decision: Evaluation| -> Result<()> {
        assert!(
            b.db.radar_publish_with_sources(
                &job,
                "fire",
                "en",
                &decision.active,
                Some(decision.policies.map(|p| p.confidence)),
                decision.sources,
            )
            .await?
        );
        assert_eq!(published().await?, o.checked_at);
        Ok(())
    };
    let tag = |hash, index| velvet_db::radar::decoder_tag("AFTDCT31", hash, index, 0);

    let decision = evaluate(&b, &o, &r, Exact).await?;
    assert_eq!(decision.active.found, 1);
    assert!(decision.hints.is_empty());
    assert_eq!(decision.sources.active, [source_tag("torbox", HASH)]);
    assert!(decision.sources.comparison.is_empty());
    assert!(decision.sources.decoder.contains(&tag(HASH, 1)));
    assert!(!decision.sources.decoder.contains(&tag(OTHER, 2)));
    let counted = decision.sources.decoder.clone();
    publish(decision).await?;

    // The Italian edition is already out for its language. A decoder veto
    // on it changes nothing, so the other pack's coverage stays published.
    for _ in 0..2 {
        assert_eq!(outcome(&b, OTHER, 2, DecoderError).await, 0);
    }
    assert_eq!(published().await?, o.checked_at);
    let decision = evaluate(&b, &o, &r, Exact).await?;
    assert_eq!(decision.active.found, 1);
    assert_eq!(decision.sources.decoder, counted);

    // Corrected tracks leave only the decoder streak in the way, so its
    // recovery is now a real dependency of the incomplete result.
    b.db.upsert_release_facts(&facts(OTHER, 2, 2)).await?;
    let decision = evaluate(&b, &o, &r, Exact).await?;
    assert_eq!(decision.active.found, 1);
    assert!(decision.sources.decoder.contains(&tag(OTHER, 2)));
    publish(decision).await?;
    assert_eq!(outcome(&b, OTHER, 2, Played).await, 1);
    assert_eq!(published().await?, 0);

    let decision = evaluate(&b, &o, &r, Exact).await?;
    assert_eq!(decision.active.found, 2);
    assert_eq!(decision.active.state, State::Found);
    assert_eq!(decision.policies[1].confidence, Confidence::Confirmed);
    assert_eq!(decision.sources.active.len(), 2);
    assert!(
        decision
            .sources
            .active
            .contains(&source_tag("torbox", OTHER))
    );
    publish(decision).await?;
    // The pack which actually supplies an episode still withdraws it.
    assert_eq!(outcome(&b, HASH, 1, DecoderError).await, 0);
    assert_eq!(outcome(&b, HASH, 1, DecoderError).await, 1);
    assert_eq!(published().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_confirmed_plans_comparison_ignores_files_no_policy_can_admit() -> Result<()> {
    const ITALIAN: &str = "fedcba9876543210fedcba9876543210fedcba98";
    let (_dir, b) = brain().await;
    let mut r = request(1);
    r.preferred_audio_lang = Some("en".into());
    let mut o = observe(&b, &r, &[1, 2], Mode::Season).await?;
    for (hash, unit) in [(HASH, 1), (OTHER, 2), (ITALIAN, 2)] {
        add(&b, &mut o, &r, hash, &inventory(&[unit])).await;
        let mut row = facts(hash, i64::from(unit), unit);
        if hash == ITALIAN {
            row.audio_tracks_json =
                r#"[{"track_idx":1,"codec":"aac","lang":"ita","channels":2}]"#.into();
        }
        b.db.upsert_release_facts(&row).await?;
    }
    let tag = |hash, index| velvet_db::radar::decoder_tag("AFTDCT31", hash, index, 0);
    let decision = evaluate(&b, &o, &r, Balanced).await?;
    assert_eq!(decision.active.confidence, Confidence::Confirmed);
    assert_eq!(decision.policies[0].state, State::Found);
    for (hash, unit) in [(HASH, 1), (OTHER, 2)] {
        assert!(decision.sources.decoder.contains(&tag(hash, unit)));
    }
    let italian = tag(ITALIAN, 2);
    assert!(!decision.sources.decoder.contains(&italian));
    assert!(!decision.sources.comparison.contains(&italian));

    // Once only a decoder streak rejects it, the stricter comparison must
    // hear about its recovery without risking the confirmed selection.
    for _ in 0..2 {
        outcome(&b, ITALIAN, 2, PlaybackOutcomeKind::DecoderError).await;
    }
    b.db.upsert_release_facts(&facts(ITALIAN, 2, 2)).await?;
    let decision = evaluate(&b, &o, &r, Balanced).await?;
    assert_eq!(decision.active.confidence, Confidence::Confirmed);
    assert!(!decision.sources.decoder.contains(&italian));
    assert!(decision.sources.comparison.contains(&italian));
    Ok(())
}

#[tokio::test]
async fn indexed_and_episode_facts_cannot_cancel_each_others_vetoes() {
    let (_dir, b) = brain().await;
    let r = request(1);
    let mut o = observe(&b, &r, &[1, 2, 3, 4], Mode::Season).await.unwrap();
    add(&b, &mut o, &r, HASH, &inventory(&[1, 2, 3, 4])).await;
    add(&b, &mut o, &r, OTHER, &inventory(&[3])).await;
    for unit in 1..=3 {
        b.db.upsert_release_facts(&facts(HASH, i64::from(unit), unit))
            .await
            .unwrap();
    }
    b.db.upsert_release_facts(&facts(OTHER, 3, 3))
        .await
        .unwrap();
    check(&b, &o, &r, Balanced, State::Ready).await;
    let key = preflight::file_key(r.kind, None, Some(1), Some(3));
    let mut bad = facts(HASH, key, 3);
    bad.audio_tracks_json = r#"[{"track_idx":1,"codec":"aac","lang":"ita","channels":2}]"#.into();
    b.db.upsert_release_facts(&bad).await.unwrap();
    // File 3 has a viable substitute. A verified conflict in the first
    // pack makes file 4 unsafe to extrapolate from files 1 and 2.
    check(&b, &o, &r, Flexible, State::Found).await;
    b.db.upsert_release_facts(&facts(HASH, 4, 4)).await.unwrap();
    check(&b, &o, &r, Exact, State::Found).await;
    let (_, hints) = check(&b, &o, &r, Balanced, State::Ready).await;
    assert!(hints[2].matches(&torrent(3, OTHER)));
    assert!(!hints[2].matches(&torrent(3, HASH)));
}

#[tokio::test]
async fn every_three_episode_coverage_pattern_respects_the_policy_and_the_exact_unit() {
    let (_dir, b) = brain().await;
    let r = request(1);
    let units = [1, 2, 3];
    let mut o = observe(&b, &r, &units, Mode::Season).await.unwrap();
    for hash in [HASH, OTHER] {
        add(&b, &mut o, &r, hash, &inventory(&units)).await;
    }
    for equal in [false, true] {
        for file in &o.files {
            let hint = &file.hint;
            let mut row = facts(&hint.hash, i64::from(hint.unit), hint.unit);
            if !equal && hint.hash == OTHER {
                row.width = Some(1280);
                row.height = Some(720);
            }
            b.db.upsert_release_facts(&row).await.unwrap();
        }
        // Two independent bit masks enumerate every subset of each pack.
        for a in 0..8_u8 {
            for b_mask in 0..8_u8 {
                let present = |hint: &Hint| {
                    let mask = if hint.hash == HASH { a } else { b_mask };
                    mask & (1 << (hint.unit - 1)) != 0
                };
                let removed: Vec<_> = o.files.extract_if(.., |f| !present(&f.hint)).collect();
                for policy in [Exact, Balanced, Flexible] {
                    let whole = a == 7 || b_mask == 7;
                    let may_mix = policy == Flexible || (policy == Balanced && equal);
                    let expected = if whole || (may_mix && a | b_mask == 7) {
                        State::Ready
                    } else if a | b_mask == 0 {
                        State::Waiting
                    } else {
                        State::Found
                    };
                    let (_, hints) = check(&b, &o, &r, policy, expected).await;
                    assert!(hints.iter().all(present));
                    if whole {
                        assert!(hints.iter().all(|h| h.hash == hints[0].hash));
                    }
                }
                o.files.extend(removed);
            }
        }
    }
}

#[tokio::test]
async fn foreign_original_implicit_subtitle_and_foreign_only_copies_do_not_falsely_arrive() {
    let (_dir, b) = brain().await;
    // Foreign-original movie (Korean) for an English viewer in Original mode
    // requires English subtitles, so an unprobed file must hold at Found rather
    // than graduating to metadata Likely on Balanced/Flexible.
    let mut ko = request(0);
    ko.original_language = Some("ko".into());
    ko.preferred_subtitle_lang = Some("en".into());
    let mut o_ko = observe(&b, &ko, &[0], Mode::Copy).await.unwrap();
    add(&b, &mut o_ko, &ko, HASH, &inventory(&[0])).await;
    let dec = evaluate(&b, &o_ko, &ko, Balanced).await.unwrap();
    assert_eq!(dec.active.state, State::Found);
    assert!(dec.sources.actionable_found);

    // Foreign-only dub copy for an English viewer must NOT become actionable Found.
    let en = request(0);
    let mut o_fr = observe(&b, &en, &[0], Mode::Copy).await.unwrap();
    let fr_inv = TorrentInventory {
        cache: CacheAnswer::Ready,
        complete: true,
        files: vec![InventoryFile {
            file_idx: Some(0),
            file_path: "Story.2024.1080p.FRENCH.WEB-DL.H264-GRP.mkv".into(),
            byte_length: 4_000_000_000,
            provider_file_id: Some("f0".into()),
        }],
    };
    add(&b, &mut o_fr, &en, HASH, &fr_inv).await;
    let dec_fr = evaluate(&b, &o_fr, &en, Balanced).await.unwrap();
    assert_eq!(dec_fr.active.state, State::Found);
    assert!(
        !dec_fr.sources.actionable_found,
        "foreign-only copy must not trigger an actionable Source found arrival"
    );
    assert_eq!(
        dec_fr.active.summary,
        "Waiting for the requested audio or subtitles."
    );
}

#[tokio::test]
async fn low_bitrate_fake_and_cam_releases_fail_metadata_likely() {
    let (_dir, b) = brain().await;
    let r = request(0);
    let mut o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    let tiny_inv = TorrentInventory {
        cache: CacheAnswer::Ready,
        complete: true,
        files: vec![InventoryFile {
            file_idx: Some(0),
            file_path: "Story.2024.1080p.WEB-DL.H264-GRP.mkv".into(),
            byte_length: 10_000_000, // ~10 MB fake movie
            provider_file_id: Some("f0".into()),
        }],
    };
    add(&b, &mut o, &r, HASH, &tiny_inv).await;
    let dec = evaluate(&b, &o, &r, Flexible).await.unwrap();
    assert_eq!(
        dec.active.state,
        State::Found,
        "10 MB 1080p fake movie must not graduate to metadata Likely"
    );

    // Title containing "CamRip" is vetoed to Waiting, and a title containing the
    // word "Web" without an actual digital release tag stays at Found (not Ready).
    let mut o_cam = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    let cam_inv = TorrentInventory {
        cache: CacheAnswer::Ready,
        complete: true,
        files: vec![InventoryFile {
            file_idx: Some(0),
            file_path: "Story.2024.1080p.CamRip.WEB-DL.H264.mkv".into(),
            byte_length: 3_000_000_000,
            provider_file_id: Some("f0".into()),
        }],
    };
    add(&b, &mut o_cam, &r, OTHER, &cam_inv).await;
    let dec_cam = evaluate(&b, &o_cam, &r, Flexible).await.unwrap();
    assert_eq!(dec_cam.active.state, State::Waiting);

    let mut web_title = request(0);
    web_title.title = "Story Web".into();
    let mut o_web = observe(&b, &web_title, &[0], Mode::Copy).await.unwrap();
    let web_inv = TorrentInventory {
        cache: CacheAnswer::Ready,
        complete: true,
        files: vec![InventoryFile {
            file_idx: Some(0),
            file_path: "Story.Web.2024.1080p.H264-GRP.mkv".into(),
            byte_length: 3_000_000_000,
            provider_file_id: Some("f0".into()),
        }],
    };
    add(&b, &mut o_web, &web_title, OTHER, &web_inv).await;
    let dec_web = evaluate(&b, &o_web, &web_title, Flexible).await.unwrap();
    assert_eq!(
        dec_web.active.state,
        State::Found,
        "bare 'Web' in title without WEB-DL/WEBRip/BluRay must not graduate to Likely"
    );
}

#[tokio::test]
async fn season_cache_only_and_release_detected_do_not_claim_full_season_arrival() {
    let (_dir, b) = brain().await;
    let r = request(1);
    let mut o = observe(&b, &r, &[1, 2, 3], Mode::Season).await.unwrap();
    o.cache_only_hits.push(CacheOnlyHit {
        provider: "premiumize".into(),
        hash: HASH.into(),
        label: "Story.S01E01.1080p.WEB-DL.mkv".into(),
        filename: None,
        episode_identified: true,
    });
    let dec = evaluate(&b, &o, &r, Balanced).await.unwrap();
    assert_eq!(dec.active.state, State::Waiting);
    assert!(
        !dec.sources.actionable_found,
        "single uninspected cache hit must not trigger full-season arrival"
    );
    assert!(
        dec.active
            .summary
            .contains("Season sources found on Premiumize")
    );

    o.cache_only_hits.clear();
    o.release_detected = true;
    let dec_rd = evaluate(&b, &o, &r, Balanced).await.unwrap();
    assert_eq!(dec_rd.active.state, State::Waiting);
    assert!(!dec_rd.sources.actionable_found);
    assert!(dec_rd.active.summary.contains("Season sources detected"));

    // Addon-only season reminder must also stay non-actionable (never inverted vs detected).
    o.release_detected = false;
    o.can_verify_sources = false;
    o.set_digital_released(true);
    let dec_rem = evaluate(&b, &o, &r, Balanced).await.unwrap();
    assert_eq!(dec_rem.active.state, State::Waiting);
    assert!(!dec_rem.sources.actionable_found);
}

#[tokio::test]
async fn foreign_only_and_unidentified_cache_only_or_rd_hits_do_not_announce_found() {
    let (_dir, b) = brain().await;
    let r = request(0);
    // Foreign-only Premiumize hit for an English viewer.
    let mut pm = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    pm.cache_only_hits.push(CacheOnlyHit {
        provider: "premiumize".into(),
        hash: HASH.into(),
        label: "Story.2024.1080p.FRENCH.WEB-DL.H264.mkv".into(),
        filename: None,
        episode_identified: true,
    });
    pm.set_digital_released(true);
    let pm_dec = evaluate(&b, &pm, &r, Balanced).await.unwrap();
    assert!(!pm_dec.sources.actionable_found);
    assert_eq!(
        pm_dec.active.summary,
        "Waiting for the requested audio or subtitles."
    );

    // Foreign-only Real-Debrid hit.
    let mut rd = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    rd.release_detected = true;
    rd.release_detected_hits.push(ReleaseHit {
        label: "Story.2024.1080p.FRENCH.WEB-DL.H264.mkv".into(),
        filename: None,
        episode_identified: true,
    });
    rd.set_digital_released(true);
    let rd_dec = evaluate(&b, &rd, &r, Balanced).await.unwrap();
    assert!(!rd_dec.sources.actionable_found);

    // Unidentified episodic cache-only hit (no file_idx and no S/E marker).
    let ep = request(1);
    let mut ep_pm = observe(&b, &ep, &[1], Mode::Copy).await.unwrap();
    ep_pm.cache_only_hits.push(CacheOnlyHit {
        provider: "premiumize".into(),
        hash: HASH.into(),
        label: "Story.Complete.1080p.WEB-DL".into(),
        filename: None,
        episode_identified: false,
    });
    ep_pm.set_digital_released(true);
    let ep_dec = evaluate(&b, &ep_pm, &ep, Balanced).await.unwrap();
    assert!(!ep_dec.sources.actionable_found);
}

#[tokio::test]
async fn restricted_profile_with_external_disabled_does_not_emit_out_now_reminder() {
    let (_dir, b) = brain().await;
    let r = request(0);
    let mut o = observe(&b, &r, &[0], Mode::Copy).await.unwrap();
    o.can_verify_sources = false;
    o.release_detected = true;
    o.cache_only_hits.push(CacheOnlyHit {
        provider: "premiumize".into(),
        hash: HASH.into(),
        label: "Story.2024.1080p.WEB-DL.mkv".into(),
        filename: None,
        episode_identified: true,
    });
    let mut restricted = velvet_proto::profiles::Profile::everyone();
    restricted.source_policy.allow_external_sources = false;
    o.restrict_to(&b, &restricted).await.unwrap();
    let dec = evaluate(&b, &o, &r, Balanced).await.unwrap();
    assert_eq!(dec.active.state, State::Waiting);
    assert!(!dec.sources.actionable_found);
    assert!(
        !dec.active.summary.contains("Out now"),
        "unexpected reminder on restricted profile: {}",
        dec.active.summary
    );
}
