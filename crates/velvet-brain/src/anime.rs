//! First-Class Anime Brain engine built on top of Foundations 1–3:
//!
//! - AniList WIT v2 evidence ingestion (rate-limited, single-flight, zero API key)
//! - Relation-graph hydration (`ids:...` batching + edge replay into `franchise_spine`)
//! - Dynamic Anime discovery catalog (`This Season`, real `Genres`, `Studios`, `Lists`)
//! - Lens-backed `lens:*` feeds with materialized artwork, palettes, and airing metadata
//! - Franchise Spine & Work-Native detail / units / timeline / audio-mode prefs APIs
//!   with unaired-episode clamping and Latin-safe TV display titles.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use chrono::{Datelike, Utc};
use tokio::sync::Notify;
use velvet_db::{NextUnitPolicy, Resolution, viewer};
use velvet_proto::anime::{
    AnimeAiringInfo, AnimeDiscoveryCatalog, FranchiseSpineEntry, WorkDetailResponse, WorkNextUp,
    WorkPrefsResponse, WorkUnitItem, WorkUnitsResponse,
};
use velvet_proto::lenses::{
    AnimeSeason, EvidenceIds, LensItem, LensParams, LensPreset, LensSort, RelationEvidence,
    RelationKind, WorkRef, WorkSchedule,
};
use velvet_proto::works::{
    AliasState, EdgeKind, EntityKind, TitleKind, UnitKind, WatchCut, WorkRecord, WorkStatus,
};
use velvet_proto::{
    AdaptivePalette, DiscoveryCategory, ExternalIds, FeedPageResponse, MediaItem, MediaKind,
};

use crate::BrainState;
use crate::anime_crosswalk::ShowLink;
use crate::anime_numbering::{self, Indexed, Place, WorkNumbering};
use crate::library::EpisodeScope;
use crate::local::overlay::EpisodeIdentity;

/// Rolling rate-limit budget for public AniList GraphQL calls (paced below
/// AniList's degraded 30/min threshold, honoring explicit `Retry-After`).
const ANILIST_MAX_PER_MIN: usize = 24;
/// Slots per minute background warming (shelf score hydration) always
/// leaves free, so it can never starve a Detail open or a lens page.
const ANILIST_INTERACTIVE_RESERVE: usize = 8;
const LENS_WARM_TTL_SECS: u64 = 3 * 3600;
const AIRING_WARM_TTL_SECS: u64 = 45 * 60;
const WORK_HYDRATE_TTL_SECS: u64 = 12 * 3600;
/// Extra relation pages one hydration reads to follow a prequel/sequel chain.
/// A page holds two hops, so this covers a dozen parts beyond the first.
const MAX_CHAIN_PAGES: usize = 6;
/// Works imported per hydration, in `ids:` batches of five.
const MAX_RELATION_TARGETS: usize = 15;
/// Longest a Work detail open waits for a first-time AniList → TMDb link.
const REVERSE_LINK_BUDGET: Duration = Duration::from_secs(3);

pub(crate) struct AniListLimiter {
    starts: VecDeque<Instant>,
    paused_until: Option<Instant>,
}

impl AniListLimiter {
    pub(crate) fn new() -> Self {
        Self {
            starts: VecDeque::new(),
            paused_until: None,
        }
    }

    fn try_acquire(&mut self, now: Instant) -> bool {
        self.try_acquire_reserving(now, 0)
    }

    /// Take a slot only while `reserve` more would still fit this minute.
    fn try_acquire_reserving(&mut self, now: Instant, reserve: usize) -> bool {
        if let Some(until) = self.paused_until
            && now < until
        {
            return false;
        }
        let cutoff = now.checked_sub(Duration::from_secs(60)).unwrap_or(now);
        while self.starts.front().is_some_and(|&t| t < cutoff) {
            self.starts.pop_front();
        }
        if self.starts.len() + reserve >= ANILIST_MAX_PER_MIN {
            return false;
        }
        self.starts.push_back(now);
        true
    }

    fn pause_for(&mut self, now: Instant, duration: Duration) {
        let until = now + duration;
        self.paused_until = Some(self.paused_until.map_or(until, |prev| prev.max(until)));
    }
}

pub(crate) fn acquire_anilist_slot(state: &BrainState) -> bool {
    state
        .anilist_limiter
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .try_acquire(Instant::now())
}

/// A slot for background work: granted only while
/// [`ANILIST_INTERACTIVE_RESERVE`] interactive slots remain this minute
/// (`starts.len() + 8 < ANILIST_MAX_PER_MIN`).
pub(crate) fn acquire_anilist_slot_background(state: &BrainState) -> bool {
    state
        .anilist_limiter
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .try_acquire_reserving(Instant::now(), ANILIST_INTERACTIVE_RESERVE)
}

/// [`acquire_anilist_slot_background`] for background callers, else
/// [`acquire_anilist_slot`].
pub(crate) fn acquire_anilist_slot_for(state: &BrainState, background: bool) -> bool {
    if background {
        acquire_anilist_slot_background(state)
    } else {
        acquire_anilist_slot(state)
    }
}

pub(crate) fn note_anilist_rate_limit(state: &BrainState, retry_after: Option<Duration>) {
    let wait = retry_after.unwrap_or(Duration::from_secs(60));
    state
        .anilist_limiter
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pause_for(Instant::now(), wait);
}

/// RAII single-flight guard: removes the job key and wakes all concurrent
/// waiters on drop even if the leading HTTP request is cancelled mid-flight.
type SingleFlightMap = std::sync::Mutex<HashMap<String, Arc<Notify>>>;

pub(crate) struct SingleFlightGuard {
    map: Arc<SingleFlightMap>,
    key: String,
    notify: Arc<Notify>,
}

impl Drop for SingleFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.map.lock() {
            map.remove(&self.key);
        }
        self.notify.notify_waiters();
    }
}

pub(crate) enum SingleFlight {
    Leader(SingleFlightGuard),
    /// Already registered with the leader's `Notify` (under the map lock), so
    /// the leader's `notify_waiters()` can never slip past it.
    Follower(Pin<Box<tokio::sync::futures::OwnedNotified>>),
}

pub(crate) fn enter_single_flight(state: &BrainState, key: &str) -> SingleFlight {
    enter_single_flight_in(&state.single_flight, key)
}

fn enter_single_flight_in(shared: &Arc<SingleFlightMap>, key: &str) -> SingleFlight {
    let mut map = shared.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(notify) = map.get(key) {
        // Registered while the map lock is held: the leader removes its key
        // under this lock before `notify_waiters()`, so the wake can't be missed.
        let mut waiter = Box::pin(notify.clone().notified_owned());
        waiter.as_mut().enable();
        return SingleFlight::Follower(waiter);
    }
    let notify = Arc::new(Notify::new());
    map.insert(key.to_string(), notify.clone());
    SingleFlight::Leader(SingleFlightGuard {
        map: shared.clone(),
        key: key.to_string(),
        notify,
    })
}

fn is_valid_anilist_lens(lens: &str) -> bool {
    if lens.is_empty() || lens.len() > 128 {
        return false;
    }
    matches!(lens, "airing" | "trending" | "popular" | "films" | "ova")
        || lens.starts_with("seasonal:")
        || lens.starts_with("genre:")
        || lens.starts_with("tag:")
        || lens.starts_with("ids:")
        || lens.starts_with("studio:")
}

/// Flagship animation studios (AniList studio ids, verified against AniList
/// GraphQL `Studio(id)` on 2026-12-01) so the Anime `Studios` tab is populated
/// on first boot, before any lens has imported `produced_by` edges.
pub const FLAGSHIP_STUDIOS: &[(u64, &str)] = &[
    (569, "MAPPA"),
    (43, "ufotable"),
    (11, "Madhouse"),
    (2, "Kyoto Animation"),
    (858, "Wit Studio"),
    (6222, "CloverWorks"),
    (4, "Bones"),
    (561, "A-1 Pictures"),
    (6145, "Science SARU"),
    (21, "Studio Ghibli"),
    (803, "Trigger"),
    (18, "Toei Animation"),
    (10, "Production I.G"),
    (44, "Shaft"),
];
/// Studios shown in the Anime `Studios` strip.
const MAX_STUDIOS: usize = 14;

/// Graph entity id the AniList plugin assigns a studio (`anilist:studio:<id>`).
fn studio_entity_id(anilist_studio_id: u64) -> String {
    format!("anilist:studio:{anilist_studio_id}")
}

/// AniList studio id of a `lens:studio:<entity>` entity id.
fn anilist_studio_id(entity_id: &str) -> Option<u64> {
    entity_id
        .strip_prefix("anilist:studio:")
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|&id| id > 0)
}

/// Display name for a studio entity: the curated flagship spelling first.
fn flagship_studio_name(entity_id: &str) -> Option<&'static str> {
    let id = anilist_studio_id(entity_id)?;
    FLAGSHIP_STUDIOS
        .iter()
        .find(|(sid, _)| *sid == id)
        .map(|(_, name)| *name)
}

/// Merge locally discovered studios (most anime works first) with the
/// flagship roster: deduplicated by entity id, Latin-atlas safe, capped.
pub fn merge_studio_roster(discovered: &[(String, String, u64)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (entity_id, name, _) in discovered {
        let display =
            flagship_studio_name(entity_id).map_or_else(|| name.trim().to_string(), str::to_string);
        if out.len() >= MAX_STUDIOS {
            break;
        }
        if is_latin_atlas_safe(&display) && seen.insert(entity_id.clone()) {
            out.push((entity_id.clone(), display));
        }
    }
    for (sid, name) in FLAGSHIP_STUDIOS {
        if out.len() >= MAX_STUDIOS {
            break;
        }
        let entity_id = studio_entity_id(*sid);
        if seen.insert(entity_id.clone()) {
            out.push((entity_id, (*name).to_string()));
        }
    }
    out
}

/// Current Japanese anime broadcast season and year from the UTC clock.
pub fn current_anime_season() -> (AnimeSeason, u16) {
    let now = Utc::now();
    let year = u16::try_from(now.year()).unwrap_or(2026);
    let season = match now.month() {
        1..=3 => AnimeSeason::Winter,
        4..=6 => AnimeSeason::Spring,
        7..=9 => AnimeSeason::Summer,
        _ => AnimeSeason::Fall,
    };
    (season, year)
}

fn prev_season(season: AnimeSeason, year: u16) -> (AnimeSeason, u16) {
    match season {
        AnimeSeason::Winter => (AnimeSeason::Fall, year.saturating_sub(1)),
        AnimeSeason::Spring => (AnimeSeason::Winter, year),
        AnimeSeason::Summer => (AnimeSeason::Spring, year),
        AnimeSeason::Fall => (AnimeSeason::Summer, year),
    }
}

fn next_season(season: AnimeSeason, year: u16) -> (AnimeSeason, u16) {
    match season {
        AnimeSeason::Winter => (AnimeSeason::Spring, year),
        AnimeSeason::Spring => (AnimeSeason::Summer, year),
        AnimeSeason::Summer => (AnimeSeason::Fall, year),
        AnimeSeason::Fall => (AnimeSeason::Winter, year.saturating_add(1)),
    }
}

fn season_label(season: AnimeSeason) -> &'static str {
    match season {
        AnimeSeason::Winter => "Winter",
        AnimeSeason::Spring => "Spring",
        AnimeSeason::Summer => "Summer",
        AnimeSeason::Fall => "Fall",
    }
}

fn season_slug(season: AnimeSeason) -> &'static str {
    match season {
        AnimeSeason::Winter => "winter",
        AnimeSeason::Spring => "spring",
        AnimeSeason::Summer => "summer",
        AnimeSeason::Fall => "fall",
    }
}

/// Latin-safe display title helper: Velvet's TV font atlas covers Basic Latin
/// + Latin-1 + Latin Extended-A (`U+0020..=U+017F`). Prefer English, then
///   Romaji, then any Latin-displayable title, falling back to `canonical_title`.
pub fn is_latin_atlas_safe(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii()
                || ('\u{00A0}'..='\u{017F}').contains(&c)
                || matches!(c, '–' | '—' | '‘' | '’' | '“' | '”' | '…' | '·')
        })
}

pub async fn latin_display_title(state: &BrainState, work: &WorkRecord) -> String {
    if let Ok(titles) = state.db.work_titles(work.work_id).await {
        for wanted in [
            TitleKind::En,
            TitleKind::Romaji,
            TitleKind::Alt,
            TitleKind::Synonym,
        ] {
            if let Some(found) = titles
                .iter()
                .find(|t| t.title_kind == wanted && is_latin_atlas_safe(&t.title))
            {
                return found.title.clone();
            }
        }
    }
    work.canonical_title.clone()
}

/// Normalize a requested room audio mode string (`original`, `sub`, `dub`, `dual`).
pub fn normalize_audio_mode(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "sub" | "subbed" => Some("sub"),
        "dub" | "dubbed" => Some("dub"),
        "dual" | "dual_preferred" | "dual-preferred" => Some("dual"),
        "original" => Some("original"),
        _ => None,
    }
}

/// Import up to `max_pages` of one AniList `read-lens` into Foundation 1/3B.
/// Respects the paced AniList rate limiter and single-flight job lock.
/// Returns `(imported_count, waited_on_leader)` so cold-feed single-flight
/// followers always re-read the DB after awaiting the leader's completion.
async fn import_anilist_lens_inner(
    state: &Arc<BrainState>,
    lens: &str,
    max_pages: usize,
    ttl_secs: u64,
) -> (usize, bool) {
    if !is_valid_anilist_lens(lens) {
        return (0, false);
    }
    if !state
        .plugins
        .evidence_provider_ids()
        .iter()
        .any(|id| id == "anilist")
    {
        return (0, false);
    }
    let stamp_key = format!("anime:lens_warm:{lens}");
    if let Ok(Some((_, updated_at))) = state.db.kv_get_with_updated_at(&stamp_key).await
        && velvet_db::is_fresh(updated_at, Utc::now(), ttl_secs)
    {
        return (0, false);
    }
    let _guard = match enter_single_flight(state, &stamp_key) {
        SingleFlight::Leader(g) => g,
        SingleFlight::Follower(waiter) => {
            let _ = tokio::time::timeout(Duration::from_secs(8), waiter).await;
            return (0, true);
        }
    };
    let mut imported = 0usize;
    let mut cursor: Option<String> = None;
    for _ in 0..max_pages.clamp(1, 3) {
        if !acquire_anilist_slot(state) {
            break;
        }
        let op = velvet_plugins::EvidenceOp::ReadLens {
            lens: lens.to_string(),
        };
        let req = velvet_plugins::EvidencePageRequest {
            cursor: cursor.clone(),
            ..Default::default()
        };
        let (res, _meter) = state.plugins.evidence("anilist", &op, &req).await;
        match res {
            Ok(page) => {
                if !page.works.is_empty()
                    && let Ok(report) = crate::lenses::import_evidence_page(
                        state,
                        "anilist",
                        &page.works,
                        &page.credits,
                        &page.relations,
                    )
                    .await
                {
                    imported += usize::try_from(report.created + report.updated).unwrap_or(0);
                }
                if page.has_more && page.next_cursor.is_some() {
                    cursor = page.next_cursor;
                } else {
                    break;
                }
            }
            Err(velvet_plugins::EvidenceFailure::RateLimited { retry_after }) => {
                note_anilist_rate_limit(state, retry_after);
                break;
            }
            Err(err) => {
                tracing::debug!(lens, error = %err, "anilist lens import skipped");
                break;
            }
        }
    }
    if imported > 0 {
        let _ = state.db.kv_set(&stamp_key, &imported.to_string()).await;
    }
    (imported, false)
}

pub async fn import_anilist_lens(
    state: &Arc<BrainState>,
    lens: &str,
    max_pages: usize,
    ttl_secs: u64,
) -> usize {
    import_anilist_lens_inner(state, lens, max_pages, ttl_secs)
        .await
        .0
}

/// Start one hydration query, reporting rate limits before any dependent
/// fan-out can try to reserve more slots.
async fn anilist_hydration_page(
    state: &BrainState,
    anilist_id: u64,
    op: velvet_plugins::EvidenceOp,
    background: bool,
) -> Option<velvet_plugins::EvidencePage> {
    if !acquire_anilist_slot_for(state, background) {
        return None;
    }
    let (res, _) = state
        .plugins
        .evidence(
            "anilist",
            &op,
            &velvet_plugins::EvidencePageRequest::default(),
        )
        .await;
    match res {
        Ok(page) => Some(page),
        // AniList answered: there is nothing under this id.
        Err(velvet_plugins::EvidenceFailure::NotFound) => Some(Default::default()),
        Err(velvet_plugins::EvidenceFailure::RateLimited { retry_after }) => {
            note_anilist_rate_limit(state, retry_after);
            None
        }
        Err(err) => {
            tracing::debug!(anilist_id, ?op, error = %err, "anilist hydration query failed");
            None
        }
    }
}

/// Hydrate one AniList work, its immediate anime relations, the rest of its
/// prequel/sequel chain and its studio/staff credits into Foundation 1 (`works`, `entity_edges`, `work_tags`, `work_schedule`).
pub async fn hydrate_anilist_work(state: &BrainState, anilist_id: u64) -> Option<i64> {
    hydrate_anilist_work_inner(state, anilist_id, false, None).await
}

/// Same as [`hydrate_anilist_work`], using the background AniList rate-limit
/// reserve when `background` is true so shelf warming never starves interactive
/// opens.
pub async fn hydrate_anilist_work_for(
    state: &BrainState,
    anilist_id: u64,
    background: bool,
) -> Option<i64> {
    hydrate_anilist_work_inner(state, anilist_id, background, None).await
}

async fn hydrate_anilist_work_inner(
    state: &BrainState,
    anilist_id: u64,
    background: bool,
    lookup_ready: Option<tokio::sync::oneshot::Sender<()>>,
) -> Option<i64> {
    if anilist_id == 0 {
        return None;
    }
    let existing = match state
        .db
        .resolve_work("anilist", "anime", &anilist_id.to_string(), None)
        .await
    {
        Ok(Resolution::Resolved(r)) => Some(r.work_id),
        _ => None,
    };
    let stamp_key = format!("anime:work_hydrated:{anilist_id}");
    if let Some(wid) = existing
        && let Ok(Some((_, updated_at))) = state.db.kv_get_with_updated_at(&stamp_key).await
        && velvet_db::is_fresh(updated_at, Utc::now(), WORK_HYDRATE_TTL_SECS)
    {
        return Some(wid);
    }
    if !state
        .plugins
        .evidence_provider_ids()
        .iter()
        .any(|id| id == "anilist")
    {
        return existing;
    }
    let _guard = match enter_single_flight(state, &stamp_key) {
        SingleFlight::Leader(g) => g,
        SingleFlight::Follower(waiter) => {
            let _ = tokio::time::timeout(Duration::from_secs(8), waiter).await;
            return match state
                .db
                .resolve_work("anilist", "anime", &anilist_id.to_string(), None)
                .await
            {
                Ok(Resolution::Resolved(r)) => Some(r.work_id),
                _ => existing,
            };
        }
    };

    let ids = EvidenceIds {
        anilist: Some(anilist_id),
        ..Default::default()
    };

    let kind = Some(MediaKind::Anime);
    let request = |op| anilist_hydration_page(state, anilist_id, op, background);
    let (lookup, relations, credits) = tokio::join!(
        request(velvet_plugins::EvidenceOp::Lookup {
            ids: ids.clone(),
            kind
        }),
        request(velvet_plugins::EvidenceOp::Relations {
            ids: ids.clone(),
            kind
        }),
        request(velvet_plugins::EvidenceOp::Credits { ids, kind }),
    );
    // Import the primary work before the relation endpoints or credits.
    let lookup_ok = if let Some(page) = lookup.filter(|page| !page.works.is_empty()) {
        crate::lenses::import_evidence_page(
            state,
            "anilist",
            &page.works,
            &page.credits,
            &page.relations,
        )
        .await
        .is_ok()
    } else {
        false
    };
    // When fetching sequel/side-work endpoints, the refreshed primary titles
    // are already available. Skip read-ahead on a known prequel: it can change
    // which titles the reverse crosswalk should search for.
    if lookup_ok
        && let Some(page) = &relations
        && !page.relations.is_empty()
        && !page.relations.iter().any(|rel| {
            rel.kind == RelationKind::Prequel && anilist_ref(&rel.subject) == Some(anilist_id)
        })
        && let Some(ready) = lookup_ready
    {
        let _ = ready.send(());
    }
    let rels_ok = if let Some(page) = relations {
        hydrate_anilist_relations(state, anilist_id, page, background).await
    } else {
        false
    };
    let creds_ok = if let Some(page) = credits {
        page.credits.is_empty()
            || crate::lenses::import_evidence_page(state, "anilist", &[], &page.credits, &[])
                .await
                .is_ok()
    } else {
        false
    };

    // Only stamp fresh hydration when all three stages completed cleanly.
    if lookup_ok && rels_ok && creds_ok {
        let _ = state.db.kv_set(&stamp_key, "1").await;
    }

    match state
        .db
        .resolve_work("anilist", "anime", &anilist_id.to_string(), None)
        .await
    {
        Ok(Resolution::Resolved(r)) => Some(r.work_id),
        _ => existing,
    }
}

fn anilist_ref(work: &WorkRef) -> Option<u64> {
    (work.primary.namespace == "anilist")
        .then(|| work.primary.id.parse().ok())
        .flatten()
        .filter(|&id| id != 0)
}

const fn in_chain(kind: RelationKind) -> bool {
    matches!(kind, RelationKind::Sequel | RelationKind::Prequel)
}

/// The prequel/sequel chain beyond what the first page shows. TV seasons are
/// often joined by a special or an OVA (Hajime no Ippo), so every format is
/// followed. Side stories are not: some are long series of their own, whose
/// episodes would then be laid over this show's seasons.
///
/// Each member is asked about once, and only while nothing has listed its own
/// relations yet, so loops end. `false` when AniList couldn't be asked, or the
/// chain is longer than what one call follows.
async fn follow_relation_chain(
    state: &BrainState,
    anilist_id: u64,
    relations: &mut Vec<RelationEvidence>,
    background: bool,
) -> bool {
    let mut asked = HashSet::from([anilist_id]);
    loop {
        let listed: HashSet<_> = relations
            .iter()
            .filter_map(|r| anilist_ref(&r.subject))
            .collect();
        let Some(next) = relations
            .iter()
            .filter(|r| in_chain(r.kind))
            .filter_map(|r| anilist_ref(&r.target))
            .find(|id| !listed.contains(id) && !asked.contains(id))
        else {
            return true;
        };
        if asked.len() > MAX_CHAIN_PAGES {
            return false;
        }
        asked.insert(next);
        let op = velvet_plugins::EvidenceOp::Relations {
            ids: EvidenceIds {
                anilist: Some(next),
                ..Default::default()
            },
            kind: Some(MediaKind::Anime),
        };
        let Some(page) = anilist_hydration_page(state, next, op, background).await else {
            return false;
        };
        relations.extend(page.relations.into_iter().filter(|r| in_chain(r.kind)));
    }
}

/// Follow the chain, batch its missing works, then import the edges. At most
/// three batches of five are requested, each with its own rate-limit slot.
async fn hydrate_anilist_relations(
    state: &BrainState,
    anilist_id: u64,
    page: velvet_plugins::EvidencePage,
    background: bool,
) -> bool {
    let mut relations = page.relations;
    if relations.is_empty() {
        return true;
    }
    let chain_ok = follow_relation_chain(state, anilist_id, &mut relations, background).await;
    let mut seen = HashSet::new();
    relations.retain(|r| {
        let (subject, target) = (&r.subject.primary.id, &r.target.primary.id);
        subject != target && seen.insert(format!("{subject}>{:?}>{target}", r.kind))
    });
    let mut missing: Vec<(bool, u64)> = Vec::new();
    for rel in &relations {
        if let Some(tid) = anilist_ref(&rel.target)
            && tid != anilist_id
            && !missing.iter().any(|&(_, id)| id == tid)
            && !matches!(
                state
                    .db
                    .resolve_work("anilist", "anime", &tid.to_string(), None)
                    .await,
                Ok(Resolution::Resolved(_))
            )
        {
            missing.push((!in_chain(rel.kind), tid));
        }
    }
    // The chain first. Whatever of it doesn't fit is fetched on the next open.
    missing.sort_unstable();
    let whole_chain = missing
        .get(MAX_RELATION_TARGETS)
        .is_none_or(|&(side, _)| side);
    missing.truncate(MAX_RELATION_TARGETS);
    let targets = futures::future::join_all(missing.chunks(5).map(|chunk| {
        let ids: Vec<_> = chunk.iter().map(|(_, id)| id.to_string()).collect();
        let lens = format!("ids:{}", ids.join(":"));
        anilist_hydration_page(
            state,
            anilist_id,
            velvet_plugins::EvidenceOp::ReadLens { lens },
            background,
        )
    }))
    .await;
    let mut targets_ok = true;
    for target in targets {
        targets_ok &= if let Some(target) = target {
            crate::lenses::import_evidence_page(
                state,
                "anilist",
                &target.works,
                &target.credits,
                &[],
            )
            .await
            .is_ok()
        } else {
            false
        };
    }
    let edges_ok = crate::lenses::import_evidence_page(state, "anilist", &[], &[], &relations)
        .await
        .is_ok();
    chain_ok && whole_chain && targets_ok && edges_ok
}

/// Build the dynamic Anime discovery catalog (`GET /api/v1/anime/discovery`).
/// Leaves legacy `GET /api/v1/discovery` (no query string) byte-identical.
/// Returns empty when neither the `anilist` evidence provider nor local anime
/// works exist, so TV clients keep legacy anime categories without empty shells.
pub async fn anime_discovery_catalog(state: &Arc<BrainState>) -> AnimeDiscoveryCatalog {
    let has_anilist = state
        .plugins
        .evidence_provider_ids()
        .iter()
        .any(|id| id == "anilist");
    let probe = LensParams {
        domain: Some(vec!["anime".into()]),
        limit: Some(1),
        ..Default::default()
    };
    let has_local = state
        .db
        .discover_params(&probe, Utc::now())
        .await
        .is_ok_and(|p| !p.items.is_empty());
    if !has_local {
        if !has_anilist {
            // Neither AniList nor local anime works: keep the legacy anime categories.
            return AnimeDiscoveryCatalog {
                categories: Vec::new(),
            };
        }
        // First boot with AniList installed: every lens feed cold-warms on its first
        // page, so the full tab set (Studios included) is live immediately. Warm
        // `On Air` in the background so the first visit is already populated.
        let bg_state = state.clone();
        tokio::spawn(async move {
            let _ = import_anilist_lens(&bg_state, "airing", 1, AIRING_WARM_TTL_SECS).await;
        });
    }
    let (cur_season, cur_year) = current_anime_season();
    let (p1_s, p1_y) = prev_season(cur_season, cur_year);
    let (p2_s, p2_y) = prev_season(p1_s, p1_y);
    let (p3_s, p3_y) = prev_season(p2_s, p2_y);
    let (next_s, next_y) = next_season(cur_season, cur_year);

    let mut cats: Vec<DiscoveryCategory> = vec![
        // This Season (group = "season")
        cat("lens:on_air", "On Air", "season", "anime"),
        cat(
            &format!("lens:season:{cur_year}:{}", season_slug(cur_season)),
            &format!("{} {cur_year}", season_label(cur_season)),
            "season",
            "anime",
        ),
        cat(
            &format!("lens:season:{p1_y}:{}", season_slug(p1_s)),
            &format!("{} {p1_y}", season_label(p1_s)),
            "season",
            "anime",
        ),
        cat(
            &format!("lens:season:{p2_y}:{}", season_slug(p2_s)),
            &format!("{} {p2_y}", season_label(p2_s)),
            "season",
            "anime",
        ),
        cat(
            &format!("lens:season:{p3_y}:{}", season_slug(p3_s)),
            &format!("{} {p3_y}", season_label(p3_s)),
            "season",
            "anime",
        ),
        cat(
            &format!("lens:season:{next_y}:{}", season_slug(next_s)),
            &format!("Coming in {}", season_label(next_s)),
            "season",
            "anime",
        ),
        // Real Anime Genres & Demographics (group = "genre")
        cat("lens:tag:shounen", "Sh\u{014d}nen", "genre", "anime"),
        cat("lens:tag:seinen", "Seinen", "genre", "anime"),
        cat("lens:tag:shoujo", "Sh\u{014d}jo", "genre", "anime"),
        cat("lens:tag:isekai", "Isekai", "genre", "anime"),
        cat("lens:tag:mecha", "Mecha", "genre", "anime"),
        cat("lens:tag:slice-of-life", "Slice of Life", "genre", "anime"),
        cat("lens:tag:sports", "Sports", "genre", "anime"),
        cat("lens:tag:romance", "Romance", "genre", "anime"),
        cat("lens:tag:psychological", "Psychological", "genre", "anime"),
        cat("lens:tag:music", "Music", "genre", "anime"),
    ];

    // Studios (group = "studio"): imported `produced_by` edges merged with the
    // flagship roster, so the tab exists on first boot (each studio warms on tap).
    let discovered = state.db.top_anime_studios(12).await.unwrap_or_default();
    for (entity_id, name) in merge_studio_roster(&discovered) {
        cats.push(cat(
            &format!("lens:studio:{entity_id}"),
            &name,
            "studio",
            "anime",
        ));
    }

    // Lists (group = "list")
    cats.extend([
        cat("lens:films", "Films", "list", "anime"),
        cat("lens:ova", "OVAs & Specials", "list", "anime"),
        cat("lens:short_runs", "Short Runs", "list", "anime"),
        cat("trending_anime", "Trending", "list", "anime"),
        cat("popular_anime", "All-Time Popular", "list", "anime"),
    ]);

    AnimeDiscoveryCatalog { categories: cats }
}

fn cat(id: &str, label: &str, group: &str, section: &str) -> DiscoveryCategory {
    DiscoveryCategory {
        id: id.into(),
        label: label.into(),
        group: group.into(),
        section: section.into(),
    }
}

/// Translate a `lens:*` feed key into `(title, LensParams, optional AniList warm lens)`.
fn resolve_lens_feed(feed: &str) -> Option<(String, LensParams, Option<String>)> {
    let spec = feed.strip_prefix("lens:")?;
    if spec == "on_air" {
        return Some((
            "On Air".into(),
            LensParams {
                preset: Some(LensPreset::CurrentlyAiring.as_str().into()),
                limit: Some(24),
                ..Default::default()
            },
            Some("airing".into()),
        ));
    }
    if spec == "films" {
        return Some((
            "Films".into(),
            LensParams {
                preset: Some(LensPreset::AnimeFilms.as_str().into()),
                limit: Some(24),
                ..Default::default()
            },
            Some("films".into()),
        ));
    }
    if spec == "ova" {
        return Some((
            "OVAs & Specials".into(),
            LensParams {
                preset: Some(LensPreset::AnimeOvaOna.as_str().into()),
                limit: Some(24),
                ..Default::default()
            },
            Some("ova".into()),
        ));
    }
    if spec == "short_runs" {
        return Some((
            "Short Runs".into(),
            LensParams {
                domain: Some(vec!["anime".into()]),
                formats: Some(vec!["cour".into()]),
                airing_status: Some("finished".into()),
                max_episodes: Some(13),
                sort: Some(LensSort::YearDesc.as_str().into()),
                limit: Some(24),
                ..Default::default()
            },
            Some("popular".into()),
        ));
    }
    if let Some(rest) = spec.strip_prefix("season:") {
        let (year_str, season_str) = rest.split_once(':')?;
        let year = year_str.parse::<u16>().ok()?;
        let season = AnimeSeason::parse(season_str)?;
        return Some((
            format!("{} {year}", season_label(season)),
            LensParams {
                preset: Some(LensPreset::SeasonalAnime.as_str().into()),
                season: Some(season.as_str().into()),
                season_year: Some(i64::from(year)),
                limit: Some(24),
                ..Default::default()
            },
            Some(format!("seasonal:{year}:{}", season_slug(season))),
        ));
    }
    if let Some(slug) = spec.strip_prefix("tag:") {
        let slug = slug.trim().to_ascii_lowercase();
        if slug.is_empty() || slug.len() > 64 {
            return None;
        }
        let warm = match slug.as_str() {
            "action" | "adventure" | "comedy" | "drama" | "fantasy" | "horror" | "mecha"
            | "music" | "mystery" | "psychological" | "romance" | "sci-fi" | "slice-of-life"
            | "sports" | "supernatural" | "thriller" => {
                format!("genre:{slug}")
            }
            _ => format!("tag:{slug}"),
        };
        let label = match slug.as_str() {
            "shounen" => "Sh\u{014d}nen".to_string(),
            "shoujo" => "Sh\u{014d}jo".to_string(),
            "slice-of-life" => "Slice of Life".to_string(),
            "sci-fi" => "Sci-Fi".to_string(),
            other => {
                let mut chars = other.chars();
                match chars.next() {
                    Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
                    None => other.to_string(),
                }
            }
        };
        return Some((
            label,
            LensParams {
                domain: Some(vec!["anime".into()]),
                tags_any: Some(vec![slug]),
                min_tag_rank: Some(60),
                sort: Some(LensSort::Relevance.as_str().into()),
                limit: Some(24),
                ..Default::default()
            },
            Some(warm),
        ));
    }
    if let Some(studio_id) = spec.strip_prefix("studio:") {
        let studio_id = studio_id.trim();
        if studio_id.is_empty() || studio_id.len() > 256 {
            return None;
        }
        // AniList studios warm their works on demand (`studio:<id>` lens), creating
        // the `produced_by` edges this local query reads.
        let warm = anilist_studio_id(studio_id).map(|id| format!("studio:{id}"));
        let title = flagship_studio_name(studio_id)
            .unwrap_or("Studio")
            .to_string();
        return Some((
            title,
            LensParams {
                domain: Some(vec!["anime".into()]),
                studio_id: Some(studio_id.to_string()),
                sort: Some(LensSort::YearDesc.as_str().into()),
                limit: Some(24),
                ..Default::default()
            },
            warm,
        ));
    }
    None
}

/// External ids of one work.
struct WorkExternalIds {
    anilist: Option<u64>,
    /// Card-facing TMDb id: a confirmed whole-work alias only. Crosswalk links
    /// stay internal: a cour-relative unit is not TMDb episode numbering, so
    /// exposing the show id would make stream resolve scrape the wrong episode.
    tmdb: Option<u64>,
    imdb: Option<String>,
    /// Any confirmed TMDb TV link, crosswalk spans included (art + episodes).
    tmdb_link: Option<u64>,
}

async fn work_external_ids(state: &BrainState, work_id: i64) -> WorkExternalIds {
    let aliases = state
        .db
        .get_aliases_for_work(work_id)
        .await
        .unwrap_or_default();
    let anilist = aliases
        .iter()
        .find(|a| a.namespace == "anilist" && a.state == AliasState::Confirmed)
        .and_then(|a| a.external_id.parse::<u64>().ok());
    let tmdb = aliases
        .iter()
        .find(|a| {
            a.namespace == "tmdb"
                && a.state == AliasState::Confirmed
                && a.span.is_none()
                && a.provenance != crate::anime_crosswalk::CROSSWALK_PROVENANCE
        })
        .and_then(|a| a.external_id.parse::<u64>().ok());
    let tmdb_link = aliases
        .iter()
        .filter(|a| {
            a.namespace == "tmdb" && a.entity_kind == "tv" && a.state == AliasState::Confirmed
        })
        .min_by_key(|a| (a.span.is_some(), a.alias_id))
        .and_then(|a| a.external_id.parse::<u64>().ok())
        .or(tmdb);
    let imdb = aliases
        .iter()
        .find(|a| a.namespace == "imdb" && a.state == AliasState::Confirmed && a.span.is_none())
        .map(|a| a.external_id.clone());
    WorkExternalIds {
        anilist,
        tmdb,
        imdb,
        tmdb_link,
    }
}

pub(crate) async fn work_imdb_id(state: &BrainState, work_id: i64) -> Option<String> {
    work_external_ids(state, work_id).await.imdb
}

/// Anime scores belong to each individual work, even when several cours
/// share one TMDb show. Franchise and non-title graph nodes have no score.
pub(crate) async fn display_rating(
    db: &velvet_db::VelvetDb,
    work: &WorkRecord,
) -> (Option<f32>, Option<velvet_proto::RatingSource>) {
    use velvet_proto::{RatingSource, WorkDomain};
    if matches!(work.entity_kind, EntityKind::Franchise) {
        return (None, None);
    }
    let (key, source) = match work.domain {
        WorkDomain::Anime => ("anilist", RatingSource::Anilist),
        WorkDomain::Movie | WorkDomain::Tv | WorkDomain::Wrestling => ("tmdb", RatingSource::Tmdb),
    };
    let rating = db
        .work_rating(work.work_id, key)
        .await
        .ok()
        .flatten()
        .map(|score| f32::from(score) / 10.0);
    (rating, Some(source))
}

/// TV card for one native work (Continue Watching / History hydration and
/// lens feeds share it): Latin-safe title, AniList art (textless cover →
/// `poster_has_title: false`), airing metadata and `work_id`. `media_id`
/// overrides the card id (e.g. the `al:<id>` a progress row was saved under).
pub(crate) async fn work_to_media_item(
    state: &BrainState,
    work: &WorkRecord,
    media_id: Option<String>,
) -> MediaItem {
    let ext = work_external_ids(state, work.work_id).await;
    let id = media_id
        .or_else(|| ext.anilist.map(|al| format!("al:{al}")))
        .unwrap_or_else(|| format!("work:{}", work.work_id));
    let kind = if work.entity_kind == EntityKind::Movie {
        MediaKind::Movie
    } else if work.domain == velvet_proto::WorkDomain::Anime {
        MediaKind::Anime
    } else {
        MediaKind::Series
    };
    let sched = state.db.work_schedule(work.work_id).await.ok().flatten();
    let tags = state
        .db
        .work_tags(work.work_id, false)
        .await
        .unwrap_or_default();
    let backdrop = work
        .backdrop_url
        .clone()
        .or_else(|| work.poster_url.clone());
    let (rating, rating_source) = display_rating(&state.db, work).await;
    MediaItem {
        id,
        ids: ExternalIds {
            tmdb: ext.tmdb,
            imdb: ext.imdb,
            trakt: None,
        },
        kind,
        title: latin_display_title(state, work).await,
        year: work.year,
        premiered: None,
        overview: work.overview.clone().unwrap_or_default(),
        rating,
        rating_source,
        mdblist_score: None,
        runtime_mins: work.runtime_mins,
        certification: None,
        director: None,
        genres: tags.into_iter().take(6).map(|t| t.tag_name).collect(),
        poster_path: work.poster_url.clone(),
        landscape_path: backdrop.clone(),
        backdrop_path: backdrop,
        clearlogo_path: None,
        trailer_youtube_key: None,
        original_language: work.original_lang.clone().or_else(|| Some("ja".into())),
        palette: AdaptivePalette::default(),
        progress: None,
        up_next: None,
        work_id: Some(work.work_id),
        airing: Some(AnimeAiringInfo {
            next_episode: sched.as_ref().and_then(|s| s.next_episode),
            next_airing_at: sched
                .as_ref()
                .and_then(|s| s.next_airing_at)
                .and_then(|t| u64::try_from(t).ok()),
            episode_count: work.episode_count,
            status: work.status,
            season: sched.as_ref().and_then(|s| s.season),
            season_year: sched.as_ref().and_then(|s| s.season_year),
        }),
        // Raw AniList `coverImage` key art is usually textless.
        poster_has_title: work.poster_url.is_none(),
        // A raw AniList banner / cover becomes a composed 16:9 backdrop.
        backdrop_is_composed: work.backdrop_url.is_some() || work.poster_url.is_some(),
        connections: Vec::new(),
        run: None,
        print_ready: None,
        owned: None,
        ended: None,
        saved: false,
        watched: false,
    }
}

/// Hydrate a native `al:<id>` / `work:<id>` Continue Watching or History
/// title from the works graph (cold-hydrating AniList), prefer linked TMDb
/// art, materialize artwork and store it under the progress row's own id.
/// Never touches TMDb with an AniList id.
pub(crate) async fn hydrate_native_media_item(
    state: &BrainState,
    media_id: &str,
) -> Option<MediaItem> {
    let work_id = if let Some(al) = crate::parse_anilist_id(media_id) {
        hydrate_anilist_work(state, al).await?
    } else {
        crate::parse_work_id(media_id)?
    };
    let work = state.db.get_work(work_id).await.ok().flatten()?;
    let mut item = work_to_media_item(state, &work, Some(media_id.to_string())).await;
    if let Some(tmdb) = work_external_ids(state, work_id).await.tmdb_link
        && let Some(art) = crate::anime_enrich::tmdb_art(state, tmdb).await
    {
        crate::anime_enrich::apply_tmdb_art(&mut item, &art);
    }
    let item = state.materialize_catalog_items(vec![item]).await.pop()?;
    if let Err(err) = state.db.upsert_catalog_item(&item).await {
        tracing::debug!(media_id, error = %err, "native catalog upsert failed");
    }
    Some(item)
}

/// Lens card plus the linked TMDb show whose art isn't cached yet (warmed in
/// the background so the next load is rich).
async fn lens_item_to_media_item(state: &BrainState, item: &LensItem) -> (MediaItem, LensWarm) {
    let ext = work_external_ids(state, item.work_id).await;

    let id = item
        .media_id
        .clone()
        .or_else(|| ext.anilist.map(|al| format!("al:{al}")))
        .unwrap_or_else(|| format!("work:{}", item.work_id));

    // Anime films MUST map to MediaKind::Movie so TV plays them as films rather than TV series.
    let kind = if item.kind == EntityKind::Movie {
        MediaKind::Movie
    } else if item.domain == velvet_proto::WorkDomain::Anime {
        MediaKind::Anime
    } else {
        MediaKind::Series
    };

    let work_rec = state.db.get_work(item.work_id).await.ok().flatten();
    let title = match &work_rec {
        Some(w) => latin_display_title(state, w).await,
        None => item.title.clone(),
    };
    let overview = work_rec
        .as_ref()
        .and_then(|w| w.overview.clone())
        .unwrap_or_default();
    let backdrop = item
        .backdrop_url
        .clone()
        .or_else(|| item.poster_url.clone());

    let airing = Some(AnimeAiringInfo {
        next_episode: item.next_episode,
        next_airing_at: item.next_airing_at.and_then(|t| u64::try_from(t).ok()),
        episode_count: item.episode_count,
        status: item.status,
        season: item.season,
        season_year: item.season_year,
    });

    let (rating, rating_source) = match &work_rec {
        Some(work) => display_rating(&state.db, work).await,
        None => (None, None),
    };
    let mut media = MediaItem {
        id,
        ids: ExternalIds {
            tmdb: ext.tmdb,
            imdb: ext.imdb,
            trakt: None,
        },
        kind,
        title,
        year: item.year,
        premiered: None,
        overview,
        rating,
        rating_source,
        mdblist_score: None,
        runtime_mins: item.runtime_mins,
        certification: None,
        director: None,
        genres: item.tags.iter().map(|t| t.name.clone()).collect(),
        poster_path: item.poster_url.clone(),
        landscape_path: backdrop.clone(),
        backdrop_path: backdrop,
        clearlogo_path: None,
        trailer_youtube_key: None,
        original_language: Some("ja".into()),
        palette: AdaptivePalette::default(),
        progress: None,
        up_next: None,
        work_id: Some(item.work_id),
        airing,
        // Raw AniList `coverImage` key art is usually textless.
        poster_has_title: item.poster_url.is_none(),
        // A raw AniList banner / cover becomes a composed 16:9 backdrop.
        backdrop_is_composed: item.backdrop_url.is_some() || item.poster_url.is_some(),
        connections: Vec::new(),
        run: None,
        print_ready: None,
        owned: None,
        ended: None,
        saved: false,
        watched: false,
    };
    let mut warm = LensWarm::default();
    match ext.tmdb_link {
        Some(tmdb) => match crate::anime_enrich::cached_tmdb_art(state, tmdb).await {
            Some(art) => crate::anime_enrich::apply_tmdb_art(&mut media, &art),
            None => warm.art = Some(tmdb),
        },
        None if item.kind != EntityKind::Movie => warm.reverse_link = Some(item.work_id),
        None => {}
    }
    (media, warm)
}

/// Background work a lens card asks for: TMDb art for a linked show, or a
/// first AniList → TMDb link for a work without one.
#[derive(Debug, Default)]
struct LensWarm {
    art: Option<u64>,
    reverse_link: Option<i64>,
}

/// Execute a `lens:*` discovery feed page (`GET /api/v1/feed/lens:...`),
/// warming the local Turso works graph from AniList on cold miss and
/// materializing artwork + palettes for the TV.
pub async fn fetch_lens_feed(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
) -> Result<FeedPageResponse> {
    let page = page.max(1);
    let (title, mut params, warm_lens) =
        resolve_lens_feed(feed).ok_or_else(|| anyhow!("unknown lens feed '{feed}'"))?;

    if page > 5 {
        return Ok(FeedPageResponse {
            feed: feed.to_string(),
            title,
            section: "anime".into(),
            page,
            has_more: false,
            total_results: None,
            items: Vec::new(),
        });
    }

    let mut result = state.db.discover_params(&params, Utc::now()).await?;
    if page == 1
        && let Some(ref al_lens) = warm_lens
    {
        let ttl = if al_lens == "airing" {
            AIRING_WARM_TTL_SECS
        } else {
            LENS_WARM_TTL_SECS
        };
        if result.items.is_empty() {
            let has_anilist = state
                .plugins
                .evidence_provider_ids()
                .iter()
                .any(|id| id == "anilist");
            if has_anilist {
                let _ = import_anilist_lens_inner(state, al_lens, 1, ttl).await;
                // Always re-read once after cold warm attempt (even if a concurrent warm just
                // stamped the KV key before we entered `import_anilist_lens_inner`).
                result = state.db.discover_params(&params, Utc::now()).await?;
            }
        } else {
            // Non-blocking TTL-gated background refresh so `On Air` / seasonal feeds stay fresh.
            let stamp_key = format!("anime:lens_warm:{al_lens}");
            let is_fresh = state
                .db
                .kv_get_with_updated_at(&stamp_key)
                .await
                .ok()
                .flatten()
                .is_some_and(|(_, ts)| velvet_db::is_fresh(ts, Utc::now(), ttl));
            if !is_fresh {
                let bg_state = state.clone();
                let bg_lens = al_lens.clone();
                tokio::spawn(async move {
                    let _ = import_anilist_lens(&bg_state, &bg_lens, 1, ttl).await;
                });
            }
        }
    }

    // Walk cursor forward for pages 2..=5.
    for _ in 1..page {
        let Some(cursor) = result.next_cursor.clone() else {
            result.items.clear();
            result.has_more = false;
            break;
        };
        params.cursor = Some(cursor);
        result = state.db.discover_params(&params, Utc::now()).await?;
    }
    if page >= 5 {
        result.has_more = false;
    }

    let mut raw_items = Vec::with_capacity(result.items.len());
    let mut warm_art = Vec::new();
    let mut warm_links = Vec::new();
    for li in &result.items {
        let (item, warm) = lens_item_to_media_item(state, li).await;
        raw_items.push(item);
        warm_art.extend(warm.art);
        warm_links.extend(warm.reverse_link);
    }
    crate::anime_enrich::spawn_tmdb_art_warm(state, warm_art);
    crate::anime_crosswalk::spawn_reverse_link_warm(state, warm_links);
    let items = state.materialize_catalog_items(raw_items).await;
    // Persist the page's cards so Continue Watching / History / detail have
    // instant local metadata the moment one of them is opened or played.
    let mut items = match state.db.upsert_catalog_items(&items).await {
        Ok(merged) if merged.len() == items.len() => merged,
        _ => items,
    };
    for item in &mut items {
        item.progress = None;
    }
    let _ = state.db.attach_latest_progress(&mut items).await;
    crate::series::stamp_title_watched(state, &mut items);
    let title = match feed.strip_prefix("lens:studio:") {
        Some(entity) if flagship_studio_name(entity).is_none() => state
            .db
            .studio_name(entity)
            .await
            .ok()
            .flatten()
            .filter(|n| is_latin_atlas_safe(n))
            .unwrap_or(title),
        _ => title,
    };

    Ok(FeedPageResponse {
        feed: feed.to_string(),
        title,
        section: "anime".into(),
        page,
        has_more: result.has_more,
        total_results: None,
        items,
    })
}

/// Resolve a `media_id` (`work:<id>`, `al:<id>`, or legacy `anime:<tmdb>`/`series:<tmdb>`)
/// to its canonical Foundation 1 `work_id`, cold-hydrating via AniList for `al:<id>`.
/// TMDb shows land on the AniList Franchise Spine through the crosswalk (on
/// the cour holding the newest legacy progress); with no AniList match this
/// errors (`404`) and the TV falls back to the legacy TMDb series view.
pub async fn resolve_media_to_work_id(state: &Arc<BrainState>, media_id: &str) -> Result<i64> {
    let resolved = crate::imdb::resolve_media_id(state, media_id).await;
    let media_id = resolved.as_deref().unwrap_or(media_id);
    if let Some(wid) = crate::parse_work_id(media_id) {
        if state.db.get_work(wid).await?.is_some() {
            return Ok(wid);
        }
        return Err(anyhow!("work {wid} not found"));
    }
    if let Some(al_id) = crate::parse_anilist_id(media_id) {
        if let Some(wid) = hydrate_anilist_work(state, al_id).await {
            return Ok(wid);
        }
        return Err(anyhow!("anilist work {al_id} could not be resolved"));
    }
    if let Some(tmdb_id) = crate::parse_tmdb_id(media_id) {
        if media_id.starts_with("movie:") {
            if let Resolution::Resolved(r) = state
                .db
                .resolve_work("tmdb", "movie", &tmdb_id.to_string(), None)
                .await?
            {
                return Ok(r.work_id);
            }
        } else if let Some(wid) = crate::anime_crosswalk::resolve_tmdb_anime(state, tmdb_id).await {
            return Ok(wid);
        }
    }
    Err(anyhow!("no canonical work mapped for '{media_id}'"))
}

fn work_pref_key(root_work_id: i64) -> String {
    format!("anime:pref:work:{root_work_id}")
}

/// A work id alone is not proof of anime. TMDb films and live action shows
/// also have work ids. Use the local spine even with all scrapers disabled.
pub(crate) async fn inherited_audio_mode(
    state: &BrainState,
    kind: velvet_proto::MediaKind,
    media_id: &str,
    work_id: Option<i64>,
) -> (Option<i64>, Option<String>) {
    if kind != velvet_proto::MediaKind::Anime {
        return (None, None);
    }
    let work = match work_id {
        Some(id) => Some(id),
        None => state
            .db
            .resolve_legacy_media_id(media_id)
            .await
            .ok()
            .flatten(),
    };
    if let Some(id) = work {
        let root = state
            .db
            .franchise_spine(id)
            .await
            .ok()
            .and_then(|sp| sp.entries.first().map(|e| e.work.work_id))
            .unwrap_or(id);
        return (Some(root), get_work_audio_mode_opt(state, root).await);
    }
    let mode = state
        .db
        .stored_profile(&viewer::current())
        .await
        .ok()
        .flatten()
        .and_then(|p| normalize_audio_mode(&p.profile.audio_mode).map(str::to_owned));
    (None, mode)
}

pub async fn get_work_audio_mode_opt(state: &BrainState, root_work_id: i64) -> Option<String> {
    let id = viewer::current();
    let key = velvet_db::profiles::viewer_key(&id, &work_pref_key(root_work_id));
    let mode = state
        .db
        .kv_get(&key)
        .await
        .ok()
        .flatten()
        .and_then(|v| normalize_audio_mode(&v).map(str::to_string));
    if mode.is_some() || (id != velvet_proto::profiles::EVERYONE && !id.starts_with("profile:")) {
        return mode;
    }
    let profile = state.db.stored_profile(&id).await.ok().flatten()?.profile;
    normalize_audio_mode(&profile.audio_mode).map(str::to_string)
}

pub async fn get_work_audio_mode(state: &BrainState, root_work_id: i64) -> String {
    get_work_audio_mode_opt(state, root_work_id)
        .await
        .unwrap_or_else(|| "sub".to_string())
}

pub async fn set_work_audio_mode(
    state: &BrainState,
    work_id: i64,
    raw_mode: &str,
) -> Result<WorkPrefsResponse> {
    let mode = normalize_audio_mode(raw_mode).ok_or_else(|| {
        anyhow!("invalid audio_mode '{raw_mode}'; expected original|sub|dub|dual")
    })?;
    let spine = state.db.franchise_spine(work_id).await?;
    let root_id = spine
        .entries
        .first()
        .map(|e| e.work.work_id)
        .unwrap_or(work_id);
    state
        .db
        .set_viewer_preference(&work_pref_key(root_id), mode)
        .await?;
    state.prefetch.clear_inherited_audio();
    state.hub.profiles_changed();
    state.refresh_radar(Some(&viewer::current())).await;
    Ok(WorkPrefsResponse {
        work_id,
        audio_mode: mode.to_string(),
    })
}

fn max_aired_episode(work: &WorkRecord, schedule: Option<&WorkSchedule>) -> Option<u32> {
    if work.status == Some(WorkStatus::Upcoming) {
        return Some(0);
    }
    if work.status == Some(WorkStatus::Releasing)
        && let Some(next_ep) = schedule.and_then(|s| s.next_episode)
        && next_ep >= 1
    {
        return Some(next_ep.saturating_sub(1));
    }
    work.episode_count
}

pub(crate) fn regular_unit_count(work: &WorkRecord, schedule: Option<&WorkSchedule>) -> u32 {
    work.episode_count
        .or_else(|| schedule.and_then(|s| s.next_episode))
        .unwrap_or(12)
        .clamp(1, 5000)
}

/// The furthest unit known without looking at any file. An airing work can have
/// no count and no next date: then TMDb's seasons say how far a long one goes.
/// That only matters to somebody who watched a number that high.
async fn furthest_unit(
    state: &BrainState,
    work: &WorkRecord,
    receipts: &[velvet_proto::WatchReceipt],
) -> u32 {
    let schedule = state.db.work_schedule(work.work_id).await.ok().flatten();
    let scheduled = regular_unit_count(work, schedule.as_ref());
    let known = work.episode_count.is_some() || schedule.is_some_and(|s| s.next_episode.is_some());
    let past = |r: &velvet_proto::WatchReceipt| {
        r.unit_end
            .is_some_and(|end| !anime_numbering::is_regular(end, scheduled))
    };
    if known || !receipts.iter().any(past) {
        return scheduled;
    }
    let mut furthest = scheduled;
    for link in crate::anime_crosswalk::tmdb_links_for_work(state, work.work_id).await {
        let seasons = crate::anime_crosswalk::regular_seasons(state, link.tmdb).await;
        for span in &link.spans {
            let season = span.and_then(|s| s.season).unwrap_or(1);
            let count = seasons.iter().find(|(s, _)| *s == season).map(|(_, n)| *n);
            let end = span.and_then(|s| s.ep_end).or(count);
            if let Some(end) = end.and_then(|n| u16::try_from(n).ok())
                && let Some(unit) = crate::anime_crosswalk::span_unit(span.as_ref(), season, end)
            {
                furthest = furthest.max(unit);
            }
        }
    }
    furthest
}

/// How a page shows the Season 0 episodes of a work's show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SpecialsView {
    /// In viewing order, between the regular episodes.
    pub inline: bool,
    /// The client lists them on their own (`scope=specials`). Only those an
    /// `.nfo` places stay between the regular episodes, as on series pages.
    pub split: bool,
}

struct LocalSpecial {
    /// The regular unit it comes before. Past the last one, it closes the list.
    before: u32,
    /// An `.nfo` puts it there. Everything else is at the end.
    placed: bool,
    /// An `.nfo` describes or places it. A stray S00 number in a filename is
    /// owned, but adds nothing to the full catalog.
    described: bool,
    item: WorkUnitItem,
}

/// A file no unit of the work is known to be, under its own number.
struct ExtraUnit {
    /// `S02E05`, as the file is numbered.
    label: String,
    server: Option<velvet_db::adapters::AdapterItem>,
}

/// Provider units keep their work-relative numbers. A special keeps its
/// canonical S00 number in the separate UnitKind::Special namespace.
/// Only the page offset counts both kinds.
#[derive(Default)]
struct LocalWorkUnits {
    /// Regular units and extras.
    owned: BTreeSet<u32>,
    copies: HashMap<u32, Vec<(velvet_db::local::LocalFile, velvet_db::local::LocalUnit)>>,
    extras: std::collections::BTreeMap<u32, ExtraUnit>,
    specials: Vec<LocalSpecial>,
    /// Regular units, when this viewer owns more than the schedule has.
    regular: u32,
    /// The last unit of a finished work.
    last: Option<u32>,
    /// The furthest unit known to be a regular one, in any library.
    furthest: u32,
    /// Specials this work lists, before a page leaves any out.
    hosted: usize,
    /// The page lists owned units only.
    restrict: bool,
}

impl LocalWorkUnits {
    async fn load(
        state: &Arc<BrainState>,
        work: &WorkRecord,
        receipts: &[velvet_proto::WatchReceipt],
    ) -> Result<Self> {
        let mut local = Self::default();
        if work.entity_kind != EntityKind::Movie {
            // Receipts of files outlive them, and the libraries too.
            local.last = anime_numbering::last_unit(work);
            local.furthest = furthest_unit(state, work, receipts).await;
        }
        if !state.has_local_libraries() && !state.adapters.has_enabled_adapters() {
            return Ok(local);
        }
        let ext = work_external_ids(state, work.work_id).await;
        if work.entity_kind == EntityKind::Movie {
            let profile = state
                .content_profile()
                .await
                .map_err(|_| anyhow!("content profile unavailable"))?;
            // The same coordinates and agreement checks as playback. A TV
            // alias shares TMDb's number space but never names a film.
            let mut film = crate::local::OwnedLookup::default();
            film.work_id = Some(work.work_id);
            film.imdb_id = ext.imdb;
            film.tmdb_id = state
                .db
                .get_aliases_for_work(work.work_id)
                .await?
                .into_iter()
                .find(|a| {
                    a.namespace == "tmdb"
                        && a.entity_kind == "movie"
                        && a.state == AliasState::Confirmed
                })
                .and_then(|a| a.external_id.parse().ok());
            let files = film.local_files(state, MediaKind::Movie).await?;
            let servers = film.adapter_rows(state, MediaKind::Movie).await?;
            let online = state.adapters.available_inventory(&state.db).await?;
            if files
                .iter()
                .any(|f| crate::parental::local_library_allowed(&profile, &f.library_id))
                || servers.iter().any(|r| {
                    online.contains_key(&r.item.adapter_id)
                        && crate::parental::adapter_library_allowed(
                            &profile,
                            &r.item.adapter_id,
                            &r.item.library_keys,
                        )
                })
            {
                local.owned.insert(1);
            }
            return Ok(local);
        }
        let numbering = WorkNumbering::load(state, work).await?;
        local.regular = numbering.scheduled();
        local.furthest = local.furthest.max(numbering.regular());
        let shows: Vec<Option<&ShowLink>> = match numbering.links().collect::<Vec<_>>() {
            links if links.is_empty() => vec![None],
            links => links.into_iter().map(Some).collect(),
        };
        // Each show has an IMDb id of its own. A work's can only rule out
        // copies of another show when there is just one.
        let imdb = is_main_cour(work.entity_kind)
            .then_some(ext.imdb.as_deref())
            .flatten();
        let mut seen = HashSet::new();
        for (index, link) in shows.iter().enumerate() {
            let tmdb = link.map(|link| link.tmdb);
            let rows = crate::series::EpisodeRows::load(
                state,
                tmdb,
                imdb.filter(|_| shows.len() == 1),
                Some(work.work_id),
                None,
            )
            .await?;
            // A copy without a show of its own is counted once.
            let mut fresh = |id: &str, tmdb: Option<i64>, season: i64, episode: i64| {
                (index == 0 || tmdb.is_some()) && seen.insert((id.to_owned(), season, episode))
            };
            let mut specials = Vec::new();
            for (file, unit) in rows.local {
                if !fresh(&file.file_id, file.tmdb_id, unit.season, unit.episode) {
                    continue;
                }
                if unit.season == 0 {
                    specials.push((file, unit));
                    continue;
                }
                let copy = Indexed::local(&file, &unit);
                if let Some(number) = local.add(numbering.place(&copy), &copy, None) {
                    local.copies.entry(number).or_default().push((file, unit));
                }
            }
            let mut server_specials = std::collections::BTreeMap::new();
            for (item, unit) in rows.adapters {
                if !fresh(&item.item_uid, item.tmdb_id, unit.season, unit.episode) {
                    continue;
                }
                if unit.season == 0
                    && let Ok(n @ 1..) = u16::try_from(unit.episode)
                {
                    server_specials.entry(n).or_insert(item);
                } else if unit.season > 0 {
                    let copy = Indexed::server(&item, &unit);
                    local.add(numbering.place(&copy), &copy, Some(item));
                }
            }
            if let Some(link) = link {
                local
                    .add_specials(
                        state,
                        (work, receipts),
                        &numbering,
                        link,
                        &specials,
                        server_specials,
                    )
                    .await?;
            }
        }
        // The numbering knows every library, and this viewer may not.
        for special in &mut local.specials {
            special.before = special.before.min(local.regular + 1);
        }
        local.specials.sort_by_key(|s| (s.before, s.item.unit));
        local.hosted = local.specials.len();
        Ok(local)
    }

    /// The unit number a copy is owned under, if this work lists it.
    fn add(
        &mut self,
        place: Place,
        copy: &Indexed,
        server: Option<velvet_db::adapters::AdapterItem>,
    ) -> Option<u32> {
        let number = match place {
            Place::Unit(number) => {
                self.regular = self.regular.max(number);
                number
            }
            Place::Extra(number) => {
                let extra = self.extras.entry(number).or_insert_with(|| ExtraUnit {
                    label: copy.label(),
                    server: None,
                });
                if extra.server.is_none() {
                    extra.server = server;
                }
                number
            }
            Place::Elsewhere => return None,
        };
        self.owned.insert(number);
        Some(number)
    }

    /// The Season 0 episodes of one linked show that belong on this work.
    async fn add_specials(
        &mut self,
        state: &Arc<BrainState>,
        (work, receipts): (&WorkRecord, &[velvet_proto::WatchReceipt]),
        numbering: &WorkNumbering,
        link: &ShowLink,
        rows: &[(velvet_db::local::LocalFile, velvet_db::local::LocalUnit)],
        servers: std::collections::BTreeMap<u16, velvet_db::adapters::AdapterItem>,
    ) -> Result<()> {
        if rows.is_empty() && servers.is_empty() {
            return Ok(());
        }
        let described: HashSet<_> = rows
            .iter()
            .filter(|(_, unit)| unit.has_nfo() || unit.placement().is_some())
            .map(|(_, unit)| unit.episode)
            .collect();
        let progress =
            crate::series::series_progress(state, link.tmdb, Some(MediaKind::Anime)).await?;
        let mut by_episode = crate::series::build_progress_map(&progress);
        let mut specials: Vec<_> = servers
            .into_iter()
            .map(|(n, item)| {
                crate::series::adapter_episode(&item, 0, n, by_episode.remove(&(0, n)))
            })
            .collect();
        crate::local::overlay::merge_episodes(
            state,
            &mut specials,
            rows,
            0,
            &mut by_episode,
            |_| true,
        );
        let media_id = format!("work:{}", work.work_id);
        for ep in specials {
            // Playback asks the same, and plays what is listed here only.
            let Some(at) = numbering.special(link.tmdb, ep.episode) else {
                continue;
            };
            self.specials.push(LocalSpecial {
                before: at.before,
                placed: at.placed,
                described: described.contains(&i64::from(ep.episode)),
                item: WorkUnitItem {
                    work_id: work.work_id,
                    unit_kind: UnitKind::Special,
                    unit: at.unit,
                    title: ep.title,
                    overview: ep.overview,
                    air_date: ep.air_date,
                    runtime_mins: ep.runtime_mins,
                    rating: ep.rating,
                    still_path: ep.still_path,
                    is_aired: true,
                    progress: episode_progress(work, &media_id, receipts, 0, at.unit, ep.progress),
                },
            });
        }
        Ok(())
    }

    /// Whether a number is one of the work's own, and not a file's that no unit
    /// is known to be. Those are no part of its count or order, not even once
    /// their file is gone.
    fn is_regular(&self, unit: u32) -> bool {
        !self.extras.contains_key(&unit)
            && self.last.is_none_or(|last| unit <= last)
            && anime_numbering::is_regular(unit, self.furthest)
    }

    fn has_owned(&self) -> bool {
        !self.owned.is_empty() || self.hosted > 0
    }

    /// Leave out the specials this page doesn't list among the episodes.
    fn prepare(&mut self, restrict: bool, view: SpecialsView) {
        self.restrict = restrict;
        if view.split {
            self.specials.retain(|s| view.inline && s.placed);
        } else if !view.inline && (!restrict || !self.owned.is_empty()) {
            self.specials.clear();
        }
        if !restrict {
            self.specials.retain(|s| s.described);
        }
    }

    /// Each special with its offset in the list, counting from 1. The episode
    /// and special identities never change, only how many come before.
    fn offsets(&self) -> Vec<u32> {
        let place = |(index, special): (usize, &LocalSpecial)| {
            let regular = if self.restrict {
                self.owned.range(..special.before).count() as u32
            } else {
                special.before - 1
            };
            regular + index as u32 + 1
        };
        self.specials.iter().enumerate().map(place).collect()
    }

    fn regular_from(&self, from: u32) -> u32 {
        let from = from.max(1);
        from - self.offsets().partition_point(|at| *at < from) as u32
    }

    /// What winning `.nfo` files say these units are.
    fn identities(&self, state: &BrainState) -> HashMap<u32, EpisodeIdentity> {
        self.copies
            .iter()
            .filter_map(|(unit, copies)| {
                let copies = copies.iter().map(|(file, unit)| (file, unit));
                Some((*unit, EpisodeIdentity::of(state, copies)?))
            })
            .collect()
    }

    fn apply(self, state: &BrainState, units: &mut Vec<WorkUnitItem>, (from, limit): (u32, u32)) {
        for ep in units.iter_mut() {
            if let Some(copies) = self.copies.get(&ep.unit) {
                for (file, unit) in copies {
                    crate::local::overlay::EpisodeFields {
                        number: ep.unit,
                        title: &mut ep.title,
                        overview: &mut ep.overview,
                        air_date: &mut ep.air_date,
                        runtime_mins: &mut ep.runtime_mins,
                        still_path: &mut ep.still_path,
                    }
                    .overlay(state, file, unit);
                }
            }
            let Some(extra) = self.extras.get(&ep.unit) else {
                continue;
            };
            if ep.title == format!("Episode {}", ep.unit) {
                ep.title.clone_from(&extra.label);
            } else {
                ep.title = format!("{} \u{00b7} {}", extra.label, ep.title);
            }
            if let Some(item) = &extra.server {
                if ep.overview.is_empty() {
                    ep.overview.clone_from(&item.overview);
                }
                if ep.still_path.is_none() {
                    ep.still_path.clone_from(&item.backdrop_path);
                }
            }
        }
        let limit = limit.clamp(1, 100) as usize;
        let offsets = self.offsets();
        for (at, special) in offsets.into_iter().zip(self.specials) {
            if let Some(index) = at.checked_sub(from.max(1))
                && (index as usize) < limit
            {
                units.insert(index as usize, special.item);
            }
        }
        units.truncate(limit);
    }
}

/// Merge receipts only within the same numbering space. A season-less
/// receipt belongs to the main run, never to a show-level special.
fn episode_progress(
    work: &WorkRecord,
    media_id: &str,
    receipts: &[velvet_proto::WatchReceipt],
    season: u16,
    episode: u32,
    legacy: Option<velvet_proto::WatchProgress>,
) -> Option<velvet_proto::WatchProgress> {
    let native = receipts
        .iter()
        .filter(|r| {
            r.unit_kind != UnitKind::Recap
                && (r.covers(Some(season), episode) || (season == 1 && r.covers(None, episode)))
        })
        .max_by_key(|r| r.last_played);
    if let Some(r) = native
        && legacy
            .as_ref()
            .is_none_or(|l| r.last_played >= l.last_played)
    {
        return Some(velvet_proto::WatchProgress {
            media_id: media_id.to_string(),
            kind: if work.entity_kind == EntityKind::Movie {
                MediaKind::Movie
            } else {
                MediaKind::Anime
            },
            title: work.canonical_title.clone(),
            season: Some(season),
            episode: u16::try_from(episode).ok(),
            position_secs: r.position_secs,
            duration_secs: r.duration_secs,
            percent: r.percent,
            watched: r.watched,
            last_played: r.last_played,
        });
    }
    legacy
}

fn build_units_slice(
    work: &WorkRecord,
    schedule: Option<&WorkSchedule>,
    media_id: &str,
    receipts: &[velvet_proto::WatchReceipt],
    overlay: Option<&HashMap<u32, velvet_proto::WatchProgress>>,
    page: (u32, u32),
    local: &LocalWorkUnits,
) -> (Vec<WorkUnitItem>, u32) {
    let (from, limit) = page;
    let owned = local.restrict.then_some(&local.owned);
    if owned.is_some_and(BTreeSet::is_empty) {
        return (Vec::new(), 0);
    }
    let is_single = matches!(work.entity_kind, EntityKind::Movie | EntityKind::Special)
        && work.episode_count.unwrap_or(1) <= 1;
    let kind = if work.entity_kind == EntityKind::Movie {
        MediaKind::Movie
    } else {
        MediaKind::Anime
    };

    if is_single && local.extras.is_empty() {
        if from > 1 {
            return (Vec::new(), 1);
        }
        let progress = receipts
            .iter()
            .filter(|r| r.unit_kind != UnitKind::Recap)
            .max_by_key(|r| r.last_played)
            .map(|r| velvet_proto::WatchProgress {
                media_id: media_id.to_string(),
                kind,
                title: work.canonical_title.clone(),
                season: if kind == MediaKind::Movie {
                    None
                } else {
                    Some(1)
                },
                episode: if kind == MediaKind::Movie {
                    None
                } else {
                    Some(1)
                },
                position_secs: r.position_secs,
                duration_secs: r.duration_secs,
                percent: r.percent,
                watched: r.watched,
                last_played: r.last_played,
            });
        let unit = WorkUnitItem {
            work_id: work.work_id,
            unit_kind: if work.entity_kind == EntityKind::Movie {
                UnitKind::Film
            } else {
                UnitKind::Special
            },
            unit: 1,
            title: work.canonical_title.clone(),
            overview: work.overview.clone().unwrap_or_default(),
            air_date: work.year.map(|y| y.to_string()),
            runtime_mins: work.runtime_mins,
            rating: None,
            still_path: work.backdrop_url.clone(),
            is_aired: work.status != Some(WorkStatus::Upcoming),
            progress,
        };
        return (vec![unit], 1);
    }

    let regular = regular_unit_count(work, schedule).max(local.regular);
    let total = owned.map_or_else(|| regular + local.extras.len() as u32, |v| v.len() as u32);
    let aired_cap = max_aired_episode(work, schedule).unwrap_or(regular);
    let start = from.max(1);
    if start > total {
        return (Vec::new(), total);
    }
    let end = start
        .saturating_add(limit.clamp(1, 100))
        .saturating_sub(1)
        .min(total);
    let unit_kind = if work.entity_kind == EntityKind::Special {
        UnitKind::Special
    } else {
        UnitKind::Episode
    };
    let mut out = Vec::with_capacity((end - start + 1) as usize);
    let mut selected = owned.map(|numbers| numbers.iter().skip((start - 1) as usize));
    let mut extras = local
        .extras
        .keys()
        .skip(start.saturating_sub(regular + 1) as usize);
    for offset in start..=end {
        let ep = match selected.as_mut() {
            Some(numbers) => numbers.next(),
            None if offset > regular => extras.next(),
            None => None,
        };
        let ep = ep.copied().unwrap_or(offset);
        // Legacy TMDb progress mapped through the crosswalk span: whichever is newer wins.
        let legacy = overlay
            .and_then(|o| o.get(&ep))
            .map(|p| velvet_proto::WatchProgress {
                media_id: media_id.to_string(),
                kind,
                title: work.canonical_title.clone(),
                ..p.clone()
            });
        let progress = episode_progress(work, media_id, receipts, 1, ep, legacy);
        out.push(WorkUnitItem {
            work_id: work.work_id,
            unit_kind,
            unit: ep,
            title: format!("Episode {ep}"),
            overview: String::new(),
            air_date: None,
            runtime_mins: work.runtime_mins,
            rating: None,
            // No still path for pure AniList Day-0 episodes → TV renders typographic numeral slate.
            still_path: None,
            is_aired: local.owned.contains(&ep)
                || (ep <= aired_cap && work.status != Some(WorkStatus::Upcoming)),
            progress,
        });
    }
    (out, total)
}

fn is_main_cour(kind: EntityKind) -> bool {
    matches!(
        kind,
        EntityKind::Cour | EntityKind::Series | EntityKind::Ona | EntityKind::Short
    )
}

/// The rest of `title` after the franchise root title, compared on folded
/// letters and digits (curly vs straight apostrophes, case and punctuation
/// don't matter), split only at a word boundary. `Some("")` = the same title.
fn strip_franchise_prefix<'a>(root: &str, title: &'a str) -> Option<&'a str> {
    let mut root_chars = root
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .peekable();
    root_chars.peek()?;
    let mut iter = title.char_indices().peekable();
    while root_chars.peek().is_some() {
        let (_, c) = iter.next()?;
        if !c.is_alphanumeric() {
            continue;
        }
        for lc in c.to_lowercase() {
            if root_chars.next() != Some(lc) {
                return None;
            }
        }
    }
    match iter.peek() {
        None => Some(""),
        Some((idx, c)) if !c.is_alphanumeric() => Some(&title[*idx..]),
        Some(_) => None,
    }
}

/// A stripped title remainder made presentable: leading separators and
/// opening brackets go (`: `, ` -`, `(`, `[`), then unbalanced closing
/// brackets and trailing separators (`)`, `]`, `-`, `~`): `(2011)` → `2011`,
/// `[Unlimited Blade Works]` → `Unlimited Blade Works`, `-Ultra Romantic-` →
/// `Ultra Romantic`. Balanced pairs inside stay (`Season 2 (Part 2)`).
fn tidy_remainder(raw: &str) -> String {
    let mut out = raw
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim_end()
        .to_string();
    while let Some(last) = out.chars().last() {
        let unbalanced =
            |open: char, close: char| out.matches(open).count() < out.matches(close).count();
        let drop = match last {
            ')' => unbalanced('(', ')'),
            ']' => unbalanced('[', ']'),
            '}' => unbalanced('{', '}'),
            '-' | '~' | '\u{2013}' | '\u{2014}' | ':' | '/' | ',' | '\u{30FB}' => true,
            c => c.is_whitespace(),
        };
        if !drop {
            break;
        }
        out.pop();
    }
    out
}

/// A bare release year (`2011`): a qualifier, never a part name.
fn is_year(rest: &str) -> bool {
    rest.len() == 4
        && rest
            .parse::<u16>()
            .is_ok_and(|y| (1900..=2100).contains(&y))
}

/// Season-rail labels for a Franchise Spine: the shared franchise prefix is
/// stripped so every part reads distinctly (`Season 1`, `Season 2`,
/// `The Final Season Part 2`, `Movie: The Last Attack`). `None` keeps the
/// full title:
///
/// - entries that don't share the root's title;
/// - a non-root entry whose remainder is only punctuation (`Kaguya-sama: Love
///   Is War?`, `K-ON!!`, `Gintama'`, `Gintama°`): only the root is `Season 1`;
/// - a film whose remainder is a number (`Jujutsu Kaisen 0`, never
///   `Season 0`), and any bare year (`Hunter x Hunter (2011)`);
/// - labels that would collide with another entry's.
///
/// A single-entry spine needs no labels.
fn spine_labels(entries: &[(&str, EntityKind)]) -> Vec<Option<String>> {
    if entries.len() < 2 {
        return vec![None; entries.len()];
    }
    let root_idx = entries
        .iter()
        .position(|(_, k)| is_main_cour(*k))
        .unwrap_or(0);
    let root = entries[root_idx].0;
    let mut labels: Vec<Option<String>> = entries
        .iter()
        .enumerate()
        .map(|(i, (title, kind))| {
            let rest = tidy_remainder(strip_franchise_prefix(root, title)?);
            let movie = *kind == EntityKind::Movie;
            let numeric = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
            if rest.is_empty() {
                if i != root_idx {
                    return None;
                }
                return if movie {
                    Some("Movie".to_string())
                } else if is_main_cour(*kind) {
                    Some("Season 1".to_string())
                } else {
                    None
                };
            }
            if numeric && (movie || is_year(&rest)) {
                return None;
            }
            if movie {
                let lower = rest.to_lowercase();
                let names_itself = ["movie", "the movie", "film", "the film", "gekijouban"]
                    .iter()
                    .any(|p| {
                        lower == *p
                            || lower.starts_with(&format!("{p} "))
                            || lower.starts_with(&format!("{p}:"))
                    });
                return Some(if names_itself {
                    rest
                } else {
                    format!("Movie: {rest}")
                });
            }
            if numeric {
                // `Season 2`; never `Season 0` or a zero-padded oddity.
                return rest
                    .parse::<u16>()
                    .ok()
                    .filter(|n| (1..=99).contains(n) && !rest.starts_with('0'))
                    .map(|n| format!("Season {n}"));
            }
            Some(rest)
        })
        .collect();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for label in labels.iter().flatten() {
        *seen.entry(label.to_lowercase()).or_default() += 1;
    }
    for label in &mut labels {
        if label.as_ref().is_some_and(|l| seen[&l.to_lowercase()] > 1) {
            *label = None;
        }
    }
    labels
}

/// Per-unit watch state merged from native receipts and legacy overlay rows.
#[derive(Debug, Clone, Copy, PartialEq)]
struct UnitState {
    watched: bool,
    position_secs: f64,
    percent: f32,
    duration_secs: Option<f64>,
    last_played: chrono::DateTime<Utc>,
}

impl UnitState {
    /// Started but not finished: a real resume point.
    fn in_progress(&self) -> bool {
        !self.watched && (self.percent > 1.0 || self.position_secs > 5.0)
    }
}

/// Longest merged receipt range expanded per work (huge ranges are counted
/// in full up to this many units).
const MAX_EXPANDED_UNITS: u32 = 5000;

fn merged_unit_states(
    receipts: &[velvet_proto::WatchReceipt],
    overlay: Option<&HashMap<u32, velvet_proto::WatchProgress>>,
) -> std::collections::BTreeMap<u32, UnitState> {
    let mut out = std::collections::BTreeMap::new();
    let mut put = |unit: u32, st: UnitState| {
        let slot = out.entry(unit).or_insert(st);
        if st.last_played > slot.last_played {
            *slot = st;
        }
    };
    for r in receipts.iter().filter(|r| r.unit_kind != UnitKind::Recap) {
        // A film is a single unit, and its receipts don't number it.
        let film = (r.unit_kind == UnitKind::Film).then_some(1);
        let Some(start) = r.unit_start.or(film) else {
            continue;
        };
        let end = r
            .unit_end
            .unwrap_or(start)
            .max(start)
            .min(start.saturating_add(MAX_EXPANDED_UNITS - 1));
        for unit in start..=end {
            put(
                unit,
                UnitState {
                    // The database already applied a film's threshold, except
                    // where a sleep timer stopped it: that one stays resumable.
                    watched: r.watched || (film.is_none() && r.percent >= 88.0),
                    position_secs: r.position_secs,
                    percent: r.percent,
                    duration_secs: r.duration_secs,
                    last_played: r.last_played,
                },
            );
        }
    }
    for (unit, p) in overlay.into_iter().flatten() {
        put(
            *unit,
            UnitState {
                watched: p.watched,
                position_secs: p.position_secs,
                percent: p.percent,
                duration_secs: p.duration_secs,
                last_played: p.last_played,
            },
        );
    }
    out
}

/// The newest in-progress unit across the spine (native receipts and mapped
/// legacy rows alike), unless a unit was finished after it.
fn newest_partial(
    entries: &[velvet_db::SpineEntry],
    states: &HashMap<i64, std::collections::BTreeMap<u32, UnitState>>,
    optional_ids: &HashSet<i64>,
) -> Option<velvet_db::NextUnit> {
    let newest_watched = states
        .values()
        .flat_map(|m| m.values())
        .filter(|u| u.watched)
        .map(|u| u.last_played)
        .max();
    let (wid, unit, st) = states
        .iter()
        .filter(|(wid, _)| !optional_ids.contains(wid))
        .flat_map(|(wid, m)| {
            m.iter()
                .filter(|(_, u)| u.in_progress())
                .map(move |(unit, u)| (*wid, *unit, *u))
        })
        .max_by_key(|(_, unit, u)| (u.last_played, *unit))?;
    if newest_watched.is_some_and(|w| w > st.last_played) {
        return None;
    }
    let work = entries.iter().find(|e| e.work.work_id == wid)?.work.clone();
    let unit_kind = if work.entity_kind == EntityKind::Movie {
        UnitKind::Film
    } else {
        UnitKind::Episode
    };
    Some(velvet_db::NextUnit {
        work,
        unit_kind,
        season: None,
        unit: Some(unit),
        resume: Some(velvet_db::ResumePoint {
            position_secs: st.position_secs,
            duration_secs: st.duration_secs,
            percent: st.percent,
            unit_start: Some(unit),
            unit_end: Some(unit),
            cut: WatchCut::Default,
        }),
        speculative: false,
    })
}

/// Next Up from legacy TMDb progress when it is the newest franchise activity:
/// resume an in-progress row, else the unit after the newest watched one
/// (rolling into the next main spine entry when a cour is finished).
fn legacy_frontier(
    entries: &[velvet_db::SpineEntry],
    overlay: &HashMap<i64, HashMap<u32, velvet_proto::WatchProgress>>,
    newest_native: Option<chrono::DateTime<Utc>>,
    optional_ids: &HashSet<i64>,
) -> Option<velvet_db::NextUnit> {
    let (wid, unit, row) = overlay
        .iter()
        .flat_map(|(wid, units)| units.iter().map(move |(u, p)| (*wid, *u, p)))
        .max_by_key(|(_, u, p)| (p.last_played, *u))?;
    if newest_native.is_some_and(|n| n >= row.last_played) {
        return None;
    }
    let pos = entries.iter().position(|e| e.work.work_id == wid)?;
    let work = &entries[pos].work;
    let next_unit = |w: &WorkRecord, unit: u32, resume: bool| {
        let unit_kind = if w.entity_kind == EntityKind::Movie {
            UnitKind::Film
        } else {
            UnitKind::Episode
        };
        velvet_db::NextUnit {
            work: w.clone(),
            unit_kind,
            season: None,
            unit: Some(unit),
            resume: resume.then_some(velvet_db::ResumePoint {
                position_secs: row.position_secs,
                duration_secs: row.duration_secs,
                percent: row.percent,
                unit_start: Some(unit),
                unit_end: Some(unit),
                cut: WatchCut::Default,
            }),
            speculative: false,
        }
    };
    if velvet_db::has_resume_point(row) {
        return Some(next_unit(work, unit, true));
    }
    if work.episode_count.is_none_or(|n| unit < n) {
        return Some(next_unit(work, unit + 1, false));
    }
    let next = entries[pos + 1..].iter().find(|e| {
        e.work.entity_kind != EntityKind::Franchise && !optional_ids.contains(&e.work.work_id)
    })?;
    Some(next_unit(&next.work, 1, false))
}

/// The works of a franchise this viewer may know about. One they may not see
/// must not count as owned, nor be opened in place of one they asked for.
async fn permitted_works(state: &BrainState, works: &[&WorkRecord]) -> Result<HashSet<i64>> {
    let profile = state
        .content_profile()
        .await
        .map_err(|_| anyhow!("content profile unavailable"))?;
    let ids: Vec<_> = works
        .iter()
        .map(|w| (format!("work:{}", w.work_id), w.work_id))
        .collect();
    let refs: Vec<_> = ids.iter().map(|(id, w)| (id.as_str(), Some(*w))).collect();
    let mask = state.title_mask(&profile, &refs).await?;
    Ok(ids
        .iter()
        .zip(mask)
        .filter_map(|((_, id), allowed)| allowed.then_some(*id))
        .collect())
}

/// A finished opening cour cannot close a franchise with a releasing or
/// announced sequel, even if the viewer only owns the opening cour.
fn franchise_ended(work: &WorkRecord, spine: &velvet_db::FranchiseSpine) -> Option<bool> {
    if work.entity_kind == EntityKind::Movie {
        return None;
    }
    if spine
        .entries
        .iter()
        .map(|e| &e.work)
        .chain(spine.franchise.iter())
        .any(|w| matches!(w.status, Some(WorkStatus::Releasing | WorkStatus::Upcoming)))
    {
        return Some(false);
    }
    work.status
        .map(|status| matches!(status, WorkStatus::Finished | WorkStatus::Cancelled))
}

/// `owned` and `ended` of a work, decided as on its page.
pub(crate) async fn work_ownership(
    state: &Arc<BrainState>,
    work_id: i64,
) -> Result<(bool, Option<bool>)> {
    let Some(work) = state.db.get_work(work_id).await? else {
        return Ok((false, None));
    };
    let spine = state.db.franchise_spine(work_id).await?;
    let ended = franchise_ended(&work, &spine);
    let works: Vec<_> = spine.entries.iter().map(|e| &e.work).collect();
    let permitted = permitted_works(state, &works).await?;
    for part in works {
        if part.entity_kind != EntityKind::Franchise
            && (part.work_id == work_id || permitted.contains(&part.work_id))
            && LocalWorkUnits::load(state, part, &[]).await?.has_owned()
        {
            return Ok((true, ended));
        }
    }
    Ok((false, ended))
}

/// Build the full Franchise Spine detail response for `GET /api/v1/works/{work_id}`.
pub async fn fetch_work_detail(
    state: &Arc<BrainState>,
    work_id: i64,
) -> Result<WorkDetailResponse> {
    work_detail_scoped(
        state,
        work_id,
        SpecialsView::default(),
        EpisodeScope::Catalog,
    )
    .await
}

pub(crate) async fn work_detail_scoped(
    state: &Arc<BrainState>,
    work_id: i64,
    view: SpecialsView,
    scope: EpisodeScope,
) -> Result<WorkDetailResponse> {
    let (candidate, matched) = tokio::sync::oneshot::channel();
    let (season_tx, first_season) = tokio::sync::oneshot::channel();
    let (art_tx, art) = tokio::sync::oneshot::channel();
    let mut warm = std::pin::pin!(async {
        let Ok(tmdb) = matched.await else { return };
        tokio::join!(
            async {
                let detail = crate::series::load_season_detail(state, tmdb, 1).await;
                let _ = season_tx.send((tmdb, detail));
            },
            async {
                let art = crate::anime_enrich::tmdb_art(state, tmdb).await;
                let _ = art_tx.send((tmdb, art));
            },
        );
    });
    let mut detail = std::pin::pin!(fetch_work_detail_inner(
        state,
        work_id,
        view,
        scope,
        candidate,
        first_season,
        art
    ));
    tokio::select! {
        result = &mut detail => result,
        () = &mut warm => detail.await,
    }
}

async fn fetch_work_detail_inner(
    state: &Arc<BrainState>,
    work_id: i64,
    view: SpecialsView,
    scope: EpisodeScope,
    candidate: tokio::sync::oneshot::Sender<u64>,
    first_season: tokio::sync::oneshot::Receiver<crate::anime_enrich::PrefetchedSeason>,
    early_art: tokio::sync::oneshot::Receiver<(u64, Option<crate::anime_enrich::TmdbArt>)>,
) -> Result<WorkDetailResponse> {
    let work = state
        .db
        .get_work(work_id)
        .await?
        .ok_or_else(|| anyhow!("work {work_id} not found"))?;
    let aliases = state.db.get_aliases_for_work(work_id).await?;
    let anilist_id = aliases
        .iter()
        .find(|a| a.namespace == "anilist" && a.state == AliasState::Confirmed)
        .and_then(|a| a.external_id.parse::<u64>().ok());

    // Hydrate the spine lazily. Once Lookup has imported the primary titles,
    // start the read-only part of the reverse crosswalk while relation targets
    // are being fetched. Only link after the full spine is available.
    let (lookup_ready, lookup) = tokio::sync::oneshot::channel();
    let mut preparing = Box::pin(async {
        lookup.await.ok()?;
        crate::anime_crosswalk::prepare_reverse_search(state, work_id).await
    });
    let mut hydrating = std::pin::pin!(async {
        if let Some(al_id) = anilist_id {
            let _ = hydrate_anilist_work_inner(state, al_id, false, Some(lookup_ready)).await;
        }
    });
    let early_search = tokio::select! {
        result = &mut preparing => {
            hydrating.await;
            Some(result)
        }
        _ = &mut hydrating => None,
    };
    // Move `preparing` into the timed block so a timeout drops it (and any
    // held `SingleFlightGuard`) immediately rather than lingering until the end
    // of `fetch_work_detail`.
    let _ = tokio::time::timeout(REVERSE_LINK_BUDGET, async move {
        let prepared = match early_search {
            Some(result) => result,
            None => preparing.await,
        };
        crate::anime_crosswalk::finish_reverse_link(state, work_id, prepared, Some(candidate)).await
    })
    .await;

    let work = state.db.get_work(work_id).await?.unwrap_or(work);
    let aliases = state.db.get_aliases_for_work(work_id).await?;
    let mal_id = aliases
        .iter()
        .find(|a| a.namespace == "mal" && a.state == AliasState::Confirmed)
        .and_then(|a| a.external_id.parse::<u64>().ok());
    // Card-facing TMDb id: never a crosswalk link (cour units aren't TMDb numbering).
    let tmdb_id = aliases
        .iter()
        .find(|a| {
            a.namespace == "tmdb"
                && a.state == AliasState::Confirmed
                && a.span.is_none()
                && a.provenance != crate::anime_crosswalk::CROSSWALK_PROVENANCE
        })
        .and_then(|a| a.external_id.parse::<u64>().ok());
    let imdb_id = aliases
        .iter()
        .find(|a| a.namespace == "imdb" && a.state == AliasState::Confirmed && a.span.is_none())
        .map(|a| a.external_id.clone());

    let mut spine_raw = state.db.franchise_spine(work_id).await?;
    // The whole franchise decides these two, including what is hidden below.
    let ended = franchise_ended(&work, &spine_raw);
    let root_id = spine_raw
        .entries
        .first()
        .map(|e| e.work.work_id)
        .unwrap_or(work_id);
    let audio_mode = get_work_audio_mode(state, root_id).await;
    let viewer_id = viewer::current();
    let works: Vec<_> = spine_raw.entries.iter().map(|e| &e.work).collect();
    let permitted = permitted_works(state, &works).await?;
    // The caller has already checked the work it asked for.
    spine_raw
        .entries
        .retain(|e| e.work.work_id == work_id || permitted.contains(&e.work.work_id));

    // Identify optional/recap works via incoming/outgoing relation edges.
    let mut optional_ids: HashSet<i64> = HashSet::new();
    for entry in &spine_raw.entries {
        if let Ok(rels) = state.db.work_relations(entry.work.work_id).await {
            for edge in rels {
                if matches!(
                    edge.edge_kind,
                    EdgeKind::SummaryOf | EdgeKind::CompilationOf | EdgeKind::SideStoryOf
                ) && let Ok(src_id) = edge.src_id.parse::<i64>()
                {
                    optional_ids.insert(src_id);
                }
            }
        }
    }

    // Legacy `anime:<tmdb>` progress mapped onto spine units (crosswalk spans),
    // so a TMDb-era bookmark (S1E30) shows up as cour 2 episode 2.
    let spine_ids: Vec<i64> = spine_raw.entries.iter().map(|e| e.work.work_id).collect();
    let overlay = crate::anime_crosswalk::legacy_overlay(state, &spine_ids).await;
    let mut newest_native: Option<chrono::DateTime<Utc>> = None;
    let mut states_by_work: HashMap<i64, std::collections::BTreeMap<u32, UnitState>> =
        HashMap::new();

    let mut inventory = HashMap::new();
    let mut spine: Vec<FranchiseSpineEntry> = Vec::with_capacity(spine_raw.entries.len());
    let mut kind_by_work: HashMap<i64, EntityKind> = HashMap::new();
    let mut title_by_work: HashMap<i64, String> = HashMap::new();
    let mut schedule_by_work: HashMap<i64, WorkSchedule> = HashMap::new();

    for entry in &spine_raw.entries {
        if entry.work.entity_kind == EntityKind::Franchise {
            continue;
        }
        let w = &entry.work;
        let wid = w.work_id;
        kind_by_work.insert(wid, w.entity_kind);
        let disp_title = latin_display_title(state, w).await;
        title_by_work.insert(wid, disp_title.clone());
        let sched = state.db.work_schedule(wid).await.ok().flatten();
        if let Some(ref s) = sched {
            schedule_by_work.insert(wid, *s);
        }
        let w_aliases = state.db.get_aliases_for_work(wid).await.unwrap_or_default();
        let w_al = w_aliases
            .iter()
            .find(|a| a.namespace == "anilist" && a.state == AliasState::Confirmed)
            .and_then(|a| a.external_id.parse::<u64>().ok());
        let w_mal = w_aliases
            .iter()
            .find(|a| a.namespace == "mal" && a.state == AliasState::Confirmed)
            .and_then(|a| a.external_id.parse::<u64>().ok());
        let w_media = w_al
            .map(|id| format!("al:{id}"))
            .or_else(|| Some(format!("work:{wid}")));

        let mut receipts = state
            .db
            .watch_receipts_for_work(&viewer_id, wid)
            .await
            .unwrap_or_default();
        let mut local = LocalWorkUnits::load(state, w, &receipts).await?;
        // Mapped TMDb progress is of regular units only.
        let mapped = overlay.get(&wid).and_then(|units| units.keys().max());
        local.furthest = local.furthest.max(mapped.copied().unwrap_or(0));
        // Specials neither advance the main run nor supersede its newest
        // legacy bookmark. Standalone specials and OVAs keep their receipts.
        if crate::anime_crosswalk::is_episodic(w.entity_kind) {
            receipts.retain(|r| r.season != Some(0));
        }
        if let Some(latest) = receipts.iter().map(|r| r.last_played).max() {
            newest_native = Some(newest_native.map_or(latest, |n| n.max(latest)));
        }
        let units = merged_unit_states(&receipts, overlay.get(&wid));
        let regular = || units.iter().filter(|(n, _)| local.is_regular(**n));
        let watched_count =
            u32::try_from(regular().filter(|(_, u)| u.watched).count()).unwrap_or(u32::MAX);
        let in_progress_unit = regular()
            .filter(|(_, u)| u.in_progress())
            .max_by_key(|(_, u)| u.last_played)
            .map(|(unit, _)| *unit);
        states_by_work.insert(wid, units);
        inventory.insert(wid, local);

        spine.push(FranchiseSpineEntry {
            work_id: wid,
            anilist_id: w_al,
            mal_id: w_mal,
            media_id: w_media,
            title: disp_title,
            rating: if w.entity_kind == EntityKind::Franchise {
                None
            } else {
                state
                    .db
                    .work_rating(wid, "anilist")
                    .await
                    .ok()
                    .flatten()
                    .map(|score| f32::from(score) / 10.0)
            },
            entity_kind: w.entity_kind,
            year: w.year,
            season: sched.as_ref().and_then(|s| s.season),
            season_year: sched.as_ref().and_then(|s| s.season_year),
            runtime_mins: w.runtime_mins,
            episode_count: w.episode_count,
            watched_count,
            in_progress_unit,
            is_optional: optional_ids.contains(&wid),
            is_airing: w.status == Some(WorkStatus::Releasing),
            next_airing_at: sched
                .as_ref()
                .and_then(|s| s.next_airing_at)
                .and_then(|t| u64::try_from(t).ok()),
            next_airing_episode: sched.as_ref().and_then(|s| s.next_episode),
            poster_path: w.poster_url.clone(),
            backdrop_path: w.backdrop_url.clone(),
            label: None,
        });
    }
    // Distinct rail labels: "Frieren: Beyond Journey's End" and "...Season 2"
    // would both ellipsize to the same text in the 370px season rail.
    let labels = spine_labels(
        &spine
            .iter()
            .map(|e| (e.title.as_str(), e.entity_kind))
            .collect::<Vec<_>>(),
    );
    for (entry, label) in spine.iter_mut().zip(labels) {
        entry.label = label;
    }

    let owned = inventory.values().any(LocalWorkUnits::has_owned);
    let restrict = scope.restrict(owned);
    let specials_count = inventory.values().map(|local| local.hosted as u32).sum();
    for (wid, local) in &mut inventory {
        local.prepare(restrict, view);
        // Extras are no part of the work's own count or order.
        if !restrict && let Some(states) = states_by_work.get_mut(wid) {
            states.retain(|n, _| local.is_regular(*n));
        }
    }
    if restrict {
        spine.retain(|entry| inventory[&entry.work_id].has_owned());
        states_by_work.retain(|wid, states| {
            let local = &inventory[wid];
            states.retain(|n, _| local.owned.contains(n));
            local.has_owned()
        });
        for entry in &mut spine {
            let local = &inventory[&entry.work_id];
            let states = &states_by_work[&entry.work_id];
            entry.episode_count = Some(local.owned.len() as u32);
            entry.watched_count = states.values().filter(|u| u.watched).count() as u32;
            entry.in_progress_unit = states
                .iter()
                .filter(|(_, u)| u.in_progress())
                .max_by_key(|(_, u)| u.last_played)
                .map(|(n, _)| *n);
        }
    }
    // Compute franchise Next Up via Foundation 1, clamped to aired episodes!
    // When the newest activity is a legacy TMDb row (crosswalk overlay), the
    // frontier comes from it instead, so a TMDb-era bookmark keeps its place.
    // 1. The newest started-but-unfinished unit (native or mapped legacy) wins
    //    when nothing was finished after it: stopping mid Cour 2 E2 resumes there.
    // 2. Else the newest finished activity's frontier: legacy when the legacy
    //    row is newest, native receipts otherwise.
    let resume_next = if restrict {
        None
    } else {
        newest_partial(&spine_raw.entries, &states_by_work, &optional_ids)
    };
    let legacy_next = if restrict || resume_next.is_some() {
        None
    } else {
        legacy_frontier(&spine_raw.entries, &overlay, newest_native, &optional_ids).filter(|nu| {
            // If the offered episode is already marked watched in merged history
            // (e.g. a legacy rewatch of E4 after E5 was watched), let `native_next`
            // advance past all watched units instead of re-offering E5.
            nu.resume.is_some()
                || !nu.unit.is_some_and(|u| {
                    states_by_work
                        .get(&nu.work.work_id)
                        .and_then(|s| s.get(&u))
                        .is_some_and(|st| st.watched)
                })
        })
    };
    // 3. Native receipts with mapped legacy watches merged in: an episode
    //    already watched under the TMDb id is never offered again.
    let native_next = if restrict || resume_next.is_some() || legacy_next.is_some() {
        None
    } else {
        let legacy_watched = velvet_db::overlay_watched_receipts(&overlay);
        state
            .db
            .next_unwatched_unit_with(
                &viewer_id,
                work_id,
                NextUnitPolicy::Frontier,
                &legacy_watched,
            )
            .await?
            .filter(|nu| kind_by_work.contains_key(&nu.work.work_id))
    };
    let next_up = match resume_next.or(legacy_next).or(native_next) {
        Some(nu) => {
            let sched = schedule_by_work.get(&nu.work.work_id);
            let unit_num = nu.unit.unwrap_or(1);
            let is_aired =
                velvet_db::unit_has_aired(&nu.work, sched.and_then(|s| s.next_episode), unit_num);
            if is_aired && !optional_ids.contains(&nu.work.work_id) {
                let target_title = title_by_work
                    .get(&nu.work.work_id)
                    .cloned()
                    .unwrap_or_else(|| nu.work.canonical_title.clone());
                let ep_label = if nu.unit_kind == UnitKind::Film {
                    target_title.clone()
                } else {
                    format!("Episode {unit_num}")
                };
                let crosses_format = kind_by_work
                    .get(&nu.work.work_id)
                    .is_some_and(|&k| k != work.entity_kind);
                Some(WorkNextUp {
                    work_id: nu.work.work_id,
                    unit_kind: nu.unit_kind,
                    unit: unit_num,
                    season: nu.season,
                    title: ep_label,
                    work_title: target_title,
                    resume_secs: nu.resume.as_ref().map_or(0.0, |r| r.position_secs),
                    is_resume: nu.resume.is_some(),
                    crosses_format,
                })
            } else {
                None
            }
        }
        None => None,
    };

    let next_up = next_up.or_else(|| {
        if !restrict {
            return None;
        }
        // The same two rules over the owned list, in display order and with
        // placed specials: the newest paused entry, unless another was
        // finished after it, else the first one past the last finished.
        // A special and a regular episode can have the same canonical number.
        let mut next = None;
        let mut paused: Option<(chrono::DateTime<Utc>, WorkNextUp)> = None;
        let mut finished = None;
        for entry in spine.iter().filter(|e| !e.is_optional) {
            let local = &inventory[&entry.work_id];
            let states = &states_by_work[&entry.work_id];
            let mut regular = local.owned.iter();
            let mut specials = local.offsets().into_iter().zip(&local.specials).peekable();
            for offset in 1..=local.owned.len() + local.specials.len() {
                // `(played, finished, resume position)`
                let (unit, kind, season, title, played) = if let Some((_, special)) =
                    specials.next_if(|(at, _)| *at as usize == offset)
                {
                    let special = &special.item;
                    let played = special.progress.as_ref().map(|p| {
                        let resume = velvet_db::has_resume_point(p).then_some(p.position_secs);
                        (p.last_played, p.watched, resume)
                    });
                    (
                        special.unit,
                        UnitKind::Special,
                        Some(0),
                        Some(&special.title),
                        played,
                    )
                } else {
                    let &n = regular.next()?;
                    let (kind, title) = match entry.entity_kind {
                        EntityKind::Movie => (UnitKind::Film, Some(&entry.title)),
                        EntityKind::Special => (UnitKind::Special, None),
                        _ => (
                            UnitKind::Episode,
                            local.extras.get(&n).map(|extra| &extra.label),
                        ),
                    };
                    let played = states.get(&n).map(|u| {
                        let resume = u.in_progress().then_some(u.position_secs);
                        (u.last_played, u.watched, resume)
                    });
                    (n, kind, None, title, played)
                };
                if let Some((at, true, _)) = played {
                    finished = finished.max(Some(at));
                    next = None;
                    continue;
                }
                let resume = played.and_then(|(at, _, resume)| Some((at, resume?)));
                let up = WorkNextUp {
                    work_id: entry.work_id,
                    unit,
                    unit_kind: kind,
                    season,
                    title: title.cloned().unwrap_or_else(|| format!("Episode {unit}")),
                    work_title: entry.title.clone(),
                    resume_secs: resume.map_or(0., |(_, secs)| secs),
                    is_resume: resume.is_some(),
                    crosses_format: entry.entity_kind != work.entity_kind,
                };
                if let Some((at, _)) = resume
                    && paused.as_ref().is_none_or(|(newest, _)| at >= *newest)
                {
                    paused = Some((at, up.clone()));
                }
                next.get_or_insert(up);
            }
        }
        paused
            .filter(|(at, _)| finished.is_none_or(|f| f <= *at))
            .map(|(_, up)| up)
            .or(next)
    });
    let active_work_id = next_up
        .as_ref()
        .map(|nu| nu.work_id)
        .or_else(|| {
            if !restrict {
                return None;
            }
            spine
                .iter()
                .filter_map(|e| {
                    states_by_work[&e.work_id]
                        .values()
                        .map(|u| u.last_played)
                        .max()
                        .map(|t| (t, e.work_id))
                })
                .max()
                .map(|(_, id)| id)
                .or_else(|| spine.first().map(|e| e.work_id))
        })
        .unwrap_or(work_id);
    let active_work = state
        .db
        .get_work(active_work_id)
        .await?
        .unwrap_or_else(|| work.clone());
    let active_sched = schedule_by_work.get(&active_work_id);
    let active_media_id = spine
        .iter()
        .find(|s| s.work_id == active_work_id)
        .and_then(|s| s.media_id.clone())
        .unwrap_or_else(|| format!("work:{active_work_id}"));
    let active_receipts = state
        .db
        .watch_receipts_for_work(&viewer_id, active_work_id)
        .await
        .unwrap_or_default();
    let local = inventory.remove(&active_work_id).unwrap_or_default();
    let (mut units, total_units) = build_units_slice(
        &active_work,
        active_sched,
        &active_media_id,
        &active_receipts,
        overlay.get(&active_work_id),
        (1, 100),
        &local,
    );
    let identities = local.identities(state);
    // The hero's art and the active cour's episode data are independent.
    let art = async {
        let tmdb = match tmdb_id {
            Some(t) => t,
            None => {
                crate::anime_crosswalk::tmdb_link_for_work(state, work_id)
                    .await?
                    .0
            }
        };
        if let Ok((show, art)) = early_art.await
            && show == tmdb
        {
            return art;
        }
        crate::anime_enrich::tmdb_art(state, tmdb).await
    };
    let ((), art) = tokio::join!(
        crate::anime_enrich::enrich_units_with_first_season(
            state,
            &active_work,
            &mut units,
            &identities,
            async { first_season.await.ok() }
        ),
        art,
    );
    let total_units = total_units + local.specials.len() as u32;
    local.apply(state, &mut units, (1, 100));

    let active_pin = state
        .db
        .print_pin(active_work_id, WatchCut::Default)
        .await
        .ok()
        .map(|inv| inv.pin.spec);

    let tags = state.db.work_tags(work_id, false).await.unwrap_or_default();
    let sched = schedule_by_work.get(&work_id);
    let disp_title = title_by_work
        .get(&work_id)
        .cloned()
        .unwrap_or_else(|| work.canonical_title.clone());
    let media_id = anilist_id
        .map(|id| format!("al:{id}"))
        .unwrap_or_else(|| format!("work:{work_id}"));
    let backdrop = work
        .backdrop_url
        .clone()
        .or_else(|| work.poster_url.clone());

    let (rating, rating_source) = display_rating(&state.db, &work).await;
    let mut raw_item = MediaItem {
        id: media_id,
        ids: ExternalIds {
            tmdb: tmdb_id,
            imdb: imdb_id,
            trakt: None,
        },
        kind: if work.entity_kind == EntityKind::Movie {
            MediaKind::Movie
        } else {
            MediaKind::Anime
        },
        title: disp_title,
        year: work.year,
        premiered: None,
        overview: work.overview.clone().unwrap_or_default(),
        rating,
        rating_source,
        mdblist_score: None,
        runtime_mins: work.runtime_mins,
        certification: None,
        director: None,
        genres: tags.into_iter().take(6).map(|t| t.tag_name).collect(),
        poster_path: work.poster_url.clone(),
        landscape_path: backdrop.clone(),
        backdrop_path: backdrop,
        clearlogo_path: None,
        trailer_youtube_key: None,
        original_language: work.original_lang.clone().or_else(|| Some("ja".into())),
        palette: AdaptivePalette::default(),
        progress: None,
        up_next: None,
        work_id: Some(work_id),
        airing: Some(AnimeAiringInfo {
            next_episode: sched.and_then(|s| s.next_episode),
            next_airing_at: sched
                .and_then(|s| s.next_airing_at)
                .and_then(|t| u64::try_from(t).ok()),
            episode_count: work.episode_count,
            status: work.status,
            season: sched.and_then(|s| s.season),
            season_year: sched.and_then(|s| s.season_year),
        }),
        poster_has_title: work.poster_url.is_none(),
        // A raw AniList banner / cover becomes a composed 16:9 backdrop.
        backdrop_is_composed: work.backdrop_url.is_some() || work.poster_url.is_some(),
        connections: Vec::new(),
        run: None,
        print_ready: None,
        owned: None,
        ended: None,
        saved: false,
        watched: false,
    };
    if let Some(art) = art {
        crate::anime_enrich::apply_tmdb_art(&mut raw_item, &art);
    }
    let mut item = state
        .materialize_catalog_items(vec![raw_item])
        .await
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("failed to materialize work item"))?;
    state.db.stamp_saved_item(&mut item);
    state
        .db
        .attach_latest_progress(std::slice::from_mut(&mut item))
        .await?;
    item.owned = Some(owned);
    item.ended = ended;
    crate::series::stamp_title_watched(state, std::slice::from_mut(&mut item));

    Ok(WorkDetailResponse {
        extras: Vec::new(),
        work_id,
        item,
        anilist_id,
        mal_id,
        audio_mode,
        pinned_group: active_pin.as_ref().and_then(|s| s.release_group.clone()),
        pinned_hash: active_pin.map(|s| s.info_hash),
        spine,
        active_work_id,
        units,
        total_units,
        specials_count,
        next_up,
    })
}

pub async fn fetch_work_units(
    state: &Arc<BrainState>,
    work_id: i64,
    from: u32,
    limit: u32,
) -> Result<WorkUnitsResponse> {
    work_units_with_specials(state, work_id, from, limit, false).await
}

pub(crate) async fn work_units_with_specials(
    state: &Arc<BrainState>,
    work_id: i64,
    from: u32,
    limit: u32,
    inline: bool,
) -> Result<WorkUnitsResponse> {
    let view = SpecialsView {
        inline,
        ..Default::default()
    };
    work_units_scoped(state, work_id, (from, limit), view, EpisodeScope::Catalog).await
}

/// Every owned Season 0 episode of the franchise, whichever part is asked. Each
/// belongs to one part, named by its `work_id`: what it plays and saves under.
pub(crate) async fn work_specials(
    state: &Arc<BrainState>,
    work_id: i64,
    (from, limit): (u32, u32),
) -> Result<WorkUnitsResponse> {
    state
        .db
        .get_work(work_id)
        .await?
        .ok_or_else(|| anyhow!("work {work_id} not found"))?;
    let spine = state.db.franchise_spine(work_id).await?;
    let works: Vec<_> = spine.entries.iter().map(|e| &e.work).collect();
    let permitted = permitted_works(state, &works).await?;
    let mut units = Vec::new();
    for work in works {
        let id = work.work_id;
        if !is_main_cour(work.entity_kind) || (id != work_id && !permitted.contains(&id)) {
            continue;
        }
        let receipts = state
            .db
            .watch_receipts_for_work(&viewer::current(), id)
            .await
            .unwrap_or_default();
        let local = LocalWorkUnits::load(state, work, &receipts).await?;
        let mut specials: Vec<_> = local.specials.into_iter().map(|s| s.item).collect();
        specials.sort_by_key(|item| item.unit);
        units.extend(specials);
    }
    let (from, limit) = (from.max(1), limit.clamp(1, 100));
    let total = units.len() as u32;
    Ok(WorkUnitsResponse {
        work_id,
        from,
        limit,
        total,
        units: units
            .into_iter()
            .skip(from as usize - 1)
            .take(limit as usize)
            .collect(),
    })
}

pub(crate) async fn work_units_scoped(
    state: &Arc<BrainState>,
    work_id: i64,
    (from, limit): (u32, u32),
    view: SpecialsView,
    scope: EpisodeScope,
) -> Result<WorkUnitsResponse> {
    let work = state
        .db
        .get_work(work_id)
        .await?
        .ok_or_else(|| anyhow!("work {work_id} not found"))?;
    let sched = state.db.work_schedule(work_id).await.ok().flatten();
    let aliases = state
        .db
        .get_aliases_for_work(work_id)
        .await
        .unwrap_or_default();
    let media_id = aliases
        .iter()
        .find(|a| a.namespace == "anilist" && a.state == AliasState::Confirmed)
        .map(|a| format!("al:{}", a.external_id))
        .unwrap_or_else(|| format!("work:{work_id}"));
    let receipts = state
        .db
        .watch_receipts_for_work(&viewer::current(), work_id)
        .await
        .unwrap_or_default();
    if crate::anime_crosswalk::tmdb_link_for_work(state, work_id)
        .await
        .is_none()
    {
        crate::anime_crosswalk::spawn_reverse_link_warm(state, vec![work_id]);
    }
    let overlay = crate::anime_crosswalk::legacy_overlay(state, &[work_id]).await;
    let mut local = LocalWorkUnits::load(state, &work, &receipts).await?;
    let mut restrict = scope.restrict(local.has_owned());
    if scope == EpisodeScope::PreferOwned && !restrict {
        let spine = state.db.franchise_spine(work_id).await?;
        let works: Vec<_> = spine.entries.iter().map(|e| &e.work).collect();
        let permitted = permitted_works(state, &works).await?;
        for entry in spine.entries {
            if entry.work.work_id != work_id
                && permitted.contains(&entry.work.work_id)
                && entry.work.entity_kind != EntityKind::Franchise
                && LocalWorkUnits::load(state, &entry.work, &[])
                    .await?
                    .has_owned()
            {
                restrict = true;
                break;
            }
        }
    }
    local.prepare(restrict, view);
    let (mut units, total) = build_units_slice(
        &work,
        sched.as_ref(),
        &media_id,
        &receipts,
        overlay.get(&work_id),
        (local.regular_from(from), limit),
        &local,
    );
    let identities = local.identities(state);
    crate::anime_enrich::enrich_units(state, &work, &mut units, &identities).await;
    let total = total + local.specials.len() as u32;
    local.apply(state, &mut units, (from, limit));
    Ok(WorkUnitsResponse {
        work_id,
        from: from.max(1),
        limit: limit.clamp(1, 100),
        total,
        units,
    })
}

/// Resolve a work-native unit's structural timeline (AniSkip via confirmed MAL
/// alias + optional IntroDB + local chapters + ±15s guard + `suppress_up_next`).
pub(crate) async fn fetch_work_unit_timeline(
    state: &Arc<BrainState>,
    work_id: i64,
    unit: u32,
    query: crate::segments::TimelineQuery,
    input: velvet_proto::timeline::TimelineInput,
) -> Result<velvet_proto::EpisodeSegmentsResponse> {
    let Some(work) = state.db.get_work(work_id).await? else {
        return Err(anyhow!("work {work_id} not found"));
    };
    let local = LocalWorkUnits::load(state, &work, &[]).await?;
    if local.extras.contains_key(&unit) {
        // Known by its file's number only, which no online source uses.
        return Ok(crate::segments::work_timeline(state, None, None, query, input).await);
    }
    let aliases = state.db.get_aliases_for_work(work_id).await?;
    let mal_coords = aliases
        .iter()
        .find(|a| a.namespace == "mal" && a.state == AliasState::Confirmed)
        .and_then(|a| a.external_id.parse::<u64>().ok())
        .map(|mal_id| (mal_id, unit));
    let links = crate::anime_crosswalk::tmdb_links_for_work(state, work_id).await;
    let tmdb_fallback = crate::anime_crosswalk::unit_in_links(&links, unit).and_then(
        |(tmdb_id, season, episode)| {
            Some(crate::segments::TmdbEpisode {
                tmdb_id,
                season,
                episode: u16::try_from(episode).ok()?,
                identity: local.identities(state).remove(&unit),
            })
        },
    );
    Ok(crate::segments::work_timeline(state, mal_coords, tmdb_fallback, query, input).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn audio_uses_only_this_viewers_work_override_then_profile_default() {
        use velvet_db::profiles::StoredProfile;
        use velvet_proto::profiles::Profile;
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
        let cour = WorkRecord::new(EntityKind::Cour, velvet_proto::WorkDomain::Anime, "Example");
        let work = state.db.create_work(&cour).await.unwrap();
        let user = "profile:sam";
        state
            .db
            .store_profile(&StoredProfile {
                profile: Profile {
                    id: user.into(),
                    name: "Sam".into(),
                    audio_mode: "dub".into(),
                    ..Profile::everyone()
                },
                playback: Default::default(),
            })
            .await
            .unwrap();
        assert_eq!(get_work_audio_mode_opt(&state, work).await, None);
        assert_eq!(get_work_audio_mode(&state, work).await, "sub");
        set_work_audio_mode(&state, work, "original").await.unwrap();
        viewer::scope(user.into(), async {
            assert_eq!(get_work_audio_mode(&state, work).await, "dub");
            set_work_audio_mode(&state, work, "dual").await.unwrap();
            assert_eq!(get_work_audio_mode(&state, work).await, "dual");
            let id = format!("work:{work}");
            assert_eq!(
                inherited_audio_mode(&state, velvet_proto::MediaKind::Movie, &id, Some(work)).await,
                (None, None)
            );
            assert_eq!(
                inherited_audio_mode(&state, velvet_proto::MediaKind::Anime, &id, Some(work)).await,
                (Some(work), Some("dual".to_owned()))
            );
            let prefs = velvet_proto::PlaybackPrefs {
                subtitle_lang: "fr".into(),
                ..Default::default()
            };
            assert_eq!(
                crate::plans::resolve_preferred_audio_lang(
                    &state,
                    Some(&id),
                    Some(work),
                    true,
                    None,
                    Some("ja"),
                    &prefs
                )
                .await
                .as_deref(),
                Some("fr")
            );
            assert_eq!(get_work_audio_mode(&state, work + 1).await, "dub");
        })
        .await;
        viewer::scope(viewer::GUEST.into(), async {
            assert!(set_work_audio_mode(&state, work, "dub").await.is_err());
            assert!(get_work_audio_mode_opt(&state, work).await.is_none());
        })
        .await;
        assert_eq!(get_work_audio_mode(&state, work).await, "original");
        state
            .db
            .store_profile(&StoredProfile {
                profile: Profile {
                    audio_mode: "dub".into(),
                    ..Profile::everyone()
                },
                playback: Default::default(),
            })
            .await
            .unwrap();
        assert_eq!(get_work_audio_mode(&state, work + 1).await, "dub");
        assert_eq!(get_work_audio_mode(&state, work).await, "original");
        state
            .db
            .delete_viewer_data(user, &state.identity_fingerprint())
            .await
            .unwrap();
        assert!(
            viewer::scope(user.into(), get_work_audio_mode_opt(&state, work))
                .await
                .is_none()
        );
    }

    #[test]
    fn background_anilist_slots_leave_eight_for_interactive_requests() {
        let mut limiter = AniListLimiter::new();
        let now = Instant::now();
        let background = (0..ANILIST_MAX_PER_MIN)
            .take_while(|_| limiter.try_acquire_reserving(now, ANILIST_INTERACTIVE_RESERVE))
            .count();
        assert_eq!(
            background,
            ANILIST_MAX_PER_MIN - ANILIST_INTERACTIVE_RESERVE
        );
        assert!(!limiter.try_acquire_reserving(now, ANILIST_INTERACTIVE_RESERVE));
        // Every reserved slot is still there for interactive callers.
        for _ in 0..ANILIST_INTERACTIVE_RESERVE {
            assert!(limiter.try_acquire(now));
        }
        assert!(!limiter.try_acquire(now), "the minute's budget is spent");
        // A minute later both budgets refill.
        let later = now + Duration::from_secs(61);
        assert!(limiter.try_acquire_reserving(later, ANILIST_INTERACTIVE_RESERVE));
        // A Retry-After pause stops background work too.
        limiter.pause_for(later, Duration::from_secs(30));
        assert!(!limiter.try_acquire_reserving(later, ANILIST_INTERACTIVE_RESERVE));
    }

    /// The database reads a receipt that a sleep timer stopped as unwatched,
    /// however late in the film that was.
    #[test]
    fn a_film_stopped_by_the_timer_in_its_credits_stays_resumable() {
        let film = |watched: bool| -> velvet_proto::WatchReceipt {
            serde_json::from_value(serde_json::json!({
                "work_id": 1, "unit_kind": "film", "position_secs": 5400.0, "percent": 90.0,
                "watched": watched, "last_played": chrono::Utc::now(),
            }))
            .unwrap()
        };
        let stopped = merged_unit_states(&[film(false)], None)[&1];
        assert!(!stopped.watched && stopped.in_progress());
        assert!(merged_unit_states(&[film(true)], None)[&1].watched);
    }

    #[test]
    fn owned_only_franchise_status_includes_unowned_sequels() {
        let mut work = WorkRecord::new(EntityKind::Cour, velvet_proto::WorkDomain::Anime, "Story");
        let mut spine = velvet_db::FranchiseSpine::default();
        assert_eq!(franchise_ended(&work, &spine), None);
        work.status = Some(WorkStatus::Finished);
        assert_eq!(franchise_ended(&work, &spine), Some(true));
        spine.entries.push(velvet_db::SpineEntry {
            work: work.clone(),
            ordinal: None,
        });
        for status in [WorkStatus::Releasing, WorkStatus::Upcoming] {
            spine.entries[0].work.status = Some(status);
            assert_eq!(franchise_ended(&work, &spine), Some(false));
        }
        spine.entries[0].work.status = Some(WorkStatus::Cancelled);
        assert_eq!(franchise_ended(&work, &spine), Some(true));
    }

    #[test]
    fn spine_labels_strip_the_shared_franchise_prefix() {
        let frieren = spine_labels(&[
            ("Frieren: Beyond Journey's End", EntityKind::Cour),
            ("Frieren: Beyond Journey’s End Season 2", EntityKind::Cour),
        ]);
        assert_eq!(
            frieren,
            [Some("Season 1".to_string()), Some("Season 2".to_string())]
        );
        let aot = spine_labels(&[
            ("Attack on Titan", EntityKind::Cour),
            ("Attack on Titan Season 2", EntityKind::Cour),
            ("Attack on Titan Season 3 Part 2", EntityKind::Cour),
            ("Attack on Titan: The Final Season Part 2", EntityKind::Cour),
            ("Attack on Titan: The Last Attack", EntityKind::Movie),
            ("Attack on Titan 3", EntityKind::Cour),
            ("Lost Girls", EntityKind::Ova),
            ("Attack on Titans", EntityKind::Cour),
        ]);
        assert_eq!(
            aot,
            [
                Some("Season 1".to_string()),
                Some("Season 2".to_string()),
                Some("Season 3 Part 2".to_string()),
                Some("The Final Season Part 2".to_string()),
                Some("Movie: The Last Attack".to_string()),
                Some("Season 3".to_string()),
                None,
                None,
            ]
        );
        // Labels stay short enough for the 370px rail and are all distinct.
        let distinct: std::collections::HashSet<_> = frieren.iter().collect();
        assert_eq!(distinct.len(), frieren.len());
        assert!(aot.iter().flatten().all(|l| l.chars().count() <= 24));
        assert_eq!(spine_labels(&[("Solo", EntityKind::Cour)]), [None]);
    }

    #[track_caller]
    fn assert_labels(entries: &[(&str, EntityKind)], want: &[Option<&str>]) {
        let got = spine_labels(entries);
        assert_eq!(
            got.iter().map(Option::as_deref).collect::<Vec<_>>(),
            want,
            "{entries:?}"
        );
    }

    #[test]
    fn only_the_root_is_season_one_and_punctuation_sequels_keep_full_titles() {
        assert_labels(
            &[
                ("Kaguya-sama: Love Is War", EntityKind::Cour),
                ("Kaguya-sama: Love Is War?", EntityKind::Cour),
                (
                    "Kaguya-sama: Love Is War -Ultra Romantic-",
                    EntityKind::Cour,
                ),
                (
                    "Kaguya-sama: Love Is War -The First Kiss That Never Ends-",
                    EntityKind::Movie,
                ),
            ],
            &[
                Some("Season 1"),
                None,
                Some("Ultra Romantic"),
                Some("Movie: The First Kiss That Never Ends"),
            ],
        );
        assert_labels(
            &[
                ("K-ON!", EntityKind::Cour),
                ("K-ON!!", EntityKind::Cour),
                ("K-ON! Movie", EntityKind::Movie),
            ],
            &[Some("Season 1"), None, Some("Movie")],
        );
        assert_labels(
            &[
                ("Gintama", EntityKind::Series),
                ("Gintama'", EntityKind::Series),
                ("Gintama': Enchousen", EntityKind::Series),
                ("Gintama\u{b0}", EntityKind::Series),
                ("Gintama.", EntityKind::Series),
                ("Gintama: The Movie", EntityKind::Movie),
            ],
            &[
                Some("Season 1"),
                None,
                Some("Enchousen"),
                None,
                None,
                Some("The Movie"),
            ],
        );
    }

    #[test]
    fn bracketed_qualifiers_years_and_numbered_films_read_cleanly() {
        // A release year is a qualifier, never `Season 2011` or `2011)`.
        assert_labels(
            &[
                ("Hunter x Hunter", EntityKind::Series),
                ("Hunter x Hunter (2011)", EntityKind::Series),
            ],
            &[Some("Season 1"), None],
        );
        assert_labels(
            &[
                ("Fate/stay night", EntityKind::Series),
                ("Fate/stay night [Unlimited Blade Works]", EntityKind::Movie),
                ("Fate/stay night: Unlimited Blade Works", EntityKind::Cour),
                (
                    "Fate/stay night: Unlimited Blade Works 2nd Season",
                    EntityKind::Cour,
                ),
            ],
            &[
                Some("Season 1"),
                Some("Movie: Unlimited Blade Works"),
                Some("Unlimited Blade Works"),
                Some("Unlimited Blade Works 2nd Season"),
            ],
        );
        // Jujutsu Kaisen 0 is never `Season 0`.
        assert_labels(
            &[
                ("Jujutsu Kaisen", EntityKind::Cour),
                ("Jujutsu Kaisen 0", EntityKind::Movie),
                ("Jujutsu Kaisen Season 2", EntityKind::Cour),
            ],
            &[Some("Season 1"), None, Some("Season 2")],
        );
        assert_labels(
            &[
                ("Frieren: Beyond Journey's End", EntityKind::Cour),
                (
                    "Frieren: Beyond Journey\u{2019}s End Season 2",
                    EntityKind::Cour,
                ),
                ("Frieren: Beyond Journey's End (Part 2)", EntityKind::Ova),
            ],
            &[Some("Season 1"), Some("Season 2"), Some("Part 2")],
        );
        assert_labels(
            &[("Show", EntityKind::Cour), ("Show 0", EntityKind::Cour)],
            &[Some("Season 1"), None],
        );
    }

    #[test]
    fn colliding_labels_fall_back_to_full_titles() {
        assert_labels(
            &[
                ("Show", EntityKind::Cour),
                ("Show: Part 2", EntityKind::Cour),
                ("Show (Part 2)", EntityKind::Ova),
            ],
            &[Some("Season 1"), None, None],
        );
        // A second `Season 1` makes both read their full titles.
        assert_labels(
            &[("Show", EntityKind::Cour), ("Show 1", EntityKind::Cour)],
            &[None, None],
        );
    }

    #[tokio::test]
    async fn single_flight_followers_wake_when_the_leader_finishes_before_they_poll() {
        let shared: Arc<SingleFlightMap> = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let SingleFlight::Leader(guard) = enter_single_flight_in(&shared, "k") else {
            panic!("first entrant leads");
        };
        let SingleFlight::Follower(waiter) = enter_single_flight_in(&shared, "k") else {
            panic!("second entrant follows");
        };
        // The leader finishes before the follower ever awaits: the wake must
        // still land (no 8 s timeout).
        drop(guard);
        tokio::time::timeout(Duration::from_millis(200), waiter)
            .await
            .expect("follower registered before the leader's notify_waiters()");
        assert!(shared.lock().unwrap().is_empty());
        assert!(matches!(
            enter_single_flight_in(&shared, "k"),
            SingleFlight::Leader(_)
        ));
    }

    #[test]
    fn studio_roster_uses_brand_casing_and_verified_ids() {
        let roster = merge_studio_roster(&[]);
        assert_eq!(roster.len(), 14);
        assert!(
            roster
                .iter()
                .any(|(id, name)| id == "anilist:studio:858" && name == "Wit Studio")
        );
        assert!(
            roster
                .iter()
                .any(|(id, name)| id == "anilist:studio:6222" && name == "CloverWorks")
        );
        let discovered = vec![(
            "anilist:studio:858".to_string(),
            "WIT STUDIO".to_string(),
            9,
        )];
        let merged = merge_studio_roster(&discovered);
        assert_eq!(
            merged[0],
            ("anilist:studio:858".to_string(), "Wit Studio".to_string())
        );
        assert_eq!(
            merged
                .iter()
                .filter(|(id, _)| id == "anilist:studio:858")
                .count(),
            1
        );
    }
}
