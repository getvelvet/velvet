//! Maps TMDb `(season, episode)` coordinates to Cinemeta/IMDb `(season, episode)`
//! coordinates for Stremio-protocol scrapers and debrid file selection.
//!
//! Velvet's series screens and watch progress follow TMDb's season structure,
//! where many anime (e.g. Jujutsu Kaisen, Demon Slayer, Solo Leveling, Dan Da Dan)
//! place all episodes under Season 1 (`S1 E1..E59`). Stremio addons (Torrentio,
//! Comet, Torz) index against Cinemeta/IMDb seasons (`S1`, `S2`, `S3`, …). Without
//! mapping, scraping `tt12343534:1:59` returns almost nothing (or stray fansubs),
//! while `tt12343534:3:12` returns the full catalog of English-subbed/dual-audio
//! releases.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::BrainState;
use crate::local::overlay::{
    EpisodeIdentity, days_apart, real_title, same_title, similar_titles, titles_conflict,
};
use crate::segments::TmdbEpisode;

const CINEMETA_BASE_URL: &str = "https://v3-cinemeta.strem.io";
const CINEMETA_TTL_SECS: u64 = 12 * 3600;
const CINEMETA_TIMEOUT: Duration = Duration::from_millis(3500);
const CINEMETA_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Maximum air-date difference (in days) treated as the same episode (covers JST/UTC offset).
const AIR_DATE_MATCH_DAYS: i64 = 2;
/// Minimum air-date disagreement (in days) before remapping a `(season, episode)` that
/// already exists directly in Cinemeta (catches divergent multi-season splits like Money Heist).
const AIR_DATE_CONFLICT_DAYS: i64 = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MappedEpisode {
    pub season: u16,
    pub episode: u16,
    /// 1-based regular-episode index across seasons >= 1, when known.
    pub absolute: Option<u16>,
    /// True when `(season, episode)` differs from the input TMDb coordinates.
    pub remapped: bool,
}

impl MappedEpisode {
    pub fn unchanged(season: u16, episode: u16, absolute: Option<u16>) -> Self {
        Self {
            season,
            episode,
            absolute,
            remapped: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CinemetaEpisode {
    #[serde(rename = "s")]
    pub season: u16,
    #[serde(rename = "e")]
    pub episode: u16,
    #[serde(rename = "d", default, skip_serializing_if = "Option::is_none")]
    pub released: Option<String>,
    #[serde(rename = "n", default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TmdbEpisodeContext {
    pub air_date: Option<NaiveDate>,
    pub name: Option<String>,
    /// 1-based regular-episode index computed from TMDb season counts.
    pub absolute_episode: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct RawCinemetaResponse {
    meta: Option<RawCinemetaMeta>,
}

#[derive(Debug, Deserialize)]
struct RawCinemetaMeta {
    #[serde(default)]
    videos: Vec<RawCinemetaVideo>,
}

#[derive(Debug, Deserialize)]
struct RawCinemetaVideo {
    season: Option<i64>,
    episode: Option<i64>,
    number: Option<i64>,
    released: Option<String>,
    name: Option<String>,
    title: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CachedTmdbShow {
    #[serde(default)]
    seasons: Vec<CachedTmdbSeason>,
}

#[derive(Debug, Deserialize)]
struct CachedTmdbSeason {
    season_number: i32,
    episode_count: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct CachedTmdbSeasonDetail {
    #[serde(default)]
    episodes: Vec<CachedTmdbEpisode>,
}

#[derive(Debug, Deserialize)]
struct CachedTmdbEpisode {
    episode_number: u16,
    name: Option<String>,
    air_date: Option<String>,
}

/// Validates IMDb IDs before interpolating into an upstream path (`tt` + ASCII digits).
pub(crate) fn is_valid_imdb_id(imdb_id: &str) -> bool {
    let Some(digits) = imdb_id.strip_prefix("tt") else {
        return false;
    };
    !digits.is_empty() && digits.len() <= 16 && digits.bytes().all(|b| b.is_ascii_digit())
}

fn parse_date(raw: Option<&str>) -> Option<NaiveDate> {
    let s = raw?.trim();
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
}

fn normalized_tokens(text: &str) -> HashSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 2)
        .map(|t| t.to_ascii_lowercase())
        .collect()
}

fn title_overlap(a: Option<&str>, b: Option<&str>) -> usize {
    let (Some(a), Some(b)) = (a, b) else {
        return 0;
    };
    let ta = normalized_tokens(a);
    let tb = normalized_tokens(b);
    ta.intersection(&tb).count()
}

/// Pure TMDb -> Cinemeta episode mapper (zero network / DB).
pub fn map_episode(
    tmdb_season: u16,
    tmdb_episode: u16,
    tmdb_ctx: Option<&TmdbEpisodeContext>,
    cinemeta: &[CinemetaEpisode],
) -> MappedEpisode {
    let abs_ep = tmdb_ctx
        .and_then(|c| c.absolute_episode)
        .or_else(|| (tmdb_season == 1 && tmdb_episode >= 1).then_some(tmdb_episode));

    // Specials (season 0) have show-specific numbering; leave untouched.
    if tmdb_season == 0 || tmdb_episode == 0 || cinemeta.is_empty() {
        return MappedEpisode::unchanged(tmdb_season, tmdb_episode, abs_ep);
    }

    // Deduplicate and sort regular episodes (`season >= 1, episode >= 1`) by `(season, episode)`.
    let mut by_key: BTreeMap<(u16, u16), &CinemetaEpisode> = BTreeMap::new();
    for ep in cinemeta {
        if ep.season >= 1 && ep.episode >= 1 {
            by_key.entry((ep.season, ep.episode)).or_insert(ep);
        }
    }
    if by_key.is_empty() {
        return MappedEpisode::unchanged(tmdb_season, tmdb_episode, abs_ep);
    }
    let regular: Vec<&CinemetaEpisode> = by_key.values().copied().collect();

    let tmdb_date = tmdb_ctx.and_then(|c| c.air_date);
    let tmdb_name = tmdb_ctx.and_then(|c| c.name.as_deref());

    let pick_by_air_date = |wanted: NaiveDate| -> Option<&CinemetaEpisode> {
        let mut best: Option<(&CinemetaEpisode, usize, i64, usize)> = None;
        for (idx, ep) in regular.iter().enumerate() {
            let Some(ep_date) = parse_date(ep.released.as_deref()) else {
                continue;
            };
            let day_diff = (ep_date - wanted).num_days().abs();
            if day_diff > AIR_DATE_MATCH_DAYS {
                continue;
            }
            let overlap = title_overlap(tmdb_name, ep.name.as_deref());
            let abs_dist = abs_ep
                .map(|a| (idx + 1).abs_diff(a as usize))
                .unwrap_or(usize::MAX);
            let better = match best {
                None => true,
                Some((_, best_overlap, best_days, best_dist)) => {
                    overlap > best_overlap
                        || (overlap == best_overlap && day_diff < best_days)
                        || (overlap == best_overlap
                            && day_diff == best_days
                            && abs_dist < best_dist)
                }
            };
            if better {
                best = Some((*ep, overlap, day_diff, abs_dist));
            }
        }
        best.map(|(ep, _, _, _)| ep)
    };

    if let Some(direct) = by_key.get(&(tmdb_season, tmdb_episode)).copied() {
        // Direct `(season, episode)` exists in Cinemeta: only remap if both air dates are known
        // and clearly disagree (divergent multi-season split such as Money Heist or One Piece).
        if let (Some(td), Some(cd)) = (tmdb_date, parse_date(direct.released.as_deref()))
            && (td - cd).num_days().abs() > AIR_DATE_CONFLICT_DAYS
        {
            if let Some(matched) = pick_by_air_date(td) {
                return MappedEpisode {
                    season: matched.season,
                    episode: matched.episode,
                    absolute: abs_ep,
                    remapped: (matched.season, matched.episode) != (tmdb_season, tmdb_episode),
                };
            }
            if let Some(n) = abs_ep
                && let Some(by_abs) = regular.get((n - 1) as usize)
            {
                let date_ok = parse_date(by_abs.released.as_deref())
                    .is_none_or(|d| (d - td).num_days().abs() <= AIR_DATE_CONFLICT_DAYS);
                if date_ok {
                    return MappedEpisode {
                        season: by_abs.season,
                        episode: by_abs.episode,
                        absolute: abs_ep,
                        remapped: (by_abs.season, by_abs.episode) != (tmdb_season, tmdb_episode),
                    };
                }
            }
        }
        return MappedEpisode::unchanged(tmdb_season, tmdb_episode, abs_ep);
    }

    // `(tmdb_season, tmdb_episode)` does NOT exist in Cinemeta (e.g. Jujutsu Kaisen S1 E59,
    // Demon Slayer S1 E63, Solo Leveling S1 E13): match by air date first, then by cumulative
    // regular-episode index.
    if let Some(td) = tmdb_date
        && let Some(matched) = pick_by_air_date(td)
    {
        return MappedEpisode {
            season: matched.season,
            episode: matched.episode,
            absolute: abs_ep,
            remapped: (matched.season, matched.episode) != (tmdb_season, tmdb_episode),
        };
    }

    if let Some(n) = abs_ep
        && n >= 1
        && let Some(by_abs) = regular.get((n - 1) as usize)
    {
        return MappedEpisode {
            season: by_abs.season,
            episode: by_abs.episode,
            absolute: Some(n),
            remapped: (by_abs.season, by_abs.episode) != (tmdb_season, tmdb_episode),
        };
    }

    MappedEpisode::unchanged(tmdb_season, tmdb_episode, abs_ep)
}

/// Parses a raw Cinemeta `/meta/series/{imdb}.json` payload into compact episode entries.
fn parse_cinemeta_payload(body: &str) -> Option<Vec<CinemetaEpisode>> {
    let parsed: RawCinemetaResponse = serde_json::from_str(body).ok()?;
    let videos = parsed.meta?.videos;
    let mut out = Vec::with_capacity(videos.len());
    for v in videos {
        let Some(season) = v.season.filter(|&s| (0..=u16::MAX as i64).contains(&s)) else {
            continue;
        };
        let ep_raw = v.episode.or(v.number);
        let Some(episode) = ep_raw.filter(|&e| (1..=u16::MAX as i64).contains(&e)) else {
            continue;
        };
        let released = v
            .released
            .as_deref()
            .and_then(|r| parse_date(Some(r)).map(|d| d.format("%Y-%m-%d").to_string()));
        let name = v
            .name
            .or(v.title)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        out.push(CinemetaEpisode {
            season: season as u16,
            episode: episode as u16,
            released,
            name,
        });
    }
    Some(out)
}

async fn load_tmdb_context(
    state: &Arc<BrainState>,
    tmdb_id: Option<u64>,
    tmdb_season: u16,
    tmdb_episode: u16,
    fetch_first_season: bool,
) -> Option<TmdbEpisodeContext> {
    let tmdb_id = tmdb_id?;
    let mut ctx = TmdbEpisodeContext::default();

    // Read cached TMDb season detail (populated whenever the user opened the show's Series screen).
    let season_key = format!("tmdb:tv:{tmdb_id}:s:{tmdb_season}");
    let season_raw = match state.db.kv_get(&season_key).await.ok().flatten() {
        Some(raw) if !raw.is_empty() => Some(raw),
        _ if (tmdb_season > 1 || fetch_first_season) && state.has_secret("tmdb") => match state
            .tmdb_get_text(
                &format!("/tv/{tmdb_id}/season/{tmdb_season}"),
                &[("language", "en-US")],
            )
            .await
        {
            Ok(raw) => {
                let _ = state.db.kv_set(&season_key, &raw).await;
                Some(raw)
            }
            Err(_) => None,
        },
        _ => None,
    };
    if let Some(raw) = season_raw
        && let Ok(detail) = serde_json::from_str::<CachedTmdbSeasonDetail>(&raw)
        && let Some(ep) = detail
            .episodes
            .iter()
            .find(|e| e.episode_number == tmdb_episode)
    {
        ctx.air_date = parse_date(ep.air_date.as_deref());
        ctx.name = ep.name.clone().filter(|n| !n.trim().is_empty());
    }

    if tmdb_season == 1 {
        ctx.absolute_episode = Some(tmdb_episode);
    } else {
        let show_key = format!("tmdb:tv:{tmdb_id}");
        let show_raw = match state.db.kv_get(&show_key).await.ok().flatten() {
            Some(raw) if !raw.is_empty() => Some(raw),
            _ if state.has_secret("tmdb") => {
                match state
                    .tmdb_get_text(&format!("/tv/{tmdb_id}"), &[("language", "en-US")])
                    .await
                {
                    Ok(raw) => {
                        let _ = state.db.kv_set(&show_key, &raw).await;
                        Some(raw)
                    }
                    Err(_) => None,
                }
            }
            _ => None,
        };
        if let Some(raw) = show_raw
            && let Ok(show) = serde_json::from_str::<CachedTmdbShow>(&raw)
        {
            let mut prior: u32 = 0;
            for s in show.seasons {
                if s.season_number >= 1 && (s.season_number as u16) < tmdb_season {
                    prior = prior.saturating_add(s.episode_count.unwrap_or(0) as u32);
                }
            }
            let total = prior.saturating_add(tmdb_episode as u32);
            if total <= u16::MAX as u32 {
                ctx.absolute_episode = Some(total as u16);
            }
        }
    }

    if ctx.air_date.is_some() || ctx.name.is_some() || ctx.absolute_episode.is_some() {
        Some(ctx)
    } else {
        None
    }
}

/// Every episode Cinemeta lists for a show, in its (IMDb) numbering.
pub(crate) async fn cinemeta_episodes(
    state: &Arc<BrainState>,
    imdb_id: &str,
) -> Option<Vec<CinemetaEpisode>> {
    fetch_cinemeta_from(state, CINEMETA_BASE_URL, imdb_id).await
}

/// What [`cinemeta_episodes`] last stored, however old. Never asks Cinemeta.
pub(crate) async fn cached_cinemeta_episodes(
    state: &BrainState,
    imdb_id: &str,
) -> Vec<CinemetaEpisode> {
    state
        .db
        .kv_get(&format!("cinemeta:series:{imdb_id}"))
        .await
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub(crate) async fn fetch_cinemeta_from(
    state: &Arc<BrainState>,
    base_url: &str,
    imdb_id: &str,
) -> Option<Vec<CinemetaEpisode>> {
    if !is_valid_imdb_id(imdb_id) {
        return None;
    }
    let kv_key = format!("cinemeta:series:{imdb_id}");
    let mut stale: Option<Vec<CinemetaEpisode>> = None;
    if let Ok(Some((cached, updated_at))) = state.db.kv_get_with_updated_at(&kv_key).await
        && !cached.is_empty()
        && let Ok(parsed) = serde_json::from_str::<Vec<CinemetaEpisode>>(&cached)
    {
        if velvet_db::is_fresh(updated_at, chrono::Utc::now(), CINEMETA_TTL_SECS) {
            return Some(parsed);
        }
        stale = Some(parsed);
    }

    let url = format!("{base_url}/meta/series/{imdb_id}.json");
    let mut response = match state.http.get(&url).timeout(CINEMETA_TIMEOUT).send().await {
        Ok(resp) if resp.status().is_success() => resp,
        Ok(resp) => {
            tracing::debug!(imdb_id, status = %resp.status(), "Cinemeta lookup returned non-2xx");
            return stale;
        }
        Err(err) => {
            tracing::debug!(imdb_id, error = %err.without_url(), "Cinemeta lookup failed");
            return stale;
        }
    };
    if response
        .content_length()
        .is_some_and(|n| n as usize > CINEMETA_MAX_BYTES)
    {
        return stale;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = match response.chunk().await {
        Ok(c) => c,
        Err(_) => return stale,
    } {
        if bytes.len().saturating_add(chunk.len()) > CINEMETA_MAX_BYTES {
            return stale;
        }
        bytes.extend_from_slice(&chunk);
    }
    let Ok(body) = std::str::from_utf8(&bytes) else {
        return stale;
    };
    let Some(episodes) = parse_cinemeta_payload(body) else {
        return stale;
    };
    if let Ok(compact) = serde_json::to_string(&episodes) {
        let _ = state.db.kv_set(&kv_key, &compact).await;
    }
    Some(episodes)
}

/// Resolves TMDb `(tmdb_season, tmdb_episode)` to the Cinemeta/IMDb coordinates expected by
/// Stremio scrapers and debrid file selectors. Never fails: falls back to the input on any error.
pub async fn resolve_episode(
    state: &Arc<BrainState>,
    imdb_id: Option<&str>,
    tmdb_id: Option<u64>,
    tmdb_season: u16,
    tmdb_episode: u16,
) -> MappedEpisode {
    let fallback_abs = (tmdb_season == 1 && tmdb_episode >= 1).then_some(tmdb_episode);
    if tmdb_season == 0 || tmdb_episode == 0 {
        return MappedEpisode::unchanged(tmdb_season, tmdb_episode, fallback_abs);
    }
    let Some(imdb) = imdb_id.map(str::trim).filter(|id| is_valid_imdb_id(id)) else {
        return MappedEpisode::unchanged(tmdb_season, tmdb_episode, fallback_abs);
    };
    let (tmdb_ctx, cinemeta) = tokio::join!(
        load_tmdb_context(state, tmdb_id, tmdb_season, tmdb_episode, false),
        fetch_cinemeta_from(state, CINEMETA_BASE_URL, imdb),
    );
    let Some(cinemeta) = cinemeta else {
        return MappedEpisode::unchanged(
            tmdb_season,
            tmdb_episode,
            tmdb_ctx.and_then(|c| c.absolute_episode).or(fallback_abs),
        );
    };
    let mapped = map_episode(tmdb_season, tmdb_episode, tmdb_ctx.as_ref(), &cinemeta);
    if mapped.remapped {
        tracing::info!(
            imdb_id = imdb,
            tmdb_season,
            tmdb_episode,
            mapped_season = mapped.season,
            mapped_episode = mapped.episode,
            absolute = mapped.absolute,
            "remapped TMDb episode to Cinemeta/IMDb season numbering"
        );
    }
    mapped
}

/// Skip timestamps require a stronger match than scraper results. A best-effort
/// remap by absolute index can land on a different cut of the episode.
pub(crate) async fn resolve_episode_for_segments(
    state: &Arc<BrainState>,
    imdb: &str,
    target: &TmdbEpisode,
) -> Option<MappedEpisode> {
    let (season, episode) = (target.season, target.episode);
    let (context, cinemeta) = tokio::join!(
        load_tmdb_context(state, Some(target.tmdb_id), season, episode, true),
        fetch_cinemeta_from(state, CINEMETA_BASE_URL, imdb),
    );
    let cinemeta = cinemeta?;
    match &target.identity {
        Some(identity) => identified_episode(season, episode, context, identity, &cinemeta),
        None => corroborated_episode(season, episode, context.as_ref(), &cinemeta),
    }
}

/// [`corroborated_episode`] for a file whose `.nfo` says what it is. That
/// replaces what TMDb lists under its number, and the answer has to agree with
/// it: another episode's timestamps would cut into the story.
fn identified_episode(
    season: u16,
    episode: u16,
    context: Option<TmdbEpisodeContext>,
    identity: &EpisodeIdentity,
    cinemeta: &[CinemetaEpisode],
) -> Option<MappedEpisode> {
    let mut context = context.unwrap_or_default();
    let title = real_title(identity.title.as_deref());
    let aired = identity.aired.as_deref();
    let released = |ep: &CinemetaEpisode| {
        days_apart(aired, ep.released.as_deref()).is_some_and(|days| days <= AIR_DATE_MATCH_DAYS)
    };
    let aired_date = parse_date(aired);
    let other_day = aired_date
        .zip(context.air_date)
        .is_some_and(|(a, b)| (a - b).num_days().abs() > AIR_DATE_MATCH_DAYS);
    // Whether TMDb has another episode under this number. Then the number says
    // nothing about which one the file is.
    let tmdb_conflict = other_day || titles_conflict(title, context.name.as_deref());
    if other_day {
        // TMDb's name belongs to the other episode.
        context.name = None;
    }
    if let Some(title) = title {
        let mut named: BTreeMap<(u16, u16), &CinemetaEpisode> = BTreeMap::new();
        for ep in cinemeta.iter().filter(|ep| ep.season > 0 && ep.episode > 0) {
            if real_title(ep.name.as_deref()).is_some_and(|name| same_title(name, title)) {
                named.entry((ep.season, ep.episode)).or_insert(ep);
            }
        }
        let repeated = named.len() > 1;
        if repeated {
            // A title used twice: the same number if the day is right, or else
            // the only one of that day.
            let same = named.get(&(season, episode)).is_some_and(|ep| released(ep));
            named.retain(|at, ep| released(ep) && (!same || *at == (season, episode)));
        }
        if named.len() == 1
            && let Some((&(s, e), _)) = named.first_key_value()
        {
            return Some(MappedEpisode {
                season: s,
                episode: e,
                absolute: context.absolute_episode,
                remapped: (s, e) != (season, episode),
            });
        }
        if repeated {
            // Neither the number nor another episode of that day says which
            // of them it is.
            return None;
        }
        if titles_conflict(Some(title), context.name.as_deref()) {
            // TMDb's date belongs to the other episode.
            context.air_date = None;
        }
        context.name = Some(title.to_owned());
    }
    if aired_date.is_some() {
        context.air_date = aired_date;
    }
    let mapped = corroborated_episode(season, episode, Some(&context), cinemeta)?;
    let found = cinemeta
        .iter()
        .find(|ep| (ep.season, ep.episode) == (mapped.season, mapped.episode))?;
    if released(found) {
        // A title found nowhere can be a translation, if the day is right.
        return Some(mapped);
    }
    let name = real_title(found.name.as_deref());
    let agrees = if tmdb_conflict {
        title.zip(name).is_some_and(|(a, b)| similar_titles(a, b))
    } else {
        !titles_conflict(title, name)
    };
    agrees.then_some(mapped)
}

fn corroborated_episode(
    season: u16,
    episode: u16,
    context: Option<&TmdbEpisodeContext>,
    cinemeta: &[CinemetaEpisode],
) -> Option<MappedEpisode> {
    let mapped = map_episode(season, episode, context, cinemeta);
    let candidate = cinemeta
        .iter()
        .find(|ep| (ep.season, ep.episode) == (mapped.season, mapped.episode))?;
    // A different cumulative index signals a season split, even when air dates
    // are missing. Use the same deduplication as the scraper mapper.
    let direct = !mapped.remapped
        && mapped.absolute.is_some_and(|absolute| {
            let preceding: HashSet<_> = cinemeta
                .iter()
                .filter(|ep| {
                    ep.season > 0 && ep.episode > 0 && (ep.season, ep.episode) <= (season, episode)
                })
                .map(|ep| (ep.season, ep.episode))
                .collect();
            usize::from(absolute) == preceding.len()
        });
    if let (Some(tmdb_date), Some(imdb_date)) = (
        context.and_then(|ctx| ctx.air_date),
        parse_date(candidate.released.as_deref()),
    ) {
        let days = (tmdb_date - imdb_date).num_days().abs();
        if days > AIR_DATE_CONFLICT_DAYS {
            return None;
        }
        if !direct && days <= AIR_DATE_MATCH_DAYS {
            // A date shared by several episodes only corroborates a remap
            // when the title distinguishes the candidate.
            let name = context.and_then(|ctx| ctx.name.as_deref());
            let overlap = title_overlap(name, candidate.name.as_deref());
            let ambiguous = cinemeta.iter().any(|other| {
                other.season > 0
                    && other.episode > 0
                    && (other.season, other.episode) != (candidate.season, candidate.episode)
                    && parse_date(other.released.as_deref()).is_some_and(|date| {
                        (date - tmdb_date).num_days().abs() <= AIR_DATE_MATCH_DAYS
                    })
                    && title_overlap(name, other.name.as_deref()) >= overlap
            });
            return (!ambiguous).then_some(mapped);
        }
    }
    direct.then_some(mapped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BrainConfig;
    use velvet_plugins::SecretConfig;

    fn cm(
        season: u16,
        episode: u16,
        released: Option<&str>,
        name: Option<&str>,
    ) -> CinemetaEpisode {
        CinemetaEpisode {
            season,
            episode,
            released: released.map(str::to_owned),
            name: name.map(str::to_owned),
        }
    }

    fn build_seasons(counts: &[(u16, u16)]) -> Vec<CinemetaEpisode> {
        let mut out = Vec::new();
        for &(s, count) in counts {
            for e in 1..=count {
                out.push(cm(s, e, None, None));
            }
        }
        out
    }

    #[test]
    fn jujutsu_kaisen_single_season_tmdb_maps_to_cinemeta_seasons() {
        let mut jjk = build_seasons(&[(1, 24), (2, 23), (3, 12), (4, 1)]);
        // Include specials (season 0) to confirm they don't shift regular indices.
        jjk.insert(0, cm(0, 1, Some("2021-01-08"), Some("Special")));
        // Stamp S3 E12 air date (2026-03-26).
        if let Some(ep) = jjk.iter_mut().find(|e| e.season == 3 && e.episode == 12) {
            ep.released = Some("2026-03-26".into());
            ep.name = Some("Sendai Colony".into());
        }

        // S1 E1..E24 stay unchanged.
        let s1 = map_episode(1, 12, None, &jjk);
        assert_eq!((s1.season, s1.episode, s1.remapped), (1, 12, false));
        let s1_end = map_episode(1, 24, None, &jjk);
        assert_eq!(
            (s1_end.season, s1_end.episode, s1_end.remapped),
            (1, 24, false)
        );

        // S1 E25 -> S2 E1, S1 E48 -> S3 E1, S1 E59 -> S3 E12 (even with no TMDb context).
        let s2_start = map_episode(1, 25, None, &jjk);
        assert_eq!(
            (
                s2_start.season,
                s2_start.episode,
                s2_start.absolute,
                s2_start.remapped
            ),
            (2, 1, Some(25), true)
        );

        let s3_start = map_episode(1, 48, None, &jjk);
        assert_eq!(
            (
                s3_start.season,
                s3_start.episode,
                s3_start.absolute,
                s3_start.remapped
            ),
            (3, 1, Some(48), true)
        );

        let s3_end = map_episode(1, 59, None, &jjk);
        assert_eq!(
            (
                s3_end.season,
                s3_end.episode,
                s3_end.absolute,
                s3_end.remapped
            ),
            (3, 12, Some(59), true)
        );

        // Air-date match also maps JST/UTC ±1 day cleanly.
        let ctx = TmdbEpisodeContext {
            air_date: NaiveDate::from_ymd_opt(2026, 3, 27),
            name: Some("Sendai Colony".into()),
            absolute_episode: Some(59),
        };
        let by_date = map_episode(1, 59, Some(&ctx), &jjk);
        assert_eq!(
            (by_date.season, by_date.episode, by_date.remapped),
            (3, 12, true)
        );

        // Specials (season 0) stay unchanged.
        let special = map_episode(0, 1, None, &jjk);
        assert_eq!(
            (special.season, special.episode, special.remapped),
            (0, 1, false)
        );
    }

    #[test]
    fn demon_slayer_and_solo_leveling_and_dandadan_map_cleanly() {
        let demon_slayer = build_seasons(&[(1, 26), (2, 7), (3, 11), (4, 11), (5, 8)]);
        assert_eq!(
            map_episode(1, 63, None, &demon_slayer),
            MappedEpisode {
                season: 5,
                episode: 8,
                absolute: Some(63),
                remapped: true
            }
        );
        assert_eq!(
            map_episode(1, 27, None, &demon_slayer),
            MappedEpisode {
                season: 2,
                episode: 1,
                absolute: Some(27),
                remapped: true
            }
        );

        let solo = build_seasons(&[(1, 12), (2, 13)]);
        assert_eq!(
            map_episode(1, 13, None, &solo),
            MappedEpisode {
                season: 2,
                episode: 1,
                absolute: Some(13),
                remapped: true
            }
        );

        let dandadan = build_seasons(&[(1, 12), (2, 12)]);
        assert_eq!(
            map_episode(1, 24, None, &dandadan),
            MappedEpisode {
                season: 2,
                episode: 12,
                absolute: Some(24),
                remapped: true
            }
        );
    }

    #[test]
    fn divergent_multi_season_split_remaps_via_air_date_and_breaks_batch_ties() {
        // Money Heist-style split: TMDb S2 E1 aired 2019-07-19, while Cinemeta S2 E1 aired 2017-10-16
        // and Cinemeta S3 E1 + S3 E2 both dropped on 2019-07-19.
        let cinemeta = vec![
            cm(1, 1, Some("2017-05-02"), Some("Do as Planned")),
            cm(2, 1, Some("2017-10-16"), Some("Masked")),
            cm(3, 1, Some("2019-07-19"), Some("We're Back")),
            cm(3, 2, Some("2019-07-19"), Some("Aikido")),
        ];
        let ctx = TmdbEpisodeContext {
            air_date: NaiveDate::from_ymd_opt(2019, 7, 19),
            name: Some("We're Back".into()),
            absolute_episode: Some(16),
        };
        let mapped = map_episode(2, 1, Some(&ctx), &cinemeta);
        assert_eq!(
            (mapped.season, mapped.episode, mapped.remapped),
            (3, 1, true)
        );

        // Normal show where dates agree stays untouched.
        let normal_ctx = TmdbEpisodeContext {
            air_date: NaiveDate::from_ymd_opt(2017, 10, 17),
            name: Some("Masked".into()),
            absolute_episode: Some(14),
        };
        let unchanged = map_episode(2, 1, Some(&normal_ctx), &cinemeta);
        assert_eq!(
            (unchanged.season, unchanged.episode, unchanged.remapped),
            (2, 1, false)
        );
    }

    #[test]
    fn segment_mapping_requires_a_direct_or_corroborated_match() {
        let cinemeta = vec![
            cm(1, 1, Some("2017-05-02"), Some("Do as Planned")),
            cm(2, 1, Some("2017-10-16"), Some("Masked")),
            cm(3, 1, Some("2019-07-19"), Some("We're Back")),
            cm(3, 2, Some("2019-07-19"), Some("Aikido")),
        ];
        assert!(corroborated_episode(1, 1, None, &cinemeta).is_some());
        assert!(corroborated_episode(1, 1, None, &[]).is_none());
        assert!(map_episode(1, 2, None, &cinemeta).remapped);
        assert!(corroborated_episode(1, 2, None, &cinemeta).is_none());

        let mut ctx = TmdbEpisodeContext {
            air_date: NaiveDate::from_ymd_opt(2019, 7, 19),
            absolute_episode: Some(3),
            ..Default::default()
        };
        assert!(corroborated_episode(2, 1, Some(&ctx), &cinemeta).is_none());
        ctx.name = Some("Aikido".into());
        let mapped = corroborated_episode(2, 1, Some(&ctx), &cinemeta).unwrap();
        assert_eq!((mapped.season, mapped.episode), (3, 2));

        ctx.air_date = NaiveDate::from_ymd_opt(2020, 1, 1);
        assert!(corroborated_episode(2, 1, Some(&ctx), &cinemeta).is_none());
        ctx.air_date = None;
        assert!(corroborated_episode(2, 1, Some(&ctx), &cinemeta).is_none());
        ctx.absolute_episode = Some(2);
        assert!(corroborated_episode(2, 1, Some(&ctx), &cinemeta).is_some());
    }

    #[tokio::test]
    async fn cinemeta_fetch_caches_compact_entries_and_falls_back_to_stale_on_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"meta":{"id":"tt12343534","videos":[{"season":1,"episode":1,"released":"2020-10-02T00:00:00.000Z","name":"Ryomen Sukuna"},{"season":3,"episode":12,"released":"2026-03-26T00:00:00.000Z","name":"Sendai Colony"}]}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let dir = std::env::temp_dir().join(format!("velvet-epmap-{}", uuid::Uuid::new_v4()));
        let brain = Arc::new(
            BrainState::new(
                BrainConfig {
                    data_dir: dir.clone(),
                    plugins_dir: dir.join("plugins"),
                    ..Default::default()
                },
                SecretConfig::default(),
            )
            .await
            .unwrap(),
        );
        let base = format!("http://{addr}");

        // First call hits mock Cinemeta and caches compact entries in brain_kv.
        let eps = fetch_cinemeta_from(&brain, &base, "tt12343534")
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(eps.len(), 2);
        assert_eq!(eps[1].season, 3);
        assert_eq!(eps[1].episode, 12);
        assert_eq!(eps[1].released.as_deref(), Some("2026-03-26"));

        // Second call serves from brain_kv even though the mock server is now closed.
        let cached = fetch_cinemeta_from(&brain, &base, "tt12343534")
            .await
            .unwrap();
        assert_eq!(cached, eps);

        // Invalid IMDb IDs are rejected without network I/O.
        assert!(
            fetch_cinemeta_from(&brain, &base, "../etc/passwd")
                .await
                .is_none()
        );

        drop(brain);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What `identified_episode` makes of a file numbered `S01E02`, which TMDb
    /// calls `tmdb`.
    fn skip(
        tmdb: (Option<&str>, Option<&str>),
        nfo: (Option<&str>, Option<&str>),
        cinemeta: &[CinemetaEpisode],
    ) -> Option<(u16, u16)> {
        let context = TmdbEpisodeContext {
            name: tmdb.0.map(str::to_owned),
            air_date: parse_date(tmdb.1),
            absolute_episode: Some(2),
        };
        let identity = EpisodeIdentity {
            title: nfo.0.map(str::to_owned),
            aired: nfo.1.map(str::to_owned),
        };
        identified_episode(1, 2, Some(context), &identity, cinemeta).map(|m| (m.season, m.episode))
    }

    #[test]
    fn skip_intro_needs_more_than_a_number_once_the_nfo_disagrees() {
        let weekly = [
            cm(1, 1, Some("2020-01-01"), Some("One")),
            cm(1, 2, Some("2020-01-08"), Some("Two")),
            cm(1, 3, Some("2020-01-15"), Some("Three")),
        ];
        let two = (Some("Two"), Some("2020-01-08"));
        // Only a date, a week off. Neither S01E02 nor its name are this file's.
        let found = skip(two, (None, Some("2020-01-15")), &weekly);
        assert_ne!(found, Some((1, 2)));
        // A title nobody lists, and no date.
        assert_eq!(skip(two, (Some("Elsewhere"), None), &weekly), None);
        // IMDb has no names to check it against.
        let unnamed = [
            cm(1, 1, Some("2020-01-01"), None),
            cm(1, 2, Some("2020-01-08"), None),
        ];
        assert_eq!(skip(two, (Some("Elsewhere"), None), &unnamed), None);
        // Nothing disagrees, or the day is right.
        assert_eq!(skip(two, (Some("Two"), None), &unnamed), Some((1, 2)));
        let day = Some("2020-01-09");
        assert_eq!(skip(two, (Some("Zwei"), day), &weekly), Some((1, 2)));
        assert_eq!(skip(two, (Some("Three"), None), &weekly), Some((1, 3)));
    }

    #[test]
    fn a_repeated_title_needs_its_air_date() {
        let listed = [
            cm(1, 1, Some("2020-01-01"), Some("Start")),
            cm(1, 2, Some("2020-01-08"), Some("Recap")),
            cm(1, 3, Some("2020-01-15"), Some("Recap")),
            cm(1, 4, Some("2020-03-01"), Some("Recap")),
        ];
        let other = (Some("Something"), Some("2020-02-01"));
        let recap = |aired| (Some("Recap"), aired);
        assert_eq!(skip(other, recap(None), &listed), None);
        assert_eq!(
            skip(other, recap(Some("2020-03-02")), &listed),
            Some((1, 4))
        );
        assert_eq!(
            skip(other, recap(Some("2020-01-08")), &listed),
            Some((1, 2))
        );
        assert_eq!(skip(other, recap(Some("2020-06-01")), &listed), None);
        // Two that aired together: the number decides.
        let mut double = listed.clone();
        double[2].released = Some("2020-01-09".into());
        let identity = EpisodeIdentity {
            title: Some("Recap".into()),
            aired: Some("2020-01-08".into()),
        };
        for ep in &mut double {
            ep.season = 2;
        }
        let found = identified_episode(2, 2, None, &identity, &double).unwrap();
        assert_eq!((found.season, found.episode), (2, 2));
        // And neither has this number.
        let mut twins = listed.clone();
        twins[3].released = Some("2020-01-15".into());
        assert_eq!(skip(other, recap(Some("2020-01-15")), &twins), None);
        // TMDb calls its second episode that too, and so does IMDb. Without a
        // day of its own the file can still be any of them.
        let same = (Some("Recap"), Some("2020-01-08"));
        assert_eq!(skip(same, recap(None), &listed), None);
        assert_eq!(skip((Some("Recap"), None), recap(None), &listed), None);
    }

    #[test]
    fn a_repeated_title_is_no_other_episode_of_that_day() {
        let listed = [
            cm(1, 1, Some("2020-01-01"), Some("Start")),
            cm(1, 2, Some("2020-02-01"), Some("Another Story")),
            cm(1, 3, Some("2020-01-15"), Some("Recap")),
            cm(1, 4, Some("2020-03-01"), Some("Recap")),
        ];
        let tmdb = (Some("Another Story"), Some("2020-02-01"));
        let nfo = (Some("Recap"), Some("2020-02-01"));
        assert_eq!(skip(tmdb, nfo, &listed), None);
    }
}
