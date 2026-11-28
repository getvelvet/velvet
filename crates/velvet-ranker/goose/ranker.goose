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

struct Release {
    height:   u16,
    codec:    u8,
    hdr:      u8,
    audio:    u8,
    channels: u8,
    source:   u8,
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
        match c {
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
                    !audio_tag(result, text, i, "ac3", AC3) {
                    audio_tag(result, text, i, "aac", AAC);
                }
            },
            'h' => {
                if tag(text, i, "hdr10+") {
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
                if tag(text, i, "dvdscr") {
                    result.source = CAM;
                } else if tag(text, i, "dv") || tag(text, i, "dovi") ||
                    tag(text, i, "dolby vision") || tag(text, i, "dolbyvision") {
                    result.hdr |= DV;
                } else if !audio_tag(result, text, i, "dts hd ma", DTS_HD) &&
                    !audio_tag(result, text, i, "dts hd", DTS_HD) &&
                    !audio_tag(result, text, i, "dtshdma", DTS_HD) &&
                    !audio_tag(result, text, i, "dtshd", DTS_HD) &&
                    !audio_tag(result, text, i, "dts ma", DTS_HD) &&
                    !audio_tag(result, text, i, "dts x", DTS_HD) &&
                    !audio_tag(result, text, i, "dtsx", DTS_HD) &&
                    !audio_tag(result, text, i, "dts", DTS) &&
                    !audio_tag(result, text, i, "ddp", EAC3) &&
                    !audio_tag(result, text, i, "dd+", EAC3) {
                    audio_tag(result, text, i, "dd", AC3);
                }
            },
            'e' => { audio_tag(result, text, i, "eac3", EAC3); },
            'f' => { audio_tag(result, text, i, "flac", PCM); },
            'l' => { audio_tag(result, text, i, "lpcm", PCM); },
            'p' => { audio_tag(result, text, i, "pcm", PCM); },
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
                if result.source == 0 && (tag(text, i, "bluray") || tag(text, i, "blu ray")) {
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
    // A filename may omit the HDR10 layer advertised by the scraper.
    let hdr = file.hdr | label.hdr;
    if (hdr & DV_HDR10) == DV_HDR10 { file.hdr = DV_HDR10; }
    else if (hdr & DV) != 0 { file.hdr = DV; }
    else if (hdr & HDR10_PLUS) != 0 { file.hdr = HDR10_PLUS; }
    else if (hdr & HDR10) != 0 { file.hdr = HDR10; }
    else if (hdr & HLG) != 0 { file.hdr = HLG; }
    else { file.hdr = SDR; }

    if label.source == CAM || file.source == 0 { file.source = label.source; }
    return file;
}

export fn velvet_score(
    release:     const Release&,
    size_bytes:  u64,
    seeders:     u32,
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

    if (release.hdr & DV) != 0 && (flags & HAS_DV) != 0 {
        result.score += 110;
    } else if (release.hdr & (HDR10 | HDR10_PLUS)) != 0 && (flags & HAS_HDR10) != 0 {
        result.score += 75;
    } else if (release.hdr & DV) != 0 {
        result.score -= 1800;
    } else if (release.hdr & (HDR10 | HDR10_PLUS)) != 0 {
        result.score -= 120;
    } else if release.hdr == HLG {
        result.score += 35;
    }

    result.score += match release.source {
        CAM => -2500, REMUX => 85, WEBDL => 45, WEBRIP => 45, _ => 0,
    };

    // 1 Mbps is 900 MB over two hours. Divide after subtraction so the
    // calculation can handle any u64 byte count without overflowing.
    let bytes_per_mbps: u64 = 900000000;
    let budget = bytes_per_mbps * max_bitrate;
    if max_bitrate != 0 && size_bytes > budget {
        let excess = (size_bytes - budget - 1) / bytes_per_mbps + 1;
        let penalty = (if excess > 100 { 100 } else { excess }) as i32;
        result.score -= 100 + penalty * 15;
    }

    let heavy = release.audio == TRUEHD || release.audio == DTS_HD;
    let optical_native = release.audio == AC3 || release.audio == DTS || release.audio == PCM;
    if output == OPTICAL {
        if optical_native {
            result.score += 180;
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
    return result;
}
