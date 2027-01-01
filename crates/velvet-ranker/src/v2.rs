//! A hard veto bitmask, lexicographic key and provenance word for every
//! candidate. See `docs/BYTE-TRUTH.md` for the wire layout.

mod audio;
mod score;

use std::cmp::Reverse;

use velvet_proto::{
    AudioOutputProfile, DeviceProfile, DolbyVisionProfile, OpticalAudioBadge, StreamCandidate,
};

use crate::{KernelRelease, MOVIE_DEFAULT_DURATION_SECS};

// ---------------------------------------------------------------------------
// Veto bits
// ---------------------------------------------------------------------------

pub const VETO_CODEC_UNSUPPORTED: u32 = 1 << 0;
pub const VETO_HI10P_NO_HW_DECODE: u32 = 1 << 1;
pub const VETO_DV_EL_UNSUPPORTED: u32 = 1 << 2;
pub const VETO_OVER_LINK: u32 = 1 << 3;
pub const VETO_CAM: u32 = 1 << 4;
pub const VETO_3D_SBS: u32 = 1 << 5;
pub const VETO_LEGACY_CONTAINER: u32 = 1 << 6;
pub const VETO_NOT_SEEKABLE: u32 = 1 << 7;
pub const VETO_ORDERED_CHAPTERS: u32 = 1 << 8;
pub const VETO_IDENTITY_AMBIGUOUS: u32 = 1 << 9;
pub const VETO_NO_TARGET_SUB_OR_AUDIO: u32 = 1 << 10;
pub const VETO_OUTCOME_FAILED: u32 = 1 << 11;
pub const VETO_OVER_RESOLUTION: u32 = 1 << 12;

/// Plain-word hardware-truth reason for the first active veto bit, for the
/// source picker's dimmed veto row. Returns `None` when feasible (`veto == 0`).
pub fn veto_line(veto: u32) -> Option<&'static str> {
    if veto == 0 {
        return None;
    }
    if veto & (VETO_HI10P_NO_HW_DECODE | VETO_CODEC_UNSUPPORTED | VETO_LEGACY_CONTAINER) != 0 {
        Some("This TV can\u{2019}t play this video format")
    } else if veto & VETO_DV_EL_UNSUPPORTED != 0 {
        Some("This TV can\u{2019}t show this Dolby Vision")
    } else if veto & VETO_OVER_RESOLUTION != 0 {
        Some("Higher resolution than this TV plays")
    } else if veto & VETO_OVER_LINK != 0 {
        Some("Too heavy for this connection")
    } else if veto & VETO_CAM != 0 {
        Some("Recorded in a cinema")
    } else if veto & VETO_3D_SBS != 0 {
        Some("3D side-by-side picture")
    } else if veto & VETO_NOT_SEEKABLE != 0 {
        Some("Can\u{2019}t skip or resume in this file")
    } else if veto & VETO_ORDERED_CHAPTERS != 0 {
        Some("Split across files this TV can\u{2019}t join")
    } else if veto & VETO_IDENTITY_AMBIGUOUS != 0 {
        Some("Looks like a different episode")
    } else if veto & VETO_NO_TARGET_SUB_OR_AUDIO != 0 {
        Some("No subtitles or dub in your language")
    } else if veto & VETO_OUTCOME_FAILED != 0 {
        Some("Failed to play on this TV twice")
    } else {
        Some("Not recommended for this TV")
    }
}

/// Audio presence bits for [`ContainerTruth::audio_codec_mask`].
pub const AUDIO_AAC: u16 = 1 << 0;
pub const AUDIO_AC3: u16 = 1 << 1;
pub const AUDIO_EAC3: u16 = 1 << 2;
pub const AUDIO_DTS: u16 = 1 << 3;
pub const AUDIO_DTS_HD: u16 = 1 << 4;
pub const AUDIO_TRUEHD: u16 = 1 << 5;
pub const AUDIO_PCM: u16 = 1 << 6;
pub const AUDIO_FLAC: u16 = 1 << 7;
pub const AUDIO_OPUS: u16 = 1 << 8;
pub const AUDIO_OTHER: u16 = 1 << 9;

use crate::codes::{BLURAY, REMUX, TAG_UPSCALE, WEBDL, WEBRIP};

// ---------------------------------------------------------------------------
// Public inputs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Domain {
    #[default]
    Movie,
    Tv,
    Anime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioMode {
    /// Original audio with subtitles in the viewer's language.
    #[default]
    Original,
    Sub,
    Dub,
    DualPreferred,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CurationTier {
    #[default]
    None,
    Alt,
    Best,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IdentityTier {
    /// Conflicting episode or work evidence: always vetoed.
    Ambiguous,
    /// No conflicting evidence.
    #[default]
    Plausible,
    /// Title, year or episode explicitly match.
    Exact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TruthContainer {
    Mkv,
    Mp4,
    Ts,
    Avi,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruthCodec {
    Avc,
    Hevc,
    Av1,
    Vp9,
    Mpeg2,
    Vc1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruthHdr {
    Sdr,
    Hlg,
    Hdr10,
    Hdr10Plus,
    Dv,
    DvHdr10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TruthCues {
    Present,
    Absent,
    #[default]
    Unknown,
}

/// Verified container facts for one file, already reduced to what the kernel
/// needs. Audio and subtitle evidence only counts *eligible* tracks: the
/// viewer's or the original language (or undetermined), never commentary.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContainerTruth {
    pub container: TruthContainer,
    pub vcodec: Option<TruthCodec>,
    /// Resolution tier supplied by container preflight, or 0 when unknown.
    pub height: u16,
    pub bit_depth: u8,
    /// `None` when the container held no colour evidence at all.
    pub hdr: Option<TruthHdr>,
    pub dv_profile: Option<u8>,
    pub dv_bl_compat: Option<u8>,
    pub dv_has_el: bool,
    pub cues: TruthCues,
    pub has_ordered_chapters: bool,
    pub stereo_3d: bool,
    pub audio_codec_mask: u16,
    /// Most channels on an eligible AC-3/DTS/PCM track.
    pub optical_channels: u8,
    /// Most channels on any eligible track.
    pub best_channels: u8,
    /// Most channels on an eligible PCM/FLAC/TrueHD/DTS-HD track.
    pub lossless_channels: u8,
    /// Most channels per codec, indexed by the bit position of its `AUDIO_*`
    /// flag, so a reported codec always carries its own track's channels.
    pub channels_by_codec: [u8; 10],
    /// `AUDIO_*` flags of codecs whose chosen track is stereo (or mono).
    pub stereo_codecs: u16,
    /// `AUDIO_*` flags of codecs whose chosen track is the container default.
    pub default_codecs: u16,
    /// An eligible 2.0 track exists.
    pub has_stereo_audio: bool,
    /// Every track entry was read, so absences are meaningful.
    pub tracks_complete: bool,
    pub has_target_audio: bool,
    pub has_target_sub: bool,
    /// A target-language subtitle is ASS/SSA.
    pub has_styled_sub: bool,
    pub has_signs_songs: bool,
    pub has_dual_audio: bool,
    /// Byte size and duration of exactly this file (never a pack aggregate).
    pub verified_size_bytes: u64,
    pub verified_duration_secs: u32,
}

/// Decoder and output capabilities of one TV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceCaps {
    pub supports_hevc: bool,
    pub supports_av1: bool,
    pub supports_dolby_vision: bool,
    pub supports_dv_fel: bool,
    pub supports_hdr10: bool,
    pub has_hi10p_hw: bool,
    pub supports_ordered_chapters: bool,
    pub supports_avi: bool,
    pub audio_output: AudioOutputProfile,
    pub max_height: u16,
    pub max_bitrate_mbps: u16,
}

impl From<&DeviceProfile> for DeviceCaps {
    fn from(profile: &DeviceProfile) -> Self {
        Self {
            supports_hevc: profile.supports_hevc,
            supports_av1: profile.supports_av1,
            supports_dolby_vision: profile.supports_dolby_vision,
            supports_dv_fel: profile.supports_dv_fel,
            supports_hdr10: profile.supports_hdr10,
            has_hi10p_hw: profile.has_hi10p_hw,
            supports_ordered_chapters: profile.supports_ordered_chapters,
            supports_avi: profile.supports_container("avi"),
            audio_output: profile.audio_output,
            max_height: profile.max_height,
            max_bitrate_mbps: profile.max_bitrate_mbps,
        }
    }
}

/// What the room asked for: one value per resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RoomPrefs {
    pub domain: Domain,
    pub audio_mode: AudioMode,
    /// Runtime of the requested movie or episode, 0 for the two-hour default.
    pub duration_secs: u32,
    /// The runtime came from metadata, not a fallback guess. Only then can a
    /// release-name size veto a print for its bitrate.
    pub duration_trusted: bool,
}

/// Playback history of one file on this device model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutcomeSignal {
    pub plays_ok: u32,
    /// Decoder failures since the last successful play (a streak).
    pub decoder_fails: u32,
    pub heavy_drops: bool,
}

/// Per-candidate evidence gathered by the brain before ranking.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateSignals {
    /// Trusted Brain-owned disk origin. Keep the device's hardware limits.
    pub is_local: bool,
    /// Optional provenance badge prefix for non-local owned sources (e.g.
    /// `"Jellyfin · LAN"`, `"Plex · Direct"`, `"WebDAV · LAN"`).
    pub source_label: Option<String>,
    /// Break exact ranker ties in favor of owned LAN/local media without
    /// altering hardware-truth vetoes or quality ordering.
    pub prefer_tie: bool,
    pub identity: IdentityTier,
    /// Language and track fit, 0..=3: 0 foreign-only, 1 verified-missing-sub, 2 neutral, 3 verified.
    pub lang_fit: u8,
    /// Verified complete container with neither understood/original audio nor a viewer subtitle.
    pub lang_unfit: bool,
    /// The viewer has full subtitles off, and nothing known about the audio
    /// rules the file out. An anime without dialogue subtitles is then a
    /// neutral fit. A dub still needs its own soundtrack.
    pub dialogue_optional: bool,
    /// Cross-candidate signal: unmarked 2160p+ release with no recognized source tag in a
    /// movie pool that has real 1080p masters and no real 4K master.
    pub suspected_upscale: bool,
    pub curation: CurationTier,
    pub pin_lineage_match: bool,
    /// AVI, XviD or DivX in the release text.
    pub legacy_container: bool,
    /// Release text indicates an AVI candidate (`.avi`, or `XviD` without a
    /// conflicting non-AVI container or `DivX`). Ignored when container truth
    /// proves a non-AVI container.
    pub avi_container: bool,
    /// `size_bytes` describes exactly this file (not a season pack).
    pub size_trusted: bool,
    pub outcome: OutcomeSignal,
    pub truth: Option<ContainerTruth>,
    /// Average bitrate measured from the file (container size over duration), kbit/s.
    pub measured_kbps: Option<u32>,
}

impl Default for CandidateSignals {
    fn default() -> Self {
        Self {
            is_local: false,
            source_label: None,
            prefer_tie: false,
            identity: IdentityTier::Plausible,
            lang_fit: 2,
            lang_unfit: false,
            dialogue_optional: false,
            suspected_upscale: false,
            curation: CurationTier::None,
            pin_lineage_match: false,
            legacy_container: false,
            avi_container: false,
            size_trusted: true,
            outcome: OutcomeSignal::default(),
            truth: None,
            measured_kbps: None,
        }
    }
}

/// The kernel's verdict for one candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScoreResult {
    pub veto: u32,
    pub key: u64,
    pub why: u32,
}

/// Compare feasible wire scores without the seeder tie-breaker. The wire
/// drops five bits and adds one; the kernel gives seeders seven bits.
pub fn same_quality(left: i32, right: i32) -> bool {
    left > 0 && right > 0 && (left - 1) >> 2 == (right - 1) >> 2
}

impl ScoreResult {
    pub const fn feasible(&self) -> bool {
        self.veto == 0
    }

    /// The `i32` the wire contract has always carried. Feasible prints get a
    /// positive value that follows the key; every vetoed print gets `i32::MIN`,
    /// the value the TV's automatic fallback already skips.
    pub const fn compat_score(&self) -> i32 {
        if self.veto != 0 {
            i32::MIN
        } else {
            // The key spans bits 35..0 with curation <= 2 and domain bits <= 0xEFFC,
            // so `1 + (key >> 5)` fits comfortably in positive `i32`.
            1 + (self.key >> 5) as i32
        }
    }

    /// Total order used by [`rank_candidates_v2`]: feasible first, then key.
    pub const fn sort_key(&self) -> u64 {
        if self.veto == 0 {
            (1 << 63) | self.key
        } else {
            self.key
        }
    }

    pub fn optical_badge(&self) -> OpticalAudioBadge {
        Why(self.why).optical_badge()
    }
}

impl TruthCodec {
    fn kernel_code(self) -> u8 {
        match self {
            Self::Avc => 1,
            Self::Hevc => 2,
            Self::Av1 => 3,
            Self::Vp9 => 4,
            Self::Mpeg2 => 5,
            Self::Vc1 => 6,
        }
    }
}

#[cfg(test)]
#[test]
fn tier_1440p_orders_and_vetoes_by_height() {
    let caps = DeviceCaps::from(&DeviceProfile::fire_tv_aftdct31("test"));
    let limited = DeviceCaps {
        max_height: 1080,
        ..caps
    };
    let signals = CandidateSignals::default();
    let score = |title, caps, signals| {
        score_release_v2(
            title,
            None,
            0,
            0,
            true,
            caps,
            &RoomPrefs::default(),
            signals,
        )
    };
    let low = "Feature.1080p.WEB-DL.AVC";
    let mid = "Feature.2560x1080.WEB-DL.AVC";
    let high = "Feature.2160p.WEB-DL.AVC";
    let result = score(mid, &caps, &signals);
    assert_eq!(result.veto, 0);
    assert_eq!(Why(result.why).height(), 1440);
    assert!(score(low, &caps, &signals).key < result.key);
    assert!(result.key < score(high, &caps, &signals).key);
    assert_eq!(score(mid, &limited, &signals).veto, VETO_OVER_RESOLUTION);

    let verified = CandidateSignals {
        truth: Some(ContainerTruth {
            height: 1080,
            ..ContainerTruth::default()
        }),
        ..signals.clone()
    };
    let result = score(mid, &limited, &verified);
    assert_eq!(result.veto, 0);
    assert_eq!(Why(result.why).height(), 1080);
}

#[cfg(test)]
#[test]
fn link_buckets_match_integer_percentage_at_extreme_limits() {
    let mut caps = DeviceCaps::from(&DeviceProfile::fire_tv_aftdct31("test"));
    let signals = CandidateSignals {
        size_trusted: true,
        ..CandidateSignals::default()
    };
    let release = crate::prepare_release("Feature", None);
    for (seconds, bitrate) in [(1, 1), (7200, 80), (u32::MAX, u16::MAX)] {
        caps.max_bitrate_mbps = bitrate;
        let caps = prepare_caps(&caps);
        let room = RoomPrefs {
            duration_secs: seconds,
            duration_trusted: true,
            ..RoomPrefs::default()
        };
        let unit = u64::from(seconds) * u64::from(bitrate) * 1250;
        for pct in 1..=117 {
            let Some(edge) = unit.checked_mul(pct) else {
                break;
            };
            for size in [edge - 1, edge, edge + 1, u64::MAX] {
                let pct = size / unit;
                let fit = match pct {
                    0..=60 => 7 + pct * 8 / 60,
                    61..=85 => 15,
                    86..=100 => 15 - (pct - 85) * 5 / 15,
                    101..=115 => 2,
                    _ => 1,
                };
                let result = score_prepared_v2(&release, size, 0, false, &caps, &room, &signals);
                assert_eq!((result.key >> 12) & 15, fit);
                assert_eq!(result.veto & VETO_OVER_LINK != 0, pct > 115);
            }
        }
    }
}

/// Parse and score one release with v2.
#[allow(clippy::too_many_arguments)]
pub fn score_release_v2(
    title: &str,
    filename: Option<&str>,
    size_bytes: u64,
    seeders: u32,
    cached: bool,
    caps: &DeviceCaps,
    room: &RoomPrefs,
    signals: &CandidateSignals,
) -> ScoreResult {
    score_prepared_v2(
        &crate::prepare_release(title, filename),
        size_bytes,
        seeders,
        cached,
        &prepare_caps(caps),
        room,
        signals,
    )
}

/// Device capabilities converted once to the kernel layout. Not a stable API.
#[doc(hidden)]
pub struct PreparedCaps {
    device: DeviceCaps,
    audio_offset: usize,
}

#[doc(hidden)]
pub fn prepare_caps(caps: &DeviceCaps) -> PreparedCaps {
    let audio_offset = match caps.audio_output {
        AudioOutputProfile::OpticalSpdif => 0,
        AudioOutputProfile::HdmiEarc => 144,
        AudioOutputProfile::StereoPcm => 288,
    };
    PreparedCaps {
        device: *caps,
        audio_offset,
    }
}

/// Score an already-parsed release with v2 (no parsing). Equal to
/// [`score_release_v2`] on the same title. Not a stable API.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn score_prepared_v2(
    release: &crate::PreparedRelease,
    size_bytes: u64,
    seeders: u32,
    cached: bool,
    caps: &PreparedCaps,
    room: &RoomPrefs,
    signals: &CandidateSignals,
) -> ScoreResult {
    score::fields(
        release.0, size_bytes, seeders, cached, caps, room, signals, false,
    )
}

/// Parse, score and order candidates with v2: feasible prints first, then
/// the lexicographic key, with ties keeping their input order. `signals[i]`
/// describes `candidates[i]`; missing entries use [`CandidateSignals::default`].
///
/// Rank candidates in place using v2, also preferring MKV over MP4 at
/// equal quality on MKV-native TV devices (preserving native SRT/ASS/PGS
/// subtitles, Fast-Start Ignition, chapters, and Cue-Clock without degrading
/// higher quality tiers or browser MP4 preferences).
pub fn rank_candidates_v2_for_profile(
    candidates: &mut [StreamCandidate],
    device: &DeviceProfile,
    room: &RoomPrefs,
    signals: &[CandidateSignals],
) {
    let prefer_mkv = device.device_class.is_tv()
        && (device.containers.is_empty() || device.supports_container("mkv"));
    rank_candidates_v2_inner(
        candidates,
        &DeviceCaps::from(device),
        room,
        signals,
        prefer_mkv,
    );
}

/// Rank candidates in place using v2.
///
/// Each candidate gets its compatible `score`, `optical_badge`, `veto`, `why`,
/// `provenance` and `print`, and its `parsed` fields reflect container truth.
pub fn rank_candidates_v2(
    candidates: &mut [StreamCandidate],
    caps: &DeviceCaps,
    room: &RoomPrefs,
    signals: &[CandidateSignals],
) {
    rank_candidates_v2_inner(candidates, caps, room, signals, false);
}

/// Container tie-break rank for MKV-native TVs at equal quality:
/// MKV (2) > unknown (1) > MP4 (0).
fn mkv_container_tie(candidate: &StreamCandidate, truth: Option<&ContainerTruth>) -> u8 {
    if let Some(t) = truth {
        match t.container {
            TruthContainer::Mkv => return 2,
            TruthContainer::Mp4 => return 0,
            _ => {}
        }
    }
    if let Some(file) = candidate.filename.as_deref() {
        let file = file.trim_end().as_bytes();
        let ext = &file[file.len().saturating_sub(4)..];
        if ext.eq_ignore_ascii_case(b".mkv") {
            return 2;
        }
        if ext.eq_ignore_ascii_case(b".mp4") || ext.eq_ignore_ascii_case(b".m4v") {
            return 0;
        }
    }
    let mut rank = 1;
    for token in candidate.raw_title.split(|c: char| !c.is_alphanumeric()) {
        if token.eq_ignore_ascii_case("mkv") {
            return 2;
        }
        if token.eq_ignore_ascii_case("mp4") || token.eq_ignore_ascii_case("m4v") {
            rank = 0;
        }
    }
    rank
}

fn rank_candidates_v2_inner(
    candidates: &mut [StreamCandidate],
    caps: &DeviceCaps,
    room: &RoomPrefs,
    signals: &[CandidateSignals],
    prefer_mkv: bool,
) {
    let n = candidates.len();
    if n == 0 {
        return;
    }
    // Keep the common TV pool on the stack. Bound stack use even for a
    // provider returning an arbitrarily large list.
    const INLINE: usize = 512;
    let mut parsed_stack;
    let mut order_stack;
    let mut parsed_heap;
    let mut order_heap;
    let (parsed, order) = if n <= INLINE {
        parsed_stack = [KernelRelease::default(); INLINE];
        order_stack = [(0, 0); INLINE];
        (&mut parsed_stack[..n], &mut order_stack[..n])
    } else {
        parsed_heap = vec![KernelRelease::default(); n];
        order_heap = vec![(0, 0); n];
        (&mut parsed_heap[..], &mut order_heap[..])
    };
    let fallback = CandidateSignals::default();
    rank_fields(candidates, caps, room, signals, prefer_mkv, parsed, order);
    // The signals and parsed fields still share the original row indices.
    for (i, row) in candidates.iter_mut().enumerate() {
        describe(row, parsed[i], caps, signals.get(i).unwrap_or(&fallback));
    }
    apply_order(candidates, order);
}

fn rank_fields(
    candidates: &mut [StreamCandidate],
    caps: &DeviceCaps,
    room: &RoomPrefs,
    signals: &[CandidateSignals],
    prefer_mkv: bool,
    parsed: &mut [KernelRelease],
    order: &mut [(u64, usize)],
) {
    let fallback = CandidateSignals::default();
    let signal = |i: usize| signals.get(i).unwrap_or(&fallback);
    let external = |i| !signal(i).is_local && signal(i).source_label.is_none();
    let mut hd = 0;
    let mut uhd = false;
    for (i, (row, r)) in candidates.iter().zip(parsed.iter_mut()).enumerate() {
        *r = KernelRelease::parse(&row.raw_title, row.filename.as_deref());
        if room.domain == Domain::Movie {
            if r.height == 1080 && matches!(r.source, BLURAY | WEBDL | REMUX) {
                hd += 1;
            }
            if r.height >= 2160
                && r.tags & TAG_UPSCALE == 0
                && matches!(r.source, BLURAY | WEBRIP | WEBDL | REMUX)
                && external(i)
            {
                uhd = true;
            }
        }
    }
    let flag_sourceless_4k = !uhd && hd >= 2;
    let prepared = prepare_caps(caps);
    for (i, row) in candidates.iter_mut().enumerate() {
        let r = parsed[i];
        let s = signal(i);
        let suspect = flag_sourceless_4k && r.height >= 2160 && r.source == 0 && external(i);
        let result = score::fields(
            r,
            row.size_bytes,
            row.seeders,
            row.cached,
            &prepared,
            room,
            s,
            suspect,
        );
        row.score = result.compat_score();
        row.optical_badge = result.optical_badge();
        row.veto = result.veto;
        row.why = result.why;

        // Insert the owned-media and container preferences between the
        // quality tiers and the seven seeder bits. Vetoed rows ignore both.
        let mut key = ((result.key & !127) << 3) | (result.key & 127);
        if result.feasible() {
            key |= 1 << 63 | u64::from(s.prefer_tie) << 9;
            if prefer_mkv {
                key |= u64::from(mkv_container_tie(row, s.truth.as_ref())) << 7;
            }
        }
        order[i] = (key, i);
    }
    order.sort_unstable_by_key(|&(key, index)| (Reverse(key), index));
}

fn describe(
    row: &mut StreamCandidate,
    mut parsed: KernelRelease,
    caps: &DeviceCaps,
    signal: &CandidateSignals,
) {
    let why = Why(row.why);
    if let Some(truth) = &signal.truth {
        why.overlay(&mut parsed, truth);
    }
    row.parsed = parsed.into();
    let prefix = if row.veto == 0 {
        signal
            .source_label
            .as_deref()
            .or(signal.is_local.then_some("Local disk"))
    } else {
        None
    };
    row.provenance = why.render(why.shown_dynamic_range(caps, row.veto), prefix);
    row.print = why.print(
        signal.measured_kbps,
        PrintEvidence::from_truth(signal.truth.as_ref()),
    );
    row.veto_line = veto_line(row.veto).map(str::to_owned);
}

/// Move `items` so position `i` holds the element that was at `order[i].1`.
/// Consume each cycle in place, marking visited slots with their own index.
fn apply_order<T>(items: &mut [T], order: &mut [(u64, usize)]) {
    for first in 0..order.len() {
        let mut current = first;
        loop {
            let next = std::mem::replace(&mut order[current].1, current);
            if next == first {
                break;
            }
            items.swap(current, next);
            current = next;
        }
    }
}

// ---------------------------------------------------------------------------
// Provenance
// ---------------------------------------------------------------------------

/// Decoder for the `why: u32` provenance word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Why(pub u32);

/// What the container itself read, for the Print. `why & 1` only says that facts exist, and
/// the `Why` word merges them with release-name hints (an HDR10 file named `HDR10+`, a P7
/// named `FEL`, a `10bit` tag over an unread bit depth). A Print shown as "Read from the
/// file" takes its resolution, dynamic range and bit depth from here alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrintEvidence {
    /// The container's resolution tier (0 = not read).
    pub height: u16,
    /// The container's colour reading (`None` = no colour evidence).
    pub hdr: Option<TruthHdr>,
    /// The Dolby Vision profile from the container's configuration record.
    pub dv_profile: Option<u8>,
    /// The container's bit depth (0 = not read).
    pub bit_depth: u8,
    /// The container listed eligible audio tracks.
    pub audio: bool,
}

impl PrintEvidence {
    pub fn from_truth(truth: Option<&ContainerTruth>) -> Self {
        truth.map_or_else(Self::default, |t| Self {
            height: t.height,
            hdr: t.hdr,
            dv_profile: t.dv_profile,
            bit_depth: t.bit_depth,
            audio: t.audio_codec_mask != 0,
        })
    }

    /// The dynamic-range slot as read: the measured Dolby Vision profile (FEL / MEL are not
    /// in the container, so never claimed), the colour class as recorded (never promoted),
    /// and `10-bit` only for a bit depth the container actually reported.
    fn dynamic_range(self) -> &'static str {
        match self.hdr {
            Some(TruthHdr::Dv | TruthHdr::DvHdr10) => match self.dv_profile {
                Some(5) => "Dolby Vision P5",
                Some(7) => "Dolby Vision P7",
                Some(8) => "Dolby Vision P8",
                _ => "Dolby Vision",
            },
            Some(TruthHdr::Hdr10Plus) => "HDR10+",
            Some(TruthHdr::Hdr10) => "HDR10",
            Some(TruthHdr::Hlg) => "HLG",
            Some(TruthHdr::Sdr) | None if self.bit_depth == 12 => "12-bit",
            Some(TruthHdr::Sdr) | None if self.bit_depth == 10 => "10-bit",
            Some(TruthHdr::Sdr) | None => "",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhyAudio {
    Aac,
    Pcm,
    Flac,
    Opus,
    Ac3,
    Eac3,
    Dts,
    DtsHd,
    TrueHd,
    Other,
}

impl Why {
    const fn bits(self, shift: u32, width: u32) -> u32 {
        (self.0 >> shift) & ((1 << width) - 1)
    }

    pub const fn verified(self) -> bool {
        self.bits(0, 1) == 1
    }

    /// Resolution tier height, or 0 when unknown.
    pub const fn height(self) -> u16 {
        match self.bits(1, 3) {
            6 => 1440,
            5 => 2160,
            4 => 1080,
            3 => 720,
            2 => 576,
            1 => 480,
            _ => 0,
        }
    }

    /// 0 SDR, 1 HLG, 2 HDR10, 3 HDR10+, 4 DV, 5 DV with an HDR10 base.
    pub const fn hdr_class(self) -> u32 {
        self.bits(4, 3)
    }

    pub fn dv_profile(self) -> Option<DolbyVisionProfile> {
        Some(match self.bits(7, 3) {
            1 => DolbyVisionProfile::Profile5,
            2 => DolbyVisionProfile::Profile7,
            3 => DolbyVisionProfile::Profile8,
            4 => DolbyVisionProfile::Fel,
            5 => DolbyVisionProfile::Mel,
            6 => DolbyVisionProfile::Hybrid,
            7 => DolbyVisionProfile::LikelyProfile7,
            _ => return None,
        })
    }

    /// Dolby Vision base-layer compatibility: 1 HDR10 (x.1), 2 SDR (x.2), 3 HLG (x.4).
    pub const fn dv_compat(self) -> u32 {
        self.bits(10, 2)
    }

    pub const fn audio(self) -> Option<WhyAudio> {
        Some(match self.bits(12, 4) {
            1 => WhyAudio::Aac,
            2 => WhyAudio::Pcm,
            3 => WhyAudio::Flac,
            4 => WhyAudio::Opus,
            5 => WhyAudio::Ac3,
            6 => WhyAudio::Eac3,
            7 => WhyAudio::Dts,
            8 => WhyAudio::DtsHd,
            9 => WhyAudio::TrueHd,
            10 => WhyAudio::Other,
            _ => return None,
        })
    }

    /// "2.0", "5.1" or "7.1".
    pub const fn channels(self) -> Option<&'static str> {
        match self.bits(16, 2) {
            1 => Some("2.0"),
            2 => Some("5.1"),
            3 => Some("7.1"),
            _ => None,
        }
    }

    /// 1 BD encode, 2 WEBRip, 3 WEB-DL, 4 Remux, 5 HDTV.
    pub const fn source_class(self) -> u32 {
        self.bits(18, 3)
    }

    pub const fn curation(self) -> CurationTier {
        match self.bits(21, 2) {
            1 => CurationTier::Alt,
            2 => CurationTier::Best,
            _ => CurationTier::None,
        }
    }

    pub const fn optical_badge(self) -> OpticalAudioBadge {
        match self.bits(23, 2) {
            1 => OpticalAudioBadge::OpticalNative,
            2 => OpticalAudioBadge::OpticalDownmix,
            3 => OpticalAudioBadge::OpticalHeavy,
            _ => OpticalAudioBadge::Unknown,
        }
    }

    pub const fn ten_bit(self) -> bool {
        self.bits(25, 1) == 1
    }

    pub const fn cached(self) -> bool {
        self.bits(26, 1) == 1
    }

    /// Played cleanly on this device model before.
    pub const fn proven(self) -> bool {
        self.bits(27, 1) == 1
    }

    pub const fn dual_audio(self) -> bool {
        self.bits(28, 1) == 1
    }

    pub const fn signs_songs(self) -> bool {
        self.bits(29, 1) == 1
    }

    pub const fn domain(self) -> Domain {
        match self.bits(30, 2) {
            1 => Domain::Tv,
            2 => Domain::Anime,
            _ => Domain::Movie,
        }
    }

    /// Write the verified codes before allocating the protocol strings.
    fn overlay(self, parsed: &mut KernelRelease, truth: &ContainerTruth) {
        // The packed Why word doesn't carry the codec or exact bit depth.
        // Apply per-field overrides after scoring, retaining unknowns from the name.
        if let Some(codec) = truth.vcodec {
            parsed.codec = codec.kernel_code();
        }
        if truth.bit_depth != 0 {
            parsed.bit_depth = truth.bit_depth;
        }
        let height = self.height();
        if height != 0 {
            parsed.height = height;
        }
        parsed.hdr = match self.hdr_class() {
            1 => 2,  // HLG
            2 => 4,  // HDR10
            3 => 8,  // HDR10+
            4 => 16, // DV
            5 => 20, // DV+HDR10
            _ => 1,  // SDR
        };
        parsed.dv_profile = crate::DV_PROFILES
            .iter()
            .find(|&&(_, profile)| Some(profile) == self.dv_profile())
            .map_or(0, |&(code, _)| code);
        if let Some(audio) = self.audio() {
            parsed.audio = match audio {
                WhyAudio::Aac => 1,
                WhyAudio::Pcm | WhyAudio::Flac => 2,
                WhyAudio::Ac3 => 3,
                WhyAudio::Dts => 4,
                WhyAudio::Eac3 => 5,
                WhyAudio::DtsHd => 6,
                WhyAudio::TrueHd => 7,
                WhyAudio::Opus | WhyAudio::Other => 0,
            };
            parsed.channels = match self.bits(16, 2) {
                1 => 2,
                2 => 5,
                3 => 7,
                _ => 0,
            };
        }
    }

    /// The release's own facts as one display-agnostic line (diagnostics).
    pub fn line(self) -> Option<String> {
        self.render(self.release_dynamic_range(), None)
    }

    /// One quiet line of hardware truth for a source-picker row on this TV:
    /// `[dynamic range] · [audio] · [Dual audio] · [Community pick | source]`.
    ///
    /// Copy follows `docs/BRAND-LANGUAGE.md`:
    /// the row already shows resolution, so the line does not; dynamic range is
    /// what this display will actually show; audio names the track Velvet
    /// selects for the room's output (the optical badge says what reaches the
    /// soundbar); and container-checked facts carry no word of their own (the
    /// client styles them from `why & 1`).
    pub fn line_for(self, caps: &DeviceCaps, veto: u32) -> Option<String> {
        self.render(self.shown_dynamic_range(caps, veto), None)
    }

    /// The Print, shown after a dwell in the source picker and in the paused OSD:
    /// `[resolution] · [dynamic range] · [audio] · [bitrate] · [source | Community pick]`.
    ///
    /// It describes the release itself, not this display. Facts read from the
    /// container carry their full names (the Dolby Vision profile, the measured
    /// bitrate); release-name facts stay generic and never claim a bitrate. The
    /// client prefixes "Read from the file" or "From the release name" from
    /// `why & 1`, so a verified Print takes resolution, dynamic range and bit
    /// depth from the container alone (`read`) and omits whatever it did not
    /// read. The origin (source, community pick) describes the release, never a
    /// measurement. Plain Latin text and the middle dot only.
    pub fn print(self, measured_kbps: Option<u32>, read: PrintEvidence) -> Option<String> {
        use std::fmt::Write as _;

        let verified = self.verified();
        let mut line = String::new();
        let push = |line: &mut String, token: &str, channels: Option<&str>| {
            if line.is_empty() {
                line.reserve(64);
            } else {
                line.push_str(" · ");
            }
            line.push_str(token);
            if let Some(channels) = channels {
                line.push(' ');
                line.push_str(channels);
            }
        };
        let resolution = match if verified { read.height } else { self.height() } {
            2160 => Some("4K"),
            1440 => Some("1440p"),
            1080 => Some("1080p"),
            720 => Some("720p"),
            576 => Some("576p"),
            480 => Some("480p"),
            _ => None,
        };
        if let Some(resolution) = resolution {
            push(&mut line, resolution, None);
        }
        let range = if verified {
            read.dynamic_range()
        } else {
            match self.hdr_class() {
                4 | 5 => "Dolby Vision",
                3 => "HDR10+",
                2 => "HDR10",
                1 => "HLG",
                _ if self.ten_bit() => "10-bit",
                _ => "",
            }
        };
        if !range.is_empty() {
            push(&mut line, range, None);
        }
        if let Some(label) = self
            .audio()
            .and_then(WhyAudio::label)
            .filter(|_| !verified || read.audio)
        {
            push(&mut line, label, self.channels());
        }
        if let Some(kbps) = measured_kbps.filter(|k| verified && *k >= 100) {
            if line.is_empty() {
                line.reserve(64);
            } else {
                line.push_str(" · ");
            }
            let mbps = f64::from(kbps) / 1000.0;
            if mbps >= 10.0 {
                let _ = write!(&mut line, "{} Mbps", mbps.round() as u32);
            } else {
                let _ = write!(&mut line, "{:.1} Mbps", (mbps * 10.0).round() / 10.0);
            }
        }
        let origin = self.origin();
        if let Some(origin) = origin {
            push(&mut line, origin, None);
        }
        (!line.is_empty()).then_some(line)
    }

    fn render(self, dynamic_range: Option<&'static str>, prefix: Option<&str>) -> Option<String> {
        let mut line = String::new();
        let mut push = |token: &str, channels: Option<&str>| {
            if line.is_empty() {
                line.reserve(48 + prefix.map_or(0, str::len));
                if let Some(prefix) = prefix {
                    line.push_str(prefix);
                    line.push_str(" · ");
                }
            } else {
                line.push_str(" · ");
            }
            line.push_str(token);
            if let Some(channels) = channels {
                line.push(' ');
                line.push_str(channels);
            }
        };
        if let Some(range) = dynamic_range {
            push(range, None);
        }
        if let Some(label) = self.audio().and_then(WhyAudio::label) {
            push(label, self.channels());
        }
        if self.domain() == Domain::Anime && self.dual_audio() {
            push("Dual audio", None);
        }
        let origin = self.origin();
        if let Some(origin) = origin {
            push(origin, None);
        }
        if line.is_empty() {
            prefix.map(str::to_owned)
        } else {
            Some(line)
        }
    }

    fn origin(self) -> Option<&'static str> {
        match (self.curation(), self.source_class()) {
            (CurationTier::Best, _) => Some("Community pick"),
            (_, 1) => Some("Blu-ray"),
            (_, 2) => Some("WEBRip"),
            (_, 3) => Some("WEB-DL"),
            (_, 4) => Some("Remux"),
            (_, 5) => Some("HDTV"),
            _ => None,
        }
    }

    fn release_dynamic_range(self) -> Option<&'static str> {
        match self.hdr_class() {
            1 => Some("HLG"),
            2 => Some("HDR10"),
            3 => Some("HDR10+"),
            4 | 5 => Some(self.dolby_vision_label()),
            _ => None,
        }
    }

    /// `DV 7 FEL` for full enhancement layers, `DV 7` for other profile 7
    /// layers, `DV` otherwise: the digits after 8 or 5 never change a choice.
    fn dolby_vision_label(self) -> &'static str {
        match self.dv_profile() {
            Some(DolbyVisionProfile::Fel) => "DV 7 FEL",
            Some(DolbyVisionProfile::Profile7 | DolbyVisionProfile::Mel) => "DV 7",
            _ => "DV",
        }
    }

    /// The dynamic range this display will show. A vetoed print keeps its
    /// release label, which is the reason it was vetoed.
    fn shown_dynamic_range(self, caps: &DeviceCaps, veto: u32) -> Option<&'static str> {
        let class = self.hdr_class();
        if veto & VETO_DV_EL_UNSUPPORTED != 0 {
            return self.release_dynamic_range();
        }
        let hdr10_base = class == 5;
        let hdr_display = caps.supports_hdr10 || caps.supports_dolby_vision;
        match class {
            4 | 5 if caps.supports_dolby_vision => {
                let enhancement = matches!(
                    self.dv_profile(),
                    Some(
                        DolbyVisionProfile::Fel
                            | DolbyVisionProfile::Profile7
                            | DolbyVisionProfile::LikelyProfile7
                    )
                );
                if enhancement && !caps.supports_dv_fel {
                    // The base layer plays.
                    (hdr10_base || self.dv_profile() == Some(DolbyVisionProfile::LikelyProfile7))
                        .then_some("HDR10")
                } else {
                    Some(self.dolby_vision_label())
                }
            }
            4 | 5 => (hdr10_base && caps.supports_hdr10).then_some("HDR10"),
            2 | 3 if !caps.supports_hdr10 => None,
            1 if !hdr_display => None,
            _ => self.release_dynamic_range(),
        }
    }
}

impl WhyAudio {
    /// The names printed on the viewer's own equipment.
    pub const fn label(self) -> Option<&'static str> {
        Some(match self {
            Self::Aac => "AAC",
            Self::Pcm => "PCM",
            Self::Flac => "FLAC",
            Self::Opus => "Opus",
            Self::Ac3 => "DD",
            Self::Eac3 => "DD+",
            Self::Dts => "DTS",
            Self::DtsHd => "DTS-HD",
            Self::TrueHd => "TrueHD",
            Self::Other => return None,
        })
    }
}
