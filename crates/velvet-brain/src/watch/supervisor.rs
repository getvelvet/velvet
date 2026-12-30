//! `ffmpeg` discovery, the fixed remux argv, and child supervision.
//!
//! * Probed at boot (`ffmpeg -version`) and retried on demand after transient failures.
//! * Fixed argv: a forced demuxer, `http,tcp` only, a read timeout, real-time read rate
//!   after a 24 s burst, a loopback-only input URL (never the upstream), and a private
//!   output directory. Nothing a client sends reaches the command line except numbers the
//!   brain parsed itself.
//! * At most [`MAX_FFMPEG`] children run brain-wide (one per session). Every child is
//!   `kill_on_drop`, and stopping one is `SIGTERM`, a 2 s grace, `SIGKILL`, then `wait`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::process::{Child, ChildStdout};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::preflight::model::Container;
use crate::process;

use super::lanes::{AudioPlan, PlaylistKind, VideoCopy};

/// Concurrent `ffmpeg` children brain-wide.
pub const MAX_FFMPEG: usize = 2;
/// Grace between `SIGTERM` and `SIGKILL`.
pub const TERM_GRACE: Duration = Duration::from_secs(2);
/// How long `ffmpeg` waits on a read of its input before it gives up.
pub const RW_TIMEOUT: Duration = Duration::from_secs(10);
/// The same, when the input is a stream the brain relays from an addon:
/// the addon may take most of the 20 s it has to answer a range with its
/// head (`docs/AIOSTREAMS.md`, section 5).
pub const ADDON_RW_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegInfo {
    pub path: PathBuf,
    /// First line of `ffmpeg -version` (diagnostics only).
    pub version: String,
    /// True when this `ffmpeg` binary supports `-readrate_initial_burst` (FFmpeg 6.1+).
    /// Older builds (such as Debian Bookworm's FFmpeg 5.1) omit `-readrate` /
    /// `-readrate_initial_burst` and rely on Velvet's closed-loop loopback pacing so
    /// startup stays instant instead of failing with an unrecognized option.
    pub supports_readrate_initial_burst: bool,
}

/// Detect whether `ffmpeg -hide_banner -h long` advertises `-readrate_initial_burst`.
pub(crate) fn parse_readrate_initial_burst_support(help_output: &str) -> bool {
    help_output.lines().any(|line| {
        line.split_whitespace()
            .next()
            .is_some_and(|tok| tok == "-readrate_initial_burst")
    })
}

/// A `-version`/`-h` probe. It keeps the brain's environment: a build that finds its shared
/// libraries through the loader path would otherwise look like no `ffmpeg` at all.
fn probe_command(path: &Path) -> tokio::process::Command {
    let mut cmd = process::tokio_command(path);
    cmd.env_remove("FFREPORT")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd
}

/// Allow for cold disks and shared libraries on a NAS, per invocation.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfmpegProbeError {
    NotFound,
    TimedOut,
    Failed,
}

/// Find and probe `ffmpeg` (`VELVET_FFMPEG`, `PATH`, and macOS Homebrew fallbacks).
pub async fn probe_ffmpeg() -> Result<FfmpegInfo, FfmpegProbeError> {
    probe_ffmpeg_with(crate::tools::find_ffmpeg(), tokio::process::Command::output).await
}

async fn probe_ffmpeg_with<F>(
    path: Option<PathBuf>,
    mut run: impl FnMut(&mut tokio::process::Command) -> F,
) -> Result<FfmpegInfo, FfmpegProbeError>
where
    F: Future<Output = std::io::Result<std::process::Output>>,
{
    let path = path.ok_or(FfmpegProbeError::NotFound)?;
    let output = tokio::time::timeout(
        PROBE_TIMEOUT,
        run(probe_command(&path).args(["-hide_banner", "-version"])),
    )
    .await
    .map_err(|_| FfmpegProbeError::TimedOut)?
    .map_err(|_| FfmpegProbeError::Failed)?;
    if !output.status.success() {
        return Err(FfmpegProbeError::Failed);
    }
    let version = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect();
    // Help is optional. If it stalls, use the same pacing as older ffmpeg builds.
    let supports_readrate_initial_burst = tokio::time::timeout(
        PROBE_TIMEOUT,
        run(probe_command(&path).args(["-hide_banner", "-h", "long"])),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .filter(|out| out.status.success())
    .is_some_and(|out| parse_readrate_initial_burst_support(&String::from_utf8_lossy(&out.stdout)));
    Ok(FfmpegInfo {
        path,
        version,
        supports_readrate_initial_burst,
    })
}

/// One remux generation's inputs (all brain-owned).
#[derive(Debug, Clone, PartialEq)]
pub struct RemuxArgs {
    /// `http://127.0.0.1:<port>/src/<sid>?k=<token>`: the loopback relay only.
    pub input_url: String,
    pub container: Container,
    /// Input seek (before `-i`), seconds.
    pub seek_secs: Option<f64>,
    pub start_number: u32,
    pub video: VideoCopy,
    pub audio: AudioPlan,
    pub audio_index: usize,
    /// Channels of the main audio track (the night mix pans 5.1 dialogue forward).
    pub audio_channels: Option<u8>,
    pub playlist: PlaylistKind,
    pub out_dir: PathBuf,
    /// Emit `-readrate 2 -readrate_initial_burst 36` when supported by the probed `ffmpeg`
    /// binary (FFmpeg 6.1+). When false (e.g. Debian Bookworm FFmpeg 5.1), omit both flags
    /// so startup bursts immediately while the loopback relay enforces closed-loop pacing.
    pub pace_readrate: bool,
    /// Cap `ffmpeg`'s pre-seek `avformat_find_stream_info` pass (`-probesize 32768
    /// -analyzeduration 50000 -fpsprobesize 0`) when the brain already parsed container & track
    /// metadata, keeping startup reads inside the 64 KiB probed RAM head.
    pub fast_probe: bool,
    /// Target fragment duration in microseconds for `remux_stream_argv` (e.g. `80_000` = 80 ms).
    pub stream_frag_duration_us: u32,
    /// `-rw_timeout`: [`RW_TIMEOUT`], or [`ADDON_RW_TIMEOUT`] for a relayed addon stream.
    pub rw_timeout: Duration,
}

/// The dialogue-forward night mix: centre-weighted stereo, then gentle compression and
/// loudness levelling for a quiet room.
pub fn night_filter(channels: Option<u8>) -> String {
    let levelling =
        "acompressor=threshold=0.125:ratio=3:attack=20:release=250,dynaudnorm=f=200:g=11:m=8";
    if channels.unwrap_or(2) >= 6 {
        format!("pan=stereo|c0=0.32*c0+0.5*c2+0.32*c4|c1=0.32*c1+0.5*c2+0.32*c5,{levelling}")
    } else {
        format!("aformat=channel_layouts=stereo,{levelling}")
    }
}

pub(super) fn demuxer(container: Container) -> &'static str {
    match container {
        Container::Mp4 => "mov",
        _ => "matroska",
    }
}

/// The fixed `ffmpeg` argv for one generation (pure; unit-tested).
pub fn remux_argv(args: &RemuxArgs) -> Vec<String> {
    let mut argv: Vec<String> = [
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "http,tcp",
        "-rw_timeout",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    // Microseconds.
    argv.push(args.rw_timeout.as_micros().to_string());
    if args.pace_readrate {
        argv.extend([
            "-readrate".into(),
            "2".into(),
            "-readrate_initial_burst".into(),
            "36".into(),
        ]);
    }
    if args.fast_probe {
        argv.extend([
            "-probesize".into(),
            "32768".into(),
            "-analyzeduration".into(),
            "50000".into(),
            "-fpsprobesize".into(),
            "0".into(),
        ]);
    }
    if let Some(seek) = args.seek_secs.filter(|s| *s > 0.0) {
        argv.extend([
            "-noaccurate_seek".into(),
            "-ss".into(),
            format!("{seek:.3}"),
        ]);
    }
    argv.extend([
        "-f".into(),
        demuxer(args.container).into(),
        "-i".into(),
        args.input_url.clone(),
    ]);
    argv.extend(["-map".into(), "0:v:0".into()]);
    if args.audio != AudioPlan::None {
        argv.extend(["-map".into(), format!("0:a:{}", args.audio_index)]);
    }
    argv.extend(["-c:v".into(), "copy".into()]);
    if args.video.tag_hvc1 {
        argv.extend(["-tag:v".into(), "hvc1".into()]);
    }
    if args.video.strip_dv {
        argv.extend(["-bsf:v".into(), "filter_units=remove_types=62|63".into()]);
    }
    match args.audio {
        AudioPlan::Copy => argv.extend(["-c:a".into(), "copy".into()]),
        AudioPlan::Aac { night } => {
            if night {
                argv.extend(["-af".into(), night_filter(args.audio_channels)]);
            }
            argv.extend(
                [
                    "-c:a",
                    "aac",
                    "-profile:a",
                    "aac_low",
                    "-ac",
                    "2",
                    "-ar",
                    "48000",
                    "-b:a",
                    "160k",
                ]
                .iter()
                .map(|s| (*s).to_string()),
            );
        }
        AudioPlan::None => argv.push("-an".into()),
    }
    argv.push("-sn".into());
    argv.push("-dn".into());
    if args.playlist == PlaylistKind::Vod {
        // Keep the absolute VOD timeline, shifting only when AAC priming dips below zero.
        argv.extend([
            "-copyts".into(),
            "-avoid_negative_ts".into(),
            "make_non_negative".into(),
        ]);
    } else {
        argv.extend(["-avoid_negative_ts".into(), "make_zero".into()]);
    }
    argv.extend(["-max_muxing_queue_size".into(), "2048".into()]);
    let dir = args.out_dir.display().to_string();
    argv.extend(
        [
            "-f",
            "hls",
            // Cut at every keyframe: segments match the Cues grid exactly, from any start.
            "-hls_time",
            "0.001",
            "-hls_list_size",
            "0",
            "-hls_segment_type",
            "fmp4",
            "-hls_flags",
            "temp_file",
            "-hls_segment_options",
            "movflags=+frag_discont",
            "-hls_fmp4_init_filename",
            "init.mp4",
        ]
        .iter()
        .map(|s| (*s).to_string()),
    );
    if args.playlist == PlaylistKind::Event {
        argv.extend(["-hls_playlist_type".into(), "event".into()]);
    }
    argv.extend([
        "-start_number".into(),
        args.start_number.to_string(),
        "-hls_segment_filename".into(),
        format!("{dir}/%d.m4s"),
        format!("{dir}/index.m3u8"),
    ]);
    argv
}

/// The fixed `ffmpeg` argv for sub-GOP streaming fragmented-MP4 over `pipe:1` (MSE fast path).
/// Uses `delay_moov` (required for AC-3/EAC-3 copy as well as AAC transcode) and 200 ms
/// fragments so Frame 0 arrives immediately without waiting for a full 2–10 s GOP.
pub fn remux_stream_argv(args: &RemuxArgs) -> Vec<String> {
    let mut argv: Vec<String> = [
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "http,tcp",
        "-rw_timeout",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    argv.push(args.rw_timeout.as_micros().to_string());
    if args.pace_readrate {
        argv.extend([
            "-readrate".into(),
            "2".into(),
            "-readrate_initial_burst".into(),
            "36".into(),
        ]);
    }
    if args.fast_probe {
        argv.extend([
            "-probesize".into(),
            "32768".into(),
            "-analyzeduration".into(),
            "50000".into(),
            "-fpsprobesize".into(),
            "0".into(),
        ]);
    }
    if let Some(seek) = args.seek_secs.filter(|s| *s > 0.0) {
        argv.extend([
            "-noaccurate_seek".into(),
            "-ss".into(),
            format!("{seek:.3}"),
        ]);
    }
    argv.extend([
        "-f".into(),
        demuxer(args.container).into(),
        "-i".into(),
        args.input_url.clone(),
        "-map".into(),
        "0:v:0".into(),
    ]);
    if args.audio != AudioPlan::None {
        argv.extend(["-map".into(), format!("0:a:{}", args.audio_index)]);
    }
    argv.extend(["-c:v".into(), "copy".into()]);
    if args.video.tag_hvc1 {
        argv.extend(["-tag:v".into(), "hvc1".into()]);
    }
    if args.video.strip_dv {
        argv.extend(["-bsf:v".into(), "filter_units=remove_types=62|63".into()]);
    }
    match args.audio {
        AudioPlan::Copy => argv.extend(["-c:a".into(), "copy".into()]),
        AudioPlan::Aac { night } => {
            if night {
                argv.extend(["-af".into(), night_filter(args.audio_channels)]);
            }
            argv.extend(
                [
                    "-c:a",
                    "aac",
                    "-profile:a",
                    "aac_low",
                    "-ac",
                    "2",
                    "-ar",
                    "48000",
                    "-b:a",
                    "160k",
                ]
                .iter()
                .map(|s| (*s).to_string()),
            );
        }
        AudioPlan::None => argv.push("-an".into()),
    }
    argv.push("-sn".into());
    argv.push("-dn".into());
    if args.playlist == PlaylistKind::Vod {
        argv.extend([
            "-copyts".into(),
            "-avoid_negative_ts".into(),
            "make_non_negative".into(),
        ]);
    } else {
        argv.extend(["-avoid_negative_ts".into(), "make_zero".into()]);
    }
    let frag_us = args.stream_frag_duration_us.max(40_000).to_string();
    argv.extend([
        "-max_muxing_queue_size".into(),
        "2048".into(),
        "-f".into(),
        "mp4".into(),
        "-movflags".into(),
        "+delay_moov+default_base_moof+frag_keyframe+frag_discont".into(),
        "-frag_duration".into(),
        frag_us,
        "-flush_packets".into(),
        "1".into(),
        "pipe:1".into(),
    ]);
    argv
}

/// One supervised child holding its global slot.
pub struct Supervised {
    child: Child,
    _permit: OwnedSemaphorePermit,
    pub started: Instant,
}

impl Supervised {
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Exited already?
    pub fn exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    /// Wait up to `grace` for an exiting child to finish and report whether it succeeded,
    /// terminating and reaping it if it hangs past `grace`.
    pub async fn wait_exit_ok(mut self, grace: Duration) -> bool {
        if let Ok(Some(status)) = self.child.try_wait() {
            return status.success();
        }
        if let Ok(Ok(status)) = tokio::time::timeout(grace, self.child.wait()).await {
            return status.success();
        }
        self.terminate().await;
        false
    }

    /// `SIGTERM`, [`TERM_GRACE`], `SIGKILL`, `wait` — always reaped. (Off Unix there is
    /// no `SIGTERM`: the child is killed and reaped straight away.)
    pub async fn terminate(mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id()
            && let Ok(pid) = i32::try_from(pid)
        {
            // SAFETY: plain `kill(2)` on our own child's pid, which has not been reaped
            // (`id()` is `None` once it has), so the pid cannot have been recycled.
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
            if tokio::time::timeout(TERM_GRACE, self.child.wait())
                .await
                .is_ok()
            {
                return;
            }
        }
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }
}

/// Why a child could not be started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnError {
    /// Every slot stayed taken for the whole wait (answered "busy").
    pub busy: bool,
}

/// Spawn `ffmpeg` with `argv` once a global slot is free (waits at most `wait`).
pub async fn spawn(
    info: &FfmpegInfo,
    argv: &[String],
    permits: &Arc<Semaphore>,
    wait: Duration,
    cwd: &Path,
) -> Result<Supervised, SpawnError> {
    let permit = tokio::time::timeout(wait, permits.clone().acquire_owned())
        .await
        .map_err(|_| SpawnError { busy: true })?
        .map_err(|_| SpawnError { busy: false })?;
    let child = process::tokio_command(&info.path)
        .args(argv)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // stderr would echo the loopback URL's token: never captured.
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| SpawnError { busy: false })?;
    Ok(Supervised {
        child,
        _permit: permit,
        started: Instant::now(),
    })
}

/// Spawn `ffmpeg` with piped `stdout` for zero-disk streaming fMP4 (`pipe:1`).
/// `stderr` remains `Stdio::null()` so loopback tokens can never leak.
pub async fn spawn_piped(
    info: &FfmpegInfo,
    argv: &[String],
    permits: &Arc<Semaphore>,
    wait: Duration,
) -> Result<(Supervised, ChildStdout), SpawnError> {
    let permit = tokio::time::timeout(wait, permits.clone().acquire_owned())
        .await
        .map_err(|_| SpawnError { busy: true })?
        .map_err(|_| SpawnError { busy: false })?;
    let mut child = process::tokio_command(&info.path)
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| SpawnError { busy: false })?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.start_kill();
        let _ = child.wait().await;
        return Err(SpawnError { busy: false });
    };
    Ok((
        Supervised {
            child,
            _permit: permit,
            started: Instant::now(),
        },
        stdout,
    ))
}

/// What an analysis child needs from the brain's environment just to load and open its
/// loopback socket. Winsock cannot initialize without the Windows directory.
#[cfg(windows)]
const SAMPLE_ENV: &[&str] = &["SystemRoot", "WINDIR"];
#[cfg(target_os = "macos")]
const SAMPLE_ENV: &[&str] = &["DYLD_LIBRARY_PATH"];
#[cfg(all(unix, not(target_os = "macos")))]
const SAMPLE_ENV: &[&str] = &["LD_LIBRARY_PATH"];

fn sample_env(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> impl Iterator<Item = (&'static str, std::ffi::OsString)> {
    SAMPLE_ENV
        .iter()
        .filter_map(move |&name| Some((name, var(name)?)))
}

/// Short-lived, read-only analysis child, behind playback in line for the CPU. No inherited
/// FFREPORT or proxy credentials.
pub(crate) fn sample_child(
    info: &FfmpegInfo,
    argv: &[String],
    stdin: Stdio,
) -> Option<tokio::process::Child> {
    let child = process::tokio_command(&info.path)
        .env_clear()
        .envs(sample_env(|name| std::env::var_os(name)))
        .args(argv)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    process::give_way(&child);
    Some(child)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::WatchService;

    #[tokio::test(start_paused = true)]
    async fn ffmpeg_timeout_is_shared_then_a_cold_retry_succeeds_despite_stalled_help() {
        let dir = tempfile::tempdir().unwrap();
        let service = WatchService::new(dir.path()).unwrap();
        let path = PathBuf::from("ffmpeg");
        let mut first =
            std::pin::pin!(service.probe_with(|| {
                probe_ffmpeg_with(Some(path.clone()), |_| std::future::pending())
            }));
        assert!(futures::poll!(&mut first).is_pending());
        assert_eq!(service.ffmpeg_version(), None);
        let (leader, waiter) = tokio::join!(
            first,
            service.probe_with(|| async { panic!("waiter launched another probe") }),
        );
        assert_eq!(leader, Err(FfmpegProbeError::TimedOut));
        assert_eq!(waiter, leader);
        assert_eq!(service.ffmpeg_version(), None);

        let retry = service.probe_with(|| {
            probe_ffmpeg_with(Some(path.clone()), |cmd| {
                let version = cmd.as_std().get_args().any(|arg| arg == "-version");
                async move {
                    if !version {
                        return std::future::pending().await;
                    }
                    // A cold start that exceeded the old three-second limit.
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    Ok(std::process::Output {
                        status: std::process::ExitStatus::default(),
                        stdout: b"ffmpeg version test\nconfiguration\n".to_vec(),
                        stderr: vec![],
                    })
                }
            })
        });
        let (result, concurrent) = tokio::join!(biased; retry, service.ffmpeg());
        let info = result.unwrap();
        assert_eq!(info.version, "ffmpeg version test");
        assert!(!info.supports_readrate_initial_burst);
        assert_eq!(concurrent, Some(info));
        assert_eq!(
            service.ffmpeg_version().as_deref(),
            Some("ffmpeg version test")
        );
        assert_eq!(service.ffmpeg().await, Some(info));
    }

    #[tokio::test]
    async fn ffmpeg_failed_launch_is_retryable_and_missing_binary_is_distinct() {
        let dir = tempfile::tempdir().unwrap();
        let service = WatchService::new(dir.path()).unwrap();
        let failed = service
            .probe_with(|| {
                probe_ffmpeg_with(Some("ffmpeg".into()), |_| async {
                    Err(std::io::ErrorKind::Interrupted.into())
                })
            })
            .await;
        assert_eq!(failed, Err(FfmpegProbeError::Failed));
        let missing = service
            .probe_with(|| probe_ffmpeg_with(None, |_| async { panic!("no executable to run") }))
            .await;
        assert_eq!(missing, Err(FfmpegProbeError::NotFound));
    }

    #[tokio::test]
    async fn ffmpeg_test_override_pins_absence() {
        let dir = tempfile::tempdir().unwrap();
        let service = WatchService::new(dir.path()).unwrap();
        service.set_ffmpeg_for_tests(None);
        let pinned = service
            .probe_with(|| async { panic!("pinned absence must skip discovery") })
            .await;
        assert_eq!(pinned, Err(FfmpegProbeError::NotFound));
        assert_eq!(service.ffmpeg().await, None);
        assert_eq!(service.ffmpeg_version(), None);
    }

    fn args() -> RemuxArgs {
        RemuxArgs {
            input_url: "http://127.0.0.1:40000/src/abc?k=tok".into(),
            container: Container::Mkv,
            seek_secs: Some(6.25),
            start_number: 3,
            video: VideoCopy {
                tag_hvc1: true,
                strip_dv: true,
            },
            audio: AudioPlan::Aac { night: true },
            audio_index: 2,
            audio_channels: Some(6),
            playlist: PlaylistKind::Vod,
            out_dir: PathBuf::from("/data/watch/s1/gen-2"),
            pace_readrate: true,
            fast_probe: true,
            stream_frag_duration_us: 80_000,
            rw_timeout: RW_TIMEOUT,
        }
    }

    /// The sampling child starts from an empty environment plus only what the platform needs
    /// to load it and open a socket; the probe keeps everything but `FFREPORT`.
    #[test]
    fn analysis_children_keep_the_loader_environment_and_nothing_private() {
        let kept: Vec<_> = sample_env(|name| Some(format!("value of {name}").into())).collect();
        let names: Vec<_> = kept.iter().map(|(name, _)| *name).collect();
        #[cfg(windows)]
        assert_eq!(names, ["SystemRoot", "WINDIR"]);
        #[cfg(target_os = "macos")]
        assert_eq!(names, ["DYLD_LIBRARY_PATH"]);
        #[cfg(all(unix, not(target_os = "macos")))]
        assert_eq!(names, ["LD_LIBRARY_PATH"]);
        assert_eq!(kept[0].1, *format!("value of {}", names[0]));
        assert_eq!(sample_env(|_| None).count(), 0);

        let probe = probe_command(Path::new("ffmpeg"));
        let env: Vec<_> = probe.as_std().get_envs().collect();
        assert_eq!(env, [(std::ffi::OsStr::new("FFREPORT"), None)]);
        #[cfg(unix)]
        assert!(!format!("{:?}", probe.as_std()).contains("env -i"));
    }

    /// A stream the brain relays from an addon gets 25 s a read where every
    /// other source gets 10: nothing else about the command changes.
    #[test]
    fn a_relayed_addon_stream_gets_a_longer_read_timeout_and_nothing_else() {
        let plain = remux_argv(&args());
        let addon = remux_argv(&RemuxArgs {
            rw_timeout: ADDON_RW_TIMEOUT,
            ..args()
        });
        let at = plain.iter().position(|a| a == "-rw_timeout").unwrap() + 1;
        assert_eq!(
            (plain[at].as_str(), addon[at].as_str()),
            ("10000000", "25000000")
        );
        assert_eq!(plain.len(), addon.len());
        for (i, (a, b)) in plain.iter().zip(&addon).enumerate() {
            assert!(i == at || a == b, "{a} / {b}");
        }
    }

    #[test]
    fn argv_is_fixed_hardened_and_ordered() {
        let argv = remux_argv(&args());
        let joined = argv.join(" ");
        for must in [
            "-protocol_whitelist http,tcp",
            "-rw_timeout 10000000",
            "-readrate 2 -readrate_initial_burst 36",
            "-noaccurate_seek -ss 6.250 -f matroska -i http://127.0.0.1:40000/src/abc?k=tok",
            "-map 0:v:0 -map 0:a:2",
            "-tag:v hvc1",
            "-bsf:v filter_units=remove_types=62|63",
            "-c:a aac -profile:a aac_low -ac 2 -ar 48000 -b:a 160k",
            "-copyts -avoid_negative_ts make_non_negative",
            "-hls_segment_options movflags=+frag_discont",
            "-hls_segment_type fmp4",
            "-start_number 3",
            "/data/watch/s1/gen-2/%d.m4s",
        ] {
            assert!(joined.contains(must), "missing {must:?} in {joined}");
        }
        // `-ss` and the forced demuxer come before the input.
        let input = argv.iter().position(|a| a == "-i").unwrap();
        assert!(argv.iter().position(|a| a == "-ss").unwrap() < input);
        assert_eq!(argv[input - 1], "matroska");
        assert!(joined.contains("pan=stereo|c0=0.32*c0+0.5*c2+0.32*c4"));
        assert!(joined.contains("dynaudnorm"));
        assert!(!joined.contains("-hls_playlist_type"));
    }

    #[test]
    fn event_copy_lane_has_no_seek_copyts_or_filters() {
        let argv = remux_argv(&RemuxArgs {
            container: Container::Mp4,
            seek_secs: None,
            start_number: 0,
            video: VideoCopy {
                tag_hvc1: false,
                strip_dv: false,
            },
            audio: AudioPlan::Copy,
            playlist: PlaylistKind::Event,
            ..args()
        });
        let joined = argv.join(" ");
        assert!(!joined.contains("-ss"));
        assert!(!joined.contains("-copyts"));
        assert!(!joined.contains("-af"));
        assert!(joined.contains("-f mov -i http://127.0.0.1:40000/src/abc?k=tok"));
        assert!(joined.contains("-c:a copy"));
        assert!(joined.contains("-hls_playlist_type event"));
        assert_eq!(
            night_filter(Some(2)).split(',').next(),
            Some("aformat=channel_layouts=stereo")
        );
    }

    #[test]
    fn older_ffmpeg_without_readrate_burst_omits_readrate_flags_cleanly() {
        let argv = remux_argv(&RemuxArgs {
            pace_readrate: false,
            ..args()
        });
        let joined = argv.join(" ");
        assert!(joined.contains("-protocol_whitelist http,tcp"));
        assert!(joined.contains("-rw_timeout 10000000"));
        assert!(!joined.contains("-readrate"));
        assert!(!joined.contains("-readrate_initial_burst"));

        let bookworm_5_1_help = "\
-re                 read input at native frame rate; equivalent to -readrate 1\n\
-readrate speed     read input at specified rate\n";
        assert!(!parse_readrate_initial_burst_support(bookworm_5_1_help));

        let modern_6_1_plus_help = "\
-readrate <speed>   read input at specified rate\n\
-readrate_initial_burst <seconds>  The initial amount of input to burst read\n";
        assert!(parse_readrate_initial_burst_support(modern_6_1_plus_help));
        assert!(!parse_readrate_initial_burst_support(""));
    }

    #[test]
    fn stream_argv_uses_hardened_sub_gop_fmp4_pipe() {
        let argv = remux_stream_argv(&args());
        let joined = argv.join(" ");
        for must in [
            "-protocol_whitelist http,tcp",
            "-rw_timeout 10000000",
            "-readrate 2 -readrate_initial_burst 36",
            "-noaccurate_seek -ss 6.250 -f matroska -i http://127.0.0.1:40000/src/abc?k=tok",
            "-c:v copy",
            "-tag:v hvc1",
            "-bsf:v filter_units=remove_types=62|63",
            "-f mp4",
            "-movflags +delay_moov+default_base_moof+frag_keyframe+frag_discont",
            "-frag_duration 80000",
            "-probesize 32768 -analyzeduration 50000 -fpsprobesize 0",
            "-flush_packets 1",
            "pipe:1",
        ] {
            assert!(joined.contains(must), "missing {must:?} in {joined}");
        }
        assert!(!joined.contains("-hls_time"));
    }
}
