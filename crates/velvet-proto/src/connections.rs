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
}

impl ConnectionRole {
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
        EdgeKind::parse(raw).and_then(Self::from_edge)
    }

    pub const fn edge_kind(self) -> EdgeKind {
        match self {
            Self::DirectedBy => EdgeKind::DirectedBy,
            Self::CreatedBy => EdgeKind::CreatedBy,
            Self::ScoredBy => EdgeKind::ScoredBy,
            Self::ProducedBy => EdgeKind::ProducedBy,
            Self::InCollection => EdgeKind::InCollection,
            Self::ShotBy => EdgeKind::ShotBy,
        }
    }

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
            Self::ShotBy => None,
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

/// The strip never shows more than four connections.
pub const MAX_WORK_CONNECTIONS: usize = 4;
/// A connection needs at least this many known/provider titles: a wall of
/// one poster is not a connection.
pub const MIN_CONNECTION_TITLES: u32 = 2;

/// One person/studio/collection a title connects through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkConnection {
    pub role: ConnectionRole,
    pub kind: EdgeNodeKind,
    /// Provider-scoped node id (`tmdb:person:137427`, `tmdb:company:41077`,
    /// `tmdb:collection:726871`, `anilist:studio:11`).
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
    fn work_connection_payload_is_additive() {
        let c: WorkConnection = serde_json::from_str(
            r#"{"role":"scored_by","kind":"person","id":"tmdb:person:1","name":"Evan Call"}"#,
        )
        .unwrap();
        assert_eq!((c.titles, c.caption.as_str()), (0, ""));
    }
}
