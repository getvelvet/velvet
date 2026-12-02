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
                    let sep = if format == SubFormat::Srt { ',' } else { '.' };
                    out.push_str(&leading_ws(line));
                    out.push_str(&format_hmsf(s, sep));
                    out.push_str(middle);
                    out.push_str(&format_hmsf(e, sep));
                    out.push_str(tail);
                }
                // WebVTT karaoke timestamps (`<00:01:02.345>`) inside cue text move too.
                None if format == SubFormat::Vtt && line.contains('<') => {
                    out.push_str(&retime_inline_vtt(line, model));
                }
                None => out.push_str(line),
            },
            SubFormat::Ass => match fields.observe(line) {
                Some(dialogue) => match dialogue.span() {
                    Some((start, end)) => {
                        let (s, e) = map_span(model, start, end);
                        out.push_str(&dialogue.rewrite(&format_ass(s), &format_ass(e)));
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
        && ["\\k", "\\K", "\\t(", "\\move(", "\\fad"]
            .iter()
            .any(|tag| text.contains(tag))
}

/// Rewrite every `<timestamp>` tag in a WebVTT cue text line; other tags stay verbatim.
fn retime_inline_vtt(line: &str, model: &Model) -> String {
    let mut out = String::with_capacity(line.len() + 8);
    let mut rest = line;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let tail = &rest[open..];
        let Some(close) = tail.find('>') else {
            out.push_str(tail);
            return out;
        };
        let inner = &tail[1..close];
        match parse_hmsf(inner).filter(|_| inner.contains(':') && inner.contains('.')) {
            Some(t) => {
                out.push('<');
                out.push_str(&format_hmsf(model.apply(t), '.'));
                out.push('>');
            }
            None => out.push_str(&tail[..=close]),
        }
        rest = &tail[close + 1..];
    }
    out.push_str(rest);
    out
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

fn leading_ws(line: &str) -> String {
    line.chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// A SubRip/WebVTT timing line: `start --> end[ settings]`. Returns both times, the exact text
/// between the two timestamps (` --> `) and everything after the end timestamp.
fn arrow_line(line: &str) -> Option<(i64, i64, &str, &str)> {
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

/// `[H+:]MM:SS[,.]f{1,3}` (or without a fraction) to milliseconds.
fn parse_hmsf(token: &str) -> Option<i64> {
    let (clock, frac) = match token.find([',', '.']) {
        Some(i) => (&token[..i], Some(&token[i + 1..])),
        None => (token, None),
    };
    let parts: Vec<&str> = clock.split(':').collect();
    let (h, m, s) = match parts.as_slice() {
        [h, m, s] => (*h, *m, *s),
        [m, s] => ("0", *m, *s),
        _ => return None,
    };
    let num = |v: &str, max_len: usize| -> Option<i64> {
        (!v.is_empty() && v.len() <= max_len && v.bytes().all(|b| b.is_ascii_digit()))
            .then(|| v.parse().ok())?
    };
    let (h, m, s) = (num(h, 4)?, num(m, 2)?, num(s, 2)?);
    if m >= 60 || s >= 60 {
        return None;
    }
    let ms = match frac {
        None => 0,
        Some(f) if (1..=3).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()) => {
            let v: i64 = f.parse().ok()?;
            v * 10i64.pow(3 - f.len() as u32)
        }
        Some(_) => return None,
    };
    Some(((h * 60 + m) * 60 + s) * 1000 + ms)
}

fn format_hmsf(ms: i64, sep: char) -> String {
    let ms = ms.max(0);
    let (h, rem) = (ms / 3_600_000, ms % 3_600_000);
    let (m, rem) = (rem / 60_000, rem % 60_000);
    let (s, f) = (rem / 1000, rem % 1000);
    format!("{h:02}:{m:02}:{s:02}{sep}{f:03}")
}

/// ASS `H:MM:SS.cc` (centiseconds) to milliseconds.
fn parse_ass_time(token: &str) -> Option<i64> {
    let token = token.trim();
    let (clock, frac) = token.split_once('.')?;
    let parts: Vec<&str> = clock.split(':').collect();
    let [h, m, s] = parts.as_slice() else {
        return None;
    };
    let num = |v: &str| -> Option<i64> {
        (!v.is_empty() && v.len() <= 3 && v.bytes().all(|b| b.is_ascii_digit()))
            .then(|| v.parse().ok())?
    };
    let (h, m, s) = (num(h)?, num(m)?, num(s)?);
    if m >= 60
        || s >= 60
        || frac.is_empty()
        || frac.len() > 3
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let f: i64 = frac.parse().ok()?;
    let ms = match frac.len() {
        1 => f * 100,
        2 => f * 10,
        _ => f,
    };
    Some(((h * 60 + m) * 60 + s) * 1000 + ms)
}

fn format_ass(ms: i64) -> String {
    let cs = (ms.max(0) + 5) / 10;
    let (h, rem) = (cs / 360_000, cs % 360_000);
    let (m, rem) = (rem / 6_000, rem % 6_000);
    let (s, c) = (rem / 100, rem % 100);
    format!("{h}:{m:02}:{s:02}.{c:02}")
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

    fn rewrite(&self, start: &str, end: &str) -> String {
        let (first, second, first_txt, second_txt) = if self.start.0 < self.end.0 {
            (self.start, self.end, start, end)
        } else {
            (self.end, self.start, end, start)
        };
        let mut out = String::with_capacity(self.line.len() + 4);
        out.push_str(&self.line[..first.0]);
        out.push_str(first_txt);
        out.push_str(&self.line[first.1..second.0]);
        out.push_str(second_txt);
        out.push_str(&self.line[second.1..]);
        out
    }
}

impl AssFields {
    /// Feed one line; returns the `Dialogue:` fields when the line is one.
    fn observe<'a>(&mut self, line: &'a str) -> Option<Dialogue<'a>> {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            self.in_events = trimmed.to_ascii_lowercase().starts_with("[events]");
            return None;
        }
        if !self.in_events {
            return None;
        }
        if let Some(rest) = strip_prefix_ci(trimmed, "format:") {
            let names: Vec<String> = rest
                .split(',')
                .map(|n| n.trim().to_ascii_lowercase())
                .collect();
            if let (Some(start), Some(end)) = (
                names.iter().position(|n| n == "start"),
                names.iter().position(|n| n == "end"),
            ) {
                *self = Self {
                    count: names.len(),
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
        let mut ranges = Vec::with_capacity(self.count);
        let mut cursor = body_at;
        for _ in 0..self.count.saturating_sub(1) {
            let comma = line[cursor..].find(',')? + cursor;
            ranges.push((cursor, comma));
            cursor = comma + 1;
        }
        ranges.push((cursor, line.len()));
        // A whitespace-only field trims to an empty range at its end, never an inverted one.
        let trim = |(a, b): (usize, usize)| {
            let field = &line[a..b];
            let lead = field.len() - field.trim_start().len();
            (a + lead, a + lead + field.trim().len())
        };
        Some(Dialogue {
            line,
            start: trim(*ranges.get(self.start)?),
            end: trim(*ranges.get(self.end)?),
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
