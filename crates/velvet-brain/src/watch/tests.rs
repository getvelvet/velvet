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
    let dir = std::env::temp_dir().join(format!(
        "velvet-watch-test-{name}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn a_corrected_gather_cannot_publish_before_old_browser_writers_retire() {
    let (_dir, state) = crate::season::radar::tests::brain().await;
    let watch = &state.watch;
    let title = "al:70001";
    let changes = state
        .db
        .radar_inventory_changes(&[title.to_owned()])
        .await
        .unwrap();
    let stale = watch.begin_candidates(title);
    let other = watch.begin_candidates("al:70002");
    watch.retire_numbering(&changes, || {
        state.prefetch.clear_inventory(&changes);
        // Exactly where a second worker could previously publish the
        // regathered E15, succeed, and immediately lose the selection.
        assert!(matches!(
            watch.candidates.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
    });
    let publish = |write| {
        watch.publish_candidates(
            write,
            Some(1),
            Some(2),
            "Story",
            velvet_proto::MediaKind::Anime,
            &[],
        )
    };
    assert!(!publish(stale));
    assert!(publish(other));
    assert!(publish(watch.begin_candidates(title)));
}

/// 90 s of 24 fps H.264 (a keyframe every 2 s), with commentary before the main 5.1 AC-3.
/// Longer than `ffmpeg`'s 36 s read burst, so generations really run at real time.
async fn fixture(dir: &Path) -> Option<PathBuf> {
    let info = supervisor::probe_ffmpeg().await.ok()?;
    let out = dir.join("fixture.mkv");
    let status = tokio::process::Command::new(&info.path)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=24",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "90",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "1:a",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "48",
            "-keyint_min",
            "48",
            "-sc_threshold",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-c:a:0",
            "aac",
            "-ac:a:0",
            "1",
            "-metadata:s:a:0",
            "title=Commentary",
            "-disposition:a:0",
            "default+comment",
            "-metadata:s:a:0",
            "language=ita",
            "-c:a:1",
            "ac3",
            "-ac:a:1",
            "6",
            "-b:a:1",
            "192k",
            "-disposition:a:1",
            "default",
            "-metadata:s:a:1",
            "language=eng",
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
        let range =
            match proxy::parse_range(headers.get(header::RANGE).and_then(|v| v.to_str().ok())) {
                Ok(range) => range,
                Err(_) => return StatusCode::RANGE_NOT_SATISFIABLE.into_response(),
            };
        let (start, end) = match range {
            ByteRange::Full => {
                return (
                    StatusCode::OK,
                    [(header::ACCEPT_RANGES, "bytes".to_string())],
                    bytes,
                )
                    .into_response();
            }
            ByteRange::From(a) => (a, total - 1),
            ByteRange::Span(a, b) => (a, b.min(total - 1)),
            ByteRange::Suffix(n) => (total.saturating_sub(n), total - 1),
        };
        if start >= total {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total}"))],
            )
                .into_response();
        }
        let body = bytes[start as usize..=end as usize].to_vec();
        (
            StatusCode::PARTIAL_CONTENT,
            [
                (
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{total}"),
                ),
                (header::ACCEPT_RANGES, "bytes".to_string()),
            ],
            body,
        )
            .into_response()
    }
    let app = Router::new()
        .route("/movie.mkv", get(file))
        .with_state(Arc::new(path));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/movie.mkv")
}

fn chrome() -> ScreenCaps {
    ScreenCaps {
        mse: true,
        audio_decode: vec!["aac".into(), "opus".into()],
        max_height: Some(1080),
        ..Default::default()
    }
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
    assert!(service.probe().await.is_ok());
    let prober = crate::preflight::Prober::for_local_testing();
    let report = prober.probe(&url, &[]).await.unwrap();
    let facts = lanes::SourceFacts::from_container(&report.facts, None);
    let read = prober
        .read_cue_index(&url, &[], Duration::from_secs(5))
        .await
        .unwrap();
    let cue_index = Arc::new(read.index);
    let probed = ProbedSource {
        facts,
        keyframes_ms: Some(cue_index.keyframes_ms.clone()),
        cue_index: Some(cue_index),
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
    Some(Rig {
        service,
        source,
        probed,
        data,
    })
}

fn new_session(rig: &Rig, start: f64) -> NewSession {
    let env = Env {
        ffmpeg: true,
        locality: Locality::Lan,
    };
    let plan = lanes::plan_lane(&rig.probed.facts, &chrome(), &env, false);
    NewSession {
        source: rig.source.clone().with_facts(&rig.probed.facts),
        plan,
        keyframes_ms: rig.probed.keyframes_ms.clone(),
        cue_index: rig.probed.cue_index.clone(),
        start_secs: start,
        meta: SessionMeta {
            title: "Fixture".into(),
            media_id: "movie:1".into(),
            duration_secs: Some(90.0),
            ..Default::default()
        },
        owner_principal: "remote:test".into(),
        playback_id: "catch-1".into(),
        audio_channels: rig.probed.facts.main_audio.and_then(|track| track.channels),
        debrid_lease: None,
        addon_hold: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cues_grid_remux_seeks_far_on_keyframes_with_absolute_timestamps_then_tears_down() {
    let Some(rig) = rig("remux").await else {
        return;
    };
    // The Cues grid: a keyframe every 2 s.
    let keyframes = rig.probed.keyframes_ms.clone().unwrap();
    assert_eq!(&keyframes[..3], &[0, 2000, 4000], "{keyframes:?}");
    let session = rig.service.create_session(new_session(&rig, 0.0)).unwrap();
    let Lane::Remux {
        playlist, audio, ..
    } = session.lane()
    else {
        panic!("expected the remux lane, got {:?}", session.lane());
    };
    assert_eq!(playlist, PlaylistKind::Vod);
    assert_eq!(
        audio,
        lanes::AudioPlan::Aac { night: false },
        "AC-3 becomes stereo AAC for Chrome"
    );
    let main = rig.probed.facts.main_audio.unwrap();
    assert_eq!(
        (main.index, main.channels),
        (1, Some(6)),
        "the plan skips the first (commentary) audio track"
    );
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
    assert!(
        audio_start < 4800,
        "AAC starts within 100 ms of zero at 48 kHz: {audio_start}"
    );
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
    assert!(
        !dir1.unwrap().exists(),
        "the old generation's scratch is gone"
    );
    let t40 = decode_tfdt(find_boxes(&seg40, b"tfdt")[0]) as f64 / f64::from(timescale);
    assert!((t40 - 80.0).abs() < 0.15, "segment 40 starts at {t40}");
    let init2 = std::fs::read(rig.service.vod_file(&session, None).await.unwrap()).unwrap();
    assert_eq!(
        init_bytes, init2,
        "every generation shares one init segment"
    );
    // Only ten seconds remain after this seek. FFmpeg can finish them in
    // its initial burst before we read the init segment. The session must
    // use at most one slot and serve the whole tail from generation 2.
    assert!(
        rig.service.permits.available_permits() >= supervisor::MAX_FFMPEG - 1,
        "one child per session"
    );
    for n in 41..segments.len() {
        let file = rig.service.vod_file(&session, Some(n)).await.unwrap();
        let bytes = std::fs::read(file).unwrap();
        let start = decode_tfdt(find_boxes(&bytes, b"tfdt")[0]) as f64 / f64::from(timescale);
        assert!(
            (start - 2.0 * n as f64).abs() < 0.15,
            "segment {n} starts at {start}"
        );
    }
    assert_eq!(session.generation_for_tests().await.0, gen2);
    assert!(
        session.bytes_served() == 0,
        "the service itself never counts as a viewer"
    );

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
    let Some(rig) = rig("limits").await else {
        return;
    };
    let a = rig.service.create_session(new_session(&rig, 0.0)).unwrap();
    let b = rig.service.create_session(new_session(&rig, 0.0)).unwrap();
    let c = rig.service.create_session(new_session(&rig, 0.0)).unwrap();
    rig.service.vod_file(&a, None).await.unwrap();
    rig.service.vod_file(&b, None).await.unwrap();
    assert_eq!(rig.service.running_children().await, 2);
    // Two remuxes that are keeping up do not stop subtitles from being timed. One that has
    // produced nothing does, and so does one its viewer has caught up with.
    assert!(!rig.service.speech.held_back());
    for (started, polls, yields) in [(true, 10, false), (true, 60, true), (false, 0, true)] {
        let mut held = None;
        rig.service.yield_sampling(&mut held, started, polls);
        assert_eq!(rig.service.speech.held_back(), yields);
    }
    assert!(!rig.service.speech.held_back());
    assert_eq!(
        rig.service.vod_file(&c, None).await,
        Err(WatchError::Busy),
        "a third remux waits for a slot"
    );
    assert!(rig.service.end_session(&a.sid).await);
    assert!(rig.service.session(&a.sid).is_none());
    rig.service.vod_file(&c, None).await.unwrap();
    assert_eq!(rig.service.running_children().await, 2);
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_cues_falls_back_to_an_honest_growing_playlist_from_the_catch_point() {
    let Some(rig) = rig("event").await else {
        return;
    };
    let mut new = new_session(&rig, 6.0);
    new.keyframes_ms = None;
    let session = rig.service.create_session(new).unwrap();
    assert!(matches!(
        session.lane(),
        Lane::Remux {
            playlist: PlaylistKind::Event,
            ..
        }
    ));
    assert_eq!(session.wire().offset_secs, 6.0);
    let (generation, dir) = rig.service.event_dir(&session).await.unwrap();
    let raw = tokio::fs::read_to_string(dir.join("index.m3u8"))
        .await
        .unwrap();
    let rewritten = hls::rewrite_event_playlist(&raw, generation, &session.media_query());
    assert!(
        rewritten.contains(&format!("ev/{generation}/init.mp4?c=")),
        "{rewritten}"
    );
    assert!(
        !rewritten.contains(&rig.data.display().to_string()),
        "scratch paths never leak"
    );
    let init = rig
        .service
        .event_file(&session, generation, None)
        .await
        .unwrap();
    assert!(regular_file(&init));
    assert_eq!(
        rig.service
            .event_file(&session, generation + 1, Some(0))
            .await,
        Err(WatchError::NotFound)
    );
    let audio_language = |init: &Path| {
        let bytes = std::fs::read(init).unwrap();
        let track = find_boxes(&bytes, b"mdhd")[1];
        let at = if track[0] == 1 { 32 } else { 20 };
        let packed = u16::from_be_bytes(track[at..at + 2].try_into().unwrap());
        [(packed >> 10) & 31, (packed >> 5) & 31, packed & 31].map(|c| c as u8 + b'`')
    };
    assert_eq!(&audio_language(&init), b"eng");
    assert!(
        rig.service
            .set_audio(&session, None, Some(0), Some(12.0))
            .await
            .unwrap()
    );
    let (restarted, _) = rig.service.event_dir(&session).await.unwrap();
    assert_ne!(restarted, generation);
    let init = rig
        .service
        .event_file(&session, restarted, None)
        .await
        .unwrap();
    assert_eq!(
        &audio_language(&init),
        b"ita",
        "the new fMP4 carries the selected source track"
    );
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
    assert_eq!(
        read_scratch(generation.join("0.m4s")).await.unwrap(),
        b"seg"
    );
    assert_eq!(
        read_scratch(generation.join("index.m3u8")).await.unwrap(),
        b"#EXTM3U\n"
    );
    // A planted file and a planted playlist.
    let outside = root.join("outside.txt");
    std::fs::write(&outside, b"secret").unwrap();
    symlink(&outside, generation.join("7.m4s")).unwrap();
    assert!(read_scratch(generation.join("7.m4s")).await.is_err());
    std::fs::remove_file(generation.join("index.m3u8")).unwrap();
    symlink(&outside, generation.join("index.m3u8")).unwrap();
    assert!(
        read_scratch(generation.join("index.m3u8")).await.is_err(),
        "a linked playlist is refused"
    );
    // A symlinked generation directory (pointing at real files) is refused too.
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("0.m4s"), b"planted").unwrap();
    symlink(&elsewhere, root.join("sid1").join("gen-2")).unwrap();
    assert!(
        read_scratch(root.join("sid1").join("gen-2").join("0.m4s"))
            .await
            .is_err()
    );
    // And a symlinked session directory.
    symlink(root.join("sid1"), root.join("sid2")).unwrap();
    assert!(
        read_scratch(root.join("sid2").join("gen-1").join("0.m4s"))
            .await
            .is_err()
    );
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
    std::fs::write(
        &script,
        format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", log.display()),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let service = Arc::new(WatchService::new(&data).unwrap());
    service.set_allow_private(true);
    service.set_ffmpeg_for_tests(Some(FfmpegInfo {
        path: script,
        version: "fake".into(),
        supports_readrate_initial_burst: true,
    }));
    service.set_startup_deadline_for_tests(Duration::from_millis(600));
    Fake { service, data, log }
}

#[cfg(unix)]
impl Fake {
    fn spawns(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn session(&self, playlist: PlaylistKind, start: f64) -> Arc<Session> {
        let source = SourceRecord::new(
            "pb-fake".into(),
            "http://127.0.0.1:9/m.mkv".into(),
            Vec::new(),
            Some("m.mkv".into()),
            None,
            None,
            None,
            (None, None, None),
        );
        let plan = LanePlan {
            lane: Lane::Remux {
                video: lanes::VideoCopy {
                    tag_hvc1: false,
                    strip_dv: false,
                },
                audio: lanes::AudioPlan::Aac { night: false },
                playlist,
            },
            handoff_reason: None,
            truth: "Same print · Stereo for headphones".into(),
            print: String::new(),
            mime: Some("video/mp4; codecs=\"avc1.64001f,mp4a.40.2\"".into()),
        };
        self.service
            .create_session(NewSession {
                source,
                plan,
                keyframes_ms: (playlist == PlaylistKind::Vod)
                    .then(|| (0..45).map(|i| i * 2000).collect()),
                cue_index: None,
                start_secs: start,
                meta: SessionMeta {
                    title: "Fake".into(),
                    media_id: "movie:1".into(),
                    duration_secs: Some(90.0),
                    ..Default::default()
                },
                owner_principal: "remote:test".into(),
                playback_id: "catch-fake".into(),
                audio_channels: Some(2),
                debrid_lease: None,
                addon_hold: None,
            })
            .unwrap()
    }

    /// Every slot free again, no child running, no generation scratch left.
    async fn assert_clean(&self, session: &Session) {
        assert_eq!(
            self.service.running_children().await,
            0,
            "no child left running"
        );
        assert_eq!(
            self.service.permits.available_permits(),
            supervisor::MAX_FFMPEG,
            "every slot is free"
        );
        let (_, dir, pid) = session.generation_for_tests().await;
        assert!(dir.is_none() && pid.is_none(), "the slot is cleared");
        let leftovers = std::fs::read_dir(session.dir_for_tests())
            .map(|d| d.count())
            .unwrap_or(0);
        assert_eq!(leftovers, 0, "no generation scratch is left behind");
    }
}

/// Writes an event playlist (and its first segment) into the generation, then idles.
/// `event_playlist` serves the playlist as soon as it is non-empty, so it is one builtin
/// `printf` (a single small `write`): never seen half-written, and no extra process keeps
/// the child alive after it lands (variants below swap the idle for an immediate exit).
#[cfg(unix)]
const EVENT_FFMPEG: &str = r#"for last; do :; done
d=$(dirname "$last")
printf 'i' > "$d/init.mp4"
printf 's' > "$d/0.m4s"
printf '#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI="init.mp4"\n#EXTINF:4.0,\n0.m4s\n' > "$last"
exec sleep 30"#;

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catch_and_audio_routes_preserve_track_choices_and_restart_remuxes() {
    use crate::preflight::model::{AudioCodec, AudioTrack, ContainerFacts, VideoCodec};
    use serde_json::json;
    use velvet_proto::{
        CommitResponse, DeviceProfile, NowPlayingState, PlanResponse, RemoteEvent, WatchLane,
    };

    let rig = fake("audio-route", EVENT_FFMPEG);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let config = crate::config::BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: rig.data.clone(),
        plugins_dir: rig.data.join("plugins"),
        secrets_path: rig.data.join("secrets.toml"),
        ..Default::default()
    };
    let mut state = crate::BrainState::new(config, velvet_plugins::SecretConfig::default())
        .await
        .unwrap();
    state.watch = rig.service.clone();
    state.subtitles = Arc::new(crate::subtitles::SubtitleService::for_test(base.clone()));
    let item = serde_json::from_value(json!({
        "id": "movie:438631", "ids": {"imdb": "tt1160419"}, "kind": "movie",
        "title": "Dune", "overview": "", "genres": [], "palette": velvet_proto::AdaptivePalette::default()
    })).unwrap();
    state.db.upsert_catalog_item(&item).await.unwrap();
    let state = Arc::new(state);
    let track = |index, lang: &str, codec, channels, is_default| AudioTrack {
        track_idx: index as u32 + 2,
        stream_index: Some(index),
        codec,
        channels: Some(channels),
        lang: Some(lang.into()),
        title: None,
        is_default,
        is_commentary: false,
    };
    let facts = lanes::SourceFacts::from_container(
        &ContainerFacts {
            container: Container::Mkv,
            vcodec: Some(VideoCodec::Avc),
            audio_tracks: vec![
                track(0, "ita", AudioCodec::Ac3, 6, true),
                track(1, "eng", AudioCodec::Aac, 2, false),
                track(4, "eng", AudioCodec::Ac3, 6, false),
            ],
            ..Default::default()
        },
        None,
    );
    assert_eq!(
        facts.main_audio.unwrap().index,
        1,
        "the cached default is AAC"
    );
    let source = SourceRecord::new(
        "tv-play".into(),
        "http://127.0.0.1:9/dune.mkv".into(),
        Vec::new(),
        None,
        None,
        None,
        None,
        (Some("movie:438631".into()), None, None),
    );
    state.watch.remember_source(source.clone());
    state.watch.remember_probe(
        &source.source_id,
        ProbedSource {
            facts: facts.clone(),
            keyframes_ms: None,
            cue_index: None,
        },
    );
    let (tv, _rx) = state.hub.connect().unwrap();
    state.hub.handle_event(
        tv,
        RemoteEvent::RegisterDevice {
            profile: DeviceProfile::fire_tv_aftdct31("tv"),
        },
    );
    state.hub.handle_event(
        tv,
        RemoteEvent::DeviceState {
            device_id: "tv".into(),
            device_name: "TV".into(),
            screen: "player".into(),
            telemetry: None,
            now_playing: Some(NowPlayingState {
                display_season: None,
                media_id: "movie:438631".into(),
                title: "Dune".into(),
                subtitle: None,
                position_secs: 17.0,
                duration_secs: 90.0,
                paused: false,
                stream_badge: String::new(),
                playback_id: Some(source.source_id.clone()),
                next_episode: None,
                skip_offer: None,
                audio_track: Some("English · AC-3 5.1".into()),
                subtitle_track: Some("Italian · SDH".into()),
                season: None,
                episode: None,
            }),
        },
    );
    let mut subtitles =
        vec![json!({"id": "en", "lang": "eng", "url": format!("{base}/captions/english.srt")})];
    for i in 0..7 {
        subtitles.push(json!({"id": format!("it-{i}"), "lang": "ita", "url": format!("{base}/captions/italian-{i}.srt")}));
    }
    subtitles.push(json!({"id": "it-forced", "lang": "ita", "url": format!("{base}/captions/italian-forced.srt")}));
    let app = Router::new()
        .merge(crate::plans::routes())
        .merge(routes::control_routes(state.clone()))
        .merge(routes::media_routes())
        .route(
            "/subtitles/movie/tt1160419.json",
            get(move || {
                let found = subtitles.clone();
                async move { axum::Json(json!({"subtitles": found})) }
            }),
        )
        .route(
            "/captions/{file}",
            get(
                |axum::extract::Path(file): axum::extract::Path<String>| async move {
                    format!("1\n00:00:15,000 --> 00:00:17,000\n{file}\n")
                },
            ),
        )
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let url = |path: &str| format!("{base}{path}");
    let plan = client
        .post(url("/api/v1/plans"))
        .json(&json!({
            "intent": "catch", "from": "tv", "screen": {"native_hls": true, "audio_decode": ["ac3"]}
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<PlanResponse>()
        .await
        .unwrap();
    let commit = client
        .post(url(&format!("/api/v1/plans/{}/commit", plan.plan_id)))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<CommitResponse>()
        .await
        .unwrap();
    let watch = commit.watch.unwrap();
    assert_eq!(watch.lane, WatchLane::Remux);
    assert_eq!(watch.audio_index, Some(4));
    assert_eq!(watch.preferred_subtitle_lang.as_deref(), Some("it"));
    assert_eq!(
        watch
            .audio_tracks
            .iter()
            .map(|track| (track.index, track.label.as_str()))
            .collect::<Vec<_>>(),
        [
            (0, "Italian · AC-3 5.1"),
            (1, "English · AAC Stereo"),
            (4, "English · AC-3 5.1")
        ]
    );
    assert!(watch.mime.as_deref().unwrap().contains("ac-3"));
    let previous_url = watch.url.as_deref().unwrap();
    let fetch_playlist = |path: &str| client.get(url(path)).send();
    let playlist = fetch_playlist(previous_url)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(playlist.contains("ev/1/0.m4s?"));
    assert!(playlist.contains("&v=1"));
    assert!(rig.spawns()[0].contains("-map 0:a:4 -c:v copy -c:a copy"));

    let audio_path = url(&format!("/api/v1/watch/{}/audio", watch.sid));
    let post_audio = |body| client.post(&audio_path).json(&body).send();
    let invalid = post_audio(json!({"audio_index": 2, "night": true}))
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    let session = state.watch.session(&watch.sid).unwrap();
    assert_eq!(
        session.wire(),
        watch,
        "an invalid ordinal leaves both track and mix unchanged"
    );
    assert_eq!(rig.service.running_children().await, 1);

    let with_subtitles = client
        .get(url(&format!("/api/v1/watch/{}", watch.sid)))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<WatchSession>()
        .await
        .unwrap();
    assert_eq!(
        with_subtitles.subtitles.len(),
        9,
        "English survives the provider's per-search cap"
    );
    let english = &with_subtitles.subtitles[7];
    assert_eq!(
        (english.id, english.lang.as_deref(), english.forced),
        (7, Some("en"), false)
    );
    assert!(
        with_subtitles.subtitles[..7]
            .iter()
            .all(|sub| sub.lang.as_deref() == Some("it") && !sub.forced)
    );
    assert!(with_subtitles.subtitles[8].forced);
    let vtt = client
        .get(url(&english.vtt_url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        vtt.contains("english.srt") && vtt.contains("00:00:03.000 --> 00:00:05.000"),
        "{vtt}"
    );

    let switched = post_audio(json!({"audio_index": 0, "position_secs": 30}))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<WatchSession>()
        .await
        .unwrap();
    assert_eq!(switched.audio_index, Some(0));
    assert_eq!(switched.offset_secs, 30.0);
    assert_eq!(
        switched.preferred_subtitle_lang,
        watch.preferred_subtitle_lang
    );
    assert_eq!(switched.subtitles[7].id, english.id);
    assert!(switched.subtitles[7].vtt_url.contains("&v=2"));
    assert!(!switched.night_mix);
    assert!(switched.mime.as_deref().unwrap().contains("mp4a.40.2"));
    assert_eq!(rig.service.running_children().await, 0);
    assert_eq!(
        fetch_playlist(previous_url).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let switched_url = switched.url.as_deref().unwrap();
    let playlist = fetch_playlist(switched_url)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(playlist.contains("ev/2/0.m4s?") && playlist.contains("&v=2"));
    assert!(rig.spawns()[1].contains("-ss 30.000"));
    assert!(rig.spawns()[1].contains("-map 0:a:0 -c:v copy -c:a aac"));
    let repeated = post_audio(json!({"audio_index": 0, "position_secs": 32}))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<WatchSession>()
        .await
        .unwrap();
    assert_eq!(
        repeated, switched,
        "an idempotent retry keeps the generation and timeline"
    );
    assert_eq!(rig.service.running_children().await, 1);

    let night = post_audio(json!({"night": true, "position_secs": 42}))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<WatchSession>()
        .await
        .unwrap();
    assert!(night.night_mix);
    assert_eq!(night.audio_index, Some(0));
    assert_eq!(night.offset_secs, 42.0);
    fetch_playlist(night.url.as_deref().unwrap())
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(rig.spawns()[2].contains("-af pan=stereo"));

    let stereo = post_audio(json!({"audio_index": 1}))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<WatchSession>()
        .await
        .unwrap();
    assert!(stereo.night_mix, "a track-only switch keeps the night mix");
    assert_eq!(stereo.offset_secs, 42.0);
    fetch_playlist(stereo.url.as_deref().unwrap())
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(rig.spawns()[3].contains("-map 0:a:1") && rig.spawns()[3].contains("-af aformat="));
    let off = post_audio(json!({"night": false}))
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<WatchSession>()
        .await
        .unwrap();
    assert!(!off.night_mix);
    assert_eq!(off.audio_index, Some(1));

    let direct = state
        .watch
        .create_session(NewSession {
            source: source.with_facts(&facts),
            plan: LanePlan {
                lane: Lane::Direct {
                    via: lanes::DirectVia::Brain,
                },
                handoff_reason: None,
                truth: String::new(),
                print: String::new(),
                mime: None,
            },
            keyframes_ms: None,
            cue_index: None,
            start_secs: 0.0,
            meta: SessionMeta::default(),
            owner_principal: "lan:unknown".into(),
            playback_id: "direct".into(),
            audio_channels: Some(2),
            debrid_lease: None,
            addon_hold: None,
        })
        .unwrap();
    let direct_audio = client
        .post(url(&format!("/api/v1/watch/{}/audio", direct.sid)))
        .json(&json!({"audio_index": 0}))
        .send()
        .await
        .unwrap();
    assert_eq!(direct_audio.status(), StatusCode::CONFLICT);

    rig.service.shutdown().await;
    server.abort();
    let _ = std::fs::remove_dir_all(&rig.data);
}

/// A fake `ffmpeg` publishes its playlist before its shell exits, so a poll can still see it alive.
#[cfg(unix)]
async fn wait_for_no_children(service: &WatchService) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while service.running_children().await != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the fake ffmpeg exits");
}

#[cfg(unix)]
#[tokio::test]
async fn an_exited_event_generation_only_serves_a_finished_playlist() {
    let script = EVENT_FFMPEG.replace("exec sleep 30", "exit 1");
    let rig = fake("failed-event", &script);
    let session = rig.session(PlaylistKind::Event, 0.0);
    let _ = rig.service.event_playlist(&session).await;
    let (_, dir, _) = session.generation_for_tests().await;
    assert!(dir.unwrap().join("index.m3u8").is_file());
    wait_for_no_children(&rig.service).await;
    assert_eq!(
        rig.service.event_playlist(&session).await,
        Err(WatchError::Failed)
    );
    assert_eq!(
        rig.service.permits.available_permits(),
        supervisor::MAX_FFMPEG
    );
    session.age_media_for_tests(IDLE_TEARDOWN + Duration::from_secs(1));
    rig.service.reap_once().await;
    rig.service.reap_once().await;
    assert_eq!(
        rig.service.event_playlist(&session).await,
        Err(WatchError::Failed)
    );
    assert_eq!(rig.spawns().len(), 1);
    rig.service.reposition(&session, Some(12.0)).await;
    // Repositioning only discards the old generation; this poll starts the second child.
    let _ = rig.service.event_playlist(&session).await;
    wait_for_no_children(&rig.service).await;
    assert_eq!(
        rig.service.event_playlist(&session).await,
        Err(WatchError::Failed)
    );
    assert_eq!(rig.spawns().len(), 2);
    rig.service.shutdown().await;
    let _ = std::fs::remove_dir_all(&rig.data);

    // ENDLIST rides in the same single write: a later `>>` append races the playlist read.
    let script = EVENT_FFMPEG
        .replace(r#"0.m4s\n' >"#, r#"0.m4s\n#EXT-X-ENDLIST\n' >"#)
        .replace("exec sleep 30", "exit 0");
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
        "extensionless".into(),
        "https://example.test/download?id=234".into(),
        Vec::new(),
        None,
        None,
        None,
        None,
        (None, None, None),
    );
    let mp4 = source.clone().with_facts(&lanes::SourceFacts {
        container: Container::Mp4,
        verified: true,
        ..Default::default()
    });
    assert_eq!(mp4.content_type(), "video/mp4");
    assert_eq!(mp4.demuxer(), "mov");
    let mkv = source.with_facts(&lanes::SourceFacts {
        container: Container::Mkv,
        verified: true,
        ..Default::default()
    });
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
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "no respawn loop: {:?}",
            started.elapsed()
        );
        rig.assert_clean(&session).await;
    }
    assert_eq!(
        rig.spawns().len(),
        2,
        "one fresh child per request, never more"
    );
    // A binary that cannot even start: the request fails and its scratch is removed.
    let missing = Arc::new(WatchService::new(&rig.data.join("other")).unwrap());
    missing.set_ffmpeg_for_tests(Some(FfmpegInfo {
        path: rig.data.join("no-such-ffmpeg"),
        version: "x".into(),
        supports_readrate_initial_burst: true,
    }));
    let unstartable = Fake {
        service: missing.clone(),
        data: rig.data.clone(),
        log: rig.log.clone(),
    };
    let session = unstartable.session(PlaylistKind::Event, 0.0);
    assert_eq!(
        missing.event_dir(&session).await.map(|_| ()),
        Err(WatchError::Failed)
    );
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
            assert_eq!(
                result,
                Err(WatchError::Timeout),
                "{playlist:?} attempt {attempt}"
            );
            // The next request starts clean: it waits its own deadline, never an instant timeout.
            assert!(
                took >= deadline,
                "{playlist:?} attempt {attempt} timed out early: {took:?}"
            );
            assert!(
                took < deadline + Duration::from_secs(4),
                "{playlist:?} attempt {attempt} overran: {took:?}"
            );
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
    assert!(
        rig.service.session(&first.sid).is_none(),
        "the least recently seen session was evicted"
    );
    let gone = async {
        while first.dir_for_tests().exists()
            || rig.service.permits.available_permits() != supervisor::MAX_FFMPEG
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), gone)
        .await
        .expect("eviction cleans up");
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
    assert_eq!(
        session.offset_secs(),
        6.0,
        "the playlist zero is the catch point before any spawn"
    );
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
        assert_eq!(
            (snap_generation, snapshot.as_str()),
            (generation, raw.as_str()),
            "the snapshot, unchanged"
        );
    }
    assert_eq!(
        rig.spawns().len(),
        1,
        "polling a parked session never respawns ffmpeg"
    );
    assert_eq!(rig.service.running_children().await, 0);

    let rev = session.revision();
    rig.service.reposition(&session, Some(42.0)).await;
    assert!(!session.parked());
    assert_eq!(session.start_secs(), 42.0);
    assert_eq!(session.offset_secs(), 42.0);
    assert_eq!(session.wire().offset_secs, 42.0);
    assert!(
        session.revision() > rev,
        "new URIs, so no player mixes the two timelines"
    );
    rig.service.event_playlist(&session).await.unwrap();
    assert_eq!(rig.spawns().len(), 2);
    assert!(
        rig.spawns()[1].contains("-ss 42.000"),
        "{}",
        rig.spawns()[1]
    );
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
    assert_eq!(
        rig.service.running_children().await,
        0,
        "the old mix stopped"
    );
    let wire = session.wire();
    assert!(wire.night_mix);
    assert_eq!(wire.offset_secs, 30.0);
    rig.service.event_playlist(&session).await.unwrap();
    let respawn = &rig.spawns()[1];
    assert!(
        respawn.contains("-ss 30.000") && respawn.contains("-af"),
        "{respawn}"
    );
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
        .map(|d| {
            d.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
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
    assert_eq!(
        rig.service.vod_file(&session, None).await,
        Err(WatchError::Timeout)
    );
    assert!(
        started.elapsed() < deadline + Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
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
    assert_eq!(
        rig.service.running_children().await,
        1,
        "the abandoned child still runs"
    );
    // …and once that generation is past its deadline, the next request discards it and
    // waits a full deadline of its own (never an instant timeout off the old clock).
    tokio::time::sleep(deadline).await;
    let started = std::time::Instant::now();
    assert_eq!(
        rig.service.vod_file(&session, Some(2)).await,
        Err(WatchError::Timeout)
    );
    let took = started.elapsed();
    assert!(
        took >= deadline && took < deadline + Duration::from_millis(500),
        "{took:?}"
    );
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
        let held = rig
            .service
            .permits
            .clone()
            .acquire_many_owned(supervisor::MAX_FFMPEG as u32)
            .await
            .unwrap();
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
        assert!(
            took < deadline + Duration::from_millis(350),
            "{playlist:?}: the late child got a fresh deadline: {took:?}"
        );
        rig.assert_clean(&session).await;

        let held = rig
            .service
            .permits
            .clone()
            .acquire_many_owned(supervisor::MAX_FFMPEG as u32)
            .await
            .unwrap();
        let started = std::time::Instant::now();
        let result = match playlist {
            PlaylistKind::Event => rig.service.event_dir(&session).await.map(|_| ()),
            PlaylistKind::Vod => rig.service.vod_file(&session, Some(4)).await.map(|_| ()),
        };
        let took = started.elapsed();
        drop(held);
        assert_eq!(result, Err(WatchError::Busy), "{playlist:?}");
        assert!(
            took < deadline + Duration::from_millis(350),
            "{playlist:?}: the slot wait outlived the deadline: {took:?}"
        );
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
    let held = rig
        .service
        .permits
        .clone()
        .acquire_many_owned(supervisor::MAX_FFMPEG as u32)
        .await
        .unwrap();
    let pending = {
        let service = rig.service.clone();
        let session = session.clone();
        tokio::spawn(async move { service.vod_file(&session, Some(1)).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        generation_dirs(&session),
        vec!["gen-1".to_string()],
        "the generation's scratch exists while it waits"
    );
    pending.abort();
    let _ = pending.await;
    drop(held);
    assert!(
        generation_dirs(&session).is_empty(),
        "cancelling removed it: {:?}",
        generation_dirs(&session)
    );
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
    assert_eq!(
        (snap_generation, snapshot.as_str()),
        (generation, raw.as_str()),
        "the poll got the snapshot"
    );
    assert_eq!(
        rig.spawns().len(),
        1,
        "the racing poll never respawned ffmpeg"
    );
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
        assert_eq!(
            rig.service.running_children().await,
            0,
            "the old mix stopped ({bad})"
        );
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

#[test]
fn ahead_window_bounds_wait_in_seconds_not_segment_count() {
    // Anime-style long GOPs (5–10 s each): 4 segments ahead is already 34 s.
    let segments = hls::segments_from_keyframes(
        &[
            0, 5_000, 10_000, 20_000, 28_000, 36_000, 44_000, 54_000, 64_000,
        ],
        74_000,
    )
    .unwrap();
    // Always covers already-written segments and the immediate next segment (even a 10 s GOP).
    assert!(within_ahead_window(&segments, Some(2), 0, 2));
    assert!(within_ahead_window(&segments, Some(2), 0, 3));
    // Short hop within AHEAD_SECS (16 s) stays on the running generation (seg 4 ends at 36 s, frontier 20 s -> 16 s).
    assert!(within_ahead_window(&segments, Some(2), 0, 4));
    // Farther jump (> 16 s ahead, only 3 segments away!) triggers an immediate seeked respawn.
    assert!(!within_ahead_window(&segments, Some(2), 0, 5));
    // Before any segment is written, the starting segment is always covered.
    assert!(within_ahead_window(&segments, None, 2, 2));
    assert!(!within_ahead_window(&segments, None, 0, 4));
}

#[test]
fn prune_vod_behind_removes_only_segments_older_than_keep_window_and_keeps_init() {
    let dir = scratch("prune");
    let segments =
        hls::segments_from_keyframes(&[0, 20_000, 40_000, 60_000, 80_000, 100_000], 120_000)
            .unwrap();
    std::fs::write(dir.join("init.mp4"), b"init").unwrap();
    for i in 0..segments.len() {
        std::fs::write(dir.join(format!("{i}.m4s")), b"seg").unwrap();
    }
    // Viewer at seg/5 (starts at 100 s): cutoff = 40 s. seg/0 (0..20) is strictly < 40 s -> pruned;
    // seg/1 (20..40) ends at 40 s (kept); seg/2..5 and init.mp4 stay intact.
    prune_segments_behind(&segments, &dir, 5);
    assert!(dir.join("init.mp4").exists(), "init.mp4 is never pruned");
    assert!(
        !dir.join("0.m4s").exists(),
        "seg older than 60 s behind viewer is pruned"
    );
    assert!(dir.join("2.m4s").exists());
    assert!(dir.join("5.m4s").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn screen_form_bitrate_caps_and_phone_1080p_pinning() {
    use velvet_proto::{DeviceProfile, ScreenCaps, ScreenForm};
    assert_eq!(
        routes::screen_bitrate_cap(true, Some(ScreenForm::Phone)),
        15
    );
    assert_eq!(
        routes::screen_bitrate_cap(false, Some(ScreenForm::Phone)),
        10
    );
    assert_eq!(
        routes::screen_bitrate_cap(true, Some(ScreenForm::Tablet)),
        25
    );
    assert_eq!(
        routes::screen_bitrate_cap(false, Some(ScreenForm::Tablet)),
        15
    );
    assert_eq!(
        routes::screen_bitrate_cap(true, Some(ScreenForm::Desktop)),
        40
    );
    assert_eq!(
        routes::screen_bitrate_cap(false, Some(ScreenForm::Desktop)),
        20
    );
    assert_eq!(routes::screen_bitrate_cap(true, None), 40);
    assert_eq!(
        routes::screen_bitrate_cap(true, Some(ScreenForm::Unknown)),
        40
    );

    // Forward-compat serde: unknown form factor deserializes without rejecting the request.
    let parsed: ScreenCaps =
        serde_json::from_str(r#"{"form":"foldable","max_height":1440}"#).unwrap();
    assert_eq!(parsed.form, Some(ScreenForm::Unknown));

    // High-DPR phone (1440px short side) stays pinned to 1080p tier; desktop/tablet still gets 2160p.
    let phone = ScreenCaps {
        form: Some(ScreenForm::Phone),
        max_height: Some(1440),
        ..Default::default()
    };
    let dp_phone = DeviceProfile::for_screen(&phone, 15);
    assert_eq!(dp_phone.max_height, 1080);
    assert_eq!(dp_phone.max_bitrate_mbps, 15);

    let desktop = ScreenCaps {
        form: Some(ScreenForm::Desktop),
        max_height: Some(1440),
        ..Default::default()
    };
    assert_eq!(DeviceProfile::for_screen(&desktop, 40).max_height, 2160);
}

#[test]
fn browser_shortlist_reserves_lightest_over_cap_fallback_and_excludes_hard_vetoes() {
    use velvet_proto::{ScreenCaps, ScreenForm, StreamCandidate};
    let screen = ScreenCaps {
        form: Some(ScreenForm::Phone),
        hevc: true,
        hevc_10: Some(true),
        ..Default::default()
    };
    let cand = |id: &str, size_bytes: u64, score: i32, veto: u32| StreamCandidate {
        id: id.into(),
        provider: "torrentio".into(),
        debrid_provider: Some("realdebrid".into()),
        raw_title: format!("Show.1080p.WEB-DL.x264-{id}"),
        filename: None,
        info_hash: Some(id.into()),
        file_idx: Some(0),
        direct_url: None,
        size_bytes,
        seeders: 10,
        cached: true,
        parsed: velvet_proto::ParsedRelease {
            resolution: 1080,
            codec: "AVC".into(),
            hdr: "SDR".into(),
            bit_depth: None,
            dv_profile: None,
            audio: "AAC".into(),
            channels: "2.0".into(),
            is_remux: false,
            is_webdl: true,
            is_cam: false,
        },
        score,
        optical_badge: velvet_proto::OpticalAudioBadge::OpticalNative,
        veto,
        why: 0,
        provenance: None,
        veto_line: None,
        release_group: None,
        print: None,
    };

    // 3 in-budget candidates + 2 over-link cached prints: reserves slot 3 for the lightest over-link print.
    let list = vec![
        cand("ok1", 1_000_000_000, 90, 0),
        cand("ok2", 1_200_000_000, 85, 0),
        cand("ok3", 1_400_000_000, 80, 0),
        cand(
            "heavy_big",
            6_000_000_000,
            i32::MIN,
            velvet_ranker::VETO_OVER_LINK,
        ),
        cand(
            "heavy_light",
            3_000_000_000,
            i32::MIN,
            velvet_ranker::VETO_OVER_LINK,
        ),
        cand("cam_bad", 500_000_000, i32::MIN, velvet_ranker::VETO_CAM),
    ];
    let picked = routes::browser_shortlist(&list, &screen, true);
    let ids: Vec<&str> = picked.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, vec!["ok1", "ok2", "heavy_light"]);

    // Without FFmpeg, a direct-playable MP4 is prioritized ahead of 3 MKVs so auto-pick
    // never crowds out a browser-playable print.
    let mut mp4_cand = cand("mp4_direct", 1_400_000_000, 90, 0);
    mp4_cand.filename = Some("Movie.2024.1080p.WEB-DL.H264.AAC.mp4".into());
    let no_ffmpeg_list = vec![
        cand("mkv1", 1_000_000_000, 120, 0),
        cand("mkv2", 1_100_000_000, 110, 0),
        cand("mkv3", 1_200_000_000, 100, 0),
        mp4_cand,
    ];
    let picked_no_ffmpeg = routes::browser_shortlist(&no_ffmpeg_list, &screen, false);
    assert_eq!(picked_no_ffmpeg[0].id, "mp4_direct");
    let picked_with_ffmpeg = routes::browser_shortlist(&no_ffmpeg_list, &screen, true);
    assert_eq!(picked_with_ffmpeg[0].id, "mkv1");

    // Sole over-link cached print still plays (never empty / NO_SOURCE), while CAM stays excluded.
    let sole = vec![
        cand("cam_bad", 500_000_000, i32::MIN, velvet_ranker::VETO_CAM),
        cand(
            "only_remux",
            4_500_000_000,
            i32::MIN,
            velvet_ranker::VETO_OVER_LINK,
        ),
    ];
    let picked_sole = routes::browser_shortlist(&sole, &screen, true);
    assert_eq!(picked_sole.len(), 1);
    assert_eq!(picked_sole[0].id, "only_remux");

    assert_eq!(
        routes::replace_truth_lead("Same print · Stereo for headphones", "Sized for this phone"),
        "Sized for this phone · Stereo for headphones"
    );
}

#[test]
fn embedded_subtitles_seed_immediately_keep_stable_ids_and_follow_gjm_auto_pick_matrix() {
    use crate::preflight::cues::{CueEvent, CueIndex, CueTrack};
    use crate::preflight::mkv::TrackEncoding;
    use crate::preflight::model::{SubCodec, SubTrack};
    use velvet_proto::{ExternalSubtitle, SubtitleOrigin, SubtitleRole, WatchAudioTrack};

    let event = |t| CueEvent {
        start_ms: t,
        dur_ms: Some(2_000),
        cluster_pos: Some(128),
        rel_pos: Some(64),
    };
    let mk_track = |idx,
                    codec,
                    lang: Option<&str>,
                    title: Option<&str>,
                    is_default,
                    is_forced,
                    is_sdh,
                    addressable| CueTrack {
        sub: SubTrack {
            track_idx: idx,
            codec,
            lang: lang.map(str::to_owned),
            title: title.map(str::to_owned),
            is_default,
            is_forced,
            is_sdh,
        },
        cues: vec![(1_000, Some(2_000))],
        events: vec![event(1_000)],
        codec_private: None,
        encoding: TrackEncoding::None,
        addressable,
    };

    let index = CueIndex {
        tracks: vec![
            // PGS bitmap is non-addressable and omitted.
            mk_track(
                3,
                SubCodec::Pgs,
                Some("eng"),
                Some("PGS"),
                false,
                false,
                false,
                false,
            ),
            // GJM Signs & Songs (English, forced).
            mk_track(
                4,
                SubCodec::Ass,
                Some("eng"),
                Some("Signs & Songs [GJM]"),
                false,
                true,
                false,
                true,
            ),
            // GJM Full Dialogue (English, default).
            mk_track(
                5,
                SubCodec::Ass,
                Some("eng"),
                Some("Full Subtitles [GJM]"),
                true,
                false,
                false,
                true,
            ),
            // Spanish full.
            mk_track(
                6,
                SubCodec::Ass,
                Some("spa"),
                Some("Español"),
                false,
                false,
                false,
                true,
            ),
        ],
        seg_data: 48,
        timestamp_scale_ns: 1_000_000,
        ..Default::default()
    };

    let mut subs = seed_embedded_subtitles(Some(&index));
    assert_eq!(
        subs.entries.len(),
        3,
        "PGS omitted, 3 addressable text tracks seeded"
    );
    assert_eq!(subs.entries[0].id, 0);
    assert_eq!(subs.entries[0].label, "English · Signs & Songs");
    assert_eq!(subs.entries[0].role, SubtitleRole::Signs);
    assert_eq!(subs.entries[0].origin, SubtitleOrigin::Embedded);
    assert!(subs.entries[0].progressive);
    assert_eq!(
        subs.entries[0].detail.as_deref(),
        Some("Signs & Songs [GJM]")
    );
    assert_eq!(subs.entries[1].id, 1);
    assert_eq!(subs.entries[1].label, "English");
    assert_eq!(subs.entries[1].role, SubtitleRole::Full);
    assert_eq!(
        subs.entries[1].detail.as_deref(),
        Some("Full Subtitles [GJM]")
    );

    let audio = vec![
        WatchAudioTrack {
            index: 0,
            label: "Japanese".into(),
            lang: Some("ja".into()),
            codec: Some("aac".into()),
            channels: Some(2),
            is_default: true,
        },
        WatchAudioTrack {
            index: 1,
            label: "English".into(),
            lang: Some("en".into()),
            codec: Some("aac".into()),
            channels: Some(2),
            is_default: false,
        },
    ];
    // Japanese audio -> Full Dialogue (id 1).
    assert_eq!(
        compute_auto_subtitle(&subs.entries, &audio, Some(0), Some("en")),
        Some(1)
    );
    // English dub -> Signs & Songs (id 0).
    assert_eq!(
        compute_auto_subtitle(&subs.entries, &audio, Some(1), Some("en")),
        Some(0)
    );

    // Appending 25 online tracks preserves embedded IDs (0, 1, 2) and keeps all 3 within the 24 cap.
    for i in 0..25 {
        let id = subs.next_id();
        subs.entries.push(make_external_sub_entry(
            id,
            ExternalSubtitle {
                id: format!("ext-{i}"),
                provider: "OpenSubtitles".into(),
                language: "en".into(),
                language_name: "English".into(),
                label: format!("English {}", i + 2),
                format: "srt".into(),
                mime_type: "application/x-subrip".into(),
                url: format!("/api/v1/subtitles/file/ext-{i}.srt"),
                hearing_impaired: false,
                forced: false,
                hash_match: i == 0,
                sync_id: None,
            },
            false,
        ));
    }
    let ordered = display_ordered_subtitles(&subs.entries, Some("en"), "sid", "?c=k&v=1");
    assert_eq!(ordered.len(), 24);
    // Display puts English full embedded (id=1) first, then Signs & Songs (id=0), then hash-matched online (id=3).
    assert_eq!(ordered[0].id, 1);
    assert_eq!(ordered[1].id, 0);
    assert_eq!(ordered[2].id, 3);
    assert_eq!(
        ordered[2].detail.as_deref(),
        Some("OpenSubtitles · Matched to this print")
    );
    // Spanish embedded (id=2) still survives the 24-track cap.
    assert!(
        ordered
            .iter()
            .any(|s| s.id == 2 && s.origin == Some(SubtitleOrigin::Embedded))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn embedded_mkv_subtitles_serve_windowed_vtt_hls_segments_and_keep_idle_clock_untouched() {
    use axum::{Router, http::HeaderMap, response::IntoResponse, routing::get};
    use std::sync::atomic::AtomicUsize;

    fn id_b(id: u32) -> Vec<u8> {
        let bytes = id.to_be_bytes();
        let skip = bytes.iter().position(|&b| b != 0).unwrap_or(3);
        bytes[skip..].to_vec()
    }
    fn el(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = id_b(id);
        let mut sz = (payload.len() as u64).to_be_bytes();
        sz[0] = 0x01;
        out.extend_from_slice(&sz);
        out.extend_from_slice(payload);
        out
    }
    fn u_el(id: u32, v: u64) -> Vec<u8> {
        el(id, &v.to_be_bytes())
    }
    fn s_el(id: u32, s: &str) -> Vec<u8> {
        el(id, s.as_bytes())
    }
    fn block_group(track_num: u8, payload: &[u8]) -> Vec<u8> {
        let mut body = vec![0x80 | track_num, 0x00, 0x00, 0x00];
        body.extend_from_slice(payload);
        el(0xA0, &el(0xA1, &body))
    }

    let ass_hdr = "[Script Info]\nWrapStyle: 0\n\n[V4+ Styles]\nFormat: Name, Bold, Italic, Underline, Alignment\nStyle: Default,0,0,0,2\n";
    let info = el(0x1549_A966, &u_el(0x2A_D7B1, 1_000_000));
    let track3 = el(
        0xAE,
        &[
            u_el(0xD7, 3),
            u_el(0x83, 17),
            s_el(0x86, "S_TEXT/ASS"),
            s_el(0x22_B59C, "eng"),
            s_el(0x536E, "Full Subtitles [GJM]"),
            el(0x63A2, ass_hdr.as_bytes()),
        ]
        .concat(),
    );
    let tracks = el(0x1654_AE6B, &track3);
    let seek = |target: u32, pos: u64| {
        el(
            0x4DBB,
            &[el(0x53AB, &id_b(target)), u_el(0x53AC, pos)].concat(),
        )
    };
    let seek_len = el(
        0x114D_9B74,
        &[
            seek(0x1549_A966, 0),
            seek(0x1654_AE6B, 0),
            seek(0x1C53_BB6B, 0),
        ]
        .concat(),
    )
    .len() as u64;
    let info_at = seek_len;
    let tracks_at = info_at + info.len() as u64;
    let cluster_at = tracks_at + tracks.len() as u64;

    let mut cluster_payload = u_el(0xE7, 0);
    let rel1 = cluster_payload.len() as u64;
    cluster_payload.extend_from_slice(&block_group(
        3,
        b"1,0,Default,,0,0,0,,{\\i1}First window line{\\i0}",
    ));
    let rel2 = cluster_payload.len() as u64;
    cluster_payload.extend_from_slice(&block_group(
        3,
        b"2,0,Default,,0,0,0,,{\\an8}Second window sign",
    ));
    let cluster = el(0x1F43_B675, &cluster_payload);

    let cp = |t: u64, d: u64, rel: u64| {
        el(
            0xBB,
            &[
                u_el(0xB3, t),
                el(
                    0xB7,
                    &[
                        u_el(0xF7, 3),
                        u_el(0xF1, cluster_at),
                        u_el(0xF0, rel),
                        u_el(0xB2, d),
                    ]
                    .concat(),
                ),
            ]
            .concat(),
        )
    };
    let cues = el(
        0x1C53_BB6B,
        &[cp(5_000, 2_000, rel1), cp(130_000, 2_500, rel2)].concat(),
    );
    let cues_at = cluster_at + cluster.len() as u64;
    let seekhead = el(
        0x114D_9B74,
        &[
            seek(0x1549_A966, info_at),
            seek(0x1654_AE6B, tracks_at),
            seek(0x1C53_BB6B, cues_at),
        ]
        .concat(),
    );
    let head = el(0x1A45_DFA3, &s_el(0x4282, "matroska"));
    let mkv_bytes = Arc::new(
        [
            head,
            el(
                0x1853_8067,
                &[seekhead, info, tracks, cluster, cues].concat(),
            ),
        ]
        .concat(),
    );

    // Range-counting upstream server.
    let upstream_hits = Arc::new(AtomicUsize::new(0));
    let bytes_clone = mkv_bytes.clone();
    let hits_clone = upstream_hits.clone();
    let upstream_app = Router::new().route(
        "/ep.mkv",
        get(move |headers: HeaderMap| {
            let bytes = bytes_clone.clone();
            let hits = hits_clone.clone();
            async move {
                hits.fetch_add(1, Ordering::Relaxed);
                let total = bytes.len();
                let range = headers
                    .get("range")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let (s, e) = range
                    .strip_prefix("bytes=")
                    .and_then(|r| r.split_once('-'))
                    .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
                    .unwrap_or((0, total - 1));
                let e = e.min(total - 1);
                let slice = bytes[s..=e].to_vec();
                (
                    axum::http::StatusCode::PARTIAL_CONTENT,
                    [
                        (
                            axum::http::header::CONTENT_RANGE,
                            format!("bytes {s}-{e}/{total}"),
                        ),
                        (axum::http::header::ETAG, "\"v1\"".to_string()),
                    ],
                    slice,
                )
                    .into_response()
            }
        }),
    );
    let u_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mkv_url = format!("http://{}/ep.mkv", u_listener.local_addr().unwrap());
    let u_srv = tokio::spawn(async move {
        let _ = axum::serve(u_listener, upstream_app).await;
    });

    // Probe Cues via Prober and create a Watch session on a real Brain router.
    let prober = crate::preflight::Prober::for_local_testing();
    let cue_read = prober
        .read_cue_index(&mkv_url, &[], Duration::from_secs(5))
        .await
        .unwrap();
    let cue_index = Arc::new(cue_read.index);
    assert_eq!(cue_index.tracks.len(), 1);
    assert!(cue_index.tracks[0].addressable);

    let data = std::env::temp_dir().join(format!(
        "velvet-embedded-sub-test-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&data).unwrap();
    let cfg = crate::config::BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: data.clone(),
        plugins_dir: data.join("plugins"),
        secrets_path: data.join("secrets.toml"),
        ..Default::default()
    };
    let state = Arc::new(
        crate::BrainState::new(cfg, velvet_plugins::SecretConfig::default())
            .await
            .unwrap(),
    );
    state.watch.set_allow_private(true);

    let mut source = SourceRecord::new(
        "src-emb".into(),
        mkv_url,
        Vec::new(),
        Some("ep.mkv".into()),
        Some(mkv_bytes.len() as u64),
        None,
        None,
        (Some("anime:1".into()), Some(1), Some(1)),
    );
    source.audio_tracks = vec![velvet_proto::WatchAudioTrack {
        index: 0,
        label: "Japanese".into(),
        lang: Some("ja".into()),
        codec: Some("aac".into()),
        channels: Some(2),
        is_default: true,
    }];
    source.audio_index = Some(0);
    let session = state
        .watch
        .create_session(NewSession {
            source,
            plan: LanePlan {
                lane: Lane::Remux {
                    playlist: PlaylistKind::Vod,
                    video: lanes::VideoCopy {
                        tag_hvc1: false,
                        strip_dv: false,
                    },
                    audio: AudioPlan::Copy,
                },
                handoff_reason: None,
                truth: "Same print".into(),
                print: "1080p".into(),
                mime: Some("video/mp4; codecs=\"avc1.640028,mp4a.40.2\"".into()),
            },
            keyframes_ms: Some(vec![0, 60_000, 120_000]),
            cue_index: Some(cue_index),
            start_secs: 0.0,
            meta: SessionMeta {
                title: "Episode 1".into(),
                media_id: "anime:1".into(),
                duration_secs: Some(150.0),
                preferred_subtitle_lang: Some("en".into()),
                ..Default::default()
            },
            owner_principal: "lan:127.0.0.1".into(),
            playback_id: "pb-emb".into(),
            audio_channels: Some(2),
            debrid_lease: None,
            addon_hold: None,
        })
        .unwrap();

    // First wire reply already carries embedded subtitle + auto_subtitle before OpenSubtitles.
    let wire = session.wire();
    assert_eq!(wire.subtitles.len(), 1);
    assert_eq!(wire.auto_subtitle, Some(0));
    assert!(wire.subtitles[0].progressive);
    assert_eq!(
        wire.subtitles[0].origin,
        Some(velvet_proto::SubtitleOrigin::Embedded)
    );

    let app = Router::new()
        .merge(routes::control_routes(state.clone()))
        .merge(routes::media_routes())
        .with_state(state.clone());
    let b_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b_base = format!("http://{}", b_listener.local_addr().unwrap());
    let b_srv = tokio::spawn(async move {
        let _ = axum::serve(b_listener, app).await;
    });

    let client = reqwest::Client::new();
    let hits_before = upstream_hits.load(Ordering::Relaxed);

    // Window 0 (?from=0) returns cleaned title-time WebVTT with NOTE velvet header.
    let vtt0 = client
        .get(format!("{b_base}{}&from=0", wire.subtitles[0].vtt_url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        vtt0.starts_with("WEBVTT\nNOTE velvet from=0.000 until=120.000 complete=0\n\n"),
        "{vtt0}"
    );
    assert!(
        vtt0.contains("00:00:05.000 --> 00:00:07.000\n<i>First window line</i>\n"),
        "{vtt0}"
    );
    assert!(
        !vtt0.contains("Second window sign"),
        "later window not leaked into 0..120s: {vtt0}"
    );
    let hits_after_first = upstream_hits.load(Ordering::Relaxed);
    assert!(hits_after_first > hits_before);

    // Repeat fetch of window 0 hits the single-flight window cache (0 extra upstream requests).
    let _ = client
        .get(format!("{b_base}{}&from=0", wire.subtitles[0].vtt_url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(
        upstream_hits.load(Ordering::Relaxed),
        hits_after_first,
        "cached window avoids upstream hit"
    );

    // Window 2 (?from=120) returns the top sign with complete=0 (start_win > 0) and line:6%.
    let vtt2 = client
        .get(format!("{b_base}{}&from=120", wire.subtitles[0].vtt_url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        vtt2.contains("00:02:10.000 --> 00:02:12.500 line:6%\nSecond window sign\n"),
        "{vtt2}"
    );

    // Native HLS segmented playlist (.m3u8) lists 60s segments; unknown track id returns 404.
    let m3u8 = client
        .get(format!("{b_base}{}", wire.subtitles[0].playlist_url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(m3u8.contains("&seg=0") && m3u8.contains("&seg=2"), "{m3u8}");
    let hls_seg0 = client
        .get(format!("{b_base}{}&seg=0", wire.subtitles[0].vtt_url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        hls_seg0.contains("X-TIMESTAMP-MAP=MPEGTS:0,LOCAL:00:00:00.000"),
        "{hls_seg0}"
    );
    let bad_m3u8 = client
        .get(format!(
            "{b_base}/api/v1/watch/{}/subs/99.m3u8{}",
            session.sid,
            session.media_query()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_m3u8.status(), reqwest::StatusCode::NOT_FOUND);

    // Subtitle fetches never renew media bytes_served or start ffmpeg.
    assert_eq!(session.bytes_served(), 0);
    assert_eq!(state.watch.running_children().await, 0);

    b_srv.abort();
    u_srv.abort();
    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(&data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_play_embedded_mkv_subtitles_are_device_bound_and_windowed() {
    use axum::{Router, http::HeaderMap, response::IntoResponse, routing::get};
    use std::sync::atomic::AtomicUsize;

    fn id_b(id: u32) -> Vec<u8> {
        let bytes = id.to_be_bytes();
        let skip = bytes.iter().position(|&b| b != 0).unwrap_or(3);
        bytes[skip..].to_vec()
    }
    fn el(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = id_b(id);
        let mut sz = (payload.len() as u64).to_be_bytes();
        sz[0] = 0x01;
        out.extend_from_slice(&sz);
        out.extend_from_slice(payload);
        out
    }
    fn u_el(id: u32, v: u64) -> Vec<u8> {
        el(id, &v.to_be_bytes())
    }
    fn s_el(id: u32, s: &str) -> Vec<u8> {
        el(id, s.as_bytes())
    }
    fn block_group(track_num: u8, payload: &[u8]) -> Vec<u8> {
        let mut body = vec![0x80 | track_num, 0x00, 0x00, 0x00];
        body.extend_from_slice(payload);
        el(0xA0, &el(0xA1, &body))
    }

    let ass_hdr = "[Script Info]\nWrapStyle: 0\n\n[V4+ Styles]\nFormat: Name, Bold, Italic, Underline, Alignment\nStyle: Default,0,0,0,2\n";
    let info = el(0x1549_A966, &u_el(0x2A_D7B1, 1_000_000));
    let audio_jp = el(
        0xAE,
        &[
            u_el(0xD7, 2),
            u_el(0x83, 2),
            s_el(0x86, "A_AAC"),
            s_el(0x22_B59C, "jpn"),
        ]
        .concat(),
    );
    let sub_en = el(
        0xAE,
        &[
            u_el(0xD7, 3),
            u_el(0x83, 17),
            s_el(0x86, "S_TEXT/ASS"),
            s_el(0x22_B59C, "eng"),
            s_el(0x536E, "English Full"),
            el(0x63A2, ass_hdr.as_bytes()),
        ]
        .concat(),
    );
    let tracks = el(0x1654_AE6B, &[audio_jp, sub_en].concat());
    let seek = |target: u32, pos: u64| {
        el(
            0x4DBB,
            &[el(0x53AB, &id_b(target)), u_el(0x53AC, pos)].concat(),
        )
    };
    let seek_len = el(
        0x114D_9B74,
        &[
            seek(0x1549_A966, 0),
            seek(0x1654_AE6B, 0),
            seek(0x1C53_BB6B, 0),
        ]
        .concat(),
    )
    .len() as u64;
    let info_at = seek_len;
    let tracks_at = info_at + info.len() as u64;
    let cluster_at = tracks_at + tracks.len() as u64;

    let mut cluster_payload = u_el(0xE7, 0);
    let rel1 = cluster_payload.len() as u64;
    cluster_payload.extend_from_slice(&block_group(3, b"1,0,Default,,0,0,0,,Domain Expansion"));
    let cluster = el(0x1F43_B675, &cluster_payload);

    let cp = |t: u64, d: u64, rel: u64| {
        el(
            0xBB,
            &[
                u_el(0xB3, t),
                el(
                    0xB7,
                    &[
                        u_el(0xF7, 3),
                        u_el(0xF1, cluster_at),
                        u_el(0xF0, rel),
                        u_el(0xB2, d),
                    ]
                    .concat(),
                ),
            ]
            .concat(),
        )
    };
    let cues = el(0x1C53_BB6B, &cp(4_000, 2_000, rel1));
    let cues_at = cluster_at + cluster.len() as u64;
    let seekhead = el(
        0x114D_9B74,
        &[
            seek(0x1549_A966, info_at),
            seek(0x1654_AE6B, tracks_at),
            seek(0x1C53_BB6B, cues_at),
        ]
        .concat(),
    );
    let head = el(0x1A45_DFA3, &s_el(0x4282, "matroska"));
    let mkv_bytes = Arc::new(
        [
            head,
            el(
                0x1853_8067,
                &[seekhead, info, tracks, cluster, cues].concat(),
            ),
        ]
        .concat(),
    );

    let upstream_hits = Arc::new(AtomicUsize::new(0));
    let bytes_clone = mkv_bytes.clone();
    let hits_clone = upstream_hits.clone();
    let upstream_app = Router::new().route(
        "/jjk.mkv",
        get(move |headers: HeaderMap| {
            let bytes = bytes_clone.clone();
            let hits = hits_clone.clone();
            async move {
                hits.fetch_add(1, Ordering::Relaxed);
                let total = bytes.len();
                let range = headers
                    .get("range")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let (s, e) = range
                    .strip_prefix("bytes=")
                    .and_then(|r| r.split_once('-'))
                    .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
                    .unwrap_or((0, total - 1));
                let e = e.min(total - 1);
                (
                    axum::http::StatusCode::PARTIAL_CONTENT,
                    [
                        (
                            axum::http::header::CONTENT_RANGE,
                            format!("bytes {s}-{e}/{total}"),
                        ),
                        (axum::http::header::ETAG, "\"jjk-v1\"".to_string()),
                    ],
                    bytes[s..=e].to_vec(),
                )
                    .into_response()
            }
        }),
    );
    let u_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mkv_url = format!("http://{}/jjk.mkv", u_listener.local_addr().unwrap());
    let u_srv = tokio::spawn(async move {
        let _ = axum::serve(u_listener, upstream_app).await;
    });

    let data = scratch("direct-subs-tv");
    let cfg = crate::BrainConfig {
        data_dir: data.clone(),
        require_auth: true,
        ..Default::default()
    };
    let state = Arc::new(
        crate::BrainState::new(cfg, velvet_plugins::SecretConfig::default())
            .await
            .unwrap(),
    );
    state.watch.set_allow_private(true);

    // Enroll two TVs: lg-1 owns the play; lg-2 must be denied with zero upstream reads.
    let tv1_code = crate::identity::load_tv_pair_code(&data).unwrap();
    let tv1_token = state
        .exchange_pairing(
            std::net::IpAddr::from([127, 0, 0, 1]),
            &tv1_code,
            "LG 1",
            crate::EnrolledRole::Tv("lg-1".into()),
        )
        .await
        .unwrap();
    let tv2_code = crate::identity::load_tv_pair_code(&data).unwrap();
    let tv2_token = state
        .exchange_pairing(
            std::net::IpAddr::from([127, 0, 0, 1]),
            &tv2_code,
            "LG 2",
            crate::EnrolledRole::Tv("lg-2".into()),
        )
        .await
        .unwrap();

    let prober = crate::preflight::Prober::for_local_testing();
    let probe_report = prober.probe(&mkv_url, &[]).await.unwrap();
    let cue_read = prober
        .read_cue_index(&mkv_url, &[], Duration::from_secs(5))
        .await
        .unwrap();
    let facts = lanes::SourceFacts::from_container(
        &probe_report.facts,
        probe_report.facts.video_sample_entry,
    );
    let cue_index = Arc::new(cue_read.index);
    let hits_after_probe = upstream_hits.load(Ordering::Relaxed);

    state.watch.remember_source(
        SourceRecord::new(
            "pid-jjk".into(),
            mkv_url.clone(),
            Vec::new(),
            Some("Jujutsu.Kaisen.S01E01.mkv".into()),
            Some(mkv_bytes.len() as u64),
            None,
            None,
            (Some("anilist:113415".into()), Some(1), Some(1)),
        )
        .with_owner_device(Some("lg-1".into())),
    );
    state.watch.remember_probe(
        "pid-jjk",
        ProbedSource {
            facts,
            keyframes_ms: None,
            cue_index: Some(cue_index),
        },
    );

    let b_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b_base = format!("http://{}", b_listener.local_addr().unwrap());
    let b_srv = tokio::spawn(
        axum::serve(b_listener, crate::http::create_router(state.clone())).into_future(),
    );
    let client = reqwest::Client::new();

    // Wrong TV device is refused with 403 and triggers ZERO upstream requests.
    let wrong_tv = client
        .get(format!("{b_base}/api/v1/streams/pid-jjk/tracks"))
        .bearer_auth(&tv2_token)
        .header("Origin", "file://tv.getvelvet-webos")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_tv.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(
        wrong_tv
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("file://tv.getvelvet-webos")
    );
    assert_eq!(
        upstream_hits.load(Ordering::Relaxed),
        hits_after_probe,
        "wrong device must never touch upstream"
    );

    // Unknown playback_id returns 404.
    let missing = client
        .get(format!("{b_base}/api/v1/streams/no-such-pid/tracks"))
        .bearer_auth(&tv1_token)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

    // Owning TV gets embedded MKV track + auto_subtitle + windowed VTT with CORS.
    let tracks_resp = client
        .get(format!("{b_base}/api/v1/streams/pid-jjk/tracks?start=0"))
        .bearer_auth(&tv1_token)
        .header("Origin", "file://tv.getvelvet-webos")
        .send()
        .await
        .unwrap();
    assert_eq!(tracks_resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        tracks_resp
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("file://tv.getvelvet-webos")
    );
    let body: serde_json::Value = tracks_resp.json().await.unwrap();
    assert_eq!(body["cues"], "present");
    assert_eq!(body["auto_subtitle"], 0);
    assert_eq!(body["subtitles"].as_array().unwrap().len(), 1);
    assert_eq!(
        body["subtitles"][0]["vtt_url"],
        "/api/v1/streams/pid-jjk/subs/0.vtt"
    );
    // Upstream debrid URL must never leak into the response.
    assert!(!body.to_string().contains(&mkv_url));

    let vtt_resp = client
        .get(format!("{b_base}/api/v1/streams/pid-jjk/subs/0.vtt?from=0"))
        .bearer_auth(&tv1_token)
        .header("Origin", "file://tv.getvelvet-webos")
        .send()
        .await
        .unwrap();
    assert_eq!(vtt_resp.status(), reqwest::StatusCode::OK);
    let vtt = vtt_resp.text().await.unwrap();
    assert!(vtt.contains("NOTE velvet from=0.000"), "{vtt}");
    assert!(vtt.contains("Domain Expansion"), "{vtt}");

    // Negative `from` rejected with 400.
    let bad_from = client
        .get(format!(
            "{b_base}/api/v1/streams/pid-jjk/subs/0.vtt?from=-5"
        ))
        .bearer_auth(&tv1_token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_from.status(), reqwest::StatusCode::BAD_REQUEST);

    // The LG can change its preferred language without changing audio or
    // replacing the play. An existing auto-pick must not survive that change.
    for (language, normalized, automatic) in [("fra", "fr", None), ("eng", "en", Some(0))] {
        let manifest = client
            .get(format!(
                "{b_base}/api/v1/streams/pid-jjk/tracks?preferred_subtitle_lang={language}"
            ))
            .bearer_auth(&tv1_token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(manifest["preferred_subtitle_lang"], normalized);
        assert_eq!(manifest["auto_subtitle"].as_u64(), automatic);
    }

    // The TV is now on Everyone. A delayed request with the original
    // profile's header follows the lease even on a cold subtitle cache.
    let mut named = crate::profiles::everyone(&state).await.unwrap();
    named.profile.id = format!("profile:{}", uuid::Uuid::new_v4());
    named.profile.name = "Kai".into();
    named.playback.subtitle_lang = "fr".into();
    named.playback.subtitle_default = "off".into();
    named.profile.subtitle_language = Some("fr".into());
    state.db.store_profile(&named).await.unwrap();
    let mut source = state.watch.source("pid-jjk").unwrap();
    source.source_id = "pid-kai".into();
    state.watch.remember_source(source);
    state
        .watch
        .remember_probe("pid-kai", (*state.watch.probed("pid-jjk").unwrap()).clone());
    let key =
        velvet_db::PlayheadKey::for_media(&named.profile.id, "anilist:113415", Some(1), Some(1));
    let owner = velvet_db::LeaseOwner {
        device: Some("lg-1".into()),
        peer: None,
        name: "LG".into(),
    };
    state
        .db
        .acquire_playhead(&key, &owner, "pid-kai", None)
        .await
        .unwrap();
    let get = |suffix: &str, viewer: &str| {
        client
            .get(format!("{b_base}/api/v1/streams/pid-kai/{suffix}"))
            .bearer_auth(&tv1_token)
            .header("x-velvet-profile", viewer)
    };
    for (suffix, viewer, language) in [
        ("tracks", named.profile.id.as_str(), "fr"),
        ("tracks?preferred_subtitle_lang=de", "household", "fr"),
        (
            "tracks?preferred_subtitle_lang=eng",
            named.profile.id.as_str(),
            "en",
        ),
        (
            "tracks?preferred_subtitle_lang=device_default",
            named.profile.id.as_str(),
            "fr",
        ),
    ] {
        let manifest = get(suffix, viewer)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(manifest["preferred_subtitle_lang"], language);
        assert!(
            manifest["auto_subtitle"].is_null(),
            "explicit Off wins even when the requested language is available"
        );
    }
    assert_eq!(
        get("tracks", "guest").send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let vtt = get("subs/0.vtt?from=0", &named.profile.id)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(vtt.contains("Domain Expansion"), "{vtt}");
    state
        .db
        .delete_viewer_data(&named.profile.id, &state.identity_fingerprint())
        .await
        .unwrap();
    assert_eq!(
        get("tracks", &named.profile.id)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );

    b_srv.abort();
    u_srv.abort();
    state.watch.shutdown().await;
    let _ = std::fs::remove_dir_all(&data);
}

#[cfg(unix)]
#[tokio::test]
async fn vod_early_eof_releases_ffmpeg_permit_while_keeping_segments() {
    let rig = fake(
        "vod-eof-permit",
        r#"
        for last; do :; done
        out=$(dirname "$last")
        printf 'init' > "$out/init.mp4"
        printf 'seg0' > "$out/0.m4s"
        printf 'seg1' > "$out/1.m4s"
        exit 0
        "#,
    );
    let session = rig.session(PlaylistKind::Vod, 0.0);
    // Fetching 0.m4s starts fake ffmpeg, which writes 0.m4s + 1.m4s and exits immediately.
    let seg0 = rig.service.vod_file(&session, Some(0)).await.unwrap();
    assert_eq!(read_scratch(seg0).await.unwrap(), b"seg0");

    // Wait briefly for the exited child to be observed, then pace via reap_once.
    let deadline = Instant::now() + Duration::from_secs(2);
    while rig.service.permits.available_permits() < supervisor::MAX_FFMPEG
        && Instant::now() < deadline
    {
        rig.service.reap_once().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        rig.service.permits.available_permits(),
        supervisor::MAX_FFMPEG,
        "early-EOF VOD child must release its global ffmpeg semaphore permit"
    );
    // Already-written segment 1.m4s stays servable without respawning ffmpeg.
    let seg1 = rig.service.vod_file(&session, Some(1)).await.unwrap();
    assert_eq!(read_scratch(seg1).await.unwrap(), b"seg1");
    assert_eq!(
        rig.service.permits.available_permits(),
        supervisor::MAX_FFMPEG
    );
    rig.service.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn event_remux_paces_lead_prunes_behind_and_bounds_scratch() {
    let rig = fake(
        "event-pace-prune",
        r#"
        for last; do :; done
        out=$(dirname "$last")
        printf 'init' > "$out/init.mp4"
        {
            printf '#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:20\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI="init.mp4"\n'
            for i in 0 1 2 3 4 5; do
                printf 'seg-%d' "$i" > "$out/$i.m4s"
                printf '#EXTINF:20.000,\n%d.m4s\n' "$i"
            done
        } > "$out/index.m3u8.tmp"
        # Many writes: publish by rename (like ffmpeg's `-hls_flags temp_file`), never half-read.
        mv "$out/index.m3u8.tmp" "$out/index.m3u8"
        sleep 30
        "#,
    );
    let session = rig.session(PlaylistKind::Event, 0.0);
    let (generation, raw) = rig.service.event_playlist(&session).await.unwrap();
    let parsed = hls::event_segments(&raw).expect("event_segments parses ffmpeg playlist");
    assert_eq!(parsed.len(), 6);
    assert!((parsed[5].start - 100.0).abs() < 1e-6);

    // Lead is 6*20 - 20 = 100 s (> MAX_LEAD_SECS = 75 s) -> loopback pacing engaged!
    assert!(
        session.is_paced(),
        "event generation >75s ahead must engage loopback pacing"
    );

    // Viewer catches up to seg 5 (start=100s, cutoff=40s): lead drops to 0s (< RESUME_LEAD_SECS)
    // and seg 0 (0..20s) is strictly pruned while init.mp4 stays.
    let seg5 = rig
        .service
        .event_file(&session, generation, Some(5))
        .await
        .unwrap();
    assert_eq!(read_scratch(seg5).await.unwrap(), b"seg-5");
    assert!(
        !session.is_paced(),
        "catching up under RESUME_LEAD_SECS must unthrottle pacing"
    );

    let (_, dir, _) = session.generation_for_tests().await;
    let dir = dir.unwrap();
    assert!(dir.join("init.mp4").exists(), "init.mp4 is never pruned");
    assert!(
        !dir.join("0.m4s").exists(),
        "event segment >60s behind viewer must be pruned"
    );
    assert!(dir.join("5.m4s").exists());

    // Asking event_file for the already-pruned segment returns NotFound immediately (not Timeout).
    let t0 = Instant::now();
    assert_eq!(
        rig.service.event_file(&session, generation, Some(0)).await,
        Err(WatchError::NotFound)
    );
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "pruned event segment must fail fast"
    );

    rig.service.shutdown().await;
}

#[tokio::test]
async fn real_ffmpeg_remux_without_readrate_burst_matches_bookworm_5_1_argv() {
    let Ok(mut info) = supervisor::probe_ffmpeg().await else {
        eprintln!("skipping: no usable ffmpeg on this machine");
        return;
    };
    let dir = scratch("bookworm-5-1");
    let mkv = dir.join("avc-aac.mkv");
    let status = tokio::process::Command::new(&info.path)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=24",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "12",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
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
            "-b:a",
            "128k",
            "-cluster_time_limit",
            "2000",
        ])
        .arg(&mkv)
        .status()
        .await;
    if !matches!(status, Ok(s) if s.success()) {
        eprintln!("skipping: ffmpeg/libx264 unavailable");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    let size_bytes = std::fs::metadata(&mkv).unwrap().len();
    let url = serve_file(mkv.clone()).await;
    let prober = crate::preflight::Prober::for_local_testing();
    let report = prober.probe(&url, &[]).await.unwrap();
    let facts = lanes::SourceFacts::from_container(&report.facts, None);
    let read = prober
        .read_cue_index(&url, &[], Duration::from_secs(5))
        .await;
    let keyframes_ms = read
        .ok()
        .map(|cue| cue.index.keyframes_ms)
        .filter(|ks| ks.len() >= 2);
    assert!(
        keyframes_ms.is_some(),
        "fixture MKV must carry >=2 Cues keyframes for VOD remux"
    );

    // Simulate Debian Bookworm FFmpeg 5.1 (no `-readrate_initial_burst` option).
    info.supports_readrate_initial_burst = false;
    let service = Arc::new(WatchService::new(&dir.join("data")).unwrap());
    service.set_allow_private(true);
    service.set_ffmpeg_for_tests(Some(info));

    let plan = lanes::plan_lane(
        &facts,
        &chrome(),
        &Env {
            ffmpeg: true,
            locality: Locality::Lan,
        },
        false,
    );
    assert!(matches!(plan.lane, Lane::Remux { .. }));
    assert_eq!(plan.handoff_reason, None);
    assert_eq!(plan.truth, "Same print");

    let duration_secs = facts.duration_ms.map(|ms| ms as f64 / 1000.0);
    let source = SourceRecord::new(
        "bookworm-mkv".into(),
        url,
        vec![],
        Some("avc-aac.mkv".into()),
        Some(size_bytes),
        None,
        None,
        (Some("movie:25".into()), None, None),
    )
    .with_facts(&facts);
    let session = service
        .create_session(NewSession {
            source,
            plan,
            keyframes_ms,
            cue_index: None,
            start_secs: 0.0,
            meta: SessionMeta {
                title: "Issue 25 MKV".into(),
                media_id: "movie:25".into(),
                duration_secs,
                ..Default::default()
            },
            owner_principal: "lan:test".into(),
            playback_id: "pb-25".into(),
            audio_channels: Some(2),
            debrid_lease: None,
            addon_hold: None,
        })
        .unwrap();

    let init = service.vod_file(&session, None).await.unwrap();
    let init_bytes = read_scratch(init).await.unwrap();
    assert!(init_bytes.windows(4).any(|w| w == b"ftyp"));
    assert!(init_bytes.windows(4).any(|w| w == b"moov"));

    let seg0 = service.vod_file(&session, Some(0)).await.unwrap();
    let seg0_bytes = read_scratch(seg0).await.unwrap();
    assert!(seg0_bytes.windows(4).any(|w| w == b"moof"));
    assert!(seg0_bytes.windows(4).any(|w| w == b"mdat"));

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn issue_25_mkv_without_ffmpeg_reports_ffmpeg_missing_in_plan_and_session() {
    use velvet_proto::{
        CommitResponse, DeviceProfile, HandoffReason, NowPlayingState, PlanResponse, RemoteEvent,
        WatchLane,
    };

    let Ok(info) = supervisor::probe_ffmpeg().await else {
        eprintln!("skipping: no usable ffmpeg on this machine");
        return;
    };
    let dir = scratch("issue-25-no-ffmpeg");
    let mkv = dir.join("sample.mkv");
    let status = tokio::process::Command::new(&info.path)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=24",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "4",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
        ])
        .arg(&mkv)
        .status()
        .await;
    if !matches!(status, Ok(s) if s.success()) {
        eprintln!("skipping: ffmpeg/libx264 unavailable");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    let size_bytes = std::fs::metadata(&mkv).unwrap().len();
    let url = serve_file(mkv.clone()).await;
    let prober = crate::preflight::Prober::for_local_testing();
    let mkv_report = prober.probe(&url, &[]).await.unwrap();
    let mkv_facts = lanes::SourceFacts::from_container(&mkv_report.facts, None);

    let brain_data = dir.join("brain-data");
    std::fs::create_dir_all(&brain_data).unwrap();
    let config = crate::config::BrainConfig {
        bind_addr: "127.0.0.1:0".into(),
        data_dir: brain_data.clone(),
        plugins_dir: brain_data.join("plugins"),
        secrets_path: brain_data.join("secrets.toml"),
        ..Default::default()
    };
    let state = Arc::new(
        crate::BrainState::new(config, velvet_plugins::SecretConfig::default())
            .await
            .unwrap(),
    );
    state.watch.set_allow_private(true);
    state.watch.set_ffmpeg_for_tests(None);

    let tv_id = "tv-issue25";
    let playback_id = "pb-mkv-25";
    state.watch.remember_source(SourceRecord::new(
        playback_id.into(),
        url,
        vec![],
        Some("sample.mkv".into()),
        Some(size_bytes),
        None,
        None,
        (Some("movie:25".into()), None, None),
    ));
    state.watch.remember_probe(
        playback_id,
        ProbedSource {
            facts: mkv_facts,
            keyframes_ms: None,
            cue_index: None,
        },
    );
    let (tv, _rx) = state.hub.connect().unwrap();
    state.hub.handle_event(
        tv,
        RemoteEvent::RegisterDevice {
            profile: DeviceProfile::fire_tv_aftdct31(tv_id),
        },
    );
    state.hub.handle_event(
        tv,
        RemoteEvent::DeviceState {
            device_id: tv_id.into(),
            device_name: "Living Room".into(),
            screen: "player".into(),
            telemetry: None,
            now_playing: Some(NowPlayingState {
                display_season: None,
                media_id: "movie:25".into(),
                title: "Issue 25 Sample".into(),
                subtitle: None,
                position_secs: 10.0,
                duration_secs: 4.0,
                paused: false,
                stream_badge: String::new(),
                playback_id: Some(playback_id.into()),
                next_episode: None,
                skip_offer: None,
                audio_track: None,
                subtitle_track: None,
                season: None,
                episode: None,
            }),
        },
    );

    let brain_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", brain_listener.local_addr().unwrap());
    let brain_app = Router::new()
        .merge(crate::plans::routes())
        .merge(routes::control_routes(state.clone()))
        .merge(routes::media_routes())
        .with_state(state.clone());
    let brain_task = tokio::spawn(async move {
        let _ = axum::serve(brain_listener, brain_app).await;
    });

    let client = reqwest::Client::new();
    let plan: PlanResponse = client
        .post(format!("{base}/api/v1/plans"))
        .json(&serde_json::json!({
            "intent": "catch",
            "from": tv_id,
            "screen": chrome(),
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(plan.preview.lane, Some(WatchLane::Handoff));
    assert_eq!(
        plan.preview.handoff_reason,
        Some(HandoffReason::FfmpegMissing)
    );
    assert_eq!(
        plan.preview.truth.as_deref(),
        Some("Needs FFmpeg on Velvet Brain · Open in VLC")
    );

    let commit: CommitResponse = client
        .post(format!("{base}/api/v1/plans/{}/commit", plan.plan_id))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let watch = commit.watch.expect("handoff commit returns watch session");
    assert_eq!(watch.lane, WatchLane::Handoff);
    assert_eq!(watch.handoff_reason, Some(HandoffReason::FfmpegMissing));
    assert_eq!(watch.truth, "Needs FFmpeg on Velvet Brain · Open in VLC");

    // Rewrap the same H.264/AAC tracks into an MP4 sibling and verify catch upgrades to Direct
    // even with FFmpeg still absent.
    let mp4 = dir.join("sample.mp4");
    let mp4_status = tokio::process::Command::new(&info.path)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"])
        .arg(&mkv)
        .args(["-map", "0", "-c", "copy", "-movflags", "+faststart"])
        .arg(&mp4)
        .status()
        .await
        .unwrap();
    assert!(mp4_status.success());
    let mp4_size = std::fs::metadata(&mp4).unwrap().len();
    let mp4_url = serve_file(mp4.clone()).await;
    let mp4_report = prober.probe(&mp4_url, &[]).await.unwrap();
    let mp4_facts = lanes::SourceFacts::from_container(&mp4_report.facts, Some(*b"avc1"));
    state.watch.remember_source(SourceRecord::new(
        "pb-mp4-sibling".into(),
        mp4_url,
        vec![],
        Some("sample.mp4".into()),
        Some(mp4_size),
        None,
        None,
        (Some("movie:25".into()), None, None),
    ));
    state.watch.remember_probe(
        "pb-mp4-sibling",
        ProbedSource {
            facts: mp4_facts,
            keyframes_ms: None,
            cue_index: None,
        },
    );
    let sibling_plan: PlanResponse = client
        .post(format!("{base}/api/v1/plans"))
        .json(&serde_json::json!({
            "intent": "catch",
            "from": tv_id,
            "screen": chrome(),
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sibling_plan.preview.lane, Some(WatchLane::Direct));
    assert_eq!(sibling_plan.preview.handoff_reason, None);

    state.watch.shutdown().await;
    brain_task.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn real_ffmpeg_empty_hvcc_is_repaired_on_both_stream_and_hls_init() {
    let Ok(info) = supervisor::probe_ffmpeg().await else {
        eprintln!("skipping: no usable ffmpeg on this machine");
        return;
    };
    let dir = scratch("empty-hvcc-repair");
    let with_hdr = dir.join("hevc-with-hdr.mkv");
    let status = tokio::process::Command::new(&info.path)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=24:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=3",
            "-c:v",
            "libx265",
            "-x265-params",
            "repeat-headers=1:keyint=24:min-keyint=24:log-level=error",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            "-cluster_time_limit",
            "1000",
        ])
        .arg(&with_hdr)
        .status()
        .await;
    if !matches!(status, Ok(s) if s.success()) {
        eprintln!("skipping: ffmpeg/libx265 unavailable");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    // Strip Matroska CodecPrivate (EBML ID 0x63A2) by replacing it with an EBML Void (0xEC)
    // of identical byte length so Cues/offsets stay valid while the container has no hvcC.
    let mut raw = std::fs::read(&with_hdr).unwrap();
    let cp_idx = raw
        .windows(2)
        .position(|w| w == [0x63, 0xA2])
        .expect("libx265 MKV must contain CodecPrivate");
    let b0 = raw[cp_idx + 2];
    let (vlen, sz) = if (b0 & 0x80) != 0 {
        (1usize, usize::from(b0 & 0x7F))
    } else if (b0 & 0x40) != 0 {
        (
            2usize,
            (usize::from(b0 & 0x3F) << 8) | usize::from(raw[cp_idx + 3]),
        )
    } else {
        panic!("unexpected CodecPrivate VINT size header: {b0:#x}");
    };
    let total = 2 + vlen + sz;
    let void_el = if total - 2 <= 126 {
        let mut v = vec![0xEC, 0x80 | ((total - 2) as u8)];
        v.resize(total, 0);
        v
    } else {
        let rem = total - 3;
        let mut v = vec![0xEC, 0x40 | ((rem >> 8) as u8), (rem & 0xFF) as u8];
        v.resize(total, 0);
        v
    };
    raw[cp_idx..cp_idx + total].copy_from_slice(&void_el);
    let no_hdr = dir.join("hevc-no-hdr.mkv");
    std::fs::write(&no_hdr, &raw).unwrap();

    let size_bytes = std::fs::metadata(&no_hdr).unwrap().len();
    let url = serve_file(no_hdr.clone()).await;
    let prober = crate::preflight::Prober::for_local_testing();
    let report = prober.probe(&url, &[]).await.unwrap();
    let facts = lanes::SourceFacts::from_container(&report.facts, None);
    let read = prober
        .read_cue_index(&url, &[], Duration::from_secs(5))
        .await;
    let keyframes_ms = read
        .ok()
        .map(|cue| cue.index.keyframes_ms)
        .filter(|ks| ks.len() >= 2);
    assert!(
        keyframes_ms.is_some(),
        "fixture MKV must carry >=2 Cues keyframes for VOD remux"
    );

    let service = Arc::new(WatchService::new(&dir.join("data")).unwrap());
    service.set_allow_private(true);
    service.set_ffmpeg_for_tests(Some(info.clone()));

    let mut screen = chrome();
    screen.hevc = true;
    screen.hevc_10 = Some(true);
    let plan = lanes::plan_lane(
        &facts,
        &screen,
        &Env {
            ffmpeg: true,
            locality: Locality::Lan,
        },
        false,
    );
    assert!(
        matches!(
            plan.lane,
            Lane::Remux {
                video: lanes::VideoCopy { tag_hvc1: true, .. },
                ..
            }
        ),
        "expected hvc1 remux lane, got {:?}",
        plan.lane
    );

    let duration_secs = facts.duration_ms.map(|ms| ms as f64 / 1000.0);
    // 1) Streaming fMP4 path (/stream.mp4) repairs empty hvcC before serving chunk 0 and
    //    produces a valid decodable HEVC stream.
    let stream_session = service
        .create_session(NewSession {
            source: SourceRecord::new(
                "pb-hvcc-stream".into(),
                url.clone(),
                vec![],
                Some("hevc-no-hdr.mkv".into()),
                Some(size_bytes),
                None,
                None,
                (Some("movie:99".into()), None, None),
            )
            .with_facts(&facts),
            plan: plan.clone(),
            playback_id: "pb-hvcc-stream".into(),
            meta: SessionMeta {
                duration_secs,
                ..Default::default()
            },
            owner_principal: "test".into(),
            start_secs: 0.0,
            keyframes_ms: keyframes_ms.clone(),
            cue_index: None,
            debrid_lease: None,
            addon_hold: None,
            audio_channels: Some(2),
        })
        .unwrap();
    let pipe = service
        .open_stream(&stream_session, Some(0.0), stream_session.revision())
        .await
        .unwrap();
    let init_chunk = pipe.get_chunk(0, &|_| {}).expect("repaired init chunk");
    assert!(
        !hvcc::hevc_config_is_empty(&init_chunk),
        "stream init chunk must carry rebuilt non-empty hvcC"
    );
    let frag1 = pipe.get_chunk(1, &|_| {}).expect("first media fragment");
    let combined_mp4 = dir.join("repaired-stream.mp4");
    std::fs::write(
        &combined_mp4,
        [init_chunk.as_ref(), frag1.as_ref()].concat(),
    )
    .unwrap();
    let decode = tokio::process::Command::new(&info.path)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(&combined_mp4)
        .args(["-frames:v", "1", "-f", "null", "-"])
        .status()
        .await
        .unwrap();
    assert!(decode.success(), "repaired stream.mp4 must decode cleanly");

    // 2) HLS init.mp4 path (covers MSE HLS AND Safari native HLS) repairs empty hvcC on serve
    //    even on a fresh session without a pre-warmed stream cache.
    let hls_session = service
        .create_session(NewSession {
            source: SourceRecord::new(
                "pb-hvcc-hls".into(),
                url,
                vec![],
                Some("hevc-no-hdr.mkv".into()),
                Some(size_bytes),
                None,
                None,
                (Some("movie:100".into()), None, None),
            )
            .with_facts(&facts),
            plan,
            playback_id: "pb-hvcc-hls".into(),
            meta: SessionMeta {
                duration_secs,
                ..Default::default()
            },
            owner_principal: "test".into(),
            start_secs: 0.0,
            keyframes_ms,
            cue_index: None,
            debrid_lease: None,
            addon_hold: None,
            audio_channels: Some(2),
        })
        .unwrap();
    let init_path = service.vod_file(&hls_session, None).await.unwrap();
    let raw_disk_init = read_scratch(init_path.clone()).await.unwrap();
    assert!(
        hvcc::hevc_config_is_empty(&raw_disk_init),
        "raw ffmpeg HLS init.mp4 reproduces empty hvcC"
    );
    let served_init = read_init_segment(&hls_session, init_path).await.unwrap();
    assert!(
        !hvcc::hevc_config_is_empty(&served_init),
        "served HLS init.mp4 must carry rebuilt non-empty hvcC"
    );
    assert!(
        hls_session.cached_hvcc_bytes().is_some(),
        "rebuilt hvcC should be cached on the session"
    );
    let seg0_path = service.vod_file(&hls_session, Some(0)).await.unwrap();
    let seg0_bytes = read_scratch(seg0_path).await.unwrap();
    let combined_hls = dir.join("repaired-hls.mp4");
    std::fs::write(
        &combined_hls,
        [served_init.as_slice(), seg0_bytes.as_slice()].concat(),
    )
    .unwrap();
    let decode_hls = tokio::process::Command::new(&info.path)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(&combined_hls)
        .args(["-frames:v", "1", "-f", "null", "-"])
        .status()
        .await
        .unwrap();
    assert!(
        decode_hls.success(),
        "repaired HLS init.mp4 + 0.m4s must decode cleanly"
    );

    service.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
