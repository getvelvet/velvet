//! One revocable, low-priority decoder. Playback never acquires this permit.
use super::vad::{self, Window};
use crate::{
    BrainState,
    preflight::{mkv::clusters, model::Container},
    watch::{
        ProbedSource, SourceRecord,
        sample_proxy::{Budget, LIMIT, Projection, Reader},
    },
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    sync::{OwnedSemaphorePermit, watch},
    time::{Instant, timeout_at},
};

pub fn plan(duration: i64, size: u64, cues: &[(i64, i64)]) -> Option<(Vec<i64>, i64)> {
    if !(120_000..=86_400_000).contains(&duration) || size == 0 {
        return None;
    }
    // Reserve 32 MiB for probing, seek preroll and interleaving overhead.
    let len =
        (((LIMIT - (32 << 20)) * duration as u64 / size / 6).min(25_000) as i64).min(duration / 9);
    if len < 10_000 {
        return None;
    }
    let mut starts: Vec<i64> = cues
        .iter()
        .map(|c| c.0)
        .filter(|&t| t >= 0 && t < duration)
        .collect();
    starts.sort_unstable();
    let mut chosen: Vec<i64> = vec![];
    for q in [0, 3, 1, 2, 0, 3] {
        let lo = duration * q / 4;
        let hi = duration * (q + 1) / 4 - len;
        // Leave room for a second non-overlapping window in each end quarter.
        let hi = if chosen.len() < 2 { hi - len } else { hi };
        let center = (lo + hi) / 2;
        let best = (lo..=hi)
            .step_by(1000)
            .filter(|a| chosen.iter().all(|b| (a - b).abs() >= len))
            .max_by_key(|&a| {
                (
                    starts.partition_point(|&t| t < a + len) - starts.partition_point(|&t| t < a),
                    -(center - a).abs(),
                )
            });
        if let Some(a) = best {
            chosen.push(a);
        }
    }
    (chosen.len() >= 5).then_some((chosen, len))
}

pub(super) fn args(
    url: &str,
    mp4: bool,
    seek: Option<i64>,
    len: i64,
    audio: usize,
    surround: bool,
) -> Vec<String> {
    let mut a = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "quiet",
        "-protocol_whitelist",
        "http,tcp",
        "-rw_timeout",
        "2500000",
        "-threads",
        "1",
        "-filter_threads",
        "1",
        "-probesize",
        "524288",
        "-analyzeduration",
        "500000",
    ]
    .map(String::from)
    .to_vec();
    if mp4 {
        a.extend(["-enable_drefs".into(), "0".into()]);
    }
    if let Some(start) = seek {
        a.extend(["-ss".into(), format!("{start}ms")]);
    }
    // FFmpeg's default (no -copyts) subtracts input start_time and accurate
    // -ss subtracts the requested start. Pad any later first audio PTS.
    let filter = if surround {
        "pan=3c|c0=FC|c1=FL|c2=FR,aresample=8000:async=1:first_pts=0"
    } else {
        "aresample=8000:async=1:first_pts=0"
    };
    a.extend(
        [
            "-f",
            if mp4 { "mov" } else { "matroska" },
            "-i",
            url,
            "-t",
            &format!("{len}ms"),
            "-map",
            &format!("0:a:{audio}"),
            "-vn",
            "-sn",
            "-dn",
            "-af",
            filter,
            "-ac",
            if surround { "3" } else { "1" },
            "-ar",
            "8000",
            "-f",
            "s16le",
            "pipe:1",
        ]
        .map(String::from),
    );
    a
}

/// The one decoder slot. Every child holds a share until it is reaped, so a cancelled job
/// can never leave its FFmpeg running beside the next job's.
pub type Slot = Arc<OwnedSemaphorePermit>;

pub(super) async fn decode(
    state: &BrainState,
    projection: Projection,
    argv: impl FnOnce(&str) -> Vec<String>,
    cap: usize,
    stop: &mut watch::Receiver<u64>,
    slot: &Slot,
) -> Option<Vec<u8>> {
    let info = state.watch.ffmpeg().await?;
    let reader = projection.reader.clone();
    let grant = projection.listen().await?;
    if stop.has_changed().ok()? {
        return None;
    }
    let child = crate::watch::supervisor::sample_child(info, &argv(&grant.url))?;
    let mut running = Running {
        grant: Some(grant),
        child: Some(child),
        slot: slot.clone(),
    };
    let child = running.child.as_mut()?;
    let mut pcm = Vec::with_capacity(cap + 1);
    let mut stdout = child.stdout.take()?.take((cap + 1) as u64);
    let mut shutdown = state.watch.shutdown_rx();
    let deadline = Instant::now() + Duration::from_secs(4);
    let read = tokio::select! {
        biased;
        _ = stop.changed() => false,
        _ = shutdown.wait_for(|v| *v) => false,
        res = timeout_at(deadline, stdout.read_to_end(&mut pcm)) => {
            matches!(res, Ok(Ok(_))) && pcm.len() <= cap && pcm.len() >= cap * 9 / 10
        }
    };
    // The audio is in. The source closes before the child is waited on, not after.
    running.grant.take();
    let ok = read
        && tokio::select! {
            biased;
            _ = stop.changed() => false,
            _ = shutdown.wait_for(|v| *v) => false,
            res = timeout_at(deadline, child.wait()) => {
                matches!(res, Ok(Ok(status)) if status.success())
            }
        };
    if !ok {
        reader.revoke();
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
    running.child.take();
    ok.then_some(pcm)
}

// Covers cancellation by the outer job deadline or runtime shutdown, too.
struct Running {
    grant: Option<crate::watch::sample_proxy::Grant>,
    child: Option<tokio::process::Child>,
    slot: Slot,
}
impl Drop for Running {
    fn drop(&mut self) {
        self.grant.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let slot = self.slot.clone();
            tokio::spawn(async move {
                let _ = child.wait().await;
                drop(slot);
            });
        }
    }
}
/// Attempts at one soundtrack that may end early once they have read from the source. Each one
/// can be what is starving the player, so they do not go on until the lease runs out.
const MAX_CUT_SHORT: u32 = 3;

/// Everything spent on one soundtrack, and what it has yielded. An attempt that is interrupted
/// leaves its finished windows here, and the next one carries on from them.
#[derive(Default)]
pub struct Reading {
    budget: Arc<Budget>,
    cut_short: AtomicU32,
    heard: Mutex<Heard>,
}
#[derive(Default)]
struct Heard {
    /// Where to listen, and for how long. Fixed once the first window is in.
    plan: (Vec<i64>, i64),
    windows: Vec<Window>,
}
impl Reading {
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn with_budget(bytes: u64) -> Self {
        Self {
            budget: Arc::new(Budget::of(bytes)),
            ..Self::default()
        }
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn bytes_left(&self) -> u64 {
        self.budget.bytes_left()
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn windows(&self) -> usize {
        self.heard().windows.len()
    }
    fn heard(&self) -> std::sync::MutexGuard<'_, Heard> {
        self.heard.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Interrupted too often to be worth another try.
    pub fn given_up(&self) -> bool {
        self.cut_short.load(Ordering::SeqCst) >= MAX_CUT_SHORT
    }
}

/// One attempt. Dropped before it is done, it counts against the soundtrack if it had read
/// anything upstream; one that only waited does not.
struct Attempt<'a> {
    reading: &'a Reading,
    had: u64,
    done: bool,
}
impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if !self.done && self.reading.budget.bytes_left() < self.had {
            self.reading.cut_short.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn sample(
    state: &BrainState,
    source: &SourceRecord,
    p: &ProbedSource,
    audio: usize,
    cues: &[(i64, i64)],
    mut stop: watch::Receiver<u64>,
    slot: Slot,
    reading: &Reading,
) -> Option<Vec<Window>> {
    let f = &p.facts;
    let size = f.size_bytes.or(source.size_bytes)?;
    let duration = i64::try_from(f.duration_ms?).ok()?;
    let (starts, len) = {
        let mut heard = reading.heard();
        if heard.windows.is_empty() {
            heard.plan = plan(duration, size, cues)?;
        }
        heard.plan.clone()
    };
    let track = f
        .audio_tracks
        .iter()
        .find(|a| a.stream_index == Some(audio) && !a.is_commentary)?;
    let surround = track.channels.is_some_and(|n| n >= 4);
    let mp4 = f.container == Container::Mp4;
    if !f.verified
        || (!mp4 && f.container != Container::Mkv)
        || !state.watch.upstream_allowed(source).await
    {
        return None;
    }
    let mut attempt = Attempt {
        reading,
        had: reading.budget.bytes_left(),
        done: false,
    };
    let reader = Reader::within(&state.watch, source, size, reading.budget.clone());
    let finished = reading.heard().windows.len();
    for start in starts.into_iter().skip(finished) {
        if stop.has_changed().ok()? {
            return None;
        }
        let (projection, t0, seek) = if !mp4
            && p.cue_index
                .as_ref()
                .is_none_or(|c| c.keyframe_positions.is_empty())
        {
            let (projection, t) = tokio::select! {
                biased;
                _ = stop.changed() => return None,
                p = clusters::project(reader.clone(), start, duration) => p?,
            };
            (projection, t, None)
        } else {
            (
                Projection {
                    reader: reader.clone(),
                    prefix: Arc::default(),
                    base: 0,
                },
                start,
                Some(start),
            )
        };
        let cap = len as usize * 16 * if surround { 3 } else { 1 };
        let pcm = decode(
            state,
            projection,
            |url| args(url, mp4, seek, len, audio, surround),
            cap,
            &mut stop,
            &slot,
        )
        .await?;
        let window = tokio::task::spawn_blocking(move || vad::detect(t0, &pcm, surround))
            .await
            .ok()?;
        reading.heard().windows.push(window);
    }
    reader.revoke();
    attempt.done = true;
    Some(reading.heard().windows.clone())
}
