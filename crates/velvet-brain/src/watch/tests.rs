//! Real-`ffmpeg` parity tests on `-f lavfi` fixtures: the VOD grid from Matroska `Cues`,
//! keyframe-exact far seeks with absolute timestamps, supervisor limits and teardown.
//! Skipped (with a note) when no `ffmpeg` is installed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use velvet_proto::ScreenCaps;

use super::lanes::{self, Env, Lane, Locality, PlaylistKind};
use super::proxy::{self, ByteRange};
use super::*;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("velvet-watch-test-{name}-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 90 s of 24 fps H.264 (a keyframe every 2 s), with commentary before the main 5.1 AC-3.
/// Longer than `ffmpeg`'s 24 s read burst, so generations really run at real time.
async fn fixture(dir: &Path) -> Option<PathBuf> {
    let info = supervisor::probe_ffmpeg().await?;
    let out = dir.join("fixture.mkv");
    let status = tokio::process::Command::new(&info.path)
        .args([
            "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=24",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-t", "90",
            "-map", "0:v", "-map", "1:a", "-map", "1:a",
            "-c:v", "libx264", "-preset", "ultrafast", "-g", "48", "-keyint_min", "48", "-sc_threshold", "0",
            "-pix_fmt", "yuv420p",
            "-c:a:0", "aac", "-ac:a:0", "1", "-metadata:s:a:0", "title=Commentary", "-disposition:a:0", "default+comment",
            "-c:a:1", "ac3", "-ac:a:1", "6", "-b:a:1", "192k", "-disposition:a:1", "default",
        ])
        .arg(&out)
        .status()
        .await
        .ok()?;
    status.success().then_some(out)
}

/// A ranged static file server (the "debrid CDN").
async fn serve_file(path: PathBuf) -> String {
    async fn file(State(path): State<Arc<PathBuf>>, headers: HeaderMap) -> Response {
        let bytes = tokio::fs::read(path.as_ref()).await.unwrap();
        let total = bytes.len() as u64;
        let range = match proxy::parse_range(headers.get(header::RANGE).and_then(|v| v.to_str().ok())) {
            Ok(range) => range,
            Err(_) => return StatusCode::RANGE_NOT_SATISFIABLE.into_response(),
        };
        let (start, end) = match range {
            ByteRange::Full => return (StatusCode::OK, [(header::ACCEPT_RANGES, "bytes".to_string())], bytes).into_response(),
            ByteRange::From(a) => (a, total - 1),
            ByteRange::Span(a, b) => (a, b.min(total - 1)),
            ByteRange::Suffix(n) => (total.saturating_sub(n), total - 1),
        };
        if start >= total {
            return (StatusCode::RANGE_NOT_SATISFIABLE, [(header::CONTENT_RANGE, format!("bytes */{total}"))]).into_response();
        }
        let body = bytes[start as usize..=end as usize].to_vec();
        (
            StatusCode::PARTIAL_CONTENT,
            [
                (header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}")),
                (header::ACCEPT_RANGES, "bytes".to_string()),
            ],
            body,
        )
            .into_response()
    }
    let app = Router::new().route("/movie.mkv", get(file)).with_state(Arc::new(path));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/movie.mkv")
}

fn chrome() -> ScreenCaps {
    ScreenCaps { mse: true, audio_decode: vec!["aac".into(), "opus".into()], max_height: Some(1080), ..Default::default() }
}

fn find_boxes<'a>(buf: &'a [u8], kind: &[u8; 4]) -> Vec<&'a [u8]> {
    let mut found = Vec::new();
    let mut i = 0;
    while i + 8 <= buf.len() {
        let size = u32::from_be_bytes(buf[i..i + 4].try_into().unwrap()) as usize;
        let name = &buf[i + 4..i + 8];
        if size < 8 || i + size > buf.len() {
            break;
        }
        let payload = &buf[i + 8..i + size];
        if name == kind {
            found.push(payload);
        } else if matches!(name, b"moov" | b"trak" | b"mdia" | b"moof" | b"traf") {
            found.extend(find_boxes(payload, kind));
        }
        i += size;
    }
    found
}

fn video_timescale(init: &[u8]) -> u32 {
    let mdhd = find_boxes(init, b"mdhd")[0];
    let at = if mdhd[0] == 1 { 4 + 16 } else { 4 + 8 };
    u32::from_be_bytes(mdhd[at..at + 4].try_into().unwrap())
}

fn decode_tfdt(tfdt: &[u8]) -> u64 {
    if tfdt[0] == 1 {
        u64::from_be_bytes(tfdt[4..12].try_into().unwrap())
    } else {
        u64::from(u32::from_be_bytes(tfdt[4..8].try_into().unwrap()))
    }
}

struct Rig {
    service: Arc<WatchService>,
    source: SourceRecord,
    probed: ProbedSource,
    data: PathBuf,
}

async fn rig(name: &str) -> Option<Rig> {
    let data = scratch(name);
    let Some(file) = fixture(&data).await else {
        eprintln!("skipping: no usable ffmpeg/libx264 on this machine");
        return None;
    };
    let url = serve_file(file.clone()).await;
    let service = Arc::new(WatchService::new(&data).unwrap());
    service.set_allow_private(true);
    assert!(service.probe().await.is_some());
    let prober = crate::preflight::Prober::for_local_testing();
    let report = prober.probe(&url, &[]).await.unwrap();
    let facts = lanes::SourceFacts::from_container(&report.facts, None);
    let read = prober.read_cue_index(&url, &[], Duration::from_secs(5)).await.unwrap();
    let probed = ProbedSource {
        facts,
        keyframes_ms: Some(read.index.keyframes_ms),
    };
    let size = std::fs::metadata(&file).unwrap().len();
    let source = SourceRecord::new(
        "pb-1".into(),
        url,
        Vec::new(),
        Some("movie.mkv".into()),
        Some(size),
        None,
        None,
        (Some("movie:1".into()), None, None),
    );
    Some(Rig { service, source, probed, data })
}

fn new_session(rig: &Rig, start: f64) -> NewSession {
    let env = Env { ffmpeg: true, locality: Locality::Lan };
    let plan = lanes::plan_lane(&rig.probed.facts, &chrome(), &env, false);
    NewSession {
        source: rig.source.clone().with_facts(&rig.probed.facts),
        plan,
        keyframes_ms: rig.probed.keyframes_ms.clone(),
        start_secs: start,
        meta: SessionMeta { title: "Fixture".into(), media_id: "movie:1".into(), duration_secs: Some(90.0), ..Default::default() },
        owner_principal: "remote:test".into(),
        playback_id: "catch-1".into(),
        audio_channels: rig.probed.facts.main_audio.and_then(|track| track.channels),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cues_grid_remux_seeks_far_on_keyframes_with_absolute_timestamps_then_tears_down() {
    let Some(rig) = rig("remux").await else { return };
    // The Cues grid: a keyframe every 2 s.
    let keyframes = rig.probed.keyframes_ms.clone().unwrap();
    assert_eq!(&keyframes[..3], &[0, 2000, 4000], "{keyframes:?}");
    let session = rig.service.create_session(new_session(&rig, 0.0)).unwrap();
    let Lane::Remux { playlist, audio, .. } = session.lane() else {
        panic!("expected the remux lane, got {:?}", session.lane());
    };
    assert_eq!(playlist, PlaylistKind::Vod);
    assert_eq!(audio, lanes::AudioPlan::Aac { night: false }, "AC-3 becomes stereo AAC for Chrome");
    let main = rig.probed.facts.main_audio.unwrap();
    assert_eq!((main.index, main.channels), (1, Some(6)), "the plan skips the first (commentary) audio track");
    let segments = session.segments().unwrap().to_vec();
    assert_eq!(segments.len(), 45);
    let playlist = hls::vod_playlist(&segments, &session.media_query());
    assert!(playlist.contains("#EXT-X-ENDLIST"));
    assert!(playlist.contains("seg/44.m4s?c="));

    // Generation 1 from the start.
    let init = rig.service.vod_file(&session, None).await.unwrap();
    let init_bytes = std::fs::read(&init).unwrap();
    let timescale = video_timescale(&init_bytes);
    let seg0 = std::fs::read(rig.service.vod_file(&session, Some(0)).await.unwrap()).unwrap();
    let tfdt = find_boxes(&seg0, b"tfdt");
    assert_eq!(tfdt.len(), 2, "video and AAC both have decode times");
    let audio_start = decode_tfdt(tfdt[1]);
    assert!(audio_start < 4800, "AAC starts within 100 ms of zero at 48 kHz: {audio_start}");
    let seg1 = std::fs::read(rig.service.vod_file(&session, Some(1)).await.unwrap()).unwrap();
    let (gen1, dir1, pid1) = session.generation_for_tests().await;
    assert_eq!(gen1, 1);
    assert!(pid1.is_some());
    let t1 = decode_tfdt(find_boxes(&seg1, b"tfdt")[0]) as f64 / f64::from(timescale);
    assert!((t1 - 2.0).abs() < 0.15, "segment 1 starts at {t1}");

    // A far seek: a fresh generation, the old loader discarded, timestamps absolute.
    let seg40 = std::fs::read(rig.service.vod_file(&session, Some(40)).await.unwrap()).unwrap();
    let (gen2, dir2, _) = session.generation_for_tests().await;
    assert_eq!(gen2, 2, "a far seek respawns");
    assert_ne!(dir1, dir2);
    assert!(!dir1.unwrap().exists(), "the old generation's scratch is gone");
    let t40 = decode_tfdt(find_boxes(&seg40, b"tfdt")[0]) as f64 / f64::from(timescale);
    assert!((t40 - 80.0).abs() < 0.15, "segment 40 starts at {t40}");
    let init2 = std::fs::read(rig.service.vod_file(&session, None).await.unwrap()).unwrap();
    assert_eq!(init_bytes, init2, "every generation shares one init segment");
    assert_eq!(rig.service.running_children().await, 1, "one child per session");
    assert!(session.bytes_served() == 0, "the service itself never counts as a viewer");

    // Idle teardown: no media fetched for a minute reaps the child and its scratch.
    session.age_media_for_tests(IDLE_TEARDOWN + Duration::from_secs(1));
    rig.service.reap_once().await;
    assert_eq!(rig.service.running_children().await, 0);
    assert!(!session.dir_for_tests().exists());
    // The record survives: fetching again starts a new generation.
    rig.service.vod_file(&session, Some(44)).await.unwrap();
    assert_eq!(session.generation_for_tests().await.0, 3);

    // Graceful shutdown reaps everything and sweeps the scratch root.
    rig.service.shutdown().await;
    assert_eq!(rig.service.running_children().await, 0);
    assert!(!rig.data.join("watch").exists());
    let _ = std::fs::remove_dir_all(&rig.data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn at_most_two_children_run_brain_wide_and_ending_a_session_frees_its_slot() {
    let Some(rig) = rig("limits").await else { return };
    let a = rig.service.create_session(new_session(&rig, 0.0)).unwrap();
    let b = rig.service.create_session(new_session(&rig, 0.0)).unwrap();
    let c = rig.service.create_session(new_session(&rig, 0.0)).unwrap();
    rig.service.vod_file(&a, None).await.unwrap();
    rig.service.vod_file(&b, None).await.unwrap();
    assert_eq!(rig.service.running_children().await, 2);
    assert_eq!(rig.service.vod_file(&c, None).await, Err(WatchError::Busy), "a third remux waits for a slot");
    assert!(rig.service.end_session(&a.sid).await);
    assert!(rig.service.session(&a.sid).is_none());
    rig.service.vod_file(&c, None).await.unwrap();
    assert_eq!(rig.service.running_children().await, 2);
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_cues_falls_back_to_an_honest_growing_playlist_from_the_catch_point() {
    let Some(rig) = rig("event").await else { return };
    let mut new = new_session(&rig, 6.0);
    new.keyframes_ms = None;
    let session = rig.service.create_session(new).unwrap();
    assert!(matches!(session.lane(), Lane::Remux { playlist: PlaylistKind::Event, .. }));
    assert_eq!(session.wire().offset_secs, 6.0);
    let (generation, dir) = rig.service.event_dir(&session).await.unwrap();
    let raw = tokio::fs::read_to_string(dir.join("index.m3u8")).await.unwrap();
    let rewritten = hls::rewrite_event_playlist(&raw, generation, &session.media_query());
    assert!(rewritten.contains(&format!("ev/{generation}/init.mp4?c=")), "{rewritten}");
    assert!(!rewritten.contains(&rig.data.display().to_string()), "scratch paths never leak");
    let init = rig.service.event_file(&session, generation, None).await.unwrap();
    assert!(regular_file(&init));
    assert_eq!(rig.service.event_file(&session, generation + 1, Some(0)).await, Err(WatchError::NotFound));
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

#[test]
fn source_debug_never_prints_the_upstream() {
    let record = SourceRecord::new(
        "pb".into(),
        "https://cdn.example/dl/SECRET-TOKEN/movie.mkv".into(),
        vec![("authorization".into(), "Bearer SECRET".into())],
        None,
        None,
        None,
        None,
        (None, None, None),
    );
    let debug = format!("{record:?}");
    assert!(!debug.contains("SECRET"), "{debug}");
}

/// Scratch reads walk root → session → generation → file with `openat`, every step
/// `O_NOFOLLOW`: a symlinked generation or session directory, file or playlist is refused.
#[cfg(unix)]
#[tokio::test]
async fn scratch_reads_are_anchored_and_refuse_every_planted_link() {
    use std::os::unix::fs::symlink;
    let root = scratch("anchored");
    let generation = root.join("sid1").join("gen-1");
    std::fs::create_dir_all(&generation).unwrap();
    std::fs::write(generation.join("0.m4s"), b"seg").unwrap();
    std::fs::write(generation.join("index.m3u8"), b"#EXTM3U\n").unwrap();
    assert_eq!(read_scratch(generation.join("0.m4s")).await.unwrap(), b"seg");
    assert_eq!(read_scratch(generation.join("index.m3u8")).await.unwrap(), b"#EXTM3U\n");
    // A planted file and a planted playlist.
    let outside = root.join("outside.txt");
    std::fs::write(&outside, b"secret").unwrap();
    symlink(&outside, generation.join("7.m4s")).unwrap();
    assert!(read_scratch(generation.join("7.m4s")).await.is_err());
    std::fs::remove_file(generation.join("index.m3u8")).unwrap();
    symlink(&outside, generation.join("index.m3u8")).unwrap();
    assert!(read_scratch(generation.join("index.m3u8")).await.is_err(), "a linked playlist is refused");
    // A symlinked generation directory (pointing at real files) is refused too.
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("0.m4s"), b"planted").unwrap();
    symlink(&elsewhere, root.join("sid1").join("gen-2")).unwrap();
    assert!(read_scratch(root.join("sid1").join("gen-2").join("0.m4s")).await.is_err());
    // And a symlinked session directory.
    symlink(root.join("sid1"), root.join("sid2")).unwrap();
    assert!(read_scratch(root.join("sid2").join("gen-1").join("0.m4s")).await.is_err());
    // Names that are not a single component never reach the filesystem.
    assert!(read_scratch(generation.join("..")).await.is_err());
    let _ = std::fs::remove_dir_all(&root);
}

// ------------------------------------------------------------ supervision (fake ffmpeg)

/// A fake `ffmpeg`: a shell script standing in for the real binary, so supervision paths
/// (exits at once, stalls, writes an event playlist) are fast and deterministic.
#[cfg(unix)]
struct Fake {
    service: Arc<WatchService>,
    data: PathBuf,
    log: PathBuf,
}

#[cfg(unix)]
fn fake(name: &str, body: &str) -> Fake {
    use std::os::unix::fs::PermissionsExt;
    let data = scratch(name);
    let log = data.join("spawns.log");
    let script = data.join("ffmpeg");
    std::fs::write(&script, format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", log.display())).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let service = Arc::new(WatchService::new(&data).unwrap());
    service.set_allow_private(true);
    service.set_ffmpeg_for_tests(Some(FfmpegInfo { path: script, version: "fake".into() }));
    service.set_startup_deadline_for_tests(Duration::from_millis(600));
    Fake { service, data, log }
}

#[cfg(unix)]
impl Fake {
    fn spawns(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    fn session(&self, playlist: PlaylistKind, start: f64) -> Arc<Session> {
        let source = SourceRecord::new("pb-fake".into(), "http://127.0.0.1:9/m.mkv".into(), Vec::new(), Some("m.mkv".into()), None, None, None, (None, None, None));
        let plan = LanePlan {
            lane: Lane::Remux {
                video: lanes::VideoCopy { tag_hvc1: false, strip_dv: false },
                audio: lanes::AudioPlan::Aac { night: false },
                playlist,
            },
            truth: "Same print · Stereo for headphones".into(),
            print: String::new(),
            mime: Some("video/mp4; codecs=\"avc1.64001f,mp4a.40.2\"".into()),
        };
        self.service
            .create_session(NewSession {
                source,
                plan,
                keyframes_ms: (playlist == PlaylistKind::Vod).then(|| (0..45).map(|i| i * 2000).collect()),
                start_secs: start,
                meta: SessionMeta { title: "Fake".into(), media_id: "movie:1".into(), duration_secs: Some(90.0), ..Default::default() },
                owner_principal: "remote:test".into(),
                playback_id: "catch-fake".into(),
                audio_channels: Some(2),
            })
            .unwrap()
    }

    /// Every slot free again, no child running, no generation scratch left.
    async fn assert_clean(&self, session: &Session) {
        assert_eq!(self.service.running_children().await, 0, "no child left running");
        assert_eq!(self.service.permits.available_permits(), supervisor::MAX_FFMPEG, "every slot is free");
        let (_, dir, pid) = session.generation_for_tests().await;
        assert!(dir.is_none() && pid.is_none(), "the slot is cleared");
        let leftovers = std::fs::read_dir(session.dir_for_tests()).map(|d| d.count()).unwrap_or(0);
        assert_eq!(leftovers, 0, "no generation scratch is left behind");
    }
}

/// Writes an event playlist (and its first segment) into the generation, then idles.
#[cfg(unix)]
const EVENT_FFMPEG: &str = r#"for last; do :; done
d=$(dirname "$last")
printf 'i' > "$d/init.mp4"
printf 's' > "$d/0.m4s"
printf '#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI="init.mp4"\n#EXTINF:4.0,\n0.m4s\n' > "$last"
exec sleep 30"#;

#[cfg(unix)]
#[tokio::test]
async fn an_exited_event_generation_only_serves_a_finished_playlist() {
    let script = EVENT_FFMPEG.replace("exec sleep 30", "exit 1");
    let rig = fake("failed-event", &script);
    let session = rig.session(PlaylistKind::Event, 0.0);
    let _ = rig.service.event_playlist(&session).await;
    let (_, dir, _) = session.generation_for_tests().await;
    assert!(dir.unwrap().join("index.m3u8").is_file());
    tokio::time::timeout(Duration::from_secs(1), async {
        while rig.service.running_children().await != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(rig.service.event_playlist(&session).await, Err(WatchError::Failed));
    assert_eq!(rig.service.permits.available_permits(), supervisor::MAX_FFMPEG);
    session.age_media_for_tests(IDLE_TEARDOWN + Duration::from_secs(1));
    rig.service.reap_once().await;
    rig.service.reap_once().await;
    assert_eq!(rig.service.event_playlist(&session).await, Err(WatchError::Failed));
    assert_eq!(rig.spawns().len(), 1);
    rig.service.reposition(&session, Some(12.0)).await;
    assert_eq!(rig.service.event_playlist(&session).await, Err(WatchError::Failed));
    assert_eq!(rig.spawns().len(), 2);
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);

    let script = EVENT_FFMPEG.replace("exec sleep 30", r#"printf '#EXT-X-ENDLIST\n' >> "$last""#);
    let rig = fake("finished-event", &script);
    let session = rig.session(PlaylistKind::Event, 0.0);
    let (_, raw) = rig.service.event_playlist(&session).await.unwrap();
    assert!(raw.lines().any(|line| line == "#EXT-X-ENDLIST"));
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

#[test]
fn verified_container_owns_original_file_content_type() {
    let source = SourceRecord::new(
        "extensionless".into(), "https://example.test/download?id=234".into(), Vec::new(), None,
        None, None, None, (None, None, None),
    );
    let mp4 = source.clone().with_facts(&lanes::SourceFacts { container: Container::Mp4, verified: true, ..Default::default() });
    assert_eq!(mp4.content_type(), "video/mp4");
    assert_eq!(mp4.demuxer(), "mov");
    let mkv = source.with_facts(&lanes::SourceFacts { container: Container::Mkv, verified: true, ..Default::default() });
    assert_eq!(mkv.content_type(), "video/x-matroska");
    assert_eq!(mkv.demuxer(), "matroska");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ffmpeg_that_exits_at_once_fails_fast_without_looping_or_leaking() {
    let rig = fake("exits", "exit 1");
    for playlist in [PlaylistKind::Event, PlaylistKind::Vod] {
        let session = rig.session(playlist, 0.0);
        let started = std::time::Instant::now();
        let result = match playlist {
            PlaylistKind::Event => rig.service.event_dir(&session).await.map(|_| ()),
            PlaylistKind::Vod => rig.service.vod_file(&session, Some(3)).await.map(|_| ()),
        };
        assert_eq!(result, Err(WatchError::Failed), "{playlist:?}");
        assert!(started.elapsed() < Duration::from_secs(3), "no respawn loop: {:?}", started.elapsed());
        rig.assert_clean(&session).await;
    }
    assert_eq!(rig.spawns().len(), 2, "one fresh child per request, never more");
    // A binary that cannot even start: the request fails and its scratch is removed.
    let missing = Arc::new(WatchService::new(&rig.data.join("other")).unwrap());
    missing.set_ffmpeg_for_tests(Some(FfmpegInfo { path: rig.data.join("no-such-ffmpeg"), version: "x".into() }));
    let unstartable = Fake { service: missing.clone(), data: rig.data.clone(), log: rig.log.clone() };
    let session = unstartable.session(PlaylistKind::Event, 0.0);
    assert_eq!(missing.event_dir(&session).await.map(|_| ()), Err(WatchError::Failed));
    unstartable.assert_clean(&session).await;
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_ffmpeg_hits_one_bounded_deadline_is_killed_and_frees_its_slot() {
    let rig = fake("stalls", "exec sleep 30");
    let deadline = Duration::from_millis(600);
    for playlist in [PlaylistKind::Event, PlaylistKind::Vod] {
        let session = rig.session(playlist, 0.0);
        for attempt in 0..2 {
            let started = std::time::Instant::now();
            let result = match playlist {
                PlaylistKind::Event => rig.service.event_dir(&session).await.map(|_| ()),
                PlaylistKind::Vod => rig.service.vod_file(&session, None).await.map(|_| ()),
            };
            let took = started.elapsed();
            assert_eq!(result, Err(WatchError::Timeout), "{playlist:?} attempt {attempt}");
            // The next request starts clean: it waits its own deadline, never an instant timeout.
            assert!(took >= deadline, "{playlist:?} attempt {attempt} timed out early: {took:?}");
            assert!(took < deadline + Duration::from_secs(4), "{playlist:?} attempt {attempt} overran: {took:?}");
            rig.assert_clean(&session).await;
        }
    }
    assert_eq!(rig.spawns().len(), 4, "one child per request");
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evicted_session_takes_its_child_and_scratch_with_it() {
    let rig = fake("evict", EVENT_FFMPEG);
    let first = rig.session(PlaylistKind::Event, 0.0);
    rig.service.event_dir(&first).await.unwrap();
    assert!(first.dir_for_tests().exists());
    let mut rest = Vec::new();
    for _ in 0..MAX_SESSIONS {
        rest.push(rig.session(PlaylistKind::Event, 0.0));
    }
    assert!(rig.service.session(&first.sid).is_none(), "the least recently seen session was evicted");
    let gone = async {
        while first.dir_for_tests().exists() || rig.service.permits.available_permits() != supervisor::MAX_FFMPEG {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), gone).await.expect("eviction cleans up");
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

/// Sleep timer: the bedside player pauses for an hour. Idle teardown parks the session;
/// the player's playlist polls get the last snapshot and never wake ffmpeg. Resuming at the
/// viewer's place restarts there, with the playlist zero mapped to that title time.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parked_event_session_never_respawns_on_polls_and_resumes_at_the_viewer() {
    let rig = fake("parked", EVENT_FFMPEG);
    let session = rig.session(PlaylistKind::Event, 6.0);
    assert_eq!(session.offset_secs(), 6.0, "the playlist zero is the catch point before any spawn");
    let (generation, raw) = rig.service.event_playlist(&session).await.unwrap();
    assert!(raw.contains("0.m4s"));
    assert_eq!(rig.spawns().len(), 1);
    assert!(rig.spawns()[0].contains("-ss 6.000"));

    session.age_media_for_tests(IDLE_TEARDOWN + Duration::from_secs(1));
    rig.service.reap_once().await;
    assert!(session.parked());
    assert_eq!(rig.service.running_children().await, 0);
    for _ in 0..3 {
        let (snap_generation, snapshot) = rig.service.event_playlist(&session).await.unwrap();
        assert_eq!((snap_generation, snapshot.as_str()), (generation, raw.as_str()), "the snapshot, unchanged");
    }
    assert_eq!(rig.spawns().len(), 1, "polling a parked session never respawns ffmpeg");
    assert_eq!(rig.service.running_children().await, 0);

    let rev = session.revision();
    rig.service.reposition(&session, Some(42.0)).await;
    assert!(!session.parked());
    assert_eq!(session.start_secs(), 42.0);
    assert_eq!(session.offset_secs(), 42.0);
    assert_eq!(session.wire().offset_secs, 42.0);
    assert!(session.revision() > rev, "new URIs, so no player mixes the two timelines");
    rig.service.event_playlist(&session).await.unwrap();
    assert_eq!(rig.spawns().len(), 2);
    assert!(rig.spawns()[1].contains("-ss 42.000"), "{}", rig.spawns()[1]);
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_night_mix_restarts_an_event_session_at_the_viewers_place() {
    let rig = fake("night", EVENT_FFMPEG);
    let session = rig.session(PlaylistKind::Event, 12.0);
    rig.service.event_playlist(&session).await.unwrap();
    assert!(rig.spawns()[0].contains("-ss 12.000"));
    assert!(rig.service.set_night_mix(&session, true, Some(30.0)).await);
    assert_eq!(session.start_secs(), 30.0);
    assert_eq!(session.offset_secs(), 30.0);
    assert_eq!(rig.service.running_children().await, 0, "the old mix stopped");
    let wire = session.wire();
    assert!(wire.night_mix);
    assert_eq!(wire.offset_secs, 30.0);
    rig.service.event_playlist(&session).await.unwrap();
    let respawn = &rig.spawns()[1];
    assert!(respawn.contains("-ss 30.000") && respawn.contains("-af"), "{respawn}");
    // Unchanged mix: nothing restarts.
    assert!(!rig.service.set_night_mix(&session, true, Some(31.0)).await);
    assert_eq!(session.start_secs(), 30.0);
    // Past the end is clamped inside the title.
    rig.service.reposition(&session, Some(500.0)).await;
    assert_eq!(session.start_secs(), 89.0);
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

/// Writes the init segment and never a media segment.
#[cfg(unix)]
const INIT_ONLY_FFMPEG: &str = r#"for last; do :; done
d=$(dirname "$last")
printf 'i' > "$d/init.mp4"
exec sleep 30"#;

#[cfg(unix)]
fn generation_dirs(session: &Session) -> Vec<String> {
    std::fs::read_dir(session.dir_for_tests())
        .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default()
}

/// A VOD child that writes `init.mp4` but never a media segment is not a live generation:
/// the request that started it times out on its own deadline and takes it along (killed,
/// reaped, scratch removed). One a cancelled request abandoned is discarded by the next
/// request once its deadline passes, and that request runs on a clock of its own.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_init_only_vod_generation_dies_with_its_deadline_even_when_abandoned() {
    let rig = fake("init-only", INIT_ONLY_FFMPEG);
    let deadline = Duration::from_millis(600);
    let session = rig.session(PlaylistKind::Vod, 0.0);
    let started = std::time::Instant::now();
    assert_eq!(rig.service.vod_file(&session, None).await, Err(WatchError::Timeout));
    assert!(started.elapsed() < deadline + Duration::from_millis(500), "{:?}", started.elapsed());
    rig.assert_clean(&session).await;

    // A request cancelled mid-wait leaves its generation behind…
    let abandoned = {
        let service = rig.service.clone();
        let session = session.clone();
        tokio::spawn(async move { service.vod_file(&session, None).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    abandoned.abort();
    let _ = abandoned.await;
    assert_eq!(rig.service.running_children().await, 1, "the abandoned child still runs");
    // …and once that generation is past its deadline, the next request discards it and
    // waits a full deadline of its own (never an instant timeout off the old clock).
    tokio::time::sleep(deadline).await;
    let started = std::time::Instant::now();
    assert_eq!(rig.service.vod_file(&session, Some(2)).await, Err(WatchError::Timeout));
    let took = started.elapsed();
    assert!(took >= deadline && took < deadline + Duration::from_millis(500), "{took:?}");
    rig.assert_clean(&session).await;
    assert_eq!(rig.spawns().len(), 3, "one child per request");
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

/// A child that only gets its slot late runs on the request's deadline, never a fresh one
/// from its own spawn; and a request whose slots never free answers busy inside its
/// deadline rather than after the full slot wait.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_spawn_is_bounded_by_the_request_deadline() {
    let rig = fake("late", "exec sleep 30");
    let deadline = Duration::from_millis(600);
    for playlist in [PlaylistKind::Vod, PlaylistKind::Event] {
        let session = rig.session(playlist, 0.0);
        let held = rig.service.permits.clone().acquire_many_owned(supervisor::MAX_FFMPEG as u32).await.unwrap();
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(450)).await;
            drop(held);
        });
        let started = std::time::Instant::now();
        let result = match playlist {
            PlaylistKind::Event => rig.service.event_dir(&session).await.map(|_| ()),
            PlaylistKind::Vod => rig.service.vod_file(&session, Some(4)).await.map(|_| ()),
        };
        let took = started.elapsed();
        release.await.unwrap();
        assert_eq!(result, Err(WatchError::Timeout), "{playlist:?}");
        assert!(took >= deadline, "{playlist:?} {took:?}");
        assert!(took < deadline + Duration::from_millis(350), "{playlist:?}: the late child got a fresh deadline: {took:?}");
        rig.assert_clean(&session).await;

        let held = rig.service.permits.clone().acquire_many_owned(supervisor::MAX_FFMPEG as u32).await.unwrap();
        let started = std::time::Instant::now();
        let result = match playlist {
            PlaylistKind::Event => rig.service.event_dir(&session).await.map(|_| ()),
            PlaylistKind::Vod => rig.service.vod_file(&session, Some(4)).await.map(|_| ()),
        };
        let took = started.elapsed();
        drop(held);
        assert_eq!(result, Err(WatchError::Busy), "{playlist:?}");
        assert!(took < deadline + Duration::from_millis(350), "{playlist:?}: the slot wait outlived the deadline: {took:?}");
        rig.assert_clean(&session).await;
    }
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

/// A request cancelled while its child waits for a slot leaves no `gen-*` directory.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_cancelled_during_spawn_leaves_no_scratch() {
    let rig = fake("cancel-spawn", "exec sleep 30");
    let session = rig.session(PlaylistKind::Vod, 0.0);
    let held = rig.service.permits.clone().acquire_many_owned(supervisor::MAX_FFMPEG as u32).await.unwrap();
    let pending = {
        let service = rig.service.clone();
        let session = session.clone();
        tokio::spawn(async move { service.vod_file(&session, Some(1)).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(generation_dirs(&session), vec!["gen-1".to_string()], "the generation's scratch exists while it waits");
    pending.abort();
    let _ = pending.await;
    drop(held);
    assert!(generation_dirs(&session).is_empty(), "cancelling removed it: {:?}", generation_dirs(&session));
    rig.assert_clean(&session).await;
    assert!(rig.spawns().is_empty(), "nothing ever ran");
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

/// The reaper parks under the slot lock and a poll checks the park under it: a poll queued
/// behind the teardown answers the snapshot and never respawns ffmpeg.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_poll_racing_idle_teardown_sees_the_park_and_never_respawns() {
    let rig = fake("park-race", EVENT_FFMPEG);
    let session = rig.session(PlaylistKind::Event, 0.0);
    let (generation, raw) = rig.service.event_playlist(&session).await.unwrap();
    assert_eq!(rig.spawns().len(), 1);
    session.age_media_for_tests(IDLE_TEARDOWN + Duration::from_secs(1));

    // Hold the slot so the reaper and then the poll queue on it, in that order.
    let held = session.slot.lock().await;
    let reaper = {
        let service = rig.service.clone();
        tokio::spawn(async move { service.reap_once().await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let poll = {
        let service = rig.service.clone();
        let session = session.clone();
        tokio::spawn(async move { service.event_playlist(&session).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!session.parked(), "nothing parked yet");
    drop(held);
    reaper.await.unwrap();
    let (snap_generation, snapshot) = poll.await.unwrap().unwrap();
    assert!(session.parked());
    assert_eq!((snap_generation, snapshot.as_str()), (generation, raw.as_str()), "the poll got the snapshot");
    assert_eq!(rig.spawns().len(), 1, "the racing poll never respawned ffmpeg");
    rig.assert_clean(&session).await;
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

/// A night-mix change with a position that is no real place in the title (negative, NaN)
/// still changes the mix — new revision, old generation stopped — at the session's start.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_night_mix_change_ignores_a_negative_position() {
    let rig = fake("night-negative", EVENT_FFMPEG);
    let session = rig.session(PlaylistKind::Event, 12.0);
    rig.service.event_playlist(&session).await.unwrap();
    for (night, bad) in [(true, -5.0), (false, f64::NAN)] {
        let rev = session.revision();
        assert!(rig.service.set_night_mix(&session, night, Some(bad)).await);
        assert!(session.revision() > rev, "new URIs for the new mix ({bad})");
        assert_eq!(rig.service.running_children().await, 0, "the old mix stopped ({bad})");
        assert_eq!(session.start_secs(), 12.0, "never moved to {bad}");
        rig.service.event_playlist(&session).await.unwrap();
        let spawned = rig.spawns().last().cloned().unwrap();
        assert!(spawned.contains("-ss 12.000"), "{spawned}");
    }
    // Reposition ignores it too.
    rig.service.reposition(&session, Some(-1.0)).await;
    assert_eq!(session.start_secs(), 12.0);
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}
