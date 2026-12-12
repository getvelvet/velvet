//! Finite-buffer test of the production relay from response headers onward.
//! Same origin, byte checker, client thresholds and cancellation in both modes.
use super::*;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use velvet_brain::readahead::RangeByteStream;
use velvet_brain::remote::RemoteHub;
use velvet_proto::{DeviceProfile, RemoteEvent};

const STEP: Duration = Duration::from_millis(10);
const BPS: u64 = 25_000_000 / 8;
const TV_BYTES: u64 = 40 * MIB;
const WARM: u64 = 26;
const SEEK: u64 = 256 * MIB;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scenario {
    OneDip,
    Cluster,
    UnknownRate,
    LostHeartbeat,
    AfterSeek,
    Slow,
    TwoViewers,
    Cancel,
}

impl Scenario {
    fn mbps(self, elapsed: Duration) -> u64 {
        let t = elapsed.as_secs();
        match self {
            Self::AfterSeek if (28..36).contains(&t) => 1,
            Self::OneDip if (26..34).contains(&t) => 1,
            Self::Slow if t >= WARM => 9,
            Self::Cluster | Self::UnknownRate | Self::LostHeartbeat | Self::TwoViewers => match t {
                26..34 => 1,
                35..42 => 5,
                43..48 => 9,
                34 | 42 => 40,
                _ => 50,
            },
            _ => 50,
        }
    }

    fn duration(self) -> Duration {
        Duration::from_secs(match self {
            Self::OneDip => 34,
            Self::Slow => 76,
            Self::AfterSeek => 42,
            Self::Cancel => WARM,
            _ => 54,
        })
    }
}

/// One response. No accumulated bandwidth credit while the relay is
/// backpressured: a pull after a long gap buys only the next 10 ms of data.
pub(super) fn cdn_body(
    socket: Socket,
    start: u64,
    end: u64,
    scenario: Scenario,
    started: Instant,
) -> RangeByteStream {
    Box::pin(stream::unfold(
        (start, socket),
        move |(offset, socket)| async move {
            if offset > end {
                return None;
            }
            let rate = scenario.mbps(started.elapsed());
            sleep(STEP).await;
            let next = (offset + rate * 1250).min(end + 1);
            let bytes = Bytes::from((offset..next).map(payload).collect::<Vec<_>>());
            lock(&socket.0).stats.sent += next - offset;
            Some((Ok(bytes), (next, socket)))
        },
    ))
}

struct Pipe {
    rx: mpsc::Receiver<std::io::Result<Bytes>>,
    task: JoinHandle<()>,
}

impl Pipe {
    async fn open(svc: &Arc<ReadAheadService>, lane: &Arc<PlaybackLane>, start: u64) -> Self {
        let seq = lane.begin_main_request();
        let response = svc
            .transport()
            .fetch_range(&lane.spec, start, SIZE - 1, None, Duration::from_secs(10))
            .await
            .unwrap();
        let cr = lane
            .verify_and_record_partial(&response.headers, start, SIZE - 1, None)
            .unwrap();
        let (tx, rx) = mpsc::channel(if start == SEEK { 16 } else { 4 });
        let task = tokio::spawn(svc.clone().relay_sequential(
            lane.clone(),
            Some(seq),
            response.body,
            Some(cr.len()),
            tx,
        ));
        Self { rx, task }
    }

    async fn cancel(self) {
        drop(self.rx);
        timeout(Duration::from_millis(100), self.task)
            .await
            .unwrap()
            .unwrap();
    }
}

#[derive(Default)]
struct Playout {
    player: Player,
    first_byte_ms: u128,
    first_play_ms: u128,
    underflow_ms: u64,
    min_tv_bytes: u64,
    at_dip_bytes: u64,
    at_dip_target: u64,
    max_target: u64,
}

impl Playout {
    fn heartbeat(
        &self,
        id: &str,
        cursor: u64,
        tv: u64,
        waiting: bool,
        seeking: bool,
    ) -> RemoteEvent {
        serde_json::from_value(serde_json::json!({
            "type": "device_state", "device_id": id, "device_name": id, "screen": "player",
            "now_playing": {
                "media_id": "film", "title": "Film", "playback_id": id,
                "position_secs": (cursor - tv) as f64 / BPS as f64,
                "duration_secs": SIZE as f64 / BPS as f64,
                "paused": false, "stream_badge": ""
            },
            "telemetry": { "buffer": {
                "started": self.first_play_ms > 0, "loading": tv + PACKET <= TV_BYTES,
                "buffered_ms": tv * 1000 / BPS, "seek_recovery": seeking,
                "rebuffering": waiting, "rebuffer_count": self.player.stalls, "rebuffer_ms": self.underflow_ms
            }}
        })).unwrap()
    }
}

async fn watch(
    svc: &Arc<ReadAheadService>,
    hub: &RemoteHub,
    id: &str,
    scenario: Scenario,
    start: Instant,
) -> Playout {
    // No bitrate hint. As in the LAN handler, a confirmed response size
    // and a matching, fresh device_state must supply the estimate.
    let lane = lane(svc, 0);
    let (socket, mut rx) = hub.connect().unwrap();
    assert!(hub.register_device(socket, DeviceProfile::fire_tv_aftdct31(id)));
    lane.bind_viewer(hub.clone(), id.into(), id.into());
    let mut cursor = 4608 * KIB; // first byte after the cut-through span
    let mut pipe = Pipe::open(svc, &lane, cursor).await;
    let mut tv = 0;
    let mut result = Playout {
        min_tv_bytes: TV_BYTES,
        ..Default::default()
    };
    let mut start_threshold = BPS * 42 / 1000;
    let mut waiting = false;
    let mut deadline = start + STEP;
    while deadline <= start + scenario.duration() {
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => {
                let elapsed = deadline - start;
                deadline += STEP;
                if elapsed.subsec_millis() == 0 {
                    let target = svc.telemetry_snapshot().reserve_target_bytes;
                    result.max_target = result.max_target.max(target);
                    if scenario != Scenario::UnknownRate
                        && (scenario != Scenario::LostHeartbeat || (8..=16).contains(&elapsed.as_secs()))
                    {
                        let seeking = start_threshold != 0 && result.first_play_ms != 0;
                        hub.handle_event(socket, result.heartbeat(id, cursor, tv, waiting, seeking));
                    }
                    while rx.try_recv().is_ok() {}
                }
                if scenario == Scenario::AfterSeek && elapsed == Duration::from_secs(WARM) {
                    pipe.cancel().await;
                    assert_eq!(lane.stream_budget.used_bytes(), 0);
                    cursor = SEEK;
                    pipe = Pipe::open(svc, &lane, cursor).await;
                    tv = 0;
                    start_threshold = BPS * 350 / 1000;
                    continue;
                }
                if elapsed == Duration::from_secs(if scenario == Scenario::AfterSeek { 28 } else { WARM }) {
                    result.at_dip_bytes = tv;
                    result.at_dip_target = svc.telemetry_snapshot().reserve_target_bytes;
                }
                if start_threshold != 0 {
                    if tv < start_threshold { continue; }
                    start_threshold = 0;
                    if result.first_play_ms == 0 { result.first_play_ms = elapsed.as_millis(); }
                }
                if waiting && tv >= 3 * BPS { waiting = false; }
                if !waiting && tv < BPS / 100 {
                    waiting = true;
                    result.player.stalls += 1;
                }
                if waiting {
                    result.underflow_ms += 10;
                } else {
                    tv -= BPS / 100;
                }
                if result.at_dip_bytes > 0 { result.min_tv_bytes = result.min_tv_bytes.min(tv); }
            }
            item = pipe.rx.recv(), if tv + PACKET <= TV_BYTES => {
                let bytes = item.expect("unexpected EOF").expect("relay error");
                if result.player.bytes == 0 { result.first_byte_ms = start.elapsed().as_millis(); }
                tv += bytes.len() as u64;
                assert!(tv <= TV_BYTES);
                result.player.verify(&mut cursor, bytes);
            }
        }
    }
    pipe.cancel().await;
    hub.disconnect(socket);
    assert_eq!(lane.stream_budget.used_bytes(), 0);
    assert!(lane.stream_budget.peak_bytes() <= svc.config().max_stream_bytes());
    result
}

async fn trace(scenario: Scenario, mode: ReadAheadMode) -> Playout {
    let start = Instant::now();
    let origin = Arc::new(Origin::new(OriginPlan::Playback(scenario, start)));
    let mut cfg = ReadAheadConfig {
        mode,
        ..Default::default()
    };
    let dual = scenario == Scenario::TwoViewers;
    if dual {
        cfg.max_stream_mib = 32;
        cfg.max_total_mib = 32;
    }
    let service = Arc::new(ReadAheadService::with_transport(cfg, origin.clone()));
    let hub = RemoteHub::default();
    let (first, second) = if dual {
        tokio::join!(
            watch(&service, &hub, "tv-1", scenario, start),
            watch(&service, &hub, "tv-2", scenario, start)
        )
    } else {
        (
            watch(&service, &hub, "tv-1", scenario, start).await,
            Playout::default(),
        )
    };
    let t = service.telemetry_snapshot();
    let state = lock(&origin.state);
    let stats = &state.stats;
    let waste = stats.sent - first.player.bytes - second.player.bytes;
    let viewers = if dual { 2 } else { 1 };
    assert_eq!(
        stats.starts,
        viewers + u64::from(scenario == Scenario::AfterSeek)
    );
    assert_eq!((stats.peak_active, stats.active), (viewers, 0));
    assert_eq!(
        (
            t.active_streams,
            t.active_workers,
            t.reserved_bytes,
            t.buffered_bytes_ahead,
            t.reserve_target_bytes,
        ),
        (0, 0, 0, 0, 0)
    );
    assert!(t.peak_reserved_bytes <= service.config().max_total_bytes());
    if mode == ReadAheadMode::Off {
        assert_eq!(t.peak_reserved_bytes, 0);
    } else {
        assert_eq!(t.sessions_armed, stats.starts);
        assert!(t.peak_reserved_bytes > 0);
        assert_eq!(t.origin_bytes, stats.sent);
        assert_eq!(t.origin_bytes, t.delivered_bytes + t.discarded_bytes);
        assert!(waste >= t.discarded_bytes);
        let target = match scenario {
            Scenario::UnknownRate | Scenario::LostHeartbeat => 16 * MIB,
            _ => viewers * 10 * BPS,
        };
        assert_eq!(first.at_dip_target, target);
        if scenario == Scenario::LostHeartbeat {
            assert_eq!(first.max_target, 10 * BPS);
        }
        if scenario == Scenario::Slow {
            assert_eq!(first.max_target, 15 * BPS);
        }
    }
    if scenario == Scenario::Cancel {
        // A full queue, four output frames and at most one in-flight frame.
        let target = first.at_dip_target;
        assert!((target..=target + 5 * PACKET).contains(&waste));
    }
    if dual {
        assert_eq!(first.player.stalls, second.player.stalls);
        assert_eq!(first.underflow_ms, second.underflow_ms);
    }
    println!(
        "{scenario:?} {mode:?} first_byte_ms={} first_play_ms={} tv_at_dip_s={:.2} min_tv_s={:.2} stalls={} underflow_ms={} requests={} peak_requests={} peak_MiB={:.2} waste_MiB={:.2} max_target_MiB={:.2}",
        first.first_byte_ms,
        first.first_play_ms,
        first.at_dip_bytes as f64 / BPS as f64,
        first.min_tv_bytes as f64 / BPS as f64,
        first.player.stalls,
        first.underflow_ms,
        stats.starts,
        stats.peak_active,
        t.peak_reserved_bytes as f64 / MIB as f64,
        waste as f64 / MIB as f64,
        first.max_target as f64 / MIB as f64,
    );
    first
}

pub(super) async fn compare() {
    use Scenario::*;
    for scenario in [
        OneDip,
        Cluster,
        UnknownRate,
        LostHeartbeat,
        AfterSeek,
        Slow,
        TwoViewers,
        Cancel,
    ] {
        let off = trace(scenario, ReadAheadMode::default()).await;
        let on = trace(scenario, ReadAheadMode::Buffer).await;
        assert_eq!(on.first_byte_ms, off.first_byte_ms);
        assert_eq!(on.first_play_ms, off.first_play_ms);
        assert!(on.first_byte_ms > 0 && on.first_play_ms > 0);
        match scenario {
            OneDip => {
                assert_eq!((off.underflow_ms, on.underflow_ms), (0, 0));
                assert!(off.min_tv_bytes >= 5 * BPS && on.min_tv_bytes > off.min_tv_bytes);
            }
            Cluster | UnknownRate | LostHeartbeat | TwoViewers => {
                assert!(off.underflow_ms > 0 && on.underflow_ms == 0);
                assert!(on.min_tv_bytes >= 2 * BPS);
            }
            AfterSeek => {
                assert!(on.at_dip_bytes < 3 * BPS && on.underflow_ms > 0);
                assert_eq!(off.underflow_ms, on.underflow_ms);
            }
            Slow => assert!(on.underflow_ms > 0 && on.underflow_ms < off.underflow_ms),
            Cancel => {}
        }
    }
}
