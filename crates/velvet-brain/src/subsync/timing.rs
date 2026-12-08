//! Cue timings of text subtitles (SubRip, WebVTT, ASS/SSA): read them, and rewrite them through
//! an alignment [`Model`]. Line endings, cue text, styling, ids and VTT cue settings are kept
//! byte for byte; only the timestamps change.

use super::align::{MAX_CUES, Model};

/// The subtitle formats the brain serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubFormat {
    Srt,
    Vtt,
    Ass,
}

impl SubFormat {
    /// From the served MIME type (`application/x-subrip`, `text/vtt`, `text/x-ssa`).
    pub fn from_mime(mime: &str) -> Option<Self> {
        let base = mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match base.as_str() {
            "application/x-subrip" | "text/srt" => Some(Self::Srt),
            "text/vtt" => Some(Self::Vtt),
            "text/x-ssa" | "text/x-ass" => Some(Self::Ass),
            _ => None,
        }
    }
}

/// `(start_ms, end_ms)` of every cue, in file order, capped at [`MAX_CUES`].
pub fn cue_spans(text: &str, format: SubFormat) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    match format {
        SubFormat::Srt | SubFormat::Vtt => {
            for line in text.lines() {
                if let Some((start, end, _, _)) = arrow_line(line) {
                    out.push((start, end));
                    if out.len() >= MAX_CUES {
                        break;
                    }
                }
            }
        }
        SubFormat::Ass => {
            let mut fields = AssFields::default();
            for line in text.lines() {
                if let Some(span) = fields.observe(line).and_then(|d| d.span()) {
                    out.push(span);
                    if out.len() >= MAX_CUES {
                        break;
                    }
                }
            }
        }
    }
    out
}

/// Rewrite every cue timing through `model`. A start that would land before zero is clamped to
/// zero and an end is never earlier than its start, so no cue is reordered or inverted.
pub fn retime(text: &str, format: SubFormat, model: &Model) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut fields = AssFields::default();
    for raw in text.split_inclusive('\n') {
        let (line, ending) = split_ending(raw);
        match format {
            SubFormat::Srt | SubFormat::Vtt => match arrow_line(line) {
                Some((start, end, middle, tail)) => {
                    let (s, e) = map_span(model, start, end);
                    let sep = if format == SubFormat::Srt { b',' } else { b'.' };
                    let indent = line.trim_start_matches([' ', '\t']);
                    out.push_str(&line[..line.len() - indent.len()]);
                    push_hmsf(&mut out, s, sep);
                    out.push_str(middle);
                    push_hmsf(&mut out, e, sep);
                    out.push_str(tail);
                }
                // WebVTT karaoke timestamps (`<00:01:02.345>`) inside cue text move too.
                None if format == SubFormat::Vtt && line.contains('<') => {
                    retime_inline_vtt(&mut out, line, model);
                }
                None => out.push_str(line),
            },
            SubFormat::Ass => match fields.observe(line) {
                Some(dialogue) => match dialogue.span() {
                    Some((start, end)) => {
                        let (s, e) = map_span(model, start, end);
                        dialogue.rewrite(&mut out, s, e);
                    }
                    None => out.push_str(line),
                },
                None => out.push_str(line),
            },
        }
        out.push_str(ending);
    }
    out
}

/// ASS override tags whose timing is relative to the line (`\k` karaoke, `\t` transforms,
/// `\move`, `\fad`/`\fade`). A pure offset keeps them right; a frame-rate conversion would
/// leave them running at the old rate, so such files only ever get offsets.
pub fn has_timed_overrides(text: &str, format: SubFormat) -> bool {
    format == SubFormat::Ass
        && text.split('\\').skip(1).any(|tail| {
            tail.starts_with(['k', 'K'])
                || tail.starts_with("t(")
                || tail.starts_with("move(")
                || tail.starts_with("fad")
        })
}

/// Rewrite every `<timestamp>` tag in a WebVTT cue text line; other tags stay verbatim.
fn retime_inline_vtt(out: &mut String, line: &str, model: &Model) {
    let mut rest = line;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let tail = &rest[open..];
        let Some(close) = tail.find('>') else {
            out.push_str(tail);
            return;
        };
        let inner = &tail[1..close];
        match parse_hmsf(inner).filter(|_| inner.contains(':') && inner.contains('.')) {
            Some(t) => {
                out.push('<');
                push_hmsf(out, model.apply(t), b'.');
                out.push('>');
            }
            None => out.push_str(&tail[..=close]),
        }
        rest = &tail[close + 1..];
    }
    out.push_str(rest);
}

fn map_span(model: &Model, start: i64, end: i64) -> (i64, i64) {
    let s = model.apply(start);
    let e = model.apply(end).max(s);
    (s, e)
}

fn split_ending(raw: &str) -> (&str, &str) {
    if let Some(stripped) = raw.strip_suffix("\r\n") {
        (stripped, "\r\n")
    } else if let Some(stripped) = raw.strip_suffix('\n') {
        (stripped, "\n")
    } else {
        (raw, "")
    }
}

/// A SubRip/WebVTT timing line: `start --> end[ settings]`. Returns both times, the exact text
/// between the two timestamps (` --> `) and everything after the end timestamp.
fn arrow_line(line: &str) -> Option<(i64, i64, &str, &str)> {
    // The usual SubRip/WebVTT grammar uses fixed-width ASCII clocks. Keep
    // the flexible parser for indent, Unicode whitespace and shorter clocks.
    let bytes = line.as_bytes();
    if bytes.get(12..17) == Some(b" --> ")
        && matches!(bytes.get(29), None | Some(b' ' | b'\t'))
        && let Some((start, end)) = bytes
            .get(..29)
            .and_then(|b| Some((fixed_hmsf(&b[..12])?, fixed_hmsf(&b[17..])?)))
    {
        // Both clocks and the literal arrow were checked as ASCII.
        return Some((start, end, &line[12..17], &line[29..]));
    }
    let arrow = line.find("-->")?;
    let left = line[..arrow].trim_end();
    let start_tok = left.trim_start();
    let start_from = line.len() - line.trim_start().len();
    let after = &line[arrow + 3..];
    let lead = after.len() - after.trim_start().len();
    let rest = &after[lead..];
    let end_len = rest.find([' ', '\t']).unwrap_or(rest.len());
    let end_tok = &rest[..end_len];
    let start = parse_hmsf(start_tok)?;
    let end = parse_hmsf(end_tok)?;
    let middle_start = start_from + start_tok.len();
    let middle_end = arrow + 3 + lead;
    Some((
        start,
        end,
        &line[middle_start..middle_end],
        &rest[end_len..],
    ))
}

fn fixed_hmsf(bytes: &[u8]) -> Option<i64> {
    let [h0, h1, b':', m0, m1, b':', s0, s1, b',' | b'.', f0, f1, f2] = *bytes else {
        return None;
    };
    let d = |n: u8| n.wrapping_sub(b'0');
    let [h0, h1, m0, m1, s0, s1, f0, f1, f2] = [h0, h1, m0, m1, s0, s1, f0, f1, f2].map(d);
    if h0 > 9 || h1 > 9 || m0 > 5 || m1 > 9 || s0 > 5 || s1 > 9 || f0 > 9 || f1 > 9 || f2 > 9 {
        return None;
    }
    let pair = |a, b| 10 * i64::from(a) + i64::from(b);
    Some(
        ((pair(h0, h1) * 60 + pair(m0, m1)) * 60 + pair(s0, s1)) * 1000
            + 100 * i64::from(f0)
            + pair(f1, f2),
    )
}

/// `[H+:]MM:SS[,.]f{1,3}` (or without a fraction) to milliseconds.
fn parse_hmsf(token: &str) -> Option<i64> {
    if let Some(ms) = fixed_hmsf(token.as_bytes()) {
        return Some(ms);
    }
    let (clock, frac) = match token.find([',', '.']) {
        Some(i) => (&token[..i], Some(&token[i + 1..])),
        None => (token, None),
    };
    let (first, rest) = clock.split_once(':')?;
    let (h, m, s) = match rest.split_once(':') {
        Some((m, s)) => (number(first, 4)?, m, s),
        None => (0, first, rest),
    };
    clock_ms(h, m, s, 2, frac)
}

/// ASS `H:MM:SS.cc` (centiseconds) to milliseconds.
fn parse_ass_time(token: &str) -> Option<i64> {
    let token = token.trim();
    if let [h, b':', m0, m1, b':', s0, s1, b'.', f0, f1] = *token.as_bytes() {
        let d = |n: u8| n.wrapping_sub(b'0');
        let [h, m0, m1, s0, s1, f0, f1] = [h, m0, m1, s0, s1, f0, f1].map(d);
        if h <= 9 && m0 <= 5 && m1 <= 9 && s0 <= 5 && s1 <= 9 && f0 <= 9 && f1 <= 9 {
            let pair = |a, b| 10 * i64::from(a) + i64::from(b);
            return Some(
                ((i64::from(h) * 60 + pair(m0, m1)) * 60 + pair(s0, s1)) * 1000 + 10 * pair(f0, f1),
            );
        }
    }
    let (clock, frac) = token.split_once('.')?;
    let (h, rest) = clock.split_once(':')?;
    let (m, s) = rest.split_once(':')?;
    clock_ms(number(h, 3)?, m, s, 3, Some(frac))
}

fn clock_ms(h: i64, m: &str, s: &str, width: usize, frac: Option<&str>) -> Option<i64> {
    let (m, s) = (number(m, width)?, number(s, width)?);
    if m >= 60 || s >= 60 {
        return None;
    }
    let ms = match frac {
        None => 0,
        Some(f) => match f.len() {
            1 => number(f, 1)? * 100,
            2 => number(f, 2)? * 10,
            3 => number(f, 3)?,
            _ => return None,
        },
    };
    Some(((h * 60 + m) * 60 + s) * 1000 + ms)
}

fn number(token: &str, max_len: usize) -> Option<i64> {
    if token.is_empty() || token.len() > max_len {
        return None;
    }
    let mut value = 0;
    for b in token.bytes() {
        let d = b.wrapping_sub(b'0');
        if d > 9 {
            return None;
        }
        value = value * 10 + i64::from(d);
    }
    Some(value)
}

fn push_hmsf(out: &mut String, ms: i64, sep: u8) {
    push_clock(out, ms.max(0) as u64, 1000, 2, sep);
}

fn push_ass(out: &mut String, ms: i64) {
    let cs = (ms.max(0) + 5) / 10;
    if cs < 0 {
        // Keep the signed formatting for a saturated (out-of-range) model.
        use std::fmt::Write;
        let (h, rem) = (cs / 360_000, cs % 360_000);
        let (m, rem) = (rem / 6_000, rem % 6_000);
        let (s, c) = (rem / 100, rem % 100);
        write!(out, "{h}:{m:02}:{s:02}.{c:02}").expect("format into String");
    } else {
        push_clock(out, cs as u64, 100, 1, b'.');
    }
}

#[inline]
fn push_clock(out: &mut String, time: u64, units: u64, hour_width: usize, sep: u8) {
    let seconds = time / units;
    let mut hour = seconds / 3600;
    let minute = seconds / 60 % 60;
    let second = seconds % 60;
    let frac = time % units;
    let digit = |n| b'0' + n as u8;
    assert!(sep.is_ascii() && matches!(units, 100 | 1000));
    // Hours can grow past the input format's nominal width after retiming.
    let mut buf = [b'0'; 25];
    let base = 15;
    let mut start = base;
    loop {
        start -= 1;
        buf[start] = digit(hour % 10);
        hour /= 10;
        if hour == 0 && base - start >= hour_width {
            break;
        }
    }
    buf[base..base + 9].copy_from_slice(&[
        b':',
        digit(minute / 10),
        digit(minute % 10),
        b':',
        digit(second / 10),
        digit(second % 10),
        sep,
        digit((frac / (units / 10)) % 10),
        digit((frac / (units / 100)) % 10),
    ]);
    buf[base + 9] = digit(frac % 10);
    let end = base + 9 + usize::from(units == 1000);
    // SAFETY: callers supply an ASCII separator; all other bytes are ASCII
    // punctuation or generated from single decimal digits.
    out.push_str(unsafe { std::str::from_utf8_unchecked(&buf[start..end]) });
}

/// Tracks the `[Events]` `Format:` line so `Dialogue:` fields are read by name.
struct AssFields {
    count: usize,
    start: usize,
    end: usize,
    in_events: bool,
}

impl Default for AssFields {
    /// The ASS v4+ / SSA v4 default order: `Layer|Marked, Start, End, Style, Name, MarginL,
    /// MarginR, MarginV, Effect, Text`.
    fn default() -> Self {
        Self {
            count: 10,
            start: 1,
            end: 2,
            in_events: true,
        }
    }
}

struct Dialogue<'a> {
    line: &'a str,
    /// Byte ranges of the Start and End fields within `line`.
    start: (usize, usize),
    end: (usize, usize),
}

impl Dialogue<'_> {
    fn span(&self) -> Option<(i64, i64)> {
        // `get`, never indexing: a malformed line declines instead of panicking the request.
        let start = parse_ass_time(self.line.get(self.start.0..self.start.1)?)?;
        let end = parse_ass_time(self.line.get(self.end.0..self.end.1)?)?;
        Some((start, end))
    }

    fn rewrite(&self, out: &mut String, start: i64, end: i64) {
        let (first, second, first_ms, second_ms) = if self.start.0 < self.end.0 {
            (self.start, self.end, start, end)
        } else {
            (self.end, self.start, end, start)
        };
        out.push_str(&self.line[..first.0]);
        push_ass(out, first_ms);
        out.push_str(&self.line[first.1..second.0]);
        push_ass(out, second_ms);
        out.push_str(&self.line[second.1..]);
    }
}

impl AssFields {
    /// Feed one line; returns the `Dialogue:` fields when the line is one.
    fn observe<'a>(&mut self, line: &'a str) -> Option<Dialogue<'a>> {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            self.in_events = strip_prefix_ci(trimmed, "[events]").is_some();
            return None;
        }
        if !self.in_events {
            return None;
        }
        if let Some(rest) = strip_prefix_ci(trimmed, "format:") {
            let (mut start, mut end, mut count) = (None, None, 0);
            for (i, name) in rest.split(',').enumerate() {
                let name = name.trim();
                if name.eq_ignore_ascii_case("start") {
                    start.get_or_insert(i);
                } else if name.eq_ignore_ascii_case("end") {
                    end.get_or_insert(i);
                }
                count += 1;
            }
            if let (Some(start), Some(end)) = (start, end) {
                *self = Self {
                    count,
                    start,
                    end,
                    in_events: true,
                };
            }
            return None;
        }
        let rest = strip_prefix_ci(trimmed, "dialogue:")?;
        let body_at = line.len() - rest.len();
        // Text is the last field and may contain commas: split at most `count - 1` times.
        let (mut start, mut end) = (None, None);
        let mut cursor = body_at;
        let mut fields = rest.splitn(self.count, ',');
        for i in 0..self.count {
            let field = fields.next()?;
            if i == self.start || i == self.end {
                let trimmed = field.trim_start();
                let at = cursor + field.len() - trimmed.len();
                let range = (at, at + trimmed.trim_end().len());
                if i == self.start {
                    start = Some(range);
                } else {
                    end = Some(range);
                }
            }
            cursor += field.len() + 1;
        }
        Some(Dialogue {
            line,
            start: start?,
            end: end?,
        })
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRT: &str = "1\r\n00:00:01,000 --> 00:00:02,500\r\nHello, there.\r\n\r\n2\r\n00:01:00,250 --> 00:01:03,000\r\n- Who?\r\n- Me.\r\n";

    #[test]
    fn clock_writer_matches_padded_decimal_at_component_boundaries() {
        for ms in [
            0,
            5,
            9,
            999,
            59_999,
            3_599_999,
            3_600_000,
            360_000_000,
            i64::MAX - 5,
        ] {
            let mut out = String::new();
            push_hmsf(&mut out, ms, b',');
            assert_eq!(
                out,
                format!(
                    "{:02}:{:02}:{:02},{:03}",
                    ms / 3_600_000,
                    ms / 60_000 % 60,
                    ms / 1000 % 60,
                    ms % 1000
                )
            );
            out.clear();
            push_ass(&mut out, ms);
            let cs = (ms + 5) / 10;
            assert_eq!(
                out,
                format!(
                    "{}:{:02}:{:02}.{:02}",
                    cs / 360_000,
                    cs / 6000 % 60,
                    cs / 100 % 60,
                    cs % 100
                )
            );
        }
    }

    #[test]
    fn srt_spans_and_retime_keep_everything_but_timestamps() {
        assert_eq!(
            cue_spans(SRT, SubFormat::Srt),
            vec![(1_000, 2_500), (60_250, 63_000)]
        );
        let shifted = retime(
            SRT,
            SubFormat::Srt,
            &Model {
                ratio: 1.0,
                offset_ms: 1_400.0,
            },
        );
        assert_eq!(
            shifted,
            "1\r\n00:00:02,400 --> 00:00:03,900\r\nHello, there.\r\n\r\n2\r\n00:01:01,650 --> 00:01:04,400\r\n- Who?\r\n- Me.\r\n"
        );
    }

    #[test]
    fn negative_shift_clamps_at_zero_without_inverting() {
        let shifted = retime(
            SRT,
            SubFormat::Srt,
            &Model {
                ratio: 1.0,
                offset_ms: -2_400.0,
            },
        );
        assert!(shifted.contains("00:00:00,000 --> 00:00:00,100"));
        assert!(shifted.contains("00:00:57,850 --> 00:01:00,600"));
    }

    #[test]
    fn vtt_keeps_header_settings_and_short_clock() {
        let vtt = "WEBVTT\n\nintro\n00:05.000 --> 00:07.250 line:90% align:center\nHi\n\n01:02:03.004 --> 01:02:04.000\nBye\n";
        assert_eq!(
            cue_spans(vtt, SubFormat::Vtt),
            vec![(5_000, 7_250), (3_723_004, 3_724_000)]
        );
        let shifted = retime(
            vtt,
            SubFormat::Vtt,
            &Model {
                ratio: 1.0,
                offset_ms: 1_000.0,
            },
        );
        assert_eq!(
            shifted,
            "WEBVTT\n\nintro\n00:00:06.000 --> 00:00:08.250 line:90% align:center\nHi\n\n01:02:04.004 --> 01:02:05.000\nBye\n"
        );
    }

    #[test]
    fn ass_reads_the_format_line_and_rewrites_only_dialogue_times() {
        let ass = "[Script Info]\nTitle: x\n\n[V4+ Styles]\nFormat: Name, Fontname\nStyle: Default,Arial\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nComment: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,note\nDialogue: 0,0:00:01.50,0:00:03.00,Default,,0,0,0,,{\\an8}Hello, world, again\nDialogue: 1,1:02:03.04,1:02:05.10,Sign,,0,0,0,,Sign\n";
        assert_eq!(
            cue_spans(ass, SubFormat::Ass),
            vec![(1_500, 3_000), (3_723_040, 3_725_100)]
        );
        let shifted = retime(
            ass,
            SubFormat::Ass,
            &Model {
                ratio: 1.0,
                offset_ms: 1_400.0,
            },
        );
        assert!(shifted.contains(
            "Dialogue: 0,0:00:02.90,0:00:04.40,Default,,0,0,0,,{\\an8}Hello, world, again\n"
        ));
        assert!(shifted.contains("Dialogue: 1,1:02:04.44,1:02:06.50,Sign,,0,0,0,,Sign\n"));
        // Comments, styles and script info are untouched.
        assert!(shifted.contains("Comment: 0,0:00:00.00,0:00:05.00,Default,,0,0,0,,note\n"));
        assert!(shifted.contains("Style: Default,Arial\n"));
    }

    #[test]
    fn vtt_inline_karaoke_timestamps_move_with_their_cue() {
        let vtt = "WEBVTT\n\n00:00:05.000 --> 00:00:07.000\n<v Ann>Never <00:00:05.500>gonna <00:06.250><c>give</c>\n";
        let shifted = retime(
            vtt,
            SubFormat::Vtt,
            &Model {
                ratio: 1.0,
                offset_ms: -2_000.0,
            },
        );
        assert_eq!(
            shifted,
            "WEBVTT\n\n00:00:03.000 --> 00:00:05.000\n<v Ann>Never <00:00:03.500>gonna <00:00:04.250><c>give</c>\n"
        );
        // Lines without timestamp tags (or with a broken tag) are verbatim.
        let odd = "WEBVTT\n\n00:00:05.000 --> 00:00:07.000\na < b and <i>c\n";
        let shifted = retime(
            odd,
            SubFormat::Vtt,
            &Model {
                ratio: 1.0,
                offset_ms: 1_000.0,
            },
        );
        assert!(shifted.ends_with("a < b and <i>c\n"), "{shifted}");
    }

    #[test]
    fn ass_timed_overrides_are_detected() {
        let karaoke = "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,K,,0,0,0,,{\\k20}Ka{\\k30}ra\n";
        assert!(has_timed_overrides(karaoke, SubFormat::Ass));
        let fade = "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,D,,0,0,0,,{\\fad(200,0)}Hi\n";
        assert!(has_timed_overrides(fade, SubFormat::Ass));
        let plain = "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,D,,0,0,0,,{\\an8\\i1}Hi\n";
        assert!(!has_timed_overrides(plain, SubFormat::Ass));
        assert!(!has_timed_overrides(
            "1\n00:00:01,000 --> 00:00:02,000\n\\k\n",
            SubFormat::Srt
        ));
    }

    #[test]
    fn ass_custom_field_order_is_honoured() {
        let ass = "[Events]\nFormat: Start, End, Layer, Style, Text\nDialogue: 0:00:10.00,0:00:12.00,0,Default,Hi\n";
        assert_eq!(cue_spans(ass, SubFormat::Ass), vec![(10_000, 12_000)]);
        let shifted = retime(
            ass,
            SubFormat::Ass,
            &Model {
                ratio: 1.0,
                offset_ms: -500.0,
            },
        );
        assert!(shifted.ends_with("Dialogue: 0:00:09.50,0:00:11.50,0,Default,Hi\n"));
    }

    #[test]
    fn whitespace_only_ass_times_decline_without_panicking() {
        let ass = "[Events]\nFormat: Layer, Start, End, Style, Text\nDialogue: 0,   ,0:00:03.00,Default,Blank start\nDialogue: 0,0:00:04.00,  ,Default,Blank end\nDialogue: 0, , ,Default,Both\nDialogue: 0,0:00:10.00,0:00:12.00,Default,Fine\n";
        assert_eq!(cue_spans(ass, SubFormat::Ass), vec![(10_000, 12_000)]);
        let shifted = retime(
            ass,
            SubFormat::Ass,
            &Model {
                ratio: 1.0,
                offset_ms: 1_000.0,
            },
        );
        // Malformed lines stay verbatim; the good one moves.
        assert!(shifted.contains("Dialogue: 0,   ,0:00:03.00,Default,Blank start\n"));
        assert!(shifted.contains("Dialogue: 0,0:00:04.00,  ,Default,Blank end\n"));
        assert!(shifted.contains("Dialogue: 0, , ,Default,Both\n"));
        assert!(shifted.contains("Dialogue: 0,0:00:11.00,0:00:13.00,Default,Fine\n"));
    }

    #[test]
    fn drift_model_scales_late_cues_further() {
        let srt = "1\n00:00:10,000 --> 00:00:11,000\nA\n\n2\n01:00:00,000 --> 01:00:01,000\nB\n";
        let pal = Model {
            ratio: 25_000.0 / 23_976.0,
            offset_ms: 0.0,
        };
        let shifted = retime(srt, SubFormat::Srt, &pal);
        assert!(shifted.contains("00:00:10,427 --> 00:00:11,470"));
        assert!(shifted.contains("01:02:33,754 --> 01:02:34,796"));
    }

    #[test]
    fn malformed_timing_lines_are_left_verbatim() {
        let srt = "1\n00:00:99,000 --> 00:00:02,000\nbad seconds\n\n2\nnot --> a time\ntext\n";
        assert!(cue_spans(srt, SubFormat::Srt).is_empty());
        assert_eq!(
            retime(
                srt,
                SubFormat::Srt,
                &Model {
                    ratio: 1.0,
                    offset_ms: 5_000.0
                }
            ),
            srt
        );
    }

    #[test]
    fn mime_maps_to_format() {
        assert_eq!(
            SubFormat::from_mime("application/x-subrip; charset=utf-8"),
            Some(SubFormat::Srt)
        );
        assert_eq!(SubFormat::from_mime("text/vtt"), Some(SubFormat::Vtt));
        assert_eq!(SubFormat::from_mime("text/x-ssa"), Some(SubFormat::Ass));
        assert_eq!(SubFormat::from_mime("image/png"), None);
    }
}
