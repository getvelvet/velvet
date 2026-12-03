//! `ffmpeg` discovery, the fixed remux argv, and child supervision.
//!
//! * Probed once at boot (`ffmpeg -version`); its presence only ever shows in diagnostics.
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

use tokio::process::{Child, Command};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::preflight::model::Container;

use super::lanes::{AudioPlan, PlaylistKind, VideoCopy};

/// Concurrent `ffmpeg` children brain-wide.
pub const MAX_FFMPEG: usize = 2;
/// Grace between `SIGTERM` and `SIGKILL`.
pub const TERM_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegInfo {
    pub path: PathBuf,
    /// First line of `ffmpeg -version` (diagnostics only).
    pub version: String,
}

/// Find and probe `ffmpeg` (`VELVET_FFMPEG`, else `ffmpeg` on `PATH`). `None` when absent.
pub async fn probe_ffmpeg() -> Option<FfmpegInfo> {
    let path = std::env::var_os("VELVET_FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"));
    let output = tokio::time::timeout(
        Duration::from_secs(3),
        Command::new(&path)
            .arg("-hide_banner")
            .arg("-version")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect();
    Some(FfmpegInfo { path, version })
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
}

/// The dialogue-forward night mix: centre-weighted stereo, then gentle compression and
/// loudness levelling for a quiet room.
pub fn night_filter(channels: Option<u8>) -> String {
    let levelling = "acompressor=threshold=0.125:ratio=3:attack=20:release=250,dynaudnorm=f=200:g=11:m=8";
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
        "-hide_banner", "-nostdin", "-loglevel", "error",
        "-protocol_whitelist", "http,tcp",
        "-rw_timeout", "10000000",
        "-readrate", "2",
        "-readrate_initial_burst", "36",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    if let Some(seek) = args.seek_secs.filter(|s| *s > 0.0) {
        argv.extend(["-noaccurate_seek".into(), "-ss".into(), format!("{seek:.3}")]);
    }
    argv.extend(["-f".into(), demuxer(args.container).into(), "-i".into(), args.input_url.clone()]);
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
                ["-c:a", "aac", "-profile:a", "aac_low", "-ac", "2", "-ar", "48000", "-b:a", "160k"]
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
        argv.extend(["-copyts".into(), "-avoid_negative_ts".into(), "make_non_negative".into()]);
    } else {
        argv.extend(["-avoid_negative_ts".into(), "make_zero".into()]);
    }
    argv.extend(["-max_muxing_queue_size".into(), "2048".into()]);
    let dir = args.out_dir.display().to_string();
    argv.extend(
        [
            "-f", "hls",
            // Cut at every keyframe: segments match the Cues grid exactly, from any start.
            "-hls_time", "0.001",
            "-hls_list_size", "0",
            "-hls_segment_type", "fmp4",
            "-hls_flags", "temp_file",
            "-hls_segment_options", "movflags=+frag_discont",
            "-hls_fmp4_init_filename", "init.mp4",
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

/// One supervised child holding its global slot.
pub struct Supervised {
    child: Child,
    _permit: OwnedSemaphorePermit,
    pub started: Instant,
    paused: bool,
}

impl Supervised {
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Exited already?
    pub fn exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    /// Pause a child running far ahead of the viewer (`SIGSTOP` on Unix) so scratch disk
    /// stays bounded without discarding the generation.
    pub fn pause(&mut self) {
        if self.paused {
            return;
        }
        #[cfg(unix)]
        if let Some(pid) = self.child.id()
            && let Ok(pid) = i32::try_from(pid)
        {
            // SAFETY: plain `kill(2)` on our own unreaped child pid.
            if unsafe { libc::kill(pid, libc::SIGSTOP) } == 0 {
                self.paused = true;
            }
        }
    }

    /// Resume a paused child (`SIGCONT` on Unix).
    pub fn resume(&mut self) {
        if !self.paused {
            return;
        }
        #[cfg(unix)]
        if let Some(pid) = self.child.id()
            && let Ok(pid) = i32::try_from(pid)
        {
            // SAFETY: plain `kill(2)` on our own unreaped child pid.
            unsafe {
                libc::kill(pid, libc::SIGCONT);
            }
        }
        self.paused = false;
    }

    /// `SIGTERM`, [`TERM_GRACE`], `SIGKILL`, `wait` — always reaped. (Off Unix there is
    /// no `SIGTERM`: the child is killed and reaped straight away.)
    pub async fn terminate(mut self) {
        self.resume();
        #[cfg(unix)]
        if let Some(pid) = self.child.id()
            && let Ok(pid) = i32::try_from(pid)
        {
            // SAFETY: plain `kill(2)` on our own child's pid, which has not been reaped
            // (`id()` is `None` once it has), so the pid cannot have been recycled.
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
            if tokio::time::timeout(TERM_GRACE, self.child.wait()).await.is_ok() {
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
    let child = Command::new(&info.path)
        .args(argv)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // stderr would echo the loopback URL's token: never captured.
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| SpawnError { busy: false })?;
    Ok(Supervised { child, _permit: permit, started: Instant::now(), paused: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> RemuxArgs {
        RemuxArgs {
            input_url: "http://127.0.0.1:40000/src/abc?k=tok".into(),
            container: Container::Mkv,
            seek_secs: Some(6.25),
            start_number: 3,
            video: VideoCopy { tag_hvc1: true, strip_dv: true },
            audio: AudioPlan::Aac { night: true },
            audio_index: 2,
            audio_channels: Some(6),
            playlist: PlaylistKind::Vod,
            out_dir: PathBuf::from("/data/watch/s1/gen-2"),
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
            video: VideoCopy { tag_hvc1: false, strip_dv: false },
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
        assert_eq!(night_filter(Some(2)).split(',').next(), Some("aformat=channel_layouts=stereo"));
    }
}
