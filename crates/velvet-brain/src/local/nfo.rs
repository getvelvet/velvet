//! Safe, offline Jellyfin/Kodi `.nfo` provider ID extraction.
//!
//! Reads regular files only via pinned descriptors (`fs_safe`), enforces a strict
//! byte cap, rejects binary/malformed encodings, never expands XML entities or
//! resolves external DTDs (zero XXE / billion-laughs surface), and tracks tag
//! nesting depth so nested `<actor>` / `<set>` IDs are never mistaken for the
//! movie or series identity.

use std::fs::File;
use std::io;

use velvet_db::local::FileRevision;

use super::fs_safe;

/// Maximum `.nfo` sidecar size we will read into memory (256 KiB).
/// Real Jellyfin/Kodi NFO files are typically 1–16 KiB.
pub(crate) const MAX_NFO_BYTES: i64 = 256 * 1024;

/// Maximum XML element nesting depth tracked by the linear tag scanner.
const MAX_XML_DEPTH: usize = 64;

/// Maximum character length accepted for `<mpaa>` / `<certification>` tags.
const MAX_CERTIFICATION_CHARS: usize = 32;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum NfoKind {
    Movie,
    TvShow,
    Episode,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NfoIds {
    pub kind: NfoKind,
    pub tmdb: Option<i64>,
    pub imdb: Option<String>,
    pub certification: Option<String>,
}

impl NfoIds {
    pub(crate) fn has_ids(&self) -> bool {
        self.tmdb.is_some() || self.imdb.is_some()
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.has_ids() && self.certification.is_none()
    }

    pub(crate) fn valid_for_movie(&self) -> bool {
        !self.is_empty() && matches!(self.kind, NfoKind::Movie | NfoKind::Unknown)
    }

    pub(crate) fn valid_for_series(&self) -> bool {
        !self.is_empty() && matches!(self.kind, NfoKind::TvShow | NfoKind::Unknown)
    }

    pub(crate) fn valid_for_episode_certification(&self) -> bool {
        self.certification.is_some()
            && matches!(
                self.kind,
                NfoKind::Episode | NfoKind::TvShow | NfoKind::Unknown
            )
    }
}

/// Candidate NFO IDs associated with a scanned video file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FileNfoCandidates {
    /// `<video_stem>.nfo` in the same directory as the video.
    pub stem: Option<NfoIds>,
    /// `movie.nfo` in the same directory (populated ONLY when the directory has a single video).
    pub movie_folder: Option<NfoIds>,
    /// `tvshow.nfo` in the same directory or inherited from a show directory into a `Season N` child.
    pub tvshow: Option<NfoIds>,
}

/// Read and parse a pinned `.nfo` regular file without following symlinks or
/// permitting TOCTOU swaps.
pub(crate) fn read_nfo_pin(pin: &File, rev: FileRevision) -> io::Result<Option<NfoIds>> {
    if !(1..=MAX_NFO_BYTES).contains(&rev.size_bytes) {
        return Ok(None);
    }
    let file = fs_safe::read_regular(pin)?;
    let bytes = fs_safe::read_exact_at(&file, 0, rev.size_bytes as usize)?;
    if fs_safe::stat(&file)?.revision() != rev {
        return Err(io::Error::other("nfo file changed during library scan"));
    }
    Ok(parse_nfo_bytes(&bytes))
}

/// Parse provider IDs from raw `.nfo` bytes (UTF-8 with/without BOM, or UTF-16 LE/BE BOM).
pub(crate) fn parse_nfo_bytes(bytes: &[u8]) -> Option<NfoIds> {
    if bytes.is_empty() || bytes.len() > MAX_NFO_BYTES as usize {
        return None;
    }
    let text = decode_text(bytes)?;
    parse_nfo_str(&text)
}

fn decode_text(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return decode_utf8_or_safe_text(rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, false);
    }
    decode_utf8_or_safe_text(bytes)
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> Option<String> {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let iter = chunks.iter().map(|&pair| {
        if little_endian {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        }
    });
    let mut out = String::with_capacity(bytes.len() / 2);
    for decoded in char::decode_utf16(iter) {
        let ch = decoded.ok()?;
        if is_disallowed_control(ch) {
            return None;
        }
        out.push(ch);
    }
    Some(out)
}

fn decode_utf8_or_safe_text(bytes: &[u8]) -> Option<String> {
    // Reject NULs and non-whitespace ASCII control bytes (binary garbage).
    if bytes
        .iter()
        .any(|&b| b == 0 || (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')))
    {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => Some(s.to_owned()),
        Err(_) => {
            // Legacy Kodi/Jellyfin NFOs occasionally contain Latin-1 text in <plot>;
            // accept lossy decode only if the file is overwhelmingly printable text.
            let invalid = bytes.iter().filter(|&&b| b >= 0x80).count();
            if invalid * 4 > bytes.len() {
                return None;
            }
            Some(String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

fn is_disallowed_control(ch: char) -> bool {
    let code = ch as u32;
    code == 0 || (code < 0x20 && !matches!(ch, '\t' | '\n' | '\r'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FieldState<T> {
    Unset,
    Set(T),
    Conflict,
}

impl<T: PartialEq> FieldState<T> {
    fn record(&mut self, value: T) {
        match self {
            Self::Unset => *self = Self::Set(value),
            Self::Set(existing) if *existing == value => {}
            Self::Set(_) | Self::Conflict => *self = Self::Conflict,
        }
    }

    fn into_option(self) -> Option<T> {
        match self {
            Self::Set(v) => Some(v),
            Self::Unset | Self::Conflict => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureTarget {
    Tmdb,
    Imdb,
    GenericId,
    Mpaa,
    Certification,
}

struct ActiveCapture {
    depth: usize,
    target: CaptureTarget,
    value: String,
}

fn push_bounded(dst: &mut String, chunk: &str, max_bytes: usize) {
    let remaining = max_bytes.saturating_sub(dst.len());
    if remaining == 0 {
        return;
    }
    if chunk.len() <= remaining {
        dst.push_str(chunk);
        return;
    }
    let mut end = remaining;
    while end > 0 && !chunk.is_char_boundary(end) {
        end -= 1;
    }
    dst.push_str(&chunk[..end]);
}

/// Linear-time, zero-entity-expansion `.nfo` parser supporting Jellyfin/Kodi XML
/// tags (`<tmdbid>`, `<imdbid>`, `<uniqueid type="tmdb|imdb">`, `<id>tt...</id>`)
/// and Kodi URL-NFO / combination-NFO links.
pub(crate) fn parse_nfo_str(text: &str) -> Option<NfoIds> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    let mut root_kind: Option<NfoKind> = None;
    let mut bare_snippet = false;
    let mut stack: Vec<String> = Vec::new();
    let mut overflow_depth: usize = 0;
    let mut capture: Option<ActiveCapture> = None;
    let mut tmdb = FieldState::<i64>::Unset;
    let mut imdb = FieldState::<String>::Unset;
    let mut mpaa = FieldState::<String>::Unset;
    let mut certification = FieldState::<String>::Unset;
    let mut top_level_text = String::new();

    while i < len {
        if bytes[i] != b'<' {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            let chunk = &text[start..i];
            if let Some(cap) = capture.as_mut() {
                if overflow_depth == 0 && stack.len() == cap.depth {
                    push_bounded(&mut cap.value, chunk, 256);
                }
            } else if stack.is_empty() && overflow_depth == 0 {
                push_bounded(&mut top_level_text, chunk, 4096);
            }
            continue;
        }

        // Comment: <!-- ... -->
        if bytes[i..].starts_with(b"<!--") {
            match find_subslice(&bytes[i + 4..], b"-->") {
                Some(rel) => i = i + 4 + rel + 3,
                None => break,
            }
            continue;
        }

        // CDATA: <![CDATA[ ... ]]>
        if bytes[i..].starts_with(b"<![CDATA[") {
            match find_subslice(&bytes[i + 9..], b"]]>") {
                Some(rel) => {
                    let cdata = &text[i + 9..i + 9 + rel];
                    if let Some(cap) = capture.as_mut()
                        && overflow_depth == 0
                        && stack.len() == cap.depth
                    {
                        push_bounded(&mut cap.value, cdata, 256);
                    }
                    i = i + 9 + rel + 3;
                }
                None => break,
            }
            continue;
        }

        // Processing instruction: <? ... ?>
        if bytes[i..].starts_with(b"<?") {
            match find_subslice(&bytes[i + 2..], b"?>") {
                Some(rel) => i = i + 2 + rel + 2,
                None => break,
            }
            continue;
        }

        // Declaration (DOCTYPE / ENTITY / etc.): skip completely without expanding.
        if bytes[i..].starts_with(b"<!") {
            i = skip_declaration(bytes, i + 2);
            continue;
        }

        // Closing tag: </name>
        if bytes[i..].starts_with(b"</") {
            let Some(end) = find_tag_end(bytes, i + 2) else {
                i += 1;
                continue;
            };
            let raw_name = text[i + 2..end].trim();
            let close_name = raw_name
                .split(|c: char| c.is_ascii_whitespace())
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            i = end + 1;
            if close_name.is_empty() {
                continue;
            }
            if overflow_depth > 0 {
                overflow_depth -= 1;
                continue;
            }
            if let Some(pos) = stack.iter().rposition(|tag| tag == &close_name) {
                if let Some(cap) = capture.as_ref()
                    && cap.depth > pos
                {
                    let finished = capture.take().unwrap();
                    record_capture(
                        finished,
                        &mut tmdb,
                        &mut imdb,
                        &mut mpaa,
                        &mut certification,
                    );
                }
                stack.truncate(pos);
            }
            continue;
        }

        // An opening XML tag must begin with `<` followed immediately by an ASCII
        // letter or `_`; otherwise treat `<` as literal text (e.g. `<plot>a < 5</plot>`).
        if !bytes
            .get(i + 1)
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            if let Some(cap) = capture.as_mut()
                && overflow_depth == 0
                && stack.len() == cap.depth
            {
                push_bounded(&mut cap.value, "<", 256);
            }
            i += 1;
            continue;
        }

        // Opening or self-closing tag: <name ...>
        let Some(end) = find_tag_end(bytes, i + 1) else {
            if let Some(cap) = capture.as_mut()
                && overflow_depth == 0
                && stack.len() == cap.depth
            {
                push_bounded(&mut cap.value, "<", 256);
            }
            i += 1;
            continue;
        };
        let inside = text[i + 1..end].trim();
        i = end + 1;
        if inside.is_empty() {
            continue;
        }
        let (inside, self_closing) = match inside.strip_suffix('/') {
            Some(trimmed) => (trimmed.trim_end(), true),
            None => (inside, false),
        };
        let name_end = inside
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(inside.len());
        let tag_name = inside[..name_end].to_ascii_lowercase();
        let attrs = inside[name_end..].trim();
        if tag_name.is_empty()
            || !tag_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':' | b'.'))
        {
            continue;
        }

        if root_kind.is_none() && stack.is_empty() && overflow_depth == 0 {
            match tag_name.as_str() {
                "movie" => root_kind = Some(NfoKind::Movie),
                "tvshow" => root_kind = Some(NfoKind::TvShow),
                "episodedetails" => root_kind = Some(NfoKind::Episode),
                "tmdbid" | "imdbid" | "uniqueid" | "id" | "mpaa" | "certification" => {
                    root_kind = Some(NfoKind::Unknown);
                    bare_snippet = true;
                }
                _ => root_kind = Some(NfoKind::Unknown),
            }
        }

        let target_depth = if bare_snippet { 0 } else { 1 };
        let eligible_parent = bare_snippet
            || matches!(
                root_kind,
                Some(NfoKind::Movie | NfoKind::TvShow | NfoKind::Episode)
            );

        if !self_closing {
            if stack.len() >= MAX_XML_DEPTH {
                overflow_depth = overflow_depth.saturating_add(1);
            } else {
                let next_capture = if eligible_parent
                    && overflow_depth == 0
                    && stack.len() == target_depth
                    && capture.is_none()
                {
                    classify_tag(&tag_name, attrs, root_kind).map(|target| ActiveCapture {
                        depth: stack.len() + 1,
                        target,
                        value: String::new(),
                    })
                } else {
                    None
                };
                stack.push(tag_name);
                if next_capture.is_some() {
                    capture = next_capture;
                }
            }
        }
    }

    let mut kind = root_kind.unwrap_or(NfoKind::Unknown);

    // Kodi URL-NFO / combination-NFO fallback: scan only top-level text outside XML tags.
    if !top_level_text.is_empty() && kind != NfoKind::Episode {
        extract_urls(&top_level_text, &mut kind, &mut tmdb, &mut imdb);
    }

    let cert = match mpaa {
        FieldState::Set(v) => Some(v),
        FieldState::Conflict => None,
        FieldState::Unset => certification.into_option(),
    };

    let ids = NfoIds {
        kind,
        tmdb: tmdb.into_option(),
        imdb: imdb.into_option(),
        certification: cert,
    };
    (!ids.is_empty()).then_some(ids)
}

fn classify_tag(tag_name: &str, attrs: &str, root_kind: Option<NfoKind>) -> Option<CaptureTarget> {
    if root_kind == Some(NfoKind::Episode) {
        return match tag_name {
            "mpaa" => Some(CaptureTarget::Mpaa),
            "certification" => Some(CaptureTarget::Certification),
            _ => None,
        };
    }
    match tag_name {
        "tmdbid" => Some(CaptureTarget::Tmdb),
        "imdbid" => Some(CaptureTarget::Imdb),
        "id" => Some(CaptureTarget::GenericId),
        "mpaa" => Some(CaptureTarget::Mpaa),
        "certification" => Some(CaptureTarget::Certification),
        "uniqueid" => match attr_value(attrs, "type")?.to_ascii_lowercase().as_str() {
            "tmdb" | "themoviedb" => Some(CaptureTarget::Tmdb),
            "imdb" => Some(CaptureTarget::Imdb),
            _ => None,
        },
        _ => None,
    }
}

fn record_capture(
    cap: ActiveCapture,
    tmdb: &mut FieldState<i64>,
    imdb: &mut FieldState<String>,
    mpaa: &mut FieldState<String>,
    certification: &mut FieldState<String>,
) {
    let trimmed = cap.value.trim();
    if trimmed.is_empty() {
        return;
    }
    match cap.target {
        CaptureTarget::Tmdb => {
            if let Some(id) = parse_positive_id(trimmed) {
                tmdb.record(id);
            }
        }
        CaptureTarget::Imdb | CaptureTarget::GenericId => {
            if let Some(id) = parse_imdb_id(trimmed) {
                imdb.record(id);
            }
        }
        CaptureTarget::Mpaa => {
            if let Some(rating) = parse_certification(trimmed) {
                mpaa.record(rating);
            }
        }
        CaptureTarget::Certification => {
            if let Some(rating) = parse_certification(trimmed) {
                certification.record(rating);
            }
        }
    }
}

fn parse_certification(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if velvet_db::is_placeholder_certification(trimmed)
        || trimmed.chars().count() > MAX_CERTIFICATION_CHARS
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '&' | '<' | '>'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn parse_positive_id(raw: &str) -> Option<i64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<i64>().ok().filter(|&n| n > 0)
}

fn parse_imdb_id(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    if lower.len() > 20 {
        return None;
    }
    let digits = lower.strip_prefix("tt")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(lower)
}

fn attr_value<'a>(attrs: &'a str, wanted: &str) -> Option<&'a str> {
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let key_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let key = &attrs[key_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let start = i;
            while i < len && bytes[i] != quote {
                i += 1;
            }
            let slice = &attrs[start..i];
            if i < len {
                i += 1;
            }
            slice
        } else {
            let start = i;
            while i < len && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            &attrs[start..i]
        };
        if key.eq_ignore_ascii_case(wanted) {
            return Some(val.trim());
        }
    }
    None
}

fn extract_urls(
    text: &str,
    kind: &mut NfoKind,
    tmdb: &mut FieldState<i64>,
    imdb: &mut FieldState<String>,
) {
    let lower = text.to_ascii_lowercase();
    for (needle, inferred) in [
        ("themoviedb.org/movie/", NfoKind::Movie),
        ("themoviedb.org/tv/", NfoKind::TvShow),
    ] {
        let mut cursor = 0usize;
        while let Some(pos) = lower[cursor..].find(needle) {
            let start = cursor + pos + needle.len();
            let digits_end = lower[start..]
                .find(|c: char| !c.is_ascii_digit())
                .map_or(lower.len(), |rel| start + rel);
            if let Some(id) = parse_positive_id(&lower[start..digits_end]) {
                tmdb.record(id);
                if *kind == NfoKind::Unknown {
                    *kind = inferred;
                }
            }
            cursor = digits_end;
        }
    }
    let needle = "imdb.com/title/tt";
    let mut cursor = 0usize;
    while let Some(pos) = lower[cursor..].find(needle) {
        let tt_start = cursor + pos + "imdb.com/title/".len();
        let digits_start = tt_start + 2;
        let digits_end = lower[digits_start..]
            .find(|c: char| !c.is_ascii_digit())
            .map_or(lower.len(), |rel| digits_start + rel);
        if let Some(id) = parse_imdb_id(&lower[tt_start..digits_end]) {
            imdb.record(id);
        }
        cursor = digits_end;
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Find the closing `>` of an XML tag, respecting quoted attribute values
/// and bailing out on an unquoted `<` so malformed text never swallows real tags.
fn find_tag_end(bytes: &[u8], mut i: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'<' => return None,
            None if b == b'>' => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

/// Skip a `<!DOCTYPE ...>` or `<!ENTITY ...>` declaration in linear time,
/// including any `[ ... ]` internal subset and `<!-- ... -->` comments,
/// without ever expanding entities.
fn skip_declaration(bytes: &[u8], mut i: usize) -> usize {
    let mut quote: Option<u8> = None;
    let mut bracket_depth: usize = 0;
    while i < bytes.len() {
        if quote.is_none() && bytes[i..].starts_with(b"<!--") {
            match find_subslice(&bytes[i + 4..], b"-->") {
                Some(rel) => {
                    i = i + 4 + rel + 3;
                    continue;
                }
                None => return bytes.len(),
            }
        }
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'[' => bracket_depth = bracket_depth.saturating_add(1),
            None if b == b']' => bracket_depth = bracket_depth.saturating_sub(1),
            None if b == b'>' && bracket_depth == 0 => return i + 1,
            None => {}
        }
        i += 1;
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jellyfin_movie_nfo_and_ignores_nested_actor_and_set_ids() {
        let xml = r#"<?xml version="1.0" encoding="utf-8" standalone="yes"?>
<movie>
  <title>Sidecar Example</title>
  <year>2026</year>
  <id>tt1234567</id>
  <imdbid>tt1234567</imdbid>
  <tmdbid>90000123</tmdbid>
  <uniqueid type="imdb">tt1234567</uniqueid>
  <uniqueid type="tmdb" default="true">90000123</uniqueid>
  <set>
    <name>Example Collection</name>
    <tmdbid>777777</tmdbid>
  </set>
  <actor>
    <name>Lead Actor</name>
    <tmdbid>888888</tmdbid>
    <imdbid>tt9999999</imdbid>
  </actor>
</movie>"#;
        let ids = parse_nfo_str(xml).unwrap();
        assert_eq!(ids.kind, NfoKind::Movie);
        assert_eq!(ids.tmdb, Some(90000123));
        assert_eq!(ids.imdb.as_deref(), Some("tt1234567"));
        assert!(ids.valid_for_movie());
        assert!(!ids.valid_for_series());
    }

    #[test]
    fn parses_tvshow_nfo_and_rejects_episodedetails() {
        let show = r#"<tvshow>
  <title>Severance</title>
  <uniqueid type="tvdb">371980</uniqueid>
  <uniqueid type="tmdb" default="true">95396</uniqueid>
  <id>371980</id>
  <imdbid>tt11280740</imdbid>
</tvshow>"#;
        let ids = parse_nfo_str(show).unwrap();
        assert_eq!(ids.kind, NfoKind::TvShow);
        assert_eq!(ids.tmdb, Some(95396));
        assert_eq!(ids.imdb.as_deref(), Some("tt11280740"));
        assert!(ids.valid_for_series());
        assert!(!ids.valid_for_movie());

        let episode = r#"<episodedetails>
  <title>Good News About Hell</title>
  <uniqueid type="tmdb">2345678</uniqueid>
  <imdbid>tt11484208</imdbid>
</episodedetails>"#;
        assert_eq!(parse_nfo_str(episode), None);
    }

    #[test]
    fn handles_xxe_and_billion_laughs_without_expansion() {
        let bomb = r#"<?xml version="1.0"?>
<!DOCTYPE movie [
  <!ENTITY lol "lol">
  <!ENTITY lol2 "&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;&lol;">
  <!ENTITY xxe SYSTEM "file:///etc/passwd">
]>
<movie>
  <title>&lol2;&xxe;</title>
  <tmdbid>693134</tmdbid>
</movie>"#;
        let ids = parse_nfo_str(bomb).unwrap();
        assert_eq!(ids.tmdb, Some(693134));
        assert_eq!(ids.imdb, None);

        let entity_in_id =
            r#"<!DOCTYPE movie [<!ENTITY id "693134">]><movie><tmdbid>&id;</tmdbid></movie>"#;
        assert_eq!(parse_nfo_str(entity_in_id), None);
    }

    #[test]
    fn conflicting_ids_in_same_nfo_drop_only_conflicting_field() {
        let xml = r#"<movie>
  <tmdbid>111</tmdbid>
  <uniqueid type="tmdb">222</uniqueid>
  <imdbid>tt0000123</imdbid>
</movie>"#;
        let ids = parse_nfo_str(xml).unwrap();
        assert_eq!(ids.tmdb, None);
        assert_eq!(ids.imdb.as_deref(), Some("tt0000123"));
    }

    #[test]
    fn handles_utf8_bom_utf16_le_be_and_rejects_binary_garbage() {
        let xml = "<movie><tmdbid>42</tmdbid></movie>";
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(xml.as_bytes());
        assert_eq!(parse_nfo_bytes(&utf8_bom).unwrap().tmdb, Some(42));

        let mut utf16_le = vec![0xFF, 0xFE];
        for unit in xml.encode_utf16() {
            utf16_le.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(parse_nfo_bytes(&utf16_le).unwrap().tmdb, Some(42));

        let mut utf16_be = vec![0xFE, 0xFF];
        for unit in xml.encode_utf16() {
            utf16_be.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(parse_nfo_bytes(&utf16_be).unwrap().tmdb, Some(42));

        assert_eq!(
            parse_nfo_bytes(&[0x00, 0x01, 0x02, 0x89, 0x50, 0x4E, 0x47]),
            None
        );
    }

    #[test]
    fn parses_kodi_url_nfo_and_ignores_comments() {
        let url_nfo = "https://www.themoviedb.org/movie/693134-dune-part-two\nhttps://www.imdb.com/title/tt15239678/\n";
        let ids = parse_nfo_str(url_nfo).unwrap();
        assert_eq!(ids.kind, NfoKind::Movie);
        assert_eq!(ids.tmdb, Some(693134));
        assert_eq!(ids.imdb.as_deref(), Some("tt15239678"));

        let commented = "<!-- <tmdbid>999</tmdbid> https://www.themoviedb.org/movie/999 --><movie><tmdbid>123</tmdbid></movie>";
        assert_eq!(parse_nfo_str(commented).unwrap().tmdb, Some(123));
    }

    #[test]
    fn handles_unescaped_lt_deep_nesting_dtd_comments_and_oversized_imdb() {
        let unescaped = "<movie><plot>Score < 5, it's wild</plot><tmdbid>321</tmdbid></movie>";
        assert_eq!(parse_nfo_str(unescaped).unwrap().tmdb, Some(321));

        let dtd_comment =
            "<!DOCTYPE movie [ <!-- don't break --> ]><movie><tmdbid>654</tmdbid></movie>";
        assert_eq!(parse_nfo_str(dtd_comment).unwrap().tmdb, Some(654));

        // 70 nested <actor> elements must not prematurely pop back to depth 1.
        let deep = format!(
            "<movie>{}<tmdbid>999999</tmdbid>{}<tmdbid>777</tmdbid></movie>",
            "<actor>".repeat(70),
            "</actor>".repeat(70),
        );
        assert_eq!(parse_nfo_str(&deep).unwrap().tmdb, Some(777));

        // Nested child inside <tmdbid> does not concatenate its text.
        let nested_in_id = "<movie><tmdbid>123<junk>4</junk></tmdbid></movie>";
        assert_eq!(parse_nfo_str(nested_in_id).unwrap().tmdb, Some(123));

        // Overlong IMDb ID is rejected.
        let long_imdb = format!("<movie><imdbid>tt{}</imdbid></movie>", "9".repeat(50));
        assert_eq!(parse_nfo_str(&long_imdb), None);
    }

    #[test]
    fn parses_mpaa_and_certification_fallback_and_ignores_nested_ratings() {
        for raw in ["Rated PG-13", "US:PG", "TV-PG", "FSK 12", "  TV-Y7-FV  "] {
            let xml = format!("<movie><tmdbid>101</tmdbid><mpaa>{raw}</mpaa></movie>");
            let parsed = parse_nfo_str(&xml).unwrap();
            assert_eq!(parsed.certification.as_deref(), Some(raw.trim()));
        }

        for placeholder in [
            "Not Rated",
            "NR",
            "US:NR",
            "Unrated",
            "N/A",
            "Approved",
            "Passed",
        ] {
            let xml = format!(
                "<movie><mpaa>{placeholder}</mpaa><certification>US:R</certification></movie>"
            );
            assert_eq!(
                parse_nfo_str(&xml).unwrap().certification.as_deref(),
                Some("US:R")
            );
        }
        // <mpaa> takes precedence over <certification>.
        let both = "<movie><mpaa>Rated PG-13</mpaa><certification>US:R</certification></movie>";
        assert_eq!(
            parse_nfo_str(both).unwrap().certification.as_deref(),
            Some("Rated PG-13")
        );

        // Fallback to <certification> when <mpaa> is absent or blank.
        let blank_mpaa =
            "<movie><mpaa>   \n\t </mpaa><certification> US:PG </certification></movie>";
        assert_eq!(
            parse_nfo_str(blank_mpaa).unwrap().certification.as_deref(),
            Some("US:PG")
        );

        // Nested <actor><mpaa> is ignored.
        let nested =
            "<movie><tmdbid>55</tmdbid><actor><name>A</name><mpaa>R</mpaa></actor></movie>";
        assert_eq!(parse_nfo_str(nested).unwrap().certification, None);

        // <episodedetails> extracts rating ONLY and never leaks episode IDs.
        let ep = "<episodedetails><tmdbid>99999</tmdbid><imdbid>tt1234567</imdbid><mpaa>TV-MA</mpaa></episodedetails>";
        let parsed_ep = parse_nfo_str(ep).unwrap();
        assert_eq!(parsed_ep.kind, NfoKind::Episode);
        assert_eq!(parsed_ep.tmdb, None);
        assert_eq!(parsed_ep.imdb, None);
        assert_eq!(parsed_ep.certification.as_deref(), Some("TV-MA"));
        assert!(!parsed_ep.valid_for_movie());
        assert!(!parsed_ep.valid_for_series());
        assert!(parsed_ep.valid_for_episode_certification());
    }

    #[test]
    fn rejects_malformed_conflicting_entity_and_oversized_certifications() {
        // Oversized (> 32 chars) rejected.
        let huge = format!("<movie><mpaa>{}</mpaa></movie>", "A".repeat(33));
        assert_eq!(parse_nfo_str(&huge), None);

        // Internal control characters rejected.
        let ctrl = "<movie><mpaa>PG\n13</mpaa></movie>";
        assert_eq!(parse_nfo_str(ctrl), None);

        // Unexpanded entity rejected.
        let ent = r#"<!DOCTYPE movie [<!ENTITY r "G">]><movie><mpaa>&r;</mpaa></movie>"#;
        assert_eq!(parse_nfo_str(ent), None);

        // Unclosed tag rejected.
        assert_eq!(parse_nfo_str("<movie><mpaa>PG-13"), None);

        // Conflicting <mpaa> values drop certification to None (safe for parental controls).
        let conflict = "<movie><tmdbid>7</tmdbid><mpaa>PG</mpaa><mpaa>R</mpaa><certification>G</certification></movie>";
        let parsed = parse_nfo_str(conflict).unwrap();
        assert_eq!(parsed.tmdb, Some(7));
        assert_eq!(parsed.certification, None);
    }
}
