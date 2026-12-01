//! TMDb ↔ AniList crosswalk: puts legacy `anime:<tmdb>` / `series:<tmdb>`
//! titles onto the AniList Franchise Spine, so every surface (Search,
//! Popular, Trending, Continue Watching, History, This Season) opens the same
//! multi-cour structure instead of TMDb's lumped "Season 1: 38 episodes".
//!
//! There is no offline TMDb→AniList table in Velvet, so a TMDb show is
//! matched by title + first-air year through the `anilist` plugin's `search`
//! op (strict: an exact folded title match and a year within one), then the
//! AniList work is hydrated (`hydrate_anilist_work`, full sequel/prequel
//! spine) and the TMDb show is linked onto each main cour with an explicit
//! episode span, e.g. Frieren TMDb 209867 S1E1–28 → cour 1 and S1E29–38 →
//! cour 2 (`work_ep_start = 1`). Both TMDb layouts fall out of one walk:
//! one TMDb season per cour, or one flat TMDb season spanning several cours.
//! Links are cached (`anime:xwalk:tmdb:<id>`), negative results for a day.
//!
//! Legacy progress stays where it is (`watch_progress` under `anime:<tmdb>`);
//! [`legacy_overlay`] maps those rows through the spans so the spine shows
//! the right watched marks, resume point and Next Up without rewriting any
//! history.

use std::collections::HashMap;

use chrono::Utc;
use serde::Deserialize;
use velvet_db::{EpisodeHint, Resolution};
use velvet_proto::lenses::WorkEvidence;
use velvet_proto::works::{AliasSpan, AliasState, EntityAlias, EntityKind, TitleKind};
use velvet_proto::{MediaKind, WatchProgress};

use crate::BrainState;

/// Provenance of TMDb aliases written by this crosswalk.
pub(crate) const CROSSWALK_PROVENANCE: &str = "crosswalk";
const XWALK_KEY_PREFIX: &str = "anime:xwalk:tmdb:";
const XWALK_NONE: &str = "none";
const XWALK_NEGATIVE_TTL_SECS: u64 = 24 * 3600;
const XWALK_POSITIVE_TTL_SECS: u64 = 30 * 24 * 3600;
const LINK_CONFIDENCE: f64 = 0.9;
/// Longest franchise walk when laying TMDb seasons over cours.
const MAX_LINKED_COURS: usize = 24;

#[derive(Debug, Default, Deserialize)]
struct TmdbShowLite {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    seasons: Vec<TmdbSeasonLite>,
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
/// over franchise cours in order. Each cour consumes episodes from the
/// current TMDb season; an exactly-consumed season advances to the next.
/// Covers "one TMDb season per cour" and "one flat TMDb season spanning
/// several cours" alike. Stops at the first cour that doesn't fit, so a
/// mismatch never produces a wrong span. A trailing cour with an unknown
/// episode count (still airing) takes whatever its season has left.
pub(crate) fn lay_spans(seasons: &[(u16, u32)], cours: &[CourShape]) -> Vec<(i64, AliasSpan)> {
    let mut out = Vec::new();
    let mut s_idx = 0usize;
    let mut offset = 0u32;
    for (i, cour) in cours.iter().enumerate() {
        let Some(&(season, season_eps)) = seasons.get(s_idx) else {
            break;
        };
        if season_eps == 0 {
            break;
        }
        let eps = match cour.episodes {
            Some(n) if n > 0 => n,
            // Airing (count unknown): only the last known cour may claim the rest.
            None if i + 1 == cours.len() || cours[i + 1..].iter().all(|c| c.episodes.is_none()) => {
                season_eps - offset
            }
            _ => break,
        };
        if eps == 0 || offset + eps > season_eps {
            break;
        }
        out.push((
            cour.work_id,
            AliasSpan {
                season: Some(season),
                ep_start: Some(offset + 1),
                ep_end: Some(offset + eps),
                work_ep_start: Some(1),
            },
        ));
        offset += eps;
        if offset == season_eps {
            s_idx += 1;
            offset = 0;
        }
        if cour.episodes.is_none() {
            break;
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

/// Score an AniList search hit against a TMDb show; `None` = not the same
/// show. Requires an exact folded title match on any AniList title and a
/// first-air year within one (when both are known).
pub(crate) fn score_candidate(hit: &WorkEvidence, wanted_titles: &[String], year: Option<u16>) -> Option<i32> {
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
    let year_score = match (hit.year, year) {
        (Some(a), Some(b)) if a == b => 30,
        (Some(a), Some(b)) if a.abs_diff(b) == 1 => 12,
        (Some(_), Some(_)) => return None,
        _ => 0,
    };
    let kind_score = match hit.kind {
        EntityKind::Cour | EntityKind::Series => 20,
        EntityKind::Ona | EntityKind::Short => 10,
        EntityKind::Movie | EntityKind::Ova | EntityKind::Special => -30,
        EntityKind::Franchise | EntityKind::Extra => return None,
    };
    Some(best_title + year_score + kind_score)
}

fn xwalk_key(tmdb_id: u64) -> String {
    format!("{XWALK_KEY_PREFIX}{tmdb_id}")
}

async fn tmdb_show_lite(state: &BrainState, tmdb_id: u64) -> Option<TmdbShowLite> {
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

/// AniList search for a TMDb show; the best strict match's AniList id.
async fn search_anilist_for(state: &BrainState, show: &TmdbShowLite) -> Option<u64> {
    if !state.plugins.evidence_provider_ids().iter().any(|id| id == "anilist") {
        return None;
    }
    let year = show
        .first_air_date
        .as_deref()
        .and_then(|d| d.get(..4))
        .and_then(|y| y.parse::<u16>().ok());
    let mut queries: Vec<String> = Vec::new();
    for t in [show.name.as_deref(), show.original_name.as_deref()].into_iter().flatten() {
        let t = t.trim();
        if !t.is_empty() && t.len() <= 200 && !queries.iter().any(|q| fold_title(q) == fold_title(t)) {
            queries.push(t.to_string());
        }
    }
    let mut best: Option<(i32, u64)> = None;
    for query in &queries {
        if !crate::anime::acquire_anilist_slot(state) {
            break;
        }
        let op = velvet_plugins::EvidenceOp::Search { query: query.clone(), kind: Some(MediaKind::Anime) };
        let (res, _) = state
            .plugins
            .evidence("anilist", &op, &velvet_plugins::EvidencePageRequest::default())
            .await;
        match res {
            Ok(page) => {
                for hit in &page.works {
                    let Some(al) = hit.ids.anilist else { continue };
                    if let Some(score) = score_candidate(hit, &queries, year)
                        && best.is_none_or(|(s, _)| score > s)
                    {
                        best = Some((score, al));
                    }
                }
            }
            Err(velvet_plugins::EvidenceFailure::RateLimited { retry_after }) => {
                crate::anime::note_anilist_rate_limit(state, retry_after);
                break;
            }
            Err(err) => tracing::debug!(query, error = %err, "anilist crosswalk search failed"),
        }
        if best.is_some_and(|(s, _)| s >= 80) {
            break;
        }
    }
    best.map(|(_, al)| al)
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

async fn write_links(state: &BrainState, tmdb_id: u64, show: Option<&TmdbShowLite>, root_work: i64) {
    let cours = main_cours_from(state, root_work).await;
    let seasons: Vec<(u16, u32)> = show
        .map(|s| {
            let mut v: Vec<(u16, u32)> = s
                .seasons
                .iter()
                .filter(|s| s.season_number >= 1)
                .filter_map(|s| Some((u16::try_from(s.season_number).ok()?, s.episode_count.unwrap_or(0))))
                .collect();
            v.sort_unstable();
            v
        })
        .unwrap_or_default();
    let mut spans = lay_spans(&seasons, &cours);
    if spans.is_empty() {
        // No season layout to trust: a whole-show link on the matched cour only.
        let mut alias = EntityAlias::new("tmdb", "tv", tmdb_id.to_string(), root_work);
        alias.confidence = LINK_CONFIDENCE;
        alias.provenance = CROSSWALK_PROVENANCE.into();
        alias.state = AliasState::Confirmed;
        if let Err(err) = state.db.upsert_alias(&alias).await {
            tracing::debug!(tmdb_id, error = %err, "crosswalk alias write failed");
        }
        return;
    }
    for (work_id, span) in spans.drain(..) {
        let mut alias = EntityAlias::new("tmdb", "tv", tmdb_id.to_string(), work_id);
        alias.span = Some(span);
        alias.confidence = LINK_CONFIDENCE;
        alias.provenance = CROSSWALK_PROVENANCE.into();
        alias.state = AliasState::Confirmed;
        if let Err(err) = state.db.upsert_alias(&alias).await {
            tracing::debug!(tmdb_id, work_id, error = %err, "crosswalk span alias write failed");
        }
    }
}

/// The AniList Franchise Spine root cour for a TMDb anime show, linking it on
/// first use. `None` when AniList has no strict match (or is unavailable):
/// callers fall back to the legacy TMDb series view.
pub(crate) async fn link_tmdb_show(state: &BrainState, tmdb_id: u64) -> Option<i64> {
    if tmdb_id == 0 {
        return None;
    }
    let media_id = format!("anime:{tmdb_id}");
    if let Ok(found) = state.db.native_work_ids_for_media(&[media_id.as_str()]).await
        && let Some(&wid) = found.get(&media_id)
    {
        // Linked earlier: refresh the AniList side lazily (TTL-gated inside).
        if let Some(al) = anilist_id_of(state, wid).await {
            let _ = crate::anime::hydrate_anilist_work(state, al).await;
        }
        return Some(wid);
    }
    let key = xwalk_key(tmdb_id);
    let cached = state.db.kv_get_with_updated_at(&key).await.ok().flatten();
    let cached_al = match &cached {
        Some((value, updated_at)) if value == XWALK_NONE => {
            if velvet_db::is_fresh(*updated_at, Utc::now(), XWALK_NEGATIVE_TTL_SECS) {
                return None;
            }
            None
        }
        Some((value, updated_at)) if velvet_db::is_fresh(*updated_at, Utc::now(), XWALK_POSITIVE_TTL_SECS) => {
            value.parse::<u64>().ok().filter(|&n| n > 0)
        }
        _ => None,
    };
    let show = tmdb_show_lite(state, tmdb_id).await;
    let anilist_id = match cached_al {
        Some(al) => Some(al),
        None => match &show {
            Some(show) => search_anilist_for(state, show).await,
            None => None,
        },
    };
    let Some(anilist_id) = anilist_id else {
        // Only remember a miss when AniList was actually asked.
        if show.is_some() && state.plugins.evidence_provider_ids().iter().any(|id| id == "anilist") {
            let _ = state.db.kv_set(&key, XWALK_NONE).await;
        }
        return None;
    };
    let root = crate::anime::hydrate_anilist_work(state, anilist_id).await?;
    let _ = state.db.kv_set(&key, &anilist_id.to_string()).await;
    write_links(state, tmdb_id, show.as_ref(), root).await;
    Some(root)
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

/// Resolve a TMDb anime show onto its spine, landing on the cour that holds
/// the newest legacy progress row (TMDb S1E30 on a 28-episode cour 1 →
/// cour 2), else the root cour.
pub(crate) async fn resolve_tmdb_anime(state: &BrainState, tmdb_id: u64) -> Option<i64> {
    let root = link_tmdb_show(state, tmdb_id).await?;
    let newest = state
        .db
        .series_watch_progress(tmdb_id)
        .await
        .ok()
        .and_then(|rows| rows.into_iter().max_by_key(|r| r.last_played));
    if let Some(row) = newest
        && let (Some(season), Some(episode)) = (row.season, row.episode)
        && let Ok(aliases) = state.db.aliases_for_external("tmdb", "tv", &tmdb_id.to_string()).await
    {
        let covering = aliases
            .iter()
            .filter(|a| a.provenance == CROSSWALK_PROVENANCE && a.state == AliasState::Confirmed)
            .find(|a| span_unit(a.span.as_ref(), season, episode).is_some());
        if let Some(alias) = covering {
            return Some(alias.work_id);
        }
        // Fall back to the database's own ranking with the episode hint.
        if let Ok(Resolution::Resolved(r)) = state
            .db
            .resolve_work(
                "tmdb",
                "tv",
                &tmdb_id.to_string(),
                Some(EpisodeHint { season: Some(season), episode: Some(u32::from(episode)) }),
            )
            .await
            && r.work_id != root
            && anilist_id_of(state, r.work_id).await.is_some()
        {
            return Some(r.work_id);
        }
    }
    Some(root)
}

/// Work-relative unit of TMDb `(season, episode)` inside one alias span.
/// A whole-show alias (no span) maps season 1 episode N to unit N.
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

/// The confirmed TMDb TV link of one work (span included), if any.
pub(crate) async fn tmdb_link_for_work(state: &BrainState, work_id: i64) -> Option<(u64, Option<AliasSpan>)> {
    state
        .db
        .get_aliases_for_work(work_id)
        .await
        .ok()?
        .into_iter()
        .filter(|a| a.namespace == "tmdb" && a.entity_kind == "tv" && a.state == AliasState::Confirmed)
        .min_by_key(|a| (a.span.is_some(), a.alias_id))
        .and_then(|a| Some((a.external_id.parse::<u64>().ok().filter(|&n| n > 0)?, a.span)))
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
    use velvet_proto::lenses::{EvidenceIds, EvidenceTitle};
    use velvet_proto::WorkDomain;

    fn cour(work_id: i64, episodes: Option<u32>) -> CourShape {
        CourShape { work_id, episodes }
    }

    fn span(season: u16, start: u32, end: u32) -> AliasSpan {
        AliasSpan { season: Some(season), ep_start: Some(start), ep_end: Some(end), work_ep_start: Some(1) }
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
    fn mismatches_stop_instead_of_guessing_and_airing_cours_take_the_rest() {
        // Second cour longer than what is left of the season: no span for it.
        assert_eq!(lay_spans(&[(1, 24)], &[cour(1, Some(12)), cour(2, Some(13))]), vec![(1, span(1, 1, 12))]);
        // A still-airing last cour claims the remainder of its season.
        assert_eq!(
            lay_spans(&[(1, 28), (2, 10)], &[cour(1, Some(28)), cour(2, None)]),
            vec![(1, span(1, 1, 28)), (2, span(2, 1, 10))]
        );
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

    fn hit(title: &str, romaji: &str, year: u16, kind: EntityKind) -> WorkEvidence {
        WorkEvidence {
            ids: EvidenceIds { anilist: Some(154_587), ..Default::default() },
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
    fn candidates_need_an_exact_title_and_a_close_year() {
        let wanted = vec!["Frieren: Beyond Journey's End".to_string(), "葬送のフリーレン".to_string()];
        let good = hit("Frieren: Beyond Journey’s End", "Sousou no Frieren", 2023, EntityKind::Cour);
        assert!(score_candidate(&good, &wanted, Some(2023)).is_some());
        assert!(score_candidate(&good, &wanted, Some(2024)).is_some(), "year within one");
        assert!(score_candidate(&good, &wanted, Some(2019)).is_none(), "wrong year");
        let other = hit("Frieren: Mini Anime", "Sousou no Frieren: Mini", 2023, EntityKind::Cour);
        assert!(score_candidate(&other, &wanted, Some(2023)).is_none(), "no partial matches");
        let native = hit("Frieren", "葬送のフリーレン", 2023, EntityKind::Cour);
        assert!(score_candidate(&native, &wanted, Some(2023)).is_some(), "native title matches TMDb original_name");
        let film = hit("Frieren: Beyond Journey's End", "x", 2023, EntityKind::Movie);
        assert!(score_candidate(&film, &wanted, Some(2023)).unwrap() < score_candidate(&good, &wanted, Some(2023)).unwrap());
    }
}
