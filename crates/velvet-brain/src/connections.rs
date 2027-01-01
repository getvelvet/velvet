//! Wave 3A: the lazy crew/collection graph, Detail connections, full-screen
//! Connection Walls, sub-50 ms local-first recall, and the verified-print
//! ledger behind "4K ready".
//!
//! # Bounded, never a crawl
//!
//! The graph grows only from titles the household touches: a Detail open
//! (or a Tonight lens row) hydrates *that* title's director/creator,
//! composer, cinematographer, studio/network and collection, plus the
//! provider's title count for each of them. Walls read the local graph
//! first and enrich with one cached provider call (a filmography, a
//! collection, a company's newest page); nothing walks outward from there.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use velvet_proto::lenses::{
    CreditEvidence, CreditRole, EvidenceAlias, EvidenceIds, EvidenceTitle, WorkEvidence, WorkRef,
};
use velvet_proto::{
    AdaptivePalette, ConnectionRole, ConnectionWall, EdgeNodeKind, EntityKind, ExternalIds,
    MAX_WORK_CONNECTIONS, MIN_CONNECTION_TITLES, MediaItem, MediaKind, RecallResponse,
    StreamCandidate, StreamResolveRequest, StreamResolveResponse, TitleKind, WorkConnection,
    WorkDomain, WorkRecord, WorkStatus, wall_summary,
};

use crate::BrainState;
use crate::anime::{SingleFlight, enter_single_flight};
use crate::series::{TMDB_IMG, fetch_tmdb_cached};

/// A title's graph is re-read from the provider at most this often.
const GRAPH_TTL_SECS: u64 = 14 * 24 * 3600;
/// Filmographies, collections and company pages.
const PROVIDER_TTL_SECS: u64 = 7 * 24 * 3600;
/// Most a Detail open waits for a cold graph before answering.
pub const GRAPH_WAIT: Duration = Duration::from_secs(4);
/// Most a wall waits for provider enrichment before answering locally.
const ENRICH_WAIT: Duration = Duration::from_secs(5);
/// Works per recall answer.
pub const RECALL_LIMIT: usize = 12;
/// Posters per Connection Wall.
const WALL_LIMIT: usize = 60;
/// A verified print stays "ready" this long after the resolve that saw it.
const PRINT_READY_TTL: Duration = Duration::from_secs(6 * 3600);
const PRINT_LEDGER_CAP: usize = 4096;
pub const PRINT_READY_LABEL: &str = "4K ready";

fn provider_ttl(_: &str) -> u64 {
    PROVIDER_TTL_SECS
}

fn graph_ttl(_: &str) -> u64 {
    GRAPH_TTL_SECS
}

// ---------------------------------------------------------------------------
// Verified-print ledger ("4K ready")
// ---------------------------------------------------------------------------

/// Which (viewer, TV, film) last resolved to a verified, cached 2160p print.
#[derive(Default)]
struct LedgerState {
    devices: HashMap<(String, String), HashMap<String, PrintVerdict>>,
    revision: u64,
    len: usize,
    /// Highest `started_at` among live entries evicted at capacity; any late
    /// in-flight resolve older than or equal to this floor is dropped so
    /// capacity eviction can never break monotonic ordering.
    eviction_floor: Option<Instant>,
}

/// In memory per viewer and device: a restart forgets (the label is conservative),
/// and a later resolve without one clears it. Every verdict carries the
/// moment its resolve *started*, so a slow older resolve that finishes late
/// can never undo a newer one (a stale "ready" over a fresh clear).
#[derive(Default)]
pub struct PrintLedger {
    state: Mutex<LedgerState>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PrintStamp {
    revision: u64,
    first_expiry: Option<Instant>,
}

#[derive(Debug, Clone, Copy)]
struct PrintVerdict {
    /// When the resolve behind this verdict began.
    started_at: Instant,
    ready: bool,
}

impl PrintLedger {
    fn display(device: &str) -> (String, String) {
        (velvet_db::viewer::current(), device.to_owned())
    }

    /// Record one resolve's verdict. `started_at` is taken before the resolve
    /// runs; an answer from a resolve that started before the stored one (or
    /// before the oldest evicted live verdict) is dropped.
    pub fn record(&self, device_id: &str, media_id: &str, ready: bool, started_at: Instant) {
        let display = Self::display(device_id);
        if display.0 == velvet_db::viewer::GUEST {
            return;
        }
        let mut inner = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if inner
            .eviction_floor
            .is_some_and(|floor| started_at <= floor)
        {
            return;
        }
        inner.revision = inner.revision.wrapping_add(1);
        let verdict = PrintVerdict { started_at, ready };
        if let Some(previous) = inner
            .devices
            .get_mut(&display)
            .and_then(|films| films.get_mut(media_id))
        {
            if started_at >= previous.started_at {
                *previous = verdict;
            }
            return;
        }
        if inner.len >= PRINT_LEDGER_CAP {
            let mut len = 0;
            inner.devices.retain(|_, films| {
                films.retain(|_, v| v.started_at.elapsed() < PRINT_READY_TTL);
                len += films.len();
                !films.is_empty()
            });
            inner.len = len;
            if len >= PRINT_LEDGER_CAP
                && let Some((device, film, oldest_started)) = inner
                    .devices
                    .iter()
                    .flat_map(|(device, films)| {
                        films
                            .iter()
                            .map(move |(film, v)| (device, film, v.started_at))
                    })
                    .min_by_key(|&(_, _, started)| started)
                    .map(|(d, f, started)| (d.clone(), f.clone(), started))
            {
                if started_at <= oldest_started {
                    return;
                }
                if let Some(films) = inner.devices.get_mut(&device) {
                    films.remove(&film);
                    if films.is_empty() {
                        inner.devices.remove(&device);
                    }
                }
                inner.len -= 1;
                inner.eviction_floor = Some(
                    inner
                        .eviction_floor
                        .map_or(oldest_started, |f| f.max(oldest_started)),
                );
            }
        }
        if let Some(films) = inner.devices.get_mut(&display) {
            films.insert(media_id.to_string(), verdict);
        } else {
            inner
                .devices
                .insert(display, HashMap::from([(media_id.to_string(), verdict)]));
        }
        inner.len += 1;
    }

    /// Cache identity incorporates both verdict writes and natural expiry.
    pub(crate) fn stamp(&self, device: Option<&str>) -> PrintStamp {
        let Some(device) = device else {
            return PrintStamp::default();
        };
        let inner = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(films) = inner.devices.get(&Self::display(device)) else {
            return PrintStamp::default();
        };
        let now = Instant::now();
        let first_expiry = films
            .values()
            .filter(|v| v.ready)
            .map(|v| v.started_at + PRINT_READY_TTL)
            .filter(|&at| at > now)
            .min();
        PrintStamp {
            revision: inner.revision,
            first_expiry,
        }
    }

    pub fn is_ready(&self, device_id: &str, media_id: &str) -> bool {
        let inner = self.state.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .devices
            .get(&Self::display(device_id))
            .and_then(|films| films.get(media_id))
            .is_some_and(|v| v.ready && v.started_at.elapsed() < PRINT_READY_TTL)
    }

    /// Set `print_ready` on every film this TV holds a verified print for
    /// (and clear any stale value on the rest).
    pub fn apply(&self, device_id: Option<&str>, items: &mut [MediaItem]) {
        if let Some(device) = device_id.filter(|_| !items.is_empty()) {
            let inner = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(films) = inner.devices.get(&Self::display(device)) {
                let now = Instant::now();
                for item in items {
                    let ready = item.kind == MediaKind::Movie
                        && films.get(item.id.as_str()).is_some_and(|v| {
                            v.ready && now.duration_since(v.started_at) < PRINT_READY_TTL
                        });
                    item.print_ready = ready.then(|| PRINT_READY_LABEL.to_string());
                }
                return;
            }
        }
        for item in items {
            item.print_ready = None;
        }
    }
}

/// A cached, unvetoed candidate whose `Why` word reads 2160p with facts
/// behind it, from an ID-keyed provider (title-only scrapers like Nyaa ignore
/// the film year and can return a same-title film). Not enough on its own:
/// the word's height merges a `2160p` file name with the probe, and its
/// verified bit only says *some* facts (container, audio) were read.
pub(crate) fn claims_cached_4k(c: &StreamCandidate) -> bool {
    let why = velvet_ranker::Why(c.why);
    c.cached
        && c.veto == 0
        && why.verified()
        && why.height() == 2160
        && !c.provider.eq_ignore_ascii_case("nyaa")
}

/// The stored probe measured a 2160p picture itself (from its pixel
/// dimensions), not just container or audio facts beside a `2160p` name.
pub fn facts_verify_4k(row: &velvet_db::ReleaseFactsRow) -> bool {
    crate::preflight::resolution_tier(row.width, row.height) >= 2160
}

/// Canonical film identity verified by [`PrintClaim::verify`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedFilm {
    pub title: String,
    pub alt_titles: Vec<String>,
    pub year: Option<u16>,
}

impl VerifiedFilm {
    /// Does the winning candidate match this film's canonical title and year?
    /// Rejects fallback candidates retained when no candidate passed the movie
    /// title/year filter.
    pub fn matches_candidate(&self, candidate: &StreamCandidate) -> bool {
        let mut names =
            std::iter::once(self.title.as_str()).chain(self.alt_titles.iter().map(String::as_str));
        names.any(|name| {
            let tokens = crate::significant_title_tokens(name);
            !tokens.is_empty()
                && crate::movie_candidate_matches_tokens(
                    &tokens,
                    self.year,
                    &candidate.raw_title,
                    candidate.filename.as_deref(),
                )
        })
    }
}

/// "4K ready" only when the resolve's winner (the print the TV would play)
/// is a cached, unvetoed 2160p release from an ID-keyed provider whose title
/// and year match the verified film (when supplied) and whose stored
/// `release_facts` row measured a 2160p picture.
pub async fn verified_cached_4k(
    state: &BrainState,
    response: &StreamResolveResponse,
    film: Option<&VerifiedFilm>,
) -> bool {
    let Some(winner) = response.auto_play.as_ref().filter(|c| claims_cached_4k(c)) else {
        return false;
    };
    if let Some(film) = film
        && !film.matches_candidate(winner)
    {
        return false;
    }
    let Some(hash) = winner.info_hash.as_deref() else {
        return false;
    };
    let key = (
        crate::preflight::normalize_hash(hash),
        crate::preflight::file_key(MediaKind::Movie, winner.file_idx, None, None),
    );
    state
        .db
        .release_facts(std::slice::from_ref(&key))
        .await
        .is_ok_and(|rows| rows.get(&key).is_some_and(facts_verify_4k))
}

/// The film a resolve may record a "4K ready" verdict for. The ledger is
/// keyed by catalog id, so a verdict may only land on the film that was
/// actually scraped: a `movie:<tmdb>` (or native `work:<id>`) request whose
/// every client-named id is that same film. A TMDb id or work id that
/// disagrees, or an IMDb id the brain doesn't know as this film's, would let
/// one request poison another film's badge, so it records nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintClaim {
    media_id: String,
    tmdb: Option<u64>,
    work_id: Option<i64>,
    /// The IMDb id the client named for the scrape, lowercased.
    imdb: Option<String>,
    /// The client-supplied title and year sent to title-based scrapers (e.g. Nyaa).
    title: String,
    year: Option<u16>,
}

impl PrintClaim {
    pub fn for_request(request: &StreamResolveRequest) -> Option<Self> {
        if request.kind != MediaKind::Movie || request.season.is_some() || request.episode.is_some()
        {
            return None;
        }
        let media_id = request.media_id.trim();
        let title = request.title.trim().to_string();
        let client_imdb = request
            .ids
            .imdb
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        if let Some(raw) = media_id.strip_prefix("movie:") {
            let tmdb = digits(raw)?;
            if request.ids.tmdb.is_some_and(|t| t != tmdb) {
                return None;
            }
            return Some(Self {
                media_id: media_id.to_string(),
                tmdb: Some(tmdb),
                work_id: None,
                imdb: client_imdb,
                title,
                year: request.year,
            });
        }
        if let Some(raw) = media_id.strip_prefix("work:") {
            let work = i64::try_from(digits(raw)?).ok()?;
            // A native film scrapes by its own work; ids naming anything else disagree.
            if request.work_id.is_some_and(|w| w != work)
                || request.ids.tmdb.is_some()
                || client_imdb.is_some()
            {
                return None;
            }
            return Some(Self {
                media_id: media_id.to_string(),
                tmdb: None,
                work_id: Some(work),
                imdb: None,
                title,
                year: request.year,
            });
        }
        None
    }

    pub fn media_id(&self) -> &str {
        &self.media_id
    }

    /// Verify that the client's submitted TMDb id, IMDb id, title, and year all
    /// belong to this film, returning its canonical title/year for candidate checks.
    pub async fn verify(&self, state: &Arc<BrainState>) -> Option<VerifiedFilm> {
        if let Some(work_id) = self.work_id {
            let Ok(Some(work)) = state.db.get_work(work_id).await else {
                return None;
            };
            if work.entity_kind != velvet_proto::EntityKind::Movie {
                return None;
            }
            if self.year.is_some_and(|y| work.year != Some(y)) {
                return None;
            }
            let alt_titles: Vec<String> = state
                .db
                .work_titles(work_id)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|t| t.title)
                .collect();
            if !self.title.is_empty() {
                let matched = work
                    .canonical_title
                    .trim()
                    .eq_ignore_ascii_case(&self.title)
                    || alt_titles
                        .iter()
                        .any(|t| t.trim().eq_ignore_ascii_case(&self.title));
                if !matched {
                    return None;
                }
            }
            return Some(VerifiedFilm {
                title: work.canonical_title,
                alt_titles,
                year: work.year,
            });
        }
        let item = match state
            .db
            .get_catalog_item(&self.media_id)
            .await
            .ok()
            .flatten()
        {
            Some(item) => Some(item),
            None => {
                state
                    .hydrate_media_item_ids_first(&self.media_id, MediaKind::Movie, self.tmdb)
                    .await
            }
        };
        let item = item?;
        if item.kind != MediaKind::Movie {
            return None;
        }
        if let Some(tmdb) = self.tmdb
            && item.ids.tmdb != Some(tmdb)
        {
            return None;
        }
        if let Some(imdb) = self.imdb.as_deref() {
            let known = match item.ids.imdb.clone() {
                Some(k) => Some(k),
                None => state
                    .hydrate_media_item_ids_first(&self.media_id, MediaKind::Movie, self.tmdb)
                    .await
                    .and_then(|hydrated| hydrated.ids.imdb),
            };
            if !known.is_some_and(|k| k.trim().eq_ignore_ascii_case(imdb)) {
                return None;
            }
        }
        if self.year.is_some_and(|y| item.year != Some(y)) {
            return None;
        }
        let alt_titles: Vec<String> = match item.work_id {
            Some(wid) => state
                .db
                .work_titles(wid)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|t| t.title)
                .collect(),
            None => Vec::new(),
        };
        if !self.title.is_empty() {
            let matched = item.title.trim().eq_ignore_ascii_case(&self.title)
                || alt_titles
                    .iter()
                    .any(|t| t.trim().eq_ignore_ascii_case(&self.title));
            if !matched {
                return None;
            }
        }
        Some(VerifiedFilm {
            title: item.title,
            alt_titles,
            year: item.year,
        })
    }

    pub async fn agrees(&self, state: &Arc<BrainState>) -> bool {
        self.verify(state).await.is_some()
    }
}

fn digits(raw: &str) -> Option<u64> {
    if raw.is_empty() || raw.len() > 20 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok().filter(|id| *id > 0)
}

/// Does a wall request's `(kind, id, role)` name one coherent node?
/// `person` takes `tmdb:person:<n>` or `anilist:staff:<n>` (also written
/// `al:staff:<n>`) with a person role; `studio` takes `tmdb:company:<n>`,
/// `tmdb:network:<n>` or `anilist:studio:<n>` (`al:studio:<n>`) with
/// `produced_by`; `collection` takes `tmdb:collection:<n>` with
/// `in_collection`; `work` takes `tmdb:movie:<n>`, `tmdb:tv:<n>` or
/// `anilist:media:<n>` and only with `similar_to` ("More like this").
/// Anything else is refused before a provider is asked or a graph row is
/// written.
pub fn wall_node_agrees(kind: EdgeNodeKind, id: &str, role: Option<ConnectionRole>) -> bool {
    if kind == EdgeNodeKind::Work {
        return role == Some(ConnectionRole::SimilarTo)
            && SimilarOrigin::from_node_id(id).is_some();
    }
    let prefixes: &[&str] = match kind {
        EdgeNodeKind::Person => &["tmdb:person:", "anilist:staff:", "al:staff:"],
        EdgeNodeKind::Studio => &[
            "tmdb:company:",
            "tmdb:network:",
            "anilist:studio:",
            "al:studio:",
        ],
        EdgeNodeKind::Collection => &["tmdb:collection:"],
        EdgeNodeKind::Work => unreachable!("handled above"),
    };
    let shaped = prefixes
        .iter()
        .any(|p| id.strip_prefix(p).and_then(digits).is_some());
    shaped && role.is_none_or(|r| r.node_kind() == kind)
}

// ---------------------------------------------------------------------------
// TMDb payloads (only the fields the graph reads)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Named {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Default, Deserialize)]
struct CrewMember {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    job: String,
}

#[derive(Debug, Default, Deserialize)]
struct Credits {
    #[serde(default)]
    crew: Vec<CrewMember>,
}

#[derive(Debug, Default, Deserialize)]
struct AggregateJob {
    #[serde(default)]
    job: String,
    #[serde(default)]
    episode_count: u32,
}

#[derive(Debug, Default, Deserialize)]
struct AggregateCrew {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    jobs: Vec<AggregateJob>,
}

#[derive(Debug, Default, Deserialize)]
struct AggregateCredits {
    #[serde(default)]
    crew: Vec<AggregateCrew>,
}

#[derive(Debug, Default, Deserialize)]
struct ExternalIdsPayload {
    #[serde(default)]
    imdb_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct MovieGraph {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    original_title: String,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub runtime: Option<u16>,
    #[serde(default)]
    imdb_id: Option<String>,
    #[serde(default)]
    pub original_language: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default)]
    pub poster_path: Option<String>,
    #[serde(default)]
    pub backdrop_path: Option<String>,
    #[serde(default)]
    pub genres: Vec<Named>,
    #[serde(default)]
    pub vote_average: Option<f32>,
    #[serde(default)]
    production_companies: Vec<Named>,
    #[serde(default)]
    belongs_to_collection: Option<Named>,
    #[serde(default)]
    credits: Credits,
}

impl MovieGraph {
    /// First credited director's name.
    pub fn director(&self) -> Option<String> {
        self.credits
            .crew
            .iter()
            .find(|c| c.job == "Director" && !c.name.trim().is_empty())
            .map(|c| c.name.clone())
    }

    pub fn year(&self) -> Option<u16> {
        year_of(self.release_date.as_deref())
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct TvGraph {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    original_name: String,
    #[serde(default)]
    pub first_air_date: Option<String>,
    #[serde(default)]
    pub last_air_date: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub number_of_episodes: Option<u32>,
    #[serde(default)]
    pub number_of_seasons: Option<u32>,
    #[serde(default)]
    pub episode_run_time: Vec<u16>,
    #[serde(default)]
    pub original_language: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default)]
    pub poster_path: Option<String>,
    #[serde(default)]
    pub backdrop_path: Option<String>,
    #[serde(default)]
    pub genres: Vec<Named>,
    #[serde(default)]
    pub vote_average: Option<f32>,
    #[serde(default)]
    created_by: Vec<Named>,
    #[serde(default)]
    networks: Vec<Named>,
    #[serde(default)]
    aggregate_credits: AggregateCredits,
    #[serde(default)]
    external_ids: ExternalIdsPayload,
}

impl TvGraph {
    pub fn ended(&self) -> bool {
        matches!(self.status.as_deref(), Some("Ended" | "Canceled"))
    }

    pub fn year(&self) -> Option<u16> {
        year_of(self.first_air_date.as_deref())
    }

    pub fn finished_year(&self) -> Option<u16> {
        if self.ended() {
            year_of(self.last_air_date.as_deref())
        } else {
            None
        }
    }
}

/// One row of a filmography, collection or discover page.
#[derive(Debug, Default, Clone, Deserialize)]
struct ProviderEntry {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    vote_average: Option<f32>,
    #[serde(default)]
    vote_count: Option<u32>,
    #[serde(default)]
    original_language: Option<String>,
    #[serde(default)]
    genre_ids: Vec<u32>,
    #[serde(default)]
    job: Option<String>,
}

impl ProviderEntry {
    fn date(&self) -> Option<&str> {
        self.release_date
            .as_deref()
            .or(self.first_air_date.as_deref())
            .filter(|d| d.len() >= 4)
    }

    fn display_title(&self) -> &str {
        self.title
            .as_deref()
            .or(self.name.as_deref())
            .unwrap_or_default()
    }
}

#[derive(Debug, Default, Deserialize)]
struct CombinedCredits {
    #[serde(default)]
    crew: Vec<ProviderEntry>,
}

#[derive(Debug, Default, Deserialize)]
struct CollectionPayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    parts: Vec<ProviderEntry>,
}

#[derive(Debug, Default, Deserialize)]
struct DiscoverPage {
    #[serde(default)]
    results: Vec<ProviderEntry>,
    #[serde(default)]
    total_results: u32,
}

fn year_of(date: Option<&str>) -> Option<u16> {
    date.and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())
}

fn tmdb_image(size: &str, path: Option<&str>) -> Option<String> {
    path.filter(|p| p.starts_with('/'))
        .map(|p| format!("{TMDB_IMG}/{size}{p}"))
}

fn today() -> String {
    Utc::now().date_naive().format("%Y-%m-%d").to_string()
}

/// TMDb names collections "Dune Collection"; the strip reads "PART OF Dune".
fn collection_display_name(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_suffix(" Collection")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(trimmed)
        .to_string()
}

/// Provider jobs that map onto a person role.
fn role_jobs(role: ConnectionRole) -> &'static [&'static str] {
    match role {
        ConnectionRole::DirectedBy => &["Director"],
        ConnectionRole::CreatedBy => &["Creator"],
        ConnectionRole::ScoredBy => &["Original Music Composer", "Music", "Composer"],
        ConnectionRole::ShotBy => &["Director of Photography"],
        ConnectionRole::ProducedBy | ConnectionRole::InCollection | ConnectionRole::SimilarTo => {
            &[]
        }
    }
}

// ---------------------------------------------------------------------------
// Graph hydration
// ---------------------------------------------------------------------------

pub(crate) async fn fetch_movie_graph(state: &BrainState, tmdb_id: u64) -> Option<MovieGraph> {
    let body = fetch_tmdb_cached(
        state,
        &format!("tmdb:graph:movie:{tmdb_id}"),
        &format!("/movie/{tmdb_id}"),
        &[("append_to_response", "credits")],
        graph_ttl,
    )
    .await
    .map_err(|err| tracing::debug!(tmdb_id, error = %err, "movie graph fetch failed"))
    .ok()?;
    serde_json::from_str(&body).ok()
}

pub(crate) async fn fetch_tv_graph(state: &BrainState, tmdb_id: u64) -> Option<TvGraph> {
    let body = fetch_tmdb_cached(
        state,
        &format!("tmdb:graph:tv:{tmdb_id}"),
        &format!("/tv/{tmdb_id}"),
        &[("append_to_response", "aggregate_credits,external_ids")],
        graph_ttl,
    )
    .await
    .map_err(|err| tracing::debug!(tmdb_id, error = %err, "tv graph fetch failed"))
    .ok()?;
    serde_json::from_str(&body).ok()
}

fn movie_ref(tmdb_id: u64) -> WorkRef {
    tmdb_ref("movie", tmdb_id, EntityKind::Movie)
}

fn tmdb_ref(kind: &str, tmdb_id: u64, entity: EntityKind) -> WorkRef {
    WorkRef {
        primary: EvidenceAlias {
            namespace: "tmdb".into(),
            kind: kind.into(),
            id: tmdb_id.to_string(),
            span: None,
            confidence: 1.0,
        },
        corroborating: EvidenceIds::default(),
        kind: Some(entity),
    }
}

fn credit(
    subject: &WorkRef,
    role: CreditRole,
    entity: String,
    name: &str,
    ordinal: u32,
) -> CreditEvidence {
    CreditEvidence {
        subject: subject.clone(),
        role,
        entity_id: entity,
        name: name.trim().to_string(),
        character: None,
        ordinal: Some(ordinal),
    }
}

/// The high-signal nodes a hydration touched, for provider counts.
#[derive(Debug, Clone, PartialEq)]
struct Touched {
    role: ConnectionRole,
    kind: EdgeNodeKind,
    id: String,
    name: String,
}

fn movie_evidence(g: &MovieGraph) -> (WorkEvidence, Vec<CreditEvidence>, Vec<Touched>) {
    let subject = movie_ref(g.id);
    let mut credits = Vec::new();
    let mut touched = Vec::new();
    let mut push = |role: ConnectionRole,
                    credit_role: CreditRole,
                    kind: EdgeNodeKind,
                    id: String,
                    name: &str,
                    ordinal: u32| {
        if name.trim().is_empty() {
            return;
        }
        credits.push(credit(&subject, credit_role, id.clone(), name, ordinal));
        touched.push(Touched {
            role,
            kind,
            id,
            name: name.trim().to_string(),
        });
    };
    for (i, d) in g
        .credits
        .crew
        .iter()
        .filter(|c| c.job == "Director")
        .take(2)
        .enumerate()
    {
        push(
            ConnectionRole::DirectedBy,
            CreditRole::Director,
            EdgeNodeKind::Person,
            format!("tmdb:person:{}", d.id),
            &d.name,
            i as u32,
        );
    }
    let composer = role_jobs(ConnectionRole::ScoredBy)
        .iter()
        .find_map(|job| g.credits.crew.iter().find(|c| c.job == *job));
    if let Some(c) = composer {
        push(
            ConnectionRole::ScoredBy,
            CreditRole::Composer,
            EdgeNodeKind::Person,
            format!("tmdb:person:{}", c.id),
            &c.name,
            0,
        );
    }
    if let Some(c) = g
        .credits
        .crew
        .iter()
        .find(|c| c.job == "Director of Photography")
    {
        push(
            ConnectionRole::ShotBy,
            CreditRole::Cinematographer,
            EdgeNodeKind::Person,
            format!("tmdb:person:{}", c.id),
            &c.name,
            0,
        );
    }
    if let Some(studio) = g.production_companies.first() {
        push(
            ConnectionRole::ProducedBy,
            CreditRole::Studio,
            EdgeNodeKind::Studio,
            format!("tmdb:company:{}", studio.id),
            &studio.name,
            0,
        );
    }
    if let Some(col) = g.belongs_to_collection.as_ref().filter(|c| c.id > 0) {
        let name = collection_display_name(&col.name);
        push(
            ConnectionRole::InCollection,
            CreditRole::Collection,
            EdgeNodeKind::Collection,
            format!("tmdb:collection:{}", col.id),
            &name,
            0,
        );
    }
    let mut titles = Vec::new();
    if !g.original_title.trim().is_empty() && g.original_title != g.title {
        titles.push(EvidenceTitle {
            kind: TitleKind::Native,
            lang: g.original_language.clone(),
            title: g.original_title.clone(),
        });
    }
    let work = WorkEvidence {
        ids: EvidenceIds {
            tmdb: Some(g.id),
            imdb: g.imdb_id.clone().filter(|s| s.starts_with("tt")),
            ..Default::default()
        },
        kind: EntityKind::Movie,
        domain: WorkDomain::Movie,
        title: g.title.clone(),
        titles,
        year: g.year(),
        runtime_mins: g.runtime.filter(|r| *r > 0),
        episode_count: None,
        status: g
            .release_date
            .as_deref()
            .is_some_and(|d| d <= today().as_str())
            .then_some(WorkStatus::Finished),
        season: None,
        season_year: None,
        next_airing_at: None,
        next_airing_episode: None,
        original_language: g.original_language.clone(),
        overview: g.overview.clone().filter(|o| !o.trim().is_empty()),
        genres: g.genres.iter().map(|n| n.name.clone()).collect(),
        tags: vec![],
        poster_url: tmdb_image("w500", g.poster_path.as_deref()),
        backdrop_url: tmdb_image("w1280", g.backdrop_path.as_deref()),
        aliases: vec![],
        rating: None,
        confidence: 1.0,
    };
    (work, credits, touched)
}

fn tv_evidence(g: &TvGraph) -> (WorkEvidence, Vec<CreditEvidence>, Vec<Touched>) {
    let subject = tmdb_ref("tv", g.id, EntityKind::Series);
    let mut credits = Vec::new();
    let mut touched = Vec::new();
    let mut push = |role: ConnectionRole,
                    credit_role: CreditRole,
                    kind: EdgeNodeKind,
                    id: String,
                    name: &str,
                    ordinal: u32| {
        if name.trim().is_empty() {
            return;
        }
        credits.push(credit(&subject, credit_role, id.clone(), name, ordinal));
        touched.push(Touched {
            role,
            kind,
            id,
            name: name.trim().to_string(),
        });
    };
    for (i, c) in g.created_by.iter().filter(|c| c.id > 0).take(2).enumerate() {
        push(
            ConnectionRole::CreatedBy,
            CreditRole::Creator,
            EdgeNodeKind::Person,
            format!("tmdb:person:{}", c.id),
            &c.name,
            i as u32,
        );
    }
    // The composer credited on the most episodes.
    let composer = g
        .aggregate_credits
        .crew
        .iter()
        .filter_map(|c| {
            let eps: u32 = c
                .jobs
                .iter()
                .filter(|j| role_jobs(ConnectionRole::ScoredBy).contains(&j.job.as_str()))
                .map(|j| j.episode_count)
                .sum();
            (eps > 0).then_some((eps, c))
        })
        .max_by_key(|(eps, c)| (*eps, std::cmp::Reverse(c.id)));
    if let Some((_, c)) = composer {
        push(
            ConnectionRole::ScoredBy,
            CreditRole::Composer,
            EdgeNodeKind::Person,
            format!("tmdb:person:{}", c.id),
            &c.name,
            0,
        );
    }
    if let Some(network) = g.networks.first().filter(|n| n.id > 0) {
        push(
            ConnectionRole::ProducedBy,
            CreditRole::Studio,
            EdgeNodeKind::Studio,
            format!("tmdb:network:{}", network.id),
            &network.name,
            0,
        );
    }
    let mut titles = Vec::new();
    if !g.original_name.trim().is_empty() && g.original_name != g.name {
        titles.push(EvidenceTitle {
            kind: TitleKind::Native,
            lang: g.original_language.clone(),
            title: g.original_name.clone(),
        });
    }
    let status = match g.status.as_deref() {
        Some("Ended") => Some(WorkStatus::Finished),
        Some("Canceled") => Some(WorkStatus::Cancelled),
        Some("Returning Series") => Some(WorkStatus::Releasing),
        Some("In Production" | "Planned" | "Pilot") => Some(WorkStatus::Upcoming),
        _ => None,
    };
    let work = WorkEvidence {
        ids: EvidenceIds {
            tmdb: Some(g.id),
            imdb: g
                .external_ids
                .imdb_id
                .clone()
                .filter(|s| s.starts_with("tt")),
            ..Default::default()
        },
        kind: EntityKind::Series,
        domain: WorkDomain::Tv,
        title: g.name.clone(),
        titles,
        year: g.year(),
        runtime_mins: g.episode_run_time.first().copied().filter(|r| *r > 0),
        episode_count: g.number_of_episodes.filter(|n| *n > 0),
        status,
        season: None,
        season_year: None,
        next_airing_at: None,
        next_airing_episode: None,
        original_language: g.original_language.clone(),
        overview: g.overview.clone().filter(|o| !o.trim().is_empty()),
        genres: g.genres.iter().map(|n| n.name.clone()).collect(),
        tags: vec![],
        poster_url: tmdb_image("w500", g.poster_path.as_deref()),
        backdrop_url: tmdb_image("w1280", g.backdrop_path.as_deref()),
        aliases: vec![],
        rating: None,
        confidence: 1.0,
    };
    (work, credits, touched)
}

/// Import one TMDb title's work + high-signal credits. A TMDb show that is
/// already an anime work (crosswalk) only gains credits: its AniList
/// identity, titles and art stay authoritative.
async fn import_tmdb_graph(
    state: &BrainState,
    kind: &str,
    tmdb_id: u64,
    work: WorkEvidence,
    credits: &[CreditEvidence],
) -> Option<i64> {
    let existing = state
        .db
        .resolve_work_id("tmdb", kind, &tmdb_id.to_string(), None)
        .await
        .ok()
        .flatten();
    let keep_work = match existing {
        Some(wid) => !matches!(
            state.db.get_work(wid).await.ok().flatten(),
            Some(w) if w.domain == WorkDomain::Anime
        ),
        None => true,
    };
    let works = if keep_work { vec![work] } else { Vec::new() };
    if let Err(err) = crate::lenses::import_evidence_page(state, "tmdb", &works, credits, &[]).await
    {
        tracing::debug!(tmdb_id, error = %err, "tmdb graph import failed");
    }
    state
        .db
        .resolve_work_id("tmdb", kind, &tmdb_id.to_string(), None)
        .await
        .ok()
        .flatten()
}

/// The provider's title count for one node and role.
async fn provider_title_count(state: &BrainState, t: &Touched) -> Option<u32> {
    let (ns, rest) = t.id.split_once(':')?;
    if ns != "tmdb" {
        return None;
    }
    let (kind, raw) = rest.split_once(':')?;
    let id: u64 = raw.parse().ok()?;
    match kind {
        "person" => {
            let credits = person_credits(state, id).await?;
            Some(released_person_entries(&credits, t.role).len() as u32)
        }
        "collection" => Some(collection(state, id).await?.parts.len() as u32),
        "company" | "network" => Some(company_page(state, kind, id, 1).await?.total_results),
        _ => None,
    }
}

async fn person_credits(state: &BrainState, person: u64) -> Option<CombinedCredits> {
    let body = fetch_tmdb_cached(
        state,
        &format!("tmdb:person:credits:{person}"),
        &format!("/person/{person}/combined_credits"),
        &[],
        provider_ttl,
    )
    .await
    .ok()?;
    serde_json::from_str(&body).ok()
}

async fn collection(state: &BrainState, id: u64) -> Option<CollectionPayload> {
    let body = fetch_tmdb_cached(
        state,
        &format!("tmdb:collection:{id}"),
        &format!("/collection/{id}"),
        &[],
        provider_ttl,
    )
    .await
    .ok()?;
    serde_json::from_str(&body).ok()
}

/// A company's (movies) or network's (series) newest released titles.
async fn company_page(state: &BrainState, kind: &str, id: u64, page: u32) -> Option<DiscoverPage> {
    let id_s = id.to_string();
    let page_s = page.to_string();
    let today = today();
    let (path, query): (&str, Vec<(&str, &str)>) = if kind == "network" {
        (
            "/discover/tv",
            vec![
                ("with_networks", id_s.as_str()),
                ("sort_by", "first_air_date.desc"),
                ("first_air_date.lte", today.as_str()),
                ("page", page_s.as_str()),
            ],
        )
    } else {
        (
            "/discover/movie",
            vec![
                ("with_companies", id_s.as_str()),
                ("sort_by", "primary_release_date.desc"),
                ("primary_release_date.lte", today.as_str()),
                ("page", page_s.as_str()),
            ],
        )
    };
    let body = fetch_tmdb_cached(
        state,
        &format!("tmdb:{kind}:discover:{id}:{page}"),
        path,
        &query,
        provider_ttl,
    )
    .await
    .ok()?;
    serde_json::from_str(&body).ok()
}

/// A person's released credits in one role (an announced film has no
/// print yet): what a wall shows and what the strip counts.
fn released_person_entries(credits: &CombinedCredits, role: ConnectionRole) -> Vec<ProviderEntry> {
    let today = today();
    person_entries(credits, role)
        .into_iter()
        .filter(|e| e.date().is_some_and(|d| d <= today.as_str()))
        .collect()
}

/// A person's credits in one role, de-duplicated by title.
fn person_entries(credits: &CombinedCredits, role: ConnectionRole) -> Vec<ProviderEntry> {
    let jobs = role_jobs(role);
    let mut seen = HashSet::new();
    credits
        .crew
        .iter()
        .filter(|e| e.job.as_deref().is_some_and(|j| jobs.contains(&j)))
        .filter(|e| seen.insert((e.media_type.clone(), e.id)))
        .cloned()
        .collect()
}

/// Ensure a viewed title's work and high-signal graph exist (bounded to this
/// title and its ≤ 5 connections). Returns the work id. Single-flight per
/// title; a fresh marker answers from the database alone.
pub async fn ensure_work_graph(state: &Arc<BrainState>, media_id: &str) -> Option<i64> {
    // "More like this" warms beside the graph (its own job and cache).
    spawn_similar_warm(state, media_id);
    let marker = format!("graph:v1:{media_id}");
    if let Ok(Some((_, updated_at))) = state.db.kv_get_with_updated_at(&marker).await
        && velvet_db::is_fresh(updated_at, Utc::now(), GRAPH_TTL_SECS)
    {
        return work_for_media(state, media_id).await;
    }
    let _guard = match enter_single_flight(state, &marker) {
        SingleFlight::Leader(g) => g,
        SingleFlight::Follower(waiter) => {
            let _ = tokio::time::timeout(GRAPH_WAIT, waiter).await;
            return work_for_media(state, media_id).await;
        }
    };
    let (prefix, raw) = media_id.split_once(':').unwrap_or(("", media_id));
    let tmdb_id = raw.parse::<u64>().ok().filter(|n| *n > 0);
    let (work_id, touched) = match (prefix, tmdb_id) {
        ("movie", Some(id)) => match fetch_movie_graph(state, id).await {
            Some(g) => {
                let (work, credits, touched) = movie_evidence(&g);
                (
                    import_tmdb_graph(state, "movie", id, work, &credits).await,
                    touched,
                )
            }
            None => (None, Vec::new()),
        },
        ("series" | "tv" | "show", Some(id)) => match fetch_tv_graph(state, id).await {
            Some(g) => {
                let (work, credits, touched) = tv_evidence(&g);
                (
                    import_tmdb_graph(state, "tv", id, work, &credits).await,
                    touched,
                )
            }
            None => (None, Vec::new()),
        },
        // Anime (TMDb anime ids, `al:` and `work:`) hydrates through AniList,
        // whose credit evidence already carries director/composer/studio.
        _ => (
            crate::anime::resolve_media_to_work_id(state, media_id)
                .await
                .ok(),
            Vec::new(),
        ),
    };
    // Provider counts so a fresh title's strip is not thinned to nothing.
    let counts = futures::stream::iter(touched.into_iter().filter(|t| t.role.slot().is_some()))
        .map(|t| async move {
            let n = provider_title_count(state, &t).await;
            (t, n)
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    for (t, n) in counts {
        if let Some(n) = n {
            let _ = state
                .db
                .set_entity_provider_titles(t.kind, &t.id, &t.name, n)
                .await;
        }
    }
    if work_id.is_some() {
        let _ = state.db.kv_set(&marker, "1").await;
    }
    work_id
}

async fn work_for_media(state: &BrainState, media_id: &str) -> Option<i64> {
    if let Some(wid) = crate::parse_work_id(media_id) {
        return Some(wid);
    }
    if let Some(al) = crate::parse_anilist_id(media_id) {
        return state
            .db
            .resolve_work_id("anilist", "anime", &al.to_string(), None)
            .await
            .ok()
            .flatten();
    }
    state
        .db
        .resolve_legacy_media_id(media_id)
        .await
        .ok()
        .flatten()
}

/// The Detail Connection Strip for a media id, hydrating a cold graph for
/// at most [`GRAPH_WAIT`].
pub async fn media_connections(state: &Arc<BrainState>, media_id: &str) -> Vec<WorkConnection> {
    let work_id = match tokio::time::timeout(GRAPH_WAIT, ensure_work_graph(state, media_id)).await {
        Ok(found) => found,
        Err(_) => {
            // Keep hydrating in the background; answer with what exists.
            let job = format!("graph-bg:{media_id}");
            if let Some(job_guard) = state.try_begin_job(&job) {
                let bg = state.clone();
                let id = media_id.to_string();
                tokio::spawn(async move {
                    let _job_guard = job_guard;
                    let _ = ensure_work_graph(&bg, &id).await;
                });
            }
            work_for_media(state, media_id).await
        }
    };
    let mut connections = match work_id {
        Some(wid) => state.db.work_connections(wid).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let mut chip = similar_chip(state, media_id, None).await;
    if chip.is_none()
        && let Some(origin) = similar_origin_for_media(state, media_id).await
    {
        let _ = tokio::time::timeout(
            Duration::from_millis(1500),
            fetch_similar_origin(state, origin, false),
        )
        .await;
        chip = similar_chip(state, media_id, None).await;
    }
    append_similar(&mut connections, chip);
    connections
}

/// Connections already in the graph (no provider calls), plus a background
/// hydration when the title's graph is cold. For detail payloads.
pub async fn attach_known_connections(state: &Arc<BrainState>, item: &mut MediaItem) {
    if let Some(wid) = work_for_media(state, &item.id).await.or(item.work_id) {
        item.connections = state.db.work_connections(wid).await.unwrap_or_default();
    }
    let chip = similar_chip(state, &item.id, Some(&item.title)).await;
    append_similar(&mut item.connections, chip);
    let job = format!("graph-bg:{}", item.id);
    if let Some(job_guard) = state.try_begin_job(&job) {
        let bg = state.clone();
        let id = item.id.clone();
        tokio::spawn(async move {
            let _job_guard = job_guard;
            let _ = ensure_work_graph(&bg, &id).await;
        });
    }
}

// ---------------------------------------------------------------------------
// Cards from works (database only: the recall hot path)
// ---------------------------------------------------------------------------

pub(crate) fn bare_item(id: String, kind: MediaKind, title: String) -> MediaItem {
    MediaItem {
        id,
        ids: ExternalIds::default(),
        kind,
        title,
        year: None,
        premiered: None,
        overview: String::new(),
        rating: None,
        rating_source: None,
        mdblist_score: None,
        runtime_mins: None,
        certification: None,
        director: None,
        genres: Vec::new(),
        poster_path: None,
        landscape_path: None,
        backdrop_path: None,
        clearlogo_path: None,
        trailer_youtube_key: None,
        original_language: None,
        palette: AdaptivePalette::default(),
        progress: None,
        up_next: None,
        work_id: None,
        airing: None,
        poster_has_title: true,
        backdrop_is_composed: false,
        connections: Vec::new(),
        run: None,
        print_ready: None,
        owned: None,
        ended: None,
        saved: false,
        watched: false,
    }
}

/// Does this work play as a single title (the legacy movie shape)? A
/// wrestling premium live event (`EntityKind::Special` in the wrestling
/// domain) is a one-off card: projecting it as a series would hand the TV a
/// broken `work:<id>` season list.
pub(crate) fn plays_as_movie(work: &WorkRecord) -> bool {
    work.entity_kind == EntityKind::Movie
        || (work.domain == WorkDomain::Wrestling && work.entity_kind == EntityKind::Special)
}

/// Legacy media ids a work answers to, most specific first.
fn media_ids_for(
    work: &WorkRecord,
    aliases: &[velvet_proto::EntityAlias],
) -> Vec<(String, MediaKind, Option<u64>)> {
    let confirmed = |ns: &str, kind: &str| {
        aliases
            .iter()
            .filter(|a| {
                a.namespace == ns
                    && a.entity_kind == kind
                    && a.state == velvet_proto::AliasState::Confirmed
                    && a.span.is_none()
            })
            .find_map(|a| a.external_id.parse::<u64>().ok())
    };
    // The work that keeps the history of a local-only show goes by the show's id.
    if let Some(show) = aliases
        .iter()
        .filter(|a| a.namespace == "legacy")
        .find_map(|a| a.external_id.strip_prefix("show:"))
        .filter(|id| velvet_db::local::valid_local_show_id(id))
    {
        return vec![
            (format!("series:{show}"), MediaKind::Series, None),
            (format!("anime:{show}"), MediaKind::Anime, None),
        ];
    }
    let mut out = Vec::new();
    if work.domain == WorkDomain::Anime {
        if let Some(t) = confirmed("tmdb", "tv") {
            out.push((format!("anime:{t}"), MediaKind::Anime, Some(t)));
        }
        if let Some(al) = confirmed("anilist", "anime") {
            out.push((format!("al:{al}"), MediaKind::Anime, None));
        }
        if work.entity_kind == EntityKind::Movie
            && let Some(t) = confirmed("tmdb", "movie")
        {
            out.push((format!("movie:{t}"), MediaKind::Movie, Some(t)));
        }
    } else if plays_as_movie(work) {
        if let Some(t) = confirmed("tmdb", "movie") {
            out.push((format!("movie:{t}"), MediaKind::Movie, Some(t)));
        }
    } else if let Some(t) = confirmed("tmdb", "tv") {
        out.push((format!("series:{t}"), MediaKind::Series, Some(t)));
    }
    out
}

/// TV cards for works, reading only the database: the catalog copy when
/// one exists (art paths, palette), else a card built from the work.
pub async fn works_to_media_items(state: &Arc<BrainState>, works: &[WorkRecord]) -> Vec<MediaItem> {
    let mut out = Vec::with_capacity(works.len());
    let mut fresh = Vec::new();
    let work_ids: Vec<_> = works.iter().map(|work| work.work_id).collect();
    let aliases = state.db.get_aliases_for_works(&work_ids).await;
    let mut media_ids = Vec::with_capacity(works.len());
    for work in works {
        let ids = match &aliases {
            Ok(aliases) => {
                media_ids_for(work, aliases.get(&work.work_id).map_or(&[], Vec::as_slice))
            }
            Err(_) => {
                let aliases = state
                    .db
                    .get_aliases_for_work(work.work_id)
                    .await
                    .unwrap_or_default();
                media_ids_for(work, &aliases)
            }
        };
        media_ids.push(ids);
    }
    let catalog_ids: Vec<_> = media_ids
        .iter()
        .flatten()
        .map(|(id, _, _)| id.as_str())
        .collect();
    let catalog = state.db.get_catalog_items(&catalog_ids).await;
    for (work, ids) in works.iter().zip(media_ids) {
        let found = match &catalog {
            Ok(catalog) => ids.iter().find_map(|(id, _, _)| catalog.get(id).cloned()),
            Err(_) => {
                let mut found = None;
                for (id, _, _) in &ids {
                    if let Ok(Some(item)) = state.db.get_catalog_item(id).await {
                        found = Some(item);
                        break;
                    }
                }
                found
            }
        };
        if let Some(mut item) = found {
            item.work_id = Some(work.work_id);
            if work.domain == WorkDomain::Wrestling {
                crate::wrestling::tag_genre(&mut item);
            }
            out.push(item);
            continue;
        }
        // Only its folder can show a local-only show, and that is gone.
        if ids
            .iter()
            .any(|(id, _, _)| velvet_db::local::parse_local_show_id(id).is_some())
        {
            continue;
        }
        if work.domain == WorkDomain::Anime {
            out.push(crate::anime::work_to_media_item(state, work, None).await);
            continue;
        }
        let (id, kind, tmdb) = ids.into_iter().next().unwrap_or_else(|| {
            let kind = if plays_as_movie(work) {
                MediaKind::Movie
            } else {
                MediaKind::Series
            };
            (format!("work:{}", work.work_id), kind, None)
        });
        let mut item = bare_item(id, kind, work.canonical_title.clone());
        item.ids.tmdb = tmdb;
        item.year = work.year;
        item.runtime_mins = work.runtime_mins;
        item.overview = work.overview.clone().unwrap_or_default();
        item.original_language = work.original_lang.clone();
        item.poster_path = work.poster_url.clone();
        item.backdrop_path = work.backdrop_url.clone();
        item.landscape_path = work.backdrop_url.clone();
        item.work_id = Some(work.work_id);
        if work.domain == WorkDomain::Wrestling {
            // The marker survives the catalog upsert below, so a cached card
            // is still recognized (and hidden) after the section turns off.
            crate::wrestling::tag_genre(&mut item);
        }
        fresh.push(out.len());
        out.push(item);
    }
    if !fresh.is_empty() {
        let raw: Vec<MediaItem> = fresh.iter().map(|&i| out[i].clone()).collect();
        let deferred = state.defer_catalog_items(raw).await;
        for (slot, item) in fresh.into_iter().zip(deferred) {
            out[slot] = item;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Recall
// ---------------------------------------------------------------------------

/// `GET /api/v1/recall?q=`: works and Entity Hops from the local graph only.
pub async fn recall(state: &Arc<BrainState>, query: &str, device: Option<&str>) -> RecallResponse {
    let started = Instant::now();
    let query = query.trim();
    let hits = match state.db.recall(query, RECALL_LIMIT).await {
        Ok(hits) => hits,
        Err(err) => {
            tracing::debug!(error = %err, "local recall failed");
            Default::default()
        }
    };
    let wrestling = state.wrestling_enabled();
    let works: Vec<WorkRecord> = hits
        .works
        .into_iter()
        .map(|w| w.work)
        .filter(|w| crate::wrestling::work_visible(w, wrestling))
        .collect();
    let mut items = works_to_media_items(state, &works).await;
    let mut seen = HashSet::new();
    items.retain(|i| seen.insert(i.id.clone()));
    // Works were filtered by domain above; wrestling-domain cards also carry the genre marker.
    crate::wrestling::retain_visible(&mut items, wrestling);
    let mut entities = hits.entities;
    if !wrestling {
        entities.retain(|hop| !crate::wrestling::is_promotion_entity(hop));
    }
    let _ = state.db.attach_latest_progress(&mut items).await;
    crate::series::stamp_title_watched(state, &mut items);
    state.prints.apply(device, &mut items);
    RecallResponse {
        query: query.to_string(),
        works: items,
        entities,
        elapsed_us: started.elapsed().as_micros() as u64,
    }
}

// ---------------------------------------------------------------------------
// Connection Walls
// ---------------------------------------------------------------------------

fn entry_item(e: &ProviderEntry) -> Option<MediaItem> {
    if e.id == 0 || e.display_title().trim().is_empty() {
        return None;
    }
    let is_tv = match e.media_type.as_deref() {
        Some("tv") => true,
        Some("movie") => false,
        _ => e.release_date.is_none() && e.first_air_date.is_some(),
    };
    let anime = is_tv && e.original_language.as_deref() == Some("ja") && e.genre_ids.contains(&16);
    let (id, kind) = if !is_tv {
        (format!("movie:{}", e.id), MediaKind::Movie)
    } else if anime {
        (format!("anime:{}", e.id), MediaKind::Anime)
    } else {
        (format!("series:{}", e.id), MediaKind::Series)
    };
    let mut item = bare_item(id, kind, e.display_title().trim().to_string());
    item.ids.tmdb = Some(e.id);
    item.year = year_of(e.date());
    item.premiered = e.date().map(str::to_string);
    item.overview = e.overview.clone().unwrap_or_default();
    item.rating = e.vote_average.filter(|v| *v > 0.0);
    if anime {
        // The fallback for an anime AniList does not list has to be TMDb's.
        item.rating_source = item.rating.map(|_| velvet_proto::RatingSource::Tmdb);
    }
    item.original_language = e.original_language.clone();
    item.poster_path = tmdb_image("w500", e.poster_path.as_deref());
    item.backdrop_path = tmdb_image("w1280", e.backdrop_path.as_deref());
    item.landscape_path = item.backdrop_path.clone();
    Some(item)
}

/// Provider rows for a node: a filmography, a collection in release order,
/// or a company's/network's newest page. `None` when the provider has no
/// enrichment for this node (AniList staff, offline).
async fn provider_wall(
    state: &Arc<BrainState>,
    id: &str,
    role: ConnectionRole,
) -> Option<(Vec<MediaItem>, Option<String>)> {
    if let Some(studio) = id.strip_prefix("anilist:studio:")
        && studio.parse::<u64>().is_ok()
    {
        let page = crate::anime::fetch_lens_feed(state, &format!("lens:studio:{id}"), 1)
            .await
            .ok()?;
        return Some((page.items, None));
    }
    let rest = id.strip_prefix("tmdb:")?;
    let (kind, raw) = rest.split_once(':')?;
    let tmdb: u64 = raw.parse().ok()?;
    let (entries, name) = match kind {
        "person" => {
            let credits = person_credits(state, tmdb).await?;
            (released_person_entries(&credits, role), None)
        }
        "collection" => {
            let c = collection(state, tmdb).await?;
            (c.parts, Some(collection_display_name(&c.name)))
        }
        "company" | "network" => {
            let p1 = company_page(state, kind, tmdb, 1);
            let p2 = company_page(state, kind, tmdb, 2);
            tokio::pin!(p1);
            tokio::pin!(p2);
            // Run both pages concurrently, but return immediately if page 1
            // fails rather than waiting for page 2 to time out.
            let (first, more) = tokio::select! {
                first = &mut p1 => match first {
                    Some(first) => (first, p2.await),
                    None => return None,
                },
                more = &mut p2 => (p1.await?, more),
            };
            let mut rows = first.results;
            if let Some(more) = more {
                rows.extend(more.results);
            }
            (rows, None)
        }
        _ => return None,
    };
    let items: Vec<MediaItem> = entries
        .iter()
        .filter(|e| e.poster_path.is_some())
        // Talk shows and stubs: a role credit with no votes is noise.
        .filter(|e| e.vote_count.is_none_or(|v| v > 0) || role == ConnectionRole::InCollection)
        .filter_map(entry_item)
        .collect();
    let items = state.defer_catalog_items(items).await;
    let mut items = crate::series::dedupe_by_id(items);
    crate::anime_enrich::unify_anime_cards(state, &mut items, Some(state)).await;
    Some((items, name))
}

fn date_key(item: &MediaItem) -> (u16, &str) {
    (
        item.year.unwrap_or(0),
        item.premiered.as_deref().unwrap_or_default(),
    )
}

/// Normalize short AniList aliases (`al:staff:<n>`, `al:studio:<n>`) to the
/// canonical graph/provider node ids (`anilist:staff:<n>`, `anilist:studio:<n>`).
pub fn canonical_wall_node_id(id: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = id.strip_prefix("al:staff:") {
        std::borrow::Cow::Owned(format!("anilist:staff:{rest}"))
    } else if let Some(rest) = id.strip_prefix("al:studio:") {
        std::borrow::Cow::Owned(format!("anilist:studio:{rest}"))
    } else {
        std::borrow::Cow::Borrowed(id)
    }
}

/// `GET /api/v1/connections/{kind}/{id}`: local works first, merged with
/// provider enrichment unless `local_only`; people (and studios) newest
/// first, collections in release order. Watched status and verified-print
/// readiness are attached for the requesting TV.
pub async fn connection_wall(
    state: &Arc<BrainState>,
    kind: EdgeNodeKind,
    id: &str,
    role: Option<ConnectionRole>,
    local_only: bool,
    device: Option<&str>,
) -> anyhow::Result<Option<ConnectionWall>> {
    if kind == EdgeNodeKind::Work {
        return Ok(similar_wall(state, id, local_only, device).await);
    }
    let canonical = canonical_wall_node_id(id);
    let id = canonical.as_ref();
    let members = state.db.connection_members(kind, id, role).await?;
    let role = members
        .as_ref()
        .map(|m| m.role)
        .or(role.filter(|r| r.node_kind() == kind))
        .unwrap_or(match kind {
            EdgeNodeKind::Studio => ConnectionRole::ProducedBy,
            EdgeNodeKind::Collection => ConnectionRole::InCollection,
            _ => ConnectionRole::DirectedBy,
        });
    let mut name = members.as_ref().map(|m| m.name.clone()).unwrap_or_default();
    let local_works: Vec<WorkRecord> = members.map(|m| m.works).unwrap_or_default();
    let mut items = works_to_media_items(state, &local_works).await;
    let mut enriched = false;
    if !local_only {
        match tokio::time::timeout(ENRICH_WAIT, provider_wall(state, id, role)).await {
            Ok(Some((provider, provider_name))) => {
                enriched = true;
                if name.trim().is_empty()
                    && let Some(n) = provider_name
                {
                    name = n;
                }
                let local_ids: HashSet<String> = items.iter().map(|i| i.id.clone()).collect();
                let local_works: HashSet<i64> = items.iter().filter_map(|i| i.work_id).collect();
                items.extend(provider.into_iter().filter(|p| {
                    !local_ids.contains(&p.id)
                        && p.work_id.is_none_or(|w| !local_works.contains(&w))
                }));
                if kind != EdgeNodeKind::Person || items.len() >= 2 {
                    let n = items.len() as u32;
                    if !name.trim().is_empty() {
                        let _ = state
                            .db
                            .set_entity_provider_titles(kind, id, &name, n)
                            .await;
                    }
                }
            }
            Ok(None) => {}
            Err(_) => tracing::debug!(id, "connection enrichment timed out; answering locally"),
        }
    }
    if items.is_empty() && name.trim().is_empty() {
        return Ok(None);
    }
    if role.release_order() {
        items.sort_by(|a, b| {
            let (ka, kb) = (date_key(a), date_key(b));
            // Undated parts (announced sequels) go last.
            (ka.0 == 0, ka).cmp(&(kb.0 == 0, kb))
        });
    } else {
        items.sort_by(|a, b| date_key(b).cmp(&date_key(a)));
    }
    let mut seen = HashSet::new();
    items.retain(|i| seen.insert(i.id.clone()));
    items.truncate(WALL_LIMIT);
    let _ = state.db.attach_latest_progress(&mut items).await;
    crate::series::stamp_title_watched(state, &mut items);
    state.prints.apply(device, &mut items);
    let watched = items
        .iter()
        .filter(|i| i.progress.as_ref().is_some_and(|p| p.watched))
        .count() as u32;
    Ok(Some(ConnectionWall {
        role,
        kind,
        id: id.to_string(),
        role_caption: role.noun().to_ascii_uppercase(),
        summary: wall_summary(&items),
        total: items.len() as u32,
        watched,
        name,
        items,
        enriched,
    }))
}

// ---------------------------------------------------------------------------
// "More like this" (`similar_to`)
// ---------------------------------------------------------------------------

/// Recommendations are re-read from the providers at most this often.
const SIMILAR_TTL_SECS: u64 = 3 * 24 * 3600;
/// Partial sets (e.g. AniList temporarily rate-limited while TMDb answered)
/// expire quickly so AniList recommendations return once capacity frees up.
const SIMILAR_PARTIAL_TTL_SECS: u64 = 10 * 60;
/// Posters per "More like this" wall.
const SIMILAR_LIMIT: usize = 24;
/// Below this many TMDb `/recommendations`, `/similar` tops the list up.
const SIMILAR_TMDB_ENOUGH: usize = 8;
const SIMILAR_KEY_PREFIX: &str = "similar:v1:";

/// The title a "More like this" wall is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimilarOrigin {
    Movie(u64),
    Tv(u64),
    Anilist(u64),
}

impl SimilarOrigin {
    /// Wall node id: `tmdb:movie:<n>`, `tmdb:tv:<n>`, `anilist:media:<n>`.
    pub fn node_id(self) -> String {
        match self {
            Self::Movie(n) => format!("tmdb:movie:{n}"),
            Self::Tv(n) => format!("tmdb:tv:{n}"),
            Self::Anilist(n) => format!("anilist:media:{n}"),
        }
    }

    pub fn from_node_id(id: &str) -> Option<Self> {
        if let Some(n) = id.strip_prefix("tmdb:movie:").and_then(digits) {
            Some(Self::Movie(n))
        } else if let Some(n) = id.strip_prefix("tmdb:tv:").and_then(digits) {
            Some(Self::Tv(n))
        } else {
            id.strip_prefix("anilist:media:")
                .and_then(digits)
                .map(Self::Anilist)
        }
    }

    /// Canonical media id (and the `similar:v1:<media_id>` cache key).
    pub fn media_id(self) -> String {
        match self {
            Self::Movie(n) => format!("movie:{n}"),
            Self::Tv(n) => format!("series:{n}"),
            Self::Anilist(n) => format!("al:{n}"),
        }
    }

    /// Every card id that *is* the origin (never recommended to itself).
    fn self_ids(self) -> Vec<String> {
        match self {
            Self::Movie(n) => vec![format!("movie:{n}")],
            Self::Tv(n) => vec![
                format!("series:{n}"),
                format!("anime:{n}"),
                format!("tv:{n}"),
            ],
            Self::Anilist(n) => vec![format!("al:{n}"), format!("anilist:{n}")],
        }
    }

    fn cache_key(self) -> String {
        format!("{SIMILAR_KEY_PREFIX}{}", self.media_id())
    }
}

/// The origin behind a Detail media id: `movie:`, `series:`/`tv:`/`show:`/
/// `anime:` (TMDb TV), `al:` (AniList), or a `work:` through its aliases.
async fn similar_origin_for_media(state: &BrainState, media_id: &str) -> Option<SimilarOrigin> {
    if let Some(al) = crate::parse_anilist_id(media_id) {
        return Some(SimilarOrigin::Anilist(al));
    }
    if let Some(wid) = crate::parse_work_id(media_id) {
        let aliases = state.db.get_aliases_for_work(wid).await.ok()?;
        let confirmed = |ns: &str, kind: &str| {
            aliases
                .iter()
                .filter(|a| {
                    a.namespace == ns
                        && a.entity_kind == kind
                        && a.state == velvet_proto::AliasState::Confirmed
                        && a.span.is_none()
                })
                .find_map(|a| digits(&a.external_id))
        };
        return confirmed("anilist", "anime")
            .map(SimilarOrigin::Anilist)
            .or_else(|| confirmed("tmdb", "movie").map(SimilarOrigin::Movie))
            .or_else(|| confirmed("tmdb", "tv").map(SimilarOrigin::Tv));
    }
    let (prefix, raw) = media_id.split_once(':')?;
    let id = digits(raw)?;
    match prefix {
        "movie" => Some(SimilarOrigin::Movie(id)),
        "series" | "tv" | "show" | "anime" => Some(SimilarOrigin::Tv(id)),
        _ => None,
    }
}

/// One title's recommendations, in provider order (cached in `brain_kv`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SimilarSet {
    /// The origin's display title (the strip chip's name).
    #[serde(default)]
    pub origin_title: String,
    #[serde(default)]
    pub items: Vec<MediaItem>,
    /// True when AniList recommendations were skipped due to a transient error
    /// or rate-limit while TMDb answered; cached with [`SIMILAR_PARTIAL_TTL_SECS`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// The cached set for `origin` and whether it is still fresh.
async fn cached_similar(state: &BrainState, origin: SimilarOrigin) -> Option<(SimilarSet, bool)> {
    let (raw, updated_at) = state
        .db
        .kv_get_with_updated_at(&origin.cache_key())
        .await
        .ok()
        .flatten()?;
    let mut set = serde_json::from_str::<SimilarSet>(&raw).ok()?;
    crate::series::proxy_cached_artwork(state, &mut set.items).await;
    let ttl = if set.partial {
        SIMILAR_PARTIAL_TTL_SECS
    } else {
        SIMILAR_TTL_SECS
    };
    Some((set, velvet_db::is_fresh(updated_at, Utc::now(), ttl)))
}

/// Recommendations for a Detail media id ("More like this"): TMDb
/// `/{movie|tv}/{id}/recommendations` (topped up from `/similar` when it
/// returns fewer than [`SIMILAR_TMDB_ENOUGH`]) and, for anime, AniList's
/// `recommendations:<id>` lens first. The origin is excluded, cards are
/// de-duplicated and anime cards unified. Cached for
/// [`SIMILAR_TTL_SECS`] under `similar:v1:<media_id>`.
pub async fn fetch_similar(state: &Arc<BrainState>, media_id: &str) -> Option<SimilarSet> {
    let origin = similar_origin_for_media(state, media_id).await?;
    fetch_similar_origin(state, origin, false).await
}

/// Warm a title's recommendations off the request path (one job per title;
/// a fresh cache answers without a provider call).
fn spawn_similar_warm(state: &Arc<BrainState>, media_id: &str) {
    let job = format!("similar-bg:{media_id}");
    let Some(job_guard) = state.try_begin_job(&job) else {
        return;
    };
    let bg = state.clone();
    let media_id = media_id.to_string();
    tokio::spawn(async move {
        let _job_guard = job_guard;
        if let Some(origin) = similar_origin_for_media(&bg, &media_id).await {
            let _ = fetch_similar_origin(&bg, origin, true).await;
        }
    });
}

async fn fetch_similar_origin(
    state: &Arc<BrainState>,
    origin: SimilarOrigin,
    background: bool,
) -> Option<SimilarSet> {
    let cached = cached_similar(state, origin).await;
    if let Some((set, true)) = cached {
        return Some(set);
    }
    let key = origin.cache_key();
    let _guard = match enter_single_flight(state, &key) {
        SingleFlight::Leader(g) => g,
        SingleFlight::Follower(waiter) => {
            let _ = tokio::time::timeout(GRAPH_WAIT, waiter).await;
            return cached_similar(state, origin)
                .await
                .map(|(set, _)| set)
                .or(cached.map(|(s, _)| s));
        }
    };
    let built = build_similar(state, origin, background).await;
    match built {
        Some(set) => {
            if let Ok(raw) = serde_json::to_string(&set) {
                let _ = state.db.kv_set(&key, &raw).await;
            }
            Some(set)
        }
        // Every provider failed: keep serving the stale copy, cache nothing.
        None => cached.map(|(set, _)| set),
    }
}

/// The AniList id and TMDb origin a recommendation set draws from.
async fn similar_sources(
    state: &BrainState,
    origin: SimilarOrigin,
) -> (Option<u64>, Option<(&'static str, u64)>, Option<i64>) {
    match origin {
        SimilarOrigin::Movie(n) => {
            // An anime film linked to AniList still reads TMDb only (AniList
            // recommendations are keyed by the AniList entry, not the film).
            (None, Some(("movie", n)), None)
        }
        SimilarOrigin::Tv(n) => {
            let anime_id = format!("anime:{n}");
            let work = state
                .db
                .native_work_ids_for_media(&[anime_id.as_str()])
                .await
                .ok()
                .and_then(|m| m.get(&anime_id).copied());
            let al = match work {
                Some(w) => crate::anime_crosswalk::anilist_id_of(state, w).await,
                None => None,
            };
            (al, Some(("tv", n)), work)
        }
        SimilarOrigin::Anilist(al) => {
            let work = state
                .db
                .resolve_work_id("anilist", "anime", &al.to_string(), None)
                .await
                .ok()
                .flatten();
            let tmdb = match work {
                Some(w) => crate::anime_crosswalk::tmdb_link_for_work(state, w)
                    .await
                    .map(|(t, _)| ("tv", t)),
                None => None,
            };
            (Some(al), tmdb, work)
        }
    }
}

/// Build a fresh set; `None` when every provider asked failed (nothing to
/// cache).
async fn build_similar(
    state: &Arc<BrainState>,
    origin: SimilarOrigin,
    background: bool,
) -> Option<SimilarSet> {
    let (anilist, tmdb, origin_work) = similar_sources(state, origin).await;
    let mut answered = false;
    let mut partial = false;
    let mut items: Vec<MediaItem> = Vec::new();
    // Anime: AniList's community recommendations lead.
    if let Some(al) = anilist {
        if let Some(found) = anilist_similar_items(state, al, background).await {
            answered = true;
            items.extend(found);
        } else if state
            .plugins
            .evidence_provider_ids()
            .iter()
            .any(|id| id == "anilist")
        {
            partial = true;
        }
    }
    if let Some((kind, id)) = tmdb
        && let Some(rows) = tmdb_similar_rows(state, kind, id).await
    {
        answered = true;
        let cards: Vec<MediaItem> = rows
            .iter()
            .filter(|e| e.poster_path.is_some())
            .filter_map(entry_item)
            .collect();
        let mut cards = state.defer_catalog_items(cards).await;
        // Cache-safe unify: ratings are overlaid when the wall is read.
        crate::anime_enrich::unify_anime_cards_for_cache(state, &mut cards, Some(state)).await;
        items.extend(cards);
    }
    if !answered {
        return None;
    }
    let mut items = similar_unique(origin, origin_work, items);
    items.truncate(SIMILAR_LIMIT);
    let origin_title = similar_origin_title(state, origin, origin_work).await;
    Some(SimilarSet {
        origin_title,
        items,
        partial,
    })
}

/// Drop the origin itself and repeats (by id, and by work for anime cards
/// that reached the list from both AniList and TMDb), keeping provider order.
fn similar_unique(
    origin: SimilarOrigin,
    origin_work: Option<i64>,
    items: Vec<MediaItem>,
) -> Vec<MediaItem> {
    let self_ids = origin.self_ids();
    let mut ids = HashSet::new();
    let mut works = HashSet::new();
    items
        .into_iter()
        .filter(|i| !self_ids.contains(&i.id))
        .filter(|i| i.work_id.is_none_or(|w| Some(w) != origin_work))
        .filter(|i| ids.insert(i.id.clone()))
        .filter(|i| i.work_id.is_none_or(|w| works.insert(w)))
        .collect()
}

/// TMDb recommendations (topped up from `/similar`), `None` when both calls
/// failed.
async fn tmdb_similar_rows(
    state: &BrainState,
    kind: &'static str,
    id: u64,
) -> Option<Vec<ProviderEntry>> {
    let page = |endpoint: &'static str| async move {
        let body = fetch_tmdb_cached(
            state,
            &format!("tmdb:{endpoint}:{kind}:{id}"),
            &format!("/{kind}/{id}/{endpoint}"),
            &[],
            provider_ttl,
        )
        .await
        .map_err(
            |err| tracing::debug!(kind, id, endpoint, error = %err, "tmdb similar fetch failed"),
        )
        .ok()?;
        serde_json::from_str::<DiscoverPage>(&body).ok()
    };
    let recs = page("recommendations").await;
    let mut answered = recs.is_some();
    let mut rows = recs.map(|p| p.results).unwrap_or_default();
    if rows.len() < SIMILAR_TMDB_ENOUGH
        && let Some(similar) = page("similar").await
    {
        answered = true;
        rows.extend(similar.results);
    }
    // `/similar` rows carry no `media_type`: the endpoint decides it.
    for row in &mut rows {
        row.media_type = Some(kind.to_string());
    }
    answered.then_some(rows)
}

/// AniList `recommendations:<id>` cards (imported as works, in rating
/// order). `None` when AniList could not answer; an AniList plugin without
/// the lens answers an empty list.
async fn anilist_similar_items(
    state: &Arc<BrainState>,
    anilist_id: u64,
    background: bool,
) -> Option<Vec<MediaItem>> {
    if !state
        .plugins
        .evidence_provider_ids()
        .iter()
        .any(|id| id == "anilist")
    {
        return None;
    }
    if !crate::anime::acquire_anilist_slot_for(state, background) {
        return None;
    }
    let op = velvet_plugins::EvidenceOp::ReadLens {
        lens: format!("recommendations:{anilist_id}"),
    };
    let (res, _) = state
        .plugins
        .evidence(
            "anilist",
            &op,
            &velvet_plugins::EvidencePageRequest::default(),
        )
        .await;
    let page = match res {
        Ok(page) => page,
        Err(velvet_plugins::EvidenceFailure::NotFound) => return Some(Vec::new()),
        Err(velvet_plugins::EvidenceFailure::RateLimited { retry_after }) => {
            crate::anime::note_anilist_rate_limit(state, retry_after);
            return None;
        }
        Err(err) => {
            tracing::debug!(anilist_id, error = %err, "anilist recommendations unavailable");
            return None;
        }
    };
    if let Err(err) = crate::lenses::import_evidence_page(
        state,
        "anilist",
        &page.works,
        &page.credits,
        &page.relations,
    )
    .await
    {
        tracing::debug!(anilist_id, error = %err, "anilist recommendations import failed");
    }
    let mut out = Vec::new();
    for w in &page.works {
        let Some(al) = w.ids.anilist.filter(|al| *al != anilist_id) else {
            continue;
        };
        if let Ok(Some(wid)) = state
            .db
            .resolve_work_id("anilist", "anime", &al.to_string(), None)
            .await
            && let Ok(Some(work)) = state.db.get_work(wid).await
        {
            out.push(crate::anime::work_to_media_item(state, &work, None).await);
        }
    }
    Some(out)
}

/// The origin's display title: the graph/provider title, else the catalog.
async fn similar_origin_title(
    state: &BrainState,
    origin: SimilarOrigin,
    origin_work: Option<i64>,
) -> String {
    let provider = match origin {
        SimilarOrigin::Movie(n) => fetch_movie_graph(state, n).await.map(|g| g.title),
        SimilarOrigin::Tv(n) => match origin_work {
            Some(_) => None,
            None => fetch_tv_graph(state, n).await.map(|g| g.name),
        },
        SimilarOrigin::Anilist(_) => None,
    };
    if let Some(title) = provider.filter(|t| !t.trim().is_empty()) {
        return title.trim().to_string();
    }
    if let Some(wid) = origin_work
        && let Ok(Some(work)) = state.db.get_work(wid).await
    {
        return crate::anime::latin_display_title(state, &work).await;
    }
    for id in origin.self_ids() {
        if let Ok(Some(item)) = state.db.get_catalog_item(&id).await {
            return item.title;
        }
    }
    String::new()
}

/// The strip's "More like this" chip for a media id, from the cached set
/// only (never a provider call): needs [`MIN_CONNECTION_TITLES`] titles.
async fn similar_chip(
    state: &BrainState,
    media_id: &str,
    title_hint: Option<&str>,
) -> Option<WorkConnection> {
    let origin = similar_origin_for_media(state, media_id).await?;
    let (set, _) = cached_similar(state, origin).await?;
    let titles = u32::try_from(set.items.len()).unwrap_or(u32::MAX);
    if titles < MIN_CONNECTION_TITLES {
        return None;
    }
    let name = Some(set.origin_title.trim())
        .filter(|t| !t.is_empty())
        .or(title_hint.map(str::trim).filter(|t| !t.is_empty()))?
        .to_string();
    Some(WorkConnection::new(
        ConnectionRole::SimilarTo,
        EdgeNodeKind::Work,
        origin.node_id(),
        name,
        titles,
    ))
}

/// Append the "More like this" chip last: at most four crew/collection
/// chips, then this one (five in all).
fn append_similar(connections: &mut Vec<WorkConnection>, chip: Option<WorkConnection>) {
    connections.retain(|c| c.role != ConnectionRole::SimilarTo);
    connections.truncate(MAX_WORK_CONNECTIONS);
    connections.extend(chip);
}

/// The "More like this" wall: recommendations in provider order (never
/// re-sorted by date), captioned `MORE LIKE THIS`.
async fn similar_wall(
    state: &Arc<BrainState>,
    node_id: &str,
    local_only: bool,
    device: Option<&str>,
) -> Option<ConnectionWall> {
    let origin = SimilarOrigin::from_node_id(node_id)?;
    let (set, enriched) = if local_only {
        let (set, _) = cached_similar(state, origin).await?;
        (set, false)
    } else {
        match tokio::time::timeout(ENRICH_WAIT, fetch_similar_origin(state, origin, false)).await {
            Ok(Some(set)) => (set, true),
            Ok(None) => return None,
            Err(_) => {
                tracing::debug!(
                    node_id,
                    "similar enrichment timed out; answering from cache"
                );
                (cached_similar(state, origin).await?.0, false)
            }
        }
    };
    let mut items = set.items;
    if items.is_empty() && set.origin_title.trim().is_empty() {
        return None;
    }
    items.truncate(WALL_LIMIT);
    crate::anime_enrich::refresh_crosswalk_ratings(state, &mut items, Some(state)).await;
    crate::anime_enrich::clear_uncovered_legacy_work_ids(state, &mut items).await;
    let _ = state.db.attach_latest_progress(&mut items).await;
    crate::series::stamp_title_watched(state, &mut items);
    state.prints.apply(device, &mut items);
    let watched = items
        .iter()
        .filter(|i| i.progress.as_ref().is_some_and(|p| p.watched))
        .count() as u32;
    let role = ConnectionRole::SimilarTo;
    Some(ConnectionWall {
        role,
        kind: EdgeNodeKind::Work,
        id: origin.node_id(),
        name: set.origin_title,
        role_caption: role.caption().to_string(),
        summary: wall_summary(&items),
        total: items.len() as u32,
        watched,
        items,
        enriched,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movie_json() -> &'static str {
        r#"{"id":693134,"title":"Dune: Part Two","original_title":"Dune: Part Two","release_date":"2024-02-27",
            "runtime":167,"imdb_id":"tt15239678","original_language":"en","overview":"Paul...",
            "poster_path":"/p.jpg","backdrop_path":"/b.jpg","genres":[{"id":878,"name":"Science Fiction"}],
            "production_companies":[{"id":923,"name":"Legendary Pictures"},{"id":1,"name":"Other"}],
            "belongs_to_collection":{"id":726871,"name":"Dune Collection"},
            "credits":{"crew":[
              {"id":137427,"name":"Denis Villeneuve","job":"Director"},
              {"id":137427,"name":"Denis Villeneuve","job":"Screenplay"},
              {"id":947,"name":"Hans Zimmer","job":"Original Music Composer"},
              {"id":5,"name":"Greig Fraser","job":"Director of Photography"}]}}"#
    }

    #[test]
    fn movie_graph_maps_to_high_signal_credits_only() {
        let g: MovieGraph = serde_json::from_str(movie_json()).unwrap();
        let (work, credits, touched) = movie_evidence(&g);
        assert_eq!(
            (work.ids.tmdb, work.year, work.runtime_mins),
            (Some(693134), Some(2024), Some(167))
        );
        let roles: Vec<(CreditRole, &str, &str)> = credits
            .iter()
            .map(|c| (c.role, c.entity_id.as_str(), c.name.as_str()))
            .collect();
        assert_eq!(
            roles,
            [
                (
                    CreditRole::Director,
                    "tmdb:person:137427",
                    "Denis Villeneuve"
                ),
                (CreditRole::Composer, "tmdb:person:947", "Hans Zimmer"),
                (CreditRole::Cinematographer, "tmdb:person:5", "Greig Fraser"),
                (CreditRole::Studio, "tmdb:company:923", "Legendary Pictures"),
                (CreditRole::Collection, "tmdb:collection:726871", "Dune"),
            ]
        );
        assert_eq!(touched.len(), 5);
        assert_eq!(g.director().as_deref(), Some("Denis Villeneuve"));
    }

    #[test]
    fn tv_graph_uses_creators_networks_and_the_most_credited_composer() {
        let g: TvGraph = serde_json::from_str(
            r#"{"id":1396,"name":"Chernobyl","original_name":"Chernobyl","first_air_date":"2019-05-06",
                "last_air_date":"2019-06-03","status":"Ended","number_of_episodes":5,"number_of_seasons":1,
                "episode_run_time":[],"created_by":[{"id":9,"name":"Craig Mazin"}],
                "networks":[{"id":49,"name":"HBO"}],
                "aggregate_credits":{"crew":[
                  {"id":1,"name":"One-off","jobs":[{"job":"Music","episode_count":1}]},
                  {"id":2,"name":"Hildur Guðnadóttir","jobs":[{"job":"Original Music Composer","episode_count":5}]}]},
                "external_ids":{"imdb_id":"tt7366338"}}"#,
        )
        .unwrap();
        let (work, credits, _) = tv_evidence(&g);
        assert_eq!(work.status, Some(WorkStatus::Finished));
        assert_eq!(work.ids.imdb.as_deref(), Some("tt7366338"));
        let roles: Vec<(CreditRole, &str)> = credits
            .iter()
            .map(|c| (c.role, c.entity_id.as_str()))
            .collect();
        assert_eq!(
            roles,
            [
                (CreditRole::Creator, "tmdb:person:9"),
                (CreditRole::Composer, "tmdb:person:2"),
                (CreditRole::Studio, "tmdb:network:49"),
            ]
        );
        assert_eq!((g.ended(), g.finished_year()), (true, Some(2019)));
    }

    #[test]
    fn person_entries_filter_by_role_and_dedupe() {
        let c: CombinedCredits = serde_json::from_str(
            r#"{"crew":[
              {"id":1,"media_type":"movie","title":"Arrival","release_date":"2016-11-10","job":"Director"},
              {"id":1,"media_type":"movie","title":"Arrival","release_date":"2016-11-10","job":"Director"},
              {"id":2,"media_type":"movie","title":"Sicario","release_date":"2015-09-17","job":"Director"},
              {"id":3,"media_type":"movie","title":"Some Film","release_date":"2010-01-01","job":"Writer"},
              {"id":4,"media_type":"tv","name":"A Show","first_air_date":"2020-01-01","job":"Creator"}]}"#,
        )
        .unwrap();
        assert_eq!(person_entries(&c, ConnectionRole::DirectedBy).len(), 2);
        assert_eq!(person_entries(&c, ConnectionRole::CreatedBy).len(), 1);
        assert!(person_entries(&c, ConnectionRole::ScoredBy).is_empty());
    }

    #[test]
    fn provider_rows_become_cards_with_anime_ids_for_japanese_animation() {
        let tv: ProviderEntry = serde_json::from_str(
            r#"{"id":209867,"media_type":"tv","name":"Frieren","first_air_date":"2023-09-29",
                "original_language":"ja","genre_ids":[16,10765],"poster_path":"/f.jpg"}"#,
        )
        .unwrap();
        let item = entry_item(&tv).unwrap();
        assert_eq!(
            (item.id.as_str(), item.kind, item.year),
            ("anime:209867", MediaKind::Anime, Some(2023))
        );
        let film: ProviderEntry =
            serde_json::from_str(r#"{"id":329865,"title":"Arrival","release_date":"2016-11-10"}"#)
                .unwrap();
        assert_eq!(entry_item(&film).unwrap().id, "movie:329865");
        assert_eq!(collection_display_name("Dune Collection"), "Dune");
        assert_eq!(collection_display_name("Collection"), "Collection");
    }

    #[test]
    fn print_ledger_is_per_device_films_only_and_cleared_by_a_later_resolve() {
        let ledger = PrintLedger::default();
        ledger.record("tv-1", "movie:1", true, Instant::now());
        let mut items = vec![bare_item("movie:1".into(), MediaKind::Movie, "A".into())];
        ledger.apply(Some("tv-1"), &mut items);
        assert_eq!(items[0].print_ready.as_deref(), Some(PRINT_READY_LABEL));
        ledger.apply(Some("tv-2"), &mut items);
        assert_eq!(
            items[0].print_ready, None,
            "another TV has no verified print"
        );
        ledger.apply(None, &mut items);
        assert_eq!(items[0].print_ready, None);
        ledger.record("tv-1", "movie:1", false, Instant::now());
        ledger.apply(Some("tv-1"), &mut items);
        assert_eq!(items[0].print_ready, None);
    }

    #[tokio::test]
    async fn print_ledger_for_a_shared_tv_tracks_only_the_current_viewer() {
        use velvet_db::viewer;
        let ledger = PrintLedger::default();
        let mut items = vec![bare_item("movie:1".into(), MediaKind::Movie, "A".into())];
        ledger.record("tv-1", "movie:1", true, Instant::now());
        ledger.apply(Some("tv-1"), &mut items);
        assert!(items[0].print_ready.is_some());
        for id in ["profile:sam", viewer::GUEST] {
            viewer::scope(id.into(), async {
                ledger.apply(Some("tv-1"), &mut items);
                assert!(items[0].print_ready.is_none());
                assert_eq!(ledger.stamp(Some("tv-1")), PrintStamp::default());
                ledger.record("tv-1", "movie:2", true, Instant::now());
                assert_eq!(ledger.is_ready("tv-1", "movie:2"), id != viewer::GUEST);
            })
            .await;
        }
        assert!(ledger.is_ready("tv-1", "movie:1"));
        assert!(!ledger.is_ready("tv-1", "movie:2"));
    }

    #[test]
    fn a_slow_older_resolve_never_undoes_a_newer_verdict() {
        let ledger = PrintLedger::default();
        let older = Instant::now();
        let newer = older + Duration::from_millis(5);
        // The newer resolve finishes first and clears the badge...
        ledger.record("tv-1", "movie:1", false, newer);
        // ...then the older, slower one lands with a stale positive.
        ledger.record("tv-1", "movie:1", true, older);
        assert!(
            !ledger.is_ready("tv-1", "movie:1"),
            "the stale positive is dropped"
        );
        // And the reverse: an older negative can't clear a newer positive.
        ledger.record("tv-1", "movie:2", true, newer);
        ledger.record("tv-1", "movie:2", false, older);
        assert!(ledger.is_ready("tv-1", "movie:2"));
        // A resolve that started later still wins.
        ledger.record("tv-1", "movie:1", true, newer + Duration::from_millis(5));
        assert!(ledger.is_ready("tv-1", "movie:1"));
        // Other TVs keep their own clocks.
        ledger.record("tv-2", "movie:1", true, older);
        assert!(ledger.is_ready("tv-2", "movie:1"));
    }

    fn facts_row(width: Option<i64>, height: Option<i64>) -> velvet_db::ReleaseFactsRow {
        velvet_db::ReleaseFactsRow {
            info_hash: "a".repeat(40),
            file_idx: -1,
            container: "mkv".into(),
            duration_ms: Some(7_200_000),
            vcodec: None,
            width,
            height,
            bit_depth: None,
            fps_num: None,
            fps_den: None,
            hdr: None,
            dv_profile: None,
            dv_bl_compat: None,
            dv_has_el: false,
            has_cues: -1,
            has_font_attachments: false,
            attachment_bytes: 0,
            has_ordered_chapters: false,
            os_file_hash: None,
            size_bytes: Some(30_000_000_000),
            audio_tracks_json: r#"[{"track_idx":1,"codec":"eac3","channels":6,"lang":"eng"}]"#
                .into(),
            sub_tracks_json: "[]".into(),
            evidence: crate::preflight::EVIDENCE_TRACKS_COMPLETE,
            probed_at: Utc::now(),
        }
    }

    #[test]
    fn only_a_measured_2160p_picture_verifies_4k() {
        // Container and audio facts beside a `2160p` name: no measured height.
        assert!(!facts_verify_4k(&facts_row(None, None)));
        assert!(!facts_verify_4k(&facts_row(Some(1920), Some(1080))));
        assert!(facts_verify_4k(&facts_row(Some(3840), Some(2160))));
        // A scope crop is still a 2160p picture.
        assert!(facts_verify_4k(&facts_row(Some(3840), Some(1600))));
    }

    fn film_request(media_id: &str) -> StreamResolveRequest {
        serde_json::from_value(serde_json::json!({
            "media_id": media_id, "ids": { "tmdb": null, "imdb": null, "trakt": null },
            "kind": "movie", "title": "Arrival", "year": 2016, "season": null, "episode": null,
            "device_id": "tv-1"
        }))
        .unwrap()
    }

    #[test]
    fn print_claims_bind_to_the_film_the_resolve_scraped() {
        let plain = PrintClaim::for_request(&film_request("movie:329865")).unwrap();
        assert_eq!(plain.media_id(), "movie:329865");
        let mut same = film_request("movie:329865");
        same.ids.tmdb = Some(329865);
        same.ids.imdb = Some(" TT2543164 ".into());
        assert_eq!(
            PrintClaim::for_request(&same).unwrap().imdb.as_deref(),
            Some("tt2543164")
        );
        // A TMDb id naming another film would scrape that film instead.
        let mut forged = film_request("movie:329865");
        forged.ids.tmdb = Some(693134);
        assert_eq!(PrintClaim::for_request(&forged), None);
        // Episodes, series and junk ids never speak for a film.
        let mut episode = film_request("movie:329865");
        episode.season = Some(1);
        assert_eq!(PrintClaim::for_request(&episode), None);
        assert_eq!(PrintClaim::for_request(&film_request("movie:abc")), None);
        assert_eq!(PrintClaim::for_request(&film_request("movie:0")), None);
        assert_eq!(PrintClaim::for_request(&film_request("al:999001")), None);
        // A native film binds to its own work only.
        assert!(PrintClaim::for_request(&film_request("work:12")).is_some());
        let mut other_work = film_request("work:12");
        other_work.work_id = Some(13);
        assert_eq!(PrintClaim::for_request(&other_work), None);
        let mut tmdb_work = film_request("work:12");
        tmdb_work.ids.tmdb = Some(693134);
        assert_eq!(PrintClaim::for_request(&tmdb_work), None);
    }

    #[test]
    fn wall_requests_must_agree_on_kind_id_and_role() {
        use ConnectionRole::*;
        use EdgeNodeKind::*;
        assert!(wall_node_agrees(
            Person,
            "tmdb:person:137427",
            Some(DirectedBy)
        ));
        assert!(wall_node_agrees(Person, "tmdb:person:947", Some(ScoredBy)));
        assert!(wall_node_agrees(Person, "tmdb:person:9", Some(CreatedBy)));
        assert!(wall_node_agrees(Person, "tmdb:person:5", Some(ShotBy)));
        assert!(wall_node_agrees(Person, "anilist:staff:95269", None));
        assert!(wall_node_agrees(Person, "al:staff:95269", Some(DirectedBy)));
        assert!(wall_node_agrees(
            Studio,
            "tmdb:company:923",
            Some(ProducedBy)
        ));
        assert!(wall_node_agrees(
            Studio,
            "tmdb:network:49",
            Some(ProducedBy)
        ));
        assert!(wall_node_agrees(Studio, "anilist:studio:858", None));
        assert!(wall_node_agrees(Studio, "al:studio:858", Some(ProducedBy)));
        assert!(wall_node_agrees(
            Collection,
            "tmdb:collection:726871",
            Some(InCollection)
        ));
        // Mismatched id prefixes for the kind.
        assert!(!wall_node_agrees(
            Person,
            "tmdb:company:923",
            Some(DirectedBy)
        ));
        assert!(!wall_node_agrees(
            Studio,
            "tmdb:person:137427",
            Some(ProducedBy)
        ));
        assert!(!wall_node_agrees(
            Collection,
            "tmdb:company:923",
            Some(InCollection)
        ));
        assert!(!wall_node_agrees(Collection, "anilist:studio:858", None));
        // Roles that belong to another kind.
        assert!(!wall_node_agrees(
            Person,
            "tmdb:person:137427",
            Some(ProducedBy)
        ));
        assert!(!wall_node_agrees(
            Studio,
            "tmdb:company:923",
            Some(InCollection)
        ));
        assert!(!wall_node_agrees(
            Collection,
            "tmdb:collection:726871",
            Some(DirectedBy)
        ));
        // Malformed ids and works.
        for bad in [
            "tmdb:person:",
            "tmdb:person:12a",
            "tmdb:person:+5",
            "tmdb:person:0",
            "tmdb:person:1:2",
            "person:1",
        ] {
            assert!(!wall_node_agrees(Person, bad, None), "{bad}");
        }
        assert!(!wall_node_agrees(Work, "movie:1", None));
        assert_eq!(
            canonical_wall_node_id("al:staff:95269").as_ref(),
            "anilist:staff:95269"
        );
        assert_eq!(
            canonical_wall_node_id("al:studio:858").as_ref(),
            "anilist:studio:858"
        );
        assert_eq!(
            canonical_wall_node_id("tmdb:person:947").as_ref(),
            "tmdb:person:947"
        );
    }

    #[test]
    fn work_walls_are_similar_to_only() {
        use ConnectionRole::*;
        use EdgeNodeKind::*;
        for id in ["tmdb:movie:329865", "tmdb:tv:1396", "anilist:media:154587"] {
            assert!(wall_node_agrees(Work, id, Some(SimilarTo)), "{id}");
            assert!(
                !wall_node_agrees(Work, id, None),
                "{id}: a work wall needs the role"
            );
            assert!(!wall_node_agrees(Work, id, Some(DirectedBy)), "{id}");
            assert!(!wall_node_agrees(Work, id, Some(InCollection)), "{id}");
        }
        for bad in [
            "tmdb:movie:0",
            "tmdb:movie:abc",
            "tmdb:person:1",
            "movie:1",
            "anilist:studio:1",
            "al:1",
        ] {
            assert!(!wall_node_agrees(Work, bad, Some(SimilarTo)), "{bad}");
        }
        // similar_to never names a person, studio or collection node.
        assert!(!wall_node_agrees(Person, "tmdb:person:1", Some(SimilarTo)));
        assert!(!wall_node_agrees(Studio, "tmdb:company:1", Some(SimilarTo)));
        assert!(!wall_node_agrees(
            Collection,
            "tmdb:collection:1",
            Some(SimilarTo)
        ));
    }

    #[test]
    fn similar_origins_round_trip_node_and_media_ids() {
        for (node, media) in [
            ("tmdb:movie:7", "movie:7"),
            ("tmdb:tv:8", "series:8"),
            ("anilist:media:9", "al:9"),
        ] {
            let origin = SimilarOrigin::from_node_id(node).unwrap();
            assert_eq!(origin.node_id(), node);
            assert_eq!(origin.media_id(), media);
            assert_eq!(origin.cache_key(), format!("similar:v1:{media}"));
        }
        assert!(
            SimilarOrigin::Tv(8)
                .self_ids()
                .contains(&"anime:8".to_string())
        );
    }

    #[test]
    fn similar_lists_drop_the_origin_and_repeats_in_provider_order() {
        let card = |id: &str, work: Option<i64>| {
            let mut item = bare_item(id.into(), MediaKind::Anime, id.into());
            item.work_id = work;
            item
        };
        let items = vec![
            card("al:20", Some(20)),
            card("al:1", Some(1)),
            card("anime:5", None),
            card("anime:777", Some(20)), // the same work, reached from TMDb
            card("al:20", Some(20)),
            card("movie:3", None),
            card("al:30", Some(30)),
            card("anime:6", Some(1)), // the origin's work under another id
        ];
        let ids: Vec<String> = similar_unique(SimilarOrigin::Anilist(1), Some(1), items)
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(ids, ["al:20", "anime:5", "movie:3", "al:30"]);
    }

    #[test]
    fn the_similar_chip_comes_last_after_at_most_four_connections() {
        let chip = WorkConnection::new(
            ConnectionRole::SimilarTo,
            EdgeNodeKind::Work,
            "tmdb:movie:1",
            "Arrival",
            12,
        );
        let mut connections: Vec<WorkConnection> = (0..4)
            .map(|i| {
                WorkConnection::new(
                    ConnectionRole::ProducedBy,
                    EdgeNodeKind::Studio,
                    format!("tmdb:company:{i}"),
                    "S",
                    3,
                )
            })
            .collect();
        append_similar(&mut connections, Some(chip.clone()));
        assert_eq!(
            connections.len(),
            velvet_proto::MAX_WORK_CONNECTIONS_WITH_SIMILAR
        );
        assert_eq!(connections.last(), Some(&chip));
        assert_eq!(chip.caption, "MORE LIKE THIS");
        // Re-appending replaces, never duplicates; no chip leaves the strip alone.
        append_similar(&mut connections, Some(chip.clone()));
        assert_eq!(
            connections
                .iter()
                .filter(|c| c.role == ConnectionRole::SimilarTo)
                .count(),
            1
        );
        append_similar(&mut connections, None);
        assert_eq!(connections.len(), MAX_WORK_CONNECTIONS);
    }

    #[test]
    fn print_ledger_eviction_preserves_newer_verdicts_and_blocks_stale_resurrection() {
        let ledger = PrintLedger::default();
        let now = Instant::now();
        let oldest = now - Duration::from_secs(60);
        let stale_in_flight = now - Duration::from_secs(30);
        let newest = now - Duration::from_secs(5);
        // Fill to capacity with progressively newer verdicts; the very last slot
        // holds a fresh clear (`ready = false`) for `movie:target`.
        ledger.record("tv-1", "movie:0", true, oldest);
        for i in 1..PRINT_LEDGER_CAP {
            let t = now - Duration::from_secs(20) + Duration::from_micros(i as u64);
            ledger.record("tv-1", &format!("movie:{i}"), i != 1, t);
        }
        // Explicitly clear `movie:1` at `newest` and confirm `movie:2` stays ready.
        ledger.record("tv-1", "movie:1", false, newest);
        assert!(!ledger.is_ready("tv-1", "movie:1"));
        assert!(ledger.is_ready("tv-1", "movie:2"));
        // A stale resolve older than every live entry must NOT evict `movie:0`.
        ledger.record(
            "tv-1",
            "movie:ancient",
            true,
            oldest - Duration::from_secs(5),
        );
        assert!(ledger.is_ready("tv-1", "movie:0"));
        assert!(!ledger.is_ready("tv-1", "movie:ancient"));
        // Insert one more entry past capacity: only `movie:0` (oldest) is evicted,
        // NOT `movie:1` or `movie:2`.
        ledger.record("tv-1", "movie:overflow", true, now);
        assert!(!ledger.is_ready("tv-1", "movie:0"));
        assert!(ledger.is_ready("tv-1", "movie:2"));
        assert!(ledger.is_ready("tv-1", "movie:overflow"));
        // Even if an evicted key receives an older in-flight resolve, the eviction
        // floor drops it; and `movie:1`'s newer clear still beats `stale_in_flight`.
        ledger.record("tv-1", "movie:0", true, oldest);
        assert!(!ledger.is_ready("tv-1", "movie:0"));
        ledger.record("tv-1", "movie:1", true, stale_in_flight);
        assert!(!ledger.is_ready("tv-1", "movie:1"));
    }
}
