use super::*;

pub(super) fn channel_at(t: &[u8], i: usize) -> u8 {
    let Some(count) = t.get(i..i + 3) else {
        return 0;
    };
    match count {
        [a, b'.', b] if boundary(t, i + 3) || tag(t, i + 3, b"ch") => match (a, b) {
            (b'2', b'0') => STEREO,
            (b'5', b'1') => SURROUND_51,
            (b'7', b'1') => SURROUND_71,
            _ => 0,
        },
        [a, b'c' | b'C', b'h' | b'H'] if boundary(t, i + 3) => match a {
            b'2' => STEREO,
            b'6' => SURROUND_51,
            b'8' => SURROUND_71,
            _ => 0,
        },
        _ => 0,
    }
}

impl Scan {
    // An attached suffix must be a channel count. Reserve separated counts
    // for their own codec so they cannot become a different track's fallback.
    pub(super) fn audio(
        &mut self,
        t: &[u8],
        end: usize,
        codec: u8,
        optical: bool,
        atmos: bool,
    ) -> bool {
        let mut channels = 0;
        if !boundary(t, end) {
            channels = channel_at(t, end);
            if channels == 0 {
                return false;
            }
        } else if end < t.len() {
            let mut next = skip(t, end);
            if matches!(codec, TRUEHD | EAC3)
                && let Some(qualifier) = after(t, next, b"atmos")
            {
                channels = channel_at(t, qualifier);
                if channels == 0 && boundary(t, qualifier) {
                    next = skip(t, qualifier);
                }
            }
            if channels == 0 {
                channels = channel_at(t, next);
            }
            if channels == 0 && next > end {
                channels = match t.get(next) {
                    Some(b'2') if tag(t, next + 1, b" 0") => STEREO,
                    Some(b'5') if tag(t, next + 1, b" 1") => SURROUND_51,
                    Some(b'7') if tag(t, next + 1, b" 1") => SURROUND_71,
                    _ => 0,
                };
            }
            if channels != 0 {
                self.bound = self.bound.max(next + 1);
            }
        }
        if atmos {
            self.atmos = Some(self.atmos.unwrap_or_default().max(channels));
        } else {
            if codec > self.r.audio {
                self.r.audio = codec;
                self.r.channels = channels;
            } else if codec == self.r.audio {
                self.r.channels = self.r.channels.max(channels);
            }
            if (optical && (codec != PCM || channels <= STEREO)) || (codec == AC3 && channels != 0)
            {
                self.r.flags |= OPTICAL_COMPAT;
            }
        }
        true
    }

    fn aliases(
        &mut self,
        t: &[u8],
        i: usize,
        patterns: &[&[u8]],
        codec: u8,
        optical: bool,
    ) -> bool {
        patterns.iter().any(|pattern| {
            after(t, i, pattern).is_some_and(|end| self.audio(t, end, codec, optical, false))
        })
    }

    fn dts(&mut self, t: &[u8], end: usize) {
        if let Some(hd) = after(t, end, b"hd").or_else(|| after(t, end, b" hd"))
            && self.aliases(t, hd, &[b" ma", b"ma", b" hra", b"hra", b""], DTS_HD, false)
        {
            return;
        }
        if !self.aliases(t, end, &[b" ma", b" x", b"x"], DTS_HD, false) {
            self.audio(t, end, DTS, true, false);
        }
    }

    pub(super) fn audio_alias(&mut self, t: &[u8], w: Word) {
        let i = w.start;
        let second = t.get(i + 1).map(u8::to_ascii_lowercase);
        match (t[i].to_ascii_lowercase(), second) {
            (b'a', Some(b't')) => {
                if let Some(end) = after(t, i, b"atmos") {
                    self.audio(t, end, TRUEHD, false, true);
                }
            }
            (b'a', Some(b'c')) if !follows(t, i, b"e") => {
                self.aliases(t, i, &[b"ac3", b"ac 3"], AC3, true);
            }
            (b'a', Some(b'a')) => {
                self.aliases(t, i, &[b"aac"], AAC, false);
            }
            (b'd', Some(b'o')) if w.end - i == 5 && tag(t, i, b"dolby") => {
                if tag(t, w.end, b" vision") {
                    self.r.hdr |= DV;
                } else if let Some(end) = after(t, w.end, b" digital")
                    && !self.aliases(t, end, &[b" plus", b"+", b" +"], EAC3, false)
                {
                    self.audio(t, end, AC3, true, false);
                }
            }
            (b'd', Some(b't')) => {
                if let Some(end) = after(t, i, b"dts") {
                    self.dts(t, end);
                }
            }
            (b'd', Some(b'd')) => {
                if !self.aliases(t, i + 2, &[b"p", b"pa", b"+"], EAC3, false) {
                    self.audio(t, i + 2, AC3, false, false);
                }
            }
            (b'e', _) => {
                self.aliases(t, i, &[b"e ac3", b"e ac 3", b"eac3"], EAC3, false);
            }
            (b'f', _) if self.aliases(t, i, &[b"flac"], PCM, false) => self.r.tags |= TAG_FLAC,
            (b'l', _) => {
                self.aliases(t, i, &[b"lpcm"], PCM, true);
            }
            (b'p', _) => {
                self.aliases(t, i, &[b"pcm"], PCM, true);
            }
            (b't', _) => {
                self.aliases(t, i, &[b"truehd"], TRUEHD, false);
            }
            _ => {}
        }
    }
}
