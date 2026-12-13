//! Integration and adversarial tests for adaptive catalog pagination and
//! response-cap diagnostics classification (GitHub issue #26).
//!
//! Exercises Jellyfin and Plex catalog syncs over local loopback mock servers
//! with zero external network calls:
//! - Oversized 500-item pages shrinking adaptively down to <= 250, <= 31, and 1.
//! - Jellyfin `Fields` omitting redundant top-level `MediaStreams` while still
//!   parsing `MediaSources[].MediaStreams` codec/HDR facts.
//! - Jellyfin Series adaptive paging + episode parent `ProviderIds` inheritance.
//! - Mid-crawl page-size reduction dropping in-flight `FuturesOrdered` prefetches
//!   and recalculating offsets cleanly with zero skips and zero duplicates.
//! - Single-item > 8 MiB responses returning HTTP 422 (not 502), preserving the
//!   prior snapshot, and reporting `ProviderStatus::Invalid` across both
//!   `probe=0` and `probe=1` diagnostics (with live `server_version`).
//! - Plex parity across movie `/all`, show `allLeaves`, and per-show fallback.
//! - Adversarial servers: 0-item pages with nonzero totals, capped short pages,
//!   omitted `totalSize`, oscillating payload sizes, stuck cursors, 1-item-per-page
//!   `MAX_PAGE_REQUESTS` DoS guard, and `MAX_ITEMS` (50,000) library cap.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use velvet_brain::BrainState;
use velvet_brain::adapters::{AdapterHttp, jellyfin, plex};
use velvet_brain::config::{BrainConfig, write_secrets_atomic};
use velvet_plugins::{AdapterSecret, SecretConfig};
use velvet_proto::{
    AdapterKind, AdapterSyncReceipt, AdapterSyncState, DiagnosticsReport, ExternalIds, MediaKind,
    ProviderStatus, StreamResolveRequest, StreamResolveResponse,
};

const JF_TOKEN: &str = "ADAPTIVE_TEST_JF_TOKEN_001";
const PLEX_TOKEN: &str = "ADAPTIVE_TEST_PLEX_TOKEN_001";
const MAX_PAGE_REQUESTS: usize = 4_000;
const MAX_ITEMS: usize = 50_000;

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
        name: "Adaptive Test Brain".into(),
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

fn json_response(body: String) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response()
}

fn jf_secret(addr: SocketAddr) -> AdapterSecret {
    AdapterSecret {
        kind: AdapterKind::Jellyfin,
        url: format!("http://{addr}"),
        name: Some("Test Jellyfin".into()),
        token: Some(JF_TOKEN.into()),
        allow_private_network: true,
        enabled: true,
        ..Default::default()
    }
}

fn plex_secret(addr: SocketAddr) -> AdapterSecret {
    AdapterSecret {
        kind: AdapterKind::Plex,
        url: format!("http://{addr}"),
        name: Some("Test Plex".into()),
        token: Some(PLEX_TOKEN.into()),
        allow_private_network: true,
        enabled: true,
        ..Default::default()
    }
}

fn check_jf_auth(headers: &HeaderMap) -> bool {
    headers
        .get("x-emby-token")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == JF_TOKEN)
}

fn check_plex_auth(headers: &HeaderMap) -> bool {
    headers
        .get("x-plex-token")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == PLEX_TOKEN)
}

async fn post_sync(brain: &BrainFixture, adapter_id: &str) -> reqwest::Response {
    brain
        .client
        .post(format!(
            "{}/api/v1/setup/adapters/{adapter_id}/sync",
            brain.base_url
        ))
        .header("x-velvet-admin-token", &brain.admin_token)
        .send()
        .await
        .unwrap()
}

async fn get_diagnostics(brain: &BrainFixture, probe: bool) -> DiagnosticsReport {
    let url = if probe {
        format!("{}/api/v1/diagnostics?probe=1", brain.base_url)
    } else {
        format!("{}/api/v1/diagnostics?probe=0", brain.base_url)
    };
    brain
        .client
        .get(url)
        .header("x-velvet-admin-token", &brain.admin_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn all_indexed_upstream_ids(brain: &BrainFixture, expected: usize) -> Vec<String> {
    let items = brain
        .state
        .db
        .adapter_feed(None, expected.saturating_add(500), 0)
        .await
        .unwrap();
    items.into_iter().map(|i| i.upstream_id).collect()
}

fn assert_exact_id_set(ids: &[String], expected: &HashSet<String>, label: &str) {
    let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
    assert_eq!(
        unique.len(),
        ids.len(),
        "{label}: duplicate items indexed (total={}, unique={})",
        ids.len(),
        unique.len()
    );
    assert_eq!(
        unique.len(),
        expected.len(),
        "{label}: item count mismatch (got={}, expected={})",
        unique.len(),
        expected.len()
    );
    for want in expected {
        assert!(
            unique.contains(want.as_str()),
            "{label}: missing expected upstream_id {want}"
        );
    }
}

/// Format a Jellyfin Movie JSON object with optional unknown padding field and
/// optional rich `MediaSources[].MediaStreams` codec/HDR metadata.
fn write_jf_movie(out: &mut String, idx: usize, pad: &str, with_streams: bool) {
    let tmdb = 100_000 + idx;
    let streams = if with_streams {
        r#","MediaStreams":[{"Type":"Video","Index":0,"Codec":"hevc","Width":3840,"Height":2160,"BitDepth":10,"VideoRangeType":"DOVIWithHDR10","DvProfile":8,"DvBlSignalCompatibilityId":1},{"Type":"Audio","Index":1,"Codec":"ac3","Channels":6,"Language":"eng","IsDefault":true}]"#
    } else {
        ""
    };
    let pad_field = if pad.is_empty() {
        String::new()
    } else {
        format!(r#","MockPad":"{pad}""#)
    };
    let _ = write!(
        out,
        r#"{{"Id":"m{idx}","Name":"Movie {idx}","Type":"Movie","ProductionYear":2024,"Path":"/srv/media/Movies/Movie.{idx}.2024.2160p.mkv","ProviderIds":{{"Tmdb":"{tmdb}"}},"MediaSources":[{{"Id":"ms{idx}","Path":"/srv/media/Movies/Movie.{idx}.2024.2160p.mkv","Container":"mkv","Size":8192,"SupportsDirectStream":true{streams}}}]{pad_field}}}"#
    );
}

fn write_plex_movie(out: &mut String, idx: usize, pad: &str) {
    let rating_key = 10_000 + idx;
    let part_id = 50_000 + idx;
    let tmdb = 200_000 + idx;
    let pad_field = if pad.is_empty() {
        String::new()
    } else {
        format!(r#","mockPad":"{pad}""#)
    };
    let _ = write!(
        out,
        r#"{{"ratingKey":"{rating_key}","type":"movie","title":"Plex Movie {idx}","year":2024,"Guid":[{{"id":"tmdb://{tmdb}"}}],"Media":[{{"id":{part_id},"container":"mkv","Part":[{{"id":{part_id},"key":"/library/parts/{part_id}/1700000000/file.mkv","file":"/srv/media/Plex/Movie.{idx}.mkv","size":8192,"container":"mkv"}}]}}]{pad_field}}}"#
    );
}

fn write_plex_episode(out: &mut String, show_key: &str, idx: usize, pad: &str) {
    let rating_key = 600_000 + idx;
    let part_id = 700_000 + idx;
    let season = (idx / 100) + 1;
    let ep = (idx % 100) + 1;
    let pad_field = if pad.is_empty() {
        String::new()
    } else {
        format!(r#","mockPad":"{pad}""#)
    };
    let _ = write!(
        out,
        r#"{{"ratingKey":"{rating_key}","grandparentRatingKey":"{show_key}","grandparentTitle":"Adaptive Show","type":"episode","title":"Ep {idx}","parentIndex":{season},"index":{ep},"Media":[{{"id":{part_id},"container":"mkv","Part":[{{"id":{part_id},"key":"/library/parts/{part_id}/1700000000/file.mkv","file":"/srv/media/Plex/Show.S{season:02}E{ep:02}.mkv","size":8192,"container":"mkv"}}]}}]{pad_field}}}"#
    );
}

// ===========================================================================
// 1. Jellyfin issue #26 repro: oversized 500-item page -> adaptive shrink,
//    deep shrink (<= 31 and down to 1), Fields check & MediaStreams facts
// ===========================================================================

#[derive(Clone)]
struct JfPagedMock {
    total_items: Arc<AtomicUsize>,
    pad: Arc<Mutex<String>>,
    with_streams: Arc<AtomicBool>,
    item_requests: Arc<Mutex<Vec<(usize, usize, String)>>>,
}

async fn spawn_jf_paged_mock(
    total_items: usize,
    pad_bytes: usize,
    with_streams: bool,
) -> (SocketAddr, JfPagedMock, tokio::task::JoinHandle<()>) {
    let st = JfPagedMock {
        total_items: Arc::new(AtomicUsize::new(total_items)),
        pad: Arc::new(Mutex::new("x".repeat(pad_bytes))),
        with_streams: Arc::new(AtomicBool::new(with_streams)),
        item_requests: Arc::new(Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .without_v07_checks()
        .route(
            "/System/Info",
            get(|headers: HeaderMap| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({
                    "Id": "jf-adaptive-001",
                    "ServerName": "Adaptive Jellyfin",
                    "Version": "10.10.7"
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
                    "Items": [{ "Id": "lib1", "Name": "Movies", "Type": "CollectionFolder" }],
                    "TotalRecordCount": 1
                }))
                .into_response()
            }),
        )
        .route(
            concat!("/Users", "/{uid}/Items"),
            get(
                |State(st): State<JfPagedMock>,
                 headers: HeaderMap,
                 Query(q): Query<BTreeMap<String, String>>| async move {
                    if !check_jf_auth(&headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    let types = q.get("IncludeItemTypes").map(String::as_str).unwrap_or("");
                    if types == "Series" {
                        return json_response(r#"{"Items":[],"TotalRecordCount":0}"#.into());
                    }
                    let start: usize = q
                        .get("StartIndex")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let limit: usize = q.get("Limit").and_then(|s| s.parse().ok()).unwrap_or(500);
                    let fields = q.get("Fields").cloned().unwrap_or_default();
                    st.item_requests
                        .lock()
                        .unwrap()
                        .push((start, limit, fields));

                    let total = st.total_items.load(Ordering::SeqCst);
                    let end = start.saturating_add(limit).min(total);
                    let pad = st.pad.lock().unwrap().clone();
                    let with_streams = st.with_streams.load(Ordering::SeqCst);
                    let count = end.saturating_sub(start);
                    let mut body = String::with_capacity(count * (pad.len() + 512) + 64);
                    body.push_str(r#"{"Items":["#);
                    for (i, idx) in (start..end).enumerate() {
                        if i > 0 {
                            body.push(',');
                        }
                        write_jf_movie(&mut body, idx, &pad, with_streams);
                    }
                    let _ = write!(body, r#"],"TotalRecordCount":{total}}}"#);
                    json_response(body)
                },
            ),
        )
        .with_state(st.clone());

    let (addr, handle) = spawn_router(app).await;
    (addr, st, handle)
}

#[tokio::test]
async fn jellyfin_oversized_500_page_shrinks_and_indexes_all_with_media_streams_facts() {
    // 600 items * ~20 KiB -> 500-item page is ~10 MiB (> 8 MiB cap), 250-item page is ~5 MiB (<= 8 MiB).
    let (addr, mock, _srv) = spawn_jf_paged_mock(600, 20_000, true).await;
    let mut adapters = BTreeMap::new();
    adapters.insert("home-jf".into(), jf_secret(addr));
    let brain = spawn_brain(adapters).await;

    let resp = post_sync(&brain, "home-jf").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let receipt: AdapterSyncReceipt = resp.json().await.unwrap();
    assert_eq!(receipt.state, AdapterSyncState::Ok);
    assert_eq!(receipt.scanned, 600);

    // Verify Fields includes MediaSources, omits redundant top-level MediaStreams,
    // and Limit shrank from 500 to <= 250.
    let reqs = mock.item_requests.lock().unwrap().clone();
    assert!(!reqs.is_empty());
    assert_eq!(reqs[0].0, 0);
    assert_eq!(reqs[0].1, 500);
    assert!(
        reqs.iter().any(|(_, lim, _)| *lim <= 250),
        "expected adaptive shrink to <= 250, saw requests: {reqs:?}"
    );
    for (_, _, fields) in &reqs {
        let tokens: Vec<&str> = fields.split(',').collect();
        assert!(
            tokens.contains(&"MediaSources"),
            "Fields must include MediaSources, got: {fields}"
        );
        assert!(
            !tokens.contains(&"MediaStreams"),
            "Fields must omit redundant top-level MediaStreams, got: {fields}"
        );
    }

    // Verify ALL 600 items indexed with zero skips and zero duplicates.
    let ids = all_indexed_upstream_ids(&brain, 600).await;
    let expected: HashSet<String> = (0..600).map(|i| format!("m{i}")).collect();
    assert_exact_id_set(&ids, &expected, "jellyfin 600-item shrink");

    // Verify MediaSources[].MediaStreams codec/HDR facts were parsed and persisted!
    let item_uid = brain.state.adapters.mint_item_uid("home-jf", "m0");
    let cands = brain
        .state
        .db
        .adapter_candidates_for_item(&item_uid)
        .await
        .unwrap();
    assert_eq!(cands.len(), 1);
    let facts_hash = cands[0].variant.facts_hash.clone();
    let facts_map = brain
        .state
        .db
        .release_facts(&[(facts_hash.clone(), 0)])
        .await
        .unwrap();
    let facts = facts_map
        .get(&(facts_hash, 0))
        .expect("expected parsed MediaSources[].MediaStreams facts");
    assert_eq!(facts.vcodec.as_deref(), Some("hevc"));
    assert_eq!(facts.width, Some(3840));
    assert_eq!(facts.height, Some(2160));
    assert_eq!(facts.hdr.as_deref(), Some("dv_hdr10"));
    assert_eq!(facts.dv_profile, Some(8));
    assert!(facts.audio_tracks_json.contains("ac3"));

    // Diagnostics reports Ok with zero problems.
    let diag = get_diagnostics(&brain, true).await;
    assert_eq!(diag.adapters.len(), 1);
    assert_eq!(diag.adapters[0].status, ProviderStatus::Ok);
    assert_eq!(diag.adapters[0].problem, None);
    assert_eq!(diag.adapters[0].item_count, Some(600));
}

#[tokio::test]
async fn jellyfin_deep_shrink_below_31_and_down_to_1_succeeds() {
    // Part A: 70 items * 250 KiB -> 70 items = 17.5 MiB, 62 items = 15.5 MiB (> 8 MiB),
    // 31 items = 7.75 MiB (<= 8 MiB)! Shrinks 500 -> 250 -> 125 -> 62 -> 31 and succeeds.
    let (addr_31, mock_31, _srv1) = spawn_jf_paged_mock(70, 250 * 1024, false).await;
    let mut adapters = BTreeMap::new();
    adapters.insert("jf-deep".into(), jf_secret(addr_31));
    let brain = spawn_brain(adapters).await;

    let resp = post_sync(&brain, "jf-deep").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let receipt: AdapterSyncReceipt = resp.json().await.unwrap();
    assert_eq!(receipt.state, AdapterSyncState::Ok);
    assert_eq!(receipt.scanned, 70);

    let lims: Vec<usize> = mock_31
        .item_requests
        .lock()
        .unwrap()
        .iter()
        .map(|(_, l, _)| *l)
        .collect();
    assert!(
        lims.contains(&31),
        "expected deep shrink to Limit=31, saw limits: {lims:?}"
    );
    let ids = all_indexed_upstream_ids(&brain, 70).await;
    let expected: HashSet<String> = (0..70).map(|i| format!("m{i}")).collect();
    assert_exact_id_set(&ids, &expected, "jellyfin deep shrink <= 31");

    // Part B: 3 items * 5 MiB -> 2 items = 10 MiB (> 8 MiB), 1 item = 5 MiB (<= 8 MiB).
    // Shrinks all the way down to Limit=1 and still succeeds!
    let (addr_1, mock_1, _srv2) = spawn_jf_paged_mock(3, 5 * 1024 * 1024, false).await;
    let mut adapters2 = BTreeMap::new();
    adapters2.insert("jf-one".into(), jf_secret(addr_1));
    let brain2 = spawn_brain(adapters2).await;

    let resp2 = post_sync(&brain2, "jf-one").await;
    assert_eq!(resp2.status(), StatusCode::OK);
    let receipt2: AdapterSyncReceipt = resp2.json().await.unwrap();
    assert_eq!(receipt2.state, AdapterSyncState::Ok);
    assert_eq!(receipt2.scanned, 3);

    let lims2: Vec<usize> = mock_1
        .item_requests
        .lock()
        .unwrap()
        .iter()
        .map(|(_, l, _)| *l)
        .collect();
    assert!(
        lims2.contains(&1),
        "expected shrink down to Limit=1, saw limits: {lims2:?}"
    );
    let ids2 = all_indexed_upstream_ids(&brain2, 3).await;
    let expected2: HashSet<String> = (0..3).map(|i| format!("m{i}")).collect();
    assert_exact_id_set(&ids2, &expected2, "jellyfin shrink down to 1");
}

// ===========================================================================
// 2. Jellyfin Series adaptive paging + episode parent ProviderIds inheritance
// ===========================================================================

#[tokio::test]
async fn jellyfin_series_adaptive_paging_preserves_episode_provider_ids() {
    #[derive(Clone)]
    struct SeriesMock {
        pad: Arc<String>,
        series_limits: Arc<Mutex<Vec<(usize, usize)>>>,
    }
    let st = SeriesMock {
        pad: Arc::new("s".repeat(20_000)),
        series_limits: Arc::new(Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .without_v07_checks()
        .route(
            "/System/Info",
            get(|headers: HeaderMap| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({ "Id": "jf-series-001", "ServerName": "Series JF", "Version": "10.10.7" }))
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
                Json(json!({ "Items": [], "TotalRecordCount": 0 })).into_response()
            }),
        )
        .route(
            concat!("/Users", "/{uid}/Items"),
            get(
                |State(st): State<SeriesMock>,
                 headers: HeaderMap,
                 Query(q): Query<BTreeMap<String, String>>| async move {
                    if !check_jf_auth(&headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    let types = q.get("IncludeItemTypes").map(String::as_str).unwrap_or("");
                    let start: usize = q.get("StartIndex").and_then(|s| s.parse().ok()).unwrap_or(0);
                    let limit: usize = q.get("Limit").and_then(|s| s.parse().ok()).unwrap_or(500);
                    if types == "Series" {
                        st.series_limits.lock().unwrap().push((start, limit));
                        // 500 series * ~20 KiB -> Limit=500 is ~10 MiB (> 8 MiB), Limit=250 is ~5 MiB.
                        let total = 500usize;
                        let end = start.saturating_add(limit).min(total);
                        let mut body = String::with_capacity((end - start) * 20_400 + 64);
                        body.push_str(r#"{"Items":["#);
                        for (i, idx) in (start..end).enumerate() {
                            if i > 0 {
                                body.push(',');
                            }
                            let tmdb = 90_000 + idx;
                            let _ = write!(
                                body,
                                r#"{{"Id":"series{idx}","Name":"Show {idx}","Type":"Series","Genres":["Sci-Fi"],"ProviderIds":{{"Tmdb":"{tmdb}","Imdb":"tt{tmdb:07}"}},"MockPad":"{}"}}"#,
                                st.pad
                            );
                        }
                        let _ = write!(body, r#"],"TotalRecordCount":{total}}}"#);
                        return json_response(body);
                    }
                    // Two episodes referencing the first series (page 1) and last series (page 2).
                    if start > 0 {
                        return json_response(r#"{"Items":[],"TotalRecordCount":2}"#.into());
                    }
                    Json(json!({
                        "Items": [
                            {
                                "Id": "ep-first",
                                "Name": "Pilot First",
                                "Type": "Episode",
                                "SeriesId": "series0",
                                "SeriesName": "Show 0",
                                "ParentIndexNumber": 1,
                                "IndexNumber": 1,
                                "Path": "/srv/media/TV/Show0.S01E01.mkv",
                                "MediaSources": [{
                                    "Id": "ms-ep-first",
                                    "Path": "/srv/media/TV/Show0.S01E01.mkv",
                                    "Container": "mkv",
                                    "Size": 8192,
                                    "SupportsDirectStream": true
                                }]
                            },
                            {
                                "Id": "ep-last",
                                "Name": "Pilot Last",
                                "Type": "Episode",
                                "SeriesId": "series499",
                                "SeriesName": "Show 499",
                                "ParentIndexNumber": 1,
                                "IndexNumber": 1,
                                "Path": "/srv/media/TV/Show499.S01E01.mkv",
                                "MediaSources": [{
                                    "Id": "ms-ep-last",
                                    "Path": "/srv/media/TV/Show499.S01E01.mkv",
                                    "Container": "mkv",
                                    "Size": 8192,
                                    "SupportsDirectStream": true
                                }]
                            }
                        ],
                        "TotalRecordCount": 2
                    }))
                    .into_response()
                },
            ),
        )
        .with_state(st.clone());

    let (addr, _srv) = spawn_router(app).await;
    let mut adapters = BTreeMap::new();
    adapters.insert("jf-series".into(), jf_secret(addr));
    let brain = spawn_brain(adapters).await;

    let resp = post_sync(&brain, "jf-series").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let receipt: AdapterSyncReceipt = resp.json().await.unwrap();
    assert_eq!(receipt.state, AdapterSyncState::Ok);
    assert_eq!(receipt.scanned, 2);

    let series_reqs = st.series_limits.lock().unwrap().clone();
    assert!(
        series_reqs.contains(&(0, 500)) && series_reqs.contains(&(0, 250)),
        "expected Series adaptive shrink from 500 to 250, saw: {series_reqs:?}"
    );
    assert!(
        series_reqs.contains(&(250, 250)),
        "expected second Series page at offset 250, saw: {series_reqs:?}"
    );

    // Both episodes must inherit their parent Series ProviderIds (including series499 from page 2).
    for (tmdb, imdb) in [(90_000u64, "tt0090000"), (90_499u64, "tt0090499")] {
        let resolved: StreamResolveResponse = brain
            .client
            .post(format!("{}/api/v1/streams/resolve", brain.base_url))
            .json(&StreamResolveRequest {
                media_id: format!("series:{tmdb}"),
                ids: ExternalIds {
                    tmdb: Some(tmdb),
                    imdb: Some(imdb.into()),
                    trakt: None,
                },
                kind: MediaKind::Series,
                title: "Show".into(),
                year: Some(2024),
                season: Some(1),
                episode: Some(1),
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
        assert_eq!(
            resolved.candidates.len(),
            1,
            "episode for parent tmdb {tmdb} must resolve via inherited Series ProviderIds"
        );
    }
}

// ===========================================================================
// 3. Jellyfin mid-crawl page-size reduction with in-flight FuturesOrdered
//    speculative prefetches
// ===========================================================================

#[tokio::test]
async fn jellyfin_mid_crawl_shrink_drops_speculative_prefetches_and_recalculates_offsets() {
    #[derive(Clone)]
    struct MidCrawlMock {
        heavy_pad: Arc<String>,
        requests: Arc<Mutex<Vec<(usize, usize)>>>,
    }
    let st = MidCrawlMock {
        heavy_pad: Arc::new("h".repeat(50 * 1024)),
        requests: Arc::new(Mutex::new(Vec::new())),
    };

    let app = Router::new()
        .without_v07_checks()
        .route(
            "/System/Info",
            get(|headers: HeaderMap| async move {
                if !check_jf_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({ "Id": "jf-mid-001", "ServerName": "MidCrawl JF", "Version": "10.10.7" }))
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
                Json(json!({ "Items": [], "TotalRecordCount": 0 })).into_response()
            }),
        )
        .route(
            concat!("/Users", "/{uid}/Items"),
            get(
                |State(st): State<MidCrawlMock>,
                 headers: HeaderMap,
                 Query(q): Query<BTreeMap<String, String>>| async move {
                    if !check_jf_auth(&headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    if q.get("IncludeItemTypes").map(String::as_str) == Some("Series") {
                        return json_response(r#"{"Items":[],"TotalRecordCount":0}"#.into());
                    }
                    let start: usize = q.get("StartIndex").and_then(|s| s.parse().ok()).unwrap_or(0);
                    let limit: usize = q.get("Limit").and_then(|s| s.parse().ok()).unwrap_or(500);
                    st.requests.lock().unwrap().push((start, limit));

                    // Delay the speculative prefetch at (1000, 500) slightly so it is
                    // genuinely in-flight when (500, 500) hits TooLarge and cancels it.
                    if start == 1000 && limit == 500 {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                    }

                    let total = 1_500usize;
                    let end = start.saturating_add(limit).min(total);
                    let est_bytes: usize = (start..end)
                        .map(|idx| if idx < 500 { 320 } else { st.heavy_pad.len() + 320 })
                        .sum();
                    let mut body = String::with_capacity(est_bytes + 64);
                    body.push_str(r#"{"Items":["#);
                    for (i, idx) in (start..end).enumerate() {
                        if i > 0 {
                            body.push(',');
                        }
                        let pad = if idx < 500 { "" } else { st.heavy_pad.as_str() };
                        write_jf_movie(&mut body, idx, pad, false);
                    }
                    let _ = write!(body, r#"],"TotalRecordCount":{total}}}"#);
                    json_response(body)
                },
            ),
        )
        .with_state(st.clone());

    let (addr, _srv) = spawn_router(app).await;
    let mut adapters = BTreeMap::new();
    adapters.insert("jf-mid".into(), jf_secret(addr));
    let brain = spawn_brain(adapters).await;

    let resp = post_sync(&brain, "jf-mid").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let receipt: AdapterSyncReceipt = resp.json().await.unwrap();
    assert_eq!(receipt.state, AdapterSyncState::Ok);
    assert_eq!(receipt.scanned, 1_500);

    let reqs = st.requests.lock().unwrap().clone();
    assert!(
        reqs.contains(&(0, 500)),
        "expected initial (0, 500): {reqs:?}"
    );
    assert!(
        reqs.contains(&(500, 500)),
        "expected speculative (500, 500): {reqs:?}"
    );
    assert!(
        reqs.contains(&(500, 250)),
        "expected shrunk retry (500, 250): {reqs:?}"
    );
    for offset in (500..1500).step_by(125) {
        assert!(
            reqs.contains(&(offset, 125)),
            "expected recalculated offset ({offset}, 125), saw: {reqs:?}"
        );
    }

    let ids = all_indexed_upstream_ids(&brain, 1_500).await;
    let expected: HashSet<String> = (0..1_500).map(|i| format!("m{i}")).collect();
    assert_exact_id_set(&ids, &expected, "jellyfin mid-crawl 1500 items");
}

// ===========================================================================
// 4. Jellyfin single-item > 8 MiB: 422, bounded requests, snapshot preserved,
//    Diagnostics probe=0 & probe=1 report Invalid + size cap + server_version
// ===========================================================================

#[tokio::test]
async fn jellyfin_single_item_over_cap_returns_422_preserves_snapshot_and_reports_invalid() {
    let (addr, mock, _srv) = spawn_jf_paged_mock(1, 0, true).await;
    let mut adapters = BTreeMap::new();
    adapters.insert("home-jf".into(), jf_secret(addr));
    let brain = spawn_brain(adapters).await;

    // 1. Valid initial sync publishes a good 1-item snapshot.
    let ok_resp = post_sync(&brain, "home-jf").await;
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let ok_receipt: AdapterSyncReceipt = ok_resp.json().await.unwrap();
    assert_eq!(ok_receipt.state, AdapterSyncState::Ok);
    assert_eq!(ok_receipt.scanned, 1);

    // 2. Switch item 0 to ~8.5 MiB (> 8 MiB response cap) and clear request log.
    *mock.pad.lock().unwrap() = "z".repeat(8_912_896);
    mock.item_requests.lock().unwrap().clear();

    let fail_resp = post_sync(&brain, "home-jf").await;
    assert_eq!(
        fail_resp.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "single-item > 8 MiB must return 422 Unprocessable Entity, not 502"
    );

    // Bounded requests (500 -> 250 -> 125 -> 62 -> 31 -> 15 -> 7 -> 3 -> 1 = 9 attempts <= 15).
    let reqs = mock.item_requests.lock().unwrap().clone();
    assert!(
        reqs.len() <= 15,
        "single-item TooLarge must terminate quickly with bounded requests, got {}",
        reqs.len()
    );
    assert_eq!(
        reqs.last().map(|(_, lim, _)| *lim),
        Some(1),
        "expected final retry at Limit=1 before aborting, saw: {reqs:?}"
    );

    // Previously published snapshot is preserved and still resolvable!
    let ids = all_indexed_upstream_ids(&brain, 10).await;
    assert_eq!(ids, vec!["m0".to_owned()]);
    let resolved: StreamResolveResponse = brain
        .client
        .post(format!("{}/api/v1/streams/resolve", brain.base_url))
        .json(&StreamResolveRequest {
            media_id: "movie:100000".into(),
            ids: ExternalIds {
                tmdb: Some(100_000),
                imdb: None,
                trakt: None,
            },
            kind: MediaKind::Movie,
            title: "Movie 0".into(),
            year: Some(2024),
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
    assert_eq!(
        resolved.candidates.len(),
        1,
        "failed TooLarge sync must preserve prior snapshot"
    );
    assert!(resolved.auto_play.is_none());
    assert_eq!(resolved.auto_fallback_indices, Some(Vec::new()));

    // Diagnostics probe=0: Invalid (NOT Unreachable), problem mentions "size cap".
    let diag0 = get_diagnostics(&brain, false).await;
    assert_eq!(diag0.adapters.len(), 1);
    assert_eq!(diag0.adapters[0].status, ProviderStatus::Invalid);
    assert!(
        diag0.adapters[0]
            .problem
            .as_deref()
            .is_some_and(|p| p.contains("size cap")),
        "expected size cap problem in probe=0 diagnostics, got: {:?}",
        diag0.adapters[0].problem
    );

    // Diagnostics probe=1: STILL Invalid (NOT Unreachable, NOT hidden as Ok),
    // problem mentions "size cap", AND live server_version populated from /System/Info!
    let diag1 = get_diagnostics(&brain, true).await;
    assert_eq!(diag1.adapters.len(), 1);
    assert_eq!(diag1.adapters[0].status, ProviderStatus::Invalid);
    assert!(
        diag1.adapters[0]
            .problem
            .as_deref()
            .is_some_and(|p| p.contains("size cap")),
        "expected size cap problem preserved in probe=1 diagnostics, got: {:?}",
        diag1.adapters[0].problem
    );
    assert_eq!(
        diag1.adapters[0].server_version.as_deref(),
        Some("10.10.7"),
        "probe=1 must still populate live server_version"
    );
}

// ===========================================================================
// 5. Plex parity: adaptive shrink on movie /all and show allLeaves, plus
//    single-item > 8 MiB on movie /all AND show allLeaves / per-show fallback
// ===========================================================================

#[derive(Clone)]
struct PlexPagedMock {
    movie_count: Arc<AtomicUsize>,
    episode_count: Arc<AtomicUsize>,
    movie_pad: Arc<Mutex<String>>,
    episode_pad: Arc<Mutex<String>>,
    movie_reqs: Arc<Mutex<Vec<(usize, usize)>>>,
    leaves_reqs: Arc<Mutex<Vec<(usize, usize)>>>,
    per_show_reqs: Arc<Mutex<Vec<(usize, usize)>>>,
}

async fn spawn_plex_paged_mock(
    movie_count: usize,
    episode_count: usize,
    movie_pad_bytes: usize,
    episode_pad_bytes: usize,
) -> (SocketAddr, PlexPagedMock, tokio::task::JoinHandle<()>) {
    let st = PlexPagedMock {
        movie_count: Arc::new(AtomicUsize::new(movie_count)),
        episode_count: Arc::new(AtomicUsize::new(episode_count)),
        movie_pad: Arc::new(Mutex::new("p".repeat(movie_pad_bytes))),
        episode_pad: Arc::new(Mutex::new("e".repeat(episode_pad_bytes))),
        movie_reqs: Arc::new(Mutex::new(Vec::new())),
        leaves_reqs: Arc::new(Mutex::new(Vec::new())),
        per_show_reqs: Arc::new(Mutex::new(Vec::new())),
    };

    fn parse_plex_window(q: &BTreeMap<String, String>) -> (usize, usize) {
        let start = q
            .get("X-Plex-Container-Start")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let size = q
            .get("X-Plex-Container-Size")
            .and_then(|s| s.parse().ok())
            .unwrap_or(500);
        (start, size)
    }

    let app = Router::new()
        .without_v07_checks()
        .route(
            "/",
            get(|headers: HeaderMap| async move {
                if !check_plex_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({
                    "MediaContainer": {
                        "friendlyName": "Adaptive Plex",
                        "version": "1.41.5",
                        "machineIdentifier": "plex-adaptive-001"
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/library/sections",
            get(|headers: HeaderMap| async move {
                if !check_plex_auth(&headers) {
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
            get(
                |State(st): State<PlexPagedMock>,
                 headers: HeaderMap,
                 Query(q): Query<BTreeMap<String, String>>| async move {
                    if !check_plex_auth(&headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    let (start, size) = parse_plex_window(&q);
                    st.movie_reqs.lock().unwrap().push((start, size));
                    let total = st.movie_count.load(Ordering::SeqCst);
                    let end = start.saturating_add(size).min(total);
                    let pad = st.movie_pad.lock().unwrap().clone();
                    let mut body = String::with_capacity((end - start) * (pad.len() + 360) + 96);
                    let _ = write!(
                        body,
                        r#"{{"MediaContainer":{{"totalSize":{total},"Metadata":["#
                    );
                    for (i, idx) in (start..end).enumerate() {
                        if i > 0 {
                            body.push(',');
                        }
                        write_plex_movie(&mut body, idx, &pad);
                    }
                    body.push_str("]}}");
                    json_response(body)
                },
            ),
        )
        .route(
            "/library/sections/2/all",
            get(|headers: HeaderMap| async move {
                if !check_plex_auth(&headers) {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                Json(json!({
                    "MediaContainer": {
                        "totalSize": 1,
                        "Metadata": [{
                            "ratingKey": "6000",
                            "type": "show",
                            "title": "Adaptive Show",
                            "Guid": [{ "id": "tmdb://83867" }]
                        }]
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/library/sections/2/allLeaves",
            get(
                |State(st): State<PlexPagedMock>,
                 headers: HeaderMap,
                 Query(q): Query<BTreeMap<String, String>>| async move {
                    if !check_plex_auth(&headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    let (start, size) = parse_plex_window(&q);
                    st.leaves_reqs.lock().unwrap().push((start, size));
                    let total = st.episode_count.load(Ordering::SeqCst);
                    let end = start.saturating_add(size).min(total);
                    let pad = st.episode_pad.lock().unwrap().clone();
                    let mut body = String::with_capacity((end - start) * (pad.len() + 380) + 96);
                    let _ = write!(
                        body,
                        r#"{{"MediaContainer":{{"totalSize":{total},"Metadata":["#
                    );
                    for (i, idx) in (start..end).enumerate() {
                        if i > 0 {
                            body.push(',');
                        }
                        write_plex_episode(&mut body, "6000", idx, &pad);
                    }
                    body.push_str("]}}");
                    json_response(body)
                },
            ),
        )
        .route(
            "/library/metadata/{key}/allLeaves",
            get(
                |State(st): State<PlexPagedMock>,
                 headers: HeaderMap,
                 AxumPath(key): AxumPath<String>,
                 Query(q): Query<BTreeMap<String, String>>| async move {
                    if !check_plex_auth(&headers) {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    let (start, size) = parse_plex_window(&q);
                    st.per_show_reqs.lock().unwrap().push((start, size));
                    let total = st.episode_count.load(Ordering::SeqCst);
                    let end = start.saturating_add(size).min(total);
                    let pad = st.episode_pad.lock().unwrap().clone();
                    let mut body = String::with_capacity((end - start) * (pad.len() + 380) + 96);
                    let _ = write!(
                        body,
                        r#"{{"MediaContainer":{{"totalSize":{total},"Metadata":["#
                    );
                    for (i, idx) in (start..end).enumerate() {
                        if i > 0 {
                            body.push(',');
                        }
                        write_plex_episode(&mut body, &key, idx, &pad);
                    }
                    body.push_str("]}}");
                    json_response(body)
                },
            ),
        )
        .with_state(st.clone());

    let (addr, handle) = spawn_router(app).await;
    (addr, st, handle)
}

#[tokio::test]
async fn plex_adaptive_shrink_and_single_item_over_cap_movie_and_show_fallback() {
    // 600 movies (~20 KiB each) + 600 episodes (~20 KiB each):
    // 500-item pages exceed 8 MiB on BOTH /all and /allLeaves, shrinking to <= 250.
    let (addr, mock, _srv) = spawn_plex_paged_mock(600, 600, 20_000, 20_000).await;
    let mut adapters = BTreeMap::new();
    adapters.insert("attic-plex".into(), plex_secret(addr));
    let brain = spawn_brain(adapters).await;

    let resp = post_sync(&brain, "attic-plex").await;
    assert_eq!(resp.status(), StatusCode::OK);
    let receipt: AdapterSyncReceipt = resp.json().await.unwrap();
    assert_eq!(receipt.state, AdapterSyncState::Ok);
    assert_eq!(receipt.scanned, 1_200);

    assert!(
        mock.movie_reqs
            .lock()
            .unwrap()
            .iter()
            .any(|(_, lim)| *lim <= 250),
        "expected Plex movie /all to shrink X-Plex-Container-Size"
    );
    assert!(
        mock.leaves_reqs
            .lock()
            .unwrap()
            .iter()
            .any(|(_, lim)| *lim <= 250),
        "expected Plex show allLeaves to shrink X-Plex-Container-Size"
    );

    let ids = all_indexed_upstream_ids(&brain, 1_200).await;
    let mut expected: HashSet<String> = (0..600).map(|i| (10_000 + i).to_string()).collect();
    expected.extend((0..600).map(|i| (600_000 + i).to_string()));
    assert_exact_id_set(&ids, &expected, "plex 600 movies + 600 episodes");

    let diag_ok = get_diagnostics(&brain, true).await;
    assert_eq!(diag_ok.adapters[0].status, ProviderStatus::Ok);
    assert_eq!(diag_ok.adapters[0].item_count, Some(1_200));

    // Subtest B: single movie > 8 MiB on /library/sections/1/all -> 422, Invalid + size cap.
    mock.movie_count.store(1, Ordering::SeqCst);
    *mock.movie_pad.lock().unwrap() = "m".repeat(8_912_896);
    mock.episode_count.store(1, Ordering::SeqCst);
    *mock.episode_pad.lock().unwrap() = String::new();
    mock.movie_reqs.lock().unwrap().clear();

    let fail_movie = post_sync(&brain, "attic-plex").await;
    assert_eq!(fail_movie.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(mock.movie_reqs.lock().unwrap().len() <= 15);

    let diag0 = get_diagnostics(&brain, false).await;
    assert_eq!(diag0.adapters[0].status, ProviderStatus::Invalid);
    assert!(
        diag0.adapters[0]
            .problem
            .as_deref()
            .is_some_and(|p| p.contains("size cap"))
    );
    let diag1 = get_diagnostics(&brain, true).await;
    assert_eq!(diag1.adapters[0].status, ProviderStatus::Invalid);
    assert!(
        diag1.adapters[0]
            .problem
            .as_deref()
            .is_some_and(|p| p.contains("size cap"))
    );
    assert_eq!(diag1.adapters[0].server_version.as_deref(), Some("1.41.5"));

    // Prior 1,200-item snapshot is preserved!
    assert_eq!(all_indexed_upstream_ids(&brain, 1_200).await.len(), 1_200);

    // Subtest C: normal movie, but single episode > 8 MiB on show allLeaves + per-show fallback.
    *mock.movie_pad.lock().unwrap() = String::new();
    *mock.episode_pad.lock().unwrap() = "e".repeat(8_912_896);
    mock.leaves_reqs.lock().unwrap().clear();
    mock.per_show_reqs.lock().unwrap().clear();

    let fail_show = post_sync(&brain, "attic-plex").await;
    assert_eq!(fail_show.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        !mock.per_show_reqs.lock().unwrap().is_empty(),
        "expected per-show /library/metadata/{{key}}/allLeaves fallback to run and propagate TooLarge"
    );
    assert!(mock.leaves_reqs.lock().unwrap().len() <= 15);
    assert!(mock.per_show_reqs.lock().unwrap().len() <= 15);

    let diag_show0 = get_diagnostics(&brain, false).await;
    assert_eq!(diag_show0.adapters[0].status, ProviderStatus::Invalid);
    assert!(
        diag_show0.adapters[0]
            .problem
            .as_deref()
            .is_some_and(|p| p.contains("size cap"))
    );
    let diag_show1 = get_diagnostics(&brain, true).await;
    assert_eq!(diag_show1.adapters[0].status, ProviderStatus::Invalid);
    assert!(
        diag_show1.adapters[0]
            .problem
            .as_deref()
            .is_some_and(|p| p.contains("size cap"))
    );
    assert_eq!(
        diag_show1.adapters[0].server_version.as_deref(),
        Some("1.41.5")
    );
}

// ===========================================================================
// 6. Adversarial server cases (Jellyfin + Plex)
// ===========================================================================

#[tokio::test]
async fn adversarial_zero_item_page_with_nonzero_total_preserves_snapshot() {
    // --- Jellyfin ---
    #[derive(Clone)]
    struct JfZero {
        return_empty: Arc<AtomicBool>,
    }
    let jf_st = JfZero {
        return_empty: Arc::new(AtomicBool::new(false)),
    };
    let jf_app = Router::new()
        .without_v07_checks()
        .route(
            "/System/Info",
            get(|| async {
                Json(json!({ "Id": "jf-z1", "ServerName": "Zero JF", "Version": "10.10.7" }))
            }),
        )
        .route(
            "/Users/Me",
            get(|| async { Json(json!({ "Id": "u1", "Policy": { "IsDisabled": false } })) }),
        )
        .route(
            concat!("/Users", "/{uid}/Views"),
            get(|| async { Json(json!({ "Items": [], "TotalRecordCount": 0 })) }),
        )
        .route(
            concat!("/Users", "/{uid}/Items"),
            get(
                |State(st): State<JfZero>, Query(q): Query<BTreeMap<String, String>>| async move {
                    if q.get("IncludeItemTypes").map(String::as_str) == Some("Series") {
                        return json_response(r#"{"Items":[],"TotalRecordCount":0}"#.into());
                    }
                    if st.return_empty.load(Ordering::SeqCst) {
                        return json_response(r#"{"Items":[],"TotalRecordCount":50}"#.into());
                    }
                    let mut body = String::from(r#"{"Items":["#);
                    write_jf_movie(&mut body, 0, "", false);
                    body.push_str(r#"],"TotalRecordCount":1}"#);
                    json_response(body)
                },
            ),
        )
        .with_state(jf_st.clone());
    let (jf_addr, _jf_srv) = spawn_router(jf_app).await;

    // --- Plex ---
    #[derive(Clone)]
    struct PlexZero {
        return_empty: Arc<AtomicBool>,
    }
    let px_st = PlexZero {
        return_empty: Arc::new(AtomicBool::new(false)),
    };
    let px_app = Router::new()
        .without_v07_checks()
        .route(
            "/",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "friendlyName": "Zero Plex",
                        "version": "1.41.5",
                        "machineIdentifier": "px-z1"
                    }
                }))
            }),
        )
        .route(
            "/library/sections",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "Directory": [{ "key": "1", "title": "Movies", "type": "movie" }]
                    }
                }))
            }),
        )
        .route(
            "/library/sections/1/all",
            get(|State(st): State<PlexZero>| async move {
                if st.return_empty.load(Ordering::SeqCst) {
                    return json_response(
                        r#"{"MediaContainer":{"totalSize":50,"Metadata":[]}}"#.into(),
                    );
                }
                let mut body = String::from(r#"{"MediaContainer":{"totalSize":1,"Metadata":["#);
                write_plex_movie(&mut body, 0, "");
                body.push_str("]}}");
                json_response(body)
            }),
        )
        .with_state(px_st.clone());
    let (px_addr, _px_srv) = spawn_router(px_app).await;

    let mut adapters = BTreeMap::new();
    adapters.insert("jf-zero".into(), jf_secret(jf_addr));
    adapters.insert("px-zero".into(), plex_secret(px_addr));
    let brain = spawn_brain(adapters).await;

    // Initial valid syncs for both adapters.
    assert_eq!(post_sync(&brain, "jf-zero").await.status(), StatusCode::OK);
    assert_eq!(post_sync(&brain, "px-zero").await.status(), StatusCode::OK);
    assert_eq!(all_indexed_upstream_ids(&brain, 10).await.len(), 2);

    // Switch both to return 0 items while claiming 50 total -> incomplete (422), snapshot preserved!
    jf_st.return_empty.store(true, Ordering::SeqCst);
    px_st.return_empty.store(true, Ordering::SeqCst);

    assert_eq!(
        post_sync(&brain, "jf-zero").await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        post_sync(&brain, "px-zero").await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let ids = all_indexed_upstream_ids(&brain, 10).await;
    assert_eq!(
        ids.len(),
        2,
        "incomplete 0-item sync must preserve previously published snapshots"
    );

    let diag = get_diagnostics(&brain, false).await;
    for adp in &diag.adapters {
        assert_eq!(adp.status, ProviderStatus::Invalid);
        assert!(
            adp.problem
                .as_deref()
                .is_some_and(|p| p.contains("incomplete")),
            "expected incomplete problem for {}, got {:?}",
            adp.id,
            adp.problem
        );
    }
}

#[tokio::test]
async fn adversarial_short_pages_jellyfin_prefetch_and_plex_with_and_without_total_size() {
    // 1. Jellyfin: 300 items, server caps every page to 73 items even when asked for 500
    //    (with speculative FuturesOrdered prefetching active).
    let jf_app = Router::new()
        .without_v07_checks()
        .route(
            "/System/Info",
            get(|| async {
                Json(json!({ "Id": "jf-short", "ServerName": "Short JF", "Version": "10.10.7" }))
            }),
        )
        .route(
            "/Users/Me",
            get(|| async { Json(json!({ "Id": "u1", "Policy": { "IsDisabled": false } })) }),
        )
        .route(
            concat!("/Users", "/{uid}/Views"),
            get(|| async { Json(json!({ "Items": [], "TotalRecordCount": 0 })) }),
        )
        .route(
            concat!("/Users", "/{uid}/Items"),
            get(|Query(q): Query<BTreeMap<String, String>>| async move {
                if q.get("IncludeItemTypes").map(String::as_str) == Some("Series") {
                    return json_response(r#"{"Items":[],"TotalRecordCount":0}"#.into());
                }
                let start: usize = q
                    .get("StartIndex")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let limit: usize = q.get("Limit").and_then(|s| s.parse().ok()).unwrap_or(500);
                let cap = limit.min(73);
                let total = 300usize;
                let end = start.saturating_add(cap).min(total);
                let mut body = String::from(r#"{"Items":["#);
                for (i, idx) in (start..end).enumerate() {
                    if i > 0 {
                        body.push(',');
                    }
                    write_jf_movie(&mut body, idx, "", false);
                }
                let _ = write!(body, r#"],"TotalRecordCount":{total}}}"#);
                json_response(body)
            }),
        );
    let (jf_addr, _jf_srv) = spawn_router(jf_app).await;

    // 2. Plex: section 1 has 300 items with totalSize=300 capped at 73 items/page;
    //    section 2 (movie) has 573 items with NO totalSize field/header (500 then short 73 final page).
    let px_app = Router::new()
        .without_v07_checks()
        .route(
            "/",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "friendlyName": "Short Plex",
                        "version": "1.41.5",
                        "machineIdentifier": "px-short"
                    }
                }))
            }),
        )
        .route(
            "/library/sections",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "Directory": [
                            { "key": "1", "title": "Capped Movies", "type": "movie" },
                            { "key": "2", "title": "NoTotal Movies", "type": "movie" }
                        ]
                    }
                }))
            }),
        )
        .route(
            "/library/sections/1/all",
            get(|Query(q): Query<BTreeMap<String, String>>| async move {
                let start: usize = q
                    .get("X-Plex-Container-Start")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let size: usize = q
                    .get("X-Plex-Container-Size")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(500);
                let total = 300usize;
                let end = start.saturating_add(size.min(73)).min(total);
                let mut body = format!(r#"{{"MediaContainer":{{"totalSize":{total},"Metadata":["#);
                for (i, idx) in (start..end).enumerate() {
                    if i > 0 {
                        body.push(',');
                    }
                    write_plex_movie(&mut body, idx, "");
                }
                body.push_str("]}}");
                json_response(body)
            }),
        )
        .route(
            "/library/sections/2/all",
            get(|Query(q): Query<BTreeMap<String, String>>| async move {
                let start: usize = q
                    .get("X-Plex-Container-Start")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let size: usize = q
                    .get("X-Plex-Container-Size")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(500);
                let total = 573usize;
                let end = start.saturating_add(size).min(total);
                // Deliberately omit totalSize and x-plex-container-total-size header!
                let mut body = String::from(r#"{"MediaContainer":{"Metadata":["#);
                for (i, idx) in (start..end).enumerate() {
                    if i > 0 {
                        body.push(',');
                    }
                    write_plex_movie(&mut body, 1_000 + idx, "");
                }
                body.push_str("]}}");
                json_response(body)
            }),
        );
    let (px_addr, _px_srv) = spawn_router(px_app).await;

    let mut adapters = BTreeMap::new();
    adapters.insert("jf-short".into(), jf_secret(jf_addr));
    adapters.insert("px-short".into(), plex_secret(px_addr));
    let brain = spawn_brain(adapters).await;

    let jf_resp = post_sync(&brain, "jf-short").await;
    assert_eq!(jf_resp.status(), StatusCode::OK);
    let jf_receipt: AdapterSyncReceipt = jf_resp.json().await.unwrap();
    assert_eq!(jf_receipt.scanned, 300);

    let px_resp = post_sync(&brain, "px-short").await;
    assert_eq!(px_resp.status(), StatusCode::OK);
    let px_receipt: AdapterSyncReceipt = px_resp.json().await.unwrap();
    assert_eq!(px_receipt.scanned, 300 + 573);

    let ids = all_indexed_upstream_ids(&brain, 1_200).await;
    let mut expected: HashSet<String> = (0..300).map(|i| format!("m{i}")).collect();
    expected.extend((0..300).map(|i| (10_000 + i).to_string()));
    expected.extend((1_000..1_573).map(|i| (10_000 + i).to_string()));
    assert_exact_id_set(&ids, &expected, "short pages jellyfin + plex");
}

#[tokio::test]
async fn adversarial_oscillating_payload_sizes_lock_ceiling_with_bounded_requests() {
    // Pattern across 3,000 items (4 cycles of 6 blocks * 125 items = 750 items/cycle):
    // In each cycle, blocks 0..2 (250 items) are heavy (~45 KiB/item -> 125 items = ~5.6 MiB OK,
    // 250 items = ~11.2 MiB > 8 MiB), followed by 4 tiny blocks (500 items, ~40 KiB per 125-item
    // page <= 2 MiB). After 2 growth reverts (cycles 1 and 2), AdaptivePageSizer locks its
    // ceiling at 125 so cycle 3 (start >= 2250) never ping-pongs back to 250!
    fn is_heavy_item(idx: usize) -> bool {
        (idx / 125) % 6 < 2
    }

    #[derive(Clone)]
    struct OscState {
        heavy_pad: Arc<String>,
        reqs: Arc<Mutex<Vec<(usize, usize)>>>,
    }

    let jf_st = OscState {
        heavy_pad: Arc::new("o".repeat(45 * 1024)),
        reqs: Arc::new(Mutex::new(Vec::new())),
    };
    let jf_app = Router::new()
        .without_v07_checks()
        .route(
            "/System/Info",
            get(|| async {
                Json(json!({ "Id": "jf-osc", "ServerName": "Osc JF", "Version": "10.10.7" }))
            }),
        )
        .route(
            "/Users/Me",
            get(|| async { Json(json!({ "Id": "u1", "Policy": { "IsDisabled": false } })) }),
        )
        .route(
            concat!("/Users", "/{uid}/Views"),
            get(|| async { Json(json!({ "Items": [], "TotalRecordCount": 0 })) }),
        )
        .route(
            concat!("/Users", "/{uid}/Items"),
            get(
                |State(st): State<OscState>, Query(q): Query<BTreeMap<String, String>>| async move {
                    if q.get("IncludeItemTypes").map(String::as_str) == Some("Series") {
                        return json_response(r#"{"Items":[],"TotalRecordCount":0}"#.into());
                    }
                    let start: usize = q
                        .get("StartIndex")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let limit: usize = q.get("Limit").and_then(|s| s.parse().ok()).unwrap_or(500);
                    st.reqs.lock().unwrap().push((start, limit));
                    let total = 3_000usize;
                    let end = start.saturating_add(limit).min(total);
                    let mut body = String::with_capacity((end - start) * 400 + 64);
                    body.push_str(r#"{"Items":["#);
                    for (i, idx) in (start..end).enumerate() {
                        if i > 0 {
                            body.push(',');
                        }
                        let pad = if is_heavy_item(idx) {
                            st.heavy_pad.as_str()
                        } else {
                            ""
                        };
                        write_jf_movie(&mut body, idx, pad, false);
                    }
                    let _ = write!(body, r#"],"TotalRecordCount":{total}}}"#);
                    json_response(body)
                },
            ),
        )
        .with_state(jf_st.clone());
    let (jf_addr, _jf_srv) = spawn_router(jf_app).await;

    let px_st = OscState {
        heavy_pad: Arc::new("o".repeat(45 * 1024)),
        reqs: Arc::new(Mutex::new(Vec::new())),
    };
    let px_app = Router::new()
        .without_v07_checks()
        .route(
            "/",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "friendlyName": "Osc Plex",
                        "version": "1.41.5",
                        "machineIdentifier": "px-osc"
                    }
                }))
            }),
        )
        .route(
            "/library/sections",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "Directory": [{ "key": "1", "title": "Movies", "type": "movie" }]
                    }
                }))
            }),
        )
        .route(
            "/library/sections/1/all",
            get(
                |State(st): State<OscState>, Query(q): Query<BTreeMap<String, String>>| async move {
                    let start: usize = q
                        .get("X-Plex-Container-Start")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let size: usize = q
                        .get("X-Plex-Container-Size")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(500);
                    st.reqs.lock().unwrap().push((start, size));
                    let total = 3_000usize;
                    let end = start.saturating_add(size).min(total);
                    let mut body =
                        format!(r#"{{"MediaContainer":{{"totalSize":{total},"Metadata":["#);
                    for (i, idx) in (start..end).enumerate() {
                        if i > 0 {
                            body.push(',');
                        }
                        let pad = if is_heavy_item(idx) {
                            st.heavy_pad.as_str()
                        } else {
                            ""
                        };
                        write_plex_movie(&mut body, idx, pad);
                    }
                    body.push_str("]}}");
                    json_response(body)
                },
            ),
        )
        .with_state(px_st.clone());
    let (px_addr, _px_srv) = spawn_router(px_app).await;

    let http = AdapterHttp::new().unwrap();
    let slots = Semaphore::new(8);

    let (_, jf_items, jf_complete) =
        jellyfin::sync_inventory(&http, &jf_secret(jf_addr), "dev-osc-jf", &slots)
            .await
            .unwrap();
    assert!(jf_complete, "oscillating Jellyfin crawl must complete");
    let jf_ids: Vec<String> = jf_items.iter().map(|i| i.upstream_id.clone()).collect();
    let jf_expected: HashSet<String> = (0..3_000).map(|i| format!("m{i}")).collect();
    assert_exact_id_set(&jf_ids, &jf_expected, "oscillating jellyfin");
    let jf_reqs = jf_st.reqs.lock().unwrap().clone();
    assert!(
        jf_reqs.contains(&(750, 250)) && jf_reqs.contains(&(1500, 250)),
        "expected Jellyfin to test recovery growth at cycles 1 and 2 before locking, saw: {jf_reqs:?}"
    );
    assert!(
        jf_reqs.len() <= 55,
        "oscillating Jellyfin requests must stay bounded (got {}): {jf_reqs:?}",
        jf_reqs.len()
    );
    assert!(
        !jf_reqs
            .iter()
            .any(|(start, lim)| *start >= 2250 && *lim >= 250),
        "Jellyfin ceiling should be locked below 250 after 2 reverts, saw: {jf_reqs:?}"
    );

    let (_, px_items, px_complete) =
        plex::sync_inventory(&http, &plex_secret(px_addr), "dev-osc-px", &slots)
            .await
            .unwrap();
    assert!(px_complete, "oscillating Plex crawl must complete");
    let px_ids: Vec<String> = px_items.iter().map(|i| i.upstream_id.clone()).collect();
    let px_expected: HashSet<String> = (0..3_000).map(|i| (10_000 + i).to_string()).collect();
    assert_exact_id_set(&px_ids, &px_expected, "oscillating plex");
    let px_reqs = px_st.reqs.lock().unwrap().clone();
    assert!(
        px_reqs.contains(&(750, 250)) && px_reqs.contains(&(1500, 250)),
        "expected Plex to test recovery growth at cycles 1 and 2 before locking, saw: {px_reqs:?}"
    );
    assert!(
        px_reqs.len() <= 35,
        "oscillating Plex requests must stay bounded (got {}): {px_reqs:?}",
        px_reqs.len()
    );
    assert!(
        !px_reqs
            .iter()
            .any(|(start, lim)| *start >= 2250 && *lim >= 250),
        "Plex ceiling should be locked below 250 after 2 reverts, saw: {px_reqs:?}"
    );
}

#[tokio::test]
async fn adversarial_stuck_cursor_terminates_incomplete_without_infinite_loop() {
    // Server ignores StartIndex / X-Plex-Container-Start and repeats page 0 (items 0..50)
    // while claiming 300 total items.
    #[derive(Clone)]
    struct StuckMock {
        stuck_mode: Arc<AtomicBool>,
        stuck_total: Arc<AtomicUsize>,
        next_start: Arc<AtomicUsize>,
        next_total: Arc<AtomicUsize>,
        send_start_header: Arc<AtomicBool>,
        hits: Arc<AtomicUsize>,
    }

    impl StuckMock {
        fn page(&self, start: &str) -> (usize, usize) {
            let total = self.stuck_total.load(Ordering::SeqCst);
            if start == "0" {
                return (0, total);
            }
            let next_total = self.next_total.load(Ordering::SeqCst);
            (
                self.next_start.load(Ordering::SeqCst),
                if next_total == 0 { total } else { next_total },
            )
        }
    }

    let jf_st = StuckMock {
        stuck_mode: Arc::new(AtomicBool::new(false)),
        stuck_total: Arc::new(AtomicUsize::new(300)),
        next_start: Arc::new(AtomicUsize::new(0)),
        next_total: Arc::new(AtomicUsize::new(0)),
        send_start_header: Arc::new(AtomicBool::new(false)),
        hits: Arc::new(AtomicUsize::new(0)),
    };
    let jf_app = Router::new()
        .without_v07_checks()
        .route(
            "/System/Info",
            get(|| async {
                Json(json!({ "Id": "jf-stuck", "ServerName": "Stuck JF", "Version": "10.10.7" }))
            }),
        )
        .route(
            "/Users/Me",
            get(|| async { Json(json!({ "Id": "u1", "Policy": { "IsDisabled": false } })) }),
        )
        .route(
            concat!("/Users", "/{uid}/Views"),
            get(|| async { Json(json!({ "Items": [], "TotalRecordCount": 0 })) }),
        )
        .route(
            concat!("/Users", "/{uid}/Items"),
            get(
                |State(st): State<StuckMock>, Query(q): Query<BTreeMap<String, String>>| async move {
                    if q.get("IncludeItemTypes").map(String::as_str) == Some("Series") {
                        return json_response(r#"{"Items":[],"TotalRecordCount":0}"#.into());
                    }
                    st.hits.fetch_add(1, Ordering::SeqCst);
                    if !st.stuck_mode.load(Ordering::SeqCst) {
                        let mut body = String::from(r#"{"Items":["#);
                        write_jf_movie(&mut body, 0, "", false);
                        body.push_str(r#"],"TotalRecordCount":1}"#);
                        return json_response(body);
                    }
                    let (first, total) = st.page(&q["StartIndex"]);
                    let mut body = String::from(r#"{"Items":["#);
                    for idx in 0..50 {
                        if idx > 0 {
                            body.push(',');
                        }
                        write_jf_movie(&mut body, first + idx, "", false);
                    }
                    let _ = write!(body, r#"],"TotalRecordCount":{total}}}"#);
                    json_response(body)
                },
            ),
        )
        .with_state(jf_st.clone());
    let (jf_addr, _jf_srv) = spawn_router(jf_app).await;

    let px_st = StuckMock {
        stuck_mode: Arc::new(AtomicBool::new(false)),
        stuck_total: Arc::new(AtomicUsize::new(300)),
        next_start: Arc::new(AtomicUsize::new(0)),
        next_total: Arc::new(AtomicUsize::new(0)),
        send_start_header: Arc::new(AtomicBool::new(false)),
        hits: Arc::new(AtomicUsize::new(0)),
    };
    let px_app = Router::new()
        .without_v07_checks()
        .route(
            "/",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "friendlyName": "Stuck Plex",
                        "version": "1.41.5",
                        "machineIdentifier": "px-stuck"
                    }
                }))
            }),
        )
        .route(
            "/library/sections",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "Directory": [{ "key": "1", "title": "Movies", "type": "movie" }]
                    }
                }))
            }),
        )
        .route(
            "/library/sections/1/all",
            get(|State(st): State<StuckMock>, Query(q): Query<BTreeMap<String, String>>| async move {
                st.hits.fetch_add(1, Ordering::SeqCst);
                if !st.stuck_mode.load(Ordering::SeqCst) {
                    let mut body = String::from(r#"{"MediaContainer":{"totalSize":1,"Metadata":["#);
                    write_plex_movie(&mut body, 0, "");
                    body.push_str("]}}");
                    return json_response(body);
                }
                let (first, total) = st.page(&q["X-Plex-Container-Start"]);
                let mut body = format!(r#"{{"MediaContainer":{{"totalSize":{total},"Metadata":["#);
                for idx in 0..50 {
                    if idx > 0 {
                        body.push(',');
                    }
                    write_plex_movie(&mut body, first + idx, "");
                }
                body.push_str("]}}");
                let mut resp = json_response(body);
                if st.send_start_header.load(Ordering::SeqCst) {
                    resp.headers_mut()
                        .insert("x-plex-container-start", HeaderValue::from_static("0"));
                }
                resp
            }),
        )
        .with_state(px_st.clone());
    let (px_addr, _px_srv) = spawn_router(px_app).await;

    let mut adapters = BTreeMap::new();
    adapters.insert("jf-stuck".into(), jf_secret(jf_addr));
    adapters.insert("px-stuck".into(), plex_secret(px_addr));
    let brain = spawn_brain(adapters).await;

    // Seed valid snapshots first.
    assert_eq!(post_sync(&brain, "jf-stuck").await.status(), StatusCode::OK);
    assert_eq!(post_sync(&brain, "px-stuck").await.status(), StatusCode::OK);

    // Enable stuck-cursor mode and reset hit counters.
    jf_st.stuck_mode.store(true, Ordering::SeqCst);
    jf_st.hits.store(0, Ordering::SeqCst);
    px_st.stuck_mode.store(true, Ordering::SeqCst);
    px_st.hits.store(0, Ordering::SeqCst);

    assert_eq!(
        post_sync(&brain, "jf-stuck").await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(
        jf_st.hits.load(Ordering::SeqCst) <= 10,
        "Jellyfin stuck cursor must stop quickly, got {} hits",
        jf_st.hits.load(Ordering::SeqCst)
    );

    // 2-page stuck cursor (total = 100, server repeats items 0..50 on page 2 where start+got == total):
    // must STILL be rejected as incomplete rather than silently dropping items 50..100.
    jf_st.stuck_total.store(100, Ordering::SeqCst);
    jf_st.hits.store(0, Ordering::SeqCst);
    assert_eq!(
        post_sync(&brain, "jf-stuck").await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(jf_st.hits.load(Ordering::SeqCst) <= 10);

    // Plex stuck cursor detected via repeated IDs (without header).
    assert_eq!(
        post_sync(&brain, "px-stuck").await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(px_st.hits.load(Ordering::SeqCst), 2);

    // Plex stuck cursor also detected via mismatched x-plex-container-start header.
    px_st.send_start_header.store(true, Ordering::SeqCst);
    px_st.hits.store(0, Ordering::SeqCst);
    assert_eq!(
        post_sync(&brain, "px-stuck").await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(px_st.hits.load(Ordering::SeqCst), 2);

    // A moving boundary can also return 100 rows but only 99 distinct titles.
    px_st.send_start_header.store(false, Ordering::SeqCst);
    for (id, mock) in [("jf-stuck", &jf_st), ("px-stuck", &px_st)] {
        mock.next_start.store(49, Ordering::SeqCst);
        mock.stuck_total.store(100, Ordering::SeqCst);
        mock.hits.store(0, Ordering::SeqCst);
        assert_eq!(
            post_sync(&brain, id).await.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{id} must reject a partial overlap"
        );
        assert_eq!(mock.hits.load(Ordering::SeqCst), 2);

        // The last page is distinct, but the server lost a row during paging.
        mock.stuck_total.store(101, Ordering::SeqCst);
        mock.next_start.store(50, Ordering::SeqCst);
        mock.next_total.store(100, Ordering::SeqCst);
        assert_eq!(
            post_sync(&brain, id).await.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{id} must reject a changed total"
        );
    }

    // Prior 2-item snapshots must remain untouched!
    assert_eq!(all_indexed_upstream_ids(&brain, 10).await.len(), 2);
}

#[tokio::test]
async fn adversarial_dos_guard_max_page_requests_and_max_items_caps() {
    #[derive(Clone)]
    struct DosMock {
        total: Arc<AtomicUsize>,
        per_page_cap: Arc<AtomicUsize>,
        requests: Arc<AtomicUsize>,
    }

    // --- Jellyfin DoS / MAX_ITEMS mock ---
    let jf_st = DosMock {
        total: Arc::new(AtomicUsize::new(100_000)),
        per_page_cap: Arc::new(AtomicUsize::new(1)),
        requests: Arc::new(AtomicUsize::new(0)),
    };
    let jf_app = Router::new()
        .without_v07_checks()
        .route(
            "/System/Info",
            get(|| async {
                Json(json!({ "Id": "jf-dos", "ServerName": "DoS JF", "Version": "10.10.7" }))
            }),
        )
        .route(
            "/Users/Me",
            get(|| async { Json(json!({ "Id": "u1", "Policy": { "IsDisabled": false } })) }),
        )
        .route(
            concat!("/Users", "/{uid}/Views"),
            get(|| async { Json(json!({ "Items": [], "TotalRecordCount": 0 })) }),
        )
        .route(
            concat!("/Users", "/{uid}/Items"),
            get(
                |State(st): State<DosMock>, Query(q): Query<BTreeMap<String, String>>| async move {
                    if q.get("IncludeItemTypes").map(String::as_str) == Some("Series") {
                        return json_response(r#"{"Items":[],"TotalRecordCount":0}"#.into());
                    }
                    st.requests.fetch_add(1, Ordering::SeqCst);
                    let start: usize = q.get("StartIndex").and_then(|s| s.parse().ok()).unwrap_or(0);
                    let limit: usize = q.get("Limit").and_then(|s| s.parse().ok()).unwrap_or(500);
                    let cap = st.per_page_cap.load(Ordering::SeqCst);
                    let total = st.total.load(Ordering::SeqCst);
                    let end = start.saturating_add(limit.min(cap)).min(total);
                    let mut body = String::with_capacity((end - start) * 180 + 48);
                    body.push_str(r#"{"Items":["#);
                    for (i, idx) in (start..end).enumerate() {
                        if i > 0 {
                            body.push(',');
                        }
                        let _ = write!(
                            body,
                            r#"{{"Id":"m{idx}","Name":"M{idx}","Type":"Movie","MediaSources":[{{"Id":"s{idx}","Container":"mkv","Size":1,"SupportsDirectStream":true}}]}}"#
                        );
                    }
                    let _ = write!(body, r#"],"TotalRecordCount":{total}}}"#);
                    json_response(body)
                },
            ),
        )
        .with_state(jf_st.clone());
    let (jf_addr, _jf_srv) = spawn_router(jf_app).await;

    // --- Plex DoS / MAX_ITEMS mock ---
    let px_st = DosMock {
        total: Arc::new(AtomicUsize::new(100_000)),
        per_page_cap: Arc::new(AtomicUsize::new(1)),
        requests: Arc::new(AtomicUsize::new(0)),
    };
    let px_app = Router::new()
        .without_v07_checks()
        .route(
            "/",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "friendlyName": "DoS Plex",
                        "version": "1.41.5",
                        "machineIdentifier": "px-dos"
                    }
                }))
            }),
        )
        .route(
            "/library/sections",
            get(|| async {
                Json(json!({
                    "MediaContainer": {
                        "Directory": [{ "key": "1", "title": "Movies", "type": "movie" }]
                    }
                }))
            }),
        )
        .route(
            "/library/sections/1/all",
            get(
                |State(st): State<DosMock>, Query(q): Query<BTreeMap<String, String>>| async move {
                    st.requests.fetch_add(1, Ordering::SeqCst);
                    let start: usize = q
                        .get("X-Plex-Container-Start")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let size: usize = q
                        .get("X-Plex-Container-Size")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(500);
                    let cap = st.per_page_cap.load(Ordering::SeqCst);
                    let total = st.total.load(Ordering::SeqCst);
                    let end = start.saturating_add(size.min(cap)).min(total);
                    let mut body = String::with_capacity((end - start) * 200 + 64);
                    let _ = write!(
                        body,
                        r#"{{"MediaContainer":{{"totalSize":{total},"Metadata":["#
                    );
                    for (i, idx) in (start..end).enumerate() {
                        if i > 0 {
                            body.push(',');
                        }
                        let rk = idx + 1;
                        let _ = write!(
                            body,
                            r#"{{"ratingKey":"{rk}","type":"movie","title":"M{rk}","Media":[{{"id":{rk},"Part":[{{"id":{rk},"key":"/library/parts/{rk}/1/f.mkv","size":1}}]}}]}}"#
                        );
                    }
                    body.push_str("]}}");
                    json_response(body)
                },
            ),
        )
        .with_state(px_st.clone());
    let (px_addr, _px_srv) = spawn_router(px_app).await;

    let http = AdapterHttp::new().unwrap();
    let slots = Semaphore::new(8);

    // 1. 1-item-per-page DoS guard (claiming 100,000 items): stops cleanly at <= MAX_PAGE_REQUESTS.
    let (_, jf_dos_items, jf_dos_complete) =
        jellyfin::sync_inventory(&http, &jf_secret(jf_addr), "dev-dos-jf", &slots)
            .await
            .unwrap();
    assert!(
        !jf_dos_complete,
        "1-item-per-page DoS must return complete == false"
    );
    let jf_dos_reqs = jf_st.requests.load(Ordering::SeqCst);
    assert!(
        jf_dos_reqs <= MAX_PAGE_REQUESTS,
        "Jellyfin requests ({jf_dos_reqs}) exceeded MAX_PAGE_REQUESTS ({MAX_PAGE_REQUESTS})"
    );
    assert!(jf_dos_items.len() <= MAX_PAGE_REQUESTS);

    let (_, px_dos_items, px_dos_complete) =
        plex::sync_inventory(&http, &plex_secret(px_addr), "dev-dos-px", &slots)
            .await
            .unwrap();
    assert!(
        !px_dos_complete,
        "Plex 1-item-per-page DoS must return complete == false"
    );
    let px_dos_reqs = px_st.requests.load(Ordering::SeqCst);
    assert!(
        px_dos_reqs <= MAX_PAGE_REQUESTS,
        "Plex requests ({px_dos_reqs}) exceeded MAX_PAGE_REQUESTS ({MAX_PAGE_REQUESTS})"
    );
    assert!(px_dos_items.len() <= MAX_PAGE_REQUESTS);

    // 2. Exact MAX_ITEMS (50,000) library at 500 items/page completes cleanly (no off-by-one).
    jf_st.total.store(MAX_ITEMS, Ordering::SeqCst);
    jf_st.per_page_cap.store(500, Ordering::SeqCst);
    jf_st.requests.store(0, Ordering::SeqCst);
    let (_, jf_exact_items, jf_exact_complete) =
        jellyfin::sync_inventory(&http, &jf_secret(jf_addr), "dev-exact-jf", &slots)
            .await
            .unwrap();
    assert!(
        jf_exact_complete,
        "exact MAX_ITEMS Jellyfin library must finish with complete == true"
    );
    assert_eq!(jf_exact_items.len(), MAX_ITEMS);

    px_st.total.store(MAX_ITEMS, Ordering::SeqCst);
    px_st.per_page_cap.store(500, Ordering::SeqCst);
    px_st.requests.store(0, Ordering::SeqCst);
    let (_, px_exact_items, px_exact_complete) =
        plex::sync_inventory(&http, &plex_secret(px_addr), "dev-exact-px", &slots)
            .await
            .unwrap();
    assert!(
        px_exact_complete,
        "exact MAX_ITEMS Plex library must finish with complete == true"
    );
    assert_eq!(px_exact_items.len(), MAX_ITEMS);

    // 3. 50,500-item library at 500 items/page: stops cleanly at MAX_ITEMS (50,000) with complete == false.
    jf_st.total.store(50_500, Ordering::SeqCst);
    jf_st.per_page_cap.store(500, Ordering::SeqCst);
    jf_st.requests.store(0, Ordering::SeqCst);
    let (_, jf_cap_items, jf_cap_complete) =
        jellyfin::sync_inventory(&http, &jf_secret(jf_addr), "dev-cap-jf", &slots)
            .await
            .unwrap();
    assert!(
        !jf_cap_complete,
        "50,500-item Jellyfin library must stop with complete == false"
    );
    assert_eq!(jf_cap_items.len(), MAX_ITEMS);

    px_st.total.store(50_500, Ordering::SeqCst);
    px_st.per_page_cap.store(500, Ordering::SeqCst);
    px_st.requests.store(0, Ordering::SeqCst);
    let (_, px_cap_items, px_cap_complete) =
        plex::sync_inventory(&http, &plex_secret(px_addr), "dev-cap-px", &slots)
            .await
            .unwrap();
    assert!(
        !px_cap_complete,
        "50,500-item Plex library must stop with complete == false"
    );
    assert_eq!(px_cap_items.len(), MAX_ITEMS);
}
