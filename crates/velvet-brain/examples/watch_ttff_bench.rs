//! Reproducible end-to-end Mobile Watch Here TTFF benchmark.
//!
//! Stands up a real `velvet-brain` HTTP server, real `ffmpeg`, realistic
//! generated MKV/MP4 fixtures (2s GOP, 8s anime GOP, Event-lane MP4+AC3,
//! Direct-lane faststart MP4+AAC), and a paced synthetic Debrid CDN with
//! configurable WAN TTFB/bandwidth and request/byte telemetry.
//!
//! Run:
//!   cargo run --release -p velvet-brain --example watch_ttff_bench -- --runs 3

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures::stream;
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};
use uuid::Uuid;
use velvet_brain::BrainState;
use velvet_brain::config::BrainConfig;
use velvet_brain::watch::proxy::{self, ByteRange};
use velvet_brain::watch::{SourceRecord, WatchTuning};
use velvet_plugins::SecretConfig;
use velvet_proto::{
    DeviceProfile, MediaKind, NowPlayingState, ParsedRelease, RemoteEvent, StreamCandidate,
};

const FIXTURE_VERSION: &str = "v1";
const CHUNK_SIZE: usize = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BenchArm {
    R2,
    TeamB,
    TeamA,
    Combined,
}

impl BenchArm {
    fn as_str(self) -> &'static str {
        match self {
            Self::R2 => "r2",
            Self::TeamB => "team-b",
            Self::TeamA => "team-a",
            Self::Combined => "combined",
        }
    }

    fn tuning(self) -> WatchTuning {
        match self {
            Self::R2 => WatchTuning::r2_baseline(),
            Self::TeamB => WatchTuning::team_b(),
            Self::TeamA => WatchTuning::team_a(),
            Self::Combined => WatchTuning::default(),
        }
    }

    fn uses_inline_stream(self) -> bool {
        matches!(self, Self::TeamA | Self::Combined)
    }

    fn uses_ios_mms_extra(self) -> bool {
        matches!(self, Self::TeamA | Self::Combined)
    }
}

#[derive(Clone, Copy)]
struct BenchConfig {
    runs: usize,
    wan_ttfb_ms: u64,
    wan_mbps: u64,
    client_rtt_ms: u64,
    parallel_mse_fetch: bool,
    reuse_catch_plan: bool,
    use_stream_fmp4: bool,
    arm: BenchArm,
    json_out: bool,
}

impl Default for BenchConfig {
    fn default() -> Self {
        Self {
            runs: 3,
            wan_ttfb_ms: 45,
            wan_mbps: 50,
            client_rtt_ms: 20,
            parallel_mse_fetch: false,
            reuse_catch_plan: false,
            use_stream_fmp4: false,
            arm: BenchArm::Combined,
            json_out: false,
        }
    }
}

fn parse_args() -> BenchConfig {
    let mut cfg = BenchConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--runs" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.runs = v;
                }
            }
            "--wan-ttfb-ms" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.wan_ttfb_ms = v;
                }
            }
            "--wan-mbps" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.wan_mbps = v;
                }
            }
            "--client-rtt-ms" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.client_rtt_ms = v;
                }
            }
            "--parallel-mse" => cfg.parallel_mse_fetch = true,
            "--reuse-catch-plan" => cfg.reuse_catch_plan = true,
            "--stream-fmp4" => cfg.use_stream_fmp4 = true,
            "--arm" => {
                if let Some(v) = args.next() {
                    cfg.arm = match v.as_str() {
                        "r2" => BenchArm::R2,
                        "team-b" | "b" => BenchArm::TeamB,
                        "team-a" | "a" => BenchArm::TeamA,
                        _ => BenchArm::Combined,
                    };
                }
            }
            "--json" => cfg.json_out = true,
            _ => {}
        }
    }
    cfg
}

struct CdnStats {
    requests: AtomicU64,
    bytes: AtomicU64,
}

impl CdnStats {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            requests: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
        })
    }

    fn reset(&self) {
        self.requests.store(0, Ordering::SeqCst);
        self.bytes.store(0, Ordering::SeqCst);
    }

    fn snapshot(&self) -> (u64, u64) {
        (
            self.requests.load(Ordering::SeqCst),
            self.bytes.load(Ordering::SeqCst),
        )
    }
}

struct CdnState {
    files: HashMap<String, Arc<Vec<u8>>>,
    wan_ttfb: Duration,
    wan_mbps: u64,
    /// Shared WAN link pacer: next wall-clock instant when the shared 50 Mbps pipe is free.
    wan_next_slot: Mutex<Instant>,
    stats: Arc<CdnStats>,
}

async fn start_cdn(dir: PathBuf, cfg: BenchConfig) -> (String, Arc<CdnStats>) {
    let stats = CdnStats::new();
    let mut files = HashMap::new();
    for entry in std::fs::read_dir(&dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_file() {
            let name = entry.file_name().to_string_lossy().to_string();
            let data = std::fs::read(&path).unwrap();
            files.insert(name, Arc::new(data));
        }
    }
    let state = Arc::new(CdnState {
        files,
        wan_ttfb: Duration::from_millis(cfg.wan_ttfb_ms),
        wan_mbps: cfg.wan_mbps.max(1),
        wan_next_slot: Mutex::new(Instant::now()),
        stats: stats.clone(),
    });
    let app = Router::new()
        .route("/{name}", get(serve_cdn_file))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), stats)
}

async fn serve_cdn_file(
    State(cdn): State<Arc<CdnState>>,
    AxumPath(name): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    cdn.stats.requests.fetch_add(1, Ordering::SeqCst);
    if !cdn.wan_ttfb.is_zero() {
        tokio::time::sleep(cdn.wan_ttfb).await;
    }
    let Some(bytes) = cdn.files.get(&name).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let total = bytes.len() as u64;
    let range = match proxy::parse_range(headers.get(header::RANGE).and_then(|v| v.to_str().ok())) {
        Ok(r) => r,
        Err(_) => return StatusCode::RANGE_NOT_SATISFIABLE.into_response(),
    };
    let (status, start, end) = match range {
        ByteRange::Full => (StatusCode::OK, 0, total.saturating_sub(1)),
        ByteRange::From(a) if a < total => (StatusCode::PARTIAL_CONTENT, a, total - 1),
        ByteRange::Span(a, b) if a < total => (StatusCode::PARTIAL_CONTENT, a, b.min(total - 1)),
        ByteRange::Suffix(n) => (
            StatusCode::PARTIAL_CONTENT,
            total.saturating_sub(n),
            total.saturating_sub(1),
        ),
        _ => return StatusCode::RANGE_NOT_SATISFIABLE.into_response(),
    };
    let start_idx = start as usize;
    let end_excl = (end as usize) + 1;
    let len = (end_excl - start_idx) as u64;
    let cdn_for_stream = cdn.clone();

    let body_stream = stream::unfold(start_idx, move |pos| {
        let bytes = bytes.clone();
        let cdn = cdn_for_stream.clone();
        async move {
            if pos >= end_excl {
                return None;
            }
            let next_end = (pos + CHUNK_SIZE).min(end_excl);
            let chunk_len = (next_end - pos) as u64;
            let chunk = axum::body::Bytes::copy_from_slice(&bytes[pos..next_end]);
            // Shared 50 Mbps WAN link token pacer across all concurrent CDN requests.
            let tx_dur = Duration::from_micros((chunk_len * 8).div_ceil(cdn.wan_mbps));
            let wait_until = {
                let mut slot = cdn.wan_next_slot.lock().await;
                let now = Instant::now();
                let start_at = (*slot).max(now);
                let finish_at = start_at + tx_dur;
                *slot = finish_at;
                finish_at
            };
            let now = Instant::now();
            if wait_until > now {
                tokio::time::sleep(wait_until - now).await;
            }
            cdn.stats.bytes.fetch_add(chunk_len, Ordering::SeqCst);
            Some((Ok::<_, std::io::Error>(chunk), next_end))
        }
    });

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    resp_headers.insert(header::CONTENT_LENGTH, len.to_string().parse().unwrap());
    if status == StatusCode::PARTIAL_CONTENT {
        resp_headers.insert(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total}").parse().unwrap(),
        );
    }
    (status, resp_headers, Body::from_stream(body_stream)).into_response()
}

struct Fixtures {
    dir: PathBuf,
    mkv_2s_gop: String,
    mkv_8s_gop: String,
    mp4_ac3_event: String,
    mp4_aac_direct: String,
}

async fn ensure_fixtures() -> Fixtures {
    let dir = std::env::temp_dir().join(format!("velvet-watch-ttff-fixtures-{FIXTURE_VERSION}"));
    std::fs::create_dir_all(&dir).unwrap();
    let ffmpeg = velvet_brain::watch::supervisor::probe_ffmpeg()
        .await
        .expect("ffmpeg must be installed to run watch_ttff_bench");

    let mkv_2s = "mkv_2s_gop.mkv";
    let mkv_8s = "mkv_8s_gop.mkv";
    let mp4_ev = "mp4_ac3_event.mp4";
    let mp4_dir = "mp4_aac_direct.mp4";

    // Generate synthetic ~4-5 Mbps 720p H.264 fixtures with real keyframes & audio.
    if !dir.join(mkv_2s).exists() {
        eprintln!("Generating fixture {mkv_2s} (60s, 2s GOP, AC-3 5.1)...");
        run_ffmpeg(
            &ffmpeg.path,
            &[
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-t",
                "60",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-b:v",
                "4500k",
                "-minrate",
                "4500k",
                "-maxrate",
                "5000k",
                "-bufsize",
                "9000k",
                "-g",
                "48",
                "-keyint_min",
                "48",
                "-sc_threshold",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "ac3",
                "-ac",
                "6",
                "-b:a",
                "384k",
                "-metadata:s:a:0",
                "language=eng",
            ],
            &dir.join(mkv_2s),
        )
        .await;
    }

    if !dir.join(mkv_8s).exists() {
        eprintln!("Generating fixture {mkv_8s} (60s, 8s anime GOP, AC-3 5.1 + embedded SRT)...");
        let srt_path = dir.join("subs.srt");
        let mut srt = String::new();
        for i in 0..30 {
            let s = i * 2;
            srt.push_str(&format!(
                "{}\n00:00:{:02},000 --> 00:00:{:02},800\nSample dialogue line {}\n\n",
                i + 1,
                s,
                s + 1,
                i + 1
            ));
        }
        std::fs::write(&srt_path, srt).unwrap();
        run_ffmpeg(
            &ffmpeg.path,
            &[
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-i",
                srt_path.to_str().unwrap(),
                "-t",
                "60",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:s",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-b:v",
                "4500k",
                "-minrate",
                "4500k",
                "-maxrate",
                "5000k",
                "-bufsize",
                "9000k",
                "-g",
                "192",
                "-keyint_min",
                "192",
                "-sc_threshold",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "ac3",
                "-ac",
                "6",
                "-b:a",
                "384k",
                "-metadata:s:a:0",
                "language=jpn",
                "-c:s",
                "subrip",
                "-metadata:s:s:0",
                "language=eng",
                "-disposition:s:0",
                "default",
            ],
            &dir.join(mkv_8s),
        )
        .await;
    }

    if !dir.join(mp4_ev).exists() {
        eprintln!("Generating fixture {mp4_ev} (60s, 2s GOP MP4 + AC-3 -> Event remux)...");
        run_ffmpeg(
            &ffmpeg.path,
            &[
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-t",
                "60",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-b:v",
                "4500k",
                "-minrate",
                "4500k",
                "-maxrate",
                "5000k",
                "-bufsize",
                "9000k",
                "-g",
                "48",
                "-keyint_min",
                "48",
                "-sc_threshold",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "ac3",
                "-ac",
                "6",
                "-b:a",
                "384k",
                "-movflags",
                "+faststart",
            ],
            &dir.join(mp4_ev),
        )
        .await;
    }

    if !dir.join(mp4_dir).exists() {
        eprintln!("Generating fixture {mp4_dir} (60s, 2s GOP MP4 + AAC -> Direct lane)...");
        run_ffmpeg(
            &ffmpeg.path,
            &[
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-t",
                "60",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-b:v",
                "4500k",
                "-minrate",
                "4500k",
                "-maxrate",
                "5000k",
                "-bufsize",
                "9000k",
                "-g",
                "48",
                "-keyint_min",
                "48",
                "-sc_threshold",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-ac",
                "2",
                "-b:a",
                "160k",
                "-movflags",
                "+faststart",
            ],
            &dir.join(mp4_dir),
        )
        .await;
    }

    Fixtures {
        dir,
        mkv_2s_gop: mkv_2s.into(),
        mkv_8s_gop: mkv_8s.into(),
        mp4_ac3_event: mp4_ev.into(),
        mp4_aac_direct: mp4_dir.into(),
    }
}

async fn run_ffmpeg(path: &Path, args: &[&str], out: &Path) {
    let status = tokio::process::Command::new(path)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        .args(args)
        .arg(out)
        .status()
        .await
        .expect("failed to execute ffmpeg");
    assert!(
        status.success(),
        "ffmpeg failed generating {}",
        out.display()
    );
}

async fn start_brain() -> (String, Arc<BrainState>, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "velvet-ttff-brain-{}-{}",
        std::process::id(),
        Uuid::new_v4().simple()
    ));
    let config = BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: dir.clone(),
        plugins_dir: dir.join("plugins"),
        secrets_path: dir.join("secrets.toml"),
        ..Default::default()
    };
    let state = Arc::new(
        BrainState::new(config, SecretConfig::default())
            .await
            .unwrap()
            .with_local_preflight(),
    );
    state.initialize().await.unwrap();
    // Pre-probe ffmpeg once as Brain boot does in production.
    let _ = state.watch.probe().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = state.clone();
    tokio::spawn(async move {
        let _ = velvet_brain::http::serve(listener, served).await;
    });
    (format!("http://{addr}"), state, dir)
}

fn chrome_screen() -> Value {
    json!({
        "device_class": "browser",
        "form": "phone",
        "native_hls": false,
        "mse": true,
        "prefer_native_hls": false,
        "apple": false,
        "hevc": true,
        "hevc_10": true,
        "av1": true,
        "av1_10": true,
        "hdr_display": true,
        "audio_decode": ["aac", "opus"],
        "containers": ["mp4", "hls_fmp4"],
        "max_height": 1080
    })
}

fn ios_safari_screen() -> Value {
    json!({
        "device_class": "browser",
        "form": "phone",
        "native_hls": true,
        "mse": false,
        "prefer_native_hls": true,
        "apple": true,
        "hevc": true,
        "hevc_10": true,
        "av1": false,
        "av1_10": false,
        "hdr_display": true,
        "audio_decode": ["aac", "ac3", "eac3"],
        "containers": ["mp4", "hls_fmp4"],
        "max_height": 1170
    })
}

fn ios_safari_mms_screen() -> Value {
    json!({
        "device_class": "browser",
        "form": "phone",
        "native_hls": true,
        "mse": true,
        "prefer_native_hls": false,
        "apple": true,
        "hevc": true,
        "hevc_10": true,
        "av1": false,
        "av1_10": false,
        "hdr_display": true,
        "audio_decode": ["aac", "ac3", "eac3"],
        "containers": ["mp4", "hls_fmp4"],
        "max_height": 1170
    })
}

fn candidate_for(
    id: &str,
    url: &str,
    filename: &str,
    size_bytes: u64,
    audio: &str,
) -> StreamCandidate {
    StreamCandidate {
        id: id.into(),
        provider: "bench".into(),
        debrid_provider: None,
        raw_title: filename.into(),
        filename: Some(filename.into()),
        direct_url: Some(url.into()),
        info_hash: None,
        file_idx: None,
        size_bytes,
        cached: true,
        seeders: 42,
        parsed: ParsedRelease {
            resolution: 720,
            codec: "AVC".into(),
            hdr: "SDR".into(),
            audio: audio.into(),
            channels: if audio == "AAC" { "2.0" } else { "5.1" }.into(),
            is_webdl: true,
            ..Default::default()
        },
        score: 900,
        optical_badge: velvet_proto::OpticalAudioBadge::Unknown,
        veto: 0,
        why: 0,
        provenance: None,
        veto_line: None,
        print: None,
        release_group: None,
    }
}

struct ParsedPlaylist {
    init_uri: Option<String>,
    start_offset: Option<f64>,
    segments: Vec<(f64, f64, String)>, // (start, dur, uri)
}

fn parse_m3u8(raw: &str) -> ParsedPlaylist {
    let mut init_uri = None;
    let mut start_offset = None;
    let mut segments = Vec::new();
    let mut cur_start = 0.0f64;
    let mut pending_dur = None;
    for line in raw.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            if let Some(after) = rest.split("URI=\"").nth(1)
                && let Some(uri) = after.split('"').next()
            {
                init_uri = Some(uri.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-START:") {
            for part in rest.split(',') {
                if let Some(val) = part.trim().strip_prefix("TIME-OFFSET=") {
                    start_offset = val.parse::<f64>().ok();
                }
            }
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            pending_dur = rest.split(',').next().and_then(|s| s.parse::<f64>().ok());
        } else if !line.is_empty() && !line.starts_with('#') {
            let dur = pending_dur.take().unwrap_or(0.0);
            segments.push((cur_start, dur, line.to_string()));
            cur_start += dur;
        }
    }
    ParsedPlaylist {
        init_uri,
        start_offset,
        segments,
    }
}

fn resolve_rel(base_url: &str, rel: &str) -> String {
    reqwest::Url::parse(base_url)
        .unwrap()
        .join(rel)
        .unwrap()
        .to_string()
}

fn seg_idx_at(segs: &[(f64, f64, String)], t: f64) -> usize {
    let mut found = 0;
    for (i, (start, _, _)) in segs.iter().enumerate() {
        if *start <= t + 0.01 {
            found = i;
        } else {
            break;
        }
    }
    found
}

async fn client_rtt(cfg: BenchConfig) {
    if cfg.client_rtt_ms > 0 {
        tokio::time::sleep(Duration::from_millis(cfg.client_rtt_ms)).await;
    }
}

async fn http_get_text(client: &reqwest::Client, url: &str, cfg: BenchConfig) -> String {
    client_rtt(cfg).await;
    let resp = client.get(url).send().await.unwrap();
    assert!(
        resp.status().is_success(),
        "GET {url} failed: {}",
        resp.status()
    );
    resp.text().await.unwrap()
}

async fn http_get_bytes(client: &reqwest::Client, url: &str, cfg: BenchConfig) -> usize {
    client_rtt(cfg).await;
    let resp = client.get(url).send().await.unwrap();
    assert!(
        resp.status().is_success(),
        "GET {url} failed: {}",
        resp.status()
    );
    resp.bytes().await.unwrap().len()
}

/// Read an ISO-BMFF fragment stream (starting with any leftover bytes already read) until
/// `[ftyp+moov]` AND the first complete `[moof+mdat]` arrive.
async fn read_bmff_first_fragment(
    mut resp: reqwest::Response,
    mut buf: Vec<u8>,
    t_base: Instant,
) -> (f64, f64, usize, usize) {
    let mut saw_moov = false;
    let mut saw_moof = false;
    let mut init_ms = 0.0;
    let mut init_bytes = 0usize;
    let mut frag_bytes = 0usize;

    loop {
        let mut off = 0usize;
        while buf.len().saturating_sub(off) >= 8 {
            let size32 = u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
            let fourcc = [buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]];
            let box_len = if size32 == 1 {
                if buf.len().saturating_sub(off) < 16 {
                    break;
                }
                u64::from_be_bytes([
                    buf[off + 8],
                    buf[off + 9],
                    buf[off + 10],
                    buf[off + 11],
                    buf[off + 12],
                    buf[off + 13],
                    buf[off + 14],
                    buf[off + 15],
                ]) as usize
            } else {
                size32 as usize
            };
            if box_len < 8 || off + box_len > buf.len() {
                break;
            }
            off += box_len;
            if !saw_moov {
                init_bytes += box_len;
                if &fourcc == b"moov" {
                    saw_moov = true;
                    init_ms = t_base.elapsed().as_secs_f64() * 1000.0;
                }
            } else {
                frag_bytes += box_len;
                if &fourcc == b"moof" {
                    saw_moof = true;
                } else if &fourcc == b"mdat" && saw_moof {
                    let total_ms = t_base.elapsed().as_secs_f64() * 1000.0;
                    return (init_ms, total_ms - init_ms, init_bytes, frag_bytes);
                }
            }
        }
        if off > 0 {
            buf.drain(..off);
        }
        let Some(chunk) = resp.chunk().await.unwrap() else {
            panic!("stream ended before first moof+mdat fragment arrived");
        };
        buf.extend_from_slice(&chunk);
    }
}

/// Read a single-RTT inline framed `application/vnd.velvet.watch-stream` response:
/// `[u32 BE json_len][b"vlvt"][JSON]` followed by `[ftyp+moov][moof+mdat]`.
async fn read_framed_watch_stream(
    mut resp: reqwest::Response,
    t0: Instant,
) -> (Value, f64, f64, f64, usize, usize) {
    let mut buf = Vec::<u8>::with_capacity(256 * 1024);
    while buf.len() < 8 {
        let chunk = resp
            .chunk()
            .await
            .unwrap()
            .expect("framed stream ended before header");
        buf.extend_from_slice(&chunk);
    }
    let json_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    assert_eq!(&buf[4..8], b"vlvt", "bad watch stream frame magic");
    while buf.len() < 8 + json_len {
        let chunk = resp
            .chunk()
            .await
            .unwrap()
            .expect("framed stream ended before json");
        buf.extend_from_slice(&chunk);
    }
    let payload: Value = serde_json::from_slice(&buf[8..8 + json_len]).unwrap();
    let ctrl_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let leftover = buf.split_off(8 + json_len);
    let t_media = Instant::now();
    let (init_ms, seg_ms, init_bytes, frag_bytes) =
        read_bmff_first_fragment(resp, leftover, t_media).await;
    (payload, ctrl_ms, init_ms, seg_ms, init_bytes, frag_bytes)
}

/// Read `/stream.mp4` until a complete `[ftyp+moov]` init AND the first complete
/// `[moof+mdat]` IDR fragment have arrived, returning `(init_ms, first_frag_ms, init_bytes, frag_bytes)`.
async fn http_stream_first_fragment(
    client: &reqwest::Client,
    url: &str,
    cfg: BenchConfig,
) -> (f64, f64, usize, usize) {
    let t0 = Instant::now();
    client_rtt(cfg).await;
    let resp = client.get(url).send().await.unwrap();
    assert!(
        resp.status().is_success(),
        "GET {url} failed: {}",
        resp.status()
    );
    read_bmff_first_fragment(resp, Vec::with_capacity(256 * 1024), t0).await
}

#[derive(Clone, Debug)]
struct RunSample {
    ttff_ms: f64,
    control_ms: f64,
    playlist_ms: f64,
    init_ms: f64,
    seg_ms: f64,
    extra_ms: f64,
    cdn_reqs: u64,
    cdn_kib: u64,
    lane: String,
    notes: String,
}

async fn end_session(client: &reqwest::Client, base: &str, sid: &str) {
    let _ = client
        .post(format!("{base}/api/v1/watch/{sid}/end"))
        .send()
        .await;
}

async fn run_direct_watch_mse(
    cfg: BenchConfig,
    cdn_base: &str,
    cdn_stats: &CdnStats,
    fixture_dir: &Path,
    filename: &str,
    audio: &str,
    start_secs: f64,
) -> RunSample {
    let (base, state, dir) = start_brain().await;
    state.watch.set_tuning(cfg.arm.tuning());
    let client = reqwest::Client::new();
    let size = std::fs::metadata(fixture_dir.join(filename)).unwrap().len();
    let url = format!("{cdn_base}/{filename}");
    let media_id = "movie:99001";
    let stream_id = format!("cand:{filename}");
    let cand = candidate_for(&stream_id, &url, filename, size, audio);
    state.watch.remember_candidates(
        media_id,
        None,
        None,
        "Bench Film",
        MediaKind::Movie,
        &[cand],
    );

    cdn_stats.reset();
    let t0 = Instant::now();

    // 1. POST /api/v1/watch
    client_rtt(cfg).await;
    let mut req = client.post(format!("{base}/api/v1/watch")).json(&json!({
        "media": { "media_id": media_id, "stream_id": stream_id, "title": "Bench Film" },
        "screen": chrome_screen(),
        "start_secs": start_secs,
        "idempotency_key": Uuid::new_v4().to_string(),
    }));
    if cfg.use_stream_fmp4 && cfg.arm.uses_inline_stream() {
        req = req.header(
            header::ACCEPT,
            "application/vnd.velvet.watch-stream, application/json",
        );
    }
    let resp = req.send().await.unwrap();
    assert!(
        resp.status().is_success(),
        "watch start failed: {}",
        resp.status()
    );
    let is_framed = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("application/vnd.velvet.watch-stream"));
    if is_framed {
        let (session, ctrl_ms, init_ms, seg_ms, init_bytes, frag_bytes) =
            read_framed_watch_stream(resp, t0).await;
        let ttff_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let sid = session["sid"].as_str().unwrap().to_string();
        let lane = format!(
            "{}/{}+inline",
            session["lane"].as_str().unwrap_or("?"),
            session["playlist"].as_str().unwrap_or("-")
        );
        let (cdn_reqs, cdn_bytes) = cdn_stats.snapshot();
        end_session(&client, &base, &sid).await;
        state.watch.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
        return RunSample {
            ttff_ms,
            control_ms: ctrl_ms,
            playlist_ms: 0.0,
            init_ms,
            seg_ms,
            extra_ms: 0.0,
            cdn_reqs,
            cdn_kib: cdn_bytes / 1024,
            lane,
            notes: format!(
                "1rtt-inline init={init_bytes}B frag0={}KiB",
                frag_bytes / 1024
            ),
        };
    }
    let session: Value = resp.json().await.unwrap();
    let t_control = t0.elapsed();

    let sid = session["sid"].as_str().unwrap().to_string();
    let lane = format!(
        "{}/{}",
        session["lane"].as_str().unwrap_or("?"),
        session["playlist"].as_str().unwrap_or("-")
    );
    let media_url = format!("{base}{}", session["url"].as_str().unwrap());

    if session["lane"] == "direct" {
        // Direct MP4: fetch first 512 KiB (moov + first keyframes)
        let t_f0 = Instant::now();
        client_rtt(cfg).await;
        let r = client
            .get(&media_url)
            .header(header::RANGE, "bytes=0-524287")
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success());
        let nbytes = r.bytes().await.unwrap().len();
        let seg_ms = t_f0.elapsed().as_secs_f64() * 1000.0;
        let ttff_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let (cdn_reqs, cdn_bytes) = cdn_stats.snapshot();
        end_session(&client, &base, &sid).await;
        state.watch.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
        return RunSample {
            ttff_ms,
            control_ms: t_control.as_secs_f64() * 1000.0,
            playlist_ms: 0.0,
            init_ms: 0.0,
            seg_ms,
            extra_ms: 0.0,
            cdn_reqs,
            cdn_kib: cdn_bytes / 1024,
            lane,
            notes: format!("direct_bytes={nbytes}"),
        };
    }

    if cfg.use_stream_fmp4
        && let Some(stream_rel) = session["stream_url"].as_str()
    {
        let sep = if stream_rel.contains('?') { '&' } else { '?' };
        let stream_url = format!("{base}{stream_rel}{sep}from={start_secs:.3}");
        let (init_ms, seg_ms, init_bytes, frag_bytes) =
            http_stream_first_fragment(&client, &stream_url, cfg).await;
        let ttff_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let (cdn_reqs, cdn_bytes) = cdn_stats.snapshot();
        end_session(&client, &base, &sid).await;
        state.watch.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
        return RunSample {
            ttff_ms,
            control_ms: t_control.as_secs_f64() * 1000.0,
            playlist_ms: 0.0,
            init_ms,
            seg_ms,
            extra_ms: 0.0,
            cdn_reqs,
            cdn_kib: cdn_bytes / 1024,
            lane: format!("{lane}+stream"),
            notes: format!("init={init_bytes}B frag0={}KiB", frag_bytes / 1024),
        };
    }

    // 2. GET index.m3u8
    let t_p0 = Instant::now();
    let raw_pl = http_get_text(&client, &media_url, cfg).await;
    let pl = parse_m3u8(&raw_pl);
    let playlist_ms = t_p0.elapsed().as_secs_f64() * 1000.0;

    let init_url = resolve_rel(&media_url, pl.init_uri.as_deref().unwrap());
    let seg_idx = if session["playlist"] == "vod" {
        seg_idx_at(&pl.segments, start_secs)
    } else {
        0
    };
    let seg_url = resolve_rel(&media_url, &pl.segments[seg_idx].2);

    let (init_ms, seg_ms, seg_bytes) = if cfg.parallel_mse_fetch {
        let t_m0 = Instant::now();
        let (ib, sb) = tokio::join!(
            http_get_bytes(&client, &init_url, cfg),
            http_get_bytes(&client, &seg_url, cfg),
        );
        let wall = t_m0.elapsed().as_secs_f64() * 1000.0;
        assert!(ib > 0 && sb > 0);
        (0.0, wall, sb)
    } else {
        // Exact current web-remote/app.js MSE feeder waterfall: serial init.mp4 -> seg/n.m4s
        let t_i0 = Instant::now();
        let ib = http_get_bytes(&client, &init_url, cfg).await;
        let init_ms = t_i0.elapsed().as_secs_f64() * 1000.0;
        let t_s0 = Instant::now();
        let sb = http_get_bytes(&client, &seg_url, cfg).await;
        let seg_ms = t_s0.elapsed().as_secs_f64() * 1000.0;
        assert!(ib > 0 && sb > 0);
        (init_ms, seg_ms, sb)
    };

    let ttff_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let (cdn_reqs, cdn_bytes) = cdn_stats.snapshot();
    end_session(&client, &base, &sid).await;
    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);

    RunSample {
        ttff_ms,
        control_ms: t_control.as_secs_f64() * 1000.0,
        playlist_ms,
        init_ms,
        seg_ms,
        extra_ms: 0.0,
        cdn_reqs,
        cdn_kib: cdn_bytes / 1024,
        lane,
        notes: format!("seg{seg_idx}={}KiB", seg_bytes / 1024),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_catch_mid_movie(
    cfg: BenchConfig,
    cdn_base: &str,
    cdn_stats: &CdnStats,
    fixture_dir: &Path,
    filename: &str,
    ios_safari: bool,
    ios_mms: bool,
    tv_pos_secs: f64,
) -> RunSample {
    let (base, state, dir) = start_brain().await;
    state.watch.set_tuning(cfg.arm.tuning());
    let client = reqwest::Client::new();
    let size = std::fs::metadata(fixture_dir.join(filename)).unwrap().len();
    let url = format!("{cdn_base}/{filename}");
    let media_id = "movie:99002";
    let tv_playback_id = format!("pb-tv-{}", Uuid::new_v4().simple());

    // Register a mock TV playing this movie at `tv_pos_secs`
    let (conn, _rx): (Uuid, mpsc::Receiver<String>) = state.hub.connect().unwrap();
    let mut profile = DeviceProfile::fire_tv_aftdct31("tv-lr");
    profile.name = "Living Room".into();
    state
        .hub
        .handle_event(conn, RemoteEvent::RegisterDevice { profile });
    state.watch.remember_source(
        SourceRecord::new(
            tv_playback_id.clone(),
            url,
            Vec::new(),
            Some(filename.into()),
            Some(size),
            None,
            None,
            (Some(media_id.into()), None, None),
        )
        .with_owner_device(Some("tv-lr".into())),
    );
    state.hub.handle_event(
        conn,
        RemoteEvent::DeviceState {
            device_id: "tv-lr".into(),
            device_name: "Living Room".into(),
            screen: "player".into(),
            now_playing: Some(NowPlayingState {
                display_season: None,
                media_id: media_id.into(),
                title: "Bench Film".into(),
                subtitle: None,
                position_secs: tv_pos_secs,
                duration_secs: 60.0,
                paused: false,
                stream_badge: "720p".into(),
                playback_id: Some(tv_playback_id),
                next_episode: None,
                skip_offer: None,
                audio_track: None,
                subtitle_track: None,
                season: None,
                episode: None,
            }),
            telemetry: None,
        },
    );

    let screen = if ios_mms {
        ios_safari_mms_screen()
    } else if ios_safari {
        ios_safari_screen()
    } else {
        chrome_screen()
    };

    // Simulate `maybePlanCatch` having already run when the user opened the Remote UI
    // (so the source probe is warm in Brain, just like real life when Now Playing rendered).
    let pre_plan: Value = client
        .post(format!("{base}/api/v1/plans"))
        .json(&json!({
            "intent": "catch",
            "from": "tv-lr",
            "screen": screen,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pre_plan_id = pre_plan["plan_id"].as_str().unwrap().to_string();

    // Now the user taps "Watch here"! Start timer & reset CDN counters.
    cdn_stats.reset();
    let t0 = Instant::now();

    let key = Uuid::new_v4().to_string();
    let plan_id = if cfg.reuse_catch_plan {
        pre_plan_id
    } else {
        // Exact current `catchHere()` in app.js: makes a fresh POST /api/v1/plans before /commit
        client_rtt(cfg).await;
        let plan_resp: Value = client
            .post(format!("{base}/api/v1/plans"))
            .json(&json!({
                "intent": "catch",
                "from": "tv-lr",
                "screen": screen,
                "idempotency_key": key,
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        plan_resp["plan_id"].as_str().unwrap().to_string()
    };

    client_rtt(cfg).await;
    let commit_body = if cfg.reuse_catch_plan {
        json!({})
    } else {
        json!({ "idempotency_key": key })
    };
    let mut commit_req = client
        .post(format!("{base}/api/v1/plans/{plan_id}/commit"))
        .json(&commit_body);
    if (!ios_safari || ios_mms) && cfg.use_stream_fmp4 && cfg.arm.uses_inline_stream() {
        commit_req = commit_req.header(
            header::ACCEPT,
            "application/vnd.velvet.watch-stream, application/json",
        );
    }
    let commit_resp = commit_req.send().await.unwrap();
    assert!(
        commit_resp.status().is_success(),
        "commit failed: {}",
        commit_resp.status()
    );
    let is_framed = commit_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("application/vnd.velvet.watch-stream"));
    if is_framed {
        let (commit, ctrl_ms, init_ms, seg_ms, init_bytes, frag_bytes) =
            read_framed_watch_stream(commit_resp, t0).await;
        let ttff_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let session = &commit["watch"];
        let sid = session["sid"].as_str().unwrap().to_string();
        let start_secs = session["start_secs"].as_f64().unwrap_or(0.0);
        let lane = format!(
            "{}/{}+inline",
            session["lane"].as_str().unwrap_or("?"),
            session["playlist"].as_str().unwrap_or("-")
        );
        let (cdn_reqs, cdn_bytes) = cdn_stats.snapshot();
        end_session(&client, &base, &sid).await;
        state.watch.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
        return RunSample {
            ttff_ms,
            control_ms: ctrl_ms,
            playlist_ms: 0.0,
            init_ms,
            seg_ms,
            extra_ms: 0.0,
            cdn_reqs,
            cdn_kib: cdn_bytes / 1024,
            lane,
            notes: format!(
                "1rtt-inline@{start_secs:.0}s init={init_bytes}B frag0={}KiB",
                frag_bytes / 1024
            ),
        };
    }
    let commit: Value = commit_resp.json().await.unwrap();
    let t_control = t0.elapsed();

    let session = &commit["watch"];
    let sid = session["sid"].as_str().unwrap().to_string();
    let start_secs = session["start_secs"].as_f64().unwrap_or(0.0);
    let lane = format!(
        "{}/{}",
        session["lane"].as_str().unwrap_or("?"),
        session["playlist"].as_str().unwrap_or("-")
    );
    let media_url = format!("{base}{}", session["url"].as_str().unwrap());

    if (!ios_safari || ios_mms)
        && cfg.use_stream_fmp4
        && let Some(stream_rel) = session["stream_url"].as_str()
    {
        let sep = if stream_rel.contains('?') { '&' } else { '?' };
        let stream_url = format!("{base}{stream_rel}{sep}from={start_secs:.3}");
        let (init_ms, seg_ms, init_bytes, frag_bytes) =
            http_stream_first_fragment(&client, &stream_url, cfg).await;
        let ttff_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let (cdn_reqs, cdn_bytes) = cdn_stats.snapshot();
        end_session(&client, &base, &sid).await;
        state.watch.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
        return RunSample {
            ttff_ms,
            control_ms: t_control.as_secs_f64() * 1000.0,
            playlist_ms: 0.0,
            init_ms,
            seg_ms,
            extra_ms: 0.0,
            cdn_reqs,
            cdn_kib: cdn_bytes / 1024,
            lane: format!("{lane}+stream"),
            notes: format!(
                "stream@{start_secs:.0}s init={init_bytes}B frag0={}KiB",
                frag_bytes / 1024
            ),
        };
    }

    // Fetch playlist
    let t_p0 = Instant::now();
    let raw_pl = http_get_text(&client, &media_url, cfg).await;
    let pl = parse_m3u8(&raw_pl);
    let playlist_ms = t_p0.elapsed().as_secs_f64() * 1000.0;

    let init_url = resolve_rel(&media_url, pl.init_uri.as_deref().unwrap());
    let target_idx = seg_idx_at(&pl.segments, start_secs);
    let target_url = resolve_rel(&media_url, &pl.segments[target_idx].2);

    let (init_ms, seg_ms, extra_ms, note) = if ios_safari {
        // Real iOS Safari AVPlayer behavior:
        // If `#EXT-X-START:TIME-OFFSET=...` is present, AVPlayer fetches init + target segment directly.
        // If absent, AVPlayer fetches init + seg/0.m4s first, then after loadedmetadata JS seeks to
        // start_secs and AVPlayer fetches seg/{target_idx}.m4s!
        let t_i0 = Instant::now();
        let ib = http_get_bytes(&client, &init_url, cfg).await;
        assert!(ib > 0);
        let init_ms = t_i0.elapsed().as_secs_f64() * 1000.0;

        if let Some(offset) = pl.start_offset {
            let start_idx = seg_idx_at(&pl.segments, offset);
            let s_url = resolve_rel(&media_url, &pl.segments[start_idx].2);
            let t_s0 = Instant::now();
            let sb = http_get_bytes(&client, &s_url, cfg).await;
            assert!(sb > 0);
            let seg_ms = t_s0.elapsed().as_secs_f64() * 1000.0;
            (
                init_ms,
                seg_ms,
                0.0,
                format!("EXT-X-START={offset:.1}s->seg{start_idx}"),
            )
        } else {
            // Without EXT-X-START, Safari requests seg/0 first (causing respawn to 0s!),
            // then JS seeks to start_secs (causing respawn back to target_idx!).
            let seg0_url = resolve_rel(&media_url, &pl.segments[0].2);
            let t_wasted = Instant::now();
            let _ = http_get_bytes(&client, &seg0_url, cfg).await;
            let wasted_ms = t_wasted.elapsed().as_secs_f64() * 1000.0;

            let t_s0 = Instant::now();
            let sb = http_get_bytes(&client, &target_url, cfg).await;
            assert!(sb > 0);
            let seg_ms = t_s0.elapsed().as_secs_f64() * 1000.0;
            (
                init_ms,
                seg_ms,
                wasted_ms,
                format!("NO EXT-X-START (fetched seg0 then seg{target_idx}!)"),
            )
        }
    } else if cfg.parallel_mse_fetch {
        let t_m0 = Instant::now();
        let (ib, sb) = tokio::join!(
            http_get_bytes(&client, &init_url, cfg),
            http_get_bytes(&client, &target_url, cfg),
        );
        assert!(ib > 0 && sb > 0);
        (
            0.0,
            t_m0.elapsed().as_secs_f64() * 1000.0,
            0.0,
            format!("parallel seg{target_idx}"),
        )
    } else {
        let t_i0 = Instant::now();
        let ib = http_get_bytes(&client, &init_url, cfg).await;
        assert!(ib > 0);
        let init_ms = t_i0.elapsed().as_secs_f64() * 1000.0;
        let t_s0 = Instant::now();
        let sb = http_get_bytes(&client, &target_url, cfg).await;
        assert!(sb > 0);
        let seg_ms = t_s0.elapsed().as_secs_f64() * 1000.0;
        (init_ms, seg_ms, 0.0, format!("serial seg{target_idx}"))
    };

    let ttff_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let (cdn_reqs, cdn_bytes) = cdn_stats.snapshot();
    end_session(&client, &base, &sid).await;
    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);

    RunSample {
        ttff_ms,
        control_ms: t_control.as_secs_f64() * 1000.0,
        playlist_ms,
        init_ms,
        seg_ms,
        extra_ms,
        cdn_reqs,
        cdn_kib: cdn_bytes / 1024,
        lane,
        notes: note,
    }
}

fn median_sample(mut samples: Vec<RunSample>) -> RunSample {
    samples.sort_by(|a, b| a.ttff_ms.total_cmp(&b.ttff_ms));
    samples[samples.len() / 2].clone()
}

#[tokio::main]
async fn main() {
    let cfg = parse_args();
    let fixtures = ensure_fixtures().await;
    let (cdn_base, cdn_stats) = start_cdn(fixtures.dir.clone(), cfg).await;

    let scenarios: Vec<(&str, Vec<RunSample>)> = vec![
        ("S1_mse_cold_2s_gop", {
            let mut v = Vec::new();
            for _ in 0..cfg.runs {
                v.push(
                    run_direct_watch_mse(
                        cfg,
                        &cdn_base,
                        &cdn_stats,
                        &fixtures.dir,
                        &fixtures.mkv_2s_gop,
                        "AC3",
                        0.0,
                    )
                    .await,
                );
            }
            v
        }),
        ("S2_mse_cold_8s_gop", {
            let mut v = Vec::new();
            for _ in 0..cfg.runs {
                v.push(
                    run_direct_watch_mse(
                        cfg,
                        &cdn_base,
                        &cdn_stats,
                        &fixtures.dir,
                        &fixtures.mkv_8s_gop,
                        "AC3",
                        0.0,
                    )
                    .await,
                );
            }
            v
        }),
        ("S3_ios_catch_mid_movie", {
            let mut v = Vec::new();
            for _ in 0..cfg.runs {
                v.push(
                    run_catch_mid_movie(
                        cfg,
                        &cdn_base,
                        &cdn_stats,
                        &fixtures.dir,
                        &fixtures.mkv_2s_gop,
                        true,
                        false,
                        35.0,
                    )
                    .await,
                );
            }
            v
        }),
        ("S4_mse_catch_mid_movie", {
            let mut v = Vec::new();
            for _ in 0..cfg.runs {
                v.push(
                    run_catch_mid_movie(
                        cfg,
                        &cdn_base,
                        &cdn_stats,
                        &fixtures.dir,
                        &fixtures.mkv_2s_gop,
                        false,
                        false,
                        35.0,
                    )
                    .await,
                );
            }
            v
        }),
        ("S5_event_remux_cold", {
            let mut v = Vec::new();
            for _ in 0..cfg.runs {
                v.push(
                    run_direct_watch_mse(
                        cfg,
                        &cdn_base,
                        &cdn_stats,
                        &fixtures.dir,
                        &fixtures.mp4_ac3_event,
                        "AC3",
                        0.0,
                    )
                    .await,
                );
            }
            v
        }),
        ("S6_direct_mp4_cold", {
            let mut v = Vec::new();
            for _ in 0..cfg.runs {
                v.push(
                    run_direct_watch_mse(
                        cfg,
                        &cdn_base,
                        &cdn_stats,
                        &fixtures.dir,
                        &fixtures.mp4_aac_direct,
                        "AAC",
                        0.0,
                    )
                    .await,
                );
            }
            v
        }),
    ];

    let mut medians = Vec::new();
    let mut json_rows = Vec::new();

    if !cfg.json_out {
        println!(
            "=== Velvet Mobile Watch Here TTFF Benchmark (arm={}, runs={}, WAN={}ms/{}Mbps, client_rtt={}ms, parallel_mse={}, reuse_plan={}, stream_fmp4={}) ===",
            cfg.arm.as_str(),
            cfg.runs,
            cfg.wan_ttfb_ms,
            cfg.wan_mbps,
            cfg.client_rtt_ms,
            cfg.parallel_mse_fetch,
            cfg.reuse_catch_plan,
            cfg.use_stream_fmp4
        );
        println!(
            "{:<24} {:>8} {:>8} {:>7} {:>8} {:>8} {:>8} {:>5} {:>7}  Notes",
            "Scenario",
            "TTFF ms",
            "Ctrl ms",
            "PL ms",
            "Init ms",
            "Seg ms",
            "Extra",
            "Reqs",
            "CDN KiB"
        );
        println!("{}", "-".repeat(120));
    }

    for (name, samples) in scenarios {
        let med = median_sample(samples.clone());
        medians.push(med.ttff_ms);
        if !cfg.json_out {
            println!(
                "{:<24} {:>8.1} {:>8.1} {:>7.1} {:>8.1} {:>8.1} {:>8.1} {:>5} {:>7}  [{}] {}",
                name,
                med.ttff_ms,
                med.control_ms,
                med.playlist_ms,
                med.init_ms,
                med.seg_ms,
                med.extra_ms,
                med.cdn_reqs,
                med.cdn_kib,
                med.lane,
                med.notes
            );
        }
        json_rows.push(json!({
            "scenario": name,
            "ttff_ms": med.ttff_ms,
            "runs_ms": samples.iter().map(|s| s.ttff_ms).collect::<Vec<_>>(),
            "control_ms": med.control_ms,
            "playlist_ms": med.playlist_ms,
            "init_ms": med.init_ms,
            "seg_ms": med.seg_ms,
            "extra_ms": med.extra_ms,
            "cdn_reqs": med.cdn_reqs,
            "cdn_kib": med.cdn_kib,
            "lane": med.lane,
            "notes": med.notes,
        }));
    }

    let geomean =
        (medians.iter().map(|v| v.max(1.0).ln()).sum::<f64>() / medians.len() as f64).exp();
    let sum_ms: f64 = medians.iter().sum();

    let ios_mms_sample = if cfg.arm.uses_ios_mms_extra() && cfg.use_stream_fmp4 {
        let mut v = Vec::new();
        for _ in 0..cfg.runs {
            v.push(
                run_catch_mid_movie(
                    cfg,
                    &cdn_base,
                    &cdn_stats,
                    &fixtures.dir,
                    &fixtures.mkv_2s_gop,
                    true,
                    true,
                    35.0,
                )
                .await,
            );
        }
        Some(median_sample(v))
    } else {
        None
    };

    if cfg.json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "arm": cfg.arm.as_str(),
                "geomean_ttff_ms": geomean,
                "sum_ttff_ms": sum_ms,
                "scenarios": json_rows,
                "ios_mms_ttff_ms": ios_mms_sample.as_ref().map(|s| s.ttff_ms),
            }))
            .unwrap()
        );
    } else {
        println!("{}", "-".repeat(120));
        println!(
            "Composite Geometric Mean TTFF (S1-S6, legacy iOS HLS): {geomean:.1} ms  |  Sum: {sum_ms:.1} ms"
        );
        if let Some(mms) = ios_mms_sample {
            println!(
                "{:<24} {:>8.1} {:>8.1} {:>7.1} {:>8.1} {:>8.1} {:>8.1} {:>5} {:>7}  [{}] {}",
                "S3b_ios17_mms_catch",
                mms.ttff_ms,
                mms.control_ms,
                mms.playlist_ms,
                mms.init_ms,
                mms.seg_ms,
                mms.extra_ms,
                mms.cdn_reqs,
                mms.cdn_kib,
                mms.lane,
                mms.notes
            );
            let mut mms_medians = medians.clone();
            mms_medians[2] = mms.ttff_ms;
            let mms_geomean = (mms_medians.iter().map(|v| v.max(1.0).ln()).sum::<f64>()
                / mms_medians.len() as f64)
                .exp();
            let mms_sum: f64 = mms_medians.iter().sum();
            println!(
                "Composite Geometric Mean TTFF (S1-S6, iOS 17.1+ MMS): {mms_geomean:.1} ms  |  Sum: {mms_sum:.1} ms"
            );
        }
    }
}
