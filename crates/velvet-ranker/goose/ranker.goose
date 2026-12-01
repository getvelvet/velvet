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

struct Release {
    height:     u16,
    codec:      u8,
    hdr:        u8,
    audio:      u8,
    channels:   u8,
    source:     u8,
    dv_profile: u8,
    flags:      u8,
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
                if result.height < 1080 && (tag(text, i, "1080p") || tag(text, i, "1080")) {
                    result.height = 1080;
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
            'u' => { if tag(text, i, "uhd") { result.height = 2160; } },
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
                if tag(text, i, "hdr10+") || tag(text, i, "hdr10plus") {
                    result.hdr |= HDR10_PLUS;
                } else if tag(text, i, "hdr10") {
                    result.hdr |= HDR10;
                } else if tag(text, i, "hlg") {
                    result.hdr |= HLG;
                } else if tag(text, i, "hdcam") || tag(text, i, "hd cam") || tag(text, i, "hdts") {
                    result.source = CAM;
                } else if result.codec < HEVC &&
                    (tag(text, i, "hevc") || tag(text, i, "h265") || tag(text, i, "h.265")) {
                    result.codec = HEVC;
                } else if result.codec < AVC && (tag(text, i, "h264") || tag(text, i, "h.264")) {
                    result.codec = AVC;
                } else if metadata && tag(text, i, "hybrid") && !profile_group(text, i, i + 6) {
                    record_profile(result, HYBRID);
                } else if tag(text, i, "hsbs") || tag(text, i, "h sbs") ||
                    tag(text, i, "half sbs") || tag(text, i, "h ou") || tag(text, i, "half ou") ||
                    tag(text, i, "htab") || tag(text, i, "h tab") || tag(text, i, "half tab") ||
                    (video_metadata && tag(text, i, "hou")) {
                    result.flags |= STEREOSCOPIC;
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
                } else if !audio_tag(result, text, i, "flac", PCM) &&
                    (tag(text, i, "fsbs") || tag(text, i, "full sbs") ||
                        tag(text, i, "ftab") || tag(text, i, "full tab") || tag(text, i, "full ou")) {
                    result.flags |= STEREOSCOPIC;
                }
            },
            'l' => { audio_tag(result, text, i, "lpcm", PCM); },
            'm' => {
                if metadata && tag(text, i, "mel") && !profile_group(text, i, i + 3) { record_profile(result, MEL); }
                else if video_metadata && tag(text, i, "mvc") { result.flags |= STEREOSCOPIC; }
            },
            'o' => {
                if video_metadata && tag(text, i, "over under") { result.flags |= STEREOSCOPIC; }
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
                if result.source < REMUX && tag(text, i, "remux") { result.source = REMUX; }
            },
            'w' => {
                if result.source < WEBDL && (tag(text, i, "web dl") || tag(text, i, "webdl")) {
                    result.source = WEBDL;
                } else if result.source < WEBRIP && (tag(text, i, "webrip") || tag(text, i, "web rip")) {
                    result.source = WEBRIP;
                }
            },
            'b' => {
                if tag(text, i, "bluray3d") || tag(text, i, "blu ray3d") {
                    result.flags |= STEREOSCOPIC;
                    if result.source == 0 { result.source = BLURAY; }
                } else if result.source == 0 && (tag(text, i, "bluray") || tag(text, i, "blu ray")) {
                    result.source = BLURAY;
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
