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

use super::supervisor::Supervised;

/// Maximum unread fragment bytes retained in memory before engaging closed-loop loopback pacing.
const PACE_HIGH_BYTES: usize = 16 * 1024 * 1024;
/// Unread bytes threshold below which loopback pacing disengages.
const PACE_LOW_BYTES: usize = 8 * 1024 * 1024;
/// Hard cap on ring memory if a client stops reading completely (until idle teardown reaps it).
const MAX_RING_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StreamProgress {
    /// Sequence number of the next chunk to be pushed (`0` = `ftyp+moov`, `1..` = `moof+mdat`).
    pub next_seq: usize,
    pub done: bool,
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

/// One live streaming fMP4 `ffmpeg` generation feeding MSE over chunked HTTP.
pub(crate) struct StreamPipe {
    /// Key matching the start position (VOD segment index, or quantized start seconds for Event).
    pub start_key: u64,
    created: Instant,
    ring: Mutex<StreamRing>,
    progress_tx: watch::Sender<StreamProgress>,
    cancel_tx: watch::Sender<bool>,
    /// Highest fragment sequence consumed by an attached HTTP reader (for pacing & eviction).
    reader_seq: AtomicUsize,
    /// True once an HTTP client has attached to this pipe (prevents double-attaching a stale cursor).
    reader_attached: AtomicBool,
    child: tokio::sync::Mutex<Option<Supervised>>,
    reader_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl StreamPipe {
    pub(crate) fn start(
        start_key: u64,
        child: Supervised,
        stdout: tokio::process::ChildStdout,
        pace_cb: impl Fn(bool) + Send + Sync + 'static,
        shutdown: watch::Receiver<bool>,
        session_cancel: watch::Receiver<bool>,
    ) -> Arc<Self> {
        let initial = StreamProgress {
            next_seq: 0,
            done: false,
            failed: false,
        };
        let pipe = Arc::new(Self {
            start_key,
            created: Instant::now(),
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
            child: tokio::sync::Mutex::new(Some(child)),
            reader_task: Mutex::new(None),
        });

        let p = pipe.clone();
        let handle = tokio::spawn(async move {
            p.pump_stdout(stdout, pace_cb, shutdown, session_cancel)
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

    async fn pump_stdout(
        self: Arc<Self>,
        mut stdout: tokio::process::ChildStdout,
        pace_cb: impl Fn(bool) + Send + Sync + 'static,
        mut shutdown: watch::Receiver<bool>,
        mut session_cancel: watch::Receiver<bool>,
    ) {
        let mut cancel_rx = self.cancel_tx.subscribe();
        let mut buf = Vec::<u8>::with_capacity(256 * 1024);
        let mut read_tmp = vec![0u8; 64 * 1024];
        let mut pending_init = Vec::<u8>::new();
        let mut init_emitted = false;
        let mut frags_emitted: usize = 0;
        let mut pending_frag = Vec::<u8>::new();
        let mut saw_moof = false;

        loop {
            if *shutdown.borrow() || *session_cancel.borrow() || *cancel_rx.borrow() {
                self.finish(false);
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
                    _ = shutdown.wait_for(|s| *s) => { self.finish(false); return; }
                    _ = session_cancel.wait_for(|s| *s) => { self.finish(false); return; }
                    _ = cancel_rx.wait_for(|s| *s) => { self.finish(false); return; }
                    _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                }
            }

            let read_res = tokio::select! {
                biased;
                _ = shutdown.wait_for(|s| *s) => { self.finish(false); return; }
                _ = session_cancel.wait_for(|s| *s) => { self.finish(false); return; }
                _ = cancel_rx.wait_for(|s| *s) => { self.finish(false); return; }
                res = stdout.read(&mut read_tmp) => res,
            };

            let n = match read_res {
                Ok(0) => {
                    // EOF from ffmpeg: flush any remaining complete fragment bytes.
                    if !pending_frag.is_empty() && saw_moof {
                        self.push_fragment(
                            Bytes::from(std::mem::take(&mut pending_frag)),
                            &pace_cb,
                        );
                        frags_emitted += 1;
                    }
                    // Reap the exiting child promptly so its global MAX_FFMPEG permit is
                    // released and mid-stream failures (non-zero exit) are never masked as
                    // clean EOF.
                    let child_ok = match self.child.lock().await.take() {
                        Some(child) => child.wait_exit_ok(Duration::from_millis(500)).await,
                        None => true,
                    };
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

                        if !init_emitted {
                            pending_init.extend_from_slice(box_slice);
                            if &box_type == b"moov" {
                                self.push_init(Bytes::from(std::mem::take(&mut pending_init)));
                                init_emitted = true;
                            }
                        } else {
                            match &box_type {
                                b"moof" => {
                                    if saw_moof && !pending_frag.is_empty() {
                                        self.push_fragment(
                                            Bytes::from(std::mem::take(&mut pending_frag)),
                                            &pace_cb,
                                        );
                                        frags_emitted += 1;
                                    }
                                    pending_frag.extend_from_slice(box_slice);
                                    saw_moof = true;
                                }
                                b"mdat" => {
                                    pending_frag.extend_from_slice(box_slice);
                                    if saw_moof {
                                        self.push_fragment(
                                            Bytes::from(std::mem::take(&mut pending_frag)),
                                            &pace_cb,
                                        );
                                        frags_emitted += 1;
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
}
