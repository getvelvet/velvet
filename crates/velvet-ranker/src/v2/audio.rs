use super::*;
use crate::codes::*;

// Name-only audio by output, channels, compatibility, Opus and main codec.
// Bits 0..5 carry class and channels, 6..7 badge, 8..10 movie fit, 11..12 anime fit.
#[rustfmt::skip]
static NAMED_AUDIO: [u16; 432] = [
    // Optical: four channel groups, then (compat, Opus), then main codec.
    0x0c00, 0x1b01, 0x1f42, 0x1f45, 0x1f47, 0x1586, 0x01c8, 0x01c9, 0x1b03,
    0x1b04, 0x1b01, 0x1f42, 0x1f45, 0x1f47, 0x1586, 0x01c8, 0x01c9, 0x1b03,
    0x1f45, 0x1f45, 0x1f45, 0x1f45, 0x1f45, 0x1f45, 0x1f45, 0x1f45, 0x1f45,
    0x1f45, 0x1f45, 0x1f45, 0x1f45, 0x1f45, 0x1f45, 0x1f45, 0x1f45, 0x1f45,
    0x0c10, 0x1e51, 0x1f52, 0x1f55, 0x1f57, 0x1596, 0x01d8, 0x01d9, 0x1e53,
    0x1e54, 0x1e51, 0x1f52, 0x1f55, 0x1f57, 0x1556, 0x0158, 0x0159, 0x1e53,
    0x1f45, 0x1f45, 0x1f55, 0x1f55, 0x1f55, 0x1f45, 0x1f45, 0x1f45, 0x1f45,
    0x1f45, 0x1f45, 0x1f55, 0x1f55, 0x1f55, 0x1f45, 0x1f45, 0x1f45, 0x1f45,
    0x0c20, 0x0321, 0x03a2, 0x1f65, 0x1f67, 0x15a6, 0x01e8, 0x01e9, 0x0323,
    0x0324, 0x0321, 0x03a2, 0x1f65, 0x1f67, 0x15a6, 0x01e8, 0x01e9, 0x0323,
    0x1f45, 0x1f45, 0x1f65, 0x1f65, 0x1f65, 0x1f45, 0x1f45, 0x1f45, 0x1f45,
    0x1f45, 0x1f45, 0x1f65, 0x1f65, 0x1f65, 0x1f45, 0x1f45, 0x1f45, 0x1f45,
    0x0c30, 0x0331, 0x03b2, 0x1f75, 0x1f77, 0x15b6, 0x01f8, 0x01f9, 0x0333,
    0x0334, 0x0331, 0x03b2, 0x1f75, 0x1f77, 0x15b6, 0x01f8, 0x01f9, 0x0333,
    0x1f45, 0x1f45, 0x1f75, 0x1f75, 0x1f75, 0x1f45, 0x1f45, 0x1f45, 0x1f45,
    0x1f45, 0x1f45, 0x1f75, 0x1f75, 0x1f75, 0x1f45, 0x1f45, 0x1f45, 0x1f45,
    // eARC: four channel groups, then (compat, Opus), then main codec.
    0x0b00, 0x1201, 0x1d02, 0x1505, 0x1507, 0x1606, 0x1f08, 0x1f09, 0x1d03,
    0x1204, 0x1204, 0x1d02, 0x1505, 0x1507, 0x1606, 0x1f08, 0x1f09, 0x1d03,
    0x1505, 0x1505, 0x1505, 0x1505, 0x1505, 0x1606, 0x1f08, 0x1f09, 0x1505,
    0x1505, 0x1505, 0x1505, 0x1505, 0x1505, 0x1606, 0x1f08, 0x1f09, 0x1505,
    0x0b10, 0x1211, 0x1d12, 0x1515, 0x1517, 0x1616, 0x1d18, 0x1d19, 0x1d13,
    0x1214, 0x1214, 0x1d12, 0x1515, 0x1517, 0x1616, 0x1d18, 0x1d19, 0x1d13,
    0x1505, 0x1505, 0x1515, 0x1515, 0x1515, 0x1616, 0x1d18, 0x1d19, 0x1505,
    0x1505, 0x1505, 0x1515, 0x1515, 0x1515, 0x1616, 0x1d18, 0x1d19, 0x1505,
    0x0b20, 0x1421, 0x1f22, 0x1525, 0x1527, 0x1626, 0x1f28, 0x1f29, 0x1f23,
    0x1424, 0x1424, 0x1f22, 0x1525, 0x1527, 0x1626, 0x1f28, 0x1f29, 0x1f23,
    0x1505, 0x1505, 0x1525, 0x1525, 0x1525, 0x1626, 0x1f28, 0x1f29, 0x1505,
    0x1505, 0x1505, 0x1525, 0x1525, 0x1525, 0x1626, 0x1f28, 0x1f29, 0x1505,
    0x0b30, 0x1431, 0x1f32, 0x1535, 0x1537, 0x1636, 0x1f38, 0x1f39, 0x1f33,
    0x1434, 0x1434, 0x1f32, 0x1535, 0x1537, 0x1636, 0x1f38, 0x1f39, 0x1f33,
    0x1505, 0x1505, 0x1535, 0x1535, 0x1535, 0x1636, 0x1f38, 0x1f39, 0x1505,
    0x1505, 0x1505, 0x1535, 0x1535, 0x1535, 0x1636, 0x1f38, 0x1f39, 0x1505,
    // Stereo: four channel groups, then (compat, Opus), then main codec.
    0x0c00, 0x1501, 0x1502, 0x1505, 0x1107, 0x1106, 0x1108, 0x1109, 0x1503,
    0x1504, 0x1501, 0x1502, 0x1505, 0x1107, 0x1106, 0x1108, 0x1109, 0x1503,
    0x1505, 0x1501, 0x1502, 0x1505, 0x1505, 0x1505, 0x1505, 0x1505, 0x1505,
    0x1505, 0x1501, 0x1502, 0x1505, 0x1505, 0x1505, 0x1505, 0x1505, 0x1505,
    0x0c10, 0x1f11, 0x1f12, 0x1f15, 0x0117, 0x0116, 0x0118, 0x0119, 0x1f13,
    0x1f14, 0x1f11, 0x1f12, 0x1f15, 0x1917, 0x1916, 0x1918, 0x1919, 0x1f13,
    0x0105, 0x1f11, 0x1f12, 0x1f15, 0x0115, 0x0105, 0x0105, 0x0105, 0x0105,
    0x0105, 0x1f11, 0x1f12, 0x1f15, 0x0115, 0x0105, 0x0105, 0x0105, 0x0105,
    0x0c20, 0x0121, 0x0122, 0x0125, 0x0127, 0x0126, 0x0128, 0x0129, 0x0123,
    0x0124, 0x0121, 0x0122, 0x0125, 0x0127, 0x0126, 0x0128, 0x0129, 0x0123,
    0x0105, 0x0121, 0x0122, 0x0125, 0x0125, 0x0105, 0x0105, 0x0105, 0x0105,
    0x0105, 0x0121, 0x0122, 0x0125, 0x0125, 0x0105, 0x0105, 0x0105, 0x0105,
    0x0c30, 0x0131, 0x0132, 0x0135, 0x0137, 0x0136, 0x0138, 0x0139, 0x0133,
    0x0134, 0x0131, 0x0132, 0x0135, 0x0137, 0x0136, 0x0138, 0x0139, 0x0133,
    0x0105, 0x0131, 0x0132, 0x0135, 0x0135, 0x0105, 0x0105, 0x0105, 0x0105,
    0x0105, 0x0131, 0x0132, 0x0135, 0x0135, 0x0105, 0x0105, 0x0105, 0x0105,
];

pub(super) fn named(r: &KernelRelease, offset: usize) -> u32 {
    let codec = if r.audio == PCM && r.tags & TAG_FLAC != 0 {
        8
    } else {
        r.audio as usize
    };
    let channels = usize::from((r.channels >> 1) & 3);
    let group = (channels << 2)
        | (usize::from(r.flags & OPTICAL_COMPAT) << 1)
        | usize::from(r.tags & TAG_OPUS != 0);
    u32::from(NAMED_AUDIO[offset + group * 9 + codec])
}

use AudioOutputProfile::*;
use WhyAudio::*;

impl WhyAudio {
    fn mask(self) -> u16 {
        match self {
            Aac => AUDIO_AAC,
            Pcm => AUDIO_PCM,
            Flac => AUDIO_FLAC,
            Opus => AUDIO_OPUS,
            Ac3 => AUDIO_AC3,
            Eac3 => AUDIO_EAC3,
            Dts => AUDIO_DTS,
            DtsHd => AUDIO_DTS_HD,
            TrueHd => AUDIO_TRUEHD,
            Other => AUDIO_OTHER,
        }
    }
    fn channel_count(self, t: &ContainerTruth) -> u8 {
        if t.channels_by_codec != [0; 10] {
            return t.channels_by_codec[self.mask().trailing_zeros() as usize].min(15);
        }
        match self {
            Ac3 | Dts | Pcm => t.optical_channels,
            TrueHd | DtsHd | Flac => t.lossless_channels,
            _ => t.best_channels,
        }
    }
    fn stereo(self, t: &ContainerTruth) -> bool {
        t.has_stereo_audio && t.stereo_codecs & self.mask() != 0
    }
}

fn pick(t: &ContainerTruth, output: AudioOutputProfile) -> Option<WhyAudio> {
    let preferred: &[WhyAudio] = match output {
        OpticalSpdif => &[Ac3, Dts, Pcm, Aac, Eac3],
        HdmiEarc => &[TrueHd, DtsHd, Eac3, Ac3, Dts],
        StereoPcm => &[Pcm, Aac, Ac3],
    };
    for &codec in preferred {
        if t.audio_codec_mask & codec.mask() == 0 {
            continue;
        }
        if output == OpticalSpdif && codec == Pcm && !codec.stereo(t) && codec.channel_count(t) > 2
        {
            continue;
        }
        return Some(codec);
    }
    // TrackCatalog breaks equal MIME ranks by default, channels, then the
    // first codec in this order. max_by_key keeps the last tie, so reverse.
    [TrueHd, DtsHd, Flac, Pcm, Eac3, Ac3, Dts, Opus, Aac, Other]
        .into_iter()
        .rev()
        .filter(|codec| t.audio_codec_mask & codec.mask() != 0)
        .max_by_key(|codec| {
            let bit = codec.mask();
            (
                t.default_codecs & bit != 0,
                t.channels_by_codec[bit.trailing_zeros() as usize].min(15),
            )
        })
}

pub(super) fn verified(t: &ContainerTruth, output: AudioOutputProfile) -> u32 {
    let codec = pick(t, output);
    let count = codec.unwrap_or(Other).channel_count(t);
    let stereo = codec.is_some_and(|c| c.stereo(t));
    let channels = match count {
        2 => 1,
        6 => 2,
        8 => 3,
        _ => 0,
    };
    let heavy = matches!(codec, Some(TrueHd | DtsHd));
    let native = matches!(codec, Some(Ac3 | Dts));
    let (badge, movie, anime) = match output {
        OpticalSpdif => {
            let direct = native || (codec == Some(Pcm) && (stereo || count <= 2));
            let badge = if direct || stereo {
                1
            } else if matches!(codec, Some(Eac3 | Pcm)) {
                2
            } else if heavy {
                3
            } else {
                0
            };
            let movie = if direct {
                7
            } else if codec == Some(Eac3) {
                5
            } else if heavy {
                1
            } else if stereo {
                6
            } else {
                3
            };
            let clean = matches!(codec, Some(Flac | Opus | Aac));
            let anime = if direct || (clean && (stereo || t.best_channels == 0)) {
                3
            } else if codec == Some(Eac3) {
                2
            } else {
                0
            };
            (badge, movie, anime)
        }
        HdmiEarc => {
            let lossless = heavy || matches!(codec, Some(Flac | Pcm));
            let movie = if lossless {
                if count >= 6 || (heavy && count == 0) {
                    7
                } else {
                    5
                }
            } else if codec == Some(Eac3) {
                6
            } else if native {
                5
            } else if count >= 6 {
                4
            } else {
                2
            };
            (0, movie, if lossless { 3 } else { 2 })
        }
        StereoPcm => {
            let friendly = matches!(codec, Some(Pcm | Aac | Ac3 | Flac | Opus));
            let movie = if friendly && stereo {
                7
            } else if friendly && t.best_channels == 0 {
                5
            } else {
                1
            };
            (
                0,
                movie,
                if stereo {
                    3
                } else if t.best_channels == 0 {
                    2
                } else {
                    0
                },
            )
        }
    };
    codec.map_or(0, |c| c as u32 + 1)
        | (channels << 4)
        | (badge << 6)
        | (movie << 8)
        | (anime << 11)
}
