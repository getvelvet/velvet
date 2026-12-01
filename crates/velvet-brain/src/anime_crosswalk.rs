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
use velvet_proto::works::{AliasSpan, AliasState, EntityAlias, EntityKind, TitleKind};
use velvet_proto::{MediaKind, WatchProgress};

use crate::BrainState;
use crate::anime::SingleFlight;

/// Provenance of TMDb aliases written by this crosswalk.
pub(crate) const CROSSWALK_PROVENANCE: &str = "crosswalk";
const XWALK_TMDB_PREFIX: &str = "anime:xwalk:tmdb:";
const XWALK_AL_PREFIX: &str = "anime:xwalk:al:";
const XWALK_SPANS_PREFIX: &str = "anime:xwalk:spans:";
const XWALK_NONE: &str = "none";
const XWALK_NEGATIVE_TTL_SECS: u64 = 24 * 3600;
const XWALK_POSITIVE_TTL_SECS: u64 = 30 * 24 * 3600;
/// Links are re-reconciled after this long (new sequels, new TMDb seasons).
const XWALK_SPANS_TTL_SECS: u64 = 12 * 3600;
const LINK_CONFIDENCE: f64 = 0.9;
/// Lowest score a match may have (an exact synonym title + a year one off +
/// an ONA scores exactly this; anything weaker is not a match).
const MIN_MATCH_SCORE: i32 = 50;
/// Longest franchise walk when laying TMDb seasons over cours.
const MAX_LINKED_COURS: usize = 24;
/// How long a single-flight follower waits for the leader's result.
const FOLLOWER_WAIT: Duration = Duration::from_secs(8);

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
        self.first_air_date.as_deref().and_then(|d| d.get(..4)).and_then(|y| y.parse().ok())
    }

    /// Regular seasons (`season_number >= 1`) with their episode counts, ascending.
    fn regular_seasons(&self) -> Vec<(u16, u32)> {
        let mut v: Vec<(u16, u32)> = self
            .seasons
            .iter()
            .filter(|s| s.season_number >= 1)
            .filter_map(|s| Some((u16::try_from(s.season_number).ok()?, s.episode_count.unwrap_or(0))))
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
}

/// Lay TMDb regular seasons (`(season_number, episode_count)`, ascending)
/// over franchise cours in order. Each cour consumes episodes from the current
/// TMDb season onward:
///
/// - one TMDb season per cour, or one flat TMDb season spanning several cours
///   (each cour gets one span, `work_ep_start = 1`);
/// - one long AniList entry spanning several TMDb seasons (Naruto Shippuden,
///   One Piece): one span per TMDb season with a cumulative `work_ep_start`;
/// - a trailing airing cour (unknown episode count) claims the rest of the
///   current season and every later one; its last span stays open-ended
///   (`ep_end: None`) so newly aired episodes keep mapping.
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
        match cour.episodes {
            Some(n) if n > 0 => {
                let remaining: u64 = u64::from(seasons[s_idx].1.saturating_sub(offset))
                    + seasons[s_idx + 1..].iter().map(|(_, c)| u64::from(*c)).sum::<u64>();
                if u64::from(n) > remaining {
                    break;
                }
                let mut left = n;
                let mut work_ep = 1u32;
                let mut spans = Vec::new();
                while left > 0 {
                    let Some(&(season, season_eps)) = seasons.get(s_idx) else { break 'cours };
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
            None if cours[i + 1..].iter().all(|c| c.episodes.is_none()) => {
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
pub(crate) fn score_candidate(hit: &WorkEvidence, wanted_titles: &[String], year: Option<u16>) -> Option<i32> {
    let kind_score = match hit.kind {
        EntityKind::Cour | EntityKind::Series => 20,
        EntityKind::Ona | EntityKind::Short => 10,
        EntityKind::Movie | EntityKind::Ova | EntityKind::Special | EntityKind::Franchise | EntityKind::Extra => {
            return None;
        }
    };
    let wanted: Vec<String> = wanted_titles.iter().map(|t| fold_title(t)).filter(|t| !t.is_empty()).collect();
    if wanted.is_empty() {
        return None;
    }
    let mut titles: Vec<(TitleKind, String)> = hit.titles.iter().map(|t| (t.kind, fold_title(&t.title))).collect();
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
/// a year within one, and an anime signal (Japanese, JP origin or the TMDb
/// Animation genre).
pub(crate) fn score_tmdb_hit(hit: &TmdbTvHit, wanted_titles: &[String], year: Option<u16>) -> Option<i32> {
    let wanted: Vec<String> = wanted_titles.iter().map(|t| fold_title(t)).filter(|t| !t.is_empty()).collect();
    let name = hit.name.as_deref().map(fold_title).filter(|t| wanted.contains(t)).map(|_| 40);
    let original = hit.original_name.as_deref().map(fold_title).filter(|t| wanted.contains(t)).map(|_| 36);
    let title_score = name.max(original)?;
    let anime = hit.original_language.as_deref() == Some("ja")
        || hit.origin_country.iter().any(|c| c == "JP")
        || hit.genre_ids.contains(&16);
    if !anime {
        return None;
    }
    let found_year = hit.first_air_date.as_deref().and_then(|d| d.get(..4)).and_then(|y| y.parse().ok());
    let score = title_score + year_score(found_year, year)? + 20;
    (score >= MIN_MATCH_SCORE).then_some(score)
}

fn tmdb_key(tmdb_id: u64) -> String {
    format!("{XWALK_TMDB_PREFIX}{tmdb_id}")
}

fn anilist_key(anilist_id: u64) -> String {
    format!("{XWALK_AL_PREFIX}{anilist_id}")
}

/// Cached crosswalk decision: `Some(Some(id))` a fresh positive, `Some(None)` a
/// fresh genuine miss, `None` nothing fresh.
async fn cached_decision(state: &BrainState, key: &str) -> Option<Option<u64>> {
    let (value, updated_at) = state.db.kv_get_with_updated_at(key).await.ok().flatten()?;
    if value == XWALK_NONE {
        return velvet_db::is_fresh(updated_at, Utc::now(), XWALK_NEGATIVE_TTL_SECS).then_some(None);
    }
    let id = value.parse::<u64>().ok().filter(|&n| n > 0)?;
    velvet_db::is_fresh(updated_at, Utc::now(), XWALK_POSITIVE_TTL_SECS).then_some(Some(id))
}

async fn wait_for_leader(notify: std::sync::Arc<tokio::sync::Notify>) {
    let _ = tokio::time::timeout(FOLLOWER_WAIT, notify.notified()).await;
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
    for id in [format!("anime:{tmdb_id}"), format!("series:{tmdb_id}"), format!("tv:{tmdb_id}")] {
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
async fn search_anilist_for(state: &BrainState, show: &TmdbShowLite) -> XwalkSearch {
    if !state.plugins.evidence_provider_ids().iter().any(|id| id == "anilist") {
        return XwalkSearch::Retryable;
    }
    let year = show.year();
    let mut queries: Vec<String> = Vec::new();
    for t in [show.name.as_deref(), show.original_name.as_deref()].into_iter().flatten() {
        let t = t.trim();
        if !t.is_empty() && t.len() <= 200 && !queries.iter().any(|q| fold_title(q) == fold_title(t)) {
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
        if !crate::anime::acquire_anilist_slot(state) {
            retryable = true;
            break;
        }
        let op = velvet_plugins::EvidenceOp::Search { query: query.clone(), kind: Some(MediaKind::Anime) };
        let (res, _) = state
            .plugins
            .evidence("anilist", &op, &velvet_plugins::EvidencePageRequest::default())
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

/// Turn collected scores into an outcome. A unique winner is found even when a
/// later query failed; a miss is only genuine when every query ran.
fn decide(scores: &HashMap<u64, i32>, executed: bool, retryable: bool) -> XwalkSearch {
    if let Some(id) = unique_best(scores) {
        return XwalkSearch::Found(id);
    }
    if !scores.is_empty() && executed {
        // Distinct works tied for the top score: ambiguous, a genuine "no".
        return XwalkSearch::NotFound;
    }
    if executed && !retryable { XwalkSearch::NotFound } else { XwalkSearch::Retryable }
}

/// TMDb `/search/tv` for an AniList franchise root (English, then Romaji).
async fn search_tmdb_for(state: &BrainState, titles: &[String], year: Option<u16>) -> XwalkSearch {
    let queries: Vec<&String> = titles.iter().take(2).collect();
    if queries.is_empty() {
        return XwalkSearch::Retryable;
    }
    let mut scores: HashMap<u64, i32> = HashMap::new();
    let mut executed = false;
    let mut retryable = false;
    for query in queries {
        let res = state
            .tmdb_get_text(
                "/search/tv",
                &[("query", query.as_str()), ("include_adult", "false"), ("language", "en-US")],
            )
            .await;
        match res.ok().and_then(|raw| serde_json::from_str::<TmdbTvSearch>(&raw).ok()) {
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
        if unique_best(&scores).is_some_and(|id| scores[&id] >= 80) {
            break;
        }
    }
    decide(&scores, executed, retryable)
}

/// Main-line cours of the franchise from `start_work` onward (spine order:
/// prequels before sequels), skipping films, OVAs, specials and recaps.
async fn main_cours_from(state: &BrainState, start_work: i64) -> Vec<CourShape> {
    let Ok(spine) = state.db.franchise_spine(start_work).await else {
        return vec![CourShape { work_id: start_work, episodes: None }];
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
        if !matches!(w.entity_kind, EntityKind::Cour | EntityKind::Series | EntityKind::Ona | EntityKind::Short) {
            continue;
        }
        out.push(CourShape { work_id: w.work_id, episodes: w.episode_count.filter(|&n| n > 0) });
        if out.len() >= MAX_LINKED_COURS {
            break;
        }
    }
    if out.is_empty() {
        out.push(CourShape { work_id: start_work, episodes: None });
    }
    out
}

/// The franchise's first main cour (the spine root a TMDb show starts on).
async fn franchise_root_cour(state: &BrainState, work_id: i64) -> Option<i64> {
    let spine = state.db.franchise_spine(work_id).await.ok()?;
    spine
        .entries
        .iter()
        .find(|e| matches!(e.work.entity_kind, EntityKind::Cour | EntityKind::Series | EntityKind::Ona | EntityKind::Short))
        .map(|e| e.work.work_id)
        .or(Some(work_id))
}

fn crosswalk_alias(tmdb_id: u64, work_id: i64, span: Option<AliasSpan>) -> EntityAlias {
    let mut alias = EntityAlias::new("tmdb", "tv", tmdb_id.to_string(), work_id);
    alias.span = span;
    alias.confidence = LINK_CONFIDENCE;
    alias.provenance = CROSSWALK_PROVENANCE.into();
    alias.state = AliasState::Confirmed;
    alias
}

/// Write (or refresh) the crosswalk aliases of one TMDb show onto the spine
/// that starts at `root_work`: the laid spans when TMDb's seasons are known,
/// else a whole-show alias on the root cour. Stale crosswalk aliases of this
/// show are removed, but known-good spans are never downgraded to a
/// whole-show guess because TMDb was unreachable this time.
pub(crate) async fn reconcile_links(state: &BrainState, tmdb_id: u64, show: Option<&TmdbShowLite>, root_work: i64) {
    let cours = main_cours_from(state, root_work).await;
    let seasons = show.map(TmdbShowLite::regular_seasons).unwrap_or_default();
    let laid = lay_spans(&seasons, &cours);
    let existing: Vec<EntityAlias> = state
        .db
        .aliases_for_external("tmdb", "tv", &tmdb_id.to_string())
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.provenance == CROSSWALK_PROVENANCE)
        .collect();
    let desired: Vec<(i64, Option<AliasSpan>)> = if !laid.is_empty() {
        laid.into_iter().map(|(w, s)| (w, Some(s))).collect()
    } else if existing.iter().any(|a| a.span.is_some()) {
        // TMDb seasons unknown right now: keep the spans we have.
        return;
    } else {
        vec![(root_work, None)]
    };
    for alias in &existing {
        if !desired.iter().any(|(w, s)| *w == alias.work_id && *s == alias.span) {
            let _ = state.db.delete_alias(alias.alias_id).await;
        }
    }
    for (work_id, span) in desired {
        if let Err(err) = state.db.upsert_alias(&crosswalk_alias(tmdb_id, work_id, span)).await {
            tracing::debug!(tmdb_id, work_id, error = %err, "crosswalk alias write failed");
        }
    }
    let _ = state.db.kv_set(&format!("{XWALK_SPANS_PREFIX}{tmdb_id}"), &root_work.to_string()).await;
}

/// Re-reconcile a linked show when its spans are stale (the AniList side may
/// have learned new sequels, TMDb may have added seasons). Never blocks behind
/// another refresh of the same show.
async fn refresh_links_if_stale(state: &BrainState, tmdb_id: u64, root_work: i64) {
    let key = format!("{XWALK_SPANS_PREFIX}{tmdb_id}");
    if let Ok(Some((_, updated_at))) = state.db.kv_get_with_updated_at(&key).await
        && velvet_db::is_fresh(updated_at, Utc::now(), XWALK_SPANS_TTL_SECS)
    {
        return;
    }
    let SingleFlight::Leader(_guard) = crate::anime::enter_single_flight(state, &key) else {
        return;
    };
    if let Some(al) = anilist_id_of(state, root_work).await {
        let _ = crate::anime::hydrate_anilist_work(state, al).await;
    }
    let show = tmdb_show_lite(state, tmdb_id).await;
    reconcile_links(state, tmdb_id, show.as_ref(), root_work).await;
}

/// The AniList Franchise Spine root cour for a TMDb anime show, linking it on
/// first use. `None` when AniList has no strict match (or is unavailable):
/// callers fall back to the legacy TMDb series view.
pub(crate) async fn link_tmdb_show(state: &BrainState, tmdb_id: u64) -> Option<i64> {
    if tmdb_id == 0 {
        return None;
    }
    let media_id = format!("anime:{tmdb_id}");
    let linked = |found: HashMap<String, i64>| found.get(&media_id).copied();
    if let Some(wid) = state.db.native_work_ids_for_media(&[media_id.as_str()]).await.ok().and_then(linked) {
        refresh_links_if_stale(state, tmdb_id, wid).await;
        return Some(wid);
    }
    let key = tmdb_key(tmdb_id);
    let _guard = match crate::anime::enter_single_flight(state, &key) {
        SingleFlight::Leader(guard) => guard,
        SingleFlight::Follower(notify) => {
            wait_for_leader(notify).await;
            return state.db.native_work_ids_for_media(&[media_id.as_str()]).await.ok().and_then(linked);
        }
    };
    let cached = cached_decision(state, &key).await;
    if cached == Some(None) {
        return None;
    }
    let show = tmdb_show_lite(state, tmdb_id).await;
    let outcome = match cached.flatten() {
        Some(al) => XwalkSearch::Found(al),
        None => match &show {
            Some(show) => search_anilist_for(state, show).await,
            None => XwalkSearch::Retryable,
        },
    };
    match outcome {
        XwalkSearch::Found(anilist_id) => {
            // The matched cour is where this TMDb show starts (title + first-air
            // year), even when the franchise has earlier entries.
            let root = crate::anime::hydrate_anilist_work(state, anilist_id).await?;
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

/// The TMDb show of an AniList-discovered work (This Season, Studios, Genres),
/// linking it on first use through TMDb `/search/tv` on the franchise root
/// cour's English / Romaji titles. Needs a TMDb key; `None` when TMDb has no
/// strict match. A TMDb show already linked to another franchise is never
/// re-pointed.
pub(crate) async fn link_anilist_work_to_tmdb(state: &BrainState, work_id: i64) -> Option<u64> {
    if let Some((tmdb, _)) = tmdb_link_for_work(state, work_id).await {
        return Some(tmdb);
    }
    if !state.has_secret("tmdb") {
        return None;
    }
    let root = franchise_root_cour(state, work_id).await?;
    if root != work_id
        && let Some((tmdb, _)) = tmdb_link_for_work(state, root).await
    {
        return Some(tmdb);
    }
    let anilist_root = anilist_id_of(state, root).await?;
    let key = anilist_key(anilist_root);
    let _guard = match crate::anime::enter_single_flight(state, &key) {
        SingleFlight::Leader(guard) => guard,
        SingleFlight::Follower(notify) => {
            wait_for_leader(notify).await;
            return tmdb_link_for_work(state, work_id).await.map(|(t, _)| t);
        }
    };
    let outcome = match cached_decision(state, &key).await {
        Some(None) => return None,
        Some(Some(tmdb)) => XwalkSearch::Found(tmdb),
        None => {
            let work = state.db.get_work(root).await.ok().flatten()?;
            let titles = search_titles(state, root).await;
            search_tmdb_for(state, &titles, work.year).await
        }
    };
    match outcome {
        XwalkSearch::Found(tmdb) => {
            let other = state
                .db
                .native_work_ids_for_media(&[format!("anime:{tmdb}").as_str()])
                .await
                .ok()
                .and_then(|m| m.into_values().next());
            if let Some(other) = other {
                let members: HashSet<i64> = state
                    .db
                    .franchise_spine(root)
                    .await
                    .map(|s| s.entries.iter().map(|e| e.work.work_id).collect())
                    .unwrap_or_default();
                if !members.contains(&other) {
                    tracing::debug!(tmdb, work_id, "TMDb show already linked to another franchise");
                    let _ = state.db.kv_set(&key, XWALK_NONE).await;
                    return None;
                }
            }
            let _ = state.db.kv_set(&key, &tmdb.to_string()).await;
            let _ = state.db.kv_set(&tmdb_key(tmdb), &anilist_root.to_string()).await;
            let show = tmdb_show_lite(state, tmdb).await;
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
        if !state.try_begin_job(&job) {
            continue;
        }
        let state = state.clone();
        tokio::spawn(async move {
            let _ = link_anilist_work_to_tmdb(&state, work_id).await;
            state.end_job(&job);
        });
    }
}

async fn anilist_id_of(state: &BrainState, work_id: i64) -> Option<u64> {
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

/// True when the spine can represent the show's newest legacy progress row (or
/// there is none). A row no crosswalk span covers must keep the legacy TMDb
/// view, or that bookmark would silently disappear.
pub(crate) async fn legacy_progress_covered(state: &BrainState, tmdb_id: u64) -> bool {
    let Some((season, episode)) = newest_legacy_row(state, tmdb_id).await else {
        return true;
    };
    state
        .db
        .aliases_for_external("tmdb", "tv", &tmdb_id.to_string())
        .await
        .unwrap_or_default()
        .iter()
        .filter(|a| a.provenance == CROSSWALK_PROVENANCE && a.state == AliasState::Confirmed)
        .any(|a| span_unit(a.span.as_ref(), season, episode).is_some())
}

/// Resolve a TMDb anime show onto its spine, landing on the cour that holds
/// the newest legacy progress row (TMDb S1E30 on a 28-episode cour 1 →
/// cour 2), else the root cour. `None` when the show isn't linked or its
/// newest row isn't covered by any span (the legacy view keeps it).
pub(crate) async fn resolve_tmdb_anime(state: &BrainState, tmdb_id: u64) -> Option<i64> {
    let root = link_tmdb_show(state, tmdb_id).await?;
    let Some((season, episode)) = newest_legacy_row(state, tmdb_id).await else {
        return Some(root);
    };
    let aliases = state.db.aliases_for_external("tmdb", "tv", &tmdb_id.to_string()).await.ok()?;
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
    let episode = u32::from(episode);
    match span {
        None => (season == 1 && episode >= 1).then_some(episode),
        Some(s) => {
            if s.season.unwrap_or(1) != season {
                return None;
            }
            let start = s.ep_start.unwrap_or(1);
            if episode < start || s.ep_end.is_some_and(|end| episode > end) {
                return None;
            }
            Some(s.work_ep_start.unwrap_or(1) + (episode - start))
        }
    }
}

/// TMDb `(season, episode)` of a work-relative unit inside one alias span.
pub(crate) fn unit_tmdb_coords(span: Option<&AliasSpan>, unit: u32) -> Option<(u16, u32)> {
    match span {
        None => Some((1, unit)),
        Some(s) => {
            let wstart = s.work_ep_start.unwrap_or(1);
            let ep = s.ep_start.unwrap_or(1).checked_add(unit.checked_sub(wstart)?)?;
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
    spans.iter().find_map(|s| unit_tmdb_coords(s.as_ref(), unit))
}

/// The confirmed TMDb TV link of one work, preferring an explicit span.
pub(crate) async fn tmdb_link_for_work(state: &BrainState, work_id: i64) -> Option<(u64, Option<AliasSpan>)> {
    state
        .db
        .get_aliases_for_work(work_id)
        .await
        .ok()?
        .into_iter()
        .filter(|a| a.namespace == "tmdb" && a.entity_kind == "tv" && a.state == AliasState::Confirmed)
        .min_by_key(|a| (a.span.is_none(), a.span.and_then(|s| s.season), a.span.and_then(|s| s.ep_start), a.alias_id))
        .and_then(|a| Some((a.external_id.parse::<u64>().ok().filter(|&n| n > 0)?, a.span)))
}

/// Every confirmed span of a work's TMDb TV link (one per TMDb season for
/// long-running entries), for unit → TMDb episode mapping.
pub(crate) async fn tmdb_spans_for_work(state: &BrainState, work_id: i64) -> Option<(u64, Vec<Option<AliasSpan>>)> {
    let (tmdb, _) = tmdb_link_for_work(state, work_id).await?;
    let spans = state
        .db
        .get_aliases_for_work(work_id)
        .await
        .ok()?
        .into_iter()
        .filter(|a| {
            a.namespace == "tmdb"
                && a.entity_kind == "tv"
                && a.state == AliasState::Confirmed
                && a.external_id == tmdb.to_string()
        })
        .map(|a| a.span)
        .collect();
    Some((tmdb, spans))
}

/// Legacy TMDb progress mapped onto spine units: `work_id → unit → newest row`
/// (rows renumbered to `season = 1, episode = unit`, normalized at the 88%
/// anime threshold). Only crosswalk spans are trusted.
pub(crate) async fn legacy_overlay(state: &BrainState, work_ids: &[i64]) -> HashMap<i64, HashMap<u32, WatchProgress>> {
    let mut out: HashMap<i64, HashMap<u32, WatchProgress>> = HashMap::new();
    let mut rows_by_tmdb: HashMap<u64, Vec<WatchProgress>> = HashMap::new();
    for &wid in work_ids {
        let Ok(aliases) = state.db.get_aliases_for_work(wid).await else { continue };
        for alias in aliases.into_iter().filter(|a| {
            a.namespace == "tmdb"
                && a.entity_kind == "tv"
                && a.provenance == CROSSWALK_PROVENANCE
                && a.state == AliasState::Confirmed
        }) {
            let Ok(tmdb) = alias.external_id.parse::<u64>() else { continue };
            if let std::collections::hash_map::Entry::Vacant(slot) = rows_by_tmdb.entry(tmdb) {
                let mut rows = state.db.series_watch_progress(tmdb).await.unwrap_or_default();
                for row in &mut rows {
                    velvet_db::normalize_watched(row, Some(MediaKind::Anime));
                }
                slot.insert(rows);
            }
            for row in &rows_by_tmdb[&tmdb] {
                let (Some(season), Some(episode)) = (row.season, row.episode) else { continue };
                let Some(unit) = span_unit(alias.span.as_ref(), season, episode) else { continue };
                let mut mapped = row.clone();
                mapped.season = Some(1);
                mapped.episode = u16::try_from(unit).ok();
                let slot = out.entry(wid).or_default().entry(unit).or_insert_with(|| mapped.clone());
                if mapped.last_played > slot.last_played {
                    *slot = mapped;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::WorkDomain;
    use velvet_proto::lenses::{EvidenceIds, EvidenceTitle};

    fn cour(work_id: i64, episodes: Option<u32>) -> CourShape {
        CourShape { work_id, episodes }
    }

    fn span(season: u16, start: u32, end: u32) -> AliasSpan {
        AliasSpan { season: Some(season), ep_start: Some(start), ep_end: Some(end), work_ep_start: Some(1) }
    }

    fn span_w(season: u16, start: u32, end: Option<u32>, work_ep_start: u32) -> AliasSpan {
        AliasSpan { season: Some(season), ep_start: Some(start), ep_end: end, work_ep_start: Some(work_ep_start) }
    }

    #[test]
    fn flat_tmdb_season_splits_across_cours() {
        // Frieren: TMDb 209867 Season 1 = 38 episodes; AniList cours 28 + 10.
        let spans = lay_spans(&[(1, 38)], &[cour(1, Some(28)), cour(2, Some(10))]);
        assert_eq!(spans, vec![(1, span(1, 1, 28)), (2, span(1, 29, 38))]);
    }

    #[test]
    fn one_tmdb_season_per_cour() {
        let spans = lay_spans(&[(1, 12), (2, 12), (3, 13)], &[cour(7, Some(12)), cour(8, Some(12)), cour(9, Some(13))]);
        assert_eq!(spans, vec![(7, span(1, 1, 12)), (8, span(2, 1, 12)), (9, span(3, 1, 13))]);
    }

    #[test]
    fn long_running_entries_span_several_tmdb_seasons() {
        // One AniList entry (Naruto Shippuden-style) across three TMDb seasons.
        assert_eq!(
            lay_spans(&[(1, 3), (2, 4), (3, 5)], &[cour(1, Some(12))]),
            vec![(1, span_w(1, 1, Some(3), 1)), (1, span_w(2, 1, Some(4), 4)), (1, span_w(3, 1, Some(5), 8))]
        );
        // A long entry ending mid-season hands the rest of that season to the next cour.
        assert_eq!(
            lay_spans(&[(1, 3), (2, 4)], &[cour(1, Some(5)), cour(2, Some(2))]),
            vec![(1, span_w(1, 1, Some(3), 1)), (1, span_w(2, 1, Some(2), 4)), (2, span_w(2, 3, Some(4), 1))]
        );
        // Units map back through the right season span.
        let spans: Vec<Option<AliasSpan>> =
            lay_spans(&[(1, 3), (2, 4), (3, 5)], &[cour(1, Some(12))]).into_iter().map(|(_, s)| Some(s)).collect();
        assert_eq!(unit_tmdb_coords_any(&spans, 3), Some((1, 3)));
        assert_eq!(unit_tmdb_coords_any(&spans, 4), Some((2, 1)));
        assert_eq!(unit_tmdb_coords_any(&spans, 12), Some((3, 5)));
        assert_eq!(unit_tmdb_coords_any(&spans, 13), None);
        assert_eq!(span_unit(spans[1].as_ref(), 2, 4), Some(7));
    }

    #[test]
    fn airing_cours_stay_open_ended_and_mismatches_never_guess() {
        // Second cour longer than what is left of TMDb: no span for it.
        assert_eq!(lay_spans(&[(1, 24)], &[cour(1, Some(12)), cour(2, Some(13))]), vec![(1, span(1, 1, 12))]);
        // A still-airing last cour claims the rest, open-ended so new episodes keep mapping.
        let airing = lay_spans(&[(1, 28), (2, 10)], &[cour(1, Some(28)), cour(2, None)]);
        assert_eq!(airing, vec![(1, span(1, 1, 28)), (2, span_w(2, 1, None, 1))]);
        assert_eq!(span_unit(Some(&airing[1].1), 2, 14), Some(14), "episode 14 aired after the link");
        let mid = lay_spans(&[(1, 10)], &[cour(1, Some(6)), cour(2, None)]);
        assert_eq!(mid, vec![(1, span(1, 1, 6)), (2, span_w(1, 7, None, 1))]);
        // An unknown-count cour followed by a counted one can't be placed.
        assert_eq!(lay_spans(&[(1, 12), (2, 12)], &[cour(1, None), cour(2, Some(12))]), vec![]);
        assert!(lay_spans(&[], &[cour(1, Some(12))]).is_empty());
        assert!(lay_spans(&[(1, 12)], &[cour(1, Some(24))]).is_empty());
    }

    #[test]
    fn spans_round_trip_tmdb_numbering() {
        let s2 = span(1, 29, 38);
        assert_eq!(span_unit(Some(&s2), 1, 30), Some(2), "TMDb S1E30 is cour 2 episode 2");
        assert_eq!(span_unit(Some(&s2), 1, 28), None);
        assert_eq!(span_unit(Some(&s2), 2, 30), None);
        assert_eq!(unit_tmdb_coords(Some(&s2), 2), Some((1, 30)));
        assert_eq!(unit_tmdb_coords(Some(&s2), 11), None);
        let s1 = span(1, 1, 28);
        assert_eq!(span_unit(Some(&s1), 1, 3), Some(3), "TMDb S1E03 is cour 1 episode 3");
        assert_eq!(span_unit(None, 1, 5), Some(5));
        assert_eq!(span_unit(None, 2, 5), None);
    }

    fn hit(id: u64, title: &str, romaji: &str, year: u16, kind: EntityKind) -> WorkEvidence {
        WorkEvidence {
            ids: EvidenceIds { anilist: Some(id), ..Default::default() },
            kind,
            domain: WorkDomain::Anime,
            title: title.into(),
            titles: vec![EvidenceTitle { kind: TitleKind::Romaji, lang: None, title: romaji.into() }],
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
        let wanted = vec!["Frieren: Beyond Journey's End".to_string(), "葬送のフリーレン".to_string()];
        let good = hit(1, "Frieren: Beyond Journey’s End", "Sousou no Frieren", 2023, EntityKind::Cour);
        assert!(score_candidate(&good, &wanted, Some(2023)).is_some());
        assert!(score_candidate(&good, &wanted, Some(2024)).is_some(), "year within one");
        assert!(score_candidate(&good, &wanted, Some(2019)).is_none(), "wrong year");
        let other = hit(2, "Frieren: Mini Anime", "Sousou no Frieren: Mini", 2023, EntityKind::Cour);
        assert!(score_candidate(&other, &wanted, Some(2023)).is_none(), "no partial matches");
        let native = hit(3, "Frieren", "葬送のフリーレン", 2023, EntityKind::Cour);
        assert!(score_candidate(&native, &wanted, Some(2023)).is_some(), "native title matches TMDb original_name");
        for kind in [EntityKind::Movie, EntityKind::Ova, EntityKind::Special] {
            let same_title = hit(4, "Frieren: Beyond Journey's End", "x", 2023, kind);
            assert!(score_candidate(&same_title, &wanted, Some(2023)).is_none(), "{kind:?} is never a TV show");
        }
    }

    #[test]
    fn ties_are_ambiguous_and_misses_only_cache_when_a_search_ran() {
        let tied: HashMap<u64, i32> = [(1, 90), (2, 90)].into();
        assert_eq!(unique_best(&tied), None);
        assert_eq!(decide(&tied, true, false), XwalkSearch::NotFound);
        let clear: HashMap<u64, i32> = [(1, 90), (2, 60)].into();
        assert_eq!(decide(&clear, true, true), XwalkSearch::Found(1), "a unique winner survives a later failure");
        let none = HashMap::new();
        assert_eq!(decide(&none, true, false), XwalkSearch::NotFound);
        assert_eq!(decide(&none, true, true), XwalkSearch::Retryable, "a failed query may have matched");
        assert_eq!(decide(&none, false, true), XwalkSearch::Retryable, "429 / no slot never caches a miss");
        assert_eq!(decide(&none, false, false), XwalkSearch::Retryable);
    }

    #[test]
    fn tmdb_hits_need_title_year_and_an_anime_signal() {
        let titles = vec!["Dragon Ball Super: Beerus".to_string(), "Dragon Ball Daima".to_string()];
        let anime = TmdbTvHit {
            id: 1,
            name: Some("Dragon Ball Super: Beerus".into()),
            first_air_date: Some("2025-10-04".into()),
            original_language: Some("ja".into()),
            ..Default::default()
        };
        assert!(score_tmdb_hit(&anime, &titles, Some(2025)).is_some());
        let live_action = TmdbTvHit { original_language: Some("en".into()), ..anime_clone(&anime) };
        assert!(score_tmdb_hit(&live_action, &titles, Some(2025)).is_none(), "no anime signal");
        let animated_us = TmdbTvHit { original_language: Some("en".into()), genre_ids: vec![16], ..anime_clone(&anime) };
        assert!(score_tmdb_hit(&animated_us, &titles, Some(2025)).is_some(), "TMDb Animation genre counts");
        assert!(score_tmdb_hit(&anime, &titles, Some(2019)).is_none(), "wrong year");
        let other = TmdbTvHit { name: Some("Dragon Ball".into()), ..anime_clone(&anime) };
        assert!(score_tmdb_hit(&other, &titles, Some(2025)).is_none(), "exact titles only");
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
