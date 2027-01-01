//! Safe, offline Jellyfin/Kodi `.nfo` parsing: provider IDs, ratings, display
//! metadata and episode coordinates.
//!
//! Reads regular files only via pinned descriptors (`fs_safe`), enforces a strict
//! byte cap, rejects binary/malformed encodings, never expands declared entities or
//! resolves external DTDs (zero XXE / billion-laughs surface; only the five XML
//! escapes and numeric references are decoded, once), and tracks tag
//! nesting depth so nested `<actor>` / `<set>` IDs are never mistaken for the
//! movie or series identity.

use std::borrow::Cow;
use std::fs::File;
use std::io;
use std::sync::Arc;

use velvet_db::local::FileRevision;

use super::fs_safe;

/// Maximum `.nfo` sidecar size we will read into memory (256 KiB).
/// Real Jellyfin/Kodi NFO files are typically 1–16 KiB.
pub(crate) const MAX_NFO_BYTES: i64 = 256 * 1024;

/// Maximum XML element nesting depth tracked by the linear tag scanner.
const MAX_XML_DEPTH: usize = 64;

/// Maximum character length accepted for `<mpaa>` / `<certification>` tags.
const MAX_CERTIFICATION_CHARS: usize = 32;

/// Decoded bytes kept of a `<plot>` / `<outline>`, and of any other field.
const MAX_PLOT_BYTES: usize = 4096;
const MAX_FIELD_BYTES: usize = 256;

/// Distinct values kept of each repeated label (`<tag>`, `<genre>`,
/// `<country>`), and the longest one of each. A longer value is dropped, never
/// cut: half a tag is a different tag.
const MAX_LABELS: usize = 64;
const MAX_TAG_BYTES: usize = 128;
const MAX_GENRE_BYTES: usize = 64;
const MAX_COUNTRY_BYTES: usize = 64;

/// `<episodedetails>` blocks read from one multi-episode `.nfo`.
const MAX_EPISODE_BLOCKS: usize = 16;

/// Kodi's "after every episode of that season" marker in `<displayepisode>`.
const DISPLAY_AFTER_SEASON: u16 = 4096;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum NfoKind {
    Movie,
    TvShow,
    Episode,
    #[default]
    Unknown,
}

impl NfoKind {
    fn root_tag(self) -> Option<&'static str> {
        match self {
            Self::Movie => Some("movie"),
            Self::TvShow => Some("tvshow"),
            Self::Episode => Some("episodedetails"),
            Self::Unknown => None,
        }
    }
}

/// One `<episodedetails>` block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct EpisodeNfo {
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub aired: Option<String>,
    pub runtime_mins: Option<i64>,
    pub certification: Option<String>,
    pub locked: bool,
    pub airs_before_season: Option<u16>,
    pub airs_before_episode: Option<u16>,
    pub airs_after_season: Option<u16>,
}

impl EpisodeNfo {
    /// Episode 0 names nothing; season 0 is Specials.
    pub(crate) fn coordinates(&self) -> Option<(i64, i64)> {
        let episode = self.episode.filter(|&e| e > 0)?;
        Some((self.season?.into(), episode.into()))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Nfo {
    pub kind: NfoKind,
    pub tmdb: Option<i64>,
    pub imdb: Option<String>,
    pub tvdb: Option<i64>,
    /// Some other catalog (AniDB, TVmaze, …) scraped this title. Velvet can't
    /// look the id up, but the folder isn't hand-curated either.
    pub foreign_id: bool,
    pub certification: Option<String>,
    /// `<lockdata>true</lockdata>`: these values are deliberate.
    pub locked: bool,
    pub title: Option<String>,
    pub sort_title: Option<String>,
    pub overview: Option<String>,
    pub year: Option<i64>,
    pub premiered: Option<String>,
    pub runtime_mins: Option<i64>,
    pub set_name: Option<String>,
    /// The user's own labels, as written.
    pub tags: Vec<String>,
    pub genres: Vec<String>,
    pub countries: Vec<String>,
    pub episodes: Vec<EpisodeNfo>,
}

impl Nfo {
    pub(crate) fn has_ids(&self) -> bool {
        self.tmdb.is_some() || self.imdb.is_some() || self.tvdb.is_some()
    }

    pub(crate) fn is_empty(&self) -> bool {
        *self
            == Self {
                kind: self.kind,
                ..Self::default()
            }
    }

    pub(crate) fn valid_for_movie(&self) -> bool {
        !self.is_empty() && matches!(self.kind, NfoKind::Movie | NfoKind::Unknown)
    }

    /// Whether a film's `.nfo` says anything besides its labels. One that only
    /// tags the film leaves the rest to the next `.nfo`.
    pub(crate) fn describes_movie(&self) -> bool {
        self.valid_for_movie()
            && *self
                != Self {
                    kind: self.kind,
                    tags: self.tags.clone(),
                    genres: self.genres.clone(),
                    countries: self.countries.clone(),
                    ..Self::default()
                }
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

    /// A `tvshow.nfo` with a title and no catalog behind it.
    pub(crate) fn is_local_only_show(&self) -> bool {
        self.kind == NfoKind::TvShow && self.title.is_some() && !self.has_ids() && !self.foreign_id
    }
}

/// The `tvshow.nfo` that speaks for a directory. An unreadable or ambiguous
/// one still marks the start of another show, so nothing is inherited past it.
#[derive(Debug, Clone, Default)]
pub(crate) enum ShowNfo {
    #[default]
    Absent,
    Valid(Arc<ShowFolder>),
    Blocked {
        /// The file is there but could not be read this time.
        unreadable: bool,
    },
}

impl ShowNfo {
    pub(crate) fn valid(&self) -> Option<&Arc<ShowFolder>> {
        match self {
            Self::Valid(show) => Some(show),
            _ => None,
        }
    }
}

/// One show folder: its `tvshow.nfo` and the artwork next to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShowFolder {
    pub nfo: Nfo,
    /// Relative to the library, `.` for its root.
    pub rel_dir: String,
    pub art: super::sidecar_art::Sidecars,
    /// The folder's own name carries a provider tag.
    pub tagged: bool,
}

impl ShowFolder {
    pub(crate) fn is_local_only(&self) -> bool {
        !self.tagged && self.nfo.is_local_only_show()
    }
}

/// Candidate NFO metadata associated with a scanned video file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FileNfoCandidates {
    /// `<video_stem>.nfo` in the same directory as the video.
    pub stem: Option<Arc<Nfo>>,
    /// `movie.nfo` in the same directory (populated ONLY when the directory has a single video).
    pub movie_folder: Option<Arc<Nfo>>,
    /// The show folder this file sits in, directly or through a season folder.
    pub show: Option<Arc<ShowFolder>>,
    /// A local-only show further up. The file belongs to it only when it names
    /// an episode itself.
    pub outer_show: Option<Arc<ShowFolder>>,
}

/// Read and parse a pinned `.nfo` regular file without following symlinks or
/// permitting TOCTOU swaps.
pub(crate) fn read_nfo_pin(pin: &File, rev: FileRevision) -> io::Result<Option<Nfo>> {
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

/// Parse raw `.nfo` bytes (UTF-8 with/without BOM, or UTF-16 LE/BE BOM).
pub(crate) fn parse_nfo_bytes(bytes: &[u8]) -> Option<Nfo> {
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
    Tvdb,
    ForeignId,
    GenericId,
    Mpaa,
    Certification,
    Lock,
    Title,
    SortTitle,
    Plot,
    Outline,
    Year,
    Premiered,
    Runtime,
    SetName,
    Tag,
    Genre,
    Country,
    Season,
    Episode,
    AirsBeforeSeason,
    AirsBeforeEpisode,
    AirsAfterSeason,
    DisplaySeason,
    DisplayEpisode,
}

impl CaptureTarget {
    fn max_bytes(self) -> usize {
        match self {
            Self::Plot | Self::Outline => MAX_PLOT_BYTES,
            _ => MAX_FIELD_BYTES,
        }
    }
}

struct ActiveCapture {
    depth: usize,
    target: CaptureTarget,
    value: String,
}

impl ActiveCapture {
    fn push(&mut self, chunk: &str) {
        push_bounded(&mut self.value, chunk, self.target.max_bytes());
    }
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

/// Decode the XML escapes and numeric references of one text run, once: what a
/// reference decodes to is never read as another one. Anything else (a declared
/// entity, a stray `&`, a control character) stays as written.
fn unescape(chunk: &str) -> Cow<'_, str> {
    if !chunk.contains('&') {
        return Cow::Borrowed(chunk);
    }
    let mut out = String::with_capacity(chunk.len());
    let mut rest = chunk;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        // The longest reference worth decoding is `&#x10FFFF;`.
        let decoded = rest.as_bytes()[1..]
            .iter()
            .take(10)
            .position(|&b| b == b';')
            .and_then(|end| Some((decode_reference(&rest[1..=end])?, end + 2)));
        match decoded {
            Some((ch, len)) => {
                out.push(ch);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn decode_reference(name: &str) -> Option<char> {
    let ch = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            let digits = name.strip_prefix('#')?;
            let code = match digits.strip_prefix(['x', 'X']) {
                Some(hex) if hex.bytes().all(|b| b.is_ascii_hexdigit()) => {
                    u32::from_str_radix(hex, 16).ok()?
                }
                None if digits.bytes().all(|b| b.is_ascii_digit()) => digits.parse().ok()?,
                _ => return None,
            };
            char::from_u32(code).filter(|&c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))?
        }
    };
    Some(ch)
}

/// Fields of the root element, or of the current `<episodedetails>` block.
struct Fields {
    tmdb: FieldState<i64>,
    imdb: FieldState<String>,
    tvdb: FieldState<i64>,
    foreign_id: bool,
    mpaa: FieldState<String>,
    certification: FieldState<String>,
    locked: bool,
    title: Option<String>,
    sort_title: Option<String>,
    plot: Option<String>,
    outline: Option<String>,
    year: Option<i64>,
    premiered: Option<String>,
    runtime_mins: Option<i64>,
    set_name: Option<String>,
    tags: Vec<String>,
    genres: Vec<String>,
    countries: Vec<String>,
    season: Option<u16>,
    episode: Option<u16>,
    airs_before_season: Option<u16>,
    airs_before_episode: Option<u16>,
    airs_after_season: Option<u16>,
    display_season: Option<u16>,
    display_episode: Option<u16>,
}

impl Default for Fields {
    fn default() -> Self {
        Self {
            tmdb: FieldState::Unset,
            imdb: FieldState::Unset,
            tvdb: FieldState::Unset,
            foreign_id: false,
            mpaa: FieldState::Unset,
            certification: FieldState::Unset,
            locked: false,
            title: None,
            sort_title: None,
            plot: None,
            outline: None,
            year: None,
            premiered: None,
            runtime_mins: None,
            set_name: None,
            tags: Vec::new(),
            genres: Vec::new(),
            countries: Vec::new(),
            season: None,
            episode: None,
            airs_before_season: None,
            airs_before_episode: None,
            airs_after_season: None,
            display_season: None,
            display_episode: None,
        }
    }
}

/// The first usable value of a repeated tag stays.
fn keep_first<T>(slot: &mut Option<T>, value: Option<T>) {
    if slot.is_none() {
        *slot = value;
    }
}

/// Add one label unless it is too long, already there in another case, or one
/// too many. The first spelling stays.
fn add_label(labels: &mut Vec<String>, raw: &str, max_bytes: usize) {
    if labels.len() < MAX_LABELS
        && let Some(label) = line(raw).filter(|label| label.len() <= max_bytes)
    {
        velvet_db::local::push_label(labels, &label);
    }
}

impl Fields {
    fn record(&mut self, cap: ActiveCapture) {
        let raw = cap.value.trim();
        if raw.is_empty() {
            return;
        }
        match cap.target {
            CaptureTarget::Tmdb => {
                if let Some(id) = parse_positive_id(raw) {
                    self.tmdb.record(id);
                }
            }
            CaptureTarget::Tvdb => {
                if let Some(id) = parse_positive_id(raw) {
                    self.tvdb.record(id);
                }
            }
            CaptureTarget::ForeignId => self.foreign_id = true,
            CaptureTarget::Imdb => {
                if let Some(id) = parse_imdb_id(raw) {
                    self.imdb.record(id);
                }
            }
            CaptureTarget::GenericId => {
                if let Some(id) = parse_imdb_id(raw) {
                    self.imdb.record(id);
                } else if parse_positive_id(raw).is_some() {
                    // Kodi's old scrapers left their own number here without
                    // saying whose it is.
                    self.foreign_id = true;
                }
            }
            CaptureTarget::Mpaa => {
                if let Some(rating) = parse_certification(raw) {
                    self.mpaa.record(rating);
                }
            }
            CaptureTarget::Certification => {
                if let Some(rating) = parse_certification(raw) {
                    self.certification.record(rating);
                }
            }
            CaptureTarget::Lock => self.locked |= raw == "1" || raw.eq_ignore_ascii_case("true"),
            CaptureTarget::Title => keep_first(&mut self.title, line(raw)),
            CaptureTarget::SortTitle => keep_first(&mut self.sort_title, line(raw)),
            CaptureTarget::SetName => keep_first(&mut self.set_name, line(raw)),
            CaptureTarget::Tag => add_label(&mut self.tags, raw, MAX_TAG_BYTES),
            CaptureTarget::Genre => add_label(&mut self.genres, raw, MAX_GENRE_BYTES),
            CaptureTarget::Country => add_label(&mut self.countries, raw, MAX_COUNTRY_BYTES),
            CaptureTarget::Plot => keep_first(&mut self.plot, Some(raw.to_owned())),
            CaptureTarget::Outline => keep_first(&mut self.outline, Some(raw.to_owned())),
            CaptureTarget::Year => keep_first(&mut self.year, parse_year(raw)),
            CaptureTarget::Premiered => keep_first(&mut self.premiered, parse_date(raw)),
            CaptureTarget::Runtime => keep_first(&mut self.runtime_mins, parse_runtime(raw)),
            CaptureTarget::Season => keep_first(&mut self.season, parse_number(raw)),
            CaptureTarget::Episode => keep_first(&mut self.episode, parse_number(raw)),
            CaptureTarget::AirsBeforeSeason => {
                keep_first(&mut self.airs_before_season, parse_number(raw));
            }
            CaptureTarget::AirsBeforeEpisode => {
                keep_first(&mut self.airs_before_episode, parse_placement_episode(raw));
            }
            CaptureTarget::AirsAfterSeason => {
                keep_first(&mut self.airs_after_season, parse_number(raw));
            }
            CaptureTarget::DisplaySeason => {
                keep_first(&mut self.display_season, parse_number(raw));
            }
            CaptureTarget::DisplayEpisode => {
                keep_first(&mut self.display_episode, parse_placement_episode(raw));
            }
        }
    }

    fn rating(&self) -> Option<String> {
        match &self.mpaa {
            FieldState::Set(v) => Some(v.clone()),
            FieldState::Conflict => None,
            FieldState::Unset => self.certification.clone().into_option(),
        }
    }

    fn into_episode(self) -> EpisodeNfo {
        // Kodi's display position says the same as Jellyfin's airs-before tags.
        let (mut before_season, mut before_episode) =
            (self.airs_before_season, self.airs_before_episode);
        let mut after_season = self.airs_after_season;
        if before_season.is_none()
            && after_season.is_none()
            && let Some(season) = self.display_season
        {
            match self.display_episode {
                Some(episode) if episode >= DISPLAY_AFTER_SEASON => after_season = Some(season),
                episode => (before_season, before_episode) = (Some(season), episode),
            }
        }
        EpisodeNfo {
            certification: self.rating(),
            season: self.season,
            episode: self.episode,
            title: self.title,
            overview: self.plot.or(self.outline),
            aired: self.premiered,
            runtime_mins: self.runtime_mins,
            locked: self.locked,
            airs_before_season: before_season,
            airs_before_episode: before_episode,
            airs_after_season: after_season,
        }
    }
}

/// Linear-time `.nfo` parser supporting Jellyfin/Kodi XML
/// tags (`<tmdbid>`, `<imdbid>`, `<uniqueid type="tmdb|imdb|tvdb">`, `<id>tt...</id>`),
/// Kodi multi-episode files and Kodi URL-NFO / combination-NFO links.
pub(crate) fn parse_nfo_str(text: &str) -> Option<Nfo> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    let mut root_kind: Option<NfoKind> = None;
    let mut bare_snippet = false;
    let mut stack: Vec<String> = Vec::new();
    let mut overflow_depth: usize = 0;
    let mut capture: Option<ActiveCapture> = None;
    let mut fields = Fields::default();
    let mut episodes: Vec<EpisodeNfo> = Vec::new();
    // Only elements of the file's own kind count: `<episodedetails>` after a
    // `<movie>` says nothing about the movie.
    let mut inside_root = false;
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
                    cap.push(&unescape(chunk));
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
                        cap.push(cdata);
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
                    fields.record(capture.take().unwrap());
                }
                stack.truncate(pos);
                if pos == 0 && root_kind == Some(NfoKind::Episode) && inside_root {
                    inside_root = false;
                    flush_episode(&mut fields, &mut episodes);
                }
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
                cap.push("<");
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
                cap.push("<");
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
                "tmdbid" | "imdbid" | "imdb_id" | "tvdbid" | "uniqueid" | "id" | "mpaa"
                | "certification" => {
                    root_kind = Some(NfoKind::Unknown);
                    bare_snippet = true;
                }
                _ => root_kind = Some(NfoKind::Unknown),
            }
        }

        if stack.is_empty() && overflow_depth == 0 && !self_closing {
            inside_root = root_kind.is_some_and(|kind| kind.root_tag() == Some(tag_name.as_str()));
        }

        let target_depth = if bare_snippet { 0 } else { 1 };
        let eligible_parent = bare_snippet || inside_root;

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
                } else if tag_name == "name"
                    && overflow_depth == 0
                    && stack.len() == 2
                    && capture.as_ref().is_some_and(|c| {
                        c.target == CaptureTarget::SetName && c.value.trim().is_empty()
                    })
                {
                    // `<set><name>…</name></set>`; older files put the text in `<set>`.
                    Some(ActiveCapture {
                        depth: 3,
                        target: CaptureTarget::SetName,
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
    if inside_root && kind == NfoKind::Episode {
        // Cut off before its closing tag: what was complete still counts.
        flush_episode(&mut fields, &mut episodes);
    }

    // Kodi URL-NFO / combination-NFO fallback: scan only top-level text outside XML tags.
    if !top_level_text.is_empty() && kind != NfoKind::Episode {
        extract_urls(&top_level_text, &mut kind, &mut fields);
    }

    let nfo = if kind == NfoKind::Episode {
        // The file is as mature as its most mature episode.
        let certification = episodes
            .iter()
            .filter_map(|e| e.certification.clone())
            .max_by_key(|c| crate::parental::normalize_certification(c));
        Nfo {
            kind,
            certification,
            locked: episodes.iter().any(|e| e.locked),
            episodes,
            ..Nfo::default()
        }
    } else {
        Nfo {
            kind,
            certification: fields.rating(),
            tmdb: fields.tmdb.into_option(),
            imdb: fields.imdb.into_option(),
            tvdb: fields.tvdb.into_option(),
            foreign_id: fields.foreign_id,
            locked: fields.locked,
            title: fields.title,
            sort_title: fields.sort_title,
            overview: fields.plot.or(fields.outline),
            year: fields.year,
            premiered: fields.premiered,
            runtime_mins: fields.runtime_mins,
            set_name: fields.set_name,
            tags: fields.tags,
            genres: fields.genres,
            countries: fields.countries,
            episodes: Vec::new(),
        }
    };
    (!nfo.is_empty()).then_some(nfo)
}

fn flush_episode(fields: &mut Fields, episodes: &mut Vec<EpisodeNfo>) {
    let block = std::mem::take(fields).into_episode();
    if block != EpisodeNfo::default() && episodes.len() < MAX_EPISODE_BLOCKS {
        episodes.push(block);
    }
}

fn classify_tag(tag_name: &str, attrs: &str, root_kind: Option<NfoKind>) -> Option<CaptureTarget> {
    let target = match tag_name {
        "mpaa" => CaptureTarget::Mpaa,
        "certification" => CaptureTarget::Certification,
        "lockdata" => CaptureTarget::Lock,
        "title" => CaptureTarget::Title,
        "plot" => CaptureTarget::Plot,
        "outline" => CaptureTarget::Outline,
        "runtime" => CaptureTarget::Runtime,
        _ if root_kind == Some(NfoKind::Episode) => match tag_name {
            "aired" => CaptureTarget::Premiered,
            "season" => CaptureTarget::Season,
            "episode" => CaptureTarget::Episode,
            "airsbefore_season" => CaptureTarget::AirsBeforeSeason,
            "airsbefore_episode" => CaptureTarget::AirsBeforeEpisode,
            "airsafter_season" => CaptureTarget::AirsAfterSeason,
            "displayseason" => CaptureTarget::DisplaySeason,
            "displayepisode" => CaptureTarget::DisplayEpisode,
            _ => return None,
        },
        "sorttitle" => CaptureTarget::SortTitle,
        "year" => CaptureTarget::Year,
        "premiered" => CaptureTarget::Premiered,
        "set" if root_kind == Some(NfoKind::Movie) => CaptureTarget::SetName,
        // Only of a film or a show: a bare snippet has no labels.
        "tag" if matches!(root_kind, Some(NfoKind::Movie | NfoKind::TvShow)) => CaptureTarget::Tag,
        "genre" if matches!(root_kind, Some(NfoKind::Movie | NfoKind::TvShow)) => {
            CaptureTarget::Genre
        }
        "country" if matches!(root_kind, Some(NfoKind::Movie | NfoKind::TvShow)) => {
            CaptureTarget::Country
        }
        "tmdbid" => CaptureTarget::Tmdb,
        "imdbid" | "imdb_id" => CaptureTarget::Imdb,
        "tvdbid" => CaptureTarget::Tvdb,
        "anidbid" | "anilistid" | "malid" | "tvmazeid" | "tvrageid" => CaptureTarget::ForeignId,
        "id" => CaptureTarget::GenericId,
        "uniqueid" => match attr_value(attrs, "type")?.to_ascii_lowercase().as_str() {
            "tmdb" | "themoviedb" => CaptureTarget::Tmdb,
            "imdb" => CaptureTarget::Imdb,
            "tvdb" | "thetvdb" => CaptureTarget::Tvdb,
            "anidb" | "anilist" | "mal" | "myanimelist" | "tvmaze" | "tvrage" | "trakt" => {
                CaptureTarget::ForeignId
            }
            _ => return None,
        },
        _ => return None,
    };
    Some(target)
}

/// One display line: no control characters, runs of whitespace joined.
fn line(raw: &str) -> Option<String> {
    let joined = raw
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!joined.is_empty()).then_some(joined)
}

fn parse_year(raw: &str) -> Option<i64> {
    raw.parse().ok().filter(|y| (1800..=2200).contains(y))
}

/// `YYYY-MM-DD`, with or without a time behind it.
fn parse_date(raw: &str) -> Option<String> {
    let day = raw.get(..10)?;
    chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    Some(day.to_owned())
}

/// Minutes, as in `25` or `25 min`.
fn parse_runtime(raw: &str) -> Option<i64> {
    let end = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    raw[..end]
        .parse()
        .ok()
        .filter(|mins| (1..=6000).contains(mins))
}

// Kodi uses large positive sentinels for positions past the last episode.
fn parse_placement_episode(raw: &str) -> Option<u16> {
    raw.parse::<u64>()
        .ok()
        .map(|n| u16::try_from(n).unwrap_or(u16::MAX))
}

/// A season or episode number. Kodi writes `-1` for "not set".
fn parse_number(raw: &str) -> Option<u16> {
    raw.parse().ok()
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

fn is_image_url(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    [".jpg", ".jpeg", ".png", ".webp", ".svg"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

fn extract_urls(text: &str, kind: &mut NfoKind, fields: &mut Fields) {
    // A link to a poster names the picture, not the title.
    let lower = text
        .to_ascii_lowercase()
        .split_whitespace()
        .filter(|word| !is_image_url(word))
        .collect::<Vec<_>>()
        .join("\n");
    for link in lower.lines() {
        if let Some((_, rest)) = link
            .split_once("//thetvdb.com/")
            .or_else(|| link.split_once("//www.thetvdb.com/"))
        {
            let number = |from: &str| {
                let end = from
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(from.len());
                parse_positive_id(&from[..end])
            };
            let query_id = rest
                .split_once('?')
                .into_iter()
                .flat_map(|(_, query)| query.split('&'))
                .find_map(|pair| number(pair.strip_prefix("id=")?));
            let path_id = ["series/", "dereferrer/series/"]
                .iter()
                .find_map(|prefix| number(rest.strip_prefix(prefix)?));
            if let Some(id) = path_id.or(query_id) {
                fields.tvdb.record(id);
                if *kind == NfoKind::Unknown {
                    *kind = NfoKind::TvShow;
                }
            }
        }
    }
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
                fields.tmdb.record(id);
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
            fields.imdb.record(id);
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
        let ids = parse_nfo_str(episode).unwrap();
        assert!(!ids.has_ids() && !ids.valid_for_series() && !ids.valid_for_movie());
        assert_eq!(
            ids.episodes[0].title.as_deref(),
            Some("Good News About Hell")
        );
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
        assert_eq!(ids.title.as_deref(), Some("&lol2;&xxe;"));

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
    #[test]
    fn text_is_decoded_once_and_bounded() {
        let title = |raw: &str| {
            parse_nfo_str(&format!("<tvshow><title>{raw}</title></tvshow>"))
                .and_then(|nfo| nfo.title)
        };
        for (raw, want) in [
            ("Tom &amp; Jerry", "Tom & Jerry"),
            ("&lt;b&gt; &quot;x&quot; &apos;y&apos;", "<b> \"x\" 'y'"),
            ("Caf&#233; &#xE9;&#Xe9;", "Café éé"),
            // Never twice, however it is nested.
            ("&amp;amp;", "&amp;"),
            ("&amp;#38;lt;", "&#38;lt;"),
            ("&#38;amp;", "&amp;"),
            ("<![CDATA[A &amp; B]]>", "A &amp; B"),
            // Not references: left as they are.
            ("AT&T; R & D &", "AT&T; R & D &"),
            (
                "&custom; &#; &#x; &#+38; &#xD800; &#0;",
                "&custom; &#; &#x; &#+38; &#xD800; &#0;",
            ),
            ("&#99999999999;", "&#99999999999;"),
            ("  Two \n\t lines&#10;here ", "Two lines here"),
            ("é&#x1F600;", "é😀"),
        ] {
            assert_eq!(title(raw).as_deref(), Some(want), "{raw}");
        }
        assert_eq!(title(" &#32; "), None);

        // Cut on a character boundary.
        let long = parse_nfo_str(&format!(
            "<movie><title>x{}</title><plot>x{}</plot><outline>unused</outline></movie>",
            "é".repeat(5000),
            "é".repeat(5000)
        ))
        .unwrap();
        assert_eq!(long.title.unwrap().len(), 255);
        assert_eq!(long.overview.unwrap().len(), 4095);
        let outline = "<movie><outline>Short.</outline><plot> </plot></movie>";
        let outline = parse_nfo_str(outline).unwrap();
        assert_eq!(outline.overview.as_deref(), Some("Short."));
    }

    #[test]
    fn show_and_movie_fields() {
        let show = parse_nfo_str(
            "<tvshow><title>Show</title><sorttitle>Show, The</sorttitle><year>1930</year>
             <premiered>1930-04-19T00:00:00</premiered><runtime>25 min</runtime>
             <lockdata>TRUE</lockdata><thumb aspect=\"poster\">https://example.com/p.jpg</thumb>
             <set><name>Not for shows</name></set>
             <actor><title>Nested</title><tmdbid>9</tmdbid></actor></tvshow>",
        )
        .unwrap();
        let want = Nfo {
            kind: NfoKind::TvShow,
            title: Some("Show".into()),
            sort_title: Some("Show, The".into()),
            year: Some(1930),
            premiered: Some("1930-04-19".into()),
            runtime_mins: Some(25),
            locked: true,
            ..Nfo::default()
        };
        assert_eq!(show, want);
        assert!(show.is_local_only_show());

        for (raw, want) in [
            (
                "<set><name>Vault</name><overview>x</overview></set>",
                "Vault",
            ),
            ("<set>Vault</set>", "Vault"),
        ] {
            let movie = parse_nfo_str(&format!("<movie>{raw}</movie>")).unwrap();
            assert_eq!(movie.set_name.as_deref(), Some(want), "{raw}");
        }
        let odd = "<movie><title>M</title><year>19x</year><premiered>soon</premiered>
                   <runtime>-3</runtime><lockdata>false</lockdata></movie>";
        let odd = parse_nfo_str(odd).unwrap();
        assert_eq!(
            (odd.year, odd.premiered, odd.runtime_mins),
            (None, None, None)
        );
        assert!(!odd.locked);
    }

    #[test]
    fn labels_come_from_the_root_alone_and_are_bounded() {
        for root in ["movie", "tvshow"] {
            let nfo = parse_nfo_str(&format!(
                "<{root}><title>T</title>\
                 <tag> Movie  Night </tag><tag>movie night</tag><tag>Été &amp; Co</tag><tag>ÉTÉ &amp; CO</tag>\
                 <tag/><tag> </tag><tag><![CDATA[4K <HDR>]]></tag>\
                 <genre>Sci-Fi</genre><genre>SCI-FI</genre><genre>Drama</genre>\
                 <country>France</country><country>USA</country>\
                 <actor><name>A</name><tag>actor</tag><genre>actor</genre><country>actor</country></actor>\
                 <set><name>S</name><tag>set</tag><genre>set</genre></set>\
                 <fileinfo><streamdetails><tag>deep</tag></streamdetails></fileinfo></{root}>\
                 <movie><tag>after</tag></movie>"
            ))
            .unwrap();
            let after: &[&str] = if root == "movie" { &["after"] } else { &[] };
            let tags = [&["Movie Night", "Été & Co", "4K <HDR>"], after].concat();
            assert_eq!(nfo.tags, tags, "{root}");
            assert_eq!(nfo.genres, ["Sci-Fi", "Drama"], "{root}");
            assert_eq!(nfo.countries, ["France", "USA"], "{root}");
        }
        // A tag alone is worth keeping. An episode's are not read.
        assert!(parse_nfo_str("<movie><tag>Kids</tag></movie>").is_some());
        for raw in [
            "<episodedetails><tag>E</tag><genre>E</genre></episodedetails>",
            "<tag>bare</tag>",
            "<other><tag>root</tag></other>",
        ] {
            assert!(parse_nfo_str(raw).is_none(), "{raw}");
        }

        // Too long is dropped, not cut, and the list stops at its limit.
        let many: String = (0..100).map(|n| format!("<tag>t{n}</tag>")).collect();
        let nfo = parse_nfo_str(&format!(
            "<movie><tag>{}</tag><tag>{}</tag><genre>{}</genre><country>{}</country>{many}</movie>",
            "x".repeat(MAX_TAG_BYTES + 1),
            "y".repeat(MAX_TAG_BYTES),
            "é".repeat(MAX_GENRE_BYTES),
            "z".repeat(5000),
        ))
        .unwrap();
        assert_eq!(nfo.tags.len(), MAX_LABELS);
        assert_eq!(nfo.tags[0], "y".repeat(MAX_TAG_BYTES));
        assert_eq!(nfo.tags[1], "t0");
        assert!(nfo.genres.is_empty() && nfo.countries.is_empty());
    }

    #[test]
    fn any_catalog_id_keeps_a_show_from_being_local_only() {
        let show =
            |ids: &str| parse_nfo_str(&format!("<tvshow><title>T</title>{ids}</tvshow>")).unwrap();
        assert!(show("").is_local_only_show());
        assert!(
            show("<uniqueid type=\"home\">5</uniqueid><tvdbid>0</tvdbid>").is_local_only_show()
        );
        assert_eq!(show("<tvdbid>72227</tvdbid>").tvdb, Some(72227));
        assert_eq!(
            show("<uniqueid type=\"tvdb\">72227</uniqueid>").tvdb,
            Some(72227)
        );
        // Sonarr's spelling.
        let sonarr = show("<imdb_id>tt0898266</imdb_id>");
        assert_eq!(sonarr.imdb.as_deref(), Some("tt0898266"));
        for ids in [
            "<tmdbid>1</tmdbid>",
            "<imdb_id>tt0898266</imdb_id>",
            "<tvdbid>72227</tvdbid>",
            "<id>72227</id>",
            "<uniqueid type=\"anidb\">1</uniqueid>",
            "<tvmazeid>1</tvmazeid>",
        ] {
            assert!(!show(ids).is_local_only_show(), "{ids}");
        }
        assert!(
            !parse_nfo_str("<tvshow><plot>x</plot></tvshow>")
                .unwrap()
                .is_local_only_show()
        );
        assert!(
            !parse_nfo_str("<movie><title>x</title></movie>")
                .unwrap()
                .is_local_only_show()
        );
    }

    #[test]
    fn each_episode_block_stands_alone() {
        let nfo = parse_nfo_str(
            "<?xml version=\"1.0\"?>
             <episodedetails><title>One</title><season>1</season><episode>1</episode>
               <aired>2001-01-01</aired><mpaa>TV-G</mpaa><lockdata>true</lockdata></episodedetails>
             <episodedetails><title>Two</title><season>1</season><episode>2</episode>
               <mpaa>TV-MA</mpaa><uniqueid type=\"tmdb\">5</uniqueid></episodedetails>",
        )
        .unwrap();
        assert_eq!(nfo.kind, NfoKind::Episode);
        // An episode's own ids are never the show's.
        assert!(!nfo.has_ids());
        assert_eq!(nfo.certification.as_deref(), Some("TV-MA"));
        let [one, two] = &nfo.episodes[..] else {
            panic!("{nfo:?}")
        };
        assert_eq!((one.coordinates(), one.locked), (Some((1, 1)), true));
        assert_eq!(one.aired.as_deref(), Some("2001-01-01"));
        assert_eq!((two.coordinates(), two.locked), (Some((1, 2)), false));
        assert_eq!((two.title.as_deref(), &two.aired), (Some("Two"), &None));

        let many: String = (1..=40)
            .map(|n| {
                format!("<episodedetails><season>1</season><episode>{n}</episode></episodedetails>")
            })
            .collect();
        assert_eq!(parse_nfo_str(&many).unwrap().episodes.len(), 16);
        for (raw, want) in [
            ("<season>0</season><episode>3</episode>", Some((0, 3))),
            ("<season>1</season><episode>0</episode>", None),
            ("<season>-1</season><episode>3</episode>", None),
            ("<season>1</season><episode>70000</episode>", None),
            ("<episode>3</episode>", None),
        ] {
            let nfo = parse_nfo_str(&format!(
                "<episodedetails><title>T</title>{raw}</episodedetails>"
            ));
            assert_eq!(nfo.unwrap().episodes[0].coordinates(), want, "{raw}");
        }
    }

    #[test]
    fn specials_say_where_they_belong() {
        for (raw, want) in [
            (
                "<airsbefore_season>2</airsbefore_season><airsbefore_episode>5</airsbefore_episode>",
                (Some(2), Some(5), None),
            ),
            (
                "<airsbefore_season>2</airsbefore_season><airsbefore_episode>999999</airsbefore_episode>",
                (Some(2), Some(u16::MAX), None),
            ),
            (
                "<airsafter_season>3</airsafter_season>",
                (None, None, Some(3)),
            ),
            (
                "<displayseason>2</displayseason><displayepisode>5</displayepisode>",
                (Some(2), Some(5), None),
            ),
            (
                "<displayseason>2</displayseason><displayepisode>4096</displayepisode>",
                (None, None, Some(2)),
            ),
            (
                "<displayseason>-1</displayseason><displayepisode>-1</displayepisode>",
                (None, None, None),
            ),
            (
                "<airsafter_season>3</airsafter_season><displayseason>1</displayseason>",
                (None, None, Some(3)),
            ),
        ] {
            let nfo = format!("<episodedetails><title>T</title>{raw}</episodedetails>");
            let ep = parse_nfo_str(&nfo).unwrap().episodes.remove(0);
            assert_eq!(
                (
                    ep.airs_before_season,
                    ep.airs_before_episode,
                    ep.airs_after_season
                ),
                want,
                "{raw}"
            );
        }
    }
}
