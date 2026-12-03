//! Title normalization and search tokenization for local work recall.
//!
//! Turso 0.8 (built without its tantivy `fts` feature, as this workspace
//! requires) has no FTS5, so title search runs on a plain token table:
//!
//! * [`normalize_title`] folds diacritics (romaji macrons included) and
//!   full-width forms to ASCII, lowercases, drops apostrophes, and turns
//!   every other non-alphanumeric run into a single space. It is the stored
//!   `work_titles.norm_title` key.
//! * [`title_tokens`] emits every word, every suffix of each CJK run (so a
//!   prefix probe is a substring search: "巨人" finds "進撃の巨人"), and a
//!   compact form with spaces removed (so "rezero" finds "Re:Zero").
//! * [`query_terms`] splits a user query the same way; each term is matched
//!   as a token prefix and terms are AND-ed.

/// Longest token stored, in bytes (cut on a char boundary).
pub(crate) const MAX_TOKEN_BYTES: usize = 64;
/// Suffix tokens emitted per CJK run.
const MAX_CJK_SUFFIXES: usize = 32;
/// Query terms considered (longest first).
pub(crate) const MAX_QUERY_TERMS: usize = 6;

/// ASCII replacement for a folded character, or `None` to keep it as is.
fn fold(c: char) -> Option<&'static str> {
    Some(match c {
        'À'..='Å' | 'à'..='å' | 'Ā' | 'ā' | 'Ă' | 'ă' | 'Ą' | 'ą' | 'Ǎ' | 'ǎ' => "a",
        'Æ' | 'æ' => "ae",
        'Ç' | 'ç' | 'Ć' | 'ć' | 'Ĉ' | 'ĉ' | 'Ċ' | 'ċ' | 'Č' | 'č' => "c",
        'Ð' | 'ð' | 'Ď' | 'ď' | 'Đ' | 'đ' => "d",
        'È'..='Ë' | 'è'..='ë' | 'Ē' | 'ē' | 'Ĕ' | 'ĕ' | 'Ė' | 'ė' | 'Ę' | 'ę' | 'Ě' | 'ě' => {
            "e"
        }
        'Ĝ' | 'ĝ' | 'Ğ' | 'ğ' | 'Ġ' | 'ġ' | 'Ģ' | 'ģ' => "g",
        'Ĥ' | 'ĥ' | 'Ħ' | 'ħ' => "h",
        'Ì'..='Ï'
        | 'ì'..='ï'
        | 'Ĩ'
        | 'ĩ'
        | 'Ī'
        | 'ī'
        | 'Ĭ'
        | 'ĭ'
        | 'Į'
        | 'į'
        | 'İ'
        | 'ı'
        | 'Ǐ'
        | 'ǐ' => "i",
        'Ĳ' | 'ĳ' => "ij",
        'Ĵ' | 'ĵ' => "j",
        'Ķ' | 'ķ' | 'ĸ' => "k",
        'Ĺ' | 'ĺ' | 'Ļ' | 'ļ' | 'Ľ' | 'ľ' | 'Ŀ' | 'ŀ' | 'Ł' | 'ł' => "l",
        'Ñ' | 'ñ' | 'Ń' | 'ń' | 'Ņ' | 'ņ' | 'Ň' | 'ň' | 'ŉ' | 'Ŋ' | 'ŋ' => "n",
        'Ò'..='Ö' | 'Ø' | 'ò'..='ö' | 'ø' | 'Ō' | 'ō' | 'Ŏ' | 'ŏ' | 'Ő' | 'ő' | 'Ǒ' | 'ǒ' => {
            "o"
        }
        'Œ' | 'œ' => "oe",
        'Ŕ' | 'ŕ' | 'Ŗ' | 'ŗ' | 'Ř' | 'ř' => "r",
        'Ś' | 'ś' | 'Ŝ' | 'ŝ' | 'Ş' | 'ş' | 'Š' | 'š' | 'ſ' => "s",
        'ß' => "ss",
        'Ţ' | 'ţ' | 'Ť' | 'ť' | 'Ŧ' | 'ŧ' => "t",
        'Þ' | 'þ' => "th",
        'Ù'..='Ü'
        | 'ù'..='ü'
        | 'Ũ'
        | 'ũ'
        | 'Ū'
        | 'ū'
        | 'Ŭ'
        | 'ŭ'
        | 'Ů'
        | 'ů'
        | 'Ű'
        | 'ű'
        | 'Ų'
        | 'ų'
        | 'Ǔ'
        | 'ǔ' => "u",
        'Ŵ' | 'ŵ' => "w",
        'Ý' | 'ý' | 'ÿ' | 'Ÿ' | 'Ŷ' | 'ŷ' => "y",
        'Ź' | 'ź' | 'Ż' | 'ż' | 'Ž' | 'ž' => "z",
        _ => return None,
    })
}

fn is_apostrophe(c: char) -> bool {
    matches!(
        c,
        '\'' | '\u{2018}' | '\u{2019}' | '\u{02BC}' | '\u{02BB}' | '`' | '\u{00B4}'
    )
}

/// Han, kana, and Hangul: scripts written without spaces between words.
pub(crate) fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF   // Hiragana + Katakana (incl. prolonged sound mark)
        | 0x31F0..=0x31FF // Katakana phonetic extensions
        | 0x3400..=0x4DBF // CJK extension A
        | 0x4E00..=0x9FFF // CJK unified ideographs
        | 0xAC00..=0xD7AF // Hangul syllables
        | 0x1100..=0x11FF // Hangul jamo
        | 0xF900..=0xFAFF // CJK compatibility ideographs
        | 0xFF66..=0xFF9F // Half-width katakana
        | 0x20000..=0x2FA1F)
}

/// Push `c` (already folded) lowercased.
fn push_lower(out: &mut String, c: char) {
    if c.is_ascii() {
        out.push(c.to_ascii_lowercase());
    } else {
        out.extend(c.to_lowercase());
    }
}

/// The stored `norm_title` search key: folded, lowercase, single-spaced.
pub(crate) fn normalize_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut pending_space = false;
    for raw in title.chars() {
        // Full-width ASCII variants (common in Japanese titles) → ASCII.
        let c = match raw as u32 {
            0xFF01..=0xFF5E => char::from_u32(raw as u32 - 0xFEE0).unwrap_or(raw),
            0x3000 => ' ',
            _ => raw,
        };
        if is_apostrophe(c) {
            continue;
        }
        if let Some(ascii) = fold(c) {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push_str(ascii);
        } else if c.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            push_lower(&mut out, c);
        } else {
            pending_space = true;
        }
    }
    out
}

/// Cut `s` to at most `max` bytes on a char boundary.
pub(crate) fn clamp_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Split one normalized word into Latin and CJK segments.
fn segments(word: &str) -> impl Iterator<Item = (&str, bool)> {
    let mut rest = word;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let cjk = is_cjk(first);
        let end = rest
            .char_indices()
            .find(|&(_, c)| is_cjk(c) != cjk)
            .map_or(rest.len(), |(i, _)| i);
        let (segment, tail) = rest.split_at(end);
        rest = tail;
        Some((segment, cjk))
    })
}

/// Every token indexed for one title (deduplicated, unordered).
pub(crate) fn title_tokens(norm_title: &str, out: &mut Vec<String>) {
    let mut words = 0usize;
    for word in norm_title.split(' ').filter(|w| !w.is_empty()) {
        words += 1;
        for (segment, cjk) in segments(word) {
            if cjk {
                let starts: Vec<usize> = segment.char_indices().map(|(i, _)| i).collect();
                for &start in starts.iter().take(MAX_CJK_SUFFIXES) {
                    out.push(clamp_bytes(&segment[start..], MAX_TOKEN_BYTES).to_string());
                }
            } else {
                out.push(clamp_bytes(segment, MAX_TOKEN_BYTES).to_string());
            }
        }
        if segments(word).nth(1).is_some() {
            // Mixed-script word ("ドラゴンball"): also keep it whole.
            out.push(clamp_bytes(word, MAX_TOKEN_BYTES).to_string());
        }
    }
    if words > 1 {
        let compact: String = norm_title.chars().filter(|&c| c != ' ').collect();
        out.push(clamp_bytes(&compact, MAX_TOKEN_BYTES).to_string());
    }
    if words > 0 {
        out.push(whole_title_token(TitleForm::Full, norm_title));
        out.push(whole_title_token(
            TitleForm::Stripped,
            strip_article(norm_title),
        ));
    }
    out.sort_unstable();
    out.dedup();
}

/// Which whole-title form a token carries. Each form has its own marker so
/// a probe of one form never admits the other: the full query only matches
/// full titles and the article-stripped query only stripped titles, which
/// is exactly the acceptance rule `search_works` verifies.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TitleForm {
    Full,
    Stripped,
}

impl TitleForm {
    /// Normalization strips control characters, so word tokens never start
    /// with a marker and the token ranges never overlap.
    pub(crate) const fn mark(self) -> char {
        match self {
            Self::Full => '\u{1}',
            Self::Stripped => '\u{2}',
        }
    }
}

/// Is `token` a whole-title token (of either form)?
#[cfg(test)]
pub(crate) fn is_whole_title_token(token: &str) -> bool {
    token.starts_with(TitleForm::Full.mark()) || token.starts_with(TitleForm::Stripped.mark())
}

/// Whole-title token: a form marker plus the complete normalized title,
/// never truncated (titles are bounded at 1024 bytes on write), so distinct
/// titles never share a token. A prefix probe on it is a whole-title prefix
/// match for canonical and alternative titles alike.
pub(crate) fn whole_title_token(form: TitleForm, norm: &str) -> String {
    let mut token = String::with_capacity(norm.len() + 1);
    token.push(form.mark());
    token.push_str(norm);
    token
}

/// A normalized title without a leading English article.
pub(crate) fn strip_article(norm: &str) -> &str {
    for article in ["the ", "a ", "an "] {
        if let Some(rest) = norm.strip_prefix(article)
            && !rest.is_empty()
        {
            return rest;
        }
    }
    norm
}

/// Search terms for a query: normalized words (CJK runs kept whole so a
/// prefix probe against suffix tokens is a substring match), longest first,
/// capped at [`MAX_QUERY_TERMS`]. Also returns the compact form when the
/// query has several words.
pub(crate) fn query_terms(query: &str) -> (Vec<String>, Option<String>) {
    let norm = normalize_title(query);
    let mut terms: Vec<String> = norm
        .split(' ')
        .filter(|w| !w.is_empty())
        .map(|w| clamp_bytes(w, MAX_TOKEN_BYTES).to_string())
        .collect();
    let compact = (terms.len() > 1).then(|| {
        let joined: String = terms.concat();
        clamp_bytes(&joined, MAX_TOKEN_BYTES).to_string()
    });
    terms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    terms.dedup();
    // A term that prefixes a longer kept term adds no selectivity.
    let mut kept: Vec<String> = Vec::with_capacity(terms.len());
    for term in terms {
        if !kept.iter().any(|k| k.starts_with(term.as_str())) {
            kept.push(term);
        }
    }
    kept.truncate(MAX_QUERY_TERMS);
    (kept, compact)
}

/// Sort key: normalized title without a leading English article.
pub(crate) fn sort_title_for(title: &str) -> String {
    strip_article(&normalize_title(title)).to_string()
}

/// Smallest string greater than every string starting with `prefix`
/// (exclusive upper bound of a prefix range scan), or `None` when every
/// string with that prefix sorts last.
#[cfg(test)]
pub(crate) fn prefix_successor(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut next = last as u32 + 1;
        // Skip the surrogate gap.
        if (0xD800..=0xDFFF).contains(&next) {
            next = 0xE000;
        }
        if let Some(c) = char::from_u32(next) {
            chars.push(c);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(title: &str) -> Vec<String> {
        let mut out = Vec::new();
        title_tokens(&normalize_title(title), &mut out);
        out
    }

    #[test]
    fn normalization_folds_macrons_fullwidth_punctuation_and_case() {
        assert_eq!(normalize_title("Shingeki no Kyōjin"), "shingeki no kyojin");
        assert_eq!(normalize_title("Sōsō no Furīren"), "soso no furiren");
        assert_eq!(
            normalize_title("Re:Zero − Starting Life in Another World"),
            "re zero starting life in another world"
        );
        assert_eq!(normalize_title("ＳＰＹ×ＦＡＭＩＬＹ"), "spy family");
        assert_eq!(normalize_title("Kino's Journey"), "kinos journey");
        assert_eq!(
            normalize_title("Pokémon: Mewtwo Strikes Back—Evolution"),
            "pokemon mewtwo strikes back evolution"
        );
        assert_eq!(
            normalize_title("Straße  Œuvre   ÆON"),
            "strasse oeuvre aeon"
        );
        assert_eq!(normalize_title("  ...  "), "");
        assert_eq!(normalize_title("進撃の巨人"), "進撃の巨人");
        assert_eq!(
            normalize_title("NARUTO -ナルト- 疾風伝"),
            "naruto ナルト 疾風伝"
        );
        assert_eq!(normalize_title("Ёлки"), "ёлки");
    }

    #[test]
    fn tokens_cover_words_cjk_suffixes_and_compact_form() {
        let t = tokens("Re:Zero kara Hajimeru Isekai Seikatsu");
        for want in [
            "re",
            "zero",
            "kara",
            "hajimeru",
            "isekai",
            "seikatsu",
            "rezerokarahajimeruisekaiseikatsu",
        ] {
            assert!(t.iter().any(|x| x == want), "missing {want} in {t:?}");
        }
        let t = tokens("進撃の巨人");
        for want in ["進撃の巨人", "撃の巨人", "の巨人", "巨人", "人"] {
            assert!(t.iter().any(|x| x == want), "missing {want} in {t:?}");
        }
        let t = tokens("ドラゴンBall");
        assert!(
            t.contains(&"ball".to_string()) && t.contains(&"ドラゴンball".to_string()),
            "{t:?}"
        );
        assert!(
            tokens("Frieren") == ["\u{1}frieren", "\u{2}frieren", "frieren"],
            "single word: the word plus its whole-title token, no compact duplicate"
        );
        let long = "a".repeat(2000);
        for t in tokens(&long) {
            if is_whole_title_token(&t) {
                assert_eq!(t.len(), 2001, "whole-title tokens are complete");
            } else {
                assert!(t.len() <= MAX_TOKEN_BYTES, "{} bytes", t.len());
            }
        }
        let long_cjk = "巨".repeat(100);
        let cjk_words = tokens(&long_cjk)
            .into_iter()
            .filter(|t| !is_whole_title_token(t))
            .count();
        assert!(cjk_words <= MAX_CJK_SUFFIXES);
    }

    #[test]
    fn query_terms_are_longest_first_deduplicated_and_capped() {
        let (terms, compact) = query_terms("Attack on Titan: Attack");
        assert_eq!(terms, ["attack", "titan", "on"]);
        assert_eq!(compact.as_deref(), Some("attackontitanattack"));
        let (terms, compact) = query_terms("kyō");
        assert_eq!(terms, ["kyo"]);
        assert_eq!(compact, None);
        let (terms, _) = query_terms("t ti tit tita titan");
        assert_eq!(terms, ["titan"], "prefix-redundant terms dropped");
        let (terms, _) = query_terms("a b c d e f g h");
        assert_eq!(terms.len(), MAX_QUERY_TERMS);
        assert!(query_terms("!!!").0.is_empty());
    }

    #[test]
    fn sort_titles_and_prefix_successors() {
        assert_eq!(
            sort_title_for("The Apothecary Diaries"),
            "apothecary diaries"
        );
        assert_eq!(sort_title_for("A Silent Voice"), "silent voice");
        assert_eq!(sort_title_for("The"), "the");
        assert_eq!(prefix_successor("abc").as_deref(), Some("abd"));
        assert_eq!(
            prefix_successor("巨").as_deref(),
            Some(
                "巨"
                    .chars()
                    .map(|c| char::from_u32(c as u32 + 1).unwrap())
                    .collect::<String>()
                    .as_str()
            )
        );
        assert_eq!(prefix_successor("\u{10FFFF}"), None);
        assert_eq!(prefix_successor("a\u{D7FF}").as_deref(), Some("a\u{E000}"));
    }
}
