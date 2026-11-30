//! End-to-end Brain HTTP composition test spanning:
//!   POST /api/v1/streams/resolve
//!     -> real compiled MoonBit Wasm scraper (`torrentio`) via deterministic MockTransport
//!     -> real compiled MoonBit Wasm debrid (`premiumize`) cache check
//!     -> Goose C ranker (`velvet-ranker`) optical-SPDIF scoring + `auto_play` selection
//!   POST /api/v1/streams/play
//!     -> real compiled MoonBit Wasm debrid resolution -> playable CDN URL
//!
//! Fails by default when `plugins/dist/` has not been built; set `VELVET_SKIP_PLUGINS=1`
//! to explicitly opt out locally.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::json;
use velvet_brain::BrainState;
use velvet_brain::config::BrainConfig;
use velvet_plugins::{HttpTransport, OutboundRequest, OutboundResponse, SecretConfig};
use velvet_proto::{
    DeviceProfile, ExternalIds, MediaKind, OpticalAudioBadge, StreamResolveRequest,
    StreamResolveResponse,
};

const HASH_OPTICAL: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_HEAVY: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct StaticTransport;

impl HttpTransport for StaticTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let host = req.url.host_str().unwrap_or_default().to_owned();
        let path = req.url.path().to_owned();
        let query = req.url.query().unwrap_or_default().to_owned();
        Box::pin(async move {
            let body = if host.contains("torrentio") && path.contains("/stream/movie/tt0133093") {
                json!({
                    "streams": [
                        {
                            "name": "Torrentio\n4k",
                            "title": "The.Matrix.1999.2160p.UHD.BluRay.REMUX.DV.HEVC.TrueHD.7.1\n👤 90 💾 62.0 GB ⚙️ RARBG",
                            "infoHash": HASH_HEAVY,
                            "fileIdx": 0,
                            "behaviorHints": {
                                "filename": "The.Matrix.1999.2160p.REMUX.TrueHD.7.1.mkv"
                            }
                        },
                        {
                            "name": "Torrentio\n4k",
                            "title": "The.Matrix.1999.2160p.WEB-DL.DV.HDR10.HEVC.AC3.5.1\n👤 60 💾 16.5 GB ⚙️ FLUX",
                            "infoHash": HASH_OPTICAL,
                            "fileIdx": 0,
                            "behaviorHints": {
                                "filename": "The.Matrix.1999.2160p.WEB-DL.HEVC.AC3.5.1.mkv"
                            }
                        }
                    ]
                })
            } else if host == "www.premiumize.me" && path == "/api/cache/check" {
                // Report both hashes cached in request order.
                let count = query.matches("items").count().max(2);
                json!({ "status": "success", "response": vec![true; count] })
            } else if host == "www.premiumize.me" && path == "/api/transfer/directdl" {
                json!({
                    "status": "success",
                    "content": [
                        {
                            "path": "The.Matrix.1999.2160p.WEB-DL.HEVC.AC3.5.1.mkv",
                            "size": 16_500_000_000u64,
                            "link": "https://cdn.premiumize.example/dl/matrix-ac3.mkv"
                        }
                    ]
                })
            } else {
                return Ok(OutboundResponse {
                    status: 404,
                    headers: vec![],
                    body: format!("unexpected upstream {host}{path}").into_bytes(),
                });
            };
            Ok(OutboundResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(&body).unwrap(),
            })
        })
    }
}

fn require_plugin(name: &str) -> Option<PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/dist")
        .join(format!("{name}.component.wasm"));
    if path.exists() {
        return Some(path);
    }
    let skip = std::env::var("VELVET_SKIP_PLUGINS")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if skip && std::env::var_os("VELVET_REQUIRE_PLUGINS").is_none() {
        eprintln!("SKIP (VELVET_SKIP_PLUGINS=1): {} missing", path.display());
        return None;
    }
    panic!(
        "{} missing — run ./plugins/build.sh (or set VELVET_SKIP_PLUGINS=1)",
        path.display()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_ranks_optical_cached_winner_and_play_returns_debrid_url() {
    let Some(torrentio) = require_plugin("torrentio") else {
        return;
    };
    let Some(premiumize) = require_plugin("premiumize") else {
        return;
    };

    let root = std::env::temp_dir().join(format!("velvet-e2e-{}", uuid::Uuid::new_v4()));
    let plugins_dir = root.join("plugins");
    let data_dir = root.join("data");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::fs::copy(&torrentio, plugins_dir.join("torrentio.component.wasm")).unwrap();
    std::fs::copy(&premiumize, plugins_dir.join("premiumize.component.wasm")).unwrap();

    let config = BrainConfig {
        data_dir: data_dir.clone(),
        plugins_dir,
        secrets_path: root.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        ..Default::default()
    };
    let secrets = SecretConfig {
        premiumize_api_key: Some("pm-e2e-secret".into()),
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new_with_plugin_transport(config, secrets, Arc::new(StaticTransport))
            .await
            .unwrap(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server_state = state.clone();
    let server = tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, server_state).await;
    });

    let client = reqwest::Client::new();
    // Register a Fire TV optical SPDIF device via the real HTTP route so optical-native AC3 beats TrueHD REMUX.
    let device = DeviceProfile::fire_tv_aftdct31("fire-tv-e2e");
    client
        .post(format!("{base}/api/v1/devices/register"))
        .json(&device)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let resolve_req = StreamResolveRequest {
        media_id: "movie:603".into(),
        ids: ExternalIds {
            tmdb: Some(603),
            imdb: Some("tt0133093".into()),
            trakt: None,
        },
        kind: MediaKind::Movie,
        title: "The Matrix".into(),
        year: Some(1999),
        season: None,
        episode: None,
        device_id: Some("fire-tv-e2e".into()),
        preferred_audio_lang: None,
        preferred_subtitle_lang: None,
        original_language: None,
    };
    let resolved: StreamResolveResponse = client
        .post(format!("{base}/api/v1/streams/resolve"))
        .json(&resolve_req)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(resolved.candidates.len(), 2);
    let winner = resolved.auto_play.expect("cached top candidate must auto_play");
    assert_eq!(winner.info_hash.as_deref(), Some(HASH_OPTICAL));
    assert!(winner.cached);
    assert_eq!(winner.debrid_provider.as_deref(), Some("premiumize"));
    assert_eq!(winner.optical_badge, OpticalAudioBadge::OpticalNative);
    assert!(winner.score > resolved.candidates[1].score);

    let play: serde_json::Value = client
        .post(format!("{base}/api/v1/streams/play"))
        .json(&json!({
            "stream_id": winner.id,
            "info_hash": winner.info_hash,
            "file_idx": winner.file_idx,
            "debrid_provider": winner.debrid_provider,
            "direct_url": null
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
        play["direct_url"],
        "https://cdn.premiumize.example/dl/matrix-ac3.mkv"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

struct HydrationE2eTransport {
    tmdb_calls: Arc<std::sync::atomic::AtomicUsize>,
    return_imdb: Arc<std::sync::atomic::AtomicBool>,
}

impl HttpTransport for HydrationE2eTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let host = req.url.host_str().unwrap_or_default().to_owned();
        let path = req.url.path().to_owned();
        let query = req.url.query().unwrap_or_default().to_owned();
        let tmdb_calls = self.tmdb_calls.clone();
        let return_imdb = self.return_imdb.clone();
        Box::pin(async move {
            let body = if host == "api.themoviedb.org" && path == "/3/tv/326247" {
                tmdb_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let imdb_val = if return_imdb.load(std::sync::atomic::Ordering::SeqCst) {
                    json!("tt32624700")
                } else {
                    json!(null)
                };
                json!({
                    "id": 326247,
                    "name": "Fool Night",
                    "first_air_date": "2026-11-26",
                    "overview": "A sunless future.",
                    "original_language": "ja",
                    "genres": [{"id": 16, "name": "Animation"}],
                    "external_ids": { "imdb_id": imdb_val },
                    "videos": { "results": [] },
                    "images": { "logos": [] },
                    "content_ratings": { "results": [] }
                })
            } else if host.contains("torrentio") && path.contains("/stream/series/tt32624700:1:5") {
                json!({
                    "streams": [
                        {
                            "name": "Torrentio\n1080p",
                            "title": "Fool.Night.S01E05.1080p.WEB-DL.HEVC.AC3.5.1\n👤 55 💾 2.1 GB ⚙️ NyaaSi",
                            "infoHash": HASH_OPTICAL,
                            "fileIdx": 0,
                            "behaviorHints": {
                                "filename": "Fool.Night.S01E05.1080p.WEB-DL.HEVC.AC3.5.1.mkv"
                            }
                        }
                    ]
                })
            } else if host == "www.premiumize.me" && path == "/api/cache/check" {
                let count = query.matches("items").count().max(1);
                json!({ "status": "success", "response": vec![true; count] })
            } else {
                return Ok(OutboundResponse {
                    status: 404,
                    headers: vec![],
                    body: format!("unexpected upstream {host}{path}").into_bytes(),
                });
            };
            Ok(OutboundResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(&body).unwrap(),
            })
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_self_heals_wiped_imdb_despite_legacy_hydration_marker_and_survives_warm_refresh() {
    let Some(tmdb) = require_plugin("tmdb") else {
        return;
    };
    let Some(torrentio) = require_plugin("torrentio") else {
        return;
    };
    let Some(premiumize) = require_plugin("premiumize") else {
        return;
    };

    let root = std::env::temp_dir().join(format!("velvet-e2e-hydrate-{}", uuid::Uuid::new_v4()));
    let plugins_dir = root.join("plugins");
    let data_dir = root.join("data");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::fs::copy(&tmdb, plugins_dir.join("tmdb.component.wasm")).unwrap();
    std::fs::copy(&torrentio, plugins_dir.join("torrentio.component.wasm")).unwrap();
    std::fs::copy(&premiumize, plugins_dir.join("premiumize.component.wasm")).unwrap();

    let tmdb_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let return_imdb = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let transport = Arc::new(HydrationE2eTransport {
        tmdb_calls: tmdb_calls.clone(),
        return_imdb: return_imdb.clone(),
    });
    let config = BrainConfig {
        data_dir: data_dir.clone(),
        plugins_dir,
        secrets_path: root.join("secrets.toml"),
        enable_mdns: Some(false),
        require_auth: false,
        prewarm_artwork: false,
        ..Default::default()
    };
    let secrets = SecretConfig {
        tmdb_api_key: Some("tmdb-test-key".into()),
        premiumize_api_key: Some("pm-e2e-secret".into()),
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new_with_plugin_transport(config, secrets, transport)
            .await
            .unwrap(),
    );

    // Seed the exact broken state observed on live DBs: a bare feed item with
    // `imdb: None` alongside a fresh legacy `"1"` hydration marker.
    let bare_fool_night = velvet_proto::MediaItem {
        id: "anime:326247".into(),
        ids: ExternalIds {
            tmdb: Some(326247),
            imdb: None,
            trakt: None,
        },
        kind: MediaKind::Anime,
        title: "Fool Night".into(),
        year: Some(2026),
        premiered: None,
        overview: String::new(),
        rating: None,
        mdblist_score: None,
        runtime_mins: None,
        certification: None,
        director: None,
        genres: vec!["Anime".into()],
        poster_path: None,
        landscape_path: None,
        backdrop_path: None,
        clearlogo_path: None,
        trailer_youtube_key: None,
        original_language: None,
        palette: velvet_proto::AdaptivePalette::default(),
        progress: None,
        up_next: None,
    };
    state.db.upsert_catalog_item(&bare_fool_night).await.unwrap();
    state.db.kv_set("hydrated:anime:326247", "1").await.unwrap();
    // Seed Cinemeta cache so episode_map stays 100% offline-deterministic.
    state
        .db
        .kv_set("cinemeta:series:tt32624700", r#"[{"s":1,"e":5}]"#)
        .await
        .unwrap();

    let req = StreamResolveRequest {
        media_id: "anime:326247".into(),
        ids: ExternalIds {
            tmdb: Some(326247),
            imdb: None,
            trakt: None,
        },
        kind: MediaKind::Anime,
        title: "Fool Night".into(),
        year: Some(2026),
        season: Some(1),
        episode: Some(5),
        device_id: None,
        preferred_audio_lang: None,
        preferred_subtitle_lang: None,
        original_language: None,
    };

    // 1. First resolve must ignore the legacy `"1"` marker, re-hydrate from TMDb,
    //    and find streams instead of returning 0 candidates.
    let first = state.resolve_streams(req.clone()).await.unwrap();
    assert_eq!(first.candidates.len(), 1, "must self-heal missing IMDb ID");
    assert_eq!(first.original_language.as_deref(), Some("ja"));
    assert!(first.auto_play.is_some());
    assert_eq!(tmdb_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Wait for background hydration persistence to finish: the `hydrated:`
    // KV marker is written after the catalog row, so poll on the marker.
    for _ in 0..50 {
        if state
            .db
            .kv_get("hydrated:anime:326247")
            .await
            .unwrap()
            .as_deref()
            == Some("v2:imdb")
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let stored = state.db.get_catalog_item("anime:326247").await.unwrap().unwrap();
    assert_eq!(stored.ids.imdb.as_deref(), Some("tt32624700"));
    assert_eq!(stored.original_language.as_deref(), Some("ja"));
    assert_eq!(
        state.db.kv_get("hydrated:anime:326247").await.unwrap().as_deref(),
        Some("v2:imdb")
    );

    // 2. Simulate the 30-minute warm catalog refresh writing a bare un-enriched item.
    let warm_rail = velvet_proto::HomeRail {
        id: "warm-anime".into(),
        section: "anime".into(),
        title: "Anime".into(),
        card_style: velvet_proto::CardStyle::Poster,
        items: vec![bare_fool_night],
    };
    state
        .db
        .replace_demo_with_warm_rail(&warm_rail, 2, "demo-anime")
        .await
        .unwrap();

    // 3. Subsequent resolve with client-omitted IMDb ID still finds streams with
    //    ZERO additional TMDb calls (IMDb ID survived the warm rail refresh and
    //    cosmetic-only re-hydration stays throttled by `v2:imdb`).
    let second = state.resolve_streams(req.clone()).await.unwrap();
    assert_eq!(second.candidates.len(), 1);
    assert_eq!(tmdb_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 4. When TMDb genuinely has no IMDb ID, `v2:no_imdb` is persisted and avoids
    //    hammering TMDb on immediate retries.
    return_imdb.store(false, std::sync::atomic::Ordering::SeqCst);
    let no_imdb_req = StreamResolveRequest {
        media_id: "series:326247".into(),
        ids: ExternalIds {
            tmdb: Some(326247),
            imdb: None,
            trakt: None,
        },
        kind: MediaKind::Series,
        title: "Fool Night".into(),
        year: Some(2026),
        season: Some(1),
        episode: Some(5),
        device_id: None,
        preferred_audio_lang: None,
        preferred_subtitle_lang: None,
        original_language: None,
    };
    // Because `anime:326247` already has `tt32624700` in catalog_items, `series:326247`
    // also recovers via the series/anime alias fallback even when TMDb returns null!
    let via_alias = state.resolve_streams(no_imdb_req.clone()).await.unwrap();
    assert_eq!(via_alias.candidates.len(), 1, "alias fallback must recover cached IMDb ID");
    assert_eq!(tmdb_calls.load(std::sync::atomic::Ordering::SeqCst), 2);

    // Wait for `series:326247` background hydration to store `v2:no_imdb`.
    for _ in 0..50 {
        if state
            .db
            .kv_get("hydrated:series:326247")
            .await
            .unwrap()
            .as_deref()
            == Some("v2:no_imdb")
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        state.db.kv_get("hydrated:series:326247").await.unwrap().as_deref(),
        Some("v2:no_imdb")
    );
    // `series:326247` now has its own catalog row (TMDb id, no IMDb id). A second
    // resolve must still reach the hydrated `anime:326247` alias row instead of
    // stopping at the item's own IMDb-less row.
    let own_row = state.db.get_catalog_item("series:326247").await.unwrap();
    assert!(
        own_row.as_ref().is_some_and(|i| i.ids.imdb.is_none()),
        "series row must exist without an IMDb id to exercise the alias scan"
    );
    let via_alias_again = state.resolve_streams(no_imdb_req).await.unwrap();
    assert_eq!(
        via_alias_again.candidates.len(),
        1,
        "alias fallback must still recover the IMDb ID once the series row exists"
    );
    assert_eq!(tmdb_calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    // An immediate second hydrate on `series:326247` stays within the 10-minute
    // `v2:no_imdb` throttle window and does not call TMDb again.
    let _ = state
        .hydrate_media_item("series:326247", MediaKind::Series, Some(326247))
        .await;
    assert_eq!(tmdb_calls.load(std::sync::atomic::Ordering::SeqCst), 2);

    let _ = std::fs::remove_dir_all(&root);
}
