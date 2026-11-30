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
