//! Foundation 3B Part C wire contract: Declarative Lenses and evidence import.
//!
//! * [`LensParams`] is what clients send (`GET` query string or `POST` JSON):
//!   every field optional, plus a `preset`. [`LensParams::resolve`] validates
//!   it into a normalized, fully specified [`LensQuery`] or a closed
//!   [`LensError`] with fixed text.
//! * [`DiscoveryPage`] is the answer: items in the lens's global order, an
//!   opaque authenticated keyset cursor, and the lens that actually ran
//!   ([`AppliedLens`], including the *effective* sort when `relevance` falls
//!   back to `year_desc`).
//! * The evidence types ([`WorkEvidence`], [`CreditEvidence`],
//!   [`RelationEvidence`]) mirror the WIT v2 assertions in Foundation 1
//!   vocabulary; the plugin host converts lifted pages into them and
//!   `VelvetDb::import_evidence` writes them into the works graph.
//!
//! Everything here is pure: no I/O, and the only clock is the one passed in.

use chrono::{DateTime, Datelike, Utc};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::works::{AliasSpan, EntityKind, TitleKind, WorkDomain, WorkStatus};

/// Default page size.
pub const DEFAULT_LIMIT: u32 = 24;
/// Largest page size; larger requests are clamped.
pub const MAX_LIMIT: u32 = 100;
/// Most tags in one of `tags_all` / `tags_any` / `tags_none`.
pub const MAX_TAGS_PER_LIST: usize = 16;
/// Longest tag slug (matches Foundation 1's `work_tags.tag_slug` rule).
pub const MAX_TAG_LEN: usize = 64;
/// Longest `studio_id` / `person_id` in bytes (Foundation 1 edge endpoint cap).
pub const MAX_ENTITY_ID_LEN: usize = 256;
/// Longest cursor accepted; anything longer is `invalid cursor`.
pub const MAX_CURSOR_LEN: usize = 16 * 1024;
/// Largest `POST /api/v1/discovery` body.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Tags carried per [`LensItem`].
pub const ITEM_TAG_LIMIT: usize = 5;

// ---------------------------------------------------------------------------
// Closed vocabularies
// ---------------------------------------------------------------------------

/// The order a lens walks in. The global order (identical in SQL and Rust):
///
/// | Sort | Key | Direction | Tie |
/// | :--- | :--- | :--- | :--- |
/// | `year_desc` | `year` | DESC | `work_id` DESC |
/// | `year_asc` | `year` | ASC | `work_id` ASC |
/// | `runtime_asc` | `runtime_mins` | ASC | `work_id` ASC |
/// | `title_asc` | `sort_title` (bytewise) | ASC | `work_id` ASC |
/// | `updated` | `updated_at` | DESC | `work_id` DESC |
/// | `next_airing` | `next_airing_at` | ASC | `work_id` ASC |
/// | `relevance` | max visible matched tag rank | DESC | `work_id` ASC |
///
/// NULL years and runtimes sort after every non-NULL key in both directions,
/// ordered by `work_id` in the tie direction. `next_airing` lists only works
/// with a scheduled next airing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LensSort {
    YearDesc,
    YearAsc,
    RuntimeAsc,
    TitleAsc,
    Updated,
    NextAiring,
    Relevance,
}

impl LensSort {
    pub const ALL: [Self; 7] = [
        Self::YearDesc,
        Self::YearAsc,
        Self::RuntimeAsc,
        Self::TitleAsc,
        Self::Updated,
        Self::NextAiring,
        Self::Relevance,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::YearDesc => "year_desc",
            Self::YearAsc => "year_asc",
            Self::RuntimeAsc => "runtime_asc",
            Self::TitleAsc => "title_asc",
            Self::Updated => "updated",
            Self::NextAiring => "next_airing",
            Self::Relevance => "relevance",
        }
    }

    /// Case-insensitive inverse of [`Self::as_str`].
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|s| s.as_str().eq_ignore_ascii_case(raw.trim()))
    }

    /// Is the primary key descending?
    pub const fn key_desc(self) -> bool {
        matches!(self, Self::YearDesc | Self::Updated | Self::Relevance)
    }

    /// Is the `work_id` tie-break descending?
    pub const fn tie_desc(self) -> bool {
        matches!(self, Self::YearDesc | Self::Updated)
    }

    /// Can the key be NULL (and so does the order have a NULL phase)?
    pub const fn nullable(self) -> bool {
        matches!(self, Self::YearDesc | Self::YearAsc | Self::RuntimeAsc)
    }

    /// Is the key text (`sort_title`, `updated_at`) rather than an integer?
    pub const fn text_key(self) -> bool {
        matches!(self, Self::TitleAsc | Self::Updated)
    }
}

/// An anime broadcast season. Serialized in AniList's spelling (`WINTER`);
/// parsed case-insensitively.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AnimeSeason {
    Winter,
    Spring,
    Summer,
    Fall,
}

impl AnimeSeason {
    pub const ALL: [Self; 4] = [Self::Winter, Self::Spring, Self::Summer, Self::Fall];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Winter => "WINTER",
            Self::Spring => "SPRING",
            Self::Summer => "SUMMER",
            Self::Fall => "FALL",
        }
    }

    /// Case-insensitive inverse of [`Self::as_str`].
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|s| s.as_str().eq_ignore_ascii_case(raw.trim()))
    }

    /// The broadcast quarter a month (1..=12) belongs to: January–March is
    /// winter, April–June spring, July–September summer, October–December
    /// fall (the cour calendar seasonal charts use).
    pub const fn of_month(month: u32) -> Self {
        match month {
            1..=3 => Self::Winter,
            4..=6 => Self::Spring,
            7..=9 => Self::Summer,
            _ => Self::Fall,
        }
    }

    /// The season and season year `now` falls in (UTC).
    pub fn current(now: DateTime<Utc>) -> SeasonDefault {
        let year = now
            .year()
            .clamp(MIN_SEASON_YEAR as i32, MAX_SEASON_YEAR as i32) as u16;
        SeasonDefault {
            season: Self::of_month(now.month()),
            season_year: year,
        }
    }
}

const MIN_SEASON_YEAR: u16 = 1900;
const MAX_SEASON_YEAR: u16 = 2100;
const MAX_YEAR: u16 = 9999;
const MAX_RUNTIME_MINS: u16 = 1000;
const MAX_EPISODES: u32 = 10_000;

/// A curated lens. Studio, person, tag-rank, and format filters are ordinary
/// parameters on top of any preset (or none).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LensPreset {
    #[serde(rename = "under_95_min")]
    Under95Min,
    #[serde(rename = "miniseries")]
    Miniseries,
    #[serde(rename = "seasonal_anime")]
    SeasonalAnime,
    #[serde(rename = "currently_airing")]
    CurrentlyAiring,
    #[serde(rename = "anime_films")]
    AnimeFilms,
    #[serde(rename = "anime_ova_ona")]
    AnimeOvaOna,
}

impl LensPreset {
    pub const ALL: [Self; 6] = [
        Self::Under95Min,
        Self::Miniseries,
        Self::SeasonalAnime,
        Self::CurrentlyAiring,
        Self::AnimeFilms,
        Self::AnimeOvaOna,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Under95Min => "under_95_min",
            Self::Miniseries => "miniseries",
            Self::SeasonalAnime => "seasonal_anime",
            Self::CurrentlyAiring => "currently_airing",
            Self::AnimeFilms => "anime_films",
            Self::AnimeOvaOna => "anime_ova_ona",
        }
    }

    /// Case-insensitive inverse of [`Self::as_str`].
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|p| p.as_str().eq_ignore_ascii_case(raw.trim()))
    }

    /// The library section the preset belongs to.
    pub const fn vertical(self) -> WorkDomain {
        match self {
            Self::Under95Min => WorkDomain::Movie,
            Self::Miniseries => WorkDomain::Tv,
            Self::SeasonalAnime | Self::CurrentlyAiring | Self::AnimeFilms | Self::AnimeOvaOna => {
                WorkDomain::Anime
            }
        }
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Under95Min => "Under 95 minutes",
            Self::Miniseries => "Miniseries",
            Self::SeasonalAnime => "This season",
            Self::CurrentlyAiring => "Currently airing",
            Self::AnimeFilms => "Anime films",
            Self::AnimeOvaOna => "OVAs, ONAs and specials",
        }
    }

    /// Does the preset default `season` + `season_year` from the clock?
    pub const fn defaults_season(self) -> bool {
        matches!(self, Self::SeasonalAnime)
    }

    /// The preset's lens before clock defaults and explicit parameters.
    fn base(self) -> LensQuery {
        let mut q = LensQuery::default();
        match self {
            Self::Under95Min => {
                q.domain = vec![WorkDomain::Movie];
                q.formats = vec![EntityKind::Movie];
                q.max_runtime_mins = Some(95);
                q.sort = LensSort::YearDesc;
            }
            Self::Miniseries => {
                q.domain = vec![WorkDomain::Tv];
                q.formats = vec![EntityKind::Series];
                q.max_episodes = Some(13);
                q.sort = LensSort::YearDesc;
            }
            Self::SeasonalAnime => {
                q.domain = vec![WorkDomain::Anime];
                q.formats = vec![EntityKind::Cour, EntityKind::Ona, EntityKind::Short];
                q.sort = LensSort::TitleAsc;
            }
            Self::CurrentlyAiring => {
                q.domain = vec![WorkDomain::Anime];
                q.airing_status = Some(WorkStatus::Releasing);
                q.sort = LensSort::NextAiring;
            }
            Self::AnimeFilms => {
                q.domain = vec![WorkDomain::Anime];
                q.formats = vec![EntityKind::Movie];
                q.sort = LensSort::YearDesc;
            }
            Self::AnimeOvaOna => {
                q.domain = vec![WorkDomain::Anime];
                q.formats = vec![EntityKind::Ova, EntityKind::Ona, EntityKind::Special];
                q.sort = LensSort::YearDesc;
            }
        }
        q
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Every way a lens request can be refused. Closed, with fixed text: no
/// client input is ever echoed back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LensError {
    UnknownParameter,
    Malformed,
    BodyTooLarge,
    UnknownPreset,
    InvalidDomain,
    InvalidFormat,
    EmptyListElement,
    InvalidTag,
    TooManyTags,
    InvalidTagRank,
    InvalidSeason,
    SeasonWithoutYear,
    InvalidSeasonYear,
    InvalidStatus,
    InvalidYear,
    InvalidYearRange,
    InvalidRuntime,
    InvalidEpisodes,
    InvalidEntityId,
    InvalidSort,
    InvalidCursor,
    CursorMismatch,
    StaleCursor,
}

impl LensError {
    pub const ALL: [Self; 23] = [
        Self::UnknownParameter,
        Self::Malformed,
        Self::BodyTooLarge,
        Self::UnknownPreset,
        Self::InvalidDomain,
        Self::InvalidFormat,
        Self::EmptyListElement,
        Self::InvalidTag,
        Self::TooManyTags,
        Self::InvalidTagRank,
        Self::InvalidSeason,
        Self::SeasonWithoutYear,
        Self::InvalidSeasonYear,
        Self::InvalidStatus,
        Self::InvalidYear,
        Self::InvalidYearRange,
        Self::InvalidRuntime,
        Self::InvalidEpisodes,
        Self::InvalidEntityId,
        Self::InvalidSort,
        Self::InvalidCursor,
        Self::CursorMismatch,
        Self::StaleCursor,
    ];

    /// The fixed, client-facing message.
    pub const fn message(self) -> &'static str {
        match self {
            Self::UnknownParameter => "unknown lens parameter",
            Self::Malformed => "malformed lens parameters",
            Self::BodyTooLarge => "lens request body is too large",
            Self::UnknownPreset => "unknown lens preset",
            Self::InvalidDomain => "domain must be movie, tv, or anime",
            Self::InvalidFormat => {
                "formats must be franchise, movie, series, cour, ova, ona, special, short, or extra"
            }
            Self::EmptyListElement => "list parameters must not contain empty elements",
            Self::InvalidTag => "tags must be 1-64 chars of [a-z0-9_-]",
            Self::TooManyTags => "at most 16 tags per list",
            Self::InvalidTagRank => "min_tag_rank must be 0..=100",
            Self::InvalidSeason => "season must be WINTER, SPRING, SUMMER, or FALL",
            Self::SeasonWithoutYear => "season requires season_year",
            Self::InvalidSeasonYear => "season_year must be 1900..=2100",
            Self::InvalidStatus => {
                "airing_status must be releasing, finished, upcoming, or cancelled"
            }
            Self::InvalidYear => "min_year and max_year must be 0..=9999",
            Self::InvalidYearRange => "min_year must not exceed max_year",
            Self::InvalidRuntime => "max_runtime_mins must be 1..=1000",
            Self::InvalidEpisodes => "max_episodes must be 1..=10000",
            Self::InvalidEntityId => "studio_id and person_id must be 1-256 bytes",
            Self::InvalidSort => {
                "sort must be year_desc, year_asc, runtime_asc, title_asc, updated, next_airing, or relevance"
            }
            Self::InvalidCursor => "invalid cursor",
            Self::CursorMismatch => "cursor does not match this lens",
            Self::StaleCursor => "cursor is stale; restart the lens",
        }
    }
}

impl std::fmt::Display for LensError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for LensError {}

// ---------------------------------------------------------------------------
// Query
// ---------------------------------------------------------------------------

/// The normalized, fully specified lens. Lists are sorted and deduplicated,
/// so equal lenses serialize identically (the cursor fingerprint relies on
/// it). Empty `domain` / `formats` mean "every domain / kind".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LensQuery {
    pub domain: Vec<WorkDomain>,
    pub formats: Vec<EntityKind>,
    /// Every tag must be present (visible, rank ≥ `min_tag_rank`).
    pub tags_all: Vec<String>,
    /// At least one tag must be present (visible, rank ≥ `min_tag_rank`).
    pub tags_any: Vec<String>,
    /// No tag may be present at any visible rank.
    pub tags_none: Vec<String>,
    pub min_tag_rank: u8,
    /// Spoiler-flagged tag rows are invisible everywhere (default `true`).
    pub exclude_spoilers: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub studio_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season: Option<AnimeSeason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season_year: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub airing_status: Option<WorkStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_year: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_year: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_runtime_mins: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_episodes: Option<u32>,
    /// The *requested* sort; see [`AppliedLens::effective_sort`].
    pub sort: LensSort,
    pub limit: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

impl Default for LensQuery {
    fn default() -> Self {
        Self {
            domain: Vec::new(),
            formats: Vec::new(),
            tags_all: Vec::new(),
            tags_any: Vec::new(),
            tags_none: Vec::new(),
            min_tag_rank: 0,
            exclude_spoilers: true,
            studio_id: None,
            person_id: None,
            season: None,
            season_year: None,
            airing_status: None,
            min_year: None,
            max_year: None,
            max_runtime_mins: None,
            max_episodes: None,
            sort: LensSort::YearDesc,
            limit: DEFAULT_LIMIT,
            cursor: None,
        }
    }
}

impl LensQuery {
    /// Does the lens carry positive tag predicates (`tags_all` / `tags_any`)?
    pub fn has_positive_tags(&self) -> bool {
        !self.tags_all.is_empty() || !self.tags_any.is_empty()
    }
}

/// A season default the preset took from the clock (or from a cursor, which
/// freezes it for the whole traversal).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SeasonDefault {
    pub season: AnimeSeason,
    pub season_year: u16,
}

/// The outcome of [`LensParams::resolve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLens {
    pub preset: Option<LensPreset>,
    pub query: LensQuery,
    /// Set when `season` / `season_year` came from the preset default rather
    /// than the request.
    pub season_default: Option<SeasonDefault>,
}

/// What a client sends: every field optional, plus `preset`. `GET` lists are
/// comma separated (`tags_all=mecha,space`) and `POST` lists are JSON arrays
/// (either spelling is accepted in both); an empty element is an error.
/// Numbers and booleans may be JSON values or strings. A full [`LensQuery`]
/// JSON parses as a `LensParams` body and resolves to itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LensParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(
        default,
        deserialize_with = "de_list",
        skip_serializing_if = "Option::is_none"
    )]
    pub domain: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "de_list",
        skip_serializing_if = "Option::is_none"
    )]
    pub formats: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "de_list",
        skip_serializing_if = "Option::is_none"
    )]
    pub tags_all: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "de_list",
        skip_serializing_if = "Option::is_none"
    )]
    pub tags_any: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "de_list",
        skip_serializing_if = "Option::is_none"
    )]
    pub tags_none: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "de_int",
        skip_serializing_if = "Option::is_none"
    )]
    pub min_tag_rank: Option<i64>,
    #[serde(
        default,
        deserialize_with = "de_bool",
        skip_serializing_if = "Option::is_none"
    )]
    pub exclude_spoilers: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<String>,
    #[serde(
        default,
        deserialize_with = "de_int",
        skip_serializing_if = "Option::is_none"
    )]
    pub season_year: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub airing_status: Option<String>,
    #[serde(
        default,
        deserialize_with = "de_int",
        skip_serializing_if = "Option::is_none"
    )]
    pub min_year: Option<i64>,
    #[serde(
        default,
        deserialize_with = "de_int",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_year: Option<i64>,
    #[serde(
        default,
        deserialize_with = "de_int",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_runtime_mins: Option<i64>,
    #[serde(
        default,
        deserialize_with = "de_int",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_episodes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    #[serde(
        default,
        deserialize_with = "de_int",
        skip_serializing_if = "Option::is_none"
    )]
    pub limit: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Every [`LensParams`] field name, for strict unknown-parameter detection.
pub const LENS_PARAM_FIELDS: [&str; 20] = [
    "preset",
    "domain",
    "formats",
    "tags_all",
    "tags_any",
    "tags_none",
    "min_tag_rank",
    "exclude_spoilers",
    "studio_id",
    "person_id",
    "season",
    "season_year",
    "airing_status",
    "min_year",
    "max_year",
    "max_runtime_mins",
    "max_episodes",
    "sort",
    "limit",
    "cursor",
];

/// A string (split on commas) or a sequence of strings. Empty elements are
/// kept so [`LensParams::resolve`] can reject them with fixed text.
fn de_list<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::<Raw>::deserialize(d)? {
        None => None,
        Some(Raw::One(s)) => Some(s.split(',').map(str::to_owned).collect()),
        Some(Raw::Many(v)) => Some(v),
    })
}

fn de_int<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Int(i64),
        Text(String),
    }
    match Option::<Raw>::deserialize(d)? {
        None => Ok(None),
        Some(Raw::Int(i)) => Ok(Some(i)),
        Some(Raw::Text(s)) => s
            .trim()
            .parse::<i64>()
            .map(Some)
            .map_err(|_| D::Error::custom("expected an integer")),
    }
}

fn de_bool<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Bool(bool),
        Text(String),
    }
    match Option::<Raw>::deserialize(d)? {
        None => Ok(None),
        Some(Raw::Bool(b)) => Ok(Some(b)),
        Some(Raw::Text(s)) => match s.trim() {
            "true" | "1" => Ok(Some(true)),
            "false" | "0" => Ok(Some(false)),
            _ => Err(D::Error::custom("expected a boolean")),
        },
    }
}

/// Decode one `application/x-www-form-urlencoded` component.
fn form_decode(raw: &str) -> Result<String, LensError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = |b: u8| (b as char).to_digit(16);
                let (Some(hi), Some(lo)) = (
                    bytes.get(i + 1).copied().and_then(hex),
                    bytes.get(i + 2).copied().and_then(hex),
                ) else {
                    return Err(LensError::Malformed);
                };
                out.push((hi * 16 + lo) as u8);
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).map_err(|_| LensError::Malformed)
}

impl LensParams {
    /// Parse a `GET` query string (without the leading `?`). Unknown keys are
    /// [`LensError::UnknownParameter`]; repeated keys and bad escapes are
    /// [`LensError::Malformed`].
    pub fn from_query(query: &str) -> Result<Self, LensError> {
        if query.len() > MAX_BODY_BYTES {
            return Err(LensError::BodyTooLarge);
        }
        let mut map = serde_json::Map::new();
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = form_decode(key)?;
            if !LENS_PARAM_FIELDS.contains(&key.as_str()) {
                return Err(LensError::UnknownParameter);
            }
            let value = form_decode(value)?;
            if map.insert(key, serde_json::Value::String(value)).is_some() {
                return Err(LensError::Malformed);
            }
        }
        serde_json::from_value(serde_json::Value::Object(map)).map_err(|_| LensError::Malformed)
    }

    /// Parse a `POST` JSON body (an object).
    pub fn from_json(body: &[u8]) -> Result<Self, LensError> {
        if body.len() > MAX_BODY_BYTES {
            return Err(LensError::BodyTooLarge);
        }
        let value: serde_json::Value =
            serde_json::from_slice(body).map_err(|_| LensError::Malformed)?;
        let serde_json::Value::Object(map) = &value else {
            return Err(LensError::Malformed);
        };
        if map.keys().any(|k| !LENS_PARAM_FIELDS.contains(&k.as_str())) {
            return Err(LensError::UnknownParameter);
        }
        serde_json::from_value(value).map_err(|_| LensError::Malformed)
    }

    /// Validate and normalize against the clock `now` (seasonal defaults).
    pub fn resolve(&self, now: DateTime<Utc>) -> Result<ResolvedLens, LensError> {
        self.resolve_frozen(now, None)
    }

    /// [`Self::resolve`], but a preset's season default comes from `frozen`
    /// (a cursor's) instead of the clock. `frozen` only fills what the
    /// request omits; it never overrides an explicit season.
    pub fn resolve_frozen(
        &self,
        now: DateTime<Utc>,
        frozen: Option<SeasonDefault>,
    ) -> Result<ResolvedLens, LensError> {
        let preset = match self.preset.as_deref() {
            None => None,
            Some(raw) => Some(LensPreset::parse(raw).ok_or(LensError::UnknownPreset)?),
        };
        let mut q = preset.map(LensPreset::base).unwrap_or_default();

        if let Some(raw) = &self.domain {
            q.domain = parse_list(raw, |s| {
                WorkDomain::parse(&s.to_ascii_lowercase()).ok_or(LensError::InvalidDomain)
            })?;
        }
        if let Some(raw) = &self.formats {
            q.formats = parse_list(raw, |s| {
                EntityKind::parse(&s.to_ascii_lowercase()).ok_or(LensError::InvalidFormat)
            })?;
        }
        for (raw, slot) in [
            (&self.tags_all, &mut q.tags_all),
            (&self.tags_any, &mut q.tags_any),
            (&self.tags_none, &mut q.tags_none),
        ] {
            if let Some(raw) = raw {
                let tags = parse_list(raw, |s| {
                    let slug = s.to_ascii_lowercase();
                    is_tag_slug(&slug)
                        .then_some(slug)
                        .ok_or(LensError::InvalidTag)
                })?;
                if tags.len() > MAX_TAGS_PER_LIST {
                    return Err(LensError::TooManyTags);
                }
                *slot = tags;
            }
        }
        if let Some(rank) = self.min_tag_rank {
            q.min_tag_rank = u8::try_from(rank)
                .ok()
                .filter(|r| *r <= 100)
                .ok_or(LensError::InvalidTagRank)?;
        }
        if let Some(flag) = self.exclude_spoilers {
            q.exclude_spoilers = flag;
        }
        for (raw, slot) in [
            (&self.studio_id, &mut q.studio_id),
            (&self.person_id, &mut q.person_id),
        ] {
            if let Some(raw) = raw {
                let id = raw.trim();
                if id.is_empty() || id.len() > MAX_ENTITY_ID_LEN {
                    return Err(LensError::InvalidEntityId);
                }
                *slot = Some(id.to_string());
            }
        }
        let season = match &self.season {
            None => None,
            Some(raw) => Some(AnimeSeason::parse(raw).ok_or(LensError::InvalidSeason)?),
        };
        let season_year = match self.season_year {
            None => None,
            Some(y) => Some(
                u16::try_from(y)
                    .ok()
                    .filter(|y| (MIN_SEASON_YEAR..=MAX_SEASON_YEAR).contains(y))
                    .ok_or(LensError::InvalidSeasonYear)?,
            ),
        };
        if season.is_some() && season_year.is_none() {
            return Err(LensError::SeasonWithoutYear);
        }
        let mut season_default = None;
        if season.is_some() || season_year.is_some() {
            q.season = season;
            q.season_year = season_year;
        } else if preset.is_some_and(LensPreset::defaults_season) {
            let d = frozen.unwrap_or_else(|| AnimeSeason::current(now));
            q.season = Some(d.season);
            q.season_year = Some(d.season_year);
            season_default = Some(d);
        }
        if let Some(raw) = &self.airing_status {
            q.airing_status = Some(parse_status(raw)?);
        }
        let year = |y: Option<i64>| -> Result<Option<u16>, LensError> {
            y.map(|y| {
                u16::try_from(y)
                    .ok()
                    .filter(|y| *y <= MAX_YEAR)
                    .ok_or(LensError::InvalidYear)
            })
            .transpose()
        };
        if self.min_year.is_some() {
            q.min_year = year(self.min_year)?;
        }
        if self.max_year.is_some() {
            q.max_year = year(self.max_year)?;
        }
        if let (Some(lo), Some(hi)) = (q.min_year, q.max_year)
            && lo > hi
        {
            return Err(LensError::InvalidYearRange);
        }
        if let Some(m) = self.max_runtime_mins {
            q.max_runtime_mins = Some(
                u16::try_from(m)
                    .ok()
                    .filter(|m| (1..=MAX_RUNTIME_MINS).contains(m))
                    .ok_or(LensError::InvalidRuntime)?,
            );
        }
        if let Some(e) = self.max_episodes {
            q.max_episodes = Some(
                u32::try_from(e)
                    .ok()
                    .filter(|e| (1..=MAX_EPISODES).contains(e))
                    .ok_or(LensError::InvalidEpisodes)?,
            );
        }
        if let Some(raw) = &self.sort {
            q.sort = LensSort::parse(raw).ok_or(LensError::InvalidSort)?;
        }
        q.limit = match self.limit {
            None => DEFAULT_LIMIT,
            Some(l) => l.clamp(1, i64::from(MAX_LIMIT)) as u32,
        };
        if let Some(cursor) = &self.cursor {
            if cursor.is_empty() || cursor.len() > MAX_CURSOR_LEN {
                return Err(LensError::InvalidCursor);
            }
            q.cursor = Some(cursor.clone());
        }
        Ok(ResolvedLens {
            preset,
            query: q,
            season_default,
        })
    }
}

/// Parse, sort, and deduplicate a list; an empty element is an error.
fn parse_list<T: Ord>(
    raw: &[String],
    parse: impl Fn(&str) -> Result<T, LensError>,
) -> Result<Vec<T>, LensError> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let item = item.trim();
        if item.is_empty() {
            return Err(LensError::EmptyListElement);
        }
        out.push(parse(item)?);
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// `[a-z0-9_-]{1,64}` (Foundation 1's `work_tags.tag_slug` alphabet).
pub fn is_tag_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_TAG_LEN
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Velvet spellings, plus AniList's (`RELEASING`, `NOT_YET_RELEASED`, ...).
fn parse_status(raw: &str) -> Result<WorkStatus, LensError> {
    let lower = raw.trim().to_ascii_lowercase();
    WorkStatus::parse(&lower)
        .or(match lower.as_str() {
            "not_yet_released" => Some(WorkStatus::Upcoming),
            "canceled" => Some(WorkStatus::Cancelled),
            _ => None,
        })
        .ok_or(LensError::InvalidStatus)
}

impl From<&LensQuery> for LensParams {
    /// Every field explicit, so `LensParams::from(&q).resolve(_)` is `q`.
    fn from(q: &LensQuery) -> Self {
        let strings = |v: &[String]| Some(v.to_vec());
        Self {
            preset: None,
            domain: Some(q.domain.iter().map(|d| d.as_str().to_string()).collect()),
            formats: Some(q.formats.iter().map(|k| k.as_str().to_string()).collect()),
            tags_all: strings(&q.tags_all),
            tags_any: strings(&q.tags_any),
            tags_none: strings(&q.tags_none),
            min_tag_rank: Some(i64::from(q.min_tag_rank)),
            exclude_spoilers: Some(q.exclude_spoilers),
            studio_id: q.studio_id.clone(),
            person_id: q.person_id.clone(),
            season: q.season.map(|s| s.as_str().to_string()),
            season_year: q.season_year.map(i64::from),
            airing_status: q.airing_status.map(|s| s.as_str().to_string()),
            min_year: q.min_year.map(i64::from),
            max_year: q.max_year.map(i64::from),
            max_runtime_mins: q.max_runtime_mins.map(i64::from),
            max_episodes: q.max_episodes.map(i64::from),
            sort: Some(q.sort.as_str().to_string()),
            limit: Some(i64::from(q.limit)),
            cursor: q.cursor.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------

/// The lens that actually ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedLens {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<LensPreset>,
    /// The resolved query (season defaults filled in, cursor removed).
    pub query: LensQuery,
    /// `query.sort`, except `relevance` without positive tags or without a
    /// driver within the candidate cap runs as `year_desc`.
    pub effective_sort: LensSort,
}

/// One page of a lens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveryPage {
    pub items: Vec<LensItem>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Driver plan: the exact filtered count (≤ 1,000) for this request's
    /// snapshot, independent of the cursor. Walk plan: the item count on a
    /// first page with nothing more. Otherwise unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_estimate: Option<u64>,
    /// The per-request visit budget ended this page early; `has_more` and
    /// the cursor still continue the walk exactly.
    pub partial: bool,
    pub applied_lens: AppliedLens,
}

/// A visible tag on a [`LensItem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LensTag {
    pub slug: String,
    pub name: String,
    pub rank: u8,
    #[serde(default)]
    pub spoiler: bool,
}

/// One work on a lens page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LensItem {
    pub work_id: i64,
    /// A legacy media id `/api/v1/media/{id}` serves (present in the local
    /// catalog); `None` for cours and franchises without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_id: Option<String>,
    pub kind: EntityKind,
    pub domain: WorkDomain,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<WorkStatus>,
    /// Up to five visible tags, strongest first.
    #[serde(default)]
    pub tags: Vec<LensTag>,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_mins: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<AnimeSeason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_year: Option<u16>,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_airing_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_episode: Option<u32>,
}

/// One preset, as `GET /api/v1/discovery/lenses` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LensPresetDescriptor {
    pub id: LensPreset,
    pub vertical: WorkDomain,
    pub title: String,
    /// The preset's lens, resolved against the request clock.
    pub query: LensQuery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LensPresetsResponse {
    pub presets: Vec<LensPresetDescriptor>,
}

/// Every preset resolved against `now`.
pub fn lens_presets(now: DateTime<Utc>) -> LensPresetsResponse {
    let presets = LensPreset::ALL
        .into_iter()
        .map(|id| {
            let params = LensParams {
                preset: Some(id.as_str().to_string()),
                ..Default::default()
            };
            let query = params
                .resolve(now)
                .map(|r| r.query)
                .unwrap_or_else(|_| id.base());
            LensPresetDescriptor {
                id,
                vertical: id.vertical(),
                title: id.title().to_string(),
                query,
            }
        })
        .collect();
    LensPresetsResponse { presets }
}

// ---------------------------------------------------------------------------
// Schedules
// ---------------------------------------------------------------------------

/// A work's airing schedule (lens-owned `work_schedule` row).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkSchedule {
    pub work_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<AnimeSeason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_year: Option<u16>,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_airing_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_episode: Option<u32>,
}

impl WorkSchedule {
    /// Nothing scheduled at all.
    pub const fn is_empty(&self) -> bool {
        self.season.is_none()
            && self.season_year.is_none()
            && self.next_airing_at.is_none()
            && self.next_episode.is_none()
    }
}

// ---------------------------------------------------------------------------
// Evidence (WIT v2 assertions in Foundation 1 vocabulary)
// ---------------------------------------------------------------------------

/// The nine Foundation 1 namespaces plus provider-owned extras
/// (`(namespace, id)`, namespace `[a-z0-9_]{1,32}`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EvidenceIds {
    pub tmdb: Option<u64>,
    pub imdb: Option<String>,
    pub trakt: Option<u64>,
    pub tvdb: Option<u64>,
    pub anilist: Option<u64>,
    pub mal: Option<u64>,
    pub anidb: Option<u64>,
    pub kitsu: Option<u64>,
    pub wikidata: Option<String>,
    pub others: Vec<(String, String)>,
}

impl EvidenceIds {
    pub fn is_empty(&self) -> bool {
        self.tmdb.is_none()
            && self.imdb.is_none()
            && self.trakt.is_none()
            && self.tvdb.is_none()
            && self.anilist.is_none()
            && self.mal.is_none()
            && self.anidb.is_none()
            && self.kitsu.is_none()
            && self.wikidata.is_none()
            && self.others.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceTitle {
    pub kind: TitleKind,
    #[serde(default)]
    pub lang: Option<String>,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceTag {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub category: Option<String>,
    pub rank: u8,
    #[serde(default)]
    pub spoiler: bool,
}

/// One mapping from an external id onto the asserted work, with the exact
/// numbering span it covers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceAlias {
    pub namespace: String,
    /// The namespace's own kind: `movie`, `tv`, `anime`.
    pub kind: String,
    pub id: String,
    #[serde(default)]
    pub span: Option<AliasSpan>,
    pub confidence: f64,
}

/// One asserted work.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkEvidence {
    /// Whole-work identities (un-spanned aliases).
    pub ids: EvidenceIds,
    pub kind: EntityKind,
    pub domain: WorkDomain,
    pub title: String,
    #[serde(default)]
    pub titles: Vec<EvidenceTitle>,
    #[serde(default)]
    pub year: Option<u16>,
    #[serde(default)]
    pub runtime_mins: Option<u16>,
    #[serde(default)]
    pub episode_count: Option<u32>,
    #[serde(default)]
    pub status: Option<WorkStatus>,
    #[serde(default)]
    pub season: Option<AnimeSeason>,
    #[serde(default)]
    pub season_year: Option<u16>,
    /// Unix seconds.
    #[serde(default)]
    pub next_airing_at: Option<i64>,
    #[serde(default)]
    pub next_airing_episode: Option<u32>,
    #[serde(default)]
    pub original_language: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
    /// Provider score on a 0–10 scale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<f32>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub tags: Vec<EvidenceTag>,
    #[serde(default)]
    pub poster_url: Option<String>,
    #[serde(default)]
    pub backdrop_url: Option<String>,
    /// Spanned or extra mappings beyond `ids`.
    #[serde(default)]
    pub aliases: Vec<EvidenceAlias>,
    /// 0.0..=1.0: how sure the provider is that `ids` name this work.
    pub confidence: f64,
}

/// What a credited entity did; maps 1:1 onto Foundation 1 credit edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreditRole {
    Director,
    Writer,
    Composer,
    Studio,
    Distributor,
    Cast,
    /// A series' creator (TMDb `created_by`): `work created_by person`.
    Creator,
    /// Membership in a film collection (TMDb `belongs_to_collection`):
    /// `work in_collection collection`. `entity_id` names the collection.
    Collection,
    /// Director of photography: `work shot_by person`.
    Cinematographer,
}

/// A work named by one primary alias (namespace, kind, id, and the exact
/// span it covers), plus corroborating ids that must not name a different
/// work.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkRef {
    pub primary: EvidenceAlias,
    #[serde(default)]
    pub corroborating: EvidenceIds,
    #[serde(default)]
    pub kind: Option<EntityKind>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreditEvidence {
    pub subject: WorkRef,
    pub role: CreditRole,
    /// Provider-scoped stable id of the person or studio
    /// (`anilist:staff:95269`, `tmdb:company:3`).
    pub entity_id: String,
    pub name: String,
    #[serde(default)]
    pub character: Option<String>,
    /// Billing order.
    #[serde(default)]
    pub ordinal: Option<u32>,
}

/// How `target` relates to `subject`: `sequel` means the target comes after
/// the subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    Sequel,
    Prequel,
    SideStory,
    SpinOff,
    Alternative,
    Summary,
    Compilation,
    Franchise,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelationEvidence {
    pub subject: WorkRef,
    pub kind: RelationKind,
    pub target: WorkRef,
    /// Title for a target the graph does not know yet (with `target.kind`,
    /// it lets the importer create the target).
    #[serde(default)]
    pub target_title: Option<String>,
}

/// What one `import_evidence` call did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    pub created: u32,
    pub updated: u32,
    pub skipped_ambiguous: u32,
    pub skipped_unknown_subject: u32,
    pub aliases: u32,
    pub tags: u32,
    pub edges: u32,
    pub schedules: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap()
    }

    fn q(query: &str) -> Result<ResolvedLens, LensError> {
        LensParams::from_query(query)?.resolve(now())
    }

    #[test]
    fn vocabularies_round_trip_through_serde_and_parse() {
        for s in LensSort::ALL {
            assert_eq!(LensSort::parse(s.as_str()), Some(s));
            assert_eq!(LensSort::parse(&s.as_str().to_uppercase()), Some(s));
            assert_eq!(serde_json::to_value(s).unwrap(), s.as_str());
            assert_eq!(
                serde_json::from_value::<LensSort>(s.as_str().into()).unwrap(),
                s
            );
        }
        for s in AnimeSeason::ALL {
            assert_eq!(AnimeSeason::parse(&s.as_str().to_lowercase()), Some(s));
            assert_eq!(serde_json::to_value(s).unwrap(), s.as_str());
        }
        for p in LensPreset::ALL {
            assert_eq!(LensPreset::parse(p.as_str()), Some(p));
            assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
        }
        assert_eq!(LensSort::parse("nope"), None);
        let texts: std::collections::HashSet<_> =
            LensError::ALL.iter().map(|e| e.message()).collect();
        assert_eq!(
            texts.len(),
            LensError::ALL.len(),
            "every error has its own text"
        );
    }

    #[test]
    fn known_fields_match_the_params_struct_exactly() {
        let full = LensParams {
            preset: Some("x".into()),
            domain: Some(vec![]),
            formats: Some(vec![]),
            tags_all: Some(vec![]),
            tags_any: Some(vec![]),
            tags_none: Some(vec![]),
            min_tag_rank: Some(0),
            exclude_spoilers: Some(true),
            studio_id: Some("s".into()),
            person_id: Some("p".into()),
            season: Some("FALL".into()),
            season_year: Some(2026),
            airing_status: Some("releasing".into()),
            min_year: Some(1),
            max_year: Some(2),
            max_runtime_mins: Some(3),
            max_episodes: Some(4),
            sort: Some("year_desc".into()),
            limit: Some(5),
            cursor: Some("c".into()),
        };
        let wire = serde_json::to_value(&full).unwrap();
        let mut keys: Vec<&str> = wire
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let mut known = LENS_PARAM_FIELDS.to_vec();
        keys.sort_unstable();
        known.sort_unstable();
        assert_eq!(keys, known);
    }

    #[test]
    fn defaults_resolve_to_an_unfiltered_year_desc_lens() {
        let r = q("").unwrap();
        assert_eq!(r.preset, None);
        assert_eq!(r.query, LensQuery::default());
        assert!(r.query.exclude_spoilers);
        assert_eq!((r.query.limit, r.query.sort), (24, LensSort::YearDesc));
    }

    #[test]
    fn get_lists_split_on_commas_and_are_sorted_and_deduplicated() {
        let r =
            q("domain=anime,TV,anime&formats=cour,ona&tags_all=Space,mecha,space&limit=7").unwrap();
        assert_eq!(r.query.domain, vec![WorkDomain::Tv, WorkDomain::Anime]);
        assert_eq!(r.query.formats, vec![EntityKind::Cour, EntityKind::Ona]);
        assert_eq!(r.query.tags_all, vec!["mecha", "space"]);
        assert_eq!(r.query.limit, 7);
        // Percent escapes and '+' decode.
        let r = q("person_id=anilist%3Astaff%3A95269&studio_id=Studio+Trigger").unwrap();
        assert_eq!(r.query.person_id.as_deref(), Some("anilist:staff:95269"));
        assert_eq!(r.query.studio_id.as_deref(), Some("Studio Trigger"));
    }

    #[test]
    fn post_bodies_take_arrays_and_json_scalars() {
        let body = br#"{"preset":"anime_films","tags_any":["mecha","space"],"min_tag_rank":60,
            "exclude_spoilers":false,"limit":"12","season_year":2024}"#;
        let r = LensParams::from_json(body).unwrap().resolve(now()).unwrap();
        assert_eq!(r.preset, Some(LensPreset::AnimeFilms));
        assert_eq!(r.query.tags_any, vec!["mecha", "space"]);
        assert_eq!(
            (r.query.min_tag_rank, r.query.exclude_spoilers),
            (60, false)
        );
        assert_eq!((r.query.limit, r.query.season_year), (12, Some(2024)));
        assert_eq!(r.query.formats, vec![EntityKind::Movie]);
        assert_eq!(r.season_default, None, "season_year alone is explicit");
    }

    #[test]
    fn errors_are_closed_and_fixed() {
        let cases: &[(&str, LensError)] = &[
            ("bogus=1", LensError::UnknownParameter),
            ("limit=1&limit=2", LensError::Malformed),
            ("limit=abc", LensError::Malformed),
            ("tags_all=%ZZ", LensError::Malformed),
            ("tags_all=%FF", LensError::Malformed),
            ("preset=nope", LensError::UnknownPreset),
            ("domain=cartoons", LensError::InvalidDomain),
            ("formats=season", LensError::InvalidFormat),
            ("tags_all=a,,b", LensError::EmptyListElement),
            ("tags_any=", LensError::EmptyListElement),
            ("tags_none=bad:slug", LensError::InvalidTag),
            ("tags_all=has%20space", LensError::InvalidTag),
            ("min_tag_rank=101", LensError::InvalidTagRank),
            ("min_tag_rank=-1", LensError::InvalidTagRank),
            ("season=autumn&season_year=2026", LensError::InvalidSeason),
            ("season=FALL", LensError::SeasonWithoutYear),
            ("season=fall&season_year=1899", LensError::InvalidSeasonYear),
            ("airing_status=hiatus", LensError::InvalidStatus),
            ("min_year=10000", LensError::InvalidYear),
            ("min_year=2000&max_year=1999", LensError::InvalidYearRange),
            ("max_runtime_mins=0", LensError::InvalidRuntime),
            ("max_runtime_mins=1001", LensError::InvalidRuntime),
            ("max_episodes=0", LensError::InvalidEpisodes),
            ("max_episodes=10001", LensError::InvalidEpisodes),
            ("studio_id=", LensError::InvalidEntityId),
            ("sort=random", LensError::InvalidSort),
            ("cursor=", LensError::InvalidCursor),
            ("exclude_spoilers=maybe", LensError::Malformed),
        ];
        for (query, want) in cases {
            assert_eq!(q(query).unwrap_err(), *want, "{query}");
        }
        let many = (0..17)
            .map(|i| format!("t{i}"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            q(&format!("tags_all={many}")).unwrap_err(),
            LensError::TooManyTags
        );
        let long = "x".repeat(257);
        assert_eq!(
            q(&format!("person_id={long}")).unwrap_err(),
            LensError::InvalidEntityId
        );
        assert_eq!(
            LensParams::from_json(br#"{"limit":1,"zzz":2}"#).unwrap_err(),
            LensError::UnknownParameter
        );
        assert_eq!(
            LensParams::from_json(b"[1]").unwrap_err(),
            LensError::Malformed
        );
        assert_eq!(
            LensParams::from_json(b"{").unwrap_err(),
            LensError::Malformed
        );
        assert_eq!(
            LensParams::from_json(br#"{"limit":2.5}"#).unwrap_err(),
            LensError::Malformed
        );
        let huge = vec![b' '; MAX_BODY_BYTES + 1];
        assert_eq!(
            LensParams::from_json(&huge).unwrap_err(),
            LensError::BodyTooLarge
        );
        assert_eq!(
            q(&format!("cursor={}", "c".repeat(MAX_CURSOR_LEN + 1))).unwrap_err(),
            LensError::InvalidCursor
        );
    }

    #[test]
    fn limit_clamps_and_status_accepts_anilist_spellings() {
        assert_eq!(q("limit=0").unwrap().query.limit, 1);
        assert_eq!(q("limit=-5").unwrap().query.limit, 1);
        assert_eq!(q("limit=1000").unwrap().query.limit, 100);
        for (raw, want) in [
            ("RELEASING", WorkStatus::Releasing),
            ("finished", WorkStatus::Finished),
            ("NOT_YET_RELEASED", WorkStatus::Upcoming),
            ("Cancelled", WorkStatus::Cancelled),
        ] {
            assert_eq!(
                q(&format!("airing_status={raw}"))
                    .unwrap()
                    .query
                    .airing_status,
                Some(want)
            );
        }
    }

    #[test]
    fn presets_resolve_per_the_design_table_and_explicit_params_win() {
        let r = q("preset=under_95_min").unwrap().query;
        assert_eq!(
            (r.domain.as_slice(), r.formats.as_slice()),
            (&[WorkDomain::Movie][..], &[EntityKind::Movie][..])
        );
        assert_eq!((r.max_runtime_mins, r.sort), (Some(95), LensSort::YearDesc));
        let r = q("preset=miniseries").unwrap().query;
        assert_eq!(
            (r.formats.as_slice(), r.max_episodes),
            (&[EntityKind::Series][..], Some(13))
        );
        let r = q("preset=currently_airing").unwrap().query;
        assert_eq!(
            (r.airing_status, r.sort),
            (Some(WorkStatus::Releasing), LensSort::NextAiring)
        );
        let r = q("preset=anime_ova_ona").unwrap().query;
        assert_eq!(
            r.formats,
            vec![EntityKind::Ova, EntityKind::Ona, EntityKind::Special]
        );
        let r = q("preset=anime_films&formats=movie,special&max_runtime_mins=100&person_id=p1")
            .unwrap()
            .query;
        assert_eq!(r.formats, vec![EntityKind::Movie, EntityKind::Special]);
        assert_eq!(
            (r.max_runtime_mins, r.person_id.as_deref()),
            (Some(100), Some("p1"))
        );
    }

    #[test]
    fn seasonal_anime_defaults_to_the_clock_season_unless_frozen_or_explicit() {
        let r = q("preset=seasonal_anime").unwrap();
        let fall = SeasonDefault {
            season: AnimeSeason::Fall,
            season_year: 2026,
        };
        assert_eq!(r.season_default, Some(fall));
        assert_eq!(
            (r.query.season, r.query.season_year),
            (Some(AnimeSeason::Fall), Some(2026))
        );
        assert_eq!(r.query.sort, LensSort::TitleAsc);
        assert_eq!(
            r.query.formats,
            vec![EntityKind::Cour, EntityKind::Ona, EntityKind::Short]
        );
        // A cursor's frozen default wins over the clock...
        let winter = SeasonDefault {
            season: AnimeSeason::Winter,
            season_year: 2027,
        };
        let params = LensParams::from_query("preset=seasonal_anime").unwrap();
        let r = params.resolve_frozen(now(), Some(winter)).unwrap();
        assert_eq!(
            (r.query.season, r.query.season_year),
            (Some(AnimeSeason::Winter), Some(2027))
        );
        // ...but never over an explicit season.
        let params =
            LensParams::from_query("preset=seasonal_anime&season=spring&season_year=2025").unwrap();
        let r = params.resolve_frozen(now(), Some(winter)).unwrap();
        assert_eq!(
            (r.query.season, r.query.season_year, r.season_default),
            (Some(AnimeSeason::Spring), Some(2025), None)
        );
        // Frozen defaults only apply to presets that default the season.
        let r = LensParams::default()
            .resolve_frozen(now(), Some(winter))
            .unwrap();
        assert_eq!(r.query.season, None);
        for (month, season) in [
            (1, AnimeSeason::Winter),
            (3, AnimeSeason::Winter),
            (4, AnimeSeason::Spring),
            (9, AnimeSeason::Summer),
            (10, AnimeSeason::Fall),
            (12, AnimeSeason::Fall),
        ] {
            assert_eq!(AnimeSeason::of_month(month), season);
        }
    }

    #[test]
    fn a_full_query_json_parses_as_params_and_resolves_to_itself() {
        let r = q(
            "preset=seasonal_anime&tags_any=mecha&studio_id=s1&min_year=2000&max_year=2030&limit=9",
        )
        .unwrap();
        let wire = serde_json::to_vec(&r.query).unwrap();
        let back: LensQuery = serde_json::from_slice(&wire).unwrap();
        assert_eq!(back, r.query, "LensQuery round trip");
        let again = LensParams::from_json(&wire)
            .unwrap()
            .resolve(now())
            .unwrap();
        assert_eq!(again.query, r.query);
        let via_from = LensParams::from(&r.query).resolve(now()).unwrap();
        assert_eq!(via_from.query, r.query);
        // A later clock does not change an explicit (resolved) season.
        let later = Utc.with_ymd_and_hms(2027, 5, 1, 0, 0, 0).unwrap();
        assert_eq!(
            LensParams::from_json(&wire)
                .unwrap()
                .resolve(later)
                .unwrap()
                .query,
            r.query
        );
    }

    #[test]
    fn preset_descriptors_cover_every_preset() {
        let all = lens_presets(now());
        assert_eq!(all.presets.len(), LensPreset::ALL.len());
        let seasonal = all
            .presets
            .iter()
            .find(|p| p.id == LensPreset::SeasonalAnime)
            .unwrap();
        assert_eq!(seasonal.query.season, Some(AnimeSeason::Fall));
        assert_eq!(seasonal.vertical, WorkDomain::Anime);
        let wire = serde_json::to_value(&all).unwrap();
        assert_eq!(wire["presets"][0]["id"], "under_95_min");
    }

    #[test]
    fn evidence_and_page_types_round_trip() {
        let work = WorkEvidence {
            ids: EvidenceIds {
                anilist: Some(1),
                others: vec![("simkl".into(), "9".into())],
                ..Default::default()
            },
            kind: EntityKind::Cour,
            domain: WorkDomain::Anime,
            title: "Frieren".into(),
            titles: vec![EvidenceTitle {
                kind: TitleKind::Romaji,
                lang: None,
                title: "Sousou no Frieren".into(),
            }],
            year: Some(2023),
            runtime_mins: Some(24),
            episode_count: Some(28),
            status: Some(WorkStatus::Finished),
            season: Some(AnimeSeason::Fall),
            season_year: Some(2023),
            next_airing_at: None,
            next_airing_episode: None,
            original_language: Some("ja".into()),
            overview: None,
            rating: None,
            genres: vec!["Fantasy".into()],
            tags: vec![EvidenceTag {
                slug: "elf".into(),
                name: "Elf".into(),
                category: None,
                rank: 90,
                spoiler: false,
            }],
            poster_url: None,
            backdrop_url: None,
            aliases: vec![EvidenceAlias {
                namespace: "tmdb".into(),
                kind: "tv".into(),
                id: "209867".into(),
                span: Some(AliasSpan {
                    season: Some(1),
                    ep_start: Some(1),
                    ep_end: Some(28),
                    work_ep_start: None,
                }),
                confidence: 0.9,
            }],
            confidence: 1.0,
        };
        let back: WorkEvidence =
            serde_json::from_str(&serde_json::to_string(&work).unwrap()).unwrap();
        assert_eq!(back, work);
        let credit = CreditEvidence {
            subject: WorkRef {
                primary: work.aliases[0].clone(),
                corroborating: work.ids.clone(),
                kind: Some(EntityKind::Cour),
            },
            role: CreditRole::Cast,
            entity_id: "anilist:staff:1".into(),
            name: "A".into(),
            character: Some("Frieren".into()),
            ordinal: Some(1),
        };
        let back: CreditEvidence =
            serde_json::from_str(&serde_json::to_string(&credit).unwrap()).unwrap();
        assert_eq!(back, credit);
        assert_eq!(
            serde_json::to_value(RelationKind::SideStory).unwrap(),
            "side_story"
        );
        assert_eq!(
            serde_json::to_value(CreditRole::Composer).unwrap(),
            "composer"
        );
        let page = DiscoveryPage {
            items: vec![],
            has_more: false,
            next_cursor: None,
            total_estimate: Some(0),
            partial: false,
            applied_lens: AppliedLens {
                preset: None,
                query: LensQuery::default(),
                effective_sort: LensSort::YearDesc,
            },
        };
        let back: DiscoveryPage =
            serde_json::from_str(&serde_json::to_string(&page).unwrap()).unwrap();
        assert_eq!(back, page);
        assert!(
            WorkSchedule {
                work_id: 1,
                season: None,
                season_year: None,
                next_airing_at: None,
                next_episode: None
            }
            .is_empty()
        );
        assert!(
            !EvidenceIds {
                wikidata: Some("Q1".into()),
                ..Default::default()
            }
            .is_empty()
        );
    }
}
