//! Store the folded byte and character classes in one lookup. A word of at
//! most eight bytes fits in a u64, so even a hash hit needs no string scan.
use super::*;

pub(super) const WORD: u16 = 0x100;
pub(super) const SEPARATOR: u16 = 0x200;
pub(super) const DIGIT: u16 = 0x400;
pub(super) const BRACKET: u16 = 0x800;

pub(super) static ASCII: [u16; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let c = i as u8;
        let flags = match c {
            b'0'..=b'9' => WORD | DIGIT,
            b'A'..=b'Z' | b'a'..=b'z' => WORD,
            b'.' | b' ' | b'-' | b'_' | b':' | b'\t' => SEPARATOR,
            b'[' | b']' | b'(' | b')' => BRACKET,
            _ => 0,
        };
        table[i] = c.to_ascii_lowercase() as u16 | flags;
        i += 1;
    }
    table
};

/// Compact 2-byte action entry: top 4 bits carry the kind (0..=12), low 12 bits
/// carry the payload (resolution, tag bit, codec/source code, or unit variant).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Action(u16);

const _: () = assert!(std::mem::size_of::<Action>() == 2);

pub(super) const KIND_RASTER: u16 = 0;
pub(super) const KIND_HINT: u16 = 1;
pub(super) const KIND_CODEC: u16 = 2;
pub(super) const KIND_RANGE: u16 = 3;
pub(super) const KIND_TAG: u16 = 4;
pub(super) const KIND_RELEASE_TAG: u16 = 5;
pub(super) const KIND_SOURCE: u16 = 6;
pub(super) const KIND_CHANNELS: u16 = 7;
pub(super) const KIND_REVISION: u16 = 8;
pub(super) const KIND_AUDIO: u16 = 9;
pub(super) const KIND_ATTACHED: u16 = 10;
pub(super) const KIND_LAYER: u16 = 11;
pub(super) const KIND_UNIT: u16 = 12;

impl Action {
    pub(super) const UNKNOWN: Self = Self(0);

    const fn pack(kind: u16, payload: u16) -> Self {
        assert!(kind < 16 && payload < 4096);
        Self((kind << 12) | payload)
    }

    const fn raster(h: u16) -> Self {
        assert!(h > 0 && h < 4096);
        Self(h)
    }
    const fn hint(h: u16) -> Self {
        Self::pack(KIND_HINT, h)
    }
    const fn codec(c: u8) -> Self {
        Self::pack(KIND_CODEC, c as u16)
    }
    const fn range(r: u8) -> Self {
        Self::pack(KIND_RANGE, r as u16)
    }
    const fn tag(t: u16) -> Self {
        Self::pack(KIND_TAG, t)
    }
    const fn release_tag(t: u16) -> Self {
        Self::pack(KIND_RELEASE_TAG, t)
    }
    const fn source(s: u8) -> Self {
        Self::pack(KIND_SOURCE, s as u16)
    }
    const fn channels(c: u8) -> Self {
        Self::pack(KIND_CHANNELS, c as u16)
    }
    const fn revision(r: u8) -> Self {
        Self::pack(KIND_REVISION, r as u16)
    }
    const fn audio(a: u8) -> Self {
        Self::pack(KIND_AUDIO, a as u16)
    }
    const fn attached(a: u8) -> Self {
        Self::pack(KIND_ATTACHED, a as u16)
    }
    const fn layer(l: u8) -> Self {
        Self::pack(KIND_LAYER, l as u16)
    }

    pub(super) const CAM: Self = Self::pack(KIND_UNIT, 0);
    pub(super) const AMBIGUOUS_CAM: Self = Self::pack(KIND_UNIT, 1);
    pub(super) const HD_CAM: Self = Self::pack(KIND_UNIT, 2);
    pub(super) const HQ_CAM: Self = Self::pack(KIND_UNIT, 3);
    pub(super) const DISC: Self = Self::pack(KIND_UNIT, 4);
    pub(super) const BLU: Self = Self::pack(KIND_UNIT, 5);
    pub(super) const BR: Self = Self::pack(KIND_UNIT, 6);
    pub(super) const WEB: Self = Self::pack(KIND_UNIT, 7);
    pub(super) const REMUX_WORD: Self = Self::pack(KIND_UNIT, 8);
    pub(super) const DISC_3D: Self = Self::pack(KIND_UNIT, 9);
    pub(super) const DEPTH: Self = Self::pack(KIND_UNIT, 10);
    pub(super) const HI10: Self = Self::pack(KIND_UNIT, 11);
    pub(super) const H: Self = Self::pack(KIND_UNIT, 12);
    pub(super) const X: Self = Self::pack(KIND_UNIT, 13);
    pub(super) const HDR10_WORD: Self = Self::pack(KIND_UNIT, 14);
    pub(super) const PROFILE: Self = Self::pack(KIND_UNIT, 15);
    pub(super) const DV_NUMBER: Self = Self::pack(KIND_UNIT, 16);
    pub(super) const STEREO_TAG: Self = Self::pack(KIND_UNIT, 17);
    pub(super) const STEREO_3D: Self = Self::pack(KIND_UNIT, 18);
    pub(super) const STEREO_PREFIX: Self = Self::pack(KIND_UNIT, 19);
    pub(super) const STEREO_VIDEO: Self = Self::pack(KIND_UNIT, 20);
    pub(super) const SBS: Self = Self::pack(KIND_UNIT, 21);
    pub(super) const OVER: Self = Self::pack(KIND_UNIT, 22);
    pub(super) const DUAL: Self = Self::pack(KIND_UNIT, 23);
    pub(super) const MULTI: Self = Self::pack(KIND_UNIT, 24);
    pub(super) const MULTIPLE: Self = Self::pack(KIND_UNIT, 25);
    pub(super) const MINI: Self = Self::pack(KIND_UNIT, 26);
    pub(super) const HC: Self = Self::pack(KIND_UNIT, 27);
    pub(super) const RAW: Self = Self::pack(KIND_UNIT, 28);
    pub(super) const RAWS: Self = Self::pack(KIND_UNIT, 29);
    pub(super) const REPACK: Self = Self::pack(KIND_UNIT, 30);
    pub(super) const ALIAS: Self = Self::pack(KIND_UNIT, 31);
    pub(super) const ATMOS: Self = Self::pack(KIND_UNIT, 32);
    pub(super) const FLAC: Self = Self::pack(KIND_UNIT, 33);

    #[inline]
    pub(super) const fn is_unknown(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub(super) const fn is_raster(self) -> bool {
        self.0 != 0 && self.0 < 4096
    }

    #[inline]
    pub(super) const fn raster_height(self) -> u16 {
        if self.0 < 4096 { self.0 } else { 0 }
    }

    #[inline]
    pub(super) const fn kind(self) -> u16 {
        self.0 >> 12
    }

    #[inline]
    pub(super) const fn payload(self) -> u16 {
        self.0 & 0x0fff
    }
}

const fn slot(key: u64) -> usize {
    (key.wrapping_mul(3_533_171_134_120_093_425) >> 55) as usize
}

struct Dispatch {
    keys: [u64; 512],
    actions: [Action; 512],
}

// The multiplier is collision-free for this vocabulary. Check additions at
// compile time, and always verify the whole key for arbitrary user input.
static TABLE: Dispatch = {
    let groups: &[(Action, &[&str])] = &[
        (Action::raster(480), &["480i", "480p"]),
        (Action::raster(576), &["576i", "576p"]),
        (Action::raster(720), &["720p"]),
        (Action::raster(1080), &["1080p", "1080i"]),
        (Action::raster(1440), &["1440p"]),
        (Action::raster(2160), &["2160p"]),
        (Action::hint(480), &["480"]),
        (Action::hint(720), &["720"]),
        (Action::hint(1080), &["1080"]),
        (Action::hint(2160), &["4k", "2160", "uhd"]),
        (Action::codec(AVC), &["x264", "avc", "avc1", "h264"]),
        (Action::codec(HEVC), &["hevc", "x265", "h265"]),
        (Action::codec(AV1), &["av1"]),
        (Action::H, &["h"]),
        (Action::X, &["x"]),
        (Action::HI10, &["hi10", "hi10p"]),
        (Action::DEPTH, &["10", "12", "10bit", "12bit"]),
        (Action::range(SDR), &["sdr"]),
        (Action::range(HLG), &["hlg"]),
        (Action::range(HDR10), &["hdr"]),
        (Action::range(HDR10_PLUS), &["hdr10p"]),
        (Action::HDR10_WORD, &["hdr10"]),
        (Action::range(DV), &["dv", "dovi"]),
        (Action::PROFILE, &["p5", "p7", "p8", "profile"]),
        (Action::DV_NUMBER, &["dv5", "dv7", "dv8"]),
        (Action::layer(FEL), &["fel"]),
        (Action::layer(MEL), &["mel"]),
        (Action::layer(HYBRID), &["hybrid"]),
        (Action::STEREO_TAG, &["hsbs", "htab", "fsbs", "ftab"]),
        (Action::STEREO_3D, &["3d"]),
        (Action::STEREO_PREFIX, &["full", "half"]),
        (Action::STEREO_VIDEO, &["mvc", "hou"]),
        (Action::OVER, &["over"]),
        (Action::SBS, &["sbs"]),
        (Action::source(BLURAY), &["bluray", "brrip", "bdrip"]),
        (Action::DISC_3D, &["bluray3d"]),
        (Action::source(WEBRIP), &["webrip"]),
        (Action::source(WEBDL), &["webdl"]),
        (Action::source(REMUX), &["bdremux"]),
        (Action::WEB, &["web"]),
        (Action::DISC, &["bd"]),
        (Action::BLU, &["blu"]),
        (Action::BR, &["br"]),
        (Action::REMUX_WORD, &["remux"]),
        (
            Action::CAM,
            &[
                "hqcam", "telesync", "dvdscr", "hdtc", "hdts", "hdcam", "camrip",
            ],
        ),
        (
            Action::AMBIGUOUS_CAM,
            &["cam", "scr", "screener", "telecine", "tc", "ts", "r5"],
        ),
        (Action::HD_CAM, &["hd"]),
        (Action::HQ_CAM, &["hq"]),
        (Action::tag(TAG_MULTI_SUB), &["multisub"]),
        (Action::tag(TAG_HARDSUB), &["hardsubs", "hardsub"]),
        (Action::tag(TAG_MINI), &["minihd"]),
        (Action::tag(TAG_UPSCALE), &["upscaled", "upscale"]),
        (Action::tag(TAG_DUB), &["dubbed", "dub", "dubs"]),
        (Action::release_tag(TAG_HDTV), &["hdtvrip", "hdtv"]),
        (Action::release_tag(TAG_OPUS), &["opus"]),
        (Action::MULTI, &["multi"]),
        (Action::MULTIPLE, &["multiple"]),
        (Action::DUAL, &["dual"]),
        (Action::HC, &["hc"]),
        (Action::MINI, &["mini"]),
        (Action::RAW, &["raw"]),
        (Action::RAWS, &["raws"]),
        (Action::REPACK, &["proper", "repack"]),
        (Action::revision(2), &["v2"]),
        (Action::revision(3), &["v3"]),
        (Action::revision(4), &["v4"]),
        (Action::revision(5), &["v5"]),
        (Action::revision(6), &["v6"]),
        (Action::revision(7), &["v7"]),
        (Action::revision(8), &["v8"]),
        (Action::revision(9), &["v9"]),
        (Action::channels(STEREO), &["2ch"]),
        (Action::channels(SURROUND_51), &["6ch"]),
        (Action::channels(SURROUND_71), &["8ch"]),
        (Action::audio(AAC), &["aac"]),
        (Action::audio(AC3), &["ac3"]),
        (Action::audio(EAC3), &["ddp", "ddpa", "eac3"]),
        (Action::audio(TRUEHD), &["truehd"]),
        (Action::audio(PCM), &["pcm", "lpcm"]),
        (Action::FLAC, &["flac"]),
        (Action::ATMOS, &["atmos"]),
        (Action::attached(AAC), &["aac2"]),
        (Action::attached(AC3), &["dd7"]),
        (Action::attached(EAC3), &["ddp7"]),
        (
            Action::ALIAS,
            &[
                "dts", "dtsma", "dtshdhra", "dd", "dtshd", "dtsx", "dolby", "dtshdma", "ac", "e",
            ],
        ),
    ];
    let mut table = Dispatch {
        keys: [0; 512],
        actions: [Action::UNKNOWN; 512],
    };
    let mut i = 0;
    while i < groups.len() {
        let (action, words) = groups[i];
        let mut j = 0;
        while j < words.len() {
            let bytes = words[j].as_bytes();
            assert!(!bytes.is_empty() && bytes.len() <= 8);
            let mut k = 0;
            let mut key = 0;
            while k < bytes.len() {
                key = (key << 8) | bytes[k] as u64;
                k += 1;
            }
            let index = slot(key);
            assert!(table.keys[index] == 0);
            table.keys[index] = key;
            table.actions[index] = action;
            j += 1;
        }
        i += 1;
    }
    table
};

#[inline]
pub(super) fn action(key: u64) -> Action {
    let index = slot(key);
    if key != 0 && TABLE.keys[index] == key {
        TABLE.actions[index]
    } else {
        Action::UNKNOWN
    }
}
