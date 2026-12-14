//! Wave 3A wire types: the Detail Connection Strip, the full-screen
//! Connection Wall, sub-50 ms local-first recall (Entity Hops), and the
//! data behind Tonight's Screening Plan reason lines.
//!
//! Everything is additive: new fields on existing payloads default on input
//! and are omitted when empty, so older clients and brains keep parsing.

use serde::{Deserialize, Serialize};

use crate::{EdgeKind, EdgeNodeKind, MediaItem};

/// The high-signal crew/collection roles a title can connect through, in
/// the strip's fixed slot order. Every other credit (writers, cast,
/// distributors) stays in the graph but never reaches the strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionRole {
    DirectedBy,
    CreatedBy,
    ScoredBy,
    ProducedBy,
    InCollection,
    /// Director of photography: recall and walls only, never a strip slot.
    ShotBy,
    /// "More like this": provider recommendations for the title itself
    /// (a `work` node). Computed, never persisted, never in
    /// [`Self::ALL`]; the strip appends it last when enough titles are known.
    SimilarTo,
}

impl ConnectionRole {
    /// Roles backed by persisted graph edges (the database reads exactly
    /// these). The computed [`Self::SimilarTo`] is deliberately absent.
    pub const ALL: [Self; 6] = [
        Self::DirectedBy,
        Self::CreatedBy,
        Self::ScoredBy,
        Self::ProducedBy,
        Self::InCollection,
        Self::ShotBy,
    ];

    /// Wire / database spelling (identical to the matching [`EdgeKind`]).
    pub const fn as_str(self) -> &'static str {
        self.edge_kind().as_str()
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match EdgeKind::parse(raw)? {
            EdgeKind::SimilarTo => Some(Self::SimilarTo),
            kind => Self::from_edge(kind),
        }
    }

    pub const fn edge_kind(self) -> EdgeKind {
        match self {
            Self::DirectedBy => EdgeKind::DirectedBy,
            Self::CreatedBy => EdgeKind::CreatedBy,
            Self::ScoredBy => EdgeKind::ScoredBy,
            Self::ProducedBy => EdgeKind::ProducedBy,
            Self::InCollection => EdgeKind::InCollection,
            Self::ShotBy => EdgeKind::ShotBy,
            Self::SimilarTo => EdgeKind::SimilarTo,
        }
    }

    /// The persisted role behind a graph edge; `None` for every other edge,
    /// including the computed `similar_to`.
    pub const fn from_edge(kind: EdgeKind) -> Option<Self> {
        match kind {
            EdgeKind::DirectedBy => Some(Self::DirectedBy),
            EdgeKind::CreatedBy => Some(Self::CreatedBy),
            EdgeKind::ScoredBy => Some(Self::ScoredBy),
            EdgeKind::ProducedBy => Some(Self::ProducedBy),
            EdgeKind::InCollection => Some(Self::InCollection),
            EdgeKind::ShotBy => Some(Self::ShotBy),
            _ => None,
        }
    }

    /// Strip slot: 0 = directed/created by, 1 = music, 2 = studio,
    /// 3 = collection; `None` for roles that never reach the strip.
    pub const fn slot(self) -> Option<u8> {
        match self {
            Self::DirectedBy | Self::CreatedBy => Some(0),
            Self::ScoredBy => Some(1),
            Self::ProducedBy => Some(2),
            Self::InCollection => Some(3),
            Self::ShotBy | Self::SimilarTo => None,
        }
    }

    /// Micro-caps caption above the name on the Detail strip.
    pub const fn caption(self) -> &'static str {
        match self {
            Self::DirectedBy => "DIRECTED BY",
            Self::CreatedBy => "CREATED BY",
            Self::ScoredBy => "MUSIC BY",
            Self::ProducedBy => "STUDIO",
            Self::InCollection => "PART OF",
            Self::ShotBy => "SHOT BY",
            Self::SimilarTo => "MORE LIKE THIS",
        }
    }

    /// Title-case noun for Entity Hop cards and the wall's role line.
    pub const fn noun(self) -> &'static str {
        match self {
            Self::DirectedBy => "Director",
            Self::CreatedBy => "Creator",
            Self::ScoredBy => "Composer",
            Self::ProducedBy => "Studio",
            Self::InCollection => "Collection",
            Self::ShotBy => "Cinematographer",
            Self::SimilarTo => "Similar",
        }
    }

    /// The node kind on the far end of the edge.
    pub const fn node_kind(self) -> EdgeNodeKind {
        match self {
            Self::DirectedBy | Self::CreatedBy | Self::ScoredBy | Self::ShotBy => {
                EdgeNodeKind::Person
            }
            Self::ProducedBy => EdgeNodeKind::Studio,
            Self::InCollection => EdgeNodeKind::Collection,
            Self::SimilarTo => EdgeNodeKind::Work,
        }
    }

    /// People are listed newest-first; collections in release order.
    pub const fn release_order(self) -> bool {
        matches!(self, Self::InCollection)
    }
}

impl std::fmt::Display for ConnectionRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The strip never shows more than four crew/collection connections.
pub const MAX_WORK_CONNECTIONS: usize = 4;
/// ...plus the "More like this" chip, appended last.
pub const MAX_WORK_CONNECTIONS_WITH_SIMILAR: usize = 5;
/// A connection needs at least this many known/provider titles: a wall of
/// one poster is not a connection.
pub const MIN_CONNECTION_TITLES: u32 = 2;

/// One person/studio/collection a title connects through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkConnection {
    pub role: ConnectionRole,
    pub kind: EdgeNodeKind,
    /// Provider-scoped node id (`tmdb:person:137427`, `tmdb:company:41077`,
    /// `tmdb:collection:726871`, `anilist:studio:11`; for `similar_to` the
    /// origin title: `tmdb:movie:<n>`, `tmdb:tv:<n>`, `anilist:media:<n>`).
    pub id: String,
    pub name: String,
    /// Known titles: local works joined through the graph, or the
    /// provider's own count when that is larger.
    #[serde(default)]
    pub titles: u32,
    /// Micro-caps caption (`DIRECTED BY`, `MUSIC BY`, ...).
    #[serde(default)]
    pub caption: String,
}

impl WorkConnection {
    pub fn new(
        role: ConnectionRole,
        kind: EdgeNodeKind,
        id: impl Into<String>,
        name: impl Into<String>,
        titles: u32,
    ) -> Self {
        Self {
            role,
            kind,
            id: id.into(),
            name: name.into(),
            titles,
            caption: role.caption().to_string(),
        }
    }
}

/// Strip selection: drop connections with fewer than
/// [`MIN_CONNECTION_TITLES`] titles (or no name), keep the first qualifying
/// candidate per slot (callers pass billing order), order by slot, cap at
/// [`MAX_WORK_CONNECTIONS`].
pub fn select_connections(
    candidates: impl IntoIterator<Item = WorkConnection>,
) -> Vec<WorkConnection> {
    let mut slots: [Option<WorkConnection>; 4] = [None, None, None, None];
    for c in candidates {
        if c.titles < MIN_CONNECTION_TITLES || c.name.trim().is_empty() {
            continue;
        }
        let Some(index) = c.role.slot() else {
            continue;
        };
        let slot = &mut slots[usize::from(index)];
        if slot.is_none() {
            *slot = Some(c);
        }
    }
    slots
        .into_iter()
        .flatten()
        .take(MAX_WORK_CONNECTIONS)
        .collect()
}

/// A recall result that jumps straight to a Connection Wall.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityHop {
    pub role: ConnectionRole,
    pub kind: EdgeNodeKind,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub titles: u32,
    /// `Director · Denis Villeneuve — 6 titles`, `Studio · A24`.
    #[serde(default)]
    pub label: String,
}

impl EntityHop {
    pub fn new(
        role: ConnectionRole,
        kind: EdgeNodeKind,
        id: impl Into<String>,
        name: impl Into<String>,
        titles: u32,
    ) -> Self {
        let name = name.into();
        let label = hop_label(role, &name, titles);
        Self {
            role,
            kind,
            id: id.into(),
            name,
            titles,
            label,
        }
    }
}

/// `Director · Denis Villeneuve — 6 titles`. People carry their count;
/// studios and collections read as a name (`Studio · A24`).
pub fn hop_label(role: ConnectionRole, name: &str, titles: u32) -> String {
    let base = format!("{} \u{b7} {}", role.noun(), name.trim());
    if role.node_kind() == EdgeNodeKind::Person && titles >= MIN_CONNECTION_TITLES {
        format!("{base} \u{2014} {titles} titles")
    } else {
        base
    }
}

/// `GET /api/v1/recall?q=`: local-first works and Entity Hops.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecallResponse {
    pub query: String,
    #[serde(default)]
    pub works: Vec<MediaItem>,
    #[serde(default)]
    pub entities: Vec<EntityHop>,
    /// Server-side time spent answering, in microseconds.
    #[serde(default)]
    pub elapsed_us: u64,
}

/// `GET /api/v1/connections/{kind}/{id}`: one full-screen Connection Wall.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionWall {
    pub role: ConnectionRole,
    pub kind: EdgeNodeKind,
    pub id: String,
    pub name: String,
    /// Champagne micro-caps role line (`DIRECTOR`, `COMPOSER`, `STUDIO`).
    #[serde(default)]
    pub role_caption: String,
    /// People newest-first; collections in release order.
    #[serde(default)]
    pub items: Vec<MediaItem>,
    #[serde(default)]
    pub total: u32,
    #[serde(default)]
    pub watched: u32,
    /// `11 films · 4 watched`.
    #[serde(default)]
    pub summary: String,
    /// `true` once provider filmography/collection data was merged; `false`
    /// when only local/warm works answered (offline or rate limited).
    #[serde(default)]
    pub enriched: bool,
}

/// `11 films · 4 watched` (`series` when every item is a series, `titles`
/// when mixed; the watched clause only when something was watched).
pub fn wall_summary(items: &[MediaItem]) -> String {
    let total = items.len();
    let watched = items
        .iter()
        .filter(|i| i.progress.as_ref().is_some_and(|p| p.watched))
        .count();
    let movies = items
        .iter()
        .filter(|i| i.kind == crate::MediaKind::Movie)
        .count();
    let noun = match (total, movies) {
        (1, 1) => "film",
        (1, 0) => "series",
        (1, _) => "title",
        (_, m) if m == total => "films",
        (_, 0) => "series",
        _ => "titles",
    };
    if watched > 0 {
        format!("{total} {noun} \u{b7} {watched} watched")
    } else {
        format!("{total} {noun}")
    }
}

/// Run facts for a series card (One-Weekend Miniseries reason lines:
/// `6 episodes · 5h 12m in all · Finished 2019`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeriesRun {
    pub episodes: u16,
    pub total_mins: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_year: Option<u16>,
}

/// Lights-out picks offered by the Phone Remote's Tonight chip, as minutes
/// after local midnight of the evening (24:00 = midnight).
pub const LIGHTS_OUT_PICKS: [u16; 4] = [22 * 60 + 30, 23 * 60, 23 * 60 + 30, 24 * 60];
/// Default `Lights out` time: 11:00 PM.
pub const DEFAULT_LIGHTS_OUT_MINS: u16 = 23 * 60;
/// A title must end at least this long before lights out.
pub const LIGHTS_OUT_MARGIN_MINS: u16 = 10;
/// Ends Before feed keys bucket the remaining minutes to this step so the
/// cache stays warm while the clock ticks.
pub const ENDS_BEFORE_BUCKET_MINS: u16 = 5;

/// Minutes a film may run to end `LIGHTS_OUT_MARGIN_MINS` before lights
/// out, given the local time of day (minutes since midnight). Times after
/// midnight but before 05:00 count as the same evening. Rounded down to the
/// bucket; `None` when nothing could finish (under 30 minutes left).
pub fn ends_before_budget(now_mins: u16, lights_out_mins: u16) -> Option<u16> {
    let now = if now_mins < 5 * 60 {
        u32::from(now_mins) + 24 * 60
    } else {
        u32::from(now_mins)
    };
    let lights = if lights_out_mins < 5 * 60 {
        u32::from(lights_out_mins) + 24 * 60
    } else {
        u32::from(lights_out_mins)
    };
    let left = lights
        .checked_sub(now)?
        .checked_sub(u32::from(LIGHTS_OUT_MARGIN_MINS))?;
    let bucket = u32::from(ENDS_BEFORE_BUCKET_MINS);
    let budget = left / bucket * bucket;
    (budget >= 30).then(|| u16::try_from(budget.min(600)).unwrap_or(600))
}

/// Earliest household `Lights out`: 5:00 PM.
pub const LIGHTS_OUT_MIN_EVENING: u16 = 17 * 60;
/// Latest household `Lights out`: 4:00 AM (the same evening, past midnight).
pub const LIGHTS_OUT_MAX_LATE: u16 = 4 * 60;

/// Normalize and validate a household `Lights out` (minutes after local
/// midnight). `1440` (24:00) is midnight and becomes `0`; anything from
/// 5:00 PM through 4:00 AM is accepted, everything else is `None`.
pub fn valid_lights_out(mins: u16) -> Option<u16> {
    let mins = if mins == 24 * 60 { 0 } else { mins };
    (mins < 24 * 60 && (mins >= LIGHTS_OUT_MIN_EVENING || mins <= LIGHTS_OUT_MAX_LATE))
        .then_some(mins)
}

/// Spoken-clock label for a `Lights out` time: `8 PM`, `10:30 PM`,
/// `Midnight`, `12:30 AM`, `Noon`.
pub fn lights_out_label(mins: u16) -> String {
    let mins = mins % (24 * 60);
    match mins {
        0 => return "Midnight".into(),
        720 => return "Noon".into(),
        _ => {}
    }
    let (hour, minute) = (mins / 60, mins % 60);
    let suffix = if hour < 12 { "AM" } else { "PM" };
    let h12 = match hour % 12 {
        0 => 12,
        h => h,
    };
    if minute == 0 {
        format!("{h12} {suffix}")
    } else {
        format!("{h12}:{minute:02} {suffix}")
    }
}

/// `GET /api/v1/household/prefs`: preferences shared by every screen in
/// the household (pushed over the remote WebSocket as `household_prefs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseholdPrefs {
    /// `Lights out` in minutes after local midnight; `null` = Off.
    pub lights_out_mins: Option<u16>,
    /// `true` until a screen stores a choice (the 11 PM default answers).
    #[serde(default)]
    pub is_default: bool,
    /// Bumped on every stored change; screens ignore older revisions.
    #[serde(default)]
    pub rev: u64,
}

impl Default for HouseholdPrefs {
    fn default() -> Self {
        Self {
            lights_out_mins: Some(DEFAULT_LIGHTS_OUT_MINS),
            is_default: true,
            rev: 0,
        }
    }
}

/// `POST /api/v1/household/prefs` body. `lights_out_mins` absent leaves it
/// unchanged, `null` turns Lights out Off, a valid time sets it (an
/// out-of-window time is refused). With `only_if_default`, the write lands
/// only while nothing is stored yet (a TV migrating its local setting never
/// overwrites the household's choice).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HouseholdPrefsPatch {
    #[serde(
        default,
        with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub lights_out_mins: Option<Option<u16>>,
    #[serde(default)]
    pub only_if_default: bool,
}

/// Serde adapter telling an absent field (`None`) from an explicit `null`
/// (`Some(None)`). Pair with `#[serde(default)]`.
pub mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<T: Serialize, S: Serializer>(
        value: &Option<Option<T>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(Some(inner)) => inner.serialize(serializer),
            _ => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(deserializer).map(Some)
    }
}

/// Shared household subtitle, audio, and playback preferences (`GET/POST /api/v1/playback/prefs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackPrefs {
    pub subtitle_default: String,
    pub subtitle_lang: String,
    pub subtitle_translate_foreign: bool,
    pub subtitle_style: String,
    pub subtitle_opacity: String,
    pub subtitle_color: String,
    pub subtitle_size: String,
    pub subtitle_position: String,
    pub subtitle_stream_styling: String,
    pub subtitle_speaker_sfx: bool,
    pub audio_lang: String,
    pub volume_leveling: bool,
    pub seek_step_secs: u16,
    pub auto_play_next: bool,
    pub skip_segments: String,
    pub chapters: bool,
    pub blur_unwatched_episodes: bool,
    pub rev: u64,
}

impl Default for PlaybackPrefs {
    fn default() -> Self {
        Self {
            subtitle_default: "on".into(),
            subtitle_lang: "device_default".into(),
            subtitle_translate_foreign: true,
            subtitle_style: "minimal".into(),
            subtitle_opacity: "default".into(),
            subtitle_color: "white".into(),
            subtitle_size: "default".into(),
            subtitle_position: "default".into(),
            subtitle_stream_styling: "velvet".into(),
            subtitle_speaker_sfx: true,
            audio_lang: "original".into(),
            volume_leveling: false,
            seek_step_secs: 15,
            auto_play_next: true,
            skip_segments: "ask".into(),
            chapters: false,
            blur_unwatched_episodes: false,
            rev: 0,
        }
    }
}

/// Partial update to [`PlaybackPrefs`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackPrefsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_default: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_translate_foreign: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_style: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_opacity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_position: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_stream_styling: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_speaker_sfx: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_leveling: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seek_step_secs: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_play_next: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skip_segments: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chapters: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blur_unwatched_episodes: Option<bool>,
}

const VALID_SUB_DEFAULT: &[&str] = &["on", "forced_only", "off"];
const VALID_SUB_LANG: &[&str] = &["device_default", "en", "ja", "es", "fr"];
const VALID_SUB_STYLE: &[&str] = &["minimal", "glass", "cinema", "high_contrast"];
const VALID_SUB_OPACITY: &[&str] = &["subtle", "default", "solid"];
const VALID_SUB_COLOR: &[&str] = &["white", "ivory", "gold"];
const VALID_SUB_SIZE: &[&str] = &["small", "default", "large"];
const VALID_SUB_POSITION: &[&str] = &["low", "default", "raised"];
const VALID_SUB_STREAM_STYLING: &[&str] = &["velvet", "as_authored"];
const VALID_AUDIO_LANG: &[&str] = &["original", "device_default", "en", "ja", "es", "fr"];
const VALID_SKIP_SEGMENTS: &[&str] = &["ask", "auto_intros", "auto_all", "off"];
const VALID_SEEK_STEPS: &[u16] = &[10, 15, 30];

impl PlaybackPrefs {
    pub fn sanitize(&mut self) {
        if !VALID_SUB_DEFAULT.contains(&self.subtitle_default.as_str()) {
            self.subtitle_default = "on".into();
        }
        if !VALID_SUB_LANG.contains(&self.subtitle_lang.as_str()) {
            self.subtitle_lang = "device_default".into();
        }
        if !VALID_SUB_STYLE.contains(&self.subtitle_style.as_str()) {
            self.subtitle_style = "minimal".into();
        }
        if !VALID_SUB_OPACITY.contains(&self.subtitle_opacity.as_str()) {
            self.subtitle_opacity = "default".into();
        }
        if !VALID_SUB_COLOR.contains(&self.subtitle_color.as_str()) {
            self.subtitle_color = "white".into();
        }
        if !VALID_SUB_SIZE.contains(&self.subtitle_size.as_str()) {
            self.subtitle_size = "default".into();
        }
        if !VALID_SUB_POSITION.contains(&self.subtitle_position.as_str()) {
            self.subtitle_position = "default".into();
        }
        if !VALID_SUB_STREAM_STYLING.contains(&self.subtitle_stream_styling.as_str()) {
            self.subtitle_stream_styling = "velvet".into();
        }
        if !VALID_AUDIO_LANG.contains(&self.audio_lang.as_str()) {
            self.audio_lang = "original".into();
        }
        if !VALID_SEEK_STEPS.contains(&self.seek_step_secs) {
            self.seek_step_secs = 15;
        }
        if !VALID_SKIP_SEGMENTS.contains(&self.skip_segments.as_str()) {
            self.skip_segments = "ask".into();
        }
    }
}

impl PlaybackPrefsPatch {
    pub fn validate(&self) -> Result<(), String> {
        let check = |field: &str, val: &Option<String>, allowed: &[&str]| -> Result<(), String> {
            if let Some(v) = val
                && !allowed.contains(&v.as_str())
            {
                return Err(format!("invalid {field} value '{v}'"));
            }
            Ok(())
        };
        check(
            "subtitle_default",
            &self.subtitle_default,
            VALID_SUB_DEFAULT,
        )?;
        check("subtitle_lang", &self.subtitle_lang, VALID_SUB_LANG)?;
        check("subtitle_style", &self.subtitle_style, VALID_SUB_STYLE)?;
        check(
            "subtitle_opacity",
            &self.subtitle_opacity,
            VALID_SUB_OPACITY,
        )?;
        check("subtitle_color", &self.subtitle_color, VALID_SUB_COLOR)?;
        check("subtitle_size", &self.subtitle_size, VALID_SUB_SIZE)?;
        check(
            "subtitle_position",
            &self.subtitle_position,
            VALID_SUB_POSITION,
        )?;
        check(
            "subtitle_stream_styling",
            &self.subtitle_stream_styling,
            VALID_SUB_STREAM_STYLING,
        )?;
        check("audio_lang", &self.audio_lang, VALID_AUDIO_LANG)?;
        check("skip_segments", &self.skip_segments, VALID_SKIP_SEGMENTS)?;
        if let Some(step) = self.seek_step_secs
            && !VALID_SEEK_STEPS.contains(&step)
        {
            return Err(format!(
                "invalid seek_step_secs {step}; expected 10, 15, or 30"
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(role: ConnectionRole, id: &str, titles: u32) -> WorkConnection {
        WorkConnection::new(role, role.node_kind(), id, format!("Name {id}"), titles)
    }

    #[test]
    fn role_spellings_round_trip_and_match_edge_kinds() {
        for role in ConnectionRole::ALL {
            assert_eq!(ConnectionRole::parse(role.as_str()), Some(role));
            assert_eq!(
                serde_json::to_value(role).unwrap(),
                serde_json::Value::String(role.as_str().into())
            );
            assert_eq!(ConnectionRole::from_edge(role.edge_kind()), Some(role));
        }
        assert_eq!(ConnectionRole::parse("acted_in"), None);
        assert_eq!(ConnectionRole::parse("written_by"), None);
        assert_eq!(ConnectionRole::CreatedBy.caption(), "CREATED BY");
        assert_eq!(ConnectionRole::ScoredBy.caption(), "MUSIC BY");
    }

    #[test]
    fn selection_drops_thin_connections_caps_at_four_in_fixed_order() {
        let picked = select_connections([
            conn(ConnectionRole::InCollection, "c", 3),
            conn(ConnectionRole::ProducedBy, "s1", 1),
            conn(ConnectionRole::ProducedBy, "s2", 40),
            conn(ConnectionRole::ScoredBy, "m", 12),
            conn(ConnectionRole::DirectedBy, "d1", 1),
            conn(ConnectionRole::DirectedBy, "d2", 6),
            conn(ConnectionRole::CreatedBy, "x", 9),
            conn(ConnectionRole::ShotBy, "dp", 30),
        ]);
        let ids: Vec<&str> = picked.iter().map(|c| c.id.as_str()).collect();
        // The first qualifying candidate per slot wins; thin ones never
        // reach the strip.
        assert_eq!(ids, ["d2", "m", "s2", "c"]);
        assert!(picked.iter().all(|c| c.titles >= MIN_CONNECTION_TITLES));
        assert!(select_connections([conn(ConnectionRole::ScoredBy, "m", 1)]).is_empty());
    }

    #[test]
    fn hop_labels_read_as_council_examples() {
        assert_eq!(
            hop_label(ConnectionRole::DirectedBy, "Denis Villeneuve", 6),
            "Director \u{b7} Denis Villeneuve \u{2014} 6 titles"
        );
        assert_eq!(
            hop_label(ConnectionRole::ProducedBy, "A24", 41),
            "Studio \u{b7} A24"
        );
        assert_eq!(
            hop_label(ConnectionRole::InCollection, "Dune", 2),
            "Collection \u{b7} Dune"
        );
    }

    #[test]
    fn ends_before_budget_buckets_and_spans_midnight() {
        // 8:47 PM, lights out 11 PM: 133 min left, minus 10 margin = 123 → 120.
        assert_eq!(ends_before_budget(20 * 60 + 47, 23 * 60), Some(120));
        // Midnight lights out at 9:00 PM: 170 → 170.
        assert_eq!(ends_before_budget(21 * 60, 24 * 60), Some(170));
        // 00:30 lights out from 10:00 PM.
        assert_eq!(ends_before_budget(22 * 60, 30), Some(140));
        // Too late: 10:40 PM for 11 PM.
        assert_eq!(ends_before_budget(22 * 60 + 40, 23 * 60), None);
        // Past lights out.
        assert_eq!(ends_before_budget(23 * 60 + 30, 23 * 60), None);
    }

    #[test]
    fn similar_to_is_a_computed_work_role_outside_the_persisted_set() {
        let role = ConnectionRole::SimilarTo;
        assert_eq!(role.as_str(), "similar_to");
        assert_eq!(ConnectionRole::parse("similar_to"), Some(role));
        assert_eq!(
            serde_json::to_value(role).unwrap(),
            serde_json::Value::String("similar_to".into())
        );
        assert_eq!(
            serde_json::from_str::<ConnectionRole>("\"similar_to\"").unwrap(),
            role
        );
        assert_eq!(role.edge_kind(), EdgeKind::SimilarTo);
        assert_eq!(role.slot(), None);
        assert_eq!(role.caption(), "MORE LIKE THIS");
        assert_eq!(role.noun(), "Similar");
        assert_eq!(role.node_kind(), EdgeNodeKind::Work);
        assert!(!role.release_order());
        // Never persisted: not a graph role, credit, or relation.
        assert!(!ConnectionRole::ALL.contains(&role));
        assert_eq!(ConnectionRole::from_edge(EdgeKind::SimilarTo), None);
        assert!(!EdgeKind::CREDITS.contains(&EdgeKind::SimilarTo));
        // The strip's slot selection never picks it; callers append it last.
        assert!(select_connections([conn(role, "tmdb:movie:1", 20)]).is_empty());
        assert_eq!(MAX_WORK_CONNECTIONS_WITH_SIMILAR, MAX_WORK_CONNECTIONS + 1);
    }

    #[test]
    fn lights_out_window_normalizes_midnight_and_rejects_daytime() {
        assert_eq!(valid_lights_out(24 * 60), Some(0), "24:00 is midnight");
        assert_eq!(valid_lights_out(0), Some(0));
        assert_eq!(valid_lights_out(LIGHTS_OUT_MIN_EVENING), Some(1020));
        assert_eq!(valid_lights_out(LIGHTS_OUT_MAX_LATE), Some(240));
        assert_eq!(valid_lights_out(20 * 60), Some(1200));
        assert_eq!(valid_lights_out(23 * 60 + 59), Some(1439));
        for bad in [241, 300, 720, 1019, 1441, 2000, u16::MAX] {
            assert_eq!(valid_lights_out(bad), None, "{bad}");
        }
        for pick in LIGHTS_OUT_PICKS {
            assert!(valid_lights_out(pick).is_some(), "{pick}");
        }
    }

    #[test]
    fn lights_out_labels_read_like_a_clock() {
        assert_eq!(lights_out_label(20 * 60), "8 PM");
        assert_eq!(lights_out_label(22 * 60 + 30), "10:30 PM");
        assert_eq!(lights_out_label(0), "Midnight");
        assert_eq!(lights_out_label(24 * 60), "Midnight");
        assert_eq!(lights_out_label(30), "12:30 AM");
        assert_eq!(lights_out_label(4 * 60), "4 AM");
        assert_eq!(lights_out_label(17 * 60 + 5), "5:05 PM");
        assert_eq!(lights_out_label(12 * 60), "Noon");
    }

    #[test]
    fn household_prefs_wire_shape_and_patch_tri_state() {
        let d = HouseholdPrefs::default();
        assert_eq!(
            serde_json::to_value(d).unwrap(),
            serde_json::json!({"lights_out_mins": 1380, "is_default": true, "rev": 0})
        );
        let off = HouseholdPrefs {
            lights_out_mins: None,
            is_default: false,
            rev: 7,
        };
        assert_eq!(
            serde_json::to_value(off).unwrap(),
            serde_json::json!({"lights_out_mins": null, "is_default": false, "rev": 7})
        );
        let absent: HouseholdPrefsPatch = serde_json::from_str("{}").unwrap();
        assert_eq!(absent.lights_out_mins, None);
        assert!(!absent.only_if_default);
        let null: HouseholdPrefsPatch =
            serde_json::from_str(r#"{"lights_out_mins":null}"#).unwrap();
        assert_eq!(null.lights_out_mins, Some(None));
        let set: HouseholdPrefsPatch =
            serde_json::from_str(r#"{"lights_out_mins":1200,"only_if_default":true}"#).unwrap();
        assert_eq!(set.lights_out_mins, Some(Some(1200)));
        assert!(set.only_if_default);
        // Round trip keeps the tri-state.
        for p in [absent, null, set] {
            let back: HouseholdPrefsPatch =
                serde_json::from_value(serde_json::to_value(p).unwrap()).unwrap();
            assert_eq!(back, p);
        }
        assert!(serde_json::from_str::<HouseholdPrefsPatch>(r#"{"lights_out_mins":-5}"#).is_err());
    }

    #[test]
    fn work_connection_payload_is_additive() {
        let c: WorkConnection = serde_json::from_str(
            r#"{"role":"scored_by","kind":"person","id":"tmdb:person:1","name":"Evan Call"}"#,
        )
        .unwrap();
        assert_eq!((c.titles, c.caption.as_str()), (0, ""));
    }
}
