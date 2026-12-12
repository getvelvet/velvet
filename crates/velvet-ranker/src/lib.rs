use std::cmp::Reverse;

use velvet_proto::{
    AudioOutputProfile, DeviceProfile, DolbyVisionProfile, OpticalAudioBadge, ParsedRelease,
    StreamCandidate,
};

const CODECS: [&str; 4] = ["UNKNOWN", "AVC", "HEVC", "AV1"];
const AUDIO: [&str; 8] = [
    "UNKNOWN", "AAC", "PCM", "AC3", "DTS", "EAC3", "DTS-HD", "TRUEHD",
];
const HDR: [(u8, &str); 6] = [
    (1, "SDR"),
    (2, "HLG"),
    (4, "HDR10"),
    (8, "HDR10+"),
    (16, "DV"),
    (20, "DV+HDR10"),
];
const CHANNELS: [(u8, &str); 3] = [(2, "2.0"), (5, "5.1"), (7, "7.1")];
const DV_PROFILES: [(u8, DolbyVisionProfile); 7] = [
    (5, DolbyVisionProfile::Profile5),
    (7, DolbyVisionProfile::Profile7),
    (8, DolbyVisionProfile::Profile8),
    (9, DolbyVisionProfile::Fel),
    (10, DolbyVisionProfile::Mel),
    (11, DolbyVisionProfile::Hybrid),
    (12, DolbyVisionProfile::LikelyProfile7),
];

const WEBRIP: u8 = 2;
const WEBDL: u8 = 3;
const REMUX: u8 = 4;
const CAM: u8 = 5;
const TAG_HEIGHT_HINT: u16 = 1024;
const MOVIE_DEFAULT_DURATION_SECS: u32 = 7200;

#[derive(Default, Clone, Copy)]
#[repr(C)]
pub(crate) struct KernelRelease {
    height: u16,
    /// Goose v2 evidence tags (`TAG_*` in `ranker.goose`).
    tags: u16,
    codec: u8,
    hdr: u8,
    audio: u8,
    channels: u8,
    source: u8,
    dv_profile: u8,
    flags: u8,
    bit_depth: u8,
    revision: u8,
    pad: u8,
}

const _: () = {
    assert!(std::mem::size_of::<KernelRelease>() == 14);
    assert!(std::mem::offset_of!(KernelRelease, dv_profile) == 9);
    assert!(std::mem::offset_of!(KernelRelease, revision) == 12);
};

unsafe extern "C" {
    fn velvet_kernel_parse(
        title: *const u8,
        title_len: i64,
        filename: *const u8,
        filename_len: i64,
        out: *mut KernelRelease,
    );

    fn velvet_kernel_score(
        parsed: *const KernelRelease,
        size_bytes: u64,
        seeders: u32,
        duration_secs: u32,
        max_height: u16,
        max_bitrate: u16,
        output: u8,
        flags: u8,
        badge: *mut u8,
    ) -> i32;
}

impl KernelRelease {
    pub(crate) fn parse(title: &str, filename: Option<&str>) -> Self {
        let filename = filename.unwrap_or_default();
        let mut parsed = Self::default();
        // SAFETY: both byte ranges are valid for the call and fit in i64, and
        // parsed is writable. The kernel neither mutates nor retains the input.
        unsafe {
            velvet_kernel_parse(
                title.as_ptr(),
                title.len() as i64,
                filename.as_ptr(),
                filename.len() as i64,
                &mut parsed,
            );
        }
        if parsed.height == 0 || parsed.tags & TAG_HEIGHT_HINT != 0 {
            let basename = filename.rsplit(['/', '\\']).next().unwrap_or_default();
            if let Some(height) = pixel_dimension_height(basename).or_else(|| {
                if title == filename {
                    None
                } else {
                    pixel_dimension_height(title)
                }
            }) {
                parsed.height = height;
            }
        }
        parsed.tags &= !TAG_HEIGHT_HINT;
        parsed
    }

    fn score(
        &self,
        size_bytes: u64,
        seeders: u32,
        cached: bool,
        device: &DeviceProfile,
        duration_secs: u32,
    ) -> (i32, OpticalAudioBadge) {
        let output = match device.audio_output {
            AudioOutputProfile::OpticalSpdif => 0,
            AudioOutputProfile::HdmiEarc => 1,
            AudioOutputProfile::StereoPcm => 2,
        };
        let flags = u8::from(device.supports_hevc)
            | (u8::from(device.supports_av1) << 1)
            | (u8::from(device.supports_dolby_vision) << 2)
            | (u8::from(device.supports_hdr10) << 3)
            | (u8::from(cached) << 4)
            | (u8::from(device.supports_dv_fel) << 5);
        let mut badge = 0;
        // SAFETY: both pointers are valid during the call. The kernel reads
        // self, writes one byte to badge, and retains neither pointer.
        let score = unsafe {
            velvet_kernel_score(
                self,
                size_bytes,
                seeders,
                duration_secs,
                device.max_height,
                device.max_bitrate_mbps,
                output,
                flags,
                &mut badge,
            )
        };
        let badge = match badge {
            1 => OpticalAudioBadge::OpticalNative,
            2 => OpticalAudioBadge::OpticalDownmix,
            3 => OpticalAudioBadge::OpticalHeavy,
            _ => OpticalAudioBadge::Unknown,
        };
        (score, badge)
    }
}

impl From<&ParsedRelease> for KernelRelease {
    fn from(parsed: &ParsedRelease) -> Self {
        Self {
            height: parsed.resolution,
            codec: CODECS
                .iter()
                .position(|&name| name == parsed.codec)
                .unwrap_or(0) as u8,
            hdr: lookup_code(&HDR, &parsed.hdr),
            dv_profile: DV_PROFILES
                .iter()
                .find(|&&(_, profile)| Some(profile) == parsed.dv_profile)
                .map_or(0, |&(code, _)| code),
            audio: AUDIO
                .iter()
                .position(|&name| name == parsed.audio)
                .unwrap_or(0) as u8,
            channels: lookup_code(&CHANNELS, &parsed.channels),
            flags: 0,
            tags: 0,
            bit_depth: 0,
            revision: 0,
            pad: 0,
            source: if parsed.is_cam {
                CAM
            } else if parsed.is_remux {
                REMUX
            } else if parsed.is_webdl {
                WEBDL
            } else {
                0
            },
        }
    }
}

impl From<KernelRelease> for ParsedRelease {
    fn from(parsed: KernelRelease) -> Self {
        Self {
            resolution: parsed.height,
            codec: CODECS
                .get(usize::from(parsed.codec))
                .unwrap_or(&"UNKNOWN")
                .to_string(),
            bit_depth: (parsed.bit_depth != 0).then_some(parsed.bit_depth),
            hdr: lookup_name(&HDR, parsed.hdr).unwrap_or("SDR").into(),
            dv_profile: DV_PROFILES
                .iter()
                .find(|&&(code, _)| code == parsed.dv_profile)
                .map(|&(_, profile)| profile),
            audio: AUDIO
                .get(usize::from(parsed.audio))
                .unwrap_or(&"UNKNOWN")
                .to_string(),
            channels: lookup_name(&CHANNELS, parsed.channels)
                .unwrap_or_default()
                .into(),
            is_remux: parsed.source == REMUX,
            // The protocol exposes a single flag for web sources.
            is_webdl: matches!(parsed.source, WEBDL | WEBRIP),
            is_cam: parsed.source == CAM,
        }
    }
}

fn lookup_code(table: &[(u8, &str)], name: &str) -> u8 {
    table
        .iter()
        .find(|&&(_, label)| label == name)
        .map_or(0, |&(code, _)| code)
}

fn lookup_name<'a>(table: &[(u8, &'a str)], code: u8) -> Option<&'a str> {
    table
        .iter()
        .find(|&&(value, _)| value == code)
        .map(|&(_, name)| name)
}

/// Resolution tier from explicit pixel dimensions such as `3840x2160`,
/// `2560x1440`, `1920X1080`, `1280×720` or scope crops like `1920x800`.
/// Width decides the tier so letterboxed encodes are not demoted.
pub fn pixel_dimension_height(text: &str) -> Option<u16> {
    // Byte scan (digits and `x`/`X` are ASCII; `×` is the 2-byte U+00D7), no
    // per-call `Vec<char>` allocation.
    let bytes = text.as_bytes();
    let digits_at = |start: usize| -> (u32, usize) {
        let mut value = 0u32;
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_digit() && end - start < 5 {
            value = value * 10 + u32::from(bytes[end] - b'0');
            end += 1;
        }
        (value, end)
    };
    let separator_len = |at: usize| -> usize {
        match bytes.get(at) {
            Some(b'x' | b'X') => 1,
            Some(0xC3) if bytes.get(at + 1) == Some(&0x97) => 2,
            _ => 0,
        }
    };
    let mut i = 0;
    while i < bytes.len() {
        let boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if !(boundary && bytes[i].is_ascii_digit()) {
            i += 1;
            continue;
        }
        let (width, w_end) = digits_at(i);
        let sep = separator_len(w_end);
        if (3..=4).contains(&(w_end - i)) && sep > 0 {
            let (height, h_end) = digits_at(w_end + sep);
            let h_len = h_end - (w_end + sep);
            let tail_ok = bytes.get(h_end).is_none_or(|c| !c.is_ascii_alphanumeric());
            if (3..=4).contains(&h_len)
                && tail_ok
                && width > height
                && (500..=2400).contains(&height)
            {
                let tier = match width {
                    3700..=4200 => Some(2160),
                    2400..=2800 => Some(1440),
                    1800..=2100 => Some(1080),
                    1200..=1400 => Some(720),
                    _ => None,
                };
                if tier.is_some() {
                    return tier;
                }
            }
        }
        i = w_end.max(i + 1);
    }
    None
}

#[cfg(test)]
#[test]
fn strong_resolution_evidence_beats_disc_and_directory_hints() {
    for (title, filename, expected) in [
        ("Feature.2024.1080p", "Feature.UHD.mkv", 1080),
        ("Feature.2024.UHD", "UHD/Feature.1920x800.mkv", 1080),
        ("Feature.2024.1920x800", "3840x2160/Feature.mkv", 1080),
        ("Feature.2024.3840x2160", "Feature.1920x800.mkv", 1080),
        ("Feature.2024.2160p", "Feature.1440P.mkv", 1440),
        ("Feature.2024.1440p", "Feature.3840x2160.mkv", 1440),
        ("Feature.2024.UHD", "Feature.2560×1072.mkv", 1440),
        ("Feature.2024.1080p", "Feature.2560x1440.mkv", 1080),
        ("Feature", "3840x2160/Feature.mkv", 0),
    ] {
        assert_eq!(parse_kernel_fields(title, Some(filename)).height, expected);
    }
    let fields = parse_kernel_fields("Feature.2024.UHD", None);
    assert_eq!((fields.height, fields.tags), (2160, 0));
}

#[cfg(test)]
#[test]
fn explicit_rasters_require_a_supported_scan_mode_and_word_boundary() {
    for (tag, height) in [
        ("480i", 480),
        ("576P", 576),
        ("720p", 720),
        ("1080I", 1080),
        ("BD1440p", 1440),
        ("2160p", 2160),
        ("720i", 0),
        ("1440i", 0),
        ("2160i", 0),
        ("1080px", 0),
        ("2160p60", 0),
    ] {
        let title = format!("Feature.2024.{tag}");
        assert_eq!(parse_kernel_fields(&title, None).height, height, "{tag}");
    }
}

#[cfg(test)]
#[test]
fn release_context_disambiguates_title_words_and_reordered_tags() {
    let fields = parse_kernel_fields("Lens.DTS.AV1.DV.2020.1080p.WEB.AAC2.0.H264", None);
    assert_eq!(
        (fields.audio, fields.codec, fields.hdr, fields.source),
        (1, 1, 1, 3)
    );
    assert_eq!(parse_kernel_fields("Feature [x.265 1080p]", None).codec, 2);
    let title = parse_release("The Remux Archive (2021) [1080p WEBRip]", None);
    assert!(title.is_webdl);
    assert!(!title.is_remux);
    assert!(parse_release("Feature.REMUX.1080p", None).is_remux);
    assert!(parse_release("Feature [REMUX HEVC 1080p]", None).is_remux);
    assert_eq!(parse_release("Feature.AV1.1080p", None).codec, "AV1");
    assert_eq!(parse_release("Feature.HEVC.1080p", None).codec, "HEVC");
    assert_eq!(parse_release("Feature.H.265.1080p", None).codec, "HEVC");
    assert_eq!(
        parse_release("Codec.Wars.HEVC.vs.AV1.2023.1080p.WEB-DL.H.264", None).codec,
        "AVC"
    );
    assert!(parse_release("Feature.CAM.x264.720p", None).is_cam);
    assert!(parse_release("Feature.CAM.x264.720p", Some("Feature.720p.WEB.H264.mkv")).is_cam);
    assert_eq!(
        parse_kernel_fields("Feature.TC.720p", Some("Feature.720p.WEB.H264.mkv")).source,
        CAM
    );
}

#[cfg(test)]
#[test]
fn transport_stream_extensions_do_not_mask_or_create_cam_evidence() {
    for padding in ["", " \t", "\r\n"] {
        let label = format!("Feature.2024.720p.WEB.H264.Ts{padding}");
        let filename = format!(r"CAM\Feature.720p.H264.TS{padding}");
        assert!(!parse_release(&label, None).is_cam);
        assert!(!parse_release(&label, Some("Feature.720p.H264.mkv")).is_cam);
        assert!(!parse_release("Feature", Some(&filename)).is_cam);
        assert!(parse_release(&format!("Feature.720p.TS.x264.ts{padding}"), None).is_cam);
        assert!(parse_release("Feature.720p.TS.mkv", Some(&label)).is_cam);
    }
    assert!(!parse_release("\r\n\t ", None).is_cam);
}

#[cfg(test)]
#[test]
fn cam_aliases_before_a_year_or_episode_are_title_words() {
    for title in [
        "Telesync (2021) [1080p WEB-DL AVC]",
        "The HD Cam Archive.2021.720p.WEB.H264",
        "Feature.DVDSCR.S02E07.1080p.WEB-DL",
        "HQCAM Diaries S01E02 720p HDTV AVC",
        "CAMRip Stories (2021) [1080p WEB-DL AVC]",
    ] {
        assert!(!parse_release(title, None).is_cam, "{title}");
    }
    assert!(parse_release("Feature.HDCAM.x264.720p", None).is_cam);
    assert!(parse_release("Feature.DVDSCR.x264.720p", None).is_cam);
    assert!(parse_release("Feature.2021.CAMRip.x264", Some("Feature.720p.WEB.mkv")).is_cam);
}

#[cfg(test)]
#[test]
fn channel_aliases_work_both_attached_and_separated() {
    for (audio, codec, channels) in [
        ("DD+8CH.Atmos", "EAC3", "7.1"),
        ("DTS-HD.MA.7.1ch", "DTS-HD", "7.1"),
        ("FLAC 2CH", "PCM", "2.0"),
        ("AC3-6ch", "AC3", "5.1"),
        ("AAC2.0CH", "AAC", "2.0"),
        ("TrueHD2.0ch.AC3.6ch", "TRUEHD", "2.0"),
        ("DTS-ES.6.1ch", "DTS", ""),
        ("AAC.2channels", "AAC", ""),
    ] {
        let release = parse_release(&format!("Feature.720p.AVC1.{audio}"), None);
        assert_eq!(release.codec, "AVC");
        assert_eq!(
            (release.audio.as_str(), release.channels.as_str()),
            (codec, channels),
            "{audio}"
        );
    }
    assert_eq!(parse_release("Feature.720p.AVC10", None).codec, "UNKNOWN");
}

#[cfg(test)]
#[test]
fn dts_hd_profiles_keep_their_own_channel_count() {
    for tag in [
        "DTS-HD.HRA.5.1",
        "DTSHDHRA6CH",
        "DTSHD-MA 5.1",
        "DTS-HD.MA5.1",
    ] {
        let release = parse_release(&format!("Feature.1080p.{tag}.EAC3.7.1"), None);
        assert_eq!(release.audio, "DTS-HD", "{tag}");
        assert_eq!(release.channels, "5.1", "{tag}");
    }
    // A secondary track's channel count never leaks onto an explicit codec with unknown channels.
    for title in [
        "Feature.1080p.DTS-HD.HRA.EAC3.2CH",
        "Feature.1080p.DTS-HD.HRA.EAC3.2.0",
        "Feature.1080p.AC3.5.1.DTS",
    ] {
        let release = parse_release(title, None);
        assert_eq!(release.channels, "", "{title}");
    }
}

#[cfg(test)]
#[test]
fn atmos_qualifier_keeps_channels_on_the_explicit_dolby_codec() {
    for (tag, audio) in [
        ("TrueHD.Atmos.5.1.EAC3.7.1", "TRUEHD"),
        ("TrueHD-Atmos6CH.EAC3.7.1", "TRUEHD"),
        ("TrueHD.5.1.Atmos.EAC3.7.1", "TRUEHD"),
        ("DD+.Atmos.5.1.AAC.7.1", "EAC3"),
        ("DDPA.Atmos.5.1ch.AAC.7.1", "EAC3"),
    ] {
        let release = parse_release(&format!("Feature.1080p.{tag}"), None);
        assert_eq!(release.audio, audio, "{tag}");
        assert_eq!(release.channels, "5.1", "{tag}");
    }
}

#[cfg(test)]
#[test]
fn web_source_disambiguates_bare_sbs_without_hiding_explicit_3d() {
    let caps = DeviceCaps::from(&DeviceProfile::fire_tv_aftdct31("test"));
    for (title, filename, expected_veto) in [
        ("Series.1080p.SBS.H264.WEB-DL", None, 0),
        ("Series.1080p.SBS.H264.WEB_Rip", None, 0),
        (
            "Series.1080p.SBS.H264",
            Some("Series.1080p.WEB.H264.mkv"),
            0,
        ),
        (
            "Series.1080p.SBS.H264.WEB-DL",
            Some("Series.1080p.BluRay.H264.mkv"),
            0,
        ),
        ("Series.1080p.SBS.BluRay", None, VETO_3D_SBS),
        ("Series.1080p.SBS.3D.WEB-DL", None, VETO_3D_SBS),
        (
            "Series.1080p.Half-SBS",
            Some("Series.1080p.WEB-DL.mkv"),
            VETO_3D_SBS,
        ),
    ] {
        let result = score_release_v2(
            title,
            filename,
            0,
            0,
            true,
            &caps,
            &RoomPrefs::default(),
            &CandidateSignals::default(),
        );
        assert_eq!(result.veto, expected_veto, "{title}, {filename:?}");
    }
}

#[cfg(test)]
#[test]
fn title_bit_depth_words_do_not_veto_standard_avc() {
    let caps = DeviceCaps::from(&DeviceProfile::fire_tv_aftdct31("test"));
    for (title, bit_depth) in [
        ("10-bit Lab (2022) [1080p AVC]", 0),
        ("The 12bit Project (2022) [1080p AVC]", 0),
        ("Feature.2022.1080p.AVC.10 bit", 10),
        ("Feature.10-bit.1080p.AVC", 10),
        ("Feature [12bit 1080p AVC]", 12),
        ("Feature.Hi10P.1080p", 10),
    ] {
        let fields = parse_kernel_fields(title, None);
        assert_eq!((fields.codec, fields.bit_depth), (1, bit_depth), "{title}");
        let score = score_release_v2(
            title,
            None,
            0,
            0,
            true,
            &caps,
            &RoomPrefs::default(),
            &CandidateSignals::default(),
        );
        let expected = if bit_depth == 0 {
            0
        } else {
            VETO_HI10P_NO_HW_DECODE
        };
        assert_eq!(score.veto, expected, "{title}");
    }
}

#[cfg(test)]
#[test]
fn track_evidence_resolves_anime_group_and_episode_ambiguity() {
    const MULTI_SUB: u16 = 2;
    const RAW: u16 = 4;
    let filename = "[Anvil-Raws] Feature [720p].mkv";
    assert_ne!(parse_kernel_fields("Feature", Some(filename)).tags & RAW, 0);
    let subtitled = parse_kernel_fields("Feature [720p][Multi-Subs]", Some(filename));
    assert_eq!(subtitled.tags & (MULTI_SUB | RAW), MULTI_SUB);
    assert_eq!(
        parse_kernel_fields("Series S03E09v6 720p", None).revision,
        0
    );
    assert_eq!(
        parse_kernel_fields("Series.S03E09v6.720p.WEB.H264", None).revision,
        6
    );
}

/// Extract playback tags from a release label and its optional media filename.
pub fn parse_release(title: &str, filename: Option<&str>) -> ParsedRelease {
    KernelRelease::parse(title, filename).into()
}

/// Every raw code the Goose parser emits for one release (`ranker.goose`
/// constants), including the v2 evidence the protocol's `ParsedRelease` drops.
/// For the corpus evaluator, benchmarks and diagnostics; not a stable API.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KernelFields {
    pub height: u16,
    pub codec: u8,
    pub hdr: u8,
    pub audio: u8,
    pub channels: u8,
    /// 1 BluRay, 2 WEBRip, 3 WEB-DL, 4 Remux, 5 CAM, 0 none.
    pub source: u8,
    pub dv_profile: u8,
    /// Bit 0 optical-compatible audio, bit 1 stereoscopic 3D.
    pub flags: u8,
    pub bit_depth: u8,
    pub revision: u8,
    /// `TAG_*` bits.
    pub tags: u16,
}

/// A release parsed once by the kernel, for scoring many times (benchmarks
/// and callers that rank the same candidates repeatedly). Not a stable API.
#[doc(hidden)]
#[derive(Clone, Copy, Default)]
pub struct PreparedRelease(pub(crate) KernelRelease);

#[doc(hidden)]
pub fn prepare_release(title: &str, filename: Option<&str>) -> PreparedRelease {
    PreparedRelease(KernelRelease::parse(title, filename))
}

#[doc(hidden)]
pub fn parse_kernel_fields(title: &str, filename: Option<&str>) -> KernelFields {
    let k = KernelRelease::parse(title, filename);
    KernelFields {
        height: k.height,
        codec: k.codec,
        hdr: k.hdr,
        audio: k.audio,
        channels: k.channels,
        source: k.source,
        dv_profile: k.dv_profile,
        flags: k.flags,
        bit_depth: k.bit_depth,
        revision: k.revision,
        tags: k.tags,
    }
}

/// Score a parsed release for a device and report its optical audio compatibility.
pub fn score_candidate(
    parsed: &ParsedRelease,
    size_bytes: u64,
    seeders: u32,
    cached: bool,
    device: &DeviceProfile,
) -> (i32, OpticalAudioBadge) {
    KernelRelease::from(parsed).score(
        size_bytes,
        seeders,
        cached,
        device,
        MOVIE_DEFAULT_DURATION_SECS,
    )
}

/// Parse and score candidates in place, then sort highest score first.
pub fn rank_candidates(candidates: &mut [StreamCandidate], device: &DeviceProfile) {
    rank_candidates_for_duration(candidates, device, MOVIE_DEFAULT_DURATION_SECS);
}

/// Rank candidates using the duration of the requested movie or episode.
/// A zero duration uses the two-hour movie default.
pub fn rank_candidates_for_duration(
    candidates: &mut [StreamCandidate],
    device: &DeviceProfile,
    duration_secs: u32,
) {
    for candidate in candidates.iter_mut() {
        let parsed = KernelRelease::parse(&candidate.raw_title, candidate.filename.as_deref());
        (candidate.score, candidate.optical_badge) = parsed.score(
            candidate.size_bytes,
            candidate.seeders,
            candidate.cached,
            device,
            duration_secs,
        );
        candidate.parsed = parsed.into();
    }
    candidates.sort_by_key(|candidate| Reverse(candidate.score));
}

pub fn kernel_engine_name() -> &'static str {
    "goose-c"
}

mod v2;
pub use v2::*;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_invariants;
#[cfg(test)]
mod tests_v2;
