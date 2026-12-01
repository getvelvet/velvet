// The Rust bridge mirrors these numeric codes. Zero is the missing value.
const AVC = 1;
const HEVC = 2;
const AV1 = 3;

const SDR = 1;
const HLG = 2;
const HDR10 = 4;
const HDR10_PLUS = 8;
const DV = 16;
const DV_HDR10 = 20;

const PROFILE_5 = 5;
const PROFILE_7 = 7;
const PROFILE_8 = 8;
const FEL = 9;
const MEL = 10;
const HYBRID = 11;
const LIKELY_PROFILE_7 = 12;

const AAC = 1;
const PCM = 2;
const AC3 = 3;
const DTS = 4;
const EAC3 = 5;
const DTS_HD = 6;
const TRUEHD = 7;

const STEREO = 2;
const SURROUND_51 = 5;
const SURROUND_71 = 7;

const BLURAY = 1;
const WEBRIP = 2;
const WEBDL = 3;
const REMUX = 4;
const CAM = 5;

const OPTICAL = 0;
const EARC = 1;
const STEREO_PCM = 2;
const OPTICAL_NATIVE = 1;
const OPTICAL_DOWNMIX = 2;
const OPTICAL_HEAVY = 3;

const HAS_HEVC = 1;
const HAS_AV1 = 2;
const HAS_DV = 4;
const HAS_HDR10 = 8;
const CACHED = 16;
const HAS_DV_FEL = 32;

const OPTICAL_COMPAT = 1;
const STEREOSCOPIC = 2;

// Release.tags: evidence the legacy score ignores and Goose v2 reads.
const TAG_DUAL_AUDIO = 1;
const TAG_MULTI_SUB = 2;
const TAG_RAW = 4;
const TAG_HARDSUB = 8;
const TAG_MINI = 16;
const TAG_UPSCALE = 32;
const TAG_HDTV = 64;
const TAG_DUB = 128;
const TAG_FLAC = 256;
const TAG_OPUS = 512;

struct Release {
    height:     u16,
    codec:      u8,
    hdr:        u8,
    audio:      u8,
    channels:   u8,
    source:     u8,
    dv_profile: u8,
    flags:      u8,
    bit_depth:  u8,
    revision:   u8,
    tags:       u16,
}

struct Scored {
    score: i32,
    badge: u8,
}

fn lower(c: u8) -> u8 {
    if c >= 'A' && c <= 'Z' { return c + ('a' - 'A'); }
    return c;
}

fn word_byte(c: u8) -> bool {
    return (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9');
}

fn tag_separator(c: u8) -> bool {
    return c == ' ' || c == '.' || c == '-' || c == '_' || c == ':' || c == '\t';
}

// A space in an alias matches one or more release separators. Punctuation in
// H.265, 5.1, DD+ and HDR10+ is otherwise literal.
fn prefix_end(text: const u8[:], start: i64, alias: const u8[:]) -> i64 {
    var pos = start;
    for expected in alias {
        if pos == text.len { return -1; }
        if expected == ' ' {
            if !tag_separator(text[pos]) { return -1; }
            while pos < text.len && tag_separator(text[pos]) { pos++; }
        } else {
            if lower(text[pos]) != expected { return -1; }
            pos++;
        }
    }
    return pos;
}

fn boundary(text: const u8[:], pos: i64) -> bool {
    return pos == text.len || !word_byte(lower(text[pos]));
}

fn tag(text: const u8[:], start: i64, alias: const u8[:]) -> bool {
    let end = prefix_end(text, start, alias);
    return end >= 0 && boundary(text, end);
}

fn preceded_by_tag(text: const u8[:], pos: i64, alias: const u8[:]) -> bool {
    let start = pos - alias.len - 1;
    return start >= 0 && (start == 0 || boundary(text, start - 1)) && tag(text, start, alias);
}

fn profile_group(text: const u8[:], pos: i64, end: i64) -> bool {
    if pos == 0 || text[pos - 1] != '-' { return false; }
    // Preserve paired tags such as DV-P7 and P7-FEL. Otherwise a trailing
    // hyphen suffix is generally a release group (for example -HYBRID).
    if preceded_by_tag(text, pos, "dv") || preceded_by_tag(text, pos, "dovi") ||
        preceded_by_tag(text, pos, "p7") || preceded_by_tag(text, pos, "dv7") {
        return false;
    }
    if tag(text, end, ".mkv") || tag(text, end, ".mp4") || tag(text, end, ".m2ts") ||
        tag(text, end, ".ts") { return true; }
    var tail = end;
    while tail < text.len && (text[tail] == ' ' || text[tail] == '\t') { tail++; }
    return tail == text.len || text[tail] == '\n' || text[tail] == '\r' ||
        (tail > end && (text[tail] >= 128 || text[tail] == '|' || text[tail] == '['));
}

fn resolution_tag(text: const u8[:], pos: i64) -> bool {
    return tag(text, pos, "2160p") || tag(text, pos, "1080p") || tag(text, pos, "720p") ||
        tag(text, pos, "480p") || tag(text, pos, "4k");
}

fn profile_tag(text: const u8[:], start: i64, alias: const u8[:], profile8: bool) -> bool {
    var end = prefix_end(text, start, alias);
    if end < 0 || !boundary(text, end) { return false; }
    if profile8 && end + 1 < text.len && text[end] == '.' &&
        (text[end + 1] == '1' || text[end + 1] == '4') && boundary(text, end + 2) {
        end += 2;
    }
    // Don't mistake P8.10 or DV7.1 for a supported alias. A resolution or
    // bit-depth tag starting with a digit is separate release metadata.
    if end + 1 < text.len && text[end] == '.' && text[end + 1] >= '0' && text[end + 1] <= '9' {
        return resolution_tag(text, end + 1) || tag(text, end + 1, "10bit") || tag(text, end + 1, "8bit");
    }
    return !profile_group(text, start, end);
}

fn numbered_profile(text: const u8[:], pos: i64) -> u8 {
    if profile_tag(text, pos, "p7", false) || profile_tag(text, pos, "profile 7", false) { return PROFILE_7; }
    if profile_tag(text, pos, "p8", true) || profile_tag(text, pos, "profile 8", true) { return PROFILE_8; }
    if profile_tag(text, pos, "p5", false) || profile_tag(text, pos, "profile 5", false) { return PROFILE_5; }
    return 0;
}

fn dv_numbered_profile(text: const u8[:], pos: i64) -> u8 {
    if profile_tag(text, pos, "dv7", false) { return PROFILE_7; }
    if profile_tag(text, pos, "dv8", true) { return PROFILE_8; }
    if profile_tag(text, pos, "dv5", false) { return PROFILE_5; }
    return 0;
}

fn profile_priority(profile: u8) -> u8 {
    return match profile {
        FEL => 6, MEL => 5, PROFILE_7 => 4, PROFILE_8 => 3, PROFILE_5 => 2, HYBRID => 1, _ => 0,
    };
}

fn record_profile(result: Release&, profile: u8) {
    if profile_priority(profile) > profile_priority(result.dv_profile) { result.dv_profile = profile; }
}

fn channel_at(text: const u8[:], pos: i64) -> u8 {
    if tag(text, pos, "7.1") { return SURROUND_71; }
    if tag(text, pos, "5.1") { return SURROUND_51; }
    if tag(text, pos, "2.0") { return STEREO; }
    return 0;
}

// Audio tags commonly run straight into the channels, e.g. DDP5.1.
fn audio_tag(result: Release&, text: const u8[:], pos: i64, alias: const u8[:], audio: u8) -> bool {
    let end = prefix_end(text, pos, alias);
    if end < 0 { return false; }
    var channels = channel_at(text, end);
    if channels == 0 && !boundary(text, end) { return false; }
    if channels == 0 {
        var next = end;
        while next < text.len && tag_separator(text[next]) { next++; }
        channels = channel_at(text, next);
        if channels == 0 && next > end {
            // Some scrapers normalize punctuation to spaces in the title.
            if tag(text, next, "7 1") { channels = SURROUND_71; }
            else if tag(text, next, "5 1") { channels = SURROUND_51; }
            else if tag(text, next, "2 0") { channels = STEREO; }
        }
    }
    if audio > result.audio {
        result.audio = audio;
        result.channels = channels;
    } else if audio == result.audio && channels > result.channels {
        result.channels = channels;
    }
    if audio == DTS || (audio == AC3 && (channels != 0 || alias != "dd")) ||
        (audio == PCM && alias != "flac") {
        result.flags |= OPTICAL_COMPAT;
    }
    return true;
}

// The lowercase byte after `pos`, or 0 at the end: arms dispatch on it so a
// word only tries the aliases that can match it.
fn next_byte(text: const u8[:], pos: i64) -> u8 {
    return if pos + 1 < text.len { lower(text[pos + 1]) } else { 0 };
}

// Episode revisions such as `01v2` or a bare `v3`. Returns 2..9, or 0.
fn revision_at(text: const u8[:], start: i64) -> u8 {
    var pos = start;
    while pos < text.len && text[pos] >= '0' && text[pos] <= '9' { pos++; }
    if pos + 1 >= text.len || lower(text[pos]) != 'v' { return 0; }
    let digit = text[pos + 1];
    if digit < '2' || digit > '9' || !boundary(text, pos + 2) { return 0; }
    return digit - '0';
}

fn scan(text: const u8[:]) -> Release {
    var result = default<Release>();
    var atmos = default<Release>();
    var loose_channels: u8 = 0;
    var in_word = false;
    for i in text.len {
        let c = lower(text[i]);
        let starts_word = !in_word && word_byte(c);
        in_word = word_byte(c);
        if !starts_word { continue; }
        // Words in the title before any release metadata are ambiguous.
        // Bare profile aliases also need DV evidence, checked after merging.
        let video_metadata = result.height != 0 || result.source != 0 || result.codec != 0;
        let metadata = video_metadata || result.hdr != 0;
        if c >= '0' && c <= '9' {
            let revision = revision_at(text, i);
            if revision > result.revision { result.revision = revision; }
        }
        match c {
            '3' => {
                if (video_metadata && tag(text, i, "3d")) || tag(text, i, "3d sbs") ||
                    tag(text, i, "3d ou") || tag(text, i, "3d hou") || tag(text, i, "3d mvc") ||
                    tag(text, i, "3d over under") || tag(text, i, "3d tab") {
                    result.flags |= STEREOSCOPIC;
                }
            },
            '2' => {
                if tag(text, i, "2160p") || tag(text, i, "2160") {
                    result.height = 2160;
                } else if tag(text, i, "2.0") && loose_channels < STEREO {
                    loose_channels = STEREO;
                }
            },
            '1' => {
                let next = next_byte(text, i);
                if next == '0' {
                    if result.height < 1080 && (tag(text, i, "1080p") || tag(text, i, "1080")) {
                        result.height = 1080;
                    } else if tag(text, i, "10bit") || tag(text, i, "10 bit") {
                        if result.bit_depth < 10 { result.bit_depth = 10; }
                    }
                } else if next == '2' && (tag(text, i, "12bit") || tag(text, i, "12 bit")) {
                    result.bit_depth = 12;
                }
            },
            '7' => {
                if result.height < 720 && (tag(text, i, "720p") || tag(text, i, "720")) {
                    result.height = 720;
                } else if tag(text, i, "7.1") {
                    loose_channels = SURROUND_71;
                }
            },
            '5' => {
                if tag(text, i, "5.1") && loose_channels < SURROUND_51 { loose_channels = SURROUND_51; }
            },
            '4' => {
                if tag(text, i, "4k") {
                    result.height = 2160;
                } else if result.height < 480 && (tag(text, i, "480p") || tag(text, i, "480")) {
                    result.height = 480;
                }
            },
            'u' => {
                let next = next_byte(text, i);
                if next == 'h' && tag(text, i, "uhd") {
                    result.height = 2160;
                } else if next == 'p' &&
                    (tag(text, i, "upscale") || tag(text, i, "upscaled") || tag(text, i, "upscaling")) {
                    result.tags |= TAG_UPSCALE;
                }
            },
            'a' => {
                if tag(text, i, "av1") {
                    result.codec = AV1;
                } else if result.codec < AVC && tag(text, i, "avc") {
                    result.codec = AVC;
                } else if !audio_tag(atmos, text, i, "atmos", TRUEHD) &&
                    (preceded_by_tag(text, i, "e") ||
                        (!audio_tag(result, text, i, "ac3", AC3) &&
                            !audio_tag(result, text, i, "ac 3", AC3))) {
                    audio_tag(result, text, i, "aac", AAC);
                }
            },
            'h' => {
                let next = next_byte(text, i);
                if next == 'd' {
                    if tag(text, i, "hdr10+") || tag(text, i, "hdr10plus") {
                        result.hdr |= HDR10_PLUS;
                    } else if tag(text, i, "hdr10") {
                        result.hdr |= HDR10;
                    } else if tag(text, i, "hdcam") || tag(text, i, "hd cam") || tag(text, i, "hdts") {
                        result.source = CAM;
                    } else if tag(text, i, "hdtv") || tag(text, i, "hdtvrip") {
                        result.tags |= TAG_HDTV;
                    }
                } else if next == 'l' {
                    if tag(text, i, "hlg") { result.hdr |= HLG; }
                } else if next == 'e' {
                    if result.codec < HEVC && tag(text, i, "hevc") { result.codec = HEVC; }
                } else if next == '2' {
                    if result.codec < HEVC && tag(text, i, "h265") {
                        result.codec = HEVC;
                    } else if result.codec < AVC && tag(text, i, "h264") {
                        result.codec = AVC;
                    }
                } else if next == 'y' {
                    if metadata && tag(text, i, "hybrid") && !profile_group(text, i, i + 6) {
                        record_profile(result, HYBRID);
                    }
                } else if next == 'i' {
                    if tag(text, i, "hi10p") || tag(text, i, "hi10") {
                        // Hi10P names 10-bit H.264 (High 10 profile).
                        if result.bit_depth < 10 { result.bit_depth = 10; }
                        if result.codec == 0 { result.codec = AVC; }
                    }
                } else if next == 'a' {
                    if tag(text, i, "half sbs") || tag(text, i, "half ou") || tag(text, i, "half tab") {
                        result.flags |= STEREOSCOPIC;
                    } else if tag(text, i, "hardsub") || tag(text, i, "hardsubs") || tag(text, i, "hardsubbed") {
                        result.tags |= TAG_HARDSUB;
                    }
                } else if next == 'c' {
                    if metadata && tag(text, i, "hc") { result.tags |= TAG_HARDSUB; }
                } else if next == 's' {
                    if tag(text, i, "hsbs") { result.flags |= STEREOSCOPIC; }
                } else if next == 't' {
                    if tag(text, i, "htab") { result.flags |= STEREOSCOPIC; }
                } else if next == 'o' {
                    if video_metadata && tag(text, i, "hou") { result.flags |= STEREOSCOPIC; }
                } else if tag_separator(next) {
                    if next == '.' && result.codec < HEVC && tag(text, i, "h.265") {
                        result.codec = HEVC;
                    } else if next == '.' && result.codec < AVC && tag(text, i, "h.264") {
                        result.codec = AVC;
                    } else if tag(text, i, "h sbs") || tag(text, i, "h ou") || tag(text, i, "h tab") {
                        result.flags |= STEREOSCOPIC;
                    }
                }
            },
            'x' => {
                if result.codec < HEVC && tag(text, i, "x265") {
                    result.codec = HEVC;
                } else if result.codec < AVC && tag(text, i, "x264") {
                    result.codec = AVC;
                }
            },
            'd' => {
                if i + 1 == text.len { continue; }
                // Dispatch by tag family so a title word doesn't try every audio alias.
                match lower(text[i + 1]) {
                    'v' => {
                        let profile = dv_numbered_profile(text, i);
                        if profile != 0 {
                            result.hdr |= DV;
                            record_profile(result, profile);
                        } else if tag(text, i, "dvdscr") {
                            result.source = CAM;
                        } else if tag(text, i, "dv") {
                            result.hdr |= DV;
                        }
                    },
                    'o' => {
                        if tag(text, i, "dovi") || tag(text, i, "dolby vision") || tag(text, i, "dolbyvision") {
                            result.hdr |= DV;
                        } else if !audio_tag(result, text, i, "dolby digital plus", EAC3) &&
                            !audio_tag(result, text, i, "dolby digital+", EAC3) &&
                            !audio_tag(result, text, i, "dolby digital +", EAC3) {
                            audio_tag(result, text, i, "dolby digital", AC3);
                        }
                    },
                    't' => {
                        if !audio_tag(result, text, i, "dts hd ma", DTS_HD) &&
                            !audio_tag(result, text, i, "dtshdma", DTS_HD) &&
                            !audio_tag(result, text, i, "dts hd", DTS_HD) &&
                            !audio_tag(result, text, i, "dtshd", DTS_HD) &&
                            !audio_tag(result, text, i, "dts ma", DTS_HD) &&
                            !audio_tag(result, text, i, "dts x", DTS_HD) &&
                            !audio_tag(result, text, i, "dtsx", DTS_HD) {
                            audio_tag(result, text, i, "dts", DTS);
                        }
                    },
                    'd' => {
                        if !audio_tag(result, text, i, "ddp", EAC3) &&
                            !audio_tag(result, text, i, "dd+", EAC3) {
                            audio_tag(result, text, i, "dd", AC3);
                        }
                    },
                    'u' => {
                        let third = next_byte(text, i + 1);
                        if third == 'a' && (tag(text, i, "dual audio") || tag(text, i, "dualaudio") ||
                            (metadata && tag(text, i, "dual"))) {
                            result.tags |= TAG_DUAL_AUDIO;
                        } else if third == 'b' &&
                            (tag(text, i, "dub") || tag(text, i, "dubs") || tag(text, i, "dubbed")) {
                            result.tags |= TAG_DUB;
                        }
                    },
                    _ => {},
                }
            },
            'e' => {
                if !audio_tag(result, text, i, "eac3", EAC3) && !audio_tag(result, text, i, "e ac3", EAC3) {
                    audio_tag(result, text, i, "e ac 3", EAC3);
                }
            },
            'f' => {
                if metadata && tag(text, i, "fel") && !profile_group(text, i, i + 3) {
                    record_profile(result, FEL);
                } else if audio_tag(result, text, i, "flac", PCM) {
                    result.tags |= TAG_FLAC;
                } else if tag(text, i, "fsbs") || tag(text, i, "full sbs") ||
                    tag(text, i, "ftab") || tag(text, i, "full tab") || tag(text, i, "full ou") {
                    result.flags |= STEREOSCOPIC;
                }
            },
            'l' => { audio_tag(result, text, i, "lpcm", PCM); },
            'm' => {
                let next = next_byte(text, i);
                if next == 'e' {
                    if metadata && tag(text, i, "mel") && !profile_group(text, i, i + 3) { record_profile(result, MEL); }
                } else if next == 'v' {
                    if video_metadata && tag(text, i, "mvc") { result.flags |= STEREOSCOPIC; }
                } else if next == 'u' {
                    if tag(text, i, "multi sub") || tag(text, i, "multi subs") ||
                        tag(text, i, "multisub") || tag(text, i, "multisubs") {
                        result.tags |= TAG_MULTI_SUB;
                    }
                } else if next == 'i' {
                    if tag(text, i, "minihd") || (metadata && tag(text, i, "mini")) { result.tags |= TAG_MINI; }
                }
            },
            'o' => {
                let next = next_byte(text, i);
                if next == 'v' && video_metadata && tag(text, i, "over under") { result.flags |= STEREOSCOPIC; }
                else if next == 'p' && tag(text, i, "opus") { result.tags |= TAG_OPUS; }
            },
            'p' => {
                if !audio_tag(result, text, i, "pcm", PCM) && metadata {
                    record_profile(result, numbered_profile(text, i));
                }
            },
            't' => {
                if tag(text, i, "ts") || tag(text, i, "telesync") {
                    result.source = CAM;
                } else {
                    audio_tag(result, text, i, "truehd", TRUEHD);
                }
            },
            's' => {
                if tag(text, i, "scr") || tag(text, i, "screener") {
                    result.source = CAM;
                } else if tag(text, i, "sdr") {
                    result.hdr |= SDR;
                } else if tag(text, i, "sbs") {
                    // SBS also names a broadcaster on web releases.
                    if tag(text, i, "sbs 3d") || (video_metadata &&
                        result.source != WEBDL && result.source != WEBRIP &&
                        !tag(text, i, "sbs web dl") && !tag(text, i, "sbs webdl") &&
                        !tag(text, i, "sbs web rip") && !tag(text, i, "sbs webrip")) {
                        result.flags |= STEREOSCOPIC;
                    }
                }
            },
            'c' => {
                if tag(text, i, "cam") || tag(text, i, "camrip") { result.source = CAM; }
            },
            'r' => {
                let next = next_byte(text, i);
                if next == 'e' && result.source < REMUX && tag(text, i, "remux") { result.source = REMUX; }
                else if next == 'a' && (tag(text, i, "raws") || (metadata && tag(text, i, "raw"))) {
                    result.tags |= TAG_RAW;
                }
            },
            'v' => {
                let revision = revision_at(text, i);
                if revision > result.revision { result.revision = revision; }
            },
            'w' => {
                if result.source < WEBDL && (tag(text, i, "web dl") || tag(text, i, "webdl")) {
                    result.source = WEBDL;
                } else if result.source < WEBRIP && (tag(text, i, "webrip") || tag(text, i, "web rip")) {
                    result.source = WEBRIP;
                }
            },
            'b' => {
                let next = next_byte(text, i);
                if next == 'l' {
                    if tag(text, i, "bluray3d") || tag(text, i, "blu ray3d") {
                        result.flags |= STEREOSCOPIC;
                        if result.source == 0 { result.source = BLURAY; }
                    } else if result.source == 0 && (tag(text, i, "bluray") || tag(text, i, "blu ray")) {
                        result.source = BLURAY;
                    }
                } else if next == 'd' {
                    if result.source == 0 && (tag(text, i, "bd") || tag(text, i, "bdrip") || tag(text, i, "bd rip")) {
                        result.source = BLURAY;
                    } else if result.source < REMUX && tag(text, i, "bdremux") {
                        result.source = REMUX;
                    }
                }
            },
            _ => {},
        }
    }
    // Atmos can be carried by either TrueHD or DD+. Use TrueHD as a
    // fallback only when the release supplies no explicit audio codec.
    if result.audio == 0 {
        result.audio = atmos.audio;
        result.channels = atmos.channels;
    }
    if result.channels == 0 { result.channels = loose_channels; }
    return result;
}

fn filename_tags(path: const u8[:]) -> Release {
    var start = 0;
    var end = path.len;
    for i in path.len {
        if path[i] == '/' || path[i] == '\\' { start = i + 1; }
    }
    // A terminal .ts in a filename is a transport-stream container.
    if end - start >= 3 && path[end - 3] == '.' &&
        lower(path[end - 2]) == 't' && lower(path[end - 1]) == 's' {
        end -= 3;
    }
    return scan(path[start..end]);
}

export fn velvet_parse(title: const u8[:], filename: const u8[:]) -> Release {
    var file = filename_tags(filename);
    let label = if title == filename { file } else { scan(title) };
    if file.height == 0 { file.height = label.height; }
    if file.codec == 0 { file.codec = label.codec; }
    if file.channels == 0 && (file.audio == 0 || label.audio == 0 || file.audio == label.audio) {
        file.channels = label.channels;
    }
    if file.audio == 0 { file.audio = label.audio; }
    file.flags |= label.flags;
    file.tags |= label.tags;
    if file.bit_depth < label.bit_depth { file.bit_depth = label.bit_depth; }
    if file.revision < label.revision { file.revision = label.revision; }
    // A filename may omit the HDR10 layer advertised by the scraper.
    let hdr = file.hdr | label.hdr;
    if (hdr & DV) != 0 && (hdr & (HDR10 | HDR10_PLUS)) != 0 { file.hdr = DV_HDR10; }
    else if (hdr & DV) != 0 { file.hdr = DV; }
    else if (hdr & HDR10_PLUS) != 0 { file.hdr = HDR10_PLUS; }
    else if (hdr & HDR10) != 0 { file.hdr = HDR10; }
    else if (hdr & HLG) != 0 { file.hdr = HLG; }
    else { file.hdr = SDR; }

    if label.source == CAM || file.source == 0 { file.source = label.source; }
    if (hdr & DV) == 0 { file.dv_profile = 0; }
    else if file.dv_profile == 0 ||
        (file.dv_profile == HYBRID && profile_priority(label.dv_profile) > profile_priority(HYBRID)) ||
        (file.dv_profile == PROFILE_7 && (label.dv_profile == FEL || label.dv_profile == MEL)) {
        file.dv_profile = label.dv_profile;
    }
    if (hdr & DV) != 0 && file.dv_profile == 0 && file.source == REMUX {
        file.dv_profile = LIKELY_PROFILE_7;
    }
    return file;
}

export fn velvet_score(
    release:     const Release&,
    size_bytes:  u64,
    seeders:     u32,
    duration_secs: u32,
    max_height:  u16,
    max_bitrate: u16,
    output:      u8,
    flags:       u8,
) -> Scored {
    var result = default<Scored>();
    if (flags & CACHED) != 0 { result.score += 1000; }
    result.score += (if seeders > 80 { 80 } else { seeders }) as i32;
    result.score += match release.height {
        2160 => 440, 1080 => 300, 720 => 160, 480 => 60, _ => 0,
    };
    if max_height != 0 && release.height > max_height { result.score -= 1600; }
    if (release.codec == AV1 && (flags & HAS_AV1) == 0) ||
        (release.codec == HEVC && (flags & HAS_HEVC) == 0) {
        result.score -= 1800;
    }

    let dolby_vision = (release.hdr & DV) != 0;
    let hdr10 = (release.hdr & (HDR10 | HDR10_PLUS)) != 0;
    let can_use_hdr10 = hdr10 && (flags & HAS_HDR10) != 0;
    let needs_fel_support = release.dv_profile == PROFILE_7 || release.dv_profile == FEL ||
        release.dv_profile == LIKELY_PROFILE_7 || (release.dv_profile == 0 && release.source == REMUX);
    if dolby_vision && (flags & HAS_DV) != 0 {
        if needs_fel_support && (flags & HAS_DV_FEL) == 0 {
            result.score += if can_use_hdr10 { 15 } else { -1800 };
        } else {
            result.score += 110;
        }
    } else if can_use_hdr10 {
        result.score += 75;
    } else if dolby_vision {
        result.score -= 1800;
    } else if hdr10 {
        result.score -= 120;
    } else if release.hdr == HLG {
        result.score += 35;
    }

    result.score += match release.source {
        CAM => -2500, REMUX => 85, WEBDL => 45, WEBRIP => 45, _ => 0,
    };

    // 1 Mbps is 125,000 bytes per second. Round the file bitrate up before
    // subtracting the integer limit so even the largest inputs cannot overflow.
    let seconds = if duration_secs == 0 { 7200 } else { duration_secs };
    let bytes_per_mbps = (seconds as u64) * 125000;
    if max_bitrate != 0 && size_bytes != 0 {
        let bitrate_mbps = (size_bytes - 1) / bytes_per_mbps + 1;
        if bitrate_mbps > max_bitrate {
            let excess = bitrate_mbps - max_bitrate;
            let penalty = (if excess > 100 { 100 } else { excess }) as i32;
            result.score -= 100 + penalty * 15;
        }
    }

    let heavy = release.audio == TRUEHD || release.audio == DTS_HD;
    let optical_native = release.audio == AC3 || release.audio == DTS || release.audio == PCM;
    if output == OPTICAL {
        if optical_native {
            result.score += 180;
            result.badge = OPTICAL_NATIVE;
        } else if heavy && (release.flags & OPTICAL_COMPAT) != 0 {
            result.score += 60;
            result.badge = OPTICAL_NATIVE;
        } else if release.audio == EAC3 {
            result.score -= 40;
            result.badge = OPTICAL_DOWNMIX;
        } else if heavy {
            result.score -= 220;
            result.badge = OPTICAL_HEAVY;
        }
    } else if output == EARC {
        if heavy { result.score += 180; }
        else if release.audio == EAC3 { result.score += 50; }
        else if optical_native { result.score += 30; }
    } else if output == STEREO_PCM {
        let stereo_friendly = release.audio == AAC || release.audio == PCM || release.audio == AC3;
        if stereo_friendly && release.channels == STEREO { result.score += 180; }
        else if stereo_friendly && release.channels == 0 { result.score += 60; }
        else if release.channels >= SURROUND_51 || heavy { result.score -= 80; }
    }
    // Reserved score shared with the TV's automatic retry filter. Keep the print
    // in the source picker for a viewer who explicitly chooses it.
    if (release.flags & STEREOSCOPIC) != 0 { result.score = -2147483647 - 1; }
    return result;
}

// ---------------------------------------------------------------------------
// Goose v2: a hard veto bitmask, a lexicographic u64 key and a provenance word.
// The key is packed into bits 34..0 (MSB first):
//   cached | identity_exact | pin_lineage | lang_fit(2) | domain block(18) |
//   outcome(4) | seekable(1) | seeders(7)
// Movie/TV block: curation(2) height(3) hdr(3) audio(3) source(3) bitrate(4)
// Anime block:    curation(2) anti_upscale(2) source(3) res(2) sub_dub(3) audio(2) revision(2), then 2 zero bits
// ---------------------------------------------------------------------------

// Truth.codec adds video codecs the filename parser never emits.
const VP9 = 4;
const MPEG2 = 5;
const VC1 = 6;

// Truth.container
const MKV = 1;
const MP4 = 2;
const AVI = 4;

// Truth.flags
const T_PRESENT = 1;
const T_CUES_PRESENT = 2;
const T_CUES_ABSENT = 4;
const T_ORDERED_CHAPTERS = 8;
const T_DV_EL = 16;
const T_TRACKS_KNOWN = 32;
const T_TARGET_AUDIO = 64;
const T_TARGET_SUB = 128;
const T_STYLED_SUB = 256;
const T_SIGNS_SONGS = 512;
const T_DUAL_AUDIO = 1024;
const T_STEREO_AUDIO = 2048;
const T_STEREO_3D = 4096;
const T_DV_CONFIG = 8192;
const T_SIZE_TRUSTED = 16384;

// Audio presence masks (Truth.audio_mask and the filename view).
const M_AAC = 1;
const M_AC3 = 2;
const M_EAC3 = 4;
const M_DTS = 8;
const M_DTS_HD = 16;
const M_TRUEHD = 32;
const M_PCM = 64;
const M_FLAC = 128;
const M_OPUS = 256;
const M_OTHER = 512;

// Caps.flags: bits 0..5 match the legacy flags byte (CACHED unused here).
const C_HI10P = 64;
const C_ORDERED_CHAPTERS = 128;

const DOMAIN_MOVIE = 0;
const DOMAIN_ANIME = 2;
const MODE_DUB = 2;
const MODE_DUAL = 3;

// Signals.flags
const S_CACHED = 1;
const S_PIN = 2;
const S_LEGACY = 4;
const S_HEAVY_DROPS = 8;
const S_SIZE_TRUSTED = 16;
const S_DURATION_TRUSTED = 32;

const VETO_CODEC_UNSUPPORTED = 1;
const VETO_HI10P_NO_HW_DECODE = 2;
const VETO_DV_EL_UNSUPPORTED = 4;
const VETO_OVER_LINK = 8;
const VETO_CAM = 16;
const VETO_3D_SBS = 32;
const VETO_LEGACY_CONTAINER = 64;
const VETO_NOT_SEEKABLE = 128;
const VETO_ORDERED_CHAPTERS = 256;
const VETO_IDENTITY_AMBIGUOUS = 512;
const VETO_NO_TARGET_SUB_OR_AUDIO = 1024;
const VETO_OUTCOME_FAILED = 2048;
const VETO_OVER_RESOLUTION = 4096;

// Provenance audio classes (why bits 12..15).
const A_AAC = 1;
const A_PCM = 2;
const A_FLAC = 3;
const A_OPUS = 4;
const A_AC3 = 5;
const A_EAC3 = 6;
const A_DTS = 7;
const A_DTS_HD = 8;
const A_TRUEHD = 9;
const A_OTHER = 10;

struct Truth {
    size_bytes:       u64,
    duration_secs:    u32,
    flags:            u32,
    height:           u16,
    audio_mask:       u16,
    codec:            u8,
    bit_depth:        u8,
    hdr:              u8,
    dv_profile:       u8,
    dv_bl_compat:     u8,
    container:        u8,
    optical_channels: u8,
    best_channels:    u8,
    lossless_channels: u8,
    // M_* codecs that have an eligible stereo (or mono) track.
    stereo_mask:      u16,
    // Most channels per codec: 4 bits each, indexed by the M_* bit position.
    codec_channels:   u64,
    // M_* codecs whose chosen track carries the container's default flag.
    default_mask:     u16,
}

struct Caps {
    flags:       u32,
    max_height:  u16,
    max_bitrate: u16,
    output:      u8,
}

struct Room {
    duration_secs: u32,
    domain:        u8,
    audio_mode:    u8,
}

struct Signals {
    flags:         u8,
    identity:      u8,
    lang_fit:      u8,
    curation:      u8,
    plays_ok:      u8,
    decoder_fails: u8,
}

struct ScoreV2 {
    key:  u64,
    veto: u32,
    why:  u32,
}

// The audio a print offers, from container facts or the release name.
struct Sound {
    mask:        u16,
    stereo_mask: u16,
    default_mask: u16,
    codec_channels: u64,
    native_ch:   u8,
    best_ch:     u8,
    lossless_ch: u8,
    stereo_ok: bool,
    compat:    bool,
}

fn channel_count(code: u8) -> u8 {
    return match code { STEREO => 2, SURROUND_51 => 6, SURROUND_71 => 8, _ => 0 };
}

fn channel_class(count: u8) -> u32 {
    if count == 2 { return 1; }
    if count == 6 { return 2; }
    if count == 8 { return 3; }
    return 0;
}

fn sound_of(release: const Release&, truth: const Truth&, verified: bool) -> Sound {
    var sound = default<Sound>();
    if verified && truth.audio_mask != 0 {
        sound.mask = truth.audio_mask;
        sound.native_ch = truth.optical_channels;
        sound.best_ch = truth.best_channels;
        sound.lossless_ch = truth.lossless_channels;
        sound.stereo_ok = (truth.flags & T_STEREO_AUDIO) != 0;
        sound.stereo_mask = truth.stereo_mask & truth.audio_mask;
        sound.codec_channels = truth.codec_channels;
        sound.default_mask = truth.default_mask & truth.audio_mask;
        return sound;
    }
    sound.mask = match release.audio {
        AAC => M_AAC, AC3 => M_AC3, DTS => M_DTS, EAC3 => M_EAC3,
        DTS_HD => M_DTS_HD, TRUEHD => M_TRUEHD, _ => 0,
    };
    if release.audio == PCM {
        sound.mask = if (release.tags & TAG_FLAC) != 0 { M_FLAC } else { M_PCM };
    }
    if (release.tags & TAG_OPUS) != 0 { sound.mask |= M_OPUS; }
    sound.compat = (release.flags & OPTICAL_COMPAT) != 0;
    sound.best_ch = channel_count(release.channels);
    sound.lossless_ch = sound.best_ch;
    // A compatibility track named beside heavy main audio has unknown channels.
    sound.native_ch = if (sound.mask & (M_AC3 | M_DTS | M_PCM)) != 0 { sound.best_ch } else { 0 };
    sound.stereo_ok = sound.best_ch == 2 &&
        (sound.mask & (M_AAC | M_PCM | M_AC3 | M_FLAC | M_OPUS)) != 0;
    sound.stereo_mask = if sound.stereo_ok { sound.mask } else { 0 };
    return sound;
}

fn class_bit(class: u32) -> u16 {
    return match class {
        A_AAC => M_AAC, A_PCM => M_PCM, A_FLAC => M_FLAC, A_OPUS => M_OPUS, A_AC3 => M_AC3,
        A_EAC3 => M_EAC3, A_DTS => M_DTS, A_DTS_HD => M_DTS_HD, A_TRUEHD => M_TRUEHD,
        A_OTHER => M_OTHER, _ => 0,
    };
}

// Codecs the TV leaves unlisted for an output share one MIME rank, so the TV
// breaks the tie by the default flag, then channel count (TrackCatalog.kt),
// then a fixed order. `codec_channels` is zero for release names.
fn unlisted_pick(sound: const Sound&, mask: u16) -> u32 {
    var best: u32 = 0;
    var best_default = false;
    var best_ch: u64 = 0;
    for code in [A_TRUEHD, A_DTS_HD, A_FLAC, A_PCM, A_EAC3, A_AC3, A_DTS, A_OPUS, A_AAC, A_OTHER] {
        let class = code as u32;
        let bit = class_bit(class);
        if (mask & bit) == 0 { continue; }
        let is_default = (sound.default_mask & bit) != 0;
        let ch = (sound.codec_channels >> (class_index(class) * 4)) & 15;
        if best == 0 || (is_default && !best_default) || (is_default == best_default && ch > best_ch) {
            best = class;
            best_default = is_default;
            best_ch = ch;
        }
    }
    return best;
}

// The track the TV plays for this output: its preferred MIME order per output
// (DeviceProfiles.kt), then the rest by channel count (TrackCatalog.kt).
fn tv_pick(sound: const Sound&, output: u8) -> u32 {
    var mask = sound.mask;
    // A compatibility track named beside heavy main audio is AC-3/DTS/PCM.
    if sound.compat { mask |= M_AC3; }
    if output == OPTICAL {
        if (mask & M_AC3) != 0 { return A_AC3; }
        if (mask & M_DTS) != 0 { return A_DTS; }
        if (mask & M_PCM) != 0 { return A_PCM; }
        if (mask & M_AAC) != 0 { return A_AAC; }
        if (mask & M_EAC3) != 0 { return A_EAC3; }
    } else if output == EARC {
        if (mask & M_TRUEHD) != 0 { return A_TRUEHD; }
        if (mask & M_DTS_HD) != 0 { return A_DTS_HD; }
        if (mask & M_EAC3) != 0 { return A_EAC3; }
        if (mask & M_AC3) != 0 { return A_AC3; }
        if (mask & M_DTS) != 0 { return A_DTS; }
    } else {
        if (mask & M_PCM) != 0 { return A_PCM; }
        if (mask & M_AAC) != 0 { return A_AAC; }
        if (mask & M_AC3) != 0 { return A_AC3; }
    }
    return unlisted_pick(sound, mask);
}

fn class_index(class: u32) -> u64 {
    return match class {
        A_AAC => 0, A_AC3 => 1, A_EAC3 => 2, A_DTS => 3, A_DTS_HD => 4, A_TRUEHD => 5,
        A_PCM => 6, A_FLAC => 7, A_OPUS => 8, _ => 9,
    };
}

// The picked track's own channel count: exact when container facts list
// channels per codec, otherwise the release name's best guess.
fn picked_channels(sound: const Sound&, class: u32) -> u8 {
    if sound.codec_channels != 0 {
        return ((sound.codec_channels >> (class_index(class) * 4)) & 15) as u8;
    }
    if class == A_AC3 || class == A_DTS || class == A_PCM { return sound.native_ch; }
    if class == A_TRUEHD || class == A_DTS_HD || class == A_FLAC { return sound.lossless_ch; }
    return sound.best_ch;
}

fn picked_stereo(sound: const Sound&, class: u32) -> bool {
    return sound.stereo_ok && (sound.stereo_mask & class_bit(class)) != 0;
}

// The picked track as (audio class, channel count). Rust replaces the count
// with the picked codec's own track when container facts know it.
fn reported_audio(sound: const Sound&, output: u8) -> u32 {
    let class = tv_pick(sound, output);
    return class | (channel_class(picked_channels(sound, class)) << 4);
}

fn movie_audio_fit(sound: const Sound&, output: u8) -> u64 {
    if sound.mask == 0 && !sound.compat {
        return if output == EARC { 3 } else { 4 };
    }
    let class = tv_pick(sound, output);
    let stereo = picked_stereo(sound, class);
    if output == OPTICAL {
        return match class {
            A_AC3 => 7, A_DTS => 7, A_PCM => 7,
            A_EAC3 => 5,
            A_TRUEHD => 1, A_DTS_HD => 1,
            _ => if stereo { 6 } else { 3 },
        };
    }
    if output == EARC {
        let channels = picked_channels(sound, class);
        // TrueHD/DTS-HD with unknown channels (a release name) are assumed surround.
        return match class {
            A_TRUEHD => if channels == 0 || channels >= 6 { 7 } else { 5 },
            A_DTS_HD => if channels == 0 || channels >= 6 { 7 } else { 5 },
            A_EAC3 => 6,
            A_AC3 => 5, A_DTS => 5,
            A_FLAC => if channels >= 6 { 7 } else { 5 },
            A_PCM => if channels >= 6 { 7 } else { 5 },
            _ => if channels >= 6 { 4 } else { 2 },
        };
    }
    let friendly = class == A_PCM || class == A_AAC || class == A_AC3 || class == A_FLAC || class == A_OPUS;
    if friendly && stereo { return 7; }
    if friendly && sound.best_ch == 0 { return 5; }
    return 1;
}

fn anime_audio_fit(sound: const Sound&, output: u8) -> u64 {
    if sound.mask == 0 && !sound.compat { return 1; }
    let class = tv_pick(sound, output);
    let stereo = picked_stereo(sound, class);
    if output == OPTICAL {
        // FLAC/Opus/AAC 2.0 decode to clean LPCM stereo over S/PDIF.
        if class == A_AC3 || class == A_DTS || class == A_PCM { return 3; }
        if (class == A_FLAC || class == A_OPUS || class == A_AAC) && (stereo || sound.best_ch == 0) { return 3; }
        if class == A_EAC3 { return 2; }
        return 0;
    }
    if output == EARC {
        if class == A_TRUEHD || class == A_DTS_HD || class == A_FLAC || class == A_PCM { return 3; }
        return 2;
    }
    if stereo { return 3; }
    if sound.best_ch == 0 { return 2; }
    return 0;
}

fn height_tier(height: u16) -> u64 {
    return match height { 2160 => 5, 1080 => 4, 720 => 3, 576 => 2, 480 => 2, _ => 1 };
}

fn resolution_class(height: u16) -> u32 {
    return match height { 2160 => 5, 1080 => 4, 720 => 3, 576 => 2, 480 => 1, _ => 0 };
}

fn dv_class(profile: u8) -> u32 {
    return match profile {
        PROFILE_5 => 1, PROFILE_7 => 2, PROFILE_8 => 3, FEL => 4, MEL => 5, HYBRID => 6,
        LIKELY_PROFILE_7 => 7, _ => 0,
    };
}

fn hdr_class(hdr: u8) -> u32 {
    if hdr == DV_HDR10 { return 5; }
    if (hdr & DV) != 0 { return 4; }
    if (hdr & HDR10_PLUS) != 0 { return 3; }
    if (hdr & HDR10) != 0 { return 2; }
    if hdr == HLG { return 1; }
    return 0;
}

fn source_class(source: u8, tags: u16) -> u32 {
    return match source {
        BLURAY => 1, WEBRIP => 2, WEBDL => 3, REMUX => 4,
        _ => if (tags & TAG_HDTV) != 0 { 5 } else { 0 },
    };
}

fn sub_dub_fit(release: const Release&, truth: const Truth&, verified: bool, mode: u8) -> u64 {
    let target_sub = (truth.flags & T_TARGET_SUB) != 0;
    let styled = (truth.flags & T_STYLED_SUB) != 0;
    let signs = (truth.flags & T_SIGNS_SONGS) != 0;
    let target_audio = (truth.flags & T_TARGET_AUDIO) != 0;
    let dual = (truth.flags & T_DUAL_AUDIO) != 0;
    let complete = (truth.flags & T_TRACKS_KNOWN) != 0;
    if verified && (complete || target_sub || target_audio) {
        if mode == MODE_DUB {
            if target_audio && signs { return 7; }
            if target_audio { return 6; }
            if target_sub { return 2; }
        } else if mode == MODE_DUAL {
            if dual && target_sub { return 7; }
            if dual { return 6; }
            if target_audio { return 5; }
            if target_sub { return 4; }
        } else {
            if target_sub && styled && signs { return 7; }
            if target_sub && styled { return 6; }
            if target_sub { return 5; }
            if target_audio { return 2; }
        }
        return 0;
    }
    let tags = release.tags;
    if (tags & TAG_RAW) != 0 { return 0; }
    if mode == MODE_DUB {
        if (tags & (TAG_DUB | TAG_DUAL_AUDIO)) != 0 { return 5; }
        if (tags & TAG_MULTI_SUB) != 0 { return 2; }
        return 3;
    }
    if mode == MODE_DUAL {
        if (tags & TAG_DUAL_AUDIO) != 0 { return 5; }
        if (tags & TAG_DUB) != 0 { return 4; }
        return 3;
    }
    if (tags & (TAG_MULTI_SUB | TAG_DUAL_AUDIO)) != 0 { return 4; }
    return 3;
}

// Bitrate as a percentage of the device link budget, or -1 when unknown.
fn link_percent(size_bytes: u64, seconds: u32, max_bitrate: u16) -> i64 {
    if size_bytes == 0 || seconds == 0 || max_bitrate == 0 { return -1; }
    let bytes_per_sec = size_bytes / seconds;
    // kbps = bytes/s * 8 / 1000; clamp first so the multiply cannot wrap.
    let kbps = if bytes_per_sec > 1000000000000 { 8000000000000 } else { bytes_per_sec * 8 / 1000 };
    let pct = kbps * 100 / ((max_bitrate as u64) * 1000);
    return if pct > 100000 { 100000 } else { pct as i64 };
}

fn bitrate_fit(pct: i64) -> u64 {
    if pct < 0 { return 6; }
    if pct <= 60 { return 7 + (pct as u64) * 8 / 60; }
    if pct <= 85 { return 15; }
    if pct <= 100 { return 15 - ((pct - 85) as u64) * 5 / 15; }
    if pct <= 115 { return 2; }
    return 1;
}

export fn velvet_score_v2(
    release: const Release&,
    truth:   const Truth&,
    caps:    const Caps&,
    room:    const Room&,
    signals: const Signals&,
    size_bytes: u64,
    seeders:    u32,
) -> ScoreV2 {
    var out = default<ScoreV2>();
    let verified = (truth.flags & T_PRESENT) != 0;
    let anime = room.domain == DOMAIN_ANIME;

    // Container facts override release-name guesses field by field.
    var height = release.height;
    var codec = release.codec;
    var bit_depth = release.bit_depth;
    var hdr = release.hdr;
    var dv_profile = release.dv_profile;
    var needs_fel = dv_profile == PROFILE_7 || dv_profile == FEL;
    var inferred_fel = dv_profile == LIKELY_PROFILE_7 || (dv_profile == 0 && release.source == REMUX);
    var dv_compat: u32 = 0;
    if verified {
        if truth.height != 0 { height = truth.height; }
        if truth.codec != 0 { codec = truth.codec; }
        if truth.bit_depth != 0 { bit_depth = truth.bit_depth; }
        if (truth.flags & T_DV_CONFIG) != 0 {
            // A Dolby Vision configuration record is definitive about the base layer.
            hdr = truth.hdr;
            // Profiles 4, 9 and 10 (AVC/AV1 bases) carry no profile code here.
            // The record's EL flag cannot tell MEL from FEL, so a name that
            // says MEL or FEL keeps that classification.
            // A profile 7 record without an enhancement layer plays single-layer,
            // like MEL, whatever the name says; with one, a name's MEL or FEL
            // says which layer it is.
            let has_el = (truth.flags & T_DV_EL) != 0;
            let named_layer = release.dv_profile == MEL || release.dv_profile == FEL;
            dv_profile = match truth.dv_profile {
                5 => PROFILE_5,
                7 => if !has_el { MEL } else if named_layer { release.dv_profile } else { PROFILE_7 },
                8 => PROFILE_8,
                _ => 0,
            };
            needs_fel = (truth.flags & T_DV_EL) != 0 && dv_profile != MEL;
            inferred_fel = false;
            dv_compat = match truth.dv_bl_compat { 1 => 1, 6 => 1, 2 => 2, 4 => 3, _ => 0 };
        } else if (truth.hdr & (HDR10 | HDR10_PLUS | HLG)) != 0 {
            // PQ/HLG seen in the stream and no DV configuration record: the
            // player signals Dolby Vision only from that record, so this plays
            // as HDR10 whatever the name says. The name may still add HDR10+.
            hdr = if ((truth.hdr | release.hdr) & HDR10_PLUS) != 0 && truth.hdr != HLG { HDR10_PLUS } else { truth.hdr };
            dv_profile = 0;
            needs_fel = false;
            inferred_fel = false;
        } else if truth.hdr == SDR {
            // Verified SDR colour (BT.709/601) with no DV record plays as SDR.
            hdr = SDR;
            dv_profile = 0;
            needs_fel = false;
            inferred_fel = false;
        }
    }

    // ---- vetoes ----
    if (release.flags & STEREOSCOPIC) != 0 || (verified && (truth.flags & T_STEREO_3D) != 0) {
        out.veto |= VETO_3D_SBS;
    }
    if release.source == CAM { out.veto |= VETO_CAM; }
    if (signals.flags & S_LEGACY) != 0 || (verified && truth.container == AVI) {
        out.veto |= VETO_LEGACY_CONTAINER;
    }
    if (codec == AV1 && (caps.flags & HAS_AV1) == 0) || (codec == HEVC && (caps.flags & HAS_HEVC) == 0) {
        out.veto |= VETO_CODEC_UNSUPPORTED;
    }
    if codec == AVC && bit_depth >= 10 && (caps.flags & C_HI10P) == 0 {
        out.veto |= VETO_HI10P_NO_HW_DECODE;
    }
    if caps.max_height != 0 && height > caps.max_height { out.veto |= VETO_OVER_RESOLUTION; }
    if verified && truth.container == MKV && (truth.flags & T_CUES_ABSENT) != 0 {
        out.veto |= VETO_NOT_SEEKABLE;
    }
    if verified && (truth.flags & T_ORDERED_CHAPTERS) != 0 && (caps.flags & C_ORDERED_CHAPTERS) == 0 {
        out.veto |= VETO_ORDERED_CHAPTERS;
    }
    if signals.identity == 0 { out.veto |= VETO_IDENTITY_AMBIGUOUS; }
    if signals.decoder_fails >= 2 { out.veto |= VETO_OUTCOME_FAILED; }

    // ---- picture fit (device-aware) ----
    let dv = (hdr & DV) != 0;
    let hdr10 = (hdr & (HDR10 | HDR10_PLUS)) != 0;
    let has_dv = (caps.flags & HAS_DV) != 0;
    let has_hdr10 = (caps.flags & HAS_HDR10) != 0;
    var hdr_fit: u64 = 2;
    if has_dv || has_hdr10 {
        if dv && has_dv {
            if (needs_fel || inferred_fel) && (caps.flags & HAS_DV_FEL) == 0 {
                if hdr10 && has_hdr10 { hdr_fit = 4; }
                else if inferred_fel && has_hdr10 { hdr_fit = 3; }
                else { hdr_fit = 0; out.veto |= VETO_DV_EL_UNSUPPORTED; }
            } else {
                hdr_fit = 7;
            }
        } else if dv {
            if hdr10 && has_hdr10 { hdr_fit = 5; }
            else { hdr_fit = 0; out.veto |= VETO_DV_EL_UNSUPPORTED; }
        } else if hdr10 {
            hdr_fit = if !has_hdr10 { 1 } else if (hdr & HDR10_PLUS) != 0 { 6 } else { 5 };
        } else if hdr == HLG {
            hdr_fit = 3;
        }
    } else {
        // SDR display: SDR first, HLG degrades gracefully, PQ needs tone mapping.
        if dv { hdr_fit = 0; out.veto |= VETO_DV_EL_UNSUPPORTED; }
        else if hdr10 { hdr_fit = 1; }
        else if hdr == HLG { hdr_fit = 2; }
        else { hdr_fit = 3; }
    }

    // ---- link budget ----
    var link_size = size_bytes;
    var size_trusted = (signals.flags & S_SIZE_TRUSTED) != 0;
    var seconds = room.duration_secs;
    var duration_trusted = (signals.flags & S_DURATION_TRUSTED) != 0 && seconds != 0;
    if verified && (truth.flags & T_SIZE_TRUSTED) != 0 {
        if truth.size_bytes != 0 { link_size = truth.size_bytes; size_trusted = true; }
        if truth.duration_secs != 0 { seconds = truth.duration_secs; duration_trusted = true; }
    }
    if seconds == 0 { seconds = 7200; }
    let pct = link_percent(link_size, seconds, caps.max_bitrate);
    if pct > 115 && size_trusted && duration_trusted { out.veto |= VETO_OVER_LINK; }

    // ---- audio ----
    let sound = sound_of(release, truth, verified);
    let reported = reported_audio(sound, caps.output);

    // ---- domain block ----
    let curation = (if signals.curation > 3 { 3 } else { signals.curation }) as u64;
    var bits: u64 = 0;
    var sub_fit: u64 = 0;
    if anime {
        let upscaled = (release.tags & TAG_UPSCALE) != 0;
        let anti_upscale: u64 = if upscaled { 1 }
            else if height == 2160 && release.source != REMUX && (hdr & (HDR10 | HDR10_PLUS | DV)) == 0 { 2 }
            else { 3 };
        let tags = release.tags;
        let source: u64 = if (tags & TAG_HARDSUB) != 0 { 0 }
            else if (tags & TAG_HDTV) != 0 { 1 }
            else if (tags & TAG_MINI) != 0 { 2 }
            else if release.source == BLURAY || release.source == REMUX { 5 }
            else if release.source == WEBDL || release.source == WEBRIP { 4 }
            else { 3 };
        let res: u64 = match height { 2160 => 3, 1080 => 3, 720 => 2, 480 => 0, _ => 1 };
        sub_fit = sub_dub_fit(release, truth, verified, room.audio_mode);
        if sub_fit == 0 { out.veto |= VETO_NO_TARGET_SUB_OR_AUDIO; }
        let revision: u64 = if release.revision >= 4 { 3 } else if release.revision >= 2 { release.revision - 1 } else { 0 };
        bits = (curation << 16) | (anti_upscale << 14) | (source << 11) | (res << 9) |
            (sub_fit << 6) | (anime_audio_fit(sound, caps.output) << 4) | (revision << 2);
    } else {
        let source: u64 = match release.source {
            REMUX => 5, BLURAY => 4, WEBDL => 4, WEBRIP => 3,
            _ => if (release.tags & TAG_HDTV) != 0 { 1 } else { 2 },
        };
        let height_fit: u64 = if (out.veto & VETO_OVER_RESOLUTION) != 0 { 0 } else { height_tier(height) };
        bits = (curation << 16) | (height_fit << 13) | (hdr_fit << 10) |
            (movie_audio_fit(sound, caps.output) << 7) | (source << 4) | bitrate_fit(pct);
    }

    // ---- shared bits ----
    var outcome: i64 = 8;
    outcome += (if signals.plays_ok > 4 { 4 } else { signals.plays_ok }) as i64;
    if signals.decoder_fails >= 1 { outcome -= 4; }
    if (signals.flags & S_HEAVY_DROPS) != 0 { outcome -= 2; }
    if outcome < 0 { outcome = 0; }
    if outcome > 15 { outcome = 15; }
    let seekable = verified && (truth.container == MP4 || (truth.flags & T_CUES_PRESENT) != 0);
    let lang_fit = (if signals.lang_fit > 3 { 3 } else { signals.lang_fit }) as u64;

    var key: u64 = 0;
    if (signals.flags & S_CACHED) != 0 { key |= 1 << 34; }
    if signals.identity >= 2 { key |= 1 << 33; }
    if (signals.flags & S_PIN) != 0 { key |= 1 << 32; }
    key |= lang_fit << 30;
    key |= bits << 12;
    key |= (outcome as u64) << 8;
    if seekable { key |= 1 << 7; }
    key |= (if seeders > 127 { 127 } else { seeders }) as u64;
    out.key = key;

    // ---- provenance ----
    var badge: u32 = 0;
    if caps.output == OPTICAL {
        let picked = tv_pick(sound, OPTICAL);
        if picked == A_AC3 || picked == A_DTS || picked == A_PCM || picked_stereo(sound, picked) {
            badge = OPTICAL_NATIVE;
        } else if picked == A_EAC3 {
            badge = OPTICAL_DOWNMIX;
        } else if picked == A_TRUEHD || picked == A_DTS_HD {
            badge = OPTICAL_HEAVY;
        }
    }
    let dual = (release.tags & TAG_DUAL_AUDIO) != 0 || (verified && (truth.flags & T_DUAL_AUDIO) != 0);
    var why: u32 = 0;
    if verified { why |= 1; }
    why |= resolution_class(height) << 1;
    why |= hdr_class(hdr) << 4;
    if dv { why |= dv_class(dv_profile) << 7; why |= dv_compat << 10; }
    why |= (reported & 15) << 12;
    why |= (reported >> 4) << 16;
    why |= source_class(release.source, release.tags) << 18;
    why |= ((if signals.curation > 3 { 3 } else { signals.curation }) as u32) << 21;
    why |= badge << 23;
    if bit_depth >= 10 { why |= 1 << 25; }
    if (signals.flags & S_CACHED) != 0 { why |= 1 << 26; }
    if signals.plays_ok > 0 && signals.decoder_fails == 0 { why |= 1 << 27; }
    if dual { why |= 1 << 28; }
    if verified && (truth.flags & T_SIGNS_SONGS) != 0 { why |= 1 << 29; }
    why |= ((room.domain & 3) as u32) << 30;
    out.why = why;
    return out;
}
