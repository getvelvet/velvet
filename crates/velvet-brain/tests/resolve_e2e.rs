//! End-to-end Brain HTTP composition test spanning:
//!   POST /api/v1/streams/resolve
//!     -> compiled MoonBit Wasm scraper via deterministic mock transport
//!     -> compiled MoonBit Wasm debrid cache check
//!     -> Goose C ranker (`velvet-ranker`) optical-SPDIF scoring + `auto_play` selection
//!   POST /api/v1/streams/play
//!     -> real compiled MoonBit Wasm debrid resolution -> playable CDN URL
//!
//! Fails by default when `plugins/dist/` has not been built; set `VELVET_SKIP_PLUGINS=1`
//! to explicitly opt out locally.

use std::path::Path;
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
            let body = if (host.contains("torrentio") || host == "streams.velvet.test")
                && path.contains("/stream/movie/tt0133093")
            {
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

#[path = "../../../testdata/plugin_components.rs"]
mod plugin_components;
use plugin_components::component;

fn stage_playback_plugins(dir: &Path, pack: bool) -> bool {
    let components = if pack {
        [("pack", "torrentio"), ("pack", "premiumize")]
    } else {
        [
            ("dist-test", "scraper-v1-fixture"),
            ("dist-test", "debrid-v1-fixture"),
        ]
    };
    for (group, name) in components {
        let Some(path) = component(group, name) else {
            return false;
        };
        std::fs::copy(path, dir.join(format!("{name}.component.wasm"))).unwrap();
    }
    true
}

#[tokio::test(flavor = "multi_thread")]
async fn resolve_ranks_optical_cached_winner_and_play_returns_debrid_url() {
    resolve_ranks_optical_cached_winner_and_play_returns_debrid_url_with(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pack_resolve_ranks_optical_cached_winner_and_play_returns_debrid_url() {
    resolve_ranks_optical_cached_winner_and_play_returns_debrid_url_with(true).await;
}

async fn resolve_ranks_optical_cached_winner_and_play_returns_debrid_url_with(pack: bool) {
    let root = std::env::temp_dir().join(format!("velvet-e2e-{}", uuid::Uuid::new_v4()));
    let plugins_dir = root.join("plugins");
    let data_dir = root.join("data");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    if !stage_playback_plugins(&plugins_dir, pack) {
        std::fs::remove_dir_all(&root).unwrap();
        return;
    }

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
        work_id: None,
        unit: None,
        audio_mode: None,
        screen: None,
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
    let winner = resolved
        .auto_play
        .expect("cached top candidate must auto_play");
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
            } else if (host.contains("torrentio") || host == "streams.velvet.test")
                && path.contains("/stream/series/tt32624700:1:5")
            {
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
    resolve_self_heals_wiped_imdb_despite_legacy_hydration_marker_and_survives_warm_refresh_with(
        false,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pack_resolve_self_heals_wiped_imdb_despite_legacy_hydration_marker_and_survives_warm_refresh()
 {
    resolve_self_heals_wiped_imdb_despite_legacy_hydration_marker_and_survives_warm_refresh_with(
        true,
    )
    .await;
}

async fn resolve_self_heals_wiped_imdb_despite_legacy_hydration_marker_and_survives_warm_refresh_with(
    pack: bool,
) {
    let Some(tmdb) = component("dist", "tmdb") else {
        return;
    };

    let root = std::env::temp_dir().join(format!("velvet-e2e-hydrate-{}", uuid::Uuid::new_v4()));
    let plugins_dir = root.join("plugins");
    let data_dir = root.join("data");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::fs::copy(&tmdb, plugins_dir.join("tmdb.component.wasm")).unwrap();
    if !stage_playback_plugins(&plugins_dir, pack) {
        std::fs::remove_dir_all(&root).unwrap();
        return;
    }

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
        rating_source: None,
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
        work_id: None,
        airing: None,
        poster_has_title: true,
        backdrop_is_composed: false,
        connections: Vec::new(),
        run: None,
        print_ready: None,
        saved: false,
    };
    state
        .db
        .upsert_catalog_item(&bare_fool_night)
        .await
        .unwrap();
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
        work_id: None,
        unit: None,
        audio_mode: None,
        screen: None,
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
    let stored = state
        .db
        .get_catalog_item("anime:326247")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.ids.imdb.as_deref(), Some("tt32624700"));
    assert_eq!(stored.original_language.as_deref(), Some("ja"));
    assert_eq!(
        state
            .db
            .kv_get("hydrated:anime:326247")
            .await
            .unwrap()
            .as_deref(),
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
        work_id: None,
        unit: None,
        audio_mode: None,
        screen: None,
    };
    // Because `anime:326247` already has `tt32624700` in catalog_items, `series:326247`
    // also recovers via the series/anime alias fallback even when TMDb returns null!
    let via_alias = state.resolve_streams(no_imdb_req.clone()).await.unwrap();
    assert_eq!(
        via_alias.candidates.len(),
        1,
        "alias fallback must recover cached IMDb ID"
    );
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
        state
            .db
            .kv_get("hydrated:series:326247")
            .await
            .unwrap()
            .as_deref(),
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

// ---------------------------------------------------------------------------
// Foundation 2 closed loop: resolve -> play -> byte-truth probe -> outcome ->
// the next resolve ranks with verified container facts.
// ---------------------------------------------------------------------------

fn ebml(id: u32, body: &[u8]) -> Vec<u8> {
    let id = id.to_be_bytes();
    let skip = id.iter().position(|&b| b != 0).unwrap_or(3);
    let mut out = id[skip..].to_vec();
    let mut size = (body.len() as u64).to_be_bytes();
    size[0] = 0x01;
    out.extend_from_slice(&size);
    out.extend_from_slice(body);
    out
}

fn ebml_uint(id: u32, value: u64) -> Vec<u8> {
    ebml(id, &value.to_be_bytes())
}

/// A 2160p HEVC Matroska file with English AC-3 5.1 and TrueHD 7.1 tracks.
fn synthetic_mkv() -> Vec<u8> {
    let track = |n: u64, kind: u64, codec: &str, extra: Vec<u8>| {
        ebml(
            0xAE,
            &[
                ebml_uint(0xD7, n),
                ebml_uint(0x83, kind),
                ebml(0x86, codec.as_bytes()),
                extra,
            ]
            .concat(),
        )
    };
    let tracks = ebml(
        0x1654_AE6B,
        &[
            track(
                1,
                1,
                "V_MPEGH/ISO/HEVC",
                ebml(
                    0xE0,
                    &[ebml_uint(0xB0, 3840), ebml_uint(0xBA, 2160)].concat(),
                ),
            ),
            track(
                2,
                2,
                "A_AC3",
                [ebml(0x22B59C, b"eng"), ebml(0xE1, &ebml_uint(0x9F, 6))].concat(),
            ),
            track(
                3,
                2,
                "A_TRUEHD",
                [ebml(0x22B59C, b"eng"), ebml(0xE1, &ebml_uint(0x9F, 8))].concat(),
            ),
        ]
        .concat(),
    );
    let info = ebml(
        0x1549_A966,
        &[
            ebml_uint(0x2AD7B1, 1_000_000),
            ebml(0x4489, &8_160_000.0f64.to_be_bytes()),
        ]
        .concat(),
    );
    let cluster = ebml(0x1F43_B675, &vec![0u8; 256 * 1024]);
    let header = ebml(
        0x1A45_DFA3,
        &[ebml_uint(0x4286, 1), ebml(0x4282, b"matroska")].concat(),
    );
    [header, ebml(0x1853_8067, &[info, tracks, cluster].concat())].concat()
}

async fn serve_cdn(bytes: Vec<u8>) -> String {
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::IntoResponse;
    let bytes = Arc::new(bytes);
    let app = axum::Router::new().route(
        "/dl/matrix.mkv",
        axum::routing::get(move |headers: HeaderMap| {
            let bytes = bytes.clone();
            async move {
                let total = bytes.len() as u64;
                let range = headers
                    .get(header::RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("bytes="))
                    .and_then(|v| v.split_once('-'))
                    .and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)));
                match range {
                    Some((a, b)) if a < total => {
                        let b = b.min(total - 1);
                        (
                            StatusCode::PARTIAL_CONTENT,
                            [(header::CONTENT_RANGE, format!("bytes {a}-{b}/{total}"))],
                            bytes[a as usize..=b as usize].to_vec(),
                        )
                            .into_response()
                    }
                    _ => (StatusCode::OK, bytes.as_ref().clone()).into_response(),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/dl/matrix.mkv", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

struct ClosedLoopTransport {
    cdn_url: String,
}

impl HttpTransport for ClosedLoopTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let cdn_url = self.cdn_url.clone();
        let inner = StaticTransport.send(req.clone());
        Box::pin(async move {
            if req.url.host_str() == Some("www.premiumize.me")
                && req.url.path() == "/api/transfer/directdl"
            {
                let body = json!({
                    "status": "success",
                    "content": [{
                        "path": "The.Matrix.1999.2160p.WEB-DL.HEVC.AC3.5.1.mkv",
                        "size": 16_500_000_000u64,
                        "link": cdn_url,
                    }]
                });
                return Ok(OutboundResponse {
                    status: 200,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: serde_json::to_vec(&body).unwrap(),
                });
            }
            inner.await
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn closed_loop_play_probes_bytes_and_outcomes_feed_the_next_rank() {
    closed_loop_play_probes_bytes_and_outcomes_feed_the_next_rank_with(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn pack_closed_loop_play_probes_bytes_and_outcomes_feed_the_next_rank() {
    closed_loop_play_probes_bytes_and_outcomes_feed_the_next_rank_with(true).await;
}

async fn closed_loop_play_probes_bytes_and_outcomes_feed_the_next_rank_with(pack: bool) {
    let root = std::env::temp_dir().join(format!("velvet-e2e-loop-{}", uuid::Uuid::new_v4()));
    let plugins_dir = root.join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    if !stage_playback_plugins(&plugins_dir, pack) {
        std::fs::remove_dir_all(&root).unwrap();
        return;
    }
    let config = BrainConfig {
        data_dir: root.join("data"),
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
    let cdn_url = serve_cdn(synthetic_mkv()).await;
    let transport = Arc::new(ClosedLoopTransport {
        cdn_url: cdn_url.clone(),
    });
    let state = Arc::new(
        BrainState::new_with_plugin_transport(config, secrets, transport)
            .await
            .unwrap()
            .with_local_preflight(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server_state = state.clone();
    let server = tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, server_state).await;
    });
    let client = reqwest::Client::new();
    let device = DeviceProfile::fire_tv_aftdct31("fire-tv-loop");
    client
        .post(format!("{base}/api/v1/devices/register"))
        .json(&device)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let resolve = || async {
        client
            .post(format!("{base}/api/v1/streams/resolve"))
            .json(&StreamResolveRequest {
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
                device_id: Some("fire-tv-loop".into()),
                preferred_audio_lang: None,
                preferred_subtitle_lang: None,
                original_language: None,
                work_id: None,
                unit: None,
                audio_mode: None,
                screen: None,
            })
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<StreamResolveResponse>()
            .await
            .unwrap()
    };

    let first = resolve().await;
    let winner = first.auto_play.expect("cached optical winner");
    assert_eq!(winner.info_hash.as_deref(), Some(HASH_OPTICAL));
    assert!(winner.veto == 0 && winner.score > 0);
    let remux = first
        .candidates
        .iter()
        .find(|c| c.info_hash.as_deref() == Some(HASH_HEAVY))
        .unwrap();
    assert_eq!(
        remux.veto, 0,
        "an inferred profile 7 is demoted, not vetoed"
    );
    assert!(!velvet_ranker::Why(winner.why).verified());

    let play: serde_json::Value = client
        .post(format!("{base}/api/v1/streams/play"))
        .json(&json!({
            "stream_id": winner.id,
            "info_hash": winner.info_hash,
            "file_idx": winner.file_idx,
            "debrid_provider": winner.debrid_provider,
            "media_id": "movie:603",
            "device_id": "fire-tv-loop",
            "candidate": winner,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(play["direct_url"], cdn_url.as_str());
    let playback_id = play["playback_id"]
        .as_str()
        .expect("playback id")
        .to_string();

    // The background probe is deferred 4 s after /play so it never competes with first-frame WAN
    // bandwidth; poll up to 7 s for stored byte truth on (hash, file_idx 0).
    let key = (HASH_OPTICAL.to_string(), 0i64);
    let mut facts = None;
    for _ in 0..140 {
        let rows = state
            .db
            .release_facts(std::slice::from_ref(&key))
            .await
            .unwrap();
        if let Some(row) = rows.get(&key) {
            facts = Some(row.clone());
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let facts = facts.expect("preflight stored release facts");
    assert_eq!(
        (facts.container.as_str(), facts.vcodec.as_deref()),
        ("mkv", Some("hevc"))
    );
    assert_eq!((facts.width, facts.height), (Some(3840), Some(2160)));
    assert!(facts.audio_tracks_json.contains("ac3") && facts.audio_tracks_json.contains("truehd"));
    assert!(facts.os_file_hash.as_deref().is_some_and(|h| h.len() == 16));

    // Quick bail (53s into a 2h movie) must NOT boost plays_ok or consume playback_id.
    let short_bail = client
        .post(format!("{base}/api/v1/playback/outcome"))
        .json(&json!({
            "playback_id": playback_id,
            "result": "ok",
            "ttff_ms": 840,
            "watched_secs": 53.0,
            "duration_secs": 7148.0
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(short_bail["recorded"], false);
    assert_eq!(short_bail["reason"], "short_play");

    // One outcome per attempt (same playback_id still works after a short_play reject).
    let outcome = |id: &str| {
        let body = json!({
            "playback_id": id,
            "result": "ok",
            "ttff_ms": 840,
            "watched_secs": 95.0,
            "duration_secs": 7148.0
        });
        let client = client.clone();
        let base = base.clone();
        async move {
            client
                .post(format!("{base}/api/v1/playback/outcome"))
                .json(&body)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap()
        }
    };
    let recorded = outcome(&playback_id).await;
    assert_eq!(
        (
            recorded["recorded"].as_bool(),
            recorded["plays_ok"].as_i64()
        ),
        (Some(true), Some(1))
    );
    assert_eq!(outcome(&playback_id).await["recorded"], false);

    // The next rank reads the bytes and the outcome.
    let second = resolve().await;
    let winner = second.auto_play.expect("winner");
    assert_eq!(winner.info_hash.as_deref(), Some(HASH_OPTICAL));
    let why = velvet_ranker::Why(winner.why);
    assert!(why.verified() && why.proven());
    assert_eq!(
        (why.audio(), why.channels()),
        (Some(velvet_ranker::WhyAudio::Ac3), Some("5.1"))
    );
    assert!(winner.provenance.as_deref().unwrap().contains("DD 5.1"));

    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}
