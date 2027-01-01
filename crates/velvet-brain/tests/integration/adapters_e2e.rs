//! End-to-end mock-server integration test suite for
//! Jellyfin, Plex, and WebDAV media-server adapters.
//!
//! Exercises full Brain HTTP flows without any external network access:
//! - Jellyfin: probe, paginated sync, ProviderIds, MediaSources/MediaStreams facts,
//!   artwork caching, search, Goose v2 resolve & ranking, signed Range playback & seek,
//!   upstream 200-on-Range refusal, XSS Content-Type sanitization, ticket tamper/revocation/
//!   generation invalidation, opt-in scrobble, debrid-play scrobble isolation, failed-sync retention.
//! - Plex: JSON + XML fallback, modern + legacy GUIDs, show/episode allLeaves, Media/Part/Stream
//!   facts, Range playback, scrobble, TOFU server_id mismatch protection.
//! - WebDAV: namespace-agnostic 207 Multi-Status PROPFIND crawl, Basic auth, filename/season/
//!   episode/anime matching, sidecar subtitle discovery & ticketed delivery, path-traversal/
//!   cross-origin href filtering, symlink-cycle termination, Range streaming.
//! - Security & Isolation: Golden Secret Rule redaction across Debug/JSON/diagnostics,
//!   SSRF metadata/private-IP refusal, cross-origin redirect header-leak prevention (0 hits
//!   on redirect target), HTTP setup `allow_private_network` refusal (`400`), `managed_on_host`
//!   refusal (`409`), `Access::SetupToken` enforcement (`401`, no FirstRunLan bypass),
//!   and `secrets.toml` + `VELVET_ADAPTER_*` round-trip preservation.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use velvet_artwork::image::{ImageBuffer, Rgb};
use velvet_brain::BrainState;
use velvet_brain::adapters::{AdapterError, AdapterHttp, AdapterRequest, AdapterUrl};
use velvet_brain::config::{BrainConfig, load_secrets, set_secret_slot, write_secrets_atomic};
use velvet_plugins::{AdapterSecret, NetworkScope, SecretConfig};
use velvet_proto::{
    AdapterKind, AdapterSyncReceipt, AdapterSyncState, DeviceProfile, DiagnosticsReport,
    ExternalIds, MarkWatchedRequest, MediaItem, MediaKind, SetupAdaptersResponse,
    StreamResolveRequest, StreamResolveResponse, WatchedScope,
};

const JF_TOKEN: &str = "SECRET_JELLYFIN_TOKEN_991188";
const PLEX_TOKEN: &str = "SECRET_PLEX_TOKEN_776655";
const DAV_USER: &str = "davuser_secret";
const DAV_PASS: &str = "SECRET_WEBDAV_PASS_443322";

/// Minimal valid 16x24 PNG bytes for mock artwork endpoints.
fn sample_png_bytes() -> Vec<u8> {
    let img: ImageBuffer<Rgb<u8>, Vec<u8>> =
        ImageBuffer::from_fn(16, 24, |x, y| Rgb([(x * 12) as u8, (y * 9) as u8, 120]));
    let mut out = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut out);
    img.write_to(&mut cursor, velvet_artwork::image::ImageFormat::Png)
        .unwrap();
    out
}

/// Deterministic 8 KiB synthetic media payload for Range / seek verification.
fn sample_media_bytes() -> Vec<u8> {
    (0..8192u32).map(|i| ((i * 31 + 7) % 251) as u8).collect()
}

fn serve_ranged_bytes(
    data: &[u8],
    headers: &HeaderMap,
    force_200_on_range: bool,
    malicious_html_ctype: bool,
) -> Response {
    let total = data.len() as u64;
    let ctype = if malicious_html_ctype {
        "text/html; charset=utf-8"
    } else {
        "video/x-matroska"
    };
    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
        && !force_200_on_range
    {
        let spec = range_val.strip_prefix("bytes=").unwrap_or("");
        let (a_str, b_str) = spec.split_once('-').unwrap_or(("0", ""));
        let start: u64 = a_str.parse().unwrap_or(0);
        if start >= total {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total}"))],
            )
                .into_response();
        }
        let end: u64 = if b_str.is_empty() {
            total - 1
        } else {
            b_str.parse::<u64>().unwrap_or(total - 1).min(total - 1)
        };
        let slice = data[start as usize..=end as usize].to_vec();
        let mut resp = (StatusCode::PARTIAL_CONTENT, slice).into_response();
        resp.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")).unwrap(),
        );
        resp.headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
        return resp;
    }
    let mut resp = (StatusCode::OK, data.to_vec()).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
    resp
}

async fn spawn_router(app: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (addr, handle)
}

struct BrainFixture {
    _dir: tempfile::TempDir,
    state: Arc<BrainState>,
    base_url: String,
    admin_token: String,
    client: reqwest::Client,
    _server: tokio::task::JoinHandle<()>,
}

async fn spawn_brain(adapters: BTreeMap<String, AdapterSecret>) -> BrainFixture {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let plugins_dir = dir.path().join("plugins");
    let secrets_path = dir.path().join("secrets.toml");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    let secrets = SecretConfig {
        adapters,
        ..Default::default()
    };
    write_secrets_atomic(&secrets_path, &secrets).unwrap();
    let config = BrainConfig {
        name: "Test Velvet Brain".into(),
        bind_addr: "127.0.0.1:0".into(),
        data_dir: data_dir.clone(),
        plugins_dir,
        enable_web_remote: false,
        secrets_path,
        update_check: false,
        segments_online: false,
        builtin_scrapers: false,
        ..Default::default()
    };
    let state = Arc::new(BrainState::new(config, secrets).await.unwrap());
    let admin_token = std::fs::read_to_string(data_dir.join("admin.token"))
        .unwrap()
        .trim()
        .to_owned();
    let router = velvet_brain::http::create_router(state.clone());
    let (addr, server) = spawn_router(router).await;
    state.note_bound_addr(addr);
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    BrainFixture {
        _dir: dir,
        state,
        base_url: format!("http://{addr}"),
        admin_token,
        client,
        _server: server,
    }
}

// ===========================================================================
// 1. JELLYFIN FULL E2E (sync, artwork, search, Goose resolve, Range play, seek,
//    XSS content-type guard, 200-on-Range refusal, ticket tamper/revoke/gen,
//    scrobble + debrid isolation, failed-sync retention)
// ===========================================================================

#[derive(Clone)]
struct MockJellyfinState {
    media: Arc<Vec<u8>>,
    png: Arc<Vec<u8>>,
    force_200_on_range: Arc<AtomicBool>,
    fail_items: Arc<AtomicBool>,
    stall_scrobble: Arc<AtomicBool>,
    progress_calls: Arc<Mutex<Vec<Value>>>,
    watched_calls: Arc<Mutex<Vec<(String, String)>>>,
}

async fn spawn_mock_jellyfin() -> (SocketAddr, MockJellyfinState, tokio::task::JoinHandle<()>) {
    let st = MockJellyfinState {
        media: Arc::new(sample_media_bytes()),
        png: Arc::new(sample_png_bytes()),
        force_200_on_range: Arc::new(AtomicBool::new(false)),
        fail_items: Arc::new(AtomicBool::new(false)),
        stall_scrobble: Arc::new(AtomicBool::new(false)),
        progress_calls: Arc::new(Mutex::new(Vec::new())),
        watched_calls: Arc::new(Mutex::new(Vec::new())),
    };

    fn check_jf_auth(headers: &HeaderMap) -> bool {
        let token_hdr = headers
            .get("x-emby-token")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == JF_TOKEN);
        let auth_hdr = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains(&format!("Token=\"{JF_TOKEN}\"")));
        token_hdr && auth_hdr
    }

    let app = Router::new()
        .without_v07_checks()
        .route(
            "/System/Info",
            get(|headers: HeaderMap| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({
                    "Id": "jf-server-id-001",
                    "ServerName": "Living Room Jellyfin",
                    "Version": "10.10.3"
                }))
                .into_response()
            }),
        )
        .route(
            "/Users/Me",
            get(|headers: HeaderMap| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({ "Id": "user001", "Policy": { "IsDisabled": false } })).into_response()
            }),
        )
        .route(
            concat!("/Users", "/{uid}/Views"),
            get(|headers: HeaderMap| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({
                    "Items": [
                        { "Id": "lib1", "Name": "Movies", "Type": "CollectionFolder" },
                        { "Id": "lib2", "Name": "TV Shows", "Type": "CollectionFolder" }
                    ],
                    "TotalRecordCount": 2
                }))
                .into_response()
            }),
        )
        .route(
            concat!("/Users", "/{uid}/Items"),
            get(|State(st): State<MockJellyfinState>, headers: HeaderMap, Query(q): Query<BTreeMap<String, String>>| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                if st.fail_items.load(Ordering::SeqCst) {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                let types = q.get("IncludeItemTypes").map(String::as_str).unwrap_or("");
                if types == "Series" {
                    return Json(json!({
                        "Items": [{
                            "Id": "series001",
                            "Name": "Severance",
                            "Type": "Series",
                            "Genres": ["Sci-Fi"],
                            "ProviderIds": { "Tmdb": "95396", "Imdb": "tt11280740" }
                        }],
                        "TotalRecordCount": 1
                    }))
                    .into_response();
                }
                Json(json!({
                    "Items": [
                        {
                            "Id": "movie001",
                            "Name": "Dune: Part Two",
                            "Type": "Movie",
                            "ProductionYear": 2024,
                            "Overview": "Paul Atreides unites with the Fremen.",
                            "Genres": ["Science Fiction"],
                            "RunTimeTicks": 99600000000_i64,
                            "DateCreated": "2025-01-10T12:00:00Z",
                            "Path": "/home/user/media/Movies/Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HEVC.AC3.5.1.mkv",
                            "ProviderIds": { "Tmdb": "693134", "Imdb": "tt15239678" },
                            "ImageTags": { "Primary": "tag-poster-1" },
                            "MediaSources": [{
                                "Id": "ms001",
                                "Path": "/home/user/media/Movies/Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX.DV.HEVC.AC3.5.1.mkv",
                                "Container": "mkv",
                                "Size": 8192,
                                "Bitrate": 42000000,
                                "RunTimeTicks": 99600000000_i64,
                                "ETag": "etag-dune-v1",
                                "SupportsDirectStream": true,
                                "IsInfiniteStream": false,
                                "MediaStreams": [
                                    {
                                        "Type": "Video", "Index": 0, "Codec": "hevc",
                                        "Width": 3840, "Height": 2160, "BitDepth": 10,
                                        "VideoRangeType": "DOVIWithHDR10",
                                        "DvProfile": 8, "DvBlSignalCompatibilityId": 1
                                    },
                                    {
                                        "Type": "Audio", "Index": 1, "Codec": "ac3",
                                        "Channels": 6, "Language": "eng", "IsDefault": true
                                    }
                                ]
                            }]
                        },
                        {
                            "Id": "ep001",
                            "Name": "Good News About Hell",
                            "Type": "Episode",
                            "SeriesId": "series001",
                            "SeriesName": "Severance",
                            "ParentIndexNumber": 1,
                            "IndexNumber": 1,
                            "RunTimeTicks": 34200000000_i64,
                            "Path": "/home/user/media/TV/Severance.S01E01.2160p.WEB-DL.HEVC.AC3.5.1.mkv",
                            "MediaSources": [{
                                "Id": "ms-ep1",
                                "Path": "/home/user/media/TV/Severance.S01E01.2160p.WEB-DL.HEVC.AC3.5.1.mkv",
                                "Container": "mkv",
                                "Size": 8192,
                                "ETag": "etag-sev-1",
                                "SupportsDirectStream": true,
                                "MediaStreams": [
                                    { "Type": "Video", "Index": 0, "Codec": "hevc", "Width": 3840, "Height": 2160, "BitDepth": 10, "VideoRangeType": "HDR10" },
                                    { "Type": "Audio", "Index": 1, "Codec": "ac3", "Channels": 6, "Language": "eng", "IsDefault": true }
                                ]
                            }]
                        }
                    ],
                    "TotalRecordCount": 2
                }))
                .into_response()
            }),
        )
        .route(
            "/Items/{id}/Images/{kind}",
            get(|State(st): State<MockJellyfinState>, headers: HeaderMap| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                ([(header::CONTENT_TYPE, "image/png")], st.png.as_ref().clone()).into_response()
            }),
        )
        .route(
            "/Videos/{id}/stream",
            get(|State(st): State<MockJellyfinState>, headers: HeaderMap| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                // Deliberately return malicious `text/html` from upstream to prove Brain enforces allowlisted video MIME!
                serve_ranged_bytes(
                    &st.media,
                    &headers,
                    st.force_200_on_range.load(Ordering::SeqCst),
                    true,
                )
            }),
        )
        .route(
            "/Sessions/Playing/Progress",
            post(|State(st): State<MockJellyfinState>, headers: HeaderMap, Json(body): Json<Value>| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                if st.stall_scrobble.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
                st.progress_calls.lock().unwrap().push(body);
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .route(
            "/Sessions/Playing/Stopped",
            post(|State(st): State<MockJellyfinState>, headers: HeaderMap, Json(body): Json<Value>| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                st.progress_calls.lock().unwrap().push(body);
                StatusCode::NO_CONTENT.into_response()
            }),
        )
        .route(
            concat!("/Users", "/{uid}/PlayedItems/{id}"),
            post(|State(st): State<MockJellyfinState>, headers: HeaderMap, AxumPath((_uid, id)): AxumPath<(String, String)>| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                st.watched_calls.lock().unwrap().push(("POST".into(), id));
                StatusCode::OK.into_response()
            })
            .delete(|State(st): State<MockJellyfinState>, headers: HeaderMap, AxumPath((_uid, id)): AxumPath<(String, String)>| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                st.watched_calls.lock().unwrap().push(("DELETE".into(), id));
                StatusCode::OK.into_response()
            }),
        )
        .with_state(st.clone());

    let (addr, handle) = spawn_router(app).await;
    (addr, st, handle)
}

#[tokio::test]
async fn jellyfin_full_e2e_sync_resolve_range_play_security_and_scrobble() {
    let (jf_addr, jf_state, _jf_srv) = spawn_mock_jellyfin().await;
    let mut adapters = BTreeMap::new();
    adapters.insert(
        "home-jf".into(),
        AdapterSecret {
            kind: AdapterKind::Jellyfin,
            url: format!("http://{jf_addr}"),
            name: Some("Home Jellyfin".into()),
            token: Some(JF_TOKEN.into()),
            allow_private_network: true,
            // Both mock views include the same IDs. The inventory must still
            // publish each item once across views.
            libraries: vec!["lib1".into(), "lib2".into()],
            sync_watch_state: true,
            enabled: true,
            ..Default::default()
        },
    );
    let brain = spawn_brain(adapters).await;

    // 1. Adapter-only Brain satisfies setup without TMDb or Debrid keys!
    assert!(
        !brain.state.needs_setup(),
        "enabled adapter must satisfy needs_setup"
    );

    // 2. Security: unauthenticated setup/sync routes fail closed with 401 SETUP_TOKEN_REQUIRED.
    let unauth = brain
        .client
        .get(format!("{}/api/v1/setup/adapters", brain.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let unauth_sync = brain
        .client
        .post(format!(
            "{}/api/v1/setup/adapters/home-jf/sync",
            brain.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_sync.status(), StatusCode::UNAUTHORIZED);

    // 3. Trigger sync with admin token.
    let sync_resp = brain
        .client
        .post(format!(
            "{}/api/v1/setup/adapters/home-jf/sync",
            brain.base_url
        ))
        .header("x-velvet-admin-token", &brain.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(sync_resp.status(), StatusCode::OK);
    let receipt: AdapterSyncReceipt = sync_resp.json().await.unwrap();
    assert_eq!(receipt.state, AdapterSyncState::Ok);
    assert_eq!(receipt.scanned, 2);
    assert_eq!(receipt.matched, 2);

    // 4. Diagnostics report shows adapter cleanly and NEVER leaks token.
    let diag_text = brain
        .client
        .get(format!("{}/api/v1/diagnostics?probe=1", brain.base_url))
        .header("x-velvet-admin-token", &brain.admin_token)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !diag_text.contains(JF_TOKEN),
        "diagnostics leaked Jellyfin token!"
    );
    let diag: DiagnosticsReport = serde_json::from_str(&diag_text).unwrap();
    assert!(!diag.needs_setup);
    assert_eq!(diag.adapters.len(), 1);
    assert_eq!(diag.adapters[0].id, "home-jf");
    assert_eq!(diag.adapters[0].item_count, Some(2));
    assert_eq!(diag.adapters[0].server_version.as_deref(), Some("10.10.3"));

    // 5. Search surfaces Dune: Part Two with cached Velvet artwork path.
    let search_items: Vec<MediaItem> = brain
        .client
        .get(format!("{}/api/v1/search?q=Dune", brain.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        search_items.iter().any(|m| m.ids.tmdb == Some(693134)
            && m.poster_path
                .as_deref()
                .is_some_and(|p| p.starts_with("/api/v1/artwork/poster/"))),
        "expected Dune with cached artwork: {search_items:?}"
    );

    // 6. Stream resolve for Dune (movie) AND Severance S01E01 (series episode with parent Series ProviderIds).
    let device = DeviceProfile::fire_tv_aftdct31("tv-living");
    brain.state.db.register_device(&device).await.unwrap();
    let resolve_req = StreamResolveRequest {
        media_id: "movie:693134".into(),
        ids: ExternalIds {
            tmdb: Some(693134),
            imdb: Some("tt15239678".into()),
            trakt: None,
        },
        kind: MediaKind::Movie,
        title: "Dune: Part Two".into(),
        year: Some(2024),
        season: None,
        episode: None,
        device_id: Some("tv-living".into()),
        preferred_audio_lang: Some("en".into()),
        preferred_subtitle_lang: Some("en".into()),
        original_language: Some("en".into()),
        work_id: None,
        unit: None,
        audio_mode: None,
        screen: None,
    };
    let resolve_text = brain
        .client
        .post(format!("{}/api/v1/streams/resolve", brain.base_url))
        .json(&resolve_req)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !resolve_text.contains(JF_TOKEN),
        "resolve leaked Jellyfin token!"
    );
    let resolved: StreamResolveResponse = serde_json::from_str(&resolve_text).unwrap();
    assert_eq!(resolved.candidates.len(), 1);
    let cand = &resolved.candidates[0];
    assert_eq!(cand.provider, "Jellyfin");
    assert!(cand.cached);
    assert!(
        cand.direct_url.is_none(),
        "candidate must never carry raw upstream URL"
    );
    assert!(
        cand.provenance
            .as_deref()
            .unwrap_or("")
            .starts_with("Jellyfin · LAN"),
        "expected Jellyfin · LAN provenance, got {:?}",
        cand.provenance
    );
    assert!(resolved.auto_play.is_some());

    // Episode resolve via parent Series ProviderIds!
    let ep_resolved: StreamResolveResponse = brain
        .client
        .post(format!("{}/api/v1/streams/resolve", brain.base_url))
        .json(&StreamResolveRequest {
            media_id: "series:95396".into(),
            ids: ExternalIds {
                tmdb: Some(95396),
                imdb: Some("tt11280740".into()),
                trakt: None,
            },
            kind: MediaKind::Series,
            title: "Severance".into(),
            year: Some(2022),
            season: Some(1),
            episode: Some(1),
            device_id: Some("tv-living".into()),
            preferred_audio_lang: Some("en".into()),
            preferred_subtitle_lang: Some("en".into()),
            original_language: Some("en".into()),
            work_id: None,
            unit: None,
            audio_mode: None,
            screen: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ep_resolved.candidates.len(), 1);
    assert_eq!(ep_resolved.candidates[0].provider, "Jellyfin");

    // 7. Play returns Brain-signed proxy URL with empty headers (ZERO credentials to TV!).
    let play_body: Value = brain
        .client
        .post(format!("{}/api/v1/streams/play", brain.base_url))
        .json(&json!({
            "media_id": "movie:693134",
            "stream_id": cand.id,
            "candidate": cand,
            "device_id": "tv-living"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let play_json_str = serde_json::to_string(&play_body).unwrap();
    assert!(
        !play_json_str.contains(JF_TOKEN),
        "play leaked Jellyfin token!"
    );
    assert!(
        !play_json_str.contains(&jf_addr.to_string()),
        "play leaked upstream host!"
    );
    let media_url = play_body["direct_url"].as_str().unwrap().to_owned();
    assert!(media_url.contains("/api/v1/adapters/media/home-jf."));
    assert_eq!(play_body["headers"], json!([]));
    let playback_id = play_body["playback_id"].as_str().unwrap().to_owned();

    // 8. Signed Range playback + seek + security headers + fixed Content-Type (NOT upstream text/html!).
    let range_resp = brain
        .client
        .get(&media_url)
        .header(header::RANGE, "bytes=100-199")
        .send()
        .await
        .unwrap();
    assert_eq!(range_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range_resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "video/x-matroska"
    );
    assert_eq!(
        range_resp.headers().get(header::CONTENT_RANGE).unwrap(),
        "bytes 100-199/8192"
    );
    assert_eq!(
        range_resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );
    assert_eq!(
        range_resp.headers().get("referrer-policy").unwrap(),
        "no-referrer"
    );
    assert_eq!(
        range_resp.headers().get("x-content-type-options").unwrap(),
        "nosniff"
    );
    assert_eq!(
        range_resp
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .unwrap(),
        "sandbox; default-src 'none'"
    );
    let body = range_resp.bytes().await.unwrap();
    assert_eq!(body.as_ref(), &jf_state.media[100..=199]);

    // HEAD returns total Content-Length with empty body.
    let head_resp = brain.client.head(&media_url).send().await.unwrap();
    assert_eq!(head_resp.status(), StatusCode::OK);
    assert_eq!(
        head_resp.headers().get(header::CONTENT_LENGTH).unwrap(),
        "8192"
    );

    // Out-of-bounds Range -> 416.
    let oob = brain
        .client
        .get(&media_url)
        .header(header::RANGE, "bytes=99999-")
        .send()
        .await
        .unwrap();
    assert_eq!(oob.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    // Multi-range -> 416.
    let multi = brain
        .client
        .get(&media_url)
        .header(header::RANGE, "bytes=0-10,20-30")
        .send()
        .await
        .unwrap();
    assert_eq!(multi.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    // Upstream returning 200 on a Range request -> refused with 416!
    jf_state.force_200_on_range.store(true, Ordering::SeqCst);
    let bad_200 = brain
        .client
        .get(&media_url)
        .header(header::RANGE, "bytes=50-99")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_200.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    jf_state.force_200_on_range.store(false, Ordering::SeqCst);

    // Tampered ticket & extra query parameter -> 404.
    let tampered = format!("{media_url}00");
    assert_eq!(
        brain.client.get(&tampered).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let extra_q = format!("{media_url}&evil=1");
    assert_eq!(
        brain.client.get(&extra_q).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // 9. Outbound opt-in scrobble: progress + watched toggle deliver cleanly AND never block `/api/v1/progress` even if NAS stalls!
    jf_state.stall_scrobble.store(true, Ordering::SeqCst);
    let t0 = std::time::Instant::now();
    let prog_resp = brain
        .client
        .post(format!("{}/api/v1/progress", brain.base_url))
        .json(&json!({
            "media_id": "movie:693134",
            "kind": "movie",
            "title": "Dune: Part Two",
            "position_secs": 1200.0,
            "duration_secs": 9960.0,
            "percent": 12.0,
            "watched": false,
            "last_played": "2026-01-01T00:00:00Z",
            "playback_id": playback_id,
            "playback_stopped": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(prog_resp.status(), StatusCode::OK);
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "stalled upstream scrobble must NEVER block /api/v1/progress (took {:?})",
        t0.elapsed()
    );
    jf_state.stall_scrobble.store(false, Ordering::SeqCst);

    let mark_resp = brain
        .client
        .post(format!("{}/api/v1/watched", brain.base_url))
        .json(&MarkWatchedRequest {
            media_id: "movie:693134".into(),
            kind: MediaKind::Movie,
            title: "Dune: Part Two".into(),
            watched: true,
            scope: WatchedScope::Title,
            season: None,
            episode: None,
            episodes: Vec::new(),
            work_id: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(mark_resp.status(), StatusCode::OK);

    // Wait briefly for non-blocking background scrobble to arrive at mock Jellyfin.
    for _ in 0..40 {
        if !jf_state.watched_calls.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        jf_state
            .watched_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(m, id)| m == "POST" && id == "movie001"),
        "expected Jellyfin PlayedItems POST scrobble"
    );

    // 10. Ticket revocation & generation bump invalidation.
    let (path_part, query_part) = media_url.split_once('?').unwrap();
    let uid = path_part.rsplit('/').next().unwrap();
    let token = query_part.strip_prefix("t=").unwrap();
    let rev = brain
        .client
        .post(format!("{}/api/v1/adapters/revoke", brain.base_url))
        .json(&json!({ "uid": uid, "ticket": token }))
        .send()
        .await
        .unwrap();
    assert_eq!(rev.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        brain.client.get(&media_url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // Mint a fresh play ticket, then bump generation -> immediately invalidated!
    let play2: Value = brain
        .client
        .post(format!("{}/api/v1/streams/play", brain.base_url))
        .json(&json!({ "media_id": "movie:693134", "stream_id": cand.id, "candidate": cand }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let url2 = play2["direct_url"].as_str().unwrap().to_owned();
    assert_eq!(
        brain.client.head(&url2).send().await.unwrap().status(),
        StatusCode::OK
    );
    brain.state.adapters.bump_generation("home-jf");
    assert_eq!(
        brain.client.head(&url2).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    // 11. Failed sync leaves previously published inventory intact!
    jf_state.fail_items.store(true, Ordering::SeqCst);
    let fail_sync = brain
        .client
        .post(format!(
            "{}/api/v1/setup/adapters/home-jf/sync",
            brain.base_url
        ))
        .header("x-velvet-admin-token", &brain.admin_token)
        .send()
        .await
        .unwrap();
    assert!(
        fail_sync.status().is_server_error()
            || fail_sync.status() == StatusCode::UNPROCESSABLE_ENTITY
    );
    let still_there: StreamResolveResponse = brain
        .client
        .post(format!("{}/api/v1/streams/resolve", brain.base_url))
        .json(&resolve_req)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        still_there.candidates.len(),
        1,
        "failed sync must preserve previously published inventory"
    );
    assert!(still_there.auto_play.is_none());
    assert_eq!(still_there.auto_fallback_indices, Some(Vec::new()));
    let retry = &still_there.candidates[0];
    assert_eq!(retry.id, cand.id);
    assert_eq!(retry.score, 0);
    assert!(
        retry
            .veto_line
            .as_deref()
            .is_some_and(|line| line.contains("manually"))
    );
    // A prepared automatic choice from before the failed scan must be
    // rejected. An explicit selection still goes through the normal grant.
    for manual in [false, true] {
        let reply = brain
            .client
            .post(format!("{}/api/v1/streams/play", brain.base_url))
            .json(&json!({ "media_id": "movie:693134", "stream_id": retry.id,
                "candidate": retry, "manual_choice": manual }))
            .send()
            .await
            .unwrap();
        if !manual {
            assert_eq!(reply.status(), StatusCode::GONE);
            continue;
        }
        assert_eq!(reply.status(), StatusCode::OK);
        let body: Value = reply.json().await.unwrap();
        let url = body["direct_url"].as_str().unwrap();
        assert_eq!(
            brain.client.head(url).send().await.unwrap().status(),
            StatusCode::OK
        );
        brain.state.adapters.bump_generation("home-jf");
        assert_eq!(
            brain.client.head(url).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
}

// ===========================================================================
// 2. PLEX FULL E2E (JSON + XML fallback, modern + legacy GUIDs, allLeaves,
//    Range playback, scrobble, TOFU server_id mismatch)
// ===========================================================================

#[derive(Clone)]
struct MockPlexState {
    media: Arc<Vec<u8>>,
    xml_mode: Arc<AtomicBool>,
    scrobbles: Arc<Mutex<Vec<String>>>,
}

async fn spawn_mock_plex() -> (SocketAddr, MockPlexState, tokio::task::JoinHandle<()>) {
    let st = MockPlexState {
        media: Arc::new(sample_media_bytes()),
        xml_mode: Arc::new(AtomicBool::new(false)),
        scrobbles: Arc::new(Mutex::new(Vec::new())),
    };

    fn check_plex(headers: &HeaderMap) -> bool {
        headers
            .get("x-plex-token")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == PLEX_TOKEN)
    }

    let app = Router::new()
        .without_v07_checks()
        .route(
            "/",
            get(|State(st): State<MockPlexState>, headers: HeaderMap| async move {
                if !check_plex(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                if st.xml_mode.load(Ordering::SeqCst) {
                    return (
                        [(header::CONTENT_TYPE, "application/xml")],
                        r#"<?xml version="1.0" encoding="UTF-8"?><MediaContainer friendlyName="Attic Plex" version="1.41.2" machineIdentifier="plex-machine-xyz"/>"#,
                    )
                        .into_response();
                }
                Json(json!({
                    "MediaContainer": {
                        "friendlyName": "Attic Plex",
                        "version": "1.41.2",
                        "machineIdentifier": "plex-machine-xyz"
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/library/sections",
            get(|headers: HeaderMap| async move {
                if !check_plex(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({
                    "MediaContainer": {
                        "Directory": [
                            { "key": "1", "title": "Movies", "type": "movie" },
                            { "key": "2", "title": "TV Shows", "type": "show" }
                        ]
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/library/sections/1/all",
            get(|headers: HeaderMap| async move {
                if !check_plex(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({
                    "MediaContainer": {
                        "totalSize": 1,
                        "Metadata": [{
                            "ratingKey": "5001",
                            "type": "movie",
                            "title": "The Matrix",
                            "year": 1999,
                            "summary": "Welcome to the real world.",
                            "duration": 8160000,
                            "guid": "com.plexapp.agents.imdb://tt0133093?lang=en",
                            "Guid": [
                                { "id": "tmdb://603" },
                                { "id": "imdb://tt0133093" }
                            ],
                            "Media": [{
                                "id": 9001,
                                "duration": 8160000,
                                "bitrate": 38000,
                                "width": 3840,
                                "height": 2160,
                                "videoCodec": "hevc",
                                "audioCodec": "ac3",
                                "audioChannels": 6,
                                "container": "mkv",
                                "Part": [{
                                    "id": 9101,
                                    "key": "/library/parts/9101/1700000000/file.mkv",
                                    "file": "/home/user/plex/Movies/The.Matrix.1999.2160p.UHD.BluRay.REMUX.DV.HEVC.AC3.5.1.mkv",
                                    "size": 8192,
                                    "container": "mkv",
                                    "Stream": [
                                        { "id": 1, "streamType": 1, "codec": "hevc", "width": 3840, "height": 2160, "bitDepth": 10, "DOVIPresent": true, "DOVIProfile": 8, "DOVIBLCompatID": 1 },
                                        { "id": 2, "streamType": 2, "codec": "ac3", "channels": 6, "languageCode": "eng", "default": true }
                                    ]
                                }]
                            }]
                        }]
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/library/sections/2/all",
            get(|headers: HeaderMap| async move {
                if !check_plex(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({
                    "MediaContainer": {
                        "totalSize": 1,
                        "Metadata": [{
                            "ratingKey": "6000",
                            "type": "show",
                            "title": "Andor",
                            "Guid": [{ "id": "tmdb://83867" }, { "id": "imdb://tt9253284" }]
                        }]
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/library/sections/2/allLeaves",
            get(|headers: HeaderMap| async move {
                if !check_plex(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({
                    "MediaContainer": {
                        "totalSize": 1,
                        "Metadata": [{
                            "ratingKey": "6001",
                            "grandparentRatingKey": "6000",
                            "grandparentTitle": "Andor",
                            "type": "episode",
                            "title": "Kassa",
                            "parentIndex": 1,
                            "index": 1,
                            "Media": [{
                                "id": "9200",
                                "Part": [{
                                    "id": "9201",
                                    "key": "/library/parts/9201/1700000000/file.mkv",
                                    "file": "/home/user/plex/TV/Andor.S01E01.2160p.WEB-DL.HEVC.AC3.5.1.mkv",
                                    "size": 8192,
                                    "container": "mkv"
                                }]
                            }]
                        }]
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/library/parts/{id}/{ts}/{file}",
            get(|State(st): State<MockPlexState>, headers: HeaderMap| async move {
                if !check_plex(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                serve_ranged_bytes(&st.media, &headers, false, false)
            }),
        )
        .route(
            "/:/scrobble",
            get(|State(st): State<MockPlexState>, headers: HeaderMap, Query(q): Query<BTreeMap<String, String>>| async move {
                if !check_plex(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                st.scrobbles
                    .lock()
                    .unwrap()
                    .push(format!("scrobble:{}", q.get("key").cloned().unwrap_or_default()));
                StatusCode::OK.into_response()
            }),
        )
        .route(
            "/:/timeline",
            post(|State(st): State<MockPlexState>, headers: HeaderMap, Query(q): Query<BTreeMap<String, String>>| async move {
                if !check_plex(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                st.scrobbles.lock().unwrap().push(format!(
                    "timeline:{}:{}",
                    q.get("ratingKey").cloned().unwrap_or_default(),
                    q.get("state").cloned().unwrap_or_default()
                ));
                StatusCode::OK.into_response()
            }),
        )
        .with_state(st.clone());

    let (addr, handle) = spawn_router(app).await;
    (addr, st, handle)
}

#[tokio::test]
async fn plex_full_e2e_json_xml_fallback_range_scrobble_and_tofu_pin() {
    let (plex_addr, plex_state, _plex_srv) = spawn_mock_plex().await;
    let mut adapters = BTreeMap::new();
    adapters.insert(
        "attic-plex".into(),
        AdapterSecret {
            kind: AdapterKind::Plex,
            url: format!("http://{plex_addr}"),
            name: Some("Attic Plex".into()),
            token: Some(PLEX_TOKEN.into()),
            allow_private_network: true,
            sync_watch_state: true,
            enabled: true,
            ..Default::default()
        },
    );
    let brain = spawn_brain(adapters).await;

    // Test XML fallback on `/` probe!
    plex_state.xml_mode.store(true, Ordering::SeqCst);
    let sync_resp = brain
        .client
        .post(format!(
            "{}/api/v1/setup/adapters/attic-plex/sync",
            brain.base_url
        ))
        .header("x-velvet-admin-token", &brain.admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(sync_resp.status(), StatusCode::OK);
    let receipt: AdapterSyncReceipt = sync_resp.json().await.unwrap();
    assert_eq!(receipt.scanned, 2);
    assert_eq!(receipt.matched, 2);

    // Resolve Matrix (movie) + Andor S01E01 (episode).
    let resolve_text = brain
        .client
        .post(format!("{}/api/v1/streams/resolve", brain.base_url))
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
            device_id: None,
            preferred_audio_lang: Some("en".into()),
            preferred_subtitle_lang: Some("en".into()),
            original_language: Some("en".into()),
            work_id: None,
            unit: None,
            audio_mode: None,
            screen: None,
        })
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !resolve_text.contains(PLEX_TOKEN),
        "resolve leaked X-Plex-Token!"
    );
    let resolved: StreamResolveResponse = serde_json::from_str(&resolve_text).unwrap();
    assert_eq!(resolved.candidates.len(), 1);
    assert_eq!(resolved.candidates[0].provider, "Plex");
    assert!(
        resolved.candidates[0]
            .provenance
            .as_deref()
            .unwrap_or("")
            .starts_with("Plex · LAN")
    );

    // Play & Range-seek through Brain proxy.
    let play: Value = brain
        .client
        .post(format!("{}/api/v1/streams/play", brain.base_url))
        .json(&json!({
            "media_id": "movie:603",
            "stream_id": resolved.candidates[0].id,
            "candidate": resolved.candidates[0],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!serde_json::to_string(&play).unwrap().contains(PLEX_TOKEN));
    let url = play["direct_url"].as_str().unwrap();
    let chunk = brain
        .client
        .get(url)
        .header(header::RANGE, "bytes=512-1023")
        .send()
        .await
        .unwrap();
    assert_eq!(chunk.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        chunk.bytes().await.unwrap().as_ref(),
        &plex_state.media[512..=1023]
    );

    // Watched toggle -> Plex /:/scrobble.
    brain
        .client
        .post(format!("{}/api/v1/watched", brain.base_url))
        .json(&MarkWatchedRequest {
            media_id: "movie:603".into(),
            kind: MediaKind::Movie,
            title: "The Matrix".into(),
            watched: true,
            scope: WatchedScope::Title,
            season: None,
            episode: None,
            episodes: Vec::new(),
            work_id: None,
        })
        .send()
        .await
        .unwrap();
    for _ in 0..40 {
        if !plex_state.scrobbles.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        plex_state
            .scrobbles
            .lock()
            .unwrap()
            .iter()
            .any(|s| s == "scrobble:5001")
    );

    // TOFU server_id pin mismatch is rejected!
    let http = AdapterHttp::new().unwrap();
    let bad_pin = AdapterSecret {
        kind: AdapterKind::Plex,
        url: format!("http://{plex_addr}"),
        token: Some(PLEX_TOKEN.into()),
        server_id: Some("different-machine-id".into()),
        allow_private_network: true,
        ..Default::default()
    };
    let err = velvet_brain::adapters::plex::probe(&http, &bad_pin, "dev1")
        .await
        .unwrap_err();
    assert_eq!(err, AdapterError::ServerMismatch);
}

// ===========================================================================
// 3. WEBDAV FULL E2E (PROPFIND Depth:1, arbitrary XML ns prefix, Basic auth,
//    path traversal & cycle loop defense, filename/episode/anime matcher,
//    sidecar subtitle ticket delivery, Range streaming)
// ===========================================================================

async fn spawn_mock_webdav(
    missing_type: Arc<AtomicBool>,
) -> (SocketAddr, Arc<Vec<u8>>, tokio::task::JoinHandle<()>) {
    let media = Arc::new(sample_media_bytes());
    let media_for_route = media.clone();
    let expected_auth = {
        // Basic base64("davuser_secret:SECRET_WEBDAV_PASS_443322")
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let raw = format!("{DAV_USER}:{DAV_PASS}");
        let mut enc = String::new();
        for c in raw.as_bytes().chunks(3) {
            let b0 = c[0];
            let b1 = *c.get(1).unwrap_or(&0);
            let b2 = *c.get(2).unwrap_or(&0);
            enc.push(T[(b0 >> 2) as usize] as char);
            enc.push(T[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
            enc.push(if c.len() > 1 {
                T[(((b1 & 15) << 2) | (b2 >> 6)) as usize] as char
            } else {
                '='
            });
            enc.push(if c.len() > 2 {
                T[(b2 & 63) as usize] as char
            } else {
                '='
            });
        }
        format!("Basic {enc}")
    };

    let app = Router::new().fallback(any(move |method: Method, uri: axum::http::Uri, headers: HeaderMap| {
        let media = media_for_route.clone();
        let expected_auth = expected_auth.clone();
        let missing_type = missing_type.load(Ordering::SeqCst);
        async move {
            let authed = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v == expected_auth);
            if !authed {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            let path = uri.path();
            if method.as_str() == "PROPFIND" {
                let xml = match path {
                    // A 207 alone does not guarantee a complete listing. A failed
                    // resource type can hide the entire subtree under Movies.
                    "/dav/" | "/dav" if missing_type => r#"<multistatus xmlns="DAV:">
  <response><href>/dav/</href>
    <propstat><prop><resourcetype><collection/></resourcetype></prop><status>HTTP/1.1 200 OK</status></propstat>
  </response>
  <response><href>/dav/Movies/</href>
    <propstat><prop><getetag>revision</getetag></prop><status>HTTP/1.1 200 OK</status></propstat>
    <propstat><prop><resourcetype/></prop><status>HTTP/1.1 503 Unavailable</status></propstat>
  </response>
</multistatus>"#,
                    "/dav/" | "/dav" => r#"<?xml version="1.0" encoding="utf-8"?>
<ns0:multistatus xmlns:ns0="DAV:">
  <ns0:response>
    <ns0:href>/dav/</ns0:href>
    <ns0:propstat><ns0:prop><ns0:resourcetype><ns0:collection/></ns0:resourcetype></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat>
  </ns0:response>
  <ns0:response>
    <ns0:href>/dav/Movies/</ns0:href>
    <ns0:propstat><ns0:prop><ns0:resourcetype><ns0:collection/></ns0:resourcetype></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat>
  </ns0:response>
  <ns0:response>
    <ns0:href>/dav/Anime/</ns0:href>
    <ns0:propstat><ns0:prop><ns0:resourcetype><ns0:collection/></ns0:resourcetype></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat>
  </ns0:response>
  <ns0:response>
    <ns0:href>/dav/../etc/passwd</ns0:href>
    <ns0:propstat><ns0:prop><ns0:resourcetype/><ns0:getcontentlength>99</ns0:getcontentlength></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat>
  </ns0:response>
  <ns0:response>
    <ns0:href>https://evil.example/steal.mkv</ns0:href>
    <ns0:propstat><ns0:prop><ns0:resourcetype/><ns0:getcontentlength>99</ns0:getcontentlength></ns0:prop><ns0:status>HTTP/1.1 200 OK</ns0:status></ns0:propstat>
  </ns0:response>
</ns0:multistatus>"#,
                    "/dav/Movies/" => r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/Movies/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/Movies/Blade.Runner.2049.2017.%7Btmdb-335984%7D.2160p.WEB-DL.HEVC.AC3.5.1.mkv</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype/>
        <D:getcontentlength>8192</D:getcontentlength>
        <D:getetag>"br2049-v1"</D:getetag>
        <D:getlastmodified>Wed, 01 Jan 2025 00:00:00 GMT</D:getlastmodified>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/Movies/Blade.Runner.2049.2017.%7Btmdb-335984%7D.2160p.WEB-DL.HEVC.AC3.5.1.en.srt</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype/>
        <D:getcontentlength>64</D:getcontentlength>
        <D:getetag>"br2049-sub-v1"</D:getetag>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#,
                    "/dav/Anime/" => r#"<?xml version="1.0" encoding="utf-8"?>
<multistatus xmlns="DAV:">
  <response>
    <href>/dav/Anime/</href>
    <propstat><prop><resourcetype><collection/></resourcetype></prop><status>HTTP/1.1 200 OK</status></propstat>
  </response>
  <response>
    <href>/dav/Anime/%5BSubsPlease%5D%20Frieren%20-%2005%20%5B1080p%5D.mkv</href>
    <propstat>
      <prop>
        <resourcetype/>
        <getcontentlength>8192</getcontentlength>
        <getetag>"frieren-05"</getetag>
      </prop>
      <status>HTTP/1.1 200 OK</status>
    </propstat>
  </response>
</multistatus>"#,
                    _ => return StatusCode::NOT_FOUND.into_response(),
                };
                return (
                    StatusCode::MULTI_STATUS,
                    [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
                    xml,
                )
                    .into_response();
            }
            if path.ends_with(".srt") {
                return (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/plain")],
                    "1\n00:00:01,000 --> 00:00:03,000\nCells interlinked.\n",
                )
                    .into_response();
            }
            if path.ends_with(".mkv") {
                return serve_ranged_bytes(&media, &headers, false, false);
            }
            StatusCode::NOT_FOUND.into_response()
        }
    }));

    let (addr, handle) = spawn_router(app).await;
    (addr, media, handle)
}

#[tokio::test]
async fn webdav_full_e2e_propfind_matching_sidecar_subs_and_range_play() {
    let missing_type = Arc::new(AtomicBool::new(false));
    let (dav_addr, dav_media, _dav_srv) = spawn_mock_webdav(missing_type.clone()).await;
    let mut adapters = BTreeMap::new();
    adapters.insert(
        "seedbox-dav".into(),
        AdapterSecret {
            kind: AdapterKind::Webdav,
            url: format!("http://{dav_addr}/dav"),
            name: Some("Seedbox DAV".into()),
            username: Some(DAV_USER.into()),
            password: Some(DAV_PASS.into()),
            allow_private_network: true,
            enabled: true,
            ..Default::default()
        },
    );
    let brain = spawn_brain(adapters).await;

    let sync = || {
        brain
            .client
            .post(format!(
                "{}/api/v1/setup/adapters/seedbox-dav/sync",
                brain.base_url
            ))
            .header("x-velvet-admin-token", &brain.admin_token)
            .send()
    };
    let sync_resp = sync().await.unwrap();
    assert_eq!(sync_resp.status(), StatusCode::OK);
    let receipt: AdapterSyncReceipt = sync_resp.json().await.unwrap();
    // Only the 2 legitimate videos indexed (traversal & cross-origin hrefs dropped, cycle terminated!).
    assert_eq!(receipt.scanned, 2);
    assert_eq!(receipt.matched, 1);
    assert_eq!(receipt.unmatched, 1);

    missing_type.store(true, Ordering::SeqCst);
    assert_eq!(
        sync().await.unwrap().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        brain
            .state
            .db
            .adapter_feed(None, 10, 0)
            .await
            .unwrap()
            .len(),
        2
    );
    missing_type.store(false, Ordering::SeqCst);
    assert_eq!(sync().await.unwrap().status(), StatusCode::OK);

    // Resolve Blade Runner 2049 via {tmdb-335984} filename tag.
    let resolved: StreamResolveResponse = brain
        .client
        .post(format!("{}/api/v1/streams/resolve", brain.base_url))
        .json(&StreamResolveRequest {
            media_id: "movie:335984".into(),
            ids: ExternalIds {
                tmdb: Some(335984),
                imdb: None,
                trakt: None,
            },
            kind: MediaKind::Movie,
            title: "Blade Runner 2049".into(),
            year: Some(2017),
            season: None,
            episode: None,
            device_id: None,
            preferred_audio_lang: Some("en".into()),
            preferred_subtitle_lang: Some("en".into()),
            original_language: Some("en".into()),
            work_id: None,
            unit: None,
            audio_mode: None,
            screen: None,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved.candidates.len(), 1);
    assert_eq!(resolved.candidates[0].provider, "WebDAV");
    assert!(
        resolved.candidates[0]
            .provenance
            .as_deref()
            .unwrap_or("")
            .starts_with("WebDAV · LAN")
    );

    // Play & Range fetch through Brain proxy (never leaks Basic creds!).
    let play: Value = brain
        .client
        .post(format!("{}/api/v1/streams/play", brain.base_url))
        .json(&json!({
            "media_id": "movie:335984",
            "stream_id": resolved.candidates[0].id,
            "candidate": resolved.candidates[0],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let play_str = serde_json::to_string(&play).unwrap();
    assert!(!play_str.contains(DAV_USER) && !play_str.contains(DAV_PASS));
    let url = play["direct_url"].as_str().unwrap();
    let chunk = brain
        .client
        .get(url)
        .header(header::RANGE, "bytes=0-127")
        .send()
        .await
        .unwrap();
    assert_eq!(chunk.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(chunk.bytes().await.unwrap().as_ref(), &dav_media[0..=127]);

    // Sidecar subtitle ticket serves normalized SRT without leaking WebDAV credentials.
    let variant_uid = resolved.candidates[0].id.strip_prefix("adapter:").unwrap();
    let subs = brain
        .state
        .adapters
        .subtitle_tracks(&brain.state.db, variant_uid, &["en".into()])
        .await
        .unwrap();
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].language, "en");
    let sub_resp = brain
        .client
        .get(format!("{}{}", brain.base_url, subs[0].url))
        .send()
        .await
        .unwrap();
    assert_eq!(sub_resp.status(), StatusCode::OK);
    let sub_text = sub_resp.text().await.unwrap();
    assert!(sub_text.contains("Cells interlinked."));
}

// ===========================================================================
// 4. SECURITY, SSRF, REDIRECT LEAK PREVENTION, HTTP POLICY, & SECRETS ROUND-TRIP
// ===========================================================================

#[tokio::test]
async fn security_ssrf_redirects_http_policy_and_secret_redaction() {
    // A. Cross-origin redirect NEVER leaks X-Plex-Token / X-Emby-Token to redirect target (0 hits!).
    let target_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = target_hits.clone();
    let evil_target = Router::new().fallback(any(move || {
        hits_clone.fetch_add(1, Ordering::SeqCst);
        async { "STOLEN" }
    }));
    let (evil_addr, _evil_srv) = spawn_router(evil_target).await;

    let redirector = Router::new().fallback(any(move || {
        let loc = format!("http://{evil_addr}/steal");
        async move { (StatusCode::FOUND, [(header::LOCATION, loc)], Body::empty()) }
    }));
    let (redir_addr, _redir_srv) = spawn_router(redirector).await;

    let http = AdapterHttp::new().unwrap();
    let err = http
        .execute_capped(
            NetworkScope::PrivateOptIn,
            AdapterRequest {
                method: Method::GET,
                url: reqwest::Url::parse(&format!("http://{redir_addr}/System/Info")).unwrap(),
                headers: vec![
                    ("X-Plex-Token".into(), PLEX_TOKEN.into()),
                    ("X-Emby-Token".into(), JF_TOKEN.into()),
                ],
                body: None,
                timeout: Duration::from_secs(3),
                allow_public_media_redirect: false,
                webdav_root_prefix: None,
            },
            1024,
        )
        .await
        .err()
        .expect("cross-origin redirect must be rejected");
    assert_eq!(err, AdapterError::Redirected);
    assert_eq!(
        target_hits.load(Ordering::SeqCst),
        0,
        "redirect target must receive ZERO requests"
    );

    // B. Link-local / cloud metadata IPs are ALWAYS blocked, even with PrivateOptIn!
    for forbidden in [
        "http://169.254.169.254/latest/meta-data",
        "http://100.100.100.200/latest/meta-data",
        "http://[fe80::1]:8096",
        "http://[fd00:ec2::254]/",
        "http://0.0.0.0:8096",
        "https://user:pass@example.com/dav",
        "https://example.com/dav?token=leak",
    ] {
        assert!(
            AdapterUrl::parse(forbidden, NetworkScope::PrivateOptIn).is_err(),
            "must refuse {forbidden}"
        );
    }

    // C. Public scope refuses plain HTTP and RFC1918/loopback hosts.
    for blocked_public in [
        "http://media.example.com",
        "https://192.168.1.50:8096",
        "https://127.0.0.1:32400",
        "https://nas.local:8096",
    ] {
        assert!(
            AdapterUrl::parse(blocked_public, NetworkScope::Public).is_err(),
            "Public scope must refuse {blocked_public}"
        );
    }

    // D. Debug & wire redaction check.
    let secret = AdapterSecret {
        kind: AdapterKind::Webdav,
        url: "https://dav.example.com/private/SECRET_PATH_SEGMENT".into(),
        name: Some("My DAV".into()),
        token: Some(JF_TOKEN.into()),
        username: Some(DAV_USER.into()),
        password: Some(DAV_PASS.into()),
        user_id: Some("SECRET_UID_111".into()),
        server_id: Some("SECRET_SID_222".into()),
        ..Default::default()
    };
    let dbg = format!("{secret:?}");
    for needle in [
        JF_TOKEN,
        DAV_USER,
        DAV_PASS,
        "SECRET_PATH_SEGMENT",
        "SECRET_UID_111",
        "SECRET_SID_222",
    ] {
        assert!(
            !dbg.contains(needle),
            "AdapterSecret Debug leaked {needle}: {dbg}"
        );
    }
    let url_dbg = format!(
        "{:?}",
        AdapterUrl::parse(&secret.url, NetworkScope::Public).unwrap()
    );
    assert!(!url_dbg.contains("SECRET_PATH_SEGMENT"));

    // E. HTTP setup API refuses allow_private_network=true (400) and refuses modifying host-managed adapters (409).
    let mut adapters = BTreeMap::new();
    adapters.insert(
        "lan-jf".into(),
        AdapterSecret {
            kind: AdapterKind::Jellyfin,
            url: "http://192.168.1.20:8096".into(),
            token: Some(JF_TOKEN.into()),
            allow_private_network: true,
            enabled: true,
            ..Default::default()
        },
    );
    let brain = spawn_brain(adapters).await;

    let list_resp: SetupAdaptersResponse = brain
        .client
        .get(format!("{}/api/v1/setup/adapters", brain.base_url))
        .header("x-velvet-admin-token", &brain.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_resp.adapters.len(), 1);
    assert!(list_resp.adapters[0].managed_on_host);

    let private_attempt = brain
        .client
        .post(format!("{}/api/v1/setup/adapters", brain.base_url))
        .header("x-velvet-admin-token", &brain.admin_token)
        .json(&json!({
            "id": "sneaky-lan",
            "kind": "jellyfin",
            "url": "http://192.168.1.99:8096",
            "token": "abc",
            "allow_private_network": true,
            "validate": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(private_attempt.status(), StatusCode::BAD_REQUEST);

    let modify_host_managed = brain
        .client
        .post(format!("{}/api/v1/setup/adapters", brain.base_url))
        .header("x-velvet-admin-token", &brain.admin_token)
        .json(&json!({
            "id": "lan-jf",
            "clear": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(modify_host_managed.status(), StatusCode::CONFLICT);

    // E2. Changing an adapter's URL over HTTP setup without fresh credentials MUST be
    //     refused (409 ADAPTER_REAUTH_REQUIRED) — never forwarding old tokens to a new origin!
    brain
        .state
        .upsert_adapter_entry(
            "pub-jf",
            AdapterSecret {
                kind: AdapterKind::Jellyfin,
                url: "https://media-a.example.com".into(),
                token: Some("SECRET_ORIGINAL_TOKEN".into()),
                allow_private_network: false,
                enabled: true,
                ..Default::default()
            },
            false,
            false,
        )
        .unwrap();
    let (_, gen_before_remove) = brain.state.adapters.active_runtime("pub-jf").unwrap();
    let url_change_no_creds = brain
        .client
        .post(format!("{}/api/v1/setup/adapters", brain.base_url))
        .header("x-velvet-admin-token", &brain.admin_token)
        .json(&json!({
            "id": "pub-jf",
            "url": "https://attacker.example.com",
            "validate": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(url_change_no_creds.status(), StatusCode::CONFLICT);

    // Library tabs are display settings: saved and listed, but no reason to
    // retire the tickets of what is playing.
    let set_tabs = async |id: &str| {
        brain
            .client
            .post(format!("{}/api/v1/setup/adapters", brain.base_url))
            .header("x-velvet-admin-token", &brain.admin_token)
            .json(&json!({
                "id": id,
                "tab_libraries": ["Home Videos"],
                "validate": false,
                "persist": true
            }))
            .send()
            .await
            .unwrap()
            .status()
    };
    assert_eq!(set_tabs("pub-jf").await, StatusCode::OK);
    let listed = brain.state.adapters.describe_all(&brain.state.db, false);
    let listed = listed.await;
    let info = listed.iter().find(|info| info.id == "pub-jf").unwrap();
    assert_eq!(info.tab_libraries, ["Home Videos"]);
    let (_, generation) = brain.state.adapters.active_runtime("pub-jf").unwrap();
    assert_eq!(generation, gen_before_remove);
    let saved = load_secrets(&brain.state.config.secrets_path).unwrap();
    assert_eq!(saved.adapters["pub-jf"].tab_libraries, ["Home Videos"]);
    assert_eq!(set_tabs("lan-jf").await, StatusCode::CONFLICT);
    // The folders of a WebDAV server are no libraries.
    let webdav_tabs = brain
        .client
        .post(format!("{}/api/v1/setup/adapters", brain.base_url))
        .header("x-velvet-admin-token", &brain.admin_token)
        .json(&json!({
            "id": "pub-dav",
            "kind": "webdav",
            "url": "https://dav.example.com/media",
            "tab_libraries": ["Concerts"],
            "validate": false,
            "persist": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(webdav_tabs.status(), StatusCode::BAD_REQUEST);

    // E3. Remove and re-add the same adapter ID: generation MUST strictly increase so
    //     any ticket minted before removal can never verify again.
    let remove_pub = brain
        .client
        .post(format!("{}/api/v1/setup/adapters", brain.base_url))
        .header("x-velvet-admin-token", &brain.admin_token)
        .json(&json!({
            "id": "pub-jf",
            "clear": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(remove_pub.status(), StatusCode::OK);
    brain
        .state
        .upsert_adapter_entry(
            "pub-jf",
            AdapterSecret {
                kind: AdapterKind::Jellyfin,
                url: "https://media-a.example.com".into(),
                token: Some("SECRET_ORIGINAL_TOKEN".into()),
                allow_private_network: false,
                enabled: true,
                ..Default::default()
            },
            false,
            false,
        )
        .unwrap();
    let (_, gen_after_readd) = brain.state.adapters.active_runtime("pub-jf").unwrap();
    assert!(
        gen_after_readd > gen_before_remove,
        "re-added adapter generation must strictly exceed prior generation ({gen_after_readd} <= {gen_before_remove})"
    );

    // F. secrets.toml preserves malformed [adapters.typo] verbatim on unrelated save,
    //    and VELVET_ADAPTER_* env overrides match longest suffix first without persisting.
    let dir = tempfile::tempdir().unwrap();
    let spath = dir.path().join("secrets.toml");
    std::fs::write(
        &spath,
        r#"tmdb_api_key = "tmdb-1"

[adapters.good]
kind = "jellyfin"
url = "https://jf.example.com/SECRET_PATH"
token = "SECRET_JF_TOK"

[adapters.typo]
kind = "jellyfin"
url = "https://typo.example.com/SECRET_TYPO"
unknown_flag = true
"#,
    )
    .unwrap();
    let mut loaded = load_secrets(&spath).unwrap();
    assert!(loaded.adapters["typo"].problem.is_some());
    assert!(loaded.adapters["typo"].managed_on_host());
    set_secret_slot(&mut loaded, "realdebrid", Some("rd-new".into())).unwrap();
    write_secrets_atomic(&spath, &loaded).unwrap();
    let rewritten = std::fs::read_to_string(&spath).unwrap();
    assert!(
        rewritten.contains("unknown_flag = true"),
        "malformed adapter entry must survive verbatim: {rewritten}"
    );
    assert!(rewritten.contains("SECRET_TYPO"));
}

#[test]
fn goose_v2_owned_adapter_tie_break_and_veto_preservation() {
    use velvet_proto::{OpticalAudioBadge, StreamCandidate};
    use velvet_ranker::{
        CandidateSignals, ContainerTruth, DeviceCaps, IdentityTier, RoomPrefs, TruthCodec,
        rank_candidates_v2,
    };

    let filename = "Arrival.2016.2160p.UHD.BluRay.HDR10.TrueHD.7.1.HEVC-GROUP.mkv";
    let av1_filename = "Arrival.2016.2160p.WEB-DL.AV1.HDR10.TrueHD.7.1-GROUP.mkv";
    let mut profile = DeviceProfile::generic("tv-test");
    profile.supports_hevc = true;
    profile.supports_av1 = false;
    profile.supports_hdr10 = true;
    profile.supports_dolby_vision = false;
    profile.max_height = 2160;
    let caps = DeviceCaps::from(&profile);
    let room = RoomPrefs {
        duration_secs: 116 * 60,
        duration_trusted: true,
        ..Default::default()
    };

    let make_candidate = |id: &str, provider: &str, name: &str, seeders: u32| StreamCandidate {
        id: id.into(),
        provider: provider.into(),
        debrid_provider: (provider != "Jellyfin").then(|| "realdebrid".into()),
        raw_title: name.into(),
        filename: Some(name.into()),
        info_hash: Some("0123456789abcdef0123456789abcdef01234567".into()),
        file_idx: Some(0),
        direct_url: None,
        size_bytes: 28_000_000_000,
        seeders,
        cached: true,
        parsed: velvet_ranker::parse_release(name, Some(name)),
        score: 0,
        optical_badge: OpticalAudioBadge::Unknown,
        veto: 0,
        why: 0,
        provenance: None,
        veto_line: None,
        release_group: None,
        print: None,
    };

    // Case 1: Equivalent quality — owned LAN adapter beats remote debrid with 500 seeders
    // regardless of input order, and surfaces the "Jellyfin · LAN" provenance prefix.
    let remote = make_candidate("rd-1", "Torrentio", filename, 500);
    let owned = make_candidate("adapter:jf.abcd1234", "Jellyfin", filename, 0);
    let owned_sig = CandidateSignals {
        identity: IdentityTier::Exact,
        source_label: Some("Jellyfin · LAN".into()),
        prefer_tie: true,
        ..Default::default()
    };
    let remote_sig = CandidateSignals {
        identity: IdentityTier::Exact,
        ..Default::default()
    };

    let mut pair = vec![remote.clone(), owned];
    rank_candidates_v2(&mut pair, &caps, &room, &[remote_sig.clone(), owned_sig]);
    assert_eq!(pair[0].id, "adapter:jf.abcd1234");
    assert!(
        pair[0]
            .provenance
            .as_deref()
            .unwrap_or_default()
            .starts_with("Jellyfin · LAN"),
        "expected Jellyfin · LAN provenance, got {:?}",
        pair[0].provenance
    );

    // Case 2: Vetoed owned file (AV1 on a non-AV1 TV) still gets hard-vetoed
    // and loses to a compatible remote stream despite `prefer_tie: true`.
    let bad_owned = make_candidate("adapter:jf.bad0", "Jellyfin", av1_filename, 0);
    let bad_sig = CandidateSignals {
        identity: IdentityTier::Exact,
        source_label: Some("Jellyfin · LAN".into()),
        prefer_tie: true,
        truth: Some(ContainerTruth {
            vcodec: Some(TruthCodec::Av1),
            height: 2160,
            ..Default::default()
        }),
        ..Default::default()
    };

    let mut veto_pair = vec![bad_owned, remote];
    rank_candidates_v2(&mut veto_pair, &caps, &room, &[bad_sig, remote_sig]);
    assert_eq!(
        veto_pair[0].id, "rd-1",
        "compatible remote must beat vetoed owned file"
    );
    assert_ne!(
        veto_pair[1].veto, 0,
        "veto bit must still be set on incompatible owned file"
    );
}

// ===========================================================================
// 5. CONCURRENT CRAWLS: speculative Jellyfin pages against a server that caps
//    `Limit`, multi-page Plex sections + bounded per-show allLeaves fallback,
//    and a wide WebDAV tree crawled with ordered PROPFIND prefetch must index
//    every item exactly once, as a sequential crawl would.
// ===========================================================================

fn crawl_json(body: Value) -> Response {
    let mut resp = Json(body).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

fn crawl_qnum(q: &std::collections::HashMap<String, String>, key: &str) -> usize {
    q.get(key).and_then(|v| v.parse().ok()).unwrap_or(0)
}

/// Jellyfin mock that returns at most 7 items per page whatever `Limit` asks.
async fn spawn_short_page_jellyfin(items_calls: Arc<AtomicUsize>) -> SocketAddr {
    const MOVIES: usize = 40;
    const SERVER_PAGE_CAP: usize = 7;
    let app = Router::new()
        .route("/System/Info", get(|| async { crawl_json(json!({"Id": "jf-order", "ServerName": "Order", "Version": "10.10.3"})) }))
        .route("/Users/Me", get(|| async { crawl_json(json!({"Id": "user", "Policy": {"IsDisabled": false}})) }))
        .route(
            "/Users/user/Items",
            get(move |Query(q): Query<std::collections::HashMap<String, String>>| {
                let items_calls = items_calls.clone();
                async move {
                    if q.get("IncludeItemTypes").is_some_and(|t| t == "Series") {
                        return crawl_json(json!({"Items": [], "TotalRecordCount": 0}));
                    }
                    items_calls.fetch_add(1, Ordering::SeqCst);
                    let start = crawl_qnum(&q, "StartIndex");
                    let take = crawl_qnum(&q, "Limit").clamp(1, SERVER_PAGE_CAP);
                    let items: Vec<Value> = (start..MOVIES.min(start + take))
                        .map(|i| {
                            let id = format!("m{i:03}");
                            json!({
                                "Id": id, "Name": format!("Order Movie {i:03}"), "Type": "Movie",
                                "ProductionYear": 2001, "ProviderIds": {"Tmdb": (700_000 + i).to_string()},
                                "MediaSources": [{"Id": id, "Path": format!("/m/{i}.mkv"), "Container": "mkv",
                                                  "Size": 1000, "MediaStreams": []}]
                            })
                        })
                        .collect();
                    crawl_json(json!({"Items": items, "TotalRecordCount": MOVIES}))
                }
            }),
        );
    spawn_router(app).await.0
}

/// Plex mock: movie sections paged 10 at a time, plus a show section whose
/// section-level allLeaves 404s so episodes come from per-show fallbacks.
async fn spawn_fallback_plex() -> SocketAddr {
    const PAGE: usize = 10;
    fn movie(key: usize) -> Value {
        json!({
            "ratingKey": key.to_string(), "type": "movie", "title": format!("Plex Order {key}"),
            "year": 2002, "guid": format!("plex://movie/{key}"),
            "Guid": [{"id": format!("tmdb://{}", 800_000 + key)}],
            "Media": [{"id": key, "container": "mkv", "Part": [{"id": key, "key": format!("/library/parts/{key}/1/file.mkv"),
                       "file": format!("/data/{key}.mkv"), "size": 1000, "container": "mkv"}]}]
        })
    }
    fn page(
        q: &std::collections::HashMap<String, String>,
        keys: Vec<usize>,
        item: impl Fn(usize) -> Value,
    ) -> Response {
        let start = crawl_qnum(q, "X-Plex-Container-Start");
        let size = crawl_qnum(q, "X-Plex-Container-Size").clamp(1, PAGE);
        let total = keys.len();
        let items: Vec<Value> = keys.into_iter().skip(start).take(size).map(item).collect();
        let mut resp = crawl_json(
            json!({"MediaContainer": {"totalSize": total, "size": items.len(), "Metadata": items}}),
        );
        resp.headers_mut().insert(
            "X-Plex-Container-Start",
            HeaderValue::from_str(&start.to_string()).unwrap(),
        );
        resp.headers_mut().insert(
            "X-Plex-Container-Total-Size",
            HeaderValue::from_str(&total.to_string()).unwrap(),
        );
        resp
    }
    let app = Router::new()
        .route("/", get(|| async {
            crawl_json(json!({"MediaContainer": {"friendlyName": "Order Plex", "version": "1.40.0", "machineIdentifier": "order-plex"}}))
        }))
        .route("/library/sections", get(|| async {
            crawl_json(json!({"MediaContainer": {"Directory": [
                {"key": "1", "title": "Movies", "type": "movie"},
                {"key": "2", "title": "Shows", "type": "show"},
                {"key": "3", "title": "More Movies", "type": "movie"}
            ]}}))
        }))
        .route(
            "/library/sections/{section}/{what}",
            get(|AxumPath((section, what)): AxumPath<(String, String)>, Query(q): Query<std::collections::HashMap<String, String>>| async move {
                match (section.as_str(), what.as_str()) {
                    ("1", "all") => page(&q, (1000..1025).collect(), movie),
                    ("3", "all") => page(&q, (3000..3012).collect(), movie),
                    ("2", "all") => page(&q, (2000..2009).collect(), |key| json!({
                        "ratingKey": key.to_string(), "type": "show", "title": format!("Order Show {key}"),
                        "guid": format!("plex://show/{key}"), "Guid": [{"id": format!("tmdb://{}", 900_000 + key)}]
                    })),
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }),
        )
        .route(
            "/library/metadata/{key}/allLeaves",
            get(|AxumPath(key): AxumPath<usize>, Query(q): Query<std::collections::HashMap<String, String>>| async move {
                if !(2000..2009).contains(&key) {
                    return StatusCode::NOT_FOUND.into_response();
                }
                let eps: Vec<usize> = (0..3).map(|e| 50_000 + (key - 2000) * 3 + e).collect();
                page(&q, eps, |ep| {
                    let n = ep - 50_000;
                    json!({
                        "ratingKey": ep.to_string(), "type": "episode", "title": format!("Episode {}", n % 3 + 1),
                        "grandparentRatingKey": key.to_string(), "parentIndex": 1, "index": n % 3 + 1,
                        "Media": [{"id": ep, "container": "mkv", "Part": [{"id": ep, "key": format!("/library/parts/{ep}/1/file.mkv"),
                                   "file": format!("/data/tv/{ep}.mkv"), "size": 1000, "container": "mkv"}]}]
                    })
                })
            }),
        );
    spawn_router(app).await.0
}

/// WebDAV mock: 12 movie folders and 4 shows x 2 seasons x 3 episodes.
async fn spawn_wide_webdav() -> SocketAddr {
    fn entry(href: &str, collection: bool) -> String {
        let rt = if collection {
            "<d:resourcetype><d:collection/></d:resourcetype>"
        } else {
            "<d:resourcetype/>"
        };
        format!(
            "<d:response><d:href>{href}</d:href><d:propstat><d:prop>{rt}<d:getetag>\"e\"</d:getetag>\
                 <d:getcontentlength>1000</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
        )
    }
    let app = Router::new().fallback(any(|method: Method, uri: axum::http::Uri| async move {
        if method.as_str() != "PROPFIND" {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let path = uri.path().trim_end_matches('/').to_owned() + "/";
        let segs: Vec<&str> = path
            .trim_start_matches("/dav")
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        let children: Vec<(String, bool)> = match segs.as_slice() {
            [] => vec![("Movies".into(), true), ("Shows".into(), true)],
            ["Movies"] => (0..12)
                .map(|i| (format!("Order.Film.{i:02}.2003"), true))
                .collect(),
            ["Movies", dir] => vec![(format!("{dir}.1080p.mkv"), false)],
            ["Shows"] => (0..4).map(|i| (format!("Order.Show.{i}"), true)).collect(),
            ["Shows", _] => (1..=2).map(|k| (format!("Season.{k}"), true)).collect(),
            ["Shows", show, season] => {
                let k = season.trim_start_matches("Season.");
                (1..=3)
                    .map(|e| (format!("{show}.S0{k}E0{e}.mkv"), false))
                    .collect()
            }
            _ => return StatusCode::NOT_FOUND.into_response(),
        };
        let mut body = String::from("<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\">");
        body.push_str(&entry(&path, true));
        for (name, collection) in children {
            let href = if collection {
                format!("{path}{name}/")
            } else {
                format!("{path}{name}")
            };
            body.push_str(&entry(&href, collection));
        }
        body.push_str("</d:multistatus>");
        (
            StatusCode::from_u16(207).unwrap(),
            [(header::CONTENT_TYPE, "application/xml")],
            body,
        )
            .into_response()
    }));
    spawn_router(app).await.0
}

#[tokio::test]
async fn concurrent_crawls_index_every_item_exactly_once() {
    let jf_calls = Arc::new(AtomicUsize::new(0));
    let jf = spawn_short_page_jellyfin(jf_calls.clone()).await;
    let plex = spawn_fallback_plex().await;
    let dav = spawn_wide_webdav().await;
    let mut adapters = BTreeMap::new();
    let secret = |kind, url: String| AdapterSecret {
        kind,
        url,
        token: Some("order-token".into()),
        allow_private_network: true,
        enabled: true,
        ..Default::default()
    };
    adapters.insert(
        "jf-order".into(),
        secret(AdapterKind::Jellyfin, format!("http://{jf}")),
    );
    adapters.insert(
        "plex-order".into(),
        secret(AdapterKind::Plex, format!("http://{plex}")),
    );
    adapters.insert(
        "dav-order".into(),
        secret(AdapterKind::Webdav, format!("http://{dav}/dav")),
    );
    let brain = spawn_brain(adapters).await;

    let sync = |id: &'static str| {
        let req = brain
            .client
            .post(format!(
                "{}/api/v1/setup/adapters/{id}/sync",
                brain.base_url
            ))
            .header("x-velvet-admin-token", &brain.admin_token);
        async move {
            let resp = req.send().await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{id} sync");
            resp.json::<AdapterSyncReceipt>().await.unwrap()
        }
    };

    let jf_receipt = sync("jf-order").await;
    assert_eq!(jf_receipt.state, AdapterSyncState::Ok);
    assert_eq!(
        jf_receipt.scanned, 40,
        "short server pages: every movie exactly once"
    );
    assert!(
        jf_calls.load(Ordering::SeqCst) >= 6,
        "40 items at <=7 per page need >=6 pages"
    );

    let plex_receipt = sync("plex-order").await;
    assert_eq!(plex_receipt.state, AdapterSyncState::Ok);
    assert_eq!(
        plex_receipt.scanned,
        25 + 9 * 3 + 12,
        "paged movies + per-show episodes + second section"
    );
    assert_eq!(
        plex_receipt.matched, plex_receipt.scanned,
        "episodes inherit their show's TMDb id"
    );

    let dav_receipt = sync("dav-order").await;
    assert_eq!(dav_receipt.state, AdapterSyncState::Ok);
    assert_eq!(
        dav_receipt.scanned,
        12 + 4 * 2 * 3,
        "every folder listed once"
    );
}

// Two titles, more than a page of episodes, two copies of S1E1, and Specials.
// No TMDb key or metadata service is available to supply a fallback.
async fn jellyfin_series_fixture() -> BrainFixture {
    use velvet_db::adapters::{AdapterItemUpdate, AdapterUnit};
    let (addr, _, _server) = spawn_mock_jellyfin().await;
    let brain = spawn_brain(BTreeMap::from([(
        "home-jf".into(),
        AdapterSecret {
            kind: AdapterKind::Jellyfin,
            url: format!("http://{addr}"),
            token: Some(JF_TOKEN.into()),
            allow_private_network: true,
            enabled: true,
            ..Default::default()
        },
    )]))
    .await;
    brain
        .client
        .post(format!(
            "{}/api/v1/setup/adapters/home-jf/sync",
            brain.base_url
        ))
        .header("x-velvet-admin-token", &brain.admin_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let db = &brain.state.db;
    let scope = db.adapter_scope("home-jf").await.unwrap().unwrap();
    let template = db
        .adapter_search("Severance", None, 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let rows: Vec<_> = (1..=27)
        .map(|i| {
            let mut item = template.clone();
            item.item_uid = format!("ep{i:02}");
            item.upstream_id = format!("episode{i:02}");
            item.date_added = Some(format!("2026-01-{i:02}T12:00:00Z"));
            item.title = if i == 1 {
                "Tide Rising"
            } else {
                "Tide Turning"
            }
            .into();
            item.norm_title = velvet_db::adapters::normalize_title(&item.title);
            item.imdb_id = None;
            item.tmdb_id = Some(if i == 1 { 1112233 } else { 95396 });
            item.work_id = None;
            let (season, episode) = match i {
                2 => (0, 1),
                1 | 3 | 4 => (1, 1),
                _ => (2, i - 4),
            };
            AdapterItemUpdate {
                item,
                units: vec![AdapterUnit {
                    season,
                    episode,
                    abs_episode: None,
                }],
                variants: vec![],
            }
        })
        .collect();
    let seen = rows.iter().map(|r| r.item.item_uid.clone()).collect();
    db.publish_adapter_sync(&scope, &rows, &seen, &Default::default(), true)
        .await
        .unwrap();
    brain
}

async fn catalog_get<T: serde::de::DeserializeOwned>(brain: &BrainFixture, path: &str) -> T {
    brain
        .client
        .get(format!("{}/api/v1/{path}", brain.base_url))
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
async fn adapter_series_uses_available_episodes_for_progress_and_next_up() {
    use velvet_proto::{SeasonEpisodesResponse, SeriesDetailResponse};
    let brain = jellyfin_series_fixture().await;
    for (minute, season, episode, percent) in
        [(1, 1, 1, 42), (2, 1, 1, 100), (3, 2, 9, 35), (4, 0, 1, 25)]
    {
        let applied: Value = brain
            .client
            .post(format!("{}/api/v1/progress", brain.base_url))
            .json(&json!({
               "media_id":"series:95396","kind":"series","title":"Tide Turning",
               "season":season, "episode":episode, "position_secs":percent*30,
               "duration_secs":3000.0, "percent":percent, "watched":percent==100,
               "last_played":format!("2026-01-01T00:0{minute}:00Z")
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(applied["applied"], true);
        let detail: SeriesDetailResponse = catalog_get(&brain, "series/95396").await;
        let page: SeasonEpisodesResponse =
            catalog_get(&brain, &format!("series/95396/season/{season}")).await;
        assert_eq!(
            page.episodes[(episode - 1) as usize]
                .progress
                .as_ref()
                .unwrap()
                .percent,
            percent as f32
        );
        assert_eq!(detail.seasons[0].episode_count, 1);
        assert_eq!(detail.seasons[0].watched_count, u16::from(minute >= 2));
        assert_eq!(
            detail.seasons[0].in_progress_episode,
            (minute == 1).then_some(1)
        );
        assert_eq!(detail.seasons[2].season_number, 0);
        assert_eq!(detail.active_season, if minute <= 2 { 1 } else { 2 });
        if season > 0 {
            assert_eq!(
                serde_json::to_value(&detail.episodes).unwrap(),
                serde_json::to_value(&page.episodes).unwrap()
            );
        }
        let next = detail.next_up.unwrap();
        let expected = match minute {
            1 => (1, 1, 1260.0),
            2 => (2, 1, 0.0),
            _ => (2, 9, 1050.0),
        };
        assert_eq!((next.season, next.episode, next.resume_secs), expected);
    }
}

#[tokio::test]
async fn adapter_search_counts_titles_instead_of_episode_rows() {
    let brain = jellyfin_series_fixture().await;
    let results: Vec<MediaItem> = catalog_get(&brain, "search?q=Tide").await;
    let titles: Vec<_> = results.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(titles, ["Tide Turning", "Tide Rising"]);
    let exact: Vec<MediaItem> = catalog_get(&brain, "search?q=Tide%20Rising").await;
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].id, results[1].id);
}
