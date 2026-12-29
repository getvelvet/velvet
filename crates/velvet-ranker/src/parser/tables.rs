//! Store the folded byte and character classes in one lookup. A word of at
//! most eight bytes fits in a u64, so even a hash hit needs no string scan.
use super::*;

pub(super) const WORD: u16 = 0x100;
pub(super) const SEPARATOR: u16 = 0x200;
pub(super) const DIGIT: u16 = 0x400;

pub(super) static ASCII: [u16; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let c = i as u8;
        let flags = match c {
            b'0'..=b'9' => WORD | DIGIT,
            b'A'..=b'Z' | b'a'..=b'z' => WORD,
            b'.' | b' ' | b'-' | b'_' | b':' | b'\t' => SEPARATOR,
            _ => 0,
        };
        table[i] = c.to_ascii_lowercase() as u16 | flags;
        i += 1;
    }
    table
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Action {
    #[default]
    Unknown,
    Raster(u16),
    Hint(u16),
    Codec(u8),
    Range(u8),
    Tag(u16),
    ReleaseTag(u16),
    Source(u8),
    Channels(u8),
    Revision(u8),
    Audio(u8),
    Attached(u8),
    Cam,
    AmbiguousCam,
    HdCam,
    HqCam,
    Disc,
    Blu,
    Br,
    Web,
    Remux,
    Disc3d,
    Depth,
    Hi10,
    H,
    X,
    Hdr10,
    Profile,
    DvNumber,
    Layer(u8),
    Stereo,
    Stereo3d,
    StereoPrefix,
    StereoVideo,
    Sbs,
    Over,
    Dual,
    Multi,
    Multiple,
    Mini,
    Hc,
    Raw,
    Raws,
    Repack,
    Alias,
    Atmos,
    Flac,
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
    use Action::*;
    let groups: &[(Action, &[&str])] = &[
        (Raster(480), &["480i", "480p"]),
        (Raster(576), &["576i", "576p"]),
        (Raster(720), &["720p"]),
        (Raster(1080), &["1080p", "1080i"]),
        (Raster(1440), &["1440p"]),
        (Raster(2160), &["2160p"]),
        (Hint(480), &["480"]),
        (Hint(720), &["720"]),
        (Hint(1080), &["1080"]),
        (Hint(2160), &["4k", "2160", "uhd"]),
        (Codec(AVC), &["x264", "avc", "avc1", "h264"]),
        (Codec(HEVC), &["hevc", "x265", "h265"]),
        (Codec(AV1), &["av1"]),
        (H, &["h"]),
        (X, &["x"]),
        (Hi10, &["hi10", "hi10p"]),
        (Depth, &["10", "12", "10bit", "12bit"]),
        (Range(SDR), &["sdr"]),
        (Range(HLG), &["hlg"]),
        (Range(HDR10), &["hdr"]),
        (Range(HDR10_PLUS), &["hdr10p"]),
        (Hdr10, &["hdr10"]),
        (Range(DV), &["dv", "dovi"]),
        (Profile, &["p5", "p7", "p8", "profile"]),
        (DvNumber, &["dv5", "dv7", "dv8"]),
        (Layer(FEL), &["fel"]),
        (Layer(MEL), &["mel"]),
        (Layer(HYBRID), &["hybrid"]),
        (Stereo, &["hsbs", "htab", "fsbs", "ftab"]),
        (Stereo3d, &["3d"]),
        (StereoPrefix, &["full", "half"]),
        (StereoVideo, &["mvc", "hou"]),
        (Over, &["over"]),
        (Sbs, &["sbs"]),
        (Source(BLURAY), &["bluray", "brrip", "bdrip"]),
        (Disc3d, &["bluray3d"]),
        (Source(WEBRIP), &["webrip"]),
        (Source(WEBDL), &["webdl"]),
        (Source(REMUX), &["bdremux"]),
        (Web, &["web"]),
        (Disc, &["bd"]),
        (Blu, &["blu"]),
        (Br, &["br"]),
        (Remux, &["remux"]),
        (
            Cam,
            &[
                "hqcam", "telesync", "dvdscr", "hdtc", "hdts", "hdcam", "camrip",
            ],
        ),
        (
            AmbiguousCam,
            &["cam", "scr", "screener", "telecine", "tc", "ts", "r5"],
        ),
        (HdCam, &["hd"]),
        (HqCam, &["hq"]),
        (Tag(TAG_MULTI_SUB), &["multisub"]),
        (Tag(TAG_HARDSUB), &["hardsubs", "hardsub"]),
        (Tag(TAG_MINI), &["minihd"]),
        (Tag(TAG_UPSCALE), &["upscaled", "upscale"]),
        (Tag(TAG_DUB), &["dubbed", "dub", "dubs"]),
        (ReleaseTag(TAG_HDTV), &["hdtvrip", "hdtv"]),
        (ReleaseTag(TAG_OPUS), &["opus"]),
        (Multi, &["multi"]),
        (Multiple, &["multiple"]),
        (Dual, &["dual"]),
        (Hc, &["hc"]),
        (Mini, &["mini"]),
        (Raw, &["raw"]),
        (Raws, &["raws"]),
        (Repack, &["proper", "repack"]),
        (Revision(2), &["v2"]),
        (Revision(3), &["v3"]),
        (Revision(4), &["v4"]),
        (Revision(5), &["v5"]),
        (Revision(6), &["v6"]),
        (Revision(7), &["v7"]),
        (Revision(8), &["v8"]),
        (Revision(9), &["v9"]),
        (Channels(STEREO), &["2ch"]),
        (Channels(SURROUND_51), &["6ch"]),
        (Channels(SURROUND_71), &["8ch"]),
        (Audio(AAC), &["aac"]),
        (Audio(AC3), &["ac3"]),
        (Audio(EAC3), &["ddp", "ddpa", "eac3"]),
        (Audio(TRUEHD), &["truehd"]),
        (Audio(PCM), &["pcm", "lpcm"]),
        (Flac, &["flac"]),
        (Atmos, &["atmos"]),
        (Attached(AAC), &["aac2"]),
        (Attached(AC3), &["dd7"]),
        (Attached(EAC3), &["ddp7"]),
        (
            Alias,
            &[
                "dts", "dtsma", "dtshdhra", "dd", "dtshd", "dtsx", "dolby", "dtshdma", "ac", "e",
            ],
        ),
    ];
    let mut table = Dispatch {
        keys: [0; 512],
        actions: [Unknown; 512],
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
    if TABLE.keys[index] == key {
        TABLE.actions[index]
    } else {
        Action::Unknown
    }
}
