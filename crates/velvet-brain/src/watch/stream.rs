//! Zero-disk, sub-GOP streaming fragmented-MP4 (`pipe:1`) engine for Watch Here MSE clients.
//!
//! Instead of writing full keyframe-to-keyframe `.m4s` segments to disk via `-f hls` (which
//! forces waiting for an entire 2–10 s GOP before serving byte 0), this engine pipes `ffmpeg`
//! `-f mp4 -movflags +delay_moov+default_base_moof+frag_keyframe+frag_discont -frag_duration 200000`
//! directly into an in-memory ISO-BMFF box framer and streams `[ftyp+moov]` + each ~200 ms
//! `[moof+mdat]` fragment straight to the browser's `MediaSource` `SourceBuffer`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

use super::hvcc;
use super::supervisor::Supervised;

/// Maximum unread fragment bytes retained in memory before engaging closed-loop loopback pacing.
const PACE_HIGH_BYTES: usize = 16 * 1024 * 1024;
/// Unread bytes threshold below which loopback pacing disengages.
const PACE_LOW_BYTES: usize = 8 * 1024 * 1024;
/// Hard cap on ring memory if a client stops reading completely (until idle teardown reaps it).
const MAX_RING_BYTES: usize = 32 * 1024 * 1024;
/// Hard cap on leading fragments buffered while waiting to repair an empty HEVC `hvcC`.
const MAX_HVCC_REPAIR_BUFFER_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StreamProgress {
    /// Sequence number of the next chunk to be pushed (`0` = `ftyp+moov`, `1..` = `moof+mdat`).
    pub next_seq: usize,
    pub done: bool,
    /// The stream stopped before `ffmpeg` finished the title, or before its reader got it all:
    /// an error, a cancel or a teardown. `done` without `failed` is the title's real end.
    pub failed: bool,
}

struct StreamRing {
    /// Cached initialization segment (`ftyp` + `moov`), always preserved for reuse.
    init: Option<Bytes>,
    /// Ordered `[moof+mdat]` media fragments starting at sequence `base_seq` (always >= 1).
    fragments: VecDeque<Bytes>,
    base_seq: usize,
    buffered_bytes: usize,
    done: bool,
    failed: bool,
}

/// Held by the HTTP body reading a pipe, so the idle reaper can tell a connected player
/// that is letting its buffer drain from one that left.
pub(crate) struct ReaderGuard(Arc<StreamPipe>);

impl ReaderGuard {
    pub(crate) fn new(pipe: &Arc<StreamPipe>) -> Self {
        pipe.reading.store(true, Ordering::Release);
        Self(pipe.clone())
    }
}

impl Drop for ReaderGuard {
    fn drop(&mut self) {
        self.0.reading.store(false, Ordering::Release);
    }
}

/// One live streaming fMP4 `ffmpeg` generation feeding MSE over chunked HTTP.
pub(crate) struct StreamPipe {
    /// Key matching the start position (VOD segment index, or quantized start seconds for Event).
    pub start_key: u64,
    created: tokio::time::Instant,
    ring: Mutex<StreamRing>,
    progress_tx: watch::Sender<StreamProgress>,
    cancel_tx: watch::Sender<bool>,
    /// Highest fragment sequence consumed by an attached HTTP reader (for pacing & eviction).
    reader_seq: AtomicUsize,
    /// True once an HTTP client has attached to this pipe (prevents double-attaching a stale cursor).
    reader_attached: AtomicBool,
    /// True while an HTTP body holds this pipe ([`ReaderGuard`]).
    reading: AtomicBool,
    child: tokio::sync::Mutex<Option<Supervised>>,
    reader_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl StreamPipe {
    pub(crate) fn start(
        start_key: u64,
        child: Supervised,
        stdout: tokio::process::ChildStdout,
        cached_hvcc: Arc<Mutex<Option<Vec<u8>>>>,
        pace_cb: impl Fn(bool) + Send + Sync + 'static,
        shutdown: watch::Receiver<bool>,
        session_cancel: watch::Receiver<bool>,
    ) -> Arc<Self> {
        Self::start_reader(
            start_key,
            Some(child),
            stdout,
            cached_hvcc,
            pace_cb,
            shutdown,
            session_cancel,
        )
    }

    pub(super) fn start_reader<R>(
        start_key: u64,
        child: Option<Supervised>,
        reader: R,
        cached_hvcc: Arc<Mutex<Option<Vec<u8>>>>,
        pace_cb: impl Fn(bool) + Send + Sync + 'static,
        shutdown: watch::Receiver<bool>,
        session_cancel: watch::Receiver<bool>,
    ) -> Arc<Self>
    where
        R: tokio::io::AsyncRead + Unpin + Send + 'static,
    {
        let initial = StreamProgress {
            next_seq: 0,
            done: false,
            failed: false,
        };
        let pipe = Arc::new(Self {
            start_key,
            created: tokio::time::Instant::now(),
            ring: Mutex::new(StreamRing {
                init: None,
                fragments: VecDeque::new(),
                base_seq: 1,
                buffered_bytes: 0,
                done: false,
                failed: false,
            }),
            progress_tx: watch::channel(initial).0,
            cancel_tx: watch::channel(false).0,
            reader_seq: AtomicUsize::new(0),
            reader_attached: AtomicBool::new(false),
            reading: AtomicBool::new(false),
            child: tokio::sync::Mutex::new(child),
            reader_task: Mutex::new(None),
        });

        let p = pipe.clone();
        let handle = tokio::spawn(async move {
            p.pump_stdout(reader, cached_hvcc, pace_cb, shutdown, session_cancel)
                .await;
        });
        *pipe.reader_task.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        pipe
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<StreamProgress> {
        self.progress_tx.subscribe()
    }

    /// True if this pipe can serve a fresh reader starting from the beginning (`ftyp+moov` + `frag 1`).
    pub(crate) fn can_serve_from_start(&self, start_key: u64) -> bool {
        if self.start_key != start_key {
            return false;
        }
        let g = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        !g.failed && g.base_seq == 1 && !self.reader_attached.load(Ordering::Acquire)
    }

    pub(crate) fn claim_reader(&self) {
        self.reader_attached.store(true, Ordering::Release);
    }

    /// True when a pre-ignited pipe was never claimed by an HTTP reader and has sat idle past `ttl`.
    pub(crate) fn is_unclaimed_stale(&self, ttl: Duration) -> bool {
        !self.reader_attached.load(Ordering::Acquire) && self.created.elapsed() > ttl
    }

    /// True while this pipe still has a viewer although no chunk went out lately: it was only
    /// just opened for one, or a connected one reports that it is `playing`.
    pub(crate) fn serves_viewer(&self, startup: Duration, playing: bool) -> bool {
        self.reader_attached.load(Ordering::Acquire)
            && (self.created.elapsed() <= startup
                || (playing && self.reading.load(Ordering::Acquire)))
    }

    /// True when `ffmpeg` finished the title and a reader waiting for `seq` has all of it.
    pub(crate) fn complete_at(&self, seq: usize) -> bool {
        let g = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        g.done && !g.failed && seq >= g.base_seq + g.fragments.len()
    }

    /// Read chunk `seq` (`0` = init `ftyp+moov`, `1..` = media fragment `moof+mdat`).
    pub(crate) fn get_chunk(&self, seq: usize, pace_cb: &impl Fn(bool)) -> Option<Bytes> {
        let mut g = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        if seq == 0 {
            return g.init.clone();
        }
        let idx = seq.checked_sub(g.base_seq)?;
        let chunk = g.fragments.get(idx)?.clone();
        self.reader_seq.fetch_max(seq, Ordering::AcqRel);
        // Trim fragments already consumed (keeping 1 behind cursor) to keep RAM bounded.
        let keep_from = self.reader_seq.load(Ordering::Acquire).saturating_sub(1);
        while g.base_seq < keep_from {
            if let Some(evicted) = g.fragments.pop_front() {
                g.buffered_bytes = g.buffered_bytes.saturating_sub(evicted.len());
                g.base_seq += 1;
            } else {
                break;
            }
        }
        if g.buffered_bytes < PACE_LOW_BYTES {
            pace_cb(false);
        }
        Some(chunk)
    }

    /// Wait up to `deadline` for at least the init segment (`ftyp+moov`, `next_seq >= 1`) to arrive.
    pub(crate) async fn wait_init(&self, deadline: Instant) -> Result<(), bool> {
        let mut rx = self.subscribe();
        loop {
            let p = *rx.borrow_and_update();
            if p.next_seq >= 1 {
                return Ok(());
            }
            if p.failed || p.done {
                return Err(false);
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err(true);
            };
            match tokio::time::timeout(left, rx.changed()).await {
                Ok(Ok(())) => continue,
                Ok(Err(_)) => return Err(false),
                Err(_) => return Err(true),
            }
        }
    }

    pub(crate) async fn is_alive(&self) -> bool {
        let mut guard = self.child.lock().await;
        guard.as_mut().is_some_and(|c| !c.exited())
    }

    pub(crate) async fn terminate(&self) {
        self.cancel_tx.send_replace(true);
        if let Some(handle) = self
            .reader_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            handle.abort();
        }
        if let Some(child) = self.child.lock().await.take() {
            child.terminate().await;
        }
        let snap = {
            let mut g = self.ring.lock().unwrap_or_else(|e| e.into_inner());
            // Only a finished stream whose reader already has every fragment ends cleanly.
            let end_seq = g.base_seq + g.fragments.len();
            if !g.done || end_seq > self.reader_seq.load(Ordering::Acquire) + 1 {
                g.failed = true;
            }
            g.fragments.clear();
            g.buffered_bytes = 0;
            g.done = true;
            StreamProgress {
                next_seq: if g.init.is_some() { g.base_seq } else { 0 },
                done: true,
                failed: g.failed,
            }
        };
        self.progress_tx.send_replace(snap);
    }

    async fn pump_stdout<R>(
        self: Arc<Self>,
        mut stdout: R,
        cached_hvcc: Arc<Mutex<Option<Vec<u8>>>>,
        pace_cb: impl Fn(bool) + Send + Sync + 'static,
        mut shutdown: watch::Receiver<bool>,
        mut session_cancel: watch::Receiver<bool>,
    ) where
        R: tokio::io::AsyncRead + Unpin,
    {
        let mut cancel_rx = self.cancel_tx.subscribe();
        let mut buf = Vec::<u8>::with_capacity(256 * 1024);
        let mut read_tmp = vec![0u8; 64 * 1024];
        let mut pending_init = Vec::<u8>::new();
        let mut init_seen = false;
        let mut init_emitted = false;
        struct HeldInit {
            init: Vec<u8>,
            frags: Vec<Bytes>,
            frag_bytes: usize,
        }
        let mut held_init: Option<HeldInit> = None;
        let mut frags_emitted: usize = 0;
        let mut pending_frag = Vec::<u8>::new();
        let mut saw_moof = false;

        let flush_held =
            |held: HeldInit, init: Vec<u8>, init_emitted: &mut bool, frags_emitted: &mut usize| {
                let count = held.frags.len();
                self.push_init_and_fragments(Bytes::from(init), held.frags, &pace_cb);
                *init_emitted = true;
                *frags_emitted += count;
            };

        let emit_or_buffer_fragment =
            |frag: Bytes,
             held_init: &mut Option<HeldInit>,
             init_emitted: &mut bool,
             frags_emitted: &mut usize| {
                let Some(mut held) = held_init.take() else {
                    self.push_fragment(frag, &pace_cb);
                    *frags_emitted += 1;
                    return;
                };
                if let Some((repaired_init, hvcc_box)) =
                    hvcc::repair_empty_hevc_init(&held.init, &frag)
                {
                    *cached_hvcc.lock().unwrap_or_else(|e| e.into_inner()) = Some(hvcc_box);
                    held.frags.push(frag);
                    flush_held(held, repaired_init, init_emitted, frags_emitted);
                    return;
                }
                held.frag_bytes = held.frag_bytes.saturating_add(frag.len());
                held.frags.push(frag);
                if held.frag_bytes >= MAX_HVCC_REPAIR_BUFFER_BYTES {
                    let raw_init = std::mem::take(&mut held.init);
                    flush_held(held, raw_init, init_emitted, frags_emitted);
                } else {
                    *held_init = Some(held);
                }
            };

        loop {
            if *shutdown.borrow() || *session_cancel.borrow() || *cancel_rx.borrow() {
                self.finish(true);
                break;
            }
            // Apply backpressure if the ring is full so RAM stays strictly bounded.
            loop {
                let over_cap = {
                    let g = self.ring.lock().unwrap_or_else(|e| e.into_inner());
                    g.buffered_bytes >= MAX_RING_BYTES
                };
                if !over_cap {
                    break;
                }
                pace_cb(true);
                tokio::select! {
                    biased;
                    _ = shutdown.wait_for(|s| *s) => { self.finish(true); return; }
                    _ = session_cancel.wait_for(|s| *s) => { self.finish(true); return; }
                    _ = cancel_rx.wait_for(|s| *s) => { self.finish(true); return; }
                    _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                }
            }

            let read_res = tokio::select! {
                biased;
                _ = shutdown.wait_for(|s| *s) => { self.finish(true); return; }
                _ = session_cancel.wait_for(|s| *s) => { self.finish(true); return; }
                _ = cancel_rx.wait_for(|s| *s) => { self.finish(true); return; }
                res = stdout.read(&mut read_tmp) => res,
            };

            let n = match read_res {
                Ok(0) => {
                    // Reap the exiting child promptly so its global MAX_FFMPEG permit is
                    // released and mid-stream failures (non-zero exit) are never masked as
                    // clean EOF.
                    let child_ok = match self.child.lock().await.take() {
                        Some(child) => child.wait_exit_ok(Duration::from_millis(500)).await,
                        None => true,
                    };
                    // If EOF arrived while still holding an empty-hvcC init (e.g. truncated
                    // lone `moof`, audio-only fragment, or early ffmpeg exit), never publish
                    // the unrepaired init: fail startup cleanly so `open_stream` can retry
                    // without fast-probe or fall back to HLS.
                    if held_init.is_some() {
                        pace_cb(false);
                        self.finish(true);
                        break;
                    }
                    // EOF from ffmpeg: flush any remaining trailing fragment bytes.
                    if !pending_frag.is_empty() && saw_moof {
                        self.push_fragment(
                            Bytes::from(std::mem::take(&mut pending_frag)),
                            &pace_cb,
                        );
                        frags_emitted += 1;
                    }
                    pace_cb(false);
                    self.finish(!init_emitted || frags_emitted == 0 || !child_ok);
                    break;
                }
                Ok(n) => n,
                Err(_) => {
                    if let Some(child) = self.child.lock().await.take() {
                        child.terminate().await;
                    }
                    pace_cb(false);
                    self.finish(true);
                    break;
                }
            };
            buf.extend_from_slice(&read_tmp[..n]);

            // Drain all complete top-level ISO-BMFF boxes from `buf`.
            let mut offset = 0usize;
            let mut malformed = false;
            loop {
                match peek_bmff_box_checked(&buf[offset..]) {
                    BmffPeek::NeedMore => break,
                    BmffPeek::Malformed => {
                        malformed = true;
                        break;
                    }
                    BmffPeek::Box(box_len, box_type) => {
                        if offset + box_len > buf.len() {
                            break;
                        }
                        let box_slice = &buf[offset..offset + box_len];
                        offset += box_len;

                        if !init_seen {
                            pending_init.extend_from_slice(box_slice);
                            if &box_type == b"moov" {
                                init_seen = true;
                                if hvcc::hevc_config_is_empty(&pending_init) {
                                    let cached = cached_hvcc
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .clone();
                                    if let Some(repaired) = cached
                                        .as_deref()
                                        .and_then(|b| hvcc::splice_hvcc_box(&pending_init, b))
                                    {
                                        pending_init.clear();
                                        self.push_init(Bytes::from(repaired));
                                        init_emitted = true;
                                    } else {
                                        held_init = Some(HeldInit {
                                            init: std::mem::take(&mut pending_init),
                                            frags: Vec::new(),
                                            frag_bytes: 0,
                                        });
                                    }
                                } else {
                                    self.push_init(Bytes::from(std::mem::take(&mut pending_init)));
                                    init_emitted = true;
                                }
                            }
                        } else {
                            match &box_type {
                                b"moof" => {
                                    if saw_moof && !pending_frag.is_empty() {
                                        emit_or_buffer_fragment(
                                            Bytes::from(std::mem::take(&mut pending_frag)),
                                            &mut held_init,
                                            &mut init_emitted,
                                            &mut frags_emitted,
                                        );
                                    }
                                    pending_frag.extend_from_slice(box_slice);
                                    saw_moof = true;
                                }
                                b"mdat" => {
                                    pending_frag.extend_from_slice(box_slice);
                                    if saw_moof {
                                        emit_or_buffer_fragment(
                                            Bytes::from(std::mem::take(&mut pending_frag)),
                                            &mut held_init,
                                            &mut init_emitted,
                                            &mut frags_emitted,
                                        );
                                        saw_moof = false;
                                    }
                                }
                                b"mfra" => {
                                    // Trailing movie fragment random access box: skip.
                                }
                                _ => {
                                    pending_frag.extend_from_slice(box_slice);
                                }
                            }
                        }
                    }
                }
            }
            if malformed {
                if let Some(child) = self.child.lock().await.take() {
                    child.terminate().await;
                }
                pace_cb(false);
                self.finish(true);
                break;
            }
            if offset > 0 {
                buf.drain(..offset);
            }
        }
        // Release the global FFmpeg semaphore slot promptly if we exited via cancel/shutdown.
        if let Some(child) = self.child.lock().await.take() {
            child.terminate().await;
            pace_cb(false);
        }
    }

    fn push_init(&self, init: Bytes) {
        let snap = {
            let mut g = self.ring.lock().unwrap_or_else(|e| e.into_inner());
            g.init = Some(init);
            StreamProgress {
                next_seq: 1 + g.fragments.len(),
                done: g.done,
                failed: g.failed,
            }
        };
        self.progress_tx.send_replace(snap);
    }

    fn push_init_and_fragments(&self, init: Bytes, frags: Vec<Bytes>, pace_cb: &impl Fn(bool)) {
        let (snap, should_pace) = {
            let mut g = self.ring.lock().unwrap_or_else(|e| e.into_inner());
            g.init = Some(init);
            for frag in frags {
                g.buffered_bytes = g.buffered_bytes.saturating_add(frag.len());
                g.fragments.push_back(frag);
            }
            let next_seq = g.base_seq + g.fragments.len();
            let should_pace = g.buffered_bytes >= PACE_HIGH_BYTES;
            (
                StreamProgress {
                    next_seq,
                    done: g.done,
                    failed: g.failed,
                },
                should_pace,
            )
        };
        if should_pace {
            pace_cb(true);
        }
        self.progress_tx.send_replace(snap);
    }

    fn push_fragment(&self, frag: Bytes, pace_cb: &impl Fn(bool)) {
        let (snap, should_pace) = {
            let mut g = self.ring.lock().unwrap_or_else(|e| e.into_inner());
            g.buffered_bytes = g.buffered_bytes.saturating_add(frag.len());
            g.fragments.push_back(frag);
            let next_seq = g.base_seq + g.fragments.len();
            let should_pace = g.buffered_bytes >= PACE_HIGH_BYTES;
            (
                StreamProgress {
                    next_seq,
                    done: g.done,
                    failed: g.failed,
                },
                should_pace,
            )
        };
        if should_pace {
            pace_cb(true);
        }
        self.progress_tx.send_replace(snap);
    }

    fn finish(&self, failed: bool) {
        let snap = {
            let mut g = self.ring.lock().unwrap_or_else(|e| e.into_inner());
            g.done = true;
            if failed {
                g.failed = true;
            }
            let next_seq = if g.init.is_some() {
                g.base_seq + g.fragments.len()
            } else {
                0
            };
            StreamProgress {
                next_seq,
                done: true,
                failed: g.failed,
            }
        };
        self.progress_tx.send_replace(snap);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BmffPeek {
    NeedMore,
    Malformed,
    Box(usize, [u8; 4]),
}

fn peek_bmff_box_checked(data: &[u8]) -> BmffPeek {
    if data.len() < 8 {
        return BmffPeek::NeedMore;
    }
    let size32 = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let box_type = [data[4], data[5], data[6], data[7]];
    if size32 == 1 {
        if data.len() < 16 {
            return BmffPeek::NeedMore;
        }
        let size64 = u64::from_be_bytes([
            data[8], data[9], data[10], data[11], data[12], data[13], data[14], data[15],
        ]);
        match usize::try_from(size64).ok().filter(|&n| n >= 16) {
            Some(len) => BmffPeek::Box(len, box_type),
            None => BmffPeek::Malformed,
        }
    } else if size32 >= 8 {
        BmffPeek::Box(size32 as usize, box_type)
    } else {
        // size32 == 0 (unbounded to EOF) or 2..=7 is invalid in fragmented streaming MP4.
        BmffPeek::Malformed
    }
}

/// Inspect the leading ISO-BMFF box header in `data`, returning `(total_box_len, fourcc)`
/// once the 8-byte (or 16-byte extended) header is readable. Returns `None` if more bytes
/// are needed or the header is malformed.
#[cfg(test)]
pub(crate) fn peek_bmff_box(data: &[u8]) -> Option<(usize, [u8; 4])> {
    match peek_bmff_box_checked(data) {
        BmffPeek::Box(len, fourcc) => Some((len, fourcc)),
        BmffPeek::NeedMore | BmffPeek::Malformed => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmff_box_parser_reads_standard_and_extended_boxes() {
        let mut std_box = Vec::new();
        std_box.extend_from_slice(&24u32.to_be_bytes());
        std_box.extend_from_slice(b"ftyp");
        std_box.extend_from_slice(&[0u8; 16]);
        assert_eq!(peek_bmff_box(&std_box), Some((24, *b"ftyp")));
        assert_eq!(peek_bmff_box(&std_box[..7]), None);

        let mut ext_box = Vec::new();
        ext_box.extend_from_slice(&1u32.to_be_bytes());
        ext_box.extend_from_slice(b"mdat");
        ext_box.extend_from_slice(&32u64.to_be_bytes());
        assert_eq!(peek_bmff_box(&ext_box), Some((32, *b"mdat")));
        assert_eq!(peek_bmff_box(&ext_box[..12]), None);

        let mut zero_box = Vec::new();
        zero_box.extend_from_slice(&0u32.to_be_bytes());
        zero_box.extend_from_slice(b"mdat");
        assert_eq!(peek_bmff_box_checked(&zero_box), BmffPeek::Malformed);

        let mut tiny_box = Vec::new();
        tiny_box.extend_from_slice(&4u32.to_be_bytes());
        tiny_box.extend_from_slice(b"free");
        assert_eq!(peek_bmff_box_checked(&tiny_box), BmffPeek::Malformed);
    }

    fn make_audio_only_fragment() -> Vec<u8> {
        let audio_sample = [0xAAu8, 0xBB, 0xCC, 0xDD];
        let make_traf = |off: u32| {
            let tfhd =
                hvcc::tests::mp4_box(b"tfhd", &[&[0, 0x02, 0x00, 0x00], &2u32.to_be_bytes()]);
            let trun = hvcc::tests::mp4_box(
                b"trun",
                &[
                    &[0, 0x00, 0x02, 0x01],
                    &1u32.to_be_bytes(),
                    &off.to_be_bytes(),
                    &(audio_sample.len() as u32).to_be_bytes(),
                ],
            );
            hvcc::tests::mp4_box(b"traf", &[&tfhd, &trun])
        };
        let moof_size = hvcc::tests::mp4_box(b"moof", &[&make_traf(0)]).len() as u32;
        let moof = hvcc::tests::mp4_box(b"moof", &[&make_traf(moof_size + 8)]);
        let mdat = hvcc::tests::mp4_box(b"mdat", &[&audio_sample]);
        [moof, mdat].concat()
    }

    #[tokio::test]
    async fn stream_pipe_holds_empty_hvcc_across_audio_first_fragment_and_caches_for_seeks() {
        use tokio::io::AsyncWriteExt;

        let init = hvcc::tests::make_hevc_init(&[], 1, false, false);
        let audio_frag = make_audio_only_fragment();
        let vps = [0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF];
        let sps = hvcc::tests::make_hevc_sps(153, 2, 1, 0);
        let pps = [0x44, 0x01, 0xC1, 0x72, 0xB4, 0x62];
        let video_frag = hvcc::tests::make_hevc_fragment(1, &[&vps, &sps, &pps], false);

        let cached_hvcc = Arc::new(Mutex::new(None));
        let (_sd_tx, sd_rx) = watch::channel(false);
        let (_cn_tx, cn_rx) = watch::channel(false);
        let (mut writer, reader) = tokio::io::duplex(64 * 1024);
        let pipe = StreamPipe::start_reader(
            0,
            None,
            reader,
            cached_hvcc.clone(),
            |_| {},
            sd_rx.clone(),
            cn_rx.clone(),
        );

        // Write empty-hvcC init + audio-only fragment first: init must stay held.
        writer.write_all(&init).await.unwrap();
        writer.write_all(&audio_frag).await.unwrap();
        writer.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            pipe.get_chunk(0, &|_| {}).is_none(),
            "init held while audio-only"
        );

        // Now write video keyframe fragment: init repairs and flushes [init, audio, video].
        writer.write_all(&video_frag).await.unwrap();
        drop(writer);
        pipe.wait_init(Instant::now() + Duration::from_secs(2))
            .await
            .unwrap();

        let emitted_init = pipe.get_chunk(0, &|_| {}).unwrap();
        assert!(!hvcc::hevc_config_is_empty(&emitted_init));
        assert_eq!(
            pipe.get_chunk(1, &|_| {}).unwrap().as_ref(),
            audio_frag.as_slice()
        );
        assert_eq!(
            pipe.get_chunk(2, &|_| {}).unwrap().as_ref(),
            video_frag.as_slice()
        );
        assert!(
            cached_hvcc.lock().unwrap().is_some(),
            "rebuilt hvcC cached on session"
        );

        // Subsequent seek: empty-hvcC init is repaired immediately from cached_hvcc even
        // when the first fragment has no video parameter sets.
        let (mut w2, r2) = tokio::io::duplex(64 * 1024);
        let pipe2 = StreamPipe::start_reader(10, None, r2, cached_hvcc, |_| {}, sd_rx, cn_rx);
        w2.write_all(&init).await.unwrap();
        w2.write_all(&audio_frag).await.unwrap();
        drop(w2);
        pipe2
            .wait_init(Instant::now() + Duration::from_secs(2))
            .await
            .unwrap();
        let seek_init = pipe2.get_chunk(0, &|_| {}).unwrap();
        assert_eq!(seek_init, emitted_init);
    }

    #[tokio::test]
    async fn stream_pipe_fails_cleanly_on_early_eof_without_repairable_video() {
        use tokio::io::AsyncWriteExt;

        let init = hvcc::tests::make_hevc_init(&[], 1, false, false);
        let lone_moof = hvcc::tests::mp4_box(b"moof", &[&[0u8; 16]]);
        let audio_frag = make_audio_only_fragment();

        for (label, trailing) in [
            ("init only", Vec::new()),
            ("init + lone moof", lone_moof),
            ("init + audio-only fragment", audio_frag),
        ] {
            let cached_hvcc = Arc::new(Mutex::new(None));
            let (_sd_tx, sd_rx) = watch::channel(false);
            let (_cn_tx, cn_rx) = watch::channel(false);
            let (mut writer, reader) = tokio::io::duplex(16 * 1024);
            let pipe = StreamPipe::start_reader(0, None, reader, cached_hvcc, |_| {}, sd_rx, cn_rx);

            writer.write_all(&init).await.unwrap();
            if !trailing.is_empty() {
                writer.write_all(&trailing).await.unwrap();
            }
            drop(writer);
            let res = pipe
                .wait_init(Instant::now() + Duration::from_secs(2))
                .await;
            assert_eq!(res, Err(false), "{label}: early EOF must fail startup");
            assert!(
                pipe.get_chunk(0, &|_| {}).is_none(),
                "{label}: empty-hvcC init must never be served"
            );
        }
    }
}
