//! Pure ISO-BMFF (MP4/MOV) parser over sparse fetched windows.
//!
//! Top-level boxes are walked by size (32-bit, 64-bit `largesize`, size 0 = to the end of
//! the file, `uuid` user types). A `moov` behind `mdat` costs one hop. A `moov` up to
//! 512 KiB is fetched whole in one window; a larger one is read `trak` by `trak` with
//! 32 KiB windows, because `stsd` sits near the start of a `trak` while its sample tables
//! can run to megabytes. Sample tables are never fetched for their own sake; `stts` is
//! read only when it is already in hand.
//!
//! MP4 seekability lives in `stbl`, which the probe does not read, so `cues` is always
//! `Unknown` here.

pub(crate) mod subtitles;

use super::codec::{self, Bits, Colour, DoviConfig, HdrEvidence, VideoConfig};
use super::mkv::{names_commentary, names_forced, names_sdh};
use super::model::{
    AudioCodec, AudioTrack, Container, ContainerFacts, CuesState, SparseBytes, Step, SubCodec,
    SubTrack, VideoCodec, Window,
};

const FIRST_WINDOW: u64 = 64 * 1024;
const TRAK_WINDOW: u64 = 32 * 1024;
/// A `moov` up to this size is fetched in one window.
const MOOV_WHOLE_MAX: u64 = 512 * 1024;
const MAX_NEED: u64 = 4 * 1024 * 1024;
const MAX_TOP_LEVEL: u32 = 1024;
const MAX_CHILDREN: u32 = 4096;
const MAX_TRAKS: usize = 256;
const MAX_SAMPLE_ENTRIES: usize = 4;
const MAX_STTS_ENTRIES: usize = 1 << 20;
const MAX_CHAPTER_REFS: usize = 16;
const MAX_TEXT_CHARS: usize = 256;

/// Box types a real MP4/MOV file starts with.
const FIRST_BOXES: [&[u8; 4]; 11] = [
    b"ftyp", b"styp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot", b"pdin", b"uuid",
    b"junk",
];

/// AC-3 `acmod` to full-bandwidth channel count (A/52 Table 5.8).
const AC3_CHANNELS: [u8; 8] = [2, 1, 2, 3, 3, 4, 4, 5];
/// Channels per `dec3` `chan_loc` bit, least significant first: Lc/Rc, Lrs/Rrs, Cs, Ts,
/// Lsd/Rsd, Lw/Rw, Lvh/Rvh, Cvh, LFE2 (ETSI TS 102 366 Annex F; bit order as FFmpeg's
/// muxer writes it, so 7.1 over a 5.1 core is 0x002).
const EAC3_CHAN_LOC: [u8; 9] = [2, 2, 1, 1, 2, 2, 2, 1, 1];
/// Macintosh language codes (QuickTime `mdhd` values below 0x400) for the most common
/// languages, as ISO 639-2/T.
const MAC_LANGUAGES: [&str; 24] = [
    "eng", "fra", "deu", "ita", "nld", "swe", "spa", "dan", "por", "nor", "heb", "jpn", "ara",
    "fin", "ell", "isl", "mlt", "tur", "hrv", "zho", "urd", "hin", "tha", "kor",
];

/// Parse an MP4/MOV file from the windows fetched so far.
pub fn parse_mp4(bytes: &SparseBytes) -> Step {
    match analyze(bytes) {
        Analysis::Fail(why) => Step::Fail(why),
        Analysis::Early(offset, len) => Step::Need { offset, len },
        Analysis::Facts { facts, needs } => match needs.as_slice() {
            [] => Step::Done(facts),
            &[(offset, len)] => Step::Need { offset, len },
            _ => Step::NeedMany(needs),
        },
    }
}

/// Best-effort facts from the windows fetched so far, for when the driver's hop budget
/// or deadline ends a probe that still wanted a window. `tracks_complete` stays false
/// unless every `trak` was read. `None` until a `moov` header has been seen.
pub fn parse_mp4_partial(bytes: &SparseBytes) -> Option<ContainerFacts> {
    match analyze(bytes) {
        Analysis::Facts { facts, .. } => Some(facts),
        Analysis::Fail(_) | Analysis::Early(..) => None,
    }
}

enum Analysis {
    Fail(&'static str),
    Early(u64, u64),
    Facts {
        facts: ContainerFacts,
        needs: Vec<Window>,
    },
}

fn analyze(bytes: &SparseBytes) -> Analysis {
    match read_box(bytes.available_from(0)) {
        Hdr::Ok(h) if FIRST_BOXES.contains(&&h.typ) => {}
        Hdr::Ok(_) | Hdr::Bad => return Analysis::Fail("not mp4"),
        Hdr::Short => {
            return match need_window(bytes, 0, FIRST_WINDOW) {
                Some((offset, len)) => Analysis::Early(offset, len),
                None => Analysis::Fail("truncated mp4 header"),
            };
        }
    }

    let mut pos = 0u64;
    let mut moov = None;
    let mut probe = None;
    for _ in 0..MAX_TOP_LEVEL {
        if bytes.total_size.is_some_and(|t| pos >= t) {
            break;
        }
        match read_box(bytes.available_from(pos)) {
            Hdr::Ok(h) if &h.typ == b"moov" => {
                moov = Some((pos, h));
                break;
            }
            Hdr::Ok(h) => match h.size.and_then(|s| pos.checked_add(s)) {
                Some(next) => pos = next,
                None => break, // runs to the end of the file: nothing follows
            },
            Hdr::Short => {
                probe = moov_probe(bytes, pos);
                break;
            }
            Hdr::Bad => break,
        }
    }
    let Some((moov_pos, moov_hdr)) = moov else {
        return match probe {
            Some((offset, len)) => Analysis::Early(offset, len),
            None => Analysis::Fail("mp4 without moov"),
        };
    };

    let moov_size = moov_hdr
        .size
        .or_else(|| bytes.total_size.map(|t| t.saturating_sub(moov_pos)));
    let moov_end = moov_size.map_or(u64::MAX, |s| moov_pos.saturating_add(s));
    let whole_moov = moov_size
        .filter(|s| *s <= MOOV_WHOLE_MAX)
        .and_then(|size| need_window(bytes, moov_pos, size));
    let mut needs: Vec<Window> = whole_moov.into_iter().collect();

    let mut movie = Movie::default();
    let mut every_trak_read = true;
    let mut walked_all = false;
    let mut at = moov_pos + moov_hdr.len as u64;
    for _ in 0..MAX_CHILDREN {
        if at >= moov_end {
            walked_all = true;
            break;
        }
        // Never read a child header past its parent.
        let avail = bytes.available_from(at);
        let avail = &avail[..avail
            .len()
            .min(usize::try_from(moov_end - at).unwrap_or(usize::MAX))];
        let h = match read_box(avail) {
            Hdr::Ok(h) => h,
            Hdr::Short => {
                if whole_moov.is_none() {
                    needs.extend(need_window(bytes, at, TRAK_WINDOW.min(moov_end - at)));
                }
                break;
            }
            Hdr::Bad => break,
        };
        let size = h.size.unwrap_or(moov_end - at);
        if size < h.len as u64 {
            break;
        }
        let Some(end) = at.checked_add(size).filter(|e| *e <= moov_end) else {
            break;
        };
        let complete = avail.len() as u64 >= size;
        let body = &avail[h.len..if complete { size as usize } else { avail.len() }];
        match &h.typ {
            b"mvhd" if complete => parse_mvhd(body, &mut movie),
            b"mvex" => parse_mvex(body, &mut movie),
            b"trak" => {
                let trak = parse_trak(body);
                if trak.sufficient() && movie.traks.len() < MAX_TRAKS {
                    movie.traks.push(trak);
                } else {
                    every_trak_read = false;
                    if !complete && whole_moov.is_none() {
                        needs.extend(trak_need(bytes, at, size));
                    }
                }
            }
            _ => {}
        }
        at = end;
    }
    if walked_all && every_trak_read && movie.traks.is_empty() {
        return Analysis::Fail("mp4 without tracks");
    }
    let facts = build_facts(&movie, bytes.total_size, walked_all && every_trak_read);
    Analysis::Facts { facts, needs }
}

fn need_window(bytes: &SparseBytes, at: u64, len: u64) -> Option<(u64, u64)> {
    let len = match bytes.total_size {
        Some(total) if at >= total => return None,
        Some(total) => len.min(total - at),
        None => len,
    };
    (len > 0 && (bytes.available_from(at).len() as u64) < len).then_some((at, len))
}

/// The first look at a box behind `mdat`: when the rest of the file is small enough it
/// is all metadata worth having, so take it in one window.
fn moov_probe(bytes: &SparseBytes, at: u64) -> Option<(u64, u64)> {
    let len = match bytes.total_size {
        Some(total) if total.saturating_sub(at) <= MOOV_WHOLE_MAX => total - at,
        _ => FIRST_WINDOW,
    };
    need_window(bytes, at, len)
}

/// 32 KiB at the `trak` start, or (when that was not enough) the whole `trak` up to the
/// 4 MiB cap.
fn trak_need(bytes: &SparseBytes, at: u64, size: u64) -> Option<(u64, u64)> {
    let have = bytes.available_from(at).len() as u64;
    let window = if have < TRAK_WINDOW.min(size) {
        TRAK_WINDOW
    } else {
        MAX_NEED
    };
    need_window(bytes, at, window.min(size))
}

// ---------------------------------------------------------------------------------------
// moov
// ---------------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Movie {
    timescale: u32,
    duration: Option<u64>,
    fragment_duration: Option<u64>,
    traks: Vec<Trak>,
}

#[derive(Debug, Default)]
struct Trak {
    track_id: u32,
    enabled: bool,
    tkhd_size: Option<(u32, u32)>,
    timescale: u32,
    media_duration: Option<u64>,
    language: Option<String>,
    language_bcp47: Option<String>,
    handler: Option<[u8; 4]>,
    handler_name: Option<String>,
    entry: Option<Entry>,
    dovi: Option<DoviConfig>,
    stts: Option<Stts>,
    title: Option<String>,
    commentary: bool,
    sdh: bool,
    forced: bool,
    chapter_refs: Vec<u32>,
}

impl Trak {
    /// Enough was read to describe the track: its handler, and for media tracks the
    /// first sample entry.
    fn sufficient(&self) -> bool {
        match self.handler {
            Some(h) => self.entry.is_some() || !is_media_handler(h),
            None => false,
        }
    }
}

fn is_media_handler(h: [u8; 4]) -> bool {
    matches!(
        &h,
        b"vide" | b"soun" | b"subt" | b"sbtl" | b"text" | b"clcp"
    )
}

#[derive(Debug, Clone, Copy)]
struct Stts {
    first_delta: u32,
    last_delta: u32,
    /// GCD of every sample delta: the clock the timestamps were really quantised to
    /// (a 16 kHz track remuxed from millisecond timestamps steps in 16s).
    quantum: u128,
    frames: u128,
    ticks: u128,
    complete: bool,
}

#[derive(Debug, Default)]
struct Entry {
    format: [u8; 4],
    width: u16,
    height: u16,
    channels: Option<u8>,
    config: Option<VideoConfig>,
    colr: Option<Colour>,
    static_metadata: bool,
    dovi: Option<DoviConfig>,
    /// `esds` `objectTypeIndication`.
    object_type: Option<u8>,
    /// `tx3g` "all samples are forced".
    forced: bool,
}

fn parse_mvhd(body: &[u8], movie: &mut Movie) {
    let (timescale, duration) = match body.first() {
        Some(1) => (be32(body, 20), be64(body, 24)),
        _ => (
            be32(body, 12),
            be32(body, 16)
                .map(u64::from)
                .filter(|d| *d != u64::from(u32::MAX)),
        ),
    };
    movie.timescale = timescale.unwrap_or(0);
    movie.duration = duration.filter(|d| *d != u64::MAX && *d > 0);
}

fn parse_mvex(body: &[u8], movie: &mut Movie) {
    for b in boxes(body).filter(|b| b.complete && &b.typ == b"mehd") {
        movie.fragment_duration = match b.body.first() {
            Some(1) => be64(b.body, 4),
            _ => be32(b.body, 4).map(u64::from),
        }
        .filter(|d| *d > 0);
    }
}

fn parse_trak(body: &[u8]) -> Trak {
    let mut t = Trak::default();
    for b in boxes(body) {
        match &b.typ {
            b"tkhd" if b.complete => parse_tkhd(b.body, &mut t),
            b"tref" => {
                for r in boxes(b.body).filter(|r| r.complete && &r.typ == b"chap") {
                    let (ids, _) = r.body.as_chunks::<4>();
                    t.chapter_refs.extend(
                        ids.iter()
                            .take(MAX_CHAPTER_REFS)
                            .map(|id| u32::from_be_bytes(*id)),
                    );
                }
            }
            b"mdia" => parse_mdia(b.body, &mut t),
            b"udta" => parse_udta(b.body, &mut t),
            _ => {}
        }
    }
    t
}

fn parse_tkhd(body: &[u8], t: &mut Trak) {
    t.enabled = body.get(3).is_some_and(|flags| flags & 1 != 0);
    let (id_at, size_at) = if body.first() == Some(&1) {
        (20, 88)
    } else {
        (12, 76)
    };
    t.track_id = be32(body, id_at).unwrap_or(0);
    if let (Some(w), Some(h)) = (be32(body, size_at), be32(body, size_at + 4)) {
        t.tkhd_size = Some((w >> 16, h >> 16)); // 16.16 fixed point
    }
}

fn parse_mdia(body: &[u8], t: &mut Trak) {
    for b in boxes(body) {
        match &b.typ {
            b"mdhd" if b.complete => {
                let (timescale, duration, lang) = match b.body.first() {
                    Some(1) => (be32(b.body, 20), be64(b.body, 24), be16(b.body, 32)),
                    _ => (
                        be32(b.body, 12),
                        be32(b.body, 16).map(u64::from),
                        be16(b.body, 20),
                    ),
                };
                t.timescale = timescale.unwrap_or(0);
                t.media_duration =
                    duration.filter(|d| *d > 0 && *d != u64::MAX && *d != u64::from(u32::MAX));
                t.language = lang.and_then(mdhd_language);
            }
            b"hdlr" if b.complete => {
                t.handler = b.body.get(8..12).and_then(|h| h.try_into().ok());
                t.handler_name = b.body.get(24..).and_then(handler_name);
            }
            b"elng" if b.complete => {
                t.language_bcp47 = b
                    .body
                    .get(4..)
                    .and_then(c_string)
                    .filter(|l| !l.eq_ignore_ascii_case("und"))
            }
            b"minf" => {
                for stbl in boxes(b.body).filter(|m| &m.typ == b"stbl") {
                    for s in boxes(stbl.body) {
                        match &s.typ {
                            b"stsd" => parse_stsd(s.body, t),
                            b"stts" => t.stts = parse_stts(s.body, s.complete),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn parse_udta(body: &[u8], t: &mut Trak) {
    for b in boxes(body).filter(|b| b.complete) {
        match &b.typ {
            b"name" | [0xA9, b'n', b'a', b'm'] => {
                if t.title.is_none() {
                    t.title = udta_string(b.body);
                }
            }
            // ISO/IEC 14496-12 `kind`: schemeURI and value, both NUL-terminated.
            b"kind" => {
                let mut parts = b.body.get(4..).unwrap_or(&[]).split(|c| *c == 0);
                let _scheme = parts.next();
                match parts.next().unwrap_or(&[]) {
                    b"commentary" => t.commentary = true,
                    b"caption" => t.sdh = true,
                    b"forced-subtitle" => t.forced = true,
                    _ => {}
                }
            }
            // Apple media characteristic tags.
            b"tagc" => match trim_nul(b.body) {
                b"public.accessibility.describes-music-and-sound" => t.sdh = true,
                b"public.subtitles.forced-only" => t.forced = true,
                _ => {}
            },
            _ => {}
        }
    }
}

fn parse_stsd(body: &[u8], t: &mut Trak) {
    let Some(entries) = body.get(8..) else { return };
    let count = be32(body, 4)
        .map_or(0, |c| c as usize)
        .min(MAX_SAMPLE_ENTRIES);
    for (i, e) in boxes(entries).take(count).enumerate() {
        if !e.complete {
            break;
        }
        let entry = parse_entry(e.typ, e.body, t.handler);
        if t.dovi.is_none() {
            t.dovi = entry.dovi;
        }
        if i == 0 {
            t.entry = Some(entry);
        }
    }
}

fn parse_stts(body: &[u8], complete: bool) -> Option<Stts> {
    let count = be32(body, 4)? as usize;
    let mut frames = 0u128;
    let mut ticks = 0u128;
    let mut read = 0usize;
    let mut last_delta = 0u32;
    let mut quantum = 0u128;
    let (entries, _) = body.get(8..)?.as_chunks::<8>();
    for entry in entries.iter().take(count.min(MAX_STTS_ENTRIES)) {
        let n = u32::from_be_bytes([entry[0], entry[1], entry[2], entry[3]]);
        let delta = u32::from_be_bytes([entry[4], entry[5], entry[6], entry[7]]);
        frames += u128::from(n);
        ticks += u128::from(n) * u128::from(delta);
        if n > 0 {
            // A zero-sample entry describes no sample, so it never sets the last delta.
            last_delta = delta;
            quantum = codec::gcd(quantum, u128::from(delta));
        }
        read += 1;
    }
    let first_delta = be32(body, 12)?;
    Some(Stts {
        first_delta,
        last_delta,
        quantum,
        frames,
        ticks,
        complete: complete && read == count,
    })
}

// ---------------------------------------------------------------------------------------
// Sample entries
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Visual,
    Audio,
    Text,
}

fn entry_kind(format: [u8; 4], handler: Option<[u8; 4]>) -> Kind {
    match handler.as_ref().map(|h| &h[..]) {
        Some(b"vide") => Kind::Visual,
        Some(b"soun") => Kind::Audio,
        Some(_) => Kind::Text,
        // `hdlr` normally precedes `minf`; fall back to well-known formats.
        None if video_codec(format, None).is_some() || &format == b"mp4v" => Kind::Visual,
        None if audio_codec(format, None) != AudioCodec::Other => Kind::Audio,
        None => Kind::Text,
    }
}

fn parse_entry(format: [u8; 4], body: &[u8], handler: Option<[u8; 4]>) -> Entry {
    match entry_kind(format, handler) {
        Kind::Visual => parse_visual(format, body),
        Kind::Audio => parse_audio(format, body),
        Kind::Text => Entry {
            format,
            // tx3g displayFlags (after the 8-byte SampleEntry header): 0x80000000 means
            // every sample is forced.
            forced: &format == b"tx3g" && be32(body, 8).is_some_and(|f| f & 0x8000_0000 != 0),
            ..Entry::default()
        },
    }
}

/// `VisualSampleEntry`: 8-byte `SampleEntry` header, then 70 bytes ending with `depth`
/// and `pre_defined`; width/height at 24/26. Child boxes start at 78.
fn parse_visual(format: [u8; 4], body: &[u8]) -> Entry {
    let mut e = Entry {
        format,
        width: be16(body, 24).unwrap_or(0),
        height: be16(body, 26).unwrap_or(0),
        ..Entry::default()
    };
    for c in boxes(body.get(78..).unwrap_or(&[])).filter(|c| c.complete) {
        match &c.typ {
            b"avcC" => e.config = codec::parse_avcc(c.body),
            b"hvcC" => e.config = codec::parse_hvcc(c.body),
            b"av1C" => e.config = codec::parse_av1c(c.body),
            b"vpcC" => e.config = codec::parse_vpcc(c.body),
            b"dvcC" | b"dvvC" | b"dvwC" => e.dovi = e.dovi.or_else(|| codec::parse_dovi(c.body)),
            b"colr" => e.colr = parse_colr(c.body).or(e.colr),
            b"mdcv" => e.static_metadata = true,
            b"clli" => e.static_metadata |= c.body.iter().take(4).any(|b| *b != 0),
            b"esds" => e.object_type = parse_esds(c.body).object_type,
            _ => {}
        }
    }
    e
}

/// `AudioSampleEntry`: version at 8, channelcount at 16, children at 28. QuickTime
/// sound description v1 adds 16 bytes and v2 adds 36 (with the real channel count at
/// 40); ISO `AudioSampleEntryV1` reuses version 1 without the extra bytes, so a v1
/// entry's children are located by checking which offset holds a well-formed box.
fn parse_audio(format: [u8; 4], body: &[u8]) -> Entry {
    let mut channels = be16(body, 16).map(u32::from);
    let mut child_at = 28;
    match be16(body, 8) {
        Some(1) if !starts_with_box(body.get(28..).unwrap_or(&[])) => child_at = 44,
        Some(2) => {
            child_at = 64;
            channels = be32(body, 40);
        }
        _ => {}
    }
    let mut e = Entry {
        format,
        ..Entry::default()
    };
    let mut exact = None;
    let mut asc = None;
    for c in boxes(body.get(child_at..).unwrap_or(&[])).filter(|c| c.complete) {
        match &c.typ {
            b"esds" => {
                let esds = parse_esds(c.body);
                e.object_type = esds.object_type;
                asc = esds.channels;
            }
            b"wave" => {
                // QuickTime: `esds` nested in a `wave` atom.
                if let Some(w) = boxes(c.body).find(|w| w.complete && &w.typ == b"esds") {
                    let esds = parse_esds(w.body);
                    e.object_type = esds.object_type;
                    asc = esds.channels;
                }
            }
            b"dac3" => exact = ac3_channels(c.body),
            b"dec3" => exact = eac3_channels(c.body),
            b"dOps" => exact = c.body.get(1).copied().filter(|n| *n > 0),
            _ => {}
        }
    }
    e.channels = exact.or(asc).or(channels
        .and_then(|c| u8::try_from(c).ok())
        .filter(|c| *c > 0));
    e
}

fn starts_with_box(data: &[u8]) -> bool {
    matches!(read_box(data), Hdr::Ok(h) if h.typ.iter().all(|c| c.is_ascii_graphic() || *c == b' ')
        && h.size.is_some_and(|s| s <= data.len() as u64))
}

/// `colr` with an `nclx` (ISO) or `nclc` (QuickTime) colour description.
fn parse_colr(body: &[u8]) -> Option<Colour> {
    match body.get(..4)? {
        b"nclx" | b"nclc" => Some(Colour {
            primaries: u8::try_from(be16(body, 4)?).ok()?,
            transfer: u8::try_from(be16(body, 6)?).ok()?,
            matrix: u8::try_from(be16(body, 8)?).ok()?,
        }),
        _ => None,
    }
}

#[derive(Default)]
struct Esds {
    object_type: Option<u8>,
    channels: Option<u8>,
}

/// `esds`: `ES_Descriptor` (tag 3) > `DecoderConfigDescriptor` (tag 4,
/// `objectTypeIndication` first) > `DecoderSpecificInfo` (tag 5, the AAC
/// `AudioSpecificConfig`).
fn parse_esds(body: &[u8]) -> Esds {
    let mut out = Esds::default();
    esds_inner(body, &mut out);
    out
}

fn esds_inner(body: &[u8], out: &mut Esds) -> Option<()> {
    let (tag, es) = descriptor(body.get(4..)?)?;
    if tag != 3 {
        return None;
    }
    let flags = *es.get(2)?;
    let mut at = 3usize;
    if flags & 0x80 != 0 {
        at += 2; // dependsOn_ES_ID
    }
    if flags & 0x40 != 0 {
        at += 1 + usize::from(*es.get(at)?); // URL
    }
    if flags & 0x20 != 0 {
        at += 2; // OCR_ES_Id
    }
    let (tag, config) = descriptor(es.get(at..)?)?;
    if tag != 4 {
        return None;
    }
    out.object_type = config.first().copied();
    let (tag, asc) = descriptor(config.get(13..)?)?;
    if tag == 5 {
        out.channels = codec::aac_channels(asc);
    }
    Some(())
}

/// An MPEG-4 descriptor: tag, then a 1-4 byte length with continuation bits.
fn descriptor(d: &[u8]) -> Option<(u8, &[u8])> {
    let tag = *d.first()?;
    let mut len = 0usize;
    for i in 1..=4 {
        let byte = *d.get(i)?;
        len = (len << 7) | usize::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            let body = d.get(i + 1..)?;
            return Some((tag, &body[..len.min(body.len())]));
        }
    }
    None
}

/// `dac3`: fscod(2) bsid(5) bsmod(3) acmod(3) lfeon(1) bit_rate_code(5) reserved(5).
fn ac3_channels(b: &[u8]) -> Option<u8> {
    let mut r = Bits::plain(b);
    r.skip(10)?;
    let acmod = r.u(3)? as usize;
    let lfe = r.u(1)? as u8;
    Some(AC3_CHANNELS[acmod] + lfe)
}

/// `dec3`: data_rate(13) num_ind_sub(3), then for the first independent substream
/// fscod(2) bsid(5) reserved(1) asvc(1) bsmod(3) acmod(3) lfeon(1) reserved(3)
/// num_dep_sub(4) and, with dependent substreams, chan_loc(9).
fn eac3_channels(b: &[u8]) -> Option<u8> {
    let mut r = Bits::plain(b);
    r.skip(16 + 12)?;
    let acmod = r.u(3)? as usize;
    let lfe = r.u(1)? as u8;
    r.skip(3)?;
    let mut channels = AC3_CHANNELS[acmod] + lfe;
    if r.u(4)? > 0 {
        let chan_loc = r.u(9)?;
        for (i, n) in EAC3_CHAN_LOC.iter().enumerate() {
            if chan_loc & (1 << i) != 0 {
                channels += n;
            }
        }
    }
    Some(channels)
}

// ---------------------------------------------------------------------------------------
// Facts
// ---------------------------------------------------------------------------------------

fn video_codec(format: [u8; 4], object_type: Option<u8>) -> Option<VideoCodec> {
    Some(match &format {
        b"avc1" | b"avc3" | b"dva1" | b"dvav" => VideoCodec::Avc,
        b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => VideoCodec::Hevc,
        b"av01" | b"dav1" => VideoCodec::Av1,
        b"vp09" => VideoCodec::Vp9,
        b"vc-1" => VideoCodec::Vc1,
        // MPEG-4 Systems object types 0x60-0x65: MPEG-2 Video profiles.
        b"mp4v" if object_type.is_some_and(|o| (0x60..=0x65).contains(&o)) => VideoCodec::Mpeg2,
        _ => return None,
    })
}

fn audio_codec(format: [u8; 4], object_type: Option<u8>) -> AudioCodec {
    match &format {
        b"mp4a" => match object_type {
            Some(0x69 | 0x6B) => AudioCodec::Mp3,
            Some(0xA5) => AudioCodec::Ac3,
            Some(0xA6) => AudioCodec::Eac3,
            Some(0xA9) => AudioCodec::Dts,
            Some(0xAD) => AudioCodec::Opus,
            _ => AudioCodec::Aac,
        },
        b"ac-3" => AudioCodec::Ac3,
        b"ec-3" => AudioCodec::Eac3,
        b"Opus" => AudioCodec::Opus,
        b"fLaC" => AudioCodec::Flac,
        b"dtsc" => AudioCodec::Dts,
        // DTS Express (`dtse`) is a low-bitrate lossy secondary codec.
        b"dtse" => AudioCodec::Dts,
        b"dtsh" | b"dtsl" | b"dtsx" | b"dtsy" => AudioCodec::DtsHd,
        b"mlpa" => AudioCodec::TrueHd,
        b"ipcm" | b"lpcm" | b"sowt" | b"twos" | b"in24" | b"in32" | b"fl32" | b"fl64" | b"raw " => {
            AudioCodec::Pcm
        }
        b".mp3" | b"mp3 " => AudioCodec::Mp3,
        _ => AudioCodec::Other,
    }
}

fn sub_codec(format: [u8; 4]) -> SubCodec {
    match &format {
        b"tx3g" => SubCodec::Tx3g,
        b"wvtt" => SubCodec::Webvtt,
        b"stpp" => SubCodec::Ttml,
        _ => SubCodec::Other,
    }
}

fn build_facts(movie: &Movie, total_size: Option<u64>, tracks_complete: bool) -> ContainerFacts {
    let mut facts = ContainerFacts {
        container: Container::Mp4,
        size_bytes: total_size,
        cues: CuesState::Unknown,
        tracks_complete,
        ..ContainerFacts::default()
    };
    let video = |t: &&Trak| t.handler == Some(*b"vide");
    let main = {
        let mut best: Option<(&Trak, (bool, bool))> = None;
        for t in movie.traks.iter().filter(video) {
            let known = t
                .entry
                .as_ref()
                .is_some_and(|e| video_codec(e.format, e.object_type).is_some());
            let score = (known, t.enabled);
            if best.is_none_or(|(_, s)| score > s) {
                best = Some((t, score));
            }
        }
        best.map(|(t, _)| t)
    };
    if let Some(main) = main {
        apply_video(main, movie, &mut facts);
    }

    let duration_ms = |ticks: u64, timescale: u32| {
        let timescale = u128::from(timescale);
        (timescale > 0)
            .then(|| u64::try_from((u128::from(ticks) * 1000 + timescale / 2) / timescale).ok())
            .flatten()
    };
    facts.duration_ms = movie
        .duration
        .and_then(|d| duration_ms(d, movie.timescale))
        .or_else(|| {
            movie
                .fragment_duration
                .and_then(|d| duration_ms(d, movie.timescale))
        })
        .or_else(|| main.and_then(|t| duration_ms(t.media_duration?, t.timescale)));

    let chapter_tracks: Vec<u32> = movie
        .traks
        .iter()
        .flat_map(|t| t.chapter_refs.iter().copied())
        .collect();
    for t in &movie.traks {
        let (Some(handler), Some(entry)) = (t.handler, t.entry.as_ref()) else {
            continue;
        };
        let title = t.title.clone().or_else(|| t.handler_name.clone());
        let lang = t.language_bcp47.clone().or_else(|| t.language.clone());
        match &handler {
            b"soun" => {
                let stream_index = facts.audio_tracks.len();
                facts.audio_tracks.push(AudioTrack {
                    track_idx: t.track_id,
                    stream_index: Some(stream_index),
                    codec: audio_codec(entry.format, entry.object_type),
                    channels: entry.channels,
                    lang,
                    is_default: t.enabled,
                    is_commentary: t.commentary || title.as_deref().is_some_and(names_commentary),
                    title,
                });
            }
            b"subt" | b"sbtl" | b"text" | b"clcp" if !chapter_tracks.contains(&t.track_id) => {
                let captions = &handler == b"clcp" || matches!(&entry.format, b"c608" | b"c708");
                facts.sub_tracks.push(SubTrack {
                    track_idx: t.track_id,
                    codec: sub_codec(entry.format),
                    lang,
                    is_default: t.enabled,
                    is_forced: t.forced
                        || entry.forced
                        || title.as_deref().is_some_and(names_forced),
                    is_sdh: t.sdh || captions || title.as_deref().is_some_and(names_sdh),
                    title,
                });
            }
            _ => {}
        }
    }
    facts
}

fn apply_video(main: &Trak, movie: &Movie, facts: &mut ContainerFacts) {
    let Some(entry) = main.entry.as_ref() else {
        return;
    };
    let cfg = entry.config.unwrap_or_default();
    let vcodec = video_codec(entry.format, entry.object_type);
    facts.vcodec = vcodec;
    facts.video_sample_entry = vcodec.map(|_| entry.format);
    let entry_size = (entry.width > 0 && entry.height > 0)
        .then(|| (u32::from(entry.width), u32::from(entry.height)));
    let size = entry_size.or(main.tkhd_size.filter(|(w, h)| *w > 0 && *h > 0));
    facts.width = size.map(|s| s.0).or(cfg.width);
    facts.height = size.map(|s| s.1).or(cfg.height);
    facts.bit_depth = cfg.bit_depth.or(match vcodec {
        Some(VideoCodec::Mpeg2 | VideoCodec::Vc1) => Some(8),
        _ => None,
    });
    // The average over the whole table, leaving out the last sample: muxers invent its
    // duration (often to match the movie length), and on a millisecond clock one bad
    // sample is enough to turn 23.976 into 24. The clock is first reduced to the
    // timestamps' real quantum so the rounding allowance is honest. Only the first entry
    // when the table is not fully in hand.
    let rate = main.stts.and_then(|s| {
        let timescale = u128::from(main.timescale);
        if s.complete && s.frames > 1 {
            let g = codec::gcd(s.quantum, timescale).max(1);
            let ticks = s.ticks.checked_sub(u128::from(s.last_delta))?;
            codec::frame_rate(u64::try_from(timescale / g).ok()?, ticks / g, s.frames - 1)
        } else {
            codec::frame_rate(u64::from(main.timescale), u128::from(s.first_delta), 1)
        }
    });
    if let Some((num, den)) = rate {
        facts.fps_num = Some(num);
        facts.fps_den = Some(den);
    }
    // A separate enhancement-layer track (no base layer) describes the main video.
    let dovi = main.dovi.or_else(|| {
        movie
            .traks
            .iter()
            .filter(|t| t.handler == Some(*b"vide") && !std::ptr::eq(*t, main))
            .find_map(|t| t.dovi.filter(|d| !d.bl_present))
    });
    let class = codec::classify_hdr(&HdrEvidence {
        container: entry.colr,
        bitstream: cfg.colour,
        alt_transfer: cfg.alt_transfer,
        dovi,
        hdr10plus: cfg.hdr10plus,
        static_metadata: entry.static_metadata || cfg.static_metadata,
        bit_depth: facts.bit_depth,
    });
    facts.hdr = class.hdr;
    facts.dv_profile = class.dv_profile;
    facts.dv_bl_compat = class.dv_bl_compat;
    facts.dv_has_el = class.dv_has_el;
    facts.hdr_evidence = class.evidence;
}

// ---------------------------------------------------------------------------------------
// Strings
// ---------------------------------------------------------------------------------------

/// Packed ISO 639-2/T (three 5-bit letters + 0x60), or a Macintosh language code below
/// 0x400. `und` and the QuickTime "unspecified" 0x7FFF are undetermined.
fn mdhd_language(code: u16) -> Option<String> {
    let code = code & 0x7FFF;
    if code < 0x400 {
        return MAC_LANGUAGES
            .get(usize::from(code))
            .map(|l| (*l).to_owned());
    }
    let letters = [(code >> 10) & 0x1F, (code >> 5) & 0x1F, code & 0x1F].map(|c| c as u8 + 0x60);
    if !letters.iter().all(u8::is_ascii_lowercase) || &letters == b"und" {
        return None;
    }
    Some(letters.iter().map(|c| char::from(*c)).collect())
}

/// `hdlr` name: NUL-terminated UTF-8 (ISO) or a Pascal string (QuickTime). Muxer
/// boilerplate ("SoundHandler", "Core Media Video", "GPAC ISO Audio Handler", ...) is not
/// a title.
fn handler_name(raw: &[u8]) -> Option<String> {
    let raw = match raw.split_first() {
        Some((&len, rest))
            if usize::from(len) == rest.len() || usize::from(len) + 1 == rest.len() =>
        {
            &rest[..usize::from(len).min(rest.len())]
        }
        _ => raw,
    };
    let name = c_string(raw)?;
    let lower = name.to_ascii_lowercase();
    let boilerplate = lower.contains("handler")
        || lower.starts_with("core media")
        || lower.starts_with("apple ")
        || lower.starts_with("iso media")
        || lower.starts_with("mainconcept")
        || lower.starts_with("l-smash");
    (!boilerplate).then_some(name)
}

/// A user-data string in any of the three layouts seen in the wild: an iTunes-style
/// `data` atom, a QuickTime international string (u16 length + u16 language), or raw
/// bytes.
fn udta_string(body: &[u8]) -> Option<String> {
    if body.get(4..8) == Some(b"data") {
        return text(body.get(16..)?);
    }
    if let Some(len) = be16(body, 0)
        && usize::from(len) + 4 == body.len()
    {
        return text(&body[4..]);
    }
    text(body)
}

fn c_string(raw: &[u8]) -> Option<String> {
    let end = raw.iter().position(|c| *c == 0).unwrap_or(raw.len());
    text(&raw[..end])
}

fn trim_nul(b: &[u8]) -> &[u8] {
    let end = b.iter().rposition(|x| *x != 0).map_or(0, |i| i + 1);
    &b[..end]
}

fn text(b: &[u8]) -> Option<String> {
    let lossy = String::from_utf8_lossy(trim_nul(b));
    let trimmed = lossy.trim();
    (!trimmed.is_empty()).then(|| trimmed.chars().take(MAX_TEXT_CHARS).collect())
}

// ---------------------------------------------------------------------------------------
// Box primitives
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct BoxHdr {
    typ: [u8; 4],
    /// Whole box size including the header; `None` means "to the end of the file".
    size: Option<u64>,
    /// Header length: 8, 16 with `largesize`, plus 16 for a `uuid` user type.
    len: usize,
}

enum Hdr {
    Ok(BoxHdr),
    Short,
    Bad,
}

fn read_box(b: &[u8]) -> Hdr {
    let (Some(size32), Some(typ)) = (be32(b, 0), b.get(4..8)) else {
        return Hdr::Short;
    };
    let typ: [u8; 4] = [typ[0], typ[1], typ[2], typ[3]];
    let mut len = 8usize;
    let size = match size32 {
        0 => None,
        1 => {
            let Some(large) = be64(b, 8) else {
                return Hdr::Short;
            };
            len = 16;
            Some(large)
        }
        s => Some(u64::from(s)),
    };
    if &typ == b"uuid" {
        len += 16;
        if b.len() < len {
            return Hdr::Short;
        }
    }
    if size.is_some_and(|s| s < len as u64) {
        return Hdr::Bad;
    }
    Hdr::Ok(BoxHdr { typ, size, len })
}

#[derive(Clone, Copy)]
struct Child<'a> {
    typ: [u8; 4],
    body: &'a [u8],
    complete: bool,
}

/// Child boxes of a container's (possibly truncated) payload. A child running past the
/// payload is yielded truncated with `complete == false` and ends the iteration.
fn boxes(data: &[u8]) -> impl Iterator<Item = Child<'_>> {
    let mut pos = 0usize;
    let mut budget = MAX_CHILDREN;
    std::iter::from_fn(move || {
        let rest = data.get(pos..).filter(|r| !r.is_empty())?;
        budget = budget.checked_sub(1)?;
        let Hdr::Ok(h) = read_box(rest) else {
            pos = data.len();
            return None;
        };
        let size = h.size.unwrap_or(rest.len() as u64);
        if size <= rest.len() as u64 {
            pos += size as usize;
            Some(Child {
                typ: h.typ,
                body: &rest[h.len..size as usize],
                complete: true,
            })
        } else {
            pos = data.len();
            Some(Child {
                typ: h.typ,
                body: &rest[h.len..],
                complete: false,
            })
        }
    })
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    let s = b.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    let s = b.get(at..at.checked_add(8)?)?;
    Some(u64::from_be_bytes(s.try_into().ok()?))
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) use tests::{local_fixture, subtitled_fixture};

#[cfg(test)]
mod tests {
    use super::super::codec::tests::{X264_HI10P_AVCC, crafted_hevc_sps, hex, hvcc_with_sps};
    use super::super::model::HdrFormat;
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn local_fixture() -> Vec<u8> {
        film_fixture(&[])
    }

    /// The same film with full English dialogue subtitles.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn subtitled_fixture() -> Vec<u8> {
        film_fixture(&[trak(3, false, b"sbtl", "eng", tx3g(false), &[], None)])
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn film_fixture(subtitles: &[Vec<u8>]) -> Vec<u8> {
        let video = trak(
            1,
            true,
            b"vide",
            "und",
            visual(b"avc1", 1280, 720, &[]),
            &[],
            None,
        );
        let audio = trak(
            2,
            true,
            b"soun",
            "eng",
            audio(b"mp4a", 2, &[esds_aac(&[0x11, 0xB0])]),
            &[],
            None,
        );
        [
            ftyp(),
            bx(b"mdat", &vec![0; 1 << 20]),
            movie_box(&[&[video, audio], subtitles].concat()),
            bx(b"free", &vec![0; 256 * 1024]),
        ]
        .concat()
    }

    fn bx(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        [
            ((payload.len() + 8) as u32).to_be_bytes().to_vec(),
            typ.to_vec(),
            payload.to_vec(),
        ]
        .concat()
    }

    fn full(typ: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![version];
        p.extend(&flags.to_be_bytes()[1..]);
        p.extend_from_slice(payload);
        bx(typ, &p)
    }

    fn container(typ: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
        bx(typ, &children.concat())
    }

    /// A box header claiming `declared` total bytes, body not materialised.
    fn header_only(typ: &[u8; 4], declared: u64) -> Vec<u8> {
        [(declared as u32).to_be_bytes().to_vec(), typ.to_vec()].concat()
    }

    fn ftyp() -> Vec<u8> {
        bx(b"ftyp", b"isom\x00\x00\x02\x00isomiso2avc1mp41")
    }

    fn mvhd(timescale: u32, duration: u32) -> Vec<u8> {
        let mut p = vec![0u8; 8];
        p.extend(timescale.to_be_bytes());
        p.extend(duration.to_be_bytes());
        p.resize(96, 0);
        full(b"mvhd", 0, 0, &p)
    }

    fn tkhd(id: u32, enabled: bool, w: u32, h: u32) -> Vec<u8> {
        let mut p = vec![0u8; 8];
        p.extend(id.to_be_bytes());
        p.resize(72, 0);
        p.extend((w << 16).to_be_bytes());
        p.extend((h << 16).to_be_bytes());
        full(b"tkhd", 0, if enabled { 3 } else { 2 }, &p)
    }

    fn mdhd(timescale: u32, duration: u32, lang: &str) -> Vec<u8> {
        let mut p = vec![0u8; 8];
        p.extend(timescale.to_be_bytes());
        p.extend(duration.to_be_bytes());
        let l = lang.as_bytes();
        let packed =
            (u16::from(l[0] - 0x60) << 10) | (u16::from(l[1] - 0x60) << 5) | u16::from(l[2] - 0x60);
        p.extend(packed.to_be_bytes());
        p.extend([0, 0]);
        full(b"mdhd", 0, 0, &p)
    }

    fn hdlr(handler: &[u8; 4], name: &str) -> Vec<u8> {
        let mut p = vec![0u8; 4];
        p.extend(handler);
        p.extend([0u8; 12]);
        p.extend(name.as_bytes());
        p.push(0);
        full(b"hdlr", 0, 0, &p)
    }

    fn visual(format: &[u8; 4], w: u16, h: u16, children: &[Vec<u8>]) -> Vec<u8> {
        let mut p = vec![0u8; 6];
        p.extend(1u16.to_be_bytes());
        p.extend([0u8; 16]);
        p.extend(w.to_be_bytes());
        p.extend(h.to_be_bytes());
        p.extend([0, 0x48, 0, 0, 0, 0x48, 0, 0, 0, 0, 0, 0, 0, 1]);
        p.extend([0u8; 32]);
        p.extend([0, 0x18, 0xFF, 0xFF]);
        assert_eq!(p.len(), 78);
        p.extend(children.concat());
        bx(format, &p)
    }

    fn audio(format: &[u8; 4], channels: u16, children: &[Vec<u8>]) -> Vec<u8> {
        let mut p = vec![0u8; 6];
        p.extend(1u16.to_be_bytes());
        p.extend([0u8; 8]);
        p.extend(channels.to_be_bytes());
        p.extend(16u16.to_be_bytes());
        p.extend([0u8; 4]);
        p.extend((48000u32 << 16).to_be_bytes());
        p.extend(children.concat());
        bx(format, &p)
    }

    fn tx3g(forced: bool) -> Vec<u8> {
        let mut p = vec![0u8; 6];
        p.extend(1u16.to_be_bytes());
        p.extend(if forced { 0x8000_0000u32 } else { 0 }.to_be_bytes());
        p.extend([0u8; 30]);
        bx(b"tx3g", &p)
    }

    fn stsd(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut p = (entries.len() as u32).to_be_bytes().to_vec();
        p.extend(entries.concat());
        full(b"stsd", 0, 0, &p)
    }

    fn stts(entries: &[(u32, u32)]) -> Vec<u8> {
        let mut p = (entries.len() as u32).to_be_bytes().to_vec();
        for (n, d) in entries {
            p.extend(n.to_be_bytes());
            p.extend(d.to_be_bytes());
        }
        full(b"stts", 0, 0, &p)
    }

    fn trak(
        id: u32,
        enabled: bool,
        handler: &[u8; 4],
        lang: &str,
        entry: Vec<u8>,
        extra_stbl: &[Vec<u8>],
        udta: Option<Vec<u8>>,
    ) -> Vec<u8> {
        let timescale = match handler {
            b"vide" => 24000,
            b"soun" => 48000,
            _ => 1000,
        };
        let mut stbl = vec![stsd(&[entry])];
        stbl.extend_from_slice(extra_stbl);
        let minf = container(b"minf", &[container(b"stbl", &stbl)]);
        let mdia = container(
            b"mdia",
            &[
                mdhd(timescale, timescale * 60, lang),
                hdlr(handler, "SoundHandler"),
                minf,
            ],
        );
        let mut children = vec![tkhd(id, enabled, 1920, 1080), mdia];
        if let Some(u) = udta {
            children.push(u);
        }
        container(b"trak", &children)
    }

    fn dac3(acmod: u32, lfe: u32) -> Vec<u8> {
        // fscod 0, bsid 8, bsmod 0, acmod, lfeon, bit_rate_code 15
        let v = (8 << 17) | (acmod << 11) | (lfe << 10) | (15 << 5);
        bx(b"dac3", &v.to_be_bytes()[1..])
    }

    fn dec3(acmod: u32, lfe: u32, chan_loc: Option<u32>) -> Vec<u8> {
        let mut w = super::super::codec::tests::BitWriter::default();
        w.u(13, 768)
            .u(3, 0)
            .u(2, 0)
            .u(5, 16)
            .u(1, 0)
            .u(1, 0)
            .u(3, 0)
            .u(3, u64::from(acmod))
            .u(1, u64::from(lfe))
            .u(3, 0);
        match chan_loc {
            Some(loc) => w.u(4, 1).u(9, u64::from(loc)),
            None => w.u(4, 0).u(1, 0),
        };
        let mut bytes = w.finish_rbsp();
        bytes.pop(); // drop the rbsp stop byte; the box is exactly 3 or 4 bytes + padding
        bx(b"dec3", &bytes)
    }

    fn esds_aac(asc: &[u8]) -> Vec<u8> {
        let mut dsi = vec![5, asc.len() as u8];
        dsi.extend(asc);
        let mut dcd = vec![
            4,
            (13 + dsi.len()) as u8,
            0x40,
            0x15,
            0,
            0,
            0,
            0,
            0x01,
            0xF4,
            0,
            0,
            0x01,
            0xF4,
            0,
        ];
        dcd.extend(&dsi);
        let mut es = vec![3, (3 + dcd.len() + 3) as u8, 0, 1, 0];
        es.extend(&dcd);
        es.extend([6, 1, 2]);
        full(b"esds", 0, 0, &es)
    }

    fn dovi(profile: u8, level: u8, el_: bool, bl: bool, compat: u8) -> Vec<u8> {
        let mut rec = vec![
            1,
            0,
            (profile << 1) | (level >> 5),
            ((level & 31) << 3) | 0b100 | (u8::from(el_) << 1) | u8::from(bl),
            compat << 4,
        ];
        rec.resize(24, 0);
        rec
    }

    fn movie_box(traks: &[Vec<u8>]) -> Vec<u8> {
        let mut children = vec![mvhd(1000, 5_400_000)];
        children.extend_from_slice(traks);
        container(b"moov", &children)
    }

    fn main_traks() -> Vec<Vec<u8>> {
        let avc = visual(b"avc1", 1920, 1080, &[bx(b"avcC", &hex(X264_HI10P_AVCC))]);
        vec![
            trak(1, true, b"vide", "und", avc, &[stts(&[(1000, 1001)])], None),
            trak(
                2,
                true,
                b"soun",
                "jpn",
                audio(b"mp4a", 2, &[esds_aac(&[0x11, 0xB0])]),
                &[],
                None,
            ),
            trak(
                3,
                false,
                b"soun",
                "eng",
                audio(b"ec-3", 2, &[dec3(7, 1, Some(0x002))]),
                &[],
                None,
            ),
            trak(4, false, b"sbtl", "eng", tx3g(true), &[], None),
            trak(
                5,
                false,
                b"soun",
                "eng",
                audio(b"ac-3", 2, &[dac3(7, 1)]),
                &[],
                Some(container(b"udta", &[bx(b"name", b"Director's Commentary")])),
            ),
        ]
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

    fn check_main(f: &ContainerFacts) {
        assert_eq!(f.container, Container::Mp4);
        assert_eq!(
            (f.vcodec, f.bit_depth, f.width, f.height),
            (Some(VideoCodec::Avc), Some(10), Some(1920), Some(1080))
        );
        assert_eq!((f.fps_num, f.fps_den), (Some(24000), Some(1001)));
        assert_eq!(f.duration_ms, Some(5_400_000));
        assert_eq!(f.cues, CuesState::Unknown);
        assert!(f.tracks_complete);
        type Row<'a> = (u32, AudioCodec, Option<u8>, Option<&'a str>, bool);
        let a: Vec<Row<'_>> = f
            .audio_tracks
            .iter()
            .map(|a| {
                (
                    a.track_idx,
                    a.codec,
                    a.channels,
                    a.lang.as_deref(),
                    a.is_commentary,
                )
            })
            .collect();
        assert_eq!(
            a,
            [
                (2, AudioCodec::Aac, Some(6), Some("jpn"), false),
                (3, AudioCodec::Eac3, Some(8), Some("eng"), false),
                (5, AudioCodec::Ac3, Some(6), Some("eng"), true),
            ]
        );
        assert!(f.audio_tracks[0].is_default && !f.audio_tracks[1].is_default);
        assert_eq!(
            f.audio_tracks[0].title, None,
            "handler boilerplate is not a title"
        );
        assert_eq!(f.sub_tracks.len(), 1);
        assert_eq!(
            (f.sub_tracks[0].codec, f.sub_tracks[0].is_forced),
            (SubCodec::Tx3g, true)
        );
    }

    #[test]
    fn faststart_moov() {
        let f = [
            ftyp(),
            movie_box(&main_traks()),
            header_only(b"mdat", 9_000_000),
        ]
        .concat();
        let mut bytes = SparseBytes::new(Some(9_000_000 + f.len() as u64));
        bytes.insert(0, f);
        check_main(&done(parse_mp4(&bytes)));
    }

    #[test]
    fn moov_after_mdat_costs_one_hop() {
        let head = [ftyp(), header_only(b"mdat", 50_000_000)].concat();
        let moov = movie_box(&main_traks());
        let moov_at = (ftyp().len() + 50_000_000 - 8 + 8) as u64; // mdat size counts its header
        let moov_at = moov_at - 8 + 8;
        let total = moov_at + moov.len() as u64;
        let mut bytes = SparseBytes::new(Some(total));
        bytes.insert(0, head.clone());
        let Step::Need { offset, len } = parse_mp4(&bytes) else {
            panic!()
        };
        assert_eq!(offset, ftyp().len() as u64 + 50_000_000);
        assert_eq!(len, moov.len() as u64, "the small tail is fetched whole");
        bytes.insert(offset, moov);
        check_main(&done(parse_mp4(&bytes)));
    }

    #[test]
    fn hevc_dolby_vision_and_colr() {
        let hvcc = bx(b"hvcC", &hvcc_with_sps(&crafted_hevc_sps(9, 16, 9), &[]));
        let entry = visual(
            b"hvc1",
            3840,
            2160,
            &[hvcc.clone(), bx(b"dvvC", &dovi(8, 6, false, true, 1))],
        );
        let f = [
            ftyp(),
            movie_box(&[trak(
                1,
                true,
                b"vide",
                "und",
                entry,
                &[stts(&[(10, 1001)])],
                None,
            )]),
        ]
        .concat();
        let facts = done(parse_mp4(&sparse(&f)));
        assert_eq!(
            (
                facts.vcodec,
                facts.hdr,
                facts.dv_profile,
                facts.dv_bl_compat
            ),
            (Some(VideoCodec::Hevc), HdrFormat::DvHdr10, Some(8), Some(1))
        );
        assert_eq!(
            (facts.width, facts.height, facts.bit_depth),
            (Some(3840), Some(2160), Some(10))
        );
        // The sample entry is kept: Safari takes `hvc1` but not `hev1` in a file.
        assert_eq!(facts.video_sample_entry, Some(*b"hvc1"));
        // dvh1 profile 5
        let p5 = visual(
            b"dvh1",
            3840,
            2160,
            &[hvcc.clone(), bx(b"dvcC", &dovi(5, 6, false, true, 0))],
        );
        let f = [
            ftyp(),
            movie_box(&[trak(1, true, b"vide", "und", p5, &[], None)]),
        ]
        .concat();
        assert_eq!(done(parse_mp4(&sparse(&f))).hdr, HdrFormat::Dv);
        // HLG from colr nclx alone (bitstream without a colour description)
        let sdr_less = bx(b"hvcC", &hvcc_with_sps(&crafted_hevc_sps(2, 2, 2), &[]));
        let mut nclx = b"nclx".to_vec();
        nclx.extend([0, 9, 0, 18, 0, 9, 0x80]);
        let hlg = visual(b"hev1", 3840, 2160, &[sdr_less, bx(b"colr", &nclx)]);
        let f = [
            ftyp(),
            movie_box(&[trak(1, true, b"vide", "und", hlg, &[], None)]),
        ]
        .concat();
        let facts = done(parse_mp4(&sparse(&f)));
        assert_eq!((facts.hdr, facts.hdr_evidence), (HdrFormat::Hlg, true));
        assert_eq!(facts.video_sample_entry, Some(*b"hev1"));
    }

    #[test]
    fn large_moov_reads_trak_by_trak() {
        // moov > 512 KiB: trak 1 carries a huge stsz, trak 2 starts past the first window.
        let entry = visual(b"avc1", 1920, 1080, &[bx(b"avcC", &hex(X264_HI10P_AVCC))]);
        let stsz_size = 900_000u64;
        let stbl_head = [
            stsd(&[entry]),
            stts(&[(1000, 1001)]),
            header_only(b"stsz", stsz_size),
        ]
        .concat();
        let stbl_size = 8 + stbl_head.len() as u64 + stsz_size - 8;
        let minf_size = 8 + stbl_size;
        let mdia_prefix = [
            mdhd(24000, 24000 * 60, "und"),
            hdlr(b"vide", "VideoHandler"),
        ]
        .concat();
        let mdia_size = 8 + mdia_prefix.len() as u64 + minf_size;
        let tk = tkhd(1, true, 1920, 1080);
        let trak1_size = 8 + tk.len() as u64 + mdia_size;
        let trak2 = trak(
            2,
            true,
            b"soun",
            "eng",
            audio(b"ac-3", 2, &[dac3(7, 1)]),
            &[],
            None,
        );
        let mv = mvhd(1000, 60_000);
        let moov_size = 8 + mv.len() as u64 + trak1_size + trak2.len() as u64;
        let mut first = ftyp();
        first.extend(header_only(b"moov", moov_size));
        first.extend(&mv);
        let trak1_at = first.len() as u64;
        first.extend(header_only(b"trak", trak1_size));
        first.extend(&tk);
        first.extend(header_only(b"mdia", mdia_size));
        first.extend(&mdia_prefix);
        first.extend(header_only(b"minf", minf_size));
        first.extend(header_only(b"stbl", stbl_size));
        first.extend(&stbl_head);
        first.resize(65_536, 0);
        let trak2_at = trak1_at + trak1_size;
        let total = trak2_at + trak2.len() as u64 + 10_000_000;
        let mut bytes = SparseBytes::new(Some(total));
        bytes.insert(0, first);
        let partial = parse_mp4_partial(&bytes).unwrap();
        assert!(!partial.tracks_complete);
        assert_eq!(
            (partial.vcodec, partial.bit_depth),
            (Some(VideoCodec::Avc), Some(10))
        );
        let Step::Need { offset, len } = parse_mp4(&bytes) else {
            panic!()
        };
        // 32 KiB at the trak start, clamped to what is left of the moov.
        assert_eq!(
            (offset, len),
            (trak2_at, TRAK_WINDOW.min(trak2.len() as u64))
        );
        bytes.insert(trak2_at, trak2.clone());
        let facts = done(parse_mp4(&bytes));
        assert!(facts.tracks_complete);
        assert_eq!(
            facts
                .audio_tracks
                .iter()
                .map(|a| (a.codec, a.channels))
                .collect::<Vec<_>>(),
            [(AudioCodec::Ac3, Some(6))]
        );
        assert_eq!(facts.duration_ms, Some(60_000));
    }

    #[test]
    fn small_moov_straddling_the_window_is_fetched_whole() {
        let mut traks = main_traks();
        traks.push(container(b"udta", &[bx(b"free", &vec![0u8; 100_000])]));
        let moov = movie_box(&traks);
        let f = [ftyp(), bx(b"free", &vec![0u8; 30_000]), moov.clone()].concat();
        let moov_at = (f.len() - moov.len()) as u64;
        let bytes = sparse(&f);
        let Step::Need { offset, len } = parse_mp4(&bytes) else {
            panic!()
        };
        assert_eq!((offset, len), (moov_at, moov.len() as u64));
    }

    #[test]
    fn languages_titles_and_chapter_tracks() {
        let elng = full(b"elng", 0, 0, b"pt-BR\0");
        let audio_trak = {
            let minf = container(
                b"minf",
                &[container(
                    b"stbl",
                    &[stsd(&[audio(b"Opus", 2, &[bx(b"dOps", &[0, 6, 0, 0])])])],
                )],
            );
            let mdia = container(
                b"mdia",
                &[
                    mdhd(48000, 48000, "por"),
                    hdlr(b"soun", "Portugu\u{ea}s"),
                    elng,
                    minf,
                ],
            );
            container(b"trak", &[tkhd(2, true, 0, 0), mdia])
        };
        let chap_ref = container(b"tref", &[bx(b"chap", &9u32.to_be_bytes())]);
        let video = {
            let minf = container(
                b"minf",
                &[container(
                    b"stbl",
                    &[stsd(&[visual(
                        b"avc1",
                        640,
                        360,
                        &[bx(b"avcC", &hex(X264_HI10P_AVCC))],
                    )])],
                )],
            );
            let mdia = container(
                b"mdia",
                &[mdhd(25, 25, "und"), hdlr(b"vide", "Core Media Video"), minf],
            );
            container(b"trak", &[tkhd(1, true, 640, 360), chap_ref, mdia])
        };
        let kind = full(b"kind", 0, 0, b"urn:mpeg:dash:role:2011\0caption\0");
        let subs = trak(
            3,
            true,
            b"subt",
            "eng",
            bx(b"wvtt", &[0u8; 8]),
            &[],
            Some(container(b"udta", &[kind])),
        );
        let chapters = trak(9, false, b"text", "eng", bx(b"text", &[0u8; 8]), &[], None);
        let f = [ftyp(), movie_box(&[video, audio_trak, subs, chapters])].concat();
        let facts = done(parse_mp4(&sparse(&f)));
        let a = &facts.audio_tracks[0];
        assert_eq!(
            (a.codec, a.channels, a.lang.as_deref(), a.title.as_deref()),
            (
                AudioCodec::Opus,
                Some(6),
                Some("pt-BR"),
                Some("Portugu\u{ea}s")
            )
        );
        assert_eq!(
            facts.sub_tracks.len(),
            1,
            "the chapter text track is not a subtitle"
        );
        assert_eq!(
            (facts.sub_tracks[0].codec, facts.sub_tracks[0].is_sdh),
            (SubCodec::Webvtt, true)
        );
        assert_eq!(facts.sub_tracks[0].lang.as_deref(), Some("eng"));
        assert_eq!(mdhd_language(0x55C4), None, "und");
        assert_eq!(
            mdhd_language(0).as_deref(),
            Some("eng"),
            "Macintosh English"
        );
        assert_eq!(mdhd_language(0x7FFF), None);
    }

    #[test]
    fn largesize_and_uuid_boxes() {
        let mut mdat = 1u32.to_be_bytes().to_vec();
        mdat.extend(b"mdat");
        mdat.extend(16u64.to_be_bytes());
        let mut uuid = 24u32.to_be_bytes().to_vec();
        uuid.extend(b"uuid");
        uuid.extend([7u8; 16]);
        let f = [ftyp(), uuid, mdat, movie_box(&main_traks())].concat();
        check_main(&done(parse_mp4(&sparse(&f))));
    }

    /// The `stts` of a real ffmpeg remux of a 1 s 23.976 MKV into MP4: a 16 kHz clock
    /// stepping in millisecond multiples (656/672), the last sample padded to 1.000 s.
    #[test]
    fn millisecond_quantised_stts_snaps() {
        let table = [
            (1, 656),
            (2, 672),
            (1, 656),
            (3, 672),
            (1, 656),
            (2, 672),
            (1, 656),
            (3, 672),
            (1, 656),
            (2, 672),
            (1, 656),
            (2, 672),
            (1, 656),
            (2, 672),
            (1, 656),
        ];
        let hvcc = bx(b"hvcC", &hvcc_with_sps(&crafted_hevc_sps(9, 16, 9), &[]));
        let entry = visual(b"hvc1", 640, 360, &[hvcc]);
        let minf = container(
            b"minf",
            &[container(b"stbl", &[stsd(&[entry]), stts(&table)])],
        );
        let mdia = container(
            b"mdia",
            &[
                mdhd(16000, 16000, "und"),
                hdlr(b"vide", "VideoHandler"),
                minf,
            ],
        );
        let tk = container(b"trak", &[tkhd(1, true, 640, 360), mdia]);
        let f = [ftyp(), movie_box(&[tk])].concat();
        let facts = done(parse_mp4(&sparse(&f)));
        assert_eq!((facts.fps_num, facts.fps_den), (Some(24000), Some(1001)));
    }

    #[test]
    fn channel_boxes() {
        assert_eq!(ac3_channels(&dac3(7, 1)[8..]), Some(6));
        assert_eq!(ac3_channels(&dac3(2, 0)[8..]), Some(2));
        assert_eq!(eac3_channels(&dec3(7, 1, None)[8..]), Some(6));
        assert_eq!(
            eac3_channels(&dec3(7, 1, Some(0x002))[8..]),
            Some(8),
            "5.1 + Lrs/Rrs"
        );
        assert_eq!(
            eac3_channels(&dec3(7, 1, Some(0x001))[8..]),
            Some(8),
            "5.1 + Lc/Rc"
        );
        assert_eq!(
            eac3_channels(&dec3(7, 1, Some(0x100))[8..]),
            Some(7),
            "5.1 + LFE2"
        );
        assert_eq!(parse_esds(&esds_aac(&[0x12, 0x10])[8..]).channels, Some(2));
        assert_eq!(
            parse_esds(&esds_aac(&[0x12, 0x10])[8..]).object_type,
            Some(0x40)
        );
    }

    #[test]
    fn rejects_non_mp4_and_handles_garbage() {
        let mut b = SparseBytes::new(Some(1000));
        b.insert(0, vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81]);
        assert_eq!(parse_mp4(&b), Step::Fail("not mp4"));
        assert_eq!(
            parse_mp4(&SparseBytes::new(Some(1 << 30))),
            Step::Need {
                offset: 0,
                len: FIRST_WINDOW
            }
        );
        let base = [ftyp(), movie_box(&main_traks()), header_only(b"mdat", 1000)].concat();
        for cut in 0..base.len() {
            let mut b = SparseBytes::new(Some(base.len() as u64 + 1000));
            b.insert(0, base[..cut].to_vec());
            let _ = parse_mp4(&b);
            let _ = parse_mp4_partial(&b);
        }
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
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
            let _ = parse_mp4(&b);
            let _ = parse_mp4_partial(&b);
        }
    }

    #[test]
    fn large_moov_batches_incomplete_trak_and_co_known_sibling_in_need_many() {
        let video = container(
            b"trak",
            &[
                tkhd(1, true, 1920, 1080),
                bx(b"udta", &vec![0u8; 70 * 1024]),
                container(
                    b"mdia",
                    &[
                        mdhd(24000, 24000 * 600, "eng"),
                        hdlr(b"vide", "Video"),
                        container(
                            b"minf",
                            &[container(
                                b"stbl",
                                &[
                                    stsd(&[visual(b"hvc1", 1920, 1080, &[])]),
                                    bx(b"stsz", &vec![0u8; 460 * 1024]),
                                ],
                            )],
                        ),
                    ],
                ),
            ],
        );
        let audio_trak = container(
            b"trak",
            &[
                tkhd(2, true, 0, 0),
                container(
                    b"mdia",
                    &[
                        mdhd(48000, 48000 * 600, "eng"),
                        hdlr(b"soun", "Audio"),
                        container(
                            b"minf",
                            &[container(b"stbl", &[stsd(&[audio(b"mp4a", 2, &[])])])],
                        ),
                    ],
                ),
            ],
        );
        let moov = container(b"moov", &[mvhd(1000, 600_000), video, audio_trak]);
        assert!(moov.len() as u64 > MOOV_WHOLE_MAX);
        let file = [ftyp(), moov, bx(b"mdat", &[0u8; 64])].concat();

        let mut sparse = SparseBytes::new(Some(file.len() as u64));
        sparse.insert(0, file[..FIRST_WINDOW as usize].to_vec());
        match parse_mp4(&sparse) {
            Step::NeedMany(needs) => {
                assert_eq!(
                    needs.len(),
                    2,
                    "incomplete trak + co-known sibling should batch: {needs:?}"
                );
                for (off, len) in needs {
                    let s = off as usize;
                    let e = (off + len).min(file.len() as u64) as usize;
                    sparse.insert(off, file[s..e].to_vec());
                }
            }
            other => panic!("expected Step::NeedMany with 2 co-known windows, got {other:?}"),
        }
        match parse_mp4(&sparse) {
            Step::Done(facts) => {
                assert!(facts.tracks_complete);
                assert_eq!(facts.vcodec, Some(VideoCodec::Hevc));
                assert_eq!(facts.audio_tracks.len(), 1);
            }
            other => panic!("expected Step::Done after one batched round, got {other:?}"),
        }
    }
}
