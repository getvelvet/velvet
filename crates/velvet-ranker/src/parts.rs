//! Episodes stored as several files: `Show S01E08 Part 1 Title.mkv`, `Show - S01E08 - pt2.mkv`.
//!
//! A part number in one name proves nothing, since titles have them too. Only a
//! file called part 1 next to another part of the same episode makes a split.

use velvet_proto::{EpisodePart, EpisodeParts, StreamCandidate};

/// A higher number is a year, a resolution or part of a title.
const MAX_PART: u16 = 30;
const MAX_TITLE_CHARS: usize = 80;

const EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "ts", "m2ts", "mov", "webm", "wmv", "mpg", "mpeg", "ogm", "vob",
    "flv", "iso",
];

/// Release tags that never start a segment title.
const TAGS: &[&str] = &[
    "4k", "uhd", "bluray", "bdrip", "brrip", "dvdrip", "webrip", "webdl", "hdtv", "remux", "hevc",
    "avc", "av1", "x264", "x265", "h264", "h265", "xvid", "divx", "8bit", "10bit", "hdr", "hdr10",
    "dovi", "aac", "aac2", "ac3", "eac3", "ddp", "ddp2", "ddp5", "ddp7", "dd5", "dts", "truehd",
    "atmos", "flac", "opus", "proper", "repack", "amzn", "dsnp", "atvp", "hmax",
];

/// The part number a file name carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartLabel {
    /// What the parts of one episode have in common, in lowercase words.
    pub base: String,
    pub number: u16,
    /// From `Part 1 of 3`.
    pub total: Option<u16>,
    pub title: Option<String>,
}

#[derive(Clone, Copy)]
struct Token<'a> {
    text: &'a str,
    start: usize,
}

impl Token<'_> {
    fn end(&self) -> usize {
        self.start + self.text.len()
    }

    /// `1` to `30`, written with at most two digits.
    fn part_number(&self) -> Option<u16> {
        (self.text.len() <= 2 && self.text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| self.text.parse().ok())
            .flatten()
            .filter(|n| (1..=MAX_PART).contains(n))
    }

    fn is(&self, word: &str) -> bool {
        self.text.eq_ignore_ascii_case(word)
    }
}

fn tokens(text: &str) -> Vec<Token<'_>> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text
        .char_indices()
        .chain(std::iter::once((text.len(), ' ')))
    {
        match (c.is_alphanumeric(), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push(Token {
                    text: &text[s..i],
                    start: s,
                });
                start = None;
            }
            _ => {}
        }
    }
    out
}

fn digits(text: &str, max: usize) -> Option<&str> {
    let n = text.bytes().take_while(u8::is_ascii_digit).count();
    (1..=max).contains(&n).then(|| &text[n..])
}

/// `text` without a leading ASCII `word`, in any case.
fn strip_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    text.get(..word.len())
        .filter(|head| head.eq_ignore_ascii_case(word))
        .map(|_| &text[word.len()..])
}

/// Fansub revisions belong to the label: `S01E08v2`.
fn strip_version(rest: &str) -> &str {
    strip_word(rest, "v")
        .and_then(|t| digits(t, 1))
        .unwrap_or(rest)
}

/// What follows `S01E08`, `S01E08E09` or `1x08` in this token.
fn numbered_episode(token: &str) -> Option<&str> {
    if let Some(mut rest) = strip_word(token, "s")
        .and_then(|t| digits(t, 4))
        .and_then(|t| strip_word(t, "e"))
        .and_then(|t| digits(t, 4))
    {
        while let Some(next) = strip_word(rest, "e").and_then(|t| digits(t, 4)) {
            rest = next;
        }
        return Some(strip_version(rest));
    }
    strip_word(digits(token, 2)?, "x")
        .and_then(|t| digits(t, 3))
        .map(strip_version)
}

/// Where the episode label ends, in bytes. A release that names its season
/// and episode wins over a bare `E08`, `Episode 8` or ` - 08`.
fn episode_end(stem: &str, tokens: &[Token]) -> Option<usize> {
    let ends_cleanly = |rest: &str| rest.is_empty() || glued_part(rest).is_some();
    let strong = tokens.iter().enumerate().find_map(|(i, t)| {
        let rest = numbered_episode(t.text)?;
        ends_cleanly(rest).then(|| (i, t.end() - rest.len()))
    });
    if let Some((mut i, mut end)) = strong {
        // S01E08-E09 and S01E08-09.
        while let Some(next) = tokens.get(i + 1)
            && end == tokens[i].end()
            && &stem[end..next.start] == "-"
            && digits(strip_word(next.text, "e").unwrap_or(next.text), 3) == Some("")
        {
            i += 1;
            end = next.end();
        }
        return Some(end);
    }
    let weak = tokens.iter().enumerate().find_map(|(i, t)| {
        for word in ["episode", "ep", "e"] {
            let Some(rest) = strip_word(t.text, word) else {
                continue;
            };
            if let Some(tail) = digits(rest, 4)
                .map(strip_version)
                .filter(|tail| ends_cleanly(tail))
            {
                return Some(t.end() - tail.len());
            }
            if rest.is_empty()
                && word != "e"
                && let Some(next) = tokens.get(i + 1)
                && digits(next.text, 4) == Some("")
            {
                return Some(next.end());
            }
        }
        None
    });
    // Fansubs: `Show - 08`.
    weak.or_else(|| {
        tokens.windows(2).find_map(|w| {
            (stem[w[0].end()..w[1].start].trim() == "-"
                && digits(w[1].text, 3).map(strip_version) == Some(""))
            .then(|| w[1].end())
        })
    })
}

/// The number in `part1` or `pt01`.
fn glued_part(token: &str) -> Option<u16> {
    let rest = strip_word(token, "part").or_else(|| strip_word(token, "pt"))?;
    Token {
        text: rest,
        start: 0,
    }
    .part_number()
}

/// The number of a part named at token `i`, and the last token it takes.
fn part_at(stem: &str, all: &[Token], i: usize) -> Option<(u16, usize)> {
    let token = all.get(i)?;
    if let Some(n) = glued_part(token.text) {
        return Some((n, i));
    }
    let next = all.get(i + 1)?;
    ((token.is("part") || token.is("pt"))
        && stem[token.end()..next.start]
            .chars()
            .all(|c| c.is_whitespace() || "._-#(".contains(c)))
    .then(|| next.part_number())
    .flatten()
    .map(|n| (n, i + 1))
}

fn is_tag(tokens: &[Token], i: usize) -> bool {
    let token = &tokens[i];
    let next = |words: &[&str]| {
        tokens
            .get(i + 1)
            .is_some_and(|n| words.iter().any(|w| n.is(w)))
    };
    TAGS.iter().any(|tag| token.is(tag))
        || digits(token.text, 4).is_some_and(|rest| {
            token.text.len() >= 4 && (rest.eq_ignore_ascii_case("p") || rest == "i")
        })
        || (token.is("web") && next(&["dl", "rip"]))
        || (token.is("blu") && next(&["ray"]))
        || ((token.is("h") || token.is("x")) && next(&["264", "265"]))
}

/// Read the part number of a file name. It counts right after the episode
/// label, or at the end of the name; release tags may surround it.
pub fn parse_part(filename: &str) -> Option<PartLabel> {
    let stem = match filename.rsplit_once('.') {
        Some((stem, ext)) if EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)) => stem,
        _ => filename,
    };
    let mut all = tokens(stem);
    let episode = episode_end(stem, &all);
    if let Some(end) = episode {
        // `S01E08pt1` is a label and a part.
        if let Some(i) = all.iter().position(|t| t.start < end && end < t.end()) {
            let Token { text, start } = all[i];
            all[i].text = &text[..end - start];
            all.insert(
                i + 1,
                Token {
                    text: &text[end - start..],
                    start: end,
                },
            );
        }
    }
    let first = episode.map_or(0, |end| all.iter().take_while(|t| t.start < end).count());
    let mut found = None;
    for i in first..all.len() {
        let Some((number, last)) = part_at(stem, &all, i) else {
            continue;
        };
        let (mut total, mut last) = (None, last);
        if all.get(last + 1).is_some_and(|t| t.is("of"))
            && let Some(n) = all.get(last + 2).and_then(Token::part_number)
        {
            if n < number {
                continue;
            }
            total = Some(n);
            last += 2;
        }
        if total.is_none() && is_range(stem, &all, last, number) {
            // One file with both parts is a whole episode.
            return None;
        }
        let after_label = episode.is_some() && (first..i).all(|k| is_tag(&all, k));
        let at_end = last + 1 == all.len()
            || is_tag(&all, last + 1)
            // Show.S01E08.Title.Part.1-GRP
            || (last + 2 == all.len()
                && !stem.contains(' ')
                && stem[all[last].end()..].starts_with('-'));
        if after_label || (at_end && i > 0) {
            found = Some((i, number, total, last));
            if after_label {
                break;
            }
        }
    }
    let (marker, number, total, last) = found?;
    let base: Vec<_> = all[..if episode.is_some() { first } else { marker }]
        .iter()
        .map(|t| t.text.to_lowercase())
        .collect();
    Some(PartLabel {
        base: base.join(" "),
        number,
        total,
        title: title(stem, &all, last),
    })
}

/// `Part 1-2`, `Part 1 & 2` and `Part 1 and Part 2`. A title may also start
/// with a number, so a dash needs the very next one and only tags behind it.
fn is_range(stem: &str, all: &[Token], last: usize, number: u16) -> bool {
    let Some(next) = all.get(last + 1) else {
        return false;
    };
    let joint = stem[all[last].end()..next.start].trim();
    let and = next.is("and");
    let at = last + 1 + usize::from(and);
    let Some((other, end)) = part_at(stem, all, at)
        .or_else(|| all.get(at).and_then(Token::part_number).map(|n| (n, at)))
    else {
        return false;
    };
    if and || joint == "&" || joint == "+" {
        return other > number;
    }
    matches!(joint, "-" | "–")
        && other == number + 1
        && (end + 1 == all.len() || is_tag(all, end + 1))
}

fn title(stem: &str, all: &[Token], last: usize) -> Option<String> {
    let rest = last + 1..all.len();
    let end = rest
        .clone()
        .find(|&i| is_tag(all, i))
        .map_or(stem.len(), |i| all[i].start);
    let mut text = &stem[all[last].end()..end];
    if !stem.contains(' ') {
        // Show.S01E08.Part.1-GRP
        if rest.len() == 1 && text.starts_with('-') {
            return None;
        }
        if let Some((head, group)) = text.rsplit_once('-')
            && end == stem.len()
            && !head.is_empty()
            && !group.contains('.')
        {
            text = head;
        }
    }
    let text = text
        .trim_start_matches(|c: char| c.is_whitespace() || "._-–—:,)]".contains(c))
        .trim_end_matches(|c: char| c.is_whitespace() || "._-–—:,([".contains(c));
    let text = if text.contains(' ') {
        text.to_owned()
    } else {
        text.replace(['.', '_'], " ")
    };
    let text: String = text.chars().take(MAX_TITLE_CHARS).collect();
    let text = text.trim_end();
    text.chars()
        .any(char::is_alphanumeric)
        .then(|| text.to_owned())
}

struct Member {
    index: usize,
    label: PartLabel,
}

/// Put the parts of every split episode in playback order within an already
/// ranked list, and report them. Each copy stands where its best part ranked,
/// so an automatic pick can only ever start at part 1. Without a part 1 and
/// another part of the same episode, nothing changes.
///
/// `scope` names the folder or server a file is in. Files for which it is
/// `None` are never grouped.
pub fn order_episode_parts(
    candidates: &mut Vec<StreamCandidate>,
    scope: impl Fn(&StreamCandidate) -> Option<String>,
) -> Vec<EpisodeParts> {
    let mut sets: Vec<((String, String), Vec<Member>)> = Vec::new();
    for (index, c) in candidates.iter().enumerate() {
        let Some(scope) = scope(c) else { continue };
        let Some(label) = parse_part(c.filename.as_deref().unwrap_or(&c.raw_title)) else {
            continue;
        };
        let key = (scope, label.base.clone());
        let member = Member { index, label };
        match sets.iter_mut().find(|(k, _)| *k == key) {
            Some((_, members)) => members.push(member),
            None => sets.push((key, vec![member])),
        }
    }
    sets.retain(|(_, members)| {
        members.iter().any(|m| m.label.number == 1) && members.iter().any(|m| m.label.number > 1)
    });
    if sets.is_empty() {
        return Vec::new();
    }

    let mut blocks: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut placed = vec![false; candidates.len()];
    let mut copies = Vec::new();
    for (_, mut members) in sets {
        // Stable, so the copies of one part keep their rank.
        members.sort_by_key(|m| m.label.number);
        let total = members
            .iter()
            .map(|m| m.label.number.max(m.label.total.unwrap_or(0)))
            .max()
            .unwrap_or(1);
        for m in &members {
            let c = &mut candidates[m.index];
            let line = format!("Part {} of {total}", m.label.number);
            c.provenance = Some(match c.provenance.take() {
                Some(rest) => format!("{line} · {rest}"),
                None => line,
            });
        }
        // A folder can hold the same episode in 1080p and in 4K. Every part 1
        // starts a copy, and continues in its own resolution when it can.
        let mut chains: Vec<Vec<&Member>> = Vec::new();
        for first in members.iter().filter(|m| m.label.number == 1) {
            let height = candidates[first.index].parsed.resolution;
            let mut chain = vec![first];
            for part in members.chunk_by(|a, b| a.label.number == b.label.number) {
                if part[0].label.number > 1 {
                    chain.extend(part.iter().min_by_key(|m| {
                        let c = &candidates[m.index];
                        (c.veto != 0, c.parsed.resolution != height, m.index)
                    }));
                }
            }
            chains.push(chain);
        }
        // Copies of a later part that no part 1 continues with.
        let mut spare: Vec<usize> = members
            .iter()
            .map(|m| m.index)
            .filter(|i| !chains.iter().flatten().any(|m| m.index == *i))
            .collect();
        for chain in chains {
            let first = chain[0].index;
            let mut block: Vec<usize> = chain.iter().map(|m| m.index).collect();
            block.append(&mut spare);
            block.retain(|&i| !std::mem::replace(&mut placed[i], true));
            // If this screen can't play the start, the copy is no choice.
            let mut anchor = first;
            if candidates[first].score > 0 {
                let playable = block.iter().filter(|&&i| candidates[i].score > 0);
                anchor = playable.clone().min().copied().unwrap_or(first);
                let best = playable.map(|&i| candidates[i].score).max();
                // One copy has one score, or a client that sorts by it would
                // put the largest part first again.
                for &i in &block {
                    if candidates[i].score > 0 {
                        candidates[i].score = best.unwrap_or(candidates[i].score);
                    }
                }
            }
            blocks.push((anchor, block));
            copies.push((
                anchor,
                EpisodeParts {
                    total,
                    parts: chain
                        .iter()
                        .map(|m| EpisodePart {
                            candidate_id: candidates[m.index].id.clone(),
                            part: m.label.number,
                            title: m.label.title.clone(),
                        })
                        .collect(),
                },
            ));
        }
    }

    blocks.extend(
        (0..candidates.len())
            .filter(|&i| !placed[i])
            .map(|i| (i, vec![i])),
    );
    blocks.sort_by_key(|(anchor, _)| *anchor);
    let mut rows: Vec<_> = candidates.drain(..).map(Some).collect();
    candidates.extend(
        blocks
            .into_iter()
            .flat_map(|(_, block)| block)
            .filter_map(|i| rows[i].take()),
    );
    copies.sort_by_key(|(anchor, _)| *anchor);
    copies.into_iter().map(|(_, parts)| parts).collect()
}
