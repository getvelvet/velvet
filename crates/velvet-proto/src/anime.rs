//! Wire types for First-Class Anime: airing schedules, franchise spines,
//! work-native unit lists, per-franchise room audio preferences, and the
//! dynamic Anime discovery catalog.
//!
//! All types compose cleanly on top of Foundation 1 (`works`), Foundation 3A
//! (`pins` / `timeline`), and Foundation 3B (`lenses`) without breaking any
//! legacy `/api/v1/*` contract.

use serde::{Deserialize, Serialize};

use crate::lenses::AnimeSeason;
use crate::works::{EntityKind, UnitKind, WorkStatus};
use crate::{DiscoveryCategory, MediaItem, WatchProgress};

/// Broadcast / seasonal airing metadata attached to Anime `MediaItem` cards
/// so the TV hero and `On Air` rail can format local broadcast times without
/// an extra round-trip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnimeAiringInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_episode: Option<u32>,
    /// Unix timestamp (seconds) of the next episode's broadcast.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_airing_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<WorkStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<AnimeSeason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_year: Option<u16>,
}

/// One part in a franchise's Watch Order spine (a TV cour, canon film, OVA,
/// ONA, special, or optional recap).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FranchiseSpineEntry {
    pub work_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anilist_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mal_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_id: Option<String>,
    /// Latin-safe display title (never raw CJK that would render `?` on the TV atlas).
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<f32>,
    pub entity_kind: EntityKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<AnimeSeason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_year: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_mins: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_count: Option<u32>,
    pub watched_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_progress_unit: Option<u32>,
    pub is_optional: bool,
    pub is_airing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_airing_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_airing_episode: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop_path: Option<String>,
    /// Short label for the season rail with the shared franchise prefix
    /// stripped (`Season 2`, `The Final Season Part 2`, `Movie: The Last
    /// Attack`); `None` keeps `title`. `title` stays the full work title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// One playable unit (episode, film, special) inside a native work.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkUnitItem {
    pub work_id: i64,
    pub unit_kind: UnitKind,
    pub unit: u32,
    pub title: String,
    pub overview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub air_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_mins: Option<u16>,
    /// TMDb episode `vote_average` (0-10) from the crosswalked season episode;
    /// `None` when TMDb has no usable vote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<f32>,
    /// `None` for Day-0 simulcasts with no still yet → TV renders the typographic slate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_path: Option<String>,
    pub is_aired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<WatchProgress>,
}

/// Next playable unit across a franchise spine (clamped to aired episodes).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkNextUp {
    pub work_id: i64,
    pub unit_kind: UnitKind,
    pub unit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u16>,
    pub title: String,
    pub work_title: String,
    pub resume_secs: f64,
    pub is_resume: bool,
    /// True when advancing crosses a format boundary (e.g. Cour → Film):
    /// TV hides auto-advance countdown so a 2-hour film requires explicit OK.
    pub crosses_format: bool,
}

/// Full franchise-aware work detail returned by `GET /api/v1/works/{work_id}`
/// and `GET /api/v1/works/by-media/{media_id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkDetailResponse {
    pub work_id: i64,
    pub item: MediaItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anilist_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mal_id: Option<u64>,
    /// Effective per-franchise room audio preference (`sub`, `dub`, `dual`, `original`).
    pub audio_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_hash: Option<String>,
    pub spine: Vec<FranchiseSpineEntry>,
    pub active_work_id: i64,
    pub units: Vec<WorkUnitItem>,
    pub total_units: u32,
    /// Owned Season 0 episodes of the whole franchise, placed among the
    /// episodes or not: the `total` of `/units?scope=specials`.
    #[serde(default)]
    pub specials_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_up: Option<WorkNextUp>,
    /// Bonus videos next to the work's files, for this viewer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extras: Vec<crate::ExtraItem>,
}

/// Paginated units slice returned by `GET /api/v1/works/{work_id}/units`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkUnitsResponse {
    pub work_id: i64,
    pub from: u32,
    pub limit: u32,
    pub total: u32,
    pub units: Vec<WorkUnitItem>,
}

/// Per-franchise anime audio mode preference (`POST /api/v1/works/{work_id}/prefs`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkPrefsRequest {
    pub audio_mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkPrefsResponse {
    pub work_id: i64,
    pub audio_mode: String,
}

/// Dynamic Anime discovery catalog (`GET /api/v1/anime/discovery`) exposing
/// This Season, real anime Genres/Tags, top Studios, and Lists (Films/OVAs/Short Runs).
/// Leaves legacy no-query `GET /api/v1/discovery` 100% byte-identical.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnimeDiscoveryCatalog {
    pub categories: Vec<DiscoveryCategory>,
}
