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
        if parsed.height == 0 {
            parsed.height = pixel_dimension_height(title)
                .or_else(|| pixel_dimension_height(filename))
                .unwrap_or(0);
        }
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
/// `1920X1080`, `1280×720` or scope crops like `1920x800` (the kernel only
/// knows `2160p`/`4K`/`UHD`-style tags). Width decides the tier so
/// letterboxed encodes are not demoted.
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
        let boundary = i == 0 || !bytes[i - 1].is_ascii_digit();
        if !(boundary && bytes[i].is_ascii_digit()) {
            i += 1;
            continue;
        }
        let (width, w_end) = digits_at(i);
        let sep = separator_len(w_end);
        if (3..=4).contains(&(w_end - i)) && sep > 0 {
            let (height, h_end) = digits_at(w_end + sep);
            let h_len = h_end - (w_end + sep);
            let tail_ok = bytes.get(h_end).is_none_or(|c| !c.is_ascii_digit());
            if (3..=4).contains(&h_len)
                && tail_ok
                && width > height
                && (500..=2400).contains(&height)
            {
                let tier = match width {
                    3700..=4200 => Some(2160),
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

/// Extract playback tags from a release label and its optional media filename.
pub fn parse_release(title: &str, filename: Option<&str>) -> ParsedRelease {
    KernelRelease::parse(title, filename).into()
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
mod tests_v2;
