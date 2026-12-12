//! The ordinary single-response LAN relay. The only thing the reserve can
//! poll is the body it was given. It cannot dispatch a request or retry one.

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use futures::StreamExt;
use tokio::sync::mpsc;

use super::clock;
use super::ring::MemoryPermit;
use super::{PlaybackLane, RangeByteStream, ReadAheadMetrics, ReadAheadMode, ReadAheadService};
use crate::remote::{PlaybackSample, RemoteHub};
use crate::watch::proxy::RELAY_IDLE;

#[cfg(test)]
mod tests;

const BLOCK: usize = 64 * 1024;
const FALLBACK_BYTES: u64 = 16 * 1024 * 1024;
const POLICY_TICK: Duration = Duration::from_millis(250);
const BOOST_FOR: Duration = Duration::from_secs(30);

pub(super) struct Viewer {
    hub: RemoteHub,
    device_id: String,
    playback_id: String,
}

impl PlaybackLane {
    /// Bind the server-issued playback identity once, before returning the LAN URL.
    pub fn bind_viewer(&self, hub: RemoteHub, device_id: String, playback_id: String) {
        let _ = self.viewer.set(Viewer {
            hub,
            device_id,
            playback_id,
        });
    }

    pub(crate) fn device_id(&self) -> Option<&str> {
        self.viewer.get().map(|v| v.device_id.as_str())
    }

    fn sample(&self) -> Option<PlaybackSample> {
        let v = self.viewer.get()?;
        v.hub.playback_sample(&v.device_id, &v.playback_id)
    }
}

#[derive(Default)]
struct Policy {
    last_waits: Option<u64>,
    boost_until: Option<Instant>,
}

impl Policy {
    fn target(&mut self, lane: &PlaybackLane, now: Instant) -> u64 {
        let sample = lane.sample();
        if sample.is_some_and(|s| s.paused) {
            return 0;
        }
        // Size / timeline duration is a media average. Neither the CDN socket
        // rate nor ExoPlayer's bursty LAN refill rate measures media consumption.
        let credible = |bps: &u64| (250_000..=200_000_000).contains(bps);
        let bps = lane.avg_bitrate_bps.filter(credible).or_else(|| {
            let secs = sample?.duration_secs;
            if !(30.0..=86_400.0).contains(&secs) {
                return None;
            }
            Some((lane.confirmed_total()? as f64 * 8.0 / secs) as u64).filter(credible)
        });

        let buffer = sample.and_then(|s| s.buffer);
        let waits = buffer.map(|b| b.rebuffer_count);
        if let Some(PlaybackSample {
            at,
            buffer: Some(b),
            ..
        }) = sample
            && b.started
            && !b.seek_recovery
            && b.loading
            && b.buffered_ms.is_some_and(|ms| ms <= 1500)
            && (b.rebuffering || self.last_waits.is_some_and(|prev| b.rebuffer_count > prev))
        {
            self.boost_until = Some(at + BOOST_FOR);
        }
        self.last_waits = waits;
        let seconds = if buffer.is_some() && self.boost_until.is_some_and(|until| now < until) {
            15
        } else {
            10
        };
        bps.map_or(FALLBACK_BYTES, |rate| rate * seconds / 8)
            .min(lane.stream_budget.max_bytes())
    }
}

// Coalesce small HTTP fragments *only* behind a blocked LAN writer. A
// partially filled block can be sent immediately. One permit per block also
// bounds metadata when an origin sends one-byte fragments.
struct Block {
    data: Vec<u8>,
    _permit: Arc<MemoryPermit>,
}

impl AsRef<[u8]> for Block {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

struct Reserve<'a> {
    lane: &'a PlaybackLane,
    seq: u64,
    blocks: VecDeque<Block>,
    queued: u64,
    target: u64,
}

impl<'a> Reserve<'a> {
    fn admit(svc: &ReadAheadService, lane: &'a PlaybackLane, seq: u64) -> Option<Self> {
        let mut state = lane.state.lock().expect("lane state lock");
        if *state.main_seq.borrow() != seq || svc.is_shutting_down() {
            return None;
        }
        if state.stream_permit.is_none() {
            state.stream_permit = Some(svc.try_admit_stream()?);
            lane.metrics.active_streams.fetch_add(1, Ordering::Relaxed);
        }
        if state.sequential_seq.replace(seq).is_some() {
            lane.metrics.reanchors.fetch_add(1, Ordering::Relaxed);
        }
        lane.stream_budget.add_active_stream();
        lane.metrics.sessions_armed.fetch_add(1, Ordering::Relaxed);
        Some(Self {
            lane,
            seq,
            blocks: VecDeque::new(),
            queued: 0,
            target: 0,
        })
    }

    fn set_target(&mut self, bytes: u64) {
        let gauge = &self.lane.metrics.reserve_target_bytes;
        if bytes > self.target {
            gauge.fetch_add(bytes - self.target, Ordering::Relaxed);
        } else {
            gauge.fetch_sub(self.target - bytes, Ordering::Relaxed);
        }
        self.target = bytes;
    }

    /// Reserve before polling upstream. Never spend a parallel reader's
    /// frontier pages. If even one block won't fit, wait for LAN demand.
    fn headroom(&mut self) -> usize {
        if self.queued >= self.target {
            return 0;
        }
        if self.blocks.back().is_none_or(|b| b.data.len() == BLOCK) {
            let Some(permit) = self.lane.stream_budget.try_reserve(BLOCK as u64, false) else {
                return 0;
            };
            self.blocks.push_back(Block {
                data: Vec::with_capacity(BLOCK),
                _permit: permit,
            });
        }
        let free = BLOCK - self.blocks.back().unwrap().data.len();
        free.min((self.target - self.queued) as usize)
    }

    fn push(&mut self, bytes: Bytes) {
        self.blocks
            .back_mut()
            .unwrap()
            .data
            .extend_from_slice(&bytes);
        self.queued += bytes.len() as u64;
        self.lane
            .metrics
            .buffered_bytes_ahead
            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
    }

    fn pop(&mut self) -> Option<Bytes> {
        let block = self.blocks.pop_front()?;
        let len = block.data.len() as u64;
        self.queued -= len;
        self.lane
            .metrics
            .buffered_bytes_ahead
            .fetch_sub(len, Ordering::Relaxed);
        // Keep the reservation until the HTTP transport drops its last
        // slice, even across a seek, just like the parallel ring.
        (len != 0).then(|| Bytes::from_owner(block))
    }
}

impl Drop for Reserve<'_> {
    fn drop(&mut self) {
        self.set_target(0);
        self.lane
            .metrics
            .buffered_bytes_ahead
            .fetch_sub(self.queued, Ordering::Relaxed);
        self.lane
            .metrics
            .discarded_bytes
            .fetch_add(self.queued, Ordering::Relaxed);
        self.lane.stream_budget.remove_active_stream();
        let mut state = self.lane.state.lock().expect("lane state lock");
        // A seek may already have transferred our slot to the next response.
        if state.sequential_seq == Some(self.seq) {
            state.sequential_seq = None;
            self.lane.release_admission(&mut state.stream_permit);
        }
    }
}

/// A single upstream response and at most one partially consumed HTTP frame.
/// Both paths enforce the advertised length before yielding bytes.
struct Input {
    body: RangeByteStream,
    frame: Bytes,
    remaining: Option<u64>,
    metrics: Option<Arc<ReadAheadMetrics>>,
}

impl Drop for Input {
    fn drop(&mut self) {
        if let Some(metrics) = &self.metrics {
            metrics
                .discarded_bytes
                .fetch_add(self.frame.len() as u64, Ordering::Relaxed);
        }
    }
}

impl Input {
    async fn next(&mut self, limit: usize) -> io::Result<Option<Bytes>> {
        while self.frame.is_empty() {
            // A ready stream of tiny or empty frames must yield to seeks
            // and other viewers even when the transport never goes pending.
            tokio::task::consume_budget().await;
            match tokio::time::timeout(RELAY_IDLE, self.body.next()).await {
                Ok(Some(Ok(bytes))) => {
                    if let Some(left) = &mut self.remaining {
                        *left = left
                            .checked_sub(bytes.len() as u64)
                            .ok_or_else(|| io::Error::other("upstream relay overrun"))?;
                    }
                    if let Some(metrics) = &self.metrics {
                        metrics
                            .origin_bytes
                            .fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    }
                    self.frame = bytes;
                }
                Ok(None) if self.remaining.unwrap_or(0) == 0 => return Ok(None),
                Ok(None) => {
                    return Err(io::Error::other(
                        "upstream relay truncated before Content-Length",
                    ));
                }
                _ => return Err(io::Error::other("upstream relay read error")),
            }
        }
        Ok(Some(self.frame.split_to(limit.min(self.frame.len()))))
    }
}

type Output = mpsc::Sender<io::Result<Bytes>>;

impl ReadAheadService {
    /// Forward an already-opened, validated response. Only a current main
    /// request in buffer mode may read past the normal bounded output pipe.
    pub fn relay_sequential(
        self: Arc<Self>,
        lane: Arc<PlaybackLane>,
        main_seq: Option<u64>,
        body: RangeByteStream,
        expected_len: Option<u64>,
        tx: Output,
    ) -> impl Future<Output = ()> {
        let mut shutdown = self.subscribe_shutdown();
        let seq = main_seq.filter(|_| self.config.mode == ReadAheadMode::Buffer);
        // Subscribe synchronously, before a direct response can expose its
        // headers. A simultaneous tail probe must already see an active main.
        let superseded = lane.superseded(seq);
        async move {
            let mut input = Input {
                body,
                frame: Bytes::new(),
                remaining: expected_len,
                metrics: None,
            };
            tokio::select! {
                biased;
                _ = tx.closed() => (),
                _ = shutdown.wait_for(|s| *s) => (),
                _ = superseded => (),
                _ = async {
                    let result = match seq.and_then(|n| Reserve::admit(&self, &lane, n)) {
                        Some(reserve) => {
                            input.metrics = Some(self.metrics.clone());
                            self.pump(reserve, &mut input, &tx).await
                        }
                        None => {
                            // An unadmitted viewer still gets the ordinary pipe.
                            // Apply the same idle limit to a blocked main response.
                            let idle = seq.map(|_| Duration::from_secs(self.config.evict_after_secs));
                            passthrough(&mut input, &tx, idle).await
                        },
                    };
                    drop(input);
                    if let Err(error) = result {
                        let _ = tx.send(Err(error)).await;
                    }
                } => (),
            }
        }
    }

    async fn pump(
        &self,
        mut reserve: Reserve<'_>,
        input: &mut Input,
        tx: &Output,
    ) -> io::Result<()> {
        let mut policy = Policy::default();
        let mut last_write = clock::now();
        let mut next_tick = last_write;
        let mut finished = None;
        let pause = Duration::from_secs(self.config.pause_after_secs);
        let evict = Duration::from_secs(self.config.evict_after_secs);
        loop {
            if reserve.queued == 0
                && let Some(result) = finished.take()
            {
                return result;
            }
            let now = clock::now();
            if now >= next_tick {
                reserve.set_target(policy.target(reserve.lane, now));
                next_tick = now + POLICY_TICK;
            }
            let idle = now.saturating_duration_since(last_write);
            let blocked = tx.capacity() == 0;
            if blocked && idle >= evict {
                return Err(io::Error::other("idle LAN relay evicted"));
            }
            let room = if blocked && finished.is_none() && idle < pause {
                reserve.headroom()
            } else {
                0
            };
            tokio::select! {
                biased;
                // Demand always wins, even with no free RAM or a slow origin.
                slot = tx.reserve() => {
                    let Ok(slot) = slot else { return Ok(()) };
                    let bytes = if let Some(bytes) = reserve.pop() {
                        bytes
                    } else {
                        let Some(bytes) = input.next(usize::MAX).await? else { return Ok(()) };
                        bytes
                    };
                    self.metrics.delivered_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    slot.send(Ok(bytes));
                    last_write = clock::now();
                }
                _ = tokio::time::sleep_until(next_tick.into()) => {}
                read = input.next(room), if room > 0 => match read {
                    Ok(Some(bytes)) => reserve.push(bytes),
                    // Any previously read prefix must drain before EOF or an error.
                    result => finished = Some(result.map(|_| ())),
                }
            }
        }
    }
}

async fn passthrough(input: &mut Input, tx: &Output, idle: Option<Duration>) -> io::Result<()> {
    while let Some(bytes) = input.next(usize::MAX).await? {
        let send = tx.send(Ok(bytes));
        let result = match idle {
            Some(limit) => tokio::time::timeout(limit, send)
                .await
                .map_err(|_| io::Error::other("idle LAN relay evicted"))?,
            None => send.await,
        };
        if result.is_err() {
            break;
        }
    }
    Ok(())
}
