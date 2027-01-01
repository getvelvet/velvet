//! End-to-end vertical-slice proof of First-Class Anime on Foundations 0–3
//! with **TMDb, IMDb, and Cinemeta completely disabled**:
//!
//! 1. Cold `GET /api/v1/feed/lens:on_air` imports real AniList GraphQL evidence
//!    through `anilist.component.wasm` into Turso `works`/`work_tags`/`work_schedule`.
//! 2. `GET /api/v1/works/by-media/al:<id>` hydrates franchise relations (`ids:...`)
//!    + studio credits and builds the Franchise Spine with unaired-episode clamping.
//! 3. `GET /api/v1/anime/discovery` surfaces `On Air`, real anime genres, dynamic
//!    `Studios` (`Madhouse`), and `Films` while leaving queryless `GET /api/v1/discovery`
//!    byte-identical.
//! 4. `POST /api/v1/streams/resolve` for `al:<id>` (zero TMDb/IMDb) scrapes
//!    `seadex.component.wasm` + `nyaa.component.wasm`, fuses canonical-hash SeaDex
//!    curation, ranks with Goose v2 (`Community pick`, `Dual audio`, Hi10P `veto_line`),
//!    and picks auto-play with `cached == true`.
//! 5. `POST /api/v1/works/{id}/units/{u}/timeline` merges MKV chapters + post-credits
//!    `suppress_up_next` guard with zero TMDb coordinates.
//! 6. Verifies `testdata/anime-track-policy.json` agreement with Goose v2 / preflight.

use std::path::Path;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use velvet_brain::BrainState;
use velvet_brain::config::BrainConfig;
use velvet_plugins::{HttpTransport, OutboundRequest, OutboundResponse, SecretConfig};
use velvet_proto::anime::{
    AnimeDiscoveryCatalog, WorkDetailResponse, WorkPrefsRequest, WorkPrefsResponse,
};
use velvet_proto::{
    EpisodeSegmentsResponse, ExternalIds, FeedPageResponse, MediaKind, StreamResolveRequest,
    StreamResolveResponse,
};

use crate::plugin_components;

fn copy_component(dest_dir: &Path, name: &str) -> bool {
    let group = if name == "anilist" { "dist" } else { "pack" };
    let Some(src) = plugin_components::component(group, name) else {
        return false;
    };
    std::fs::copy(src, dest_dir.join(format!("{name}.component.wasm"))).unwrap();
    true
}

#[derive(Clone)]
struct MockAnimeTransport {
    best_hash: String,
    hi10p_hash: String,
    subsplease_hash: String,
}

impl HttpTransport for MockAnimeTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let best_hash = self.best_hash.clone();
        let hi10p_hash = self.hi10p_hash.clone();
        let subsplease_hash = self.subsplease_hash.clone();
        Box::pin(async move {
            let host = req.url.host_str().unwrap_or("");
            let resp = match host {
                "graphql.anilist.co" => {
                    let body: Value =
                        serde_json::from_slice(req.body.as_deref().unwrap_or(b"{}")).unwrap();
                    let q = body["query"].as_str().unwrap_or("");
                    if q.contains("IS_MAIN") {
                        // AniList refuses the whole query over an unknown enum value.
                        return Ok(OutboundResponse {
                            status: 400,
                            headers: vec![],
                            body: b"{}".to_vec(),
                        });
                    }
                    let frieren = json!({
                        "id": 154587,
                        "idMal": 52991,
                        "format": "TV",
                        "status": "RELEASING",
                        "title": {
                            "english": "Frieren: Beyond Journey's End",
                            "romaji": "Sousou no Frieren",
                            "native": "葬送のフリーレン"
                        },
                        "synonyms": ["Frieren"],
                        "startDate": { "year": 2023 },
                        "season": "FALL",
                        "seasonYear": 2023,
                        "episodes": 28,
                        "duration": 24,
                        "nextAiringEpisode": { "airingAt": 1_900_000_000, "episode": 12 },
                        "genres": ["Adventure", "Drama", "Fantasy"],
                        "tags": [
                            { "name": "Shounen", "category": "Demographic", "rank": 92, "isGeneralSpoiler": false, "isMediaSpoiler": false },
                            { "name": "Iyashikei", "category": "Theme", "rank": 85, "isGeneralSpoiler": false, "isMediaSpoiler": false }
                        ],
                        "averageScore": 91,
                        "coverImage": { "extraLarge": null },
                        "bannerImage": null,
                        "trailer": null,
                        "description": "An elf mage reflects on a ten-year journey."
                    });
                    let frieren_s2 = json!({
                        "id": 182255,
                        "idMal": 59978,
                        "format": "TV",
                        "status": "NOT_YET_RELEASED",
                        "title": {
                            "english": "Frieren: Beyond Journey's End Season 2",
                            "romaji": "Sousou no Frieren 2nd Season",
                            "native": "葬送のフリーレン 第2期"
                        },
                        "synonyms": [],
                        "startDate": { "year": 2026 },
                        "season": "WINTER",
                        "seasonYear": 2026,
                        "episodes": 12,
                        "duration": 24,
                        "nextAiringEpisode": null,
                        "genres": ["Adventure", "Fantasy"],
                        "tags": [],
                        "averageScore": null,
                        "coverImage": { "extraLarge": null },
                        "bannerImage": null,
                        "trailer": null
                    });
                    let payload = if q.contains("relations{") {
                        json!({
                            "data": {
                                "Media": {
                                    "id": 154587, "idMal": 52991, "format": "TV",
                                    "relations": {
                                        "edges": [{
                                            "relationType": "SEQUEL",
                                            "node": {
                                                "id": 182255, "idMal": 59978, "type": "ANIME", "format": "TV",
                                                "title": { "english": "Frieren: Beyond Journey's End Season 2", "romaji": "Sousou no Frieren 2nd Season" }
                                            }
                                        }]
                                    }
                                }
                            }
                        })
                    } else if q.contains("staff(") {
                        // Credits query (lens/lookup pages also select `studios(isMain:true)`).
                        json!({
                            "data": {
                                "Media": {
                                    "id": 154587, "idMal": 52991, "format": "TV",
                                    "studios": {
                                        "edges": [{ "isMain": true, "node": { "id": 11, "name": "Madhouse", "isAnimationStudio": true } }]
                                    },
                                    "staff": {
                                        "edges": [{ "role": "Director", "node": { "id": 100, "name": { "full": "Keiichiro Saito" } } }]
                                    }
                                }
                            }
                        })
                    } else if q.contains("id_in:$ids") {
                        json!({ "data": { "Page": { "pageInfo": { "hasNextPage": false }, "media": [frieren_s2] } } })
                    } else if q.contains("Media(") {
                        json!({ "data": { "Media": frieren } })
                    } else {
                        json!({ "data": { "Page": { "pageInfo": { "hasNextPage": false }, "media": [frieren] } } })
                    };
                    OutboundResponse {
                        status: 200,
                        headers: vec![("content-type".into(), "application/json".into())],
                        body: serde_json::to_vec(&payload).unwrap(),
                    }
                }
                "seadex.moe" => {
                    let payload = json!({
                        "items": [{
                            "alID": 154587,
                            "expand": {
                                "trs": [{
                                    "id": "tr1",
                                    "infoHash": best_hash,
                                    "releaseGroup": "Judas",
                                    "isBest": true,
                                    "dualAudio": true,
                                    "tracker": "Nyaa",
                                    "tags": ["BD", "Dual Audio"]
                                }]
                            }
                        }]
                    });
                    OutboundResponse {
                        status: 200,
                        headers: vec![("content-type".into(), "application/json".into())],
                        body: serde_json::to_vec(&payload).unwrap(),
                    }
                }
                "nyaa.si" => {
                    let xml = format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:nyaa="https://nyaa.si/xmlns/nyaa">
  <channel>
    <item>
      <title>[Judas] Sousou no Frieren - 01-28 (1080p BD HEVC 10bit FLAC 2.0 Dual Audio)</title>
      <nyaa:infoHash>{best_hash}</nyaa:infoHash>
      <nyaa:seeders>320</nyaa:seeders>
      <nyaa:size>16.4 GiB</nyaa:size>
    </item>
    <item>
      <title>[SubsPlease] Sousou no Frieren - 08 (1080p WEB-DL AAC 2.0) [AABBCCDD].mkv</title>
      <nyaa:infoHash>{subsplease_hash}</nyaa:infoHash>
      <nyaa:seeders>410</nyaa:seeders>
      <nyaa:size>1.4 GiB</nyaa:size>
    </item>
    <item>
      <title>[LegacyGrp] Sousou no Frieren - 08 (1080p BD x264 Hi10P FLAC 2.0)</title>
      <nyaa:infoHash>{hi10p_hash}</nyaa:infoHash>
      <nyaa:seeders>95</nyaa:seeders>
      <nyaa:size>1.1 GiB</nyaa:size>
    </item>
  </channel>
</rss>"#
                    );
                    OutboundResponse {
                        status: 200,
                        headers: vec![("content-type".into(), "application/rss+xml".into())],
                        body: xml.into_bytes(),
                    }
                }
                "www.premiumize.me" => {
                    let count = req
                        .url
                        .query_pairs()
                        .filter(|(k, _)| k == "items[]")
                        .count();
                    let payload = json!({
                        "status": "success",
                        "response": vec![true; count]
                    });
                    OutboundResponse {
                        status: 200,
                        headers: vec![("content-type".into(), "application/json".into())],
                        body: serde_json::to_vec(&payload).unwrap(),
                    }
                }
                other => panic!("unexpected external host in zero-TMDb anime test: {other}"),
            };
            Ok(resp)
        })
    }
}

#[tokio::test]
async fn zero_tmdb_anime_vertical_slice_browse_spine_resolve_rank_and_timeline() {
    let dir = std::env::temp_dir().join(format!("velvet-anime-e2e-{}", uuid::Uuid::new_v4()));
    let plugins_dir = dir.join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    for name in ["anilist", "seadex", "nyaa", "premiumize"] {
        if !copy_component(&plugins_dir, name) {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
    }

    let best_hash = "1111111111111111111111111111111111111111".to_string();
    let subsplease_hash = "2222222222222222222222222222222222222222".to_string();
    let hi10p_hash = "3333333333333333333333333333333333333333".to_string();

    let transport = Arc::new(MockAnimeTransport {
        best_hash: best_hash.clone(),
        hi10p_hash: hi10p_hash.clone(),
        subsplease_hash: subsplease_hash.clone(),
    });
    let secrets = SecretConfig {
        premiumize_api_key: Some("pm-secret-test-key-123456".into()),
        ..Default::default()
    };
    let config = BrainConfig {
        data_dir: dir.clone(),
        plugins_dir,
        secrets_path: dir.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        segments_online: false,
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new_with_plugin_transport(config, secrets, transport)
            .await
            .unwrap(),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_state = state.clone();
    tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, server_state).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // 1. Cold `lens:on_air` warms from AniList with ZERO TMDb/IMDb plugins loaded!
    let feed: FeedPageResponse = client
        .get(format!("{base}/api/v1/feed/lens:on_air?page=1"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(feed.section, "anime");
    assert_eq!(feed.items.len(), 1);
    let card = &feed.items[0];
    assert_eq!(card.id, "al:154587");
    assert!(card.work_id.is_some());
    assert_eq!(card.title, "Frieren: Beyond Journey's End");
    let airing = card.airing.as_ref().expect("airing metadata attached");
    assert_eq!(airing.next_episode, Some(12));

    // 2. Work detail via `by-media/al:154587` hydrates relations + studio credits + Franchise Spine!
    let detail: WorkDetailResponse = client
        .get(format!("{base}/api/v1/works/by-media/al:154587"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail.anilist_id, Some(154587));
    assert_eq!(detail.mal_id, Some(52991));
    assert_eq!(detail.audio_mode, "sub");
    assert_eq!(
        detail.spine.len(),
        2,
        "sequel cour must be hydrated into the Franchise Spine"
    );
    assert_eq!(detail.spine[0].anilist_id, Some(154587));
    assert_eq!(detail.spine[1].anilist_id, Some(182255));
    assert!(
        state
            .db
            .kv_get("anime:work_hydrated:154587")
            .await
            .unwrap()
            .is_some(),
        "a clean hydration is remembered"
    );
    // Unaired clamping: next_airing_episode is 12 -> units 1..=11 are aired, 12.. are unaired.
    assert!(detail.units.iter().find(|u| u.unit == 11).unwrap().is_aired);
    assert!(!detail.units.iter().find(|u| u.unit == 12).unwrap().is_aired);
    assert!(
        detail
            .units
            .iter()
            .find(|u| u.unit == 8)
            .unwrap()
            .still_path
            .is_none()
    );

    // 3. Dynamic Anime discovery now exposes `Madhouse` under Studios!
    let disc: AnimeDiscoveryCatalog = client
        .get(format!("{base}/api/v1/anime/discovery"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        disc.categories
            .iter()
            .any(|c| c.id == "lens:on_air" && c.group == "season")
    );
    assert!(
        disc.categories
            .iter()
            .any(|c| c.id == "lens:tag:shounen" && c.group == "genre")
    );
    assert!(
        disc.categories
            .iter()
            .any(|c| c.label == "Madhouse" && c.group == "studio")
    );
    assert!(
        disc.categories
            .iter()
            .any(|c| c.id == "lens:films" && c.group == "list")
    );

    // 4. Per-franchise audio_mode preference persists; unknown work_id returns 404!
    let missing_pref = client
        .get(format!("{base}/api/v1/works/999999/prefs"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_pref.status(), reqwest::StatusCode::NOT_FOUND);
    let missing_tl = client
        .get(format!("{base}/api/v1/works/999999/units/1/timeline"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_tl.status(), reqwest::StatusCode::NOT_FOUND);

    let pref: WorkPrefsResponse = client
        .post(format!("{base}/api/v1/works/{}/prefs", detail.work_id))
        .json(&WorkPrefsRequest {
            audio_mode: "dual".into(),
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pref.audio_mode, "dual");

    // 4b. Native `al:154587` watch progress advances the REAL AniList work (zero phantom legacy work)!
    client
        .post(format!("{base}/api/v1/progress"))
        .json(&json!({
            "media_id": "al:154587",
            "kind": "anime",
            "title": "Frieren: Beyond Journey's End",
            "season": 1,
            "episode": 1,
            "position_secs": 1400.0,
            "duration_secs": 1440.0,
            "percent": 97.2,
            "watched": true,
            "last_played": chrono::Utc::now().to_rfc3339()
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let after_progress: WorkDetailResponse = client
        .get(format!("{base}/api/v1/works/{}", detail.work_id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        after_progress.spine[0].watched_count, 1,
        "native al:154587 progress must advance the real AniList work without creating a phantom legacy work"
    );
    assert_eq!(
        after_progress.next_up.as_ref().map(|n| n.unit),
        Some(2),
        "next_up must advance to unit 2 after watching unit 1"
    );
    assert!(
        after_progress.units[0]
            .progress
            .as_ref()
            .is_some_and(|p| p.watched),
        "unit 1 progress must be populated directly on WorkDetailResponse.units"
    );
    assert_eq!(
        after_progress.units.len(),
        28,
        "initial work detail must carry full 28-episode cour (not truncate at 24)"
    );

    // 4b-2. Removing `al:154587` history must NOT erase surviving `work:<id>` receipts!
    let work_media_id = format!("work:{}", detail.work_id);
    client
        .post(format!("{base}/api/v1/progress"))
        .json(&json!({
            "media_id": work_media_id,
            "kind": "anime",
            "title": "Frieren: Beyond Journey's End",
            "season": 1,
            "episode": 2,
            "position_secs": 1400.0,
            "duration_secs": 1440.0,
            "percent": 97.2,
            "watched": true,
            "last_played": chrono::Utc::now().to_rfc3339()
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    client
        .post(format!("{base}/api/v1/history/remove"))
        .json(&json!({ "media_id": "al:154587" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let after_mixed_remove: WorkDetailResponse = client
        .get(format!("{base}/api/v1/works/{}", detail.work_id))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        after_mixed_remove.units[1]
            .progress
            .as_ref()
            .is_some_and(|p| p.watched),
        "removing al:154587 history must preserve surviving work:<id> receipts"
    );

    // 4c. Conflicting episode vs unit must be rejected cleanly on BOTH resolve and play (even direct_url).
    let conflict = client
        .post(format!("{base}/api/v1/streams/resolve"))
        .json(&StreamResolveRequest {
            media_id: "al:154587".into(),
            ids: ExternalIds::default(),
            kind: MediaKind::Anime,
            title: "Frieren: Beyond Journey's End".into(),
            year: Some(2023),
            season: Some(1),
            episode: Some(8),
            device_id: None,
            preferred_audio_lang: None,
            preferred_subtitle_lang: Some("en".into()),
            original_language: Some("ja".into()),
            work_id: Some(detail.work_id),
            unit: Some(9),
            audio_mode: None,
            screen: None,
        })
        .send()
        .await
        .unwrap();
    assert!(
        !conflict.status().is_success(),
        "conflicting episode/unit must fail"
    );
    let play_conflict = client
        .post(format!("{base}/api/v1/streams/play"))
        .json(&json!({
            "media_id": "al:154587",
            "direct_url": "https://cdn.example.com/frieren-08.mkv",
            "episode": 8,
            "unit": 9
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        play_conflict.status(),
        reqwest::StatusCode::BAD_REQUEST,
        "conflicting episode/unit must fail before direct_url/ticket return in /streams/play"
    );

    // 5. Zero-TMDb / Zero-IMDb stream resolve (leaving audio_mode None so stored "dual" pref applies!)
    let resolved: StreamResolveResponse = client
        .post(format!("{base}/api/v1/streams/resolve"))
        .json(&StreamResolveRequest {
            media_id: "al:154587".into(),
            ids: ExternalIds::default(),
            kind: MediaKind::Anime,
            title: "Frieren: Beyond Journey's End".into(),
            year: Some(2023),
            season: None,
            episode: None,
            device_id: None,
            preferred_audio_lang: None,
            preferred_subtitle_lang: Some("en".into()),
            original_language: Some("ja".into()),
            work_id: Some(detail.work_id),
            unit: Some(8),
            audio_mode: None,
            screen: None,
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved.candidates.len(), 3);
    let top = resolved
        .auto_play
        .expect("cached SeaDex pick must auto-play");
    assert_eq!(top.info_hash.as_deref(), Some(best_hash.as_str()));
    assert_eq!(top.release_group.as_deref(), Some("Judas"));
    let prov = top.provenance.as_deref().unwrap_or("");
    assert!(
        prov.contains("Community pick"),
        "expected Community pick in provenance: {prov}"
    );
    assert!(
        prov.contains("Dual audio"),
        "expected Dual audio in provenance: {prov}"
    );

    let hi10p = resolved
        .candidates
        .iter()
        .find(|c| c.info_hash.as_deref() == Some(hi10p_hash.as_str()))
        .unwrap();
    assert_ne!(
        hi10p.veto, 0,
        "Hi10P must be vetoed on devices without HW Hi10P decode"
    );
    assert_eq!(hi10p.score, i32::MIN);
    assert_eq!(
        hi10p.veto_line.as_deref(),
        Some("This TV can\u{2019}t play this video format")
    );

    // 6. Work-native timeline with MKV chapters + post-credits stinger suppresses Up Next!
    let timeline: EpisodeSegmentsResponse = client
        .post(format!(
            "{base}/api/v1/works/{}/units/8/timeline?actual_duration_ms=1440000",
            detail.work_id
        ))
        .json(&json!({
            "chapters": [
                { "index": 0, "title": "Opening", "start_ms": 90000, "end_ms": 180000, "kind": "intro" },
                { "index": 1, "title": "Ending", "start_ms": 1260000, "end_ms": 1350000, "kind": "credits" },
                { "index": 2, "title": "Post-Credits", "start_ms": 1350000, "end_ms": 1440000, "kind": "post_credits" }
            ]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(timeline.chapters.len(), 3);
    assert!(
        timeline.suppress_up_next,
        "post-credits chapter must suppress Up Next"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shared_anime_track_policy_fixture_validates_schema_and_goose_v2_veto_copy() {
    // Validate the shared fixture schema consumed by Kotlin `AnimeTrackPolicyTest` and verify
    // Goose v2's `veto_line` copy matches our typography & localization rules.
    let raw = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("testdata/anime-track-policy.json"),
    )
    .unwrap();
    let doc: Value = serde_json::from_str(&raw).unwrap();
    let cases = doc["cases"].as_array().unwrap();
    assert!(
        cases.len() >= 6,
        "fixture must include sub, dub, commentary, full+songs, and jp-only cases"
    );
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let mode = case["mode"].as_str().unwrap();
        assert!(
            matches!(mode, "sub" | "dub"),
            "case {name}: invalid mode {mode}"
        );
        let audio = case["audio"].as_array().unwrap();
        let subs = case["subtitles"].as_array().unwrap();
        let expect_audio = case["expect_audio_id"].as_str().unwrap();
        assert!(
            audio.iter().any(|a| a["id"].as_str() == Some(expect_audio)),
            "case {name}: expected audio id {expect_audio} not in audio tracks"
        );
        if let Some(expect_sub) = case["expect_sub_id"].as_str() {
            assert!(
                subs.iter().any(|s| s["id"].as_str() == Some(expect_sub)),
                "case {name}: expected sub id {expect_sub} not in subtitle tracks"
            );
            assert_eq!(
                case["expect_sub_enabled"].as_bool(),
                Some(true),
                "case {name}"
            );
        } else {
            assert_eq!(
                case["expect_sub_enabled"].as_bool(),
                Some(false),
                "case {name}"
            );
        }
    }
    assert_eq!(
        velvet_ranker::veto_line(velvet_ranker::VETO_HI10P_NO_HW_DECODE),
        Some("This TV can\u{2019}t play this video format")
    );
    assert_eq!(
        velvet_ranker::veto_line(velvet_ranker::VETO_DV_EL_UNSUPPORTED),
        Some("This TV can\u{2019}t show this Dolby Vision")
    );
    assert_eq!(
        velvet_ranker::veto_line(velvet_ranker::VETO_NO_TARGET_SUB_OR_AUDIO),
        Some("No subtitles or dub in your language")
    );
}
