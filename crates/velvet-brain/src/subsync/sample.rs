//! One revocable, low-priority decoder. Playback never acquires this permit.
//!
//! A Matroska soundtrack is cut out of its file here ([`Soundtrack`]) and fed to one FFmpeg a
//! window at a time, so starting it is paid for once, and it neither sees the video nor opens a
//! connection. The next window is only read if the last ones did not settle the question.
//! Anything else goes through the loopback projection, one FFmpeg per window.
use super::{
    correlate::Proof,
    vad::{self, Window},
};
use crate::{
    BrainState,
    preflight::{
        cues::CueIndex,
        mkv::{audio::Soundtrack, clusters},
        model::{AudioCodec, AudioTrack, Container},
    },
    watch::{
        ProbedSource, SourceOrigin, SourceRecord,
        sample_proxy::{Budget, Held, LIMIT, Projection, Reader},
        supervisor::sample_child,
    },
};
use std::{
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{OwnedSemaphorePermit, watch},
    time::{Instant, timeout, timeout_at},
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
            if surround { SURROUND } else { MONO },
        ]
        .map(String::from),
    );
    a.extend(pcm(surround));
    a
}
const MONO: &str = "aresample=8000:async=1:first_pts=0";
const SURROUND: &str = "pan=3c|c0=FC|c1=FL|c2=FR,aresample=8000:async=1:first_pts=0";
fn pcm(surround: bool) -> impl Iterator<Item = String> {
    let channels = if surround { "3" } else { "1" };
    ["-ac", channels, "-ar", "8000", "-f", "s16le", "pipe:1"]
        .into_iter()
        .map(String::from)
}

/// For a decoder fed copied windows on a clock of their own. It may open nothing but its pipes.
fn pipe_args(codec: AudioCodec, surround: bool) -> Vec<String> {
    let mut a: Vec<_> = [
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "quiet",
        "-protocol_whitelist",
        "pipe",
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
    if matches!(codec, AudioCodec::Dts | AudioCodec::DtsHd) {
        // The lossless layer only refines what the core already says out loud.
        a.extend(["-core_only", "1"].map(String::from));
    }
    let filter = if surround { SURROUND } else { MONO };
    let filter = if codec == AudioCodec::TrueHd {
        // 1200 frames a second cost more to pass around than to decode.
        format!("asetnsamples=n=2400:p=0,{filter}")
    } else {
        filter.into()
    };
    // Keep the clock as given, and hold nothing back: the next window waits on this one.
    a.extend(
        [
            "-copyts",
            "-f",
            "matroska",
            "-i",
            "pipe:0",
            "-map",
            "0:a:0",
            "-af",
            &filter,
            "-flush_packets",
            "1",
        ]
        .map(String::from),
    );
    a.extend(pcm(surround));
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
    let child = sample_child(info, &argv(&grant.url), Stdio::null())?;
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
    plan: Vec<(i64, i64)>,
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

/// What listening came to.
pub enum Verdict {
    /// The subtitle is in sync. Not everything was read, only enough to prove that.
    InSync,
    /// Everything there was to hear.
    Heard(Vec<Window>),
}

/// The soundtrack to decode for `track`. A TrueHD track costs ten times what the AC-3 made from
/// the same mix does, and discs carry both. Only a surround track in the same language will do:
/// a stereo one may be a commentary nobody labelled.
fn cheapest<'a>(track: &'a AudioTrack, tracks: &'a [AudioTrack]) -> &'a AudioTrack {
    if track.codec != AudioCodec::TrueHd {
        return track;
    }
    let twin = |t: &&AudioTrack| {
        matches!(t.codec, AudioCodec::Ac3 | AudioCodec::Eac3)
            && t.channels.is_some_and(|n| n >= 6)
            && !t.is_commentary
            && t.stream_index.is_some()
            && t.lang.is_some()
            && t.lang == track.lang
    };
    tracks.iter().find(twin).unwrap_or(track)
}

/// Lead-in for a decoder to find its feet, and run-out so that nothing of the window is still
/// inside it when the input pauses.
const MARGIN: i64 = 300;
/// Between two windows on the decoder's clock. FFmpeg fills a jump over 100 ms with silence,
/// which puts every window exactly in its place. The rest is room for the longest audio frames.
const JUMP: i64 = 1_000;
/// Reading and decoding one window. The first also starts the decoder.
const PER_WINDOW: Duration = Duration::from_secs(12);
/// Windows at least twice this long are listened to in halves, the second halves last.
const ENOUGH: i64 = 10_000;

/// A decoder fed one copied window after another.
struct Ear {
    soundtrack: Soundtrack,
    reader: Arc<Reader>,
    surround: bool,
    stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
    /// Where the next window goes on the decoder's clock, and how much of that clock has been
    /// read back.
    next: i64,
    read: i64,
    running: Running,
}
impl Ear {
    async fn open(
        state: &BrainState,
        reader: &Arc<Reader>,
        track: &AudioTrack,
        slot: &Slot,
    ) -> Option<Self> {
        let ordinal = track.stream_index?;
        let soundtrack = match Soundtrack::read(&reader.known_head(), ordinal) {
            Some(known) => known,
            None => Soundtrack::read(&reader.read(0, 1 << 20).await?, ordinal)?,
        };
        let surround = is_surround(track);
        let info = state.watch.ffmpeg().await?;
        let mut child = sample_child(info, &pipe_args(track.codec, surround), Stdio::piped())?;
        let (stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
        let mut ear = Self {
            soundtrack,
            reader: reader.clone(),
            surround,
            stdin,
            stdout,
            next: 0,
            read: 0,
            running: Running {
                grant: None,
                child: Some(child),
                slot: slot.clone(),
            },
        };
        ear.stdin.write_all(ear.soundtrack.head()).await.ok()?;
        Some(ear)
    }

    async fn hear(&mut self, index: Option<&CueIndex>, at: (i64, i64), end: i64) -> Option<Window> {
        let (mut start, len) = at;
        // Tracks are interleaved loosely, so begin a little before the lead-in.
        let from = (start - 2 * MARGIN).max(0);
        let keyframes = index.map_or(&[][..], |c| &c.keyframe_positions);
        let cluster = if keyframes.is_empty() {
            let (found, time) = clusters::project(self.reader.clone(), from, end).await?;
            // It may only get near. Listen from where it did.
            start = start.max(time + 2 * MARGIN);
            found.base
        } else {
            let before = keyframes.partition_point(|&(ms, _)| ms <= from);
            keyframes[before.saturating_sub(1)].1
        };
        let (from, to) = (start - MARGIN, start + len + MARGIN);
        let tap = self
            .soundtrack
            .tap(cluster, self.reader.size, from, to, self.next);
        let (mut tap, mut copy) = self.reader.copy(tap).await?;
        if tap.last()? < to - MARGIN / 2 {
            tap.repeat(to, &mut copy)?;
        }
        let width = if self.surround { 48 } else { 16 };
        let skip = ((self.next + MARGIN - self.read) * width) as usize;
        let mut pcm = vec![0; skip + (len * width) as usize];
        // It writes while it reads, so do both.
        tokio::try_join!(
            self.stdin.write_all(&copy),
            self.stdout.read_exact(&mut pcm)
        )
        .ok()?;
        self.read = self.next + MARGIN + len;
        self.next = self.read + MARGIN + JUMP;
        let surround = self.surround;
        tokio::task::spawn_blocking(move || vad::detect(start, &pcm[skip..], surround))
            .await
            .ok()
    }

    /// Nothing is left to say, so there is nothing to wait for but the end of the process.
    async fn close(mut self) {
        if let Some(child) = &mut self.running.child {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
        self.running.child.take();
    }
}

fn is_surround(track: &AudioTrack) -> bool {
    track.channels.is_some_and(|n| n >= 4)
}

/// Listen until `proof` holds, or to everything there is.
#[allow(clippy::too_many_arguments)]
pub async fn sample(
    state: &BrainState,
    source: &SourceRecord,
    p: &ProbedSource,
    audio: usize,
    cues: &[(i64, i64)],
    mut proof: Option<Proof>,
    mut stop: watch::Receiver<u64>,
    slot: Slot,
    reading: &Reading,
) -> Option<Verdict> {
    let f = &p.facts;
    let size = f.size_bytes.or(source.size_bytes)?;
    let duration = i64::try_from(f.duration_ms?).ok()?;
    let track = f
        .audio_tracks
        .iter()
        .find(|a| a.stream_index == Some(audio) && !a.is_commentary)?;
    let track = cheapest(track, &f.audio_tracks);
    let mp4 = f.container == Container::Mp4;
    // What an interrupted attempt or another subtitle had read already may be enough.
    let known = reading.heard().windows.clone();
    if let Some(proof) = &mut proof
        && known.iter().any(|w| proof.hear(w))
    {
        return Some(Verdict::InSync);
    }
    let plan = |halves: bool| {
        let mut heard = reading.heard();
        if heard.windows.is_empty() {
            let (starts, len) = plan(duration, size, cues)?;
            let parts = if halves && len >= 2 * ENOUGH { 2 } else { 1 };
            let len = len / parts;
            let part = |i| starts.iter().map(move |start| (start + i * len, len));
            heard.plan = (0..parts).flat_map(part).collect();
        }
        Some(heard.plan.clone())
    };
    // Every window costs a remote reader the video before its lead-in as well, so only a file on
    // this machine is worth visiting twice as often.
    let local = matches!(source.origin(), SourceOrigin::Local(_));
    let mut windows = plan(!mp4 && local)?;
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
    let reader = || Reader::within(&state.watch, source, size, reading.budget.clone());
    // However this ends, its reads end with it.
    let mut held = Held(reader());
    let mut shutdown = state.watch.shutdown_rx();
    let mut ear = if mp4 {
        None
    } else {
        tokio::select! {
            biased;
            _ = stop.changed() => return None,
            _ = shutdown.wait_for(|v| *v) => return None,
            ear = timeout(PER_WINDOW, Ear::open(state, &held.0, track, &slot)) => ear.ok().flatten(),
        }
    };
    if ear.is_none() {
        windows = plan(false)?;
    }
    let mut next = known.len();
    while let Some(&at) = windows.get(next) {
        if stop.has_changed().ok()? {
            return None;
        }
        let mut window = None;
        if let Some(open) = &mut ear {
            let hear = open.hear(p.cue_index.as_deref(), at, duration);
            window = tokio::select! {
                biased;
                _ = stop.changed() => return None,
                _ = shutdown.wait_for(|v| *v) => return None,
                w = timeout(PER_WINDOW, hear) => w.ok().flatten(),
            };
            if window.is_none() {
                // Not a layout this can cut, or not a stream FFmpeg takes from a pipe. The rest
                // goes the long way round.
                ear.take()?.close().await;
                // A read that was too slow would otherwise go on beside the next.
                held = Held(reader());
                windows = plan(false)?;
                continue;
            }
        }
        let window = match window {
            Some(window) => window,
            None => project(state, p, track, &held.0, at, &mut stop, &slot).await?,
        };
        next += 1;
        let proven = proof.as_mut().is_some_and(|proof| proof.hear(&window));
        reading.heard().windows.push(window);
        if proven {
            if let Some(ear) = ear {
                ear.close().await;
            }
            attempt.done = true;
            return Some(Verdict::InSync);
        }
    }
    if let Some(ear) = ear {
        ear.close().await;
    }
    attempt.done = true;
    Some(Verdict::Heard(reading.heard().windows.clone()))
}

/// One window through the loopback projection, for what cannot be copied out of its file.
#[allow(clippy::too_many_arguments)]
async fn project(
    state: &BrainState,
    p: &ProbedSource,
    track: &AudioTrack,
    reader: &Arc<Reader>,
    (start, len): (i64, i64),
    stop: &mut watch::Receiver<u64>,
    slot: &Slot,
) -> Option<Window> {
    let duration = i64::try_from(p.facts.duration_ms?).ok()?;
    let mp4 = p.facts.container == Container::Mp4;
    let surround = is_surround(track);
    let index = p.cue_index.as_ref();
    let (projection, t0, seek) = if !mp4 && index.is_none_or(|c| c.keyframe_positions.is_empty()) {
        let (projection, t) = tokio::select! {
            biased;
            _ = stop.changed() => return None,
            p = clusters::project(reader.clone(), start, duration) => p?,
        };
        (projection, t, None)
    } else {
        let projection = Projection {
            reader: reader.clone(),
            prefix: Arc::default(),
            base: 0,
        };
        (projection, start, Some(start))
    };
    let audio = track.stream_index?;
    let cap = len as usize * 16 * if surround { 3 } else { 1 };
    let argv = |url: &str| args(url, mp4, seek, len, audio, surround);
    let pcm = decode(state, projection, argv, cap, stop, slot).await?;
    tokio::task::spawn_blocking(move || vad::detect(t0, &pcm, surround))
        .await
        .ok()
}
