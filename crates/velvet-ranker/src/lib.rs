use std::cmp::Reverse;

use velvet_proto::{
    AudioOutputProfile, DeviceProfile, OpticalAudioBadge, ParsedRelease, StreamCandidate,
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

const WEBRIP: u8 = 2;
const WEBDL: u8 = 3;
const REMUX: u8 = 4;
const CAM: u8 = 5;

#[derive(Default)]
#[repr(C)]
struct KernelRelease {
    height: u16,
    codec: u8,
    hdr: u8,
    audio: u8,
    channels: u8,
    source: u8,
}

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
        max_height: u16,
        max_bitrate: u16,
        output: u8,
        flags: u8,
        badge: *mut u8,
    ) -> i32;
}

impl KernelRelease {
    fn parse(title: &str, filename: Option<&str>) -> Self {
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
        parsed
    }

    fn score(
        &self,
        size_bytes: u64,
        seeders: u32,
        cached: bool,
        device: &DeviceProfile,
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
            | (u8::from(cached) << 4);
        let mut badge = 0;
        // SAFETY: both pointers are valid during the call. The kernel reads
        // self, writes one byte to badge, and retains neither pointer.
        let score = unsafe {
            velvet_kernel_score(
                self,
                size_bytes,
                seeders,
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
            audio: AUDIO
                .iter()
                .position(|&name| name == parsed.audio)
                .unwrap_or(0) as u8,
            channels: lookup_code(&CHANNELS, &parsed.channels),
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
    KernelRelease::from(parsed).score(size_bytes, seeders, cached, device)
}

/// Parse and score candidates in place, then sort highest score first.
pub fn rank_candidates(candidates: &mut [StreamCandidate], device: &DeviceProfile) {
    for candidate in candidates.iter_mut() {
        let parsed = KernelRelease::parse(&candidate.raw_title, candidate.filename.as_deref());
        (candidate.score, candidate.optical_badge) = parsed.score(
            candidate.size_bytes,
            candidate.seeders,
            candidate.cached,
            device,
        );
        candidate.parsed = parsed.into();
    }
    candidates.sort_by_key(|candidate| Reverse(candidate.score));
}

pub fn kernel_engine_name() -> &'static str {
    "goose-c"
}

#[cfg(test)]
mod tests;
