//! Foundation 1 wire types: canonical works, non-1:1 external aliases,
//! multilingual titles, spoiler-aware tags, the typed entity graph, and
//! audience-aware watch receipts.
//!
//! Every type here is additive: no pre-existing wire struct changed, and
//! every optional field defaults on input so older payloads keep parsing.
//!
//! Closed vocabularies that Velvet owns are enums whose serde spelling is
//! exactly their database spelling (`as_str` / `parse`). Vocabularies that
//! external providers own (alias namespaces, alias entity kinds, provenance)
//! stay strings so a new provider never needs a protocol release.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Defines a snake_case string enum whose serde names, `as_str`, `parse`,
/// and `ALL` can never drift apart.
macro_rules! string_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident => $text:literal, )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum $name {
            $( $(#[$vmeta])* #[serde(rename = $text)] $variant, )+
        }

        impl $name {
            /// Every variant, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// Database / wire spelling.
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text,)+ }
            }

            /// Inverse of [`Self::as_str`]; `None` for unknown spellings.
            pub fn parse(raw: &str) -> Option<Self> {
                match raw { $($text => Some(Self::$variant),)+ _ => None }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

string_enum! {
    /// What a canonical work *is*. Anime structure is first-class: a
    /// franchise holds cours, films, OVAs, ONAs, specials, shorts, and extras
    /// directly — there is never a synthetic `season` entity in between.
    pub enum EntityKind {
        Franchise => "franchise",
        Movie => "movie",
        Series => "series",
        Cour => "cour",
        Ova => "ova",
        Ona => "ona",
        Special => "special",
        Short => "short",
        Extra => "extra",
    }
}

impl EntityKind {
    /// Kinds that are watched as one sitting unless they carry an
    /// episode count of two or more (a two-part OVA is episodic).
    pub const fn is_single_unit_by_default(self) -> bool {
        matches!(
            self,
            Self::Movie | Self::Special | Self::Ova | Self::Ona | Self::Short | Self::Extra
        )
    }
}

string_enum! {
    /// Which library section a work lives in. Decides the watched threshold:
    /// anime episodes end with credits plus a next-episode preview (88%),
    /// everything else needs 90%.
    ///
    /// `Wrestling` is an opt-in section (weekly shows and premium live
    /// events). It is never part of [`WorkDomain::CORE`]: every surface that
    /// is not explicitly wrestling-aware sees only the core domains, so a
    /// household that never enables wrestling never sees a wrestling byte.
    pub enum WorkDomain {
        Movie => "movie",
        Tv => "tv",
        Anime => "anime",
        Wrestling => "wrestling",
    }
}

impl WorkDomain {
    /// The always-on library sections. Anything that is not explicitly
    /// wrestling-aware (an empty lens `domain`, recall, search, home rails)
    /// scopes itself to these.
    pub const CORE: [Self; 3] = [Self::Movie, Self::Tv, Self::Anime];

    /// Is this domain part of [`Self::CORE`]?
    pub const fn is_core(self) -> bool {
        !matches!(self, Self::Wrestling)
    }

    /// Domains visible to a household: [`Self::CORE`], plus `Wrestling`
    /// when the household opted in.
    pub fn visible(wrestling_enabled: bool) -> &'static [Self] {
        if wrestling_enabled {
            Self::ALL
        } else {
            &Self::CORE
        }
    }

    /// Percent at which a unit of a work in this domain counts as watched.
    pub const fn watched_threshold(self) -> f32 {
        match self {
            Self::Anime => 88.0,
            Self::Movie | Self::Tv | Self::Wrestling => 90.0,
        }
    }

    /// Effective watched state: the reported flag, or the domain threshold.
    pub fn is_watched(self, reported: bool, percent: f32) -> bool {
        reported || percent >= self.watched_threshold()
    }
}

string_enum! {
    /// Release status of a work.
    pub enum WorkStatus {
        Releasing => "releasing",
        Finished => "finished",
        Upcoming => "upcoming",
        Cancelled => "cancelled",
    }
}

string_enum! {
    /// Trust level of an external alias. Resolution prefers `confirmed`,
    /// then `proposed`, then `contested`.
    #[derive(Default)]
    pub enum AliasState {
        #[default]
        Confirmed => "confirmed",
        Proposed => "proposed",
        Contested => "contested",
    }
}

impl AliasState {
    /// Lower ranks win during resolution.
    pub const fn precedence(self) -> u8 {
        match self {
            Self::Confirmed => 0,
            Self::Proposed => 1,
            Self::Contested => 2,
        }
    }
}

string_enum! {
    /// Flavor of a localized or alternative title.
    pub enum TitleKind {
        En => "en",
        Romaji => "romaji",
        Native => "native",
        Synonym => "synonym",
        Alt => "alt",
    }
}

string_enum! {
    /// Typed relationship between two graph nodes. Direction is part of the
    /// meaning: an edge reads "`src` <kind> `dst`".
    ///
    /// * `X part_of_franchise F` — X is an entry of franchise work F.
    /// * `X sequel_to Y` — X comes after Y; `X prequel_to Y` — X comes before Y.
    /// * `X side_story_of / spin_off_of / alternative_of / summary_of /
    ///   compilation_of Y` — X relates to the main work Y.
    /// * `work directed_by / created_by / shot_by / written_by / scored_by /
    ///   produced_by / distributed_by person|studio` — credits pointing away
    ///   from the work.
    /// * `person acted_in work` — the one credit pointing at the work.
    /// * `work in_collection collection`.
    pub enum EdgeKind {
        PartOfFranchise => "part_of_franchise",
        SequelTo => "sequel_to",
        PrequelTo => "prequel_to",
        SideStoryOf => "side_story_of",
        SpinOffOf => "spin_off_of",
        AlternativeOf => "alternative_of",
        SummaryOf => "summary_of",
        CompilationOf => "compilation_of",
        DirectedBy => "directed_by",
        WrittenBy => "written_by",
        ActedIn => "acted_in",
        ScoredBy => "scored_by",
        ProducedBy => "produced_by",
        DistributedBy => "distributed_by",
        InCollection => "in_collection",
        /// `work created_by person` — a series' creator (showrunner); the
        /// TV counterpart of `directed_by`.
        CreatedBy => "created_by",
        /// `work shot_by person` — director of photography. Recall and
        /// Connection Walls only; never a Detail strip slot.
        ShotBy => "shot_by",
        /// `work similar_to work` — "More like this": computed on read from
        /// provider recommendations (TMDb `/recommendations` + `/similar`,
        /// AniList `recommendations:<id>`), never persisted to the graph and
        /// never a credit or narrative relation.
        SimilarTo => "similar_to",
    }
}

impl EdgeKind {
    /// Credit edges (people and companies behind a work).
    pub const CREDITS: &'static [Self] = &[
        Self::DirectedBy,
        Self::CreatedBy,
        Self::ShotBy,
        Self::WrittenBy,
        Self::ActedIn,
        Self::ScoredBy,
        Self::ProducedBy,
        Self::DistributedBy,
    ];

    /// Work-to-work narrative relations.
    pub const RELATIONS: &'static [Self] = &[
        Self::SequelTo,
        Self::PrequelTo,
        Self::SideStoryOf,
        Self::SpinOffOf,
        Self::AlternativeOf,
        Self::SummaryOf,
        Self::CompilationOf,
    ];

    pub fn is_credit(self) -> bool {
        Self::CREDITS.contains(&self)
    }

    pub fn is_relation(self) -> bool {
        Self::RELATIONS.contains(&self)
    }
}

string_enum! {
    /// Node type on either end of an [`EntityEdge`].
    pub enum EdgeNodeKind {
        Work => "work",
        Person => "person",
        Studio => "studio",
        Collection => "collection",
    }
}

string_enum! {
    /// What a watch receipt covers.
    pub enum UnitKind {
        Episode => "episode",
        Special => "special",
        /// The work watched as a whole (a film, or a single-unit OVA/special).
        Film => "film",
        /// A recap; never satisfies an episode.
        Recap => "recap",
    }
}

string_enum! {
    /// Which cut of a unit was watched.
    #[derive(Default)]
    pub enum WatchCut {
        #[default]
        Default => "default",
        Broadcast => "broadcast",
        Bd => "bd",
        DirectorsCut => "directors_cut",
        Extended => "extended",
        Theatrical => "theatrical",
        Compilation => "compilation",
    }
}

/// The silent household audience: receipts written without an explicit
/// viewer (every legacy heartbeat) belong here, so the TV never prompts.
pub const HOUSEHOLD_VIEWER: &str = "household";

fn household() -> String {
    HOUSEHOLD_VIEWER.to_string()
}

fn empty_object() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

fn is_empty_object(value: &serde_json::Value) -> bool {
    value.as_object().is_some_and(serde_json::Map::is_empty)
}

fn default_confidence() -> f64 {
    1.0
}

fn default_weight() -> f64 {
    1.0
}

fn default_provenance() -> String {
    "seed".to_string()
}

fn default_tag_rank() -> u8 {
    100
}

/// One canonical work: a franchise, film, series, cour, OVA, ONA, special,
/// short, or extra.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkRecord {
    /// Assigned by the database; ignored on create.
    #[serde(default)]
    pub work_id: i64,
    pub entity_kind: EntityKind,
    pub domain: WorkDomain,
    pub canonical_title: String,
    /// Derived from `canonical_title` when empty.
    #[serde(default)]
    pub sort_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_mins: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_count: Option<u32>,
    /// BCP-47 / ISO 639-1, e.g. `ja`, `en`, `ko`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<WorkStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overview: Option<String>,
    /// Free-form JSON object (never an array or scalar).
    #[serde(default = "empty_object", skip_serializing_if = "is_empty_object")]
    pub metadata: serde_json::Value,
    /// Set by the database on every write.
    #[serde(default)]
    pub updated_at: DateTime<Utc>,
}

impl WorkRecord {
    /// A minimal work ready for `create_work`.
    pub fn new(
        entity_kind: EntityKind,
        domain: WorkDomain,
        canonical_title: impl Into<String>,
    ) -> Self {
        Self {
            work_id: 0,
            entity_kind,
            domain,
            canonical_title: canonical_title.into(),
            sort_title: String::new(),
            year: None,
            runtime_mins: None,
            episode_count: None,
            original_lang: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            overview: None,
            metadata: empty_object(),
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
        }
    }
}

/// The part of an external entity an alias covers, in that namespace's own
/// numbering (e.g. TMDb season 1, episodes 25..=47 → one anime cour).
/// `work_ep_start` is the work-relative episode at `ep_start` (default 1),
/// so one work spanning several provider seasons maps each season's span
/// onto its own numbering (TMDb S2E1 → work episode 13). Serialized with a
/// fixed field order so identical spans compare equal in the database's
/// identity index.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AliasSpan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ep_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ep_end: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_ep_start: Option<u32>,
}

impl AliasSpan {
    pub const fn is_empty(&self) -> bool {
        self.season.is_none()
            && self.ep_start.is_none()
            && self.ep_end.is_none()
            && self.work_ep_start.is_none()
    }

    /// Work-relative episode of a covered provider episode.
    pub fn relative_episode(&self, episode: u32) -> Option<u32> {
        let start = self.ep_start?;
        let offset = episode.checked_sub(start)?;
        self.work_ep_start.unwrap_or(1).checked_add(offset)
    }

    /// Does this span cover `(season, episode)` in its namespace's numbering?
    /// Absent bounds are open; a hint without a season matches any season.
    pub fn covers(&self, season: Option<u16>, episode: Option<u32>) -> bool {
        if let (Some(want), Some(have)) = (season, self.season)
            && want != have
        {
            return false;
        }
        match episode {
            Some(ep) => {
                self.ep_start.is_none_or(|start| ep >= start)
                    && self.ep_end.is_none_or(|end| ep <= end)
            }
            None => true,
        }
    }
}

/// One mapping from an external identifier to a canonical work. The same
/// external id may map to several works (one TMDb show → several cours),
/// distinguished by `span`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityAlias {
    /// Assigned by the database; ignored on upsert.
    #[serde(default)]
    pub alias_id: i64,
    /// `tmdb`, `imdb`, `trakt`, `tvdb`, `anilist`, `mal`, `anidb`, `kitsu`,
    /// `wikidata`, `legacy`, ...
    pub namespace: String,
    /// The namespace's own kind of the external entity: `movie`, `tv`,
    /// `anime`, or `work` (aliases always point at works; people and studios
    /// are graph nodes, not aliases).
    pub entity_kind: String,
    pub external_id: String,
    pub work_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<AliasSpan>,
    #[serde(default = "default_confidence")]
    pub confidence: f64,
    /// `seed`, `tmdb`, `anilist`, `arm`, `fribb`, `user`, ...
    #[serde(default = "default_provenance")]
    pub provenance: String,
    #[serde(default)]
    pub state: AliasState,
    #[serde(default)]
    pub updated_at: DateTime<Utc>,
}

impl EntityAlias {
    pub fn new(
        namespace: impl Into<String>,
        entity_kind: impl Into<String>,
        external_id: impl Into<String>,
        work_id: i64,
    ) -> Self {
        Self {
            alias_id: 0,
            namespace: namespace.into(),
            entity_kind: entity_kind.into(),
            external_id: external_id.into(),
            work_id,
            span: None,
            confidence: default_confidence(),
            provenance: default_provenance(),
            state: AliasState::Confirmed,
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
        }
    }
}

/// A localized or alternative title of a work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkTitle {
    #[serde(default)]
    pub work_id: i64,
    pub title_kind: TitleKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    pub title: String,
    /// ASCII-folded lowercase search key; computed by the database.
    #[serde(default)]
    pub norm_title: String,
}

/// A weighted tag (AniList-style rank 0..=100) that may be a spoiler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkTag {
    #[serde(default)]
    pub work_id: i64,
    pub tag_slug: String,
    pub tag_name: String,
    /// e.g. `theme`, `genre`, `setting`, `demographic`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default = "default_tag_rank")]
    pub rank: u8,
    #[serde(default)]
    pub is_spoiler: bool,
}

/// A typed, directed edge of the entity graph. Work ids are written in
/// decimal (`src_id = "42"`); people, studios, and collections use their own
/// stable ids.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityEdge {
    pub src_kind: EdgeNodeKind,
    pub src_id: String,
    pub edge_kind: EdgeKind,
    pub dst_kind: EdgeNodeKind,
    pub dst_id: String,
    /// Watch/franchise order or billing order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<i64>,
    #[serde(default = "default_weight")]
    pub weight: f64,
    #[serde(default = "empty_object", skip_serializing_if = "is_empty_object")]
    pub metadata: serde_json::Value,
}

impl EntityEdge {
    pub fn new(
        src_kind: EdgeNodeKind,
        src_id: impl Into<String>,
        edge_kind: EdgeKind,
        dst_kind: EdgeNodeKind,
        dst_id: impl Into<String>,
    ) -> Self {
        Self {
            src_kind,
            src_id: src_id.into(),
            edge_kind,
            dst_kind,
            dst_id: dst_id.into(),
            ordinal: None,
            weight: default_weight(),
            metadata: empty_object(),
        }
    }

    /// `src_work <edge_kind> dst_work`.
    pub fn between_works(src_work: i64, edge_kind: EdgeKind, dst_work: i64) -> Self {
        Self::new(
            EdgeNodeKind::Work,
            src_work.to_string(),
            edge_kind,
            EdgeNodeKind::Work,
            dst_work.to_string(),
        )
    }

    pub fn with_ordinal(mut self, ordinal: i64) -> Self {
        self.ordinal = Some(ordinal);
        self
    }
}

/// One audience-aware watch receipt: a viewer's progress through one unit
/// (or a merged run of units, e.g. a double episode `1..=2`) of one cut of a
/// work.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchReceipt {
    #[serde(default = "household")]
    pub viewer_id: String,
    pub work_id: i64,
    pub unit_kind: UnitKind,
    /// `None` for work-relative numbering (anime cours) or whole-work units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u16>,
    /// `None` for whole-work units (`film`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_end: Option<u32>,
    #[serde(default)]
    pub cut: WatchCut,
    pub position_secs: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
    /// 0.0..=100.0
    pub percent: f32,
    /// Effective watched state on reads (reported flag or domain threshold).
    #[serde(default)]
    pub watched: bool,
    /// Optional provenance of the played file (info hash / file index).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_print: Option<String>,
    pub last_played: DateTime<Utc>,
}

impl WatchReceipt {
    /// Does this receipt cover `unit` of `season` (merged ranges included)?
    pub fn covers(&self, season: Option<u16>, unit: u32) -> bool {
        self.season == season
            && self.unit_start.is_some_and(|start| start <= unit)
            && self.unit_end.is_some_and(|end| unit <= end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_enum_contract<T>(
        all: &[T],
        as_str: fn(T) -> &'static str,
        parse: fn(&str) -> Option<T>,
    ) where
        T: Copy + PartialEq + std::fmt::Debug + Serialize + for<'de> Deserialize<'de>,
    {
        for &variant in all {
            let text = as_str(variant);
            assert_eq!(parse(text), Some(variant), "{text}: parse(as_str) drifted");
            assert_eq!(
                serde_json::to_value(variant).unwrap(),
                serde_json::Value::String(text.into())
            );
            assert_eq!(serde_json::from_value::<T>(text.into()).unwrap(), variant);
        }
        assert_eq!(parse("definitely-not-a-variant"), None);
    }

    #[test]
    fn enum_serde_names_match_database_spellings() {
        assert_enum_contract(EntityKind::ALL, EntityKind::as_str, EntityKind::parse);
        assert_enum_contract(WorkDomain::ALL, WorkDomain::as_str, WorkDomain::parse);
        assert_enum_contract(WorkStatus::ALL, WorkStatus::as_str, WorkStatus::parse);
        assert_enum_contract(AliasState::ALL, AliasState::as_str, AliasState::parse);
        assert_enum_contract(TitleKind::ALL, TitleKind::as_str, TitleKind::parse);
        assert_enum_contract(EdgeKind::ALL, EdgeKind::as_str, EdgeKind::parse);
        assert_enum_contract(EdgeNodeKind::ALL, EdgeNodeKind::as_str, EdgeNodeKind::parse);
        assert_enum_contract(UnitKind::ALL, UnitKind::as_str, UnitKind::parse);
        assert_enum_contract(WatchCut::ALL, WatchCut::as_str, WatchCut::parse);
        assert_eq!(EdgeKind::ALL.len(), 18);
        assert!(!EdgeKind::SimilarTo.is_credit() && !EdgeKind::SimilarTo.is_relation());
        assert_eq!(EntityKind::ALL.len(), 9);
        assert!(EdgeKind::CREDITS.iter().all(|k| !k.is_relation()));
    }

    #[test]
    fn minimal_payloads_fill_backwards_compatible_defaults() {
        let receipt: WatchReceipt = serde_json::from_str(
            r#"{"work_id":7,"unit_kind":"episode","unit_start":1,"unit_end":2,
                "position_secs":10.5,"percent":40.0,"last_played":"2026-11-30T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(receipt.viewer_id, HOUSEHOLD_VIEWER);
        assert_eq!(receipt.cut, WatchCut::Default);
        assert_eq!(receipt.season, None);
        assert_eq!(receipt.duration_secs, None);
        assert!(!receipt.watched && receipt.source_print.is_none());
        assert!(receipt.covers(None, 1) && receipt.covers(None, 2) && !receipt.covers(None, 3));
        assert!(!receipt.covers(Some(1), 1));

        let alias: EntityAlias = serde_json::from_str(
            r#"{"namespace":"tmdb","entity_kind":"tv","external_id":"95479","work_id":3}"#,
        )
        .unwrap();
        assert_eq!(
            (alias.confidence, alias.state, alias.provenance.as_str()),
            (1.0, AliasState::Confirmed, "seed")
        );
        assert_eq!(alias.span, None);

        let work: WorkRecord = serde_json::from_str(
            r#"{"entity_kind":"cour","domain":"anime","canonical_title":"Frieren"}"#,
        )
        .unwrap();
        assert_eq!(work.metadata, empty_object());
        let wire = serde_json::to_value(&work).unwrap();
        assert!(
            wire.get("metadata").is_none() && wire.get("year").is_none(),
            "{wire}"
        );

        let tag: WorkTag =
            serde_json::from_str(r#"{"tag_slug":"time-skip","tag_name":"Time Skip"}"#).unwrap();
        assert_eq!((tag.rank, tag.is_spoiler), (100, false));
        let edge: EntityEdge = serde_json::from_str(
            r#"{"src_kind":"work","src_id":"2","edge_kind":"sequel_to","dst_kind":"work","dst_id":"1"}"#,
        )
        .unwrap();
        assert_eq!(edge, EntityEdge::between_works(2, EdgeKind::SequelTo, 1));
    }

    #[test]
    fn alias_span_serializes_canonically_and_covers_hints() {
        let span = AliasSpan {
            season: Some(1),
            ep_start: Some(25),
            ep_end: Some(47),
            work_ep_start: None,
        };
        assert_eq!(
            serde_json::to_string(&span).unwrap(),
            r#"{"season":1,"ep_start":25,"ep_end":47}"#
        );
        let reordered: AliasSpan =
            serde_json::from_str(r#"{"ep_end":47,"season":1,"ep_start":25}"#).unwrap();
        assert_eq!(
            serde_json::to_string(&reordered).unwrap(),
            serde_json::to_string(&span).unwrap()
        );
        assert!(
            span.covers(Some(1), Some(25))
                && span.covers(Some(1), Some(47))
                && span.covers(None, Some(30))
        );
        assert!(
            !span.covers(Some(1), Some(24))
                && !span.covers(Some(2), Some(30))
                && !span.covers(Some(1), Some(48))
        );
        assert!(AliasSpan::default().is_empty() && AliasSpan::default().covers(Some(9), Some(999)));
        // One 24-episode work spanning TMDb S1 (12) + S2 (12): S2E1 → work episode 13.
        let s2 = AliasSpan {
            season: Some(2),
            ep_start: Some(1),
            ep_end: Some(12),
            work_ep_start: Some(13),
        };
        assert_eq!(
            serde_json::to_string(&s2).unwrap(),
            r#"{"season":2,"ep_start":1,"ep_end":12,"work_ep_start":13}"#
        );
        assert_eq!(
            (s2.relative_episode(1), s2.relative_episode(12)),
            (Some(13), Some(24))
        );
        assert_eq!(span.relative_episode(30), Some(6));
        assert_eq!(span.relative_episode(3), None, "before the span");
    }

    #[test]
    fn domain_thresholds_match_legacy_watched_rules() {
        assert!(WorkDomain::Anime.is_watched(false, 88.0));
        assert!(!WorkDomain::Tv.is_watched(false, 89.9));
        assert!(WorkDomain::Movie.is_watched(false, 90.0));
        assert!(WorkDomain::Tv.is_watched(true, 1.0));
        assert!(!WorkDomain::Wrestling.is_watched(false, 89.9));
        assert!(WorkDomain::Wrestling.is_watched(false, 90.0));
    }

    #[test]
    fn wrestling_is_outside_the_core_domains() {
        assert_eq!(WorkDomain::parse("wrestling"), Some(WorkDomain::Wrestling));
        assert_eq!(WorkDomain::ALL.len(), 4);
        assert_eq!(
            WorkDomain::CORE,
            [WorkDomain::Movie, WorkDomain::Tv, WorkDomain::Anime]
        );
        assert!(!WorkDomain::CORE.contains(&WorkDomain::Wrestling));
        assert!(WorkDomain::CORE.iter().all(|d| d.is_core()));
        assert!(!WorkDomain::Wrestling.is_core());
        assert_eq!(WorkDomain::visible(false), &WorkDomain::CORE[..]);
        assert_eq!(WorkDomain::visible(true), WorkDomain::ALL);
    }
}
