//! Shared Forced + Full subtitle classification and WebVTT/SRT interval-sweep merging.
//!
//! Mirrors the Fire TV `ForcedOverlayMerger` rules agreed by the 3-model council:
//! - Two-sided classification + alignment gate (safe against truncated partials and wrong-cut subs).
//! - Team-Fable policy: strict gap + SDH-placeholder yield (never stacks two tracks simultaneously).
//! - 5-second recent-primary history + sticky per-cue duplicate suppression for offset tails.
//! - Half-open `[start_ms, end_ms)` integer-millisecond sweep with session offset applied once.

use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedCue {
    pub start_ms: i64,
    pub end_ms: i64,
    pub settings: String,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ForcedEval {
    pub accepted: bool,
    pub best_offset_ms: i64,
    pub novel_count: usize,
    pub novel_ratio: f64,
    pub conflict_ratio: f64,
    pub placeholder_hits: usize,
}

const MIN_FULL_CUES_FOR_PROFILE: usize = 300;
const MIN_FORCED_CUES: usize = 3;
const MAX_FORCED_COUNT_RATIO: f64 = 0.30;
const MAX_FORCED_TIME_RATIO: f64 = 0.20;
const MAX_CONFLICT_RATIO: f64 = 0.15;
const MIN_NOVEL_RATIO: f64 = 0.40;
const MIN_SPAN_RATIO: f64 = 0.25;
const MIN_CLUSTER_SPAN_MS: i64 = 600_000;
const DEDUP_HISTORY_MS: i64 = 5_000;
const MIN_FRAGMENT_MS: i64 = 40;
const MIN_FORCED_SLIVER_MS: i64 = 250;

/// Parses WebVTT into sorted integer-millisecond `[start_ms, end_ms)` cues.
pub fn parse_webvtt(vtt: &str) -> Vec<TimedCue> {
    let normalized = vtt.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block.lines().map(str::trim_end).collect();
        let Some(at) = lines.iter().position(|l| l.contains(" --> ")) else {
            continue;
        };
        let timing = lines[at];
        let Some((raw_start, rest)) = timing.split_once(" --> ") else {
            continue;
        };
        let (raw_end, settings) = rest
            .split_once(' ')
            .map_or((rest, ""), |(e, s)| (e, s.trim()));
        let (Some(start_ms), Some(end_ms)) =
            (parse_vtt_ms(raw_start.trim()), parse_vtt_ms(raw_end.trim()))
        else {
            continue;
        };
        if end_ms <= start_ms {
            continue;
        }
        let body: Vec<String> = lines[at + 1..]
            .iter()
            .map(|l| l.trim_end().to_string())
            .filter(|l| !l.trim().is_empty())
            .collect();
        if body.is_empty() {
            continue;
        }
        cues.push(TimedCue {
            start_ms,
            end_ms,
            settings: settings.to_string(),
            lines: body,
        });
    }
    cues.sort_by_key(|c| (c.start_ms, c.end_ms));
    cues
}

/// Serializes cues to WebVTT, subtracting `offset_ms` once and dropping cues ending at/before 0.
pub fn format_webvtt(cues: &[TimedCue], offset_ms: i64) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for cue in cues {
        let end = cue.end_ms - offset_ms;
        if end <= 0 {
            continue;
        }
        let start = (cue.start_ms - offset_ms).max(0);
        if end <= start {
            continue;
        }
        out.push_str(&format_vtt_ts(start));
        out.push_str(" --> ");
        out.push_str(&format_vtt_ts(end));
        if !cue.settings.is_empty() {
            out.push(' ');
            out.push_str(&cue.settings);
        }
        out.push('\n');
        for line in &cue.lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

/// Serializes cues to SubRip (`.srt`), subtracting `offset_ms` once.
pub fn format_srt(cues: &[TimedCue], offset_ms: i64) -> String {
    let mut out = String::new();
    let mut idx = 1usize;
    for cue in cues {
        let end = cue.end_ms - offset_ms;
        if end <= 0 {
            continue;
        }
        let start = (cue.start_ms - offset_ms).max(0);
        if end <= start {
            continue;
        }
        out.push_str(&idx.to_string());
        out.push('\n');
        out.push_str(&format_srt_ts(start));
        out.push_str(" --> ");
        out.push_str(&format_srt_ts(end));
        out.push('\n');
        for line in &cue.lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
        idx += 1;
    }
    out
}

/// True when `line` is a standalone bracketed or parenthesized SDH cue (e.g. `- [speaks Harkonnen]`).
pub fn is_placeholder_line(line: &str) -> bool {
    let s = line
        .trim()
        .trim_start_matches(['-', '–', '—', '♪', '♫', ' '])
        .trim_end_matches(['♪', '♫', ' ']);
    if s.len() < 3 {
        return false;
    }
    let bytes = s.as_bytes();
    let (open, close) = match (bytes.first(), bytes.last()) {
        (Some(b'['), Some(b']')) => ('[', ']'),
        (Some(b'('), Some(b')')) => ('(', ')'),
        _ => return false,
    };
    let inner = &s[1..s.len() - 1];
    !inner.trim().is_empty() && !inner.contains(open) && !inner.contains(close)
}

pub fn is_all_placeholder_cue(cue: &TimedCue) -> bool {
    let mut saw = false;
    for line in &cue.lines {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        saw = true;
        if !is_placeholder_line(t) {
            return false;
        }
    }
    saw
}

/// Lowercase + strip HTML/ASS tags + strip punctuation/dashes + collapse whitespace.
pub fn normalize_for_dedup(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_angle = false;
    let mut in_brace = false;
    let mut prev_space = true;
    for ch in raw.chars() {
        match ch {
            '<' => {
                in_angle = true;
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            }
            '>' if in_angle => in_angle = false,
            '{' => {
                in_brace = true;
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            }
            '}' if in_brace => in_brace = false,
            _ if in_angle || in_brace => {}
            c if c.is_alphanumeric() => {
                for lc in c.to_lowercase() {
                    out.push(lc);
                }
                prev_space = false;
            }
            _ => {
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            }
        }
    }
    out.trim().to_string()
}

fn tokenize(norm: &str) -> HashSet<&str> {
    norm.split_whitespace().collect()
}

pub fn texts_match(comp_norm: &str, primary_norm: &str) -> bool {
    if comp_norm.is_empty() || primary_norm.is_empty() {
        return false;
    }
    if comp_norm == primary_norm {
        return true;
    }
    let ct = tokenize(comp_norm);
    let pt = tokenize(primary_norm);
    if ct.len() >= 4 && pt.len() >= 4 {
        let overlap = ct.iter().filter(|t| pt.contains(**t)).count();
        if (overlap as f64) / (ct.len() as f64) >= 0.90 {
            return true;
        }
        let union = ct.len() + pt.len() - overlap;
        if union > 0 && (overlap as f64) / (union as f64) >= 0.80 {
            return true;
        }
    }
    false
}

/// Two-sided Forced classification + alignment gate.
///
/// Rejects truncated partial copies of Full (all duplicates -> low novel ratio) and wrong-cut or
/// alternate full translations (high conflict ratio) while detecting unflagged Forced tracks.
pub fn classify_forced_companion(
    full: &[TimedCue],
    cand: &[TimedCue],
    provider_forced: bool,
    label_forced: bool,
    hash_match: bool,
) -> ForcedEval {
    let reject = ForcedEval {
        accepted: false,
        best_offset_ms: 0,
        novel_count: 0,
        novel_ratio: 0.0,
        conflict_ratio: 1.0,
        placeholder_hits: 0,
    };
    if cand.len() < MIN_FORCED_CUES || full.is_empty() {
        return reject;
    }
    let explicit = provider_forced || label_forced;
    if !explicit {
        if full.len() < MIN_FULL_CUES_FOR_PROFILE {
            return reject;
        }
        let count_ratio = cand.len() as f64 / full.len() as f64;
        if count_ratio > MAX_FORCED_COUNT_RATIO {
            return reject;
        }
        let full_time = union_duration_ms(full).max(1);
        let cand_time = union_duration_ms(cand);
        let time_ratio = cand_time as f64 / full_time as f64;
        if time_ratio > MAX_FORCED_TIME_RATIO {
            return reject;
        }
    }

    let full_meta: Vec<(i64, i64, bool, String)> = full
        .iter()
        .map(|c| {
            let ph = is_all_placeholder_cue(c);
            let norm = if ph {
                String::new()
            } else {
                let dialogue: Vec<&str> = c
                    .lines
                    .iter()
                    .map(|l| l.as_str())
                    .filter(|l| !is_placeholder_line(l))
                    .collect();
                normalize_for_dedup(&dialogue.join(" "))
            };
            (c.start_ms, c.end_ms, ph, norm)
        })
        .collect();
    let cand_norms: Vec<String> = cand
        .iter()
        .map(|c| normalize_for_dedup(&c.lines.join(" ")))
        .collect();

    let evaluate_offset = |offset_ms: i64| -> (usize, usize, usize, usize, i64) {
        let mut placeholder_hits = 0usize;
        let mut gap_hits = 0usize;
        let mut dup_hits = 0usize;
        let mut conflict_hits = 0usize;
        for (idx, cue) in cand.iter().enumerate() {
            let s = cue.start_ms + offset_ms;
            let e = cue.end_ms + offset_ms;
            let dur = (e - s).max(1);
            let mut dialogue_cov_ms = 0i64;
            let mut hits_ph = false;
            let mut is_dup = false;
            let cnorm = &cand_norms[idx];
            for (fs, fe, fph, fnorm) in &full_meta {
                if *fe < s - DEDUP_HISTORY_MS {
                    continue;
                }
                if *fs > e {
                    break;
                }
                let ov_s = s.max(*fs);
                let ov_e = e.min(*fe);
                if ov_e > ov_s {
                    if *fph {
                        hits_ph = true;
                    } else {
                        dialogue_cov_ms += ov_e - ov_s;
                    }
                }
                if !*fph && !fnorm.is_empty() && texts_match(cnorm, fnorm) {
                    is_dup = true;
                }
            }
            let cov = (dialogue_cov_ms.min(dur) as f64) / (dur as f64);
            if is_dup {
                dup_hits += 1;
            } else if hits_ph && cov <= 0.20 {
                placeholder_hits += 1;
            } else if cov <= 0.20 {
                gap_hits += 1;
            } else {
                conflict_hits += 1;
            }
        }
        let score = (placeholder_hits as i64) * 3 + (gap_hits as i64) * 2 + (dup_hits as i64)
            - (conflict_hits as i64) * 4;
        (placeholder_hits, gap_hits, dup_hits, conflict_hits, score)
    };

    let mut best_offset = 0i64;
    let mut best_stats = evaluate_offset(0);
    if !hash_match {
        // Only adopt a non-zero alignment shift when it produces genuine anchor evidence
        // (placeholder hits or matching-text hits), never merely to slide conflicting wrong-cut
        // dialogue into adjacent silence.
        for off in (-2000..=2000).step_by(100) {
            if off == 0 {
                continue;
            }
            let stats = evaluate_offset(off);
            let has_anchors = stats.0 >= 2 || stats.2 >= 2;
            let anchor_gain = (stats.0 + stats.2) > (best_stats.0 + best_stats.2);
            if has_anchors
                && anchor_gain
                && (stats.4 > best_stats.4
                    || (stats.4 == best_stats.4 && off.abs() < best_offset.abs()))
            {
                best_offset = off;
                best_stats = stats;
            }
        }
    }

    let (placeholder_hits, gap_hits, _dup_hits, conflict_hits, _) = best_stats;
    let total = cand.len() as f64;
    let novel_count = placeholder_hits + gap_hits;
    let novel_ratio = novel_count as f64 / total;
    let conflict_ratio = conflict_hits as f64 / total;

    let full_span = (full.last().unwrap().end_ms - full.first().unwrap().start_ms).max(1);
    let cand_span = (cand.last().unwrap().end_ms - cand.first().unwrap().start_ms).max(0);
    let span_ratio = cand_span as f64 / full_span as f64;

    let affirmative = explicit
        || placeholder_hits >= 2
        || (novel_count >= 12
            && (span_ratio >= MIN_SPAN_RATIO || cand_span >= MIN_CLUSTER_SPAN_MS));

    let accepted = conflict_ratio <= MAX_CONFLICT_RATIO
        && novel_count >= MIN_FORCED_CUES
        && novel_ratio >= MIN_NOVEL_RATIO
        && affirmative;

    ForcedEval {
        accepted,
        best_offset_ms: best_offset,
        novel_count,
        novel_ratio,
        conflict_ratio,
        placeholder_hits,
    }
}

/// Team-Fable never-stack half-open `[start, end)` interval-sweep merger.
///
/// Full owns its dialogue intervals; Forced fills gaps and yields bracketed SDH placeholder cues,
/// with 5 s recent-primary sticky duplicate suppression and anti-flicker fragment filtering.
pub fn merge_full_and_forced(
    full: &[TimedCue],
    forced: &[TimedCue],
    offset_ms: i64,
) -> Vec<TimedCue> {
    if forced.is_empty() {
        return full.to_vec();
    }
    if full.is_empty() {
        return forced
            .iter()
            .filter_map(|c| {
                let s = (c.start_ms + offset_ms).max(0);
                let e = (c.end_ms + offset_ms).max(0);
                (e > s).then(|| TimedCue {
                    start_ms: s,
                    end_ms: e,
                    settings: c.settings.clone(),
                    lines: c.lines.clone(),
                })
            })
            .collect();
    }

    // Precompute primary non-placeholder normalized dialogue for 5 s sticky duplicate suppression.
    let full_norms: Vec<(i64, i64, String)> = full
        .iter()
        .filter(|c| !is_all_placeholder_cue(c))
        .map(|c| {
            let dialogue: Vec<&str> = c
                .lines
                .iter()
                .map(|l| l.as_str())
                .filter(|l| !is_placeholder_line(l))
                .collect();
            (
                c.start_ms,
                c.end_ms,
                normalize_for_dedup(&dialogue.join(" ")),
            )
        })
        .collect();

    // Shift and filter out sticky-duplicate Forced cues (matches Kotlin's 5 s history + sticky drop).
    let surviving_forced: Vec<(TimedCue, i64)> = forced
        .iter()
        .filter_map(|c| {
            let s = (c.start_ms + offset_ms).max(0);
            let e = (c.end_ms + offset_ms).max(0);
            if e <= s {
                return None;
            }
            let cnorm = normalize_for_dedup(&c.lines.join(" "));
            if !cnorm.is_empty() {
                let is_dup = full_norms.iter().any(|(fs, fe, fnorm)| {
                    *fe >= s - DEDUP_HISTORY_MS && *fs <= e && texts_match(&cnorm, fnorm)
                });
                if is_dup {
                    return None;
                }
            }
            Some((
                TimedCue {
                    start_ms: s,
                    end_ms: e,
                    settings: c.settings.clone(),
                    lines: c.lines.clone(),
                },
                e - s,
            ))
        })
        .collect();

    if surviving_forced.is_empty() {
        return full.to_vec();
    }

    // Yield whole all-placeholder Full cues (e.g. `- [speaks Harkonnen]`) whenever a surviving
    // Forced translation overlaps them, so a 100 ms boundary difference never flashes the
    // placeholder right before or after the translation.
    let active_full_pool: Vec<&TimedCue> = full
        .iter()
        .filter(|fc| {
            if !is_all_placeholder_cue(fc) {
                return true;
            }
            let dur = (fc.end_ms - fc.start_ms).max(1);
            let overlapped = surviving_forced.iter().any(|(sc, _)| {
                let ov = fc.end_ms.min(sc.end_ms) - fc.start_ms.max(sc.start_ms);
                ov >= 200 || (ov > 0 && (ov as f64) / (dur as f64) >= 0.25)
            });
            !overlapped
        })
        .collect();

    // Collect all boundary points for half-open [t_i, t_{i+1}) sweep.
    let mut points: Vec<i64> =
        Vec::with_capacity((active_full_pool.len() + surviving_forced.len()) * 2);
    for c in &active_full_pool {
        points.push(c.start_ms);
        points.push(c.end_ms);
    }
    for (c, _) in &surviving_forced {
        points.push(c.start_ms);
        points.push(c.end_ms);
    }
    points.sort_unstable();
    points.dedup();

    // Track whether an emitted slice came from Forced (so we can drop tiny clipped edge slivers).
    #[derive(Clone, PartialEq, Eq)]
    struct Slice {
        start_ms: i64,
        end_ms: i64,
        settings: String,
        lines: Vec<String>,
        from_forced: bool,
        orig_dur_ms: i64,
    }

    let mut slices: Vec<Slice> = Vec::new();
    for win in points.windows(2) {
        let (a, b) = (win[0], win[1]);
        if b <= a {
            continue;
        }
        let active_full: Vec<&TimedCue> = active_full_pool
            .iter()
            .copied()
            .filter(|c| c.start_ms <= a && c.end_ms >= b)
            .collect();
        let active_forced: Vec<&(TimedCue, i64)> = surviving_forced
            .iter()
            .filter(|(c, _)| c.start_ms <= a && c.end_ms >= b)
            .collect();

        let use_forced = !active_forced.is_empty()
            && (active_full.is_empty() || active_full.iter().all(|c| is_all_placeholder_cue(c)));

        if use_forced {
            let mut lines = Vec::new();
            let mut settings = String::new();
            let mut orig_dur = 0i64;
            for (c, dur) in active_forced {
                if settings.is_empty() && !c.settings.is_empty() {
                    settings = c.settings.clone();
                }
                orig_dur = orig_dur.max(*dur);
                lines.extend(c.lines.iter().cloned());
            }
            if !lines.is_empty() {
                if let Some(prev) = slices.last_mut()
                    && prev.end_ms == a
                    && prev.from_forced
                    && prev.settings == settings
                    && prev.lines == lines
                {
                    prev.end_ms = b;
                    continue;
                }
                slices.push(Slice {
                    start_ms: a,
                    end_ms: b,
                    settings,
                    lines,
                    from_forced: true,
                    orig_dur_ms: orig_dur,
                });
            }
        } else if !active_full.is_empty() {
            let mut lines = Vec::new();
            let mut settings = String::new();
            for c in active_full {
                if settings.is_empty() && !c.settings.is_empty() {
                    settings = c.settings.clone();
                }
                lines.extend(c.lines.iter().cloned());
            }
            if !lines.is_empty() {
                if let Some(prev) = slices.last_mut()
                    && prev.end_ms == a
                    && !prev.from_forced
                    && prev.settings == settings
                    && prev.lines == lines
                {
                    prev.end_ms = b;
                    continue;
                }
                slices.push(Slice {
                    start_ms: a,
                    end_ms: b,
                    settings,
                    lines,
                    from_forced: false,
                    orig_dur_ms: 0,
                });
            }
        }
    }

    slices
        .into_iter()
        .filter(|s| {
            let dur = s.end_ms - s.start_ms;
            if dur < MIN_FRAGMENT_MS {
                return false;
            }
            // Drop tiny clipped Forced edge slivers (< 250 ms) unless the original Forced cue was that short.
            if s.from_forced && dur < MIN_FORCED_SLIVER_MS && s.orig_dur_ms >= MIN_FORCED_SLIVER_MS
            {
                return false;
            }
            true
        })
        .map(|s| TimedCue {
            start_ms: s.start_ms,
            end_ms: s.end_ms,
            settings: s.settings,
            lines: s.lines,
        })
        .collect()
}

fn union_duration_ms(cues: &[TimedCue]) -> i64 {
    if cues.is_empty() {
        return 0;
    }
    let mut total = 0i64;
    let mut cur_s = cues[0].start_ms;
    let mut cur_e = cues[0].end_ms;
    for c in &cues[1..] {
        if c.start_ms <= cur_e {
            cur_e = cur_e.max(c.end_ms);
        } else {
            total += (cur_e - cur_s).max(0);
            cur_s = c.start_ms;
            cur_e = c.end_ms;
        }
    }
    total + (cur_e - cur_s).max(0)
}

fn parse_vtt_ms(raw: &str) -> Option<i64> {
    let cleaned = raw.trim().replace(',', ".");
    let parts: Vec<&str> = cleaned.split(':').collect();
    let (h, m, s) = match parts.as_slice() {
        [h, m, s] => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?, s),
        [m, s] => (0i64, m.parse::<i64>().ok()?, s),
        _ => return None,
    };
    let (sec_str, frac_str) = s.split_once('.').unwrap_or((s, "0"));
    let sec = sec_str.parse::<i64>().ok()?;
    let ms = match frac_str.len() {
        0 => 0,
        1 => frac_str.parse::<i64>().ok()? * 100,
        2 => frac_str.parse::<i64>().ok()? * 10,
        _ => frac_str[..3].parse::<i64>().ok()?,
    };
    Some(((h * 3600 + m * 60 + sec) * 1000) + ms)
}

fn format_vtt_ts(ms: i64) -> String {
    let ms = ms.max(0) as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

fn format_srt_ts(ms: i64) -> String {
    let ms = ms.max(0) as u64;
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(start_ms: i64, end_ms: i64, text: &str) -> TimedCue {
        TimedCue {
            start_ms,
            end_ms,
            settings: String::new(),
            lines: text.lines().map(str::to_string).collect(),
        }
    }

    /// Generates a Dune-shaped 360-cue Full SDH movie track spanning 2 hours with periodic gaps and placeholders.
    fn dune_full_track() -> Vec<TimedCue> {
        let mut out = Vec::new();
        for i in 0..360 {
            let base = i * 20_000; // every 20s -> 2 hours
            if i % 30 == 5 {
                out.push(cue(base, base + 2_500, "- [speaks Harkonnen]"));
            } else if i % 30 != 15 {
                // Leave gaps at i % 30 == 15 for Fremen speech
                out.push(cue(
                    base,
                    base + 2_500,
                    &format!("English dialogue line number {i}."),
                ));
            }
        }
        out
    }

    #[test]
    fn classifies_unflagged_dune_forced_track_as_forced() {
        let full = dune_full_track();
        let mut forced = Vec::new();
        for i in (0..360).step_by(30) {
            let hark = (i + 5) * 20_000;
            let fremen = (i + 15) * 20_000;
            forced.push(cue(hark, hark + 2_400, "Bring me the Baron."));
            forced.push(cue(fremen, fremen + 2_400, "Lisan al Gaib!"));
        }
        // Unflagged (`provider_forced = false, label_forced = false`)!
        let eval = classify_forced_companion(&full, &forced, false, false, false);
        assert!(
            eval.accepted,
            "Unflagged Dune forced track must be accepted: {eval:?}"
        );
        assert!(eval.placeholder_hits >= 10);
        assert!(eval.conflict_ratio <= 0.05);
    }

    #[test]
    fn rejects_truncated_partial_copy_of_full_track() {
        let full = dune_full_track();
        // First 25 cues copied from Full -> sparse (<30%), but all duplicates (0 novel cues)!
        let partial: Vec<TimedCue> = full.iter().take(25).cloned().collect();
        let eval = classify_forced_companion(&full, &partial, false, false, false);
        assert!(
            !eval.accepted,
            "Truncated partial copy must be rejected: {eval:?}"
        );
    }

    #[test]
    fn rejects_wrong_cut_or_mismatched_translation() {
        let full = dune_full_track();
        // Different dialogue landing directly on top of Full dialogue timestamps -> high conflict!
        let wrong_cut: Vec<TimedCue> = full
            .iter()
            .filter(|c| !is_all_placeholder_cue(c))
            .step_by(15)
            .map(|c| {
                cue(
                    c.start_ms,
                    c.end_ms,
                    "Completely unrelated line from wrong movie",
                )
            })
            .collect();
        let eval = classify_forced_companion(&full, &wrong_cut, true, false, false);
        assert!(
            !eval.accepted,
            "Wrong-cut file must be rejected even if flagged forced: {eval:?}"
        );
        assert!(eval.conflict_ratio > 0.8);
    }

    #[test]
    fn interval_sweep_merges_gaps_yields_placeholders_and_never_stacks() {
        let full = vec![
            cue(1_000, 3_000, "Look at the desert."),
            cue(6_000, 8_000, "- [speaks Harkonnen]"),
            cue(10_000, 12_000, "The sleeper must awaken."),
            cue(15_000, 17_000, "Hold the ridge."),
        ];
        let forced = vec![
            cue(4_000, 5_500, "Lisan al Gaib!"),             // gap -> show
            cue(6_000, 8_000, "Bring me the Baron."),        // placeholder -> yield
            cue(10_300, 12_300, "The sleeper must awaken."), // offset dup -> suppress including tail
            cue(15_000, 17_000, "ARRAKEEN SIGN"), // overlaps real dialogue -> never stack
        ];

        let merged = merge_full_and_forced(&full, &forced, 0);
        let texts: Vec<String> = merged.iter().map(|c| c.lines.join("\n")).collect();
        assert_eq!(
            texts,
            vec![
                "Look at the desert.",
                "Lisan al Gaib!",
                "Bring me the Baron.",
                "The sleeper must awaken.",
                "Hold the ridge.",
            ]
        );
    }

    #[test]
    fn format_webvtt_applies_watch_offset_once_and_clips_at_zero() {
        let cues = vec![
            cue(2_000, 4_000, "Before catch point"),
            cue(4_500, 7_000, "Spans catch point"),
            cue(10_000, 12_000, "After catch point"),
        ];
        let vtt = format_webvtt(&cues, 5_000);
        assert!(!vtt.contains("Before catch point"));
        assert!(vtt.contains("00:00:00.000 --> 00:00:02.000\nSpans catch point"));
        assert!(vtt.contains("00:00:05.000 --> 00:00:07.000\nAfter catch point"));
    }
}
