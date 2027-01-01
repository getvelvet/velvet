//! TMDb ↔ AniList crosswalk: puts legacy `anime:<tmdb>` / `series:<tmdb>`
//! titles onto the AniList Franchise Spine, and gives AniList-discovered works
//! (This Season, Studios, Genres) their TMDb show, so every surface opens the
//! same multi-cour structure and native works get TMDb art and episode stills.
//!
//! There is no offline TMDb→AniList table in Velvet, so the link is found by a
//! strict title + first-air-year match in both directions:
//!
//! - **TMDb → AniList** ([`link_tmdb_show`]): the TMDb show's names go through
//!   the `anilist` plugin's `search`.
//! - **AniList → TMDb** ([`link_anilist_work_to_tmdb`]): the franchise root
//!   cour's English / Romaji titles go through TMDb `/search/tv` (needs a key).
//!
//! A match needs an exact folded title, a year within one, an episodic format
//! (films, OVAs and specials are rejected outright), a minimum score and a
//! unique winner (ties are ambiguous and never guessed). Searches report
//! [`XwalkSearch`]: only a search that actually ran and found nothing caches a
//! miss; rate limits, missing slots and transport errors stay retryable. Each
//! direction is single-flight per id.
//!
//! The TMDb show is linked onto each main cour with explicit spans written by
//! [`reconcile_links`]: one TMDb season per cour, one flat TMDb season
//! spanning several cours (Frieren 209867 S1E1–28 → cour 1, S1E29–38 → cour
//! 2), and one long AniList entry spanning several TMDb seasons (one span per
//! season, cumulative `work_ep_start`). A trailing airing cour gets an
//! open-ended span. Links are re-reconciled when stale, so sequels AniList
//! learns about later (or seasons TMDb adds) never stay frozen out.
//!
//! Legacy progress stays where it is (`watch_progress` under `anime:<tmdb>`);
//! [`legacy_overlay`] maps those rows through the spans. A newest legacy row no
//! span covers keeps the legacy TMDb view (see [`legacy_progress_covered`]).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use chrono::Utc;
use serde::Deserialize;
use velvet_proto::lenses::WorkEvidence;
use velvet_proto::works::{AliasSpan, AliasState, EntityAlias, EntityKind, TitleKind, WorkStatus};
use velvet_proto::{MediaKind, WatchProgress};

use crate::BrainState;
use crate::anime::{SingleFlight, SingleFlightGuard};

/// Provenance of TMDb aliases written by this crosswalk.
pub(crate) const CROSSWALK_PROVENANCE: &str = "crosswalk";
const XWALK_TMDB_PREFIX: &str = "anime:xwalk:tmdb:";
const XWALK_TMDB_MOVIE_PREFIX: &str = "anime:xwalk:tmdb-movie:";
const XWALK_AL_PREFIX: &str = "anime:xwalk:al:";
const XWALK_SPANS_PREFIX: &str = "anime:xwalk:spans:";
const XWALK_COURS_PREFIX: &str = "anime:xwalk:cours:";
const XWALK_NONE: &str = "none";
const XWALK_NEGATIVE_TTL_SECS: u64 = 24 * 3600;
const XWALK_POSITIVE_TTL_SECS: u64 = 30 * 24 * 3600;
/// Links are re-reconciled after this long (new sequels, new TMDb seasons).
const XWALK_SPANS_TTL_SECS: u64 = 12 * 3600;
/// Retry throttle for a show whose last reconcile could only write the
/// whole-show fallback (TMDb seasons unknown), or for a linked show missing a
/// span on the cour being opened: retried soon, never on every request.
const XWALK_SPANS_RETRY_SECS: u64 = 15 * 60;
/// Suffix on the spans stamp when only the whole-show fallback was written.
const SPANS_WHOLE_SUFFIX: &str = ":whole";
const LINK_CONFIDENCE: f64 = 0.9;
/// Lowest score a match may have (an exact synonym title + a year one off +
/// an ONA scores exactly this; anything weaker is not a match).
const MIN_MATCH_SCORE: i32 = 50;
/// Longest franchise walk when laying TMDb seasons over cours.
const MAX_LINKED_COURS: usize = 24;
/// How long a single-flight follower waits for the leader's result.
const FOLLOWER_WAIT: Duration = Duration::from_secs(8);
/// A page or a play waits this long for a show's seasons when none are known.
const SEASONS_WAIT: Duration = Duration::from_secs(3);
/// Background forward links (shelf score hydration) started per response.
pub(crate) const FORWARD_WARM_PER_CALL: usize = 2;
/// A show whose background forward link ended retryable (rate limited,
/// AniList unavailable) is not re-warmed for this long.
pub(crate) const FORWARD_WARM_COOLDOWN: Duration = Duration::from_secs(10 * 60);
/// Bound for the in-memory cooldown map (expired entries dropped when full).
const FORWARD_COOLDOWN_CAP: usize = 1024;

/// Outcome of one crosswalk search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum XwalkSearch {
    /// A unique strict match.
    Found(u64),
    /// At least one search ran and returned no (or only ambiguous) strict
    /// match: a genuine miss, safe to cache.
    NotFound,
    /// Nothing conclusive ran (no rate-limit slot, 429, transport error,
    /// provider missing): never cached, retried next time.
    Retryable,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct TmdbShowLite {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    seasons: Vec<TmdbSeasonLite>,
}

impl TmdbShowLite {
    fn year(&self) -> Option<u16> {
        self.first_air_date
            .as_deref()
            .and_then(|d| d.get(..4))
            .and_then(|y| y.parse().ok())
    }

    /// Regular seasons (`season_number >= 1`) with their episode counts, ascending.
    fn regular_seasons(&self) -> Vec<(u16, u32)> {
        let mut v: Vec<(u16, u32)> = self
            .seasons
            .iter()
            .filter(|s| s.season_number >= 1)
            .filter_map(|s| {
                Some((
                    u16::try_from(s.season_number).ok()?,
                    s.episode_count.unwrap_or(0),
                ))
            })
            .collect();
        v.sort_unstable();
        v
    }
}

#[derive(Debug, Default, Deserialize)]
struct TmdbSeasonLite {
    season_number: i32,
    #[serde(default)]
    episode_count: Option<u32>,
}

/// One main-line cour of a franchise, in spine order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CourShape {
    pub work_id: i64,
    pub episodes: Option<u32>,
    /// Still airing: AniList's planned total may run past what TMDb lists.
    pub releasing: bool,
}

/// Episodic main-line formats (the only works a TMDb TV show can link onto).
pub(crate) const fn is_episodic(kind: EntityKind) -> bool {
    matches!(
        kind,
        EntityKind::Cour | EntityKind::Series | EntityKind::Ona | EntityKind::Short
    )
}

/// Lay TMDb regular seasons (`(season_number, episode_count)`, ascending)
/// over franchise cours in order. Each cour consumes episodes from the current
/// TMDb season onward:
///
/// - one TMDb season per cour, or one flat TMDb season spanning several cours
///   (each cour gets one span, `work_ep_start = 1`);
/// - one long AniList entry spanning several TMDb seasons (Naruto Shippuden,
///   One Piece): one span per TMDb season with a cumulative `work_ep_start`;
/// - a trailing airing cour (unknown episode count, or a releasing cour whose
///   planned AniList total runs past what TMDb lists so far) claims the rest
///   of the current season and every later one; its last span stays
///   open-ended (`ep_end: None`) so newly aired episodes keep mapping.
///
/// Stops at the first cour that doesn't fit (more episodes than TMDb has left,
/// an empty season), so a mismatch never produces a wrong span.
pub(crate) fn lay_spans(seasons: &[(u16, u32)], cours: &[CourShape]) -> Vec<(i64, AliasSpan)> {
    let mut out = Vec::new();
    let mut s_idx = 0usize;
    let mut offset = 0u32;
    'cours: for (i, cour) in cours.iter().enumerate() {
        if s_idx >= seasons.len() {
            break;
        }
        let remaining: u64 = u64::from(seasons[s_idx].1.saturating_sub(offset))
            + seasons[s_idx + 1..]
                .iter()
                .map(|(_, c)| u64::from(*c))
                .sum::<u64>();
        let trailing = cours[i + 1..].iter().all(|c| c.episodes.is_none());
        let episodes = match cour.episodes {
            // Airing past TMDb's listing: lay it like an unknown-length cour.
            Some(n) if cour.releasing && trailing && u64::from(n) > remaining => None,
            other => other,
        };
        match episodes {
            Some(n) if n > 0 => {
                if u64::from(n) > remaining {
                    break;
                }
                let mut left = n;
                let mut work_ep = 1u32;
                let mut spans = Vec::new();
                while left > 0 {
                    let Some(&(season, season_eps)) = seasons.get(s_idx) else {
                        break 'cours;
                    };
                    if season_eps <= offset {
                        break 'cours;
                    }
                    let take = left.min(season_eps - offset);
                    spans.push(AliasSpan {
                        season: Some(season),
                        ep_start: Some(offset + 1),
                        ep_end: Some(offset + take),
                        work_ep_start: Some(work_ep),
                    });
                    left -= take;
                    work_ep += take;
                    offset += take;
                    if offset == season_eps {
                        s_idx += 1;
                        offset = 0;
                    }
                }
                out.extend(spans.into_iter().map(|s| (cour.work_id, s)));
            }
            None if trailing => {
                let mut work_ep = 1u32;
                while let Some(&(season, season_eps)) = seasons.get(s_idx) {
                    let last = s_idx + 1 == seasons.len();
                    if !last && season_eps <= offset {
                        s_idx += 1;
                        offset = 0;
                        continue;
                    }
                    out.push((
                        cour.work_id,
                        AliasSpan {
                            season: Some(season),
                            ep_start: Some(offset + 1),
                            ep_end: if last { None } else { Some(season_eps) },
                            work_ep_start: Some(work_ep),
                        },
                    ));
                    work_ep += season_eps.saturating_sub(offset);
                    s_idx += 1;
                    offset = 0;
                }
                break;
            }
            _ => break,
        }
    }
    out
}

/// Case/punctuation-insensitive title key (keeps CJK letters intact).
pub(crate) fn fold_title(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn year_score(found: Option<u16>, wanted: Option<u16>) -> Option<i32> {
    match (found, wanted) {
        (Some(a), Some(b)) if a == b => Some(30),
        (Some(a), Some(b)) if a.abs_diff(b) == 1 => Some(12),
        (Some(_), Some(_)) => None,
        _ => Some(0),
    }
}

/// Score an AniList search hit against a TMDb TV show; `None` = not the same
/// show. Requires an exact folded title match on any AniList title, a
/// first-air year within one (when both are known) and an episodic format:
/// films, OVAs, specials, franchises and extras are rejected outright.
pub(crate) fn score_candidate(
    hit: &WorkEvidence,
    wanted_titles: &[String],
    year: Option<u16>,
) -> Option<i32> {
    let kind_score = match hit.kind {
        EntityKind::Cour | EntityKind::Series => 20,
        EntityKind::Ona | EntityKind::Short => 10,
        EntityKind::Movie
        | EntityKind::Ova
        | EntityKind::Special
        | EntityKind::Franchise
        | EntityKind::Extra => {
            return None;
        }
    };
    let wanted: Vec<String> = wanted_titles
        .iter()
        .map(|t| fold_title(t))
        .filter(|t| !t.is_empty())
        .collect();
    if wanted.is_empty() {
        return None;
    }
    let mut titles: Vec<(TitleKind, String)> = hit
        .titles
        .iter()
        .map(|t| (t.kind, fold_title(&t.title)))
        .collect();
    titles.push((TitleKind::En, fold_title(&hit.title)));
    let best_title = titles
        .iter()
        .filter(|(_, t)| !t.is_empty() && wanted.contains(t))
        .map(|(kind, _)| match kind {
            TitleKind::En => 40,
            TitleKind::Romaji | TitleKind::Native => 36,
            TitleKind::Synonym | TitleKind::Alt => 28,
        })
        .max()?;
    let score = best_title + year_score(hit.year, year)? + kind_score;
    (score >= MIN_MATCH_SCORE).then_some(score)
}

/// Score an AniList search hit against a TMDb anime movie; `None` = not the
/// same film. Requires `EntityKind::Movie`, an exact folded title match on any
/// AniList title, and a release year within one (when both are known).
pub(crate) fn score_movie_candidate(
    hit: &WorkEvidence,
    wanted_titles: &[String],
    year: Option<u16>,
) -> Option<i32> {
    if hit.kind != EntityKind::Movie {
        return None;
    }
    let wanted: Vec<String> = wanted_titles
        .iter()
        .map(|t| fold_title(t))
        .filter(|t| !t.is_empty())
        .collect();
    if wanted.is_empty() {
        return None;
    }
    let mut titles: Vec<(TitleKind, String)> = hit
        .titles
        .iter()
        .map(|t| (t.kind, fold_title(&t.title)))
        .collect();
    titles.push((TitleKind::En, fold_title(&hit.title)));
    let best_title = titles
        .iter()
        .filter(|(_, t)| !t.is_empty() && wanted.contains(t))
        .map(|(kind, _)| match kind {
            TitleKind::En => 40,
            TitleKind::Romaji | TitleKind::Native => 36,
            TitleKind::Synonym | TitleKind::Alt => 28,
        })
        .max()?;
    let score = best_title + year_score(hit.year, year)? + 20;
    (score >= MIN_MATCH_SCORE).then_some(score)
}

/// The unique best `(id, score)` candidate, or `None` for no candidates or a
/// tie between distinct ids (ambiguous: never guessed).
pub(crate) fn unique_best(scores: &HashMap<u64, i32>) -> Option<u64> {
    let top = *scores.values().max()?;
    let mut winners = scores.iter().filter(|(_, s)| **s == top).map(|(id, _)| *id);
    let first = winners.next()?;
    winners.next().is_none().then_some(first)
}

/// One TMDb `/search/tv` result.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct TmdbTvHit {
    id: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    original_language: Option<String>,
    #[serde(default)]
    origin_country: Vec<String>,
    #[serde(default)]
    genre_ids: Vec<u32>,
}

#[derive(Debug, Default, Deserialize)]
struct TmdbTvSearch {
    #[serde(default)]
    results: Vec<TmdbTvHit>,
}

/// Score a TMDb TV search hit against an AniList franchise root's titles;
/// `None` = not the same show. Needs an exact folded `name` / `original_name`,
/// a year within one, and the TMDb Animation genre (16): a Japanese live-action
/// adaptation with the same title and year is never linked.
pub(crate) fn score_tmdb_hit(
    hit: &TmdbTvHit,
    wanted_titles: &[String],
    year: Option<u16>,
) -> Option<i32> {
    let wanted: Vec<String> = wanted_titles
        .iter()
        .map(|t| fold_title(t))
        .filter(|t| !t.is_empty())
        .collect();
    let name = hit
        .name
        .as_deref()
        .map(fold_title)
        .filter(|t| wanted.contains(t))
        .map(|_| 40);
    let original = hit
        .original_name
        .as_deref()
        .map(fold_title)
        .filter(|t| wanted.contains(t))
        .map(|_| 36);
    let title_score = name.max(original)?;
    if !hit.genre_ids.contains(&16) {
        return None;
    }
    let japanese = hit.original_language.as_deref() == Some("ja")
        || hit.origin_country.iter().any(|c| c == "JP");
    let found_year = hit
        .first_air_date
        .as_deref()
        .and_then(|d| d.get(..4))
        .and_then(|y| y.parse().ok());
    let score = title_score + year_score(found_year, year)? + if japanese { 20 } else { 10 };
    (score >= MIN_MATCH_SCORE).then_some(score)
}

fn tmdb_key(tmdb_id: u64) -> String {
    format!("{XWALK_TMDB_PREFIX}{tmdb_id}")
}

fn tmdb_movie_key(tmdb_id: u64) -> String {
    format!("{XWALK_TMDB_MOVIE_PREFIX}{tmdb_id}")
}

fn anilist_key(anilist_id: u64) -> String {
    format!("{XWALK_AL_PREFIX}{anilist_id}")
}

/// Cached crosswalk decision: `Some(Some(id))` a fresh positive, `Some(None)` a
/// fresh genuine miss, `None` nothing fresh.
async fn cached_decision(state: &BrainState, key: &str) -> Option<Option<u64>> {
    let (value, updated_at) = state.db.kv_get_with_updated_at(key).await.ok().flatten()?;
    if value == XWALK_NONE {
        return velvet_db::is_fresh(updated_at, Utc::now(), XWALK_NEGATIVE_TTL_SECS)
            .then_some(None);
    }
    let id = value.parse::<u64>().ok().filter(|&n| n > 0)?;
    velvet_db::is_fresh(updated_at, Utc::now(), XWALK_POSITIVE_TTL_SECS).then_some(Some(id))
}

async fn wait_for_leader(waiter: std::pin::Pin<Box<tokio::sync::futures::OwnedNotified>>) {
    let _ = tokio::time::timeout(FOLLOWER_WAIT, waiter).await;
}

pub(crate) async fn tmdb_show_lite(state: &BrainState, tmdb_id: u64) -> Option<TmdbShowLite> {
    if state.has_secret("tmdb")
        && let Ok(raw) = crate::series::tmdb_show_raw(state, tmdb_id).await
        && let Ok(show) = serde_json::from_str::<TmdbShowLite>(&raw)
    {
        return Some(show);
    }
    // No TMDb key (or TMDb down): the cached catalog copy still knows the
    // English title and year, enough for a strict title match.
    for id in [
        format!("anime:{tmdb_id}"),
        format!("series:{tmdb_id}"),
        format!("tv:{tmdb_id}"),
    ] {
        if let Ok(Some(item)) = state.db.get_catalog_item(&id).await {
            return Some(TmdbShowLite {
                name: Some(item.title),
                original_name: None,
                first_air_date: item.year.map(|y| format!("{y}-01-01")),
                seasons: Vec::new(),
            });
        }
    }
    None
}

/// AniList search for a TMDb show (its English and original names).
/// `background` searches use the reserved-capacity limiter so they never
/// starve interactive requests.
async fn search_anilist_for(
    state: &BrainState,
    show: &TmdbShowLite,
    background: bool,
) -> XwalkSearch {
    if !state
        .plugins
        .evidence_provider_ids()
        .iter()
        .any(|id| id == "anilist")
    {
        return XwalkSearch::Retryable;
    }
    let year = show.year();
    let mut queries: Vec<String> = Vec::new();
    for t in [show.name.as_deref(), show.original_name.as_deref()]
        .into_iter()
        .flatten()
    {
        let t = t.trim();
        if !t.is_empty()
            && t.len() <= 200
            && !queries.iter().any(|q| fold_title(q) == fold_title(t))
        {
            queries.push(t.to_string());
        }
    }
    if queries.is_empty() {
        return XwalkSearch::Retryable;
    }
    let mut scores: HashMap<u64, i32> = HashMap::new();
    let mut executed = false;
    let mut retryable = false;
    for query in &queries {
        if !crate::anime::acquire_anilist_slot_for(state, background) {
            retryable = true;
            break;
        }
        let op = velvet_plugins::EvidenceOp::Search {
            query: query.clone(),
            kind: Some(MediaKind::Anime),
        };
        let (res, _) = state
            .plugins
            .evidence(
                "anilist",
                &op,
                &velvet_plugins::EvidencePageRequest::default(),
            )
            .await;
        match res {
            Ok(page) => {
                executed = true;
                for hit in &page.works {
                    let Some(al) = hit.ids.anilist else { continue };
                    if let Some(score) = score_candidate(hit, &queries, year) {
                        let slot = scores.entry(al).or_insert(score);
                        *slot = (*slot).max(score);
                    }
                }
            }
            Err(velvet_plugins::EvidenceFailure::NotFound) => executed = true,
            Err(velvet_plugins::EvidenceFailure::RateLimited { retry_after }) => {
                crate::anime::note_anilist_rate_limit(state, retry_after);
                retryable = true;
                break;
            }
            Err(err) => {
                tracing::debug!(query, error = %err, "anilist crosswalk search failed");
                retryable = true;
            }
        }
    }
    decide(&scores, executed, retryable)
}

/// Turn collected scores into an outcome. Only a complete search decides: if
/// any query failed, hit a 429 or got no rate-limit slot, the result is
/// retryable (the missing query could have produced a better or tying
/// candidate). A complete search yields the unique best, or a genuine miss
/// (nothing matched, or distinct works tied for the top score).
pub(crate) fn decide(scores: &HashMap<u64, i32>, executed: bool, retryable: bool) -> XwalkSearch {
    if retryable || !executed {
        return XwalkSearch::Retryable;
    }
    match unique_best(scores) {
        Some(id) => XwalkSearch::Found(id),
        None => XwalkSearch::NotFound,
    }
}

/// TMDb `/search/tv` for an AniList franchise root (English, then Romaji).
async fn search_tmdb_for(state: &BrainState, titles: &[String], year: Option<u16>) -> XwalkSearch {
    let results = futures::future::join_all(titles.iter().take(2).map(|query| async move {
        state
            .tmdb_get_text(
                "/search/tv",
                &[
                    ("query", query.as_str()),
                    ("include_adult", "false"),
                    ("language", "en-US"),
                ],
            )
            .await
            .ok()
            .and_then(|raw| serde_json::from_str::<TmdbTvSearch>(&raw).ok())
    }))
    .await;
    let mut scores: HashMap<u64, i32> = HashMap::new();
    let mut executed = false;
    let mut retryable = false;
    for result in results {
        match result {
            Some(found) => {
                executed = true;
                for hit in &found.results {
                    if let Some(score) = score_tmdb_hit(hit, titles, year) {
                        let slot = scores.entry(hit.id).or_insert(score);
                        *slot = (*slot).max(score);
                    }
                }
            }
            None => retryable = true,
        }
    }
    decide(&scores, executed, retryable)
}

/// Main-line cours of the franchise from `start_work` onward (spine order:
/// prequels before sequels), skipping films, OVAs, specials and recaps.
async fn main_cours_from(state: &BrainState, start_work: i64) -> Vec<CourShape> {
    let Ok(spine) = state.db.franchise_spine(start_work).await else {
        return vec![CourShape {
            work_id: start_work,
            episodes: None,
            releasing: false,
        }];
    };
    let mut started = false;
    let mut out = Vec::new();
    for entry in &spine.entries {
        let w = &entry.work;
        if w.work_id == start_work {
            started = true;
        }
        if !started {
            continue;
        }
        if !is_episodic(w.entity_kind) {
            continue;
        }
        out.push(CourShape {
            work_id: w.work_id,
            episodes: w.episode_count.filter(|&n| n > 0),
            releasing: w.status == Some(WorkStatus::Releasing),
        });
        if out.len() >= MAX_LINKED_COURS {
            break;
        }
    }
    if out.is_empty() {
        out.push(CourShape {
            work_id: start_work,
            episodes: None,
            releasing: false,
        });
    }
    out
}

/// The franchise's first main cour (the spine root a TMDb show starts on).
/// `None` when the franchise has no episodic main cour (a film-only or
/// OVA-only franchise has no TMDb TV show to link).
async fn franchise_root_cour(state: &BrainState, work_id: i64) -> Option<i64> {
    let spine = state.db.franchise_spine(work_id).await.ok()?;
    spine
        .entries
        .iter()
        .find(|e| is_episodic(e.work.entity_kind))
        .map(|e| e.work.work_id)
}

/// True when `work_id` is an episodic main-line work.
async fn work_is_episodic(state: &BrainState, work_id: i64) -> bool {
    state
        .db
        .get_work(work_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|w| is_episodic(w.entity_kind))
}

fn spans_key(tmdb_id: u64) -> String {
    format!("{XWALK_SPANS_PREFIX}{tmdb_id}")
}

/// What the spans of a show were last laid over. AniList can add a part, or
/// Velvet can learn of one, long before the spans stamp expires.
fn cours_signature(cours: &[CourShape]) -> String {
    let part = |c: &CourShape| {
        let episodes = c.episodes.unwrap_or(0);
        format!("{}:{episodes}:{}", c.work_id, u8::from(c.releasing))
    };
    cours.iter().map(part).collect::<Vec<_>>().join(",")
}

/// The spine root a linked TMDb show starts on, from its spans stamp.
async fn linked_root(state: &BrainState, tmdb_id: u64) -> Option<i64> {
    let (value, _) = state
        .db
        .kv_get_with_updated_at(&spans_key(tmdb_id))
        .await
        .ok()
        .flatten()?;
    value.trim_end_matches(SPANS_WHOLE_SUFFIX).parse().ok()
}

/// Inside the crosswalk write lock: the work of *another* franchise that
/// `tmdb_id` is already linked to (an existing link is never re-pointed).
async fn foreign_link(state: &BrainState, tmdb_id: u64, root: i64) -> Option<i64> {
    let other = state
        .db
        .native_work_ids_for_media(&[format!("anime:{tmdb_id}").as_str()])
        .await
        .ok()
        .and_then(|m| m.into_values().next())?;
    let members: HashSet<i64> = state
        .db
        .franchise_spine(root)
        .await
        .map(|s| s.entries.iter().map(|e| e.work.work_id).collect())
        .unwrap_or_default();
    (other != root && !members.contains(&other)).then_some(other)
}

fn crosswalk_alias(tmdb_id: u64, work_id: i64, span: Option<AliasSpan>) -> EntityAlias {
    let mut alias = EntityAlias::new("tmdb", "tv", tmdb_id.to_string(), work_id);
    alias.span = span;
    alias.confidence = LINK_CONFIDENCE;
    alias.provenance = CROSSWALK_PROVENANCE.into();
    alias.state = AliasState::Confirmed;
    alias
}

/// Reverse linking runs inside a timeout. Arm before the database write
/// (even cancellation during COMMIT can leave a new mapping on disk).
/// A known no-op disarms the guard without touching warm answers.
struct NumberingWrite<'a> {
    state: &'a BrainState,
    pending: Option<velvet_db::radar::InventoryChanges>,
    retired: bool,
}

impl NumberingWrite<'_> {
    fn retire(&mut self) {
        if !self.retired
            && let Some(changes) = &self.pending
        {
            self.state.watch.retire_numbering(changes, || {
                self.state.prefetch.clear_inventory(changes);
                self.state.preflight.forget_native_numbering(Some(changes));
                self.state.seasons.forget_numbering(Some(changes));
            });
            self.retired = true;
        }
    }
}

impl Drop for NumberingWrite<'_> {
    fn drop(&mut self) {
        self.retire();
        if let Some(changes) = self.pending.take() {
            self.state.radar.defer_inventory(changes);
        }
    }
}

/// Write (or refresh) the crosswalk aliases of one TMDb show onto the spine
/// that starts at `root_work`: the laid spans when TMDb's seasons are known,
/// else a whole-show alias on the root cour. The database swaps the mappings
/// atomically and keeps known-good spans when TMDb is unreachable.
///
/// The spans stamp is marked fresh only when real spans exist; a whole-show
/// fallback is stamped `:whole` and retried after [`XWALK_SPANS_RETRY_SECS`].
/// Callers hold [`BrainState::crosswalk_write`].
pub(crate) async fn reconcile_links(
    state: &BrainState,
    tmdb_id: u64,
    show: Option<&TmdbShowLite>,
    root_work: i64,
) {
    let cours = main_cours_from(state, root_work).await;
    let seasons = show.map(TmdbShowLite::regular_seasons).unwrap_or_default();
    let laid = lay_spans(&seasons, &cours);
    let whole_only = laid.is_empty();
    let desired = if whole_only {
        vec![crosswalk_alias(tmdb_id, root_work, None)]
    } else {
        laid.into_iter()
            .map(|(w, s)| crosswalk_alias(tmdb_id, w, Some(s)))
            .collect()
    };
    // Expand the old owners while the show still points to them, plus the
    // proposed new owners. No alias lookup can then interrupt invalidation.
    let mut ids = vec![format!("anime:{tmdb_id}")];
    ids.extend(desired.iter().map(|a| format!("work:{}", a.work_id)));
    let changes = match state.db.radar_inventory_changes(&ids).await {
        Ok(changes) => changes,
        Err(error) => {
            tracing::debug!(tmdb_id, %error, "could not scope crosswalk update");
            return;
        }
    };
    let mut write = NumberingWrite {
        state,
        pending: Some(changes),
        retired: false,
    };
    let result = state.db.reconcile_anime_crosswalk(tmdb_id, &desired).await;
    if let Ok(changed) = &result
        && !changed.is_empty()
    {
        write.retire();
        if let Err(error) = state
            .publish_radar_inventory(write.pending.as_ref().unwrap())
            .await
        {
            tracing::warn!(tmdb_id, %error, "deferring crosswalk Radar refresh");
        } else {
            write.pending = None;
        }
    } else {
        write.pending = None;
        if let Err(err) = &result {
            tracing::debug!(tmdb_id, error = %err, "crosswalk alias write failed");
        }
    }
    drop(write);
    let stamp = if whole_only || result.is_err() {
        format!("{root_work}{SPANS_WHOLE_SUFFIX}")
    } else {
        root_work.to_string()
    };
    let _ = state.db.kv_set(&spans_key(tmdb_id), &stamp).await;
    let _ = state
        .db
        .kv_set(
            &format!("{XWALK_COURS_PREFIX}{tmdb_id}"),
            &cours_signature(&cours),
        )
        .await;
}

/// Re-reconcile a linked show when its spans are stale (the AniList side may
/// have learned new sequels, TMDb may have added seasons), when only a
/// whole-show fallback exists, or — with `missing_span` — when the cour being
/// opened has no span yet. The last two retry on the short throttle. A
/// franchise that gained or lost a part is refreshed at once. Never blocks
/// behind another refresh of the same show.
async fn refresh_links_if_stale(
    state: &BrainState,
    tmdb_id: u64,
    root_work: i64,
    missing_span: bool,
) {
    let key = spans_key(tmdb_id);
    if let Ok(Some((value, updated_at))) = state.db.kv_get_with_updated_at(&key).await {
        let whole = value.ends_with(SPANS_WHOLE_SUFFIX);
        let ttl = if whole || missing_span {
            XWALK_SPANS_RETRY_SECS
        } else {
            XWALK_SPANS_TTL_SECS
        };
        if velvet_db::is_fresh(updated_at, Utc::now(), ttl) {
            let laid = state
                .db
                .kv_get(&format!("{XWALK_COURS_PREFIX}{tmdb_id}"))
                .await
                .ok()
                .flatten();
            let cours = main_cours_from(state, root_work).await;
            if laid.as_deref() == Some(cours_signature(&cours).as_str()) {
                return;
            }
        }
    }
    let SingleFlight::Leader(_guard) = crate::anime::enter_single_flight(state, &key) else {
        return;
    };
    if let Some(al) = anilist_id_of(state, root_work).await {
        let _ = crate::anime::hydrate_anilist_work(state, al).await;
    }
    let show = tmdb_show_lite(state, tmdb_id).await;
    let _write = state.crosswalk_write.lock().await;
    if foreign_link(state, tmdb_id, root_work).await.is_some() {
        return;
    }
    reconcile_links(state, tmdb_id, show.as_ref(), root_work).await;
}

/// The AniList Franchise Spine root cour for a TMDb anime show, linking it on
/// first use. `None` when AniList has no strict match (or is unavailable):
/// callers fall back to the legacy TMDb series view. `background` callers
/// (shelf score warming) search with the reserved-capacity limiter.
pub(crate) async fn link_tmdb_show(
    state: &BrainState,
    tmdb_id: u64,
    background: bool,
) -> Option<i64> {
    if tmdb_id == 0 {
        return None;
    }
    let media_id = format!("anime:{tmdb_id}");
    let linked = |found: HashMap<String, i64>| found.get(&media_id).copied();
    // Only episodic works resolve here (the db filters films / OVAs), so a
    // poisoned link onto a non-episodic work is ignored and re-resolved.
    if let Some(wid) = state
        .db
        .native_work_ids_for_media(&[media_id.as_str()])
        .await
        .ok()
        .and_then(linked)
    {
        let root = linked_root(state, tmdb_id).await.unwrap_or(wid);
        refresh_links_if_stale(state, tmdb_id, root, false).await;
        return Some(wid);
    }
    let key = tmdb_key(tmdb_id);
    let _guard = match crate::anime::enter_single_flight(state, &key) {
        SingleFlight::Leader(guard) => guard,
        SingleFlight::Follower(waiter) => {
            wait_for_leader(waiter).await;
            return state
                .db
                .native_work_ids_for_media(&[media_id.as_str()])
                .await
                .ok()
                .and_then(linked);
        }
    };
    let cached = cached_decision(state, &key).await;
    if cached == Some(None) {
        return None;
    }
    let show = tmdb_show_lite(state, tmdb_id).await;
    // A cached positive onto a non-episodic work (written before the format
    // guards) is ignored and searched again.
    let mut cached_root = None;
    if let Some(al) = cached.flatten()
        && let Some(root) = crate::anime::hydrate_anilist_work_for(state, al, background).await
        && work_is_episodic(state, root).await
    {
        cached_root = Some((al, root));
    }
    let outcome = match cached_root {
        Some((al, _)) => XwalkSearch::Found(al),
        None => match &show {
            Some(show) => search_anilist_for(state, show, background).await,
            None => XwalkSearch::Retryable,
        },
    };
    match outcome {
        XwalkSearch::Found(anilist_id) => {
            // The matched cour is where this TMDb show starts (title + first-air
            // year), even when the franchise has earlier entries.
            let root = match cached_root {
                Some((_, root)) => root,
                None => {
                    crate::anime::hydrate_anilist_work_for(state, anilist_id, background).await?
                }
            };
            if !work_is_episodic(state, root).await {
                return None;
            }
            let _write = state.crosswalk_write.lock().await;
            // A concurrent reverse link may have claimed this show meanwhile.
            if let Some(other) = foreign_link(state, tmdb_id, root).await {
                return Some(other);
            }
            let _ = state.db.kv_set(&key, &anilist_id.to_string()).await;
            reconcile_links(state, tmdb_id, show.as_ref(), root).await;
            Some(root)
        }
        XwalkSearch::NotFound => {
            let _ = state.db.kv_set(&key, XWALK_NONE).await;
            None
        }
        XwalkSearch::Retryable => None,
    }
}

#[derive(Debug, Default, Deserialize)]
struct TmdbMovieGenreLite {
    #[serde(default)]
    id: u32,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Default, Deserialize)]
struct TmdbMovieLite {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    original_title: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    original_language: Option<String>,
    #[serde(default)]
    genres: Vec<TmdbMovieGenreLite>,
}

impl TmdbMovieLite {
    fn year(&self) -> Option<u16> {
        self.release_date
            .as_deref()
            .and_then(|d| d.get(..4))
            .and_then(|y| y.parse().ok())
    }

    fn is_japanese_animation(&self) -> bool {
        let is_ja = self
            .original_language
            .as_deref()
            .is_some_and(|l| l.eq_ignore_ascii_case("ja") || l.eq_ignore_ascii_case("jpn"));
        let is_anim = self.genres.iter().any(|g| {
            g.id == 16
                || g.name.eq_ignore_ascii_case("animation")
                || g.name.eq_ignore_ascii_case("anime")
        });
        is_ja && is_anim
    }
}

async fn tmdb_movie_lite(
    state: &BrainState,
    tmdb_id: u64,
    fallback_title: &str,
    fallback_year: Option<u16>,
    fallback_lang: Option<&str>,
    fallback_genres: &[String],
) -> Option<TmdbMovieLite> {
    let mut title = (!fallback_title.trim().is_empty()).then(|| fallback_title.trim().to_string());
    let mut year = fallback_year;
    let mut lang = fallback_lang.map(str::to_owned);
    let mut genres: Vec<TmdbMovieGenreLite> = fallback_genres
        .iter()
        .map(|name| TmdbMovieGenreLite {
            id: 0,
            name: name.clone(),
        })
        .collect();

    if let Ok(Some(item)) = state.db.get_catalog_item(&format!("movie:{tmdb_id}")).await {
        if title.is_none() && !item.title.trim().is_empty() {
            title = Some(item.title);
        }
        if year.is_none() {
            year = item.year;
        }
        if lang.is_none() {
            lang = item.original_language;
        }
        if genres.is_empty() {
            genres = item
                .genres
                .into_iter()
                .map(|name| TmdbMovieGenreLite { id: 0, name })
                .collect();
        }
    }

    // Fast reject: if language is known and not Japanese, or genres are known and
    // do not include Animation/Anime, never hit TMDb or AniList.
    if let Some(ref l) = lang
        && !l.eq_ignore_ascii_case("ja")
        && !l.eq_ignore_ascii_case("jpn")
    {
        return None;
    }
    if !genres.is_empty()
        && !genres.iter().any(|g| {
            g.id == 16
                || g.name.eq_ignore_ascii_case("animation")
                || g.name.eq_ignore_ascii_case("anime")
        })
    {
        return None;
    }

    // Fetch lightweight TMDb movie details when we need original_title, genres, or language.
    if state.has_secret("tmdb") {
        let path = format!("/movie/{tmdb_id}");
        if let Ok(raw) = state.tmdb_get_text(&path, &[("language", "en-US")]).await
            && let Ok(mut movie) = serde_json::from_str::<TmdbMovieLite>(&raw)
        {
            if movie
                .title
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            {
                movie.title = title;
            }
            if movie.release_date.is_none()
                && let Some(y) = year
            {
                movie.release_date = Some(format!("{y}-01-01"));
            }
            return movie.is_japanese_animation().then_some(movie);
        }
    }

    let movie = TmdbMovieLite {
        title,
        original_title: None,
        release_date: year.map(|y| format!("{y}-01-01")),
        original_language: lang,
        genres,
    };
    movie.is_japanese_animation().then_some(movie)
}

async fn search_anilist_movie_for(
    state: &BrainState,
    movie: &TmdbMovieLite,
    background: bool,
) -> XwalkSearch {
    if !state
        .plugins
        .evidence_provider_ids()
        .iter()
        .any(|id| id == "anilist")
    {
        return XwalkSearch::Retryable;
    }
    let year = movie.year();
    let mut queries: Vec<String> = Vec::new();
    for t in [movie.title.as_deref(), movie.original_title.as_deref()]
        .into_iter()
        .flatten()
    {
        let t = t.trim();
        if !t.is_empty()
            && t.len() <= 200
            && !queries.iter().any(|q| fold_title(q) == fold_title(t))
        {
            queries.push(t.to_string());
        }
    }
    if queries.is_empty() {
        return XwalkSearch::Retryable;
    }
    let mut scores: HashMap<u64, i32> = HashMap::new();
    let mut executed = false;
    let mut retryable = false;
    for query in &queries {
        if !crate::anime::acquire_anilist_slot_for(state, background) {
            retryable = true;
            break;
        }
        let op = velvet_plugins::EvidenceOp::Search {
            query: query.clone(),
            kind: Some(MediaKind::Movie),
        };
        let (res, _) = state
            .plugins
            .evidence(
                "anilist",
                &op,
                &velvet_plugins::EvidencePageRequest::default(),
            )
            .await;
        match res {
            Ok(page) => {
                executed = true;
                for hit in &page.works {
                    let Some(al) = hit.ids.anilist else { continue };
                    if let Some(score) = score_movie_candidate(hit, &queries, year) {
                        let slot = scores.entry(al).or_insert(score);
                        *slot = (*slot).max(score);
                    }
                }
            }
            Err(velvet_plugins::EvidenceFailure::NotFound) => executed = true,
            Err(velvet_plugins::EvidenceFailure::RateLimited { retry_after }) => {
                crate::anime::note_anilist_rate_limit(state, retry_after);
                retryable = true;
                break;
            }
            Err(err) => {
                tracing::debug!(query, error = %err, "anilist movie crosswalk search failed");
                retryable = true;
            }
        }
    }
    decide(&scores, executed, retryable)
}

async fn work_is_movie(state: &BrainState, work_id: i64) -> bool {
    state
        .db
        .get_work(work_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|w| w.entity_kind == EntityKind::Movie)
}

pub(crate) async fn tmdb_movie_work(state: &BrainState, tmdb_id: u64) -> Option<i64> {
    match state
        .db
        .scrape_resolve_work("tmdb", "movie", &tmdb_id.to_string(), None)
        .await
    {
        Ok(Some(velvet_db::Resolution::Resolved(resolved))) => Some(resolved.work_id),
        _ => None,
    }
}

/// Link a Japanese animated TMDb movie (`movie:{tmdb_id}`) to its AniList
/// `EntityKind::Movie` work so anime movies receive SeaDex curation and Nyaa
/// scrapes while staying in `Domain::Movie`. Strictly rejects non-Japanese or
/// non-animated films before touching AniList.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn link_tmdb_movie(
    state: &BrainState,
    tmdb_id: u64,
    existing_work: Option<i64>,
    fallback_title: &str,
    fallback_year: Option<u16>,
    fallback_lang: Option<&str>,
    fallback_genres: &[String],
    background: bool,
    caller_key: Option<&crate::prefetch::ResolveKey>,
) -> Option<i64> {
    if tmdb_id == 0 {
        return None;
    }
    let key = tmdb_movie_key(tmdb_id);
    let _guard = match crate::anime::enter_single_flight(state, &key) {
        SingleFlight::Leader(guard) => guard,
        SingleFlight::Follower(waiter) => {
            wait_for_leader(waiter).await;
            return tmdb_movie_work(state, tmdb_id).await;
        }
    };
    let cached = cached_decision(state, &key).await;
    if cached == Some(None) {
        return None;
    }
    if let Some(wid) = existing_work
        && anilist_id_of(state, wid).await.is_some()
    {
        return Some(wid);
    }
    let mut cached_work = None;
    if let Some(al) = cached.flatten() {
        if let Some(wid) = existing_work {
            cached_work = Some((al, wid));
        } else if let Some(wid) =
            crate::anime::hydrate_anilist_work_for(state, al, background).await
            && work_is_movie(state, wid).await
        {
            cached_work = Some((al, wid));
        }
    }
    let outcome = match cached_work {
        Some((al, _)) => XwalkSearch::Found(al),
        None => {
            let movie = tmdb_movie_lite(
                state,
                tmdb_id,
                fallback_title,
                fallback_year,
                fallback_lang,
                fallback_genres,
            )
            .await?;
            search_anilist_movie_for(state, &movie, background).await
        }
    };
    match outcome {
        XwalkSearch::Found(anilist_id) => {
            if let Some(wid) = existing_work {
                // Pre-existing TMDb movie work (e.g. seeded from watch history) without an
                // AniList alias: attach the confirmed AniList alias in-place so `tmdb:movie`
                // stays uniquely resolved and preserves existing history/pins.
                let _write = state.crosswalk_write.lock().await;
                let resolve_write = state
                    .prefetch
                    .begin_movie_alias_write(tmdb_id, anilist_id, wid);
                let _ = state.db.kv_set(&key, &anilist_id.to_string()).await;
                let mut alias = EntityAlias::new("anilist", "anime", anilist_id.to_string(), wid);
                alias.confidence = LINK_CONFIDENCE;
                alias.provenance = CROSSWALK_PROVENANCE.into();
                alias.state = AliasState::Confirmed;
                if let Err(err) = state.db.upsert_alias(&alias).await {
                    tracing::debug!(tmdb_id, work_id = wid, error = %err, "movie crosswalk anilist alias write failed");
                    return None;
                }
                resolve_write.commit_alias_except(caller_key);
                return Some(wid);
            }
            let work_id = match cached_work {
                Some((_, wid)) => wid,
                None => {
                    crate::anime::hydrate_anilist_work_for(state, anilist_id, background).await?
                }
            };
            if !work_is_movie(state, work_id).await {
                return None;
            }
            let _write = state.crosswalk_write.lock().await;
            let resolve_write = state
                .prefetch
                .begin_movie_alias_write(tmdb_id, anilist_id, work_id);
            let _ = state.db.kv_set(&key, &anilist_id.to_string()).await;
            let mut alias = EntityAlias::new("tmdb", "movie", tmdb_id.to_string(), work_id);
            alias.confidence = LINK_CONFIDENCE;
            alias.provenance = CROSSWALK_PROVENANCE.into();
            alias.state = AliasState::Confirmed;
            if let Err(err) = state.db.upsert_alias(&alias).await {
                tracing::debug!(tmdb_id, work_id, error = %err, "movie crosswalk alias write failed");
                return None;
            }
            resolve_write.commit_alias_except(caller_key);
            Some(work_id)
        }
        XwalkSearch::NotFound => {
            let _ = state.db.kv_set(&key, XWALK_NONE).await;
            None
        }
        XwalkSearch::Retryable => None,
    }
}

/// The TMDb show of an AniList-discovered work (This Season, Studios, Genres),
/// linking it on first use through TMDb `/search/tv` on the franchise root
/// cour's English / Romaji titles. Needs a TMDb key; `None` when TMDb has no
/// strict match, and always `None` for a non-episodic work (a standalone film,
/// OVA or special never links to a TMDb TV show). A TMDb show already linked
/// to another franchise is never re-pointed.
pub(crate) async fn link_anilist_work_to_tmdb(state: &BrainState, work_id: i64) -> Option<u64> {
    finish_reverse_link(state, work_id, None, None).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReverseRoot {
    work: i64,
    anilist: u64,
}

enum ReverseTarget {
    Linked(u64, Option<AliasSpan>),
    Earlier(u64, i64),
    Search(ReverseRoot),
}

async fn reverse_target(state: &BrainState, work_id: i64) -> Option<ReverseTarget> {
    if !work_is_episodic(state, work_id).await {
        return None;
    }
    if let Some((tmdb, span)) = tmdb_link_for_work(state, work_id).await {
        return Some(ReverseTarget::Linked(tmdb, span));
    }
    if !state.has_secret("tmdb") {
        return None;
    }
    let spine = state.db.franchise_spine(work_id).await.ok()?;
    let root = spine
        .entries
        .iter()
        .find(|e| is_episodic(e.work.entity_kind))?
        .work
        .work_id;
    // Walk backward from the requested cour so a spine `A -> B -> C` where A
    // and B have distinct TMDb shows refreshes B's show for unspanned C.
    if let Some(pos) = spine.entries.iter().position(|e| e.work.work_id == work_id) {
        for prev in spine.entries[..pos].iter().rev() {
            if !is_episodic(prev.work.entity_kind) {
                continue;
            }
            if let Some((tmdb, _)) = tmdb_link_for_work(state, prev.work.work_id).await {
                let show_root = linked_root(state, tmdb).await.unwrap_or(prev.work.work_id);
                return Some(ReverseTarget::Earlier(tmdb, show_root));
            }
        }
    }
    Some(ReverseTarget::Search(ReverseRoot {
        work: root,
        anilist: anilist_id_of(state, root).await?,
    }))
}

#[derive(PartialEq, Eq)]
struct ReverseQuery {
    titles: Vec<String>,
    year: Option<u16>,
}

impl ReverseQuery {
    async fn load(state: &BrainState, root: i64) -> Option<Self> {
        let work = state.db.get_work(root).await.ok().flatten()?;
        Some(Self {
            titles: search_titles(state, root).await,
            year: work.year,
        })
    }

    async fn search(&self, state: &BrainState) -> XwalkSearch {
        search_tmdb_for(state, &self.titles, self.year).await
    }
}

/// A read-ahead result, not a link decision. Retain the normal single-flight
/// ownership until the hydrated spine can confirm the root and query.
pub(crate) struct PreparedReverseSearch {
    root: ReverseRoot,
    guard: SingleFlightGuard,
    query: ReverseQuery,
    result: XwalkSearch,
}

pub(crate) async fn prepare_reverse_search(
    state: &BrainState,
    work_id: i64,
) -> Option<PreparedReverseSearch> {
    let ReverseTarget::Search(root) = reverse_target(state, work_id).await? else {
        return None;
    };
    let key = anilist_key(root.anilist);
    let SingleFlight::Leader(guard) = crate::anime::enter_single_flight(state, &key) else {
        return None;
    };
    if cached_decision(state, &key).await.is_some() {
        return None;
    }
    let query = ReverseQuery::load(state, root.work).await?;
    let result = query.search(state).await;
    Some(PreparedReverseSearch {
        root,
        guard,
        query,
        result,
    })
}

pub(crate) async fn finish_reverse_link(
    state: &BrainState,
    work_id: i64,
    prepared: Option<PreparedReverseSearch>,
    detail_candidate: Option<tokio::sync::oneshot::Sender<u64>>,
) -> Option<u64> {
    let found = link_through_franchise(state, work_id, prepared, detail_candidate).await;
    if let Some((tmdb, _)) = tmdb_link_for_work(state, work_id).await {
        return Some(tmdb);
    }
    link_by_own_title(state, work_id).await.or(found)
}

/// One franchise can be several TMDb shows (*Dragon Ball*, *Kai*, *Super*).
/// A cour no season of the franchise's show covers is looked up by its own
/// title. Only a TMDb show nothing is linked to yet can start there.
async fn link_by_own_title(state: &BrainState, work_id: i64) -> Option<u64> {
    if !state.has_secret("tmdb")
        || !work_is_episodic(state, work_id).await
        || franchise_root_cour(state, work_id).await? == work_id
    {
        return None;
    }
    let anilist = anilist_id_of(state, work_id).await?;
    let key = anilist_key(anilist);
    let SingleFlight::Leader(_guard) = crate::anime::enter_single_flight(state, &key) else {
        return None;
    };
    let outcome = match cached_decision(state, &key).await {
        Some(None) => return None,
        Some(Some(tmdb)) => XwalkSearch::Found(tmdb),
        None => {
            ReverseQuery::load(state, work_id)
                .await?
                .search(state)
                .await
        }
    };
    let XwalkSearch::Found(tmdb) = outcome else {
        if outcome == XwalkSearch::NotFound {
            let _ = state.db.kv_set(&key, XWALK_NONE).await;
        }
        return None;
    };
    let show = tmdb_show_lite(state, tmdb).await;
    let _write = state.crosswalk_write.lock().await;
    let taken = state
        .db
        .aliases_for_external("tmdb", "tv", &tmdb.to_string())
        .await
        .ok()?
        .iter()
        .any(|a| a.state == AliasState::Confirmed);
    if taken {
        let _ = state.db.kv_set(&key, XWALK_NONE).await;
        return None;
    }
    let _ = state.db.kv_set(&key, &tmdb.to_string()).await;
    let _ = state.db.kv_set(&tmdb_key(tmdb), &anilist.to_string()).await;
    reconcile_links(state, tmdb, show.as_ref(), work_id).await;
    Some(tmdb)
}

async fn link_through_franchise(
    state: &BrainState,
    work_id: i64,
    prepared: Option<PreparedReverseSearch>,
    detail_candidate: Option<tokio::sync::oneshot::Sender<u64>>,
) -> Option<u64> {
    let root = match reverse_target(state, work_id).await? {
        ReverseTarget::Linked(tmdb, span) => {
            drop(prepared);
            if state.has_secret("tmdb") {
                let root = match linked_root(state, tmdb).await {
                    Some(root) => Some(root),
                    None => franchise_root_cour(state, work_id).await,
                };
                if let Some(root) = root {
                    refresh_links_if_stale(state, tmdb, root, span.is_none()).await;
                }
            }
            return Some(tmdb);
        }
        ReverseTarget::Earlier(tmdb, root) => {
            drop(prepared);
            refresh_links_if_stale(state, tmdb, root, true).await;
            return Some(tmdb);
        }
        ReverseTarget::Search(root) => root,
    };
    let anilist_root = root.anilist;
    let key = anilist_key(anilist_root);
    let (_guard, preliminary) = match prepared.filter(|p| p.root == root) {
        Some(PreparedReverseSearch {
            guard,
            query,
            result,
            ..
        }) => (guard, Some((query, result))),
        None => match crate::anime::enter_single_flight(state, &key) {
            SingleFlight::Leader(guard) => (guard, None),
            SingleFlight::Follower(waiter) => {
                wait_for_leader(waiter).await;
                return tmdb_link_for_work(state, work_id).await.map(|(t, _)| t);
            }
        },
    };
    let root = root.work;
    let outcome = match cached_decision(state, &key).await {
        Some(None) => return None,
        Some(Some(tmdb)) => XwalkSearch::Found(tmdb),
        None => {
            let query = ReverseQuery::load(state, root).await?;
            match preliminary {
                Some((previous, result)) if previous == query => result,
                _ => query.search(state).await,
            }
        }
    };
    match outcome {
        XwalkSearch::Found(tmdb) => {
            // A root detail can start fetching art and the likely first
            // season while the show summary (needed to lay spans) is in
            // flight. These results do not create or authorize a link.
            if let Some(ready) = detail_candidate
                && root == work_id
                && foreign_link(state, tmdb, root).await.is_none()
            {
                let _ = ready.send(tmdb);
            }
            let show = tmdb_show_lite(state, tmdb).await;
            // Serialized with the forward direction and refreshes; the
            // conflict check runs inside the lock so two directions can never
            // both claim one TMDb show.
            let _write = state.crosswalk_write.lock().await;
            if foreign_link(state, tmdb, root).await.is_some() {
                tracing::debug!(
                    tmdb,
                    work_id,
                    "TMDb show already linked to another franchise"
                );
                let _ = state.db.kv_set(&key, XWALK_NONE).await;
                return None;
            }
            let _ = state.db.kv_set(&key, &tmdb.to_string()).await;
            let _ = state
                .db
                .kv_set(&tmdb_key(tmdb), &anilist_root.to_string())
                .await;
            reconcile_links(state, tmdb, show.as_ref(), root).await;
            Some(tmdb)
        }
        XwalkSearch::NotFound => {
            let _ = state.db.kv_set(&key, XWALK_NONE).await;
            None
        }
        XwalkSearch::Retryable => None,
    }
}

/// Latin titles TMDb can match: English first, then Romaji, then synonyms.
async fn search_titles(state: &BrainState, work_id: i64) -> Vec<String> {
    let mut titles = state.db.work_titles(work_id).await.unwrap_or_default();
    titles.sort_by_key(|t| match t.title_kind {
        TitleKind::En => 0,
        TitleKind::Romaji => 1,
        TitleKind::Synonym | TitleKind::Alt => 2,
        TitleKind::Native => 3,
    });
    let mut out: Vec<String> = Vec::new();
    for t in titles {
        let title = t.title.trim();
        if !title.is_empty() && !out.iter().any(|o| fold_title(o) == fold_title(title)) {
            out.push(title.to_string());
        }
    }
    out
}

/// Warm reverse links for AniList lens cards off the request path (bounded per
/// page, one job per work), so the next load has TMDb art and stills.
pub(crate) fn spawn_reverse_link_warm(state: &std::sync::Arc<BrainState>, work_ids: Vec<i64>) {
    if work_ids.is_empty() || !state.has_secret("tmdb") {
        return;
    }
    let mut seen = HashSet::new();
    for work_id in work_ids.into_iter().filter(|w| seen.insert(*w)).take(4) {
        let job = format!("xwalk-reverse:{work_id}");
        let Some(job_guard) = state.try_begin_job(&job) else {
            continue;
        };
        let state = state.clone();
        tokio::spawn(async move {
            let _job_guard = job_guard;
            let _ = link_anilist_work_to_tmdb(&state, work_id).await;
        });
    }
}

/// The cached forward (TMDb → AniList) decision for a TMDb anime show:
/// `Some(None)` is a fresh confirmed miss (AniList has no strict match),
/// `Some(Some(al))` a fresh match, `None` nothing decided yet.
pub(crate) async fn forward_decision(state: &BrainState, tmdb_id: u64) -> Option<Option<u64>> {
    cached_decision(state, &tmdb_key(tmdb_id)).await
}

/// Is `tmdb_id` cooling down after a retryable background link?
fn forward_cooling(state: &BrainState, tmdb_id: u64, now: std::time::Instant) -> bool {
    let mut map = state
        .xwalk_forward_cooldown
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match map.get(&tmdb_id) {
        Some(at) if now.duration_since(*at) < FORWARD_WARM_COOLDOWN => true,
        Some(_) => {
            map.remove(&tmdb_id);
            false
        }
        None => false,
    }
}

fn note_forward_retryable(state: &BrainState, tmdb_id: u64) {
    let now = std::time::Instant::now();
    let mut map = state
        .xwalk_forward_cooldown
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() >= FORWARD_COOLDOWN_CAP {
        map.retain(|_, at| now.duration_since(*at) < FORWARD_WARM_COOLDOWN);
        if map.len() >= FORWARD_COOLDOWN_CAP {
            map.clear();
        }
    }
    map.insert(tmdb_id, now);
}

/// Warm forward links (TMDb → AniList) for uncrosswalked TMDb anime shelf
/// cards off the request path, so the next load shows the AniList score.
/// Deduplicated, at most [`FORWARD_WARM_PER_CALL`] per response, one job per
/// show (`xwalk-forward:<tmdb>`), searching with the background AniList
/// budget. Skipped without a TMDb key and for confirmed misses; a show whose
/// link ended retryable cools down for [`FORWARD_WARM_COOLDOWN`].
pub(crate) fn spawn_forward_link_warm(state: &std::sync::Arc<BrainState>, tmdb_ids: Vec<u64>) {
    if tmdb_ids.is_empty() || !state.has_secret("tmdb") {
        return;
    }
    let now = std::time::Instant::now();
    let mut seen = HashSet::new();
    let mut started = 0usize;
    for tmdb_id in tmdb_ids {
        if started >= FORWARD_WARM_PER_CALL {
            break;
        }
        if tmdb_id == 0 || !seen.insert(tmdb_id) || forward_cooling(state, tmdb_id, now) {
            continue;
        }
        let job = format!("xwalk-forward:{tmdb_id}");
        let Some(job_guard) = state.try_begin_job(&job) else {
            continue;
        };
        started += 1;
        let state = state.clone();
        tokio::spawn(async move {
            let _job_guard = job_guard;
            if forward_decision(&state, tmdb_id).await != Some(None)
                && link_tmdb_show(&state, tmdb_id, true).await.is_none()
                && forward_decision(&state, tmdb_id).await != Some(None)
            {
                // Neither linked nor a confirmed miss: rate limited, AniList
                // or TMDb unavailable. Back off instead of retrying per page.
                note_forward_retryable(&state, tmdb_id);
            }
        });
    }
}

pub(crate) async fn anilist_id_of(state: &BrainState, work_id: i64) -> Option<u64> {
    state
        .db
        .get_aliases_for_work(work_id)
        .await
        .ok()?
        .into_iter()
        .find(|a| a.namespace == "anilist" && a.state == AliasState::Confirmed)
        .and_then(|a| a.external_id.parse().ok())
}

/// Newest legacy progress row of a TMDb show, as `(season, episode)`.
async fn newest_legacy_row(state: &BrainState, tmdb_id: u64) -> Option<(u16, u16)> {
    let row = state
        .db
        .series_watch_progress(tmdb_id)
        .await
        .ok()?
        .into_iter()
        .max_by_key(|r| r.last_played)?;
    row.season.zip(row.episode)
}

/// Returns the subset of `tmdb_ids` whose newest legacy watch-progress row is not
/// covered by any confirmed crosswalk span (so those cards keep the legacy TMDb view).
pub(crate) async fn uncovered_legacy_tmdb_ids(
    state: &BrainState,
    tmdb_ids: &[u64],
) -> HashSet<u64> {
    if tmdb_ids.is_empty() {
        return HashSet::new();
    }
    let mut unique: Vec<u64> = tmdb_ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    let mut with_progress: Vec<(u64, (u16, u16))> = Vec::new();
    for tmdb_id in unique {
        if let Some(ep) = newest_legacy_row(state, tmdb_id).await {
            with_progress.push((tmdb_id, ep));
        }
    }
    if with_progress.is_empty() {
        return HashSet::new();
    }
    let id_strings: Vec<String> = with_progress.iter().map(|(id, _)| id.to_string()).collect();
    let id_refs: Vec<&str> = id_strings.iter().map(String::as_str).collect();
    let aliases_by_id = match state.db.aliases_for_externals("tmdb", "tv", &id_refs).await {
        Ok(map) => map,
        Err(_) => {
            // Fall back to per-ID lookups so one unreadable alias row never
            // degrades unrelated anime cards.
            let mut map = HashMap::with_capacity(id_strings.len());
            for key in &id_strings {
                if let Ok(rows) = state.db.aliases_for_external("tmdb", "tv", key).await {
                    map.insert(key.clone(), rows);
                }
            }
            map
        }
    };
    with_progress
        .into_iter()
        .zip(id_strings.iter())
        .filter_map(|((tmdb_id, (season, episode)), key)| {
            let covered = aliases_by_id
                .get(key)
                .into_iter()
                .flatten()
                .filter(|a| {
                    a.provenance == CROSSWALK_PROVENANCE && a.state == AliasState::Confirmed
                })
                .any(|a| span_unit(a.span.as_ref(), season, episode).is_some());
            (!covered).then_some(tmdb_id)
        })
        .collect()
}

/// Resolve a TMDb anime show onto its spine, landing on the cour that holds
/// the newest legacy progress row (TMDb S1E30 on a 28-episode cour 1 →
/// cour 2), else the root cour. `None` when the show isn't linked or its
/// newest row isn't covered by any span (the legacy view keeps it).
pub(crate) async fn resolve_tmdb_anime(state: &BrainState, tmdb_id: u64) -> Option<i64> {
    let root = link_tmdb_show(state, tmdb_id, false).await?;
    linked_work_for_progress(state, tmdb_id, root).await
}

pub(crate) async fn linked_work_for_progress(
    state: &BrainState,
    tmdb_id: u64,
    root: i64,
) -> Option<i64> {
    let Some((season, episode)) = newest_legacy_row(state, tmdb_id).await else {
        return Some(root);
    };
    let aliases = state
        .db
        .aliases_for_external("tmdb", "tv", &tmdb_id.to_string())
        .await
        .ok()?;
    aliases
        .iter()
        .filter(|a| a.provenance == CROSSWALK_PROVENANCE && a.state == AliasState::Confirmed)
        .find(|a| span_unit(a.span.as_ref(), season, episode).is_some())
        .map(|a| a.work_id)
}

/// Work-relative unit of TMDb `(season, episode)` inside one alias span.
/// A whole-show alias (no span) maps season 1 episode N to unit N; an
/// open-ended span (`ep_end: None`) keeps mapping newly aired episodes.
pub(crate) fn span_unit(span: Option<&AliasSpan>, season: u16, episode: u16) -> Option<u32> {
    velvet_db::crosswalk_span_unit(span, season, episode)
}

/// TMDb `(season, episode)` of a work-relative unit inside one alias span.
pub(crate) fn unit_tmdb_coords(span: Option<&AliasSpan>, unit: u32) -> Option<(u16, u32)> {
    match span {
        None => Some((1, unit)),
        Some(s) => {
            let wstart = s.work_ep_start.unwrap_or(1);
            let ep = s
                .ep_start
                .unwrap_or(1)
                .checked_add(unit.checked_sub(wstart)?)?;
            if s.ep_end.is_some_and(|end| ep > end) {
                return None;
            }
            Some((s.season.unwrap_or(1), ep))
        }
    }
}

/// TMDb coordinates of a unit across all of a work's spans (multi-season
/// entries have one span per TMDb season).
pub(crate) fn unit_tmdb_coords_any(spans: &[Option<AliasSpan>], unit: u32) -> Option<(u16, u32)> {
    spans
        .iter()
        .find_map(|s| unit_tmdb_coords(s.as_ref(), unit))
}

pub(crate) fn link_order(a: &EntityAlias) -> (bool, Option<u16>, Option<u32>, i64) {
    (
        a.span.is_none(),
        a.span.and_then(|s| s.season),
        a.span.and_then(|s| s.ep_start),
        a.alias_id,
    )
}

/// The confirmed TMDb TV link of one work, preferring an explicit span.
pub(crate) async fn tmdb_link_for_work(
    state: &BrainState,
    work_id: i64,
) -> Option<(u64, Option<AliasSpan>)> {
    state
        .db
        .get_aliases_for_work(work_id)
        .await
        .ok()?
        .into_iter()
        .filter(|a| {
            a.namespace == "tmdb" && a.entity_kind == "tv" && a.state == AliasState::Confirmed
        })
        .min_by_key(link_order)
        .and_then(|a| {
            Some((
                a.external_id.parse::<u64>().ok().filter(|&n| n > 0)?,
                a.span,
            ))
        })
}

/// One TMDb show a work is linked to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShowLink {
    pub tmdb: u64,
    /// One per TMDb season for long-running entries. `[None]` is the whole
    /// show: explicit spans always take precedence over it.
    pub spans: Vec<Option<AliasSpan>>,
    /// Its oldest alias. Lower is older.
    pub since: i64,
}

/// Every TMDb show a work is linked to, the one [`tmdb_link_for_work`] names
/// first. A later season can be both a season of the main show and a show of
/// its own (Hajime no Ippo: Rising).
pub(crate) async fn tmdb_links_for_work(state: &BrainState, work_id: i64) -> Vec<ShowLink> {
    let mut aliases: Vec<_> = state
        .db
        .get_aliases_for_work(work_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|a| {
            a.namespace == "tmdb" && a.entity_kind == "tv" && a.state == AliasState::Confirmed
        })
        .collect();
    aliases.sort_by_key(link_order);
    let mut links: Vec<ShowLink> = Vec::new();
    for alias in aliases {
        let Some(tmdb) = alias.external_id.parse().ok().filter(|&n: &u64| n > 0) else {
            continue;
        };
        match links.iter_mut().find(|l| l.tmdb == tmdb) {
            Some(link) => {
                link.spans.push(alias.span);
                link.since = link.since.min(alias.alias_id);
            }
            None => links.push(ShowLink {
                tmdb,
                spans: vec![alias.span],
                since: alias.alias_id,
            }),
        }
    }
    for link in &mut links {
        if link.spans.iter().any(Option::is_some) {
            link.spans.retain(Option::is_some);
        }
    }
    links
}

/// The show and TMDb `(season, episode)` of a work's unit.
pub(crate) fn unit_in_links(links: &[ShowLink], unit: u32) -> Option<(u64, u16, u32)> {
    links.iter().find_map(|link| {
        let (season, episode) = unit_tmdb_coords_any(&link.spans, unit)?;
        Some((link.tmdb, season, episode))
    })
}

/// TMDb's regular seasons, empty when they are unknown. What is cached is used
/// at any age: playback has to number files exactly as the page that offered
/// them did, and can't wait for TMDb. Pages keep it fresh.
pub(crate) async fn regular_seasons(state: &BrainState, tmdb_id: u64) -> Vec<(u16, u32)> {
    let seasons = |raw: String| {
        serde_json::from_str::<TmdbShowLite>(&raw)
            .map(|show| show.regular_seasons())
            .unwrap_or_default()
    };
    let cached = state.db.kv_get(&format!("tmdb:tv:{tmdb_id}")).await;
    let cached = cached.ok().flatten().map(seasons).unwrap_or_default();
    if !cached.is_empty() || !state.has_secret("tmdb") {
        return cached;
    }
    let fetch = crate::series::tmdb_show_raw(state, tmdb_id);
    match tokio::time::timeout(SEASONS_WAIT, fetch).await {
        Ok(Ok(raw)) => seasons(raw),
        _ => Vec::new(),
    }
}

/// Legacy TMDb progress mapped onto spine units: `work_id → unit → newest row`
/// (rows renumbered to `season = 1, episode = unit`, normalized at the 88%
/// anime threshold). Only crosswalk spans are trusted; see
/// [`velvet_db::Database::legacy_overlay`].
pub(crate) async fn legacy_overlay(
    state: &BrainState,
    work_ids: &[i64],
) -> HashMap<i64, HashMap<u32, WatchProgress>> {
    state.db.legacy_overlay(work_ids).await.unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod test_cour {
    use super::*;
    use velvet_proto::{StreamResolveRequest, WorkDomain, WorkRecord};

    pub(crate) async fn setup(state: &BrainState) -> (i64, StreamResolveRequest) {
        let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
        cour.episode_count = Some(3);
        cour.status = Some(WorkStatus::Finished);
        let work = state.db.create_work(&cour).await.unwrap();
        state
            .db
            .upsert_alias(&EntityAlias::new("anilist", "anime", "70001", work))
            .await
            .unwrap();
        remap(state, work, 13).await;
        let mut req = crate::season::radar::tests::request(2);
        req.media_id = "al:70001".into();
        req.kind = MediaKind::Anime;
        req.ids = Default::default();
        req.unit = Some(2);
        req.device_id = None;
        (work, req)
    }

    /// Change just the database mapping. A TV queue or in-progress browser
    /// probe can still hold any of the old stream IDs.
    pub(crate) async fn remap(state: &BrainState, work: i64, start: u32) {
        let span = AliasSpan {
            season: Some(1),
            ep_start: Some(start),
            ep_end: Some(start + 2),
            work_ep_start: Some(1),
        };
        state
            .db
            .reconcile_anime_crosswalk(4321, &[crosswalk_alias(4321, work, Some(span))])
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::WorkDomain;
    use velvet_proto::lenses::{EvidenceIds, EvidenceTitle};

    /// *Dragon Ball Super* follows *Kai* in one franchise, and is a TMDb show of
    /// its own that none of *Kai*'s seasons cover.
    #[tokio::test]
    async fn a_later_part_with_a_show_of_its_own_links_by_its_own_title() {
        let origin = axum::Router::new()
            .route(
                "/search/tv",
                axum::routing::get(|uri: axum::http::Uri| async move {
                    let query = uri.query().unwrap_or_default().to_owned();
                    let results = if query.contains("Super") {
                        serde_json::json!([{"id": 62715, "name": "Super", "original_name": "x",
                            "first_air_date": "2015-07-05", "original_language": "ja",
                            "origin_country": ["JP"], "genre_ids": [16]}])
                    } else {
                        serde_json::json!([])
                    };
                    axum::Json(serde_json::json!({ "results": results }))
                }),
            )
            .route(
                "/tv/62715",
                axum::routing::get(|| async {
                    axum::Json(serde_json::json!({"id": 62715, "name": "Super",
                        "first_air_date": "2015-07-05",
                        "seasons": [{"season_number": 1, "episode_count": 131}]}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, origin).await.unwrap() });
        for taken in [false, true] {
            let (mut state, _root) = warm_state(Some("fixture-tmdb")).await;
            std::sync::Arc::get_mut(&mut state)
                .unwrap()
                .config
                .tmdb_api_base = Some(format!("http://{address}"));
            let mut ids = Vec::new();
            for (title, year, episodes, anilist) in
                [("Kai", 2009, 97, 6033), ("Super", 2015, 131, 21175)]
            {
                let mut work = velvet_proto::WorkRecord::new(
                    EntityKind::Cour,
                    velvet_proto::WorkDomain::Anime,
                    title,
                );
                work.year = Some(year);
                work.episode_count = Some(episodes);
                let id = state.db.create_work(&work).await.unwrap();
                let anilist = EntityAlias::new("anilist", "anime", anilist.to_string(), id);
                state.db.upsert_alias(&anilist).await.unwrap();
                state
                    .db
                    .upsert_work_titles(
                        id,
                        &[velvet_proto::works::WorkTitle {
                            work_id: id,
                            title_kind: TitleKind::En,
                            lang: None,
                            title: title.into(),
                            norm_title: String::new(),
                        }],
                    )
                    .await
                    .unwrap();
                ids.push(id);
            }
            let edge = velvet_proto::EntityEdge::between_works(
                ids[1],
                velvet_proto::EdgeKind::SequelTo,
                ids[0],
            );
            state.db.upsert_edge(&edge).await.unwrap();
            let whole = |work| crosswalk_alias(61709, work, Some(span(1, 1, 97)));
            state
                .db
                .reconcile_anime_crosswalk(61709, &[whole(ids[0])])
                .await
                .unwrap();
            if taken {
                let other = velvet_proto::WorkRecord::new(
                    EntityKind::Cour,
                    velvet_proto::WorkDomain::Anime,
                    "Another",
                );
                let other = state.db.create_work(&other).await.unwrap();
                state
                    .db
                    .upsert_alias(&crosswalk_alias(62715, other, None))
                    .await
                    .unwrap();
            }
            let _ = link_anilist_work_to_tmdb(&state, ids[1]).await;
            let links = tmdb_links_for_work(&state, ids[1]).await;
            if taken {
                assert!(links.is_empty(), "a linked show is never re-pointed");
            } else {
                assert_eq!(links.len(), 1);
                assert_eq!(links[0].tmdb, 62715);
                assert_eq!(unit_in_links(&links, 131), Some((62715, 1, 131)));
            }
            assert_eq!(tmdb_links_for_work(&state, ids[0]).await[0].tmdb, 61709);
        }
    }

    #[tokio::test]
    async fn movie_flight_and_durable_miss_both_precede_tmdb_details() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let origin = axum::Router::new().route(
            "/movie/17",
            axum::routing::get({
                let calls = calls.clone();
                move || {
                    calls.fetch_add(1, Ordering::Relaxed);
                    async {
                        axum::Json(serde_json::json!({
                            "title": "Fixture", "original_language": "ja",
                            "genres": [{"id": 16, "name": "Animation"}],
                        }))
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, origin).await.unwrap() });
        let (mut state, _root) = warm_state(Some("fixture-tmdb")).await;
        Arc::get_mut(&mut state).unwrap().config.tmdb_api_base = Some(format!("http://{address}"));

        // Without an AniList plugin the lookup is retryable, but concurrent
        // callers still coalesce into a single TMDb metadata request.
        let link = || {
            link_tmdb_movie(
                &state,
                17,
                None,
                "Fixture",
                Some(2020),
                Some("ja"),
                &[],
                false,
                None,
            )
        };
        assert_eq!(tokio::join!(link(), link()), (None, None));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        state
            .db
            .kv_set(&tmdb_movie_key(17), XWALK_NONE)
            .await
            .unwrap();
        assert_eq!(link().await, None);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        server.abort();
    }

    /// A brain with a TMDb key whose API is unreachable and no AniList
    /// plugin: every forward link ends retryable, offline.
    async fn warm_state(tmdb_key: Option<&str>) -> (std::sync::Arc<BrainState>, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let state = BrainState::new(
            crate::config::BrainConfig {
                data_dir: root.path().join("db"),
                plugins_dir: root.path().join("plugins"),
                tmdb_api_base: Some("http://127.0.0.1:9".into()),
                ..Default::default()
            },
            velvet_plugins::SecretConfig {
                tmdb_api_key: tmdb_key.map(str::to_string),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        (std::sync::Arc::new(state), root)
    }

    async fn wait_job_done(state: &BrainState, job: &str) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if state.try_begin_job(job).is_some() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("background forward link finished");
    }

    #[tokio::test]
    async fn forward_link_warm_dedupes_caps_two_per_response_and_needs_a_tmdb_key() {
        let (state, _root) = warm_state(Some("test-key")).await;
        // Synchronous claim (current-thread runtime: nothing ran yet).
        spawn_forward_link_warm(&state, vec![1, 1, 0, 2, 3]);
        assert!(
            state.try_begin_job("xwalk-forward:1").is_none(),
            "first show warms"
        );
        assert!(
            state.try_begin_job("xwalk-forward:2").is_none(),
            "second show warms"
        );
        assert!(
            state.try_begin_job("xwalk-forward:3").is_some(),
            "a third waits for the next response"
        );
        assert!(
            state.try_begin_job("xwalk-forward:0").is_some(),
            "id 0 is never warmed"
        );

        let (keyless, _root) = warm_state(None).await;
        spawn_forward_link_warm(&keyless, vec![9]);
        assert!(
            keyless.try_begin_job("xwalk-forward:9").is_some(),
            "no TMDb key: nothing starts"
        );
    }

    #[tokio::test]
    async fn retryable_forward_links_cool_down_and_confirmed_misses_are_skipped() {
        let (state, _root) = warm_state(Some("test-key")).await;
        spawn_forward_link_warm(&state, vec![777]);
        wait_job_done(&state, "xwalk-forward:777").await;
        assert!(
            state
                .xwalk_forward_cooldown
                .lock()
                .unwrap()
                .contains_key(&777),
            "an offline link is retryable and cools down"
        );
        assert_eq!(
            forward_decision(&state, 777).await,
            None,
            "a retryable link never caches a miss"
        );
        // Cooling down: the next response does not start it again.
        spawn_forward_link_warm(&state, vec![777]);
        assert!(state.try_begin_job("xwalk-forward:777").is_some());
        // The cooldown lapses.
        state.xwalk_forward_cooldown.lock().unwrap().insert(
            777,
            std::time::Instant::now() - FORWARD_WARM_COOLDOWN - Duration::from_secs(1),
        );
        spawn_forward_link_warm(&state, vec![777]);
        assert!(
            state.try_begin_job("xwalk-forward:777").is_none(),
            "warms again after the cooldown"
        );
        wait_job_done(&state, "xwalk-forward:777").await;

        // A confirmed miss is skipped without a search and never cools down.
        state.db.kv_set(&tmdb_key(888), XWALK_NONE).await.unwrap();
        assert_eq!(forward_decision(&state, 888).await, Some(None));
        spawn_forward_link_warm(&state, vec![888]);
        wait_job_done(&state, "xwalk-forward:888").await;
        assert!(
            !state
                .xwalk_forward_cooldown
                .lock()
                .unwrap()
                .contains_key(&888)
        );
    }

    fn cour(work_id: i64, episodes: Option<u32>) -> CourShape {
        CourShape {
            work_id,
            episodes,
            releasing: false,
        }
    }

    fn airing(work_id: i64, episodes: u32) -> CourShape {
        CourShape {
            work_id,
            episodes: Some(episodes),
            releasing: true,
        }
    }

    fn span(season: u16, start: u32, end: u32) -> AliasSpan {
        AliasSpan {
            season: Some(season),
            ep_start: Some(start),
            ep_end: Some(end),
            work_ep_start: Some(1),
        }
    }

    fn span_w(season: u16, start: u32, end: Option<u32>, work_ep_start: u32) -> AliasSpan {
        AliasSpan {
            season: Some(season),
            ep_start: Some(start),
            ep_end: end,
            work_ep_start: Some(work_ep_start),
        }
    }

    #[tokio::test]
    async fn retired_browser_writer_retries_a_warm_result_once_without_gathering_again() {
        use crate::season::radar::tests::{brain, disk, publish};

        let (_dir, state) = brain().await;
        state.plugins.set_builtin_scrapers(false);
        let (_, req) = test_cour::setup(&state).await;
        publish(&state, &[disk(14)]).await;
        let changes = state
            .db
            .radar_inventory_changes(std::slice::from_ref(&req.media_id))
            .await
            .unwrap();
        let mut ranks = 0;
        let response = Box::pin(state.resolve_ranked(
            req.clone(),
            None,
            crate::preflight::budget::Priority::Interactive,
            crate::season::Mode::Interactive,
            || {
                // The gather has already refreshed, but the associated
                // browser marker is retired before its owner publishes.
                state.watch.retire_numbering(&changes, || {});
                ranks += 1;
                std::future::ready(())
            },
        ))
        .await
        .unwrap();
        assert_eq!(ranks, 1);
        assert_eq!(state.prefetch.stats().cache_hits, 1);
        assert!(
            state
                .watch
                .lookup_candidate(
                    &response.candidates[0].id,
                    &[(&req.media_id, req.season, req.episode)]
                )
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_corrected_split_retires_warm_and_pending_resolves_and_wakes_both_cours() {
        use crate::local::inventory_tests::{generations, monitor};
        use crate::season::radar::tests::{brain, disk, publish, request};
        use velvet_proto::radar::{Mode, Request};
        use velvet_proto::{EdgeKind, EntityEdge, WorkRecord};

        let (_dir, state) = brain().await;
        state.plugins.set_builtin_scrapers(false);
        let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
        cour.episode_count = Some(12);
        cour.status = Some(WorkStatus::Finished);
        let root = state.db.create_work(&cour).await.unwrap();
        cour.episode_count = Some(3);
        let next = state.db.create_work(&cour).await.unwrap();
        state
            .db
            .upsert_edge(&EntityEdge::between_works(next, EdgeKind::SequelTo, root))
            .await
            .unwrap();
        state
            .db
            .upsert_alias(&EntityAlias::new("anilist", "anime", "70001", next))
            .await
            .unwrap();
        let show = |count| TmdbShowLite {
            seasons: vec![TmdbSeasonLite {
                season_number: 1,
                episode_count: Some(count),
            }],
            ..Default::default()
        };
        reconcile_links(&state, 4321, Some(&show(16)), root).await;
        publish(&state, &[disk(14), disk(15), disk(0)]).await;
        let root_key = format!("work:{root}");
        let next_key = format!("work:{next}");
        let ids = [
            "series:4321",
            &root_key,
            &next_key,
            "al:70001",
            "movie:4321",
        ];
        for (i, id) in ids[..4].iter().enumerate() {
            velvet_db::viewer::scope(format!("profile:viewer{i}"), async {
                let req = Request {
                    media_id: (*id).into(),
                    title: "Story".into(),
                    kind: MediaKind::Anime,
                    mode: Mode::Copy,
                    season: Some(1),
                    episode: Some(2),
                    work_id: None,
                };
                let (key, _) = state
                    .db
                    .set_saved(id, req.kind, &req.title, None, true)
                    .await
                    .unwrap();
                assert!(state.db.monitor_title(&key, &req).await.unwrap());
            })
            .await;
        }
        monitor(&state, ids[4], None).await;
        let mut req = request(2);
        req.kind = MediaKind::Anime;
        req.media_id = ids[3].into();
        req.unit = Some(2);
        req.ids = Default::default();
        req.device_id = None;
        let resolve = async || {
            let response = state.resolve_streams(req.clone()).await.unwrap();
            assert_eq!(response.candidates.len(), 1);
            response.candidates.into_iter().next().unwrap()
        };
        let prior = resolve().await;
        assert!(prior.filename.as_deref().unwrap().contains("S01E14"));
        let numbering = crate::preflight::NativeNumbering {
            season: 1,
            episode: 14,
            show_first: true,
        };
        let hash = "0123456789abcdef0123456789abcdef01234567";
        for id in [ids[3], "al:70002"] {
            state
                .preflight
                .note_native_numbering(id, 2, hash, numbering);
        }
        let remembered = |stream: &str| {
            state
                .watch
                .lookup_candidate(stream, &[(ids[3], Some(1), Some(2))])
                .is_some()
        };
        assert!(remembered(&prior.id));
        let delayed = state.watch.begin_candidates(ids[3]);
        let unrelated = state.watch.begin_candidates(ids[4]);
        let movie = state.resolve_streams(request(0)).await.unwrap().candidates;
        assert_eq!(movie.len(), 1);
        let hits = state.prefetch.stats().cache_hits;

        // Identical data and a temporary loss of season metadata preserve
        // both the warm answer and the last confirmed mapping.
        reconcile_links(&state, 4321, Some(&show(16)), root).await;
        reconcile_links(&state, 4321, None, root).await;
        assert_eq!(generations(&state, ids).await, [0; 5]);
        assert_eq!(
            state.preflight.native_numbering(ids[3], 2, hash),
            Some(numbering)
        );
        assert!(remembered(&prior.id));
        assert_eq!(resolve().await.id, prior.id);
        assert_eq!(state.prefetch.stats().cache_hits, hits + 1);

        let mut first = state.db.get_work(root).await.unwrap().unwrap();
        first.episode_count = Some(13);
        assert!(state.db.update_work(&first).await.unwrap());
        // A fresh bitrate key forces a gather while the old answer is
        // still warm. Remap between ranking E14 and publishing the result.
        let mut correction = Some(async {
            reconcile_links(&state, 4321, Some(&show(16)), root).await;
        });
        let mut ranks = 0;
        let regenerated = Box::pin(state.resolve_ranked(
            req.clone(),
            Some(24),
            crate::preflight::budget::Priority::Interactive,
            crate::season::Mode::Interactive,
            || {
                ranks += 1;
                let once = correction.take();
                async move {
                    if let Some(correction) = once {
                        correction.await;
                    }
                }
            },
        ))
        .await
        .unwrap();
        assert_eq!(ranks, 2);
        assert_eq!(regenerated.candidates.len(), 1);
        let fresh = &regenerated.candidates[0];
        assert!(fresh.filename.as_deref().unwrap().contains("S01E15"));
        assert!(
            remembered(&fresh.id),
            "the new result must be immediately selectable"
        );
        assert_eq!(generations(&state, ids).await, [1, 1, 1, 1, 0]);
        assert_eq!(state.preflight.native_numbering(ids[3], 2, hash), None);
        assert_eq!(
            state.preflight.native_numbering("al:70002", 2, hash),
            Some(numbering)
        );
        assert!(!remembered(&prior.id));
        state.watch.publish_candidates(
            delayed,
            Some(1),
            Some(2),
            "Story",
            MediaKind::Anime,
            std::slice::from_ref(&prior),
        );
        assert!(!remembered(&prior.id));
        state
            .watch
            .publish_candidates(unrelated, None, None, "Story", MediaKind::Movie, &movie);
        assert!(
            state
                .watch
                .lookup_candidate(&movie[0].id, &[(ids[4], None, None)])
                .is_some()
        );
        let current = resolve().await;
        assert!(current.filename.as_deref().unwrap().contains("S01E15"));
        assert!(remembered(&current.id));
        assert_eq!(state.prefetch.stats().cache_hits, hits + 1);

        // Once its last TMDb span disappears, a former owner's AniList card
        // can only be found by following that removed work explicitly.
        reconcile_links(&state, 4321, Some(&show(13)), root).await;
        assert!(!remembered(&current.id));
        assert_eq!(generations(&state, ids).await, [2, 2, 2, 2, 0]);
        assert!(
            state
                .resolve_streams(req)
                .await
                .unwrap()
                .candidates
                .is_empty()
        );
    }

    #[test]
    fn flat_tmdb_season_splits_across_cours() {
        // Frieren: TMDb 209867 Season 1 = 38 episodes; AniList cours 28 + 10.
        let spans = lay_spans(&[(1, 38)], &[cour(1, Some(28)), cour(2, Some(10))]);
        assert_eq!(spans, vec![(1, span(1, 1, 28)), (2, span(1, 29, 38))]);
    }

    #[test]
    fn one_tmdb_season_per_cour() {
        let spans = lay_spans(
            &[(1, 12), (2, 12), (3, 13)],
            &[cour(7, Some(12)), cour(8, Some(12)), cour(9, Some(13))],
        );
        assert_eq!(
            spans,
            vec![
                (7, span(1, 1, 12)),
                (8, span(2, 1, 12)),
                (9, span(3, 1, 13))
            ]
        );
    }

    #[test]
    fn long_running_entries_span_several_tmdb_seasons() {
        // One AniList entry (Naruto Shippuden-style) across three TMDb seasons.
        assert_eq!(
            lay_spans(&[(1, 3), (2, 4), (3, 5)], &[cour(1, Some(12))]),
            vec![
                (1, span_w(1, 1, Some(3), 1)),
                (1, span_w(2, 1, Some(4), 4)),
                (1, span_w(3, 1, Some(5), 8))
            ]
        );
        // A long entry ending mid-season hands the rest of that season to the next cour.
        assert_eq!(
            lay_spans(&[(1, 3), (2, 4)], &[cour(1, Some(5)), cour(2, Some(2))]),
            vec![
                (1, span_w(1, 1, Some(3), 1)),
                (1, span_w(2, 1, Some(2), 4)),
                (2, span_w(2, 3, Some(4), 1))
            ]
        );
        // Units map back through the right season span.
        let spans: Vec<Option<AliasSpan>> =
            lay_spans(&[(1, 3), (2, 4), (3, 5)], &[cour(1, Some(12))])
                .into_iter()
                .map(|(_, s)| Some(s))
                .collect();
        assert_eq!(unit_tmdb_coords_any(&spans, 3), Some((1, 3)));
        assert_eq!(unit_tmdb_coords_any(&spans, 4), Some((2, 1)));
        assert_eq!(unit_tmdb_coords_any(&spans, 12), Some((3, 5)));
        assert_eq!(unit_tmdb_coords_any(&spans, 13), None);
        assert_eq!(span_unit(spans[1].as_ref(), 2, 4), Some(7));
    }

    #[test]
    fn airing_cours_stay_open_ended_and_mismatches_never_guess() {
        // Second cour longer than what is left of TMDb: no span for it.
        assert_eq!(
            lay_spans(&[(1, 24)], &[cour(1, Some(12)), cour(2, Some(13))]),
            vec![(1, span(1, 1, 12))]
        );
        // A still-airing last cour claims the rest, open-ended so new episodes keep mapping.
        let airing = lay_spans(&[(1, 28), (2, 10)], &[cour(1, Some(28)), cour(2, None)]);
        assert_eq!(
            airing,
            vec![(1, span(1, 1, 28)), (2, span_w(2, 1, None, 1))]
        );
        assert_eq!(
            span_unit(Some(&airing[1].1), 2, 14),
            Some(14),
            "episode 14 aired after the link"
        );
        let mid = lay_spans(&[(1, 10)], &[cour(1, Some(6)), cour(2, None)]);
        assert_eq!(mid, vec![(1, span(1, 1, 6)), (2, span_w(1, 7, None, 1))]);
        // An unknown-count cour followed by a counted one can't be placed.
        assert_eq!(
            lay_spans(&[(1, 12), (2, 12)], &[cour(1, None), cour(2, Some(12))]),
            vec![]
        );
        assert!(lay_spans(&[], &[cour(1, Some(12))]).is_empty());
        assert!(lay_spans(&[(1, 12)], &[cour(1, Some(24))]).is_empty());
    }

    #[test]
    fn releasing_trailing_cour_past_tmdb_listing_stays_open_ended() {
        // AniList plans 12 episodes for the airing cour; TMDb lists 5 so far.
        let laid = lay_spans(&[(1, 28), (2, 5)], &[cour(1, Some(28)), airing(2, 12)]);
        assert_eq!(laid, vec![(1, span(1, 1, 28)), (2, span_w(2, 1, None, 1))]);
        assert_eq!(
            span_unit(Some(&laid[1].1), 2, 9),
            Some(9),
            "episode 9 airs after the link"
        );
        // Same shape but finished: a count mismatch never guesses.
        assert_eq!(
            lay_spans(&[(1, 28), (2, 5)], &[cour(1, Some(28)), cour(2, Some(12))]),
            vec![(1, span(1, 1, 28))]
        );
        // A releasing cour that fits what TMDb lists keeps its closed span.
        assert_eq!(
            lay_spans(&[(1, 12)], &[airing(1, 12)]),
            vec![(1, span(1, 1, 12))]
        );
        // Only the trailing cour may run open-ended.
        assert_eq!(
            lay_spans(&[(1, 5)], &[airing(1, 12), cour(2, Some(12))]),
            vec![]
        );
    }

    #[test]
    fn spans_round_trip_tmdb_numbering() {
        let s2 = span(1, 29, 38);
        assert_eq!(
            span_unit(Some(&s2), 1, 30),
            Some(2),
            "TMDb S1E30 is cour 2 episode 2"
        );
        assert_eq!(span_unit(Some(&s2), 1, 28), None);
        assert_eq!(span_unit(Some(&s2), 2, 30), None);
        assert_eq!(unit_tmdb_coords(Some(&s2), 2), Some((1, 30)));
        assert_eq!(unit_tmdb_coords(Some(&s2), 11), None);
        let s1 = span(1, 1, 28);
        assert_eq!(
            span_unit(Some(&s1), 1, 3),
            Some(3),
            "TMDb S1E03 is cour 1 episode 3"
        );
        assert_eq!(span_unit(None, 1, 5), Some(5));
        assert_eq!(span_unit(None, 2, 5), None);
    }

    fn hit(id: u64, title: &str, romaji: &str, year: u16, kind: EntityKind) -> WorkEvidence {
        WorkEvidence {
            ids: EvidenceIds {
                anilist: Some(id),
                ..Default::default()
            },
            kind,
            domain: WorkDomain::Anime,
            title: title.into(),
            titles: vec![EvidenceTitle {
                kind: TitleKind::Romaji,
                lang: None,
                title: romaji.into(),
            }],
            year: Some(year),
            runtime_mins: None,
            episode_count: Some(28),
            status: None,
            season: None,
            season_year: None,
            next_airing_at: None,
            next_airing_episode: None,
            original_language: None,
            overview: None,
            rating: None,
            genres: vec![],
            tags: vec![],
            poster_url: None,
            backdrop_url: None,
            aliases: vec![],
            confidence: 1.0,
        }
    }

    #[test]
    fn candidates_need_an_exact_title_close_year_and_episodic_format() {
        let wanted = vec![
            "Frieren: Beyond Journey's End".to_string(),
            "葬送のフリーレン".to_string(),
        ];
        let good = hit(
            1,
            "Frieren: Beyond Journey’s End",
            "Sousou no Frieren",
            2023,
            EntityKind::Cour,
        );
        assert!(score_candidate(&good, &wanted, Some(2023)).is_some());
        assert!(
            score_candidate(&good, &wanted, Some(2024)).is_some(),
            "year within one"
        );
        assert!(
            score_candidate(&good, &wanted, Some(2019)).is_none(),
            "wrong year"
        );
        let other = hit(
            2,
            "Frieren: Mini Anime",
            "Sousou no Frieren: Mini",
            2023,
            EntityKind::Cour,
        );
        assert!(
            score_candidate(&other, &wanted, Some(2023)).is_none(),
            "no partial matches"
        );
        let native = hit(3, "Frieren", "葬送のフリーレン", 2023, EntityKind::Cour);
        assert!(
            score_candidate(&native, &wanted, Some(2023)).is_some(),
            "native title matches TMDb original_name"
        );
        for kind in [EntityKind::Movie, EntityKind::Ova, EntityKind::Special] {
            let same_title = hit(4, "Frieren: Beyond Journey's End", "x", 2023, kind);
            assert!(
                score_candidate(&same_title, &wanted, Some(2023)).is_none(),
                "{kind:?} is never a TV show"
            );
        }
    }

    #[test]
    fn movie_candidates_require_movie_format_exact_title_and_close_year() {
        let wanted = vec![
            "Howl's Moving Castle".to_string(),
            "ハウルの動く城".to_string(),
        ];
        let good = hit(
            431,
            "Howl’s Moving Castle",
            "Hauru no Ugoku Shiro",
            2004,
            EntityKind::Movie,
        );
        assert!(score_movie_candidate(&good, &wanted, Some(2004)).is_some());
        assert!(
            score_movie_candidate(&good, &wanted, Some(2005)).is_some(),
            "year within one"
        );
        assert!(
            score_movie_candidate(&good, &wanted, Some(2010)).is_none(),
            "wrong year"
        );
        let partial = hit(
            432,
            "Howl's Moving Castle: Making Of",
            "x",
            2004,
            EntityKind::Movie,
        );
        assert!(
            score_movie_candidate(&partial, &wanted, Some(2004)).is_none(),
            "no partial matches"
        );
        for kind in [
            EntityKind::Cour,
            EntityKind::Series,
            EntityKind::Ova,
            EntityKind::Special,
        ] {
            let wrong_kind = hit(
                433,
                "Howl's Moving Castle",
                "Hauru no Ugoku Shiro",
                2004,
                kind,
            );
            assert!(
                score_movie_candidate(&wrong_kind, &wanted, Some(2004)).is_none(),
                "{kind:?} is never a movie"
            );
        }
    }

    #[test]
    fn ties_are_ambiguous_and_only_complete_searches_decide() {
        let tied: HashMap<u64, i32> = [(1, 90), (2, 90)].into();
        assert_eq!(unique_best(&tied), None);
        assert_eq!(decide(&tied, true, false), XwalkSearch::NotFound);
        assert_eq!(
            decide(&tied, true, true),
            XwalkSearch::Retryable,
            "an incomplete tie is never a cached miss"
        );
        let clear: HashMap<u64, i32> = [(1, 90), (2, 60)].into();
        assert_eq!(decide(&clear, true, false), XwalkSearch::Found(1));
        assert_eq!(
            decide(&clear, true, true),
            XwalkSearch::Retryable,
            "the failed query could have produced a better or tying candidate"
        );
        let none = HashMap::new();
        assert_eq!(decide(&none, true, false), XwalkSearch::NotFound);
        assert_eq!(
            decide(&none, true, true),
            XwalkSearch::Retryable,
            "a failed query may have matched"
        );
        assert_eq!(
            decide(&none, false, true),
            XwalkSearch::Retryable,
            "429 / no slot never caches a miss"
        );
        assert_eq!(decide(&none, false, false), XwalkSearch::Retryable);
    }

    #[test]
    fn tmdb_hits_need_title_year_and_the_animation_genre() {
        let titles = vec![
            "Dragon Ball Super: Beerus".to_string(),
            "Dragon Ball Daima".to_string(),
        ];
        let anime = TmdbTvHit {
            id: 1,
            name: Some("Dragon Ball Super: Beerus".into()),
            first_air_date: Some("2025-10-04".into()),
            original_language: Some("ja".into()),
            genre_ids: vec![16, 10759],
            ..Default::default()
        };
        assert!(score_tmdb_hit(&anime, &titles, Some(2025)).is_some());
        let live_action_jp = TmdbTvHit {
            genre_ids: vec![18],
            origin_country: vec!["JP".into()],
            ..anime_clone(&anime)
        };
        assert!(
            score_tmdb_hit(&live_action_jp, &titles, Some(2025)).is_none(),
            "a Japanese live-action adaptation is never linked"
        );
        let animated_us = TmdbTvHit {
            original_language: Some("en".into()),
            ..anime_clone(&anime)
        };
        assert!(
            score_tmdb_hit(&animated_us, &titles, Some(2025)).is_some(),
            "TMDb Animation genre is the signal"
        );
        assert!(
            score_tmdb_hit(&anime, &titles, Some(2025))
                > score_tmdb_hit(&animated_us, &titles, Some(2025)),
            "Japanese animation outranks a same-titled western cartoon"
        );
        assert!(
            score_tmdb_hit(&anime, &titles, Some(2019)).is_none(),
            "wrong year"
        );
        let other = TmdbTvHit {
            name: Some("Dragon Ball".into()),
            ..anime_clone(&anime)
        };
        assert!(
            score_tmdb_hit(&other, &titles, Some(2025)).is_none(),
            "exact titles only"
        );
    }

    fn anime_clone(h: &TmdbTvHit) -> TmdbTvHit {
        TmdbTvHit {
            id: h.id,
            name: h.name.clone(),
            original_name: h.original_name.clone(),
            first_air_date: h.first_air_date.clone(),
            original_language: h.original_language.clone(),
            origin_country: h.origin_country.clone(),
            genre_ids: h.genre_ids.clone(),
        }
    }
}
