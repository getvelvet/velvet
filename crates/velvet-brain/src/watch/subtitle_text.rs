//! Shared Watch Here WebVTT text sanitizer and SRT/ASS/WebVTT converter.
//!
//! Scoped strictly to browser Watch Here output (`/api/v1/watch/{sid}/subs/{id}.vtt`):
//! TV playback (Media3) keeps native ASS styling untouched.
//!
//! Goals:
//! * One checked cue parser and serializer across SRT, ASS/SSA, and WebVTT inputs.
//! * Bounded integer timestamp parsing (reject malformed or reversed spans).
//! * Strip ASS override blocks cleanly:
//!   - Drop `\p1…\p0` vector drawing commands completely.
//!   - Preserve meaningful inline formatting (`\i`, `\b`, `\u`) as auto-closed `<i>`/`<b>`/`<u>`.
//!   - Map `\an7/8/9` and positioned signs (`\pos`/`\move`/etc.) to WebVTT `line:6%`.
//!   - Deduplicate layered signs and merge frame-by-frame sign copies (`<= 50 ms` gap).
//!   - On SRT/VTT: strip `{\…}` override tags (preserving `{sighs}`), strip `<font …>` and
//!     other non-`i/b/u` HTML tags instead of escaping them as visible literal text, and
//!     escape plain text without control-character sentinels.

use std::collections::HashMap;

/// Hard cap on input size processed by the Watch Here text cleaner (8 MiB).
const MAX_SUBTITLE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum timestamp accepted (100 hours in ms).
const MAX_TIME_MS: u64 = 100 * 3_600_000;
/// Maximum gap (ms) to merge identical consecutive sign cues (motion-tracked typesetting).
const SIGN_MERGE_GAP_MS: u64 = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cue {
    start_ms: u64,
    end_ms: u64,
    settings: Option<String>,
    text: String,
    is_sign: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct StyleDefaults {
    italic: bool,
    bold: bool,
    underline: bool,
    alignment: Option<u8>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct FormatState {
    italic: bool,
    bold: bool,
    underline: bool,
}

/// Convert SRT, ASS/SSA, or WebVTT bytes into cleaned, browser-safe WebVTT.
/// Returns `None` for image subtitles, binary data, or inputs with no valid cues.
pub fn to_webvtt(raw: &[u8], mime: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > MAX_SUBTITLE_BYTES {
        return None;
    }
    let lower_mime = mime.to_ascii_lowercase();
    if lower_mime.starts_with("image/")
        || lower_mime.contains("pgs")
        || lower_mime.contains("vobsub")
        || lower_mime.contains("dvb")
    {
        return None;
    }
    // Reject obvious binary payloads (NUL bytes outside UTF-16 BOM).
    let stripped = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw);
    if stripped.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(stripped)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let head = text.trim_start();
    if head.starts_with("WEBVTT") {
        return clean_webvtt(&text);
    }
    if lower_mime.contains("ass")
        || lower_mime.contains("ssa")
        || head.starts_with("[Script Info]")
        || head.contains("\n[Events]")
    {
        return ass_to_vtt(&text);
    }
    srt_to_vtt(&text)
}

/// Format milliseconds as `HH:MM:SS.mmm`.
pub(crate) fn format_vtt_time_ms(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1_000) % 60,
        ms % 1_000
    )
}

/// Parse an SRT or WebVTT timestamp (`HH:MM:SS.mmm`, `HH:MM:SS,mmm`, `MM:SS.mmm`) into bounded ms.
pub(crate) fn parse_vtt_or_srt_time_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 20 {
        return None;
    }
    let (time_part, frac_part) = match s.split_once('.').or_else(|| s.split_once(',')) {
        Some((t, f)) => (t, Some(f)),
        None => (s, None),
    };
    let mut parts = time_part.split(':');
    let first = parts.next()?;
    let second = parts.next()?;
    let third = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let (h, m, sec): (u64, u64, u64) = match third {
        Some(sec_s) => (
            parse_digits(first, 3)?,
            parse_digits(second, 2)?,
            parse_digits(sec_s, 2)?,
        ),
        None => (0, parse_digits(first, 2)?, parse_digits(second, 2)?),
    };
    if m >= 60 || sec >= 60 {
        return None;
    }
    let ms = match frac_part {
        None => 0,
        Some(f) if f.is_empty() || f.len() > 6 || !f.bytes().all(|b| b.is_ascii_digit()) => {
            return None;
        }
        Some(f) => match f.len() {
            1 => f.parse::<u64>().ok()? * 100,
            2 => f.parse::<u64>().ok()? * 10,
            3 => f.parse::<u64>().ok()?,
            _ => f[..3].parse::<u64>().ok()?,
        },
    };
    let total = h
        .checked_mul(3_600_000)?
        .checked_add(m * 60_000)?
        .checked_add(sec * 1_000)?
        .checked_add(ms)?;
    (total <= MAX_TIME_MS).then_some(total)
}

fn parse_digits(s: &str, max_len: usize) -> Option<u64> {
    if s.is_empty() || s.len() > max_len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

/// Parse ASS `H:MM:SS.cc` (or `.ccc`) into bounded milliseconds.
fn parse_ass_time_ms(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let (h_s, rest) = s.split_once(':')?;
    let (m_s, rest) = rest.split_once(':')?;
    let (sec_s, frac_s) = rest.split_once('.').or_else(|| rest.split_once(','))?;
    let h = parse_digits(h_s, 3)?;
    let m = parse_digits(m_s, 2)?;
    let sec = parse_digits(sec_s, 2)?;
    if m >= 60
        || sec >= 60
        || frac_s.is_empty()
        || frac_s.len() > 3
        || !frac_s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let ms = match frac_s.len() {
        1 => frac_s.parse::<u64>().ok()? * 100,
        2 => frac_s.parse::<u64>().ok()? * 10,
        3 => frac_s.parse::<u64>().ok()?,
        _ => return None,
    };
    let total = h
        .checked_mul(3_600_000)?
        .checked_add(m * 60_000)?
        .checked_add(sec * 1_000)?
        .checked_add(ms)?;
    (total <= MAX_TIME_MS).then_some(total)
}

fn parse_timing_line(line: &str) -> Option<(u64, u64, Option<String>)> {
    let (lhs, rhs) = line.split_once("-->")?;
    let start_ms = parse_vtt_or_srt_time_ms(lhs)?;
    let rhs = rhs.trim_start();
    let (end_token, rest) = match rhs.find(char::is_whitespace) {
        Some(idx) => (&rhs[..idx], rhs[idx..].trim()),
        None => (rhs, ""),
    };
    let end_ms = parse_vtt_or_srt_time_ms(end_token)?;
    if end_ms <= start_ms {
        return None;
    }
    let settings = sanitize_vtt_settings(rest);
    Some((start_ms, end_ms, settings))
}

/// Keep only safe, recognized WebVTT cue settings (`line:`, `align:`, `position:`, `size:`, `vertical:`).
fn sanitize_vtt_settings(raw: &str) -> Option<String> {
    let mut kept = Vec::new();
    for tok in raw.split_whitespace() {
        let Some((k, v)) = tok.split_once(':') else {
            continue;
        };
        if !matches!(k, "line" | "align" | "position" | "size" | "vertical") {
            continue;
        }
        if !v.is_empty()
            && v.len() <= 24
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'%' | b'.' | b'-' | b','))
        {
            kept.push(tok);
        }
    }
    (!kept.is_empty()).then(|| kept.join(" "))
}

fn merge_settings(existing: Option<String>, align: Option<u8>, force_top: bool) -> Option<String> {
    let mut parts: Vec<String> = existing
        .as_deref()
        .map(|s| s.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    let has_line = parts.iter().any(|p| p.starts_with("line:"));
    let has_align = parts.iter().any(|p| p.starts_with("align:"));
    if !has_line {
        if force_top || matches!(align, Some(7..=9)) {
            parts.push("line:6%".into());
        } else if matches!(align, Some(4..=6)) {
            parts.push("line:50%".into());
        }
    }
    if !has_align {
        match align {
            Some(1 | 4 | 7) => parts.push("align:left".into()),
            Some(3 | 6 | 9) => parts.push("align:right".into()),
            _ => {}
        }
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn srt_to_vtt(text: &str) -> Option<String> {
    let mut cues = Vec::new();
    for block in text.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .collect();
        let Some(at) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let Some((start_ms, end_ms, settings)) = parse_timing_line(lines[at]) else {
            continue;
        };
        if let Some(cue) = build_srt_vtt_cue(start_ms, end_ms, settings, &lines[at + 1..]) {
            cues.push(cue);
        }
    }
    serialize_cues(cues)
}

fn clean_webvtt(text: &str) -> Option<String> {
    let mut cues = Vec::new();
    let mut blocks = text.split("\n\n");
    let _header = blocks.next();
    for block in blocks {
        let trimmed = block.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("NOTE")
            || trimmed.starts_with("STYLE")
            || trimmed.starts_with("REGION")
        {
            continue;
        }
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .collect();
        let Some(at) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let Some((start_ms, end_ms, settings)) = parse_timing_line(lines[at]) else {
            continue;
        };
        if let Some(cue) = build_srt_vtt_cue(start_ms, end_ms, settings, &lines[at + 1..]) {
            cues.push(cue);
        }
    }
    serialize_cues(cues)
}

fn build_srt_vtt_cue(
    start_ms: u64,
    end_ms: u64,
    settings: Option<String>,
    body_lines: &[&str],
) -> Option<Cue> {
    let mut cleaned_lines = Vec::new();
    let mut align: Option<u8> = None;
    let mut is_sign = false;
    for raw_line in body_lines {
        let (line, line_align, line_sign) = clean_srt_vtt_line(raw_line);
        if align.is_none() {
            align = line_align;
        }
        is_sign |= line_sign;
        for sub in line.split('\n') {
            let trimmed = sub.trim();
            if !trimmed.is_empty() {
                cleaned_lines.push(trimmed.to_owned());
            }
        }
    }
    if cleaned_lines.is_empty() {
        return None;
    }
    let settings = merge_settings(settings, align, is_sign);
    Some(Cue {
        start_ms,
        end_ms,
        settings,
        text: cleaned_lines.join("\n"),
        is_sign,
    })
}

/// Clean one SRT/WebVTT cue line:
/// * Strip `{\…}` ASS override tags while keeping ordinary `{sighs}` text.
/// * Extract `\an<n>`, `\a<n>`, `\pos`, `\move`, `\p<n>`, and `\i`/`\b`/`\u`.
/// * Strip `<font …>` and other unknown HTML tags; preserve balanced `<i>`/`<b>`/`<u>`.
/// * Escape plain text (`&`, `<`, `>`) directly without sentinel characters.
fn clean_srt_vtt_line(input: &str) -> (String, Option<u8>, bool) {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut out = String::with_capacity(input.len());
    let mut state = FormatState::default();
    let mut emitted = FormatState::default();
    let mut align: Option<u8> = None;
    let mut is_sign = false;
    let mut drawing = false;

    while i < bytes.len() {
        // Only strip `{…}` when it looks like an ASS override block (`{\…}`).
        if bytes[i] == b'{'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'\\'
            && let Some(rel_end) = input[i + 1..].find('}')
        {
            let inner = &input[i + 1..i + 1 + rel_end];
            apply_ass_override_block(
                inner,
                StyleDefaults::default(),
                &mut state,
                &mut align,
                &mut is_sign,
                &mut drawing,
            );
            i += 2 + rel_end;
            continue;
        }
        if bytes[i] == b'<'
            && let Some(rel_end) = input[i + 1..].find('>')
        {
            let tag_raw = &input[i + 1..i + 1 + rel_end];
            if let Some(handled) = parse_html_tag(tag_raw) {
                match handled {
                    HtmlTag::OpenI => state.italic = true,
                    HtmlTag::CloseI => state.italic = false,
                    HtmlTag::OpenB => state.bold = true,
                    HtmlTag::CloseB => state.bold = false,
                    HtmlTag::OpenU => state.underline = true,
                    HtmlTag::CloseU => state.underline = false,
                    HtmlTag::LineBreak => {
                        if !drawing {
                            out.push('\n');
                        }
                    }
                    HtmlTag::Strip => {}
                }
                i += 2 + rel_end;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        i += ch.len_utf8();
        if drawing {
            continue;
        }
        sync_format_tags(&mut out, &mut emitted, state);
        push_xml_escaped(&mut out, ch);
    }
    close_format_tags(&mut out, &mut emitted);
    (out, align, is_sign)
}

enum HtmlTag {
    OpenI,
    CloseI,
    OpenB,
    CloseB,
    OpenU,
    CloseU,
    LineBreak,
    Strip,
}

fn parse_html_tag(raw: &str) -> Option<HtmlTag> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (closing, rest) = match trimmed.strip_prefix('/') {
        Some(r) => (true, r.trim()),
        None => (false, trimmed),
    };
    let name_end = rest
        .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '=' || c == '.')
        .unwrap_or(rest.len());
    let name = &rest[..name_end];
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    match (closing, lower.as_str()) {
        (false, "i") => Some(HtmlTag::OpenI),
        (true, "i") => Some(HtmlTag::CloseI),
        (false, "b") => Some(HtmlTag::OpenB),
        (true, "b") => Some(HtmlTag::CloseB),
        (false, "u") => Some(HtmlTag::OpenU),
        (true, "u") => Some(HtmlTag::CloseU),
        (false, "br") => Some(HtmlTag::LineBreak),
        // Known formatting/caption tags stripped cleanly instead of leaking as literal text.
        (_, "font" | "span" | "c" | "ruby" | "rt" | "v" | "lang" | "s" | "small" | "big") => {
            Some(HtmlTag::Strip)
        }
        // Unknown `<script>` etc. are NOT recognized subtitle tags, so escape literally.
        _ => None,
    }
}

fn sync_format_tags(out: &mut String, emitted: &mut FormatState, target: FormatState) {
    if *emitted == target {
        return;
    }
    // Close in reverse order when disabling any active tag so nesting stays valid XML/VTT.
    if (emitted.underline && !target.underline)
        || (emitted.bold && !target.bold)
        || (emitted.italic && !target.italic)
    {
        close_format_tags(out, emitted);
    }
    if target.italic && !emitted.italic {
        out.push_str("<i>");
        emitted.italic = true;
    }
    if target.bold && !emitted.bold {
        out.push_str("<b>");
        emitted.bold = true;
    }
    if target.underline && !emitted.underline {
        out.push_str("<u>");
        emitted.underline = true;
    }
}

fn close_format_tags(out: &mut String, emitted: &mut FormatState) {
    if emitted.underline {
        out.push_str("</u>");
        emitted.underline = false;
    }
    if emitted.bold {
        out.push_str("</b>");
        emitted.bold = false;
    }
    if emitted.italic {
        out.push_str("</i>");
        emitted.italic = false;
    }
}

fn push_xml_escaped(out: &mut String, ch: char) {
    match ch {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        _ => out.push(ch),
    }
}

fn legacy_ass_align_to_numpad(a: u8) -> Option<u8> {
    match a {
        1 => Some(1),
        2 => Some(2),
        3 => Some(3),
        5 => Some(7),
        6 => Some(8),
        7 => Some(9),
        9 => Some(4),
        10 => Some(5),
        11 => Some(6),
        _ => None,
    }
}

fn apply_ass_override_block(
    block: &str,
    defaults: StyleDefaults,
    state: &mut FormatState,
    align: &mut Option<u8>,
    is_sign: &mut bool,
    drawing: &mut bool,
) {
    let mut parts = block.split('\\');
    let _prefix = parts.next(); // text before first '\' (comment)
    for raw_tag in parts {
        let tag = raw_tag.trim();
        if tag.is_empty() {
            continue;
        }
        if let Some(rest) = tag.strip_prefix("an") {
            if let Some(digit) = rest.chars().next().and_then(|c| c.to_digit(10)) {
                let n = digit as u8;
                if (1..=9).contains(&n) && align.is_none() {
                    *align = Some(n);
                }
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix('a') {
            if !rest.starts_with("lpha") {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(n) = digits.parse::<u8>()
                    && align.is_none()
                {
                    *align = legacy_ass_align_to_numpad(n);
                }
            }
            continue;
        }
        if tag.starts_with("pos(")
            || tag.starts_with("move(")
            || tag.starts_with("org(")
            || tag.starts_with("clip(")
            || tag.starts_with("iclip(")
            || tag.starts_with("fr")
            || tag.starts_with("t(")
        {
            *is_sign = true;
            continue;
        }
        if let Some(rest) = tag.strip_prefix('p') {
            if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(level) = digits.parse::<u32>() {
                    *drawing = level > 0;
                }
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix('r') {
            // `\r` or `\rStyleName`: reset inline formatting back to style defaults.
            if rest.is_empty() || !rest.starts_with('e') {
                state.italic = defaults.italic;
                state.bold = defaults.bold;
                state.underline = defaults.underline;
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix('i') {
            if rest.starts_with('0') {
                state.italic = false;
            } else if rest.starts_with('1') {
                state.italic = true;
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix('u') {
            if rest.starts_with('0') {
                state.underline = false;
            } else if rest.starts_with('1') {
                state.underline = true;
            }
            continue;
        }
        if let Some(rest) = tag.strip_prefix('b') {
            // Avoid matching `\be`, `\blur`, `\bord`.
            if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(weight) = digits.parse::<u32>() {
                    state.bold = weight == 1 || weight >= 600;
                }
            }
        }
    }
}

fn is_sign_style(style_name: &str) -> bool {
    let lower = style_name.to_ascii_lowercase();
    [
        "sign", "title", "insert", "caption", "note", "board", "screen",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn is_karaoke_or_romaji_style(style_name: &str) -> bool {
    let lower = style_name.to_ascii_lowercase();
    ["romaji", "kanji", "kara", "furigana"]
        .iter()
        .any(|kw| lower.contains(kw))
}

fn ass_to_vtt(text: &str) -> Option<String> {
    let mut section = "";
    let mut wrap_style: u8 = 0;
    let mut style_format: Vec<String> = Vec::new();
    let mut styles: HashMap<String, StyleDefaults> = HashMap::new();
    let mut event_format: Vec<String> = Vec::new();
    let mut cues: Vec<Cue> = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line;
            continue;
        }
        if section.eq_ignore_ascii_case("[Script Info]") {
            if let Some(rest) = line.strip_prefix("WrapStyle:")
                && let Ok(ws) = rest.trim().parse::<u8>()
            {
                wrap_style = ws;
            }
            continue;
        }
        if section.eq_ignore_ascii_case("[V4+ Styles]")
            || section.eq_ignore_ascii_case("[V4 Styles]")
        {
            if let Some(rest) = line.strip_prefix("Format:") {
                style_format = rest
                    .split(',')
                    .map(|f| f.trim().to_ascii_lowercase())
                    .collect();
            } else if let Some(rest) = line.strip_prefix("Style:") {
                if style_format.is_empty() {
                    continue;
                }
                let fields: Vec<&str> = rest.splitn(style_format.len(), ',').collect();
                let get = |name: &str| {
                    style_format
                        .iter()
                        .position(|f| f == name)
                        .and_then(|i| fields.get(i))
                        .map(|s| s.trim())
                };
                if let Some(name) = get("name") {
                    let flag = |v: Option<&str>| v.is_some_and(|s| s == "-1" || s == "1");
                    let alignment = get("alignment")
                        .and_then(|s| s.parse::<u8>().ok())
                        .and_then(|a| {
                            if section.eq_ignore_ascii_case("[V4 Styles]") {
                                legacy_ass_align_to_numpad(a)
                            } else if (1..=9).contains(&a) {
                                Some(a)
                            } else {
                                None
                            }
                        });
                    styles.insert(
                        name.to_ascii_lowercase(),
                        StyleDefaults {
                            italic: flag(get("italic")),
                            bold: flag(get("bold")),
                            underline: flag(get("underline")),
                            alignment,
                        },
                    );
                }
            }
            continue;
        }
        if section.eq_ignore_ascii_case("[Events]") {
            if let Some(rest) = line.strip_prefix("Format:") {
                event_format = rest
                    .split(',')
                    .map(|f| f.trim().to_ascii_lowercase())
                    .collect();
            } else if let Some(rest) = line.strip_prefix("Dialogue:") {
                if event_format.is_empty() {
                    continue;
                }
                let fields: Vec<&str> = rest.splitn(event_format.len(), ',').collect();
                let get = |name: &str| {
                    event_format
                        .iter()
                        .position(|f| f == name)
                        .and_then(|i| fields.get(i))
                        .map(|s| s.trim())
                };
                let (Some(start_ms), Some(end_ms), Some(body)) = (
                    get("start").and_then(parse_ass_time_ms),
                    get("end").and_then(parse_ass_time_ms),
                    get("text"),
                ) else {
                    continue;
                };
                if end_ms <= start_ms {
                    continue;
                }
                let style_name = get("style").unwrap_or("");
                if is_karaoke_or_romaji_style(style_name) {
                    continue;
                }
                let effect = get("effect").unwrap_or("");
                let defaults = styles
                    .get(&style_name.to_ascii_lowercase())
                    .copied()
                    .unwrap_or_default();
                if let Some(cue) = parse_ass_dialogue_body(
                    start_ms,
                    end_ms,
                    body,
                    defaults,
                    wrap_style,
                    !effect.is_empty() || is_sign_style(style_name),
                ) {
                    cues.push(cue);
                }
            }
        }
    }
    serialize_cues(dedupe_and_merge_signs(cues))
}

fn parse_ass_dialogue_body(
    start_ms: u64,
    end_ms: u64,
    body: &str,
    defaults: StyleDefaults,
    wrap_style: u8,
    mut is_sign: bool,
) -> Option<Cue> {
    let bytes = body.as_bytes();
    let mut i = 0;
    let mut out = String::with_capacity(body.len());
    let mut state = FormatState {
        italic: defaults.italic,
        bold: defaults.bold,
        underline: defaults.underline,
    };
    let mut emitted = FormatState::default();
    let mut align: Option<u8> = None;
    let mut drawing = false;

    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(rel_end) = body[i + 1..].find('}') {
                let inner = &body[i + 1..i + 1 + rel_end];
                if inner.contains('\\') {
                    apply_ass_override_block(
                        inner,
                        defaults,
                        &mut state,
                        &mut align,
                        &mut is_sign,
                        &mut drawing,
                    );
                }
                i += 2 + rel_end;
                continue;
            }
            // Unmatched `{`: do not swallow the rest of the dialogue line.
            i += 1;
            continue;
        }
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'N' => {
                    if !drawing {
                        close_format_tags(&mut out, &mut emitted);
                        out.push('\n');
                    }
                    i += 2;
                    continue;
                }
                b'n' => {
                    if !drawing {
                        if wrap_style == 2 {
                            close_format_tags(&mut out, &mut emitted);
                            out.push('\n');
                        } else {
                            sync_format_tags(&mut out, &mut emitted, state);
                            out.push(' ');
                        }
                    }
                    i += 2;
                    continue;
                }
                b'h' => {
                    if !drawing {
                        sync_format_tags(&mut out, &mut emitted, state);
                        out.push('\u{00A0}');
                    }
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        let ch = body[i..].chars().next().unwrap();
        i += ch.len_utf8();
        if drawing {
            continue;
        }
        sync_format_tags(&mut out, &mut emitted, state);
        push_xml_escaped(&mut out, ch);
    }
    close_format_tags(&mut out, &mut emitted);

    let lines: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    // Check if stripping tags leaves any visible text (guard against empty `<i></i>`).
    let visible = strip_inline_vtt_tags(&lines.join("\n"));
    if visible.trim().is_empty() {
        return None;
    }
    let effective_align = align.or(defaults.alignment);
    let settings = merge_settings(None, effective_align, is_sign);
    Some(Cue {
        start_ms,
        end_ms,
        settings,
        text: lines.join("\n"),
        is_sign,
    })
}

fn strip_inline_vtt_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn normalize_sign_key(s: &str) -> String {
    strip_inline_vtt_tags(s)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Deduplicate overlapping layered sign copies (border + fill) and merge consecutive
/// frame-by-frame motion-tracked sign cues with gaps `<= SIGN_MERGE_GAP_MS`.
fn dedupe_and_merge_signs(mut cues: Vec<Cue>) -> Vec<Cue> {
    cues.sort_by_key(|c| (c.start_ms, c.end_ms));
    let mut out: Vec<Cue> = Vec::with_capacity(cues.len());
    for cue in cues {
        if cue.is_sign {
            let key = normalize_sign_key(&cue.text);
            if let Some(prev) = out.iter_mut().rev().take(12).find(|p| {
                p.is_sign
                    && normalize_sign_key(&p.text) == key
                    && cue.start_ms <= p.end_ms.saturating_add(SIGN_MERGE_GAP_MS)
            }) {
                if cue.end_ms > prev.end_ms {
                    prev.end_ms = cue.end_ms;
                }
                continue;
            }
        }
        out.push(cue);
    }
    out
}

fn serialize_cues(cues: Vec<Cue>) -> Option<String> {
    if cues.is_empty() {
        return None;
    }
    Some(serialize_cues_with_header(cues, None))
}

fn serialize_cues_with_header(mut cues: Vec<Cue>, header_extra: Option<&str>) -> String {
    cues.sort_by_key(|c| (c.start_ms, c.end_ms));
    let mut out = String::from("WEBVTT\n");
    if let Some(extra) = header_extra.filter(|s| !s.is_empty()) {
        out.push_str(extra);
        if !extra.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push('\n');
    for cue in cues {
        out.push_str(&format_vtt_time_ms(cue.start_ms));
        out.push_str(" --> ");
        out.push_str(&format_vtt_time_ms(cue.end_ms));
        if let Some(settings) = cue.settings.as_deref().filter(|s| !s.is_empty()) {
            out.push(' ');
            out.push_str(settings);
        }
        out.push('\n');
        out.push_str(&cue.text);
        out.push_str("\n\n");
    }
    out
}

/// Insert an extra header line (e.g. `NOTE velvet from=... until=... complete=1` or
/// `X-TIMESTAMP-MAP=...`) directly beneath the `WEBVTT` signature of an existing WebVTT file.
pub(crate) fn add_vtt_header_line(vtt: &str, extra_line: &str) -> String {
    if let Some(rest) = vtt.strip_prefix("WEBVTT\n\n") {
        format!("WEBVTT\n{extra_line}\n\n{rest}")
    } else if let Some(rest) = vtt.strip_prefix("WEBVTT\n") {
        format!("WEBVTT\n{extra_line}\n{rest}")
    } else {
        format!("WEBVTT\n{extra_line}\n\n{vtt}")
    }
}

fn parse_ass_header(codec_private: &[u8]) -> (u8, HashMap<String, StyleDefaults>) {
    let text = String::from_utf8_lossy(
        codec_private
            .strip_prefix(b"\xEF\xBB\xBF")
            .unwrap_or(codec_private),
    );
    let mut section = "";
    let mut wrap_style: u8 = 0;
    let mut style_format: Vec<String> = Vec::new();
    let mut styles: HashMap<String, StyleDefaults> = HashMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line;
            continue;
        }
        if section.eq_ignore_ascii_case("[Script Info]") {
            if let Some(rest) = line.strip_prefix("WrapStyle:")
                && let Ok(ws) = rest.trim().parse::<u8>()
            {
                wrap_style = ws;
            }
            continue;
        }
        if section.eq_ignore_ascii_case("[V4+ Styles]")
            || section.eq_ignore_ascii_case("[V4 Styles]")
        {
            if let Some(rest) = line.strip_prefix("Format:") {
                style_format = rest
                    .split(',')
                    .map(|f| f.trim().to_ascii_lowercase())
                    .collect();
            } else if let Some(rest) = line.strip_prefix("Style:") {
                if style_format.is_empty() {
                    continue;
                }
                let fields: Vec<&str> = rest.splitn(style_format.len(), ',').collect();
                let get = |name: &str| {
                    style_format
                        .iter()
                        .position(|f| f == name)
                        .and_then(|i| fields.get(i))
                        .map(|s| s.trim())
                };
                if let Some(name) = get("name") {
                    let flag = |v: Option<&str>| v.is_some_and(|s| s == "-1" || s == "1");
                    let alignment = get("alignment")
                        .and_then(|s| s.parse::<u8>().ok())
                        .and_then(|a| {
                            if section.eq_ignore_ascii_case("[V4 Styles]") {
                                legacy_ass_align_to_numpad(a)
                            } else if (1..=9).contains(&a) {
                                Some(a)
                            } else {
                                None
                            }
                        });
                    styles.insert(
                        name.to_ascii_lowercase(),
                        StyleDefaults {
                            italic: flag(get("italic")),
                            bold: flag(get("bold")),
                            underline: flag(get("underline")),
                            alignment,
                        },
                    );
                }
            }
        }
    }
    (wrap_style, styles)
}

/// Render extracted Matroska subtitle blocks (`S_TEXT/ASS`, `S_TEXT/UTF8`, `S_TEXT/WEBVTT`)
/// into cleaned browser-safe WebVTT, optionally shifted by `offset_ms` and annotated with a
/// header line (`NOTE velvet ...` or `X-TIMESTAMP-MAP=...`).
///
/// Always returns valid WebVTT (even with zero cues for a silent window).
pub(crate) fn embedded_events_to_vtt(
    codec: crate::preflight::model::SubCodec,
    codec_private: Option<&[u8]>,
    events: &[crate::preflight::mkv::subblocks::ExtractedSubEvent],
    offset_ms: i64,
    header_extra: Option<&str>,
) -> String {
    use crate::preflight::model::SubCodec;
    let (wrap_style, styles) = if codec == SubCodec::Ass {
        codec_private.map(parse_ass_header).unwrap_or_default()
    } else {
        (0, HashMap::new())
    };
    let mut cues: Vec<Cue> = Vec::with_capacity(events.len());
    for ev in events {
        if ev.end_ms <= ev.start_ms {
            continue;
        }
        let (start_ms, end_ms) = if offset_ms > 0 {
            let off = offset_ms as u64;
            if ev.end_ms <= off {
                continue;
            }
            (
                ev.start_ms.saturating_sub(off),
                ev.end_ms.saturating_sub(off),
            )
        } else {
            (ev.start_ms, ev.end_ms)
        };
        if end_ms <= start_ms {
            continue;
        }
        match codec {
            SubCodec::Ass => {
                // Matroska S_TEXT/ASS block: ReadOrder,Layer,Style,Name,MarginL,MarginR,MarginV,Effect,Text
                let parts: Vec<&str> = ev.payload.splitn(9, ',').collect();
                let (style_name, effect, body) = if parts.len() == 9 {
                    (parts[2].trim(), parts[7].trim(), parts[8])
                } else if parts.len() == 8 {
                    (parts[2].trim(), "", parts[7])
                } else {
                    ("", "", ev.payload.as_str())
                };
                if is_karaoke_or_romaji_style(style_name) {
                    continue;
                }
                let defaults = styles
                    .get(&style_name.to_ascii_lowercase())
                    .copied()
                    .unwrap_or_default();
                if let Some(cue) = parse_ass_dialogue_body(
                    start_ms,
                    end_ms,
                    body,
                    defaults,
                    wrap_style,
                    !effect.is_empty() || is_sign_style(style_name),
                ) {
                    cues.push(cue);
                }
            }
            SubCodec::Srt | SubCodec::Webvtt | SubCodec::Tx3g => {
                let normalized = ev.payload.replace("\r\n", "\n").replace('\r', "\n");
                let (cleaned, align, is_sign) = clean_srt_vtt_line(&normalized);
                if !cleaned.trim().is_empty() {
                    let settings = merge_settings(None, align, is_sign);
                    cues.push(Cue {
                        start_ms,
                        end_ms,
                        settings,
                        text: cleaned,
                        is_sign,
                    });
                }
            }
            _ => {}
        }
    }
    serialize_cues_with_header(dedupe_and_merge_signs(cues), header_extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srt_strips_ass_overrides_and_font_tags_while_keeping_braces_and_italics() {
        let srt = concat!(
            "1\n",
            "00:00:06,270 --> 00:00:09,980\n",
            "{\\an8}Yesterday afternoon, at the Nerima Station.\n\n",
            "2\n",
            "00:00:10,000 --> 00:00:12,500\n",
            "<font color=\"#ffff00\"><i>{sighs}</i> & <script>x</script></font>\n"
        );
        let vtt = to_webvtt(srt.as_bytes(), "application/x-subrip").unwrap();
        assert!(
            vtt.contains("00:00:06.270 --> 00:00:09.980 line:6%\nYesterday afternoon, at the Nerima Station.\n"),
            "{vtt}"
        );
        assert!(
            vtt.contains("00:00:10.000 --> 00:00:12.500\n<i>{sighs}</i> &amp; &lt;script&gt;x&lt;/script&gt;\n"),
            "{vtt}"
        );
        assert!(!vtt.contains("{\\an8}"), "{vtt}");
        assert!(!vtt.contains("font"), "{vtt}");
    }

    #[test]
    fn webvtt_passthrough_also_strips_an8_and_font_tags() {
        let raw = "WEBVTT\n\n00:00:01.000 --> 00:00:03.000\n{\\an8}<font size=\"14\">Top news</font>\n\n00:00:04.000 --> 00:00:02.000\nReversed dropped\n";
        let vtt = to_webvtt(raw.as_bytes(), "text/vtt").unwrap();
        assert!(
            vtt.contains("00:00:01.000 --> 00:00:03.000 line:6%\nTop news\n"),
            "{vtt}"
        );
        assert!(!vtt.contains("Reversed dropped"), "{vtt}");
    }

    #[test]
    fn ass_preserves_italics_drops_drawings_merges_signs_and_handles_unmatched_braces() {
        let ass = concat!(
            "[Script Info]\n",
            "WrapStyle: 0\n\n",
            "[V4+ Styles]\n",
            "Format: Name, Fontname, Fontsize, Bold, Italic, Underline, Alignment\n",
            "Style: Default,Arial,20,0,0,0,2\n",
            "Style: Thoughts,Arial,20,0,-1,0,2\n",
            "Style: Romaji,Arial,20,0,0,0,8\n\n",
            "[Events]\n",
            "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
            "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\p1}m 0 0 l 100 0 100 100{\\p0}\n",
            "Dialogue: 0,0:00:02.00,0:00:04.00,Default,,0,0,0,,{\\i1}Whisper\\Nsecond, line\\nsoft\\hgap\n",
            "Dialogue: 0,0:00:04.50,0:00:06.00,Thoughts,,0,0,0,,Style italic {unmatched kept\n",
            "Dialogue: 0,0:00:07.00,0:00:08.00,Default,,0,0,0,,{\\pos(320,100)}PUBLIC SAFETY\n",
            "Dialogue: 1,0:00:07.00,0:00:08.00,Default,,0,0,0,,{\\pos(320,100)\\bord2}PUBLIC SAFETY\n",
            "Dialogue: 0,0:00:08.04,0:00:09.00,Default,,0,0,0,,{\\pos(322,102)}PUBLIC SAFETY\n",
            "Dialogue: 0,0:00:09.50,0:00:11.00,Romaji,,0,0,0,,Doryoku mirai\n"
        );
        let vtt = to_webvtt(ass.as_bytes(), "text/x-ssa").unwrap();
        assert!(!vtt.contains("m 0 0"), "drawing leaked: {vtt}");
        assert!(!vtt.contains("Doryoku"), "romaji leaked: {vtt}");
        assert!(
            vtt.contains("00:00:02.000 --> 00:00:04.000\n<i>Whisper</i>\n<i>second, line soft\u{00A0}gap</i>\n"),
            "{vtt}"
        );
        assert!(
            vtt.contains("00:00:04.500 --> 00:00:06.000\n<i>Style italic unmatched kept</i>\n"),
            "{vtt}"
        );
        // Layered + <=50ms consecutive sign merged into a single cue at line:6%.
        assert_eq!(vtt.matches("PUBLIC SAFETY").count(), 1, "{vtt}");
        assert!(
            vtt.contains("00:00:07.000 --> 00:00:09.000 line:6%\nPUBLIC SAFETY\n"),
            "{vtt}"
        );
    }

    #[test]
    fn control_characters_do_not_forge_tags() {
        let srt = "1\n00:00:01,000 --> 00:00:02,000\n\u{0001}script\u{0002}hi\n";
        let vtt = to_webvtt(srt.as_bytes(), "application/x-subrip").unwrap();
        assert!(!vtt.contains("<script>"), "{vtt}");
    }

    #[test]
    fn embedded_ass_blocks_honor_codec_private_styles_and_window_note() {
        use crate::preflight::mkv::subblocks::ExtractedSubEvent;
        use crate::preflight::model::SubCodec;
        let header = concat!(
            "[Script Info]\nWrapStyle: 0\n\n",
            "[V4+ Styles]\n",
            "Format: Name, Fontname, Fontsize, Bold, Italic, Underline, Alignment\n",
            "Style: Thoughts,Arial,20,0,-1,0,2\n",
            "Style: TopSign,Arial,20,0,0,0,8\n",
            "Style: OP_Romaji,Arial,20,0,0,0,8\n"
        );
        let events = vec![
            ExtractedSubEvent {
                start_ms: 10_000,
                end_ms: 12_500,
                payload: "1,0,Thoughts,,0,0,0,,Wait, what?\\NStay back!".into(),
            },
            ExtractedSubEvent {
                start_ms: 10_000,
                end_ms: 12_500,
                payload: "2,0,TopSign,,0,0,0,,{\\pos(640,80)}Shibuya Station".into(),
            },
            ExtractedSubEvent {
                start_ms: 10_000,
                end_ms: 12_500,
                payload: "3,0,OP_Romaji,,0,0,0,,KICK BACK".into(),
            },
            ExtractedSubEvent {
                start_ms: 10_000,
                end_ms: 12_500,
                payload: "4,0,Default,,0,0,0,,{\\p1}m 0 0 l 100 100{\\p0}".into(),
            },
        ];
        let vtt = embedded_events_to_vtt(
            SubCodec::Ass,
            Some(header.as_bytes()),
            &events,
            0,
            Some("NOTE velvet from=0.000 until=90.000 complete=0"),
        );
        assert!(
            vtt.starts_with("WEBVTT\nNOTE velvet from=0.000 until=90.000 complete=0\n\n"),
            "{vtt}"
        );
        assert!(
            vtt.contains("00:00:10.000 --> 00:00:12.500\n<i>Wait, what?</i>\n<i>Stay back!</i>\n"),
            "{vtt}"
        );
        assert!(
            vtt.contains("00:00:10.000 --> 00:00:12.500 line:6%\nShibuya Station\n"),
            "{vtt}"
        );
        assert!(!vtt.contains("KICK BACK"), "romaji style dropped: {vtt}");
        assert!(!vtt.contains("m 0 0"), "drawing dropped: {vtt}");

        let empty = embedded_events_to_vtt(
            SubCodec::Ass,
            None,
            &[],
            0,
            Some("NOTE velvet from=0.000 until=90.000 complete=0"),
        );
        assert_eq!(
            empty,
            "WEBVTT\nNOTE velvet from=0.000 until=90.000 complete=0\n\n"
        );
    }
}
