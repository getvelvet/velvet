pub mod anime;
pub mod pins;
pub mod profiles;
pub mod radar;
pub mod season;
pub mod timeline;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub mod works;
pub use works::*;

pub mod throw;
pub use throw::*;

pub mod watch;
pub use watch::*;

pub mod connections;
pub use connections::*;

pub mod reception;
pub use reception::*;

/// Canonical media type across Velvet brain, plugins, TV client, and web remote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Movie,
    Series,
    Anime,
}

impl MediaKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Series => "series",
            Self::Anime => "anime",
        }
    }

    pub const fn tmdb_path(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Series | Self::Anime => "tv",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "movie" | "movies" => Some(Self::Movie),
            "series" | "tv" | "tvshow" | "show" => Some(Self::Series),
            "anime" => Some(Self::Anime),
            _ => None,
        }
    }
}

/// Shared SSRF / egress network classification used by both `velvet-artwork`
/// and `velvet-plugins` so public-IP and local-hostname rules never drift.
pub mod net {
    use std::net::IpAddr;

    pub const LOCAL_HOST_SUFFIXES: &[&str] = &[
        ".localhost",
        ".local",
        ".internal",
        ".lan",
        ".home.arpa",
        ".localdomain",
    ];

    /// True when `host` (already lowercased and stripped of any trailing dot)
    /// is a single-label name or a reserved local/internal suffix.
    pub fn is_local_hostname(host: &str) -> bool {
        !host.contains('.')
            || host == "localhost"
            || LOCAL_HOST_SUFFIXES
                .iter()
                .any(|suffix| host.ends_with(suffix))
    }

    /// True for globally routable unicast addresses only.
    pub fn is_public_ip(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                !(v4.is_private()
                    || v4.is_loopback()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || v4.is_documentation()
                    || v4.is_multicast()
                    || o[0] == 0
                    || o[0] >= 240
                    || (o[0] == 100 && (o[1] & 0xC0) == 64) // CGNAT / Tailscale 100.64/10
                    || (o[0] == 192 && o[1] == 88 && o[2] == 99) // 6to4 relay anycast (192.88.99.0/24)
                    || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // Benchmarking
                    || (o[0] == 192 && o[1] == 0 && o[2] == 0)) // IETF protocol assignments
            }
            IpAddr::V6(v6) => {
                if let Some(v4) = v6.to_ipv4_mapped() {
                    return is_public_ip(IpAddr::V4(v4));
                }
                let seg = v6.segments();
                if seg[0] == 0x2002 {
                    // 6to4 (2002::/16): judge by the embedded IPv4 address.
                    let [a, b] = seg[1].to_be_bytes();
                    let [c, d] = seg[2].to_be_bytes();
                    return is_public_ip(IpAddr::V4(std::net::Ipv4Addr::new(a, b, c, d)));
                }
                !(v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || (seg[0] & 0xfe00) == 0xfc00 // Unique local (fc00::/7)
                    || (seg[0] & 0xffc0) == 0xfe80 // Link local (fe80::/10)
                    || (seg[0] & 0xffc0) == 0xfec0 // Deprecated site-local (fec0::/10)
                    || (seg[0] == 0
                        && seg[1] == 0
                        && seg[2] == 0
                        && seg[3] == 0
                        && seg[4] == 0
                        && seg[5] == 0) // Deprecated IPv4-compatible (::/96)
                    || (seg[0] == 0
                        && seg[1] == 0
                        && seg[2] == 0
                        && seg[3] == 0
                        && seg[4] == 0xffff
                        && seg[5] == 0) // IPv4-translated SIIT (::ffff:0:0/96)
                    || (seg[0] == 0x0064 && seg[1] == 0xff9b) // NAT64 (64:ff9b::/96 and 64:ff9b:1::/48)
                    || (seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0) // Discard-only (100::/64)
                    || (seg[0] == 0x2001 && seg[1] == 0x0000) // Teredo tunneling (2001::/32)
                    || (seg[0] == 0x2001 && seg[1] == 0x0002 && seg[2] == 0) // Benchmarking (2001:2::/48)
                    || (seg[0] == 0x2001 && seg[1] == 0x0db8) // Documentation (2001:db8::/32)
                    || (seg[0] == 0x3fff && seg[1] < 0x1000)) // Documentation (3fff::/20, RFC 9637)
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalIds {
    pub tmdb: Option<u64>,
    pub imdb: Option<String>,
    pub trakt: Option<u64>,
}

/// RGB accent + surface tint extracted from a poster/fanart by `velvet-artwork`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdaptivePalette {
    /// Hex color like "#E89B4F" for focused card border + glow + metadata labels.
    pub focus_rgb: [u8; 3],
    /// Deep moody ambient tint for background vignette blend.
    pub ambient_rgb: [u8; 3],
    /// High-contrast foreground text color on accent badges.
    pub on_focus_rgb: [u8; 3],
}

impl Default for AdaptivePalette {
    fn default() -> Self {
        Self {
            focus_rgb: [233, 218, 187], // Quiet Champagne (#E9DABB)
            ambient_rgb: [24, 19, 16],  // Smoked Espresso
            on_focus_rgb: [18, 16, 14], // On-Accent (#12100E)
        }
    }
}

/// Next aired episode in Continue Watching, or the specific episode to
/// open on an episodic Newly Ready card. Native work coordinates are local.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpNextRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_season: Option<u16>,
    pub season: u16,
    pub episode: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub air_date: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RatingSource {
    Anilist,
    Tmdb,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItem {
    pub id: String, // e.g. "movie:474350" or "series:94404"
    pub ids: ExternalIds,
    pub kind: MediaKind,
    pub title: String,
    pub year: Option<u16>,
    pub premiered: Option<String>,
    pub overview: String,
    pub rating: Option<f32>,
    /// Authority for the rating, including when that source withheld its score.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating_source: Option<RatingSource>,
    pub mdblist_score: Option<u8>,
    pub runtime_mins: Option<u16>,
    pub certification: Option<String>,
    pub director: Option<String>,
    pub genres: Vec<String>,
    /// Brain-served pre-sized WebP artwork paths (relative to brain base URL).
    pub poster_path: Option<String>,
    pub landscape_path: Option<String>,
    pub backdrop_path: Option<String>,
    pub clearlogo_path: Option<String>,
    pub trailer_youtube_key: Option<String>,
    /// ISO 639-1 / BCP-47 native language of the film or show (e.g. "ja", "ko", "en").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_language: Option<String>,
    pub palette: AdaptivePalette,
    /// Optional watch progress for Continue Watching / watched badge.
    pub progress: Option<WatchProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_next: Option<UpNextRef>,
    /// Canonical Foundation 1 work id when this card maps directly to a work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<i64>,
    /// Seasonal / broadcast airing metadata for Anime cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub airing: Option<anime::AnimeAiringInfo>,
    /// `false` when `poster_path` is textless key art (a raw AniList
    /// `coverImage` with no TMDb English poster to replace it): the TV then
    /// sets a quiet title scrim on the card. Defaults to `true` (TMDb posters
    /// carry their title in the art) and is omitted from JSON when `true`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub poster_has_title: bool,
    /// `true` when `backdrop_path` is a raw AniList banner / cover that the
    /// artwork pipeline composes onto a 16:9 ambient canvas (no TMDb backdrop
    /// replaced it): the TV detail stage then prefers `landscape_path`.
    /// Defaults to `false` and is omitted from JSON when `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub backdrop_is_composed: bool,
    /// Wave 3A: high-signal crew/collection connections for the Detail
    /// Connection Strip (at most four, fixed slot order; see
    /// [`connections::select_connections`]). Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<WorkConnection>,
    /// Run facts for series cards on the One-Weekend Miniseries lens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<SeriesRun>,
    /// `"4K ready"` only when a verified cached print exists for the
    /// requesting TV. Per-device and never persisted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub print_ready: Option<String>,
    /// At least one copy is available to this viewer. Absent when unchecked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned: Option<bool>,
    /// The series or anime franchise has finished or been cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<bool>,
    /// Whether this title is in the household's Saved ("save for later") list.
    /// Omitted from JSON when `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub saved: bool,
    /// Title-level "seen it" for browse cards: a finished movie, or a show with
    /// no aired episode left to watch. Stamped per request (never cached with a
    /// catalog row). Omitted from JSON when `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub watched: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchProgress {
    pub media_id: String,
    pub kind: MediaKind,
    pub title: String,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub position_secs: f64,
    pub duration_secs: Option<f64>,
    /// 0.0..=100.0 percentage
    pub percent: f32,
    pub watched: bool,
    pub last_played: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRemoveRequest {
    pub media_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRemoveResponse {
    pub removal_id: String,
    pub media_id: String,
    pub removed_rows: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRestoreRequest {
    pub removal_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRestoreResponse {
    pub removal_id: String,
    pub media_id: String,
    pub restored_rows: usize,
    pub latest_progress: Option<WatchProgress>,
}

/// What a `POST /api/v1/watched` mark covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchedScope {
    /// A movie (or any whole title with no episodes).
    Title,
    /// One episode or anime unit (`season` + `episode`).
    Episode,
    /// Every aired episode of one season or anime cour.
    Season,
}

/// One episode named explicitly in a season-scoped mark.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchedEpisodeRef {
    pub season: u16,
    pub episode: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// `POST /api/v1/watched`: mark or unmark a movie, an episode or a whole
/// season as watched without playing it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarkWatchedRequest {
    pub media_id: String,
    pub kind: MediaKind,
    #[serde(default)]
    pub title: String,
    pub watched: bool,
    pub scope: WatchedScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u16>,
    /// Season scope only: the episodes to mark. Empty = resolve the aired
    /// episodes of `season` on the brain (TMDb season or anime work units).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episodes: Vec<WatchedEpisodeRef>,
    /// Anime work whose units a season-scoped mark covers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarkWatchedResponse {
    pub ok: bool,
    pub watched: bool,
    /// Progress rows written (mark) or deleted (unmark).
    pub updated: usize,
}

/// `POST /api/v1/saved`: add or remove a title from the household's Saved ("save for later") list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetSavedRequest {
    pub media_id: String,
    pub kind: MediaKind,
    #[serde(default)]
    pub title: String,
    pub saved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetSavedResponse {
    pub ok: bool,
    pub media_id: String,
    pub canonical_key: String,
    pub saved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HomeRail {
    pub id: String,
    pub section: String, // "movies" | "tv" | "anime"
    pub title: String,
    /// "poster" (2:3 vertical) or "landscape" (16:9 Continue Watching with Clearlogo)
    pub card_style: CardStyle,
    pub items: Vec<MediaItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardStyle {
    Poster,
    Landscape,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HomeSnapshot {
    pub generated_at: DateTime<Utc>,
    pub brain_name: String,
    pub rails: Vec<HomeRail>,
}

/// Paginated feed response for infinite Browse, Genre, and Curated List walls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedPageResponse {
    pub feed: String,
    pub title: String,
    pub section: String,
    pub page: u32,
    pub has_more: bool,
    /// How many titles all pages have together. Only `library:shelf:*` feeds say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_results: Option<u32>,
    pub items: Vec<MediaItem>,
}

/// Watch state a `library:*` feed can be narrowed to (`watch=` on
/// `GET /api/v1/feed/{feed}`), for the viewer who asks.
///
/// A film is one unit, a show one unit per episode in the library:
/// - `Unwatched`: at least one unit is not watched, paused ones included.
/// - `InProgress`: started (a unit is watched or has a resume point), but not
///   every unit is watched. Every title in progress is also unwatched.
///
/// A fully watched title is neither.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryWatchFilter {
    #[default]
    All,
    Unwatched,
    InProgress,
}

impl LibraryWatchFilter {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(Self::All),
            "unwatched" => Some(Self::Unwatched),
            "in_progress" => Some(Self::InProgress),
            _ => None,
        }
    }
}

/// A local library or media server that holds titles of a Library section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibrarySourceFacet {
    /// `local:<library id>` or `adapter:<adapter id>`, as `source=` takes it.
    pub id: String,
    pub label: String,
}

/// `GET /api/v1/library/facets`: the values the titles of one Library section
/// can be filtered by. Only what the viewer may see counts, and a list with
/// nothing in it means the filter has no use there.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryFacetsResponse {
    /// `all`, `movies`, `tv`, `anime`, `collections` or `custom:<id>`.
    pub section: String,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub sources: Vec<LibrarySourceFacet>,
}

/// A genre or curated list entry advertised by `/api/v1/discovery`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryCategory {
    pub id: String,      // feed key passed to `/api/v1/feed/{id}?page=1`
    pub label: String,   // e.g. "Thriller", "Box Office Top 10", "Blockbusters"
    pub group: String,   // "genre" | "list"
    pub section: String, // "movies" | "tv" | "anime"
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Presence and scope of owned media (local libraries and enabled media-server adapters)
/// advertised on `GET /api/v1/discovery`. Omitted when the viewer has no permitted library.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryDiscoverySummary {
    /// True when the viewer has at least one configured local library or enabled adapter.
    pub enabled: bool,
    /// True when the viewer has owned libraries/adapters and no external streaming source
    /// (no debrid key / playback addon, or external sources disabled by profile policy).
    #[serde(default, skip_serializing_if = "is_false")]
    pub library_only: bool,
    /// Browsable sections (`"movies"`, `"tv"`, `"anime"`) currently holding live permitted items.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<String>,
    /// Libraries the household gave a tab of their own. What is in one is in no
    /// other section. A tab without anything the viewer may see is left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_tabs: Vec<LibraryCustomTab>,
    /// True when `library:collections` has something for the viewer: home videos
    /// without a tab of their own.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_collections: bool,
    /// The household's smart playlists. A shelf is a live view of titles that are
    /// in other sections as well. One without anything the viewer may see is left
    /// out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shelves: Vec<LibraryShelf>,
}

/// A smart playlist of the household, shown with the Collections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryShelf {
    /// Names the shelf in `section=shelf:<id>` of `GET /api/v1/library/facets`.
    pub id: String,
    pub label: String,
    /// `library:shelf:<id>`, for `GET /api/v1/feed/{feed}`.
    pub feed: String,
}

/// A library with a tab of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryCustomTab {
    /// Names the tab in `section=custom:<id>` of `GET /api/v1/library/facets`.
    pub id: String,
    pub label: String,
    /// `library:custom:<id>`, for `GET /api/v1/feed/{feed}`.
    pub feed: String,
}

/// A folder of videos that belong to no film or show, returned by
/// `GET /api/v1/library/collection/{id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionDetail {
    /// The id of its Library card (`collection:…`).
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop_path: Option<String>,
    /// How many videos the viewer may see, the length of `items`.
    pub count: u32,
    pub items: Vec<CollectionEntry>,
}

/// One playable video of a [`CollectionDetail`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionEntry {
    /// `local:<file id>` or `adapter:<item uid>`. Plays like any other title.
    pub media_id: String,
    pub title: String,
    pub filename: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u32>,
    pub added_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_path: Option<String>,
    /// The viewer's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<WatchProgress>,
}

/// A featurette, deleted scene or other bonus video found in an extras folder
/// of a film or show.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtraItem {
    /// `local:<file id>`. Plays like any other title.
    pub id: String,
    pub title: String,
    /// `featurette`, `deleted_scene`, `behind_the_scenes`, `interview`,
    /// `scene`, `short`, `trailer` or `extra`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub still_path: Option<String>,
    /// The viewer's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<WatchProgress>,
}

/// A title as `GET /api/v1/media/{id}` returns it: the card itself, with the
/// extras the library has for it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaDetailResponse {
    #[serde(flatten)]
    pub item: MediaItem,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extras: Vec<ExtraItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryCatalog {
    pub categories: Vec<DiscoveryCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<LibraryDiscoverySummary>,
    /// A custom addon's manifest is still being fetched, so its catalog
    /// shelves may be missing. Ask again in a few seconds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub addon_catalogs_warming: bool,
}

/// Season metadata summary inside a series detail view.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeasonSummary {
    pub season_number: u16,
    pub name: String,
    pub overview: String,
    pub air_date: Option<String>,
    pub episode_count: u16,
    pub poster_path: Option<String>,
    pub watched_count: u16,
    pub in_progress_episode: Option<u16>,
}

/// Individual episode with pre-sized still artwork and merged watch progress.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodeItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_season: Option<u16>,
    pub season: u16,
    pub episode: u16,
    pub title: String,
    pub overview: String,
    pub air_date: Option<String>,
    pub runtime_mins: Option<u16>,
    pub rating: Option<f32>,
    pub still_path: Option<String>,
    pub progress: Option<WatchProgress>,
}

/// Next episode recommendation (resume in-progress episode, or next unwatched, or S01E01).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NextUpEpisode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_season: Option<u16>,
    pub season: u16,
    pub episode: u16,
    pub title: String,
    pub resume_secs: f64,
    pub is_resume: bool,
}

/// Full TV / Anime series hierarchy response returned by `GET /api/v1/series/{tmdb_id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesDetailResponse {
    pub item: MediaItem,
    pub seasons: Vec<SeasonSummary>,
    pub active_season: u16,
    pub episodes: Vec<EpisodeItem>,
    pub next_up: Option<NextUpEpisode>,
    /// Bonus videos next to the show's files, for this viewer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extras: Vec<ExtraItem>,
}

/// Episode list for a specific season returned by `GET /api/v1/series/{tmdb_id}/season/{season}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeasonEpisodesResponse {
    pub media_id: String,
    pub tmdb_id: u64,
    pub season: u16,
    pub name: String,
    pub episodes: Vec<EpisodeItem>,
}

/// Hardware & audio profile of a connected TV device used by the Goose stream ranker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceProfile {
    pub device_id: String,
    pub name: String,
    pub model: String, // e.g. "AFTDCT31", "sabrina"
    pub max_width: u16,
    pub max_height: u16,
    pub supports_hevc: bool,
    pub supports_av1: bool,
    pub supports_dolby_vision: bool,
    /// Can decode and composite the Profile 7 Full Enhancement Layer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_dv_fel: bool,
    pub supports_hdr10: bool,
    pub audio_output: AudioOutputProfile,
    /// Preferred max bitrate in Mbps (e.g. 60 for Wi-Fi 5GHz living room)
    pub max_bitrate_mbps: u16,
    /// Hardware decode for 10-bit H.264 (Hi10P). Almost no TV SoC has it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_hi10p_hw: bool,
    /// The player follows Matroska ordered-chapter editions (Media3 does not).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub supports_ordered_chapters: bool,
    /// Unified Screen Profile class (`tv` or `browser`). Absent means a TV.
    #[serde(default, skip_serializing_if = "DeviceClass::is_tv")]
    pub device_class: DeviceClass,
    /// Audio codecs the client decodes itself (`aac`, `ac3`, `eac3`, `opus`, `flac`, ...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_decode: Vec<String>,
    /// The screen can show HDR (a browser on an HDR laptop panel, an HDR TV).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hdr_display: bool,
    /// Containers the client plays natively (`mp4`, `mkv`, `hls_fmp4`, `webm`, ...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub containers: Vec<String>,
}

/// A TV's profile with its overrides applied, as `POST /api/v1/devices/register` returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveDeviceProfile {
    #[serde(flatten)]
    pub profile: DeviceProfile,
    /// The explicit `supports_dolby_vision` override, which the profile alone cannot show when it
    /// matches what the TV reported. Always sent, `null` for no override: a missing key tells the
    /// TV that this Brain is too old to say.
    #[serde(default)]
    pub dolby_vision_override: Option<bool>,
}

impl From<DeviceProfile> for EffectiveDeviceProfile {
    /// A profile without overrides.
    fn from(profile: DeviceProfile) -> Self {
        Self {
            profile,
            dolby_vision_override: None,
        }
    }
}

/// What kind of screen a [`DeviceProfile`] describes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceClass {
    #[default]
    Tv,
    Browser,
}

impl DeviceClass {
    pub fn is_tv(&self) -> bool {
        *self == Self::Tv
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioOutputProfile {
    /// Fire TV optical SPDIF -> soundbar: AC-3 5.1 / DTS / Stereo PCM only.
    /// Penalizes TrueHD-only & DD+-only streams that force lossy TV transcode/downmix.
    OpticalSpdif,
    /// HDMI eARC / AVR passthrough: TrueHD Atmos / DTS-HD MA / DD+ all native.
    HdmiEarc,
    /// TV internal speakers or stereo soundbar: clean stereo/AAC/AC-3 preferred.
    StereoPcm,
}

impl DeviceProfile {
    /// True when the client explicitly advertises native support for `container`
    /// (case-insensitive, e.g. `"mkv"`, `"mp4"`, `"avi"`).
    pub fn supports_container(&self, container: &str) -> bool {
        self.containers
            .iter()
            .any(|c| c.eq_ignore_ascii_case(container))
    }

    pub fn fire_tv_aftdct31(device_id: impl Into<String>) -> Self {
        Self {
            device_id: device_id.into(),
            name: "Living Room Fire TV".into(),
            model: "AFTDCT31".into(),
            max_width: 3840,
            max_height: 2160,
            supports_hevc: true,
            supports_av1: true,
            supports_dolby_vision: true,
            supports_dv_fel: false,
            supports_hdr10: true,
            audio_output: AudioOutputProfile::OpticalSpdif,
            max_bitrate_mbps: 65,
            has_hi10p_hw: false,
            supports_ordered_chapters: false,
            device_class: DeviceClass::Tv,
            audio_decode: Vec::new(),
            hdr_display: false,
            containers: Vec::new(),
        }
    }

    pub fn chromecast_sabrina(device_id: impl Into<String>) -> Self {
        Self {
            device_id: device_id.into(),
            name: "Chromecast (sabrina)".into(),
            model: "sabrina".into(),
            max_width: 3840,
            max_height: 2160,
            supports_hevc: true,
            supports_av1: false,
            supports_dolby_vision: true,
            supports_dv_fel: false,
            supports_hdr10: true,
            audio_output: AudioOutputProfile::OpticalSpdif,
            max_bitrate_mbps: 65,
            has_hi10p_hw: false,
            supports_ordered_chapters: false,
            device_class: DeviceClass::Tv,
            audio_decode: Vec::new(),
            hdr_display: false,
            containers: Vec::new(),
        }
    }

    /// Neutral fallback profile when resolving streams without a registered device or
    /// explicit browser `ScreenCaps`. Avoids hardware-specific Dolby Vision, optical
    /// audio, or model-keyed outcome history assumptions.
    pub fn generic(device_id: impl Into<String>) -> Self {
        Self {
            device_id: device_id.into(),
            name: "Generic screen".into(),
            model: String::new(),
            max_width: 3840,
            max_height: 2160,
            supports_hevc: true,
            supports_av1: false,
            supports_dolby_vision: false,
            supports_dv_fel: false,
            supports_hdr10: true,
            audio_output: AudioOutputProfile::StereoPcm,
            max_bitrate_mbps: 60,
            has_hi10p_hw: false,
            supports_ordered_chapters: false,
            device_class: DeviceClass::Tv,
            audio_decode: Vec::new(),
            hdr_display: true,
            containers: Vec::new(),
        }
    }

    /// Browser-specific ranking profile derived from measured `ScreenCaps`.
    /// Leaves `model` empty so browser resolves never inherit TV `release_outcomes`.
    pub fn for_screen(screen: &ScreenCaps, max_bitrate_mbps: u16) -> Self {
        let hevc = screen.hevc || screen.hevc_10.unwrap_or(false);
        let av1 = screen.av1 || screen.av1_10.unwrap_or(false);
        let hevc_10 = screen.hevc_10.unwrap_or(screen.hevc);
        let av1_10 = screen.av1_10.unwrap_or(screen.av1);
        let max_height = if screen.form == Some(ScreenForm::Phone) {
            1080
        } else {
            match screen.max_height {
                Some(h) if h >= 1440 => 2160,
                _ => 1080,
            }
        };
        let max_width = if max_height >= 2160 { 3840 } else { 1920 };
        Self {
            device_id: "screen".into(),
            name: "Browser screen".into(),
            model: String::new(),
            max_width,
            max_height,
            supports_hevc: hevc,
            supports_av1: av1,
            supports_dolby_vision: false,
            supports_dv_fel: false,
            supports_hdr10: screen.hdr_display && (hevc_10 || av1_10),
            audio_output: AudioOutputProfile::StereoPcm,
            max_bitrate_mbps,
            has_hi10p_hw: false,
            supports_ordered_chapters: false,
            device_class: DeviceClass::Browser,
            audio_decode: screen.audio_decode.clone(),
            hdr_display: screen.hdr_display,
            containers: screen.containers.clone(),
        }
    }
}

/// Candidate stream returned by MoonBit scraper plugins before/after Goose ranking.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamCandidate {
    pub id: String,
    pub provider: String,
    pub debrid_provider: Option<String>,
    pub raw_title: String,
    pub filename: Option<String>,
    pub info_hash: Option<String>,
    pub file_idx: Option<u32>,
    pub direct_url: Option<String>,
    pub size_bytes: u64,
    pub seeders: u32,
    pub cached: bool,
    pub parsed: ParsedRelease,
    pub score: i32,
    pub optical_badge: OpticalAudioBadge,
    /// Goose v2 hard-veto bitmask. Non-zero never auto-plays (the score is then
    /// `i32::MIN`, which the TV's automatic fallback already skips).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub veto: u32,
    /// Goose v2 provenance word (see `velvet_ranker::Why`).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub why: u32,
    /// One quiet line of hardware truth for the source picker, rendered from `why`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    /// Plain-word reason when `veto != 0` (omitted for feasible prints).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub veto_line: Option<String>,
    /// Release / fansub group when known from v2 scraper metadata or release naming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group: Option<String>,
    /// The Print: `[resolution] · [dynamic range] · [audio] · [bitrate] · [source]`, at most
    /// five tokens (`velvet_ranker::Why::print`). Read from the file when `why & 1`, else from
    /// the release name; the client says which.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub print: Option<String>,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpticalAudioBadge {
    /// Native AC-3 5.1 / DTS / PCM — zero downmix penalty on optical SPDIF.
    OpticalNative,
    /// DD+ / EAC3 — plays cleanly via TV decode/downmix, slight penalty on optical.
    OpticalDownmix,
    /// TrueHD / DTS-HD only — heavy downmix/transcode overhead on optical SPDIF.
    OpticalHeavy,
    /// Unknown audio codec.
    Unknown,
}

/// Dolby Vision profile or enhancement-layer evidence from release naming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DolbyVisionProfile {
    Profile5,
    /// Profile 7 with an unspecified enhancement layer.
    Profile7,
    Profile8,
    Fel,
    Mel,
    /// A DV hybrid with no explicit profile number.
    Hybrid,
    /// A DV remux without an explicit profile or enhancement-layer tag.
    LikelyProfile7,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ParsedRelease {
    pub resolution: u16, // 2160, 1080, 720, 480
    pub codec: String,   // "HEVC", "AV1", "AVC", "UNKNOWN"
    /// Effective video depth in bits, when known from the release or container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u8>,
    pub hdr: String, // "DV", "DV+HDR10", "HDR10+", "HDR10", "HLG", "SDR"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dv_profile: Option<DolbyVisionProfile>,
    pub audio: String,    // "AC3", "DTS", "EAC3", "TRUEHD", "AAC", "PCM", "UNKNOWN"
    pub channels: String, // "5.1", "7.1", "2.0", ""
    pub is_remux: bool,
    pub is_webdl: bool,
    pub is_cam: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamResolveRequest {
    pub media_id: String,
    pub ids: ExternalIds,
    pub kind: MediaKind,
    pub title: String,
    pub year: Option<u16>,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_audio_lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_subtitle_lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_language: Option<String>,
    /// Optional canonical Foundation 1 work id (enables native zero-TMDb anime playback).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_id: Option<i64>,
    /// Work-relative episode/cut number when resolving a native `work_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<u32>,
    /// Explicit room audio mode (`original`, `sub`, `dub`, `dual`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_mode: Option<String>,
    /// Measured browser capabilities when ranking for a phone or desktop screen
    /// directly without a target TV.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<ScreenCaps>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamResolveResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_status: Option<ResolveStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded_providers: Vec<ProviderIssue>,
    /// The effective mode after resolving any saved franchise preference.
    /// A player must use this response's choice even after the room changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_audio_lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_subtitle_lang: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_plan: Option<season::SeasonPlan>,
    pub elapsed_ms: u64,
    pub auto_play: Option<StreamCandidate>,
    /// If present, only these candidate positions are eligible as backups.
    /// The primary pick and the manual picker are independent of this list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_fallback_indices: Option<Vec<usize>>,
    pub candidates: Vec<StreamCandidate>,
    /// Household copies of this episode stored as several files (`pt1`, `pt2`, …).
    /// Automatic playback starts at the first part; play the rest in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episode_parts: Vec<EpisodeParts>,
    /// Brain only, never sent: the ids of all files that continue a split
    /// episode, including those that belong to no copy in `episode_parts`.
    #[serde(skip)]
    pub continuations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_language: Option<String>,
}

/// File-local resume point sent with a single progress report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartBookmark {
    pub candidate_id: String,
    pub start_secs: f64,
}

impl PartBookmark {
    pub fn is_valid(&self) -> bool {
        !self.candidate_id.trim().is_empty()
            && self.candidate_id.chars().count() <= 256
            && self.start_secs.is_finite()
            && self.start_secs >= 0.0
    }
}

/// A file-local seek paired with the episode position of the accepted report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResumePart {
    pub candidate_id: String,
    pub start_secs: f64,
    pub bookmark_secs: f64,
}

/// HTTP resolve response. Only the flattened ranking can enter the shared cache.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewerStreamResolveResponse {
    #[serde(flatten)]
    pub streams: StreamResolveResponse,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_part: Option<ResumePart>,
    /// A file-local position exists but its file is absent from this ranking.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resume_from_start: bool,
}

/// One copy of an episode that is split across several files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodeParts {
    /// How many parts the episode has. Larger than `parts.len()` when one is missing.
    pub total: u16,
    /// The parts that are present, in playback order, starting with part 1.
    pub parts: Vec<EpisodePart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpisodePart {
    /// The `id` of this part in `candidates`.
    pub candidate_id: String,
    /// The number in the file name, from 1.
    pub part: u16,
    /// The segment title that follows the number, when the file has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleSearchRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_index: Option<usize>,
    pub kind: MediaKind,
    #[serde(default)]
    pub imdb_id: Option<String>,
    #[serde(default)]
    pub tmdb_id: Option<u64>,
    #[serde(default)]
    pub season: Option<u16>,
    #[serde(default)]
    pub episode: Option<u16>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub filename: Option<String>,
    /// The playing release, so the brain can use its byte-truth OpenSubtitles hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_idx: Option<u32>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalSubtitle {
    pub id: String,
    pub provider: String,
    pub language: String,
    pub language_name: String,
    pub label: String,
    pub format: String,
    pub mime_type: String,
    pub url: String,
    pub hearing_impaired: bool,
    pub forced: bool,
    /// OpenSubtitles matched the playing file's hash: timed to this exact file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hash_match: bool,
    /// Cue-Clock auto-sync lease: fetch `url?sync=<id>` for the subtitle retimed to the playing
    /// file, and `GET /api/v1/subtitles/sync?id=<id>` for what was applied. Absent when the
    /// brain cannot time this subtitle (hash match, no LAN play, not Matroska).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_id: Option<String>,
}

/// `sync_id` is a capability: `Debug` says whether one is present, never its value.
impl std::fmt::Debug for ExternalSubtitle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalSubtitle")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("language", &self.language)
            .field("language_name", &self.language_name)
            .field("label", &self.label)
            .field("format", &self.format)
            .field("mime_type", &self.mime_type)
            .field("url", &self.url)
            .field("hearing_impaired", &self.hearing_impaired)
            .field("forced", &self.forced)
            .field("hash_match", &self.hash_match)
            .field("sync_id", &self.sync_id.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleSearchResponse {
    pub elapsed_ms: u64,
    pub subtitles: Vec<ExternalSubtitle>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrailerResponse {
    pub youtube_key: String,
    pub stream_url: Option<String>,
    pub mime_type: Option<String>,
    pub width: Option<u16>,
    pub height: Option<u16>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingInfo {
    pub brain_name: String,
    pub lan_url: String,
    pub tailscale_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_name_url: Option<String>,
    pub pair_code: String,
    pub remote_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mdns_url: Option<String>,
}

/// Short-lived, single-use pairing handoff minted by `POST /api/v1/pairing/link`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingLinkResponse {
    pub brain_name: String,
    pub pair_url: String,
    pub expires_in_secs: u64,
    pub single_use: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mdns_pair_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_pair_url: Option<String>,
}

pub use timeline::{EpisodeSegmentsResponse, SegmentKind, SegmentSource, SkipSegment};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkipOffer {
    pub playback_id: String,
    pub offer_id: String,
    pub kind: SegmentKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_undo: bool,
}

/// Real-time commands sent between the lightweight web remote, brain, and TV clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
// Keep the public telemetry field directly usable without an allocation.
#[allow(clippy::large_enum_variant)]
pub enum RemoteEvent {
    RegisterDevice {
        profile: DeviceProfile,
    },
    Dpad {
        target_device_id: String,
        action: DpadAction,
        /// True for auto-repeat events while a button/key is held down (continuous hold-to-scrub).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        repeat: bool,
    },
    PlayMedia {
        target_device_id: String,
        /// Viewer for whom the phone selected this episode and resume point.
        /// Brain also stamps this on requests from pre-profile remotes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        viewer_id: Option<String>,
        media_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_season: Option<u16>,
        season: Option<u16>,
        episode: Option<u16>,
        stream_id: Option<String>,
        /// Scope a phone selection to the same print on the TV's own resolve.
        /// Capable TVs must prefer this over the legacy stream id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        season_pick: Option<String>,
        /// Start here instead of the stored bookmark (a Throw back from a phone
        /// lands on its exact playhead). Additive: older TVs ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_secs: Option<f64>,
    },
    PlaybackControl {
        target_device_id: String,
        action: PlaybackAction,
        seek_secs: Option<f64>,
    },
    SkipSegment {
        target_device_id: String,
        playback_id: String,
        offer_id: String,
    },
    SearchText {
        target_device_id: String,
        query: String,
    },
    DeviceState {
        device_id: String,
        device_name: String,
        screen: String,
        now_playing: Option<NowPlayingState>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        telemetry: Option<DeviceTelemetry>,
    },
    PlaybackFailed {
        device_id: String,
        code: String,
    },
    DeviceList {
        devices: Vec<ConnectedDeviceSummary>,
    },
    HistoryRemoved {
        media_id: String,
    },
    /// A title was added to or removed from the household's Saved list.
    SavedChanged {
        media_id: String,
        canonical_key: String,
        saved: bool,
    },
    /// The playhead for one unit changed hands (fenced lease, see `docs/HANDOFF.md`).
    /// The household's goes to every screen; a named viewer's only to the TVs whose lease
    /// it was (or is now). A screen still playing that unit under `prev_playback_id`
    /// pauses cleanly instead of reporting over it.
    PlayheadMoved {
        media_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        season: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        episode: Option<u16>,
        position_secs: f64,
        owner_name: String,
        playback_id: String,
        #[serde(default)]
        epoch: i64,
        /// The TV that now owns the playhead, when it is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_device: Option<String>,
        /// The lease this one replaced: only the screen playing under it yields.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prev_playback_id: Option<String>,
        /// Whose playhead it is (`household` or `viewer:<name>`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        viewer_id: Option<String>,
    },
    /// Server-originated internet reachability transition. TVs use this only as
    /// evidence when an online stream is already stalled or recovering — never
    /// to interrupt buffered or local playback or show browse banners.
    BrainConnectivity {
        wan_online: bool,
    },
}

/// Dependency class of a playable stream URL so TV clients know whether a Brain
/// internet outage can affect playback without guessing from URL shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamRoute {
    Local,
    BrainOnline,
    DirectOnline,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DpadAction {
    Up,
    Down,
    Left,
    Right,
    Select,
    LongSelect,
    Back,
    Home,
    PlayPause,
    Trailer,
    /// Remote Next / Skip Forward key (`media_next`, JNI code 10): next chapter hop during playback.
    MediaNext,
    /// Remote Previous / Skip Backward key (`media_prev`, JNI code 11): chapter restart / previous hop.
    MediaPrev,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackAction {
    Play,
    Pause,
    Toggle,
    Seek,
    Stop,
    AudioTrackNext,
    SubtitleTrackNext,
    NextEpisode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NowPlayingState {
    /// Regular season containing this Season 0 episode in playback order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_season: Option<u16>,
    pub media_id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub paused: bool,
    pub stream_badge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_episode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_offer: Option<SkipOffer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_track: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_track: Option<String>,
    /// The playing unit (Wave 3B: a catch lands on the same episode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectedDeviceSummary {
    pub device_id: String,
    pub name: String,
    pub model: String,
    pub online: bool,
    pub now_playing: Option<NowPlayingState>,
    /// Last screen the TV reported via `device_state` (e.g. "home", "detail").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<DeviceTelemetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<DeviceProfile>,
    /// See [`EffectiveDeviceProfile::dolby_vision_override`].
    #[serde(default)]
    pub dolby_vision_override: Option<bool>,
    /// Room revision: bumped whenever the playing item, its `playback_id` or the
    /// screen changes. Plans pin it as a precondition (`409` when it moved).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub room_rev: u64,
    /// Tonight's audience on this TV when it is not Everyone (decays on sleep / 4 AM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<Audience>,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceTelemetry {
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_output: Option<String>,
    pub width: Option<u16>,
    pub height: Option<u16>,
    #[serde(default)]
    pub dropped_frames: u64,
    pub last_error: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
    /// A sample for the same event's `now_playing` item. Absent on older TVs and after stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer: Option<PlaybackBuffer>,
}

/// Current-item player observations, sampled on the existing playback heartbeat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackBuffer {
    /// Contiguous media time ahead of the playhead, or null when unknown.
    pub buffered_ms: Option<u64>,
    pub loading: bool,
    /// Playback has actually run after startup.
    pub started: bool,
    pub seek_recovery: bool,
    /// Elapsed since the last seek, frozen when that item reached READY again.
    pub seek_recovery_ms: Option<u64>,
    pub rebuffering: bool,
    /// Mid-play waits only, cumulative for this item including any current wait.
    pub rebuffer_count: u64,
    pub rebuffer_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub code: String,
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAccountInfo {
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vip: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderSlotStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_health: Option<RuntimeHealth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<Subscription>,
    pub slot: String,
    pub configured: bool,
    pub label: String,
    pub role: String,
    pub status: ProviderStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<ProviderAccountInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    Missing,
    Unchecked,
    Ok,
    Invalid,
    Unreachable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolveTrace {
    pub timestamp: DateTime<Utc>,
    pub media_id: String,
    pub title: String,
    pub device_id: Option<String>,
    pub elapsed_ms: u64,
    pub candidate_count: usize,
    pub cached_count: usize,
    pub selected_title: Option<String>,
    pub selected_score: Option<i32>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub version: String,
    pub brain_name: String,
    pub uptime_secs: u64,
    pub lan_url: String,
    pub tailscale_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailscale_name_url: Option<String>,
    pub require_auth: bool,
    pub needs_setup: bool,
    pub ranker: String,
    pub plugins: Vec<DiagnosticPlugin>,
    pub slots: Vec<ProviderSlotStatus>,
    pub devices: Vec<ConnectedDeviceSummary>,
    pub recent_resolves: Vec<ResolveTrace>,
    /// Whether the bundled public scraper plugins run (`[scrapers] builtin`).
    #[serde(default = "default_true")]
    pub builtin_scrapers: bool,
    /// User-configured Stremio addons (display-safe view, never the URL).
    #[serde(default)]
    pub addons: Vec<AddonInfo>,
    /// User-configured media-server adapters (Jellyfin, Plex, WebDAV; display-safe view, never credentials).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adapters: Vec<AdapterInfo>,
    /// First line of `ffmpeg -version` when found on the brain host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ffmpeg: Option<String>,
    /// Cached release update status (read-only cache; never triggers outbound checks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdateStatus>,
}

/// State of the Brain's background release update check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateCheckState {
    Disabled,
    Pending,
    Ok,
    Stale,
    Unreachable,
    RateLimited,
    Uncomparable,
}

/// Cached release update status served by `GET /api/v1/system/update` and
/// embedded in `DiagnosticsReport.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub current_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub status: UpdateCheckState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<DateTime<Utc>>,
    pub enabled: bool,
    pub install_kind: String,
}

fn default_true() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde `skip_serializing_if` passes `&T`
fn is_true(value: &bool) -> bool {
    *value
}

/// One completed request to resolve a ticketed addon link. A successful
/// resolution does not tell us whether the device decoded any video.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonPlayResult {
    /// `RESOLVED` or the fixed error code returned by streams/play.
    pub code: String,
    /// Seconds since the brain answered, measured on its monotonic clock.
    pub age_secs: u64,
}

/// Display-safe view of a user-configured Stremio-protocol scraper addon.
///
/// Addon URLs routinely embed debrid API keys or private config blobs in the
/// path, so this never carries the path, query, or any token: only the id,
/// the user's label, and the `scheme://host[:port]` origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonInfo {
    pub id: String,
    pub name: String,
    /// `scheme://host[:port]`, or `None` when the configured URL is invalid.
    pub origin: Option<String>,
    /// Host-only opt-in that lets the addon reach LAN/loopback addresses.
    pub private_network: bool,
    /// Configured through `VELVET_ADDON_*` environment variables.
    pub from_env: bool,
    /// Only the brain host can change it (private-network or env addons).
    pub managed_on_host: bool,
    pub timeout_ms: u64,
    pub status: ProviderStatus,
    /// Fixed description of a configuration problem; never echoes the URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Non-fatal sample advice from diagnostics with probing enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_note: Option<String>,
    /// The saved configuration supplies playback links without a Velvet debrid account.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub playback_links: bool,
    /// Live diagnostics only. Newest first, with no title or device data.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_plays: Vec<AddonPlayResult>,
    /// Catalog shelves the addon's manifest advertises, with whether each is
    /// shown under Lists. Empty when the manifest is not cached yet or has none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub catalogs: Vec<AddonCatalogChoice>,
}

/// One catalog shelf of a configured addon, as shown on its setup card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonCatalogChoice {
    /// `<type>:<catalog_id>`, the key stored in the addon's `catalogs` list.
    pub key: String,
    pub name: String,
    /// Velvet discovery section: `movies`, `tv`, or `anime`.
    pub section: String,
    /// Shown under Lists.
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupAddonsResponse {
    pub builtin_scrapers: bool,
    pub max_addons: usize,
    pub addons: Vec<AddonInfo>,
}

/// Create, update, or remove a custom addon. `url` is a secret: it is stored
/// in `secrets.toml` and never returned by any endpoint.
#[derive(Default, Deserialize, Serialize)]
pub struct SetupAddonUpdateRequest {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Catalog shelves to show under Lists, each `<type>:<catalog_id>`.
    /// Replaces the addon's stored selection; an empty list shows none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogs: Option<Vec<String>>,
    #[serde(default)]
    pub clear: bool,
    #[serde(default = "default_true")]
    pub validate: bool,
    #[serde(default = "default_persist")]
    pub persist: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupAddonUpdateResponse {
    pub id: String,
    pub addon: Option<AddonInfo>,
    pub removed: bool,
    pub persisted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validated: Option<bool>,
    /// Non-fatal advice, e.g. none of the sampled streams are playable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Check a configured addon (`id`) or a candidate URL (`url`, a secret)
/// by fetching its `manifest.json`.
#[derive(Default, Deserialize, Serialize)]
pub struct SetupAddonValidateRequest {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupAddonValidateResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub valid: bool,
    pub status: ProviderStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Sanitized `name` from the addon manifest, to prefill a label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_name: Option<String>,
    /// Streams in a sample scrape of a well-known title, and how many of
    /// them are torrents (resolved by Velvet's debrid plugins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_streams: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_torrents: Option<usize>,
    /// Debrid-mode playback links in the sample (played through the brain).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_links: Option<usize>,
    /// Reasons sampled entries were skipped. Only counts cross the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_nzb_only: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_login: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_base_url_mismatch: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_no_size: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_unreachable: Option<usize>,
    /// Catalog shelves of a configured addon (`id`) that passed the check, as
    /// in [`AddonInfo`]. Empty when its manifest lists none; absent when the
    /// check says nothing about them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogs: Option<Vec<AddonCatalogChoice>>,
    /// Non-fatal advice, e.g. none of the sampled streams are playable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Request a display-safe preview of addons from an AIOManager instance via
/// its Hydra pull endpoint. `api_key` is a secret and is deliberately omitted
/// from `Debug` and never stored.
#[derive(Default, Deserialize, Serialize)]
pub struct SetupAioManagerPreviewRequest {
    pub url: String,
    pub api_key: String,
}

/// Why an addon returned by AIOManager is not selected or cannot be imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AioManagerImportSkipReason {
    Disabled,
    UnsupportedResources,
    InvalidUrl,
    PrivateNetworkRequired,
    DuplicateInSource,
    AlreadyConfigured,
}

/// Display-safe summary of one addon discovered from AIOManager. Never carries
/// the raw `transportUrl` or remote logo URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AioManagerPreviewItem {
    pub key: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub has_streams: bool,
    pub has_subtitles: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_catalogs: bool,
    pub enabled: bool,
    pub importable: bool,
    pub default_selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<AioManagerImportSkipReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_addon_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similar_existing_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlaps_plugin: Option<String>,
}

/// Display-safe preview of an AIOManager collection held ephemerally in Brain
/// memory until imported or expired.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupAioManagerPreviewResponse {
    pub import_id: String,
    pub expires_in_secs: u64,
    pub source_origin: String,
    pub total_remote: usize,
    pub truncated: bool,
    pub configured_addons: usize,
    pub max_addons: usize,
    pub remaining_slots: usize,
    pub items: Vec<AioManagerPreviewItem>,
}

/// Commit selected items from an ephemeral AIOManager preview session.
#[derive(Debug, Default, Clone, Deserialize, Serialize)]
pub struct SetupAioManagerImportRequest {
    pub import_id: String,
    pub keys: Vec<u32>,
    #[serde(default = "default_true")]
    pub validate: bool,
    #[serde(default = "default_persist")]
    pub persist: bool,
}

/// Outcome for one selected item in an AIOManager import batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AioManagerImportOutcome {
    Imported,
    AlreadyAdded,
    ValidationFailed,
    CapacityExceeded,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AioManagerImportItemResult {
    pub key: u32,
    pub name: String,
    pub outcome: AioManagerImportOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addon: Option<AddonInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupAioManagerImportResponse {
    pub imported_count: usize,
    pub skipped_count: usize,
    pub failed_count: usize,
    pub persisted: bool,
    pub results: Vec<AioManagerImportItemResult>,
    pub addons: Vec<AddonInfo>,
}

/// Supported external media-server adapter protocol kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdapterKind {
    Jellyfin,
    Plex,
    Webdav,
}

impl AdapterKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jellyfin => "jellyfin",
            Self::Plex => "plex",
            Self::Webdav => "webdav",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Jellyfin => "Jellyfin",
            Self::Plex => "Plex",
            Self::Webdav => "WebDAV",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "jellyfin" | "emby" => Some(Self::Jellyfin),
            "plex" => Some(Self::Plex),
            "webdav" | "dav" => Some(Self::Webdav),
            _ => None,
        }
    }
}

/// Lifecycle state of an adapter inventory sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterSyncState {
    Idle,
    Syncing,
    Ok,
    Error,
}

/// Display-safe view of a configured Jellyfin, Plex, or WebDAV media-server adapter.
///
/// Never carries tokens, passwords, usernames, user IDs, server IDs, or URL paths
/// (only `scheme://host[:port]` origin and aggregate status).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterInfo {
    pub id: String,
    pub kind: AdapterKind,
    pub name: String,
    /// `scheme://host[:port]`, or `None` when the configured URL is invalid.
    pub origin: Option<String>,
    /// Host-only opt-in that lets the adapter reach LAN/loopback/Tailscale addresses.
    pub private_network: bool,
    /// Configured through `VELVET_ADAPTER_*` environment variables.
    pub from_env: bool,
    /// Only the brain host can change it (private-network, env, or malformed entries).
    pub managed_on_host: bool,
    pub enabled: bool,
    /// Opt-in outbound watch-state scrobble back to the upstream server.
    pub sync_watch_state: bool,
    /// Opt-in monotonic inbound watch-state import during adapter sync.
    #[serde(default)]
    pub import_watch_state: bool,
    /// True when credentials (token or username/password) are configured.
    pub signed_in: bool,
    pub timeout_ms: u64,
    pub status: ProviderStatus,
    /// Fixed description of a configuration or health problem; never echoes credentials or paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub libraries: Vec<String>,
    /// The same libraries with the keys the server knows them by.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub library_entries: Vec<profiles::AdapterLibraryEntry>,
    /// Libraries (by key or name) with a Library tab of their own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tab_libraries: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupAdaptersResponse {
    pub max_adapters: usize,
    pub adapters: Vec<AdapterInfo>,
}

/// Create, update, or remove a media-server adapter.
/// Write-only credentials (`url`, `token`, `username`, `password`) are intentionally
/// excluded from `Debug` and never returned by any endpoint.
#[derive(Default, Deserialize, Serialize)]
pub struct SetupAdapterUpdateRequest {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub kind: Option<AdapterKind>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub libraries: Option<Vec<String>>,
    /// Replaces the libraries (by key or name) with a Library tab of their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_libraries: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_private_network: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_watch_state: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_watch_state: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub clear: bool,
    #[serde(default = "default_true")]
    pub validate: bool,
    #[serde(default = "default_persist")]
    pub persist: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupAdapterUpdateResponse {
    pub id: String,
    pub adapter: Option<AdapterInfo>,
    pub removed: bool,
    pub persisted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Validate a configured adapter (`id`) or a candidate connection (`kind` + `url` + credentials).
/// Intentionally does not implement `Debug`.
#[derive(Default, Deserialize, Serialize)]
pub struct SetupAdapterValidateRequest {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub kind: Option<AdapterKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupAdapterValidateResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub valid: bool,
    pub status: ProviderStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub libraries: Vec<String>,
    #[serde(default)]
    pub lan: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Receipt returned by `POST /api/v1/setup/adapters/{id}/sync` and `velvet-brain adapter sync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterSyncReceipt {
    pub id: String,
    pub state: AdapterSyncState,
    pub scanned: u64,
    pub matched: u64,
    pub unmatched: u64,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticPlugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupSlotInfo {
    pub slot: String,
    pub label: String,
    pub role: String,
    pub auth_mode: String,
    pub docs_url: String,
    pub configured: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub signed_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_credentials_configured: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<ProviderAccountInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupStatusResponse {
    pub needs_setup: bool,
    pub require_auth: bool,
    #[serde(default)]
    pub scraper_plugin_installed: bool,
    #[serde(default)]
    pub debrid_plugin_installed: bool,
    /// Available even when the addon list requires an unlocked setup session.
    #[serde(default)]
    pub playback_addon_configured: bool,
    #[serde(default)]
    pub setup_token_required: bool,
    #[serde(default)]
    pub setup_unlocked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brain_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_url: Option<String>,
    pub slots: Vec<SetupSlotInfo>,
}

fn default_persist() -> bool {
    true
}

#[derive(Deserialize, Serialize)]
pub struct SetupSecretUpdateRequest {
    pub slot: String,
    /// Absent means no value was supplied. Explicit null clears the slot.
    #[serde(
        default,
        alias = "secret",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_secret"
    )]
    pub value: Option<Option<String>>,
    #[serde(default)]
    pub clear: bool,
    #[serde(default)]
    pub session_only: bool,
    #[serde(default)]
    pub validate: bool,
    #[serde(default = "default_persist")]
    pub persist: bool,
}

fn present_secret<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupSecretUpdateResponse {
    pub slot: String,
    pub configured: bool,
    pub persisted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validated: Option<bool>,
    pub needs_setup: bool,
}

#[derive(Deserialize, Serialize)]
pub struct SetupValidateRequest {
    pub slot: String,
    /// Omit this to check the current credential.
    #[serde(alias = "secret")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupValidateResponse {
    pub slot: String,
    pub valid: bool,
    pub status: ProviderStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<ProviderAccountInfo>,
}

#[derive(Default, Deserialize, Serialize)]
pub struct DeviceAuthStartRequest {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceAuthStartResponse {
    pub session_id: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in_secs: u64,
    pub interval_secs: u64,
}

#[derive(Deserialize, Serialize)]
pub struct DeviceAuthPollRequest {
    pub session_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceAuthStatus {
    Pending,
    Authorized,
    Expired,
    Denied,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceAuthPollResponse {
    pub status: DeviceAuthStatus,
    pub retry_after_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<ProviderAccountInfo>,
}

#[derive(Serialize, Deserialize)]
pub struct SetupTokenResponse {
    pub token: String,
    pub expires_in_secs: u64,
    pub setup_url: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeviceProfilePatchRequest {
    pub name: Option<String>,
    pub model: Option<String>,
    pub max_width: Option<u16>,
    pub max_height: Option<u16>,
    pub supports_hevc: Option<bool>,
    pub supports_av1: Option<bool>,
    pub supports_dolby_vision: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_dv_fel: Option<bool>,
    pub supports_hdr10: Option<bool>,
    pub audio_output: Option<AudioOutputProfile>,
    pub max_bitrate_mbps: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_hi10p_hw: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_ordered_chapters: Option<bool>,
}

pub mod lenses;

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    const LEGACY_MEDIA_ITEM: &str = r#"{
        "id": "series:7", "ids": {"tmdb": 7}, "kind": "series", "title": "Show",
        "overview": "", "genres": [], "palette": {
            "ambient_rgb": [22, 22, 22], "accent_rgb": [255, 255, 255],
            "on_focus_rgb": [0, 0, 0], "focus_rgb": [255, 100, 100]
        }
    }"#;

    #[test]
    fn release_depth_is_optional_on_the_wire() {
        let mut legacy = serde_json::to_value(ParsedRelease::default()).unwrap();
        assert!(legacy.get("bit_depth").is_none());
        assert_eq!(
            serde_json::from_value::<ParsedRelease>(legacy.clone())
                .unwrap()
                .bit_depth,
            None
        );
        legacy["bit_depth"] = 8.into();
        let parsed = serde_json::from_value::<ParsedRelease>(legacy.clone()).unwrap();
        assert_eq!(parsed.bit_depth, Some(8));
        assert_eq!(serde_json::to_value(parsed).unwrap(), legacy);
    }

    #[test]
    fn mark_watched_requests_accept_minimal_tv_and_explicit_phone_shapes() {
        // TV: season + work id only; the brain resolves the episodes.
        let tv: MarkWatchedRequest = serde_json::from_str(
            r#"{"media_id":"al:21","kind":"anime","watched":true,"scope":"season","season":1,"work_id":9}"#,
        )
        .unwrap();
        assert_eq!(
            (tv.scope, tv.season, tv.work_id),
            (WatchedScope::Season, Some(1), Some(9))
        );
        assert!(tv.title.is_empty() && tv.episodes.is_empty() && tv.episode.is_none());
        // Phone: explicit episode list.
        let phone: MarkWatchedRequest = serde_json::from_value(serde_json::json!({
            "media_id": "series:1399", "kind": "series", "title": "Show", "watched": false,
            "scope": "season", "episodes": [{"season": 2, "episode": 1}, {"season": 2, "episode": 2, "title": "Two"}]
        }))
        .unwrap();
        assert_eq!(phone.episodes.len(), 2);
        assert_eq!(phone.episodes[1].title.as_deref(), Some("Two"));
        // Absent optionals stay off the wire.
        let movie = MarkWatchedRequest {
            media_id: "movie:1".into(),
            kind: MediaKind::Movie,
            title: "M".into(),
            watched: true,
            scope: WatchedScope::Title,
            season: None,
            episode: None,
            episodes: Vec::new(),
            work_id: None,
        };
        let wire = serde_json::to_value(&movie).unwrap();
        assert_eq!(wire["scope"], "title");
        for absent in ["season", "episode", "episodes", "work_id"] {
            assert!(wire.get(absent).is_none(), "{absent} must be omitted");
        }
        assert!(
            serde_json::from_str::<MarkWatchedRequest>(
                r#"{"media_id":"m","kind":"movie","watched":true,"scope":"cour"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn legacy_media_item_omits_absent_up_next() {
        let item: MediaItem = serde_json::from_str(LEGACY_MEDIA_ITEM).unwrap();
        assert_eq!(item.up_next, None);
        assert!(serde_json::to_value(item).unwrap().get("up_next").is_none());
    }

    /// Clients that only know a card read a title's detail as one.
    #[test]
    fn media_detail_is_a_card_with_extras_beside_it() {
        let item: MediaItem = serde_json::from_str(LEGACY_MEDIA_ITEM).unwrap();
        let card = serde_json::to_value(&item).unwrap();
        let mut detail = MediaDetailResponse {
            item,
            extras: vec![],
        };
        assert_eq!(serde_json::to_value(&detail).unwrap(), card);
        detail.extras.push(ExtraItem {
            id: "local:00".into(),
            title: "Making of".into(),
            kind: "featurette".into(),
            duration_secs: None,
            still_path: None,
            progress: None,
        });
        let mut wire = serde_json::to_value(&detail).unwrap();
        serde_json::from_value::<MediaItem>(wire.clone()).unwrap();
        let back: MediaDetailResponse = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(back.extras.len(), 1);
        let extras = wire.as_object_mut().unwrap().remove("extras").unwrap();
        assert_eq!(wire, card);
        assert_eq!(
            extras,
            serde_json::json!([{ "id": "local:00", "title": "Making of", "kind": "featurette" }])
        );
    }

    /// A library without tabs, collections or shelves is described as it always was.
    #[test]
    fn library_summary_leaves_out_what_it_has_none_of() {
        let old = serde_json::json!({ "enabled": true, "sections": ["movies"] });
        let mut summary: LibraryDiscoverySummary = serde_json::from_value(old.clone()).unwrap();
        assert!(summary.custom_tabs.is_empty() && !summary.has_collections);
        assert!(summary.shelves.is_empty());
        assert_eq!(serde_json::to_value(&summary).unwrap(), old);
        summary.has_collections = true;
        summary.custom_tabs.push(LibraryCustomTab {
            id: "kids".into(),
            label: "Kids".into(),
            feed: "library:custom:kids".into(),
        });
        summary.shelves.push(LibraryShelf {
            id: "top-rated".into(),
            label: "Top rated".into(),
            feed: "library:shelf:top-rated".into(),
        });
        let wire = serde_json::to_value(&summary).unwrap();
        assert_eq!(wire["has_collections"], true);
        assert_eq!(wire["custom_tabs"][0]["feed"], "library:custom:kids");
        assert_eq!(wire["shelves"][0]["feed"], "library:shelf:top-rated");
        let back: LibraryDiscoverySummary = serde_json::from_value(wire).unwrap();
        assert_eq!(back, summary);
    }

    #[test]
    fn up_next_round_trips_on_media_item() {
        let mut item: MediaItem = serde_json::from_str(LEGACY_MEDIA_ITEM).unwrap();
        item.up_next = Some(UpNextRef {
            display_season: None,
            season: 1,
            episode: 4,
            air_date: Some("2026-11-30".into()),
        });
        let restored: MediaItem =
            serde_json::from_value(serde_json::to_value(&item).unwrap()).unwrap();
        assert_eq!(restored.up_next, item.up_next);
    }

    #[derive(Deserialize)]
    struct SsrfVectors {
        public: Vec<String>,
        non_public: Vec<String>,
    }

    #[test]
    fn shared_ssrf_vectors_match_is_public_ip() {
        let raw = include_str!("../../../testdata/ssrf-vectors.json");
        let vectors: SsrfVectors = serde_json::from_str(raw).unwrap();
        for addr in &vectors.public {
            let ip: IpAddr = addr
                .parse()
                .unwrap_or_else(|e| panic!("bad ip {addr}: {e}"));
            assert!(net::is_public_ip(ip), "expected public IP: {addr}");
        }
        for addr in &vectors.non_public {
            let ip: IpAddr = addr
                .parse()
                .unwrap_or_else(|e| panic!("bad ip {addr}: {e}"));
            assert!(!net::is_public_ip(ip), "expected non-public IP: {addr}");
        }
        // SIIT, 6to4, 6to4-relay anycast, and Teredo are also non-public.
        for addr in [
            "192.88.99.1",
            "::ffff:0:127.0.0.1",
            "2002:7f00:0001::1",
            "2001:0000:4136:e378:8000:63bf:3fff:fdd2",
        ] {
            let ip: IpAddr = addr.parse().unwrap();
            assert!(
                !net::is_public_ip(ip),
                "expected non-public transition IP: {addr}"
            );
        }
        // RFC 9637 documentation: exactly 3fff::/20, and not its neighbours.
        for (addr, public) in [
            ("3ffe:ffff::1", true),
            ("3fff::", false),
            ("3fff::1", false),
            ("3fff:fff:ffff:ffff:ffff:ffff:ffff:ffff", false),
            ("3fff:1000::", true),
        ] {
            assert_eq!(net::is_public_ip(addr.parse().unwrap()), public, "{addr}");
        }
        // An IPv4-mapped address connects to the IPv4 address inside it, so
        // it must never be judged differently from that address.
        for addr in vectors.public.iter().chain(&vectors.non_public) {
            if let IpAddr::V4(v4) = addr.parse().unwrap() {
                assert_eq!(
                    net::is_public_ip(IpAddr::V6(v4.to_ipv6_mapped())),
                    net::is_public_ip(IpAddr::V4(v4)),
                    "::ffff:{addr}"
                );
            }
        }
    }

    fn assert_round_trip<T: Serialize + for<'de> Deserialize<'de>>(name: &str, raw: &str) {
        let expected: serde_json::Value = serde_json::from_str(raw)
            .unwrap_or_else(|e| panic!("{name}: invalid fixture JSON: {e}"));
        let parsed: T = serde_json::from_value(expected.clone())
            .unwrap_or_else(|e| panic!("{name}: failed to deserialize: {e}"));
        let actual = serde_json::to_value(&parsed)
            .unwrap_or_else(|e| panic!("{name}: failed to re-serialize: {e}"));
        assert_eq!(actual, expected, "{name}: wire contract drifted");
    }

    #[test]
    fn skip_wire_contract_round_trips() {
        assert_round_trip::<EpisodeSegmentsResponse>(
            "segments.json",
            include_str!("../../../testdata/contract/segments.json"),
        );
        assert_round_trip::<EpisodeSegmentsResponse>("empty segments", r#"{"segments":[]}"#);
        assert_round_trip::<SkipOffer>(
            "default skip offer",
            r#"{"playback_id":"p-1","offer_id":"o-1","kind":"intro","label":"Skip intro"}"#,
        );
    }

    #[test]
    fn library_filter_types_keep_their_wire_shape() {
        for (value, raw) in [
            (LibraryWatchFilter::All, "all"),
            (LibraryWatchFilter::Unwatched, "unwatched"),
            (LibraryWatchFilter::InProgress, "in_progress"),
        ] {
            assert_eq!(LibraryWatchFilter::parse(raw), Some(value));
            assert_eq!(serde_json::to_value(value).unwrap(), raw);
        }
        for raw in ["", "All", "watched", "in-progress"] {
            assert_eq!(LibraryWatchFilter::parse(raw), None, "{raw}");
        }
        let facets = LibraryFacetsResponse {
            section: "all".into(),
            genres: vec!["Drama".into()],
            tags: vec![],
            sources: vec![LibrarySourceFacet {
                id: "local:nas".into(),
                label: "NAS".into(),
            }],
        };
        let wire = serde_json::json!({
            "section": "all", "genres": ["Drama"], "tags": [],
            "sources": [{"id": "local:nas", "label": "NAS"}],
        });
        assert_eq!(serde_json::to_value(&facets).unwrap(), wire);
        // A later Brain may say more, an earlier one less.
        let sparse = serde_json::from_str(r#"{"section":"tv","studios":["A24"]}"#);
        assert_eq!(
            sparse.ok(),
            Some(LibraryFacetsResponse {
                section: "tv".into(),
                ..Default::default()
            })
        );
    }

    #[test]
    fn canonical_wire_contract_goldens_round_trip() {
        assert_round_trip::<HomeSnapshot>(
            "home.json",
            include_str!("../../../testdata/contract/home.json"),
        );
        assert_round_trip::<FeedPageResponse>(
            "feed.json",
            include_str!("../../../testdata/contract/feed.json"),
        );
        assert_round_trip::<SeriesDetailResponse>(
            "series.json",
            include_str!("../../../testdata/contract/series.json"),
        );
        assert_round_trip::<StreamResolveResponse>(
            "streams.json",
            include_str!("../../../testdata/contract/streams.json"),
        );
        assert_round_trip::<PairingInfo>(
            "pairing.json",
            include_str!("../../../testdata/contract/pairing.json"),
        );
        assert_round_trip::<DeviceTelemetry>(
            "telemetry.json",
            include_str!("../../../testdata/contract/telemetry.json"),
        );
        assert_round_trip::<Vec<RemoteEvent>>(
            "remote_events.json",
            include_str!("../../../testdata/contract/remote_events.json"),
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolveStatus {
    Degraded,
    BrainOffline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    #[default]
    Unknown,
    Healthy,
    Slow,
    Degraded,
    RateLimited,
    AuthFailed,
    Expired,
    QuotaExceeded,
    Unreachable,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RuntimeHealth {
    pub state: HealthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Subscription {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_remaining: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_renews: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_used_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_reset_at: Option<DateTime<Utc>>,
    pub checked_at: DateTime<Utc>,
    pub stale: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderIssue {
    pub provider: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServiceStatus {
    pub provider: String,
    pub kind: String,
    pub runtime_health: RuntimeHealth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<Subscription>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemStatus {
    pub summary: String,
    pub internet: String,
    pub providers: Vec<ServiceStatus>,
}
