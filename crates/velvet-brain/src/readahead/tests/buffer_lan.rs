//! Real LAN handler, warm reqwest client and loopback HTTP Range origin.
use super::*;
use axum::body::to_bytes;
use axum::http::Method;
use axum::response::Response;
use futures::StreamExt;
use tokio::time::{sleep, timeout};

const MIB: u64 = 1024 * 1024;
const TOTAL: u64 = 20 * MIB;
const IGNITION: u64 = 4608 * 1024;

fn service() -> Arc<LanIgnitionService> {
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::Buffer,
        max_streams: 1,
        ..Default::default()
    };
    Arc::new(LanIgnitionService::with_enabled_and_readahead(true, cfg).unwrap())
}

fn register(svc: &Arc<LanIgnitionService>, url: String) -> String {
    svc.register_with_options(
        url,
        vec![],
        Some("movie.mkv"),
        Some(TOTAL),
        true,
        IgnitionOptions {
            provider: Some("torbox".into()),
            ..Default::default()
        },
    )
    .unwrap()
}

async fn get(state: &Arc<crate::BrainState>, path: &str, range: &str) -> Response {
    let mut headers = HeaderMap::new();
    let method = if range == "HEAD" {
        Method::HEAD
    } else {
        if !range.is_empty() {
            headers.insert(header::RANGE, range.parse().unwrap());
        }
        Method::GET
    };
    let token = path.split('/').nth(5).unwrap().to_owned();
    crate::lan_ignition::serve_lan_stream(
        axum::extract::State(state.clone()),
        Some(axum::extract::Extension(axum::extract::ConnectInfo(
            "192.168.1.55:50000".parse().unwrap(),
        ))),
        axum::extract::Path((token, "movie.mkv".into())),
        method,
        headers,
    )
    .await
}

async fn until(check: impl Fn() -> bool) {
    timeout(Duration::from_secs(8), async {
        while !check() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("relay did not reach expected state");
}

#[tokio::test]
async fn first_bytes_precede_the_rest_of_ignition_then_one_exact_sequential_splice() {
    let svc = service();
    let state = test_brain_state_with_ignition(svc.clone()).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    let (url, stats, server) = start_throttled_http_server(
        TOTAL,
        SyntheticFaultPlan {
            first_write_gate: Some(gate.clone()),
            ..Default::default()
        },
    )
    .await;
    let path = register(&svc, url);
    let (mut body, mut offset) = timeout(Duration::from_secs(3), async {
        let response = get(&state, &path, "bytes=0-").await;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            response.headers()[header::CONTENT_LENGTH],
            TOTAL.to_string()
        );
        let mut body = response.into_body().into_data_stream();
        let first = body.next().await.unwrap().unwrap();
        assert!(!first.is_empty());
        verify_synth(&first, 0);
        (body, first.len() as u64)
    })
    .await
    .expect("first byte waited for the rest of the ignition span");
    assert_eq!(stats.requests.load(Ordering::Acquire), 1);
    assert_eq!(svc.telemetry_snapshot().sessions_armed, 0);
    gate.notify_one();
    while offset < IGNITION {
        let bytes = body.next().await.unwrap().unwrap();
        verify_synth(&bytes, offset);
        offset += bytes.len() as u64;
    }
    assert_eq!(offset, IGNITION);
    until(|| svc.telemetry_snapshot().buffered_bytes_ahead >= MIB).await;
    assert_eq!(stats.requests.load(Ordering::Acquire), 2);
    assert_eq!(svc.telemetry_snapshot().active_workers, 0);
    while let Some(bytes) = body.next().await {
        let bytes = bytes.unwrap();
        verify_synth(&bytes, offset);
        offset += bytes.len() as u64;
    }
    assert_eq!(offset, TOTAL);
    assert_eq!(stats.requests.load(Ordering::Acquire), 2);
    assert_eq!(stats.peak_requests.load(Ordering::Acquire), 1);
    let snap = svc.telemetry_snapshot();
    assert_eq!(
        (snap.origin_bytes, snap.delivered_bytes),
        (TOTAL - IGNITION, TOTAL - IGNITION)
    );
    assert_eq!(
        (
            snap.reserved_bytes,
            snap.active_streams,
            snap.discarded_bytes
        ),
        (0, 0, 0)
    );
    server.abort();
}

#[tokio::test]
async fn direct_seek_replaces_blocked_response_but_head_cues_and_suffix_do_not() {
    let svc = service();
    let state = test_brain_state_with_ignition(svc.clone()).await;
    let (url, stats, server) =
        start_throttled_http_server(TOTAL, SyntheticFaultPlan::default()).await;
    let path = register(&svc, url);
    until(|| stats.bytes_sent.load(Ordering::Acquire) == IGNITION).await;
    let first = get(&state, &path, &format!("bytes={}-", 6 * MIB)).await;
    assert_eq!(first.status(), StatusCode::PARTIAL_CONTENT);
    // ExoPlayer may ask for Cues as soon as it has the response headers,
    // before the freshly spawned relay has had even one poll.
    assert_eq!(stats.requests.load(Ordering::Acquire), 2);
    let tail = get(&state, &path, &format!("bytes={}-", TOTAL - MIB)).await;
    assert_eq!(svc.telemetry_snapshot().probe_bypasses, 1);
    let bytes = to_bytes(tail.into_body(), MIB as usize).await.unwrap();
    assert_eq!(bytes.len() as u64, MIB);
    verify_synth(&bytes, TOTAL - MIB);
    until(|| svc.telemetry_snapshot().buffered_bytes_ahead >= MIB).await;
    assert_eq!(get(&state, &path, "HEAD").await.status(), StatusCode::OK);
    for (range, start, len) in [
        ("bytes=0-255".to_string(), 0, 256),
        ("bytes=-1024".to_string(), TOTAL - 1024, 1024),
        (
            format!("bytes={}-{}", 12 * MIB, 14 * MIB - 1),
            12 * MIB,
            2 * MIB,
        ),
    ] {
        let resp = get(&state, &path, &range).await;
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT, "{range}");
        let bytes = to_bytes(resp.into_body(), len as usize).await.unwrap();
        assert_eq!(bytes.len() as u64, len);
        verify_synth(&bytes, start);
    }
    assert_eq!(
        get(&state, &path, "bytes=1-2,4-6").await.status(),
        StatusCode::RANGE_NOT_SATISFIABLE
    );
    let snapshot = svc.telemetry_snapshot();
    assert_eq!(
        (
            snapshot.probe_bypasses,
            snapshot.sessions_armed,
            snapshot.active_streams
        ),
        (4, 1, 1)
    );
    assert_eq!(snapshot.discarded_bytes, 0);

    let before = stats.requests.load(Ordering::Acquire);
    let seek = get(
        &state,
        &path,
        &format!("bytes={}-{}", 9 * MIB, 13 * MIB - 1),
    )
    .await;
    assert_eq!(seek.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        seek.headers()[header::CONTENT_RANGE],
        format!("bytes {}-{}/{TOTAL}", 9 * MIB, 13 * MIB - 1)
    );
    assert!(!seek.headers().contains_key(header::ETAG));
    until(|| svc.telemetry_snapshot().discarded_bytes >= MIB).await;
    let exact = to_bytes(seek.into_body(), TOTAL as usize).await.unwrap();
    assert_eq!(exact.len() as u64, 4 * MIB);
    verify_synth(&exact, 9 * MIB);
    assert_eq!(stats.requests.load(Ordering::Acquire), before + 1);
    assert_eq!(svc.telemetry_snapshot().reserved_bytes, 0);
    assert_eq!(svc.telemetry_snapshot().sessions_armed, 2);
    drop(first);
    // Once the main response ends an open-ended tail seek can become
    // the new main. A previous generation's sequence is not a live reader.
    let tail = get(&state, &path, &format!("bytes={}-", TOTAL - MIB)).await;
    let bytes = to_bytes(tail.into_body(), MIB as usize).await.unwrap();
    verify_synth(&bytes, TOTAL - MIB);
    assert_eq!(svc.telemetry_snapshot().sessions_armed, 3);
    server.abort();
}

#[tokio::test]
async fn a_long_retry_after_stops_ignition_retries_seeks_and_other_same_provider_relays() {
    let svc = service();
    let state = test_brain_state_with_ignition(svc.clone()).await;
    let (url, stats, server) = start_throttled_http_server(
        TOTAL,
        SyntheticFaultPlan {
            rate_limit_ordinals: vec![1],
            retry_after_secs: Some(90),
            ..Default::default()
        },
    )
    .await;
    let a = register(&svc, url.clone());
    until(|| svc.telemetry_snapshot().rate_limits_429 == 1).await;
    let b = register(&svc, url);
    for (path, range) in [
        (&a, "bytes=0-"),
        (&a, "bytes=7300000-"),
        (&b, "bytes=-4096"),
    ] {
        let resp = timeout(Duration::from_secs(2), get(&state, path, range))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            resp.headers()[header::RETRY_AFTER]
                .to_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                > 60
        );
    }
    assert_eq!(stats.requests.load(Ordering::Acquire), 1);
    assert_eq!(svc.telemetry_snapshot().sessions_armed, 0);
    server.abort();
}

#[tokio::test]
async fn a_seek_cancels_a_blocked_ignition_pump_before_it_can_open_a_splice() {
    let svc = service();
    let state = test_brain_state_with_ignition(svc.clone()).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    let (url, stats, server) = start_throttled_http_server(
        TOTAL,
        SyntheticFaultPlan {
            first_write_gate: Some(gate.clone()),
            ..Default::default()
        },
    )
    .await;
    let path = register(&svc, url);
    let mut first = get(&state, &path, "bytes=0-")
        .await
        .into_body()
        .into_data_stream();
    assert!(!first.next().await.unwrap().unwrap().is_empty());
    let seek = get(&state, &path, &format!("bytes={}-", 8 * MIB)).await;
    // Only the first 16 KiB were ever made available to the previous body.
    timeout(Duration::from_secs(1), async {
        while let Some(chunk) = first.next().await {
            assert!(chunk.is_ok());
        }
    })
    .await
    .unwrap();
    gate.notify_one();
    let bytes = to_bytes(seek.into_body(), TOTAL as usize).await.unwrap();
    verify_synth(&bytes, 8 * MIB);
    assert_eq!(bytes.len() as u64, TOTAL - 8 * MIB);
    assert_eq!(stats.requests.load(Ordering::Acquire), 2);
    assert_eq!(svc.telemetry_snapshot().sessions_armed, 1);
    server.abort();
}

#[tokio::test]
async fn replacement_source_only_retires_the_same_tvs_reserve_on_main_play() {
    let svc = service();
    let state = test_brain_state_with_ignition(svc.clone()).await;
    let (url, _stats, server) =
        start_throttled_http_server(TOTAL, SyntheticFaultPlan::default()).await;
    // Seed only the resolved URL. Use the real play route to mint and bind
    // the LAN capability, including the no-preflight-attempt case.
    let hash = "ab".repeat(20);
    state.preflight.memo.publish(
        (
            Some("fixture".into()),
            hash.clone(),
            velvet_plugins::FileSelector::Best(None),
            true,
            state.plugins.provider_generation(),
        ),
        velvet_plugins::ResolvedPlayback {
            direct_url: url.clone(),
            filename: Some("movie.mkv".into()),
            size_bytes: Some(TOTAL),
            headers: vec![],
            selected: None,
            expires_at_epoch: None,
            account_scoped: false,
        },
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let play_url = format!(
        "http://{}/api/v1/streams/play",
        listener.local_addr().unwrap()
    );
    let router = crate::http::create_router(state.clone()).layer(axum::Extension(
        axum::extract::ConnectInfo("192.168.1.55:50000".parse::<SocketAddr>().unwrap()),
    ));
    let api = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let reply: serde_json::Value = reqwest::Client::new()
        .post(play_url)
        .json(&serde_json::json!({
            "debrid_id":"fixture", "info_hash":hash, "device_id":"tv-a"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    api.abort();
    let a = reqwest::Url::parse(reply["lan_stream_url"].as_str().unwrap()).unwrap();
    let playback_id = reply["playback_id"].as_str().unwrap();
    assert!(!playback_id.is_empty());
    let (tv, _rx) = state.hub.connect().unwrap();
    state
        .hub
        .register_device(tv, velvet_proto::DeviceProfile::fire_tv_aftdct31("tv-a"));
    let mut state_event: serde_json::Value = serde_json::from_str::<Vec<_>>(include_str!(
        "../../../../../testdata/contract/remote_events.json"
    ))
    .unwrap()
    .into_iter()
    .find(|v: &serde_json::Value| v["type"] == "device_state")
    .unwrap();
    state_event["device_id"] = "tv-a".into();
    state_event["now_playing"]["duration_secs"] = 80.into();
    state_event["now_playing"]["playback_id"] = playback_id.into();
    let ten_seconds = TOTAL / 8;
    state
        .handle_remote_event(tv, serde_json::from_value(state_event).unwrap(), None)
        .await;
    let _held = get(&state, a.path(), &format!("bytes={}-", 7 * MIB)).await;
    until(|| svc.telemetry_snapshot().buffered_bytes_ahead == ten_seconds).await;
    let b = register(&svc, url.clone());
    svc.bind_playback(&b, &state.hub, "tv-b".into(), "other".into());
    let other = get(&state, &b, &format!("bytes={}-", 9 * MIB)).await;
    drop(other);
    let c = register(&svc, url);
    svc.bind_playback(&c, &state.hub, "tv-a".into(), "film-2".into());
    assert_eq!(get(&state, &c, "HEAD").await.status(), StatusCode::OK);
    assert_eq!(svc.telemetry_snapshot().discarded_bytes, 0);
    assert_eq!(svc.telemetry_snapshot().buffered_bytes_ahead, ten_seconds);
    let next = get(&state, &c, &format!("bytes={}-", 7 * MIB)).await;
    until(|| svc.telemetry_snapshot().discarded_bytes >= ten_seconds).await;
    until(|| svc.telemetry_snapshot().buffered_bytes_ahead > ten_seconds).await;
    drop(next);
    until(|| svc.telemetry_snapshot().reserved_bytes == 0).await;
    server.abort();
}

#[tokio::test]
async fn direct_relay_rejects_ignored_ranges_changed_totals_and_truncation() {
    for (plan, status) in [
        (
            SyntheticFaultPlan {
                force_200: true,
                ..Default::default()
            },
            StatusCode::RANGE_NOT_SATISFIABLE,
        ),
        (
            SyntheticFaultPlan {
                corrupt_total_after: Some(2),
                ..Default::default()
            },
            StatusCode::BAD_GATEWAY,
        ),
        (
            SyntheticFaultPlan {
                truncate_ordinal: Some(2),
                ..Default::default()
            },
            StatusCode::PARTIAL_CONTENT,
        ),
    ] {
        let svc = service();
        let state = test_brain_state_with_ignition(svc.clone()).await;
        let ignored = plan.force_200;
        let (url, stats, server) = start_throttled_http_server(TOTAL, plan).await;
        let path = register(&svc, url);
        until(|| {
            stats.requests.load(Ordering::Acquire) == 1
                && (ignored || stats.bytes_sent.load(Ordering::Acquire) == IGNITION)
        })
        .await;
        let seek = get(&state, &path, &format!("bytes={}-", 8 * MIB)).await;
        assert_eq!(seek.status(), status);
        if status == StatusCode::PARTIAL_CONTENT {
            let mut body = seek.into_body().into_data_stream();
            let mut offset = 8 * MIB;
            loop {
                let Some(item) = body.next().await else {
                    panic!("clean EOF on truncation")
                };
                let Ok(bytes) = item else { break };
                verify_synth(&bytes, offset);
                offset += bytes.len() as u64;
            }
            assert_eq!(offset, 14 * MIB);
        }
        assert_eq!(stats.requests.load(Ordering::Acquire), 2);
        assert_eq!(svc.telemetry_snapshot().reserved_bytes, 0);
        server.abort();
    }
}

#[tokio::test]
async fn rotated_validators_abort_the_splice_and_refuse_a_direct_seek() {
    let svc = service();
    let state = test_brain_state_with_ignition(svc.clone()).await;
    let (url, stats, server) = start_throttled_http_server(
        TOTAL,
        SyntheticFaultPlan {
            rotate_etag_after: Some(2),
            ..Default::default()
        },
    )
    .await;
    let path = register(&svc, url);
    let main = get(&state, &path, "").await;
    assert_eq!(main.status(), StatusCode::OK);
    assert!(to_bytes(main.into_body(), TOTAL as usize).await.is_err());
    let seek = get(&state, &path, &format!("bytes={}-", 7 * MIB)).await;
    assert_eq!(seek.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(svc.telemetry_snapshot().sessions_armed, 0);
    assert_eq!(stats.requests.load(Ordering::Acquire), 3);
    server.abort();
}
