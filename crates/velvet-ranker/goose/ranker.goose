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
// Parser-only flag: bare SBS needs source context before it can count as 3D.
const PENDING_SBS = 4;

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
// Private to the parser bridge: Rust clears this after the dimension fallback.
const TAG_HEIGHT_HINT = 1024;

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

// Low byte: ASCII lowercase (all other bytes unchanged). High bits:
// ASCII word, release separator, digit, and bracket, respectively.
const WORD_BYTE = 0x100;
const SEPARATOR_BYTE = 0x200;
const DIGIT_BYTE = 0x400;
const BRACKET_BYTE = 0x800;
const ASCII: u16[256] = [
    0x000, 0x001, 0x002, 0x003, 0x004, 0x005, 0x006, 0x007, 0x008, 0x209, 0x00a, 0x00b, 0x00c, 0x00d, 0x00e, 0x00f,
    0x010, 0x011, 0x012, 0x013, 0x014, 0x015, 0x016, 0x017, 0x018, 0x019, 0x01a, 0x01b, 0x01c, 0x01d, 0x01e, 0x01f,
    0x220, 0x021, 0x022, 0x023, 0x024, 0x025, 0x026, 0x027, 0x828, 0x829, 0x02a, 0x02b, 0x02c, 0x22d, 0x22e, 0x02f,
    0x530, 0x531, 0x532, 0x533, 0x534, 0x535, 0x536, 0x537, 0x538, 0x539, 0x23a, 0x03b, 0x03c, 0x03d, 0x03e, 0x03f,
    0x040, 0x161, 0x162, 0x163, 0x164, 0x165, 0x166, 0x167, 0x168, 0x169, 0x16a, 0x16b, 0x16c, 0x16d, 0x16e, 0x16f,
    0x170, 0x171, 0x172, 0x173, 0x174, 0x175, 0x176, 0x177, 0x178, 0x179, 0x17a, 0x85b, 0x05c, 0x85d, 0x05e, 0x25f,
    0x060, 0x161, 0x162, 0x163, 0x164, 0x165, 0x166, 0x167, 0x168, 0x169, 0x16a, 0x16b, 0x16c, 0x16d, 0x16e, 0x16f,
    0x170, 0x171, 0x172, 0x173, 0x174, 0x175, 0x176, 0x177, 0x178, 0x179, 0x17a, 0x07b, 0x07c, 0x07d, 0x07e, 0x07f,
    0x080, 0x081, 0x082, 0x083, 0x084, 0x085, 0x086, 0x087, 0x088, 0x089, 0x08a, 0x08b, 0x08c, 0x08d, 0x08e, 0x08f,
    0x090, 0x091, 0x092, 0x093, 0x094, 0x095, 0x096, 0x097, 0x098, 0x099, 0x09a, 0x09b, 0x09c, 0x09d, 0x09e, 0x09f,
    0x0a0, 0x0a1, 0x0a2, 0x0a3, 0x0a4, 0x0a5, 0x0a6, 0x0a7, 0x0a8, 0x0a9, 0x0aa, 0x0ab, 0x0ac, 0x0ad, 0x0ae, 0x0af,
    0x0b0, 0x0b1, 0x0b2, 0x0b3, 0x0b4, 0x0b5, 0x0b6, 0x0b7, 0x0b8, 0x0b9, 0x0ba, 0x0bb, 0x0bc, 0x0bd, 0x0be, 0x0bf,
    0x0c0, 0x0c1, 0x0c2, 0x0c3, 0x0c4, 0x0c5, 0x0c6, 0x0c7, 0x0c8, 0x0c9, 0x0ca, 0x0cb, 0x0cc, 0x0cd, 0x0ce, 0x0cf,
    0x0d0, 0x0d1, 0x0d2, 0x0d3, 0x0d4, 0x0d5, 0x0d6, 0x0d7, 0x0d8, 0x0d9, 0x0da, 0x0db, 0x0dc, 0x0dd, 0x0de, 0x0df,
    0x0e0, 0x0e1, 0x0e2, 0x0e3, 0x0e4, 0x0e5, 0x0e6, 0x0e7, 0x0e8, 0x0e9, 0x0ea, 0x0eb, 0x0ec, 0x0ed, 0x0ee, 0x0ef,
    0x0f0, 0x0f1, 0x0f2, 0x0f3, 0x0f4, 0x0f5, 0x0f6, 0x0f7, 0x0f8, 0x0f9, 0x0fa, 0x0fb, 0x0fc, 0x0fd, 0x0fe, 0x0ff,
];

fn lower(c: u8) -> u8 { return ASCII[c] as u8; }
fn word_byte(c: u8) -> bool { return (ASCII[c] & WORD_BYTE) != 0; }
fn tag_separator(c: u8) -> bool { return (ASCII[c] & SEPARATOR_BYTE) != 0; }

inline fn word_key(text: const u8[:], pos: i64, first: u16, end: i64&, flags: u16&) -> u64 {
    var key = (first as u8) as u64;
    flags = first;
    var cursor = pos + 1;
    for raw in text[cursor..] {
        let byte = ASCII[raw];
        if (byte & WORD_BYTE) == 0 {
            flags |= byte & BRACKET_BYTE;
            break;
        }
        key = (key << 8) | (byte as u8);
        flags |= byte;
        cursor++;
    }
    end = cursor;
    return if cursor - pos <= 8 { key } else { 0 };
}

fn boundary(text: const u8[:], pos: i64) -> bool {
    return pos == text.len || !word_byte(text[pos]);
}

// Short literals as (ASCII case-fold mask, lowercase bytes), packed in
// little-endian order. Only letter positions get the case bit: digits and
// arbitrary input punctuation must still compare exactly.
const W_1 = 0x0000000000000031;
const W_10 = 0x0000000000003031;
const W_1080 = 0x0000000030383031;
const W_2160 = 0x0000000030363132;
const W_3D = 0x0000200000006433;
const W_480 = 0x0000000000303834;
const W_4K = 0x0000200000006b34;
const W_720 = 0x0000000000303237;
const W_8BIT = 0x2020200074696238;
const W_AM = 0x0000202000006d61;
const W_BIT = 0x0020202000746962;
const W_C = 0x0000002000000063;
const W_C1 = 0x0000002000003163;
const W_CH = 0x0000202000006863;
const W_DL = 0x0000202000006c64;
const W_DOVI = 0x2020202069766f64;
const W_DTS = 0x0020202000737464;
const W_DUAL = 0x202020206c617564;
const W_DUB = 0x0020202000627564;
const W_DUBS = 0x2020202073627564;
const W_DV = 0x0000202000007664;
const W_FEL = 0x00202020006c6566;
const W_FSBS = 0x2020202073627366;
const W_FTAB = 0x2020202062617466;
const W_H264 = 0x0000002034363268;
const W_H265 = 0x0000002035363268;
const W_HC = 0x0000202000006368;
const W_HD = 0x0000202000006468;
const W_HEVC = 0x2020202063766568;
const W_HLG = 0x0020202000676c68;
const W_HOU = 0x0020202000756f68;
const W_HSBS = 0x2020202073627368;
const W_HTAB = 0x2020202062617468;
const W_MEL = 0x00202020006c656d;
const W_MINI = 0x20202020696e696d;
const W_MVC = 0x002020200063766d;
const W_OPUS = 0x202020207375706f;
const W_P = 0x0000002000000070;
const W_PLUS = 0x2020202073756c70;
const W_R = 0x0000002000000072;
const W_RAW = 0x0020202000776172;
const W_RAWS = 0x2020202073776172;
const W_RAY = 0x0020202000796172;
const W_RIP = 0x0020202000706972;
const W_S = 0x0000002000000073;
const W_UHD = 0x0020202000646875;
const W_V = 0x0000002000000076;
const W_VRIP = 0x2020202070697276;
const W_WEB = 0x0020202000626577;
const W_X264 = 0x0000002034363278;
const W_X265 = 0x0000002035363278;

const W_0 = 0x0000000000000030;
const W_10BI = 0x2020000069623031;
const W_264 = 0x0000000000343632;
const W_265 = 0x0000000000353632;
const W_3 = 0x0000000000000033;
const W_5 = 0x0000000000000035;
const W_7 = 0x0000000000000037;
const W_8 = 0x0000000000000038;
const W_AC = 0x0000202000006361;
const W_ALE = 0x0020202000656c61;
const W_ALED = 0x2020202064656c61;
const W_ALIN = 0x202020206e696c61;
const W_ATMO = 0x202020206f6d7461;
const W_AUDI = 0x2020202069647561;
const W_BD = 0x0000202000006462;
const W_C3 = 0x0000002000003363;
const W_CAM = 0x00202020006d6163;
const W_CAMR = 0x20202020726d6163;
const W_CINE = 0x20202020656e6963;
const W_CK = 0x0000202000006b63;
const W_CR = 0x0000202000007263;
const W_D = 0x0000002000000064;
const W_DERE = 0x2020202065726564;
const W_DIGI = 0x2020202069676964;
const W_DOLB = 0x20202020626c6f64;
const W_DOT_M2T = 0x2000200074326d2e;
const W_DOT_MKV = 0x20202000766b6d2e;
const W_DOT_MP4 = 0x0020200034706d2e;
const W_DOT_TS = 0x002020000073742e;
const W_DUBB = 0x2020202062627564;
const W_DV5 = 0x0000202000357664;
const W_DV7 = 0x0000202000377664;
const W_DV8 = 0x0000202000387664;
const W_DVDS = 0x2020202073647664;
const W_E = 0x0000002000000065;
const W_ED = 0x0000202000006465;
const W_ENER = 0x2020202072656e65;
const W_ER = 0x0000202000007265;
const W_ERAI = 0x2020202069617265;
const W_FLAC = 0x2020202063616c66;
const W_FULL = 0x202020206c6c7566;
const W_G = 0x0000002000000067;
const W_H = 0x0000002000000068;
const W_HALF = 0x20202020666c6168;
const W_HARD = 0x2020202064726168;
const W_HI10 = 0x0000202030316968;
const W_HQ = 0x0000202000007168;
const W_HQCA = 0x2020202061637168;
const W_HRA = 0x0020202000617268;
const W_HYBR = 0x2020202072627968;
const W_I = 0x0000002000000069;
const W_ID = 0x0000202000006469;
const W_ILE = 0x0020202000656c69;
const W_ION = 0x00202020006e6f69;
const W_IP = 0x0000202000007069;
const W_IPLE = 0x20202020656c7069;
const W_ISUB = 0x2020202062757369;
const W_ITLE = 0x20202020656c7469;
const W_LPCM = 0x202020206d63706c;
const W_M = 0x000000200000006d;
const W_MA = 0x000020200000616d;
const W_MOS = 0x0020202000736f6d;
const W_MULT = 0x20202020746c756d;
const W_O = 0x000000200000006f;
const W_ON = 0x0000202000006e6f;
const W_OU = 0x000020200000756f;
const W_OVER = 0x202020207265766f;
const W_P5 = 0x0000002000003570;
const W_P7 = 0x0000002000003770;
const W_P8 = 0x0000002000003870;
const W_PA = 0x0000202000006170;
const W_PCM = 0x00202020006d6370;
const W_PLUS_SIGN = 0x000000000000002b;
const W_PROF = 0x20202020666f7270;
const W_PROP = 0x20202020706f7270;
const W_R5 = 0x0000002000003572;
const W_RAY3 = 0x0020202033796172;
const W_REMU = 0x20202020756d6572;
const W_REPA = 0x2020202061706572;
const W_SBS = 0x0020202000736273;
const W_SCR = 0x0020202000726373;
const W_SCRE = 0x2020202065726373;
const W_SUB = 0x0020202000627573;
const W_SUBB = 0x2020202062627573;
const W_SUBS = 0x2020202073627573;
const W_SUBT = 0x2020202074627573;
const W_SYNC = 0x20202020636e7973;
const W_T = 0x0000002000000074;
const W_TAB = 0x0020202000626174;
const W_TAL = 0x00202020006c6174;
const W_TALPLUS_SIGN = 0x002020202b6c6174;
const W_TC = 0x0000202000006374;
const W_TELE = 0x20202020656c6574;
const W_TRUE = 0x2020202065757274;
const W_TS = 0x0000202000007374;
const W_TSUN = 0x202020206e757374;
const W_UNDE = 0x2020202065646e75;
const W_AIUP = 0x2020202070756961;
const W_ENHA = 0x2020202061686e65;
const W_NCE = 0x002020200065636e;
const W_SCAL = 0x202020206c616373;
const W_UPSC = 0x2020202063737075;
const W_VISI = 0x2020202069736976;
const W_X = 0x0000002000000078;
const W_Y = 0x0000002000000079;
const W_YVIS = 0x2020202073697679;

inline fn packed_end(text: const u8[:], pos: i64, width: i64, key: u64) -> i64 {
    if pos < 0 || pos > text.len - width { return -1; }
    let bytes = text[pos..pos + width];
    var word = bytes[0] as u32;
    if width >= 2 { word |= (bytes[1] as u32) << 8; }
    if width >= 3 { word |= (bytes[2] as u32) << 16; }
    if width == 4 { word |= (bytes[3] as u32) << 24; }
    return if (word | ((key >> 32) as u32)) == (key as u32) { pos + width } else { -1 };
}

// Continue a literal after a checked chunk. In patterns a space means a
// nonempty run of release separators; punctuation uses exact byte matches.
fn packed_next(text: const u8[:], pos: i64, separated: bool, width: i64, key: u64) -> i64 {
    if pos < 0 { return -1; }
    var next = pos;
    if separated {
        for raw in text[pos..] {
            if !tag_separator(raw) { break; }
            next++;
        }
        if next == pos { return -1; }
    }
    return packed_end(text, next, width, key);
}

inline fn tag_end(text: const u8[:], end: i64) -> bool {
    return end >= 0 && boundary(text, end);
}

inline fn packed_tag(text: const u8[:], pos: i64, width: i64, key: u64) -> bool {
    let end = packed_end(text, pos, width, key);
    return end >= 0 && boundary(text, end);
}

// Match the end of a preceding literal (exactly one delimiter apart).
inline fn follows_tag(text: const u8[:], end: i64, start: i64) -> bool {
    return end >= 0 && (start == 0 || boundary(text, start - 1)) && boundary(text, end);
}

fn profile_group(text: const u8[:], pos: i64, end: i64) -> bool {
    if pos == 0 || text[pos - 1] != '-' { return false; }
    // Preserve paired tags such as DV-P7 and P7-FEL. Otherwise a trailing
    // hyphen suffix is generally a release group (for example -HYBRID).
    if follows_tag(text, packed_end(text, pos - 3, 2, W_DV), pos - 3) || follows_tag(text, packed_end(text, pos - 5, 4, W_DOVI), pos - 5) ||
        follows_tag(text, packed_end(text, pos - 3, 2, W_P7), pos - 3) || follows_tag(text, packed_end(text, pos - 4, 3, W_DV7), pos - 4) {
        return false;
    }
    if tag_end(text, packed_end(text, end, 4, W_DOT_MKV)) || tag_end(text, packed_end(text, end, 4, W_DOT_MP4)) || tag_end(text, packed_next(text, packed_end(text, end, 4, W_DOT_M2T), false, 1, W_S)) ||
        tag_end(text, packed_end(text, end, 3, W_DOT_TS)) { return true; }
    var tail = end;
    while tail < text.len && (text[tail] == ' ' || text[tail] == '\t') { tail++; }
    return tail == text.len || text[tail] == '\n' || text[tail] == '\r' ||
        (tail > end && (text[tail] >= 128 || text[tail] == '|' || text[tail] == '['));
}

fn raster_height(text: const u8[:], pos: i64) -> u16 {
    let remaining = text.len - pos;
    if remaining < 4 { return 0; }
    let first = text[pos];
    let second = text[pos + 1];
    let third = text[pos + 2];
    let fourth = text[pos + 3];
    if first == '1' || first == '2' {
        if remaining < 5 || fourth != '0' { return 0; }
        let mode = lower(text[pos + 4]);
        if first == '2' && second == '1' && third == '6' && mode == 'p' && boundary(text, pos + 5) {
            return 2160;
        }
        if first == '1' && second == '0' && third == '8' && (mode == 'p' || mode == 'i') &&
            boundary(text, pos + 5) { return 1080; }
        if first == '1' && second == '4' && third == '4' && mode == 'p' &&
            boundary(text, pos + 5) { return 1440; }
        return 0;
    }
    let mode = lower(fourth);
    if mode != 'p' && mode != 'i' { return 0; }
    if !boundary(text, pos + 4) { return 0; }
    if first == '7' && second == '2' && third == '0' && mode == 'p' { return 720; }
    if first == '5' && second == '7' && third == '6' { return 576; }
    if first == '4' && second == '8' && third == '0' { return 480; }
    return 0;
}

fn word_raster(key: u64) -> u16 {
    return match key {
        K_2160P => 2160, K_1440P => 1440, K_1080P => 1080, K_1080I => 1080,
        K_720P => 720, K_576P => 576, K_576I => 576, K_480P => 480, K_480I => 480,
        _ => 0,
    };
}

fn resolution_tag(text: const u8[:], pos: i64) -> bool {
    return raster_height(text, pos) != 0 || packed_tag(text, pos, 2, W_4K);
}

fn profile_tag(text: const u8[:], start: i64, prefix: i64, profile8: bool) -> bool {
    var end = prefix;
    if end < 0 || !boundary(text, end) { return false; }
    if profile8 && end + 1 < text.len && text[end] == '.' &&
        (text[end + 1] == '1' || text[end + 1] == '4') && boundary(text, end + 2) {
        end += 2;
    }
    // Don't mistake P8.10 or DV7.1 for a supported alias. A resolution or
    // bit-depth tag starting with a digit is separate release metadata.
    if end + 1 < text.len && text[end] == '.' && text[end + 1] >= '0' && text[end + 1] <= '9' {
        return resolution_tag(text, end + 1) || tag_end(text, packed_next(text, packed_end(text, end + 1, 4, W_10BI), false, 1, W_T)) || packed_tag(text, end + 1, 4, W_8BIT);
    }
    return !profile_group(text, start, end);
}

fn numbered_profile(text: const u8[:], pos: i64) -> u8 {
    if profile_tag(text, pos, packed_end(text, pos, 2, W_P7), false) || profile_tag(text, pos, packed_next(text, packed_next(text, packed_end(text, pos, 4, W_PROF), false, 3, W_ILE), true, 1, W_7), false) { return PROFILE_7; }
    if profile_tag(text, pos, packed_end(text, pos, 2, W_P8), true) || profile_tag(text, pos, packed_next(text, packed_next(text, packed_end(text, pos, 4, W_PROF), false, 3, W_ILE), true, 1, W_8), true) { return PROFILE_8; }
    if profile_tag(text, pos, packed_end(text, pos, 2, W_P5), false) || profile_tag(text, pos, packed_next(text, packed_next(text, packed_end(text, pos, 4, W_PROF), false, 3, W_ILE), true, 1, W_5), false) { return PROFILE_5; }
    return 0;
}

fn dv_numbered_profile(text: const u8[:], pos: i64) -> u8 {
    if profile_tag(text, pos, packed_end(text, pos, 3, W_DV7), false) { return PROFILE_7; }
    if profile_tag(text, pos, packed_end(text, pos, 3, W_DV8), true) { return PROFILE_8; }
    if profile_tag(text, pos, packed_end(text, pos, 3, W_DV5), false) { return PROFILE_5; }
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
    if text.len - pos < 3 { return 0; }
    let count = text[pos..pos + 3];
    let first = count[0];
    let second = count[1];
    let third = count[2];
    if second == '.' {
        let channels: u8 = match first {
            '2' => if third == '0' { STEREO } else { 0 },
            '5' => if third == '1' { SURROUND_51 } else { 0 },
            '7' => if third == '1' { SURROUND_71 } else { 0 },
            _ => 0,
        };
        if channels != 0 && (boundary(text, pos + 3) || packed_tag(text, pos + 3, 2, W_CH)) {
            return channels;
        }
    } else if (second | 32) == 'c' && (third | 32) == 'h' && boundary(text, pos + 3) {
        return match first { '2' => STEREO, '6' => SURROUND_51, '8' => SURROUND_71, _ => 0 };
    }
    return 0;
}

fn after_audio_separators(text: const u8[:], pos: i64) -> i64 {
    var next = pos;
    for raw in text[pos..] {
        if !tag_separator(raw) { break; }
        next++;
    }
    return next;
}

// Audio tags commonly run straight into the channels, e.g. DDP5.1.
fn record_audio(result: Release&, text: const u8[:], end: i64, audio: u8, optical: bool, bound_channels: i64&) -> bool {
    if end < 0 { return false; }
    var channels: u8 = 0;
    if end < text.len && word_byte(text[end]) {
        // Only a word byte can begin an attached channel count. At an
        // ordinary delimiter, start directly with the separated count.
        channels = channel_at(text, end);
        if channels == 0 { return false; }
    } else if end < text.len {
        var next = after_audio_separators(text, end);
        // Atmos can sit between a Dolby codec and its channels. Bind the
        // count to that codec before considering standalone counts.
        if next < text.len && (text[next] | 32) == 'a' && (audio == TRUEHD || audio == EAC3) {
            let atmos_end = packed_next(text, packed_end(text, next, 4, W_ATMO), false, 1, W_S);
            if atmos_end >= 0 {
                channels = channel_at(text, atmos_end);
                if channels == 0 && boundary(text, atmos_end) {
                    next = after_audio_separators(text, atmos_end);
                }
            }
        }
        if channels == 0 { channels = channel_at(text, next); }
        if channels == 0 && next > end && next < text.len {
            // Some scrapers normalize punctuation to spaces in the title.
            channels = match text[next] {
                '7' => if tag_end(text, packed_next(text, next + 1, true, 1, W_1)) { SURROUND_71 } else { 0 },
                '5' => if tag_end(text, packed_next(text, next + 1, true, 1, W_1)) { SURROUND_51 } else { 0 },
                '2' => if tag_end(text, packed_next(text, next + 1, true, 1, W_0)) { STEREO } else { 0 },
                _ => 0,
            };
        }
        if channels != 0 && next + 1 > bound_channels { bound_channels = next + 1; }
    }
    if audio > result.audio {
        result.audio = audio;
        result.channels = channels;
    } else if audio == result.audio && channels > result.channels {
        result.channels = channels;
    }
    if (optical && (audio != PCM || channels <= STEREO)) || (audio == AC3 && channels != 0) {
        result.flags |= OPTICAL_COMPAT;
    }
    return true;
}

fn record_dts(result: Release&, text: const u8[:], end: i64, bound_channels: i64&) {
    if end < 0 { return; }
    var hd = packed_end(text, end, 2, W_HD);
    if hd < 0 { hd = packed_next(text, end, true, 2, W_HD); }
    // Consume a DTS-HD profile before reading its channel count, rather
    // than letting another track's standalone count fill it in later.
    if hd >= 0 && (record_audio(result, text, packed_next(text, hd, true, 2, W_MA), DTS_HD, false, bound_channels) ||
        record_audio(result, text, packed_end(text, hd, 2, W_MA), DTS_HD, false, bound_channels) ||
        record_audio(result, text, packed_next(text, hd, true, 3, W_HRA), DTS_HD, false, bound_channels) ||
        record_audio(result, text, packed_end(text, hd, 3, W_HRA), DTS_HD, false, bound_channels) ||
        record_audio(result, text, hd, DTS_HD, false, bound_channels)) { return; }
    if !record_audio(result, text, packed_next(text, end, true, 2, W_MA), DTS_HD, false, bound_channels) &&
        !record_audio(result, text, packed_next(text, end, true, 1, W_X), DTS_HD, false, bound_channels) &&
        !record_audio(result, text, packed_end(text, end, 1, W_X), DTS_HD, false, bound_channels) {
        record_audio(result, text, end, DTS, true, bound_channels);
    }
}

// The lowercase byte after `pos`, or 0 at the end: arms dispatch on it so a
// word only tries the aliases that can match it.
fn next_byte(text: const u8[:], pos: i64) -> u8 {
    return if pos + 1 < text.len { lower(text[pos + 1]) } else { 0 };
}

fn revision_digit(digit: u8) -> u8 {
    return if digit >= '2' && digit <= '9' { digit - '0' } else { 0 };
}

fn revision_at(text: const u8[:], pos: i64) -> u8 {
    if pos + 1 >= text.len || lower(text[pos]) != 'v' || !boundary(text, pos + 2) { return 0; }
    return revision_digit(text[pos + 1]);
}

fn digit_end(text: const u8[:], start: i64) -> i64 {
    var end = start;
    for raw in text[start..] {
        if (ASCII[raw] & DIGIT_BYTE) == 0 { break; }
        end++;
    }
    return end;
}

// Some yearless release suffixes begin with a source or correction marker
// immediately followed by a technical marker. Do not apply this across a year.
fn suffix_marker_end(text: const u8[:], pos: i64, suffix: i64, cam_floor: i64, end: i64) -> bool {
    if end < 0 || !boundary(text, end) { return false; }
    return suffix_word_end(text, pos, suffix, cam_floor, end);
}

// The caller has already matched the numeric depth. Accept both attached
// and separated BIT, using the same context as other ambiguous tags.
fn bit_depth_tag(text: const u8[:], pos: i64, suffix: i64, cam_floor: i64) -> bool {
    let start = pos + 2;
    return suffix_marker_end(text, pos, suffix, cam_floor, packed_end(text, start, 3, W_BIT)) ||
        suffix_marker_end(text, pos, suffix, cam_floor, packed_next(text, start, true, 3, W_BIT));
}

// Return 0 for a non-episode, 1 for a bare SxxExx, or its revision (2..9).
fn episode_revision(text: const u8[:], pos: i64) -> u8 {
    let season_end = digit_end(text, pos + 1);
    if season_end == pos + 1 || season_end == text.len || lower(text[season_end]) != 'e' { return 0; }
    let start = season_end + 1;
    let end = digit_end(text, start);
    if end == start { return 0; }
    return if boundary(text, end) { 1 } else { revision_at(text, end) };
}

// The compound source aliases can start a technical suffix on their own.
// Bare WEB and BD are resolved by the caller once context is known.
fn web_source(text: const u8[:], key: u64, end: i64) -> u8 {
    if key == K_WEBRIP { return WEBRIP; }
    if key == K_WEBDL { return WEBDL; }
    if key != K_WEB { return 0; }
    if tag_end(text, packed_next(text, end, true, 3, W_RIP)) { return WEBRIP; }
    if tag_end(text, packed_next(text, end, true, 2, W_DL)) { return WEBDL; }
    return 0;
}

struct DiscSource {
    source: u8,
    raster: u16,
    stereo: bool,
}

fn is_web_source(source: u8) -> bool {
    return source == WEBDL || source == WEBRIP;
}

const K_BLURAY = 0x626c75726179;
const K_BLURAY3D = 0x626c757261793364;
const K_BLU = 0x626c75;
const K_BR = 0x6272;
const K_BRRIP = 0x6272726970;
const K_BDRIP = 0x6264726970;
const K_BDREMUX = 0x626472656d7578;

fn bluray_source(text: const u8[:], key: u64, end: i64) -> DiscSource {
    var disc = default<DiscSource>();
    if key == K_BLURAY || key == K_BRRIP || key == K_BDRIP || key == K_BLURAY3D {
        disc.source = BLURAY;
        disc.stereo = key == K_BLURAY3D;
    } else if key == K_BDREMUX {
        disc.source = REMUX;
    } else if key == K_BLU {
        let ray = packed_next(text, end, true, 3, W_RAY);
        if ray >= 0 {
            disc.stereo = packed_tag(text, ray, 2, W_3D);
            if disc.stereo || boundary(text, ray) { disc.source = BLURAY; }
        }
    } else if key == K_BR || key == K_BD {
        if tag_end(text, packed_next(text, end, true, 3, W_RIP)) { disc.source = BLURAY; }
    } else {
        // The disc prefix can be fused to an explicit raster (BD1080p).
        let raster = if key >> 40 == K_BD { word_raster(key & 0xffffffffff) }
            else if key >> 32 == K_BD { word_raster(key & 0xffffffff) } else { 0 };
        if raster != 0 { disc.source = BLURAY; disc.raster = raster; }
    }
    return disc;
}

// Each of the two replay slots has a byte start/end and a digit flag, plus
// a scalar key. On overflow the ordinary walker restarts from byte zero.
struct MetadataStart {
    suffix: i64,
    cam_floor: i64,
    positions: u64,
    key0: u64,
    key1: u64,
    resume: i64,
    attached_revision: u8,
}

fn probe_prefix(text: const u8[:]) -> MetadataStart {
    var result = default<MetadataStart>();
    var seen_word = false;
    var first_codec = -1;
    var group_start = -1;
    var close: u8 = 0;
    var cursor = 0;
    while cursor < text.len {
        var i = cursor;
        var info = ASCII[text[i]];
        if (info & WORD_BYTE) == 0 {
            for raw in text[i..] {
                info = ASCII[raw];
                if (info & WORD_BYTE) != 0 { break; }
                i++;
                if (info & BRACKET_BYTE) != 0 {
                    if raw == '[' || raw == '(' {
                        group_start = i;
                        close = if raw == '[' { ']' } else { ')' };
                    } else { group_start = -1; }
                }
            }
        }
        if i == text.len { break; }
        let c = info as u8;
        var flags: u16 = 0;
        let key = word_key(text, i, info, cursor, flags);
        var identity = false;
        if (c == '1' || c == '2') && seen_word && cursor == i + 4 {
            let prefix = (key >> 16) as u16;
            let year_prefix = prefix == 0x3138 || prefix == 0x3139 || prefix == 0x3230;
            identity = year_prefix && (ASCII[(key >> 8) as u8] & ASCII[key as u8] & DIGIT_BYTE) != 0;
        }
        let episode = if c == 's' && (flags & DIGIT_BYTE) != 0 && cursor >= i + 4 { episode_revision(text, i) } else { 0 };
        if identity || episode != 0 {
            result.suffix = i;
            result.cam_floor = i;
            // An identity word has no other scan effects: a year cannot
            // match a raster/channel/revision, and an episode only supplies
            // a possible attached revision. Don't lex it again.
            if result.resume >= 0 {
                result.resume = cursor + 1;
                if episode > 1 { result.attached_revision = episode; }
            }
            return result;
        }
        // A digit-free short hash miss can't affect either the suffix
        // boundary or replay. Long words can have a handful of aliases.
        let slot = (key * TAG_HASH) >> 55;
        let tag_hit = key != 0 && key == TAG_KEYS[slot];
        if (flags & DIGIT_BYTE) == 0 && (if key != 0 { !tag_hit }
            else { c != 'd' && c != 'h' && c != 'm' && c != 'u' }) {
            if result.resume >= 0 { result.resume = cursor + 1; }
        } else {
            if result.resume >= 0 {
                if result.positions >> 32 == 0 && cursor <= 255 {
                    let pos = (i as u64) | ((cursor as u64) << 8) | (((flags & DIGIT_BYTE) as u64) << 6);
                    if result.positions == 0 {
                        result.positions = pos;
                        result.key0 = key;
                    } else {
                        result.positions |= pos << 32;
                        result.key1 = key;
                    }
                    result.resume = cursor + 1;
                } else {
                    result.resume = -1;
                    result.positions = 0;
                }
            }
            // Remember the first video codec in case the release has no year/episode
            // and lists its codec before the raster or source (e.g. Feature.AV1.1080p).
            if first_codec < 0 && ((tag_hit && (TAG_ACTIONS[slot] >> 12) == 2) ||
                ((key == K_H || key == K_X) && separated_h26x(text, cursor) != 0)) {
                first_codec = i;
            }
            if ((info & DIGIT_BYTE) != 0 && word_raster(key) != 0) ||
                (c == 'b' && bluray_source(text, key, cursor).source != 0) ||
                (c == 'w' && web_source(text, key, cursor) != 0) {
                result.suffix = if first_codec >= 0 { first_codec } else { i };
                // A delimited technical block can put codec or HDR before its
                // first source/raster marker, e.g. [HEVC 1080p].
                if group_start >= 0 && group_start < result.suffix {
                    for raw in text[cursor..] {
                        if (ASCII[raw] & BRACKET_BYTE) != 0 {
                            if raw == close { result.suffix = group_start; }
                            break;
                        }
                    }
                }
                return result;
            }
        }
        // word_key already classified the first delimiter. Only brackets
        // need bookkeeping before restarting after it.
        if (flags & BRACKET_BYTE) != 0 {
            let raw = text[cursor];
            if raw == '[' || raw == '(' {
                group_start = cursor + 1;
                close = if raw == '[' { ']' } else { ')' };
            } else { group_start = -1; }
        }
        cursor++;
        seen_word = true;
    }
    return result;
}

fn raws_group(text: const u8[:], pos: i64) -> bool {
    if pos < 2 || text[pos - 1] != '-' || !word_byte(text[pos - 2]) || !packed_tag(text, pos, 4, W_RAWS) {
        return false;
    }
    // These groups distribute subtitled releases despite their suffix.
    if follows_tag(text, packed_end(text, pos - 5, 4, W_ERAI), pos - 5) || follows_tag(text, packed_next(text, packed_end(text, pos - 9, 4, W_TSUN), false, 4, W_DERE), pos - 9) { return false; }
    let end = pos + 4;
    return profile_group(text, pos, end) || (end < text.len && (text[end] == ']' || text[end] == ')'));
}

// Big-endian ASCII keys need one fixed shift per word byte. Words over
// eight bytes use the reserved zero key and remain eligible for long aliases.
const K_1080 = 0x31303830;
const K_1080I = 0x3130383069;
const K_1080P = 0x3130383070;
const K_1440P = 0x3134343070;
const K_2160 = 0x32313630;
const K_2160P = 0x3231363070;
const K_2CH = 0x326368;
const K_3D = 0x3364;
const K_480 = 0x343830;
const K_480I = 0x34383069;
const K_480P = 0x34383070;
const K_4K = 0x346b;
const K_576I = 0x35373669;
const K_576P = 0x35373670;
const K_6CH = 0x366368;
const K_720 = 0x373230;
const K_720P = 0x37323070;
const K_8CH = 0x386368;
const K_AV1 = 0x617631;
const K_AVC = 0x617663;
const K_AVC1 = 0x61766331;
const K_BD = 0x6264;
const K_CAM = 0x63616d;
const K_CAMRIP = 0x63616d726970;
const K_DOVI = 0x646f7669;
const K_DUAL = 0x6475616c;
const K_DUB = 0x647562;
const K_DUBBED = 0x647562626564;
const K_DUBS = 0x64756273;
const K_DV = 0x6476;
const K_DVDSCR = 0x647664736372;
const K_FEL = 0x66656c;
const K_FSBS = 0x66736273;
const K_FTAB = 0x66746162;
const K_FULL = 0x66756c6c;
const K_H = 0x68;
const K_H264 = 0x68323634;
const K_H265 = 0x68323635;
const K_HALF = 0x68616c66;
const K_HARDSUB = 0x68617264737562;
const K_HARDSUBS = 0x6861726473756273;
const K_HC = 0x6863;
const K_HDCAM = 0x686463616d;
const K_HDR = 0x686472;
const K_HDR10 = 0x6864723130;
const K_HDR10P = 0x686472313070;
const K_HDTC = 0x68647463;
const K_HDTS = 0x68647473;
const K_HDTV = 0x68647476;
const K_HDTVRIP = 0x68647476726970;
const K_HEVC = 0x68657663;
const K_HI10 = 0x68693130;
const K_HI10P = 0x6869313070;
const K_HLG = 0x686c67;
const K_HOU = 0x686f75;
const K_HQ = 0x6871;
const K_HQCAM = 0x687163616d;
const K_HSBS = 0x68736273;
const K_HTAB = 0x68746162;
const K_HYBRID = 0x687962726964;
const K_MEL = 0x6d656c;
const K_MINI = 0x6d696e69;
const K_MINIHD = 0x6d696e696864;
const K_MULTI = 0x6d756c7469;
const K_MULTIPLE = 0x6d756c7469706c65;
const K_MULTISUB = 0x6d756c7469737562;
const K_MVC = 0x6d7663;
const K_OPUS = 0x6f707573;
const K_OVER = 0x6f766572;
const K_PROPER = 0x70726f706572;
const K_R5 = 0x7235;
const K_RAW = 0x726177;
const K_REMUX = 0x72656d7578;
const K_REPACK = 0x72657061636b;
const K_SBS = 0x736273;
const K_SCR = 0x736372;
const K_SCREENER = 0x73637265656e6572;
const K_SDR = 0x736472;
const K_TC = 0x7463;
const K_TELECINE = 0x74656c6563696e65;
const K_TELESYNC = 0x74656c6573796e63;
const K_TS = 0x7473;
const K_UHD = 0x756864;
const K_AI = 0x6169;
const K_UPSCALE = 0x75707363616c65;
const K_UPSCALED = 0x75707363616c6564;
const K_WEB = 0x776562;
const K_WEBDL = 0x776562646c;
const K_WEBRIP = 0x776562726970;
const K_X = 0x78;
const K_X264 = 0x78323634;
const K_X265 = 0x78323635;

fn suffix_word_end(text: const u8[:], pos: i64, suffix: i64, cam_floor: i64, end: i64) -> bool {
    if pos >= suffix { return true; }
    if cam_floor != 0 || pos == 0 { return false; }
    var next = end;
    for raw in text[next..suffix] {
        if !tag_separator(raw) { break; }
        next++;
    }
    return next == suffix;
}

fn stereo_suffix(text: const u8[:], end: i64, explicit_3d: bool) -> bool {
    return tag_end(text, packed_next(text, end, true, 3, W_SBS)) ||
        tag_end(text, packed_next(text, end, true, 2, W_OU)) ||
        tag_end(text, packed_next(text, end, true, 3, W_TAB)) ||
        (explicit_3d && (tag_end(text, packed_next(text, end, true, 3, W_HOU)) ||
            tag_end(text, packed_next(text, end, true, 3, W_MVC)) ||
            tag_end(text, packed_next(text, packed_next(text, packed_next(text, end, true, 4, W_OVER), true, 4, W_UNDE), false, 1, W_R))));
}

const K_HD = 0x6864;
const K_DOLBY = 0x646f6c6279;

fn separated_h26x(text: const u8[:], end: i64) -> u8 {
    if tag_end(text, packed_next(text, end, true, 3, W_265)) { return HEVC; }
    if tag_end(text, packed_next(text, end, true, 3, W_264)) { return AVC; }
    return 0;
}

fn record_hi10(result: Release&) {
    if result.bit_depth < 10 { result.bit_depth = 10; }
    if result.codec == 0 { result.codec = AVC; }
}

fn hd_cam_suffix(text: const u8[:], end: i64) -> bool {
    return tag_end(text, packed_next(text, end, true, 3, W_CAM)) ||
        tag_end(text, packed_next(text, end, true, 2, W_TS)) ||
        tag_end(text, packed_next(text, end, true, 2, W_TC));
}

fn long_hdr(text: const u8[:], i: i64) -> bool {
    return packed_end(text, i, 3, W_HDR) >= 0 && packed_end(text, i + 3, 2, W_10) >= 0 && packed_tag(text, i + 5, 4, W_PLUS);
}

fn long_hardsub(text: const u8[:], i: i64) -> bool {
    return tag_end(text, packed_next(text, packed_next(text, packed_end(text, i, 4, W_HARD), false, 4, W_SUBB), false, 2, W_ED));
}

fn subtitles_suffix(text: const u8[:], end: i64, multi: bool) -> bool {
    let sub = packed_next(text, end, true, 3, W_SUB);
    if sub < 0 { return false; }
    if multi && (boundary(text, sub) || packed_tag(text, sub, 1, W_S)) { return true; }
    let title = packed_next(text, packed_end(text, sub, 1, W_T), false, 4, W_ITLE);
    return title >= 0 && ((!multi && boundary(text, title)) || packed_tag(text, title, 1, W_S));
}

fn record_dolby(result: Release&, text: const u8[:], pos: i64, whole_word: bool, bound_channels: i64&) {
    let dolby = if whole_word { pos + 5 } else { packed_next(text, packed_end(text, pos, 4, W_DOLB), false, 1, W_Y) };
    if dolby < 0 { return; }
    let vision = packed_next(text, dolby, whole_word, 4, W_VISI);
    if tag_end(text, packed_next(text, vision, false, 2, W_ON)) {
        result.hdr |= DV;
        return;
    }
    if !whole_word { return; }
    let digital = packed_next(text, packed_next(text, dolby, true, 4, W_DIGI), false, 3, W_TAL);
    if digital < 0 { return; }
    if !record_audio(result, text, packed_next(text, digital, true, 4, W_PLUS), EAC3, false, bound_channels) &&
        !record_audio(result, text, packed_end(text, digital, 1, W_PLUS_SIGN), EAC3, false, bound_channels) &&
        !record_audio(result, text, packed_next(text, digital, true, 1, W_PLUS_SIGN), EAC3, false, bound_channels) {
        record_audio(result, text, digital, AC3, true, bound_channels);
    }
}

const W_HDR = 0x0020202000726468;

// Every short word that can affect the reducer has a unique slot. Class 9
// carries a contextual family; the others encode direct state updates.
// A full-key comparison is required: unrelated words can hash to any slot.
const K_10 = 0x3130;
const K_12 = 0x3132;
const K_10BIT = 0x3130626974;
const K_12BIT = 0x3132626974;
const K_AC = 0x6163;
const K_AC3 = 0x616333;
const K_AAC = 0x616163;
const K_ATMOS = 0x61746d6f73;
const K_DV5 = 0x647635;
const K_DV7 = 0x647637;
const K_DV8 = 0x647638;
const K_DTS = 0x647473;
const K_DTSHD = 0x6474736864;
const K_DTSHDMA = 0x64747368646d61;
const K_DTSHDHRA = 0x6474736864687261;
const K_DTSMA = 0x6474736d61;
const K_DTSX = 0x64747378;
const K_DD = 0x6464;
const K_DDP = 0x646470;
const K_DDPA = 0x64647061;
const K_E = 0x65;
const K_EAC3 = 0x65616333;
const K_FLAC = 0x666c6163;
const K_LPCM = 0x6c70636d;
const K_PCM = 0x70636d;
const K_P5 = 0x7035;
const K_P7 = 0x7037;
const K_P8 = 0x7038;
const K_PROFILE = 0x70726f66696c65;
const K_TRUEHD = 0x747275656864;
const K_RAWS = 0x72617773;
const K_V2 = 0x7632;
const K_V3 = 0x7633;
const K_V4 = 0x7634;
const K_V5 = 0x7635;
const K_V6 = 0x7636;
const K_V7 = 0x7637;
const K_V8 = 0x7638;
const K_V9 = 0x7639;
const K_DDP7 = 0x64647037;
const K_AAC2 = 0x61616332;
const K_DD7 = 0x646437;
const TAG_HASH: u64 = 3533171134120093425;
const TAG_KEYS: u64[512] = [
    K_HARDSUBS, 0, 0, 0, 0, 0, 0, 0,
    0, K_HDR, 0, 0, 0, K_DTSMA, 0, K_BR,
    0, K_HQ, 0, K_1080I, 0, K_DUBBED, 0, K_HDR10P,
    0, 0, 0, 0, 0, 0, K_HDTVRIP, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, K_RAWS, 0, 0, 0, 0, 0,
    0, K_HEVC, 0, 0, 0, 0, 0, 0,
    0, 0, K_DV8, 0, 0, K_BLURAY, 0, K_AC,
    K_DUB, 0, 0, K_DTSHDHRA, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, K_MINIHD, 0,
    0, K_HARDSUB, 0, 0, 0, K_WEB, K_FULL, 0,
    K_HLG, K_12, 0, 0, 0, 0, K_P7, 0,
    K_4K, K_V6, 0, 0, K_WEBDL, 0, 0, 0,
    0, K_WEBRIP, 0, K_FEL, 0, 0, 0, 0,
    K_480I, 0, K_X264, K_2160, 0, 0, 0, 0,
    K_CAM, 0, 0, 0, 0, 0, 0, 0,
    0, K_DDP, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, K_OVER, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    K_UPSCALED, 0, 0, 0, 0, 0, 0, K_HQCAM,
    K_AVC, 0, 0, 0, 0, 0, K_HDTV, 0,
    K_DUBS, 0, K_RAW, K_PROFILE, K_DD7, 0, 0, 0,
    K_E, K_HSBS, K_BD, K_DTS, K_HC, 0, 0, 0,
    0, 0, K_12BIT, K_REMUX, 0, 0, 0, 0,
    0, K_P8, K_1080P, K_V7, 0, 0, 0, 0,
    0, K_H264, 0, 0, 0, 0, K_HTAB, 0,
    0, 0, K_2160P, K_DD, K_X265, K_2CH, 0, K_DDP7,
    K_V2, 0, 0, 0, 0, 0, 0, K_DTSHD,
    0, 0, 0, 0, 0, 0, 0, 0,
    K_HYBRID, 0, 0, K_MVC, K_HI10, K_MULTI, K_DDPA, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, K_8CH, K_FSBS, 0, K_DTSX, K_576I, 0,
    K_AC3, K_MINI, 0, 0, 0, K_10BIT, 0, 0,
    0, K_1080, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, K_DV5, K_MULTISUB, K_HD, 0,
    K_FTAB, 0, 0, 0, 0, K_TELESYNC, 0, K_480P,
    0, 0, 0, 0, 0, K_V8, 0, K_ATMOS,
    0, 0, K_TELECINE, K_H265, 0, 0, 0, 0,
    0, 0, 0, 0, K_HI10P, 0, 0, 0,
    0, 0, K_V3, 0, 0, 0, K_EAC3, 0,
    0, K_MEL, K_AAC, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    K_TRUEHD, 0, 0, 0, K_DVDSCR, 0, 0, K_HDTC,
    0, 0, 0, K_HDR10, K_REPACK, 0, 0, 0,
    K_UPSCALE, K_1440P, 0, 0, K_DOLBY, 0, 0, 0,
    0, K_AAC2, 0, 0, 0, 0, 0, 0,
    0, K_AV1, 0, 0, K_TC, 0, 0, 0,
    K_HDTS, 0, 0, 0, 0, K_HDCAM, 0, K_V9,
    0, K_720P, 0, 0, 0, 0, 0, K_BLU,
    0, K_AVC1, K_SCR, K_MULTIPLE, K_10, K_PCM, 0, 0,
    0, K_6CH, K_P5, 0, K_V4, K_TS, 0, 0,
    0, K_3D, K_SDR, 0, K_720, 0, 0, 0,
    0, 0, 0, 0, K_576P, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    K_DV, 0, 0, 0, K_R5, 0, K_CAMRIP, K_DTSHDMA,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, K_BLURAY3D, 0, 0, 0, K_LPCM, 0, 0,
    0, 0, 0, 0, 0, K_OPUS, K_H, 0,
    K_DV7, 0, K_PROPER, 0, 0, 0, 0, 0,
    0, 0, 0, K_SBS, 0, 0, 0, K_HOU,
    0, K_DUAL, K_UHD, 0, 0, K_HALF, 0, K_SCREENER,
    0, 0, 0, K_BRRIP, K_FLAC, 0, K_480, K_X,
    0, 0, 0, K_BDREMUX, K_DOVI, 0, K_V5, K_BDRIP,
];
const TAG_ACTIONS: u16[512] = [
    20488, 0, 0, 0, 0, 0, 0, 0,
    0, 12292, 0, 0, 0, 36964, 0, 36962,
    0, 36968, 0, 1080, 0, 20608, 0, 12296,
    0, 0, 0, 0, 0, 0, 24640, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 36978, 0, 0, 0, 0, 0,
    0, 8194, 0, 0, 0, 0, 0, 0,
    0, 0, 36964, 0, 0, 28673, 0, 36961,
    20608, 0, 0, 36964, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 20496, 0,
    0, 20488, 0, 0, 0, 36983, 36966, 0,
    12290, 36913, 0, 0, 0, 0, 36976, 0,
    6256, 40966, 0, 0, 28675, 0, 0, 0,
    0, 28674, 0, 36966, 0, 0, 0, 0,
    480, 0, 8193, 6256, 0, 0, 0, 0,
    36963, 0, 0, 0, 0, 0, 0, 0,
    0, 49157, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 36975, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    20512, 0, 0, 0, 0, 0, 0, 45056,
    8193, 0, 0, 0, 0, 0, 24640, 0,
    20608, 0, 36978, 36976, 49283, 0, 0, 0,
    36965, 16386, 36962, 49164, 36968, 0, 0, 0,
    0, 0, 36913, 36978, 0, 0, 0, 0,
    0, 36976, 1080, 40967, 0, 0, 0, 0,
    0, 8193, 0, 0, 0, 0, 16386, 0,
    0, 0, 2160, 36964, 8194, 32770, 0, 49285,
    40962, 0, 0, 0, 0, 0, 0, 36964,
    0, 0, 0, 0, 0, 0, 0, 0,
    36968, 0, 0, 36973, 36968, 36973, 49157, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 32775, 16386, 0, 36964, 576, 0,
    49179, 36973, 0, 0, 0, 36913, 0, 0,
    0, 5176, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 36964, 20482, 36968, 0,
    16386, 0, 0, 0, 0, 45056, 0, 480,
    0, 0, 0, 0, 0, 40968, 0, 49191,
    0, 0, 36980, 8194, 0, 0, 0, 0,
    0, 0, 0, 0, 36968, 0, 0, 0,
    0, 0, 40963, 0, 0, 0, 49157, 0,
    0, 36973, 49153, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    49159, 0, 0, 0, 45056, 0, 0, 45056,
    0, 0, 0, 36968, 36978, 0, 0, 0,
    20512, 1440, 0, 0, 36964, 0, 0, 0,
    0, 49281, 0, 0, 0, 0, 0, 0,
    0, 8195, 0, 0, 36980, 0, 0, 0,
    45056, 0, 0, 0, 0, 45056, 0, 40969,
    0, 720, 0, 0, 0, 0, 0, 36962,
    0, 8193, 36979, 36973, 36913, 49162, 0, 0,
    0, 32773, 36976, 0, 40964, 36980, 0, 0,
    0, 36915, 12289, 0, 4816, 0, 0, 0,
    0, 0, 0, 0, 576, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
    12304, 0, 0, 0, 36978, 0, 45056, 36964,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 28689, 0, 0, 0, 49162, 0, 0,
    0, 0, 0, 0, 0, 25088, 36968, 0,
    36964, 0, 36976, 0, 0, 0, 0, 0,
    0, 0, 0, 36979, 0, 0, 0, 36968,
    0, 36964, 6256, 0, 0, 36968, 0, 36979,
    0, 0, 0, 28673, 49218, 0, 4576, 36984,
    0, 0, 0, 28676, 12304, 0, 40965, 28673,
];

fn scan_dolby_aliases(result: Release&, text: const u8[:], i: i64, cursor: i64, w: u64, release_word: bool, metadata: bool, bound_channels: i64&) {
    if i + 1 == text.len { return; }
    let second = next_byte(text, i);
    if !release_word && second != 'u' { return; }
    // Dispatch by tag family so a title word doesn't try every audio alias.
    match second {
        'v' => {
            let profile = if cursor == i + 3 { dv_numbered_profile(text, i) } else { 0 };
            if profile != 0 {
                result.hdr |= DV;
                record_profile(result, profile);
            }
        },
        'o' => {
            if w == K_DOLBY || cursor - i >= 11 { record_dolby(result, text, i, w == K_DOLBY, bound_channels); }
        },
        't' => { record_dts(result, text, packed_end(text, i, 3, W_DTS), bound_channels); },
        'd' => {
            let end = i + 2;
            if !record_audio(result, text, packed_end(text, end, 1, W_P), EAC3, false, bound_channels) &&
                !record_audio(result, text, packed_end(text, end, 2, W_PA), EAC3, false, bound_channels) &&
                !record_audio(result, text, packed_end(text, end, 1, W_PLUS_SIGN), EAC3, false, bound_channels) {
                record_audio(result, text, end, AC3, false, bound_channels);
            }
        },
        'u' => {
            let third = next_byte(text, i + 1);
            if third == 'a' && (tag_end(text, packed_next(text, packed_next(text, if w == K_DUAL { cursor } else { -1 }, true, 4, W_AUDI), false, 1, W_O)) || tag_end(text, packed_next(text, packed_next(text, packed_end(text, i, 4, W_DUAL), false, 4, W_AUDI), false, 1, W_O)) ||
                (metadata && w == K_DUAL)) {
                result.tags |= TAG_DUAL_AUDIO;

            }
        },
        _ => {},
    }
}

fn scan_aac_aliases(result: Release&, atmos: Release&, text: const u8[:], i: i64, bound_channels: i64&) {
    let end = i + 1;
    match next_byte(text, i) {
        't' => { record_audio(atmos, text, packed_end(text, end + 1, 3, W_MOS), TRUEHD, false, bound_channels); },
        'c' => {
            if !follows_tag(text, packed_end(text, i - 2, 1, W_E), i - 2) && !record_audio(result, text, packed_end(text, end + 1, 1, W_3), AC3, true, bound_channels) {
                record_audio(result, text, packed_next(text, end + 1, true, 1, W_3), AC3, true, bound_channels);
            }
        },
        'a' => { record_audio(result, text, packed_end(text, end + 1, 1, W_C), AAC, false, bound_channels); },
        _ => {},
    }
}

fn scan_eac3_aliases(result: Release&, text: const u8[:], i: i64, bound_channels: i64&) {
    let end = packed_next(text, i + 1, true, 2, W_AC);
    if end >= 0 {
        if !record_audio(result, text, packed_end(text, end, 1, W_3), EAC3, false, bound_channels) {
            record_audio(result, text, packed_next(text, end, true, 1, W_3), EAC3, false, bound_channels);
        }
    } else if next_byte(text, i) == 'a' {
        record_audio(result, text, packed_end(text, i + 2, 2, W_C3), EAC3, false, bound_channels);
    }
}

fn scan_context(result: Release&, atmos: Release&, text: const u8[:], i: i64, cursor: i64, w: u64, suffix: i64, cam_floor: i64, raster: u16&, bound_channels: i64&, c: u8) {
    let release_word = i >= suffix;
    // Words in the title before any release metadata are ambiguous.
    // Bare profile aliases also need DV evidence, checked after merging.
    let video_metadata = raster != 0 || result.height != 0 || result.source != 0 || result.codec != 0;
    let metadata = video_metadata || result.hdr != 0;
    match c {
        '3' => {
            if w == K_3D && (video_metadata || stereo_suffix(text, cursor, true)) {
                result.flags |= STEREOSCOPIC;
            }
        },
        '1' => {
            let next = next_byte(text, i);
            if next == '0' {
                if result.bit_depth < 10 && bit_depth_tag(text, i, suffix, cam_floor) {
                    result.bit_depth = 10;
                }
            } else if next == '2' && result.bit_depth < 12 && bit_depth_tag(text, i, suffix, cam_floor) {
                result.bit_depth = 12;
            }
        },
        'a' => { if release_word && cursor >= i + 2 { scan_aac_aliases(result, atmos, text, i, bound_channels); } },
        'h' => {
            match w {
                K_HDR10 => {
                    if release_word {
                        result.hdr |= if next_byte(text, cursor - 1) == '+' && boundary(text, cursor + 1) { HDR10_PLUS } else { HDR10 };
                    }
                },
                K_HQ => { if i >= cam_floor && tag_end(text, packed_next(text, cursor, true, 3, W_CAM)) { result.source = CAM; } },
                K_HD => { if i >= cam_floor && hd_cam_suffix(text, cursor) { result.source = CAM; } },
                K_HYBRID => { if metadata && !profile_group(text, i, cursor) { record_profile(result, HYBRID); } },
                K_HI10 => { if suffix_word_end(text, i, suffix, cam_floor, cursor) { record_hi10(result); } },
                K_HI10P => { if suffix_word_end(text, i, suffix, cam_floor, cursor) { record_hi10(result); } },
                K_HALF => { if stereo_suffix(text, cursor, false) { result.flags |= STEREOSCOPIC; } },
                K_HC => { if metadata { result.tags |= TAG_HARDSUB; } },
                K_HOU => { if video_metadata { result.flags |= STEREOSCOPIC; } },
                K_H => {
                    let codec = separated_h26x(text, cursor);
                    if release_word && codec > result.codec { result.codec = codec; }
                    else if stereo_suffix(text, cursor, false) { result.flags |= STEREOSCOPIC; }
                },
                _ => {},
            }
        },
        'x' => {
            if !release_word || result.codec >= HEVC { return; }
            let codec = if w == K_X { separated_h26x(text, cursor) } else { 0 };
            if codec > result.codec { result.codec = codec; }
        },
        'd' => { scan_dolby_aliases(result, text, i, cursor, w, release_word, metadata, bound_channels); },
        'e' => { if release_word { scan_eac3_aliases(result, text, i, bound_channels); } },
        'f' => {
            if metadata && w == K_FEL && !profile_group(text, i, cursor) {
                record_profile(result, FEL);
            } else if release_word && record_audio(result, text, packed_end(text, i, 4, W_FLAC), PCM, false, bound_channels) {
                result.tags |= TAG_FLAC;
            } else if w == K_FULL && stereo_suffix(text, cursor, false) {
                result.flags |= STEREOSCOPIC;
            }
        },
        'l' => { if release_word { record_audio(result, text, packed_end(text, i, 4, W_LPCM), PCM, true, bound_channels); } },
        'm' => {
            let next = next_byte(text, i);
            if next == 'e' {
                if metadata && w == K_MEL && !profile_group(text, i, cursor) { record_profile(result, MEL); }
            } else if next == 'v' {
                if video_metadata && w == K_MVC { result.flags |= STEREOSCOPIC; }
            } else if next == 'u' {
                if (w == K_MULTI && subtitles_suffix(text, cursor, true)) ||
                    (w == K_MULTIPLE && subtitles_suffix(text, cursor, false)) {
                    result.tags |= TAG_MULTI_SUB;
                }
            } else if next == 'i' {
                if metadata && w == K_MINI { result.tags |= TAG_MINI; }
            }
        },
        'o' => {
            if w == K_OVER && video_metadata && tag_end(text, packed_next(text, packed_next(text, cursor, true, 4, W_UNDE), false, 1, W_R)) { result.flags |= STEREOSCOPIC; }
        },
        'p' => {
            if result.revision < 2 && next_byte(text, i) == 'r' && (w == K_PROPER && suffix_word_end(text, i, suffix, cam_floor, cursor)) {
                result.revision = 2;
            }
            if !release_word { return; }
            if !record_audio(result, text, packed_end(text, i, 3, W_PCM), PCM, true, bound_channels) && metadata {
                record_profile(result, numbered_profile(text, i));
            }
        },
        't' => {
            let next = next_byte(text, i);
            if (next == 's' && (w == K_TS && suffix_word_end(text, i, suffix, cam_floor, cursor))) ||
                (next == 'c' && (w == K_TC && suffix_word_end(text, i, suffix, cam_floor, cursor))) {
                result.source = CAM;
            } else if next == 'e' && w == K_TELECINE && suffix_word_end(text, i, suffix, cam_floor, cursor) {
                result.source = CAM;
            } else if next == 'r' && release_word {
                record_audio(result, text, packed_next(text, packed_end(text, i, 4, W_TRUE), false, 2, W_HD), TRUEHD, false, bound_channels);
            }
        },
        's' => {
            let next = next_byte(text, i);
            if next == 'c' && ((w == K_SCR && suffix_word_end(text, i, suffix, cam_floor, cursor)) ||
                (w == K_SCREENER && suffix_word_end(text, i, suffix, cam_floor, cursor))) {
                result.source = CAM;

            } else if next == 'b' && w == K_SBS {
                if tag_end(text, packed_next(text, cursor, true, 2, W_3D)) { result.flags |= STEREOSCOPIC; }
                else if video_metadata { result.flags |= PENDING_SBS; }
            }
        },
        'c' => {
            if suffix_word_end(text, i, suffix, cam_floor, cursor) {
                result.source = CAM;
            }
        },
        'r' => {
            let next = next_byte(text, i);
            if next == '5' && (w == K_R5 && suffix_word_end(text, i, suffix, cam_floor, cursor)) { result.source = CAM; }
            else if next == 'e' {
                // Bare REMUX can be a title word, unlike compound BDRemux.
                if result.source < REMUX && (w == K_REMUX && suffix_word_end(text, i, suffix, cam_floor, cursor)) {
                    result.source = REMUX;
                } else if result.revision < 2 && (w == K_REPACK && suffix_word_end(text, i, suffix, cam_floor, cursor)) {
                    result.revision = 2;
                }
            } else if next == 'a' && (raws_group(text, i) ||
                (release_word && metadata && w == K_RAW)) {
                result.tags |= TAG_RAW;
            }
        },
        'w' => {
            if result.source >= WEBDL { return; }
            let source = web_source(text, w, cursor);
            if source > result.source { result.source = source; }
            else if source == 0 && w == K_WEB && suffix_word_end(text, i, suffix, cam_floor, cursor) {
                result.source = WEBDL;
            }
        },
        'b' => {
            let disc = bluray_source(text, w, cursor);
            if disc.source > result.source { result.source = disc.source; }
            if disc.stereo { result.flags |= STEREOSCOPIC; }
            if disc.raster > raster { raster = disc.raster; }
            if result.source == 0 && (w == K_BD && suffix_word_end(text, i, suffix, cam_floor, cursor)) {
                result.source = BLURAY;
            }
        },
        _ => {},
    }
}

// Hash misses with digits can carry a fused raster, an attached audio count,
// or an episode revision. The digit-free short words never reach these paths.
fn scan_digit_word(result: Release&, atmos: Release&, text: const u8[:], i: i64, cursor: i64, w: u64, suffix: i64, raster: u16&, loose_channels: u8&, bound_channels: i64&, attached_revision: u8&, c: u8) {
    if c >= '0' && c <= '9' {
        if cursor == i + 1 {
            if i >= bound_channels {
                let channels = channel_at(text, i);
                if channels > loose_channels { loose_channels = channels; }
            }
        } else if cursor - i >= 3 && lower(text[cursor - 2]) == 'v' {
            let revision = revision_digit(text[cursor - 1]);
            if revision > result.revision && digit_end(text, i) == cursor - 2 { result.revision = revision; }
        }
        return;
    }
    if c == 'b' {
        // Only BD plus an exact raster is possible on a hash miss.
        let height = if w >> 40 == K_BD { word_raster(w & 0xffffffffff) }
            else if w >> 32 == K_BD { word_raster(w & 0xffffffff) } else { 0 };
        if height != 0 {
            if result.source < BLURAY { result.source = BLURAY; }
            if height > raster { raster = height; }
        }
        return;
    }
    if i < suffix { return; }
    match c {
        'a' => { scan_aac_aliases(result, atmos, text, i, bound_channels); },
        'd' => { scan_dolby_aliases(result, text, i, cursor, w, true, false, bound_channels); },
        'e' => { scan_eac3_aliases(result, text, i, bound_channels); },
        'f' => {
            if record_audio(result, text, packed_end(text, i, 4, W_FLAC), PCM, false, bound_channels) { result.tags |= TAG_FLAC; }
        },
        'l' => { record_audio(result, text, packed_end(text, i, 4, W_LPCM), PCM, true, bound_channels); },
        'p' => { record_audio(result, text, packed_end(text, i, 3, W_PCM), PCM, true, bound_channels); },
        't' => { record_audio(result, text, packed_next(text, packed_end(text, i, 4, W_TRUE), false, 2, W_HD), TRUEHD, false, bound_channels); },
        's' => {
            let episode = episode_revision(text, i);
            if episode > 1 && episode > attached_revision { attached_revision = episode; }
        },
        _ => {},
    }
}

// Zero is reserved for words wider than the key. Attached numeric aliases
// still use the digit handler, independently of these fixed long spellings.
fn scan_long_word(result: Release&, text: const u8[:], i: i64, end: i64, suffix: i64, bound_channels: i64&, c: u8) {
    let width = end - i;
    match c {
        'a' => {
            if (width == 9 || width == 10) && packed_end(text, i, 4, W_AIUP) >= 0 && packed_end(text, i + 4, 4, W_SCAL) >= 0 &&
                lower(text[i + 8]) == 'e' && (width == 9 || lower(text[i + 9]) == 'd') {
                result.tags |= TAG_UPSCALE;
            }
        },
        'd' => {
            if width >= 11 && i >= suffix && next_byte(text, i) == 'o' { record_dolby(result, text, i, false, bound_channels); }
            else if width == 9 && tag_end(text, packed_next(text, packed_next(text, packed_end(text, i, 4, W_DUAL), false, 4, W_AUDI), false, 1, W_O)) { result.tags |= TAG_DUAL_AUDIO; }
        },
        'h' => {
            if width == 9 && i >= suffix && long_hdr(text, i) { result.hdr |= HDR10_PLUS; }
            else if width == 10 && long_hardsub(text, i) { result.tags |= TAG_HARDSUB; }
        },
        'm' => {
            if width == 9 && packed_tag(text, i + 5, 4, W_SUBS) && packed_end(text, i, 4, W_MULT) >= 0 && lower(text[i + 4]) == 'i' { result.tags |= TAG_MULTI_SUB; }
        },
        'u' => {
            if width == 9 && tag_end(text, packed_next(text, packed_next(text, packed_end(text, i, 4, W_UPSC), false, 4, W_ALIN), false, 1, W_G)) { result.tags |= TAG_UPSCALE; }
        },
        _ => {},
    }
}

inline fn has_attached_up_suffix(text: const u8[:], end: i64) -> bool {
    return end + 3 <= text.len && text[end] == '-' &&
        lower(text[end + 1]) == 'u' && lower(text[end + 2]) == 'p' &&
        boundary(text, end + 3);
}

inline fn scan_word(result: Release&, atmos: Release&, text: const u8[:], i: i64,
    end: i64, w: u64, flags: u16, c: u8, suffix: i64, cam_floor: i64,
    raster: u16&, loose: u8&, bound_channels: i64&, revision: u8&) {
    let idx = (w * TAG_HASH) >> 55;
    let release_word = i >= suffix;
    if w != 0 && w == TAG_KEYS[idx] {
        let action = TAG_ACTIONS[idx];
        let value = action & 4095;
        match action >> 12 {
            0 => {
                if value > raster { raster = value; }
                if value == 2160 && has_attached_up_suffix(text, end) { result.tags |= TAG_UPSCALE; }
            },
            1 => {
                if release_word && value > result.height { result.height = value; }
                if release_word && value == 2160 && has_attached_up_suffix(text, end) { result.tags |= TAG_UPSCALE; }
            },
            2 => { if release_word && value > result.codec { result.codec = value as u8; } },
            3 => { if release_word { result.hdr |= value as u8; } },
            4 => { result.flags |= value as u8; },
            5 => { result.tags |= value; },
            6 => { if release_word { result.tags |= value; } },
            7 => {
                let source = (value as u8) & 15;
                if source > result.source { result.source = source; }
                result.flags |= ((value >> 3) as u8) & STEREOSCOPIC;
            },
            8 => { if i >= bound_channels && value > loose { loose = value as u8; } },
            9 => { scan_context(result, atmos, text, i, end, w, suffix, cam_floor, raster, bound_channels, value as u8); },
            10 => { if value > result.revision { result.revision = value as u8; } },
            11 => { if i >= cam_floor { result.source = CAM; } },
            _ => {
                if release_word {
                    let audio = (value & 7) as u8;
                    if (value & 32) != 0 {
                        record_audio(atmos, text, end, audio, false, bound_channels);
                    } else if audio == DTS {
                        record_dts(result, text, end, bound_channels);
                    } else if (value & 16) == 0 || !follows_tag(text, packed_end(text, i - 2, 1, W_E), i - 2) {
                        // The major digit belongs to both the key and the count.
                        let tail = end - ((value >> 7) as i64);
                        if record_audio(result, text, tail, audio, (value & 8) != 0, bound_channels) && (value & 64) != 0 {
                            result.tags |= TAG_FLAC;
                        }
                    }
                }
            },
        }
    } else {
        if w == 0 { scan_long_word(result, text, i, end, suffix, bound_channels, c); }
        else if w == K_AI && release_word {
            let enha = packed_next(text, packed_next(text, end, true, 4, W_ENHA), false, 3, W_NCE);
            if enha >= 0 && (boundary(text, enha) || (enha < text.len && lower(text[enha]) == 'd' && boundary(text, enha + 1))) {
                result.tags |= TAG_UPSCALE;
            }
        }
        if (flags & DIGIT_BYTE) != 0 { scan_digit_word(result, atmos, text, i, end, w, suffix, raster, loose, bound_channels, revision, c); }
    }
}

fn scan_prefix_words(result: Release&, atmos: Release&, text: const u8[:], start: const MetadataStart&,
    raster: u16&, loose: u8&, bound_channels: i64&, revision: u8&) {
    var positions = start.positions;
    var key = start.key0;
    var resume = 0;
    while positions != 0 || (start.resume < 0 && resume < start.suffix) {
        var i = resume;
        var end = 0;
        var flags: u16 = 0;
        var w: u64 = 0;
        var info: u16 = 0;
        if positions != 0 {
            i = (positions & 255) as i64;
            end = ((positions >> 8) & 255) as i64;
            flags = ((positions >> 6) as u16) & DIGIT_BYTE;
            w = key;
            positions >>= 32;
            key = start.key1;
            info = ASCII[text[i]];
        } else {
            for raw in text[i..start.suffix] {
                info = ASCII[raw];
                if (info & WORD_BYTE) != 0 { break; }
                i++;
            }
            if i == start.suffix { break; }
            w = word_key(text, i, info, end, flags);
            resume = end + 1;
        }
        scan_word(result, atmos, text, i, end, w, flags, info as u8,
            start.suffix, start.cam_floor, raster, loose, bound_channels, revision);
    }
}

fn scan(input: const u8[:]) -> Release {
    // Ignore trailing ASCII whitespace when deciding whether .ts is a
    // container extension. Leave other inputs as-is.
    var end = input.len;
    if end >= 3 {
        var tail = input[end - 1];
        if tail <= ' ' {
            while end > 3 && (tail == ' ' || tail == '\t' || tail == '\r' || tail == '\n') {
                end--;
                tail = input[end - 1];
            }
        }
        if (tail | 32) == 's' && input[end - 3] == '.' && (input[end - 2] | 32) == 't' {
            end -= 3;
        } else { end = input.len; }
    }
    let text = input[..end];
    var result = default<Release>();
    var atmos = default<Release>();
    var loose_channels: u8 = 0;
    var bound_channels: i64 = 0;
    var raster: u16 = 0;
    let start = probe_prefix(text);
    var attached_revision = start.attached_revision;
    if start.positions != 0 || (start.resume < 0 && start.suffix != 0) {
        scan_prefix_words(result, atmos, text, start, raster, loose_channels, bound_channels, attached_revision);
    }
    var resume = if start.resume >= 0 { start.resume } else { start.suffix };
    // From here every word is in release metadata, including CAM evidence.
    while resume < text.len {
        var i = resume;
        var info = ASCII[text[i]];
        if (info & WORD_BYTE) == 0 {
            i++;
            for raw in text[i..] {
                info = ASCII[raw];
                if (info & WORD_BYTE) != 0 { break; }
                i++;
            }
            if i == text.len { break; }
        }
        var cursor = 0;
        var flags: u16 = 0;
        let w = word_key(text, i, info, cursor, flags);
        resume = cursor + 1;
        scan_word(result, atmos, text, i, cursor, w, flags, info as u8,
            0, 0, raster, loose_channels, bound_channels, attached_revision);
    }
    // Atmos can be carried by either TrueHD or DD+. Use TrueHD as a
    // fallback only when the release supplies no explicit audio codec.
    if result.audio == 0 {
        result.audio = atmos.audio;
        result.channels = atmos.channels;
    }
    if result.channels == 0 { result.channels = loose_channels; }
    if raster != 0 { result.height = raster; }
    else if result.height != 0 { result.tags |= TAG_HEIGHT_HINT; }
    // A version glued to a scene episode can look like an identifier in a
    // minimal label. Require an independent technical or track marker; a
    // resolution alone does not disambiguate it.
    if attached_revision > result.revision &&
        (result.source != 0 || result.codec != 0 || result.audio != 0 || result.hdr != 0 ||
            (result.tags & (TAG_MULTI_SUB | TAG_HARDSUB | TAG_DUB | TAG_DUAL_AUDIO | TAG_HDTV)) != 0) {
        result.revision = attached_revision;
    }
    // WEB in this input disambiguates its own broadcaster tag even when
    // the other input supplies a different source.
    if (result.flags & PENDING_SBS) != 0 && is_web_source(result.source) {
        result.flags &= ~PENDING_SBS;
    }
    return result;
}

fn filename_tags(path: const u8[:]) -> Release {
    var start = path.len;
    while start > 0 && path[start - 1] != '/' && path[start - 1] != '\\' { start--; }
    return scan(path[start..]);
}

// Normalize only after all the raw evidence has been collected, whether it
// came from one input or from the filename and label together.
fn finish(result: Release) -> Release {
    var file = result;
    if (file.flags & PENDING_SBS) != 0 {
        // The merged source can also resolve a bare SBS from the other input.
        if !is_web_source(file.source) { file.flags |= STEREOSCOPIC; }
        file.flags &= ~PENDING_SBS;
    }
    if (file.tags & (TAG_MULTI_SUB | TAG_HARDSUB)) != 0 { file.tags &= ~TAG_RAW; }
    // Multichannel LPCM (5.1/7.1) cannot pass through TOSLINK even when the
    // codec and channel count arrived in separate fields (title vs filename).
    if file.audio == PCM && file.channels > STEREO { file.flags &= ~OPTICAL_COMPAT; }
    let hdr = file.hdr;
    if (hdr & DV) != 0 && (hdr & (HDR10 | HDR10_PLUS)) != 0 { file.hdr = DV_HDR10; }
    else if (hdr & DV) != 0 { file.hdr = DV; }
    else if (hdr & HDR10_PLUS) != 0 { file.hdr = HDR10_PLUS; }
    else if (hdr & HDR10) != 0 { file.hdr = HDR10; }
    else if (hdr & HLG) != 0 { file.hdr = HLG; }
    else { file.hdr = SDR; }
    if (hdr & DV) == 0 { file.dv_profile = 0; }
    else if file.dv_profile == 0 && file.source == REMUX { file.dv_profile = LIKELY_PROFILE_7; }
    return file;
}

export fn velvet_parse(title: const u8[:], filename: const u8[:]) -> Release {
    if filename.len == 0 { return finish(scan(title)); }
    var file = filename_tags(filename);
    if title == filename { return finish(file); }
    let label = scan(title);
    if file.height == 0 || ((file.tags & TAG_HEIGHT_HINT) != 0 &&
        label.height != 0 && (label.tags & TAG_HEIGHT_HINT) == 0) {
        file.height = label.height;
        file.tags = (file.tags & ~TAG_HEIGHT_HINT) | (label.tags & TAG_HEIGHT_HINT);
    }
    if file.codec == 0 { file.codec = label.codec; }
    if file.channels == 0 && (file.audio == 0 || label.audio == 0 || file.audio == label.audio) {
        file.channels = label.channels;
    }
    if file.audio == 0 { file.audio = label.audio; }
    file.flags |= label.flags;
    file.tags |= label.tags & ~TAG_HEIGHT_HINT;
    if file.bit_depth < label.bit_depth { file.bit_depth = label.bit_depth; }
    if file.revision < label.revision { file.revision = label.revision; }
    // A filename may omit the HDR10 layer advertised by the scraper.
    file.hdr |= label.hdr;
    if label.source == CAM || file.source == 0 { file.source = label.source; }
    if file.dv_profile == 0 ||
        (file.dv_profile == HYBRID && profile_priority(label.dv_profile) > profile_priority(HYBRID)) ||
        (file.dv_profile == PROFILE_7 && (label.dv_profile == FEL || label.dv_profile == MEL)) {
        file.dv_profile = label.dv_profile;
    }
    return finish(file);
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
    let pcm_stereo = release.audio == PCM && release.channels <= STEREO;
    let optical_native = release.audio == AC3 || release.audio == DTS || pcm_stereo;
    if output == OPTICAL {
        if optical_native {
            result.score += 180;
            result.badge = OPTICAL_NATIVE;
        } else if heavy && (release.flags & OPTICAL_COMPAT) != 0 {
            result.score += 60;
            result.badge = OPTICAL_NATIVE;
        } else if release.audio == EAC3 || (release.audio == PCM && release.channels > STEREO) {
            result.score -= 40;
            result.badge = OPTICAL_DOWNMIX;
        } else if heavy {
            result.score -= 220;
            result.badge = OPTICAL_HEAVY;
        }
    } else if output == EARC {
        if heavy { result.score += 180; }
        else if release.audio == EAC3 { result.score += 50; }
        else if optical_native || release.audio == PCM { result.score += 30; }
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
const S_LANG_UNFIT = 64;
const S_SUSPECTED_UPSCALE = 128;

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
}

fn channel_class(count: u8) -> u32 {
    if count == 2 { return 1; }
    if count == 6 { return 2; }
    if count == 8 { return 3; }
    return 0;
}

fn sound_of(truth: const Truth&) -> Sound {
    var sound = default<Sound>();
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
    // Low nibble first: TrueHD, DTS-HD, FLAC, PCM, E-AC-3, AC-3, DTS,
    // Opus, AAC, Other. Keep the earliest in this order when priorities tie.
    var order: u64 = 0xa147562389;
    var best: u32 = 0;
    var best_priority: u64 = 0;
    while order != 0 {
        let class = (order & 15) as u32;
        order >>= 4;
        let idx = class_index(class);
        let bit = (1 as u16) << idx;
        if (mask & bit) == 0 { continue; }
        let channels = (sound.codec_channels >> (idx * 4)) & 15;
        let priority = 1 + channels + (if (sound.default_mask & bit) != 0 { 16 } else { 0 });
        if priority > best_priority {
            best = class;
            best_priority = priority;
        }
    }
    return best;
}

// TOSLINK/S/PDIF only carries uncompressed LPCM up to 2.0 stereo; 5.1/7.1 PCM
// must be downmixed just like any other multichannel lossless track.
fn pcm_optical_native(sound: const Sound&) -> bool {
    return picked_stereo(sound, A_PCM) || picked_channels(sound, A_PCM) <= 2;
}

// The track the TV plays for this output: its preferred MIME order per output
// (DeviceProfiles.kt), then the rest by channel count (TrackCatalog.kt).
fn tv_pick(sound: const Sound&, output: u8) -> u32 {
    let mask = sound.mask;
    if output == OPTICAL {
        if (mask & M_AC3) != 0 { return A_AC3; }
        if (mask & M_DTS) != 0 { return A_DTS; }
        if (mask & M_PCM) != 0 && pcm_optical_native(sound) { return A_PCM; }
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
    return if mask == 0 { 0 } else { unlisted_pick(sound, mask) };
}

fn class_index(class: u32) -> u64 {
    // The MIME class is ordered for provenance; channel and codec masks
    // are indexed by the corresponding M_* bit position instead.
    let indices: u64 = 0x9999995432187609;
    return (indices >> ((class & 15) * 4)) & 15;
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

fn movie_audio_fit(sound: const Sound&, output: u8, class: u32, channels: u8, stereo: bool) -> u64 {
    if output == OPTICAL {
        return match class {
            A_AC3 => 7, A_DTS => 7,
            A_PCM => if stereo || channels <= 2 { 7 } else { 3 },
            A_EAC3 => 5,
            A_TRUEHD => 1, A_DTS_HD => 1,
            _ => if stereo { 6 } else { 3 },
        };
    }
    if output == EARC {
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

fn anime_audio_fit(sound: const Sound&, output: u8, class: u32, channels: u8, stereo: bool) -> u64 {
    if output == OPTICAL {
        // FLAC/Opus/AAC/PCM 2.0 carry or decode to clean LPCM stereo over S/PDIF.
        if class == A_AC3 || class == A_DTS || (class == A_PCM && (stereo || channels <= 2)) { return 3; }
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

// Name-only audio has one main codec, optional Opus, and optional optical
// compatibility (which advertises AC-3 but has no channels of its own).
// These are the Sound/TV selection rules below specialized to those inputs.
// Cells pack the reported class/channels in bits 0..5, badge in 6..7,
// movie fit in 8..10, and anime fit in 11..12. Main codecs follow Release
// codes (none, AAC, PCM, AC3, DTS, EAC3, DTS-HD, TrueHD) with FLAC at index 8.
const NAMED_AUDIO: u16[432] = [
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

inline fn named_audio(release: const Release&, output: u8) -> u32 {
    let main: u32 = if release.audio == PCM && (release.tags & TAG_FLAC) != 0 { 8 } else { release.audio & 7 };
    // Release channel codes 0, 2, 5, 7 -> provenance classes 0, 1, 2, 3.
    let channels = (release.channels >> 1) & 3;
    let compat = release.flags & OPTICAL_COMPAT;
    let opus = (release.tags >> 9) & 1;
    let group: u32 = (((channels as u32) << 1 | compat) << 1) | opus;
    let out_idx: u32 = if output >= 2 { 2 } else { output };
    return NAMED_AUDIO[((out_idx << 4) | group) * 9 + main];
}

fn scored_audio(release: const Release&, truth: const Truth&, verified: bool, output: u8, anime: bool) -> u32 {
    if !verified || truth.audio_mask == 0 { return named_audio(release, output); }
    let sound = sound_of(truth);
    // Fit, provenance and the optical badge must describe the same track.
    let picked = tv_pick(sound, output);
    let channels = picked_channels(sound, picked);
    let stereo = picked_stereo(sound, picked);
    var badge: u32 = 0;
    if output == OPTICAL {
        if picked == A_AC3 || picked == A_DTS || (picked == A_PCM && (stereo || channels <= 2)) || stereo {
            badge = OPTICAL_NATIVE;
        } else if picked == A_EAC3 || picked == A_PCM {
            badge = OPTICAL_DOWNMIX;
        } else if picked == A_TRUEHD || picked == A_DTS_HD {
            badge = OPTICAL_HEAVY;
        }
    }
    let fit = if anime { (anime_audio_fit(sound, output, picked, channels, stereo) as u32) << 11 }
        else { (movie_audio_fit(sound, output, picked, channels, stereo) as u32) << 8 };
    return picked | (channel_class(channels) << 4) | (badge << 6) | fit;
}

inline fn height_tier(height: u16) -> u64 {
    return match height { 2160 => 6, 1440 => 5, 1080 => 4, 720 => 3, 576 => 2, 480 => 2, _ => 1 };
}

inline fn resolution_class(height: u16) -> u32 {
    // Class codes are stable provenance, independent of the fit ordering.
    return match height { 1440 => 6, 2160 => 5, 1080 => 4, 720 => 3, 576 => 2, 480 => 1, _ => 0 };
}

inline fn dv_class(profile: u8) -> u32 {
    return match profile {
        PROFILE_5 => 1, PROFILE_7 => 2, PROFILE_8 => 3, FEL => 4, MEL => 5, HYBRID => 6,
        LIKELY_PROFILE_7 => 7, _ => 0,
    };
}

inline fn hdr_class(hdr: u8) -> u32 {
    if hdr == DV_HDR10 { return 5; }
    if (hdr & DV) != 0 { return 4; }
    if (hdr & HDR10_PLUS) != 0 { return 3; }
    if (hdr & HDR10) != 0 { return 2; }
    if hdr == HLG { return 1; }
    return 0;
}

inline fn source_class(source: u8, tags: u16) -> u32 {
    if source >= BLURAY && source <= REMUX { return source; }
    return if (tags & TAG_HDTV) != 0 { 5 } else { 0 };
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

// `floor(size / unit) >= n` exactly when `size >= n * unit`.
// Both values are expressed in 1250-byte blocks, so even 116 * unit fits
// with the largest u32 duration and u16 bitrate.
fn bitrate_fit(size: u64, unit: u64) -> u64 {
    if size < unit * 60 {
        // Up to 60% the fit is 7 + floor(pct * 8 / 60).
        if size < unit * 30 {
            if size < unit * 15 { return if size < unit * 8 { 7 } else { 8 }; }
            return if size < unit * 23 { 9 } else { 10 };
        }
        if size < unit * 45 { return if size < unit * 38 { 11 } else { 12 }; }
        return if size < unit * 53 { 13 } else { 14 };
    }
    // From 85 to 100% the fit falls by one for every three integer percent.
    if size < unit * 88 { return 15; }
    if size < unit * 97 {
        if size < unit * 91 { return 14; }
        return if size < unit * 94 { 13 } else { 12 };
    }
    if size < unit * 101 { return if size < unit * 100 { 11 } else { 10 }; }
    return if size < unit * 116 { 2 } else { 1 };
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
    if (signals.flags & S_LANG_UNFIT) != 0 { out.veto |= VETO_NO_TARGET_SUB_OR_AUDIO; }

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
    var link_fit: u64 = 6;
    let trusted_link = size_trusted && duration_trusted;
    if (!anime || trusted_link) && link_size != 0 && caps.max_bitrate != 0 {
        if seconds == 0 { seconds = 7200; }
        // 1% of one Mbps is 1250 bytes/s. Scale the numerator down by
        // this constant rather than scaling thresholds up: rounding down
        // preserves every comparison to an integer block count, and the
        // largest durations cannot overflow a threshold product.
        let blocks = link_size / 1250;
        let unit = (seconds as u64) * caps.max_bitrate;
        if trusted_link && blocks >= unit * 116 { out.veto |= VETO_OVER_LINK; }
        if !anime { link_fit = bitrate_fit(blocks, unit); }
    }

    // ---- audio ----
    let audio = scored_audio(release, truth, verified, caps.output, anime);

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
        let res: u64 = match height { 2160 => 3, 1440 => 3, 1080 => 3, 720 => 2, 480 => 0, _ => 1 };
        sub_fit = sub_dub_fit(release, truth, verified, room.audio_mode);
        if sub_fit == 0 { out.veto |= VETO_NO_TARGET_SUB_OR_AUDIO; }
        let revision: u64 = if release.revision >= 4 { 3 } else if release.revision >= 2 { release.revision - 1 } else { 0 };
        bits = (curation << 16) | (anti_upscale << 14) | (source << 11) | (res << 9) |
            (sub_fit << 6) | (((audio >> 11) as u64) << 4) | (revision << 2);
    } else {
        let source: u64 = match release.source {
            REMUX => 5, BLURAY => 4, WEBDL => 4, WEBRIP => 3,
            _ => if (release.tags & TAG_HDTV) != 0 { 1 } else { 2 },
        };
        let upscaled = (release.tags & TAG_UPSCALE) != 0 || (signals.flags & S_SUSPECTED_UPSCALE) != 0;
        let height_fit: u64 = if (out.veto & VETO_OVER_RESOLUTION) != 0 { 0 }
            else if upscaled { 2 }
            else { height_tier(height) };
        let movie_hdr_fit: u64 = if upscaled { 0 } else { hdr_fit };
        bits = (curation << 16) | (height_fit << 13) | (movie_hdr_fit << 10) |
            ((((audio >> 8) & 7) as u64) << 7) | (source << 4) | link_fit;
    }

    // ---- shared bits ----
    let plays: u64 = if signals.plays_ok > 4 { 4 } else { signals.plays_ok };
    let decoder_penalty: u64 = if signals.decoder_fails != 0 { 4 } else { 0 };
    let drop_penalty = (signals.flags & S_HEAVY_DROPS) >> 2;
    let outcome = 8 + plays - decoder_penalty - drop_penalty;
    let seekable = verified && (truth.container == MP4 || (truth.flags & T_CUES_PRESENT) != 0);
    let lang_fit = (if signals.lang_fit > 3 { 3 } else { signals.lang_fit }) as u64;

    var key: u64 = 0;
    if (signals.flags & S_CACHED) != 0 { key |= 1 << 34; }
    if signals.identity >= 2 { key |= 1 << 33; }
    if (signals.flags & S_PIN) != 0 { key |= 1 << 32; }
    key |= lang_fit << 30;
    key |= bits << 12;
    key |= outcome << 8;
    if seekable { key |= 1 << 7; }
    key |= (if seeders > 127 { 127 } else { seeders }) as u64;
    out.key = key;

    // ---- provenance ----
    let dual = (release.tags & TAG_DUAL_AUDIO) != 0 || (verified && (truth.flags & T_DUAL_AUDIO) != 0);
    var why: u32 = 0;
    if verified { why |= 1; }
    why |= resolution_class(height) << 1;
    why |= hdr_class(hdr) << 4;
    if dv { why |= dv_class(dv_profile) << 7; why |= dv_compat << 10; }
    why |= (audio & 63) << 12;
    why |= source_class(release.source, release.tags) << 18;
    why |= ((if signals.curation > 3 { 3 } else { signals.curation }) as u32) << 21;
    why |= ((audio >> 6) & 3) << 23;
    if bit_depth >= 10 { why |= 1 << 25; }
    if (signals.flags & S_CACHED) != 0 { why |= 1 << 26; }
    if signals.plays_ok > 0 && signals.decoder_fails == 0 { why |= 1 << 27; }
    if dual { why |= 1 << 28; }
    if verified && (truth.flags & T_SIGNS_SONGS) != 0 { why |= 1 << 29; }
    why |= ((room.domain & 3) as u32) << 30;
    out.why = why;
    return out;
}

const MAX_BYTE_LINK_BASE: u64 = 127218924646272; // u64 max / (1250 * 116)

inline fn named_trusted_link(seconds: u32, flags: u8) -> bool {
    let trusted_flags = S_SIZE_TRUSTED | S_DURATION_TRUSTED;
    return (flags & trusted_flags) == trusted_flags && seconds != 0;
}

// The high buckets and byte-scale overflow share the block-scale fit used
// by the verified scorer. Taking floor(bytes / 1250) preserves every cut.
fn named_link_tail(size_bytes: u64, base: u64, seconds: u32, flags: u8) -> u32 {
    let blocks = size_bytes / 1250;
    let over = blocks >= base * 116 && named_trusted_link(seconds, flags);
    return (bitrate_fit(blocks, base) as u32) | (if over { 16 } else { 0 });
}

// Packed movie result: fit in the low nibble, trusted over-limit in bit 4.
inline fn named_movie_link(size_bytes: u64, bitrate: u16, seconds: u32, flags: u8) -> u32 {
    if size_bytes == 0 || bitrate == 0 { return 6; }
    let duration = if seconds == 0 { 7200 } else { seconds };
    let base = (duration as u64) * bitrate;
    // The first two boundaries fit even at the maximum u32*u16 unit.
    let t15 = base * 18750;
    if size_bytes < t15 { return if size_bytes < base * 10000 { 7 } else { 8 }; }
    if base > MAX_BYTE_LINK_BASE || size_bytes >= t15 * 4 {
        return named_link_tail(size_bytes, base, seconds, flags);
    }
    let hi = size_bytes >= t15 * 2;
    let rest = if hi { size_bytes - t15 * 2 } else { size_bytes };
    let mid = rest >= t15;
    let last = if mid { rest - t15 } else { rest };
    return 7 + (if hi { 4 } else { 0 }) + (if mid { 2 } else { 0 }) + (if last >= base * 10000 { 1 } else { 0 });
}

inline fn named_anime_link(size_bytes: u64, bitrate: u16, seconds: u32, flags: u8) -> u32 {
    // Anime ignores relative fits; it only vetoes a trusted over-limit size.
    if !named_trusted_link(seconds, flags) || size_bytes == 0 || bitrate == 0 { return 0; }
    let base = (seconds as u64) * bitrate;
    if base > MAX_BYTE_LINK_BASE { return 0; } // No u64 size can exceed it.
    return if size_bytes >= base * 145000 { VETO_OVER_LINK } else { 0 };
}

// Per-display SDR, HLG, HDR10, HDR10+ fit and provenance, with sparse
// columns indexed by normalized hdr >> 1. DV has its own layer rules.
const NAMED_BASE_HDR: u8[32] = [
    0x03, 0x12, 0x21, 0, 0x31, 0, 0, 0,
    0x02, 0x13, 0x21, 0, 0x31, 0, 0, 0,
    0x02, 0x13, 0x25, 0, 0x36, 0, 0, 0,
    0x02, 0x13, 0x25, 0, 0x36, 0, 0, 0,
];
const NAMED_DV: u8[16] = [0, 0, 0, 0, 0, 1, 0, 0x42, 3, 0x44, 5, 6, 0x87, 0, 0, 0];
// Rows are (caps DV, HDR10, FEL) within each FEL state. The two
// columns are DV alone and DV with HDR10. Bit 3 is the DV veto.
const NAMED_DV_HDR: u8[64] = [
    0x48, 0x58, 0x47, 0x57, 0x48, 0x55, 0x47, 0x57,
    0x48, 0x58, 0x47, 0x57, 0x48, 0x55, 0x47, 0x57,
    0x48, 0x58, 0x48, 0x58, 0x48, 0x55, 0x48, 0x54,
    0x48, 0x58, 0x47, 0x57, 0x48, 0x55, 0x47, 0x57,
    0x48, 0x58, 0x48, 0x58, 0x48, 0x55, 0x43, 0x54,
    0x48, 0x58, 0x47, 0x57, 0x48, 0x55, 0x47, 0x57,
    0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
];

export fn velvet_score_v2_name(
    release: const Release&,
    caps:    const Caps&,
    room:    const Room&,
    signals: const Signals&,
    size_bytes: u64,
    seeders:    u32,
) -> ScoreV2 {
    var out = default<ScoreV2>();
    let anime = room.domain == DOMAIN_ANIME;
    let height = release.height;
    let codec = release.codec;
    let bit_depth = release.bit_depth;
    let hdr = release.hdr;

    // ---- vetoes ----
    if (release.flags & STEREOSCOPIC) != 0 { out.veto |= VETO_3D_SBS; }
    if release.source == CAM { out.veto |= VETO_CAM; }
    if (signals.flags & S_LEGACY) != 0 { out.veto |= VETO_LEGACY_CONTAINER; }
    if (codec == AV1 && (caps.flags & HAS_AV1) == 0) || (codec == HEVC && (caps.flags & HAS_HEVC) == 0) {
        out.veto |= VETO_CODEC_UNSUPPORTED;
    }
    if codec == AVC && bit_depth >= 10 && (caps.flags & C_HI10P) == 0 {
        out.veto |= VETO_HI10P_NO_HW_DECODE;
    }
    if caps.max_height != 0 && height > caps.max_height { out.veto |= VETO_OVER_RESOLUTION; }
    if signals.identity == 0 { out.veto |= VETO_IDENTITY_AMBIGUOUS; }
    if signals.decoder_fails >= 2 { out.veto |= VETO_OUTCOME_FAILED; }
    if (signals.flags & S_LANG_UNFIT) != 0 { out.veto |= VETO_NO_TARGET_SUB_OR_AUDIO; }

    // ---- picture fit (device-aware) ----
    let display = caps.flags & (HAS_DV | HAS_HDR10);
    var picture: u8 = 0;
    if (hdr & DV) == 0 {
        picture = NAMED_BASE_HDR[((display << 1) | ((hdr >> 1) & 7)) & 31];
    } else {
        // finish() has already inferred the DV profile of unmarked remuxes.
        let profile = NAMED_DV[release.dv_profile & 15];
        out.why = ((profile & 7) as u32) << 7;
        let idx = ((profile >> 2) & 48) | (display >> 1) |
            ((caps.flags & HAS_DV_FEL) >> 2) | ((hdr & HDR10) >> 2);
        picture = NAMED_DV_HDR[idx & 63];
        out.veto |= (picture >> 1) & VETO_DV_EL_UNSUPPORTED;
    }
    let hdr_fit: u64 = picture & 7;

    // ---- audio ----
    let audio = named_audio(release, caps.output);

    // ---- domain block ----
    let curation = (if signals.curation > 3 { 3 } else { signals.curation }) as u64;
    var bits: u64 = 0;
    if anime {
        let tags = release.tags;
        let anti_upscale: u64 = if (tags & TAG_UPSCALE) != 0 { 1 }
            else if height == 2160 && release.source != REMUX && (hdr & (HDR10 | HDR10_PLUS | DV)) == 0 { 2 }
            else { 3 };
        let source: u64 = if (tags & TAG_HARDSUB) != 0 { 0 }
            else if (tags & TAG_HDTV) != 0 { 1 }
            else if (tags & TAG_MINI) != 0 { 2 }
            else if release.source == BLURAY || release.source == REMUX { 5 }
            else if release.source == WEBDL || release.source == WEBRIP { 4 }
            else { 3 };
        let res: u64 = match height { 2160 => 3, 1440 => 3, 1080 => 3, 720 => 2, 480 => 0, _ => 1 };
        var sub_fit: u64 = 3;
        if (tags & TAG_RAW) != 0 { sub_fit = 0; }
        else if room.audio_mode == MODE_DUB {
            if (tags & (TAG_DUB | TAG_DUAL_AUDIO)) != 0 { sub_fit = 5; }
            else if (tags & TAG_MULTI_SUB) != 0 { sub_fit = 2; }
        } else if room.audio_mode == MODE_DUAL {
            if (tags & TAG_DUAL_AUDIO) != 0 { sub_fit = 5; }
            else if (tags & TAG_DUB) != 0 { sub_fit = 4; }
        } else if (tags & (TAG_MULTI_SUB | TAG_DUAL_AUDIO)) != 0 { sub_fit = 4; }
        if sub_fit == 0 { out.veto |= VETO_NO_TARGET_SUB_OR_AUDIO; }
        let revision: u64 = if release.revision >= 4 { 3 } else if release.revision >= 2 { release.revision - 1 } else { 0 };
        bits = (curation << 16) | (anti_upscale << 14) | (source << 11) | (res << 9) |
            (sub_fit << 6) | (((audio >> 11) as u64) << 4) | (revision << 2);
    } else {
        let source: u64 = match release.source {
            REMUX => 5, BLURAY => 4, WEBDL => 4, WEBRIP => 3,
            _ => if (release.tags & TAG_HDTV) != 0 { 1 } else { 2 },
        };
        let upscaled = (release.tags & TAG_UPSCALE) != 0 || (signals.flags & S_SUSPECTED_UPSCALE) != 0;
        let height_fit: u64 = if (out.veto & VETO_OVER_RESOLUTION) != 0 { 0 }
            else if upscaled { 2 }
            else { height_tier(height) };
        let movie_hdr_fit: u64 = if upscaled { 0 } else { hdr_fit };
        bits = (curation << 16) | (height_fit << 13) | (movie_hdr_fit << 10) |
            ((((audio >> 8) & 7) as u64) << 7) | (source << 4);
    }

    // ---- shared bits ----
    let plays: u64 = if signals.plays_ok > 4 { 4 } else { signals.plays_ok };
    let decoder_penalty: u64 = if signals.decoder_fails != 0 { 4 } else { 0 };
    let drop_penalty = (signals.flags & S_HEAVY_DROPS) >> 2;
    let outcome = 8 + plays - decoder_penalty - drop_penalty;
    let lang_fit = (if signals.lang_fit > 3 { 3 } else { signals.lang_fit }) as u64;

    var key: u64 = 0;
    if (signals.flags & S_CACHED) != 0 { key |= 1 << 34; }
    if signals.identity >= 2 { key |= 1 << 33; }
    if (signals.flags & S_PIN) != 0 { key |= 1 << 32; }
    key |= lang_fit << 30;
    key |= bits << 12;
    key |= outcome << 8;
    key |= (if seeders > 127 { 127 } else { seeders }) as u64;
    out.key = key;

    // ---- provenance ----
    var why: u32 = (resolution_class(height) << 1) | (picture & 0x70) | out.why;
    why |= (audio & 63) << 12;
    why |= source_class(release.source, release.tags) << 18;
    why |= ((if signals.curation > 3 { 3 } else { signals.curation }) as u32) << 21;
    why |= ((audio >> 6) & 3) << 23;
    if bit_depth >= 10 { why |= 1 << 25; }
    if (signals.flags & S_CACHED) != 0 { why |= 1 << 26; }
    if signals.plays_ok > 0 && signals.decoder_fails == 0 { why |= 1 << 27; }
    if (release.tags & TAG_DUAL_AUDIO) != 0 { why |= 1 << 28; }
    why |= ((room.domain & 3) as u32) << 30;
    out.why = why;

    // Link may call the block-scale tail; only packed results remain live.
    if anime {
        out.veto |= named_anime_link(size_bytes, caps.max_bitrate, room.duration_secs, signals.flags);
    } else {
        let link = named_movie_link(size_bytes, caps.max_bitrate, room.duration_secs, signals.flags);
        out.key |= ((link & 15) as u64) << 12;
        out.veto |= (link >> 1) & VETO_OVER_LINK;
    }
    return out;
}
