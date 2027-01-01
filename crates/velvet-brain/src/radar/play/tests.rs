use super::*;
use crate::{
    GatheredResolve,
    season::radar::tests::{brain, disk, publish, request, torrent},
};
use velvet_db::{local::LocalSidecar, pins::PinFileReport};
use velvet_proto::{
    DeviceProfile, EntityAlias, EntityKind, WorkDomain, WorkRecord,
    pins::{FileDefect, PinFile, PinSpec},
    profiles::SourceMatching::{Balanced, Exact, Flexible},
    season::{InventoryStatus, SeasonPlan, SeasonSource},
};

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccccccccccccccccccccc";

fn source(unit: u16, hash: &str, resolution: &str) -> StreamCandidate {
    let mut c = torrent(unit, hash);
    c.raw_title = c.raw_title.replace("1080p", resolution);
    c.filename = Some(c.raw_title.clone());
    c
}

async fn dialogue(state: &BrainState) -> bool {
    let prefs = crate::household::load_playback_prefs(state).await.unwrap();
    preflight::wants_dialogue_subtitles(&prefs)
}

pub(crate) async fn rank(
    state: &BrainState,
    req: &StreamResolveRequest,
    candidates: Vec<StreamCandidate>,
) -> (
    StreamResolveResponse,
    Option<std::sync::Arc<crate::season::Context>>,
) {
    let device = if let Some(screen) = &req.screen {
        DeviceProfile::for_screen(screen, 40)
    } else {
        DeviceProfile::fire_tv_aftdct31(req.device_id.as_deref().unwrap_or("unknown"))
    };
    let dialogue = dialogue(state).await;
    let (r, c, _) = state
        .rank_gathered(
            &GatheredResolve {
                status: Default::default(),
                request: req.clone(),
                started: std::time::Instant::now(),
                device,
                candidates,
                original_language: req.original_language.clone(),
                duration: (0, false),
                scrape_coords: (req.season, req.episode),
                scrape_hints: Default::default(),
                active_pin: None,
                inherited_audio_root: None,
                anime_titles: Vec::new(),
            },
            (false, dialogue && req.preferred_subtitle_lang.is_some()),
            !dialogue,
        )
        .await;
    (r, c)
}

async fn resolve(
    state: &BrainState,
    req: &StreamResolveRequest,
    candidates: Vec<StreamCandidate>,
    mode: SourceMatching,
) -> StreamResolveResponse {
    let (mut r, ctx) = rank(state, req, candidates).await;
    let profile = Profile {
        source_matching: mode,
        ..Profile::everyone()
    };
    apply(
        state,
        Some(&profile),
        req,
        &mut r,
        ctx.as_deref(),
        &[],
        (
            false,
            dialogue(state).await && req.preferred_subtitle_lang.is_some(),
        ),
    )
    .await;
    r
}

async fn pin(state: &BrainState, file: &StreamCandidate) -> PinInventory {
    let work = state
        .db
        .create_work(&WorkRecord::new(
            EntityKind::Series,
            WorkDomain::Tv,
            "Story",
        ))
        .await
        .unwrap();
    state
        .db
        .upsert_alias(&EntityAlias::new("tmdb", "tv", "4321", work))
        .await
        .unwrap();
    let path = format!("Season 1/{}", file.filename.as_deref().unwrap());
    state
        .db
        .install_print_pin(
            work,
            None,
            PinSpec {
                cut: WatchCut::Default,
                scope: Default::default(),
                info_hash: file.info_hash.clone().unwrap(),
                provider_id: "torbox".into(),
                release_group: None,
                curation_tier: Default::default(),
                numbering_scheme: Default::default(),
            },
            vec![PinFile {
                file_idx: file.file_idx.unwrap(),
                path_only: false,
                span: Some(pins::episode_span(&path).unwrap().0),
                file_path: path,
                byte_length: file.size_bytes,
                provider_file_id: None,
                confidence: 1.,
                state: PinFileState::Verified,
            }],
        )
        .await
        .unwrap()
}

fn assert_manual(r: &StreamResolveResponse) {
    assert!(r.auto_play.is_none(), "{:?}", r.auto_play);
    assert_eq!(r.auto_fallback_indices, Some(Vec::new()));
    assert!(!r.candidates.is_empty());
}

#[tokio::test]
async fn a_remembered_4k_gap_requires_a_matching_primary_even_without_a_planner() {
    let (_dir, state) = brain().await;
    pin(&state, &source(7, A, "2160p")).await;
    let req = request(8);
    let low = source(8, B, "720p");
    let r = resolve(&state, &req, vec![low.clone()], Balanced).await;
    assert_manual(&r);
    assert_eq!(r.candidates[0].id, low.id);
    let high = source(8, C, "2160p");
    let r = resolve(&state, &req, vec![low.clone(), high.clone()], Balanced).await;
    assert_eq!(r.auto_play.unwrap().id, high.id);
    assert_eq!(r.auto_fallback_indices, Some(Vec::new()));
    let r = resolve(&state, &req, vec![low.clone()], Flexible).await;
    assert_eq!(r.auto_play.unwrap().id, low.id);
    assert_eq!(r.auto_fallback_indices, None);
    assert_manual(&resolve(&state, &req, vec![high], Exact).await);
}

#[tokio::test]
async fn balanced_retries_keep_radar_quality_when_the_scraper_drops_the_file_index() {
    let (_dir, state) = brain().await;
    let req = request(2);
    let mut initial = source(2, A, "1080p");
    let mut hint = crate::season::radar::test_hint(2, &initial);
    initial.file_idx = None;
    let (mut r, _) = rank(
        &state,
        &req,
        vec![initial, source(2, B, "1080p"), source(2, C, "2160p")],
    )
    .await;
    r.candidates.sort_by_key(|c| c.id.clone());
    let high = tier(&r.candidates[2]).unwrap();
    assert_eq!(high.height, 2160);
    assert_eq!(tier(&r.candidates[0]).unwrap().height, 1080);
    assert!(hint.matches(&r.candidates[0]));
    hint.quality = Some(high);
    r.auto_play = Some(r.candidates[0].clone());
    choose(&mut r, Balanced, Some(&hint), None);
    assert_eq!(r.auto_play.unwrap().info_hash.as_deref(), Some(A));
    assert_eq!(r.auto_fallback_indices, Some(vec![2]));
}

#[tokio::test]
async fn balanced_retries_replace_an_inference_with_a_file_bound_probe() {
    const BASE32: &str = "aeaqcaibaeaqcaibaeaqcaibaeaqcaib";
    let req = request(2);
    for (hash, known_size) in [(A, true), (A, false), (BASE32, true), (BASE32, false)] {
        let (_dir, state) = brain().await;
        let primary = source(2, hash, "1080p");
        let mut hint = crate::season::radar::test_hint(2, &primary);
        let (before, _) = rank(&state, &req, vec![primary.clone()]).await;
        hint.quality = tier(&before.candidates[0]);
        assert_eq!(hint.quality.unwrap().height, 1080);

        publish_hint(&state, "fire", &Profile::everyone(), &req, hint).await;
        // Radar inferred 1080p from the same release. A later interactive
        // probe bound to the indexed file found a 2160p picture instead.
        for (source_hash, height) in [(hash, 2160), (B, 1080), (C, 2160)] {
            let mut facts = disk(2).facts.unwrap();
            facts.info_hash = source_hash.to_owned();
            if !known_size && source_hash == hash {
                facts.size_bytes = None;
            }
            facts.file_idx = 2;
            facts.height = Some(height);
            facts.width = Some(if height == 2160 { 3840 } else { 1920 });
            state.db.upsert_release_facts(&facts).await.unwrap();
        }
        for index in [Some(2), None] {
            let mut row = primary.clone();
            row.file_idx = index;
            let (mut r, ctx) = rank(
                &state,
                &req,
                vec![row, source(2, B, "1080p"), source(2, C, "2160p")],
            )
            .await;
            r.candidates.sort_by_key(|c| c.id.clone());
            r.auto_play = Some(r.candidates[0].clone());
            apply(
                &state,
                Some(&Profile::everyone()),
                &req,
                &mut r,
                ctx.as_deref(),
                &[],
                (false, false),
            )
            .await;
            assert_eq!(r.auto_play.unwrap().info_hash.as_deref(), Some(hash));
            assert_eq!(
                r.auto_fallback_indices,
                Some(vec![2]),
                "{hash}, size={known_size}, index={index:?}"
            );
        }
    }
}

#[tokio::test]
async fn retries_use_the_actual_anime_tier_and_never_promote_a_lower_remembered_row() {
    let (_dir, state) = brain().await;
    let mut req = request(2);
    req.kind = MediaKind::Anime;
    // Goose collapses 1440p and 1080p in the anime sort key. History can
    // also move an otherwise identical copy into a different score bucket.
    state
        .db
        .record_release_outcome(&velvet_db::OutcomeReport {
            info_hash: C.into(),
            file_idx: 2,
            device_model: DeviceProfile::fire_tv_aftdct31("fire").model,
            kind: velvet_db::PlaybackOutcomeKind::Ok,
            ttff_ms: None,
            drops_per_min: None,
            error_code: None,
            at: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let (mut r, _) = rank(
        &state,
        &req,
        vec![
            source(2, A, "1440p"),
            source(2, B, "1080p"),
            source(2, C, "1440p"),
        ],
    )
    .await;
    r.candidates.sort_by_key(|c| c.id.clone());
    assert!(velvet_ranker::same_quality(
        r.candidates[0].score,
        r.candidates[1].score
    ));
    assert!(!velvet_ranker::same_quality(
        r.candidates[0].score,
        r.candidates[2].score
    ));
    r.auto_play = Some(r.candidates[0].clone());
    r.season_plan = Some(SeasonPlan {
        sources: vec![SeasonSource {
            remembered: true,
            index: 1,
            ..Default::default()
        }],
        ..Default::default()
    });
    choose(&mut r, Balanced, None, None);
    assert_eq!(r.auto_play.unwrap().info_hash.as_deref(), Some(A));
    assert_eq!(r.auto_fallback_indices, Some(vec![2]));
}

#[tokio::test]
async fn exact_respects_only_a_current_pin_that_passed_the_planners_floor() {
    let (_dir, state) = brain().await;
    let req = request(2);
    let high = source(2, A, "1080p");
    let saved = pin(&state, &high).await;
    let exact = Profile {
        source_matching: Exact,
        ..Profile::everyone()
    };
    let (mut r, ctx) = rank(&state, &req, vec![high.clone(), source(2, B, "720p")]).await;
    let hint = crate::season::radar::test_hint(2, &r.candidates[1]);
    r.season_plan = Some(SeasonPlan {
        work_id: Some(saved.pin.work_id),
        remembered: Some(saved.pin.revision),
        sources: vec![SeasonSource {
            remembered: true,
            index: 0,
            ..Default::default()
        }],
        ..Default::default()
    });
    apply(
        &state,
        Some(&exact),
        &req,
        &mut r,
        ctx.as_deref(),
        &[],
        (false, false),
    )
    .await;
    assert_eq!(r.auto_play.as_ref().unwrap().id, high.id);
    assert_eq!(r.auto_fallback_indices, Some(Vec::new()));
    choose(&mut r, Balanced, Some(&hint), None);
    assert_eq!(r.auto_play.as_ref().unwrap().id, high.id);
    r.season_plan.as_mut().unwrap().sources[0].remembered = false;
    apply(
        &state,
        Some(&exact),
        &req,
        &mut r,
        ctx.as_deref(),
        &[],
        (false, false),
    )
    .await;
    assert_manual(&r);
}

#[tokio::test]
async fn exact_movie_needs_a_matching_title_direct_file_probe_and_real_screen() {
    let (_dir, state) = brain().await;
    let mut req = request(0);
    let mut c = torrent(0, A);
    c.file_idx = Some(7);
    let mut row = disk(0).facts.unwrap();
    row.info_hash = A.into();
    row.file_idx = -1;
    state.db.upsert_release_facts(&row).await.unwrap();
    assert_manual(&resolve(&state, &req, vec![c.clone()], Exact).await);
    // The ordinary ranker deliberately tries the whole-torrent key for a
    // claimed index zero. That remains insufficient for an Exact choice.
    assert_manual(&resolve(&state, &req, vec![torrent(0, A)], Exact).await);
    let ordinary = resolve(&state, &req, vec![torrent(0, A)], Balanced).await;
    assert!(ordinary.auto_play.is_some());
    assert!(ordinary.auto_fallback_indices.is_none());
    row.file_idx = 7;
    state.db.upsert_release_facts(&row).await.unwrap();
    let r = resolve(&state, &req, vec![c.clone()], Exact).await;
    assert_eq!(r.auto_play.unwrap().file_idx, Some(7));
    assert_eq!(r.auto_fallback_indices, Some(Vec::new()));
    for name in [
        "Unrelated.2024.1080p.mkv",
        "Story.1994.1080p.mkv",
        "Story.2024/Story.1994.1080p.mkv",
    ] {
        let mut unrelated = c.clone();
        unrelated.filename = Some(name.into());
        unrelated.raw_title = name.into();
        assert_manual(&resolve(&state, &req, vec![unrelated], Exact).await);
    }
    req.device_id = Some("unregistered".into());
    assert_manual(&resolve(&state, &req, vec![c], Exact).await);
}

#[tokio::test]
async fn exact_movie_uses_the_local_sidecar_the_ranker_verified() {
    let (_dir, state) = brain().await;
    let mut file = disk(0);
    file.sidecars.push(LocalSidecar {
        rel_path: "Private/Story.fr.srt".into(),
        format: "srt".into(),
        lang: Some("fr".into()),
        forced: false,
        sdh: false,
        is_default: false,
        size_bytes: 99,
        mtime_ns: 2,
    });
    publish(&state, &[file]).await;
    let mut req = request(0);
    req.preferred_subtitle_lang = Some("fr".into());
    let files = state.local_candidates(&req).await.unwrap();
    let r = resolve(&state, &req, files.clone(), Exact).await;
    assert!(r.auto_play.as_ref().is_some_and(crate::local::is_candidate));
    req.ids.imdb = Some("tt9999999".into());
    // The ordinary library lookup accepts a TMDb OR IMDb match. Exact
    // refuses the conflicting IMDb ID even though the TMDb ID still agrees.
    assert_manual(&resolve(&state, &req, files.clone(), Exact).await);
    req.ids.imdb = request(0).ids.imdb;
    req.preferred_subtitle_lang = Some("de".into());
    assert_manual(&resolve(&state, &req, files, Exact).await);
}

#[tokio::test]
async fn exact_movie_follows_the_default_subtitles_setting() {
    use crate::season::radar::tests::default_subtitles;
    let (_dir, state) = brain().await;
    let mut file = disk(0);
    let row = file.facts.as_mut().unwrap();
    row.audio_tracks_json = row.audio_tracks_json.replace("eng", "jpn");
    publish(&state, &[file]).await;
    let mut req = request(0);
    req.original_language = Some("ja".into());
    req.preferred_subtitle_lang = Some("en".into());
    let files = state.local_candidates(&req).await.unwrap();
    for (mode, plays) in [("on", false), ("forced_only", true), ("off", true)] {
        default_subtitles(&state, mode).await;
        let r = resolve(&state, &req, files.clone(), Exact).await;
        assert_eq!(r.auto_play.is_some(), plays, "{mode}");
    }

    // A ranking can't certify an Exact pick after the setting has changed.
    let (_, ctx) = rank(&state, &req, files).await;
    let ctx = ctx.unwrap();
    assert!(ctx.valid_for_exact(&state, &req, (false, false)).await);
    default_subtitles(&state, "on").await;
    assert!(!ctx.valid_for_exact(&state, &req, (false, false)).await);
}

#[tokio::test]
async fn an_untagged_subtitle_only_unsettles_an_exact_movie_that_needs_dialogue() {
    use crate::season::radar::tests::default_subtitles;
    let (_dir, state) = brain().await;
    let mut file = disk(0);
    file.facts.as_mut().unwrap().sub_tracks_json =
        r#"[{"track_idx":2,"codec":"srt","lang":"eng"},{"track_idx":3,"codec":"srt"}]"#.into();
    publish(&state, &[file]).await;
    let mut req = request(0);
    req.preferred_subtitle_lang = Some("fr".into());
    let files = state.local_candidates(&req).await.unwrap();
    for (mode, plays) in [("on", false), ("forced_only", true), ("off", true)] {
        default_subtitles(&state, mode).await;
        let r = resolve(&state, &req, files.clone(), Exact).await;
        assert_eq!(r.auto_play.is_some(), plays, "{mode}");
    }
}

/// A plan is matched against the setting in force when Play is pressed.
#[tokio::test]
async fn play_ignores_a_plan_made_under_the_other_subtitle_setting() {
    let (_dir, state) = brain().await;
    let req = request(2);
    let c = source(2, A, "1080p");
    let exact = Profile {
        source_matching: Exact,
        ..Profile::everyone()
    };
    let hint = crate::season::radar::test_hint(2, &c);
    publish_hint(&state, "fire", &exact, &req, hint).await;
    for (mode, used) in [("on", true), ("off", false), ("on", true)] {
        // Skip the recheck a real change makes, which would drop the plan.
        let prefs = velvet_proto::PlaybackPrefs {
            subtitle_default: mode.into(),
            ..Default::default()
        };
        let raw = serde_json::to_string(&prefs).unwrap();
        let key = crate::household::PLAYBACK_PREFS_KEY;
        state.db.kv_set(key, &raw).await.unwrap();
        let (mut r, ctx) = rank(&state, &req, vec![c.clone()]).await;
        r.auto_play = r.candidates.first().cloned();
        let hint = apply(
            &state,
            Some(&exact),
            &req,
            &mut r,
            ctx.as_deref(),
            &[],
            (false, false),
        )
        .await;
        assert_eq!(hint.is_some(), used, "{mode}");
    }
}

#[tokio::test]
async fn an_exact_offer_is_withdrawn_when_full_subtitles_are_turned_on() {
    use crate::season::{Selection, radar::tests::default_subtitles};
    let (_dir, state) = brain().await;
    default_subtitles(&state, "off").await;
    let req = request(0);
    let c = torrent(0, A);
    let (mut r, _) = rank(&state, &req, vec![c.clone()]).await;
    r.auto_play = r.candidates.first().cloned();
    let generation = state.plugins.provider_generation();
    let check = state.seasons.begin_exact(&req, &r, generation);
    let remember = || {
        state
            .seasons
            .remember_exact(&req, &r, &[], None, generation, &check);
        let selection = Selection {
            device: req.device_id.as_deref(),
            media: Some(&req.media_id),
            candidate: r.auto_play.as_ref(),
            ..Default::default()
        };
        state.seasons.exact_offer(&selection, generation)
    };
    let offer = remember().unwrap();
    default_subtitles(&state, "forced_only").await;
    assert!(offer.current(&state));
    default_subtitles(&state, "on").await;
    assert!(!offer.current(&state));
    // Nor can a check begun under the old setting issue another.
    assert!(remember().is_none());
}

#[tokio::test]
async fn a_defect_reaches_a_cached_browser_list_across_viewers_and_cuts() {
    let (_dir, state) = brain().await;
    let bad = torrent(2, A);
    let good = torrent(2, B);
    let saved = pin(&state, &bad).await;
    let work = saved.pin.work_id;
    let mut req = request(2);
    req.device_id = None;
    req.screen = Some(Default::default());
    let (cached, ctx) = rank(&state, &req, vec![bad.clone(), good.clone()]).await;
    state
        .db
        .quarantine_print_file(
            work,
            PinFileReport::Active {
                cut: WatchCut::Default,
                expected: saved.pin.revision,
                file_idx: 2,
            },
            FileDefect::WrongContent,
        )
        .await
        .unwrap();
    viewer::scope(GUEST.to_owned(), async {
        let mut r = cached.clone();
        apply(
            &state,
            None,
            &req,
            &mut r,
            ctx.as_deref(),
            &[],
            (false, false),
        )
        .await;
        assert_eq!(r.auto_play.unwrap().id, good.id);
        assert_eq!(r.auto_fallback_indices, Some(Vec::new()));
        assert_eq!(r.candidates.len(), 2);
        assert!(r.candidates.iter().any(|c| c.id == bad.id));
    })
    .await;
    let mut stale = cached;
    let hint = crate::season::radar::test_hint(2, &bad);
    let proof = Proof {
        blocked: blocked_files(&state, work, &stale.candidates, &[]).await,
        ..Default::default()
    };
    choose(&mut stale, Exact, Some(&hint), Some(&proof));
    assert_manual(&stale);
    let mut unnamed = bad.clone();
    unnamed.filename = None;
    let sibling = torrent(3, A);
    assert_eq!(
        blocked_files(&state, work, &[unnamed, sibling], &[]).await,
        HashSet::from([0])
    );
    state
        .db
        .forgive_print_file(
            work,
            &velvet_proto::pins::FileIdentity {
                info_hash: A.into(),
                file_path: saved.files[0].file_path.clone(),
                byte_length: bad.size_bytes,
            },
        )
        .await
        .unwrap();
    assert!(
        blocked_files(&state, work, &stale.candidates, &[])
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn exact_does_not_infer_a_closed_season_from_coverage_counts() {
    let (_dir, state) = brain().await;
    let req = request(2);
    let (mut ranked, ctx) = rank(&state, &req, vec![torrent(2, A)]).await;
    ranked.season_plan = Some(SeasonPlan {
        season: Some(1),
        episode: 2,
        aired: Some(2),
        sources: vec![SeasonSource {
            inventory: InventoryStatus::Inspected,
            files: 2,
            likely: 2,
            ..Default::default()
        }],
        ..Default::default()
    });
    let exact = Profile {
        source_matching: Exact,
        ..Profile::everyone()
    };
    for (status, consistent, future, allowed) in [
        ("Returning Series", true, 0, false),
        ("Ended", false, 0, false),
        ("Ended", true, 1, false),
        ("Ended", true, 0, true),
    ] {
        state
            .db
            .kv_set(
                "tmdb:tv:4321",
                &serde_json::json!({"status":status}).to_string(),
            )
            .await
            .unwrap();
        let mut r = ranked.clone();
        r.season_plan.as_mut().unwrap().future = future;
        let file = InspectedFile {
            index: 0,
            path: r.candidates[0].filename.clone().unwrap(),
            bytes: r.candidates[0].size_bytes,
            consistent,
        };
        apply(
            &state,
            Some(&exact),
            &req,
            &mut r,
            ctx.as_deref(),
            &[file],
            (false, false),
        )
        .await;
        assert_eq!(
            r.auto_play.is_some(),
            allowed,
            "{status} {consistent} {future}"
        );
        assert_eq!(r.auto_fallback_indices, Some(Vec::new()));
    }
}

/// Publish a real, current room plan from a synthetic provider inventory.
pub(crate) async fn publish_episode(
    state: &BrainState,
    room: &str,
    profile: &Profile,
    req: &StreamResolveRequest,
    file: &StreamCandidate,
) {
    let hint = crate::season::radar::test_hint(req.episode.unwrap(), file);
    publish_hint(state, room, profile, req, hint).await;
}

async fn publish_hint(
    state: &BrainState,
    room: &str,
    profile: &Profile,
    req: &StreamResolveRequest,
    hint: crate::season::radar::Hint,
) {
    use velvet_proto::radar::{Assessment, Confidence, Mode, Request, State};

    let (key, _) = state
        .db
        .set_saved(&req.media_id, req.kind, &req.title, req.work_id, true)
        .await
        .unwrap();
    let watch = Request {
        media_id: req.media_id.clone(),
        title: req.title.clone(),
        kind: req.kind,
        mode: Mode::Season,
        season: req.season,
        episode: None,
        work_id: req.work_id,
    };
    assert!(state.db.monitor_title(&key, &watch).await.unwrap());
    let job = state.db.radar_due(0, 1).await.unwrap().remove(0);
    let policy = crate::radar::policy(state, profile, room, false);
    let ready = Assessment {
        state: State::Ready,
        confidence: Confidence::Confirmed,
        checked_at: chrono::Utc::now().timestamp(),
        ..Default::default()
    };
    assert!(
        state
            .db
            .radar_publish(&job, room, &policy, &ready, None)
            .await
            .unwrap()
    );
    state.radar.record(&job, room, policy, &ready, vec![hint]);
}

/// Radar knows one file per episode, and the household's copy can be split.
#[tokio::test]
async fn a_planned_later_part_starts_its_copy_only_on_the_same_evidence() {
    use crate::season::radar::test_hint;

    let (_dir, state) = brain().await;
    let mut files = [disk(1), disk(2), disk(3)];
    for (f, name) in files.iter_mut().zip([
        "Split/Story S01E08 pt1 1080p.mkv",
        "Split/Story S01E08 pt2 1080p.mkv",
        "Whole/Story S01E08 2160p.mkv",
    ]) {
        f.file.rel_path = name.into();
        f.units[0].episode = 8;
        f.facts = None;
    }
    publish(&state, &files).await;
    let ranked = state.resolve_streams(request(8)).await.unwrap();
    let at = |n: usize| {
        let id = format!("local:{}", files[n].file.file_id);
        ranked.candidates.iter().position(|c| c.id == id).unwrap()
    };
    let (one, two, whole) = (at(0), at(1), at(2));
    let pick = |mode, hint: &Hint, edit: &dyn Fn(&mut StreamResolveResponse)| {
        let mut r = ranked.clone();
        r.auto_play = Some(r.candidates[whole].clone());
        r.auto_fallback_indices = None;
        edit(&mut r);
        choose(&mut r, mode, Some(hint), None);
        crate::parts::limit_retries(&mut r);
        let at = r
            .auto_play
            .map(|p| r.candidates.iter().position(|c| c.id == p.id).unwrap());
        (at, r.auto_fallback_indices)
    };
    let as_is: &dyn Fn(&mut StreamResolveResponse) = &|_| {};
    let hint = test_hint(8, &ranked.candidates[two]);
    assert_eq!(pick(Balanced, &hint, as_is), (Some(one), Some(vec![])));
    assert_eq!(pick(Flexible, &hint, as_is), (Some(one), Some(vec![whole])));
    // Exact means the planned file, which is no start.
    assert_eq!(pick(Exact, &hint, as_is), (None, Some(vec![])));

    // Part 1 in another tier, or not playable, can't stand in for it.
    let lower: &dyn Fn(&mut StreamResolveResponse) =
        &|r| r.candidates[one].why = source_why("Story.S01E08.720p.mkv");
    assert_eq!(pick(Balanced, &hint, lower), (None, Some(vec![])));
    let vetoed: &dyn Fn(&mut StreamResolveResponse) = &|r| r.candidates[one].veto = 1;
    assert_eq!(pick(Balanced, &hint, vetoed), (None, Some(vec![])));
    assert_eq!(pick(Flexible, &hint, vetoed), (Some(whole), Some(vec![])));

    // A plan for part 1 itself needs no stand-in.
    let hint = test_hint(8, &ranked.candidates[one]);
    for mode in [Exact, Balanced, Flexible] {
        assert_eq!(pick(mode, &hint, as_is).0, Some(one), "{mode:?}");
    }
}

fn source_why(name: &str) -> u32 {
    let mut rows = [source(8, A, "720p")];
    rows[0].raw_title = name.into();
    rows[0].filename = Some(name.into());
    velvet_ranker::rank_candidates_v2(
        &mut rows,
        &velvet_ranker::DeviceCaps::from(&DeviceProfile::fire_tv_aftdct31("fire")),
        &Default::default(),
        &[],
    );
    rows[0].why
}
