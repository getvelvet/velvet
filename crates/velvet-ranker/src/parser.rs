//! Two-stage ASCII scanner. Establish where the title ends before interpreting
//! ambiguous words such as CAM, then merge filename and label evidence.
use crate::{KernelRelease, codes::*, pixel_dimension_height};
mod tables;
mod tracks;
use tables::{
    ASCII, Action, BRACKET, DIGIT, KIND_ATTACHED, KIND_AUDIO, KIND_CHANNELS, KIND_CODEC, KIND_HINT,
    KIND_LAYER, KIND_RANGE, KIND_RASTER, KIND_RELEASE_TAG, KIND_REVISION, KIND_SOURCE, KIND_TAG,
    KIND_UNIT, SEPARATOR, WORD, action,
};
use tracks::channel_at;

#[derive(Default, Clone, Copy)]
struct Word {
    start: usize,
    end: usize,
    key: u64,
    action: Action,
    digits: bool,
}

#[inline]
fn read_word(t: &[u8], start: usize) -> Word {
    let mut key = 0;
    let mut flags = 0;
    let mut end = start;
    for &byte in &t[start..] {
        let info = ASCII[byte as usize];
        if info & WORD == 0 {
            break;
        }
        key = key << 8 | u64::from(info as u8);
        flags |= info;
        end += 1;
    }
    let act = if end - start > 8 {
        key = 0;
        Action::UNKNOWN
    } else {
        action(key)
    };
    Word {
        start,
        end,
        key,
        action: act,
        digits: flags & DIGIT != 0,
    }
}

#[inline]
fn boundary(t: &[u8], i: usize) -> bool {
    t.get(i).is_none_or(|&c| ASCII[c as usize] & WORD == 0)
}

#[inline]
fn skip(t: &[u8], mut i: usize) -> usize {
    while i < t.len() && ASCII[t[i] as usize] & SEPARATOR != 0 {
        i += 1;
    }
    i
}

// A space in a pattern consumes one or more release separators.
#[inline]
fn after(t: &[u8], mut i: usize, pattern: &[u8]) -> Option<usize> {
    for &c in pattern {
        if c == b' ' {
            let next = skip(t, i);
            if next == i {
                return None;
            }
            i = next;
        } else {
            if ASCII[*t.get(i)? as usize] as u8 != c {
                return None;
            }
            i += 1;
        }
    }
    Some(i)
}

#[inline]
fn tag(t: &[u8], i: usize, pattern: &[u8]) -> bool {
    after(t, i, pattern).is_some_and(|end| boundary(t, end))
}

fn follows(t: &[u8], i: usize, pattern: &[u8]) -> bool {
    let Some(start) = i.checked_sub(pattern.len() + 1) else {
        return false;
    };
    (start == 0 || boundary(t, start - 1)) && tag(t, start, pattern)
}

fn digit_end(t: &[u8], mut i: usize) -> usize {
    while t.get(i).is_some_and(|&c| ASCII[c as usize] & DIGIT != 0) {
        i += 1
    }
    i
}

fn revision(c: u8) -> u8 {
    if matches!(c, b'2'..=b'9') {
        c - b'0'
    } else {
        0
    }
}

// A bare SxxExx establishes identity. Revisions 2..9 also need independent
// technical evidence before affecting rank.
fn episode(t: &[u8], w: Word) -> u8 {
    let e = digit_end(t, w.start + 1);
    if e == w.start + 1 || e >= w.end || !t[e].eq_ignore_ascii_case(&b'e') {
        return 0;
    }
    let end = digit_end(t, e + 1);
    if end == e + 1 {
        return 0;
    }
    if end == w.end {
        return 1;
    }
    if end + 2 == w.end && t[end].eq_ignore_ascii_case(&b'v') {
        return revision(t[end + 1]);
    }
    0
}

fn fused_raster(key: u64) -> u16 {
    const BD: u64 = u16::from_be_bytes(*b"bd") as u64;
    let raster = if key >> 40 == BD {
        key & 0xffffffffff
    } else if key >> 32 == BD {
        key & 0xffffffff
    } else {
        return 0;
    };
    action(raster).raster_height()
}

fn compound_source(t: &[u8], w: Word) -> u8 {
    if w.action.kind() == KIND_SOURCE {
        return w.action.payload() as u8;
    }
    match w.action {
        Action::DISC_3D => BLURAY,
        Action::WEB if tag(t, w.end, b" rip") => WEBRIP,
        Action::WEB if tag(t, w.end, b" dl") => WEBDL,
        Action::BLU if tag(t, w.end, b" ray") || tag(t, w.end, b" ray3d") => BLURAY,
        Action::BR | Action::DISC if tag(t, w.end, b" rip") => BLURAY,
        Action::UNKNOWN if fused_raster(w.key) != 0 => BLURAY,
        _ => 0,
    }
}

fn separated_codec(t: &[u8], end: usize) -> u8 {
    if tag(t, end, b" 265") {
        HEVC
    } else if tag(t, end, b" 264") {
        AVC
    } else {
        0
    }
}

#[derive(Default)]
struct Prefix {
    suffix: usize,
    cam_floor: usize,
    revision: u8,
    resume: usize,
    replay: [Word; 2],
    count: usize,
}

impl Prefix {
    // A source/correction marker may immediately precede the technical suffix
    // in a yearless release, but never cross a year or episode.
    fn includes(&self, t: &[u8], start: usize, end: usize) -> bool {
        start >= self.suffix
            || (start != 0
                && self.cam_floor == 0
                && end <= self.suffix
                && skip(t, end) == self.suffix)
    }
}

fn prefix(t: &[u8]) -> Prefix {
    let mut p = Prefix::default();
    let mut seen = false;
    let mut codec = t.len();
    let mut group = t.len();
    let mut close = 0;
    let mut i = 0;
    while i < t.len() {
        let info = ASCII[t[i] as usize];
        if info & WORD == 0 {
            if info & BRACKET != 0 {
                let c = t[i];
                if c == b'[' || c == b'(' {
                    group = i + 1;
                    close = if c == b'[' { b']' } else { b')' };
                } else {
                    group = t.len();
                }
            }
            i += 1;
            continue;
        }
        let w = read_word(t, i);
        let first = info as u8;
        let year = seen
            && matches!(w.key >> 16, 0x3138 | 0x3139 | 0x3230) // 18xx, 19xx, 20xx
            && ((w.key >> 8) as u8).is_ascii_digit()
            && (w.key as u8).is_ascii_digit();
        let ep = if first == b's' && w.digits {
            episode(t, w)
        } else {
            0
        };
        p.resume = w.end + 1;
        if year || ep != 0 {
            p.suffix = i;
            p.cam_floor = i;
            if ep > 1 {
                p.revision = ep;
            }
            break;
        }
        if w.digits
            || !w.action.is_unknown()
            || (w.key == 0 && matches!(first, b'd' | b'h' | b'm' | b'u'))
        {
            // Replay the common short prefix without lexing it twice. Longer
            // prefixes fall back to one linear rescan with the known boundary.
            if p.count < 2 && w.end <= 255 {
                p.replay[p.count] = w;
                p.count += 1;
            } else {
                p.count = 3;
            }
            if codec == t.len()
                && (w.action.kind() == KIND_CODEC
                    || (matches!(w.action, Action::H | Action::X)
                        && separated_codec(t, w.end) != 0))
            {
                codec = i;
            }
            if w.action.is_raster() || (matches!(first, b'b' | b'w') && compound_source(t, w) != 0)
            {
                p.suffix = codec.min(i);
                if group < p.suffix
                    && t[w.end..]
                        .iter()
                        .find(|&&b| ASCII[b as usize] & BRACKET != 0)
                        == Some(&close)
                {
                    p.suffix = group;
                }
                break;
            }
        }
        i = w.end;
        seen = true;
    }
    if p.count > 2 {
        p.count = 0;
        p.resume = 0;
        p.revision = 0;
    }
    p
}

fn profile_group(t: &[u8], start: usize, end: usize) -> bool {
    if start == 0
        || t[start - 1] != b'-'
        || follows(t, start, b"dv")
        || follows(t, start, b"dovi")
        || follows(t, start, b"p7")
        || follows(t, start, b"dv7")
    {
        return false;
    }
    if tag(t, end, b".mkv") || tag(t, end, b".mp4") || tag(t, end, b".m2ts") || tag(t, end, b".ts")
    {
        return true;
    }
    let mut i = end;
    while matches!(t.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    i == t.len()
        || matches!(t[i], b'\n' | b'\r')
        || (i > end && matches!(t[i], 128..=255 | b'|' | b'['))
}

fn raw_group(t: &[u8], w: Word) -> bool {
    let i = w.start;
    i >= 2
        && t[i - 1] == b'-'
        && t[i - 2].is_ascii_alphanumeric()
        && !follows(t, i, b"erai")
        && !follows(t, i, b"tsundere")
        && (profile_group(t, i, w.end) || matches!(t.get(w.end), Some(b']' | b')')))
}

fn numbered_profile(t: &[u8], w: Word) -> u8 {
    let mut end = w.end;
    if end - w.start == b"profile".len() {
        end = skip(t, end);
        if end == w.end || end == t.len() || !boundary(t, end + 1) {
            return 0;
        }
        end += 1;
    }
    let d = t[end - 1];
    if !matches!(d, b'5' | b'7' | b'8') {
        return 0;
    }
    if d == b'8'
        && t.get(end) == Some(&b'.')
        && matches!(t.get(end + 1), Some(b'1' | b'4'))
        && boundary(t, end + 2)
    {
        end += 2;
    }
    if t.get(end) == Some(&b'.')
        && t.get(end + 1)
            .is_some_and(|&c| ASCII[c as usize] & DIGIT != 0)
    {
        if !read_word(t, end + 1).action.is_raster()
            && !tag(t, end + 1, b"4k")
            && !tag(t, end + 1, b"10bit")
            && !tag(t, end + 1, b"8bit")
        {
            return 0;
        }
    } else if profile_group(t, w.start, end) {
        return 0;
    }
    d - b'0'
}

fn priority(profile: u8) -> u8 {
    match profile {
        FEL => 6,
        MEL => 5,
        PROFILE_7 => 4,
        PROFILE_8 => 3,
        PROFILE_5 => 2,
        HYBRID => 1,
        _ => 0,
    }
}

fn stereo_suffix(t: &[u8], end: usize, explicit: bool) -> bool {
    tag(t, end, b" sbs")
        || tag(t, end, b" ou")
        || tag(t, end, b" tab")
        || (explicit
            && (tag(t, end, b" hou") || tag(t, end, b" mvc") || tag(t, end, b" over under")))
}

#[derive(Default)]
struct Scan {
    r: KernelRelease,
    raster: u16,
    bound: usize,
    loose: u8,
    atmos: Option<u8>,
    revision: u8,
}

impl Scan {
    fn uncommon(&mut self, t: &[u8], w: Word, release: bool) {
        let i = w.start;
        let end = w.end;
        let first = t[i].to_ascii_lowercase();
        if w.key == 0 {
            match first {
                b'a' if tag(t, i, b"aiupscale") || tag(t, i, b"aiupscaled") => {
                    self.r.tags |= TAG_UPSCALE
                }
                b'd' if release && tag(t, i, b"dolbyvision") => {
                    self.r.hdr |= DV;
                }
                b'd' if tag(t, i, b"dualaudio") => self.r.tags |= TAG_DUAL_AUDIO,
                b'h' if release && tag(t, i, b"hdr10plus") => {
                    self.r.hdr |= HDR10_PLUS;
                }
                b'h' if tag(t, i, b"hardsubbed") => self.r.tags |= TAG_HARDSUB,
                b'm' if tag(t, i, b"multisubs") => self.r.tags |= TAG_MULTI_SUB,
                b'u' if tag(t, i, b"upscaling") => self.r.tags |= TAG_UPSCALE,
                _ => {}
            }
        } else if w.key == u64::from(u16::from_be_bytes(*b"ai"))
            && release
            && (tag(t, end, b" enhance") || tag(t, end, b" enhanced"))
        {
            self.r.tags |= TAG_UPSCALE;
        }
        if !w.digits {
            return;
        }
        match first {
            b'0'..=b'9' if end == i + 1 && i >= self.bound => {
                self.loose = self.loose.max(channel_at(t, i))
            }
            b'0'..=b'9' => {
                if end >= i + 3
                    && t[end - 2].eq_ignore_ascii_case(&b'v')
                    && digit_end(t, i) == end - 2
                {
                    self.r.revision = self.r.revision.max(revision(t[end - 1]));
                }
            }
            b'b' => {
                let height = fused_raster(w.key);
                if height != 0 {
                    self.raster = self.raster.max(height);
                    self.r.source = self.r.source.max(BLURAY);
                }
            }
            b's' if release => {
                let ep = episode(t, w);
                if ep > 1 {
                    self.revision = self.revision.max(ep);
                }
            }
            _ if release => self.audio_alias(t, w),
            _ => {}
        }
    }

    fn reduce(&mut self, t: &[u8], w: Word, p: &Prefix) {
        let i = w.start;
        let release = i >= p.suffix;
        if w.action.is_unknown() {
            self.uncommon(t, w, release);
            return;
        }
        let end = w.end;
        let payload = w.action.payload();
        match w.action.kind() {
            KIND_RASTER => {
                self.raster = self.raster.max(payload);
                if payload == 2160 && tag(t, end, b"-up") {
                    self.r.tags |= TAG_UPSCALE;
                }
            }
            KIND_HINT if release => {
                self.r.height = self.r.height.max(payload);
                if payload == 2160 && tag(t, end, b"-up") {
                    self.r.tags |= TAG_UPSCALE;
                }
            }
            KIND_CODEC if release => self.r.codec = self.r.codec.max(payload as u8),
            KIND_RANGE if release => self.r.hdr |= payload as u8,
            KIND_TAG => self.r.tags |= payload,
            KIND_RELEASE_TAG if release => self.r.tags |= payload,
            KIND_SOURCE => self.r.source = self.r.source.max(payload as u8),
            KIND_CHANNELS if i >= self.bound => self.loose = self.loose.max(payload as u8),
            KIND_REVISION => self.r.revision = self.r.revision.max(payload as u8),
            KIND_AUDIO if release && (payload as u8 != AC3 || !follows(t, i, b"e")) => {
                let code = payload as u8;
                self.audio(t, end, code, matches!(code, AC3 | PCM), false);
            }
            KIND_ATTACHED if release => {
                self.audio(t, end - 1, payload as u8, false, false);
            }
            KIND_LAYER => {
                let code = payload as u8;
                let r = &mut self.r;
                let metadata = self.raster != 0
                    || r.height != 0
                    || r.source != 0
                    || r.codec != 0
                    || r.hdr != 0;
                if metadata && priority(code) > priority(r.dv_profile) && !profile_group(t, i, end)
                {
                    r.dv_profile = code;
                }
            }
            KIND_UNIT => {
                let suffix = || p.includes(t, i, end);
                let r = &mut self.r;
                let video = self.raster != 0 || r.height != 0 || r.source != 0 || r.codec != 0;
                let metadata = video || r.hdr != 0;
                match w.action {
                    Action::HDR10_WORD if release => {
                        r.hdr |= if tag(t, end, b"+") { HDR10_PLUS } else { HDR10 }
                    }
                    Action::DISC_3D => {
                        r.source = r.source.max(BLURAY);
                        r.flags |= STEREOSCOPIC;
                    }
                    Action::WEB | Action::DISC | Action::BR | Action::BLU => {
                        let mut source = compound_source(t, w);
                        if source == 0 && matches!(w.action, Action::WEB | Action::DISC) && suffix()
                        {
                            source = if w.action == Action::WEB {
                                WEBDL
                            } else {
                                BLURAY
                            };
                        }
                        if w.action == Action::BLU && tag(t, end, b" ray3d") {
                            r.flags |= STEREOSCOPIC;
                        }
                        r.source = r.source.max(source);
                    }
                    Action::CAM if i >= p.cam_floor => r.source = CAM,
                    Action::HD_CAM | Action::HQ_CAM
                        if i >= p.cam_floor
                            && (tag(t, end, b" cam")
                                || (w.action == Action::HD_CAM
                                    && (tag(t, end, b" ts") || tag(t, end, b" tc")))) =>
                    {
                        r.source = CAM
                    }
                    Action::AMBIGUOUS_CAM if suffix() => r.source = CAM,
                    Action::REMUX_WORD if suffix() => r.source = r.source.max(REMUX),
                    Action::STEREO_TAG => r.flags |= STEREOSCOPIC,
                    Action::STEREO_3D if video || stereo_suffix(t, end, true) => {
                        r.flags |= STEREOSCOPIC
                    }
                    Action::STEREO_VIDEO if video => r.flags |= STEREOSCOPIC,
                    Action::STEREO_PREFIX if stereo_suffix(t, end, false) => {
                        r.flags |= STEREOSCOPIC
                    }
                    Action::OVER if video && tag(t, end, b" under") => r.flags |= STEREOSCOPIC,
                    Action::SBS if tag(t, end, b" 3d") => r.flags |= STEREOSCOPIC,
                    Action::SBS if video => r.flags |= PENDING_SBS,
                    Action::DEPTH => {
                        let bit = skip(t, i + 2);
                        if tag(t, bit, b"bit") && p.includes(t, i, bit + 3) {
                            r.bit_depth = r.bit_depth.max(if t[i + 1] == b'0' { 10 } else { 12 });
                        }
                    }
                    Action::HI10 if suffix() => {
                        r.bit_depth = r.bit_depth.max(10);
                        if r.codec == 0 {
                            r.codec = AVC;
                        }
                    }
                    Action::H | Action::X => {
                        let code = if release { separated_codec(t, end) } else { 0 };
                        if code > r.codec {
                            r.codec = code;
                        } else if w.action == Action::H && stereo_suffix(t, end, false) {
                            r.flags |= STEREOSCOPIC;
                        }
                    }
                    Action::PROFILE | Action::DV_NUMBER
                        if release && (metadata || w.action == Action::DV_NUMBER) =>
                    {
                        let code = numbered_profile(t, w);
                        if code != 0 && w.action == Action::DV_NUMBER {
                            r.hdr |= DV;
                        }
                        if priority(code) > priority(r.dv_profile) {
                            r.dv_profile = code;
                        }
                    }
                    Action::DUAL if metadata || tag(t, end, b" audio") => r.tags |= TAG_DUAL_AUDIO,
                    Action::MULTI
                        if tag(t, end, b" sub")
                            || tag(t, end, b" subs")
                            || tag(t, end, b" subtitles") =>
                    {
                        r.tags |= TAG_MULTI_SUB
                    }
                    Action::MULTIPLE if tag(t, end, b" subtitle") || tag(t, end, b" subtitles") => {
                        r.tags |= TAG_MULTI_SUB
                    }
                    Action::HC if metadata => r.tags |= TAG_HARDSUB,
                    Action::MINI if metadata => r.tags |= TAG_MINI,
                    Action::RAW if metadata && release => r.tags |= TAG_RAW,
                    Action::RAWS if raw_group(t, w) => r.tags |= TAG_RAW,
                    Action::REPACK if suffix() => r.revision = r.revision.max(2),
                    Action::ATMOS if release => {
                        self.audio(t, end, TRUEHD, false, true);
                    }
                    Action::FLAC if release => {
                        self.audio(t, end, PCM, false, false);
                        self.r.tags |= TAG_FLAC;
                    }
                    Action::ALIAS if release => self.audio_alias(t, w),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn scan(input: &str) -> KernelRelease {
    let trimmed = input.trim_end_matches([' ', '\t', '\r', '\n']).as_bytes();
    let t = if trimmed.len() >= 3 && trimmed[trimmed.len() - 3..].eq_ignore_ascii_case(b".ts") {
        &trimmed[..trimmed.len() - 3]
    } else {
        input.as_bytes()
    };
    let p = prefix(t);
    let mut s = Scan {
        revision: p.revision,
        ..Scan::default()
    };
    for &w in &p.replay[..p.count] {
        s.reduce(t, w, &p);
    }
    let mut i = p.resume;
    while i < t.len() {
        if ASCII[t[i] as usize] & WORD != 0 {
            let w = read_word(t, i);
            s.reduce(t, w, &p);
            i = w.end;
        }
        i += 1;
    }
    let mut r = s.r;
    if r.audio == 0
        && let Some(channels) = s.atmos
    {
        r.audio = TRUEHD;
        r.channels = channels;
    }
    if r.channels == 0 {
        r.channels = s.loose;
    }
    if s.raster != 0 {
        r.height = s.raster;
    } else if r.height != 0 {
        r.tags |= TAG_HEIGHT_HINT;
    }
    if r.source != 0
        || r.codec != 0
        || r.audio != 0
        || r.hdr != 0
        || r.tags & (TAG_MULTI_SUB | TAG_HARDSUB | TAG_DUB | TAG_DUAL_AUDIO | TAG_HDTV) != 0
    {
        r.revision = r.revision.max(s.revision);
    }
    if matches!(r.source, WEBDL | WEBRIP) {
        r.flags &= !PENDING_SBS;
    }
    r
}

impl KernelRelease {
    fn merge(&mut self, label: Self) {
        if self.height == 0
            || (self.tags & TAG_HEIGHT_HINT != 0
                && label.height != 0
                && label.tags & TAG_HEIGHT_HINT == 0)
        {
            self.height = label.height;
            self.tags = (self.tags & !TAG_HEIGHT_HINT) | (label.tags & TAG_HEIGHT_HINT);
        }
        if self.codec == 0 {
            self.codec = label.codec;
        }
        if self.channels == 0 && (self.audio == 0 || label.audio == 0 || self.audio == label.audio)
        {
            self.channels = label.channels;
        }
        if self.audio == 0 {
            self.audio = label.audio;
        }
        self.flags |= label.flags;
        self.tags |= label.tags & !TAG_HEIGHT_HINT;
        self.bit_depth = self.bit_depth.max(label.bit_depth);
        self.revision = self.revision.max(label.revision);
        self.hdr |= label.hdr;
        if label.source == CAM || self.source == 0 {
            self.source = label.source;
        }
        if self.dv_profile == 0
            || (self.dv_profile == HYBRID && priority(label.dv_profile) > priority(HYBRID))
            || (self.dv_profile == PROFILE_7 && matches!(label.dv_profile, FEL | MEL))
        {
            self.dv_profile = label.dv_profile;
        }
    }

    pub(crate) fn parse(title: &str, filename: Option<&str>) -> Self {
        let file = filename.unwrap_or_default();
        let base = file.rsplit(['/', '\\']).next().unwrap_or_default();
        let mut r = scan(if file.is_empty() { title } else { base });
        if !file.is_empty() && title != file {
            r.merge(scan(title));
        }
        if r.height == 0 || r.tags & TAG_HEIGHT_HINT != 0 {
            r.height = pixel_dimension_height(base)
                .or_else(|| {
                    if title == file {
                        None
                    } else {
                        pixel_dimension_height(title)
                    }
                })
                .unwrap_or(r.height);
        }
        r.tags &= !TAG_HEIGHT_HINT;
        if r.flags & PENDING_SBS != 0 && !matches!(r.source, WEBDL | WEBRIP) {
            r.flags |= STEREOSCOPIC;
        }
        r.flags &= !PENDING_SBS;
        if r.tags & (TAG_MULTI_SUB | TAG_HARDSUB) != 0 {
            r.tags &= !TAG_RAW;
        }
        if r.audio == PCM && r.channels > STEREO {
            r.flags &= !OPTICAL_COMPAT;
        }
        let hdr = r.hdr;
        if hdr & DV != 0 {
            r.hdr = if hdr & (HDR10 | HDR10_PLUS) != 0 {
                DV_HDR10
            } else {
                DV
            };
            if r.dv_profile == 0 && r.source == REMUX {
                r.dv_profile = LIKELY_PROFILE_7;
            }
        } else {
            r.dv_profile = 0;
            r.hdr = if hdr & HDR10_PLUS != 0 {
                HDR10_PLUS
            } else if hdr & HDR10 != 0 {
                HDR10
            } else if hdr & HLG != 0 {
                HLG
            } else {
                SDR
            };
        }
        r
    }
}
