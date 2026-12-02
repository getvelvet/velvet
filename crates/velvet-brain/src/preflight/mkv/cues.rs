//! The Matroska `Cues` index as a subtitle clock.
//!
//! mkvmerge indexes every subtitle block by default ("iframes" for video and subtitle
//! tracks), so a remux's `Cues` element lists when each embedded subtitle event starts,
//! and usually how long it lasts, without reading a single `Cluster`. Subtitle auto-sync
//! uses those timestamps as the reference clock for an external subtitle.
//!
//! This reader is only ever driven lazily for one file (never by facts probes). It reads
//! the EBML/Segment headers, `Info` (the timestamp scale), `Tracks` (which tracks are
//! subtitles) and exactly one `Cues` element, bounded by [`MAX_CUES_BYTES`].
//!
//! The same index lists every **video keyframe** (mkvmerge and FFmpeg both cue each one),
//! which is what gives a catching phone a full VOD timeline: Watch Here cuts its HLS
//! segments exactly at these timestamps (`watch::hls`).

use super::super::model::{SparseBytes, SubTrack};
use super::{
    Children, Got, Hdr, ID_CUES, ID_INFO, ID_TIMESTAMP_SCALE, ID_TRACK_ENTRY, ID_TRACKS, MAX_NEED,
    TRACK_SUBTITLE, TRACK_VIDEO, fetch, leaves, need_window, open_segment, parse_track_entry,
    read_header, read_seek_index, sub_track, uint, walk_segment,
};

/// The largest `Cues` element (header included) auto-sync will fetch.
pub const MAX_CUES_BYTES: u64 = 4 * 1024 * 1024;
/// An EBML element header is at most a 4-byte ID and an 8-byte size.
const MAX_HEADER: u64 = 12;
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
const ID_CUE_DURATION: u32 = 0xB2;

/// One embedded subtitle track and the cue times the index lists for it.
#[derive(Debug, Clone, PartialEq)]
pub struct CueTrack {
    pub sub: SubTrack,
    /// `(start_ms, duration_ms)` in presentation order, deduplicated.
    pub cues: Vec<(i64, Option<i64>)>,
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
    /// Size of the `Cues` element that was read (header included).
    pub cues_bytes: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CueStep {
    /// Fetch `len` bytes at `offset`. `exact` requests target the `Cues` element itself and
    /// must not be widened (the reader reads that element and nothing past it).
    Need { offset: u64, len: u64, exact: bool },
    Done(CueIndex),
    Fail(&'static str),
}

impl CueStep {
    /// A header or metadata window the prober may widen to its minimum.
    fn need(offset: u64, len: u64) -> Self {
        Self::Need {
            offset,
            len,
            exact: false,
        }
    }
}

/// One step of the lazy Cues read over the windows fetched so far.
pub fn read_cues(bytes: &SparseBytes) -> CueStep {
    let (seg_data, seg_end) = match open_segment(bytes) {
        Ok(bounds) => bounds,
        Err(super::Unopened::Early(offset, len)) => return CueStep::need(offset, len),
        Err(super::Unopened::Fail(why)) => return CueStep::Fail(why),
    };
    let scan = walk_segment(bytes, seg_data, seg_end);
    let seek = read_seek_index(bytes, &scan, seg_data);
    let mut need = None;

    let mut scale = None;
    match scan.info.or(seek.info) {
        Some(at) => match fetch(bytes, at, ID_INFO, MAX_NEED) {
            (Got::Full(payload), _) => scale = Some(timestamp_scale(payload)),
            (_, None) => return CueStep::Fail("matroska Info unreadable"),
            (_, more) => need = need.or(more),
        },
        None => need = need.or(seek.need).or_else(|| scan.continuation(bytes)),
    }

    let mut subs = None;
    let mut video = None;
    match scan.tracks.or(seek.tracks) {
        Some(at) => match fetch(bytes, at, ID_TRACKS, MAX_NEED) {
            (Got::Full(payload), _) => {
                subs = Some(subtitle_tracks(payload));
                video = video_track(payload);
            }
            (_, None) => return CueStep::Fail("matroska Tracks unreadable"),
            (_, more) => need = need.or(more),
        },
        None => need = need.or(seek.need).or_else(|| scan.continuation(bytes)),
    }

    let cues_at = match scan.cues.or(seek.cues_at) {
        Some(at) => at,
        None => {
            if let Some((offset, len)) = need.or(seek.need).or_else(|| scan.continuation(bytes)) {
                return CueStep::need(offset, len);
            }
            return CueStep::Fail("no matroska Cues");
        }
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
            // The header alone first: it settles the ID and the size (and so the cap) before
            // any of the payload is requested.
            if let Some((offset, len)) = need {
                return CueStep::need(offset, len);
            }
            return match need_window(bytes, cues_at, MAX_HEADER) {
                Some((offset, len)) => CueStep::Need {
                    offset,
                    len,
                    exact: true,
                },
                None => CueStep::Fail("truncated matroska Cues"),
            };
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
        return match need {
            Some((offset, len)) => CueStep::need(offset, len),
            None => CueStep::Need {
                offset: cues_at + have,
                len: total_len - have,
                exact: true,
            },
        };
    }
    if let Some((offset, len)) = need {
        return CueStep::need(offset, len);
    }
    let (Some(scale), Some(subs)) = (scale, subs) else {
        return CueStep::Fail("matroska Info or Tracks missing");
    };
    let payload = &in_hand[cues.len..total_len as usize];
    match cue_times(payload, scale, &subs, video) {
        Some((tracks, keyframes_ms)) => CueStep::Done(CueIndex {
            tracks,
            keyframes_ms,
            cues_bytes: total_len,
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

fn subtitle_tracks(payload: &[u8]) -> Vec<SubTrack> {
    Children::new(payload)
        .filter(|c| c.complete && c.id == ID_TRACK_ENTRY)
        .map(|entry| parse_track_entry(entry.data))
        .filter(|t| t.kind == TRACK_SUBTITLE && t.enabled && t.number > 0)
        .filter_map(|t| sub_track(&t))
        .collect()
}

/// The main video track's number: the first enabled video track.
fn video_track(payload: &[u8]) -> Option<u64> {
    Children::new(payload)
        .filter(|c| c.complete && c.id == ID_TRACK_ENTRY)
        .map(|entry| parse_track_entry(entry.data))
        .find(|t| t.kind == TRACK_VIDEO && t.enabled && t.number > 0)
        .map(|t| u64::from(t.number))
}

type CueTimes = (Vec<CueTrack>, Vec<i64>);

/// Per-subtitle-track cue times and the main video track's keyframes. `None` when the
/// index is structurally broken (a torn `CuePoint` or no clean end); a few unusable
/// points are skipped, not fatal.
fn cue_times(payload: &[u8], scale_ns: u64, subs: &[SubTrack], video: Option<u64>) -> Option<CueTimes> {
    let mut keyframes: Vec<i64> = Vec::new();
    let mut per_track: Vec<Vec<(i64, Option<i64>)>> = vec![Vec::new(); subs.len()];
    // Track number -> slot, built once (a position lookup must not rescan the track list).
    let mut slots: std::collections::HashMap<u64, usize> = std::collections::HashMap::with_capacity(subs.len());
    for (slot, sub) in subs.iter().enumerate() {
        slots.entry(u64::from(sub.track_idx)).or_insert(slot);
    }
    let mut kept = 0usize;
    let mut points = Children::with_budget(payload, MAX_CUE_POINTS);
    for point in points.by_ref() {
        if !point.complete {
            return None;
        }
        if point.id != ID_CUE_POINT {
            continue;
        }
        let mut time = None;
        let mut positions = Vec::new();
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
        for pos in positions {
            let mut track = None;
            let mut duration = None;
            for c in leaves(pos) {
                match c.id {
                    ID_CUE_TRACK => track = uint(c.data),
                    ID_CUE_DURATION => duration = uint(c.data).and_then(|d| to_ms(d, scale_ns)),
                    _ => {}
                }
            }
            if track.is_some() && track == video {
                if keyframes.len() == MAX_KEYFRAMES {
                    return None;
                }
                keyframes.push(start);
                continue;
            }
            let Some(slot) = track.and_then(|n| slots.get(&n).copied()) else {
                continue;
            };
            if kept == MAX_SUB_POSITIONS {
                return None;
            }
            kept += 1;
            per_track[slot].push((start, duration));
        }
    }
    if !points.clean() {
        return None;
    }
    keyframes.sort_unstable();
    keyframes.dedup();
    let tracks = subs
        .iter()
            .zip(per_track)
            .filter(|(_, cues)| !cues.is_empty())
            .map(|(sub, mut cues)| {
                cues.sort_unstable();
                cues.dedup_by_key(|(start, _)| *start);
                CueTrack {
                    sub: sub.clone(),
                    cues,
                }
            })
            .collect();
    Some((tracks, keyframes))
}

fn to_ms(ticks: u64, scale_ns: u64) -> Option<i64> {
    let ms = u128::from(ticks) * u128::from(scale_ns) / 1_000_000;
    i64::try_from(ms).ok().filter(|ms| *ms <= MAX_CUE_MS)
}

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
            match read_cues(&sparse) {
                CueStep::Need { offset, len, .. } => {
                    windows.push((offset, len));
                    let end = (offset + len).min(file.len() as u64) as usize;
                    sparse.insert(offset, file[offset as usize..end].to_vec());
                }
                done => return (done, windows),
            }
        }
        panic!("reader never settled: {windows:?}")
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
