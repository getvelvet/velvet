//! Wave 3A end to end over a deterministic TMDb double (no plugins, no key
//! leaves the machine): a Detail open hydrates one title's crew/collection
//! graph, the strip keeps four high-signal connections in fixed order,
//! recall jumps from "villeneuve" to his Connection Wall locally, walls
//! merge local works with the provider filmography (newest first) or the
//! collection (release order) with watched status, and Tonight's lenses
//! carry exact runtimes, directors, miniseries run facts and per-TV
//! "4K ready".

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::net::TcpListener;
use velvet_brain::BrainState;
use velvet_brain::config::BrainConfig;
use velvet_plugins::SecretConfig;
use velvet_proto::{
    ConnectionRole, ConnectionWall, FeedPageResponse, MediaKind, RecallResponse, SeriesRun,
    WatchProgress, WorkConnection,
};

fn film(id: u64, title: &str, date: &str, runtime: u16) -> Value {
    json!({
        "id": id, "title": title, "original_title": title, "release_date": date, "runtime": runtime,
        "imdb_id": format!("tt{id}"), "original_language": "en", "overview": format!("{title} overview"),
        "poster_path": format!("/{id}.jpg"), "backdrop_path": format!("/{id}b.jpg"),
        "genres": [{ "id": 878, "name": "Science Fiction" }], "vote_average": 8.1
    })
}

fn movie_graph(id: u64) -> Value {
    let villeneuve = json!({ "id": 137427, "name": "Denis Villeneuve", "job": "Director" });
    let zimmer = json!({ "id": 947, "name": "Hans Zimmer", "job": "Original Music Composer" });
    let mut base = match id {
        329865 => film(id, "Arrival", "2016-11-10", 116),
        438631 => film(id, "Dune", "2021-09-15", 155),
        693134 => film(id, "Dune: Part Two", "2024-02-27", 167),
        _ => return json!({ "id": id, "title": "Unknown", "poster_path": "/u.jpg" }),
    };
    let dune = id != 329865;
    base["production_companies"] = if dune {
        json!([{ "id": 923, "name": "Legendary Pictures" }])
    } else {
        json!([{ "id": 7, "name": "FilmNation" }])
    };
    base["belongs_to_collection"] = if dune {
        json!({ "id": 726871, "name": "Dune Collection" })
    } else {
        Value::Null
    };
    base["credits"] =
        json!({ "crew": if dune { json!([villeneuve, zimmer]) } else { json!([villeneuve]) } });
    base
}

fn crew(id: u64, title: &str, date: &str, job: &str) -> Value {
    json!({ "id": id, "media_type": "movie", "title": title, "release_date": date, "job": job,
            "poster_path": format!("/{id}.jpg"), "vote_count": 1000, "original_language": "en" })
}

async fn spawn_tmdb_double() -> String {
    use axum::extract::{Path as AxPath, Query};
    use axum::routing::get;
    use std::collections::HashMap;

    async fn movie(AxPath(id): AxPath<u64>) -> axum::Json<Value> {
        axum::Json(movie_graph(id))
    }
    async fn person(AxPath(id): AxPath<u64>) -> axum::Json<Value> {
        let crew = match id {
            137427 => json!([
                crew(693134, "Dune: Part Two", "2024-02-27", "Director"),
                crew(438631, "Dune", "2021-09-15", "Director"),
                crew(335984, "Blade Runner 2049", "2017-10-04", "Director"),
                crew(329865, "Arrival", "2016-11-10", "Director"),
                crew(273481, "Sicario", "2015-09-17", "Director"),
                crew(146233, "Prisoners", "2013-09-19", "Director"),
                crew(146233, "Prisoners", "2013-09-19", "Director"),
                crew(999001, "Dune Messiah", "2031-12-18", "Director"),
                crew(273481, "Sicario", "2015-09-17", "Executive Producer"),
            ]),
            947 => json!([
                crew(
                    693134,
                    "Dune: Part Two",
                    "2024-02-27",
                    "Original Music Composer"
                ),
                crew(438631, "Dune", "2021-09-15", "Original Music Composer"),
                crew(
                    155,
                    "The Dark Knight",
                    "2008-07-16",
                    "Original Music Composer"
                ),
            ]),
            _ => json!([]),
        };
        axum::Json(json!({ "cast": [], "crew": crew }))
    }
    async fn collection(AxPath(id): AxPath<u64>) -> axum::Json<Value> {
        axum::Json(json!({
            "id": id, "name": "Dune Collection",
            "parts": [
                { "id": 693134, "title": "Dune: Part Two", "release_date": "2024-02-27", "poster_path": "/693134.jpg" },
                { "id": 999002, "title": "Dune: Part Three", "release_date": "", "poster_path": "/999002.jpg" },
                { "id": 438631, "title": "Dune", "release_date": "2021-09-15", "poster_path": "/438631.jpg" }
            ]
        }))
    }
    async fn discover_movie(Query(q): Query<HashMap<String, String>>) -> axum::Json<Value> {
        let results = if q.contains_key("with_runtime.lte") {
            json!([{ "id": 329865 }, { "id": 693134 }, { "id": 424242 }])
        } else if q.get("with_companies").map(String::as_str) == Some("923") {
            json!([
                { "id": 693134, "title": "Dune: Part Two", "release_date": "2024-02-27", "poster_path": "/693134.jpg" },
                { "id": 438631, "title": "Dune", "release_date": "2021-09-15", "poster_path": "/438631.jpg" },
                { "id": 1234, "title": "Godzilla x Kong", "release_date": "2024-03-27", "poster_path": "/1234.jpg" }
            ])
        } else {
            json!([])
        };
        let total = results.as_array().map_or(0, Vec::len);
        axum::Json(
            json!({ "page": 1, "results": results, "total_pages": 1, "total_results": total }),
        )
    }
    async fn discover_tv(Query(q): Query<HashMap<String, String>>) -> axum::Json<Value> {
        let results = if q.get("with_type").map(String::as_str) == Some("2") {
            json!([
                { "id": 87108, "original_language": "en", "genre_ids": [18] },
                { "id": 5000, "original_language": "ja", "genre_ids": [16] }
            ])
        } else {
            json!([])
        };
        axum::Json(json!({ "page": 1, "results": results, "total_pages": 1, "total_results": 2 }))
    }
    async fn tv(AxPath(id): AxPath<u64>) -> axum::Json<Value> {
        axum::Json(json!({
            "id": id, "name": "Chernobyl", "original_name": "Chernobyl", "first_air_date": "2019-05-06",
            "last_air_date": "2019-06-03", "status": "Ended", "number_of_episodes": 5, "number_of_seasons": 1,
            "episode_run_time": [], "original_language": "en", "poster_path": "/c.jpg",
            "created_by": [{ "id": 9, "name": "Craig Mazin" }], "networks": [{ "id": 49, "name": "HBO" }],
            "aggregate_credits": { "crew": [] }, "external_ids": { "imdb_id": "tt7366338" }
        }))
    }
    async fn season(AxPath((_id, _s)): AxPath<(u64, u16)>) -> axum::Json<Value> {
        let runtimes = [60, 65, 65, 67, 72];
        let episodes: Vec<Value> = runtimes.iter().map(|r| json!({ "runtime": r })).collect();
        axum::Json(json!({ "episodes": episodes }))
    }
    let app = axum::Router::new()
        .route("/movie/{id}", get(movie))
        .route("/person/{id}/combined_credits", get(person))
        .route("/collection/{id}", get(collection))
        .route("/discover/movie", get(discover_movie))
        .route("/discover/tv", get(discover_tv))
        .route("/tv/{id}", get(tv))
        .route("/tv/{id}/season/{season}", get(season));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// A TMDb double whose Dune detail lookup fails (503) while `fail` is set.
async fn spawn_flaky_tmdb_double(fail: Arc<std::sync::atomic::AtomicBool>) -> String {
    use axum::extract::{Path as AxPath, State as AxState};
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use std::sync::atomic::{AtomicBool, Ordering};

    async fn movie(AxState(fail): AxState<Arc<AtomicBool>>, AxPath(id): AxPath<u64>) -> Response {
        if id == 438631 && fail.load(Ordering::SeqCst) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        axum::Json(movie_graph(id)).into_response()
    }
    async fn discover_movie() -> axum::Json<Value> {
        axum::Json(json!({
            "page": 1, "results": [{ "id": 329865 }, { "id": 438631 }],
            "total_pages": 1, "total_results": 2
        }))
    }
    let app = axum::Router::new()
        .route("/movie/{id}", get(movie))
        .route("/discover/movie", get(discover_movie))
        .with_state(fail);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn a_tonight_page_degraded_by_provider_failures_is_served_but_never_cached() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = std::env::temp_dir().join(format!("velvet-wave3a-flaky-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("plugins")).unwrap();
    let fail = Arc::new(AtomicBool::new(true));
    let config = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.clone(),
        plugins_dir: dir.join("plugins"),
        secrets_path: dir.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        segments_online: false,
        prewarm_artwork: false,
        tmdb_api_base: Some(spawn_flaky_tmdb_double(fail.clone()).await),
        ..Default::default()
    };
    let secrets = SecretConfig {
        tmdb_api_key: Some("0123456789abcdef0123456789abcdef".into()),
        ..Default::default()
    };
    let state = Arc::new(BrainState::new(config, secrets).await.unwrap());
    state.initialize().await.unwrap();
    let feed = "tonight:fits:movies:180";
    let cache_key = "tonight:v1:fits:180:1";
    let ids = |page: &FeedPageResponse| page.items.iter().map(|i| i.id.clone()).collect::<Vec<_>>();

    // Dune's detail lookup fails: Arrival is served, but the thin page is not pinned.
    let degraded = velvet_brain::tonight::fetch_tonight_feed(&state, feed, 1)
        .await
        .unwrap();
    assert_eq!(ids(&degraded), ["movie:329865"]);
    assert!(
        state
            .db
            .kv_get_with_updated_at(cache_key)
            .await
            .unwrap()
            .is_none(),
        "a degraded page never reaches the six-hour cache"
    );

    // TMDb recovers: the next request rebuilds the full page and caches it.
    fail.store(false, Ordering::SeqCst);
    let healthy = velvet_brain::tonight::fetch_tonight_feed(&state, feed, 1)
        .await
        .unwrap();
    assert_eq!(ids(&healthy), ["movie:329865", "movie:438631"]);
    assert!(
        state
            .db
            .kv_get_with_updated_at(cache_key)
            .await
            .unwrap()
            .is_some()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

async fn get_json<T: serde::de::DeserializeOwned>(client: &reqwest::Client, url: String) -> T {
    let res = client.get(&url).send().await.unwrap();
    assert!(res.status().is_success(), "{url} -> {}", res.status());
    res.json().await.unwrap()
}

#[tokio::test]
async fn detail_strip_recall_walls_and_tonight_lenses_end_to_end() {
    let dir = std::env::temp_dir().join(format!("velvet-wave3a-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("plugins")).unwrap();
    let config = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.clone(),
        plugins_dir: dir.join("plugins"),
        secrets_path: dir.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        segments_online: false,
        prewarm_artwork: false,
        tmdb_api_base: Some(spawn_tmdb_double().await),
        ..Default::default()
    };
    let secrets = SecretConfig {
        tmdb_api_key: Some("0123456789abcdef0123456789abcdef".into()),
        ..Default::default()
    };
    let state = Arc::new(BrainState::new(config, secrets).await.unwrap());
    state.initialize().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = state.clone();
    tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, served).await;
    });
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // 1. Detail strip: four high-signal connections in fixed order, counts
    //    lifted by the provider so a first view is never thinned to nothing.
    let strip: Vec<WorkConnection> = get_json(
        &client,
        format!("{base}/api/v1/media/movie:693134/connections"),
    )
    .await;
    let got: Vec<(ConnectionRole, &str, &str, u32)> = strip
        .iter()
        .map(|c| (c.role, c.caption.as_str(), c.name.as_str(), c.titles))
        .collect();
    assert_eq!(
        got,
        [
            (
                ConnectionRole::DirectedBy,
                "DIRECTED BY",
                "Denis Villeneuve",
                6
            ),
            (ConnectionRole::ScoredBy, "MUSIC BY", "Hans Zimmer", 3),
            (
                ConnectionRole::ProducedBy,
                "STUDIO",
                "Legendary Pictures",
                3
            ),
            (ConnectionRole::InCollection, "PART OF", "Dune", 3),
        ]
    );
    // Arrival: its studio has one provider title, so it is dropped.
    let arrival: Vec<WorkConnection> = get_json(
        &client,
        format!("{base}/api/v1/media/movie:329865/connections"),
    )
    .await;
    assert_eq!(
        arrival.iter().map(|c| c.role).collect::<Vec<_>>(),
        [ConnectionRole::DirectedBy]
    );

    // 2. Recall: "villeneuve" jumps to his wall from the local graph alone.
    let recall: RecallResponse =
        get_json(&client, format!("{base}/api/v1/recall?q=villeneuve")).await;
    assert_eq!(
        recall.entities[0].label,
        "Director \u{b7} Denis Villeneuve \u{2014} 6 titles"
    );
    assert_eq!(recall.entities[0].id, "tmdb:person:137427");
    let ids: Vec<&str> = recall.works.iter().map(|w| w.id.as_str()).collect();
    assert_eq!(
        ids,
        ["movie:693134", "movie:329865"],
        "his local films, newest first"
    );
    // Debug builds share noisy CI VMs: only catch gross regressions there.
    let recall_budget_us = if cfg!(debug_assertions) {
        1_000_000
    } else {
        50_000
    };
    assert!(
        recall.elapsed_us < recall_budget_us,
        "recall took {}us (budget {}us)",
        recall.elapsed_us,
        recall_budget_us
    );
    let by_title: RecallResponse = get_json(&client, format!("{base}/api/v1/recall?q=dune")).await;
    assert_eq!(by_title.works[0].id, "movie:693134");
    assert_eq!(by_title.entities[0].label, "Collection \u{b7} Dune");
    let zimmer: RecallResponse =
        get_json(&client, format!("{base}/api/v1/recall?q=hans%20z")).await;
    assert_eq!(zimmer.entities[0].role, ConnectionRole::ScoredBy);
    // Recall stored the cards; the detail payload carries the same strip
    // (additive field).
    let detail: Value = get_json(&client, format!("{base}/api/v1/media/movie:693134")).await;
    assert_eq!(detail["connections"].as_array().map(Vec::len), Some(4));

    // 3. Walls. Local half first (instant), then merged with the provider.
    state
        .db
        .upsert_watch_progress(&WatchProgress {
            media_id: "movie:329865".into(),
            kind: MediaKind::Movie,
            title: "Arrival".into(),
            season: None,
            episode: None,
            position_secs: 6900.0,
            duration_secs: Some(6960.0),
            percent: 99.0,
            watched: true,
            last_played: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let local: ConnectionWall = get_json(
        &client,
        format!("{base}/api/v1/connections/person/tmdb:person:137427?local=1"),
    )
    .await;
    assert!(!local.enriched);
    assert_eq!(local.items.len(), 2);
    assert_eq!(
        (local.role_caption.as_str(), local.name.as_str()),
        ("DIRECTOR", "Denis Villeneuve")
    );
    let wall: ConnectionWall = get_json(
        &client,
        format!("{base}/api/v1/connections/person/tmdb:person:137427"),
    )
    .await;
    assert!(wall.enriched);
    let order: Vec<Option<u16>> = wall.items.iter().map(|i| i.year).collect();
    assert_eq!(
        order,
        [
            Some(2024),
            Some(2021),
            Some(2017),
            Some(2016),
            Some(2015),
            Some(2013)
        ],
        "newest first, no announced films"
    );
    assert_eq!((wall.total, wall.watched), (6, 1));
    assert_eq!(wall.summary, "6 films \u{b7} 1 watched");
    let arrival = wall.items.iter().find(|i| i.id == "movie:329865").unwrap();
    assert!(arrival.progress.as_ref().is_some_and(|p| p.watched));

    // Marking a film watched from the wall (no playback) counts at once;
    // unmarking takes it back out.
    for (watched, expected) in [(true, 2), (false, 1)] {
        let marked: Value = client
            .post(format!("{base}/api/v1/watched"))
            .json(
                &json!({ "media_id": "movie:438631", "kind": "movie", "title": "Dune",
                           "watched": watched, "scope": "title" }),
            )
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            marked,
            json!({ "ok": true, "watched": watched, "updated": 1 })
        );
        let wall: ConnectionWall = get_json(
            &client,
            format!("{base}/api/v1/connections/person/tmdb:person:137427"),
        )
        .await;
        assert_eq!(wall.watched, expected, "marked watched = {watched}");
        let dune = wall.items.iter().find(|i| i.id == "movie:438631").unwrap();
        assert_eq!(dune.progress.as_ref().is_some_and(|p| p.watched), watched);
    }

    let dune: ConnectionWall = get_json(
        &client,
        format!("{base}/api/v1/connections/collection/tmdb:collection:726871"),
    )
    .await;
    let titles: Vec<&str> = dune.items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(
        titles,
        ["Dune", "Dune: Part Two", "Dune: Part Three"],
        "release order, undated last"
    );
    assert_eq!(
        (dune.role, dune.name.as_str()),
        (ConnectionRole::InCollection, "Dune")
    );

    let bad = client
        .get(format!("{base}/api/v1/connections/work/1"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), reqwest::StatusCode::BAD_REQUEST);
    let missing = client
        .get(format!(
            "{base}/api/v1/connections/person/anilist:staff:42?local=1"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    // Kind, id prefix and role must agree before any provider is asked.
    for mismatch in [
        "person/tmdb:company:923?role=directed_by",
        "studio/tmdb:person:137427?role=produced_by",
        "collection/tmdb:collection:726871?role=directed_by",
        "person/tmdb:person:abc",
    ] {
        let res = client
            .get(format!("{base}/api/v1/connections/{mismatch}"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::BAD_REQUEST, "{mismatch}");
    }

    // 4. Tonight: exact runtimes that fit, directors, and per-TV "4K ready".
    state
        .prints
        .record("tv-1", "movie:329865", true, std::time::Instant::now());
    let fits: FeedPageResponse = get_json(
        &client,
        format!("{base}/api/v1/feed/tonight:fits:movies:120?device=tv-1"),
    )
    .await;
    assert_eq!(
        fits.items.len(),
        1,
        "Dune: Part Two runs 2h 47m; unknown runtimes drop"
    );
    let row = &fits.items[0];
    assert_eq!(
        (
            row.id.as_str(),
            row.runtime_mins,
            row.director.as_deref(),
            row.print_ready.as_deref()
        ),
        (
            "movie:329865",
            Some(116),
            Some("Denis Villeneuve"),
            Some("4K ready")
        )
    );
    let other_tv: FeedPageResponse = get_json(
        &client,
        format!("{base}/api/v1/feed/tonight:fits:movies:120?device=tv-2"),
    )
    .await;
    assert_eq!(
        other_tv.items[0].print_ready, None,
        "only the TV with the verified print"
    );

    let mini: FeedPageResponse =
        get_json(&client, format!("{base}/api/v1/feed/tonight:miniseries:tv")).await;
    assert_eq!(mini.items.len(), 1, "anime keeps lens:short_runs");
    assert_eq!(
        mini.items[0].run,
        Some(SeriesRun {
            episodes: 5,
            total_mins: 329,
            finished_year: Some(2019)
        })
    );
    assert_eq!(mini.title, "One-Weekend Miniseries");

    // 5. The time lenses lead the Lists strip.
    let catalog: Value = get_json(&client, format!("{base}/api/v1/discovery")).await;
    let movie_lists: Vec<&str> = catalog["categories"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["section"] == "movies" && c["group"] == "list")
        .filter_map(|c| c["id"].as_str())
        .take(2)
        .collect();
    assert_eq!(
        movie_lists,
        ["tonight:ends_before:movies", "tonight:under95:movies"]
    );

    let _ = std::fs::remove_dir_all(&dir);
}
