//! Pure EBML/Matroska parser over sparse fetched windows.
//!
//! The driver's first window is bytes `0..65535`. The parser walks the EBML header and
//! the `Segment`'s top-level children in order until the first `Cluster`, then uses the
//! `SeekHead` (and at most one nested `SeekHead`) to reach `Tracks`, `Info` and
//! `Chapters` wherever they sit. It never fetches `Attachments`, `Cues` or `Cluster`
//! payloads: the One Pace fixture holds 11.35 MB of fonts at offset 45,041 and its
//! `Chapters` at 11,399,797, and the parser jumps straight from one to the other.
//!
//! Every length is attacker-controlled. Element nesting is walked by fixed code paths
//! (at most five levels: `Tracks` > `TrackEntry` > `Video` > `Colour` >
//! `MasteringMetadata`), never by data-driven recursion; child counts, tracks, text and
//! `Need` sizes are capped; arithmetic is checked.

pub(crate) mod audio;
pub(crate) mod clusters;

pub(crate) mod cues;
pub(crate) mod subblocks;

use super::codec::{self, Colour, DoviConfig, HdrEvidence, VideoConfig};
use super::model::{
    AudioCodec, AudioTrack, Container, ContainerFacts, CuesState, SparseBytes, Step, SubCodec,
    SubTrack, VideoCodec, Window,
};

/// The driver's opening window.
const FIRST_WINDOW: u64 = 64 * 1024;
/// Window fetched at a position whose element header is not yet known.
const PROBE_WINDOW: u64 = 4 * 1024;
/// Enough for any EBML element header (4-byte ID + 8-byte size).
const HEADER_PROBE: u64 = 12;
/// Cap on a single `Need`.
const MAX_NEED: u64 = 4 * 1024 * 1024;
/// The EBML header is a handful of short elements.
const MAX_EBML_HEADER: u64 = 4096;
const MAX_TRACKS: usize = 256;
const MAX_TOP_LEVEL: u32 = 4096;
const MAX_CHILDREN: u32 = 8192;
const MAX_SEEK_ENTRIES: usize = 1024;
const MAX_TEXT_CHARS: usize = 256;

const ID_EBML: u32 = 0x1A45_DFA3;
const ID_DOCTYPE: u32 = 0x4282;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEKHEAD: u32 = 0x114D_9B74;
const ID_SEEK: u32 = 0x4DBB;
const ID_SEEK_ID: u32 = 0x53AB;
const ID_SEEK_POSITION: u32 = 0x53AC;
const ID_INFO: u32 = 0x1549_A966;
const ID_TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const ID_DURATION: u32 = 0x4489;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_FLAG_ENABLED: u32 = 0xB9;
const ID_FLAG_DEFAULT: u32 = 0x88;
const ID_FLAG_FORCED: u32 = 0x55AA;
const ID_FLAG_HEARING_IMPAIRED: u32 = 0x55AB;
const ID_FLAG_COMMENTARY: u32 = 0x55AF;
const ID_DEFAULT_DURATION: u32 = 0x23_E383;
const ID_NAME: u32 = 0x536E;
const ID_LANGUAGE: u32 = 0x22_B59C;
const ID_LANGUAGE_IETF: u32 = 0x22_B59D;
const ID_CODEC_ID: u32 = 0x86;
const ID_CODEC_PRIVATE: u32 = 0x63A2;
const ID_VIDEO: u32 = 0xE0;
const ID_PIXEL_WIDTH: u32 = 0xB0;
const ID_PIXEL_HEIGHT: u32 = 0xBA;
const ID_STEREO_MODE: u32 = 0x53B8;
const ID_COLOUR: u32 = 0x55B0;
const ID_MATRIX_COEFFICIENTS: u32 = 0x55B1;
const ID_BITS_PER_CHANNEL: u32 = 0x55B2;
const ID_TRANSFER_CHARACTERISTICS: u32 = 0x55BA;
const ID_PRIMARIES: u32 = 0x55BB;
const ID_MAX_CLL: u32 = 0x55BC;
const ID_MAX_FALL: u32 = 0x55BD;
const ID_MASTERING_METADATA: u32 = 0x55D0;
const ID_LUMINANCE_MAX: u32 = 0x55D9;
const ID_AUDIO: u32 = 0xE1;
const ID_CHANNELS: u32 = 0x9F;
const ID_BLOCK_ADDITION_MAPPING: u32 = 0x41E4;
const ID_BLOCK_ADD_ID_TYPE: u32 = 0x41E7;
const ID_BLOCK_ADD_ID_EXTRA_DATA: u32 = 0x41ED;
const ID_CONTENT_ENCODINGS: u32 = 0x6D80;
const ID_CONTENT_ENCODING: u32 = 0x6240;
const ID_CONTENT_ENCODING_SCOPE: u32 = 0x5032;
const ID_CONTENT_ENCODING_TYPE: u32 = 0x5033;
const ID_CONTENT_COMPRESSION: u32 = 0x5034;
const ID_CONTENT_COMP_ALGO: u32 = 0x4254;
const ID_CONTENT_COMP_SETTINGS: u32 = 0x4255;
const ID_CONTENT_ENCRYPTION: u32 = 0x5035;

/// Frame-level `ContentEncoding` (scope bit 1) on a Matroska track.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum TrackEncoding {
    #[default]
    None,
    Zlib,
    HeaderStrip(Vec<u8>),
    /// Encrypted, multi-layer, or an unknown compression algorithm.
    Unsupported,
}
const ID_CHAPTERS: u32 = 0x1043_A770;
const ID_EDITION_ENTRY: u32 = 0x45B9;
const ID_EDITION_FLAG_ORDERED: u32 = 0x45DD;
const ID_ATTACHMENTS: u32 = 0x1941_A469;
const ID_ATTACHED_FILE: u32 = 0x61A7;
const ID_FILE_NAME: u32 = 0x466E;
const ID_FILE_MIME_TYPE: u32 = 0x4660;
const ID_CUES: u32 = 0x1C53_BB6B;
pub(crate) const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_VOID: u32 = 0xEC;
const ID_CRC32: u32 = 0xBF;

/// `BlockAddIDType` values: ITU-T T.35 metadata (HDR10+) and the Dolby Vision
/// configuration records (`dvcC` profiles <= 7, `dvvC` profiles 8-10, `dvwC`).
const BLOCK_ADD_ITU_T_T35: u64 = 4;
const BLOCK_ADD_DVCC: u64 = 0x6476_6343;
const BLOCK_ADD_DVVC: u64 = 0x6476_7643;
const BLOCK_ADD_DVWC: u64 = 0x6476_7743;

const TRACK_VIDEO: u64 = 1;
const TRACK_AUDIO: u64 = 2;
const TRACK_SUBTITLE: u64 = 17;

#[cfg(test)]
pub fn parse_mkv(bytes: &SparseBytes) -> Step {
    probe_step(bytes, None).0
}

/// Parse from the fetched windows and say whether the optional hash tail is clear
/// of any Attachments we know about.
pub(crate) fn probe_step(bytes: &SparseBytes, tail_at: Option<u64>) -> (Step, bool) {
    match analyze(bytes, tail_at) {
        Analysis::Fail(why) => (Step::Fail(why), false),
        Analysis::Early(offset, len) => (Step::Need { offset, len }, false),
        Analysis::Facts {
            facts,
            needs,
            tail_clear,
        } => {
            let step = match needs.as_slice() {
                [] => Step::Done(facts),
                &[(offset, len)] => Step::Need { offset, len },
                _ => Step::NeedMany(needs),
            };
            (step, tail_clear)
        }
    }
}

/// Walk Segment element headers and jump over payloads. A local file can
/// afford these small seeks even when neither its SeekHead nor its tail
/// establishes whether a Cues element exists.
pub(crate) fn scan_local_cues(
    bytes: &SparseBytes,
    size: u64,
    mut read: impl FnMut(u64, usize) -> std::io::Result<Vec<u8>>,
) -> std::io::Result<CuesState> {
    let Ok((mut at, end)) = open_segment(bytes) else {
        return Ok(CuesState::Unknown);
    };
    let end = end.unwrap_or(size).min(size);
    for _ in 0..262_144 {
        if at == end {
            return Ok(CuesState::Absent);
        }
        let len = (end - at).min(12) as usize;
        let header = match bytes.get(at, len) {
            Some(present) => read_header(present),
            None => read_header(&read(at, len)?),
        };
        let Hdr::Ok(h) = header else { break };
        at += h.len as u64;
        if h.id == ID_CUES && h.size.is_some_and(|n| n <= end - at) {
            return Ok(CuesState::Present);
        }
        match h.size {
            Some(len) if len <= end - at => {
                at += len;
            }
            None if h.id == ID_CLUSTER => {}
            // Unknown-size child elements have no safe jump target.
            _ => break,
        }
    }
    Ok(CuesState::Unknown)
}

/// Best-effort facts from the windows fetched so far, for when the driver's hop budget
/// or deadline ends a probe that still wanted a window. Unread parts stay unknown:
/// `tracks_complete` is false unless `Tracks` was read in full, `cues` stays `Unknown`
/// unless verified. `None` when the bytes are not Matroska or lack a `Segment` header.
pub fn parse_mkv_partial(bytes: &SparseBytes) -> Option<ContainerFacts> {
    match analyze(bytes, None) {
        Analysis::Facts { facts, .. } => Some(facts),
        Analysis::Fail(_) | Analysis::Early(..) => None,
    }
}

enum Analysis {
    Fail(&'static str),
    /// The EBML/Segment headers themselves need more bytes; no facts yet.
    Early(u64, u64),
    Facts {
        facts: ContainerFacts,
        needs: Vec<Window>,
        tail_clear: bool,
    },
}

fn analyze(bytes: &SparseBytes, tail_at: Option<u64>) -> Analysis {
    let (seg_data, seg_end) = match open_segment(bytes) {
        Ok(bounds) => bounds,
        Err(Unopened::Early(offset, len)) => return Analysis::Early(offset, len),
        Err(Unopened::Fail(why)) => return Analysis::Fail(why),
    };

    let scan = walk_segment(bytes, seg_data, seg_end);
    let seek = read_seek_index(bytes, &scan, seg_data);
    let mut needs = Vec::new();
    let mut facts = ContainerFacts {
        container: Container::Mkv,
        size_bytes: bytes.total_size.or(seg_end),
        ..ContainerFacts::default()
    };

    let mut tracks = None;
    match scan.tracks.or(seek.tracks) {
        Some(at) => match fetch(bytes, at, ID_TRACKS, MAX_NEED) {
            (Got::Full(payload), _) => tracks = Some((payload, true)),
            (Got::Part(payload), more) => {
                tracks = Some((payload, false));
                want(&mut needs, more);
            }
            (Got::Missing, more) => want(&mut needs, more),
        },
        None => want(&mut needs, seek.need.or_else(|| scan.continuation(bytes))),
    }

    match scan.info.or(seek.info) {
        Some(at) => match fetch(bytes, at, ID_INFO, MAX_NEED) {
            (Got::Full(payload), _) => parse_info(payload, &mut facts),
            (_, more) => want(&mut needs, more),
        },
        None => want(&mut needs, seek.need.or_else(|| scan.continuation(bytes))),
    }

    match scan.chapters.or(seek.chapters) {
        Some(at) => match fetch(bytes, at, ID_CHAPTERS, MAX_NEED) {
            (Got::Full(payload), _) => facts.has_ordered_chapters = has_ordered_edition(payload),
            (Got::Part(payload), more) => {
                facts.has_ordered_chapters = has_ordered_edition(payload);
                if !facts.has_ordered_chapters {
                    want(&mut needs, more);
                }
            }
            (Got::Missing, more) => want(&mut needs, more),
        },
        None if seek.need.is_some() => want(&mut needs, seek.need),
        // Without any SeekHead, keep walking towards the first Cluster.
        None if scan.seekhead.is_none() => want(&mut needs, scan.continuation(bytes)),
        None => {}
    }

    facts.cues = if scan.cues_seen || seek.cues {
        CuesState::Present
    } else if seek.complete {
        CuesState::Absent
    } else {
        CuesState::Unknown
    };
    if facts.cues == CuesState::Unknown {
        want(&mut needs, seek.need);
    }

    // Attachments: size from the element header only, never the payload.
    if let Some(at) = scan.attachments.or(seek.attachments) {
        // A speculative metadata window must not cross a known Attachments element.
        bound_attachment_windows(bytes, at, &mut needs);
        match read_header(bytes.available_from(at)) {
            Hdr::Ok(h) if h.id == ID_ATTACHMENTS => {
                facts.attachment_bytes = h.size.unwrap_or(0);
                let in_hand = &bytes.available_from(at)[h.len..];
                let complete = h.size.is_some_and(|s| in_hand.len() as u64 >= s);
                let body = match h.size {
                    Some(s) if complete => &in_hand[..s as usize],
                    _ => in_hand,
                };
                facts.has_font_attachments =
                    h.size != Some(0) && attached_fonts(body, complete) != Some(false);
            }
            Hdr::Short => {
                facts.has_font_attachments = true; // listed, size not yet read
                want(&mut needs, need_window(bytes, at, HEADER_PROBE));
            }
            Hdr::Ok(_) | Hdr::Bad => {}
        }
    }

    match tracks {
        Some((payload, full)) => apply_tracks(payload, full, &mut facts),
        None if needs.is_empty() => return Analysis::Fail("matroska Tracks not found"),
        None => {}
    }
    let tail_clear = tail_at.is_some_and(|start| hash_tail_clear(bytes, &scan, &seek, start));
    Analysis::Facts {
        facts,
        needs,
        tail_clear,
    }
}

fn hash_tail_clear(bytes: &SparseBytes, scan: &Scan, seek: &SeekIndex, start: u64) -> bool {
    let Some(at) = scan.attachments.or(seek.attachments) else {
        return true;
    };
    if at >= start {
        return false;
    }
    match read_header(bytes.available_from(at)) {
        Hdr::Ok(h) if h.id == ID_ATTACHMENTS => h
            .size
            .is_some_and(|size| at.saturating_add(h.len as u64).saturating_add(size) <= start),
        Hdr::Ok(_) | Hdr::Bad => true, // a stale SeekHead entry
        Hdr::Short => {
            // An intervening top-level element bounds Attachments even before
            // its header arrives. Otherwise defer the optional hash read.
            [
                scan.info.or(seek.info),
                scan.tracks.or(seek.tracks),
                scan.chapters.or(seek.chapters),
                scan.cues.or(seek.cues_at),
            ]
            .into_iter()
            .flatten()
            .any(|pos| at < pos && pos <= start)
        }
    }
}

/// The EBML header (DocType checked) and the `Segment` header: the segment's data start and,
/// when its size is known, its end. `Err` carries the early window or the failure.
fn open_segment(bytes: &SparseBytes) -> Result<(u64, Option<u64>), Unopened> {
    let head = bytes.available_from(0);
    let ebml = match read_header(head) {
        Hdr::Ok(h) if h.id == ID_EBML => h,
        Hdr::Ok(_) | Hdr::Bad => return Err(Unopened::Fail("not matroska")),
        Hdr::Short => {
            return Err(Unopened::early(
                bytes,
                0,
                FIRST_WINDOW,
                "truncated matroska header",
            ));
        }
    };
    let Some(ebml_size) = ebml.size.filter(|s| *s <= MAX_EBML_HEADER) else {
        return Err(Unopened::Fail("malformed EBML header"));
    };
    let ebml_end = ebml.len as u64 + ebml_size;
    let Some(ebml_body) = head.get(ebml.len..ebml_end as usize) else {
        return Err(Unopened::early(
            bytes,
            0,
            FIRST_WINDOW,
            "truncated EBML header",
        ));
    };
    if !doctype_is_matroska(ebml_body) {
        return Err(Unopened::Fail("EBML DocType is not matroska/webm"));
    }

    // The Segment follows the EBML header (Void/CRC-32 may sit in between).
    let mut pos = ebml_end;
    let mut segment = None;
    for _ in 0..16 {
        match read_header(bytes.available_from(pos)) {
            Hdr::Ok(h) if h.id == ID_SEGMENT => {
                segment = Some((pos, h));
                break;
            }
            Hdr::Ok(h) if h.id == ID_VOID || h.id == ID_CRC32 => {
                let Some(next) = h.size.and_then(|s| pos.checked_add(h.len as u64 + s)) else {
                    return Err(Unopened::Fail("malformed matroska top level"));
                };
                pos = next;
            }
            Hdr::Ok(_) | Hdr::Bad => return Err(Unopened::Fail("no matroska segment")),
            Hdr::Short => {
                return Err(Unopened::early(
                    bytes,
                    pos,
                    PROBE_WINDOW,
                    "truncated matroska segment",
                ));
            }
        }
    }
    let Some((segment_pos, segment_hdr)) = segment else {
        return Err(Unopened::Fail("no matroska segment"));
    };
    let seg_data = segment_pos + segment_hdr.len as u64;
    let seg_end = segment_hdr.size.and_then(|s| seg_data.checked_add(s));
    Ok((seg_data, seg_end))
}

/// Why [`open_segment`] could not yet name the segment.
enum Unopened {
    Early(u64, u64),
    Fail(&'static str),
}

impl Unopened {
    fn early(bytes: &SparseBytes, at: u64, len: u64, why: &'static str) -> Self {
        match need_window(bytes, at, len) {
            Some((offset, len)) => Self::Early(offset, len),
            None => Self::Fail(why),
        }
    }
}

fn want(needs: &mut Vec<Window>, candidate: Option<Window>) {
    if let Some(window) = candidate.filter(|window| !needs.contains(window)) {
        needs.push(window);
    }
}

fn bound_attachment_windows(bytes: &SparseBytes, at: u64, needs: &mut Vec<Window>) {
    let end = match read_header(bytes.available_from(at)) {
        Hdr::Ok(h) if h.id == ID_ATTACHMENTS => Some(
            at.saturating_add(h.len as u64)
                .saturating_add(h.size.unwrap_or(u64::MAX)),
        ),
        _ => None,
    };
    needs.retain_mut(|(offset, len)| {
        if let Some(before) = at.checked_sub(*offset) {
            *len = (*len).min(before);
            *len > bytes.available_from(*offset).len() as u64
        } else {
            !end.is_some_and(|end| *offset < end)
        }
    });
}

/// `[at, at + len)` clamped to the file, or `None` when it is already in hand (EOF or the
/// cap was reached) or lies past the end.
fn need_window(bytes: &SparseBytes, at: u64, len: u64) -> Option<(u64, u64)> {
    let len = match bytes.total_size {
        Some(total) if at >= total => return None,
        Some(total) => len.min(total - at),
        None => len,
    };
    (len > 0 && (bytes.available_from(at).len() as u64) < len).then_some((at, len))
}

fn doctype_is_matroska(ebml_body: &[u8]) -> bool {
    match leaves(ebml_body).find(|c| c.id == ID_DOCTYPE) {
        Some(c) => matches!(trim_nul(c.data), b"matroska" | b"webm"),
        None => true, // the EBML default DocType is "matroska"
    }
}

// ---------------------------------------------------------------------------------------
// Top-level walk and SeekHead
// ---------------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Scan {
    seekhead: Option<u64>,
    info: Option<u64>,
    tracks: Option<u64>,
    chapters: Option<u64>,
    attachments: Option<u64>,
    /// Where a top-level `Cues` element starts (its payload is never read by facts probes).
    cues: Option<u64>,
    cues_seen: bool,
    cluster_seen: bool,
    /// Where the walk ran out of fetched bytes before reaching a `Cluster`.
    resume: Option<u64>,
}

impl Scan {
    /// A window that lets the walk continue towards the first `Cluster`.
    fn continuation(&self, bytes: &SparseBytes) -> Option<(u64, u64)> {
        if self.cluster_seen {
            return None;
        }
        need_window(bytes, self.resume?, PROBE_WINDOW)
    }
}

fn walk_segment(bytes: &SparseBytes, seg_data: u64, seg_end: Option<u64>) -> Scan {
    let mut scan = Scan::default();
    let mut pos = seg_data;
    for _ in 0..MAX_TOP_LEVEL {
        if seg_end.is_some_and(|end| pos >= end) || bytes.total_size.is_some_and(|t| pos >= t) {
            break;
        }
        let h = match read_header(bytes.available_from(pos)) {
            Hdr::Ok(h) => h,
            Hdr::Short => {
                scan.resume = Some(pos);
                break;
            }
            Hdr::Bad => break,
        };
        let slot = match h.id {
            ID_CLUSTER => {
                scan.cluster_seen = true;
                break;
            }
            ID_CUES => {
                scan.cues_seen = true;
                Some(&mut scan.cues)
            }
            ID_SEEKHEAD => Some(&mut scan.seekhead),
            ID_INFO => Some(&mut scan.info),
            ID_TRACKS => Some(&mut scan.tracks),
            ID_CHAPTERS => Some(&mut scan.chapters),
            ID_ATTACHMENTS => Some(&mut scan.attachments),
            _ => None,
        };
        if let Some(slot) = slot {
            slot.get_or_insert(pos);
        }
        // Only Segment and Cluster may have an unknown size; nothing else can be skipped.
        let Some(next) = h
            .size
            .and_then(|s| pos.checked_add(h.len as u64)?.checked_add(s))
        else {
            break;
        };
        pos = next;
    }
    scan
}

#[derive(Debug, Default)]
struct SeekIndex {
    info: Option<u64>,
    tracks: Option<u64>,
    chapters: Option<u64>,
    attachments: Option<u64>,
    cues: bool,
    /// The `Cues` position the SeekHead lists (for subtitle auto-sync).
    cues_at: Option<u64>,
    /// Every SeekHead (including one nested SeekHead) was read in full.
    complete: bool,
    /// The window that would complete the first unread SeekHead.
    need: Option<(u64, u64)>,
}

pub(crate) fn seek_positions(bytes: &SparseBytes) -> [Option<u64>; 5] {
    let Ok((seg_data, end)) = open_segment(bytes) else {
        return [None; 5];
    };
    let scan = walk_segment(bytes, seg_data, end);
    let index = read_seek_index(bytes, &scan, seg_data);
    [
        index.info,
        index.tracks,
        index.chapters,
        index.attachments,
        index.cues_at,
    ]
}

fn read_seek_index(bytes: &SparseBytes, scan: &Scan, seg_data: u64) -> SeekIndex {
    let mut index = SeekIndex::default();
    let Some(primary) = scan.seekhead else {
        return index;
    };
    let mut complete = true;
    let mut next = Some(primary);
    let mut followed_nested = false;
    while let Some(at) = next.take() {
        let (payload, full) = match fetch(bytes, at, ID_SEEKHEAD, MAX_NEED) {
            (Got::Full(payload), _) => (payload, true),
            (Got::Part(payload), more) => {
                index.need = index.need.or(more);
                (payload, false)
            }
            (Got::Missing, more) => {
                index.need = index.need.or(more);
                (&[][..], false)
            }
        };
        let (nested, clean) = parse_seekhead(payload, seg_data, at, &mut index);
        // An entry cap, a malformed child or an unusable Seek leaves the index
        // incomplete, so a missing Cues entry is never treated as verified.
        complete &= full && clean;
        if !followed_nested && nested.is_some() {
            followed_nested = true;
            next = nested;
        } else if nested.is_some() {
            // A further nested SeekHead is never followed, so Cues stay unknown.
            complete = false;
        }
    }
    index.complete = complete;
    index
}

/// Record the targets of one SeekHead. Returns a nested SeekHead's position and
/// whether every entry was read cleanly (no cap, no malformed child or entry).
fn parse_seekhead(
    payload: &[u8],
    seg_data: u64,
    self_pos: u64,
    index: &mut SeekIndex,
) -> (Option<u64>, bool) {
    let mut nested = None;
    let mut children = Children::new(payload);
    let mut clean = true;
    let mut entries = 0usize;
    for seek in children.by_ref() {
        if !seek.complete {
            clean = false;
            break;
        }
        if seek.id != ID_SEEK {
            continue;
        }
        entries += 1;
        if entries > MAX_SEEK_ENTRIES {
            clean = false;
            break;
        }
        let mut target = None;
        let mut position = None;
        let mut fields = Children::new(seek.data);
        for c in fields.by_ref() {
            match c.id {
                ID_SEEK_ID if (1..=4).contains(&c.data.len()) => {
                    target = Some(c.data.iter().fold(0u32, |id, b| (id << 8) | u32::from(*b)));
                }
                ID_SEEK_POSITION => position = uint(c.data),
                _ => {}
            }
        }
        let (Some(target), Some(at)) = (target, position.and_then(|p| seg_data.checked_add(p)))
        else {
            clean = false;
            continue;
        };
        clean &= fields.clean();
        match target {
            ID_INFO => _ = index.info.get_or_insert(at),
            ID_TRACKS => _ = index.tracks.get_or_insert(at),
            ID_CHAPTERS => _ = index.chapters.get_or_insert(at),
            ID_ATTACHMENTS => _ = index.attachments.get_or_insert(at),
            ID_CUES => {
                index.cues = true;
                _ = index.cues_at.get_or_insert(at);
            }
            ID_SEEKHEAD if at != self_pos => {
                // Only one nested SeekHead is followed; a second target is skipped.
                if nested.is_some_and(|first| first != at) {
                    clean = false;
                }
                _ = nested.get_or_insert(at);
            }
            _ => {}
        }
    }
    (nested, clean && children.clean())
}

/// One top-level element: its payload (complete or the fetched prefix) and the window
/// that would complete it (header + size, capped at `cap`).
enum Got<'a> {
    Full(&'a [u8]),
    Part(&'a [u8]),
    Missing,
}

fn fetch(bytes: &SparseBytes, at: u64, id: u32, cap: u64) -> (Got<'_>, Option<(u64, u64)>) {
    let avail = bytes.available_from(at);
    match read_header(avail) {
        Hdr::Short => (Got::Missing, need_window(bytes, at, PROBE_WINDOW)),
        // A SeekHead entry pointing at the wrong element: nothing to fetch there.
        Hdr::Bad => (Got::Missing, None),
        Hdr::Ok(h) if h.id != id => (Got::Missing, None),
        Hdr::Ok(h) => {
            let body = &avail[h.len..];
            match h.size {
                Some(size) if body.len() as u64 >= size => {
                    (Got::Full(&body[..size as usize]), None)
                }
                Some(size) => {
                    let total = (h.len as u64).saturating_add(size);
                    (Got::Part(body), need_window(bytes, at, total.min(cap)))
                }
                None => (Got::Part(body), None),
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Info, Chapters, Attachments
// ---------------------------------------------------------------------------------------

fn parse_info(payload: &[u8], facts: &mut ContainerFacts) {
    let mut scale = 1_000_000u64;
    let mut duration = None;
    for c in leaves(payload) {
        match c.id {
            ID_TIMESTAMP_SCALE => {
                if let Some(v) = uint(c.data).filter(|v| *v > 0) {
                    scale = v;
                }
            }
            ID_DURATION => duration = float(c.data),
            _ => {}
        }
    }
    let ms = duration.map(|d| d * scale as f64 / 1e6);
    if let Some(ms) = ms.filter(|ms| ms.is_finite() && (0.0..1e13).contains(ms)) {
        facts.duration_ms = Some(ms.round() as u64);
    }
}

fn has_ordered_edition(payload: &[u8]) -> bool {
    leaves(payload)
        .filter(|c| c.id == ID_EDITION_ENTRY)
        .any(|edition| {
            leaves(edition.data)
                .filter(|c| c.id == ID_EDITION_FLAG_ORDERED)
                .any(|c| uint(c.data).is_some_and(|v| v != 0))
        })
}

/// Fonts among the attachments visible in `body` (already-fetched bytes only):
/// `Some(true)` when one is a font, `Some(false)` when the whole element is in hand and
/// none is, `None` when it cannot tell.
fn attached_fonts(body: &[u8], complete: bool) -> Option<bool> {
    let mut seen = false;
    for file in leaves(body).filter(|c| c.id == ID_ATTACHED_FILE) {
        let mut name = None;
        let mut mime = None;
        for c in leaves(file.data) {
            match c.id {
                ID_FILE_NAME => name = Some(trim_nul(c.data)),
                ID_FILE_MIME_TYPE => mime = Some(trim_nul(c.data)),
                _ => {}
            }
        }
        if name.is_none() && mime.is_none() {
            continue;
        }
        seen = true;
        let font_mime = mime.is_some_and(|m| {
            ["font", "truetype", "opentype", "sfnt"]
                .iter()
                .any(|k| contains_ci(m, k.as_bytes()))
        });
        let font_name = name.is_some_and(|n| {
            [
                ".ttf", ".otf", ".ttc", ".otc", ".woff", ".woff2", ".pfb", ".fon",
            ]
            .iter()
            .any(|ext| {
                n.len() >= ext.len()
                    && n[n.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
            })
        });
        if font_mime || font_name {
            return Some(true);
        }
    }
    (complete && seen).then_some(false)
}

// ---------------------------------------------------------------------------------------
// Tracks
// ---------------------------------------------------------------------------------------

#[derive(Debug)]
struct TrackRec<'a> {
    number: u32,
    kind: u64,
    enabled: bool,
    default: bool,
    forced: bool,
    hearing_impaired: bool,
    commentary: bool,
    default_duration: Option<u64>,
    name: Option<String>,
    language: Option<String>,
    language_ietf: Option<String>,
    codec_id: &'a [u8],
    private: Option<&'a [u8]>,
    /// `ContentEncoding` (compression/encryption) applies to `CodecPrivate`.
    private_encoded: bool,
    /// Frame-level `ContentEncoding` (zlib, header stripping, or unsupported/encrypted).
    encoding: TrackEncoding,
    width: Option<u32>,
    height: Option<u32>,
    stereo_mode: u64,
    colour: Option<Colour>,
    bits_per_channel: Option<u8>,
    static_metadata: bool,
    channels: Option<u64>,
    dovi: Option<DoviConfig>,
    t35: bool,
}

impl Default for TrackRec<'_> {
    fn default() -> Self {
        Self {
            number: 0,
            kind: 0,
            enabled: true, // FlagEnabled default 1
            default: true, // FlagDefault default 1
            forced: false,
            hearing_impaired: false,
            commentary: false,
            default_duration: None,
            name: None,
            language: None,
            language_ietf: None,
            codec_id: b"",
            private: None,
            private_encoded: false,
            encoding: TrackEncoding::None,
            width: None,
            height: None,
            stereo_mode: 0,
            colour: None,
            bits_per_channel: None,
            static_metadata: false,
            channels: None,
            dovi: None,
            t35: false,
        }
    }
}

fn apply_tracks(payload: &[u8], full: bool, facts: &mut ContainerFacts) {
    let mut tracks = Vec::new();
    let mut children = Children::new(payload);
    let mut complete = full;
    for entry in children.by_ref().filter(|c| c.id == ID_TRACK_ENTRY) {
        if !entry.complete || tracks.len() == MAX_TRACKS {
            complete = false;
            break;
        }
        tracks.push(parse_track_entry(entry.data));
    }
    facts.tracks_complete = complete && children.clean();

    if let Some(main) = pick_main_video(&tracks) {
        apply_video(main, &tracks, facts);
    }
    let mut audio_ordinal = 0usize;
    for t in &tracks {
        if t.kind == TRACK_AUDIO {
            let ordinal = audio_ordinal;
            audio_ordinal += 1;
            if t.enabled {
                facts.audio_tracks.push(audio_track(t, ordinal));
            }
            continue;
        }
        if !t.enabled {
            continue;
        }
        if t.kind == TRACK_SUBTITLE
            && let Some(sub) = sub_track(t)
        {
            facts.sub_tracks.push(sub);
        }
    }
}

fn parse_track_entry(data: &[u8]) -> TrackRec<'_> {
    let mut t = TrackRec::default();
    for c in leaves(data) {
        match c.id {
            ID_TRACK_NUMBER => {
                t.number = uint(c.data)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0)
            }
            ID_TRACK_TYPE => t.kind = uint(c.data).unwrap_or(0),
            ID_FLAG_ENABLED => t.enabled = uint(c.data) != Some(0),
            ID_FLAG_DEFAULT => t.default = uint(c.data) != Some(0),
            ID_FLAG_FORCED => t.forced = uint(c.data).is_some_and(|v| v != 0),
            ID_FLAG_HEARING_IMPAIRED => t.hearing_impaired = uint(c.data).is_some_and(|v| v != 0),
            ID_FLAG_COMMENTARY => t.commentary = uint(c.data).is_some_and(|v| v != 0),
            ID_DEFAULT_DURATION => t.default_duration = uint(c.data),
            ID_NAME => t.name = text(c.data),
            ID_LANGUAGE => t.language = text(c.data),
            ID_LANGUAGE_IETF => t.language_ietf = text(c.data),
            ID_CODEC_ID => t.codec_id = trim_nul(c.data),
            ID_CODEC_PRIVATE => t.private = Some(c.data),
            ID_CONTENT_ENCODINGS => {
                t.private_encoded |= private_is_encoded(c.data);
                t.encoding = merge_track_encoding(
                    std::mem::take(&mut t.encoding),
                    parse_frame_encoding(c.data),
                );
            }
            ID_VIDEO => parse_video(c.data, &mut t),
            ID_AUDIO => {
                if let Some(ch) = leaves(c.data).find(|a| a.id == ID_CHANNELS) {
                    t.channels = uint(ch.data);
                }
            }
            ID_BLOCK_ADDITION_MAPPING => parse_block_mapping(c.data, &mut t),
            _ => {}
        }
    }
    t
}

fn parse_video(data: &[u8], t: &mut TrackRec<'_>) {
    for c in leaves(data) {
        match c.id {
            ID_PIXEL_WIDTH => {
                t.width = uint(c.data)
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|v| *v > 0)
            }
            ID_PIXEL_HEIGHT => {
                t.height = uint(c.data)
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|v| *v > 0)
            }
            ID_STEREO_MODE => t.stereo_mode = uint(c.data).unwrap_or(0),
            ID_COLOUR => parse_colour(c.data, t),
            _ => {}
        }
    }
}

fn parse_colour(data: &[u8], t: &mut TrackRec<'_>) {
    let mut colour = Colour::UNSPECIFIED;
    let mut described = false;
    for c in leaves(data) {
        let code = || uint(c.data).and_then(|v| u8::try_from(v).ok());
        match c.id {
            ID_MATRIX_COEFFICIENTS => {
                if let Some(v) = code() {
                    colour.matrix = v;
                    described = true;
                }
            }
            ID_TRANSFER_CHARACTERISTICS => {
                if let Some(v) = code() {
                    colour.transfer = v;
                    described = true;
                }
            }
            ID_PRIMARIES => {
                if let Some(v) = code() {
                    colour.primaries = v;
                    described = true;
                }
            }
            ID_BITS_PER_CHANNEL => t.bits_per_channel = code().filter(|v| *v > 0),
            ID_MAX_CLL | ID_MAX_FALL => t.static_metadata |= uint(c.data).is_some_and(|v| v > 0),
            ID_MASTERING_METADATA => {
                t.static_metadata |= leaves(c.data)
                    .filter(|m| m.id == ID_LUMINANCE_MAX)
                    .any(|m| float(m.data).is_some_and(|v| v > 0.0));
            }
            _ => {}
        }
    }
    if described {
        t.colour = Some(colour);
    }
}

fn parse_block_mapping(data: &[u8], t: &mut TrackRec<'_>) {
    let mut kind = None;
    let mut extra = None;
    for c in leaves(data) {
        match c.id {
            ID_BLOCK_ADD_ID_TYPE => kind = uint(c.data),
            ID_BLOCK_ADD_ID_EXTRA_DATA => extra = Some(c.data),
            _ => {}
        }
    }
    match kind {
        Some(BLOCK_ADD_DVCC | BLOCK_ADD_DVVC | BLOCK_ADD_DVWC) if t.dovi.is_none() => {
            t.dovi = extra.and_then(codec::parse_dovi);
        }
        Some(BLOCK_ADD_ITU_T_T35) => t.t35 = true,
        _ => {}
    }
}

/// A `ContentEncoding` that compresses or encrypts `CodecPrivate`
/// (`ContentEncodingScope` bit 2) makes the private bytes unreadable here.
fn private_is_encoded(data: &[u8]) -> bool {
    leaves(data)
        .filter(|c| c.id == ID_CONTENT_ENCODING)
        .any(|encoding| {
            let mut scope = 1;
            let mut transforms = false;
            for c in leaves(encoding.data) {
                match c.id {
                    ID_CONTENT_ENCODING_SCOPE => scope = uint(c.data).unwrap_or(1),
                    ID_CONTENT_COMPRESSION | ID_CONTENT_ENCRYPTION => transforms = true,
                    _ => {}
                }
            }
            transforms && scope & 2 != 0
        })
}

fn merge_track_encoding(prev: TrackEncoding, next: TrackEncoding) -> TrackEncoding {
    match (prev, next) {
        (TrackEncoding::None, other) | (other, TrackEncoding::None) => other,
        _ => TrackEncoding::Unsupported,
    }
}

fn parse_frame_encoding(data: &[u8]) -> TrackEncoding {
    let mut found = TrackEncoding::None;
    for encoding in leaves(data).filter(|c| c.id == ID_CONTENT_ENCODING) {
        let mut scope = 1u64;
        let mut enc_type = 0u64;
        let mut has_encryption = false;
        let mut comp_algo: Option<u64> = None;
        let mut comp_settings: Option<&[u8]> = None;
        for c in leaves(encoding.data) {
            match c.id {
                ID_CONTENT_ENCODING_SCOPE => scope = uint(c.data).unwrap_or(1),
                ID_CONTENT_ENCODING_TYPE => enc_type = uint(c.data).unwrap_or(0),
                ID_CONTENT_ENCRYPTION => has_encryption = true,
                ID_CONTENT_COMPRESSION => {
                    // Default algorithm in Matroska spec is 0 (zlib).
                    let mut algo = 0u64;
                    let mut settings: Option<&[u8]> = None;
                    for cc in leaves(c.data) {
                        match cc.id {
                            ID_CONTENT_COMP_ALGO => algo = uint(cc.data).unwrap_or(0),
                            ID_CONTENT_COMP_SETTINGS => settings = Some(cc.data),
                            _ => {}
                        }
                    }
                    comp_algo = Some(algo);
                    comp_settings = settings;
                }
                _ => {}
            }
        }
        if scope & 1 == 0 {
            continue;
        }
        let layer = if has_encryption || enc_type != 0 {
            TrackEncoding::Unsupported
        } else {
            match comp_algo {
                None => TrackEncoding::None,
                Some(0) => TrackEncoding::Zlib,
                Some(3) => match comp_settings {
                    Some(s) if s.len() <= 256 => TrackEncoding::HeaderStrip(s.to_vec()),
                    None => TrackEncoding::HeaderStrip(Vec::new()),
                    _ => TrackEncoding::Unsupported,
                },
                Some(_) => TrackEncoding::Unsupported,
            }
        };
        found = merge_track_encoding(found, layer);
    }
    found
}

/// The first enabled video track, preferring a recognised codec, then `FlagDefault`.
fn pick_main_video<'t, 'a>(tracks: &'t [TrackRec<'a>]) -> Option<&'t TrackRec<'a>> {
    let mut best: Option<(&TrackRec<'a>, (bool, bool))> = None;
    for t in tracks.iter().filter(|t| t.kind == TRACK_VIDEO && t.enabled) {
        let score = (video_codec(t).is_some(), t.default);
        if best.is_none_or(|(_, s)| score > s) {
            best = Some((t, score));
        }
    }
    best.map(|(t, _)| t)
}

fn video_codec(t: &TrackRec<'_>) -> Option<VideoCodec> {
    Some(match t.codec_id {
        b"V_MPEGH/ISO/HEVC" => VideoCodec::Hevc,
        b"V_MPEG4/ISO/AVC" => VideoCodec::Avc,
        b"V_AV1" => VideoCodec::Av1,
        b"V_VP9" => VideoCodec::Vp9,
        b"V_MPEG2" => VideoCodec::Mpeg2,
        // BITMAPINFOHEADER: biCompression FOURCC at byte 16.
        b"V_MS/VFW/FOURCC" => match t.private?.get(16..20)? {
            f if f.eq_ignore_ascii_case(b"WVC1")
                || f.eq_ignore_ascii_case(b"WMVA")
                || f.eq_ignore_ascii_case(b"WMV3") =>
            {
                VideoCodec::Vc1
            }
            f if f.eq_ignore_ascii_case(b"H264")
                || f.eq_ignore_ascii_case(b"AVC1")
                || f.eq_ignore_ascii_case(b"X264") =>
            {
                VideoCodec::Avc
            }
            _ => return None,
        },
        _ => return None,
    })
}

fn apply_video(main: &TrackRec<'_>, tracks: &[TrackRec<'_>], facts: &mut ContainerFacts) {
    let vcodec = video_codec(main);
    let private = main.private.filter(|_| !main.private_encoded);
    let cfg: VideoConfig = match (vcodec, private) {
        (Some(VideoCodec::Hevc), Some(p)) => codec::parse_hvcc(p),
        (Some(VideoCodec::Avc), Some(p)) if main.codec_id == b"V_MPEG4/ISO/AVC" => {
            codec::parse_avcc(p)
        }
        (Some(VideoCodec::Av1), Some(p)) => codec::parse_av1c(p),
        (Some(VideoCodec::Vp9), Some(p)) => codec::parse_vp9_private(p),
        _ => None,
    }
    .unwrap_or_default();
    facts.vcodec = vcodec;
    facts.width = main.width.or(cfg.width);
    facts.height = main.height.or(cfg.height);
    // The bitstream's own configuration beats container metadata, so a
    // mis-muxed BitsPerChannel can never hide 10-bit H.264 (Hi10P).
    facts.bit_depth = cfg.bit_depth.or(main.bits_per_channel).or(match vcodec {
        // MPEG-2 Video and VC-1 only code 8-bit samples.
        Some(VideoCodec::Mpeg2 | VideoCodec::Vc1) => Some(8),
        _ => None,
    });
    if let Some((num, den)) = main
        .default_duration
        .and_then(|ns| codec::frame_rate(1_000_000_000, u128::from(ns), 1))
    {
        facts.fps_num = Some(num);
        facts.fps_den = Some(den);
    }
    facts.stereo_3d = main.stereo_mode > 0;
    // Dual-track Dolby Vision (profile 7 with a separate enhancement-layer track): the
    // EL track's record (no base layer) describes the main video.
    let dovi = main.dovi.or_else(|| {
        tracks
            .iter()
            .filter(|t| t.kind == TRACK_VIDEO && !std::ptr::eq(*t, main))
            .find_map(|t| t.dovi.filter(|d| !d.bl_present))
    });
    let class = codec::classify_hdr(&HdrEvidence {
        container: main.colour,
        bitstream: cfg.colour,
        alt_transfer: cfg.alt_transfer,
        dovi,
        hdr10plus: main.t35 || cfg.hdr10plus,
        static_metadata: main.static_metadata || cfg.static_metadata,
        bit_depth: facts.bit_depth,
    });
    facts.hdr = class.hdr;
    facts.dv_profile = class.dv_profile;
    facts.dv_bl_compat = class.dv_bl_compat;
    facts.dv_has_el = class.dv_has_el;
    facts.hdr_evidence = class.evidence;
}

fn audio_track(t: &TrackRec<'_>, stream_index: usize) -> AudioTrack {
    let id = t.codec_id;
    // Matroska `Channels` defaults to 1; codec private data refines a missing element.
    let channels = t
        .channels
        .or_else(|| {
            let private = t.private.filter(|_| !t.private_encoded)?;
            match id {
                _ if id.starts_with(b"A_AAC") => codec::aac_channels(private).map(u64::from),
                b"A_OPUS" if private.starts_with(b"OpusHead") => {
                    private.get(9).map(|c| u64::from(*c))
                }
                _ => None,
            }
        })
        .unwrap_or(1);
    let channels = u8::try_from(channels).ok();
    let title = t.name.as_deref();
    let codec = match id {
        _ if id.starts_with(b"A_AAC") => AudioCodec::Aac,
        _ if id.starts_with(b"A_AC3") => AudioCodec::Ac3,
        b"A_EAC3" => AudioCodec::Eac3,
        // DTS Express is a low-bitrate lossy secondary codec, not DTS-HD MA.
        b"A_DTS/EXPRESS" => AudioCodec::Dts,
        b"A_DTS/LOSSLESS" => AudioCodec::DtsHd,
        // mkvmerge writes plain A_DTS for DTS-HD MA/HRA as well; its name and channel
        // count (cores stop at 5.1/6.1) are the only header-level evidence.
        b"A_DTS" if title.is_some_and(names_dts_hd) || channels.is_some_and(|c| c > 6) => {
            AudioCodec::DtsHd
        }
        b"A_DTS" => AudioCodec::Dts,
        b"A_TRUEHD" | b"A_MLP" => AudioCodec::TrueHd,
        _ if id.starts_with(b"A_PCM") => AudioCodec::Pcm,
        b"A_FLAC" => AudioCodec::Flac,
        b"A_OPUS" => AudioCodec::Opus,
        b"A_MPEG/L3" => AudioCodec::Mp3,
        b"A_VORBIS" => AudioCodec::Vorbis,
        _ => AudioCodec::Other,
    };
    AudioTrack {
        track_idx: t.number,
        stream_index: Some(stream_index),
        codec,
        channels,
        lang: track_lang(t),
        title: t.name.clone(),
        is_default: t.default,
        is_commentary: t.commentary || title.is_some_and(names_commentary),
    }
}

fn sub_track(t: &TrackRec<'_>) -> Option<SubTrack> {
    let (codec, captions) = match t.codec_id {
        b"S_TEXT/ASS" | b"S_TEXT/SSA" | b"S_ASS" | b"S_SSA" => (SubCodec::Ass, false),
        b"S_TEXT/UTF8" | b"S_TEXT/ASCII" => (SubCodec::Srt, false),
        b"S_HDMV/PGS" => (SubCodec::Pgs, false),
        b"S_VOBSUB" => (SubCodec::Vobsub, false),
        b"S_TEXT/WEBVTT" | b"D_WEBVTT/SUBTITLES" => (SubCodec::Webvtt, false),
        // WebM "captions" kind: transcription for the deaf and hard of hearing.
        b"D_WEBVTT/CAPTIONS" => (SubCodec::Webvtt, true),
        b"D_WEBVTT/METADATA" => return None,
        _ => (SubCodec::Other, false),
    };
    let title = t.name.as_deref();
    Some(SubTrack {
        track_idx: t.number,
        codec,
        lang: track_lang(t),
        title: t.name.clone(),
        is_default: t.default,
        is_forced: t.forced || title.is_some_and(names_forced),
        is_sdh: t.hearing_impaired || captions || title.is_some_and(names_sdh),
    })
}

/// `LanguageIETF` when present, else `Language`; `und` and absence are undetermined
/// (real anime files omit `Language` on Japanese tracks, so the spec's `eng` default
/// would lie).
fn track_lang(t: &TrackRec<'_>) -> Option<String> {
    [t.language_ietf.as_deref(), t.language.as_deref()]
        .into_iter()
        .flatten()
        .find(|lang| !lang.eq_ignore_ascii_case("und"))
        .map(str::to_owned)
}

// ---------------------------------------------------------------------------------------
// Title heuristics (shared with `mp4`)
// ---------------------------------------------------------------------------------------

/// A title naming a commentary track (English plus common European/Japanese forms).
pub(crate) fn names_commentary(title: &str) -> bool {
    [
        "commentary",
        "commentaire",
        "kommentar",
        "comentario",
        "commento",
        "コメンタリー",
    ]
    .iter()
    .any(|k| contains_ci(title.as_bytes(), k.as_bytes()))
}

/// A title naming forced subtitles: "Forced", or a signs/songs-only track ("Signs &
/// Songs"). A full track that merely mentions songs ("Full Subs + Songs", "Dialogue &
/// Songs") is not forced.
pub(super) fn names_forced(title: &str) -> bool {
    has_word(title, "forced")
        || ((has_word(title, "signs") || has_word(title, "songs"))
            && !["full", "dialogue", "dialog"]
                .iter()
                .any(|w| has_word(title, w)))
}

/// A title naming SDH / closed captions / hearing impaired.
pub(super) fn names_sdh(title: &str) -> bool {
    has_word(title, "sdh")
        || has_word(title, "cc")
        || has_word(title, "deaf")
        || ["hearing impaired", "hearing-impaired", "hard of hearing"]
            .iter()
            .any(|k| contains_ci(title.as_bytes(), k.as_bytes()))
}

fn names_dts_hd(title: &str) -> bool {
    ["dts-hd", "dts hd", "dts:x", "dts-x", "dtsx", "master audio"]
        .iter()
        .any(|k| contains_ci(title.as_bytes(), k.as_bytes()))
        || has_word(title, "ma")
        || has_word(title, "hra")
}

fn contains_ci(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && hay
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
}

fn has_word(hay: &str, word: &str) -> bool {
    hay.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w.eq_ignore_ascii_case(word))
}

// ---------------------------------------------------------------------------------------
// EBML primitives
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Header {
    id: u32,
    /// `None` for the reserved all-ones "unknown size".
    size: Option<u64>,
    len: usize,
}

enum Hdr {
    Ok(Header),
    /// More bytes are needed to decode the header.
    Short,
    /// Not a valid EBML element header.
    Bad,
}

fn read_header(b: &[u8]) -> Hdr {
    let Some(&first) = b.first() else {
        return Hdr::Short;
    };
    // Most leaf elements use a one-byte ID and size. Keep that case out of
    // the variable-width decoder without changing unknown-size handling.
    if first & 0x80 != 0
        && let Some(&size @ 0x80..=0xff) = b.get(1)
    {
        return Hdr::Ok(Header {
            id: u32::from(first),
            size: (size != 0xff).then_some(u64::from(size & 0x7f)),
            len: 2,
        });
    }
    let id_len = first.leading_zeros() as usize + 1;
    if id_len > 4 {
        return Hdr::Bad;
    }
    let Some(&size_first) = b.get(id_len) else {
        return Hdr::Short;
    };
    let size_len = size_first.leading_zeros() as usize + 1;
    if size_len > 8 {
        return Hdr::Bad;
    }
    let Some(raw) = b.get(..id_len + size_len) else {
        return Hdr::Short;
    };
    let id = raw[..id_len]
        .iter()
        .fold(0u32, |v, x| (v << 8) | u32::from(*x));
    let mask = (1u64 << (7 * size_len)) - 1;
    let size = read_uint(&raw[id_len..]) & mask;
    Hdr::Ok(Header {
        id,
        size: (size != mask).then_some(size),
        len: id_len + size_len,
    })
}

#[derive(Clone, Copy)]
struct Child<'a> {
    id: u32,
    data: &'a [u8],
    complete: bool,
}

/// Children of a master element's payload, in order. A child that runs past the payload
/// (or has an unknown size) is yielded truncated with `complete == false`, and ends the
/// iteration; so does an undecodable header.
struct Children<'a> {
    data: &'a [u8],
    pos: usize,
    budget: u32,
    clean: bool,
}

impl<'a> Children<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self::with_budget(data, MAX_CHILDREN)
    }

    /// Children with a custom element budget (a `Cues` index can hold many thousands of
    /// `CuePoint`s; every other master stays under [`MAX_CHILDREN`]).
    fn with_budget(data: &'a [u8], budget: u32) -> Self {
        Self {
            data,
            pos: 0,
            budget,
            clean: true,
        }
    }

    /// Every byte of the payload was consumed by complete children.
    fn clean(&self) -> bool {
        self.clean && self.pos >= self.data.len()
    }
}

impl<'a> Iterator for Children<'a> {
    type Item = Child<'a>;

    fn next(&mut self) -> Option<Child<'a>> {
        let rest = self.data.get(self.pos..).filter(|r| !r.is_empty())?;
        if self.budget == 0 {
            self.clean = false;
            return None;
        }
        self.budget -= 1;
        let Hdr::Ok(h) = read_header(rest) else {
            self.clean = false;
            self.pos = self.data.len();
            return None;
        };
        let body = &rest[h.len..];
        match h.size {
            Some(size) if body.len() as u64 >= size => {
                self.pos += h.len + size as usize;
                Some(Child {
                    id: h.id,
                    data: &body[..size as usize],
                    complete: true,
                })
            }
            _ => {
                self.clean = false;
                self.pos = self.data.len();
                Some(Child {
                    id: h.id,
                    data: body,
                    complete: false,
                })
            }
        }
    }
}

/// Children whose values can be trusted (complete), plus a truncated last master whose
/// own complete children are still readable.
fn leaves(data: &[u8]) -> impl Iterator<Item = Child<'_>> {
    Children::new(data).filter(|c| c.complete || is_master(c.id))
}

/// Masters scanned even when truncated (their leading children may be complete).
fn is_master(id: u32) -> bool {
    matches!(
        id,
        ID_SEEK | ID_EDITION_ENTRY | ID_ATTACHED_FILE | ID_TRACK_ENTRY
    )
}

fn uint(b: &[u8]) -> Option<u64> {
    (1..=8).contains(&b.len()).then(|| read_uint(b))
}

fn read_uint(b: &[u8]) -> u64 {
    match b {
        &[a] => u64::from(a),
        &[a, b] => u64::from(u16::from_be_bytes([a, b])),
        &[a, b, c, d] => u64::from(u32::from_be_bytes([a, b, c, d])),
        b if b.len() == 8 => u64::from_be_bytes(b.try_into().expect("eight bytes")),
        b => b.iter().fold(0, |v, &x| (v << 8) | u64::from(x)),
    }
}

fn float(b: &[u8]) -> Option<f64> {
    let v = match b.len() {
        4 => f64::from(f32::from_be_bytes(b.try_into().ok()?)),
        8 => f64::from_be_bytes(b.try_into().ok()?),
        _ => return None,
    };
    v.is_finite().then_some(v)
}

fn trim_nul(b: &[u8]) -> &[u8] {
    let end = b.iter().rposition(|x| *x != 0).map_or(0, |i| i + 1);
    &b[..end]
}

/// Lossy UTF-8, trimmed, capped at 256 characters; empty is `None`.
fn text(b: &[u8]) -> Option<String> {
    let lossy = String::from_utf8_lossy(trim_nul(b));
    let trimmed = lossy.trim();
    (!trimmed.is_empty()).then(|| trimmed.chars().take(MAX_TEXT_CHARS).collect())
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) use tests::local_fixture;

#[cfg(test)]
mod tests {
    use super::super::codec::tests::{X265_HDR10_HVCC, crafted_hevc_sps, hex, hvcc_with_sps};
    use super::super::model::HdrFormat;
    use super::*;

    // ----- EBML writer -----------------------------------------------------------------

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn local_fixture(cues: bool) -> Vec<u8> {
        let mut children = vec![
            info(90_000.0),
            tracks(&[aac(1)]),
            el(ID_CLUSTER, &vec![0; 1 << 20]),
        ];
        if cues {
            children.push(master(ID_CUES, &[master(0xBB, &[uint_el(0xB3, 0)])]));
        }
        children.push(el(0xEC, &vec![0; 256 * 1024]));
        [ebml_header("matroska"), master(ID_SEGMENT, &children)].concat()
    }

    fn id_bytes(id: u32) -> Vec<u8> {
        let b = id.to_be_bytes();
        let skip = b.iter().position(|x| *x != 0).unwrap_or(3);
        b[skip..].to_vec()
    }

    fn size_vint(n: u64) -> Vec<u8> {
        for len in 1..=8u32 {
            let max = (1u64 << (7 * len)) - 1;
            if n < max {
                let v = n | (1u64 << (7 * len));
                return v.to_be_bytes()[8 - len as usize..].to_vec();
            }
        }
        panic!("size too large");
    }

    fn el(id: u32, payload: &[u8]) -> Vec<u8> {
        [
            id_bytes(id),
            size_vint(payload.len() as u64),
            payload.to_vec(),
        ]
        .concat()
    }

    /// A header declaring `declared` payload bytes; only the header is materialised.
    fn header_only(id: u32, declared: u64) -> Vec<u8> {
        [id_bytes(id), size_vint(declared)].concat()
    }

    fn master(id: u32, children: &[Vec<u8>]) -> Vec<u8> {
        el(id, &children.concat())
    }

    fn uint_el(id: u32, v: u64) -> Vec<u8> {
        let b = v.to_be_bytes();
        let skip = b.iter().position(|x| *x != 0).unwrap_or(7);
        el(id, &b[skip..])
    }

    fn uint8_el(id: u32, v: u64) -> Vec<u8> {
        el(id, &v.to_be_bytes())
    }

    fn str_el(id: u32, s: &str) -> Vec<u8> {
        el(id, s.as_bytes())
    }

    fn f64_el(id: u32, v: f64) -> Vec<u8> {
        el(id, &v.to_be_bytes())
    }

    fn ebml_header(doctype: &str) -> Vec<u8> {
        master(
            ID_EBML,
            &[
                uint_el(0x4286, 1),
                uint_el(0x42F7, 1),
                uint_el(0x42F2, 4),
                uint_el(0x42F3, 8),
                str_el(ID_DOCTYPE, doctype),
                uint_el(0x4287, 4),
                uint_el(0x4285, 2),
            ],
        )
    }

    fn seekhead(entries: &[(u32, u64)]) -> Vec<u8> {
        let seeks: Vec<Vec<u8>> = entries
            .iter()
            .map(|(id, pos)| {
                master(
                    ID_SEEK,
                    &[
                        el(ID_SEEK_ID, &id_bytes(*id)),
                        uint8_el(ID_SEEK_POSITION, *pos),
                    ],
                )
            })
            .collect();
        master(ID_SEEKHEAD, &seeks)
    }

    fn info(duration_ms: f64) -> Vec<u8> {
        master(
            ID_INFO,
            &[
                uint_el(ID_TIMESTAMP_SCALE, 1_000_000),
                f64_el(ID_DURATION, duration_ms),
                str_el(0x4D80, "test"),
            ],
        )
    }

    #[derive(Clone, Default)]
    struct T {
        number: u64,
        kind: u64,
        codec: &'static str,
        private: Option<Vec<u8>>,
        name: Option<&'static str>,
        lang: Option<&'static str>,
        ietf: Option<&'static str>,
        default: Option<u64>,
        forced: bool,
        hi: bool,
        commentary: bool,
        channels: Option<u64>,
        default_duration: Option<u64>,
        size: Option<(u64, u64)>,
        colour: Option<Vec<Vec<u8>>>,
        mappings: Vec<(u64, Vec<u8>)>,
        stereo: Option<u64>,
    }

    fn track(t: &T) -> Vec<u8> {
        let mut c = vec![
            uint_el(ID_TRACK_NUMBER, t.number),
            uint_el(0x73C5, 1000 + t.number),
            uint_el(ID_TRACK_TYPE, t.kind),
            str_el(ID_CODEC_ID, t.codec),
        ];
        if let Some(p) = &t.private {
            c.push(el(ID_CODEC_PRIVATE, p));
        }
        if let Some(n) = t.name {
            c.push(str_el(ID_NAME, n));
        }
        if let Some(l) = t.lang {
            c.push(str_el(ID_LANGUAGE, l));
        }
        if let Some(l) = t.ietf {
            c.push(str_el(ID_LANGUAGE_IETF, l));
        }
        if let Some(d) = t.default {
            c.push(uint_el(ID_FLAG_DEFAULT, d));
        }
        if t.forced {
            c.push(uint_el(ID_FLAG_FORCED, 1));
        }
        if t.hi {
            c.push(uint_el(ID_FLAG_HEARING_IMPAIRED, 1));
        }
        if t.commentary {
            c.push(uint_el(ID_FLAG_COMMENTARY, 1));
        }
        if let Some(d) = t.default_duration {
            c.push(uint_el(ID_DEFAULT_DURATION, d));
        }
        if let Some(ch) = t.channels {
            c.push(master(
                ID_AUDIO,
                &[f64_el(0xB5, 48000.0), uint_el(ID_CHANNELS, ch)],
            ));
        }
        if t.kind == TRACK_VIDEO {
            let (w, h) = t.size.unwrap_or((3840, 2160));
            let mut v = vec![uint_el(ID_PIXEL_WIDTH, w), uint_el(ID_PIXEL_HEIGHT, h)];
            if let Some(s) = t.stereo {
                v.push(uint_el(ID_STEREO_MODE, s));
            }
            if let Some(colour) = &t.colour {
                v.push(master(ID_COLOUR, colour));
            }
            c.push(master(ID_VIDEO, &v));
        }
        for (kind, extra) in &t.mappings {
            c.push(master(
                ID_BLOCK_ADDITION_MAPPING,
                &[
                    uint_el(0x41F0, 4),
                    uint_el(ID_BLOCK_ADD_ID_TYPE, *kind),
                    el(ID_BLOCK_ADD_ID_EXTRA_DATA, extra),
                ],
            ));
        }
        master(ID_TRACK_ENTRY, &c)
    }

    fn tracks(ts: &[T]) -> Vec<u8> {
        master(ID_TRACKS, &ts.iter().map(track).collect::<Vec<_>>())
    }

    fn chapters(ordered: bool) -> Vec<u8> {
        let atom = master(
            0xB6,
            &[
                uint_el(0x73C4, 7),
                uint_el(0x91, 0),
                master(0x80, &[str_el(0x85, "Opening")]),
            ],
        );
        master(
            ID_CHAPTERS,
            &[master(
                ID_EDITION_ENTRY,
                &[
                    uint_el(0x45BC, 99),
                    uint_el(ID_EDITION_FLAG_ORDERED, u64::from(ordered)),
                    atom,
                ],
            )],
        )
    }

    /// Lay out `children` after a SeekHead that indexes the ones named in `index`
    /// (`(id, child_number)`), plus extra raw `(id, relative_pos)` entries.
    fn segment(children: &[Vec<u8>], index: &[(u32, usize)], extra: &[(u32, u64)]) -> Vec<u8> {
        let count = index.len() + extra.len();
        let probe: Vec<(u32, u64)> = index
            .iter()
            .map(|(id, _)| (*id, 0))
            .chain(extra.iter().copied())
            .collect();
        let sh_len = if count > 0 {
            seekhead(&probe).len() as u64
        } else {
            0
        };
        let mut offsets = Vec::new();
        let mut at = sh_len;
        for c in children {
            offsets.push(at);
            at += c.len() as u64;
        }
        let mut entries: Vec<(u32, u64)> = index.iter().map(|(id, i)| (*id, offsets[*i])).collect();
        entries.extend(extra.iter().copied());
        let mut payload = if count > 0 {
            seekhead(&entries)
        } else {
            Vec::new()
        };
        for c in children {
            payload.extend_from_slice(c);
        }
        payload
    }

    fn file(seg_payload: &[u8], cluster: bool) -> Vec<u8> {
        let mut payload = seg_payload.to_vec();
        if cluster {
            payload.extend(master(
                ID_CLUSTER,
                &[uint_el(0xE7, 0), el(0xA3, &[0x81, 0, 0, 0x80, 1, 2, 3])],
            ));
        }
        [ebml_header("matroska"), el(ID_SEGMENT, &payload)].concat()
    }

    fn seg_data_of(file: &[u8]) -> u64 {
        let at = ebml_header("matroska").len();
        let Hdr::Ok(h) = read_header(&file[at..]) else {
            panic!("segment header")
        };
        (at + h.len) as u64
    }

    fn sparse(file: &[u8]) -> SparseBytes {
        let mut b = SparseBytes::new(Some(file.len() as u64));
        b.insert(0, file[..file.len().min(65536)].to_vec());
        b
    }

    fn done(step: Step) -> ContainerFacts {
        match step {
            Step::Done(f) => f,
            other => panic!("expected Done, got {other:?}"),
        }
    }

    fn hevc(private: Vec<u8>) -> T {
        T {
            number: 1,
            kind: TRACK_VIDEO,
            codec: "V_MPEGH/ISO/HEVC",
            private: Some(private),
            default_duration: Some(41_708_333),
            ..T::default()
        }
    }

    fn aac(number: u64) -> T {
        T {
            number,
            kind: TRACK_AUDIO,
            codec: "A_AAC",
            channels: Some(2),
            lang: Some("jpn"),
            ..T::default()
        }
    }

    fn simple(ts: &[T]) -> ContainerFacts {
        let f = file(
            &segment(
                &[info(1_440_000.0), tracks(ts)],
                &[(ID_INFO, 0), (ID_TRACKS, 1)],
                &[(ID_CUES, 9_000_000)],
            ),
            true,
        );
        done(parse_mkv(&sparse(&f)))
    }

    fn colour(transfer: u64, primaries: u64) -> Vec<Vec<u8>> {
        vec![
            uint_el(ID_MATRIX_COEFFICIENTS, 9),
            uint_el(ID_BITS_PER_CHANNEL, 10),
            uint_el(ID_TRANSFER_CHARACTERISTICS, transfer),
            uint_el(ID_PRIMARIES, primaries),
            uint_el(ID_MAX_CLL, 1000),
            uint_el(ID_MAX_FALL, 400),
        ]
    }

    fn dovi(profile: u8, level: u8, rpu: bool, el_: bool, bl: bool, compat: u8) -> Vec<u8> {
        let mut rec = vec![
            1,
            0,
            (profile << 1) | (level >> 5),
            ((level & 31) << 3) | (u8::from(rpu) << 2) | (u8::from(el_) << 1) | u8::from(bl),
            compat << 4,
        ];
        rec.resize(24, 0);
        rec
    }

    // ----- tests -----------------------------------------------------------------------

    #[test]
    fn hdr10_with_and_without_matroska_colour() {
        let sps = crafted_hevc_sps(9, 16, 9);
        let with = simple(&[
            T {
                colour: Some(colour(16, 9)),
                ..hevc(hvcc_with_sps(&sps, &[]))
            },
            aac(2),
        ]);
        assert_eq!(
            (with.hdr, with.hdr_evidence, with.bit_depth),
            (HdrFormat::Hdr10, true, Some(10))
        );
        let without = simple(&[hevc(hvcc_with_sps(&sps, &[])), aac(2)]);
        assert_eq!(
            (without.hdr, without.hdr_evidence, without.bit_depth),
            (HdrFormat::Hdr10, true, Some(10))
        );
        assert_eq!(without.vcodec, Some(VideoCodec::Hevc));
        assert_eq!((without.width, without.height), (Some(3840), Some(2160)));
        assert_eq!(
            (without.fps_num, without.fps_den),
            (Some(24000), Some(1001))
        );
        assert_eq!(without.duration_ms, Some(1_440_000));
        // The real x265 HDR10 hvcC, Colour omitted.
        let real = simple(&[hevc(hex(X265_HDR10_HVCC))]);
        assert_eq!((real.hdr, real.bit_depth), (HdrFormat::Hdr10, Some(10)));
    }

    #[test]
    fn hlg_and_sdr_from_vui_alone() {
        let hlg = simple(&[hevc(hvcc_with_sps(&crafted_hevc_sps(9, 18, 9), &[]))]);
        assert_eq!((hlg.hdr, hlg.hdr_evidence), (HdrFormat::Hlg, true));
        let sdr = simple(&[hevc(hvcc_with_sps(&crafted_hevc_sps(1, 1, 1), &[]))]);
        assert_eq!((sdr.hdr, sdr.hdr_evidence), (HdrFormat::Sdr, true));
        let unknown = simple(&[hevc(hvcc_with_sps(&crafted_hevc_sps(2, 2, 2), &[]))]);
        assert_eq!(
            (unknown.hdr, unknown.hdr_evidence),
            (HdrFormat::Sdr, false),
            "unspecified VUI is unknown"
        );
    }

    #[test]
    fn dolby_vision_block_addition_mappings() {
        let base = hvcc_with_sps(&crafted_hevc_sps(9, 16, 9), &[]);
        let dv = |kind: u64, rec: Vec<u8>| {
            simple(&[T {
                mappings: vec![(kind, rec)],
                ..hevc(base.clone())
            }])
        };
        let p5 = dv(BLOCK_ADD_DVCC, dovi(5, 6, true, false, true, 0));
        assert_eq!(
            (p5.hdr, p5.dv_profile, p5.dv_bl_compat, p5.dv_has_el),
            (HdrFormat::Dv, Some(5), Some(0), false)
        );
        let p7 = dv(BLOCK_ADD_DVCC, dovi(7, 6, true, true, true, 6));
        assert_eq!(
            (p7.hdr, p7.dv_profile, p7.dv_bl_compat, p7.dv_has_el),
            (HdrFormat::DvHdr10, Some(7), Some(6), true)
        );
        let p81 = dv(BLOCK_ADD_DVVC, dovi(8, 6, true, false, true, 1));
        assert_eq!(
            (p81.hdr, p81.dv_profile, p81.dv_bl_compat),
            (HdrFormat::DvHdr10, Some(8), Some(1))
        );
        let p84 = dv(BLOCK_ADD_DVVC, dovi(8, 9, true, false, true, 4));
        assert_eq!((p84.hdr, p84.dv_bl_compat), (HdrFormat::Dv, Some(4)));
        let hdr10plus = dv(BLOCK_ADD_ITU_T_T35, Vec::new());
        assert_eq!(hdr10plus.hdr, HdrFormat::Hdr10Plus);
        let t35_over_sdr = simple(&[T {
            mappings: vec![(BLOCK_ADD_ITU_T_T35, Vec::new())],
            ..hevc(hvcc_with_sps(&crafted_hevc_sps(1, 1, 1), &[]))
        }]);
        assert_eq!(t35_over_sdr.hdr, HdrFormat::Sdr, "T.35 counts only over PQ");
        // Dual-track profile 7: the EL track (no base layer) carries the record.
        let el_track = T {
            number: 2,
            default: Some(0),
            mappings: vec![(BLOCK_ADD_DVCC, dovi(7, 6, true, true, false, 6))],
            ..hevc(base.clone())
        };
        let dual = simple(&[hevc(base.clone()), el_track]);
        assert_eq!(
            (dual.hdr, dual.dv_profile, dual.dv_has_el),
            (HdrFormat::DvHdr10, Some(7), true)
        );
    }

    fn avc_track(rec: Vec<u8>) -> T {
        T {
            number: 1,
            kind: TRACK_VIDEO,
            codec: "V_MPEG4/ISO/AVC",
            private: Some(rec),
            size: Some((640, 360)),
            default_duration: Some(40_000_000),
            ..T::default()
        }
    }

    #[test]
    fn avc_hi10p_and_8bit() {
        use super::super::codec::tests::{X264_HI10P_AVCC, X264_HIGH_AVCC};
        let hi10 = simple(&[avc_track(hex(X264_HI10P_AVCC))]);
        assert_eq!(
            (hi10.vcodec, hi10.bit_depth, hi10.fps_num, hi10.fps_den),
            (Some(VideoCodec::Avc), Some(10), Some(25), Some(1))
        );
        assert!(
            !hi10.hdr_evidence,
            "10-bit without colour description is unknown"
        );
        let high = simple(&[avc_track(hex(X264_HIGH_AVCC))]);
        assert_eq!(
            (high.bit_depth, high.hdr, high.hdr_evidence),
            (Some(8), HdrFormat::Sdr, true)
        );
    }

    /// The One Pace layout: 11.35 MB of fonts at 45,041 and Chapters at 11,399,797.
    /// Only sparse windows are built; the attachment payload never exists in memory.
    #[test]
    fn attachments_are_jumped_and_chapters_fetched() {
        const ATTACH_AT: u64 = 45_041;
        const ATTACH_SIZE: u64 = 11_350_000;
        const CHAPTERS_AT: u64 = 11_399_797;
        const TOTAL: u64 = 1_400_000_000;
        let ebml = ebml_header("matroska");
        let seg_header_len = 4 + 8;
        let seg_data = ebml.len() as u64 + seg_header_len;
        let mut first = ebml.clone();
        first.extend(id_bytes(ID_SEGMENT));
        first.extend(((TOTAL - seg_data) | (1u64 << 56)).to_be_bytes());
        let ts = tracks(&[
            hevc(hvcc_with_sps(&crafted_hevc_sps(9, 16, 9), &[])),
            aac(2),
            T {
                number: 3,
                kind: TRACK_SUBTITLE,
                codec: "S_TEXT/ASS",
                name: Some("Full Subtitles"),
                lang: Some("eng"),
                ..T::default()
            },
            T {
                number: 4,
                kind: TRACK_SUBTITLE,
                codec: "S_TEXT/ASS",
                name: Some("Signs & Songs"),
                lang: Some("eng"),
                default: Some(0),
                ..T::default()
            },
        ]);
        let entries = |info_rel: u64, tracks_rel: u64| {
            seekhead(&[
                (ID_INFO, info_rel),
                (ID_TRACKS, tracks_rel),
                (ID_ATTACHMENTS, ATTACH_AT - seg_data),
                (ID_CHAPTERS, CHAPTERS_AT - seg_data),
                (ID_CUES, TOTAL - 900_000 - seg_data),
            ])
        };
        let sh_len = entries(0, 0).len() as u64;
        let void = el(ID_VOID, &[0u8; 100]);
        let info_rel = sh_len + void.len() as u64;
        let inf = info(2_700_000.0);
        let tracks_rel = info_rel + inf.len() as u64;
        first.extend(entries(info_rel, tracks_rel));
        first.extend(&void);
        first.extend(&inf);
        first.extend(&ts);
        // Void up to the attachments: 1-byte ID + 3-byte size header.
        let filler = ATTACH_AT as usize - first.len() - 4;
        first.extend(header_only(ID_VOID, filler as u64));
        first.resize(ATTACH_AT as usize, 0);
        first.extend(header_only(ID_ATTACHMENTS, ATTACH_SIZE));
        let file_head = [
            str_el(ID_FILE_NAME, "Roboto-Bold.ttf"),
            str_el(ID_FILE_MIME_TYPE, "application/x-truetype-font"),
            header_only(0x465C, 412_000),
        ]
        .concat();
        first.extend(header_only(
            ID_ATTACHED_FILE,
            file_head.len() as u64 + 412_000 + 10,
        ));
        first.extend(file_head);
        first.resize(65_536, 0x5A);

        let mut bytes = SparseBytes::new(Some(TOTAL));
        bytes.insert(0, first);
        let step = parse_mkv(&bytes);
        let Step::Need { offset, len } = step else {
            panic!("expected Need, got {step:?}")
        };
        assert_eq!(offset, CHAPTERS_AT, "the only hop is the Chapters element");
        assert!(len <= PROBE_WINDOW);

        bytes.insert(CHAPTERS_AT, chapters(true));
        let facts = done(parse_mkv(&bytes));
        assert!(facts.has_font_attachments);
        assert_eq!(facts.attachment_bytes, ATTACH_SIZE);
        assert!(facts.has_ordered_chapters);
        assert_eq!(facts.cues, CuesState::Present);
        assert!(facts.tracks_complete);
        assert_eq!(facts.duration_ms, Some(2_700_000));
        assert_eq!(facts.size_bytes, Some(TOTAL));
        let signs = &facts.sub_tracks[1];
        assert!(signs.is_forced && !facts.sub_tracks[0].is_forced);
        assert_eq!(bytes.buffered_bytes(), 65_536 + chapters(true).len() as u64);
    }

    #[test]
    fn hash_tail_is_not_read_through_attachments() {
        let attachment = el(ID_ATTACHMENTS, &[0; 65_536]);
        let f = file(
            &segment(
                &[info(1.0), tracks(&[aac(1)]), attachment],
                &[(ID_ATTACHMENTS, 2)],
                &[],
            ),
            true,
        );
        let bytes = sparse(&f);
        let (step, tail_clear) = probe_step(&bytes, Some(f.len() as u64 - FIRST_WINDOW));
        assert!(!tail_clear);
        assert!(matches!(step, Step::Done(facts) if facts.attachment_bytes == 65_536));
    }

    #[test]
    fn chapters_larger_than_the_probe_are_fetched_exactly() {
        let big_name = "x".repeat(200);
        let mut atoms = Vec::new();
        for i in 0..400u64 {
            atoms.push(master(
                0xB6,
                &[
                    uint_el(0x73C4, i + 1),
                    uint_el(0x91, i * 1000),
                    master(0x80, &[str_el(0x85, &big_name)]),
                ],
            ));
        }
        atoms.push(uint_el(ID_EDITION_FLAG_ORDERED, 1)); // flag written after the atoms
        let ch = master(ID_CHAPTERS, &[master(ID_EDITION_ENTRY, &atoms)]);
        assert!(ch.len() > 65_536);
        let at = 5_000_000u64;
        let f = file(
            &segment(
                &[info(1000.0), tracks(&[aac(1)])],
                &[(ID_INFO, 0), (ID_TRACKS, 1)],
                &[(ID_CHAPTERS, at), (ID_CUES, at + 1)],
            ),
            true,
        );
        let mut bytes = sparse(&f);
        bytes.total_size = Some(50_000_000);
        let chapters_at = seg_data_of(&f) + at;
        let Step::Need { offset, len } = parse_mkv(&bytes) else {
            panic!()
        };
        assert_eq!((offset, len), (chapters_at, PROBE_WINDOW));
        bytes.insert(chapters_at, ch[..65_536].to_vec());
        let Step::Need { offset, len } = parse_mkv(&bytes) else {
            panic!()
        };
        assert_eq!(
            (offset, len),
            (chapters_at, ch.len() as u64),
            "header + size exactly"
        );
        bytes.insert(chapters_at, ch.clone());
        assert!(done(parse_mkv(&bytes)).has_ordered_chapters);
    }

    #[test]
    fn cues_states() {
        let present = simple(&[aac(1)]);
        assert_eq!(present.cues, CuesState::Present);
        let absent_file = file(
            &segment(
                &[info(1.0), tracks(&[aac(1)])],
                &[(ID_INFO, 0), (ID_TRACKS, 1)],
                &[],
            ),
            true,
        );
        assert_eq!(
            done(parse_mkv(&sparse(&absent_file))).cues,
            CuesState::Absent
        );
        let no_seekhead = file(&segment(&[info(1.0), tracks(&[aac(1)])], &[], &[]), true);
        let facts = done(parse_mkv(&sparse(&no_seekhead)));
        assert_eq!(
            (facts.cues, facts.duration_ms, facts.audio_tracks.len()),
            (CuesState::Unknown, Some(1), 1)
        );
        // A top-level Cues header seen before the first Cluster counts.
        let cues_first = file(
            &segment(
                &[
                    info(1.0),
                    tracks(&[aac(1)]),
                    master(ID_CUES, &[master(0xBB, &[uint_el(0xB3, 0)])]),
                ],
                &[],
                &[],
            ),
            true,
        );
        assert_eq!(
            done(parse_mkv(&sparse(&cues_first))).cues,
            CuesState::Present
        );
    }

    #[test]
    fn nested_seekhead_is_followed_once() {
        for nested_has_cues in [true, false] {
            let nested_rel = 20_000_000u64;
            let f = file(
                &segment(
                    &[info(1.0), tracks(&[aac(1)])],
                    &[(ID_INFO, 0), (ID_TRACKS, 1)],
                    &[(ID_SEEKHEAD, nested_rel)],
                ),
                true,
            );
            let mut bytes = sparse(&f);
            bytes.total_size = Some(40_000_000);
            let seg_data = seg_data_of(&f);
            let partial = parse_mkv_partial(&bytes).unwrap();
            assert_eq!(partial.cues, CuesState::Unknown, "nested SeekHead unread");
            let Step::Need { offset, .. } = parse_mkv(&bytes) else {
                panic!()
            };
            assert_eq!(offset, seg_data + nested_rel);
            let nested = if nested_has_cues {
                seekhead(&[(ID_CUES, 30_000_000), (ID_SEEKHEAD, 0)])
            } else {
                seekhead(&[(ID_TAGS_FOR_TEST, 30_000_000)])
            };
            bytes.insert(offset, nested);
            let facts = done(parse_mkv(&bytes));
            assert_eq!(
                facts.cues,
                if nested_has_cues {
                    CuesState::Present
                } else {
                    CuesState::Absent
                }
            );
        }
    }

    const ID_TAGS_FOR_TEST: u32 = 0x1254_C367;

    #[test]
    fn languages_flags_and_title_heuristics() {
        let facts = simple(&[
            T {
                number: 1,
                kind: TRACK_AUDIO,
                codec: "A_OPUS",
                channels: Some(2),
                lang: Some("spa"),
                ietf: Some("es-419"),
                ..T::default()
            },
            T {
                number: 2,
                kind: TRACK_AUDIO,
                codec: "A_AAC",
                channels: Some(2),
                ..T::default()
            },
            T {
                number: 3,
                kind: TRACK_AUDIO,
                codec: "A_AC3",
                channels: Some(2),
                lang: Some("eng"),
                name: Some("Director's Commentary"),
                default: Some(0),
                ..T::default()
            },
            T {
                number: 4,
                kind: TRACK_AUDIO,
                codec: "A_FLAC",
                channels: Some(2),
                lang: Some("und"),
                commentary: true,
                ..T::default()
            },
            T {
                number: 5,
                kind: TRACK_SUBTITLE,
                codec: "S_TEXT/ASS",
                lang: Some("eng"),
                name: Some("Signs & Songs"),
                ..T::default()
            },
            T {
                number: 6,
                kind: TRACK_SUBTITLE,
                codec: "S_HDMV/PGS",
                ietf: Some("pt-BR"),
                forced: true,
                ..T::default()
            },
            T {
                number: 7,
                kind: TRACK_SUBTITLE,
                codec: "S_TEXT/UTF8",
                lang: Some("eng"),
                name: Some("English (SDH)"),
                ..T::default()
            },
            T {
                number: 8,
                kind: TRACK_SUBTITLE,
                codec: "S_TEXT/UTF8",
                lang: Some("eng"),
                hi: true,
                ..T::default()
            },
            T {
                number: 9,
                kind: TRACK_SUBTITLE,
                codec: "S_TEXT/ASS",
                ietf: Some("zh-Hans"),
                name: Some("Full Subtitles + Songs"),
                ..T::default()
            },
            T {
                number: 10,
                kind: TRACK_SUBTITLE,
                codec: "S_VOBSUB",
                lang: Some("fre"),
                name: Some("Forced"),
                ..T::default()
            },
        ]);
        let a = &facts.audio_tracks;
        assert_eq!(a[0].lang.as_deref(), Some("es-419"), "LanguageIETF wins");
        assert_eq!(a[1].lang, None, "absent Language is undetermined, not eng");
        assert_eq!(a[3].lang, None, "und is undetermined");
        assert!(
            a[0].is_default && !a[2].is_default,
            "FlagDefault defaults to 1"
        );
        assert!(a[2].is_commentary && a[3].is_commentary && !a[0].is_commentary);
        let s = &facts.sub_tracks;
        assert_eq!(
            s.iter().map(|s| s.codec).collect::<Vec<_>>(),
            [
                SubCodec::Ass,
                SubCodec::Pgs,
                SubCodec::Srt,
                SubCodec::Srt,
                SubCodec::Ass,
                SubCodec::Vobsub
            ]
        );
        assert!(s[0].is_forced && s[1].is_forced && s[5].is_forced);
        assert!(
            !s[4].is_forced,
            "a full track mentioning songs is not forced"
        );
        assert_eq!(s[1].lang.as_deref(), Some("pt-BR"));
        assert_eq!(s[4].lang.as_deref(), Some("zh-Hans"));
        assert!(s[2].is_sdh && s[3].is_sdh && !s[0].is_sdh);
        assert!(facts.tracks_complete);
        assert_eq!(facts.vcodec, None);
    }

    #[test]
    fn truehd_and_ac3_inventory_in_order() {
        let facts = simple(&[
            hevc(hvcc_with_sps(&crafted_hevc_sps(9, 16, 9), &[])),
            T {
                number: 2,
                kind: TRACK_AUDIO,
                codec: "A_TRUEHD",
                channels: Some(8),
                lang: Some("eng"),
                name: Some("TrueHD Atmos 7.1"),
                ..T::default()
            },
            T {
                number: 3,
                kind: TRACK_AUDIO,
                codec: "A_AC3",
                channels: Some(6),
                lang: Some("eng"),
                default: Some(0),
                ..T::default()
            },
            T {
                number: 4,
                kind: TRACK_AUDIO,
                codec: "A_DTS",
                channels: Some(6),
                lang: Some("eng"),
                name: Some("DTS-HD MA 5.1"),
                ..T::default()
            },
            T {
                number: 5,
                kind: TRACK_AUDIO,
                codec: "A_DTS",
                channels: Some(6),
                lang: Some("eng"),
                name: Some("DTS 5.1"),
                ..T::default()
            },
            T {
                number: 6,
                kind: TRACK_AUDIO,
                codec: "A_DTS",
                channels: Some(8),
                lang: Some("eng"),
                ..T::default()
            },
            T {
                number: 7,
                kind: TRACK_AUDIO,
                codec: "A_EAC3",
                lang: Some("eng"),
                ..T::default()
            },
        ]);
        let got: Vec<(u32, AudioCodec, Option<u8>)> = facts
            .audio_tracks
            .iter()
            .map(|a| (a.track_idx, a.codec, a.channels))
            .collect();
        assert_eq!(
            got,
            [
                (2, AudioCodec::TrueHd, Some(8)),
                (3, AudioCodec::Ac3, Some(6)),
                (4, AudioCodec::DtsHd, Some(6)),
                (5, AudioCodec::Dts, Some(6)),
                (6, AudioCodec::DtsHd, Some(8)),
                (7, AudioCodec::Eac3, Some(1)), // Channels absent: Matroska default 1
            ]
        );
    }

    #[test]
    fn stereo_mode_and_vfw_vc1() {
        let mut bih = vec![0u8; 40];
        bih[16..20].copy_from_slice(b"WVC1");
        let facts = simple(&[T {
            number: 1,
            kind: TRACK_VIDEO,
            codec: "V_MS/VFW/FOURCC",
            private: Some(bih),
            stereo: Some(1),
            size: Some((1920, 1080)),
            ..T::default()
        }]);
        assert_eq!(
            (facts.vcodec, facts.bit_depth, facts.stereo_3d),
            (Some(VideoCodec::Vc1), Some(8), true)
        );
    }

    #[test]
    fn unknown_size_segment_and_webm() {
        let payload = segment(
            &[info(5000.0), tracks(&[aac(1)])],
            &[(ID_INFO, 0), (ID_TRACKS, 1)],
            &[],
        );
        let mut f = ebml_header("webm");
        f.extend(id_bytes(ID_SEGMENT));
        f.push(0xFF); // 1-byte all-ones: unknown size
        f.extend(&payload);
        f.extend(id_bytes(ID_CLUSTER));
        f.extend([0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]); // unknown-size Cluster
        f.extend(uint_el(0xE7, 0));
        let mut bytes = SparseBytes::new(None);
        bytes.insert(0, f);
        let facts = done(parse_mkv(&bytes));
        assert_eq!(
            (facts.duration_ms, facts.audio_tracks.len(), facts.cues),
            (Some(5000), 1, CuesState::Absent)
        );
        assert_eq!(facts.size_bytes, None);
    }

    #[test]
    fn tracks_beyond_the_first_window_are_needed_exactly() {
        // Big Void between SeekHead and Tracks; Tracks indexed by the SeekHead.
        let pad = el(ID_VOID, &vec![0u8; 100_000]);
        let ts = tracks(&[
            hevc(hvcc_with_sps(&crafted_hevc_sps(9, 16, 9), &[])),
            aac(2),
        ]);
        let f = file(
            &segment(
                &[info(1.0), pad, ts.clone()],
                &[(ID_INFO, 0), (ID_TRACKS, 2)],
                &[(ID_CUES, 1)],
            ),
            true,
        );
        let mut bytes = sparse(&f);
        // The last occurrence: the SeekHead's SeekID repeats the ID bytes earlier.
        let tracks_at = f
            .windows(4)
            .rposition(|w| w == id_bytes(ID_TRACKS).as_slice())
            .unwrap() as u64;
        let partial = parse_mkv_partial(&bytes).unwrap();
        assert!(!partial.tracks_complete && partial.audio_tracks.is_empty());
        let Step::Need { offset, len } = parse_mkv(&bytes) else {
            panic!()
        };
        assert_eq!(
            (offset, len),
            (tracks_at, PROBE_WINDOW.min(f.len() as u64 - tracks_at))
        );
        bytes.insert(offset, f[offset as usize..].to_vec());
        let facts = done(parse_mkv(&bytes));
        assert_eq!(
            (facts.hdr, facts.audio_tracks.len(), facts.tracks_complete),
            (HdrFormat::Hdr10, 1, true)
        );
    }

    #[test]
    fn rejects_non_matroska() {
        let mut b = SparseBytes::new(Some(100));
        b.insert(0, b"\x00\x00\x00\x20ftypisom".to_vec());
        assert_eq!(parse_mkv(&b), Step::Fail("not matroska"));
        let mut b = SparseBytes::new(Some(1000));
        b.insert(0, [ebml_header("qtff"), el(ID_SEGMENT, &[])].concat());
        assert!(matches!(parse_mkv(&b), Step::Fail(_)));
        assert_eq!(
            parse_mkv(&SparseBytes::new(Some(10_000_000))),
            Step::Need {
                offset: 0,
                len: FIRST_WINDOW
            }
        );
        assert_eq!(
            parse_mkv(&SparseBytes::new(Some(100))),
            Step::Need {
                offset: 0,
                len: 100
            }
        );
    }

    #[test]
    fn truncated_and_mutated_input_never_panics() {
        let base = file(
            &segment(
                &[
                    info(1000.0),
                    tracks(&[
                        T {
                            mappings: vec![(BLOCK_ADD_DVVC, dovi(8, 6, true, false, true, 1))],
                            colour: Some(colour(16, 9)),
                            ..hevc(hvcc_with_sps(&crafted_hevc_sps(9, 16, 9), &[]))
                        },
                        aac(2),
                        T {
                            number: 3,
                            kind: TRACK_SUBTITLE,
                            codec: "S_TEXT/ASS",
                            name: Some("Signs"),
                            ..T::default()
                        },
                    ]),
                    chapters(true),
                ],
                &[(ID_INFO, 0), (ID_TRACKS, 1), (ID_CHAPTERS, 2)],
                &[(ID_CUES, 50), (ID_ATTACHMENTS, 70), (ID_SEEKHEAD, 3)],
            ),
            true,
        );
        assert!(matches!(
            parse_mkv(&sparse(&base)),
            Step::Done(_) | Step::Need { .. }
        ));
        for cut in 0..base.len() {
            let mut b = SparseBytes::new(Some(base.len() as u64));
            b.insert(0, base[..cut].to_vec());
            let _ = parse_mkv(&b);
            let _ = parse_mkv_partial(&b);
        }
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..5000 {
            let mut m = base.clone();
            for _ in 0..1 + next() % 8 {
                let i = (next() % m.len() as u64) as usize;
                m[i] = match next() % 4 {
                    0 => 0xFF,
                    1 => 0x00,
                    2 => 0x01,
                    _ => next() as u8,
                };
            }
            let mut b = SparseBytes::new(if next() % 2 == 0 {
                Some(m.len() as u64)
            } else {
                None
            });
            b.insert(0, m);
            let _ = parse_mkv(&b);
            let _ = parse_mkv_partial(&b);
        }
    }

    #[test]
    #[ignore = "timing benchmark: cargo test --release -- --ignored mkv_parse_speed"]
    fn mkv_parse_speed() {
        let f = file(
            &segment(
                &[
                    info(1000.0),
                    tracks(&[hevc(hex(X265_HDR10_HVCC)), aac(2), aac(3), aac(4)]),
                    chapters(false),
                ],
                &[(ID_INFO, 0), (ID_TRACKS, 1), (ID_CHAPTERS, 2)],
                &[(ID_CUES, 9_000_000)],
            ),
            true,
        );
        let mut padded = f.clone();
        padded.resize(65_536, 0);
        let mut bytes = SparseBytes::new(Some(10_000_000));
        bytes.insert(0, padded);
        let start = std::time::Instant::now();
        let n = 20_000;
        for _ in 0..n {
            assert!(matches!(
                parse_mkv(std::hint::black_box(&bytes)),
                Step::Done(_)
            ));
        }
        let per = start.elapsed() / n;
        println!("parse_mkv: {per:?} per 64 KiB parse");
        assert!(per < std::time::Duration::from_micros(100));
    }
}
