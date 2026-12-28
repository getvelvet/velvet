//! Cues-guided windowed byte-range extraction of embedded Matroska subtitle blocks.
//!
//! Instead of running a second full-file `ffmpeg` demux over a multi-gigabyte remote MKV,
//! this module uses the `CueClusterPosition` (`0xF1`) and `CueRelativePosition` (`0xF0`)
//! addresses already parsed in [`CueIndex`] to fetch only the tiny byte windows around the
//! subtitle blocks inside a requested time range (typically 60–90 s).
//!
//! Both HTTP (debrid/remote) and local file sources share the exact same EBML block
//! parser, decompression (`zlib` / header-stripping), and Watch Here WebVTT sanitizer.

use std::collections::HashMap;
use std::future::Future;
use std::io::Read;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use flate2::read::ZlibDecoder;
use futures::stream::{self, StreamExt};
use tokio::sync::Semaphore;

use super::cues::{CueEvent, CueIndex, CueTrack};
use super::{Children, Hdr, TrackEncoding, read_header, read_uint, uint};

const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_BLOCK_DURATION: u32 = 0x9B;

/// Cluster header is 4-byte ID (`0x1F43B675`) + 1..=8-byte VINT size.
const MIN_CLUSTER_HDR: u64 = 5;
const MAX_CLUSTER_HDR: u64 = 12;

/// Initial read size past the block's start offset (covers >99.9% of ASS/SRT blocks).
const BLOCK_PROBE_BYTES: usize = 4096;
/// Maximum raw block size we will parse from a single subtitle cue.
const MAX_BLOCK_BYTES: usize = 64 * 1024;
/// Maximum decompressed payload size for zlib-encoded subtitle blocks (zip-bomb guard).
const MAX_DECOMPRESSED_BYTES: usize = 64 * 1024;
/// Merge adjacent block windows separated by at most 64 KiB into one Range request.
const MERGE_GAP_BYTES: u64 = 64 * 1024;
/// Cap any single merged Range request at 1 MiB.
const MAX_MERGED_RANGE_BYTES: u64 = 1024 * 1024;
/// Default total bytes allowed per window extraction request.
pub(crate) const DEFAULT_WINDOW_BYTE_BUDGET: u64 = 8 * 1024 * 1024;
/// Cap on merged HTTP Range requests per window extraction.
const MAX_RANGES_PER_WINDOW: usize = 64;
/// Maximum concurrent range fetches per extraction.
pub(crate) const MAX_CONCURRENT_FETCHES: usize = 4;
/// Default duration fallback (ms) when neither `CueDuration` nor `BlockDuration` is present.
const DEFAULT_CUE_DURATION_MS: u64 = 4_000;
/// Maximum cue duration (ms) tolerated for a single subtitle event.
const MAX_CUE_DURATION_MS: u64 = 300_000;
/// Lookback (ms) for cues missing `CueDuration` so events starting right before `from_ms` aren't missed.
const UNDATED_LOOKBACK_MS: i64 = 15_000;

/// One decoded raw text subtitle event extracted from a Matroska block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExtractedSubEvent {
    pub start_ms: u64,
    pub end_ms: u64,
    pub payload: String,
}

/// Outcome of extracting one time window of an embedded subtitle track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowExtractResult {
    pub events: Vec<ExtractedSubEvent>,
    /// True if extraction hit the byte/range budget and returned partial events.
    pub budget_exceeded: bool,
    /// Total upstream bytes fetched during this extraction.
    pub bytes_fetched: u64,
}

/// Abstract byte-range source for embedded subtitle extraction (HTTP or local file).
pub(crate) trait RangeSource: Send + Sync {
    fn read_range<'a>(
        &'a self,
        offset: u64,
        len: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + 'a>>;
}

/// HTTP range source using a dedicated semaphore (separate from preflight `Prober` permits)
/// and response validator checks so subtitle extraction never starves playback or mixes
/// mutated upstream files. Never logs the upstream URL.
pub(crate) struct HttpRangeSource {
    client: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
    permits: Arc<Semaphore>,
    allow_private: bool,
    total_size: Option<u64>,
    validator: Arc<Mutex<Option<String>>>,
    timeout: Duration,
}

/// Parse an HTTP `Content-Range: bytes <start>-<end>/<total|*>` header.
/// Returns `(start, end, total)` when well-formed and `start <= end`.
pub(crate) fn parse_content_range(raw: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = raw.trim().strip_prefix("bytes ")?.trim();
    let (span, total_str) = rest.split_once('/')?;
    let (start_s, end_s) = span.trim().split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    let end: u64 = end_s.trim().parse().ok()?;
    if start > end {
        return None;
    }
    let total = match total_str.trim() {
        "*" => None,
        s => Some(s.parse::<u64>().ok()?),
    };
    if let Some(t) = total
        && end >= t
    {
        return None;
    }
    Some((start, end, total))
}

impl HttpRangeSource {
    pub(crate) fn new(
        client: reqwest::Client,
        url: String,
        headers: Vec<(String, String)>,
        permits: Arc<Semaphore>,
        allow_private: bool,
        total_size: Option<u64>,
        validator: Arc<Mutex<Option<String>>>,
    ) -> Self {
        Self {
            client,
            url,
            headers,
            permits,
            allow_private,
            total_size,
            validator,
            timeout: Duration::from_secs(12),
        }
    }

    async fn fetch_once(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        if !self.allow_private {
            velvet_artwork::validate_artwork_url(&self.url)
                .map_err(|_| anyhow!("subtitle source url is not reachable"))?;
        }
        let clamped_len = match self.total_size {
            Some(total) if offset >= total => return Ok(Vec::new()),
            Some(total) => (len as u64).min(total - offset),
            None => len as u64,
        };
        if clamped_len == 0 {
            return Ok(Vec::new());
        }
        let end = offset
            .checked_add(clamped_len)
            .and_then(|e| e.checked_sub(1))
            .ok_or_else(|| anyhow!("subtitle range overflow"))?;

        let _permit = tokio::time::timeout(self.timeout, self.permits.acquire())
            .await
            .map_err(|_| anyhow!("subtitle range permit timeout"))?
            .map_err(|_| anyhow!("subtitle range pool closed"))?;

        for attempt in 0..2 {
            let mut req = self
                .client
                .get(&self.url)
                .header(reqwest::header::RANGE, format!("bytes={offset}-{end}"))
                .timeout(self.timeout);
            for (k, v) in &self.headers {
                req = req.header(k, v);
            }
            let mut resp = req
                .send()
                .await
                .map_err(|_| anyhow!("subtitle range fetch failed"))?;
            let status = resp.status();
            if (status == reqwest::StatusCode::TOO_MANY_REQUESTS
                || status == reqwest::StatusCode::SERVICE_UNAVAILABLE)
                && attempt == 0
            {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            if status != reqwest::StatusCode::PARTIAL_CONTENT {
                bail!("subtitle upstream rejected range ({status})");
            }
            let content_range = resp
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range)
                .ok_or_else(|| anyhow!("subtitle upstream missing or invalid Content-Range"))?;
            let (cr_start, cr_end, cr_total) = content_range;
            if cr_start != offset {
                bail!("subtitle upstream returned mismatched range start");
            }
            let expected_len = cr_end
                .checked_sub(cr_start)
                .and_then(|d| d.checked_add(1))
                .ok_or_else(|| anyhow!("subtitle range span overflow"))?;
            if expected_len > clamped_len {
                bail!("subtitle upstream returned oversized Content-Range");
            }
            if let Some(known_total) = self.total_size
                && let Some(got_total) = cr_total
                && got_total != known_total
            {
                bail!("subtitle upstream size changed");
            }
            let tag = resp
                .headers()
                .get(reqwest::header::ETAG)
                .or_else(|| resp.headers().get(reqwest::header::LAST_MODIFIED))
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            if let Some(tag) = tag {
                let mut guard = self.validator.lock().unwrap_or_else(|e| e.into_inner());
                match guard.as_deref() {
                    Some(prev) if prev != tag => bail!("subtitle upstream validator changed"),
                    None => *guard = Some(tag),
                    _ => {}
                }
            }
            let hard_cap =
                (expected_len as usize).min((MAX_MERGED_RANGE_BYTES as usize).saturating_add(1024));
            let mut buf = Vec::with_capacity(hard_cap.min(64 * 1024));
            let read_res = tokio::time::timeout(self.timeout, async {
                while let Some(chunk) = resp
                    .chunk()
                    .await
                    .map_err(|_| anyhow!("subtitle range body read failed"))?
                {
                    if buf.len().saturating_add(chunk.len()) > hard_cap {
                        bail!("subtitle upstream exceeded range byte cap");
                    }
                    buf.extend_from_slice(&chunk);
                }
                Ok::<(), anyhow::Error>(())
            })
            .await
            .map_err(|_| anyhow!("subtitle range body read timed out"))?;
            read_res?;
            if buf.len() as u64 != expected_len {
                bail!("subtitle upstream returned truncated range body");
            }
            return Ok(buf);
        }
        bail!("subtitle upstream throttled")
    }
}

impl RangeSource for HttpRangeSource {
    fn read_range<'a>(
        &'a self,
        offset: u64,
        len: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + 'a>> {
        Box::pin(self.fetch_once(offset, len))
    }
}

/// Local file range source backed by [`crate::local::stream::LocalSource`].
pub(crate) struct LocalRangeSource {
    source: Arc<crate::local::stream::LocalSource>,
}

impl LocalRangeSource {
    pub(crate) fn new(source: Arc<crate::local::stream::LocalSource>) -> Self {
        Self { source }
    }
}

impl RangeSource for LocalRangeSource {
    fn read_range<'a>(
        &'a self,
        offset: u64,
        len: usize,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + 'a>> {
        Box::pin(self.source.read_range(offset, len))
    }
}

/// Merge nearby `[offset, offset + len)` byte windows within `MERGE_GAP_BYTES` up to
/// `MAX_MERGED_RANGE_BYTES`, stopping once `byte_budget` or `MAX_RANGES_PER_WINDOW` is reached.
/// Returns `(merged_ranges, budget_exceeded)`.
pub(crate) fn merge_byte_windows(
    mut raw: Vec<(u64, u64)>,
    byte_budget: u64,
) -> (Vec<(u64, u64)>, bool) {
    if raw.is_empty() {
        return (Vec::new(), false);
    }
    raw.sort_unstable_by_key(|&(start, len)| (start, std::cmp::Reverse(len)));
    let mut merged: Vec<(u64, u64)> = Vec::new();
    let mut total_bytes = 0u64;
    let mut budget_exceeded = false;

    for (start, len) in raw {
        if len == 0 {
            continue;
        }
        let end = start.saturating_add(len);
        if let Some(last) = merged.last_mut() {
            let last_end = last.0.saturating_add(last.1);
            if end <= last_end {
                continue;
            }
            if start <= last_end.saturating_add(MERGE_GAP_BYTES) {
                let candidate_len = end.saturating_sub(last.0);
                if candidate_len <= MAX_MERGED_RANGE_BYTES {
                    let delta = candidate_len.saturating_sub(last.1);
                    if total_bytes.saturating_add(delta) <= byte_budget {
                        last.1 = candidate_len;
                        total_bytes = total_bytes.saturating_add(delta);
                        continue;
                    } else {
                        budget_exceeded = true;
                        break;
                    }
                }
            }
        }
        let capped = len.min(MAX_MERGED_RANGE_BYTES);
        if merged.len() >= MAX_RANGES_PER_WINDOW || total_bytes.saturating_add(capped) > byte_budget
        {
            budget_exceeded = true;
            break;
        }
        merged.push((start, capped));
        total_bytes = total_bytes.saturating_add(capped);
    }

    (merged, budget_exceeded)
}

/// Extract all embedded subtitle events overlapping `[from_ms, to_ms)` for `track`.
///
/// `cluster_hdr_cache` maps `CueClusterPosition -> resolved_cluster_hdr_len` (`5..=12`)
/// across calls for the same file so repeated windows inside a Cluster skip probing.
pub(crate) async fn extract_window(
    source: &dyn RangeSource,
    index: &CueIndex,
    track: &CueTrack,
    from_ms: i64,
    to_ms: i64,
    cluster_hdr_cache: &Mutex<HashMap<u64, u64>>,
    byte_budget: u64,
) -> Result<WindowExtractResult> {
    if !track.addressable || track.encoding == TrackEncoding::Unsupported {
        return Ok(WindowExtractResult {
            events: Vec::new(),
            budget_exceeded: false,
            bytes_fetched: 0,
        });
    }
    let selected: Vec<&CueEvent> = track
        .events
        .iter()
        .filter(|e| {
            if e.cluster_pos.is_none() || e.rel_pos.is_none() {
                return false;
            }
            if e.start_ms >= to_ms {
                return false;
            }
            let est_end = match e.dur_ms {
                Some(d) => e.start_ms.saturating_add(d.max(0)),
                None => e.start_ms.saturating_add(UNDATED_LOOKBACK_MS),
            };
            est_end >= from_ms
        })
        .collect();
    if selected.is_empty() {
        return Ok(WindowExtractResult {
            events: Vec::new(),
            budget_exceeded: false,
            bytes_fetched: 0,
        });
    }

    let raw_windows: Vec<(u64, u64)> = {
        let cache = cluster_hdr_cache.lock().unwrap_or_else(|e| e.into_inner());
        selected
            .iter()
            .filter_map(|e| {
                let cluster_pos = e.cluster_pos?;
                let rel_pos = e.rel_pos?;
                let base = index.seg_data.checked_add(cluster_pos)?;
                if let Some(&hdr_len) = cache.get(&cluster_pos) {
                    let start = base.checked_add(hdr_len)?.checked_add(rel_pos)?;
                    Some((start, BLOCK_PROBE_BYTES as u64))
                } else {
                    let start = base.checked_add(MIN_CLUSTER_HDR)?.checked_add(rel_pos)?;
                    let span = (MAX_CLUSTER_HDR - MIN_CLUSTER_HDR) + BLOCK_PROBE_BYTES as u64;
                    Some((start, span))
                }
            })
            .collect()
    };

    let (merged, budget_exceeded) = merge_byte_windows(raw_windows, byte_budget);
    if merged.is_empty() {
        return Ok(WindowExtractResult {
            events: Vec::new(),
            budget_exceeded,
            bytes_fetched: 0,
        });
    }

    let fetched_res: Vec<Result<(u64, Vec<u8>)>> =
        stream::iter(merged.into_iter().map(|(off, len)| async move {
            let bytes = source.read_range(off, len as usize).await?;
            Ok((off, bytes))
        }))
        .buffer_unordered(MAX_CONCURRENT_FETCHES)
        .collect()
        .await;

    let mut fetched: Vec<(u64, Vec<u8>)> = Vec::with_capacity(fetched_res.len());
    let mut bytes_fetched = 0u64;
    for res in fetched_res {
        let (off, buf) = res?;
        bytes_fetched = bytes_fetched.saturating_add(buf.len() as u64);
        fetched.push((off, buf));
    }
    fetched.sort_unstable_by_key(|(off, _)| *off);

    let scale_ns = if index.timestamp_scale_ns == 0 {
        1_000_000
    } else {
        index.timestamp_scale_ns
    };

    let mut events = Vec::with_capacity(selected.len());
    for e in selected {
        let (Some(cluster_pos), Some(rel_pos)) = (e.cluster_pos, e.rel_pos) else {
            continue;
        };
        let Some(base) = index.seg_data.checked_add(cluster_pos) else {
            continue;
        };
        let cached_hdr = cluster_hdr_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cluster_pos)
            .copied();
        let parsed = parse_event_from_ranges(
            &fetched,
            base,
            rel_pos,
            u64::from(track.sub.track_idx),
            &track.encoding,
            scale_ns,
            cached_hdr,
        );
        if let Some((hdr_len, payload, block_dur_ms)) = parsed {
            if cached_hdr.is_none() {
                cluster_hdr_cache
                    .lock()
                    .unwrap()
                    .insert(cluster_pos, hdr_len);
            }
            let start_ms = e.start_ms.max(0) as u64;
            let dur = e
                .dur_ms
                .filter(|&d| d > 0)
                .map(|d| d as u64)
                .or(block_dur_ms)
                .unwrap_or(DEFAULT_CUE_DURATION_MS)
                .clamp(200, MAX_CUE_DURATION_MS);
            events.push(ExtractedSubEvent {
                start_ms,
                end_ms: start_ms.saturating_add(dur),
                payload,
            });
        }
    }

    Ok(WindowExtractResult {
        events,
        budget_exceeded,
        bytes_fetched,
    })
}

fn slice_at(ranges: &[(u64, Vec<u8>)], offset: u64) -> Option<&[u8]> {
    let idx = ranges.partition_point(|(start, _)| *start <= offset);
    if idx == 0 {
        return None;
    }
    let (start, buf) = &ranges[idx - 1];
    let rel = usize::try_from(offset.checked_sub(*start)?).ok()?;
    (rel < buf.len()).then(|| &buf[rel..])
}

/// Try the cached cluster header length first, else probe `5..=12`, accepting only a
/// complete `BlockGroup`/`SimpleBlock` whose track number matches `expected_track` and
/// whose flags indicate an unlaced block.
fn parse_event_from_ranges(
    ranges: &[(u64, Vec<u8>)],
    cluster_base: u64,
    rel_pos: u64,
    expected_track: u64,
    encoding: &TrackEncoding,
    scale_ns: u64,
    cached_hdr: Option<u64>,
) -> Option<(u64, String, Option<u64>)> {
    if let Some(hdr_len) = cached_hdr {
        let off = cluster_base.checked_add(hdr_len)?.checked_add(rel_pos)?;
        if let Some(buf) = slice_at(ranges, off)
            && let Some((payload, dur)) =
                parse_block_element(buf, expected_track, encoding, scale_ns)
        {
            return Some((hdr_len, payload, dur));
        }
    }
    for hdr_len in MIN_CLUSTER_HDR..=MAX_CLUSTER_HDR {
        if cached_hdr == Some(hdr_len) {
            continue;
        }
        let Some(off) = cluster_base
            .checked_add(hdr_len)
            .and_then(|v| v.checked_add(rel_pos))
        else {
            continue;
        };
        let Some(buf) = slice_at(ranges, off) else {
            continue;
        };
        if let Some((payload, dur)) = parse_block_element(buf, expected_track, encoding, scale_ns) {
            return Some((hdr_len, payload, dur));
        }
    }
    None
}

fn parse_block_element(
    buf: &[u8],
    expected_track: u64,
    encoding: &TrackEncoding,
    scale_ns: u64,
) -> Option<(String, Option<u64>)> {
    let Hdr::Ok(h) = read_header(buf) else {
        return None;
    };
    if h.id != ID_BLOCK_GROUP && h.id != ID_SIMPLE_BLOCK {
        return None;
    }
    let size = usize::try_from(h.size?).ok()?;
    if size == 0 || size > MAX_BLOCK_BYTES {
        return None;
    }
    let body = buf.get(h.len..h.len.checked_add(size)?)?;
    let (block_bytes, block_dur_ms) = if h.id == ID_BLOCK_GROUP {
        let mut children = Children::new(body);
        let mut block = None;
        let mut dur_ticks = None;
        for c in children.by_ref() {
            if !c.complete {
                return None;
            }
            match c.id {
                ID_BLOCK => block = Some(c.data),
                ID_BLOCK_DURATION => dur_ticks = uint(c.data),
                _ => {}
            }
        }
        if !children.clean() {
            return None;
        }
        let dur_ms = dur_ticks.and_then(|t| {
            let ms = u128::from(t) * u128::from(scale_ns) / 1_000_000;
            u64::try_from(ms)
                .ok()
                .filter(|&m| m > 0 && m <= MAX_CUE_DURATION_MS)
        });
        (block?, dur_ms)
    } else {
        (body, None)
    };

    let raw_frame = parse_block_payload(block_bytes, expected_track)?;
    let decoded = decode_frame(raw_frame, encoding)?;
    if decoded.contains(&0) {
        return None;
    }
    let text = String::from_utf8(decoded).ok()?;
    Some((text, block_dur_ms))
}

/// Parse a Matroska `Block` / `SimpleBlock` body: VINT track number, i16 relative time, u8 flags.
/// Rejects wrong track numbers and any laced block (`(flags & 0x06) != 0`).
fn parse_block_payload(block: &[u8], expected_track: u64) -> Option<&[u8]> {
    let &first = block.first()?;
    let vint_len = first.leading_zeros() as usize + 1;
    if vint_len > 4 || block.len() < vint_len + 3 {
        return None;
    }
    let mask = (1u64 << (7 * vint_len)) - 1;
    let track_num = read_uint(&block[..vint_len]) & mask;
    if track_num != expected_track {
        return None;
    }
    let flags = block[vint_len + 2];
    // Bits 1..=2 encode lacing (00 = no lacing). Laced subtitle blocks are unsupported.
    if (flags & 0x06) != 0 {
        return None;
    }
    Some(&block[vint_len + 3..])
}

fn decode_frame(raw: &[u8], encoding: &TrackEncoding) -> Option<Vec<u8>> {
    match encoding {
        TrackEncoding::None => Some(raw.to_vec()),
        TrackEncoding::HeaderStrip(prefix) => {
            if prefix.len().saturating_add(raw.len()) > MAX_DECOMPRESSED_BYTES {
                return None;
            }
            let mut out = Vec::with_capacity(prefix.len() + raw.len());
            out.extend_from_slice(prefix);
            out.extend_from_slice(raw);
            Some(out)
        }
        TrackEncoding::Zlib => {
            let mut decoder = ZlibDecoder::new(raw).take((MAX_DECOMPRESSED_BYTES + 1) as u64);
            let mut out = Vec::new();
            decoder.read_to_end(&mut out).ok()?;
            if out.len() > MAX_DECOMPRESSED_BYTES {
                return None;
            }
            Some(out)
        }
        TrackEncoding::Unsupported => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preflight::mkv::cues::{CueStep, read_cues};
    use crate::preflight::model::SparseBytes;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MemSource {
        bytes: Vec<u8>,
        calls: AtomicUsize,
    }

    impl MemSource {
        fn new(bytes: Vec<u8>) -> Self {
            Self {
                bytes,
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl RangeSource for MemSource {
        fn read_range<'a>(
            &'a self,
            offset: u64,
            len: usize,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + 'a>> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let start = offset as usize;
            let end = start.saturating_add(len).min(self.bytes.len());
            let slice = if start < self.bytes.len() {
                self.bytes[start..end].to_vec()
            } else {
                Vec::new()
            };
            Box::pin(async move { Ok(slice) })
        }
    }

    fn id_bytes(id: u32) -> Vec<u8> {
        let bytes = id.to_be_bytes();
        let skip = bytes.iter().position(|&b| b != 0).unwrap_or(3);
        bytes[skip..].to_vec()
    }

    /// Build an EBML element with an explicit VINT size width (`1..=8`).
    fn el_sized(id: u32, payload: &[u8], size_width: usize) -> Vec<u8> {
        let mut out = id_bytes(id);
        let len = payload.len() as u64;
        let marker = 1u64 << (7 * size_width);
        let encoded = marker | len;
        let full = encoded.to_be_bytes();
        out.extend_from_slice(&full[8 - size_width..]);
        out.extend_from_slice(payload);
        out
    }

    fn el(id: u32, payload: &[u8]) -> Vec<u8> {
        el_sized(id, payload, 8)
    }

    fn uint_el(id: u32, v: u64) -> Vec<u8> {
        el(id, &v.to_be_bytes())
    }

    fn str_el(id: u32, s: &str) -> Vec<u8> {
        el(id, s.as_bytes())
    }

    fn make_block_body(track_num: u64, flags: u8, payload: &[u8]) -> Vec<u8> {
        assert!(track_num < 127);
        let mut out = vec![0x80 | (track_num as u8), 0x00, 0x00, flags];
        out.extend_from_slice(payload);
        out
    }

    fn make_block_group(
        track_num: u64,
        flags: u8,
        payload: &[u8],
        dur_ticks: Option<u64>,
    ) -> Vec<u8> {
        let mut body = el_sized(ID_BLOCK, &make_block_body(track_num, flags, payload), 2);
        if let Some(d) = dur_ticks {
            body.extend_from_slice(&uint_el(ID_BLOCK_DURATION, d));
        }
        el_sized(ID_BLOCK_GROUP, &body, 2)
    }

    fn make_mkv(
        cluster_size_width: usize,
        track_extras: &[Vec<u8>],
        blocks: &[(u64, u64, Option<u64>, Vec<u8>)],
    ) -> Vec<u8> {
        let info = el(0x1549_A966, &uint_el(0x2A_D7B1, 1_000_000));
        let mut track_body = [
            uint_el(0xD7, 3),
            uint_el(0x83, 17),
            str_el(0x86, "S_TEXT/ASS"),
            str_el(0x22_B59C, "eng"),
        ]
        .concat();
        for e in track_extras {
            track_body.extend_from_slice(e);
        }
        let tracks = el(0x1654_AE6B, &el(0xAE, &track_body));

        let mut cluster_payload = uint_el(0xE7, 0); // Cluster Timestamp = 0
        let mut cue_points = Vec::new();

        // SeekHead placeholder size.
        let seek = |target: u32, pos: u64| {
            el(
                0x4DBB,
                &[el(0x53AB, &id_bytes(target)), uint_el(0x53AC, pos)].concat(),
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

        for (start_ms, track_num, cue_dur, block_el) in blocks {
            let rel_pos = cluster_payload.len() as u64;
            cluster_payload.extend_from_slice(block_el);
            let mut pos_body = uint_el(0xF7, *track_num);
            pos_body.extend_from_slice(&uint_el(0xF1, cluster_at));
            pos_body.extend_from_slice(&uint_el(0xF0, rel_pos));
            if let Some(d) = cue_dur {
                pos_body.extend_from_slice(&uint_el(0xB2, *d));
            }
            let cp = el(
                0xBB,
                &[uint_el(0xB3, *start_ms), el(0xB7, &pos_body)].concat(),
            );
            cue_points.extend_from_slice(&cp);
        }

        let cluster = el_sized(0x1F43_B675, &cluster_payload, cluster_size_width);
        let cues = el(0x1C53_BB6B, &cue_points);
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
        let seg_payload = [seekhead, info, tracks, cluster, cues].concat();
        let head = el(0x1A45_DFA3, &str_el(0x4282, "matroska"));
        [head, el(0x1853_8067, &seg_payload)].concat()
    }

    fn parse_index(bytes: &[u8]) -> CueIndex {
        let mut sparse = SparseBytes::new(Some(bytes.len() as u64));
        sparse.insert(0, bytes.to_vec());
        match read_cues(&sparse) {
            CueStep::Done(idx) => idx,
            other => panic!("expected CueIndex, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn resolves_all_cluster_header_widths_and_simultaneous_cues() {
        for width in 1..=8 {
            let b1 = make_block_group(3, 0, b"1,0,Default,,0,0,0,,Line one", None);
            let b2 = make_block_group(3, 0, b"2,0,Signs,,0,0,0,,{\\an8}Sign top", Some(2500));
            // Wrong track number at same timestamp shouldn't confuse parser, and laced block is rejected.
            let laced = make_block_group(3, 0x02, b"3,0,Default,,0,0,0,,Laced", None);
            let bytes = make_mkv(
                width,
                &[],
                &[
                    (10_000, 3, Some(2_000), b1),
                    (10_000, 3, None, b2),
                    (15_000, 3, Some(1_000), laced),
                ],
            );
            let index = parse_index(&bytes);
            assert!(index.tracks[0].addressable, "width={width}");
            let src = MemSource::new(bytes);
            let cache = Mutex::new(HashMap::new());
            let res = extract_window(
                &src,
                &index,
                &index.tracks[0],
                0,
                30_000,
                &cache,
                DEFAULT_WINDOW_BYTE_BUDGET,
            )
            .await
            .unwrap();
            assert_eq!(
                res.events.len(),
                2,
                "width={width}: laced block dropped, both simultaneous cues kept"
            );
            assert_eq!(res.events[0].start_ms, 10_000);
            assert_eq!(res.events[0].end_ms, 12_000);
            assert_eq!(res.events[0].payload, "1,0,Default,,0,0,0,,Line one");
            assert_eq!(res.events[1].start_ms, 10_000);
            assert_eq!(
                res.events[1].end_ms, 12_500,
                "BlockDuration used when CueDuration absent"
            );
            assert_eq!(res.events[1].payload, "2,0,Signs,,0,0,0,,{\\an8}Sign top");
            assert_eq!(
                cache.lock().unwrap().values().copied().next(),
                Some(4 + width as u64)
            );
        }
    }

    #[tokio::test]
    async fn decompresses_zlib_and_header_strip_and_rejects_encrypted() {
        // Zlib
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(b"1,0,Default,,0,0,0,,Compressed line").unwrap();
        let compressed = z.finish().unwrap();
        let zlib_enc = el(0x6D80, &el(0x6240, &el(0x5034, &uint_el(0x4254, 0))));
        let bytes = make_mkv(
            4,
            &[zlib_enc],
            &[(
                5_000,
                3,
                Some(1_500),
                make_block_group(3, 0, &compressed, None),
            )],
        );
        let index = parse_index(&bytes);
        assert_eq!(index.tracks[0].encoding, TrackEncoding::Zlib);
        assert!(index.tracks[0].addressable);
        let res = extract_window(
            &MemSource::new(bytes),
            &index,
            &index.tracks[0],
            0,
            20_000,
            &Mutex::new(HashMap::new()),
            DEFAULT_WINDOW_BYTE_BUDGET,
        )
        .await
        .unwrap();
        assert_eq!(res.events[0].payload, "1,0,Default,,0,0,0,,Compressed line");

        // Header stripping
        let hs_enc = el(
            0x6D80,
            &el(
                0x6240,
                &el(
                    0x5034,
                    &[uint_el(0x4254, 3), el(0x4255, b"1,0,Default,,0,0,0,,")].concat(),
                ),
            ),
        );
        let bytes = make_mkv(
            4,
            &[hs_enc],
            &[(
                5_000,
                3,
                Some(1_500),
                make_block_group(3, 0, b"Stripped prefix", None),
            )],
        );
        let index = parse_index(&bytes);
        assert!(matches!(
            index.tracks[0].encoding,
            TrackEncoding::HeaderStrip(_)
        ));
        let res = extract_window(
            &MemSource::new(bytes),
            &index,
            &index.tracks[0],
            0,
            20_000,
            &Mutex::new(HashMap::new()),
            DEFAULT_WINDOW_BYTE_BUDGET,
        )
        .await
        .unwrap();
        assert_eq!(res.events[0].payload, "1,0,Default,,0,0,0,,Stripped prefix");

        // Encrypted track is marked Unsupported and not addressable.
        let enc = el(
            0x6D80,
            &el(0x6240, &[uint_el(0x5033, 1), el(0x5035, &[])].concat()),
        );
        let bytes = make_mkv(
            4,
            &[enc],
            &[(
                5_000,
                3,
                Some(1_500),
                make_block_group(3, 0, b"secret", None),
            )],
        );
        let index = parse_index(&bytes);
        assert_eq!(index.tracks[0].encoding, TrackEncoding::Unsupported);
        assert!(!index.tracks[0].addressable);
    }

    #[test]
    fn merges_close_windows_and_enforces_budget() {
        let (merged, exceeded) = merge_byte_windows(
            vec![(1000, 4096), (50_000, 4096), (500_000, 4096)],
            DEFAULT_WINDOW_BYTE_BUDGET,
        );
        assert!(!exceeded);
        assert_eq!(merged, vec![(1000, 53_096), (500_000, 4096)]);

        let (capped, exceeded) = merge_byte_windows(vec![(0, 4096), (200_000, 4096)], 6000);
        assert!(exceeded);
        assert_eq!(capped, vec![(0, 4096)]);
    }

    #[test]
    fn parse_content_range_validates_strictly() {
        assert_eq!(
            parse_content_range("bytes 0-99/1000"),
            Some((0, 99, Some(1000)))
        );
        assert_eq!(
            parse_content_range("bytes 100-199/*"),
            Some((100, 199, None))
        );
        assert_eq!(parse_content_range("bytes 200-100/1000"), None);
        assert_eq!(parse_content_range("bytes 0-1000/1000"), None);
        assert_eq!(parse_content_range("items 0-10/20"), None);
        assert_eq!(parse_content_range("bytes */1000"), None);
    }
}
