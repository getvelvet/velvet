use super::*;
use crate::readahead::{FallbackReason, ReadAheadConfig, UpstreamFault, UpstreamSpec};
use crate::watch::proxy::Upstream;
use futures::stream;
use tokio::task::{JoinHandle, yield_now};
use tokio::time::{advance, timeout};
use velvet_proto::{DeviceProfile, RemoteEvent};

const MIB: u64 = 1024 * 1024;

fn service(config: ReadAheadConfig) -> Arc<ReadAheadService> {
    Arc::new(ReadAheadService::new(
        ReadAheadConfig {
            mode: ReadAheadMode::Buffer,
            ..config
        },
        Arc::new(Upstream::new().unwrap()),
    ))
}

fn lane(svc: &ReadAheadService) -> Arc<PlaybackLane> {
    svc.create_lane(
        Arc::new(UpstreamSpec::new(
            "https://example.test/stream".into(),
            vec![],
            false,
            Some("torbox".into()),
        )),
        None,
    )
}

fn start(
    svc: &Arc<ReadAheadService>,
    lane: &Arc<PlaybackLane>,
    input: RangeByteStream,
    expected: Option<u64>,
) -> (mpsc::Receiver<io::Result<Bytes>>, JoinHandle<()>) {
    let seq = lane.begin_main_request();
    let (tx, rx) = mpsc::channel(1);
    let svc = svc.clone();
    let lane = lane.clone();
    let task = tokio::spawn(async move {
        svc.relay_sequential(&lane, Some(seq), input, expected, &tx)
            .await;
    });
    (rx, task)
}

fn continuous() -> RangeByteStream {
    Box::pin(stream::repeat(Ok(Bytes::from_static(&[7; BLOCK]))))
}

async fn joined(task: JoinHandle<()>) {
    timeout(Duration::from_millis(100), task)
        .await
        .unwrap()
        .unwrap();
}

async fn wait_for_reserve(svc: &ReadAheadService, bytes: u64) {
    for _ in 0..200 {
        if svc.telemetry_snapshot().buffered_bytes_ahead == bytes {
            return;
        }
        yield_now().await;
    }
    assert_eq!(svc.telemetry_snapshot().buffered_bytes_ahead, bytes);
}

#[tokio::test(start_paused = true)]
async fn target_uses_validated_size_and_fresh_matching_duration_and_expires_instability() {
    let svc = service(ReadAheadConfig::default());
    let lane = lane(&svc);
    let hub = RemoteHub::default();
    let (socket, _rx) = hub.connect().unwrap();
    hub.register_device(socket, DeviceProfile::fire_tv_aftdct31("tv-1"));
    lane.bind_viewer(hub.clone(), "tv-1".into(), "film-1".into());
    let mut policy = Policy::default();
    let mut target = || policy.target(&lane, clock::now());
    let events: Vec<RemoteEvent> = serde_json::from_str(include_str!(
        "../../../../../testdata/contract/remote_events.json"
    ))
    .unwrap();
    let event = events
        .iter()
        .find(|e| matches!(e, RemoteEvent::DeviceState { .. }))
        .unwrap();
    let report = |paused, started, seeking, loading, ahead, count| {
        let mut state = event.clone();
        let RemoteEvent::DeviceState {
            now_playing: Some(ref mut playing),
            telemetry: Some(ref mut t),
            ..
        } = state
        else {
            unreachable!()
        };
        playing.duration_secs = 3600.0;
        playing.paused = paused;
        let b = t.buffer.as_mut().unwrap();
        b.started = started;
        b.seek_recovery = seeking;
        b.loading = loading;
        b.buffered_ms = Some(ahead);
        b.rebuffer_count = count;
        hub.handle_event(socket, state);
    };
    assert_eq!(target(), FALLBACK_BYTES);
    report(false, true, false, true, 0, 99); // A late counter isn't a new stall.
    assert_eq!(target(), FALLBACK_BYTES);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_RANGE,
        "bytes 0-99/11250000000".parse().unwrap(),
    );
    lane.verify_and_record_partial(&headers, 0, 99, None)
        .unwrap();
    assert_eq!(target(), 31_250_000);
    for (started, seeking, loading, ahead, count) in [
        (false, false, true, 0, 100),
        (true, true, true, 0, 101),
        (true, false, false, 0, 102),
        (true, false, true, 8000, 103),
    ] {
        report(false, started, seeking, loading, ahead, count);
        assert_eq!(target(), 31_250_000);
    }
    report(false, true, false, true, 200, 104);
    assert_eq!(target(), 46_875_000);
    report(false, true, false, false, 10000, 104);
    assert_eq!(target(), 46_875_000);
    advance(Duration::from_secs(5)).await;
    assert_eq!(target(), FALLBACK_BYTES);
    advance(BOOST_FOR).await;
    report(false, true, false, false, 10000, 104);
    assert_eq!(target(), 31_250_000);
    report(true, true, false, true, 0, 104);
    assert_eq!(target(), 0);
    advance(Duration::from_secs(13)).await;
    assert_eq!(target(), FALLBACK_BYTES);
    hub.disconnect(socket);
    assert_eq!(target(), FALLBACK_BYTES);
}

#[tokio::test(start_paused = true)]
async fn two_viewers_share_the_parallel_budget_and_demand_survives_exhaustion() {
    let svc = service(ReadAheadConfig {
        max_stream_mib: 8,
        max_total_mib: 8,
        ..Default::default()
    });
    let (a, b, c) = (lane(&svc), lane(&svc), lane(&svc));
    assert!(matches!(
        svc.start_stream(a.clone(), 0, MIB - 1, MIB, false),
        Err(FallbackReason::Disabled)
    ));
    let (mut rx_a, task_a) = start(&svc, &a, continuous(), None);
    yield_now().await;
    // A has filled the general pool. The parallel reader's protected frontier is untouched.
    assert_eq!(a.stream_budget.used_bytes(), 6 * MIB);
    let (mut rx_b, task_b) = start(&svc, &b, continuous(), None);
    yield_now().await;
    assert_eq!(svc.telemetry_snapshot().active_streams, 2);
    assert_eq!(b.stream_budget.used_bytes(), 0);
    let protected = c.stream_budget.try_reserve(2 * MIB, true).unwrap();
    assert_eq!(svc.global_budget().used_bytes(), 8 * MIB);
    let (mut rx_c, task_c) = start(&svc, &c, continuous(), None);
    for _ in 0..3 {
        // B is admitted but cannot speculate, C doesn't even have a stream slot.
        for rx in [&mut rx_b, &mut rx_c] {
            assert_eq!(rx.recv().await.unwrap().unwrap().len(), BLOCK);
        }
    }
    drop(protected);
    // Drain the ordinary first frame, then half the speculative pool.
    assert!(rx_a.recv().await.unwrap().is_ok());
    for _ in 0..(3 * MIB / BLOCK as u64) {
        assert!(rx_a.recv().await.unwrap().is_ok());
    }
    yield_now().await;
    advance(POLICY_TICK * 2).await;
    yield_now().await;
    assert_eq!(a.stream_budget.used_bytes(), 3 * MIB);
    assert_eq!(b.stream_budget.used_bytes(), 3 * MIB);
    assert_eq!(c.stream_budget.used_bytes(), 0);
    assert_eq!(svc.global_budget().peak_bytes(), 8 * MIB);
    drop((rx_a, rx_b, rx_c));
    for task in [task_a, task_b, task_c] {
        joined(task).await;
    }
    let snap = svc.telemetry_snapshot();
    assert_eq!(
        (
            snap.reserved_bytes,
            snap.active_streams,
            snap.buffered_bytes_ahead,
            snap.reserve_target_bytes
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(
        snap.origin_bytes,
        snap.delivered_bytes + snap.discarded_bytes
    );
    // The next reserved block was already handed to A's HTTP sender.
    assert_eq!(snap.discarded_bytes, 6 * MIB - BLOCK as u64);
}

#[tokio::test(start_paused = true)]
async fn seek_and_shutdown_release_blocked_writers_and_pending_origin_reads() {
    let svc = service(ReadAheadConfig {
        max_streams: 1,
        ..Default::default()
    });
    let lane = lane(&svc);
    let (_blocked, first) = start(&svc, &lane, continuous(), None);
    wait_for_reserve(&svc, FALLBACK_BYTES).await;
    assert_eq!(svc.global_budget().used_bytes(), FALLBACK_BYTES);
    let (_waiting, next) = start(&svc, &lane, Box::pin(stream::pending()), None);
    joined(first).await;
    yield_now().await;
    assert_eq!(svc.telemetry_snapshot().active_streams, 1);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    let (mut rx, last) = start(
        &svc,
        &lane,
        Box::pin(stream::repeat(Ok(Bytes::from_static(&[8; BLOCK])))),
        None,
    );
    joined(next).await;
    assert_eq!(rx.recv().await.unwrap().unwrap()[0], 8);
    wait_for_reserve(&svc, FALLBACK_BYTES).await;
    // One block may have left the queue and still be held by the receiver.
    assert!(svc.global_budget().used_bytes() >= FALLBACK_BYTES);
    svc.begin_shutdown();
    joined(last).await;
    drop(rx);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    assert_eq!(svc.telemetry_snapshot().active_streams, 0);
}

#[tokio::test(start_paused = true)]
async fn in_flight_slices_stay_charged_on_seek_and_partial_frame_waste_is_counted() {
    let svc = service(ReadAheadConfig::default());
    let lane = lane(&svc);
    let input = stream::repeat(Ok(Bytes::from_static(&[0x5a; BLOCK + 1])));
    let (mut rx, task) = start(&svc, &lane, Box::pin(input), None);
    wait_for_reserve(&svc, FALLBACK_BYTES).await;
    assert_eq!(svc.global_budget().used_bytes(), FALLBACK_BYTES);
    assert_eq!(rx.recv().await.unwrap().unwrap().len(), BLOCK + 1);
    let retained = rx.recv().await.unwrap().unwrap().slice(10..20);
    assert_eq!(&retained[..], &[0x5a; 10]);
    lane.begin_main_request();
    joined(task).await;
    drop(rx);
    assert_eq!(svc.global_budget().used_bytes(), BLOCK as u64);
    let t = svc.telemetry_snapshot();
    assert_eq!(t.origin_bytes % (BLOCK as u64 + 1), 0);
    assert_eq!(t.origin_bytes, t.delivered_bytes + t.discarded_bytes);
    assert_eq!(svc.telemetry_snapshot().active_streams, 0);
    drop(retained);
    assert_eq!(svc.global_budget().used_bytes(), 0);
}

#[tokio::test(start_paused = true)]
async fn pause_heartbeat_stops_advance_without_blocking_demand_or_restarting_the_body() {
    let svc = service(ReadAheadConfig::default());
    let lane = lane(&svc);
    let hub = RemoteHub::default();
    let (socket, _control) = hub.connect().unwrap();
    hub.register_device(socket, DeviceProfile::fire_tv_aftdct31("tv-1"));
    lane.bind_viewer(hub.clone(), "tv-1".into(), "film-1".into());
    let report =
        |paused| {
            // An older device can supply identity and pause state without buffer telemetry.
            hub.handle_event(socket, serde_json::from_value(serde_json::json!({
            "type":"device_state", "device_id":"tv-1", "device_name":"TV", "screen":"player",
            "now_playing": {"playback_id":"film-1", "media_id":"a", "title":"Film",
                "position_secs":15, "duration_secs":0, "paused":paused, "stream_badge":""}
        })).unwrap());
        };
    report(true);
    let input = stream::iter((0u64..).map(|n| Ok(Bytes::from(vec![n as u8; BLOCK]))));
    let (mut rx, task) = start(&svc, &lane, Box::pin(input), None);
    for n in 0..3 {
        assert_eq!(rx.recv().await.unwrap().unwrap()[0], n);
        yield_now().await;
        assert_eq!(svc.global_budget().used_bytes(), 0);
    }
    assert_eq!(svc.telemetry_snapshot().origin_bytes, 4 * BLOCK as u64);
    report(false);
    advance(POLICY_TICK).await;
    wait_for_reserve(&svc, FALLBACK_BYTES).await;
    report(true);
    advance(POLICY_TICK).await;
    yield_now().await;
    assert_eq!(svc.telemetry_snapshot().reserve_target_bytes, 0);
    let read = svc.telemetry_snapshot().origin_bytes;
    for n in 3..8 {
        assert_eq!(rx.recv().await.unwrap().unwrap()[0], n);
    }
    assert_eq!(svc.telemetry_snapshot().origin_bytes, read);
    hub.disconnect(socket);
    advance(POLICY_TICK).await;
    wait_for_reserve(&svc, FALLBACK_BYTES).await;
    assert_eq!(rx.recv().await.unwrap().unwrap()[0], 8);
    drop(rx);
    joined(task).await;
    assert_eq!(svc.global_budget().used_bytes(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_unadmitted_main_response_releases_its_origin_when_the_pipe_stays_full() {
    let svc = service(ReadAheadConfig {
        max_streams: 1,
        evict_after_secs: 5,
        ..Default::default()
    });
    let _busy = svc.try_admit_stream().unwrap();
    let open = Arc::new(());
    let socket = open.clone();
    let input = stream::repeat_with(move || {
        let _keep_alive = &socket;
        Ok(Bytes::from_static(b"frame"))
    });
    let (mut rx, task) = start(&svc, &lane(&svc), Box::pin(input), None);
    yield_now().await;
    assert_eq!(Arc::strong_count(&open), 2);
    advance(Duration::from_secs(6)).await;
    yield_now().await;
    assert_eq!(Arc::strong_count(&open), 1);
    assert_eq!(svc.telemetry_snapshot().reserved_bytes, 0);
    assert_eq!(&rx.recv().await.unwrap().unwrap()[..], b"frame");
    assert!(rx.recv().await.unwrap().is_err());
    joined(task).await;
}

#[tokio::test(start_paused = true)]
async fn idle_stops_pulling_then_evicts_without_reopening_or_claiming_eof() {
    let svc = service(ReadAheadConfig {
        pause_after_secs: 2,
        evict_after_secs: 5,
        ..Default::default()
    });
    let lane = lane(&svc);
    let body = stream::unfold(0u8, |n| async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Some((Ok(Bytes::from(vec![n; BLOCK])), n + 1))
    });
    let (mut rx, task) = start(&svc, &lane, Box::pin(body), None);
    assert_eq!(rx.recv().await.unwrap().unwrap()[0], 0);
    for _ in 0..27 {
        advance(Duration::from_millis(100)).await;
        yield_now().await;
    }
    let held = svc.telemetry_snapshot().buffered_bytes_ahead;
    assert!(held > 0 && held < 2 * MIB);
    advance(Duration::from_secs(1)).await;
    yield_now().await;
    assert_eq!(svc.telemetry_snapshot().buffered_bytes_ahead, held);
    assert_eq!(rx.recv().await.unwrap().unwrap()[0], 1);
    yield_now().await;
    advance(Duration::from_secs(6)).await;
    yield_now().await;
    assert_eq!(svc.global_budget().used_bytes(), BLOCK as u64);
    assert_eq!(svc.telemetry_snapshot().active_streams, 0);
    assert_eq!(rx.recv().await.unwrap().unwrap()[0], 2);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    assert!(rx.recv().await.unwrap().is_err());
    joined(task).await;
}

#[tokio::test(start_paused = true)]
async fn short_long_and_failed_bodies_never_report_clean_eof_or_cross_the_advertised_end() {
    let svc = service(ReadAheadConfig::default());
    for final_item in [
        None,
        Some(Ok(Bytes::from_static(b"overflow"))),
        Some(Err(UpstreamFault::BodyIo)),
    ] {
        let lane = lane(&svc);
        let input = stream::iter(
            [Ok(Bytes::from_static(b"a")), Ok(Bytes::from_static(b"bc"))]
                .into_iter()
                .chain(final_item),
        );
        let (mut rx, task) = start(&svc, &lane, Box::pin(input), Some(4));
        yield_now().await;
        assert_eq!(&rx.recv().await.unwrap().unwrap()[..], b"a");
        assert_eq!(&rx.recv().await.unwrap().unwrap()[..], b"bc");
        assert!(rx.recv().await.unwrap().is_err());
        assert!(rx.recv().await.is_none());
        joined(task).await;
        assert_eq!(svc.global_budget().used_bytes(), 0);
    }
}
