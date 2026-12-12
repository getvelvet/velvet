//! Deterministic read-ahead playback simulator. Run the release example with
//! no arguments to validate all traces, or with `--scored-only` during tuning.
//! `--buffer-only` compares the ordinary LAN relay with and without a
//! sequential reserve, using a finite TV buffer and a wall-clock CDN trace.
//! The baseline revision also accepts `--baseline` to record the known bounded
//! EOF probe regression, including the resulting player reconnect.
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use futures::{StreamExt, stream};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use velvet_brain::readahead::controller::ReadAheadStream;
use velvet_brain::readahead::{
    PinnedTarget, PlaybackLane, RangeResponse, RangeTransport, ReadAheadConfig, ReadAheadMode,
    ReadAheadService, RequestClass, UpstreamFault, UpstreamSpec, classify_request,
    parse_retry_after,
};

#[path = "readahead_bench/playback.rs"]
mod playback;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const SIZE: u64 = 512 * MIB;
const PACKET: u64 = 64 * KIB;
const TTFB: Duration = Duration::from_millis(25);
const STALL: Duration = Duration::from_millis(100);
const SCORED: [&str; 5] = [
    "vbr_spike_85mbps",
    "straggler_socket_3s",
    "rapid_seek_storm_5x",
    "mkv_cues_probe_midplay",
    "dual_tv_ram_cap",
];

fn transfer_time(bytes: u64, mbps: u64) -> Duration {
    Duration::from_micros((bytes * 8).div_ceil(mbps))
}

// An absolute-offset hash, independent of packet or request boundaries.
// The player recomputes it for each and every byte that crosses the proxy.
fn payload(offset: u64) -> u8 {
    let x = (offset ^ (offset >> 17)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (x ^ (x >> 31) ^ (x >> 56)) as u8
}

#[derive(Clone, Copy)]
enum OriginPlan {
    Plain,
    Straggler,
    Shared,
    Holdout,
    Playback(playback::Scenario, Instant),
}

#[derive(Default)]
struct OriginStats {
    starts: u64,
    active: u64,
    peak_active: u64,
    sent: u64,
    limits: u64,
    delayed: bool,
    forced_limit: bool,
    retry_until: Option<Instant>,
    early_starts: u64,
}

struct OriginState {
    stats: OriginStats,
    credits: Duration,
    refill_at: Instant,
    rng: u64,
}

struct Origin {
    plan: OriginPlan,
    state: Arc<Mutex<OriginState>>,
}

impl Origin {
    fn new(plan: OriginPlan) -> Self {
        Self {
            plan,
            state: Arc::new(Mutex::new(OriginState {
                stats: OriginStats::default(),
                credits: TOKEN_PERIOD * BURST,
                refill_at: Instant::now(),
                rng: 0x768D_8297_BB64_4409,
            })),
        }
    }
}

const TOKEN_PERIOD: Duration = Duration::from_millis(95);
const BURST: u32 = 5;

fn lock(state: &Mutex<OriginState>) -> MutexGuard<'_, OriginState> {
    state.lock().unwrap()
}

struct Socket(Arc<Mutex<OriginState>>);

impl Drop for Socket {
    fn drop(&mut self) {
        lock(&self.0).stats.active -= 1;
    }
}

impl RangeTransport for Origin {
    fn fetch_range<'a>(
        &'a self,
        _: &'a UpstreamSpec,
        start: u64,
        end: u64,
        _: Option<PinnedTarget>,
        header_timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<RangeResponse, UpstreamFault>> + Send + 'a>> {
        Box::pin(async move {
            assert!(start <= end && end < SIZE);
            let now = Instant::now();
            let (delay, mbps, retry, socket) = {
                let mut state = lock(&self.state);
                let mut delay = TTFB;
                let mut mbps = 40;
                let mut retry = None;
                state.stats.starts += 1;
                if state.stats.retry_until.is_some_and(|until| now < until) {
                    state.stats.early_starts += 1;
                }
                match self.plan {
                    OriginPlan::Plain | OriginPlan::Playback(..) => {}
                    OriginPlan::Straggler => {
                        if start == 4 * MIB && !state.stats.delayed {
                            delay += Duration::from_secs(3);
                            state.stats.delayed = true;
                        }
                    }
                    OriginPlan::Shared => {
                        // Shared provider burst capacity and refill rate across both
                        // lanes, with a concurrency ceiling independent of the proxy.
                        state.credits =
                            (state.credits + (now - state.refill_at)).min(TOKEN_PERIOD * BURST);
                        state.refill_at = now;
                        if state.credits < TOKEN_PERIOD || state.stats.active >= 4 {
                            retry = Some(1);
                        } else {
                            state.credits -= TOKEN_PERIOD;
                        }
                    }
                    OriginPlan::Holdout => {
                        state.rng ^= state.rng << 13;
                        state.rng ^= state.rng >> 7;
                        state.rng ^= state.rng << 17;
                        delay += Duration::from_millis(state.rng % 61);
                        if start >= 96 * MIB && !state.stats.forced_limit {
                            state.stats.forced_limit = true;
                            retry = Some(2);
                        }
                        if state.stats.forced_limit {
                            mbps = 28;
                        }
                    }
                }
                let socket = if retry.is_some() {
                    None
                } else {
                    state.stats.active += 1;
                    state.stats.peak_active = state.stats.peak_active.max(state.stats.active);
                    Some(Socket(self.state.clone()))
                };
                (delay, mbps, retry, socket)
            };

            timeout(header_timeout, sleep(delay))
                .await
                .map_err(|_| UpstreamFault::Timeout)?;

            let mut headers = HeaderMap::new();
            if let Some(seconds) = retry {
                let mut state = lock(&self.state);
                state.stats.limits += 1;
                // The limit takes effect when the origin returns the response.
                let deadline = Instant::now() + Duration::from_secs(seconds);
                state.stats.retry_until = Some(
                    state
                        .stats
                        .retry_until
                        .map_or(deadline, |old| old.max(deadline)),
                );
                headers.insert(header::RETRY_AFTER, HeaderValue::from(seconds));
                // Mirror the production transport's conversion from HTTP to a fault.
                return Err(UpstreamFault::RateLimited {
                    retry_after_secs: parse_retry_after(headers.get(header::RETRY_AFTER))
                        .map(|wait| wait.as_secs()),
                });
            }

            headers.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {start}-{end}/{SIZE}")).unwrap(),
            );
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(end - start + 1));
            headers.insert(header::ETAG, HeaderValue::from_static("\"bench-v1\""));
            let headers_at = Instant::now();
            let socket = socket.unwrap();
            if let OriginPlan::Playback(scenario, started) = self.plan {
                return Ok(RangeResponse {
                    status: StatusCode::PARTIAL_CONTENT,
                    headers,
                    final_url: None,
                    body: playback::cdn_body(socket, start, end, scenario, started),
                });
            }
            let body = stream::unfold((start, socket), move |(offset, socket)| async move {
                if offset > end {
                    return None;
                }
                let next = (offset + PACKET).min(end + 1);
                sleep_until(headers_at + transfer_time(next - start, mbps)).await;
                let bytes = (offset..next).map(payload).collect::<Vec<_>>();
                lock(&socket.0).stats.sent += next - offset;
                Some((Ok(Bytes::from(bytes)), (next, socket)))
            });
            Ok(RangeResponse {
                status: StatusCode::PARTIAL_CONTENT,
                headers,
                final_url: None,
                body: Box::pin(body),
            })
        })
    }
}

#[derive(Default)]
struct Player {
    bytes: u64,
    stalls: u64,
    active_time: Duration,
    playback_bytes: u64,
}

impl Player {
    fn verify(&mut self, cursor: &mut u64, bytes: Bytes) {
        for &byte in &bytes {
            assert_eq!(byte, payload(*cursor), "corrupt byte at offset {cursor}");
            *cursor += 1;
        }
        self.bytes += bytes.len() as u64;
    }

    async fn play(&mut self, body: &mut ReadAheadStream, len: u64, mbps: u64) {
        let started = Instant::now();
        let mut cursor = body.generation().cursor();
        let start = cursor;
        let mut deadline = started;
        let mut late = Duration::ZERO;
        while cursor < start + len {
            if deadline > Instant::now() {
                sleep_until(deadline).await;
            }
            let read_started = Instant::now();
            let bytes = body
                .next_chunk()
                .await
                .expect("short body")
                .expect("playback failed");
            let delay = read_started.elapsed();
            // Carry the fractional playback interval forward. Timer-wheel
            // rounding must not lower the nominal bitrate on every packet.
            // Only actual waits for the body delay the playout schedule.
            if delay <= Duration::from_millis(1) {
                late = Duration::ZERO;
            } else {
                if late < STALL && late + delay >= STALL {
                    self.stalls += 1;
                }
                late += delay;
            }
            deadline += delay + transfer_time(bytes.len() as u64, mbps);
            self.verify(&mut cursor, bytes);
        }
        assert_eq!(
            cursor,
            start + len,
            "playback segment must end on a packet boundary"
        );
        sleep_until(deadline).await;
        self.active_time += started.elapsed();
        self.playback_bytes += len;
    }

    async fn probe(&mut self, origin: &Origin, spec: &UpstreamSpec, start: u64, end: u64) {
        let response = origin
            .fetch_range(spec, start, end, None, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(response.status, StatusCode::PARTIAL_CONTENT);
        let mut body = response.body;
        let mut cursor = start;
        while let Some(bytes) = body.next().await {
            self.verify(&mut cursor, bytes.unwrap());
        }
        assert_eq!(cursor, end + 1);
    }
}

fn open(
    service: &Arc<ReadAheadService>,
    lane: &Arc<PlaybackLane>,
    start: u64,
    end: u64,
    seek: bool,
) -> ReadAheadStream {
    let seq = lane.begin_main_request();
    service
        .start_stream_for_seq(lane.clone(), start, end, SIZE, seek, Some(seq))
        .expect("read-ahead admission failed")
}

fn lane(service: &ReadAheadService, bitrate: u64) -> Arc<PlaybackLane> {
    service.create_lane(
        Arc::new(UpstreamSpec::new(
            "http://benchmark.invalid/media".into(),
            Vec::new(),
            false,
            Some("torbox".into()),
        )),
        (bitrate > 0).then_some(bitrate * 1_000_000),
    )
}

fn close(service: &ReadAheadService, body: ReadAheadStream, lane: &PlaybackLane) {
    drop(body);
    assert_eq!(
        lane.stream_budget.used_bytes(),
        0,
        "body drop must release lane RAM"
    );
    if service.telemetry_snapshot().active_streams == 0 {
        assert_eq!(
            service.global_budget().used_bytes(),
            0,
            "last body drop must release global RAM"
        );
    }
}

async fn dual(service: &Arc<ReadAheadService>) -> (Player, Player) {
    let a = lane(service, 48);
    let b = lane(service, 16);
    assert!(Arc::ptr_eq(&a.provider_limiter, &b.provider_limiter));
    let mut first = open(service, &a, 0, SIZE - 1, false);
    let mut second = open(service, &b, 192 * MIB, SIZE - 1, false);
    assert!(service.try_admit_stream().is_none());
    let (a_player, b_player) = tokio::join!(
        async {
            let mut player = Player::default();
            player.play(&mut first, 8 * MIB, 48).await;
            sleep(Duration::from_secs(14)).await;
            player.play(&mut first, 16 * MIB, 48).await;
            close(service, first, &a);
            player
        },
        async {
            let mut player = Player::default();
            player.play(&mut second, 32 * MIB, 16).await;
            close(service, second, &b);
            player
        },
    );
    assert!(a.stream_budget.peak_bytes() <= 16 * MIB);
    assert!(b.stream_budget.peak_bytes() <= 16 * MIB);
    (a_player, b_player)
}

async fn single(
    name: &str,
    service: &Arc<ReadAheadService>,
    origin: &Origin,
    baseline: bool,
) -> Player {
    let demand = match name {
        "straggler_socket_3s" => 60,
        "rapid_seek_storm_5x" => 35,
        "mkv_cues_probe_midplay" => 32,
        "mixed_holdout" => 30,
        _ => 24,
    };
    let lane = lane(service, demand);
    let mut body = open(service, &lane, 0, SIZE - 1, false);
    let mut player = Player::default();
    match name {
        "vbr_spike_85mbps" => {
            player.play(&mut body, 8 * MIB, 24).await;
            player.play(&mut body, 32 * MIB, 85).await;
            player.play(&mut body, 8 * MIB, 24).await;
        }
        "straggler_socket_3s" => {
            player.play(&mut body, 24 * MIB, 60).await;
        }
        "rapid_seek_storm_5x" => {
            player.play(&mut body, 128 * KIB, demand).await;
            for seek in 1..=5 {
                let started = Instant::now();
                let previous = body.generation().clone();
                body = open(service, &lane, seek * 16 * MIB, SIZE - 1, true);
                assert!(previous.is_stopped());
                assert_eq!(service.telemetry_snapshot().active_streams, 1);
                assert!(
                    service.try_admit_stream().is_none(),
                    "lane must retain its permit"
                );
                player.play(&mut body, 128 * KIB, demand).await;
                if seek < 5 {
                    sleep_until(started + Duration::from_millis(250)).await;
                }
            }
            player.play(&mut body, 4 * MIB, demand).await;
            assert_eq!(service.telemetry_snapshot().reanchors, 5);
        }
        "mkv_cues_probe_midplay" => {
            player.play(&mut body, 8 * MIB, demand).await;
            let position = body.generation().cursor();
            let probes = [
                (64 * MIB, Some(64 * MIB + 512 * KIB - 1), false),
                (SIZE - 256 * KIB, Some(SIZE - 1), true),
                (SIZE - 1536 * KIB, Some(SIZE - 1), false),
                (SIZE - 2 * MIB, None, false),
            ];
            for (start, end, suffix) in probes {
                let request =
                    classify_request(start, end, Some(SIZE), lane.has_active_generation(), suffix);
                let end = end.unwrap_or(SIZE - 1);
                match request {
                    RequestClass::BypassProbe => player.probe(origin, &lane.spec, start, end).await,
                    RequestClass::MainPlayback => {
                        assert!(
                            baseline && start == SIZE - 1536 * KIB,
                            "misclassified metadata probe"
                        );
                        body = open(service, &lane, start, end, true);
                        let mut cursor = start;
                        while let Some(bytes) = body.next_chunk().await {
                            player.verify(&mut cursor, bytes.unwrap());
                        }
                        assert_eq!(cursor, end + 1);
                        body = open(service, &lane, position, SIZE - 1, true);
                    }
                }
            }
            player.play(&mut body, 12 * MIB, demand).await;
            assert_eq!(
                service.telemetry_snapshot().reanchors,
                if baseline { 2 } else { 0 }
            );
        }
        "mixed_holdout" => {
            player.play(&mut body, 12 * MIB, demand).await;
            body = open(service, &lane, 96 * MIB, SIZE - 1, true);
            player.play(&mut body, 12 * MIB, 24).await;
            assert_eq!(service.telemetry_snapshot().reanchors, 1);
        }
        _ => unreachable!(),
    }
    assert!(lane.stream_budget.peak_bytes() <= service.config().max_stream_bytes());
    close(service, body, &lane);
    player
}

struct Sample {
    stalls: u64,
    wait_ms: f64,
    bytes: u64,
    waste: u64,
    ram_mib: f64,
    mbps: f64,
    limits: u64,
}

impl Sample {
    fn composite(&self) -> f64 {
        1000.0 * self.stalls as f64
            + self.wait_ms / 10.0
            + 50.0 * self.waste as f64 / self.bytes.max(1) as f64
            + 0.5 * self.ram_mib
            + 200.0 * self.limits as f64
    }
}

async fn trace(name: &str, base_cfg: &ReadAheadConfig, baseline: bool) -> Sample {
    let plan = match name {
        "straggler_socket_3s" => OriginPlan::Straggler,
        "dual_tv_ram_cap" => OriginPlan::Shared,
        "mixed_holdout" => OriginPlan::Holdout,
        _ => OriginPlan::Plain,
    };
    let origin = Arc::new(Origin::new(plan));
    let mut cfg = base_cfg.clone();
    if name == "dual_tv_ram_cap" {
        cfg.max_stream_mib = 16;
        cfg.max_total_mib = 24;
        cfg.max_streams = 2;
    } else {
        cfg.max_streams = 1;
    }
    let service = Arc::new(ReadAheadService::with_transport(cfg, origin.clone()));
    let (first, second) = timeout(Duration::from_secs(90), async {
        if name == "dual_tv_ram_cap" {
            dual(&service).await
        } else {
            (
                single(name, &service, &origin, baseline).await,
                Player::default(),
            )
        }
    })
    .await
    .expect("trace timed out");
    timeout(Duration::from_secs(1), async {
        while service.telemetry_snapshot().active_workers != 0
            || lock(&origin.state).stats.active != 0
        {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("workers failed to drain");

    let telemetry = service.telemetry_snapshot();
    let bytes = first.bytes + second.bytes;
    let state = lock(&origin.state);
    let stats = &state.stats;
    assert!(bytes > 0 && stats.sent >= bytes);
    assert_eq!(
        stats.early_starts, 0,
        "upstream requests during Retry-After"
    );
    assert!(
        stats.peak_active
            <= if name == "mkv_cues_probe_midplay" {
                5
            } else {
                4
            }
    );
    assert_eq!(telemetry.active_streams, 0);
    assert_eq!(telemetry.reserved_bytes, 0);
    assert_eq!(
        telemetry.single_stream_fallbacks,
        u64::from(name == "dual_tv_ram_cap") + if name == "rapid_seek_storm_5x" { 5 } else { 0 }
    );
    assert!(telemetry.peak_reserved_bytes <= service.config().max_total_bytes());
    if name == "straggler_socket_3s" {
        assert!(stats.delayed);
    }
    if name == "mixed_holdout" {
        assert!(stats.forced_limit && stats.limits == 1 && telemetry.rate_limits_429 == 1);
    }
    let sample = Sample {
        stalls: first.stalls + second.stalls,
        wait_ms: telemetry.frontier_wait_us as f64 / 1000.0,
        bytes,
        waste: stats.sent - bytes,
        ram_mib: telemetry.peak_reserved_bytes as f64 / MIB as f64,
        mbps: (first.playback_bytes + second.playback_bytes) as f64 * 8.0
            / (first.active_time + second.active_time).as_micros() as f64,
        limits: stats.limits,
    };
    println!(
        "{name} stalls={} wait_ms={:.3} delivered={} origin={} requests={} sockets={} retries={} hedges={} reanchors={} waste={} ram_mib={:.3} mbps={:.3} 429s={}",
        sample.stalls,
        sample.wait_ms,
        bytes,
        stats.sent,
        stats.starts,
        stats.peak_active,
        telemetry.retries,
        telemetry.hedges,
        telemetry.reanchors,
        sample.waste,
        sample.ram_mib,
        sample.mbps,
        sample.limits,
    );
    sample
}

fn metric(name: &str, value: f64) {
    println!("METRIC {name}={value:.6}");
}

#[tokio::main(flavor = "current_thread", start_paused = true)]
async fn main() {
    if std::env::args().nth(1).as_deref() == Some("--buffer-only") {
        playback::compare().await;
        return;
    }
    let mut cfg = ReadAheadConfig {
        mode: ReadAheadMode::Auto,
        ..ReadAheadConfig::default()
    };
    let mut baseline = false;
    let mut scored_only = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--baseline" => baseline = true,
            "--scored-only" => scored_only = true,
            _ => {
                let (key, raw) = arg.split_once('=').expect("expected key=value");
                let value = raw.parse::<usize>().expect("expected a positive integer");
                match key {
                    "chunk_kib" => cfg.chunk_kib = value,
                    "max_stream_mib" => cfg.max_stream_mib = value,
                    "hedge_delay_ms" => cfg.hedge_delay_ms = value as u64,
                    "auto_bitrate_mbps" => cfg.auto_bitrate_mbps = value.try_into().unwrap(),
                    "pause_after_secs" => cfg.pause_after_secs = value as u64,
                    _ => panic!("unknown tuning parameter {key}"),
                }
            }
        }
    }
    let mut samples = Vec::new();
    for name in SCORED {
        let sample = trace(name, &cfg, baseline).await;
        metric(&format!("{name}_composite"), sample.composite());
        samples.push(sample);
    }
    let count = samples.len() as f64;
    let sum = |f: fn(&Sample) -> f64| samples.iter().map(f).sum::<f64>();
    metric("composite", sum(Sample::composite) / count);
    metric("stalls", sum(|s| s.stalls as f64));
    metric("frontier_wait_ms", sum(|s| s.wait_ms));
    metric(
        "waste_pct",
        100.0 * sum(|s| s.waste as f64) / sum(|s| s.bytes as f64),
    );
    metric(
        "peak_ram_mib",
        samples.iter().map(|s| s.ram_mib).fold(0.0, f64::max),
    );
    metric("sustained_mbps", sum(|s| s.mbps) / count);
    metric("rate_limits_429", sum(|s| s.limits as f64));
    if !scored_only {
        let holdout = trace(
            "mixed_holdout",
            &ReadAheadConfig {
                mode: ReadAheadMode::Auto,
                ..ReadAheadConfig::default()
            },
            baseline,
        )
        .await;
        metric("holdout_composite", holdout.composite());
        if !baseline {
            playback::compare().await;
        }
    }
}
