//! Comprehensive unit, security, failure-mode, and deterministic per-socket throttled
//! throughput benchmark tests for the Brain LAN Parallel-Range Read-Ahead Proxy.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use crate::config::{BrainConfig, CliOptions, load_brain};
use crate::lan_ignition::{IgnitionHint, IgnitionOptions, LanIgnitionService};
use crate::readahead::{
    EntityBaseline, FallbackReason, ReadAheadConfig, ReadAheadConfigSource, ReadAheadMode,
    ReadAheadService, RequestClass, UpstreamFault, UpstreamSpec, ValidatedUpstream,
    classify_request, parse_content_range_strict, parse_retry_after,
};
use crate::watch::proxy::Upstream;

mod buffer_lan;

/// Deterministic synthetic byte generator for multi-GiB virtual files with zero RAM backing.
#[inline]
fn synth_byte(offset: u64) -> u8 {
    ((offset.wrapping_mul(0x9E37_79B1) >> 24) ^ (offset & 0xFF)) as u8
}

fn fill_synth(buf: &mut [u8], start_offset: u64) {
    for (i, b) in buf.iter_mut().enumerate() {
        *b = synth_byte(start_offset + i as u64);
    }
}

fn verify_synth(slice: &[u8], start_offset: u64) {
    for (i, &b) in slice.iter().enumerate() {
        let off = start_offset + i as u64;
        let exp = synth_byte(off);
        assert_eq!(
            b, exp,
            "byte mismatch at offset {off}: got {b:#x}, expected {exp:#x}"
        );
    }
}

/// Fault plan for the deterministic per-TCP-socket synthetic HTTP/1.1 Range server.
#[derive(Clone, Default)]
struct SyntheticFaultPlan {
    /// Per-TCP-socket throughput cap in bytes/sec (`None` = unthrottled).
    per_socket_bytes_per_sec: Option<u64>,
    /// Fixed TTFB delay before writing headers.
    ttfb_delay: Duration,
    /// Return 429 on these 1-based global request ordinals.
    rate_limit_ordinals: Vec<usize>,
    retry_after_secs: Option<u64>,
    /// Return 403 on all requests.
    always_403: bool,
    /// Return 200 OK instead of 206 Partial Content.
    force_200: bool,
    /// Rotate ETag after this many responses (`etag-v1` -> `etag-v2`).
    rotate_etag_after: Option<usize>,
    /// Return mismatched total size on request ordinals >= this.
    corrupt_total_after: Option<usize>,
    /// Stall body write after 0 bytes on this 1-based request ordinal for this duration.
    stall_ordinal: Option<(usize, Duration)>,
    /// Truncate response body to half length on this 1-based request ordinal.
    truncate_ordinal: Option<usize>,
    /// Return 302 redirect on request ordinals >= this.
    redirect_after: Option<usize>,
    /// Optional delay after first N bytes (for cut-through TTFB test).
    mid_delay_after: Option<(usize, Duration)>,
    /// Hold the ignition response after its first write until the test sees the first LAN bytes.
    first_write_gate: Option<Arc<tokio::sync::Notify>>,
}

#[derive(Default)]
struct SyntheticStats {
    tcp_accepts: AtomicUsize,
    active_conns: AtomicUsize,
    peak_concurrent_conns: AtomicUsize,
    requests: AtomicUsize,
    active_requests: AtomicUsize,
    peak_requests: AtomicUsize,
    status_429: AtomicUsize,
    bytes_sent: AtomicU64,
}

struct TokenBucket {
    rate_bps: u64,
    burst: u64,
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    fn new(rate_bps: u64, burst: u64) -> Self {
        Self {
            rate_bps,
            burst,
            tokens: burst as f64,
            last: Instant::now(),
        }
    }

    async fn consume(&mut self, bytes: usize) {
        let need = bytes as f64;
        loop {
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
            self.last = now;
            self.tokens = (self.tokens + elapsed * self.rate_bps as f64).min(self.burst as f64);
            if self.tokens >= need {
                self.tokens -= need;
                return;
            }
            let deficit = need - self.tokens;
            let wait_secs = deficit / self.rate_bps as f64;
            let wait = Duration::from_secs_f64(wait_secs.max(0.001));
            tokio::time::sleep(wait).await;
        }
    }
}

/// Starts a real TCP loopback HTTP/1.1 Keep-Alive Range server with an independent token-bucket
/// bandwidth ceiling per accepted TCP socket!
async fn start_throttled_http_server(
    total_size: u64,
    plan: SyntheticFaultPlan,
) -> (String, Arc<SyntheticStats>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stats = Arc::new(SyntheticStats::default());
    let stats_srv = stats.clone();

    let handle = tokio::spawn(async move {
        loop {
            let Ok((stream, _peer)) = listener.accept().await else {
                break;
            };
            let _ = stream.set_nodelay(true);
            stats_srv.tcp_accepts.fetch_add(1, Ordering::AcqRel);
            let plan = plan.clone();
            let stats = stats_srv.clone();
            tokio::spawn(async move {
                serve_throttled_connection(stream, total_size, plan, stats).await;
            });
        }
    });

    (format!("http://{addr}/movie.mkv"), stats, handle)
}

async fn serve_throttled_connection(
    stream: tokio::net::TcpStream,
    total_size: u64,
    plan: SyntheticFaultPlan,
    stats: Arc<SyntheticStats>,
) {
    struct ActiveGuard(Arc<SyntheticStats>);
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            self.0.active_conns.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let cur = stats.active_conns.fetch_add(1, Ordering::AcqRel) + 1;
    stats.peak_concurrent_conns.fetch_max(cur, Ordering::AcqRel);
    let _active_guard = ActiveGuard(stats.clone());

    let (read_half, mut writer) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    // Keep burst >= 50 ms of rate so Windows's 15.6 ms sleep granularity never
    // starves the synthetic token bucket below its configured Mbps ceiling.
    let mut bucket = plan
        .per_socket_bytes_per_sec
        .map(|rate| TokenBucket::new(rate, (rate / 20).max(32 * 1024)));

    loop {
        let mut req_line = String::new();
        match reader.read_line(&mut req_line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let mut range_hdr: Option<String> = None;
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':')
                && k.trim().eq_ignore_ascii_case("range")
            {
                range_hdr = Some(v.trim().to_string());
            }
        }

        struct Request<'a>(&'a SyntheticStats);
        impl Drop for Request<'_> {
            fn drop(&mut self) {
                self.0.active_requests.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _request = Request(&stats);
        let active = stats.active_requests.fetch_add(1, Ordering::AcqRel) + 1;
        stats.peak_requests.fetch_max(active, Ordering::AcqRel);
        let ord = stats.requests.fetch_add(1, Ordering::AcqRel) + 1;

        if !plan.ttfb_delay.is_zero() {
            tokio::time::sleep(plan.ttfb_delay).await;
        }

        if plan.always_403 {
            let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = writer.write_all(resp.as_bytes()).await;
            return;
        }

        if plan.redirect_after.is_some_and(|n| ord >= n) {
            let resp = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/evil.mkv\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = writer.write_all(resp.as_bytes()).await;
            return;
        }

        if plan.rate_limit_ordinals.contains(&ord) {
            stats.status_429.fetch_add(1, Ordering::Relaxed);
            let retry = plan.retry_after_secs.unwrap_or(1);
            let resp = format!(
                "HTTP/1.1 429 Too Many Requests\r\nRetry-After: {retry}\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n"
            );
            if writer.write_all(resp.as_bytes()).await.is_err() {
                return;
            }
            continue;
        }

        if let Some((stall_ord, stall_dur)) = plan.stall_ordinal
            && ord == stall_ord
        {
            tokio::time::sleep(stall_dur).await;
        }

        // Parse the three single-range forms, including suffix probes.
        let (start, end, ranged) = if let Some(raw) = range_hdr.as_deref()
            && let Some(spec) = raw.strip_prefix("bytes=")
            && let Some((a, b)) = spec.split_once('-')
        {
            if a.is_empty() {
                (
                    total_size.saturating_sub(b.parse().unwrap()),
                    total_size - 1,
                    true,
                )
            } else {
                let end = b
                    .parse::<u64>()
                    .unwrap_or(total_size - 1)
                    .min(total_size - 1);
                (a.parse().unwrap(), end, true)
            }
        } else {
            (0, total_size - 1, false)
        };

        if plan.force_200 {
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total_size}\r\nConnection: close\r\n\r\n"
            );
            let _ = writer.write_all(hdr.as_bytes()).await;
            // Write a small prefix and keep open until client drops.
            let _ = writer.write_all(&vec![0u8; 4096]).await;
            return;
        }

        let etag = if plan.rotate_etag_after.is_some_and(|n| ord >= n) {
            "\"etag-v2\""
        } else {
            "\"etag-v1\""
        };
        let reported_total = if plan.corrupt_total_after.is_some_and(|n| ord >= n) {
            total_size + 4096
        } else {
            total_size
        };

        let len = end.saturating_sub(start) + 1;
        let truncate_to = if plan.truncate_ordinal == Some(ord) {
            Some((len / 2).max(1))
        } else {
            None
        };

        let header_block = if ranged {
            format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: video/x-matroska\r\nAccept-Ranges: bytes\r\nETag: {etag}\r\nContent-Range: bytes {start}-{end}/{reported_total}\r\nContent-Length: {len}\r\nConnection: keep-alive\r\n\r\n"
            )
        } else {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: video/x-matroska\r\nAccept-Ranges: bytes\r\nETag: {etag}\r\nContent-Length: {len}\r\nConnection: keep-alive\r\n\r\n"
            )
        };
        if writer.write_all(header_block.as_bytes()).await.is_err() {
            return;
        }

        let to_send = truncate_to.unwrap_or(len);
        let mut sent = 0u64;
        let mut mid_delayed = false;
        let mut buf = vec![0u8; 16 * 1024];
        while sent < to_send {
            let chunk_len = ((to_send - sent) as usize).min(buf.len());
            fill_synth(&mut buf[..chunk_len], start + sent);
            if let Some(ref mut tb) = bucket {
                tb.consume(chunk_len).await;
            }
            if writer.write_all(&buf[..chunk_len]).await.is_err() {
                return;
            }
            sent += chunk_len as u64;
            stats
                .bytes_sent
                .fetch_add(chunk_len as u64, Ordering::Relaxed);

            if ord == 1
                && sent == chunk_len as u64
                && let Some(gate) = &plan.first_write_gate
            {
                gate.notified().await;
            }

            if !mid_delayed
                && let Some((after_bytes, delay)) = plan.mid_delay_after
                && sent >= after_bytes as u64
            {
                mid_delayed = true;
                tokio::time::sleep(delay).await;
            }
        }
        if writer.flush().await.is_err() {
            return;
        }
        if truncate_to.is_some() {
            // Abruptly close TCP socket to simulate truncated upstream body.
            return;
        }
    }
}

/// Proves the headline Issue #74 result over real TCP sockets:
/// - Upstream caps EACH TCP socket at 40 Mbps (`5_000_000 B/s`).
/// - Consumer pulls an 85 Mbps (`10_625_000 B/s`) VBR burst (20 MiB).
/// - Single-socket (`max_workers = 1`) sustains ~40 Mbps and STALLS repeatedly.
/// - Parallel 4-socket read-ahead (`max_workers = 4`) opens 4 distinct HTTP/1.1 TCP sockets,
///   sustains >120 Mbps (>3× single socket!), clears the 85 Mbps VBR burst with ZERO stalls,
///   delivers exact byte-for-byte data, stays strictly under RAM caps, and drops to 0 bytes!
///
/// The strict throughput floors run under `VELVET_PERF_GATES` (`./scripts/verify.sh --perf`);
/// every other run still proves zero stalls and at least 2x scaling.
#[tokio::test]
async fn benchmark_parallel_4x_beats_40mbps_single_socket_zero_stalls_on_85mbps_vbr_burst() {
    let total_size: u64 = 128 * 1024 * 1024; // 128 MiB virtual remux
    let per_socket_bps: u64 = 5_000_000; // 40 Mbps per TCP connection
    let burst_bytes: u64 = 12 * 1024 * 1024; // 12 MiB VBR burst (~1.18s at 85 Mbps, ~2.5s on 1 socket)
    let demand_rate_bytes_per_sec: f64 = 10_625_000.0; // 85 Mbps VBR burst

    let plan = SyntheticFaultPlan {
        per_socket_bytes_per_sec: Some(per_socket_bps),
        ..Default::default()
    };

    // 1. Single-socket control (1 worker)
    let (url_1, stats_1, srv_1) = start_throttled_http_server(total_size, plan.clone()).await;
    let upstream_1 = Arc::new(Upstream::new().unwrap());
    let cfg_1 = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 1,
        chunk_kib: 512,
        max_stream_mib: 16,
        max_total_mib: 32,
        ..Default::default()
    };
    let svc_1 = Arc::new(ReadAheadService::new(cfg_1, upstream_1));
    let spec_1 = Arc::new(UpstreamSpec::new(
        url_1,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane_1 = svc_1.create_lane(spec_1, None);
    let mut stream_1 = svc_1
        .start_stream(lane_1, 0, burst_bytes - 1, total_size, false)
        .unwrap();

    // Let 1 MiB pre-fill briefly, then pull at 85 Mbps and count stalls.
    let t0_1 = Instant::now();
    let mut got_1 = 0u64;
    let mut stalls_1 = 0u32;
    while got_1 < burst_bytes {
        let Some(res) = stream_1.next_chunk().await else {
            break;
        };
        let chunk = res.unwrap();
        verify_synth(&chunk, got_1);
        got_1 += chunk.len() as u64;
        let expected_elapsed = got_1 as f64 / demand_rate_bytes_per_sec;
        if t0_1.elapsed().as_secs_f64() > expected_elapsed + 0.15 {
            stalls_1 += 1;
        }
    }
    let elapsed_1 = t0_1.elapsed();
    let mbps_1 = (got_1 as f64 * 8.0) / (elapsed_1.as_secs_f64() * 1_000_000.0);
    drop(stream_1);
    assert_eq!(got_1, burst_bytes);
    assert_eq!(
        svc_1.global_budget().used_bytes(),
        0,
        "single-socket RAM must drop to 0"
    );
    assert!(
        stats_1.tcp_accepts.load(Ordering::Acquire) <= 2,
        "1-worker keep-alive should open at most 1 unpinned + 1 pinned socket across 24 chunks"
    );
    assert!(
        stalls_1 >= 1,
        "single 40 Mbps socket must stall on 85 Mbps burst (mbps={mbps_1:.1})"
    );
    assert!(
        mbps_1 < 55.0,
        "single socket must stay near 40 Mbps cap, got {mbps_1:.1} Mbps"
    );
    srv_1.abort();

    // 2. Parallel 4-socket candidate (4 workers)
    let (url_4, stats_4, srv_4) = start_throttled_http_server(total_size, plan).await;
    let upstream_4 = Arc::new(Upstream::new().unwrap());
    let cfg_4 = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 4,
        chunk_kib: 512,
        max_stream_mib: 16,
        max_total_mib: 32,
        ..Default::default()
    };
    let svc_4 = Arc::new(ReadAheadService::new(cfg_4, upstream_4));
    let spec_4 = Arc::new(UpstreamSpec::new(
        url_4,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane_4 = svc_4.create_lane(spec_4, None);
    let mut stream_4 = svc_4
        .start_stream(lane_4, 0, burst_bytes - 1, total_size, false)
        .unwrap();

    // Measure greedy sustained delivery throughput across 12 MiB!
    let t0_4 = Instant::now();
    let mut got_4 = 0u64;
    let mut stalls_4 = 0u32;
    let mut burst_clock: Option<Instant> = None;
    let mut burst_start_offset = 0u64;
    while got_4 < burst_bytes {
        let Some(res) = stream_4.next_chunk().await else {
            break;
        };
        let chunk = res.unwrap();
        verify_synth(&chunk, got_4);
        got_4 += chunk.len() as u64;
        // Start VBR burst demand check once first 512 KiB ignition chunk has landed.
        if burst_clock.is_none() && got_4 >= 512 * 1024 {
            burst_clock = Some(Instant::now());
            burst_start_offset = got_4;
        }
        if let Some(bc) = burst_clock {
            let since_burst = got_4 - burst_start_offset;
            let expected_elapsed = since_burst as f64 / demand_rate_bytes_per_sec;
            if bc.elapsed().as_secs_f64() > expected_elapsed + 0.15 {
                stalls_4 += 1;
            }
        }
    }
    let elapsed_4 = t0_4.elapsed();
    let mbps_4 = (got_4 as f64 * 8.0) / (elapsed_4.as_secs_f64() * 1_000_000.0);
    let peak_ram_4 = svc_4.global_budget().peak_bytes();
    let accepts_4 = stats_4.tcp_accepts.load(Ordering::Acquire);
    let peak_conns_4 = stats_4.peak_concurrent_conns.load(Ordering::Acquire);
    let snap_4 = svc_4.telemetry_snapshot();
    drop(stream_4);

    let report = serde_json::json!({
        "scenario": "vbr85_40mbps_per_socket",
        "single_socket": {
            "mbps": (mbps_1 * 10.0).round() / 10.0,
            "stalls": stalls_1,
            "tcp_accepts": stats_1.tcp_accepts.load(Ordering::Acquire),
            "peak_concurrent_conns": stats_1.peak_concurrent_conns.load(Ordering::Acquire),
        },
        "parallel_4x": {
            "mbps": (mbps_4 * 10.0).round() / 10.0,
            "stalls": stalls_4,
            "tcp_accepts": accepts_4,
            "peak_concurrent_conns": peak_conns_4,
            "peak_reserved_bytes": peak_ram_4,
            "retained_after_drop": svc_4.global_budget().used_bytes(),
            "peak_workers": snap_4.peak_workers,
            "cache_hit_ratio": snap_4.cache_hit_ratio,
        }
    });
    eprintln!("[readahead-bench] {report}");

    assert_eq!(got_4, burst_bytes);
    assert_eq!(
        stalls_4, 0,
        "4x parallel read-ahead must sustain 85 Mbps VBR burst with 0 stalls"
    );
    assert!(
        peak_conns_4 >= 3,
        "HTTP/1.1 pool must open distinct concurrent TCP sockets for parallel workers; peak={peak_conns_4}, accepts={accepts_4}"
    );
    // The single socket is pinned near 40 Mbps, so 2.5x is a 100 Mbps floor in disguise: gate both.
    let perf_gates = std::env::var_os("VELVET_PERF_GATES").is_some();
    if perf_gates {
        assert!(
            mbps_4 >= 100.0,
            "4x 40 Mbps parallel read-ahead must clear >=100 Mbps sustained; got {mbps_4:.1} Mbps (1x={mbps_1:.1} Mbps)"
        );
    }
    let min_scaling = if perf_gates { 2.5 } else { 2.0 };
    assert!(
        mbps_4 >= mbps_1 * min_scaling,
        "4x parallel must beat single-socket by >={min_scaling}x (4x={mbps_4:.1}, 1x={mbps_1:.1})"
    );
    assert!(
        peak_ram_4 <= 16 * 1024 * 1024,
        "peak RAM {peak_ram_4} exceeded 16 MiB stream budget"
    );
    assert_eq!(
        svc_4.global_budget().used_bytes(),
        0,
        "all reserved RAM must be released immediately on drop"
    );
    assert_eq!(svc_4.metrics().active_streams.load(Ordering::Acquire), 0);
    srv_4.abort();
}

#[tokio::test]
async fn cut_through_play_start_has_zero_regression_and_hands_off_to_readahead() {
    let total_size: u64 = 10 * 1024 * 1024; // 10 MiB (> 4.5 MiB ignition span)
    let plan = SyntheticFaultPlan {
        // Send first 64 KiB immediately, then pause 350ms before rest of span.
        mid_delay_after: Some((64 * 1024, Duration::from_millis(350))),
        ..Default::default()
    };
    let (url, _stats, srv) = start_throttled_http_server(total_size, plan).await;

    let ra_cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 4,
        chunk_kib: 512,
        max_stream_mib: 16,
        max_total_mib: 32,
        ..Default::default()
    };
    let svc = Arc::new(LanIgnitionService::with_enabled_and_readahead(true, ra_cfg).unwrap());
    let path = svc
        .register_with_options(
            url,
            Vec::new(),
            Some("Blade.Runner.2049.mkv"),
            Some(total_size),
            true,
            IgnitionOptions {
                hint: IgnitionHint::default(),
                provider: Some("torbox".into()),
                avg_bitrate_bps: Some(60_000_000),
            },
        )
        .unwrap();
    let token = path.split('/').nth(5).unwrap().to_string();

    let state = test_brain_state_with_ignition(svc.clone()).await;
    let mut headers = HeaderMap::new();
    headers.insert(header::RANGE, HeaderValue::from_static("bytes=0-"));

    let t0 = Instant::now();
    let resp = crate::lan_ignition::serve_lan_stream(
        axum::extract::State(state),
        Some(axum::extract::Extension(axum::extract::ConnectInfo(
            "192.168.1.55:50000".parse::<SocketAddr>().unwrap(),
        ))),
        axum::extract::Path((token.clone(), "Blade.Runner.2049.mkv".into())),
        axum::http::Method::GET,
        headers,
    )
    .await;
    let headers_ttfb = t0.elapsed();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert!(
        headers_ttfb < Duration::from_millis(250),
        "cut-through HTTP 206 headers must arrive before the 350ms mid-span pause; took {headers_ttfb:?}"
    );

    let body = axum::body::to_bytes(resp.into_body(), (total_size + 1024) as usize)
        .await
        .unwrap();
    assert_eq!(body.len() as u64, total_size);
    verify_synth(&body, 0);

    let snap = svc.telemetry_snapshot();
    assert!(
        snap.sessions_armed >= 1,
        "read-ahead must arm seamlessly after primary ignition span"
    );
    assert!(
        snap.delivered_bytes >= total_size - 4_608 * 1024,
        "bytes past 4.5 MiB ignition span must be delivered through read-ahead ring: got {}",
        snap.delivered_bytes
    );
    assert_eq!(
        svc.readahead().global_budget().used_bytes(),
        0,
        "memory must drop to 0 after response finishes"
    );
    let _ = token;
    srv.abort();
}

#[tokio::test]
async fn eof_cues_probe_bypasses_without_thrashing_active_ring() {
    let total = 100 * 1024 * 1024u64;
    // Small bounded probe (<= 512 KiB) -> BypassProbe
    assert_eq!(
        classify_request(0, Some(512 * 1024 - 1), Some(total), true, false),
        RequestClass::BypassProbe
    );
    // Suffix range -> BypassProbe
    assert_eq!(
        classify_request(
            total - 1024 * 1024,
            Some(total - 1),
            Some(total),
            true,
            true
        ),
        RequestClass::BypassProbe
    );
    // Open-ended near-EOF tail probe while main body active -> BypassProbe
    assert_eq!(
        classify_request(total - 1024 * 1024, None, Some(total), true, false),
        RequestClass::BypassProbe
    );
    // Same near-EOF open when NO main body is active -> MainPlayback (true seek to credits!)
    assert_eq!(
        classify_request(total - 1024 * 1024, None, Some(total), false, false),
        RequestClass::MainPlayback
    );
    // Mid-movie open-ended seek -> MainPlayback
    assert_eq!(
        classify_request(40 * 1024 * 1024, None, Some(total), true, false),
        RequestClass::MainPlayback
    );

    // End-to-end verification: an active main generation stays alive across a near-EOF probe.
    let total_size: u64 = 16 * 1024 * 1024;
    let (url, _stats, srv) =
        start_throttled_http_server(total_size, SyntheticFaultPlan::default()).await;
    let ra_cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 2,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        ..Default::default()
    };
    let svc = Arc::new(LanIgnitionService::with_enabled_and_readahead(true, ra_cfg).unwrap());
    let path = svc
        .register_with_options(
            url,
            Vec::new(),
            Some("ProbeTest.mkv"),
            Some(total_size),
            true,
            IgnitionOptions {
                hint: IgnitionHint::default(),
                provider: Some("torbox".into()),
                avg_bitrate_bps: None,
            },
        )
        .unwrap();
    let token = path.split('/').nth(5).unwrap().to_string();
    let state = test_brain_state_with_ignition(svc.clone()).await;
    // Wait briefly for primary prefetch to confirm total_size via an actual upstream 206.
    tokio::time::sleep(Duration::from_millis(80)).await;
    let lan_peer = Some(axum::extract::Extension(axum::extract::ConnectInfo(
        "192.168.1.55:50000".parse::<SocketAddr>().unwrap(),
    )));

    // Anchor main read-ahead at 6 MiB (outside primary 4.5 MiB span) and keep body open!
    let mut main_headers = HeaderMap::new();
    main_headers.insert(
        header::RANGE,
        HeaderValue::from_str(&format!("bytes={}-", 6 * 1024 * 1024)).unwrap(),
    );
    let main_resp = crate::lan_ignition::serve_lan_stream(
        axum::extract::State(state.clone()),
        lan_peer,
        axum::extract::Path((token.clone(), "ProbeTest.mkv".into())),
        axum::http::Method::GET,
        main_headers,
    )
    .await;
    assert_eq!(main_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        svc.readahead()
            .metrics()
            .active_streams
            .load(Ordering::Acquire),
        1
    );

    for (len, bounded) in [(1536 * 1024, true), (2 * 1024 * 1024, false)] {
        let cues_start = total_size - len;
        let range = if bounded {
            format!("bytes={cues_start}-{}", total_size - 1)
        } else {
            format!("bytes={cues_start}-")
        };
        let mut cues_headers = HeaderMap::new();
        cues_headers.insert(header::RANGE, HeaderValue::from_str(&range).unwrap());
        let cues_resp = crate::lan_ignition::serve_lan_stream(
            axum::extract::State(state.clone()),
            lan_peer,
            axum::extract::Path((token.clone(), "ProbeTest.mkv".into())),
            axum::http::Method::GET,
            cues_headers,
        )
        .await;
        assert_eq!(cues_resp.status(), StatusCode::PARTIAL_CONTENT);
        let cues_body = axum::body::to_bytes(cues_resp.into_body(), len as usize)
            .await
            .unwrap();
        assert_eq!(cues_body.len() as u64, len);
        verify_synth(&cues_body, cues_start);
    }

    // Main generation was NOT cancelled or re-anchored!
    assert_eq!(
        svc.readahead().metrics().reanchors.load(Ordering::Relaxed),
        0
    );
    assert!(
        svc.readahead()
            .metrics()
            .probe_bypasses
            .load(Ordering::Relaxed)
            >= 2,
        "both near-EOF probes must bypass the active ring"
    );

    // Main stream still finishes cleanly with exact bytes.
    let main_body = axum::body::to_bytes(main_resp.into_body(), total_size as usize)
        .await
        .unwrap();
    assert_eq!(main_body.len() as u64, total_size - 6 * 1024 * 1024);
    verify_synth(&main_body, 6 * 1024 * 1024);
    assert_eq!(svc.readahead().global_budget().used_bytes(), 0);
    srv.abort();
}

#[tokio::test]
async fn true_seek_cancels_stale_generation_and_reanchors_immediately() {
    let total_size: u64 = 64 * 1024 * 1024;
    let (url, _stats, srv) =
        start_throttled_http_server(total_size, SyntheticFaultPlan::default()).await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 3,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        max_streams: 2,
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane = svc.create_lane(spec, None);

    let mut s1 = svc
        .start_stream(lane.clone(), 0, 8 * 1024 * 1024 - 1, total_size, false)
        .unwrap();
    let gen1 = s1.generation().clone();
    let first = s1.next_chunk().await.unwrap().unwrap();
    verify_synth(&first, 0);
    assert!(!gen1.is_stopped());

    // Seek to 32 MiB while s1 is still open -> old generation must cancel synchronously!
    let seek_off = 32 * 1024 * 1024u64;
    let seek_len = 2 * 1024 * 1024u64;
    let mut s2 = svc
        .start_stream(
            lane.clone(),
            seek_off,
            seek_off + seek_len - 1,
            total_size,
            true,
        )
        .unwrap();
    assert!(
        gen1.is_stopped(),
        "true seek must synchronously cancel superseded generation"
    );
    assert_eq!(svc.metrics().reanchors.load(Ordering::Relaxed), 1);

    let mut got = 0u64;
    while let Some(res) = s2.next_chunk().await {
        let c = res.unwrap();
        verify_synth(&c, seek_off + got);
        got += c.len() as u64;
    }
    assert_eq!(got, seek_len);
    drop(s1);
    drop(s2);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

#[tokio::test]
async fn etag_mismatch_and_total_mismatch_handled_safely() {
    // 1. Unit checks on EntityBaseline::verify_partial
    let mut baseline = EntityBaseline::default();
    let mut h1 = HeaderMap::new();
    h1.insert(header::ETAG, HeaderValue::from_static("\"abc\""));
    h1.insert(
        header::CONTENT_RANGE,
        HeaderValue::from_static("bytes 0-99/1000"),
    );
    baseline.record_from_headers(1000, &h1);

    // Matching 206 passes.
    assert!(baseline.verify_partial(&h1, 0, 99, None).is_ok());

    // Wrong start/end -> InvalidContentRange
    let mut h_off = HeaderMap::new();
    h_off.insert(
        header::CONTENT_RANGE,
        HeaderValue::from_static("bytes 1-99/1000"),
    );
    assert_eq!(
        baseline.verify_partial(&h_off, 0, 99, None),
        Err(UpstreamFault::InvalidContentRange)
    );

    // Different total -> TotalMismatch (hard integrity fault!)
    let mut h_tot = HeaderMap::new();
    h_tot.insert(
        header::CONTENT_RANGE,
        HeaderValue::from_static("bytes 0-99/2000"),
    );
    assert_eq!(
        baseline.verify_partial(&h_tot, 0, 99, None),
        Err(UpstreamFault::TotalMismatch)
    );

    // Different strong ETag with same total -> ValidatorMismatch (soft fallback!)
    let mut h_etag = HeaderMap::new();
    h_etag.insert(header::ETAG, HeaderValue::from_static("\"xyz\""));
    h_etag.insert(
        header::CONTENT_RANGE,
        HeaderValue::from_static("bytes 0-99/1000"),
    );
    assert_eq!(
        baseline.verify_partial(&h_etag, 0, 99, None),
        Err(UpstreamFault::ValidatorMismatch)
    );

    // Weak ETag is ignored (not treated as strong validator).
    let mut h_weak = HeaderMap::new();
    h_weak.insert(header::ETAG, HeaderValue::from_static("W/\"weak\""));
    h_weak.insert(
        header::CONTENT_RANGE,
        HeaderValue::from_static("bytes 0-99/1000"),
    );
    assert!(baseline.verify_partial(&h_weak, 0, 99, None).is_ok());

    // 2. Live server ETag flip trips FallbackReason::ValidatorMismatch
    let total_size: u64 = 4 * 1024 * 1024;
    let (url, _stats, srv) = start_throttled_http_server(
        total_size,
        SyntheticFaultPlan {
            rotate_etag_after: Some(2),
            ..Default::default()
        },
    )
    .await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 2,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane = svc.create_lane(spec, None);
    let mut stream = svc
        .start_stream(lane.clone(), 0, total_size - 1, total_size, false)
        .unwrap();

    let mut saw_err = false;
    while let Some(res) = stream.next_chunk().await {
        if res.is_err() {
            saw_err = true;
            break;
        }
    }
    assert!(saw_err, "ETag flip must abort stitched stream cleanly");
    assert_eq!(
        lane.fallback_reason(),
        Some(FallbackReason::ValidatorMismatch)
    );
    drop(stream);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

#[tokio::test]
async fn http_200_on_range_marks_range_unsupported_without_draining() {
    let total_size: u64 = 100 * 1024 * 1024;
    let (url, stats, srv) = start_throttled_http_server(
        total_size,
        SyntheticFaultPlan {
            force_200: true,
            ..Default::default()
        },
    )
    .await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 2,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane = svc.create_lane(spec, None);
    let mut stream = svc
        .start_stream(
            lane.clone(),
            1024 * 1024,
            2 * 1024 * 1024 - 1,
            total_size,
            false,
        )
        .unwrap();

    let res = stream.next_chunk().await.unwrap();
    assert!(res.is_err());
    assert_eq!(
        lane.fallback_reason(),
        Some(FallbackReason::RangeUnsupported)
    );
    assert_eq!(
        stats.bytes_sent.load(Ordering::Relaxed),
        0,
        "must not drain 200 OK body"
    );
    drop(stream);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

#[tokio::test]
async fn rate_limit_429_respects_retry_after_clamps_to_one_worker_and_circuits_on_second() {
    let total_size: u64 = 2 * 1024 * 1024;
    // 1st 429 on request 2 -> clamps to 1 worker, honors Retry-After: 1s, and completes cleanly!
    let (url, stats, srv) = start_throttled_http_server(
        total_size,
        SyntheticFaultPlan {
            rate_limit_ordinals: vec![2],
            ..Default::default()
        },
    )
    .await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 3,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane = svc.create_lane(spec, None);
    let mut stream = svc
        .start_stream(lane.clone(), 0, total_size - 1, total_size, false)
        .unwrap();

    let t0 = Instant::now();
    let mut got = 0u64;
    while let Some(res) = stream.next_chunk().await {
        let c = res.unwrap();
        verify_synth(&c, got);
        got += c.len() as u64;
    }
    assert_eq!(got, total_size);
    assert!(
        t0.elapsed() >= Duration::from_millis(900),
        "must honor Retry-After: 1s"
    );
    assert!(
        lane.is_clamped_to_one(),
        "429 must clamp session to 1 worker"
    );
    assert_eq!(stats.status_429.load(Ordering::Relaxed), 1);
    assert_eq!(svc.metrics().rate_limits_429.load(Ordering::Relaxed), 1);
    assert_eq!(
        lane.fallback_reason(),
        None,
        "single 429 should degrade cleanly without aborting"
    );

    // 2nd distinct 429 event (past 1s burst merge window) opens session circuit breaker!
    assert!(lane.record_session_429(Instant::now() + Duration::from_secs(2)));
    assert_eq!(
        lane.fallback_reason(),
        Some(FallbackReason::RateLimitCircuitOpen)
    );
    drop(stream);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

#[tokio::test]
async fn expired_link_403_has_zero_retry_storm_and_marks_upstream_gone() {
    let total_size: u64 = 4 * 1024 * 1024;
    let (url, stats, srv) = start_throttled_http_server(
        total_size,
        SyntheticFaultPlan {
            always_403: true,
            ..Default::default()
        },
    )
    .await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 4,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane = svc.create_lane(spec, None);
    let mut stream = svc
        .start_stream(lane.clone(), 0, total_size - 1, total_size, false)
        .unwrap();

    let res = stream.next_chunk().await.unwrap();
    assert!(res.is_err());
    assert_eq!(lane.fallback_reason(), Some(FallbackReason::UpstreamGone));
    assert!(
        stats.requests.load(Ordering::Acquire) <= 2,
        "403 must not retry storm; hits={}",
        stats.requests.load(Ordering::Acquire)
    );
    drop(stream);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

#[tokio::test]
async fn stalled_frontier_worker_recovers_via_bounded_hedge() {
    let total_size: u64 = 2 * 1024 * 1024;
    let (url, _stats, srv) = start_throttled_http_server(
        total_size,
        SyntheticFaultPlan {
            // Request 1 (frontier slot 0) stalls for 3 seconds!
            stall_ordinal: Some((1, Duration::from_secs(3))),
            ..Default::default()
        },
    )
    .await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 2,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        hedge_delay_ms: 150,
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane = svc.create_lane(spec, None);
    let mut stream = svc
        .start_stream(lane, 0, total_size - 1, total_size, false)
        .unwrap();

    let t0 = Instant::now();
    let mut got = 0u64;
    while let Some(res) = stream.next_chunk().await {
        let c = res.unwrap();
        verify_synth(&c, got);
        got += c.len() as u64;
    }
    let elapsed = t0.elapsed();
    assert_eq!(got, total_size);
    assert!(
        elapsed < Duration::from_millis(1800),
        "hedge must recover well before the 3s stall; took {elapsed:?}"
    );
    assert!(svc.metrics().hedges.load(Ordering::Relaxed) >= 1);
    drop(stream);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

#[tokio::test]
async fn truncated_body_preserves_verified_prefix_and_retries_remainder() {
    let total_size: u64 = 1024 * 1024;
    let (url, stats, srv) = start_throttled_http_server(
        total_size,
        SyntheticFaultPlan {
            truncate_ordinal: Some(1),
            ..Default::default()
        },
    )
    .await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 1,
        chunk_kib: 512,
        max_stream_mib: 8,
        max_total_mib: 16,
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane = svc.create_lane(spec, None);
    let mut stream = svc
        .start_stream(lane, 0, total_size - 1, total_size, false)
        .unwrap();

    let mut got = 0u64;
    while let Some(res) = stream.next_chunk().await {
        let c = res.unwrap();
        verify_synth(&c, got);
        got += c.len() as u64;
    }
    assert_eq!(got, total_size);
    assert!(svc.metrics().retries.load(Ordering::Relaxed) >= 1);
    assert!(stats.requests.load(Ordering::Acquire) >= 3);
    drop(stream);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

#[tokio::test]
async fn global_memory_cap_and_max_streams_enforced_and_released_immediately_on_drop() {
    let total_size: u64 = 64 * 1024 * 1024;
    let (url, _stats, srv) =
        start_throttled_http_server(total_size, SyntheticFaultPlan::default()).await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 2,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        max_streams: 2,
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));

    let mk_lane = || {
        let spec = Arc::new(UpstreamSpec::new(
            url.clone(),
            Vec::new(),
            true,
            Some("torbox".into()),
        ));
        svc.create_lane(spec, None)
    };

    let mut s1 = svc
        .start_stream(mk_lane(), 0, total_size - 1, total_size, false)
        .unwrap();
    let mut s2 = svc
        .start_stream(mk_lane(), 0, total_size - 1, total_size, false)
        .unwrap();

    // 3rd concurrent stream is rejected non-blocking (falls back to passthrough).
    let s3 = svc.start_stream(mk_lane(), 0, total_size - 1, total_size, false);
    assert!(matches!(s3, Err(FallbackReason::MaxStreamsReached)));

    // Pull one chunk from each to let workers populate the rings up to their cap.
    let _ = s1.next_chunk().await.unwrap().unwrap();
    let _ = s2.next_chunk().await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;

    let used = svc.global_budget().used_bytes();
    assert!(
        used <= 16 * 1024 * 1024,
        "global reserved bytes {used} must never exceed 16 MiB cap"
    );
    assert!(
        svc.global_budget().peak_bytes() <= 16 * 1024 * 1024,
        "global peak bytes must never exceed 16 MiB cap"
    );

    // Dropping both bodies must release 100% of ring RAM synchronously!
    drop(s1);
    drop(s2);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    assert_eq!(svc.metrics().active_streams.load(Ordering::Acquire), 0);
    srv.abort();
}

#[tokio::test]
async fn direct_lan_peer_enforced_on_lan_stream_route_and_wan_gets_404() {
    for mode in [ReadAheadMode::Off, ReadAheadMode::Buffer] {
        check_direct_lan_gate(mode).await;
    }
}

async fn check_direct_lan_gate(mode: ReadAheadMode) {
    let total_size: u64 = 2 * 1024 * 1024;
    let (url, _stats, srv) =
        start_throttled_http_server(total_size, SyntheticFaultPlan::default()).await;
    let svc = Arc::new(
        LanIgnitionService::with_enabled_and_readahead(
            true,
            ReadAheadConfig {
                mode,
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let path = svc
        .register(url, Vec::new(), Some("LanOnly.mkv"), Some(total_size), true)
        .unwrap();

    let token = path.split('/').nth(5).unwrap().to_string();
    // Production BrainState (allows_private == false!).
    let state = test_brain_state_with_ignition_strict(svc.clone()).await;

    let mut range_hdrs = HeaderMap::new();
    range_hdrs.insert(header::RANGE, HeaderValue::from_static("bytes=0-1023"));

    // 1. Public WAN peer holding a valid capability token -> 404 Not Found!
    let wan_resp = crate::lan_ignition::serve_lan_stream(
        axum::extract::State(state.clone()),
        Some(axum::extract::Extension(axum::extract::ConnectInfo(
            "203.0.113.42:54321".parse::<SocketAddr>().unwrap(),
        ))),
        axum::extract::Path((token.clone(), "LanOnly.mkv".into())),
        axum::http::Method::GET,
        range_hdrs.clone(),
    )
    .await;
    assert_eq!(wan_resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        wan_resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );

    // 2. Forwarded LAN peer (behind reverse proxy) -> 404 Not Found!
    let mut fwd_hdrs = range_hdrs.clone();
    fwd_hdrs.insert("x-forwarded-for", HeaderValue::from_static("192.168.1.50"));
    let fwd_resp = crate::lan_ignition::serve_lan_stream(
        axum::extract::State(state.clone()),
        Some(axum::extract::Extension(axum::extract::ConnectInfo(
            "192.168.1.50:54321".parse::<SocketAddr>().unwrap(),
        ))),
        axum::extract::Path((token.clone(), "LanOnly.mkv".into())),
        axum::http::Method::GET,
        fwd_hdrs,
    )
    .await;
    assert_eq!(fwd_resp.status(), StatusCode::NOT_FOUND);

    // 3. Direct RFC1918 LAN peer -> 206 Partial Content!
    let lan_resp = crate::lan_ignition::serve_lan_stream(
        axum::extract::State(state),
        Some(axum::extract::Extension(axum::extract::ConnectInfo(
            "192.168.1.99:54321".parse::<SocketAddr>().unwrap(),
        ))),
        axum::extract::Path((token, "LanOnly.mkv".into())),
        axum::http::Method::GET,
        range_hdrs,
    )
    .await;
    assert_eq!(lan_resp.status(), StatusCode::PARTIAL_CONTENT);
    srv.abort();
}

#[tokio::test]
async fn security_ssrf_redaction_strict_config_and_provider_caps() {
    // 1. SSRF checks via ValidatedUpstream
    for bad in [
        "http://127.0.0.1:7420/secret.mkv",
        "http://10.0.0.5/internal.mkv",
        "http://169.254.169.254/latest/meta-data",
        "https://user:pass@93.184.215.14/movie.mkv",
        "file:///etc/passwd",
    ] {
        assert_eq!(
            ValidatedUpstream::validate(bad, false).await.unwrap_err(),
            UpstreamFault::Refused,
            "{bad} must be refused"
        );
    }

    // 2. Debug redaction never leaks upstream URLs or auth tokens
    let sentinel = "SECRET_DEBRID_TOKEN_98765";
    let spec = UpstreamSpec::new(
        format!("https://cdn.example.test/d/{sentinel}/movie.mkv"),
        vec![("Authorization".into(), format!("Bearer {sentinel}"))],
        false,
        Some("realdebrid".into()),
    );
    let dbg = format!("{spec:?}");
    assert!(
        !dbg.contains(sentinel),
        "UpstreamSpec Debug leaked secret: {dbg}"
    );

    // 3. Strict mode parsing & safe opt-in defaults
    assert_eq!(ReadAheadConfig::default().mode, ReadAheadMode::Off);
    assert_eq!(ReadAheadMode::parse_strict("off"), Some(ReadAheadMode::Off));
    assert_eq!(
        ReadAheadMode::parse_strict(" Buffer "),
        Some(ReadAheadMode::Buffer)
    );
    assert_eq!(
        ReadAheadMode::parse_strict("auto"),
        Some(ReadAheadMode::Auto)
    );
    assert_eq!(ReadAheadMode::parse_strict("on"), Some(ReadAheadMode::On));
    assert_eq!(ReadAheadMode::parse_strict("typo"), None);
    assert_eq!(ReadAheadMode::parse_strict("enabled"), None);

    // 4. Per-provider conservative defaults + config override
    let mut cfg = ReadAheadConfig {
        mode: ReadAheadMode::Auto,
        max_workers: 4,
        ..Default::default()
    };
    assert_eq!(cfg.effective_workers_for_provider(Some("torbox")), 4);
    assert_eq!(cfg.effective_workers_for_provider(Some("realdebrid")), 2);
    assert_eq!(cfg.effective_workers_for_provider(Some("premiumize")), 2);
    assert_eq!(cfg.effective_workers_for_provider(Some("alldebrid")), 2);
    assert_eq!(
        cfg.effective_workers_for_provider(Some("custom_unknown")),
        1
    );
    assert_eq!(cfg.effective_workers_for_provider(None), 1);
    cfg.provider_max_workers.insert("realdebrid".into(), 3);
    assert_eq!(cfg.effective_workers_for_provider(Some("realdebrid")), 3);
    cfg.provider_max_workers.insert("torbox".into(), 99);
    assert_eq!(
        cfg.normalized()
            .effective_workers_for_provider(Some("torbox")),
        4
    );

    // 5. Strict Content-Range & Retry-After parsing
    assert!(
        parse_content_range_strict(Some(&HeaderValue::from_static("bytes 0-99/100"))).is_some()
    );
    assert!(parse_content_range_strict(Some(&HeaderValue::from_static("bytes */100"))).is_none());
    assert!(
        parse_content_range_strict(Some(&HeaderValue::from_static("bytes 0-100/100"))).is_none()
    );
    assert!(
        parse_content_range_strict(Some(&HeaderValue::from_static("bytes 50-10/100"))).is_none()
    );
    assert_eq!(
        parse_retry_after(Some(&HeaderValue::from_static("7"))),
        Some(Duration::from_secs(7))
    );
    assert_eq!(
        parse_retry_after(Some(&HeaderValue::from_static("999"))),
        Some(Duration::from_secs(120))
    );

    // 6. TOML parsing for [playback.readahead] + [debrid.<provider>] readahead_workers
    let dir = std::env::temp_dir().join(format!(
        "velvet-readahead-cfg-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("velvet.toml");
    std::fs::write(
        &cfg_path,
        r#"
[playback.readahead]
mode = "auto"
max_workers = 4
chunk_kib = 1024
max_stream_mib = 64
max_total_mib = 192
max_streams = 2
auto_bitrate_mbps = 30
hedge_delay_ms = 2000

[debrid.realdebrid]
readahead_workers = 2

[debrid.torbox]
readahead_workers = 4
"#,
    )
    .unwrap();
    let loaded = load_brain(&CliOptions {
        config_path: Some(cfg_path),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(loaded.readahead.mode, ReadAheadMode::Auto);
    assert_eq!(loaded.readahead.source, ReadAheadConfigSource::Config);
    assert_eq!(loaded.readahead.auto_bitrate_mbps, 30);
    assert_eq!(
        loaded
            .readahead
            .effective_workers_for_provider(Some("realdebrid")),
        2
    );
    assert_eq!(
        loaded
            .readahead
            .effective_workers_for_provider(Some("torbox")),
        4
    );
    let _ = std::fs::remove_dir_all(dir);

    // 7. Unknown keys in [playback.readahead] are rejected (deny_unknown_fields)
    let bad_dir = std::env::temp_dir().join(format!(
        "velvet-readahead-badcfg-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&bad_dir).unwrap();
    let bad_path = bad_dir.join("velvet.toml");
    std::fs::write(&bad_path, "[playback.readahead]\ntypo_key = true\n").unwrap();
    assert!(
        load_brain(&CliOptions {
            config_path: Some(bad_path),
            ..Default::default()
        })
        .is_err()
    );
    let _ = std::fs::remove_dir_all(bad_dir);
}

#[tokio::test]
async fn pinned_url_refuses_3xx_redirect_and_downgrades_cleanly() {
    let total_size: u64 = 2 * 1024 * 1024;
    let (url, _stats, srv) = start_throttled_http_server(
        total_size,
        SyntheticFaultPlan {
            redirect_after: Some(2),
            ..Default::default()
        },
    )
    .await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 2,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane = svc.create_lane(spec, None);
    let mut stream = svc
        .start_stream(lane.clone(), 0, total_size - 1, total_size, false)
        .unwrap();

    let mut saw_err = false;
    while let Some(res) = stream.next_chunk().await {
        if res.is_err() {
            saw_err = true;
            break;
        }
    }
    assert!(saw_err);
    assert_eq!(
        lane.fallback_reason(),
        Some(FallbackReason::RedirectRefused)
    );
    drop(stream);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

#[tokio::test]
async fn seek_transfers_stream_permit_at_max_streams_one() {
    let total_size: u64 = 16 * 1024 * 1024;
    let (url, _stats, srv) =
        start_throttled_http_server(total_size, SyntheticFaultPlan::default()).await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 2,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        max_streams: 1, // Only 1 stream slot brain-wide!
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane = svc.create_lane(spec, None);

    let mut s1 = svc
        .start_stream(lane.clone(), 0, 4 * 1024 * 1024 - 1, total_size, false)
        .unwrap();
    let _ = s1.next_chunk().await.unwrap().unwrap();
    assert_eq!(svc.metrics().active_streams.load(Ordering::Acquire), 1);

    let buffered = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let buffered = s1.generation().total_buffered_bytes();
            if buffered != 0 {
                break buffered;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("first generation must have bytes to discard");

    // Seek on the SAME lane while s1 is still open MUST reuse its permit (never fail admission!).
    let seek_off = 8 * 1024 * 1024u64;
    let mut s2 = svc
        .start_stream(
            lane.clone(),
            seek_off,
            seek_off + 512 * 1024 - 1,
            total_size,
            true,
        )
        .expect("seek on already-admitted lane must transfer its max_streams permit");
    assert_eq!(svc.metrics().active_streams.load(Ordering::Acquire), 1);

    let discarded = svc.metrics().discarded_bytes.load(Ordering::Relaxed);
    assert!(discarded >= buffered);

    let mut got = 0u64;
    while let Some(res) = s2.next_chunk().await {
        let c = res.unwrap();
        verify_synth(&c, seek_off + got);
        got += c.len() as u64;
    }
    assert_eq!(got, 512 * 1024);

    // Dropping superseded s1 must NOT release s2's permit; dropping both drops active_streams to 0.
    drop(s1);
    assert_eq!(svc.metrics().active_streams.load(Ordering::Acquire), 1);
    assert_eq!(
        svc.metrics().discarded_bytes.load(Ordering::Relaxed),
        discarded
    );
    drop(s2);
    assert_eq!(svc.metrics().active_streams.load(Ordering::Acquire), 0);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

#[test]
fn hedge_publishes_prefix_then_fails_releases_slot_cleanly_without_stranding() {
    use crate::readahead::ring::{MemoryBudget, PushOutcome, Slot, SlotStatus, StreamBudget};

    let global = Arc::new(MemoryBudget::new(8 * 1024 * 1024));
    let stream = Arc::new(StreamBudget::new(
        global.clone(),
        4 * 1024 * 1024,
        1024 * 1024,
    ));
    let slot = Slot::new(0, 0, 1024 * 1024 - 1);
    let t0 = Instant::now();

    assert_eq!(slot.try_claim(1, t0, &stream, true), Some(0));
    let stalled_at = t0 + Duration::from_secs(3);
    let hedge_delay = Duration::from_secs(2);
    assert_eq!(slot.try_claim_hedge(2, stalled_at, hedge_delay), None);
    slot.note_fetch_started(1, t0);
    assert_eq!(slot.try_claim_hedge(2, stalled_at, hedge_delay), Some(0));

    // Hedge attempt 2 publishes a 64 KiB prefix, then exits with a fault!
    let res = slot.push_fragment(2, 0, axum::body::Bytes::from(vec![0xAA; 64 * 1024]), t0);
    assert!(matches!(
        res,
        PushOutcome::Accepted {
            accepted: 65536,
            ..
        }
    ));
    let (released_after_hedge, _, _) = slot.release_for_retry(2, None, false);
    assert!(!released_after_hedge, "primary attempt 1 is still live");
    assert_eq!(slot.status(), SlotStatus::InFlight);

    // Now primary attempt 1 exits too -> slot MUST transition cleanly to Pending at next_publish!
    let (released_after_primary, _, _) = slot.release_for_retry(1, None, false);
    assert!(
        released_after_primary,
        "last attempt exiting must release slot for retry"
    );
    assert_eq!(slot.status(), SlotStatus::Pending);
    assert_eq!(slot.next_publish(), 64 * 1024);

    // Attempt 3 resumes seamlessly from 64 KiB without re-fetching the verified prefix!
    assert_eq!(slot.try_claim(3, t0, &stream, true), Some(64 * 1024));
    let _ = slot.clear_and_release();
    assert_eq!(global.used_bytes(), 0);
}

#[tokio::test(start_paused = true)]
async fn speculative_backoff_does_not_block_later_slots_or_evict_waiting_consumer() {
    use super::clock;
    use super::ring::{Generation, MemoryBudget, Slot, StreamBudget};

    const CHUNK: u64 = 64 * 1024;
    let global = Arc::new(MemoryBudget::new(8 * CHUNK));
    let budget = Arc::new(StreamBudget::new(global, 8 * CHUNK, CHUNK));
    let generation = Generation::new(0, 4 * CHUNK - 1, 4 * CHUNK, CHUNK, budget.clone());
    let start = clock::now();

    let (frontier, true) = generation.pick_next_work(4 * CHUNK, true).unwrap() else {
        panic!("first claim must be the frontier");
    };
    assert_eq!(frontier.try_claim(1, start, &budget, true), Some(0));
    let (speculative, false) = generation.pick_next_work(4 * CHUNK, true).unwrap() else {
        panic!("second claim must be speculative");
    };
    assert_eq!(speculative.try_claim(2, start, &budget, false), Some(CHUNK));
    assert_eq!(
        speculative.retry_transient(2, start, None, false),
        Some(false)
    );
    assert_eq!(
        generation.pick_next_work(4 * CHUNK, true).unwrap().0.index,
        2
    );
    tokio::time::advance(Duration::from_millis(150)).await;
    assert_eq!(
        generation.pick_next_work(4 * CHUNK, true).unwrap().0.index,
        1
    );

    // Frontier gets 5 transient retries before exhausting; speculative stays at 3.
    let f_slot = Slot::new(0, 0, CHUNK - 1);
    let mut now = clock::now();
    for attempt in 1..=5u64 {
        assert_eq!(f_slot.try_claim(attempt, now, &budget, true), Some(0));
        assert_eq!(
            f_slot.retry_transient(attempt, now, Some(Duration::from_millis(10)), true),
            Some(false)
        );
        now += Duration::from_millis(10);
    }
    assert_eq!(f_slot.try_claim(6, now, &budget, true), Some(0));
    assert_eq!(
        f_slot.retry_transient(6, now, Some(Duration::from_millis(10)), true),
        Some(true)
    );
    f_slot.mark_failed(UpstreamFault::Connect);

    generation.note_consumer_poll();
    generation.note_consumer_waiting();
    tokio::time::advance(Duration::from_secs(31)).await;
    assert_eq!(
        generation.consumer_idle_duration(clock::now()),
        Duration::ZERO
    );
    generation.clear_consumer_waiting();
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(
        generation.consumer_idle_duration(clock::now()),
        Duration::from_secs(2)
    );
    generation.cancel_and_drain();
    assert_eq!(budget.used_bytes(), 0);
}

#[tokio::test]
async fn shutdown_wakes_waiting_body_immediately_without_hanging() {
    let total_size: u64 = 4 * 1024 * 1024;
    let (url, _stats, srv) = start_throttled_http_server(
        total_size,
        SyntheticFaultPlan {
            ttfb_delay: Duration::from_secs(10),
            ..Default::default()
        },
    )
    .await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 1,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane = svc.create_lane(spec, None);
    let mut stream = svc
        .start_stream(lane, 0, total_size - 1, total_size, false)
        .unwrap();

    let svc_shut = svc.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        svc_shut.begin_shutdown();
    });

    let res = tokio::time::timeout(Duration::from_secs(2), stream.next_chunk())
        .await
        .expect("shutdown must wake waiting body without hanging");
    assert!(matches!(res, Some(Err(_))));
    drop(stream);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

#[tokio::test]
async fn cross_origin_pin_refuses_custom_headers_and_pin_epoch_coalesces() {
    // Non-standard custom header prevents cross-origin pinning entirely.
    let spec_custom = UpstreamSpec::new(
        "https://a.example.test/file.mkv".into(),
        vec![("X-Custom-Token".into(), "secret".into())],
        true,
        Some("realdebrid".into()),
    );
    let cross_url = ValidatedUpstream::validate("https://b.example.test/cdn/file.mkv", true)
        .await
        .unwrap();
    spec_custom.set_pinned(cross_url.clone());
    assert!(
        spec_custom.pinned().is_none(),
        "must not pin cross-origin with custom headers"
    );

    // Standard Authorization header allows pin with cross_origin=true (stripped on pinned fetch).
    let spec_auth = UpstreamSpec::new(
        "https://a.example.test/file.mkv".into(),
        vec![("Authorization".into(), "Bearer secret".into())],
        true,
        Some("realdebrid".into()),
    );
    spec_auth.set_pinned(cross_url);
    let pinned = spec_auth
        .pinned()
        .expect("auth-only cross-origin pin allowed");
    assert!(pinned.cross_origin);
    let epoch = pinned.epoch;
    assert!(spec_auth.clear_pinned_if_epoch(epoch));
    assert!(
        !spec_auth.clear_pinned_if_epoch(epoch),
        "second clear for same epoch must return false"
    );
}

#[tokio::test]
async fn slow_cold_start_ttfb_does_not_fire_premature_seek_hedge() {
    let total_size: u64 = 1024 * 1024;
    let (url, _stats, srv) = start_throttled_http_server(
        total_size,
        SyntheticFaultPlan {
            // 350 ms cold TTFB (typical Real-Debrid) must NOT fire a premature hedge
            // with default 1200 ms hedge_delay_ms.
            ttfb_delay: Duration::from_millis(350),
            ..Default::default()
        },
    )
    .await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 2,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        ..Default::default()
    };
    assert_eq!(cfg.hedge_delay_ms, 1200);
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("torbox".into()),
    ));
    let lane = svc.create_lane(spec, None);
    let mut stream = svc
        .start_stream(lane, 0, total_size - 1, total_size, true)
        .unwrap();

    let mut got = 0u64;
    while let Some(res) = stream.next_chunk().await {
        let c = res.unwrap();
        verify_synth(&c, got);
        got += c.len() as u64;
    }
    assert_eq!(got, total_size);
    assert_eq!(
        svc.metrics().hedges.load(Ordering::Relaxed),
        0,
        "350 ms cold TTFB must not trigger premature seek hedges"
    );
    drop(stream);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

#[tokio::test(start_paused = true)]
async fn paused_lane_releases_provider_worker_share_for_active_tv() {
    let total_size: u64 = 8 * 1024 * 1024;
    let (url, _stats, srv) =
        start_throttled_http_server(total_size, SyntheticFaultPlan::default()).await;
    let upstream = Arc::new(Upstream::new().unwrap());
    let cfg = ReadAheadConfig {
        mode: ReadAheadMode::On,
        max_workers: 2,
        chunk_kib: 256,
        max_stream_mib: 8,
        max_total_mib: 16,
        max_streams: 2,
        pause_after_secs: 2,
        evict_after_secs: 30,
        ..Default::default()
    };
    let svc = Arc::new(ReadAheadService::new(cfg, upstream));
    let spec_a = Arc::new(UpstreamSpec::new(
        url.clone(),
        Vec::new(),
        true,
        Some("realdebrid".into()),
    ));
    let spec_b = Arc::new(UpstreamSpec::new(
        url,
        Vec::new(),
        true,
        Some("realdebrid".into()),
    ));
    let lane_a = svc.create_lane(spec_a, None);
    let lane_b = svc.create_lane(spec_b, None);
    assert!(Arc::ptr_eq(
        &lane_a.provider_limiter,
        &lane_b.provider_limiter
    ));

    let mut stream_a = svc
        .start_stream(lane_a.clone(), 0, total_size - 1, total_size, false)
        .unwrap();
    let stream_b = svc
        .start_stream(lane_b.clone(), 0, total_size - 1, total_size, false)
        .unwrap();
    assert_eq!(lane_b.provider_limiter.worker_share(), 1);

    // Read one fragment on A so idle tracking starts, then pause A beyond pause_after_secs.
    let _ = stream_a.next_chunk().await.unwrap().unwrap();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::task::yield_now().await;
    for _ in 0..10 {
        tokio::time::advance(Duration::from_millis(60)).await;
        tokio::task::yield_now().await;
        if lane_b.provider_limiter.worker_share() == 2 {
            break;
        }
    }
    assert_eq!(
        lane_b.provider_limiter.worker_share(),
        2,
        "paused TV A must release its Real-Debrid worker share back to playing TV B"
    );

    drop(stream_a);
    drop(stream_b);
    assert_eq!(svc.global_budget().used_bytes(), 0);
    srv.abort();
}

// --- Test harness helpers (isolated temp dirs, never touching live velvet.db!) ---

async fn test_brain_state_with_ignition(
    lan_ignition: Arc<LanIgnitionService>,
) -> Arc<crate::BrainState> {
    build_isolated_state(lan_ignition, true).await
}

async fn test_brain_state_with_ignition_strict(
    lan_ignition: Arc<LanIgnitionService>,
) -> Arc<crate::BrainState> {
    build_isolated_state(lan_ignition, false).await
}

async fn build_isolated_state(
    lan_ignition: Arc<LanIgnitionService>,
    allow_private_prober: bool,
) -> Arc<crate::BrainState> {
    let dir = std::env::temp_dir().join(format!(
        "velvet-readahead-brain-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = BrainConfig {
        data_dir: dir.join("data"),
        plugins_dir: dir.join("plugins"),
        secrets_path: dir.join("secrets.toml"),
        enable_web_remote: false,
        update_check: false,
        debrid: HashMap::new(),
        ..Default::default()
    };
    let mut state = crate::BrainState::new(cfg, velvet_plugins::SecretConfig::default())
        .await
        .unwrap();
    state.lan_ignition = lan_ignition;
    if allow_private_prober {
        state.preflight = Arc::new(crate::preflight::PreflightService::with_prober(
            crate::preflight::Prober::for_local_testing(),
        ));
    }
    Arc::new(state)
}
