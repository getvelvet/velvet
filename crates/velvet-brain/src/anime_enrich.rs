//! Rich anime artwork and episodes for AniList works.
//!
//! - **TMDb art via the crosswalk.** When an AniList work is linked to a TMDb
//!   show, its card and hero prefer TMDb's 16:9 backdrop (over AniList's
//!   4.75:1 `bannerImage`), TMDb's clearlogo, and TMDb's default (en-US)
//!   poster, which carries the title in the art. Raw AniList `coverImage`
//!   posters stay `poster_has_title: false` so the TV sets a title scrim.
//!   TMDb details are cached through the shared hydrator (`anime:<tmdb>`
//!   catalog row); feeds only read that cache and warm misses in the
//!   background, so they never block on TMDb.
//! - **Episode stills and titles.** `/api/v1/works/{id}/units` maps each unit
//!   onto its TMDb episode through the crosswalk span (one TMDb season per
//!   cour, or a flat season offset by prior cours), reusing the cached TMDb
//!   season JSON, and falls back to AniList `streamingEpisodes` (the
//!   Brain-private `episodes:<id>` lens) for zero-TMDb simulcasts. Anything
//!   unavailable degrades to the typographic `Episode N` slate.
//! - **Latin titles.** Anime cards whose title the TV's Latin atlas can't
//!   draw (`クレヨンしんちゃん`) take the linked work's English/Romaji title or
//!   a Latin TMDb alternative title.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use velvet_artwork::ArtworkVariant;
use velvet_proto::anime::WorkUnitItem;
use velvet_proto::works::{AliasState, WorkRecord};
use velvet_proto::{MediaItem, MediaKind};

use crate::BrainState;
use crate::anime::is_latin_atlas_safe;
use crate::local::overlay::{
    EpisodeIdentity, ProviderEpisode, ProviderMatch, real_title, same_title, titles_conflict,
};

const EPISODES_KEY_PREFIX: &str = "anime:episodes:";
const EPISODES_TTL_SECS: u64 = 12 * 3600;
/// Background TMDb art warms started per feed page.
const ART_WARM_PER_PAGE: usize = 8;

/// TMDb artwork for one linked show, as brain artwork paths.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct TmdbArt {
    pub poster: Option<String>,
    pub backdrop: Option<String>,
    pub landscape: Option<String>,
    pub clearlogo: Option<String>,
    pub palette: Option<velvet_proto::AdaptivePalette>,
}

impl TmdbArt {
    fn from_item(item: &MediaItem) -> Option<Self> {
        let local = |p: &Option<String>| p.clone().filter(|p| p.starts_with("/api/v1/artwork/"));
        let art = Self {
            poster: local(&item.poster_path),
            backdrop: local(&item.backdrop_path),
            landscape: local(&item.landscape_path),
            clearlogo: local(&item.clearlogo_path),
            palette: (item.palette != velvet_proto::AdaptivePalette::default())
                .then_some(item.palette),
        };
        (art.poster.is_some() || art.backdrop.is_some()).then_some(art)
    }
}

/// Overlay TMDb art on an AniList-built card: TMDb poster (titled art), 16:9
/// backdrop/landscape and clearlogo win; AniList art stays as the fallback.
pub(crate) fn apply_tmdb_art(item: &mut MediaItem, art: &TmdbArt) {
    if let Some(poster) = &art.poster {
        item.poster_path = Some(poster.clone());
        item.poster_has_title = true;
        if let Some(palette) = art.palette {
            item.palette = palette;
        }
    }
    if let Some(backdrop) = &art.backdrop {
        item.backdrop_path = Some(backdrop.clone());
        item.backdrop_is_composed = false;
        item.landscape_path = Some(art.landscape.clone().unwrap_or_else(|| backdrop.clone()));
    } else if let Some(landscape) = &art.landscape {
        item.landscape_path = Some(landscape.clone());
    }
    if let Some(logo) = &art.clearlogo {
        item.clearlogo_path = Some(logo.clone());
    }
}

/// Cached TMDb art for a show (`anime:` / `series:` catalog rows), no I/O
/// beyond the local database.
pub(crate) async fn cached_tmdb_art(state: &BrainState, tmdb_id: u64) -> Option<TmdbArt> {
    for id in [format!("anime:{tmdb_id}"), format!("series:{tmdb_id}")] {
        if let Ok(Some(item)) = state.db.get_catalog_item(&id).await
            && let Some(art) = TmdbArt::from_item(&item)
        {
            return Some(art);
        }
    }
    None
}

/// TMDb art for a show, hydrating (and caching) it on a miss. Used on
/// detail open and native Continue Watching / History hydration.
pub(crate) async fn tmdb_art(state: &BrainState, tmdb_id: u64) -> Option<TmdbArt> {
    if let Some(art) = cached_tmdb_art(state, tmdb_id).await {
        return Some(art);
    }
    if !state.has_secret("tmdb") {
        return None;
    }
    let item = state
        .hydrate_media_item(&format!("anime:{tmdb_id}"), MediaKind::Anime, Some(tmdb_id))
        .await?;
    TmdbArt::from_item(&item)
}

/// Warm TMDb art for linked shows off the request path (bounded per call and
/// deduplicated per show), so the next feed load has it.
pub(crate) fn spawn_tmdb_art_warm(state: &Arc<BrainState>, tmdb_ids: Vec<u64>) {
    if tmdb_ids.is_empty() || !state.has_secret("tmdb") {
        return;
    }
    let mut seen = HashSet::new();
    for tmdb_id in tmdb_ids
        .into_iter()
        .filter(|t| seen.insert(*t))
        .take(ART_WARM_PER_PAGE)
    {
        let job = format!("tmdb-art:{tmdb_id}");
        let Some(job_guard) = state.try_begin_job(&job) else {
            continue;
        };
        let state = state.clone();
        tokio::spawn(async move {
            let _job_guard = job_guard;
            let _ = tmdb_art(&state, tmdb_id).await;
        });
    }
}

/// One AniList `streamingEpisodes` entry (zero-TMDb simulcast fallback).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StreamingEpisode {
    pub number: u32,
    pub title: String,
    #[serde(default)]
    pub thumbnail: Option<String>,
}

/// Parse the Brain-private `episodes:<anilist id>` lens page: one work
/// assertion per streaming episode, numbered by its `anilist_episode` span.
pub(crate) fn streaming_episodes_from_page(
    works: &[velvet_proto::lenses::WorkEvidence],
) -> Vec<StreamingEpisode> {
    let mut by_number: BTreeMap<u32, StreamingEpisode> = BTreeMap::new();
    for w in works {
        let Some(number) = w
            .aliases
            .iter()
            .find(|a| a.namespace == "anilist_episode")
            .and_then(|a| a.span.as_ref()?.ep_start)
            .filter(|&n| n > 0)
        else {
            continue;
        };
        by_number.entry(number).or_insert_with(|| StreamingEpisode {
            number,
            title: w.title.trim().to_string(),
            thumbnail: w.poster_url.clone().filter(|u| u.starts_with("https://")),
        });
    }
    by_number.into_values().collect()
}

/// AniList streaming episodes for one work, cached in `brain_kv` (misses too).
/// Never waits on the AniList rate limiter: without a free slot the stale
/// copy (or nothing) is served.
pub(crate) async fn streaming_episodes(
    state: &BrainState,
    anilist_id: u64,
) -> Vec<StreamingEpisode> {
    let key = format!("{EPISODES_KEY_PREFIX}{anilist_id}");
    let cached = state.db.kv_get_with_updated_at(&key).await.ok().flatten();
    if let Some((raw, updated_at)) = &cached
        && velvet_db::is_fresh(*updated_at, Utc::now(), EPISODES_TTL_SECS)
    {
        return serde_json::from_str(raw).unwrap_or_default();
    }
    let stale = || {
        cached
            .as_ref()
            .and_then(|(raw, _)| serde_json::from_str::<Vec<StreamingEpisode>>(raw).ok())
            .unwrap_or_default()
    };
    if !state
        .plugins
        .evidence_provider_ids()
        .iter()
        .any(|id| id == "anilist")
    {
        return stale();
    }
    // One fetch per work: concurrent detail/units opens share the leader's result.
    let _guard = match crate::anime::enter_single_flight(state, &key) {
        crate::anime::SingleFlight::Leader(guard) => guard,
        crate::anime::SingleFlight::Follower(waiter) => {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(6), waiter).await;
            return match state.db.kv_get(&key).await.ok().flatten() {
                Some(raw) => serde_json::from_str(&raw).unwrap_or_default(),
                None => stale(),
            };
        }
    };
    if !crate::anime::acquire_anilist_slot(state) {
        return stale();
    }
    let op = velvet_plugins::EvidenceOp::ReadLens {
        lens: format!("episodes:{anilist_id}"),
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
            let episodes = streaming_episodes_from_page(&page.works);
            if let Ok(raw) = serde_json::to_string(&episodes) {
                let _ = state.db.kv_set(&key, &raw).await;
            }
            episodes
        }
        Err(velvet_plugins::EvidenceFailure::NotFound) => {
            let _ = state.db.kv_set(&key, "[]").await;
            Vec::new()
        }
        Err(velvet_plugins::EvidenceFailure::RateLimited { retry_after }) => {
            crate::anime::note_anilist_rate_limit(state, retry_after);
            stale()
        }
        Err(err) => {
            tracing::debug!(anilist_id, error = %err, "anilist streaming episodes unavailable");
            stale()
        }
    }
}

fn is_generic_episode_title(title: &str, unit: u32) -> bool {
    let t = title.trim();
    t.is_empty() || t.eq_ignore_ascii_case(&format!("Episode {unit}"))
}

/// Usable display title: non-empty, Latin-atlas safe, not a bare "Episode N".
fn usable_title(raw: Option<&str>, unit: u32) -> Option<String> {
    let t = raw?.trim();
    (!is_generic_episode_title(t, unit) && is_latin_atlas_safe(t)).then(|| t.to_string())
}

/// Copy the non-artwork TMDb episode fields onto a unit: title, overview,
/// air date, runtime and `vote_average` as `rating` (same `> 0.05` floor as
/// TMDb series episodes). Reuses the already-fetched season; no extra calls.
fn apply_tmdb_episode_fields(unit: &mut WorkUnitItem, ep: &crate::series::TmdbEpisodeEntry) {
    if let Some(title) = usable_title(ep.name.as_deref(), unit.unit) {
        unit.title = title;
    }
    if unit.overview.trim().is_empty()
        && let Some(overview) = ep
            .overview
            .as_deref()
            .map(str::trim)
            .filter(|o| !o.is_empty())
    {
        unit.overview = overview.to_string();
    }
    if unit.air_date.is_none() {
        unit.air_date = ep.air_date.clone().filter(|d| !d.trim().is_empty());
    }
    if unit.runtime_mins.is_none() {
        unit.runtime_mins = ep.runtime.filter(|&r| r > 0);
    }
    if unit.rating.is_none() {
        unit.rating = ep.vote_average.filter(|r| *r > 0.05);
    }
}

/// Fill episode stills, titles, overviews and air dates for one work's units:
/// TMDb first (through the crosswalk span), then AniList `streamingEpisodes`.
/// Stills are brain artwork paths (fetched through on first request and
/// prewarmed in the background), exactly like TMDb series episodes.
pub(crate) async fn enrich_units(
    state: &Arc<BrainState>,
    work: &WorkRecord,
    units: &mut [WorkUnitItem],
    identities: &HashMap<u32, EpisodeIdentity>,
) {
    enrich_units_with_first_season(state, work, units, identities, std::future::ready(None)).await;
}

pub(crate) type PrefetchedSeason = (u64, anyhow::Result<crate::series::TmdbSeasonDetail>);

pub(crate) async fn enrich_units_with_first_season(
    state: &Arc<BrainState>,
    work: &WorkRecord,
    units: &mut [WorkUnitItem],
    identities: &HashMap<u32, EpisodeIdentity>,
    first_season: impl Future<Output = Option<PrefetchedSeason>>,
) {
    if units.is_empty() {
        return;
    }
    let mut prewarm: Vec<String> = Vec::new();
    let mut deferred_sources = Vec::new();

    // 1. TMDb episodes via the crosswalk. A part can be in several shows.
    let links = if state.has_secret("tmdb") {
        crate::anime_crosswalk::tmdb_links_for_work(state, work.work_id).await
    } else {
        Vec::new()
    };
    let mut first_season = Some(first_season);
    for link in &links {
        let tmdb_id = link.tmdb;
        let mut coords: Vec<Option<(u16, u32)>> = units
            .iter()
            .map(|u| {
                let first = crate::anime_crosswalk::unit_in_links(&links, u.unit)?;
                (first.0 == tmdb_id).then_some((first.1, first.2))
            })
            .collect();
        let seasons: BTreeSet<u16> = coords.iter().flatten().map(|(s, _)| *s).collect();
        if seasons.is_empty() {
            continue;
        }
        let details = futures::stream::iter(seasons.into_iter().map(|season| {
            let prefetched = if season == 1 {
                first_season.take()
            } else {
                None
            };
            async move {
                if let Some(prefetched) = prefetched
                    && let Some((show, result)) = prefetched.await
                    && show == tmdb_id
                {
                    return (season, result);
                }
                (
                    season,
                    crate::series::load_season_detail(state, tmdb_id, season).await,
                )
            }
        }))
        .buffered(8);
        futures::pin_mut!(details);
        let mut episodes: BTreeMap<(u16, u32), crate::series::TmdbEpisodeEntry> = BTreeMap::new();
        while let Some((season, detail)) = details.next().await {
            match detail {
                Ok(detail) => {
                    for ep in detail.episodes {
                        let s = ep.season_number.unwrap_or(season);
                        episodes.insert((s, u32::from(ep.episode_number)), ep);
                    }
                }
                Err(err) => {
                    tracing::debug!(tmdb_id, season, error = %err, "tmdb season for anime units unavailable")
                }
            }
        }
        for (unit, coord) in units.iter_mut().zip(&mut coords) {
            // An `.nfo` can put another episode of the season under this number.
            if let Some(identity) = identities.get(&unit.unit)
                && let Some((season, number)) = *coord
            {
                let (numbers, listed): (Vec<_>, Vec<_>) = episodes
                    .range((season, 0)..=(season, u32::MAX))
                    .map(|(at, ep)| {
                        let listed = ProviderEpisode {
                            number: at.1,
                            title: ep.name.as_deref(),
                            aired: ep.air_date.as_deref(),
                        };
                        (at.1, listed)
                    })
                    .unzip();
                match identity.find(number, &listed) {
                    ProviderMatch::Same => {}
                    ProviderMatch::Other(at) => *coord = Some((season, numbers[at])),
                    ProviderMatch::Unknown => *coord = None,
                }
            }
            let Some(ep) = coord.and_then(|c| episodes.get(&c)) else {
                continue;
            };
            apply_tmdb_episode_fields(unit, ep);
            if unit.still_path.is_none()
                && let Some(still) = ep.still_path.as_deref().filter(|p| !p.is_empty())
            {
                let url = format!("{}/w780{still}", crate::series::TMDB_IMG);
                if let Some((path, source)) =
                    state.deferred_artwork_record(ArtworkVariant::Landscape, &url)
                {
                    unit.still_path = Some(path);
                    deferred_sources.push(source);
                    prewarm.push(url);
                }
            }
        }
        // Units TMDb left unrated: cached Trakt ratings (zero-lag, warms in the background).
        crate::trakt_ratings::backfill(
            state,
            tmdb_id,
            units.iter_mut().zip(coords).filter_map(|(unit, coord)| {
                let (season, episode) = coord?;
                Some(((season, u16::try_from(episode).ok()?), &mut unit.rating))
            }),
        )
        .await;
    }

    // 2. AniList streamingEpisodes for whatever is still bare.
    let needs_fallback = units
        .iter()
        .any(|u| u.still_path.is_none() || is_generic_episode_title(&u.title, u.unit));
    if needs_fallback && let Some(anilist_id) = anilist_id_of(state, work.work_id).await {
        let streaming: HashMap<u32, StreamingEpisode> = streaming_episodes(state, anilist_id)
            .await
            .into_iter()
            .map(|e| (e.number, e))
            .collect();
        for unit in units.iter_mut() {
            let named = identities
                .get(&unit.unit)
                .and_then(|identity| real_title(identity.title.as_deref()));
            let at_number = streaming
                .get(&unit.unit)
                .filter(|ep| !titles_conflict(named, Some(&ep.title)));
            let Some(ep) = at_number.or_else(|| {
                let title = named?;
                streaming.values().find(|ep| same_title(&ep.title, title))
            }) else {
                continue;
            };
            if is_generic_episode_title(&unit.title, unit.unit)
                && let Some(title) = usable_title(Some(&ep.title), unit.unit)
            {
                unit.title = title;
            }
            if unit.still_path.is_none()
                && let Some(thumb) = &ep.thumbnail
                && let Some((path, source)) =
                    state.deferred_artwork_record(ArtworkVariant::Landscape, thumb)
            {
                unit.still_path = Some(path);
                deferred_sources.push(source);
                prewarm.push(thumb.clone());
            }
        }
    }
    state.persist_artwork_sources(&deferred_sources).await;
    crate::series::spawn_still_prewarm(state, &format!("work:{}", work.work_id), prewarm);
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

#[derive(Debug, Default, Deserialize)]
struct TmdbAltTitles {
    #[serde(default)]
    results: Vec<TmdbAltTitle>,
}

#[derive(Debug, Default, Deserialize)]
struct TmdbAltTitle {
    #[serde(default)]
    iso_3166_1: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
}

/// Best Latin-atlas-safe TMDb alternative title: US/GB English first, then a
/// Japanese romanization, then any Latin title.
pub(crate) fn pick_latin_alt_title(raw: &str) -> Option<String> {
    let alts: TmdbAltTitles = serde_json::from_str(raw).ok()?;
    let rank = |a: &TmdbAltTitle| -> u8 {
        let country = a.iso_3166_1.as_deref().unwrap_or_default();
        let kind = a.kind.as_deref().unwrap_or_default().to_ascii_lowercase();
        match country {
            "US" | "GB" if kind.is_empty() => 0,
            "US" | "GB" => 1,
            "JP" if kind.contains("romaj") => 2,
            _ => 3,
        }
    };
    alts.results
        .iter()
        .filter(|a| {
            a.title
                .as_deref()
                .is_some_and(|t| is_latin_atlas_safe(t.trim()))
        })
        .min_by_key(|a| rank(a))
        .and_then(|a| a.title.as_deref().map(|t| t.trim().to_string()))
}

fn is_anime_card(item: &MediaItem) -> bool {
    item.kind == MediaKind::Anime
        || velvet_db::is_native_media_id(&item.id)
        || item.id.starts_with("anime:")
}

/// One anime identity on every surface: attach the known AniList `work_id`
/// to anime cards (so the TV opens the Franchise Spine directly) and give them
/// titles the Latin atlas can draw. A legacy card whose newest bookmark no
/// crosswalk span covers keeps opening the legacy TMDb view. `bg` (when the
/// caller holds the shared state) warms uncached Latin titles off the request
/// path; without it a tiny bounded synchronous budget applies.
pub(crate) async fn unify_anime_cards(
    state: &BrainState,
    items: &mut [MediaItem],
    bg: Option<&Arc<BrainState>>,
) {
    let ids: Vec<&str> = items
        .iter()
        .filter(|i| i.work_id.is_none() && i.kind != MediaKind::Movie && is_anime_card(i))
        .map(|i| i.id.as_str())
        .collect();
    let found = state.db.native_work_ids_for_cards(&ids).await;
    if let Ok(found) = &found {
        for item in items.iter_mut().filter(|i| i.work_id.is_none()) {
            if let Some(&wid) = found.get(&item.id) {
                item.work_id = Some(wid);
            }
        }
        apply_crosswalk_ratings(state, items, &HashMap::new(), bg).await;
    } else {
        refresh_crosswalk_ratings(state, items, bg).await;
    }
    clear_uncovered_legacy_work_ids(state, items).await;
    latinize_anime_titles(state, items, bg).await;
}

/// [`unify_anime_cards`] minus the rating pass, for pages about to be cached
/// (12 h shelf pages, catalog upserts): ratings are a read-path overlay, so
/// a pending crosswalk never pins a blank score into the cache.
pub(crate) async fn unify_anime_cards_for_cache(
    state: &BrainState,
    items: &mut [MediaItem],
    bg: Option<&Arc<BrainState>>,
) {
    let ids: Vec<&str> = items
        .iter()
        .filter(|i| i.work_id.is_none() && i.kind != MediaKind::Movie && is_anime_card(i))
        .map(|i| i.id.as_str())
        .collect();
    if !ids.is_empty()
        && let Ok(found) = state.db.native_work_ids_for_media(&ids).await
    {
        for item in items.iter_mut().filter(|i| i.work_id.is_none()) {
            if let Some(&wid) = found.get(&item.id) {
                item.work_id = Some(wid);
            }
        }
    }
    // Keep the shared work link intact. Whether a legacy bookmark can
    // open this work depends on the viewer and is resolved on read.
    latinize_anime_titles(state, items, bg).await;
}

/// Where an unlinked TMDb anime card's score comes from (a linked card
/// always shows its AniList work's own score).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardScore {
    /// The crosswalk has not decided yet: show nothing rather than a TMDb
    /// number that would flip to AniList's a moment later.
    Pending,
    /// AniList confirmed it has no strict match: TMDb's score is the
    /// only one there will be.
    ConfirmedMiss,
}

/// The rating pair a card shows for `score` (`tmdb` = its TMDb vote).
pub(crate) fn card_rating(
    score: CardScore,
    tmdb: Option<f32>,
) -> (Option<f32>, Option<velvet_proto::RatingSource>) {
    use velvet_proto::RatingSource;
    match score {
        CardScore::Pending => (None, Some(RatingSource::Anilist)),
        CardScore::ConfirmedMiss => (tmdb, tmdb.map(|_| RatingSource::Tmdb)),
    }
}

/// Use the same cour that Work Detail will open for a saved TMDb bookmark.
///
/// Three outcomes for a TMDb anime card: linked → the AniList score;
/// pending (no crosswalk decision yet) → no score, and with `bg` a bounded
/// background forward link is warmed so the next load has it; a cached
/// confirmed miss → the TMDb score, labelled TMDb. A score that is not known to
/// be TMDb's (an addon's `imdbRating`) then stays without a label. A
/// `work:<id>` card names its AniList work itself.
pub(crate) async fn refresh_crosswalk_ratings(
    state: &BrainState,
    items: &mut [MediaItem],
    bg: Option<&Arc<BrainState>>,
) {
    let ids: Vec<_> = items
        .iter()
        .filter(|item| {
            item.kind != MediaKind::Movie
                && is_anime_card(item)
                && item.work_id.is_none()
                && velvet_db::parse_tmdb_media_id(&item.id).is_some()
        })
        .map(|item| item.id.as_str())
        .collect();
    let linked = match state.db.native_work_ids_for_cards(&ids).await {
        Ok(linked) => linked,
        Err(_) => state
            .db
            .native_work_ids_for_media(&ids)
            .await
            .unwrap_or_default(),
    };
    apply_crosswalk_ratings(state, items, &linked, bg).await;
}

async fn apply_crosswalk_ratings(
    state: &BrainState,
    items: &mut [MediaItem],
    linked: &HashMap<String, i64>,
    bg: Option<&Arc<BrainState>>,
) {
    let mut warm: Vec<u64> = Vec::new();
    for item in items {
        if let Some(id) = crate::parse_work_id(&item.id) {
            if let Ok(Some(work)) = state.db.get_work(id).await
                && work.domain == velvet_proto::WorkDomain::Anime
            {
                (item.rating, item.rating_source) =
                    crate::anime::display_rating(&state.db, &work).await;
            }
            continue;
        }
        let Some(tmdb) = velvet_db::parse_tmdb_media_id(&item.id) else {
            continue;
        };
        let anime_film = item.kind == MediaKind::Movie
            && (item.work_id.is_some()
                || item.genres.iter().any(|genre| {
                    genre.eq_ignore_ascii_case("anime") || genre.eq_ignore_ascii_case("animation")
                }));
        let work = if anime_film {
            // Films are linked as whole works and have no episode spans.
            if let Some(id) = item.work_id {
                Some(id)
            } else {
                state
                    .db
                    .resolve_work_id("tmdb", "movie", &tmdb.to_string(), None)
                    .await
                    .ok()
                    .flatten()
            }
        } else if is_anime_card(item) {
            match item.work_id.or_else(|| linked.get(&item.id).copied()) {
                Some(root) => {
                    crate::anime_crosswalk::linked_work_for_progress(state, tmdb, root).await
                }
                None => {
                    // Not crosswalked: a confirmed miss keeps TMDb's score;
                    // anything undecided is pending and warms a link.
                    let score = match crate::anime_crosswalk::forward_decision(state, tmdb).await {
                        Some(None) => CardScore::ConfirmedMiss,
                        _ => {
                            warm.push(tmdb);
                            CardScore::Pending
                        }
                    };
                    if score == CardScore::ConfirmedMiss && item.rating_source.is_none() {
                        continue;
                    }
                    let tmdb_vote = item
                        .rating
                        .filter(|_| item.rating_source == Some(velvet_proto::RatingSource::Tmdb));
                    (item.rating, item.rating_source) = card_rating(score, tmdb_vote);
                    continue;
                }
            }
        } else {
            continue;
        };
        let work = match work {
            Some(id) => state.db.get_work(id).await.ok().flatten(),
            None => None,
        };
        if let Some(work) = work.filter(|work| work.domain == velvet_proto::WorkDomain::Anime) {
            (item.rating, item.rating_source) =
                crate::anime::display_rating(&state.db, &work).await;
        } else if item.kind != MediaKind::Movie
            || item
                .genres
                .iter()
                .any(|genre| genre.eq_ignore_ascii_case("anime"))
        {
            (item.rating, item.rating_source) = card_rating(CardScore::Pending, None);
        }
    }
    if let Some(bg) = bg {
        crate::anime_crosswalk::spawn_forward_link_warm(bg, warm);
    }
}

/// A legacy TMDb anime card keeps opening the legacy TMDb view while its
/// newest bookmark is one no crosswalk span covers — including a card whose
/// `work_id` was cached earlier (catalog row, stored rail) before that
/// bookmark existed. Clears such a `work_id` back to `None`.
pub(crate) async fn clear_uncovered_legacy_work_ids(state: &BrainState, items: &mut [MediaItem]) {
    let candidates: Vec<(usize, u64)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.work_id.is_some() && item.kind != MediaKind::Movie && is_anime_card(item)
        })
        .filter_map(|(idx, item)| velvet_db::parse_tmdb_media_id(&item.id).map(|tmdb| (idx, tmdb)))
        .collect();
    if candidates.is_empty() {
        return;
    }
    let tmdb_ids: Vec<u64> = candidates.iter().map(|&(_, id)| id).collect();
    let uncovered = crate::anime_crosswalk::uncovered_legacy_tmdb_ids(state, &tmdb_ids).await;
    for (idx, tmdb) in candidates {
        if uncovered.contains(&tmdb) {
            items[idx].work_id = None;
        }
    }
}

/// One anime, one card: a legacy `anime:<tmdb>` card and a native `al:` /
/// `work:` card for a cour the crosswalk links to that TMDb show are the same
/// title (e.g. after a TMDb-era bookmark continued on the AniList spine).
/// Keeps whichever was played most recently; order is otherwise preserved.
pub(crate) async fn dedupe_anime_identities(state: &BrainState, items: &mut Vec<MediaItem>) {
    let native: Vec<(usize, i64)> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| velvet_db::is_native_media_id(&it.id))
        .filter_map(|(idx, it)| it.work_id.map(|w| (idx, w)))
        .collect();
    if native.is_empty() {
        return;
    }
    let legacy_entries: Vec<(usize, String)> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.kind != MediaKind::Movie)
        .filter_map(|(li, item)| {
            velvet_db::parse_tmdb_media_id(&item.id).map(|tmdb| (li, tmdb.to_string()))
        })
        .collect();
    if legacy_entries.is_empty() {
        return;
    }
    let id_refs: Vec<&str> = legacy_entries.iter().map(|(_, s)| s.as_str()).collect();
    let aliases_by_id = match state.db.aliases_for_externals("tmdb", "tv", &id_refs).await {
        Ok(map) => map,
        Err(_) => {
            let mut map = HashMap::with_capacity(legacy_entries.len());
            for (_, key) in &legacy_entries {
                if !map.contains_key(key)
                    && let Ok(rows) = state.db.aliases_for_external("tmdb", "tv", key).await
                {
                    map.insert(key.clone(), rows);
                }
            }
            map
        }
    };
    let mut drop: HashSet<usize> = HashSet::new();
    for (li, key) in legacy_entries {
        let Some(aliases) = aliases_by_id.get(&key) else {
            continue;
        };
        let linked: HashSet<i64> = aliases
            .iter()
            .filter(|a| {
                a.provenance == crate::anime_crosswalk::CROSSWALK_PROVENANCE
                    && a.state == AliasState::Confirmed
            })
            .map(|a| a.work_id)
            .collect();
        for &(ni, wid) in &native {
            if !linked.contains(&wid) || drop.contains(&ni) || drop.contains(&li) {
                continue;
            }
            let played = |idx: usize| items[idx].progress.as_ref().map(|p| p.last_played);
            if played(li) >= played(ni) {
                drop.insert(ni);
            } else {
                drop.insert(li);
            }
        }
    }
    if drop.is_empty() {
        return;
    }
    let mut idx = 0usize;
    items.retain(|_| {
        let keep = !drop.contains(&idx);
        idx += 1;
        keep
    });
}

/// Latin title for one card from local data only (the linked work's titles or
/// a cached TMDb alternative title). `Err(tmdb)` = a TMDb lookup could help.
async fn cached_latin_title(state: &BrainState, item: &MediaItem) -> Result<Option<String>, u64> {
    if let Some(wid) = item.work_id
        && let Ok(Some(work)) = state.db.get_work(wid).await
    {
        let title = crate::anime::latin_display_title(state, &work).await;
        if is_latin_atlas_safe(title.trim()) {
            return Ok(Some(title));
        }
    }
    let Some(tmdb) = velvet_db::parse_tmdb_media_id(&item.id)
        .or(item.ids.tmdb)
        .filter(|_| !velvet_db::is_native_media_id(&item.id))
    else {
        return Ok(None);
    };
    match crate::series::tmdb_alt_titles_cached(state, tmdb).await {
        Some(raw) => Ok(pick_latin_alt_title(&raw)),
        None if state.has_secret("tmdb") => Err(tmdb),
        None => Ok(None),
    }
}

/// Uncached TMDb alternative-title lookups allowed inline when no background
/// task can be spawned, and how long they may take together.
const LATIN_SYNC_BUDGET: usize = 2;
const LATIN_SYNC_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(400);
/// Background alternative-title warms started per response.
const LATIN_WARM_PER_CALL: usize = 8;

/// Replace titles the TV's Latin font atlas can't draw on anime cards with
/// the linked work's English/Romaji title or a Latin TMDb alternative title.
/// Never blocks a response on TMDb: cached titles apply immediately, misses
/// warm in the background (or within a tiny bounded budget).
pub(crate) async fn latinize_anime_titles(
    state: &BrainState,
    items: &mut [MediaItem],
    bg: Option<&Arc<BrainState>>,
) {
    let needs: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, i)| is_anime_card(i) && !is_latin_atlas_safe(i.title.trim()))
        .map(|(idx, _)| idx)
        .collect();
    let mut misses: Vec<(usize, u64)> = Vec::new();
    for idx in needs {
        match cached_latin_title(state, &items[idx]).await {
            Ok(Some(title)) => items[idx].title = title,
            Ok(None) => tracing::debug!(id = %items[idx].id, "no Latin title known for anime card"),
            Err(tmdb) => misses.push((idx, tmdb)),
        }
    }
    if misses.is_empty() {
        return;
    }
    match bg {
        Some(shared) => {
            let mut seen = HashSet::new();
            for (_, tmdb) in misses
                .into_iter()
                .filter(|(_, t)| seen.insert(*t))
                .take(LATIN_WARM_PER_CALL)
            {
                let job = format!("tmdb-alt:{tmdb}");
                let Some(job_guard) = shared.try_begin_job(&job) else {
                    continue;
                };
                let shared = shared.clone();
                tokio::spawn(async move {
                    let _job_guard = job_guard;
                    let _ = crate::series::tmdb_alt_titles_raw(&shared, tmdb).await;
                });
            }
        }
        None => {
            let budget: Vec<(usize, u64)> = misses.into_iter().take(LATIN_SYNC_BUDGET).collect();
            let fetched = tokio::time::timeout(
                LATIN_SYNC_TIMEOUT,
                futures::future::join_all(
                    budget
                        .iter()
                        .map(|(_, tmdb)| crate::series::tmdb_alt_titles_raw(state, *tmdb)),
                ),
            )
            .await;
            if let Ok(results) = fetched {
                for ((idx, _), raw) in budget.into_iter().zip(results) {
                    if let Some(title) = raw.ok().as_deref().and_then(pick_latin_alt_title) {
                        items[idx].title = title;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::lenses::{EvidenceAlias, EvidenceIds, WorkEvidence};
    use velvet_proto::works::AliasSpan;
    use velvet_proto::{EntityKind, WorkDomain};

    fn episode(n: Option<u32>, title: &str, thumb: Option<&str>) -> WorkEvidence {
        WorkEvidence {
            ids: EvidenceIds {
                anilist: Some(154_587),
                ..Default::default()
            },
            kind: EntityKind::Extra,
            domain: WorkDomain::Anime,
            title: title.into(),
            titles: vec![],
            year: None,
            runtime_mins: None,
            episode_count: None,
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
            poster_url: thumb.map(str::to_string),
            backdrop_url: None,
            aliases: n
                .map(|n| EvidenceAlias {
                    namespace: "anilist_episode".into(),
                    kind: "anime".into(),
                    id: "154587".into(),
                    span: Some(AliasSpan {
                        season: None,
                        ep_start: Some(n),
                        ep_end: Some(n),
                        work_ep_start: None,
                    }),
                    confidence: 1.0,
                })
                .into_iter()
                .collect(),
            confidence: 1.0,
        }
    }

    #[tokio::test]
    async fn native_and_crosswalk_cards_take_each_works_own_anilist_score() {
        use velvet_proto::{EntityAlias, RatingSource, WorkDomain};
        let root = tempfile::tempdir().unwrap();
        let state = BrainState::new(
            crate::config::BrainConfig {
                data_dir: root.path().join("db"),
                plugins_dir: root.path().join("plugins"),
                ..Default::default()
            },
            velvet_plugins::SecretConfig::default(),
        )
        .await
        .unwrap();
        let mut cour: WorkEvidence = serde_json::from_value(serde_json::json!({
            "ids":{"anilist":84},"kind":"cour","domain":"anime","title":"An Anime Cour",
            "rating":8.6,"confidence":1.0
        }))
        .unwrap();
        state
            .db
            .import_evidence("anilist", &[cour.clone()], &[], &[])
            .await
            .unwrap();
        let work_id = state
            .db
            .resolve_work_id("anilist", "anime", "84", None)
            .await
            .unwrap()
            .unwrap();
        let work = state.db.get_work(work_id).await.unwrap().unwrap();
        cour.rating = Some(7.2);
        state
            .db
            .import_evidence("tmdb", &[cour.clone()], &[], &[])
            .await
            .unwrap();
        assert_eq!(
            crate::anime::display_rating(&state.db, &work).await,
            (Some(8.6), Some(RatingSource::Anilist))
        );
        for domain in [WorkDomain::Movie, WorkDomain::Tv] {
            let mut item = work.clone();
            item.domain = domain;
            assert_eq!(
                crate::anime::display_rating(&state.db, &item).await,
                (Some(7.2), Some(RatingSource::Tmdb))
            );
        }
        let mut franchise = work.clone();
        franchise.entity_kind = EntityKind::Franchise;
        assert_eq!(
            crate::anime::display_rating(&state.db, &franchise).await,
            (None, None)
        );

        let mut alias = EntityAlias::new("tmdb", "tv", "123", work_id);
        alias.provenance = crate::anime_crosswalk::CROSSWALK_PROVENANCE.into();
        state.db.upsert_alias(&alias).await.unwrap();
        let native = crate::anime::work_to_media_item(&state, &work, None).await;
        let mut legacy = MediaItem {
            id: "anime:123".into(),
            work_id: None,
            rating: Some(7.2),
            rating_source: Some(RatingSource::Tmdb),
            ..native.clone()
        };
        refresh_crosswalk_ratings(&state, std::slice::from_mut(&mut legacy), None).await;
        assert_eq!(
            (legacy.rating, legacy.rating_source),
            (native.rating, native.rating_source)
        );

        cour.rating = None;
        state
            .db
            .import_evidence("anilist", &[cour], &[], &[])
            .await
            .unwrap();
        refresh_crosswalk_ratings(&state, std::slice::from_mut(&mut legacy), None).await;
        assert_eq!(legacy.rating, None);
    }

    #[test]
    fn card_scores_map_pending_and_confirmed_misses() {
        use velvet_proto::RatingSource;
        assert_eq!(
            card_rating(CardScore::Pending, Some(7.9)),
            (None, Some(RatingSource::Anilist))
        );
        assert_eq!(
            card_rating(CardScore::ConfirmedMiss, Some(7.9)),
            (Some(7.9), Some(RatingSource::Tmdb))
        );
        assert_eq!(card_rating(CardScore::ConfirmedMiss, None), (None, None));
    }

    #[tokio::test]
    async fn uncrosswalked_tmdb_anime_cards_wait_then_fall_back_to_tmdb_on_a_confirmed_miss() {
        use velvet_proto::RatingSource;
        let root = tempfile::tempdir().unwrap();
        let state = BrainState::new(
            crate::config::BrainConfig {
                data_dir: root.path().join("db"),
                plugins_dir: root.path().join("plugins"),
                ..Default::default()
            },
            velvet_plugins::SecretConfig::default(),
        )
        .await
        .unwrap();
        let card: MediaItem = serde_json::from_value(serde_json::json!({
            "id": "anime:4242", "ids": {"tmdb": 4242, "imdb": null, "trakt": null}, "kind": "anime",
            "title": "Unlinked", "year": 2025, "premiered": null, "overview": "", "rating": 7.4,
            "rating_source": "tmdb", "mdblist_score": null, "runtime_mins": 24, "certification": null,
            "director": null, "genres": [], "poster_path": null, "landscape_path": null,
            "backdrop_path": null, "clearlogo_path": null, "trailer_youtube_key": null,
            "palette": {"focus_rgb": [1, 2, 3], "ambient_rgb": [1, 2, 3], "on_focus_rgb": [1, 2, 3]},
            "progress": null
        })).unwrap();
        // Undecided: pending, no score yet.
        let mut pending = card.clone();
        refresh_crosswalk_ratings(&state, std::slice::from_mut(&mut pending), None).await;
        assert_eq!(
            (pending.rating, pending.rating_source),
            (None, Some(RatingSource::Anilist))
        );
        // A cached positive that is not linked yet is still pending.
        state
            .db
            .kv_set("anime:xwalk:tmdb:4242", "154587")
            .await
            .unwrap();
        let mut positive = card.clone();
        refresh_crosswalk_ratings(&state, std::slice::from_mut(&mut positive), None).await;
        assert_eq!(positive.rating, None);
        // Confirmed miss: TMDb's score, labelled TMDb.
        state
            .db
            .kv_set("anime:xwalk:tmdb:4242", "none")
            .await
            .unwrap();
        let mut missed = card.clone();
        refresh_crosswalk_ratings(&state, std::slice::from_mut(&mut missed), None).await;
        assert_eq!(
            (missed.rating, missed.rating_source),
            (Some(7.4), Some(RatingSource::Tmdb))
        );
        // An AniList-labelled number is never relabelled as TMDb's.
        let mut relabel = MediaItem {
            rating_source: Some(RatingSource::Anilist),
            ..card.clone()
        };
        refresh_crosswalk_ratings(&state, std::slice::from_mut(&mut relabel), None).await;
        assert_eq!((relabel.rating, relabel.rating_source), (None, None));
        // Non-anime TV is untouched.
        let mut drama = MediaItem {
            id: "series:4242".into(),
            kind: MediaKind::Series,
            ..card
        };
        refresh_crosswalk_ratings(&state, std::slice::from_mut(&mut drama), None).await;
        assert_eq!(
            (drama.rating, drama.rating_source),
            (Some(7.4), Some(RatingSource::Tmdb))
        );
    }

    #[tokio::test]
    async fn tmdb_anime_films_use_the_linked_anilist_rating() {
        use velvet_proto::{EntityAlias, RatingSource, lenses::WorkEvidence};
        let root = tempfile::tempdir().unwrap();
        let state = BrainState::new(
            crate::config::BrainConfig {
                data_dir: root.path().join("db"),
                plugins_dir: root.path().join("plugins"),
                ..Default::default()
            },
            velvet_plugins::SecretConfig::default(),
        )
        .await
        .unwrap();
        let film: WorkEvidence = serde_json::from_value(serde_json::json!({
            "ids":{"anilist":85},"kind":"movie","domain":"anime","title":"An Anime Film",
            "rating":8.9,"confidence":1.0
        }))
        .unwrap();
        state
            .db
            .import_evidence("anilist", &[film], &[], &[])
            .await
            .unwrap();
        let id = state
            .db
            .resolve_work_id("anilist", "anime", "85", None)
            .await
            .unwrap()
            .unwrap();
        let work = state.db.get_work(id).await.unwrap().unwrap();
        let mut alias = EntityAlias::new("tmdb", "movie", "456", id);
        alias.provenance = crate::anime_crosswalk::CROSSWALK_PROVENANCE.into();
        state.db.upsert_alias(&alias).await.unwrap();
        let mut legacy =
            crate::anime::work_to_media_item(&state, &work, Some("movie:456".into())).await;
        legacy.work_id = None;
        legacy.genres = vec!["Animation".into()];
        legacy.rating = Some(7.2);
        legacy.rating_source = Some(RatingSource::Tmdb);
        refresh_crosswalk_ratings(&state, std::slice::from_mut(&mut legacy), None).await;
        assert_eq!(
            (legacy.rating, legacy.rating_source),
            (Some(8.9), Some(RatingSource::Anilist))
        );
    }

    #[test]
    fn streaming_episode_pages_parse_by_span_number() {
        let page = vec![
            episode(
                Some(2),
                "It Didn't Have to Be Magic...",
                Some("https://img1.ak.crunchyroll.com/b.jpg"),
            ),
            episode(
                Some(1),
                "The Journey's End",
                Some("https://img1.ak.crunchyroll.com/a.jpg"),
            ),
            episode(None, "No number", None),
            episode(Some(1), "Duplicate", None),
            episode(Some(3), "Insecure thumb", Some("http://example.com/c.jpg")),
        ];
        let eps = streaming_episodes_from_page(&page);
        assert_eq!(eps.iter().map(|e| e.number).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(eps[0].title, "The Journey's End");
        assert_eq!(
            eps[0].thumbnail.as_deref(),
            Some("https://img1.ak.crunchyroll.com/a.jpg")
        );
        assert_eq!(eps[2].thumbnail, None, "only https thumbnails");
    }

    #[test]
    fn episode_titles_must_be_real_and_latin() {
        assert_eq!(
            usable_title(Some("The Journey's End"), 1).as_deref(),
            Some("The Journey's End")
        );
        assert_eq!(usable_title(Some("Episode 4"), 4), None);
        assert_eq!(usable_title(Some("  "), 4), None);
        assert_eq!(usable_title(Some("冒険の終わり"), 1), None);
        assert_eq!(usable_title(None, 1), None);
    }

    #[test]
    fn tmdb_art_prefers_titled_posters_and_16x9_backdrops() {
        let mut item: MediaItem = serde_json::from_value(serde_json::json!({
            "id": "al:154587", "ids": {"tmdb": null, "imdb": null, "trakt": null}, "kind": "anime",
            "title": "Frieren", "year": 2023, "premiered": null, "overview": "", "rating": null,
            "mdblist_score": null, "runtime_mins": 24, "certification": null, "director": null,
            "genres": [], "poster_path": "https://s4.anilist.co/cover.jpg", "landscape_path": "https://s4.anilist.co/banner.jpg",
            "backdrop_path": "https://s4.anilist.co/banner.jpg", "clearlogo_path": null, "trailer_youtube_key": null,
            "palette": {"focus_rgb": [1, 2, 3], "ambient_rgb": [1, 2, 3], "on_focus_rgb": [1, 2, 3]},
            "progress": null, "poster_has_title": false, "backdrop_is_composed": true
        }))
        .unwrap();
        assert!(!item.poster_has_title);
        assert!(item.backdrop_is_composed);
        apply_tmdb_art(
            &mut item,
            &TmdbArt {
                poster: Some("/api/v1/artwork/poster/p.webp".into()),
                backdrop: Some("/api/v1/artwork/backdrop/b.webp".into()),
                landscape: None,
                clearlogo: Some("/api/v1/artwork/clearlogo/l.webp".into()),
                palette: None,
            },
        );
        assert!(item.poster_has_title);
        assert!(
            !item.backdrop_is_composed,
            "a TMDb 16:9 backdrop is never composed"
        );
        assert_eq!(
            item.poster_path.as_deref(),
            Some("/api/v1/artwork/poster/p.webp")
        );
        assert_eq!(
            item.backdrop_path.as_deref(),
            Some("/api/v1/artwork/backdrop/b.webp")
        );
        assert_eq!(
            item.landscape_path.as_deref(),
            Some("/api/v1/artwork/backdrop/b.webp")
        );
        assert_eq!(
            item.clearlogo_path.as_deref(),
            Some("/api/v1/artwork/clearlogo/l.webp")
        );
        // Serialized flags round-trip; defaults are omitted from JSON.
        let json = serde_json::to_value(&item).unwrap();
        assert!(json.get("poster_has_title").is_none());
        assert!(json.get("backdrop_is_composed").is_none());

        // TMDb landscape only (no TMDb backdrop): the AniList backdrop stays composed.
        let mut banner_only: MediaItem = serde_json::from_value(serde_json::json!({
            "id": "al:1", "ids": {"tmdb": null, "imdb": null, "trakt": null}, "kind": "anime",
            "title": "X", "year": null, "premiered": null, "overview": "", "rating": null,
            "mdblist_score": null, "runtime_mins": null, "certification": null, "director": null,
            "genres": [], "poster_path": null, "landscape_path": null,
            "backdrop_path": "https://s4.anilist.co/banner.jpg", "clearlogo_path": null, "trailer_youtube_key": null,
            "palette": {"focus_rgb": [1, 2, 3], "ambient_rgb": [1, 2, 3], "on_focus_rgb": [1, 2, 3]},
            "progress": null, "backdrop_is_composed": true
        }))
        .unwrap();
        apply_tmdb_art(
            &mut banner_only,
            &TmdbArt {
                landscape: Some("/api/v1/artwork/landscape/l.webp".into()),
                ..Default::default()
            },
        );
        assert!(banner_only.backdrop_is_composed);
        assert_eq!(
            serde_json::to_value(&banner_only).unwrap()["backdrop_is_composed"],
            serde_json::json!(true)
        );
    }

    #[test]
    fn latin_alt_titles_prefer_english_then_romaji() {
        let raw = r#"{"id":1,"results":[
            {"iso_3166_1":"JP","title":"クレヨンしんちゃん","type":""},
            {"iso_3166_1":"JP","title":"Kureyon Shin-chan","type":"Romaji"},
            {"iso_3166_1":"US","title":"Crayon Shin-chan","type":""}]}"#;
        assert_eq!(
            pick_latin_alt_title(raw).as_deref(),
            Some("Crayon Shin-chan")
        );
        let romaji_only = r#"{"results":[{"iso_3166_1":"JP","title":"Kureyon Shin-chan","type":"romaji"},{"iso_3166_1":"KR","title":"짱구는 못말려"}]}"#;
        assert_eq!(
            pick_latin_alt_title(romaji_only).as_deref(),
            Some("Kureyon Shin-chan")
        );
        assert_eq!(
            pick_latin_alt_title(r#"{"results":[{"title":"クレヨン"}]}"#),
            None
        );
        assert_eq!(pick_latin_alt_title("not json"), None);
    }
}
