//! Byte-truth preflight: read what a stream's container actually holds and
//! feed it, with playback outcomes and debrid cache answers, into Goose v2.
//!
//! * [`Prober`] reads the first 64 KiB of a resolved stream with an HTTP Range
//!   request (plus at most a few targeted `SeekHead` jumps) and runs the pure
//!   parsers in [`mkv`]/[`mp4`] over the fetched windows. It never reads
//!   `Attachments` or `Cues` payloads, never blocks playback, and gives up
//!   quietly at its 2.5 s deadline.
//! * [`Prober::read_cue_index`] and [`Prober::probe_with_cues`] read a single
//!   file's `Cues` element on demand (at most
//!   [`cues::MAX_CUES_BYTES`]) as a reference clock, under the same window,
//!   buffer and deadline rules.
//! * [`truth_from_facts`] reduces stored facts to the kernel's
//!   [`ContainerTruth`], counting only tracks the viewer would actually hear
//!   or read.
//! * [`budget::DebridBudgetPool`] and [`oracle`] keep debrid API work inside
//!   one priority budget and remember cache answers.
//!
//! See `docs/BYTE-TRUTH.md` for the full design.

pub mod accounts;
pub mod budget;
pub(crate) mod codec;
pub(crate) mod mkv;
pub mod model;
pub(crate) mod mp4;
pub mod oracle;
pub(crate) mod oshash;

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, Semaphore, watch};
use tokio::time::Instant;
use velvet_db::ReleaseFactsRow;
use velvet_proto::MediaKind;
use velvet_ranker::{
    AUDIO_AAC, AUDIO_AC3, AUDIO_DTS, AUDIO_DTS_HD, AUDIO_EAC3, AUDIO_FLAC, AUDIO_OPUS, AUDIO_OTHER,
    AUDIO_PCM, AUDIO_TRUEHD, ContainerTruth, TruthCodec, TruthContainer, TruthCues, TruthHdr,
};

pub(crate) use mkv::{cues, names_commentary};
pub use model::{AudioCodec, ContainerFacts, CuesState, HdrFormat, SubCodec, VideoCodec};
use model::{AudioTrack, Container, SparseBytes, Step, SubTrack, Window};

/// First window of every probe (live probes: 5 of 6 real files fit in one RTT).
pub const HEAD_WINDOW: u64 = 64 * 1024;
/// Whole-probe deadline, queueing included.
pub const PROBE_BUDGET: Duration = Duration::from_millis(2_500);
/// Fetched windows per probe, the OpenSubtitles tail included.
pub const MAX_WINDOWS: usize = 6;
/// Largest single targeted window (a `Tracks` or `Chapters` element).
pub const MAX_NEED: u64 = 4 * 1024 * 1024;
/// Smallest targeted window: one round trip is worth a few KiB.
const MIN_NEED: u64 = 16 * 1024;
/// Total bytes a probe may buffer.
const MAX_BUFFERED: u64 = 8 * 1024 * 1024;
/// Deadline for one lazy `Cues` read (subtitle auto-sync), queueing included.
pub const CUES_BUDGET: Duration = Duration::from_millis(2_500);
/// Probes in flight across the brain.
const MAX_CONCURRENT_PROBES: usize = 6;
const MAX_BACKGROUND_PROBES: usize = 3;
const PROBE_FALLBACK: Duration = Duration::from_millis(1500);
const MAX_DEFERRED_PROBES: usize = 32;
/// OpenSubtitles hashes need distinct head and tail windows.
const OS_HASH_MIN_SIZE: u64 = 128 * 1024;
/// Bounded tail window fetched concurrently with the head probe for known-size MKVs so
/// trailing `Cues` land in the same WAN RTT as `Info`/`Tracks`.
const SPECULATIVE_TAIL_LEN: u64 = 16 * 1024;
/// Header names a debrid resolve may ask us to forward on a probe.
const FORWARDED_HEADERS: &[&str] = &["authorization", "cookie", "referer", "user-agent"];

/// Optional fast-path parameters for [`Prober::probe_for_watch`].
#[derive(Default)]
pub(crate) struct WatchProbeOpts {
    /// When `Some(len)`, keep the byte-0 probe HTTP response open for up to `len` bytes and
    /// hand the live stream straight into a [`crate::watch::proxy::WatchSpan`] (zero 2nd TTFB).
    pub stream_len: Option<u64>,
    /// Client without a short total-body timeout to use when `stream_len` is `Some`.
    pub stream_client: Option<reqwest::Client>,
    /// Brain shutdown signal forwarded to any spawned live `WatchSpan`.
    pub shutdown: Option<tokio::sync::watch::Receiver<bool>>,
    /// When `Some(total_size)` for a known-size MKV candidate, fire a bounded tail fetch
    /// concurrently with the byte-0 head fetch so trailing `Cues` resolve in 1 WAN RTT.
    pub speculative_tail_size: Option<u64>,
}

/// What one probe learned.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeReport {
    pub facts: ContainerFacts,
    pub os_file_hash: Option<String>,
    pub windows: usize,
    pub elapsed: Duration,
}

/// What one lazy `Cues` read returned.
#[derive(Debug, Clone)]
pub struct CueRead {
    pub index: cues::CueIndex,
    /// The file's `ETag`/`Last-Modified`, when the server sent one.
    pub validator: Option<String>,
    pub total: Option<u64>,
    pub windows: usize,
    pub buffered: u64,
}

/// Bounded HTTP Range prober.
pub struct Prober {
    http: reqwest::Client,
    allow_private: bool,
    permits: Arc<Semaphore>,
    background: Semaphore,
    budget: Duration,
}

struct RangeReply {
    offset: u64,
    bytes: Vec<u8>,
    total: Option<u64>,
    /// The server honoured `Range` (206). A 200 reply is only a prefix.
    partial: bool,
    validator: Option<String>,
    /// Final URL after any redirects (pinned for subsequent windows in the same probe).
    final_url: Option<String>,
}

fn same_origin(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a), reqwest::Url::parse(b)) {
        (Ok(ua), Ok(ub)) => ua.origin() == ub.origin(),
        _ => false,
    }
}

impl RangeReply {
    fn consistent_with(&self, total: Option<u64>, validator: &mut Option<String>) -> bool {
        if !self.partial || self.total != total {
            return false;
        }
        match (&*validator, &self.validator) {
            (Some(expected), actual) => actual.as_deref() == Some(expected.as_str()),
            (None, Some(seen)) => {
                *validator = Some(seen.clone());
                true
            }
            (None, None) => true,
        }
    }
}

pub(crate) fn coalesce_windows(mut windows: Vec<Window>) -> Vec<Window> {
    if windows.len() <= 1 {
        return windows;
    }
    windows.sort_unstable_by_key(|&(offset, _)| offset);
    let mut merged: Vec<Window> = Vec::with_capacity(windows.len());
    for (offset, len) in windows {
        if len == 0 {
            continue;
        }
        let end = offset.saturating_add(len);
        if let Some((prev_off, prev_len)) = merged.last_mut() {
            let prev_end = prev_off.saturating_add(*prev_len);
            if offset <= prev_end {
                let combined = end.max(prev_end).saturating_sub(*prev_off);
                if combined <= MAX_NEED {
                    *prev_len = combined;
                    continue;
                }
            }
        }
        merged.push((offset, len));
    }
    merged
}

/// Reserve the whole batch before issuing any HTTP requests. Count overlapping
/// windows at their requested sizes, not at the smaller size of their union.
struct RangeBatch {
    ranges: Vec<Window>,
    bytes_left: u64,
    windows_left: usize,
}

impl RangeBatch {
    fn new(sparse: &SparseBytes, windows: usize) -> Self {
        Self {
            ranges: Vec::new(),
            bytes_left: MAX_BUFFERED.saturating_sub(sparse.buffered_bytes()),
            windows_left: MAX_WINDOWS.saturating_sub(windows),
        }
    }

    fn reserve(&mut self, offset: u64, len: u64) -> bool {
        if self.windows_left == 0 || len > self.bytes_left {
            return false;
        }
        self.ranges.push((offset, len));
        self.windows_left -= 1;
        self.bytes_left -= len;
        true
    }
}

impl Prober {
    /// Production prober: public-IP-only DNS, per-hop redirect validation,
    /// identity encoding (Range offsets must map 1:1 to file bytes).
    pub fn new() -> Result<Self> {
        let http = velvet_artwork::public_client_builder()
            .user_agent(concat!("velvet-preflight/", env!("VELVET_VERSION")))
            // Stream URLs carry debrid tokens: never hand one to a redirect target as a
            // Referer, and never route through an environment proxy that would bypass the
            // public-IP resolver.
            .referer(false)
            .no_proxy()
            .connect_timeout(Duration::from_secs(2))
            .timeout(PROBE_BUDGET)
            .no_gzip()
            .build()
            .context("failed to build preflight HTTP client")?;
        Ok(Self::with_client(http, false))
    }

    /// A prober that may reach loopback and LAN hosts (tests and local fixtures).
    #[doc(hidden)]
    pub fn for_local_testing() -> Self {
        let http = reqwest::Client::builder()
            .timeout(PROBE_BUDGET)
            .no_gzip()
            .build()
            .expect("plain reqwest client");
        Self::with_client(http, true)
    }

    fn with_client(http: reqwest::Client, allow_private: bool) -> Self {
        Self {
            http,
            allow_private,
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_PROBES)),
            background: Semaphore::new(MAX_BACKGROUND_PROBES),
            budget: PROBE_BUDGET,
        }
    }

    pub fn allows_private(&self) -> bool {
        self.allow_private
    }

    /// Probe one stream URL. Errors are expected (unsupported containers,
    /// slow CDNs, servers that ignore `Range`) and never reach the viewer.
    pub async fn probe(&self, url: &str, headers: &[(String, String)]) -> Result<ProbeReport> {
        self.probe_inner(
            url,
            headers,
            self.budget,
            false,
            false,
            true,
            WatchProbeOpts::default(),
        )
        .await
        .map(|(report, _, _, _)| report)
    }

    #[allow(dead_code)]
    pub(crate) async fn probe_with_cues(
        &self,
        url: &str,
        headers: &[(String, String)],
        budget: Duration,
    ) -> Result<(ProbeReport, Option<CueRead>)> {
        self.probe_inner(
            url,
            headers,
            budget,
            true,
            false,
            true,
            WatchProbeOpts::default(),
        )
        .await
        .map(|(report, cues, _, _)| (report, cues))
    }

    /// Watch Here probe: skips the unused OpenSubtitles tail hash fetch, widens standalone
    /// Matroska `Cues` header reads into a single RTT, optionally fuses the byte-0 response
    /// directly into a live `WatchSpan`, optionally fetches a bounded MKV tail concurrently,
    /// and retains the fetched `SparseBytes` (head + `Cues`) in RAM.
    pub(crate) async fn probe_for_watch(
        &self,
        url: &str,
        headers: &[(String, String)],
        budget: Duration,
        opts: WatchProbeOpts,
    ) -> Result<(
        ProbeReport,
        Option<CueRead>,
        SparseBytes,
        Option<Arc<crate::watch::proxy::WatchSpan>>,
    )> {
        self.probe_inner(url, headers, budget, true, false, false, opts)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn probe_inner(
        &self,
        url: &str,
        headers: &[(String, String)],
        budget: Duration,
        include_cues: bool,
        background: bool,
        include_os_hash: bool,
        opts: WatchProbeOpts,
    ) -> Result<(
        ProbeReport,
        Option<CueRead>,
        SparseBytes,
        Option<Arc<crate::watch::proxy::WatchSpan>>,
    )> {
        let started = Instant::now();
        let deadline = started + budget;
        if !self.allow_private {
            velvet_artwork::validate_artwork_url(url).context("stream url is not probeable")?;
        }
        let _background = background
            .then(|| self.background.try_acquire())
            .transpose()
            .context("background preflight busy")?;
        let _permit = if background {
            self.permits.try_acquire().context("preflight busy")?
        } else {
            tokio::time::timeout_at(deadline, self.permits.acquire())
                .await
                .map_err(|_| anyhow!("preflight queue timed out"))?
                .context("preflight closed")?
        };

        let tail_spec = opts
            .speculative_tail_size
            .filter(|&size| include_cues && size >= 2 * HEAD_WINDOW)
            .map(|size| (size - SPECULATIVE_TAIL_LEN, SPECULATIVE_TAIL_LEN));
        let (head_res, spec_tail_res) = match tail_spec {
            Some((tail_off, tail_len)) => {
                let (h, t) = tokio::join!(
                    self.fetch_head_streaming(
                        url,
                        headers,
                        opts.stream_len,
                        opts.stream_client.as_ref(),
                        opts.shutdown.clone(),
                        deadline,
                    ),
                    self.fetch(url, headers, tail_off, tail_len, deadline),
                );
                (h, Some(t))
            }
            None => (
                self.fetch_head_streaming(
                    url,
                    headers,
                    opts.stream_len,
                    opts.stream_client.as_ref(),
                    opts.shutdown.clone(),
                    deadline,
                )
                .await,
                None,
            ),
        };
        let (head, mut live_span) = head_res?;
        // Pin any redirect destination from the head probe so subsequent range windows
        // don't re-walk 302 addon -> debrid redirect chains. Drop custom headers if the
        // redirect crossed origins.
        let pinned_url = head.final_url.as_deref().unwrap_or(url);
        let pinned_headers: &[(String, String)] = if same_origin(url, pinned_url) {
            headers
        } else {
            &[]
        };

        let mut sparse = SparseBytes::new(head.total);
        let partial_ok = head.partial;
        let mut validator = head.validator;
        let total = head.total;
        sparse.insert(0, head.bytes);
        let mut windows = 1;

        let container = sniff(sparse.available_from(0));
        if let Some(Ok(tail_reply)) = spec_tail_res
            && container == Container::Mkv
            && tail_reply.consistent_with(total, &mut validator)
        {
            sparse.insert(tail_reply.offset, tail_reply.bytes);
            windows += 1;
        }
        let partial = match container {
            Container::Mkv => mkv::parse_mkv_partial,
            Container::Mp4 => mp4::parse_mp4_partial,
            other => {
                if let Some(span) = live_span.take() {
                    span.clear();
                }
                let facts = ContainerFacts {
                    container: other,
                    size_bytes: total,
                    ..ContainerFacts::default()
                };
                return Ok((
                    ProbeReport {
                        facts,
                        os_file_hash: None,
                        windows,
                        elapsed: started.elapsed(),
                    },
                    None,
                    sparse,
                    None,
                ));
            }
        };

        let mut tail = if include_os_hash {
            total
                .filter(|&size| partial_ok && size >= OS_HASH_MIN_SIZE)
                .map(|size| size - HEAD_WINDOW)
        } else {
            None
        };
        let mut saved_tail: Option<(u64, Vec<u8>)> = None;
        let mut failed_offsets: Vec<u64> = Vec::new();
        let settle =
            |sparse: &SparseBytes, why: &str| partial(sparse).ok_or_else(|| anyhow!("{why}"));
        let mut facts = loop {
            let (step, tail_clear) = if container == Container::Mkv {
                mkv::probe_step(&sparse, tail)
            } else {
                (mp4::parse_mp4(&sparse), true)
            };
            let (ready, needs) = match step {
                Step::Done(facts) => (Some(facts), Vec::new()),
                Step::Fail(reason) => bail!("container parse failed: {reason}"),
                _ if !partial_ok => break settle(&sparse, "server ignores Range")?,
                Step::Need { offset, len } => (None, vec![(offset, len)]),
                Step::NeedMany(needs) => (None, needs),
            };
            let mut clamped_needs = Vec::with_capacity(needs.len());
            for (offset, len) in needs {
                if total.is_some_and(|size| offset >= size) {
                    bail!("parser asked past the end of the file");
                }
                // MKV has already sized its windows, including header-only reads.
                let len = if container == Container::Mp4 {
                    len.max(MIN_NEED)
                } else {
                    len
                };
                let len = total
                    .map_or(len, |size| len.min(size - offset))
                    .min(MAX_NEED);
                if len != 0 {
                    clamped_needs.push((offset, len));
                }
            }
            let merged_needs = coalesce_windows(clamped_needs);

            let mut batch = RangeBatch::new(&sparse, windows);
            // If the pending hash tail covers part of a required parser need,
            // reserve it first so one window serves both parser and hash.
            // Otherwise reserve required metadata first so the optional hash
            // never crowds out Tracks/Info/Chapters.
            let tail_candidate = tail.filter(|_| tail_clear);
            let tail_helps_parser = tail_candidate.is_some_and(|at| {
                merged_needs
                    .iter()
                    .any(|&(offset, len)| offset.saturating_add(len) > at)
            });
            let mut tail_at = if tail_helps_parser {
                tail.take().filter(|&at| batch.reserve(at, HEAD_WINDOW))
            } else {
                None
            };
            for (offset, len) in merged_needs {
                if failed_offsets.contains(&offset) {
                    continue;
                }
                let len = tail_at.map_or(len, |end| len.min(end.saturating_sub(offset)));
                if len != 0 && !batch.reserve(offset, len.min(MAX_NEED)) {
                    break;
                }
            }
            if tail_at.is_none() && tail_clear && (ready.is_some() || batch.windows_left >= 2) {
                tail_at = tail.take().filter(|&at| batch.reserve(at, HEAD_WINDOW));
            }
            if batch.ranges.is_empty() {
                break match ready {
                    Some(facts) => facts,
                    None => settle(&sparse, "probe range budget exhausted")?,
                };
            }
            windows += batch.ranges.len();
            let replies = self
                .fetch_batch(pinned_url, pinned_headers, &batch, deadline)
                .await;
            let mut fetch_error = None;
            let mut inserted_parser = false;
            for ((offset, _), reply) in batch.ranges.into_iter().zip(replies) {
                if Some(offset) == tail_at {
                    // A short or stale hash read is optional, not parser evidence.
                    if let Ok(reply) = reply
                        && reply.consistent_with(total, &mut validator)
                        && reply.bytes.len() as u64 == HEAD_WINDOW
                    {
                        saved_tail = Some((offset, reply.bytes.clone()));
                        if ready.is_none() || include_cues {
                            sparse.insert(offset, reply.bytes);
                            inserted_parser = true;
                        }
                    }
                } else {
                    match reply {
                        Ok(reply) if reply.consistent_with(total, &mut validator) => {
                            sparse.insert(offset, reply.bytes);
                            inserted_parser = true;
                        }
                        Ok(_) => bail!("stream changed between range requests"),
                        Err(err) => {
                            failed_offsets.push(offset);
                            fetch_error = Some(err);
                        }
                    }
                }
            }
            if let Some(facts) = ready {
                break facts;
            }
            if let Some(err) = fetch_error
                && !inserted_parser
            {
                break settle(&sparse, &format!("{err:#}"))?;
            }
        };
        let os_file_hash = saved_tail.and_then(|(offset, tail_bytes)| {
            sparse.head(HEAD_WINDOW as usize).and_then(|head| {
                oshash::opensubtitles_hash(head, &tail_bytes, offset + HEAD_WINDOW)
            })
        });
        facts.size_bytes = facts.size_bytes.or(total);
        let cue_read = if include_cues && partial_ok && facts.cues == CuesState::Present {
            self.read_cues_from_sparse(
                pinned_url,
                pinned_headers,
                deadline,
                &mut sparse,
                validator,
                windows,
                !include_os_hash,
            )
            .await
            .ok()
        } else {
            None
        };
        Ok((
            ProbeReport {
                facts,
                os_file_hash,
                windows,
                elapsed: started.elapsed(),
            },
            cue_read,
            sparse,
            live_span,
        ))
    }

    /// Read one MKV's `Cues` index (and the `Info`/`Tracks` it needs) for subtitle
    /// auto-sync: [`MAX_WINDOWS`] windows, [`MAX_BUFFERED`] bytes and `budget` at most,
    /// every reply checked against the first one's size and validator.
    pub async fn read_cue_index(
        &self,
        url: &str,
        headers: &[(String, String)],
        budget: Duration,
    ) -> Result<CueRead> {
        let started = Instant::now();
        let deadline = started + budget;
        if !self.allow_private {
            velvet_artwork::validate_artwork_url(url).context("stream url is not probeable")?;
        }
        let _permit = tokio::time::timeout_at(deadline, self.permits.acquire())
            .await
            .map_err(|_| anyhow!("preflight queue timed out"))?
            .map_err(|_| anyhow!("preflight closed"))?;

        let head = self.fetch(url, headers, 0, HEAD_WINDOW, deadline).await?;
        if !head.partial {
            bail!("server ignores Range");
        }
        let mut sparse = SparseBytes::new(head.total);
        sparse.insert(0, head.bytes);
        self.read_cues_from_sparse(
            url,
            headers,
            deadline,
            &mut sparse,
            head.validator,
            1,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn read_cues_from_sparse(
        &self,
        url: &str,
        headers: &[(String, String)],
        deadline: Instant,
        sparse: &mut SparseBytes,
        mut validator: Option<String>,
        mut windows: usize,
        single_rtt_lookahead: bool,
    ) -> Result<CueRead> {
        if sniff(sparse.available_from(0)) != Container::Mkv {
            bail!("not matroska");
        }
        let total = sparse.total_size;
        loop {
            let needs = match cues::read_cues(sparse) {
                cues::CueStep::Done(index) => {
                    return Ok(CueRead {
                        index,
                        validator,
                        total,
                        windows,
                        buffered: sparse.buffered_bytes(),
                    });
                }
                cues::CueStep::Fail(reason) => bail!("cues read failed: {reason}"),
                cues::CueStep::Need { offset, len } => vec![(offset, len)],
                cues::CueStep::NeedMany(needs) => needs,
            };
            let mut batch = RangeBatch::new(sparse, windows);
            for (offset, len) in needs {
                // On Watch Here probes where the OS-hash tail was skipped, widen a standalone
                // 12-byte Cues header probe into a bounded lookahead so Cues lands in one RTT.
                let len = if single_rtt_lookahead && len == 12 {
                    256 * 1024
                } else {
                    len
                };
                let len = match total {
                    Some(size) if offset >= size => bail!("cues read past the end of the file"),
                    Some(size) => len.min(size - offset),
                    None => len,
                };
                let len = len.min(MAX_NEED);
                let covered = len.min(sparse.available_from(offset).len() as u64);
                if covered < len && !batch.reserve(offset + covered, len - covered) {
                    break;
                }
            }
            if batch.ranges.is_empty() {
                bail!("cues range budget exhausted");
            }
            windows += batch.ranges.len();
            for reply in self.fetch_batch(url, headers, &batch, deadline).await {
                let reply = reply?;
                if !reply.consistent_with(total, &mut validator) {
                    bail!("stream changed between range requests");
                }
                sparse.insert(reply.offset, reply.bytes);
            }
        }
    }

    async fn fetch_batch(
        &self,
        url: &str,
        headers: &[(String, String)],
        batch: &RangeBatch,
        deadline: Instant,
    ) -> Vec<Result<RangeReply>> {
        futures::future::join_all(
            batch
                .ranges
                .iter()
                .map(|&(offset, len)| self.fetch(url, headers, offset, len, deadline)),
        )
        .await
    }

    async fn fetch(
        &self,
        url: &str,
        headers: &[(String, String)],
        offset: u64,
        len: u64,
        deadline: Instant,
    ) -> Result<RangeReply> {
        let end = offset
            .checked_add(len)
            .and_then(|end| end.checked_sub(1))
            .ok_or_else(|| anyhow!("range {offset}+{len} overflows"))?;
        let mut request = self
            .http
            .get(url)
            .header(reqwest::header::RANGE, format!("bytes={offset}-{end}"))
            .header(reqwest::header::ACCEPT_ENCODING, "identity");
        for (name, value) in headers {
            if FORWARDED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
                request = request.header(name.as_str(), value.as_str());
            }
        }
        let mut response = tokio::time::timeout_at(deadline, request.send())
            .await
            .map_err(|_| anyhow!("range request timed out"))?
            .context("range request failed")?;
        if response
            .headers()
            .get(reqwest::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
        {
            bail!("encoded range responses cannot be mapped to file offsets");
        }
        let validator = response
            .headers()
            .get(reqwest::header::ETAG)
            .or_else(|| response.headers().get(reqwest::header::LAST_MODIFIED))
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let (start, expected, total, partial) = match response.status().as_u16() {
            206 => {
                let range = response
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range)
                    .ok_or_else(|| anyhow!("206 without a usable Content-Range"))?;
                if range.0 != offset || range.1 > end {
                    bail!(
                        "server returned bytes {}-{} for {offset}-{end}",
                        range.0,
                        range.1
                    );
                }
                (range.0, range.1 - range.0 + 1, range.2, true)
            }
            200 if offset == 0 => (0, len, response.content_length(), false),
            status => bail!("range request returned HTTP {status}"),
        };
        let mut bytes = Vec::with_capacity(expected.min(MAX_NEED) as usize);
        while (bytes.len() as u64) < expected {
            let chunk = tokio::time::timeout_at(deadline, response.chunk())
                .await
                .map_err(|_| anyhow!("range body timed out"))?
                .context("range body failed")?;
            let Some(chunk) = chunk else { break };
            let room = (expected - bytes.len() as u64) as usize;
            bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
        }
        if partial && bytes.len() as u64 != expected {
            bail!("range body ended after {} of {expected} bytes", bytes.len());
        }
        let final_url = Some(response.url().as_str().to_owned());
        Ok(RangeReply {
            offset: start,
            bytes,
            total,
            partial,
            validator,
            final_url,
        })
    }

    /// Fetch byte `0..HEAD_WINDOW` for probing, optionally issuing a larger Range request
    /// (`stream_len`) and handing the still-open `reqwest::Response` directly into a live
    /// [`crate::watch::proxy::WatchSpan`] once the first 64 KiB arrive.
    async fn fetch_head_streaming(
        &self,
        url: &str,
        headers: &[(String, String)],
        stream_len: Option<u64>,
        stream_client: Option<&reqwest::Client>,
        shutdown: Option<tokio::sync::watch::Receiver<bool>>,
        deadline: Instant,
    ) -> Result<(RangeReply, Option<Arc<crate::watch::proxy::WatchSpan>>)> {
        let Some((want_len, shutdown)) = stream_len.filter(|&l| l > HEAD_WINDOW).zip(shutdown)
        else {
            let reply = self.fetch(url, headers, 0, HEAD_WINDOW, deadline).await?;
            return Ok((reply, None));
        };
        let client = stream_client.unwrap_or(&self.http);
        let end = want_len - 1;
        let mut request = client
            .get(url)
            .header(reqwest::header::RANGE, format!("bytes=0-{end}"))
            .header(reqwest::header::ACCEPT_ENCODING, "identity");
        for (name, value) in headers {
            if FORWARDED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
                request = request.header(name.as_str(), value.as_str());
            }
        }
        let mut response = tokio::time::timeout_at(deadline, request.send())
            .await
            .map_err(|_| anyhow!("range request timed out"))?
            .context("range request failed")?;
        if response
            .headers()
            .get(reqwest::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
        {
            bail!("encoded range responses cannot be mapped to file offsets");
        }
        let final_url = Some(response.url().as_str().to_owned());
        let validator = response
            .headers()
            .get(reqwest::header::ETAG)
            .or_else(|| response.headers().get(reqwest::header::LAST_MODIFIED))
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let (expected_total_span, total, partial) = match response.status().as_u16() {
            206 => {
                let range = response
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range)
                    .ok_or_else(|| anyhow!("206 without a usable Content-Range"))?;
                if range.0 != 0 || range.1 > end {
                    bail!("server returned bytes {}-{} for 0-{end}", range.0, range.1);
                }
                (range.1 - range.0 + 1, range.2, true)
            }
            200 => {
                let cap = response
                    .content_length()
                    .map_or(want_len, |cl| cl.min(want_len));
                (cap, response.content_length(), false)
            }
            status => bail!("range request returned HTTP {status}"),
        };
        let head_target = expected_total_span.min(HEAD_WINDOW) as usize;
        let mut collected = Vec::with_capacity(head_target);
        let mut hit_eof = false;
        while collected.len() < head_target {
            let chunk = tokio::time::timeout_at(deadline, response.chunk())
                .await
                .map_err(|_| anyhow!("range body timed out"))?
                .context("range body failed")?;
            let Some(chunk) = chunk else {
                hit_eof = true;
                break;
            };
            let room = (expected_total_span as usize).saturating_sub(collected.len());
            if room == 0 {
                break;
            }
            collected.extend_from_slice(&chunk[..chunk.len().min(room)]);
        }
        if partial && hit_eof && (collected.len() as u64) < head_target as u64 {
            bail!(
                "range body ended after {} of {head_target} head bytes",
                collected.len()
            );
        }
        let head_bytes = collected[..collected.len().min(HEAD_WINDOW as usize)].to_vec();
        let span = if (!hit_eof && expected_total_span > HEAD_WINDOW)
            || collected.len() > HEAD_WINDOW as usize
        {
            Some(crate::watch::proxy::WatchSpan::spawn_from_live_response(
                0,
                expected_total_span,
                collected,
                response,
                shutdown,
            ))
        } else {
            None
        };
        Ok((
            RangeReply {
                offset: 0,
                bytes: head_bytes,
                total,
                partial,
                validator,
                final_url,
            },
            span,
        ))
    }
}

/// `bytes a-b/total` (total may be `*`).
fn parse_content_range(raw: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = raw.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (a, b) = range.split_once('-')?;
    let (a, b) = (a.trim().parse::<u64>().ok()?, b.trim().parse::<u64>().ok()?);
    if b < a {
        return None;
    }
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse::<u64>().ok()?),
    };
    if total.is_some_and(|t| b >= t) {
        return None;
    }
    Some((a, b, total))
}

pub(crate) fn sniff(head: &[u8]) -> Container {
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Container::Mkv;
    }
    if head.len() >= 8
        && matches!(
            &head[4..8],
            b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide"
        )
    {
        return Container::Mp4;
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"AVI " {
        return Container::Avi;
    }
    if head.len() > 376 && head[0] == 0x47 && head[188] == 0x47 && head[376] == 0x47 {
        return Container::Ts;
    }
    Container::Unknown
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

/// Canonical `release_facts`/`release_outcome` file key, never ambiguous:
/// an explicit torrent file index (>= 0), -1 for a movie's whole torrent, and
/// a synthetic per-episode key for season packs played without an index.
pub fn file_key(
    kind: MediaKind,
    file_idx: Option<u32>,
    season: Option<u16>,
    episode: Option<u16>,
) -> i64 {
    match (file_idx, kind, season, episode) {
        (Some(idx), _, _, _) => i64::from(idx),
        // Distinct for every (u16 season, u16 episode) pair.
        (None, MediaKind::Series | MediaKind::Anime, Some(s), Some(e)) => {
            -(EPISODE_KEY_BASE + i64::from(s) * 65_536 + i64::from(e))
        }
        _ => -1,
    }
}

/// Synthetic per-episode keys start at or below `-EPISODE_KEY_BASE`.
pub const EPISODE_KEY_BASE: i64 = 1_000_000_000;

/// True when `file_key` is a synthetic per-episode key (shared across unconfirmed
/// files for the same `(info_hash, season, episode)` rather than bound to one `file_idx`).
pub fn is_episode_key(file_key: i64) -> bool {
    file_key <= -EPISODE_KEY_BASE
}

pub fn normalize_hash(hash: &str) -> String {
    // The caller's spelling, lowercased: persisted release facts, outcomes
    // and cache rows are keyed by it. In-memory account state (snapshots,
    // refs) uses canonical hex instead.
    hash.trim().to_ascii_lowercase()
}

/// Lowercase basename, for comparing a candidate's filename with the file a
/// debrid actually served.
pub fn normalized_basename(name: &str) -> Option<String> {
    let base = name
        .trim()
        .rsplit(['/', '\\'])
        .next()?
        .trim()
        .to_ascii_lowercase();
    (!base.is_empty()).then_some(base)
}

/// A peer that shares the brain's LAN (and so its public IP). Tailscale's
/// CGNAT range may be anywhere, so it does not count, and neither does
/// loopback: a TV is never on the brain's own host, so a loopback peer is a
/// local proxy that may be forwarding a remote client.
pub fn peer_on_lan(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return peer_on_lan(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            (seg[0] & 0xfe00) == 0xfc00 || (seg[0] & 0xffc0) == 0xfe80
        }
    }
}

// ---------------------------------------------------------------------------
// Facts <-> rows <-> truth
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioTrackJson {
    pub track_idx: u32,
    pub codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_commentary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubTrackJson {
    pub track_idx: u32,
    pub codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_forced: bool,
    #[serde(default)]
    pub is_sdh: bool,
}

impl From<&AudioTrack> for AudioTrackJson {
    fn from(t: &AudioTrack) -> Self {
        Self {
            track_idx: t.track_idx,
            codec: t.codec.as_str().into(),
            channels: t.channels,
            lang: t.lang.clone(),
            title: t.title.clone(),
            is_default: t.is_default,
            is_commentary: t.is_commentary,
        }
    }
}

impl From<&SubTrack> for SubTrackJson {
    fn from(t: &SubTrack) -> Self {
        Self {
            track_idx: t.track_idx,
            codec: t.codec.as_str().into(),
            lang: t.lang.clone(),
            title: t.title.clone(),
            is_default: t.is_default,
            is_forced: t.is_forced,
            is_sdh: t.is_sdh,
        }
    }
}

/// `release_facts.evidence` bits: what the probe could verify.
pub const EVIDENCE_HDR: i64 = 1;
pub const EVIDENCE_TRACKS_COMPLETE: i64 = 2;
pub const EVIDENCE_STEREO_3D: i64 = 4;
/// The bounded local playback probe ran, even if damaged media left gaps.
pub(crate) const EVIDENCE_LOCAL_EXTENDED: i64 = 8;

/// A `release_facts` row for one probe of `(info_hash, file_key)`.
pub fn facts_row(info_hash: &str, file_key: i64, report: &ProbeReport) -> ReleaseFactsRow {
    let f = &report.facts;
    let audio: Vec<AudioTrackJson> = f.audio_tracks.iter().map(AudioTrackJson::from).collect();
    let subs: Vec<SubTrackJson> = f.sub_tracks.iter().map(SubTrackJson::from).collect();
    let mut evidence = 0;
    if f.hdr_evidence {
        evidence |= EVIDENCE_HDR;
    }
    if f.tracks_complete {
        evidence |= EVIDENCE_TRACKS_COMPLETE;
    }
    if f.stereo_3d {
        evidence |= EVIDENCE_STEREO_3D;
    }
    let to_i64 = |v: Option<u32>| v.map(i64::from);
    ReleaseFactsRow {
        info_hash: normalize_hash(info_hash),
        file_idx: file_key,
        container: f.container.as_str().into(),
        duration_ms: f.duration_ms.and_then(|ms| i64::try_from(ms).ok()),
        vcodec: f.vcodec.map(|c| c.as_str().into()),
        width: to_i64(f.width),
        height: to_i64(f.height),
        bit_depth: f.bit_depth.map(i64::from),
        fps_num: to_i64(f.fps_num),
        fps_den: to_i64(f.fps_den),
        // NULL means "no colour evidence", never "verified SDR".
        hdr: f.hdr_evidence.then(|| f.hdr.as_str().into()),
        dv_profile: f.dv_profile.map(i64::from),
        dv_bl_compat: f.dv_bl_compat.map(i64::from),
        dv_has_el: f.dv_has_el,
        has_cues: f.cues.as_db(),
        has_font_attachments: f.has_font_attachments,
        attachment_bytes: i64::try_from(f.attachment_bytes).unwrap_or(i64::MAX),
        has_ordered_chapters: f.has_ordered_chapters,
        os_file_hash: report.os_file_hash.clone(),
        size_bytes: f.size_bytes.and_then(|s| i64::try_from(s).ok()),
        audio_tracks_json: serde_json::to_string(&audio).unwrap_or_else(|_| "[]".into()),
        sub_tracks_json: serde_json::to_string(&subs).unwrap_or_else(|_| "[]".into()),
        evidence,
        probed_at: Utc::now(),
    }
}

/// Combine a retry's facts with an earlier row: verified fields survive, and
/// the retry fills what the earlier probe could not read.
pub fn merge_facts(old: ReleaseFactsRow, fresh: ReleaseFactsRow) -> ReleaseFactsRow {
    let fresh_tracks = fresh.evidence & EVIDENCE_TRACKS_COMPLETE != 0;
    let old_tracks = old.evidence & EVIDENCE_TRACKS_COMPLETE != 0;
    ReleaseFactsRow {
        duration_ms: fresh.duration_ms.or(old.duration_ms),
        vcodec: fresh.vcodec.or(old.vcodec),
        width: fresh.width.or(old.width),
        height: fresh.height.or(old.height),
        bit_depth: fresh.bit_depth.or(old.bit_depth),
        fps_num: fresh.fps_num.or(old.fps_num),
        fps_den: fresh.fps_den.or(old.fps_den),
        hdr: fresh.hdr.or(old.hdr),
        dv_profile: fresh.dv_profile.or(old.dv_profile),
        dv_bl_compat: fresh.dv_bl_compat.or(old.dv_bl_compat),
        dv_has_el: fresh.dv_has_el || old.dv_has_el,
        has_cues: if fresh.has_cues == CuesState::Unknown.as_db() {
            old.has_cues
        } else {
            fresh.has_cues
        },
        has_font_attachments: fresh.has_font_attachments || old.has_font_attachments,
        attachment_bytes: fresh.attachment_bytes.max(old.attachment_bytes),
        has_ordered_chapters: fresh.has_ordered_chapters || old.has_ordered_chapters,
        os_file_hash: fresh.os_file_hash.or(old.os_file_hash),
        size_bytes: fresh.size_bytes.or(old.size_bytes),
        audio_tracks_json: merge_tracks::<AudioTrackJson>(
            &old.audio_tracks_json,
            &fresh.audio_tracks_json,
            old_tracks,
            fresh_tracks,
        ),
        sub_tracks_json: merge_tracks::<SubTrackJson>(
            &old.sub_tracks_json,
            &fresh.sub_tracks_json,
            old_tracks,
            fresh_tracks,
        ),
        evidence: fresh.evidence | old.evidence,
        ..fresh
    }
}

trait TrackId {
    fn track_idx(&self) -> u32;
    /// Fold a sparser observation of the same track in: what it saw wins, and
    /// what it missed (a title, a language, a commentary or forced flag) stays.
    fn absorb(&mut self, newer: Self);
}

impl TrackId for AudioTrackJson {
    fn track_idx(&self) -> u32 {
        self.track_idx
    }

    fn absorb(&mut self, newer: Self) {
        self.codec = newer.codec;
        self.channels = newer.channels.or(self.channels);
        self.lang = newer.lang.or(self.lang.take());
        self.title = newer.title.or(self.title.take());
        self.is_default |= newer.is_default;
        self.is_commentary |= newer.is_commentary;
    }
}

impl TrackId for SubTrackJson {
    fn track_idx(&self) -> u32 {
        self.track_idx
    }

    fn absorb(&mut self, newer: Self) {
        self.codec = newer.codec;
        self.lang = newer.lang.or(self.lang.take());
        self.title = newer.title.or(self.title.take());
        self.is_default |= newer.is_default;
        self.is_forced |= newer.is_forced;
        self.is_sdh |= newer.is_sdh;
    }
}

/// A complete inventory supersedes partial ones; two partial inventories
/// combine by track id, field by field.
fn merge_tracks<T>(old: &str, fresh: &str, old_complete: bool, fresh_complete: bool) -> String
where
    T: TrackId + Serialize + for<'de> Deserialize<'de>,
{
    if fresh_complete {
        return fresh.to_string();
    }
    if old_complete {
        return old.to_string();
    }
    let mut merged: Vec<T> = serde_json::from_str(old).unwrap_or_default();
    for track in serde_json::from_str::<Vec<T>>(fresh).unwrap_or_default() {
        match merged
            .iter_mut()
            .find(|t| t.track_idx() == track.track_idx())
        {
            Some(slot) => slot.absorb(track),
            None => merged.push(track),
        }
    }
    merged.sort_by_key(TrackId::track_idx);
    serde_json::to_string(&merged).unwrap_or_else(|_| fresh.to_string())
}

/// The viewer's languages for one resolve, as two-letter codes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackLanguages {
    /// Subtitle language the viewer reads (default English).
    pub subtitle: String,
    /// Audio language the viewer asked for, if any.
    pub audio: Option<String>,
    /// The work's original language.
    pub original: Option<String>,
}

/// Whether the viewer wants full dialogue subtitles. A preferred language
/// under `Forced only` or `Off` only orders and labels tracks: a file with no
/// full track in it still plays the way the viewer asked.
pub(crate) fn wants_dialogue_subtitles(prefs: &velvet_proto::PlaybackPrefs) -> bool {
    !matches!(prefs.subtitle_default.as_str(), "forced_only" | "off")
}

impl TrackLanguages {
    /// A language equal to the original is never itself an anime dub.
    pub(crate) fn target_audio(&self, kind: MediaKind) -> &str {
        if kind == MediaKind::Anime {
            self.audio
                .as_deref()
                .filter(|&a| Some(a) != self.original.as_deref())
        } else {
            self.audio.as_deref().or(self.original.as_deref())
        }
        .unwrap_or(&self.subtitle)
    }
}

/// Resolution tier from both pixel dimensions, so a `3840x1600` scope crop
/// stays 2160p and `1920x1088` macroblock padding stays 1080p.
pub fn resolution_tier(width: Option<i64>, height: Option<i64>) -> u16 {
    let (w, h) = (width.unwrap_or(0), height.unwrap_or(0));
    if w >= 3_400 || h >= 2_000 {
        2160
    } else if w >= 1_700 || h >= 1_000 {
        1080
    } else if w >= 1_100 || h >= 650 {
        720
    } else if h >= 560 {
        576
    } else if h > 0 || w > 0 {
        480
    } else {
        0
    }
}

fn lang_code(raw: Option<&str>) -> Option<std::borrow::Cow<'_, str>> {
    use std::borrow::Cow;
    let raw = raw?.trim();
    let primary = raw.split(['-', '_']).next()?;
    // Ordinary lowercase ISO-639-1 codes are already normalized. Leave aliases,
    // undetermined tags, and other forms to the shared normalizer.
    if primary.len() == 2
        && primary.bytes().all(|b| b.is_ascii_lowercase())
        && !matches!(primary, "iw" | "cn" | "xx")
    {
        Some(Cow::Borrowed(primary))
    } else {
        crate::subtitles::normalize_lang_code(raw).map(Cow::Owned)
    }
}

#[derive(Deserialize)]
struct TrackText<'a>(#[serde(borrow)] std::borrow::Cow<'a, str>);

// Validate all the fields of the persisted types, even the ones truth doesn't use.
// This keeps the empty-inventory fallback for any malformed track in the array.
#[derive(Deserialize)]
struct TruthAudio<'a> {
    #[serde(rename = "track_idx")]
    _track_idx: u32,
    #[serde(borrow)]
    codec: TrackText<'a>,
    #[serde(default)]
    channels: Option<u8>,
    #[serde(default, borrow)]
    lang: Option<TrackText<'a>>,
    #[serde(default, borrow, rename = "title")]
    _title: Option<TrackText<'a>>,
    #[serde(default)]
    is_default: bool,
    #[serde(default)]
    is_commentary: bool,
}

#[derive(Deserialize)]
struct TruthSub<'a> {
    #[serde(rename = "track_idx")]
    _track_idx: u32,
    #[serde(borrow)]
    codec: TrackText<'a>,
    #[serde(default, borrow)]
    lang: Option<TrackText<'a>>,
    #[serde(default, borrow, rename = "title")]
    _title: Option<TrackText<'a>>,
    #[serde(default, rename = "is_default")]
    _is_default: bool,
    #[serde(default)]
    is_forced: bool,
    #[serde(default, rename = "is_sdh")]
    _is_sdh: bool,
}

/// Fast path for the compact field order emitted by `AudioTrackJson` and
/// `SubTrackJson`. Escapes, reordered fields, and other JSON forms fall back
/// to serde; no result from an incomplete or malformed array escapes.
struct CompactTracks<'a>(&'a str);

impl<'a> CompactTracks<'a> {
    fn take(&mut self, prefix: &str) -> bool {
        if let Some(tail) = self.0.strip_prefix(prefix) {
            self.0 = tail;
            true
        } else {
            false
        }
    }

    fn uint(&mut self) -> Option<u32> {
        let first = self.0.as_bytes().first()?.wrapping_sub(b'0');
        if first > 9 {
            return None;
        }
        self.0 = &self.0[1..];
        let mut value = u32::from(first);
        if first != 0 {
            for b in self.0.bytes() {
                let digit = b.wrapping_sub(b'0');
                if digit > 9 {
                    break;
                }
                value = value.checked_mul(10)?.checked_add(u32::from(digit))?;
                self.0 = &self.0[1..];
            }
        }
        Some(value)
    }

    fn text(&mut self) -> Option<TrackText<'a>> {
        if !self.take("\"") {
            return None;
        }
        let end = self
            .0
            .bytes()
            .position(|b| b < b' ' || matches!(b, b'"' | b'\\'))?;
        if self.0.as_bytes()[end] != b'"' {
            return None;
        }
        let (value, tail) = self.0.split_at(end);
        self.0 = &tail[1..];
        Some(TrackText(value.into()))
    }

    fn optional_text(&mut self, key: &str) -> Option<Option<TrackText<'a>>> {
        if self.take(key) {
            Some(Some(self.text()?))
        } else {
            Some(None)
        }
    }

    fn flag(&mut self, key: &str) -> Option<bool> {
        if !self.take(key) {
            return None;
        }
        if self.take("false") {
            Some(false)
        } else if self.take("true") {
            Some(true)
        } else {
            None
        }
    }

    fn track_head(&mut self) -> Option<(u32, TrackText<'a>)> {
        if !self.take("{\"track_idx\":") {
            return None;
        }
        let index = self.uint()?;
        self.take(",\"codec\":").then_some(())?;
        Some((index, self.text()?))
    }

    fn audio(&mut self) -> Option<TruthAudio<'a>> {
        let (index, codec) = self.track_head()?;
        let channels = if self.take(",\"channels\":") {
            Some(u8::try_from(self.uint()?).ok()?)
        } else {
            None
        };
        let lang = self.optional_text(",\"lang\":")?;
        let title = self.optional_text(",\"title\":")?;
        let is_default = self.flag(",\"is_default\":")?;
        let is_commentary = self.flag(",\"is_commentary\":")?;
        self.take("}").then_some(TruthAudio {
            _track_idx: index,
            codec,
            channels,
            lang,
            _title: title,
            is_default,
            is_commentary,
        })
    }

    fn sub(&mut self) -> Option<TruthSub<'a>> {
        let (index, codec) = self.track_head()?;
        let lang = self.optional_text(",\"lang\":")?;
        let title = self.optional_text(",\"title\":")?;
        let is_default = self.flag(",\"is_default\":")?;
        let is_forced = self.flag(",\"is_forced\":")?;
        let is_sdh = self.flag(",\"is_sdh\":")?;
        self.take("}").then_some(TruthSub {
            _track_idx: index,
            codec,
            lang,
            _title: title,
            _is_default: is_default,
            is_forced,
            _is_sdh: is_sdh,
        })
    }

    fn fold<T, A: Default>(
        mut self,
        parse: fn(&mut Self) -> Option<T>,
        f: &mut impl FnMut(&mut A, T),
    ) -> Option<A> {
        if !self.take("[") {
            return None;
        }
        let mut acc = A::default();
        if self.0 == "]" {
            return Some(acc);
        }
        loop {
            f(&mut acc, parse(&mut self)?);
            if !self.take(",") {
                return (self.0 == "]").then_some(acc);
            }
        }
    }
}

fn fold_stored_tracks<'de, T: Deserialize<'de>, A: Default>(
    json: &'de str,
    parse: fn(&mut CompactTracks<'de>) -> Option<T>,
    mut f: impl FnMut(&mut A, T),
) -> Option<A> {
    CompactTracks(json)
        .fold(parse, &mut f)
        .or_else(|| fold_tracks(json, f))
}

/// Decode a complete inventory into an accumulator without materializing a Vec.
fn fold_tracks<'de, T, A, F>(json: &'de str, f: F) -> Option<A>
where
    T: Deserialize<'de>,
    A: Default,
    F: FnMut(&mut A, T),
{
    struct Fold<T, A, F>(F, std::marker::PhantomData<(T, A)>);
    impl<'de, T, A, F> serde::de::Visitor<'de> for Fold<T, A, F>
    where
        T: Deserialize<'de>,
        A: Default,
        F: FnMut(&mut A, T),
    {
        type Value = A;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an array of tracks")
        }

        fn visit_seq<S: serde::de::SeqAccess<'de>>(mut self, mut seq: S) -> Result<A, S::Error> {
            let mut acc = A::default();
            while let Some(track) = seq.next_element()? {
                (self.0)(&mut acc, track);
            }
            Ok(acc)
        }
    }
    let mut de = serde_json::Deserializer::from_str(json);
    let folded = serde::Deserializer::deserialize_seq(&mut de, Fold(f, std::marker::PhantomData));
    folded.and_then(|acc| de.end().map(|()| acc)).ok()
}

#[derive(Default)]
struct AudioChoice {
    rank: u8,
    mask: u16,
    best_channels: u8,
    optical_channels: u8,
    lossless_channels: u8,
    per_codec: [(bool, u8); 10],
}

#[derive(Default)]
struct AudioEvidence {
    choice: AudioChoice,
    non_commentary_count: u32,
    undetermined: bool,
    target: bool,
    original: bool,
    preferred: bool,
    understood: bool,
}

impl AudioEvidence {
    fn record(&mut self, lang: Option<&str>, langs: &TrackLanguages, target: &str) {
        self.non_commentary_count += 1;
        self.target |= lang == Some(target);
        self.original |= lang.is_some() && lang == langs.original.as_deref();
        self.preferred |= lang.is_some() && lang == langs.audio.as_deref();
        self.understood |= self.preferred || lang == Some(&langs.subtitle);
        self.undetermined |= lang.is_none();
    }
}

#[derive(Default)]
struct SubEvidence {
    undetermined: bool,
    target: bool,
    signs: bool,
    styled: bool,
}

impl SubEvidence {
    fn record(&mut self, lang: Option<&str>, forced: bool, target: &str) {
        if forced {
            self.signs |= lang == Some(target);
        } else {
            self.target |= lang == Some(target);
            self.undetermined |= lang.is_none();
        }
    }
}

/// Viewer-perspective language evidence from stored facts or a fresh probe.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VerifiedLanguage {
    /// Both inventories are conclusive. Required for a confirmed match.
    pub complete: bool,
    /// Whether missing audio languages can be ruled out.
    pub audio_complete: bool,
    /// Whether the absence of a dialogue subtitle can be established.
    pub subtitles_complete: bool,
    /// Whether the subtitle list was read in full, whatever its tags say.
    pub subtitles_read: bool,
    /// Non-commentary audio matching the viewer's explicitly requested audio language.
    pub has_preferred_audio: bool,
    /// Non-commentary audio matching a language the viewer understands (`audio` or `subtitle`).
    pub has_understood_audio: bool,
    /// Non-commentary audio matching the title's original language.
    pub has_original_audio: bool,
    /// Non-forced subtitle matching the viewer's `subtitle` language.
    pub has_target_sub: bool,
}

impl VerifiedLanguage {
    fn from_evidence(
        audio: &AudioEvidence,
        subs: &SubEvidence,
        audio_read: bool,
        subtitles_read: bool,
    ) -> Self {
        let audio_complete = audio_read && audio.non_commentary_count > 0 && !audio.undetermined;
        let subtitles_complete = subtitles_read && (!subs.undetermined || subs.target);
        Self {
            complete: audio_complete && subtitles_complete,
            audio_complete,
            subtitles_complete,
            subtitles_read,
            has_preferred_audio: audio.preferred,
            has_understood_audio: audio.understood,
            has_original_audio: audio.original,
            has_target_sub: subs.target,
        }
    }

    /// Apply the same tag, commentary and forced-track rules to a newly
    /// resolved file. The second result is the mode's target audio (dub).
    pub(crate) fn from_probe(
        audio_tracks: &[AudioTrack],
        sub_tracks: &[SubTrack],
        tracks_complete: bool,
        langs: &TrackLanguages,
        kind: MediaKind,
    ) -> (Self, bool) {
        let target = langs.target_audio(kind);
        let mut audio = AudioEvidence::default();
        for track in audio_tracks.iter().filter(|t| !t.is_commentary) {
            audio.record(lang_code(track.lang.as_deref()).as_deref(), langs, target);
        }
        let mut subs = SubEvidence::default();
        for track in sub_tracks {
            subs.record(
                lang_code(track.lang.as_deref()).as_deref(),
                track.is_forced,
                &langs.subtitle,
            );
        }
        (
            Self::from_evidence(&audio, &subs, tracks_complete, tracks_complete),
            audio.target,
        )
    }

    /// Whether nothing this viewer depends on is still unread. An untagged
    /// subtitle is no open question once dialogue is optional, but a partial
    /// inventory or untagged audio still is.
    pub(crate) fn complete_for(self, dialogue_optional: bool) -> bool {
        self.complete || (dialogue_optional && self.audio_complete && self.subtitles_read)
    }

    /// Use the same track requirements for a release check, a season plan
    /// and an automatic movie choice. Dub needs its target audio. Sub and
    /// Dual allow the original soundtrack with the requested subtitles.
    pub(crate) fn satisfies(
        self,
        langs: &TrackLanguages,
        mode: velvet_ranker::AudioMode,
        truth: &ContainerTruth,
        required: (bool, bool),
    ) -> bool {
        self.meets(langs, mode, truth.has_target_audio, required, true)
    }

    /// Veto only if even a favorable interpretation of the unknown tracks
    /// fails. Never use these possibilities as positive evidence for a match.
    pub(crate) fn conflicts(
        self,
        langs: &TrackLanguages,
        mode: velvet_ranker::AudioMode,
        target_audio: bool,
        required: (bool, bool),
        enforce_mode: bool,
    ) -> bool {
        let possible = Self {
            has_preferred_audio: self.has_preferred_audio || !self.audio_complete,
            has_understood_audio: self.has_understood_audio || !self.audio_complete,
            has_original_audio: self.has_original_audio || !self.audio_complete,
            has_target_sub: self.has_target_sub || !self.subtitles_complete,
            ..self
        };
        !possible.meets(
            langs,
            mode,
            target_audio || !self.audio_complete,
            required,
            enforce_mode,
        )
    }

    fn meets(
        self,
        langs: &TrackLanguages,
        mode: velvet_ranker::AudioMode,
        target_audio: bool,
        (audio, subtitles): (bool, bool),
        enforce_mode: bool,
    ) -> bool {
        use velvet_ranker::AudioMode;
        if (audio && mode == AudioMode::Original && !self.has_preferred_audio)
            || (audio && mode == AudioMode::Dub && !target_audio)
            || (subtitles && !self.has_target_sub)
        {
            return false;
        }
        if !enforce_mode {
            return true;
        }
        let original = langs.original.is_none() || self.has_original_audio;
        match mode {
            AudioMode::Dub => target_audio,
            AudioMode::Sub => original && self.has_target_sub,
            AudioMode::DualPreferred => {
                target_audio || (self.has_original_audio && self.has_target_sub)
            }
            AudioMode::Original if langs.audio.is_some() => self.has_preferred_audio,
            AudioMode::Original if langs.original.is_some() => {
                original
                    && (langs.original.as_deref() == Some(langs.subtitle.as_str())
                        || self.has_target_sub)
            }
            AudioMode::Original => self.has_understood_audio || self.has_target_sub,
        }
    }
}

/// Reduce stored facts to what the kernel needs for this viewer. Only tracks
/// the viewer would hear or read count: the requested or original language (or
/// undetermined), never commentary. `size_trusted` is false when the row could
/// describe another episode of a pack.
pub fn truth_from_facts(
    row: &ReleaseFactsRow,
    langs: &TrackLanguages,
    kind: MediaKind,
    size_trusted: bool,
) -> ContainerTruth {
    truth_and_language_from_facts(row, langs, kind, size_trusted).0
}

/// Same as [`truth_from_facts`], plus viewer-perspective language completeness for Brain
/// language-fit and wrong-language eligibility decisions.
pub fn truth_and_language_from_facts(
    row: &ReleaseFactsRow,
    langs: &TrackLanguages,
    kind: MediaKind,
    size_trusted: bool,
) -> (ContainerTruth, VerifiedLanguage) {
    let original = langs.original.as_deref();
    let chosen = langs.audio.as_deref();
    // The dub language may differ from the language the TV actually plays.
    let target_audio = langs.target_audio(kind);
    let primary = chosen.or(original);
    let english_fallback = chosen.is_some_and(|lang| lang != "en");

    let mut truth = ContainerTruth {
        container: match row.container.as_str() {
            "mkv" => TruthContainer::Mkv,
            "mp4" => TruthContainer::Mp4,
            "ts" => TruthContainer::Ts,
            "avi" => TruthContainer::Avi,
            _ => TruthContainer::Unknown,
        },
        vcodec: row
            .vcodec
            .as_deref()
            .and_then(VideoCodec::parse)
            .map(|c| match c {
                VideoCodec::Avc => TruthCodec::Avc,
                VideoCodec::Hevc => TruthCodec::Hevc,
                VideoCodec::Av1 => TruthCodec::Av1,
                VideoCodec::Vp9 => TruthCodec::Vp9,
                VideoCodec::Mpeg2 => TruthCodec::Mpeg2,
                VideoCodec::Vc1 => TruthCodec::Vc1,
            }),
        height: resolution_tier(row.width, row.height),
        bit_depth: row
            .bit_depth
            .and_then(|b| u8::try_from(b).ok())
            .unwrap_or(0),
        hdr: row
            .hdr
            .as_deref()
            .and_then(HdrFormat::parse)
            .map(|h| match h {
                HdrFormat::Sdr => TruthHdr::Sdr,
                HdrFormat::Hlg => TruthHdr::Hlg,
                HdrFormat::Hdr10 => TruthHdr::Hdr10,
                HdrFormat::Hdr10Plus => TruthHdr::Hdr10Plus,
                HdrFormat::Dv => TruthHdr::Dv,
                HdrFormat::DvHdr10 => TruthHdr::DvHdr10,
            }),
        dv_profile: row.dv_profile.and_then(|p| u8::try_from(p).ok()),
        dv_bl_compat: row.dv_bl_compat.and_then(|p| u8::try_from(p).ok()),
        dv_has_el: row.dv_has_el,
        cues: match CuesState::from_db(row.has_cues) {
            CuesState::Present => TruthCues::Present,
            CuesState::Absent => TruthCues::Absent,
            CuesState::Unknown => TruthCues::Unknown,
        },
        has_ordered_chapters: row.has_ordered_chapters,
        stereo_3d: row.evidence & EVIDENCE_STEREO_3D != 0,
        tracks_complete: row.evidence & EVIDENCE_TRACKS_COMPLETE != 0,
        ..ContainerTruth::default()
    };
    if size_trusted {
        truth.verified_size_bytes = row
            .size_bytes
            .and_then(|s| u64::try_from(s).ok())
            .unwrap_or(0);
        truth.verified_duration_secs = row
            .duration_ms
            .and_then(|ms| u32::try_from(ms / 1000).ok())
            .unwrap_or(0);
        if truth.verified_duration_secs == 0 {
            truth.verified_size_bytes = 0;
        }
    }

    // The TV picks the language before the codec, so discard the accumulated
    // codec evidence whenever a higher-priority track group appears.
    let audio_decoded = fold_stored_tracks(
        &row.audio_tracks_json,
        CompactTracks::audio,
        |audio: &mut AudioEvidence, track| {
            if track.is_commentary {
                return;
            }
            let lang = lang_code(track.lang.as_ref().map(|s| s.0.as_ref()));
            let lang = lang.as_deref();
            audio.record(lang, langs, target_audio);
            let rank = match lang {
                Some(_) if lang == primary => 4,
                Some("en") if english_fallback => 3,
                None if track.is_default => 2,
                _ => u8::from(track.is_default),
            };
            let choice = &mut audio.choice;
            if rank < choice.rank {
                return;
            }
            if rank > choice.rank {
                *choice = AudioChoice {
                    rank,
                    ..AudioChoice::default()
                };
            }
            let codec = AudioCodec::parse(&track.codec.0);
            let bit = match codec {
                AudioCodec::Aac => AUDIO_AAC,
                AudioCodec::Ac3 => AUDIO_AC3,
                AudioCodec::Eac3 => AUDIO_EAC3,
                AudioCodec::Dts => AUDIO_DTS,
                AudioCodec::DtsHd => AUDIO_DTS_HD,
                AudioCodec::TrueHd => AUDIO_TRUEHD,
                AudioCodec::Pcm => AUDIO_PCM,
                AudioCodec::Flac => AUDIO_FLAC,
                AudioCodec::Opus => AUDIO_OPUS,
                AudioCodec::Mp3 | AudioCodec::Vorbis | AudioCodec::Other => AUDIO_OTHER,
            };
            choice.mask |= bit;
            let channels = track.channels.unwrap_or(0);
            choice.best_channels = choice.best_channels.max(channels);
            // Within one codec the TV takes the default track, then the most channels.
            let slot = &mut choice.per_codec[bit.trailing_zeros() as usize];
            *slot = (*slot).max((track.is_default, channels));
            if matches!(codec, AudioCodec::Ac3 | AudioCodec::Dts)
                || (codec == AudioCodec::Pcm && (1..=2).contains(&channels))
            {
                choice.optical_channels = choice.optical_channels.max(channels);
            }
            if matches!(
                codec,
                AudioCodec::Pcm | AudioCodec::Flac | AudioCodec::TrueHd | AudioCodec::DtsHd
            ) {
                choice.lossless_channels = choice.lossless_channels.max(channels);
            }
        },
    );
    let (audio, audio_ok) = match audio_decoded {
        Some(a) => (a, true),
        None => (AudioEvidence::default(), false),
    };
    truth.audio_codec_mask = audio.choice.mask;
    truth.best_channels = audio.choice.best_channels;
    truth.optical_channels = audio.choice.optical_channels;
    truth.lossless_channels = audio.choice.lossless_channels;
    for (index, (is_default, channels)) in audio.choice.per_codec.into_iter().enumerate() {
        truth.channels_by_codec[index] = channels;
        let bit = 1u16 << index;
        if truth.audio_codec_mask & bit != 0 && is_default {
            truth.default_codecs |= bit;
        }
        if truth.audio_codec_mask & bit != 0 && (1..=2).contains(&channels) {
            truth.stereo_codecs |= bit;
            if bit & (AUDIO_AAC | AUDIO_AC3 | AUDIO_PCM | AUDIO_FLAC | AUDIO_OPUS) != 0 {
                truth.has_stereo_audio = true;
            }
        }
    }
    truth.has_target_audio = audio.target;
    truth.has_dual_audio = audio.original && original != Some(target_audio) && audio.target;
    let subs_decoded = fold_stored_tracks(
        &row.sub_tracks_json,
        CompactTracks::sub,
        |subs: &mut SubEvidence, track| {
            let lang = lang_code(track.lang.as_ref().map(|s| s.0.as_ref()));
            subs.record(lang.as_deref(), track.is_forced, &langs.subtitle);
            if !track.is_forced && lang.as_deref() == Some(&langs.subtitle) {
                subs.styled |= SubCodec::parse(&track.codec.0) == SubCodec::Ass;
            }
        },
    );
    let (subs, subs_ok) = match subs_decoded {
        Some(s) => (s, true),
        None => (SubEvidence::default(), false),
    };
    truth.has_target_sub = subs.target;
    truth.has_signs_songs = subs.signs;
    truth.has_styled_sub = subs.styled;
    // Undetermined tracks or malformed stored JSON prevent the inventory from
    // proving that those languages are absent.
    if !audio_ok
        || !subs_ok
        || (subs.undetermined && !truth.has_target_sub)
        || (audio.undetermined && !truth.has_target_audio)
    {
        truth.tracks_complete = false;
    }
    let complete = row.evidence & EVIDENCE_TRACKS_COMPLETE != 0;
    let verified_lang =
        VerifiedLanguage::from_evidence(&audio, &subs, complete && audio_ok, complete && subs_ok);
    (truth, verified_lang)
}

// ---------------------------------------------------------------------------
// The brain-side service
// ---------------------------------------------------------------------------

/// The screen and viewer that actually started a play. A terminal outcome
/// describes this attempt even after another play takes over the playhead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttemptOrigin {
    pub viewer: String,
    pub device: Option<String>,
    pub lan_peer: Option<IpAddr>,
}

/// A play the TV may later report an outcome for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackAttempt {
    pub info_hash: String,
    pub file_key: i64,
    pub device_model: String,
    pub owner: Option<String>,
    pub reported: bool,
    origin: Option<Arc<AttemptOrigin>>,
    pub(crate) adapter: Option<crate::adapters::byte_truth::Key>,
}

/// Result of claiming an attempt for `POST /api/v1/playback/outcome`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimAttempt {
    Claimed(PlaybackAttempt),
    Missing,
    Forbidden,
}

/// Bounded insertion-ordered map (oldest evicted first).
struct Bounded<K, V> {
    map: HashMap<K, V>,
    order: VecDeque<K>,
    capacity: usize,
}

impl<K: std::hash::Hash + Eq + Clone, V> Bounded<K, V> {
    fn new(capacity: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            capacity,
        }
    }

    fn insert(&mut self, key: K, value: V) {
        if self.map.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
        }
        while self.map.len() > self.capacity {
            match self.order.pop_front() {
                Some(old) => {
                    self.map.remove(&old);
                }
                None => break,
            }
        }
    }

    fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.map.get_mut(key)
    }

    fn get(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }
}

/// TMDb-numbering marks, least recently noted evicted first: noting a mark
/// again makes it the newest (stale queue entries are skipped lazily and
/// compacted), so a torrent still on screen is never the next to go. A
/// cleared mark is removed, never refreshed.
#[derive(Default)]
struct Marks {
    map: HashMap<String, (bool, u64)>,
    order: VecDeque<(String, u64)>,
    stamp: u64,
}

impl Marks {
    fn note(&mut self, key: String, marked: bool, capacity: usize) {
        self.stamp += 1;
        self.map.insert(key.clone(), (marked, self.stamp));
        self.order.push_back((key, self.stamp));
        while self.map.len() > capacity {
            let Some((old, stamp)) = self.order.pop_front() else {
                break;
            };
            if self.map.get(&old).is_some_and(|(_, s)| *s == stamp) {
                self.map.remove(&old);
            }
        }
        if self.order.len() > capacity.saturating_mul(2) {
            let map = &self.map;
            self.order
                .retain(|(k, s)| map.get(k).is_some_and(|(_, current)| current == s));
        }
    }

    /// Drops a mark without refreshing anything: its queue entry lapses.
    fn forget(&mut self, key: &str) {
        self.map.remove(key);
    }

    fn get(&self, key: &str) -> Option<bool> {
        self.map.get(key).map(|(marked, _)| *marked)
    }
}

/// The coordinates a native (`al:` / `work:`) torrent's files follow in the
/// linked TMDb show's numbering, and whether a play should try them first
/// (found by an IMDb/TMDb-numbered scraper) or only after the cour-local
/// `S01E<unit>` (an anime-native SeaDex/Nyaa find).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeNumbering {
    pub season: u16,
    pub episode: u16,
    pub show_first: bool,
}

const ATTEMPT_CAPACITY: usize = 1_024;
const FILENAME_CAPACITY: usize = 512;
/// Marks kept (oldest evicted first): a few resolves' worth of candidates.
const TMDB_NUMBERED_CAPACITY: usize = 8_192;

pub struct PreflightService {
    prober: Prober,
    pub budget: budget::DebridBudgetPool,
    pub memo: oracle::ResolveMemo,
    pub(crate) debrid_routes: crate::debrid_play::DebridRoutes,
    /// Hashes already in the user's debrid clouds (never cache truth).
    pub accounts: Arc<accounts::AccountSnapshots>,
    attempts: Mutex<Bounded<String, PlaybackAttempt>>,
    by_filename: Mutex<Bounded<String, (String, i64)>>,
    probing: Mutex<PendingProbes>,
    last_prune: Mutex<Option<std::time::Instant>>,
    /// Torrents a resolve found through the TMDb-numbered retry, by media,
    /// TMDb episode and hash: their files are numbered like TMDb, so a play
    /// of them selects the file at TMDb's coordinates (no IMDb remap).
    tmdb_numbered: Mutex<Marks>,
    /// Native cour plays: `(media_id, unit, hash)` → the show numbering its
    /// files follow (see [`NativeNumbering`]).
    native_numbering: Mutex<Bounded<String, NativeNumbering>>,
}

#[derive(Default)]
struct PendingProbes {
    keys: HashSet<(String, i64)>,
    signals: HashMap<String, watch::Sender<ProbeSignal>>,
    by_key: HashMap<(String, i64), (watch::Sender<ProbeSignal>, Arc<tokio::sync::Notify>)>,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum ProbeSignal {
    Pending,
    Started,
    Cancelled,
}

pub(crate) struct ProbeJob {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub info_hash: String,
    pub file_key: i64,
    pub attempt_id: Option<String>,
    pub resolve_cache: Arc<crate::prefetch::PrefetchCoordinator>,
    /// In-process observer used by the replay to wait for the exact commit.
    pub stored: Option<Arc<Notify>>,
}

struct PendingProbe {
    service: Arc<PreflightService>,
    key: (String, i64),
    attempt_id: Option<String>,
}

impl Drop for PendingProbe {
    fn drop(&mut self) {
        let notify = {
            let mut probing = self
                .service
                .probing
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            probing.keys.remove(&self.key);
            if let Some(attempt) = &self.attempt_id {
                probing.signals.remove(attempt);
            }
            probing.by_key.remove(&self.key).map(|(_, notify)| notify)
        };
        if let Some(notify) = notify {
            notify.notify_waiters();
        }
    }
}

fn probe_settled(row: &ReleaseFactsRow) -> bool {
    let hash_due = row
        .size_bytes
        .is_some_and(|size| size >= OS_HASH_MIN_SIZE as i64);
    let cues_done = row.container != "mkv" || row.has_cues != CuesState::Unknown.as_db();
    let complete = row.evidence & EVIDENCE_TRACKS_COMPLETE != 0
        && cues_done
        && (row.os_file_hash.is_some() || !hash_due);
    complete || Utc::now() - row.probed_at < chrono::Duration::hours(1)
}

impl PreflightService {
    pub fn new() -> Result<Self> {
        Ok(Self::with_prober(Prober::new()?))
    }

    pub fn with_prober(prober: Prober) -> Self {
        Self {
            prober,
            budget: budget::DebridBudgetPool::default(),
            memo: oracle::ResolveMemo::default(),
            debrid_routes: crate::debrid_play::DebridRoutes::default(),
            accounts: Arc::default(),
            attempts: Mutex::new(Bounded::new(ATTEMPT_CAPACITY)),
            by_filename: Mutex::new(Bounded::new(FILENAME_CAPACITY)),
            probing: Mutex::default(),
            last_prune: Mutex::new(None),
            tmdb_numbered: Mutex::new(Marks::default()),
            native_numbering: Mutex::new(Bounded::new(TMDB_NUMBERED_CAPACITY)),
        }
    }

    fn native_numbering_key(media_id: &str, unit: u16, info_hash: &str) -> String {
        let hash = velvet_plugins::canonical_info_hash(info_hash)
            .unwrap_or_else(|| normalize_hash(info_hash));
        format!("{media_id}|{unit}|{hash}")
    }

    /// An old show-first hint would otherwise outrank a newly discovered
    /// cour-local file from the same pack after an episode correction.
    pub(crate) fn forget_native_numbering(
        &self,
        changes: Option<&velvet_db::radar::InventoryChanges>,
    ) {
        let mut cache = self
            .native_numbering
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Bounded { map, order, .. } = &mut *cache;
        map.retain(|key, _| {
            key.split_once('|')
                .is_some_and(|(media, _)| changes.is_some_and(|c| !c.contains(media, None)))
        });
        order.retain(|key| map.contains_key(key));
    }

    /// A resolve of native `media_id` unit `unit` found `info_hash`, whose files
    /// follow `numbering` in the linked TMDb show. If the same hash was already
    /// seen from an IMDb/TMDb-numbered scraper (`show_first = true`), a later
    /// anime-native hit for the same hash never downgrades it back to cour-local.
    pub fn note_native_numbering(
        &self,
        media_id: &str,
        unit: u16,
        info_hash: &str,
        numbering: NativeNumbering,
    ) {
        let key = Self::native_numbering_key(media_id, unit, info_hash);
        let mut guard = self
            .native_numbering
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(&prev) = guard.get(&key)
            && prev.show_first
            && !numbering.show_first
        {
            return;
        }
        guard.insert(key, numbering);
    }

    /// How a play of native `media_id` unit `unit` should select `info_hash`'s
    /// file, when a resolve recorded it.
    pub fn native_numbering(
        &self,
        media_id: &str,
        unit: u16,
        info_hash: &str,
    ) -> Option<NativeNumbering> {
        let key = Self::native_numbering_key(media_id, unit, info_hash);
        self.native_numbering
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .copied()
    }

    /// Keyed by the canonical hash: hex and base32 spellings of one torrent
    /// share a mark.
    fn tmdb_numbered_key(media_id: &str, season: u16, episode: u16, info_hash: &str) -> String {
        let hash = velvet_plugins::canonical_info_hash(info_hash)
            .unwrap_or_else(|| normalize_hash(info_hash));
        format!("{media_id}|{season}|{episode}|{hash}")
    }

    /// `info_hash` was found for `media_id` at TMDb's own `season`/`episode`
    /// (the remap retry).
    pub fn note_tmdb_numbered(&self, media_id: &str, season: u16, episode: u16, info_hash: &str) {
        let key = Self::tmdb_numbered_key(media_id, season, episode, info_hash);
        self.tmdb_numbered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .note(key, true, TMDB_NUMBERED_CAPACITY);
    }

    /// A later scrape found `info_hash` through an IMDb-numbered route too:
    /// an earlier mark no longer holds. It is removed (never refreshed, so a
    /// cleared entry never displaces a live mark).
    pub fn forget_tmdb_numbered(&self, media_id: &str, season: u16, episode: u16, info_hash: &str) {
        let key = Self::tmdb_numbered_key(media_id, season, episode, info_hash);
        self.tmdb_numbered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .forget(&key);
    }

    /// Whether a play of `info_hash` for these TMDb coordinates selects its
    /// file at TMDb's numbering (see [`Self::note_tmdb_numbered`]).
    pub fn is_tmdb_numbered(
        &self,
        media_id: &str,
        season: u16,
        episode: u16,
        info_hash: &str,
    ) -> bool {
        let key = Self::tmdb_numbered_key(media_id, season, episode, info_hash);
        self.tmdb_numbered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            == Some(true)
    }

    /// True at most once an hour: time to drop expired cache-state rows.
    pub fn take_prune_slot(&self) -> bool {
        let mut last = self.last_prune.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|at| at.elapsed() < Duration::from_secs(3600)) {
            return false;
        }
        *last = Some(std::time::Instant::now());
        true
    }

    pub fn prober(&self) -> &Prober {
        &self.prober
    }

    /// Register a play and return its attempt id for outcome reports.
    pub fn register_attempt(&self, info_hash: &str, file_key: i64, device_model: &str) -> String {
        self.register_attempt_for(info_hash, file_key, device_model, None)
    }

    /// Register a play scoped to an optional enrolled principal owner (`tv:<id>` / `remote:<hash>`).
    pub fn register_attempt_for(
        &self,
        info_hash: &str,
        file_key: i64,
        device_model: &str,
        owner: Option<&str>,
    ) -> String {
        self.register_attempt_with_id(
            uuid::Uuid::new_v4(),
            info_hash,
            file_key,
            device_model,
            owner,
        )
    }

    /// A bound play reserves its UUID before binding. Nothing is visible
    /// to reporting or probes until that binding has succeeded.
    pub(crate) fn register_attempt_with_id(
        &self,
        id: uuid::Uuid,
        info_hash: &str,
        file_key: i64,
        device_model: &str,
        owner: Option<&str>,
    ) -> String {
        let id = id.simple().to_string();
        let attempt = PlaybackAttempt {
            info_hash: normalize_hash(info_hash),
            file_key,
            device_model: device_model.to_string(),
            owner: owner.map(str::to_owned),
            reported: false,
            origin: None,
            adapter: None,
        };
        self.attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), attempt);
        id
    }

    pub(crate) fn bind_attempt_origin(&self, id: &str, origin: AttemptOrigin) {
        if let Some(attempt) = self
            .attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&id.to_owned())
        {
            attempt.origin.get_or_insert_with(|| Arc::new(origin));
        }
    }

    /// Peek before the one-shot claim so a cancelled profile lookup cannot
    /// consume a report. The claim still enforces the enrolled principal.
    pub(crate) fn attempt_origin(&self, id: &str) -> Option<Arc<AttemptOrigin>> {
        self.attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id.to_owned())?
            .origin
            .clone()
    }

    pub(crate) fn note_adapter_attempt(
        &self,
        playback_id: &str,
        source: &crate::adapters::AdapterSource,
    ) {
        if let Some(attempt) = self
            .attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&playback_id.to_string())
        {
            attempt.adapter = Some(source.into());
        }
    }

    /// Claim the single terminal report an attempt may make. `None` when the id
    /// is unknown or was already reported (retries never double-count).
    pub fn claim_attempt(&self, playback_id: &str) -> Option<PlaybackAttempt> {
        match self.claim_attempt_for(playback_id, None) {
            ClaimAttempt::Claimed(attempt) => Some(attempt),
            ClaimAttempt::Missing | ClaimAttempt::Forbidden => None,
        }
    }

    /// Claim an attempt while enforcing principal ownership: when either the attempt or caller is
    /// enrolled, they must match before the attempt is marked reported.
    pub fn claim_attempt_for(&self, playback_id: &str, caller_owner: Option<&str>) -> ClaimAttempt {
        let mut attempts = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
        let Some(attempt) = attempts.get_mut(&playback_id.to_string()) else {
            return ClaimAttempt::Missing;
        };
        if (caller_owner.is_some() || attempt.owner.is_some())
            && attempt.owner.as_deref() != caller_owner
        {
            return ClaimAttempt::Forbidden;
        }
        if attempt.reported {
            return ClaimAttempt::Missing;
        }
        attempt.reported = true;
        ClaimAttempt::Claimed(attempt.clone())
    }

    /// Undo a claim whose report could not be stored, so a retry can record it.
    pub fn release_attempt(&self, playback_id: &str) {
        if let Some(attempt) = self
            .attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&playback_id.to_string())
        {
            attempt.reported = false;
        }
    }

    /// Remember which release a served filename belongs to, so a subtitle search
    /// that only knows the filename can still use the release's byte truth.
    pub fn remember_filename(&self, filename: &str, info_hash: &str, file_key: i64) {
        if let Some(name) = normalized_basename(filename) {
            self.by_filename
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(name, (normalize_hash(info_hash), file_key));
        }
    }

    pub fn release_for_filename(&self, filename: &str) -> Option<(String, i64)> {
        let name = normalized_basename(filename)?;
        self.by_filename
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&name)
            .cloned()
    }

    pub(crate) fn playback_probe_signal(&self, playback_id: &str, cancelled: bool) {
        let probes = self.probing.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sender) = probes.signals.get(playback_id) {
            sender.send_if_modified(|signal| match (*signal, cancelled) {
                (ProbeSignal::Cancelled, _) | (ProbeSignal::Started, false) => false,
                (_, true) => {
                    *signal = ProbeSignal::Cancelled;
                    true
                }
                (_, false) => {
                    *signal = ProbeSignal::Started;
                    true
                }
            });
        }
    }

    /// If a background probe for any of `keys` is already in flight, signal it to
    /// start immediately (the viewer is actively playing and asking for subtitles)
    /// and wait up to `max_wait` for it to finish persisting `release_facts`.
    pub(crate) async fn wait_for_probe(&self, keys: &[(String, i64)], max_wait: Duration) -> bool {
        let notify = {
            let probing = self.probing.lock().unwrap_or_else(|e| e.into_inner());
            keys.iter().find_map(|key| {
                let (sender, notify) = probing.by_key.get(key)?;
                sender.send_if_modified(|signal| {
                    if *signal == ProbeSignal::Pending {
                        *signal = ProbeSignal::Started;
                        true
                    } else {
                        false
                    }
                });
                Some(notify.clone())
            })
        };
        let Some(notify) = notify else {
            return false;
        };
        let _ = tokio::time::timeout(max_wait, notify.notified()).await;
        true
    }

    /// Check deduplication and settled facts before allocating a deferred task.
    /// Network reads stay off the playback request and use background permits.
    pub(crate) async fn spawn_probe(self: &Arc<Self>, db: velvet_db::VelvetDb, job: ProbeJob) {
        let key = (normalize_hash(&job.info_hash), job.file_key);
        let (sender, mut signal) = watch::channel(ProbeSignal::Pending);
        let guard = {
            let mut probes = self.probing.lock().unwrap_or_else(|e| e.into_inner());
            if probes.keys.len() >= MAX_DEFERRED_PROBES || !probes.keys.insert(key.clone()) {
                return;
            }
            if let Some(attempt) = &job.attempt_id {
                probes.signals.insert(attempt.clone(), sender.clone());
            }
            probes.by_key.insert(
                key.clone(),
                (sender.clone(), Arc::new(tokio::sync::Notify::new())),
            );
            PendingProbe {
                service: self.clone(),
                key,
                attempt_id: job.attempt_id.clone(),
            }
        };
        tokio::spawn(async move {
            // Keep a sender for clients that do not supply an attempt id.
            let _sender = sender;
            let Ok(mut existing) = db.release_facts(std::slice::from_ref(&guard.key)).await else {
                return;
            };
            let existing = existing.remove(&guard.key);
            if existing.as_ref().is_some_and(probe_settled) {
                return;
            }
            if job.stored.is_none() {
                let _ = tokio::time::timeout(
                    PROBE_FALLBACK,
                    signal.wait_for(|v| *v != ProbeSignal::Pending),
                )
                .await;
            }
            if *signal.borrow() == ProbeSignal::Cancelled {
                return;
            }
            let prober = &guard.service.prober;
            let report = tokio::select! {
                biased;
                _ = signal.wait_for(|v| *v == ProbeSignal::Cancelled) => return,
                result = prober.probe_inner(&job.url, &job.headers, prober.budget, false, true, true, WatchProbeOpts::default()) => result,
            };
            let (report, _, _, _) = match report {
                Ok(result) => result,
                Err(error) => {
                    tracing::debug!(%error, "preflight probe skipped");
                    return;
                }
            };
            let fresh = facts_row(&guard.key.0, guard.key.1, &report);
            let row = match existing {
                Some(old) => merge_facts(old, fresh),
                None => fresh,
            };
            if *signal.borrow() == ProbeSignal::Cancelled {
                return;
            }
            let write = job.resolve_cache.begin_info_hash_write(&guard.key.0);
            let stored = db.upsert_release_facts(&row).await;
            drop(write);
            match stored {
                Ok(()) => {
                    tracing::debug!(
                        container = row.container,
                        windows = report.windows,
                        elapsed_ms = report.elapsed.as_millis() as u64,
                        "preflight stored release facts"
                    );
                    if let Some(signal) = job.stored {
                        signal.notify_one();
                    }
                }
                Err(error) => tracing::warn!(%error, "failed to store release facts"),
            }
        });
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod truth_decode_tests {
    use super::*;

    #[test]
    fn track_fold_validates_the_whole_array_and_decodes_escaped_strings() {
        let json = r#"[{"track_idx":1,"codec":"a\u0061c","lang":"en"}]"#;
        let read = |json: &str| {
            fold_tracks(json, |value: &mut String, track: TruthAudio<'_>| {
                assert!(matches!(track.codec.0, std::borrow::Cow::Owned(_)));
                let lang = track.lang.unwrap();
                assert!(matches!(lang.0, std::borrow::Cow::Borrowed(_)));
                value.push_str(&track.codec.0);
            })
            .unwrap_or_default()
        };
        assert_eq!(read(json), "aac");
        assert_eq!(read(&format!("{json} trailing")), "");
        assert_eq!(
            read(
                r#"[{"track_idx":1,"codec":"a\u0061c","lang":"en"},{"track_idx":2,"codec":"aac","title":123}]"#
            ),
            ""
        );
    }

    #[test]
    fn compact_track_fold_agrees_with_serde_for_saved_and_imported_rows() {
        let compact = r#"[{"track_idx":4294967295,"codec":"aac","channels":255,"lang":"en","title":"日本語","is_default":true,"is_commentary":false}]"#;
        for json in [
            compact.to_owned(),
            format!(" {compact} "),
            compact.replace("日本語", r#"\u65e5"#),
            compact.replace("4294967295", "4294967296"),
            compact.replace("255", "256"),
            compact.replace("4294967295", "01"),
            format!("{},{{}}]", compact.trim_end_matches(']')),
            r#"[{"codec":"aac","track_idx":1,"lang":null}]"#.to_owned(),
        ] {
            let record = |out: &mut Vec<_>, track: TruthAudio<'_>| {
                out.push((
                    track._track_idx,
                    track.codec.0.into_owned(),
                    track.channels,
                    track.lang.map(|lang| lang.0.into_owned()),
                    track._title.map(|title| title.0.into_owned()),
                    track.is_default,
                    track.is_commentary,
                ));
            };
            assert_eq!(
                fold_stored_tracks(&json, CompactTracks::audio, record),
                fold_tracks(&json, record),
                "{json}"
            );
        }
    }

    #[test]
    fn borrowed_language_path_matches_the_shared_normalizer() {
        for first in b'a'..=b'z' {
            for second in b'a'..=b'z' {
                let code = format!("{}{}", char::from(first), char::from(second));
                for raw in [code.clone(), format!(" {code}_US ")] {
                    assert_eq!(
                        lang_code(Some(&raw)).as_deref(),
                        crate::subtitles::normalize_lang_code(&raw).as_deref()
                    );
                }
            }
        }
    }
}
