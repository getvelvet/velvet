//! The Matroska `Cues` index as a subtitle clock.
//!
//! mkvmerge indexes every subtitle block by default ("iframes" for video and subtitle
//! tracks), so a remux's `Cues` element lists when each embedded subtitle event starts,
//! and usually how long it lasts, without reading a single `Cluster`. Subtitle auto-sync
//! uses those timestamps as the reference clock for an external subtitle.
//!
//! This reader is only ever driven lazily for one file (never by facts probes). It reads
//! the EBML/Segment headers, `Info` (the timestamp scale), `Tracks` (which tracks are
//! subtitles) and one `Cues` element, bounded by [`MAX_CUES_BYTES`]. When metadata
//! needs its own fetch, a bounded first `Cues` window can ride alongside it.
//!
//! The same index lists every **video keyframe** (mkvmerge and FFmpeg both cue each one),
//! which is what gives a catching phone a full VOD timeline: Watch Here cuts its HLS
//! segments exactly at these timestamps (`watch::hls`).

use super::super::model::{SparseBytes, SubCodec, SubTrack, Window};
use super::{
    Children, Got, Hdr, ID_CUES, ID_INFO, ID_TIMESTAMP_SCALE, ID_TRACK_ENTRY, ID_TRACKS, MAX_NEED,
    TRACK_SUBTITLE, TRACK_VIDEO, TrackEncoding, bound_attachment_windows, fetch, leaves,
    need_window, open_segment, parse_track_entry, read_header, read_seek_index, sub_track, uint,
    walk_segment, want,
};

/// The largest `Cues` element (header included) auto-sync will fetch.
pub const MAX_CUES_BYTES: u64 = 4 * 1024 * 1024;
/// An EBML element header is at most a 4-byte ID and an 8-byte size.
const MAX_HEADER: u64 = 12;
/// Speculation limit when Cues can share a round trip with Info/Tracks. Larger
/// indexes use a second, exact request once the actual size is known.
const CUES_LOOKAHEAD: u64 = 256 * 1024;
/// `CuePoint`s scanned before the index counts as hostile.
const MAX_CUE_POINTS: u32 = 250_000;
/// Subtitle cue positions kept across all tracks.
const MAX_SUB_POSITIONS: usize = 120_000;
/// Video keyframes kept (a 48 h file cued every second).
const MAX_KEYFRAMES: usize = 200_000;
/// Cue times past two days are corrupt, not cinema.
const MAX_CUE_MS: i64 = 48 * 3_600_000;

const ID_CUE_POINT: u32 = 0xBB;
const ID_CUE_TIME: u32 = 0xB3;
const ID_CUE_TRACK_POSITIONS: u32 = 0xB7;
const ID_CUE_TRACK: u32 = 0xF7;
const ID_CUE_CLUSTER_POSITION: u32 = 0xF1;
const ID_CUE_RELATIVE_POSITION: u32 = 0xF0;
const ID_CUE_DURATION: u32 = 0xB2;

/// Cap on `CodecPrivate` kept per subtitle track (ASS script header & styles).
const MAX_SUB_CODEC_PRIVATE: usize = 64 * 1024;

/// One addressed subtitle cue from Matroska `Cues`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CueEvent {
    pub start_ms: i64,
    pub dur_ms: Option<i64>,
    /// `CueClusterPosition` (0xF1): offset of the `Cluster` relative to `seg_data`.
    pub cluster_pos: Option<u64>,
    /// `CueRelativePosition` (0xF0): offset of the `BlockGroup`/`SimpleBlock` inside the `Cluster`'s payload.
    pub rel_pos: Option<u64>,
}

/// One embedded subtitle track and the cue times + byte addresses the index lists for it.
#[derive(Debug, Clone, PartialEq)]
pub struct CueTrack {
    pub sub: SubTrack,
    /// `(start_ms, duration_ms)` in presentation order, deduplicated by start time (used by Cue-Clock).
    pub cues: Vec<(i64, Option<i64>)>,
    /// Full cue events with byte addresses, preserving simultaneous events at the same `start_ms`.
    pub events: Vec<CueEvent>,
    /// Unencoded `CodecPrivate` bytes (ASS `[Script Info]` / `[V4+ Styles]`), when present and bounded.
    pub codec_private: Option<Vec<u8>>,
    /// Frame-level `ContentEncoding` (`None`, `Zlib`, `HeaderStrip`, or `Unsupported`).
    pub(crate) encoding: TrackEncoding,
    /// True when the track is a supported text codec (`Ass`/`Srt`/`Webvtt`), not encrypted/unsupported,
    /// and >= 95% of its cue events carry both `CueClusterPosition` and `CueRelativePosition`.
    pub addressable: bool,
}

impl CueTrack {
    pub fn starts(&self) -> Vec<i64> {
        self.cues.iter().map(|(start, _)| *start).collect()
    }

    /// `(start, end)` spans; a cue without a duration ends where it starts.
    pub fn spans(&self) -> Vec<(i64, i64)> {
        self.cues
            .iter()
            .map(|(start, dur)| (*start, start + dur.unwrap_or(0)))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CueIndex {
    /// Enabled subtitle tracks with at least one cue, in track order.
    pub tracks: Vec<CueTrack>,
    /// Cued keyframes of the main (first enabled) video track, ascending ms, deduplicated.
    pub keyframes_ms: Vec<i64>,
    /// `(timestamp_ms, absolute_cluster_byte_offset)` for cued video keyframes, ascending by ms.
    pub keyframe_positions: Vec<(i64, u64)>,
    /// Size of the `Cues` element that was read (header included).
    pub cues_bytes: u64,
    /// Byte offset where the Matroska `Segment` payload begins (`CueClusterPosition` is relative to this).
    pub seg_data: u64,
    /// `TimestampScale` from `Info` in nanoseconds (defaults to `1_000_000` = 1 ms).
    pub timestamp_scale_ns: u64,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct ResumePoint {
    pub time_ms: i64,
    pub cluster_offset: u64,
}

impl CueIndex {
    /// Absolute file byte offset of the Matroska Cluster containing `secs` (or the nearest
    /// cued video keyframe at or before `secs`).
    pub fn cluster_offset_for_secs(&self, secs: f64) -> Option<u64> {
        if self.keyframe_positions.is_empty() || !secs.is_finite() || secs < 0.0 {
            return None;
        }
        let target_ms = (secs * 1000.0).round() as i64;
        self.keyframe_at(target_ms).map(|(_, offset)| offset)
    }

    fn keyframe_at(&self, target_ms: i64) -> Option<(i64, u64)> {
        let idx = match self
            .keyframe_positions
            .binary_search_by_key(&target_ms, |(ms, _)| *ms)
        {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        };
        self.keyframe_positions.get(idx).copied()
    }

    /// A seek point for this file only. Never clamp a corrupt byte address into the file.
    pub(crate) fn resume_point(&self, target_ms: i64, size: u64) -> Option<ResumePoint> {
        let (time_ms, cluster_offset) = self.keyframe_at(target_ms)?;
        (target_ms > 0
            && (0..=target_ms).contains(&time_ms)
            && cluster_offset > self.seg_data
            && cluster_offset.checked_add(5)? <= size)
            .then_some(ResumePoint {
                time_ms,
                cluster_offset,
            })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CueStep {
    Need {
        offset: u64,
        len: u64,
    },
    /// Independent requests in priority order. Do not widen these ranges.
    NeedMany(Vec<Window>),
    Done(CueIndex),
    Fail(&'static str),
}

/// One step of the lazy Cues read over the windows fetched so far.
pub fn read_cues(bytes: &SparseBytes) -> CueStep {
    let (seg_data, seg_end) = match open_segment(bytes) {
        Ok(bounds) => bounds,
        Err(super::Unopened::Early(offset, len)) => return CueStep::Need { offset, len },
        Err(super::Unopened::Fail(why)) => return CueStep::Fail(why),
    };
    let scan = walk_segment(bytes, seg_data, seg_end);
    let seek = read_seek_index(bytes, &scan, seg_data);
    let mut needs = Vec::new();
    let info_at = scan.info.or(seek.info);
    let tracks_at = scan.tracks.or(seek.tracks);
    let attach_at = scan.attachments.or(seek.attachments);
    let continuation = || seek.need.or_else(|| scan.continuation(bytes));
    let pending = |mut needs: Vec<Window>, missing| {
        if let Some(at) = attach_at {
            bound_attachment_windows(bytes, at, &mut needs);
        }
        match needs.as_slice() {
            [] => CueStep::Fail(missing),
            &[(offset, len)] => CueStep::Need { offset, len },
            _ => CueStep::NeedMany(needs),
        }
    };

    let mut info = None;
    match info_at {
        Some(at) => match fetch(bytes, at, ID_INFO, MAX_NEED) {
            (Got::Full(payload), _) => info = Some(payload),
            (_, None) => return CueStep::Fail("matroska Info unreadable"),
            (_, more) => want(&mut needs, more),
        },
        None => want(&mut needs, continuation()),
    }

    let mut tracks = None;
    match tracks_at {
        Some(at) => match fetch(bytes, at, ID_TRACKS, MAX_NEED) {
            (Got::Full(payload), _) => tracks = Some(payload),
            (_, None) => return CueStep::Fail("matroska Tracks unreadable"),
            (_, more) => want(&mut needs, more),
        },
        None => want(&mut needs, continuation()),
    }

    let Some(cues_at) = scan.cues.or(seek.cues_at) else {
        want(&mut needs, continuation());
        return pending(needs, "no matroska Cues");
    };
    // Bounds before any byte of the target is requested: a SeekHead can point anywhere.
    if cues_at < seg_data
        || seg_end.is_some_and(|end| cues_at >= end)
        || bytes.total_size.is_some_and(|total| cues_at >= total)
    {
        return CueStep::Fail("matroska Cues position out of bounds");
    }
    let cues = match read_header(bytes.available_from(cues_at)) {
        Hdr::Short => {
            // A standalone read starts with the header so it transfers only the
            // element. If other metadata needs a round trip anyway, use that trip
            // to read a bounded Cues prefix, never past a known neighboring element.
            let limit = if needs.is_empty() {
                MAX_HEADER
            } else {
                CUES_LOOKAHEAD
            };
            let next = [
                info_at,
                tracks_at,
                scan.chapters.or(seek.chapters),
                attach_at,
                seg_end,
            ]
            .into_iter()
            .flatten()
            .filter(|&at| at > cues_at)
            .min();
            let len = next.map_or(limit, |at| limit.min(at - cues_at));
            want(&mut needs, need_window(bytes, cues_at, len));
            return pending(needs, "truncated matroska Cues");
        }
        Hdr::Bad => return CueStep::Fail("matroska Cues header malformed"),
        Hdr::Ok(h) if h.id != ID_CUES => return CueStep::Fail("matroska SeekHead misplaces Cues"),
        Hdr::Ok(h) => h,
    };
    let Some(size) = cues.size else {
        return CueStep::Fail("matroska Cues has an unknown size");
    };
    let total_len = (cues.len as u64).saturating_add(size);
    if total_len > MAX_CUES_BYTES {
        return CueStep::Fail("matroska Cues exceed the auto-sync cap");
    }
    let end = cues_at.saturating_add(total_len);
    if seg_end.is_some_and(|seg_end| end > seg_end)
        || bytes.total_size.is_some_and(|total| end > total)
    {
        return CueStep::Fail("matroska Cues run past the segment");
    }
    let in_hand = bytes.available_from(cues_at);
    if (in_hand.len() as u64) < total_len {
        // Ask for the rest only, never the prefix already in hand.
        let have = in_hand.len() as u64;
        want(&mut needs, Some((cues_at + have, total_len - have)));
        return pending(needs, "truncated matroska Cues");
    }
    if !needs.is_empty() {
        return pending(needs, "matroska Info or Tracks missing");
    }
    let (Some(info), Some(tracks)) = (info, tracks) else {
        return CueStep::Fail("matroska Info or Tracks missing");
    };
    let payload = &in_hand[cues.len..total_len as usize];
    let scale_ns = timestamp_scale(info);
    let (subs, video) = cue_tracks(tracks);
    match cue_times(payload, scale_ns, seg_data, &subs, video) {
        Some((tracks, keyframes_ms, keyframe_positions)) => CueStep::Done(CueIndex {
            tracks,
            keyframes_ms,
            keyframe_positions,
            cues_bytes: total_len,
            seg_data,
            timestamp_scale_ns: scale_ns,
        }),
        None => CueStep::Fail("matroska Cues malformed"),
    }
}

fn timestamp_scale(info: &[u8]) -> u64 {
    leaves(info)
        .find(|c| c.id == ID_TIMESTAMP_SCALE)
        .and_then(|c| uint(c.data))
        .filter(|v| (1..=1_000_000_000).contains(v))
        .unwrap_or(1_000_000)
}

struct ParsedSubTrack {
    sub: SubTrack,
    codec_private: Option<Vec<u8>>,
    encoding: TrackEncoding,
}

/// Enabled subtitle tracks (with CodecPrivate & ContentEncoding) and the first enabled video track's number.
fn cue_tracks(payload: &[u8]) -> (Vec<ParsedSubTrack>, Option<u64>) {
    let mut subs = Vec::new();
    let mut video = None;
    for entry in Children::new(payload).filter(|c| c.complete && c.id == ID_TRACK_ENTRY) {
        let track = parse_track_entry(entry.data);
        if !track.enabled || track.number == 0 {
            continue;
        }
        match track.kind {
            TRACK_SUBTITLE => {
                if let Some(sub) = sub_track(&track) {
                    let codec_private = track
                        .private
                        .filter(|p| {
                            !track.private_encoded
                                && !p.is_empty()
                                && p.len() <= MAX_SUB_CODEC_PRIVATE
                        })
                        .map(|p| p.to_vec());
                    subs.push(ParsedSubTrack {
                        sub,
                        codec_private,
                        encoding: track.encoding,
                    });
                }
            }
            TRACK_VIDEO if video.is_none() => video = Some(u64::from(track.number)),
            _ => {}
        }
    }
    (subs, video)
}

type CueTimes = (Vec<CueTrack>, Vec<i64>, Vec<(i64, u64)>);

/// Per-subtitle-track cue times/addresses and the main video track's keyframes. `None` when the
/// index is structurally broken (a torn `CuePoint` or no clean end); a few unusable
/// points are skipped, not fatal.
fn cue_times(
    payload: &[u8],
    scale_ns: u64,
    seg_data: u64,
    subs: &[ParsedSubTrack],
    video: Option<u64>,
) -> Option<CueTimes> {
    let mut keyframes = Vec::new();
    let mut keyframe_positions = Vec::new();
    let mut per_track: Vec<Vec<CueEvent>> = vec![Vec::new(); subs.len()];
    // Track number -> slot, built once (a position lookup must not rescan the track list).
    let mut slots: std::collections::HashMap<u64, usize> =
        std::collections::HashMap::with_capacity(subs.len());
    for (slot, entry) in subs.iter().enumerate() {
        slots.entry(u64::from(entry.sub.track_idx)).or_insert(slot);
    }
    let mut kept = 0usize;
    let mut points = Children::with_budget(payload, MAX_CUE_POINTS);
    // Positions may precede CueTime, so collect them until the time is known.
    // Reuse this scratch space instead of allocating it once per CuePoint.
    let mut positions = Vec::new();
    for point in points.by_ref() {
        if !point.complete {
            return None;
        }
        if point.id != ID_CUE_POINT {
            continue;
        }
        let mut time = None;
        positions.clear();
        for c in leaves(point.data) {
            match c.id {
                ID_CUE_TIME => time = uint(c.data),
                ID_CUE_TRACK_POSITIONS if c.complete => positions.push(c.data),
                _ => {}
            }
        }
        let Some(start) = time.and_then(|t| to_ms(t, scale_ns)) else {
            continue;
        };
        for &pos in &positions {
            let mut track = None;
            let mut duration = None;
            let mut cluster_pos = None;
            let mut rel_pos = None;
            for c in leaves(pos) {
                match c.id {
                    ID_CUE_TRACK => track = uint(c.data),
                    ID_CUE_CLUSTER_POSITION => cluster_pos = uint(c.data),
                    ID_CUE_RELATIVE_POSITION => rel_pos = uint(c.data),
                    ID_CUE_DURATION => duration = uint(c.data).and_then(|d| to_ms(d, scale_ns)),
                    _ => {}
                }
            }
            if track.is_some() && track == video {
                if keyframes.len() == MAX_KEYFRAMES {
                    return None;
                }
                keyframes.push(start);
                if let Some(rel_cluster) = cluster_pos
                    && let Some(abs_cluster) = seg_data.checked_add(rel_cluster)
                {
                    keyframe_positions.push((start, abs_cluster));
                }
                continue;
            }
            let Some(slot) = track.and_then(|n| slots.get(&n).copied()) else {
                continue;
            };
            if kept == MAX_SUB_POSITIONS {
                return None;
            }
            kept += 1;
            per_track[slot].push(CueEvent {
                start_ms: start,
                dur_ms: duration,
                cluster_pos,
                rel_pos,
            });
        }
    }
    if !points.clean() {
        return None;
    }
    keyframes.sort_unstable();
    keyframes.dedup();
    keyframe_positions.sort_unstable_by_key(|&(ms, pos)| (ms, pos));
    keyframe_positions.dedup_by_key(|(ms, _)| *ms);
    let tracks = subs
        .iter()
        .zip(per_track)
        .filter(|(_, events)| !events.is_empty())
        .map(|(entry, mut events)| {
            events.sort_unstable_by_key(|e| (e.start_ms, e.cluster_pos, e.rel_pos, e.dur_ms));
            events.dedup();
            // Plays keep their index for hours.
            events.shrink_to_fit();
            let mut cues: Vec<(i64, Option<i64>)> =
                events.iter().map(|e| (e.start_ms, e.dur_ms)).collect();
            cues.dedup_by_key(|(start, _)| *start);
            cues.shrink_to_fit();
            let is_text = matches!(
                entry.sub.codec,
                SubCodec::Ass | SubCodec::Srt | SubCodec::Webvtt
            );
            let located = events
                .iter()
                .filter(|e| e.cluster_pos.is_some() && e.rel_pos.is_some())
                .count();
            let addressable = is_text
                && entry.encoding != TrackEncoding::Unsupported
                && !events.is_empty()
                && located.saturating_mul(100) >= events.len().saturating_mul(95);
            CueTrack {
                sub: entry.sub.clone(),
                cues,
                events,
                codec_private: entry.codec_private.clone(),
                encoding: entry.encoding.clone(),
                addressable,
            }
        })
        .collect();
    Some((tracks, keyframes, keyframe_positions))
}

fn to_ms(ticks: u64, scale_ns: u64) -> Option<i64> {
    if scale_ns == 1_000_000 {
        return (ticks <= MAX_CUE_MS as u64).then_some(ticks as i64);
    }
    let ms = u128::from(ticks) * u128::from(scale_ns) / 1_000_000;
    i64::try_from(ms).ok().filter(|ms| *ms <= MAX_CUE_MS)
}

#[cfg(test)]
pub(crate) use tests::{indexed_fixture, resume_fixture};

#[cfg(test)]
mod tests {
    use super::super::super::model::SubCodec;
    use super::*;

    fn id_bytes(id: u32) -> Vec<u8> {
        let bytes = id.to_be_bytes();
        let skip = bytes.iter().position(|&b| b != 0).unwrap_or(3);
        bytes[skip..].to_vec()
    }

    /// 8-byte sizes keep offsets easy to compute.
    fn el(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = id_bytes(id);
        let mut size = (payload.len() as u64).to_be_bytes();
        size[0] = 0x01;
        out.extend_from_slice(&size);
        out.extend_from_slice(payload);
        out
    }

    fn uint_el(id: u32, v: u64) -> Vec<u8> {
        el(id, &v.to_be_bytes())
    }

    fn str_el(id: u32, s: &str) -> Vec<u8> {
        el(id, s.as_bytes())
    }

    fn ebml_header() -> Vec<u8> {
        el(0x1A45_DFA3, &str_el(0x4282, "matroska"))
    }

    fn track(number: u64, kind: u64, codec: &str, lang: &str, extra: &[Vec<u8>]) -> Vec<u8> {
        let mut body = [
            uint_el(0xD7, number),
            uint_el(0x83, kind),
            str_el(0x86, codec),
            str_el(0x22_B59C, lang),
        ]
        .concat();
        for e in extra {
            body.extend_from_slice(e);
        }
        el(0xAE, &body)
    }

    fn cue_point(time: u64, positions: &[(u64, Option<u64>)]) -> Vec<u8> {
        let mut body = uint_el(ID_CUE_TIME, time);
        for (track, duration) in positions {
            let mut p = uint_el(ID_CUE_TRACK, *track);
            p.extend(uint_el(0xF1, 4096)); // CueClusterPosition
            if let Some(d) = duration {
                p.extend(uint_el(ID_CUE_DURATION, *d));
            }
            body.extend(el(ID_CUE_TRACK_POSITIONS, &p));
        }
        el(ID_CUE_POINT, &body)
    }

    fn seek(target: u32, position: u64) -> Vec<u8> {
        el(
            0x4DBB,
            &[el(0x53AB, &id_bytes(target)), uint_el(0x53AC, position)].concat(),
        )
    }

    struct Fixture {
        bytes: Vec<u8>,
        cues_at: u64,
    }

    /// SeekHead · Info · Tracks · Cluster(padding) · Cues, like an mkvmerge remux.
    fn remux(scale: u64, cue_points: &[Vec<u8>], cluster_len: usize) -> Fixture {
        let info = el(0x1549_A966, &uint_el(0x2A_D7B1, scale));
        let tracks = el(
            0x1654_AE6B,
            &[
                track(1, 1, "V_MPEGH/ISO/HEVC", "und", &[]),
                track(2, 2, "A_TRUEHD", "eng", &[]),
                track(3, 17, "S_TEXT/UTF8", "eng", &[]),
                track(4, 17, "S_HDMV/PGS", "fre", &[uint_el(0x55AA, 1)]),
                track(5, 17, "S_TEXT/ASS", "jpn", &[uint_el(0xB9, 0)]),
            ]
            .concat(),
        );
        let cluster = el(0x1F43_B675, &vec![0u8; cluster_len]);
        let cues = el(ID_CUES, &cue_points.concat());
        let seek_len = el(
            0x114D_9B74,
            &[seek(ID_INFO, 0), seek(ID_TRACKS, 0), seek(ID_CUES, 0)].concat(),
        )
        .len() as u64;
        let info_at = seek_len;
        let tracks_at = info_at + info.len() as u64;
        let cues_rel = tracks_at + tracks.len() as u64 + cluster.len() as u64;
        let seekhead = el(
            0x114D_9B74,
            &[
                seek(ID_INFO, info_at),
                seek(ID_TRACKS, tracks_at),
                seek(ID_CUES, cues_rel),
            ]
            .concat(),
        );
        assert_eq!(seekhead.len() as u64, seek_len);
        let segment_payload = [seekhead, info, tracks, cluster, cues].concat();
        let head = ebml_header();
        let seg_data = (head.len() + 4 + 8) as u64;
        Fixture {
            bytes: [head, el(0x1853_8067, &segment_payload)].concat(),
            cues_at: seg_data + cues_rel,
        }
    }

    /// Drive the reader like the prober does, recording each window.
    fn drive(file: &[u8], first: u64) -> (CueStep, Vec<(u64, u64)>) {
        let mut sparse = SparseBytes::new(Some(file.len() as u64));
        let first = first.min(file.len() as u64) as usize;
        sparse.insert(0, file[..first].to_vec());
        let mut windows = Vec::new();
        for _ in 0..8 {
            let needs = match read_cues(&sparse) {
                CueStep::Need { offset, len } => vec![(offset, len)],
                CueStep::NeedMany(needs) => needs,
                done => return (done, windows),
            };
            for (offset, len) in needs {
                windows.push((offset, len));
                let end = (offset + len).min(file.len() as u64) as usize;
                sparse.insert(offset, file[offset as usize..end].to_vec());
            }
        }
        panic!("reader never settled: {windows:?}")
    }

    pub(crate) fn indexed_fixture() -> Vec<u8> {
        remux(1_000_000, &standard_points(), 1 << 20).bytes
    }

    // Two actual Cluster boundaries, with Cues after the video and outside the head window.
    pub(crate) fn resume_fixture() -> (Vec<u8>, usize) {
        let info = el(ID_INFO, &uint_el(ID_TIMESTAMP_SCALE, 1_000_000));
        let tracks = el(ID_TRACKS, &track(1, 1, "V_VP9", "und", &[]));
        let seek = |at| el(0x114D_9B74, &seek(ID_CUES, at));
        let first = seek(0).len() + info.len() + tracks.len();
        let cluster = el(super::super::ID_CLUSTER, &vec![0; 1 << 20]);
        let second = first + cluster.len();
        let cues_at = second + cluster.len();
        let point = |time, offset: usize| {
            el(
                ID_CUE_POINT,
                &[
                    uint_el(ID_CUE_TIME, time),
                    el(
                        ID_CUE_TRACK_POSITIONS,
                        &[
                            uint_el(ID_CUE_TRACK, 1),
                            uint_el(ID_CUE_CLUSTER_POSITION, offset as u64),
                        ]
                        .concat(),
                    ),
                ]
                .concat(),
            )
        };
        let cues = el(ID_CUES, &[point(0, first), point(64_000, second)].concat());
        let seg = el(
            0x1853_8067,
            &[
                seek(cues_at as u64),
                info,
                tracks,
                cluster.clone(),
                cluster,
                cues,
            ]
            .concat(),
        );
        let head = ebml_header();
        let offset = head.len() + 12 + second;
        ([head, seg].concat(), offset)
    }

    #[test]
    fn mkv_resume_floors_by_video_time_and_rejects_invalid_addresses() {
        let mut index = CueIndex {
            seg_data: 40,
            keyframe_positions: vec![(0, 300), (1_005, 900), (4_000, 1_400)],
            ..Default::default()
        };
        for ms in [0, 1, 1_004, 1_005, 1_006, 3_999, 4_000, i64::MAX] {
            let expected = index
                .keyframe_positions
                .iter()
                .rev()
                .find(|(t, _)| ms > 0 && *t <= ms)
                .copied();
            assert_eq!(
                index
                    .resume_point(ms, 2000)
                    .map(|p| (p.time_ms, p.cluster_offset)),
                expected
            );
        }
        for invalid in [0, 40, 1996, 2000, u64::MAX] {
            index.keyframe_positions[1].1 = invalid;
            assert!(index.resume_point(1005, 2000).is_none());
        }
    }

    fn standard_points() -> Vec<Vec<u8>> {
        vec![
            cue_point(0, &[(1, None)]),
            cue_point(61_250, &[(3, Some(2_100))]),
            // A video keyframe and a subtitle sharing one CuePoint.
            cue_point(64_000, &[(1, None), (3, Some(1_800)), (4, None)]),
            cue_point(65_900, &[(4, None)]),
            cue_point(70_500, &[(3, Some(3_000)), (5, Some(900))]),
        ]
    }

    #[test]
    fn reads_only_the_cues_element_behind_the_clusters() {
        let fx = remux(1_000_000, &standard_points(), 300 * 1024);
        let (step, windows) = drive(&fx.bytes, 64 * 1024);
        let CueStep::Done(index) = step else {
            panic!("{step:?}")
        };
        // The header, then exactly the rest of the Cues element: the clusters (and anything
        // after the element) are never touched.
        assert_eq!(windows.len(), 2, "{windows:?}");
        assert_eq!(windows[0], (fx.cues_at, MAX_HEADER));
        assert_eq!(windows[1].0, fx.cues_at + MAX_HEADER);
        assert_eq!(windows[1].0 + windows[1].1, fx.cues_at + index.cues_bytes);

        let tracks: Vec<_> = index
            .tracks
            .iter()
            .map(|t| {
                (
                    t.sub.track_idx,
                    t.sub.codec,
                    t.sub.lang.clone(),
                    t.sub.is_forced,
                )
            })
            .collect();
        // The disabled ASS track (5) is not a reference.
        assert_eq!(
            tracks,
            [
                (3, SubCodec::Srt, Some("eng".into()), false),
                (4, SubCodec::Pgs, Some("fre".into()), true),
            ]
        );
        assert_eq!(
            index.tracks[0].cues,
            [
                (61_250, Some(2_100)),
                (64_000, Some(1_800)),
                (70_500, Some(3_000))
            ]
        );
        assert_eq!(index.tracks[0].spans()[2], (70_500, 73_500));
        assert_eq!(index.tracks[1].starts(), [64_000, 65_900]);
        // The video track's cues are its keyframes (Watch Here's VOD segment grid).
        assert_eq!(index.keyframes_ms, [0, 64_000]);
    }

    #[test]
    fn honours_the_timestamp_scale() {
        // 100 µs ticks.
        let points = vec![cue_point(612_500, &[(3, Some(21_000))])];
        let fx = remux(100_000, &points, 1024);
        let (step, _) = drive(&fx.bytes, 1 << 20);
        let CueStep::Done(index) = step else {
            panic!("{step:?}")
        };
        assert_eq!(index.tracks[0].cues, [(61_250, Some(2_100))]);
    }

    #[test]
    fn oversized_or_misplaced_cues_are_refused_before_any_fetch() {
        // A Cues element declaring more than the cap: refused from its header alone.
        let mut fx = remux(1_000_000, &standard_points(), 300 * 1024);
        let at = fx.cues_at as usize;
        let mut size = (MAX_CUES_BYTES).to_be_bytes();
        size[0] = 0x01;
        fx.bytes[at + 4..at + 12].copy_from_slice(&size);
        fx.bytes.resize(at + 12 + MAX_CUES_BYTES as usize, 0);
        let (step, windows) = drive(&fx.bytes, 64 * 1024);
        assert_eq!(
            step,
            CueStep::Fail("matroska Cues exceed the auto-sync cap")
        );
        // Only the header probe went out, never the payload.
        assert!(windows.iter().all(|(_, len)| *len <= 4096), "{windows:?}");

        // A SeekHead pointing into a Cluster.
        let mut fx = remux(1_000_000, &standard_points(), 300 * 1024);
        let at = fx.cues_at as usize;
        fx.bytes[at..at + 4].copy_from_slice(&0x1F43_B675u32.to_be_bytes());
        let (step, _) = drive(&fx.bytes, 64 * 1024);
        assert_eq!(step, CueStep::Fail("matroska SeekHead misplaces Cues"));
    }

    #[test]
    fn cues_running_past_the_file_are_refused() {
        let fx = remux(1_000_000, &standard_points(), 300 * 1024);
        let truncated = fx.bytes[..fx.bytes.len() - 10].to_vec();
        let (step, _) = drive(&truncated, 64 * 1024);
        assert!(matches!(step, CueStep::Fail(_)), "{step:?}");
    }

    #[test]
    fn a_torn_cue_point_fails_closed() {
        let mut points = standard_points();
        let mut torn = cue_point(80_000, &[(3, Some(500))]);
        torn.truncate(torn.len() - 3);
        points.push(torn);
        let fx = remux(1_000_000, &points, 1024);
        let (step, _) = drive(&fx.bytes, 1 << 20);
        assert_eq!(step, CueStep::Fail("matroska Cues malformed"));
    }

    #[test]
    fn a_cues_entry_past_the_end_of_the_file_is_refused() {
        // The SeekHead still lists Cues, but the file ends where they would start.
        let fx = remux(1_000_000, &standard_points(), 1024);
        let cut = fx.bytes[..fx.cues_at as usize].to_vec();
        let (step, windows) = drive(&cut, 1 << 20);
        assert_eq!(step, CueStep::Fail("matroska Cues position out of bounds"));
        assert!(windows.is_empty(), "{windows:?}");
    }

    #[test]
    fn mutated_input_never_panics() {
        let fx = remux(1_000_000, &standard_points(), 2048);
        let mut seed = 0x9E37_79B9u32;
        for _ in 0..2_000 {
            let mut bytes = fx.bytes.clone();
            for _ in 0..4 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let at = seed as usize % bytes.len();
                bytes[at] = (seed >> 8) as u8;
            }
            let mut sparse = SparseBytes::new(Some(bytes.len() as u64));
            sparse.insert(0, bytes);
            let _ = read_cues(&sparse);
        }
    }
}
