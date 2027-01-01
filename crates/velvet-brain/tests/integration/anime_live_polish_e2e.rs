//! Live-testing polish (Fire TV + Linux Host), proven end to end through the real
//! `anilist.component.wasm` over a deterministic AniList mock, with no TMDb key:
//!
//! 1. A catalog row poisoned by the old `al:<id>` → TMDb fallback ("Love Me,
//!    Don't Go" cached under `al:154587`) is purged on startup and rebuilt from
//!    AniList; Continue Watching never carries the AniList id as a TMDb id.
//! 2. The Anime `Studios` tab exists on first boot (flagship roster), and a
//!    studio's first tap warms its works from AniList (`studio:<id>` lens) into
//!    real cards.
//! 3. Work units carry AniList `streamingEpisodes` titles and stills.
//! 4. A legacy TMDb anime (`anime:<tmdb>`) opens the AniList Franchise Spine
//!    via the crosswalk, its TMDb-era bookmark lands on the right unit, and an
//!    unmatched show 404s so the TV falls back to the legacy series view.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use velvet_brain::BrainState;
use velvet_brain::config::BrainConfig;
use velvet_plugins::{HttpTransport, OutboundRequest, OutboundResponse, SecretConfig};
use velvet_proto::anime::{AnimeDiscoveryCatalog, WorkDetailResponse, WorkUnitsResponse};
use velvet_proto::{ExternalIds, FeedPageResponse, MediaItem, MediaKind, WatchProgress};

use crate::plugin_components;

fn copy_component(dest_dir: &Path, group: &str, name: &str) -> bool {
    let source = match std::env::var_os("VELVET_PLUGIN_FIXTURES") {
        Some(root) if group != "pack" => {
            let path = PathBuf::from(root)
                .join(group)
                .join(format!("{name}.component.wasm"));
            if !path.is_file()
                && std::env::var("VELVET_SKIP_PLUGINS")
                    .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                && std::env::var_os("VELVET_REQUIRE_PLUGINS").is_none()
            {
                return false;
            }
            path
        }
        _ => match plugin_components::component(group, name) {
            Some(path) => path,
            None => return false,
        },
    };
    std::fs::copy(&source, dest_dir.join(format!("{name}.component.wasm")))
        .unwrap_or_else(|error| panic!("copy {}: {error}", source.display()));
    true
}

fn frieren() -> Value {
    json!({
        "id": 154587, "idMal": 52991, "format": "TV", "status": "FINISHED",
        "title": { "english": "Frieren: Beyond Journey's End", "romaji": "Sousou no Frieren", "native": "葬送のフリーレン" },
        "synonyms": [], "startDate": { "year": 2023 }, "season": "FALL", "seasonYear": 2023,
        "episodes": 28, "duration": 24, "nextAiringEpisode": null,
        "genres": ["Adventure", "Fantasy"], "tags": [], "averageScore": 91,
        "coverImage": { "extraLarge": "https://s4.anilist.co/file/anilistcdn/media/anime/cover/large/bx154587.jpg" },
        "bannerImage": "https://s4.anilist.co/file/anilistcdn/media/anime/banner/154587.jpg",
        "trailer": null,
        "studios": { "nodes": [{ "id": 11, "name": "Madhouse", "isAnimationStudio": true }] },
        "description": "An elf mage reflects on a ten-year journey."
    })
}

fn frieren_s2() -> Value {
    json!({
        "id": 182255, "idMal": 59978, "format": "TV", "status": "FINISHED",
        "title": { "english": "Frieren: Beyond Journey's End Season 2", "romaji": "Sousou no Frieren 2nd Season", "native": "葬送のフリーレン 第2期" },
        "synonyms": [], "startDate": { "year": 2026 }, "season": "WINTER", "seasonYear": 2026,
        "episodes": 10, "duration": 24, "nextAiringEpisode": null,
        "genres": ["Adventure", "Fantasy"], "tags": [], "averageScore": null,
        "coverImage": { "extraLarge": null }, "bannerImage": null, "trailer": null,
        "studios": { "nodes": [{ "id": 11, "name": "Madhouse", "isAnimationStudio": true }] }
    })
}

fn jujutsu() -> Value {
    json!({
        "id": 113415, "idMal": 40748, "format": "TV", "status": "FINISHED", "type": "ANIME", "isAdult": false,
        "title": { "english": "JUJUTSU KAISEN", "romaji": "Jujutsu Kaisen", "native": "呪術廻戦" },
        "synonyms": [], "startDate": { "year": 2020 }, "season": "FALL", "seasonYear": 2020,
        "episodes": 24, "duration": 24, "nextAiringEpisode": null,
        "genres": ["Action"], "tags": [], "averageScore": 86,
        "coverImage": { "extraLarge": null }, "bannerImage": null, "trailer": null,
        "studios": { "nodes": [{ "id": 569, "name": "MAPPA", "isAnimationStudio": true }] }
    })
}

#[derive(Clone)]
struct MockAniList;

impl HttpTransport for MockAniList {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        Box::pin(async move {
            let host = req.url.host_str().unwrap_or("");
            assert_eq!(
                host, "graphql.anilist.co",
                "no TMDb (or any other host) in this test"
            );
            let body: Value = serde_json::from_slice(req.body.as_deref().unwrap_or(b"{}")).unwrap();
            let q = body["query"].as_str().unwrap_or("");
            let id = body["variables"]["id"].as_u64();
            let payload = if q.contains("relations{") {
                let edges = if id == Some(154_587) {
                    json!([{ "relationType": "SEQUEL", "node": { "id": 182255, "idMal": 59978, "type": "ANIME", "format": "TV",
                        "title": { "english": "Frieren: Beyond Journey's End Season 2" } } }])
                } else {
                    json!([{ "relationType": "PREQUEL", "node": { "id": 154587, "idMal": 52991, "type": "ANIME", "format": "TV",
                        "title": { "english": "Frieren: Beyond Journey's End" } } }])
                };
                json!({ "data": { "Media": { "id": id, "idMal": 1, "format": "TV", "relations": { "edges": edges } } } })
            } else if q.contains("staff(") {
                json!({ "data": { "Media": { "id": id, "idMal": 1, "format": "TV",
                    "studios": { "edges": [{ "isMain": true, "node": { "id": 11, "name": "Madhouse", "isAnimationStudio": true } }] },
                    "staff": { "edges": [] } } } })
            } else if q.contains("streamingEpisodes") {
                json!({ "data": { "Media": { "id": id, "streamingEpisodes": [
                    { "title": "Episode 1 - The Journey's End", "thumbnail": "https://img1.ak.crunchyroll.com/i/f1.jpg" },
                    { "title": "Episode 2 - It Didn't Have to Be Magic...", "thumbnail": "https://img1.ak.crunchyroll.com/i/f2.jpg" }
                ] } } })
            } else if q.contains("Studio(id") {
                json!({ "data": { "Studio": { "name": "MAPPA", "media": {
                    "pageInfo": { "hasNextPage": false }, "nodes": [jujutsu()] } } } })
            } else if q.contains("id_in:$ids") {
                json!({ "data": { "Page": { "pageInfo": { "hasNextPage": false }, "media": [frieren(), frieren_s2()] } } })
            } else if q.contains("Media(") {
                let node = if id == Some(182_255) {
                    frieren_s2()
                } else {
                    frieren()
                };
                json!({ "data": { "Media": node } })
            } else {
                // Lenses and `search`: Frieren is the only hit.
                json!({ "data": { "Page": { "pageInfo": { "hasNextPage": false }, "media": [frieren()] } } })
            };
            Ok(OutboundResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(&payload).unwrap(),
            })
        })
    }
}

fn catalog_item(id: &str, title: &str, tmdb: Option<u64>, year: Option<u16>) -> MediaItem {
    serde_json::from_value(json!({
        "id": id, "ids": { "tmdb": tmdb, "imdb": null, "trakt": null }, "kind": "anime", "title": title,
        "year": year, "premiered": null, "overview": "", "rating": null, "mdblist_score": null,
        "runtime_mins": null, "certification": null, "director": null, "genres": [],
        "poster_path": "/api/v1/artwork/poster/poisoned.webp", "landscape_path": null,
        "backdrop_path": "/api/v1/artwork/backdrop/poisoned.webp", "clearlogo_path": null,
        "trailer_youtube_key": null,
        "palette": { "focus_rgb": [1, 2, 3], "ambient_rgb": [1, 2, 3], "on_focus_rgb": [1, 2, 3] },
        "progress": null
    }))
    .unwrap()
}

fn progress(
    media_id: &str,
    season: u16,
    episode: u16,
    percent: f32,
    watched: bool,
    mins_ago: i64,
) -> WatchProgress {
    WatchProgress {
        media_id: media_id.into(),
        kind: MediaKind::Anime,
        title: "Show".into(),
        season: Some(season),
        episode: Some(episode),
        position_secs: f64::from(percent) * 14.4,
        duration_secs: Some(1440.0),
        percent,
        watched,
        last_played: chrono::Utc::now() - chrono::Duration::minutes(mins_ago),
    }
}

async fn get_json<T: serde::de::DeserializeOwned>(client: &reqwest::Client, url: String) -> T {
    client
        .get(url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn live_polish_poison_heal_studios_episode_stills_and_tmdb_spine() {
    let dir = std::env::temp_dir().join(format!("velvet-anime-polish-{}", uuid::Uuid::new_v4()));
    let plugins_dir = dir.join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    if !copy_component(&plugins_dir, "dist", "anilist") {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let config = BrainConfig {
        data_dir: dir.clone(),
        plugins_dir,
        secrets_path: dir.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        segments_online: false,
        prewarm_artwork: false,
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new_with_plugin_transport(
            config,
            SecretConfig::default(),
            Arc::new(MockAniList),
        )
        .await
        .unwrap(),
    );

    // ---- 1. Poisoned `al:` catalog row self-heals on startup ----------------
    state
        .db
        .upsert_catalog_item(&catalog_item(
            "al:154587",
            "Love Me, Don't Go",
            Some(154_587),
            None,
        ))
        .await
        .unwrap();
    state
        .db
        .upsert_watch_progress(&progress("al:154587", 1, 3, 40.0, false, 30))
        .await
        .unwrap();
    state.initialize().await.unwrap();
    assert!(
        state
            .db
            .get_catalog_item("al:154587")
            .await
            .unwrap()
            .is_none(),
        "poisoned row purged"
    );
    state.hydrate_continue_watching_metadata().await;
    let healed = state
        .db
        .get_catalog_item("al:154587")
        .await
        .unwrap()
        .expect("rebuilt from AniList");
    assert_eq!(healed.title, "Frieren: Beyond Journey's End");
    assert_eq!(healed.ids.tmdb, None, "an AniList id is never a TMDb id");
    assert!(healed.work_id.is_some());
    assert!(
        !healed.poster_has_title,
        "raw AniList cover art is textless"
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = state.clone();
    tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, served).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    let home = state.home_snapshot().await.unwrap();
    let cw = home
        .rails
        .iter()
        .find(|r| r.id == "continue-anime")
        .unwrap();
    let card = cw
        .items
        .iter()
        .find(|i| i.id == "al:154587")
        .expect("native CW card");
    assert_eq!(card.title, "Frieren: Beyond Journey's End");
    assert_eq!(card.ids.tmdb, None);
    assert!(card.work_id.is_some());

    // ---- 2. Studios on first boot + warm-on-tap -----------------------------
    let disc: AnimeDiscoveryCatalog =
        get_json(&client, format!("{base}/api/v1/anime/discovery")).await;
    let studios: Vec<&str> = disc
        .categories
        .iter()
        .filter(|c| c.group == "studio")
        .map(|c| c.label.as_str())
        .collect();
    assert!(
        studios.contains(&"MAPPA") && studios.contains(&"CloverWorks"),
        "{studios:?}"
    );
    assert!(studios.len() <= 14, "{studios:?}");
    assert!(
        disc.categories
            .iter()
            .any(|c| c.id == "lens:studio:anilist:studio:6222"),
        "verified AniList id for CloverWorks"
    );
    let mappa: FeedPageResponse = get_json(
        &client,
        format!("{base}/api/v1/feed/lens:studio:anilist:studio:569?page=1"),
    )
    .await;
    assert_eq!(mappa.title, "MAPPA");
    assert_eq!(
        mappa.items.len(),
        1,
        "first tap warms the studio's works: {:?}",
        mappa.items
    );
    assert_eq!(mappa.items[0].id, "al:113415");
    assert_eq!(mappa.items[0].title, "JUJUTSU KAISEN");
    // Lens cards are persisted for instant Continue Watching metadata.
    assert!(
        state
            .db
            .get_catalog_item("al:113415")
            .await
            .unwrap()
            .is_some()
    );

    // ---- 3. Episode titles + stills from AniList streamingEpisodes ----------
    let work_id = healed.work_id.unwrap();
    let units: WorkUnitsResponse = get_json(
        &client,
        format!("{base}/api/v1/works/{work_id}/units?from=1&limit=5"),
    )
    .await;
    assert_eq!(units.units[0].title, "The Journey's End");
    assert_eq!(units.units[1].title, "It Didn't Have to Be Magic...");
    assert!(
        units.units[0]
            .still_path
            .as_deref()
            .is_some_and(|p| p.starts_with("/api/v1/artwork/landscape/"))
    );
    assert_eq!(
        units.units[2].title, "Episode 3",
        "no data degrades to the numeral slate"
    );
    assert!(units.units[2].still_path.is_none());

    // ---- 4. Legacy TMDb anime opens the AniList Franchise Spine -------------
    state
        .db
        .upsert_catalog_item(&catalog_item(
            "anime:209867",
            "Frieren: Beyond Journey's End",
            Some(209_867),
            Some(2023),
        ))
        .await
        .unwrap();
    // TMDb-era bookmark: S1E5 watched (newer than any native receipt).
    state
        .db
        .upsert_watch_progress(&progress("anime:209867", 1, 5, 96.0, true, 1))
        .await
        .unwrap();
    let spine: WorkDetailResponse = get_json(
        &client,
        format!("{base}/api/v1/works/by-media/anime:209867"),
    )
    .await;
    assert_eq!(
        spine.anilist_id,
        Some(154_587),
        "TMDb show resolved onto AniList"
    );
    assert_eq!(
        spine.spine.len(),
        2,
        "multi-cour spine, not TMDb's single lumped season"
    );
    assert_eq!(spine.spine[0].episode_count, Some(28));
    assert_eq!(spine.spine[1].episode_count, Some(10));
    assert_eq!(
        spine.next_up.as_ref().map(|n| (n.work_id, n.unit)),
        Some((spine.spine[0].work_id, 6))
    );
    assert!(
        spine.units[4].progress.as_ref().is_some_and(|p| p.watched),
        "TMDb S1E5 → cour 1 unit 5"
    );
    // Crosswalk links stay internal: a cour-relative unit is not TMDb numbering, so native
    // cards never expose the TMDb show id that stream resolve would scrape with.
    assert_eq!(spine.item.ids.tmdb, None);
    let units_after_link: WorkUnitsResponse = get_json(
        &client,
        format!(
            "{base}/api/v1/works/{}/units?from=1&limit=2",
            spine.spine[1].work_id
        ),
    )
    .await;
    assert_eq!(units_after_link.units.len(), 2);
    // The card itself now carries the work, so the TV opens the spine directly next time.
    let found = state
        .db
        .native_work_ids_for_media(&["anime:209867"])
        .await
        .unwrap();
    assert_eq!(found.get("anime:209867"), Some(&spine.spine[0].work_id));

    // One anime, one Continue Watching card: the newer legacy bookmark replaces the linked
    // native cour card instead of showing Frieren twice.
    state
        .db
        .upsert_watch_progress(&progress("anime:209867", 1, 6, 50.0, false, 0))
        .await
        .unwrap();
    let home = state.home_snapshot().await.unwrap();
    let cw = home
        .rails
        .iter()
        .find(|r| r.id == "continue-anime")
        .unwrap();
    let ids: Vec<&str> = cw.items.iter().map(|i| i.id.as_str()).collect();
    assert!(
        ids.contains(&"anime:209867") && !ids.contains(&"al:154587"),
        "{ids:?}"
    );
    let legacy_card = cw.items.iter().find(|i| i.id == "anime:209867").unwrap();
    assert_eq!(
        legacy_card.work_id,
        Some(spine.spine[0].work_id),
        "opens the spine directly"
    );
    let resumed: WorkDetailResponse = get_json(
        &client,
        format!("{base}/api/v1/works/{}", spine.spine[0].work_id),
    )
    .await;
    let next = resumed.next_up.expect("legacy resume point");
    assert_eq!(
        (next.unit, next.is_resume),
        (6, true),
        "TMDb S1E6 at 50% resumes cour 1 unit 6"
    );
    assert!(next.resume_secs > 600.0);

    // An unmatched TMDb show 404s, so the TV falls back to the legacy series view.
    state
        .db
        .upsert_catalog_item(&catalog_item(
            "anime:999",
            "Some Other Show",
            Some(999),
            Some(2011),
        ))
        .await
        .unwrap();
    let miss = client
        .get(format!("{base}/api/v1/works/by-media/anime:999"))
        .send()
        .await
        .unwrap();
    assert_eq!(miss.status(), reqwest::StatusCode::NOT_FOUND);

    let _ = ExternalIds::default();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Local TMDb double: `/search/tv`, `/tv/209867` (one flat 38-episode season,
/// Frieren's real layout) and `/tv/209867/season/1`.
async fn spawn_tmdb_double() -> String {
    use axum::extract::{Path as AxPath, Query};
    use axum::routing::get;
    use std::collections::HashMap;
    async fn search(Query(q): Query<HashMap<String, String>>) -> axum::Json<Value> {
        let query = q.get("query").cloned().unwrap_or_default();
        let results = if query.starts_with("Frieren") || query.starts_with("Sousou no Frieren") {
            json!([
                { "id": 209867, "name": "Frieren: Beyond Journey's End", "original_name": "葬送のフリーレン",
                  "first_air_date": "2023-09-29", "original_language": "ja", "origin_country": ["JP"], "genre_ids": [16, 10759] },
                { "id": 1, "name": "Frieren: Beyond Journey's End", "original_name": "Frieren",
                  "first_air_date": "2030-01-01", "original_language": "en", "origin_country": ["US"], "genre_ids": [18] }
            ])
        } else {
            json!([])
        };
        axum::Json(json!({ "page": 1, "results": results }))
    }
    async fn show(AxPath(id): AxPath<u64>) -> axum::Json<Value> {
        axum::Json(json!({
            "id": id, "name": "Frieren: Beyond Journey's End", "original_name": "葬送のフリーレン",
            "first_air_date": "2023-09-29", "status": "Ended", "in_production": false,
            "seasons": [{ "season_number": 1, "episode_count": 38, "name": "Season 1" }]
        }))
    }
    async fn season(AxPath((_id, season)): AxPath<(u64, u16)>) -> axum::Json<Value> {
        let episodes: Vec<Value> = (1..=38)
            .map(|n| json!({ "season_number": season, "episode_number": n, "name": format!("TMDb Title {n}"),
                             "overview": format!("Overview {n}"), "air_date": "2023-09-29", "runtime": 24,
                             "still_path": format!("/still{n}.jpg") }))
            .collect();
        axum::Json(json!({ "name": "Season 1", "air_date": "2023-09-29", "episodes": episodes }))
    }
    let app = axum::Router::new()
        .route("/search/tv", get(search))
        .route("/tv/{id}", get(show))
        .route("/tv/{id}/season/{season}", get(season));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn anilist_discovered_works_link_to_tmdb_and_partial_cour_resume_wins() {
    let dir = std::env::temp_dir().join(format!("velvet-anime-reverse-{}", uuid::Uuid::new_v4()));
    let plugins_dir = dir.join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    if !copy_component(&plugins_dir, "dist", "anilist") {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let tmdb_base = spawn_tmdb_double().await;
    let config = BrainConfig {
        data_dir: dir.clone(),
        plugins_dir,
        secrets_path: dir.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        segments_online: false,
        prewarm_artwork: false,
        tmdb_api_base: Some(tmdb_base),
        ..Default::default()
    };
    let secrets = SecretConfig {
        tmdb_api_key: Some("0123456789abcdef0123456789abcdef".into()),
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new_with_plugin_transport(config, secrets, Arc::new(MockAniList))
            .await
            .unwrap(),
    );
    state.initialize().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = state.clone();
    tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, served).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // Opening an AniList-discovered work links its TMDb show (reverse crosswalk).
    let detail: WorkDetailResponse =
        get_json(&client, format!("{base}/api/v1/works/by-media/al:154587")).await;
    assert_eq!(detail.spine.len(), 2);
    let (cour1, cour2) = (detail.spine[0].work_id, detail.spine[1].work_id);
    let links = state
        .db
        .aliases_for_external("tmdb", "tv", "209867")
        .await
        .unwrap();
    let mut spans: Vec<(i64, Option<u32>, Option<u32>)> = links
        .iter()
        .filter(|a| a.provenance == "crosswalk")
        .map(|a| {
            (
                a.work_id,
                a.span.and_then(|s| s.ep_start),
                a.span.and_then(|s| s.ep_end),
            )
        })
        .collect();
    spans.sort();
    assert_eq!(
        spans,
        vec![(cour1, Some(1), Some(28)), (cour2, Some(29), Some(38))],
        "flat TMDb season split by cour"
    );
    assert!(
        state
            .db
            .aliases_for_external("tmdb", "tv", "1")
            .await
            .unwrap()
            .is_empty(),
        "the non-anime same-title show is rejected"
    );
    // Episode titles and stills now come from TMDb, through the span.
    assert_eq!(detail.units[0].title, "TMDb Title 1");
    assert!(
        detail.units[0]
            .still_path
            .as_deref()
            .is_some_and(|p| p.starts_with("/api/v1/artwork/landscape/"))
    );
    assert_eq!(detail.units[0].overview, "Overview 1");
    let cour2_units: WorkUnitsResponse = get_json(
        &client,
        format!("{base}/api/v1/works/{cour2}/units?from=1&limit=3"),
    )
    .await;
    assert_eq!(
        cour2_units.units[1].title, "TMDb Title 30",
        "cour 2 episode 2 is TMDb S1E30"
    );
    // Rail labels stay distinct under the shared franchise title.
    assert_eq!(detail.spine[0].label.as_deref(), Some("Season 1"));
    assert_eq!(detail.spine[1].label.as_deref(), Some("Season 2"));
    assert_eq!(
        detail.spine[1].title, "Frieren: Beyond Journey's End Season 2",
        "full title kept"
    );

    // GPT's sequence: legacy S1E29 watched, legacy S1E30 partial, then Cour 2 E2
    // resumed natively and stopped midway. The spine must stay on Cour 2 E2.
    state
        .db
        .upsert_watch_progress(&progress("anime:209867", 1, 29, 97.0, true, 3))
        .await
        .unwrap();
    state
        .db
        .upsert_watch_progress(&progress("anime:209867", 1, 30, 50.0, false, 2))
        .await
        .unwrap();
    state
        .db
        .upsert_watch_progress(&progress("al:182255", 1, 2, 40.0, false, 1))
        .await
        .unwrap();
    let resumed: WorkDetailResponse =
        get_json(&client, format!("{base}/api/v1/works/{cour1}")).await;
    let next = resumed.next_up.expect("a resume target");
    assert_eq!((next.work_id, next.unit, next.is_resume), (cour2, 2, true));
    assert_eq!(resumed.active_work_id, cour2);
    assert!(
        (next.resume_secs - 40.0 * 14.4).abs() < 1.0,
        "native position wins: {}",
        next.resume_secs
    );
    // Opening by the legacy id lands on the same cour.
    let by_legacy: WorkDetailResponse = get_json(
        &client,
        format!("{base}/api/v1/works/by-media/anime:209867"),
    )
    .await;
    assert_eq!(by_legacy.active_work_id, cour2);

    let _ = std::fs::remove_dir_all(&dir);
}

type Part = (u64, &'static str, u32, u16, &'static str);

/// Hajime no Ippo as AniList has it: the TV seasons are joined by a special and
/// an OVA. `(id, format, episodes, year, title)`, each the sequel of the last.
const IPPO: [Part; 5] = [
    (263, "TV", 75, 2000, "Hajime no Ippo: The Fighting!"),
    (264, "SPECIAL", 1, 2003, "Hajime no Ippo: Champion Road"),
    (265, "OVA", 1, 2003, "Hajime no Ippo: Mashiba vs Kimura"),
    (5258, "TV", 26, 2009, "Hajime no Ippo: New Challenger"),
    (19647, "TV", 25, 2013, "Hajime no Ippo: Rising"),
];

/// Answers like AniList: two hops of relations and no more, and HTTP 400 for a
/// sort value its schema doesn't have.
struct MockChain {
    parts: Vec<Part>,
    asked: Arc<std::sync::Mutex<Vec<String>>>,
}

fn chain_relations(parts: &[Part], at: usize, hops: u32) -> Value {
    let edge = |kind: &str, to: usize| {
        let (id, format, _, _, title) = parts[to];
        json!({ "relationType": kind, "node": { "id": id, "idMal": id, "type": "ANIME", "format": format,
            "title": { "english": title, "romaji": title },
            "relations": { "edges": if hops > 1 { chain_relations(parts, to, hops - 1) } else { json!([]) } } } })
    };
    let mut edges = Vec::new();
    if at > 0 {
        edges.push(edge("PREQUEL", at - 1));
    }
    if at + 1 < parts.len() {
        edges.push(edge("SEQUEL", at + 1));
    }
    json!(edges)
}

fn chain_media((id, format, episodes, year, title): Part) -> Value {
    json!({ "id": id, "idMal": id, "format": format, "status": "FINISHED", "episodes": episodes,
        "title": { "english": title, "romaji": title, "native": null }, "synonyms": [],
        "startDate": { "year": year }, "season": "FALL", "seasonYear": year, "duration": 24,
        "genres": ["Sports"], "tags": [], "averageScore": 88, "popularity": 9000,
        "coverImage": { "extraLarge": null }, "bannerImage": null, "trailer": null })
}

impl HttpTransport for MockChain {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let body: Value = serde_json::from_slice(req.body.as_deref().unwrap_or(b"{}")).unwrap();
        let query = body["query"].as_str().unwrap_or_default().to_owned();
        self.asked.lock().unwrap().push(query.clone());
        let respond = |status: u16, body: Value| {
            Ok(OutboundResponse {
                status,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(&body).unwrap(),
            })
        };
        let at = |id: &Value| {
            self.parts
                .iter()
                .position(|part| Some(part.0) == id.as_u64())
        };
        let found = at(&body["variables"]["id"]);
        let answer = if query.contains("IS_MAIN") {
            respond(
                400,
                json!({ "errors": [{ "message": "Value \"IS_MAIN\" does not exist in \"StudioSort\" enum." }], "data": null }),
            )
        } else if query.contains("id_in:$ids") {
            let media: Vec<_> = body["variables"]["ids"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(at)
                .map(|at| chain_media(self.parts[at]))
                .collect();
            respond(
                200,
                json!({ "data": { "Page": { "pageInfo": { "hasNextPage": false }, "media": media } } }),
            )
        } else if let Some(at) = found {
            let (id, format, ..) = self.parts[at];
            let media = if query.contains("relations{") {
                json!({ "id": id, "idMal": id, "format": format,
                    "relations": { "edges": chain_relations(&self.parts, at, 2) } })
            } else if query.contains("staff(") {
                json!({ "id": id, "idMal": id, "format": format,
                    "studios": { "edges": [
                        { "isMain": false, "node": { "id": 102, "name": "VAP", "isAnimationStudio": true } },
                        { "isMain": true, "node": { "id": 11, "name": "Madhouse", "isAnimationStudio": true } }] },
                    "staff": { "edges": [] } })
            } else if query.contains("streamingEpisodes") {
                json!({ "id": id, "streamingEpisodes": [] })
            } else {
                chain_media(self.parts[at])
            };
            respond(200, json!({ "data": { "Media": media } }))
        } else {
            respond(
                200,
                json!({ "data": { "Page": { "pageInfo": { "hasNextPage": false }, "media": [] } } }),
            )
        };
        Box::pin(async move { answer })
    }
}

/// Opening the first season has to find the other two, once, and remember it.
#[tokio::test]
async fn seasons_behind_a_special_and_an_ova_join_the_franchise_in_one_open() {
    use axum::extract::Path as AxPath;
    use axum::routing::get;
    let dir = tempfile::tempdir().unwrap();
    let plugins_dir = dir.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    if !copy_component(&plugins_dir, "dist", "anilist") {
        return;
    }
    let tmdb = axum::Router::new()
        .route(
            "/search/tv",
            get(|| async {
                axum::Json(
                    json!({ "results": [{ "id": 42705, "name": "Hajime no Ippo: The Fighting!",
                    "original_name": "x", "first_air_date": "2000-10-04", "original_language": "ja",
                    "origin_country": ["JP"], "genre_ids": [16] }] }),
                )
            }),
        )
        .route(
            "/tv/{id}",
            get(|AxPath(id): AxPath<u64>| async move {
                axum::Json(json!({ "id": id, "name": "Hajime no Ippo: The Fighting!",
                    "first_air_date": "2000-10-04", "status": "Ended", "in_production": false,
                    "seasons": [{ "season_number": 1, "episode_count": 75 },
                        { "season_number": 2, "episode_count": 26 },
                        { "season_number": 3, "episode_count": 25 }] }))
            }),
        )
        .route(
            "/tv/{id}/season/{season}",
            get(|AxPath((_, season)): AxPath<(u64, u16)>| async move {
                axum::Json(
                    json!({ "episodes": [{ "season_number": season, "episode_number": 1,
                    "name": format!("Season {season} opener"), "air_date": "2000-10-04" }] }),
                )
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tmdb_base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, tmdb).await.unwrap() });
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let config = BrainConfig {
        data_dir: dir.path().join("data"),
        plugins_dir,
        secrets_path: dir.path().join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        segments_online: false,
        prewarm_artwork: false,
        tmdb_api_base: Some(tmdb_base),
        ..Default::default()
    };
    let secrets = SecretConfig {
        tmdb_api_key: Some("0123456789abcdef0123456789abcdef".into()),
        ..Default::default()
    };
    let transport = Arc::new(MockChain {
        parts: IPPO.to_vec(),
        asked: asked.clone(),
    });
    let state = Arc::new(
        BrainState::new_with_plugin_transport(config, secrets, transport)
            .await
            .unwrap(),
    );
    state.initialize().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = state.clone();
    tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, served).await;
    });
    let client = reqwest::Client::new();
    let open =
        || get_json::<WorkDetailResponse>(&client, format!("{base}/api/v1/works/by-media/al:263"));
    let detail = open().await;
    let ids: Vec<_> = detail.spine.iter().filter_map(|e| e.anilist_id).collect();
    assert_eq!(ids, [263, 264, 265, 5258, 19647]);
    let hydrated = state.db.kv_get("anime:work_hydrated:263").await.unwrap();
    assert!(hydrated.is_some(), "every stage of the hydration worked");
    let count = |part: &str| {
        let asked = asked.lock().unwrap();
        asked.iter().filter(|q| q.contains(part)).count()
    };
    // 263 shows 264 and 265, 265 shows 5258 and 19647, 19647 has no more.
    assert_eq!(count("relations{"), 3);
    let spans = async || {
        let mut spans: Vec<_> = state
            .db
            .aliases_for_external("tmdb", "tv", "42705")
            .await
            .unwrap()
            .into_iter()
            .filter_map(|a| Some((a.span?.season?, a.span?.ep_end?, a.work_id)))
            .collect();
        spans.sort_unstable();
        spans
    };
    let work = |at: usize| detail.spine[at].work_id;
    let all = vec![(1, 75, work(0)), (2, 26, work(3)), (3, 25, work(4))];
    assert_eq!(spans().await, all);
    let rising: WorkUnitsResponse =
        get_json(&client, format!("{base}/api/v1/works/{}/units", work(4))).await;
    assert_eq!(rising.units[0].title, "Season 3 opener");

    // The next open asks AniList for none of it again.
    let before = count("relations{") + count("staff(") + count("id_in:$ids");
    open().await;
    assert_eq!(
        count("relations{") + count("staff(") + count("id_in:$ids"),
        before
    );

    // Links laid before a season was known don't wait for their stamp to age.
    for alias in state
        .db
        .aliases_for_external("tmdb", "tv", "42705")
        .await
        .unwrap()
    {
        if alias.work_id != work(0) {
            state.db.delete_alias(alias.alias_id).await.unwrap();
        }
    }
    state
        .db
        .kv_set("anime:xwalk:cours:42705", &format!("{}:75:0", work(0)))
        .await
        .unwrap();
    open().await;
    assert_eq!(spans().await, all);
}

/// One call follows so much of a chain. What it couldn't ask about has to stay
/// due, not be taken for the end of the franchise.
#[tokio::test]
async fn a_chain_longer_than_one_call_follows_is_not_remembered_as_complete() {
    // The first page and six more list the relations of two parts each.
    for (length, complete) in [(14, true), (16, false)] {
        let dir = tempfile::tempdir().unwrap();
        let plugins_dir = dir.path().join("plugins");
        std::fs::create_dir_all(&plugins_dir).unwrap();
        if !copy_component(&plugins_dir, "dist", "anilist") {
            return;
        }
        let config = BrainConfig {
            data_dir: dir.path().join("data"),
            plugins_dir,
            secrets_path: dir.path().join("secrets.toml"),
            enable_mdns: Some(false),
            require_auth: false,
            ..Default::default()
        };
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let transport = Arc::new(MockChain {
            parts: (1..=length)
                .map(|n| (n, "TV", 12, 2000 + n as u16, "Long Story"))
                .collect(),
            asked: asked.clone(),
        });
        let state =
            BrainState::new_with_plugin_transport(config, SecretConfig::default(), transport)
                .await
                .unwrap();
        state.initialize().await.unwrap();
        let work = velvet_brain::anime::hydrate_anilist_work(&state, 1).await;
        assert!(work.is_some());
        let pages = {
            let asked = asked.lock().unwrap();
            asked.iter().filter(|q| q.contains("relations{")).count()
        };
        assert_eq!(pages, 7);
        let stamp = state.db.kv_get("anime:work_hydrated:1").await.unwrap();
        assert_eq!(stamp.is_some(), complete, "{length}");
    }
}

const HASH_PACK: &str = "cccccccccccccccccccccccccccccccccccccccc";

/// Torrentio finds one 38-episode pack for `tt22248376:1:30`; Premiumize
/// reports it cached and serves its files `Frieren.S01E01..S01E38`.
#[derive(Clone)]
struct PackTransport;

impl HttpTransport for PackTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        Box::pin(async move {
            let host = req.url.host_str().unwrap_or_default().to_string();
            let path = req.url.path().to_string();
            let json_resp = |body: Value| OutboundResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(&body).unwrap(),
            };
            if host.contains("torrentio") || host == "streams.velvet.test" {
                let streams = if path.contains("tt22248376:1:30") {
                    json!([{
                        "name": "Torrentio\n1080p",
                        "title": "Frieren.S01.1080p.WEB-DL.AAC.2.0.H.264\n👤 120 💾 38.0 GB ⚙️ Pack",
                        "infoHash": HASH_PACK,
                        "fileIdx": 29,
                        "behaviorHints": { "filename": "Frieren.S01E30.1080p.WEB-DL.mkv" }
                    }])
                } else {
                    json!([])
                };
                return Ok(json_resp(json!({ "streams": streams })));
            }
            if host == "www.premiumize.me" && path == "/api/cache/check" {
                let count = req
                    .url
                    .query_pairs()
                    .filter(|(k, _)| k == "items[]")
                    .count()
                    .max(1);
                return Ok(json_resp(
                    json!({ "status": "success", "response": vec![true; count] }),
                ));
            }
            if host == "www.premiumize.me" && path == "/api/transfer/directdl" {
                let content: Vec<Value> = (1..=38)
                    .map(|n| {
                        json!({
                            "path": format!("Frieren.S01/Frieren.S01E{n:02}.1080p.WEB-DL.mkv"),
                            "size": 1_000_000_000u64 + n,
                            "link": format!("https://cdn.example.com/frieren-s01e{n:02}.mkv"),
                        })
                    })
                    .collect();
                return Ok(json_resp(
                    json!({ "status": "success", "content": content }),
                ));
            }
            Ok(OutboundResponse {
                status: 404,
                headers: vec![],
                body: b"{}".to_vec(),
            })
        })
    }
}

#[tokio::test]
async fn native_cour_plays_pick_the_show_numbered_file_from_imdb_packs() {
    native_cour_playback_with(false).await;
}

#[tokio::test]
async fn pack_native_cour_plays_pick_the_show_numbered_file_from_imdb_packs() {
    native_cour_playback_with(true).await;
}

async fn native_cour_playback_with(pack: bool) {
    use velvet_proto::AliasSpan;
    use velvet_proto::works::{
        EdgeKind, EntityAlias, EntityEdge, EntityKind, WorkDomain, WorkRecord,
    };
    use velvet_proto::{StreamResolveRequest, StreamResolveResponse};
    let dir = std::env::temp_dir().join(format!("velvet-anime-pack-{}", uuid::Uuid::new_v4()));
    let plugins_dir = dir.join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    let components = if pack {
        [("pack", "torrentio"), ("pack", "premiumize")]
    } else {
        [
            ("dist-test", "scraper-v1-fixture"),
            ("dist-test", "debrid-v1-fixture"),
        ]
    };
    for (group, name) in components {
        if !copy_component(&plugins_dir, group, name) {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
    }
    let config = BrainConfig {
        data_dir: dir.clone(),
        plugins_dir,
        secrets_path: dir.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        segments_online: false,
        prewarm_artwork: false,
        ..Default::default()
    };
    let secrets = SecretConfig {
        premiumize_api_key: Some("pm-secret-test-key-123456".into()),
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new_with_plugin_transport(config, secrets, Arc::new(PackTransport))
            .await
            .unwrap(),
    );

    // Frieren: two cours crosswalk-linked to TMDb 209867's flat 38-episode season.
    let mut c1 = WorkRecord::new(
        EntityKind::Cour,
        WorkDomain::Anime,
        "Frieren: Beyond Journey's End",
    );
    c1.episode_count = Some(28);
    let mut c2 = WorkRecord::new(
        EntityKind::Cour,
        WorkDomain::Anime,
        "Frieren: Beyond Journey's End Season 2",
    );
    c2.episode_count = Some(10);
    let cour1 = state.db.create_work(&c1).await.unwrap();
    let cour2 = state.db.create_work(&c2).await.unwrap();
    state
        .db
        .upsert_alias(&EntityAlias::new("anilist", "anime", "154587", cour1))
        .await
        .unwrap();
    state
        .db
        .upsert_alias(&EntityAlias::new("anilist", "anime", "182255", cour2))
        .await
        .unwrap();
    state
        .db
        .upsert_edge(&EntityEdge::between_works(cour2, EdgeKind::SequelTo, cour1))
        .await
        .unwrap();
    for (wid, start, end) in [(cour1, 1, 28), (cour2, 29, 38)] {
        let mut a = EntityAlias::new("tmdb", "tv", "209867", wid);
        a.provenance = "crosswalk".into();
        a.span = Some(AliasSpan {
            season: Some(1),
            ep_start: Some(start),
            ep_end: Some(end),
            work_ep_start: Some(1),
        });
        state.db.upsert_alias(&a).await.unwrap();
    }
    let mut show = catalog_item(
        "anime:209867",
        "Frieren: Beyond Journey's End",
        Some(209_867),
        Some(2023),
    );
    show.ids.imdb = Some("tt22248376".into());
    state.db.upsert_catalog_item(&show).await.unwrap();
    // Cinemeta agrees with TMDb (no remap); cached so the test never leaves the machine.
    let cinemeta: Vec<Value> = (1..=38).map(|e| json!({ "s": 1, "e": e })).collect();
    state
        .db
        .kv_set(
            "cinemeta:series:tt22248376",
            &serde_json::to_string(&cinemeta).unwrap(),
        )
        .await
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = state.clone();
    tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, served).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // Cour 2 episode 2 natively: Torrentio is asked for TMDb/IMDb S01E30.
    let resolved: StreamResolveResponse = client
        .post(format!("{base}/api/v1/streams/resolve"))
        .json(&StreamResolveRequest {
            media_id: "al:182255".into(),
            ids: ExternalIds::default(),
            kind: MediaKind::Anime,
            title: "Frieren: Beyond Journey's End Season 2".into(),
            year: Some(2026),
            season: Some(1),
            episode: Some(2),
            device_id: None,
            preferred_audio_lang: None,
            preferred_subtitle_lang: None,
            original_language: Some("ja".into()),
            work_id: Some(cour2),
            unit: Some(2),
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
    let pick = resolved
        .candidates
        .iter()
        .find(|c| c.info_hash.as_deref() == Some(HASH_PACK))
        .expect("the pack was found at S01E30");

    // Playing it selects S01E30 from the pack, never S01E02.
    let play: Value = client
        .post(format!("{base}/api/v1/streams/play"))
        .json(&json!({
            "stream_id": pick.id,
            "info_hash": HASH_PACK,
            "file_idx": pick.file_idx,
            "debrid_provider": "premiumize",
            "media_id": "al:182255",
            "season": 1,
            "episode": 2,
            "unit": 2,
            "candidate": pick,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        play["direct_url"], "https://cdn.example.com/frieren-s01e30.mkv",
        "{play}"
    );

    // A hash with no recorded numbering for this unit (another cour, or a play after a
    // restart) tries the cour-local file first: cour 1 episode 2 is S01E02 either way.
    let cour1_play: Value = client
        .post(format!("{base}/api/v1/streams/play"))
        .json(&json!({
            "info_hash": HASH_PACK,
            "debrid_provider": "premiumize",
            "media_id": "al:154587",
            "season": 1,
            "episode": 2,
            "unit": 2,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        cour1_play["direct_url"],
        "https://cdn.example.com/frieren-s01e02.mkv"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
