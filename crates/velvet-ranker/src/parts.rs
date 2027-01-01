//! Episodes stored as several files: `Show S01E08 Part 1 Title.mkv`, `Show - S01E08 - pt2.mkv`.
//!
//! A part number in one name proves nothing, since titles have them too. Only a
//! file called part 1 next to another part of the same episode makes a split.

use std::cmp::Reverse;

use velvet_proto::{EpisodePart, EpisodeParts, StreamCandidate};

use crate::{KernelRelease, codes::TAG_HDTV};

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
    /// The segment title behind the number.
    pub title: Option<String>,
    /// The episode title in front of the number, in lowercase words. `Pilot
    /// Part 1` and `Finale Part 2` are two episodes, not two parts.
    pub heading: String,
    /// Who released the file, in lowercase.
    pub group: Option<String>,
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

/// Which tokens only describe the release: tags, and what belongs to one,
/// such as the second half of `WEB-DL`, `H.264` and `DDP5.1`.
fn release_words(all: &[Token]) -> Vec<bool> {
    const ENDINGS: &[&str] = &["dl", "rip", "ray", "hd", "ma", "264", "265"];
    let mut words: Vec<bool> = Vec::with_capacity(all.len());
    for (i, token) in all.iter().enumerate() {
        let after = i > 0 && words[i - 1];
        let digit = token.text.len() == 1 && token.text.as_bytes()[0].is_ascii_digit();
        words.push(
            is_tag(all, i)
                || (after && (digit || ENDINGS.iter().any(|w| token.is(w))))
                || (token.is("web") && (after || (i + 1 < all.len() && is_tag(all, i + 1)))),
        );
    }
    words
}

/// The group in front of a part number: `1080p.x264-GRP.pt1` or `[GRP] pt1`.
/// A hyphen inside a title doesn't follow a release tag.
fn leading_group(
    stem: &str,
    all: &[Token],
    release: &[bool],
    mut range: std::ops::Range<usize>,
) -> Option<usize> {
    range.find(|&i| {
        let Some(previous) = i.checked_sub(1) else {
            return false;
        };
        let token = &all[i];
        let before = &stem[all[previous].end()..token.start];
        !release[i]
            && !token.text.bytes().all(|b| b.is_ascii_digit())
            && ((before.ends_with('[') && stem[token.end()..].starts_with(']'))
                || (before == "-" && (release[previous] || written_like_group(stem, token))))
    })
}

/// `NTb` or `GRP1` in a name that isn't written in plain words.
fn written_like_group(stem: &str, token: &Token) -> bool {
    !stem.contains(' ')
        && (token.text.chars().filter(|c| c.is_uppercase()).count() > 1
            || token.text.bytes().any(|b| b.is_ascii_digit()))
}

/// The group at the end of a name, as the token it is: `1080p.x264-GRP` or
/// `[GRP]`. A dash can also lead into a title, so without a release tag in
/// front only what is written like a group (`NTb`, `GRP1`) counts as one.
fn trailing_group(stem: &str, all: &[Token], last: usize) -> Option<usize> {
    let i = all.len().checked_sub(1).filter(|&i| i > last)?;
    let token = &all[i];
    let (before, after) = (&stem[all[i - 1].end()..token.start], &stem[token.end()..]);
    let numeric = token.text.bytes().all(|b| b.is_ascii_digit());
    if numeric || is_tag(all, i) {
        return None;
    }
    if before.ends_with('[') && after.trim() == "]" {
        // Fansubs close with the checksum of this one file.
        let crc = token.text.len() == 8 && token.text.bytes().all(|b| b.is_ascii_hexdigit());
        return (!crc).then_some(i);
    }
    // WEB-DL, Blu-ray and DTS-HD end in a dash and a word too.
    let word = ["dl", "rip", "ray", "hd", "ma", "x"]
        .iter()
        .any(|w| token.is(w));
    let tagged = (last + 1..i).any(|k| is_tag(all, k));
    (before == "-" && after.is_empty() && !word && (tagged || written_like_group(stem, token)))
        .then_some(i)
}

/// Read the part number of a file name. It counts right after the episode
/// label, or at the end of the name; release tags may surround it.
pub fn parse_part(filename: &str) -> Option<PartLabel> {
    let stem = match filename.rsplit_once('.') {
        Some((stem, ext)) if EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)) => stem,
        _ => filename,
    };
    // [GRP] Show - 08 - Part 1
    let (leading, stem) = stem
        .strip_prefix('[')
        .and_then(|s| s.split_once(']'))
        .filter(|(group, rest)| {
            group.contains(char::is_alphanumeric) && rest.contains(char::is_alphanumeric)
        })
        .map_or((None, stem), |(group, rest)| (Some(group), rest));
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
    let release = release_words(&all);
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
        let group = leading_group(stem, &all, &release, first..i);
        let after_label = episode.is_some() && (first..i).all(|k| release[k] || Some(k) == group);
        let at_end = last + 1 == all.len()
            || is_tag(&all, last + 1)
            || trailing_group(stem, &all, last) == Some(last + 1);
        if after_label || (at_end && i > 0) {
            found = Some((i, number, total, last));
            if after_label {
                break;
            }
        }
    }
    let (marker, number, total, last) = found?;
    let in_front = leading_group(stem, &all, &release, first..marker);
    let words = |range: std::ops::Range<usize>, everything: bool| {
        range
            .filter(|&k| everything || !(release[k] || Some(k) == in_front))
            .map(|k| all[k].text.to_lowercase())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let group = trailing_group(stem, &all, last);
    Some(PartLabel {
        base: words(0..if episode.is_some() { first } else { marker }, true),
        number,
        total,
        title: title(stem, &all, last, group),
        heading: if episode.is_some() {
            words(first..marker, false)
        } else {
            String::new()
        },
        group: group
            .or(in_front)
            .map(|i| all[i].text)
            .or(leading)
            .map(|g| g.trim().to_lowercase()),
    })
}

/// `Part 1-3`, `Part 1 & 2` and `Part 1 and Part 2`. A title may also start
/// with a number, so behind a dash and a number only tags make it a range.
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
    other > number
        && (and
            || joint == "&"
            || joint == "+"
            || (matches!(joint, "-" | "–")
                && (end + 1 == all.len()
                    || is_tag(all, end + 1)
                    || trailing_group(stem, all, end) == Some(end + 1))))
}

fn title(stem: &str, all: &[Token], last: usize, group: Option<usize>) -> Option<String> {
    let end = (last + 1..all.len())
        .find(|&i| is_tag(all, i) || Some(i) == group)
        .map_or(stem.len(), |i| all[i].start);
    let text = &stem[all[last].end()..end];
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

/// What a file name says about the release a part comes from. An empty field
/// is silence, not a difference.
#[derive(Clone)]
struct Release {
    group: Option<String>,
    height: u16,
    source: u8,
    codec: u8,
    hdr: u8,
}

impl Release {
    fn of(c: &StreamCandidate, label: &PartLabel) -> Self {
        let name = KernelRelease::parse(&c.raw_title, c.filename.as_deref());
        Self {
            group: c
                .release_group
                .as_ref()
                .map(|g| g.to_lowercase())
                .or_else(|| label.group.clone()),
            height: name.height,
            source: if name.source == 0 && name.tags & TAG_HDTV != 0 {
                u8::MAX
            } else {
                name.source
            },
            codec: name.codec,
            hdr: name.hdr,
        }
    }

    /// Nothing in the two names rules out that they are one release.
    fn fits(&self, other: &Self) -> bool {
        fn agree<T: PartialEq + Default>(a: &T, b: &T) -> bool {
            a == b || *a == T::default() || *b == T::default()
        }
        agree(&self.group, &other.group)
            && agree(&self.height, &other.height)
            && agree(&self.source, &other.source)
            && agree(&self.codec, &other.codec)
    }

    /// How alike two names are, the strongest evidence first.
    fn likeness(&self, other: &Self) -> [bool; 5] {
        [
            self.group == other.group,
            self.height == other.height,
            self.source == other.source,
            self.codec == other.codec,
            self.hdr == other.hdr,
        ]
    }

    /// Learn from a part what the others didn't say.
    fn merge(&mut self, other: &Self) {
        fn fill<T: PartialEq + Default + Clone>(a: &mut T, b: &T) {
            if *a == T::default() {
                a.clone_from(b);
            }
        }
        fill(&mut self.group, &other.group);
        fill(&mut self.height, &other.height);
        fill(&mut self.source, &other.source);
        fill(&mut self.codec, &other.codec);
    }
}

struct Member {
    index: usize,
    label: PartLabel,
    release: Release,
}

/// One copy of an episode, as positions in its set. Starts with part 1.
struct Copy {
    parts: Vec<usize>,
    release: Release,
}

/// Give each later part to at most one part 1, the most alike pairs first.
/// Ties go to the better ranked file.
fn match_copies(members: &[Member]) -> Vec<Copy> {
    let mut copies: Vec<Copy> = members
        .iter()
        .enumerate()
        .filter(|(_, m)| m.label.number == 1)
        .map(|(i, m)| Copy {
            parts: vec![i],
            release: m.release.clone(),
        })
        .collect();
    let mut pairs: Vec<_> = copies
        .iter()
        .enumerate()
        .flat_map(|(at, copy)| {
            members
                .iter()
                .enumerate()
                .filter(|(_, m)| m.label.number > 1 && copy.release.fits(&m.release))
                .map(move |(i, m)| (Reverse(copy.release.likeness(&m.release)), at, i))
        })
        .collect();
    pairs.sort_unstable();
    let mut claimed = vec![false; members.len()];
    for (_, at, i) in pairs {
        let copy = &mut copies[at];
        let number = members[i].label.number;
        if claimed[i]
            || copy.parts.iter().any(|&p| members[p].label.number == number)
            // Another part may have settled the release since.
            || !copy.release.fits(&members[i].release)
        {
            continue;
        }
        claimed[i] = true;
        copy.parts.push(i);
        copy.release.merge(&members[i].release);
    }
    for copy in &mut copies {
        copy.parts.sort_by_key(|&i| members[i].label.number);
    }
    copies
}

/// The split episodes in a ranked list.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SplitEpisodes {
    /// Every copy with at least two parts, the best ranked first.
    pub copies: Vec<EpisodeParts>,
    /// The ids of all files that continue an episode and can't start it. That
    /// includes parts whose own beginning is missing.
    pub continuations: Vec<String>,
}

/// Put the parts of every split episode in playback order within an already
/// ranked list, and report them. Each copy stands where its best part ranked,
/// so an automatic pick can only ever start at part 1. Without a part 1 and
/// another part of the same episode, nothing changes.
///
/// `scope` names the folder or library a file is in. Files for which it is
/// `None` are never grouped.
pub fn order_episode_parts(
    candidates: &mut Vec<StreamCandidate>,
    scope: impl Fn(&StreamCandidate) -> Option<String>,
) -> SplitEpisodes {
    let mut sets: Vec<([String; 3], Vec<Member>)> = Vec::new();
    for (index, c) in candidates.iter().enumerate() {
        let Some(scope) = scope(c) else { continue };
        let Some(label) = parse_part(c.filename.as_deref().unwrap_or(&c.raw_title)) else {
            continue;
        };
        let key = [scope, label.base.clone(), label.heading.clone()];
        let member = Member {
            index,
            release: Release::of(c, &label),
            label,
        };
        match sets.iter_mut().find(|(k, _)| *k == key) {
            Some((_, members)) => members.push(member),
            None => sets.push((key, vec![member])),
        }
    }

    // Rows that move together, by the rank they take. The second number puts
    // what has to follow a row behind it.
    let mut blocks: Vec<((usize, usize), Vec<usize>)> = Vec::new();
    let mut placed = vec![false; candidates.len()];
    let mut ranked = Vec::new();
    let mut continuations = Vec::new();
    for (_, members) in sets {
        let mut starts = Vec::new();
        let mut claimed = vec![false; members.len()];
        for copy in match_copies(&members) {
            let first = members[copy.parts[0]].index;
            if copy.parts.len() == 1 {
                starts.push((first, copy));
                continue;
            }
            for &i in &copy.parts {
                claimed[i] = true;
                placed[members[i].index] = true;
            }
            let parts: Vec<&Member> = copy.parts.iter().map(|&i| &members[i]).collect();
            let total = parts
                .iter()
                .map(|m| m.label.number.max(m.label.total.unwrap_or(0)))
                .max()
                .unwrap_or(1);
            let mut anchor = first;
            // If this screen can't play the start, the copy is no choice.
            if candidates[first].score > 0 {
                let playable = || {
                    parts
                        .iter()
                        .map(|m| m.index)
                        .filter(|&i| candidates[i].score > 0)
                };
                anchor = playable().min().unwrap_or(first);
                // One copy has one score, or a client that sorts by it would
                // put the largest part first again.
                let best = playable().map(|i| candidates[i].score).max();
                for i in playable().collect::<Vec<_>>() {
                    candidates[i].score = best.unwrap_or(candidates[i].score);
                }
            }
            for m in &parts {
                let line = format!("Part {} of {total}", m.label.number);
                describe(&mut candidates[m.index], line);
            }
            continuations.extend(parts[1..].iter().map(|m| candidates[m.index].id.clone()));
            blocks.push(((anchor, 0), parts.iter().map(|m| m.index).collect()));
            ranked.push((
                anchor,
                EpisodeParts {
                    total,
                    parts: parts
                        .iter()
                        .map(|m| EpisodePart {
                            candidate_id: candidates[m.index].id.clone(),
                            part: m.label.number,
                            title: m.label.title.clone(),
                        })
                        .collect(),
                },
            ));
            starts.push((anchor, copy));
        }
        // A later part that no copy continues with still isn't the beginning.
        // It stays out of every copy and behind the best part 1.
        for (i, m) in members.iter().enumerate() {
            if m.label.number == 1 || claimed[i] {
                continue;
            }
            let Some((anchor, first)) = starts
                .iter()
                .map(|(anchor, copy)| (*anchor, members[copy.parts[0]].index))
                .min()
            else {
                continue;
            };
            continuations.push(candidates[m.index].id.clone());
            describe(&mut candidates[m.index], format!("Part {}", m.label.number));
            if m.index < anchor {
                placed[m.index] = true;
                blocks.push(((anchor, m.index + 1), vec![m.index]));
                if candidates[first].score > 0 {
                    candidates[m.index].score =
                        candidates[m.index].score.min(candidates[first].score);
                }
            }
        }
    }
    if continuations.is_empty() {
        return SplitEpisodes::default();
    }

    blocks.extend(
        (0..candidates.len())
            .filter(|&i| !placed[i])
            .map(|i| ((i, 0), vec![i])),
    );
    blocks.sort_by_key(|(at, _)| *at);
    let mut rows: Vec<_> = candidates.drain(..).map(Some).collect();
    candidates.extend(
        blocks
            .into_iter()
            .flat_map(|(_, block)| block)
            .filter_map(|i| rows[i].take()),
    );
    ranked.sort_by_key(|(anchor, _)| *anchor);
    SplitEpisodes {
        copies: ranked.into_iter().map(|(_, copy)| copy).collect(),
        continuations,
    }
}

/// Say which part a row is in front of its line of hardware truth.
fn describe(c: &mut StreamCandidate, mut line: String) {
    if let Some(rest) = &c.provenance {
        line.push_str(" · ");
        line.push_str(rest);
    }
    c.provenance = Some(line);
}
