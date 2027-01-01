//! Unified browsing of owned media (local libraries + enabled media-server adapters).
//!
//! Serves live, uncached, paginated `FeedPageResponse` pages for:
//! - `library:all`, `library:movies`, `library:tv`, `library:anime` (default: recently added)
//! - `library:{all,movies,tv,anime}:recent`
//! - `library:{all,movies,tv,anime}:az`
//!
//! Also computes `LibraryDiscoverySummary` for `GET /api/v1/discovery` so TVs and
//! Phone Remotes show the conditional `Library` section (and land there automatically
//! on library-only Brains with no external streaming sources).

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Result, bail};
use chrono::DateTime;
use futures::StreamExt;
use velvet_proto::profiles::Profile;
use velvet_proto::{
    AdaptivePalette, DiscoveryCategory, FeedPageResponse, LibraryDiscoverySummary, MediaItem,
    MediaKind,
};

use crate::BrainState;

const LIBRARY_PAGE_SIZE: usize = 30;
const LIBRARY_SYNC_HYDRATE_LIMIT: usize = 12;
const LIBRARY_SYNC_HYDRATE_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LibrarySection {
    All,
    Movies,
    Tv,
    Anime,
}

impl LibrarySection {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::All => "library",
            Self::Movies => "movies",
            Self::Tv => "tv",
            Self::Anime => "anime",
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::All => "My Library",
            Self::Movies => "My Movies",
            Self::Tv => "My TV Shows",
            Self::Anime => "My Anime",
        }
    }

    fn matches_kind(self, kind: MediaKind) -> bool {
        match self {
            Self::All => true,
            Self::Movies => kind == MediaKind::Movie,
            Self::Tv => kind == MediaKind::Series,
            Self::Anime => kind == MediaKind::Anime,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LibrarySort {
    Recent,
    Az,
}

impl LibrarySort {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "recent" | "added" | "recently_added" => Some(Self::Recent),
            "az" | "title" | "alpha" => Some(Self::Az),
            _ => None,
        }
    }
}

pub(crate) fn is_library_feed(feed: &str) -> bool {
    feed.starts_with("library:")
}

pub(crate) fn parse_library_feed(
    feed: &str,
    sort_override: Option<&str>,
) -> Option<(LibrarySection, LibrarySort)> {
    let rest = feed.strip_prefix("library:")?;
    let mut parts = rest.split(':');
    let scope = parts.next()?;
    let suffix = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let section = match scope {
        "all" => LibrarySection::All,
        "movies" => LibrarySection::Movies,
        "tv" => LibrarySection::Tv,
        "anime" => LibrarySection::Anime,
        _ => return None,
    };
    let base_sort = match suffix {
        None => LibrarySort::Recent,
        Some("recent") => LibrarySort::Recent,
        Some("az") => LibrarySort::Az,
        Some(_) => return None,
    };
    let sort = match sort_override.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => LibrarySort::parse(raw)?,
        None => base_sort,
    };
    Some((section, sort))
}

pub(crate) fn feed_meta(feed: &str) -> Option<(&'static str, &'static str)> {
    let (section, _) = parse_library_feed(feed, None)?;
    Some((section.title(), section.as_str()))
}

fn parse_timestamp_epoch(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    DateTime::parse_from_rfc3339(trimmed)
        .or_else(|_| DateTime::parse_from_rfc2822(trimmed))
        .ok()
        .map(|dt| dt.timestamp())
}

fn local_added_epoch(mtime_ns: i64, indexed_at: &str) -> i64 {
    if mtime_ns > 0 {
        return mtime_ns / 1_000_000_000;
    }
    parse_timestamp_epoch(indexed_at).unwrap_or(0)
}

fn adapter_added_epoch(date_added: Option<&str>, indexed_at: &str) -> i64 {
    date_added
        .and_then(parse_timestamp_epoch)
        .or_else(|| parse_timestamp_epoch(indexed_at))
        .unwrap_or(0)
}

fn dedup_domain(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Movie => "movie",
        // `series` and `anime` share one TMDb TV namespace across adapters and local libraries.
        MediaKind::Series | MediaKind::Anime => "tv",
    }
}

fn is_non_canonical_id(id: &str) -> bool {
    id.starts_with("local:") || id.starts_with("adapter:")
}

/// All compatible identity aliases for a browse card. Unmatched `local:<file_id>`
/// and `adapter:<uid>` episodic files without a TMDb or work ID keep their own ID
/// so individual episodes remain directly playable until a series identity exists.
fn identity_aliases(card: &MediaItem) -> Vec<String> {
    let episodic_direct_file = matches!(card.kind, MediaKind::Series | MediaKind::Anime)
        && is_non_canonical_id(&card.id)
        && card.ids.tmdb.is_none()
        && card.work_id.is_none_or(|w| w <= 0);
    if episodic_direct_file {
        return vec![card.id.clone()];
    }
    let domain = dedup_domain(card.kind);
    let mut aliases = Vec::with_capacity(4);
    if let Some(tmdb) = card.ids.tmdb {
        aliases.push(format!("tmdb:{domain}:{tmdb}"));
    }
    if let Some(imdb) = card
        .ids
        .imdb
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        aliases.push(format!("imdb:{domain}:{}", imdb.to_ascii_lowercase()));
    }
    if let Some(work_id) = card.work_id.filter(|&w| w > 0) {
        aliases.push(format!("work:{domain}:{work_id}"));
    }
    if aliases.is_empty() {
        aliases.push(card.id.clone());
    }
    aliases
}

fn stricter_certification(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(lhs), Some(rhs)) => {
            let la = crate::parental::normalize_certification(&lhs);
            let lb = crate::parental::normalize_certification(&rhs);
            match (la, lb) {
                (Some(ra), Some(rb)) => Some(if rb > ra { rhs } else { lhs }),
                (Some(_), None) => Some(lhs),
                (None, Some(_)) => Some(rhs),
                (None, None) => Some(lhs),
            }
        }
        (Some(v), None) | (None, Some(v)) => Some(v),
        (None, None) => None,
    }
}

fn card_richness(card: &MediaItem) -> u8 {
    let mut score = 0u8;
    if card.poster_path.is_some() {
        score += 4;
    }
    if card.backdrop_path.is_some() {
        score += 2;
    }
    if !card.overview.trim().is_empty() {
        score += 1;
    }
    if card.clearlogo_path.is_some() {
        score += 1;
    }
    score
}

struct BrowseEntry {
    card: MediaItem,
    added_epoch: i64,
    /// `<sorttitle>` of a title nothing but its own files describes.
    sort_title: Option<String>,
}

impl BrowseEntry {
    fn alphabetical(&self) -> String {
        self.sort_title
            .as_deref()
            .unwrap_or(&self.card.title)
            .to_lowercase()
    }
}

#[derive(Default)]
struct EntryDeduper {
    entries: Vec<Option<BrowseEntry>>,
    alias_to_idx: HashMap<String, usize>,
}

impl EntryDeduper {
    fn insert(&mut self, incoming: BrowseEntry) {
        let aliases = identity_aliases(&incoming.card);
        let mut matched: Vec<usize> = aliases
            .iter()
            .filter_map(|alias| self.alias_to_idx.get(alias).copied())
            .collect();
        matched.sort_unstable();
        matched.dedup();

        let target_idx = if let Some(&primary) = matched.first() {
            // If incoming bridges two previously separate entries (e.g. TMDb-only + IMDb-only),
            // fold the second entry into the primary slot and repoint its aliases.
            for &extra in matched.iter().skip(1) {
                if let Some(other) = self.entries[extra].take() {
                    if let Some(dest) = self.entries[primary].as_mut() {
                        merge_into(dest, other);
                    }
                    for slot in self.alias_to_idx.values_mut() {
                        if *slot == extra {
                            *slot = primary;
                        }
                    }
                }
            }
            if let Some(dest) = self.entries[primary].as_mut() {
                merge_into(dest, incoming);
            }
            primary
        } else {
            let idx = self.entries.len();
            self.entries.push(Some(incoming));
            idx
        };

        for alias in aliases {
            self.alias_to_idx.insert(alias, target_idx);
        }
    }

    fn into_vec(self) -> Vec<BrowseEntry> {
        self.entries.into_iter().flatten().collect()
    }
}

fn merge_into(existing: &mut BrowseEntry, incoming: BrowseEntry) {
    existing.added_epoch = existing.added_epoch.max(incoming.added_epoch);
    let cert = stricter_certification(
        existing.card.certification.clone(),
        incoming.card.certification.clone(),
    );
    let anime = existing.card.kind == MediaKind::Anime || incoming.card.kind == MediaKind::Anime;
    let incoming_richer = card_richness(&incoming.card) > card_richness(&existing.card);
    if incoming_richer {
        let mut next = incoming.card;
        if next.work_id.is_none() {
            next.work_id = existing.card.work_id;
        }
        if next.ids.tmdb.is_none() {
            next.ids.tmdb = existing.card.ids.tmdb;
        }
        if next.ids.imdb.is_none() {
            next.ids.imdb = existing.card.ids.imdb.clone();
        }
        if is_non_canonical_id(&next.id) && !is_non_canonical_id(&existing.card.id) {
            next.id = existing.card.id.clone();
        }
        next.certification = cert;
        existing.card = next;
    } else {
        if existing.card.work_id.is_none() {
            existing.card.work_id = incoming.card.work_id;
        }
        if existing.card.ids.tmdb.is_none() {
            existing.card.ids.tmdb = incoming.card.ids.tmdb;
        }
        if existing.card.ids.imdb.is_none() {
            existing.card.ids.imdb = incoming.card.ids.imdb;
        }
        if is_non_canonical_id(&existing.card.id) && !is_non_canonical_id(&incoming.card.id) {
            existing.card.id = incoming.card.id;
        }
        existing.card.certification = cert;
    }
    if anime {
        existing.card.kind = MediaKind::Anime;
    }
}

fn adapter_id_potentially_allowed(profile: &Profile, adapter_id: &str) -> bool {
    profile
        .source_policy
        .allowed_adapter_libraries
        .as_ref()
        .is_none_or(|allowed| {
            allowed.iter().any(|entry| {
                entry == adapter_id
                    || entry
                        .strip_prefix(adapter_id)
                        .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
            })
        })
}

/// Returns `Some(summary)` when the current viewer has at least one permitted local
/// library or enabled media-server adapter. Returns `None` on streaming-only Brains
/// (or restricted profiles with zero permitted libraries).
pub(crate) async fn discovery_summary(
    state: &BrainState,
    profile: &Profile,
) -> Option<LibraryDiscoverySummary> {
    let local_cfgs = state.local_configs();
    let enabled_locals: Vec<&crate::local::LocalLibraryConfig> = local_cfgs
        .iter()
        .filter(|cfg| cfg.enabled && crate::parental::local_library_allowed(profile, &cfg.id))
        .collect();
    let enabled_adapters: Vec<String> = state
        .adapters
        .enabled_adapter_ids()
        .into_iter()
        .filter(|id| adapter_id_potentially_allowed(profile, id))
        .collect();

    if enabled_locals.is_empty() && enabled_adapters.is_empty() {
        return None;
    }

    let mut cards: Vec<_> = browse_entries(state, profile)
        .await
        .ok()?
        .into_iter()
        .map(|entry| entry.card)
        .collect();
    crate::wrestling::retain_visible_works(state, &mut cards).await;
    state.filter_cards(profile, vec![&mut cards]).await.ok()?;
    let sections = [
        LibrarySection::Movies,
        LibrarySection::Tv,
        LibrarySection::Anime,
    ]
    .into_iter()
    .filter(|section| cards.iter().any(|card| section.matches_kind(card.kind)))
    .map(|section| section.as_str().to_owned())
    .collect();

    let library_only = !crate::parental::external_sources_allowed(profile)
        || !state.has_external_streaming_source();

    Some(LibraryDiscoverySummary {
        enabled: true,
        library_only,
        sections,
    })
}

/// Backwards-compatible `Lists` entries prepended into `/api/v1/discovery` so
/// pre-Library-section clients (v0.6.0 TVs) can immediately browse `My Library`.
/// Newer TV engines & Phone Remotes suppress `library:*` from `Lists` when they
/// render the dedicated `Library` drawer section.
pub(crate) fn legacy_list_categories(
    state: &BrainState,
    profile: &Profile,
    summary: &LibraryDiscoverySummary,
) -> Vec<DiscoveryCategory> {
    let mut sections: Vec<&str> = summary.sections.iter().map(String::as_str).collect();
    if sections.is_empty() {
        let mut saw_movies = false;
        let mut saw_tv = false;
        let mut saw_anime = false;
        for cfg in state.local_configs() {
            if !cfg.enabled || !crate::parental::local_library_allowed(profile, &cfg.id) {
                continue;
            }
            match cfg.kind {
                crate::local::LocalLibraryKind::Movies => saw_movies = true,
                crate::local::LocalLibraryKind::Series => saw_tv = true,
                crate::local::LocalLibraryKind::Anime => saw_anime = true,
                crate::local::LocalLibraryKind::Mixed => {
                    saw_movies = true;
                    saw_tv = true;
                }
            }
        }
        if !saw_movies && !saw_tv && !saw_anime {
            saw_movies = true;
            saw_tv = true;
        }
        if saw_movies {
            sections.push("movies");
        }
        if saw_tv {
            sections.push("tv");
        }
        if saw_anime {
            sections.push("anime");
        }
    }
    sections
        .into_iter()
        .map(|sec| DiscoveryCategory {
            id: format!("library:{sec}"),
            label: "My Library".into(),
            group: "list".into(),
            section: sec.into(),
        })
        .collect()
}

/// Discovery and feeds must classify the same permitted, deduplicated titles
/// before filtering by section or slicing a page. Never hydrate over the network here.
async fn browse_entries(state: &BrainState, profile: &Profile) -> Result<Vec<BrowseEntry>> {
    let mut deduper = EntryDeduper::default();

    // 1. Live online local library files (filtered by library allowlist before dedup).
    if state.has_local_libraries() {
        let rows = state.db.local_browse_rows().await?;
        for row in rows {
            if !crate::parental::local_library_allowed(profile, &row.file.library_id) {
                continue;
            }
            let added_epoch = local_added_epoch(row.file.revision.mtime_ns, &row.indexed_at);
            let sort_title = match row.file.local_show_id.as_deref() {
                Some(id) => state
                    .db
                    .local_show_view(id)
                    .and_then(|view| view.show.sort_title.clone()),
                None if row.file.match_state == 0 => row.file.nfo.sort_title.clone(),
                None => None,
            };
            let Some(card) = state.local_file_card(row.file) else {
                continue;
            };
            deduper.insert(BrowseEntry {
                card,
                added_epoch,
                sort_title,
            });
        }
    }

    // 2. Live enabled media-server adapter items (filtered by adapter library allowlist before dedup).
    let enabled_adapters = state.adapters.enabled_adapter_ids();
    if !enabled_adapters.is_empty() {
        let rows = state.db.adapter_browse_rows(&enabled_adapters).await?;
        for (item, indexed_at) in rows {
            if !crate::parental::adapter_library_allowed(
                profile,
                &item.adapter_id,
                &item.library_keys,
            ) {
                continue;
            }
            let added_epoch = adapter_added_epoch(item.date_added.as_deref(), &indexed_at);
            let card = crate::adapters::media_item_from_adapter(&item, AdaptivePalette::default());
            deduper.insert(BrowseEntry {
                card,
                added_epoch,
                sort_title: None,
            });
        }
    }

    let mut all: Vec<BrowseEntry> = deduper.into_vec();

    // 3. Batch-enrich from warm `catalog_items` (zero network calls) so matched titles
    //    immediately pick up local cached posters, backdrops, clearlogos, ratings & palettes.
    let mut lookup_ids: Vec<String> = all
        .iter()
        .filter(|e| !e.card.id.starts_with("local:") && !e.card.id.starts_with("adapter:"))
        .map(|e| e.card.id.clone())
        .collect();
    // A show in a series folder may be catalogued under anime:<tmdb>,
    // or as kind=anime on series:<tmdb>. Movies have a separate ID space.
    for entry in &all {
        if entry.card.id.starts_with("series:")
            && let Some(id) = entry.card.ids.tmdb
        {
            lookup_ids.push(format!("anime:{id}"));
        }
    }
    if !lookup_ids.is_empty() {
        let refs: Vec<&str> = lookup_ids.iter().map(String::as_str).collect();
        if let Ok(warm) = state.db.get_catalog_items(&refs).await {
            for entry in &mut all {
                let direct = warm.get(&entry.card.id);
                let anime = entry
                    .card
                    .ids
                    .tmdb
                    .filter(|_| entry.card.id.starts_with("series:"))
                    .and_then(|id| warm.get(&format!("anime:{id}")))
                    .filter(|card| card.kind == MediaKind::Anime);
                if let Some(cached) = anime.or(direct) {
                    let mut merged = cached.clone();
                    if entry.card.kind != MediaKind::Series || merged.kind != MediaKind::Anime {
                        merged.kind = entry.card.kind;
                    }
                    if anime.is_some()
                        && let Some(original) = direct
                    {
                        merged.certification = stricter_certification(
                            merged.certification,
                            original.certification.clone(),
                        );
                    }
                    if merged.work_id.is_none() {
                        merged.work_id = entry.card.work_id;
                    }
                    if merged.ids.tmdb.is_none() {
                        merged.ids.tmdb = entry.card.ids.tmdb;
                    }
                    if merged.ids.imdb.is_none() {
                        merged.ids.imdb = entry.card.ids.imdb.clone();
                    }
                    merged.certification = stricter_certification(
                        entry.card.certification.clone(),
                        merged.certification.clone(),
                    );
                    if merged.poster_path.is_none() {
                        merged.poster_path = entry.card.poster_path.clone();
                    }
                    if merged.backdrop_path.is_none() {
                        merged.backdrop_path = entry.card.backdrop_path.clone();
                    }
                    if merged.landscape_path.is_none() {
                        merged.landscape_path = entry.card.landscape_path.clone();
                    }
                    if merged.clearlogo_path.is_none() {
                        merged.clearlogo_path = entry.card.clearlogo_path.clone();
                    }
                    if merged.overview.trim().is_empty() && !entry.card.overview.trim().is_empty() {
                        merged.overview = entry.card.overview.clone();
                    }
                    entry.card = merged;
                }
            }
        }
    }

    // A scan can predate the AniList crosswalk. Use confirmed TV
    // aliases to classify the show without binding it to a particular cour.
    let mut work_ids = Vec::new();
    let mut shows = Vec::new();
    for entry in all.iter().filter(|e| e.card.kind == MediaKind::Series) {
        if let Some(work) = entry.card.work_id {
            work_ids.push(work);
        } else if let Some(tmdb) = entry.card.ids.tmdb {
            shows.push(tmdb.to_string());
        }
    }
    let ids: Vec<_> = shows.iter().map(String::as_str).collect();
    let aliases = state.db.aliases_for_externals("tmdb", "tv", &ids).await?;
    let confirmed: Vec<_> = aliases
        .values()
        .flatten()
        .filter(|a| a.state == velvet_proto::AliasState::Confirmed)
        .collect();
    work_ids.extend(confirmed.iter().map(|a| a.work_id));
    work_ids.sort_unstable();
    work_ids.dedup();
    if work_ids.is_empty() {
        return Ok(all);
    }
    let anime_works: std::collections::HashSet<_> = state
        .db
        .get_works(&work_ids)
        .await?
        .into_iter()
        .filter(|w| w.domain == velvet_proto::WorkDomain::Anime)
        .map(|w| w.work_id)
        .collect();
    let anime_shows: std::collections::HashSet<u64> = confirmed
        .into_iter()
        .filter(|a| anime_works.contains(&a.work_id))
        .filter_map(|a| a.external_id.parse().ok())
        .collect();
    for entry in &mut all {
        if entry.card.kind == MediaKind::Series
            && match entry.card.work_id {
                Some(id) => anime_works.contains(&id),
                None => entry
                    .card
                    .ids
                    .tmdb
                    .is_some_and(|id| anime_shows.contains(&id)),
            }
        {
            entry.card.kind = MediaKind::Anime;
        }
    }
    Ok(all)
}

/// Live unified Library feed page. Never written to `brain_kv` or in-memory
/// feed cache so rescans, syncs, parental changes, and progress reflect immediately.
pub(crate) async fn fetch_library_feed_page(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
    sort_override: Option<&str>,
) -> Result<FeedPageResponse> {
    let Some((section, sort)) = parse_library_feed(feed, sort_override) else {
        bail!("unknown library feed");
    };
    let page = page.max(1);
    let profile = state
        .content_profile()
        .await
        .map_err(|_| anyhow::anyhow!("profile unavailable"))?;

    let mut all = browse_entries(state, &profile).await?;
    all.retain(|entry| section.matches_kind(entry.card.kind));

    // A local poster must not hide that TMDb was never asked for its own.
    let unposted: std::collections::HashSet<String> = all
        .iter()
        .filter(|entry| entry.card.poster_path.is_none())
        .map(|entry| entry.card.id.clone())
        .collect();
    state
        .overlay_local_nfo(&profile, all.iter_mut().map(|entry| &mut entry.card))
        .await;

    // 4. Deterministic sort before parental filtering & pagination.
    match sort {
        LibrarySort::Recent => {
            all.sort_by(|a, b| {
                b.added_epoch
                    .cmp(&a.added_epoch)
                    .then_with(|| {
                        a.card
                            .title
                            .to_lowercase()
                            .cmp(&b.card.title.to_lowercase())
                    })
                    .then_with(|| a.card.id.cmp(&b.card.id))
            });
        }
        LibrarySort::Az => {
            all.sort_by(|a, b| {
                a.alphabetical()
                    .cmp(&b.alphabetical())
                    .then_with(|| b.card.year.cmp(&a.card.year))
                    .then_with(|| a.card.id.cmp(&b.card.id))
            });
        }
    }

    let mut cards: Vec<MediaItem> = all.into_iter().map(|e| e.card).collect();

    // 5. Apply household wrestling visibility & profile parental filtering BEFORE slicing
    //    so restricted/non-wrestling views never see short pages while `has_more` is true.
    crate::wrestling::retain_visible_works(state, &mut cards).await;
    if profile.is_restricted() {
        state
            .filter_cards(&profile, vec![&mut cards])
            .await
            .map_err(|_| anyhow::anyhow!("library eligibility unavailable"))?;
    }

    let start = (page as usize - 1).saturating_mul(LIBRARY_PAGE_SIZE);
    let has_more = cards.len() > start.saturating_add(LIBRARY_PAGE_SIZE);
    let mut items: Vec<MediaItem> = cards
        .into_iter()
        .skip(start)
        .take(LIBRARY_PAGE_SIZE)
        .collect();

    // 6. Bounded inline + background hydration for matched cards still missing artwork
    //    (e.g., freshly scanned local files with a TMDb id but no catalog_items row yet).
    let unhydrated: Vec<(usize, String, MediaKind, Option<u64>)> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            if !unposted.contains(&item.id) {
                return None;
            }
            if velvet_db::is_native_media_id(&item.id) {
                Some((idx, item.id.clone(), item.kind, None))
            } else {
                item.ids
                    .tmdb
                    .map(|tmdb_id| (idx, item.id.clone(), item.kind, Some(tmdb_id)))
            }
        })
        .collect();

    let mut attempted_hydrate = false;
    if !unhydrated.is_empty() {
        attempted_hydrate = true;
        let sync_count = unhydrated.len().min(LIBRARY_SYNC_HYDRATE_LIMIT);
        let remainder: Vec<(String, MediaKind, Option<u64>)> = unhydrated
            .iter()
            .skip(sync_count)
            .map(|(_, id, kind, tmdb)| (id.clone(), *kind, *tmdb))
            .collect();
        let sync_batch: Vec<_> = unhydrated.into_iter().take(sync_count).collect();
        let hydrated = tokio::time::timeout(
            LIBRARY_SYNC_HYDRATE_BUDGET,
            futures::stream::iter(sync_batch.into_iter().map(|(idx, id, kind, tmdb_id)| {
                let st = state.clone();
                async move { (idx, st.hydrate_history_item(&id, kind, tmdb_id).await) }
            }))
            .buffer_unordered(4)
            .collect::<Vec<_>>(),
        )
        .await;
        if let Ok(results) = hydrated {
            for (idx, maybe_item) in results {
                if let Some(mut fresh) = maybe_item {
                    let prev = &items[idx];
                    if prev.kind == MediaKind::Anime && fresh.kind == MediaKind::Series {
                        fresh.kind = MediaKind::Anime;
                    }
                    if fresh.work_id.is_none() {
                        fresh.work_id = prev.work_id;
                    }
                    if fresh.ids.tmdb.is_none() {
                        fresh.ids.tmdb = prev.ids.tmdb;
                    }
                    if fresh.ids.imdb.is_none() {
                        fresh.ids.imdb = prev.ids.imdb.clone();
                    }
                    fresh.certification = stricter_certification(
                        prev.certification.clone(),
                        fresh.certification.clone(),
                    );
                    if fresh.poster_path.is_none() {
                        fresh.poster_path = prev.poster_path.clone();
                    }
                    if fresh.backdrop_path.is_none() {
                        fresh.backdrop_path = prev.backdrop_path.clone();
                    }
                    items[idx] = fresh;
                }
            }
        }
        if !remainder.is_empty()
            && let Some(job_guard) = state.try_begin_job("hydrate:library")
        {
            let bg = state.clone();
            let viewer = velvet_db::viewer::current();
            tokio::spawn(velvet_db::viewer::scope(viewer, async move {
                let _guard = job_guard;
                futures::stream::iter(remainder.into_iter().map(|(id, kind, tmdb_id)| {
                    let st = bg.clone();
                    async move {
                        let _ = st.hydrate_history_item(&id, kind, tmdb_id).await;
                    }
                }))
                .buffer_unordered(4)
                .collect::<Vec<()>>()
                .await;
            }));
        }
    }

    if attempted_hydrate {
        state.overlay_local_nfo(&profile, &mut items).await;
    }

    // 7. Attach per-viewer progress, saved state, watched badges, and anime unification.
    if let Err(err) = state.db.attach_latest_progress(&mut items).await {
        tracing::debug!(feed, error = %err, "batched library progress failed");
    }
    state.db.stamp_saved_items(&mut items);
    crate::series::stamp_title_watched(state, &mut items);

    let mut enriched_anime = false;
    if matches!(section, LibrarySection::Anime | LibrarySection::All) {
        let mut anime_indices = Vec::new();
        let mut anime_items = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            if item.kind == MediaKind::Anime {
                anime_indices.push(idx);
                anime_items.push(item.clone());
            }
        }
        if !anime_items.is_empty() {
            enriched_anime = true;
            crate::anime_enrich::unify_anime_cards(state, &mut anime_items, Some(state)).await;
            for (idx, mut unified) in anime_indices.into_iter().zip(anime_items) {
                unified.certification = stricter_certification(
                    items[idx].certification.clone(),
                    unified.certification.clone(),
                );
                items[idx] = unified;
            }
        }
    }

    // 8. Re-check wrestling visibility and parental eligibility whenever inline hydration
    //    was attempted (even if the batch timed out after persisting a single lookup) or
    //    anime enrichment ran, so stricter certifications or hidden wrestling titles never leak.
    if attempted_hydrate || enriched_anime {
        crate::wrestling::retain_visible_works(state, &mut items).await;
        if profile.is_restricted() {
            state
                .filter_cards(&profile, vec![&mut items])
                .await
                .map_err(|_| anyhow::anyhow!("library eligibility unavailable"))?;
        }
    }

    Ok(FeedPageResponse {
        feed: feed.into(),
        title: section.title().into(),
        section: section.as_str().into(),
        page,
        has_more,
        items,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::{SystemTime, UNIX_EPOCH};

    use axum::http::StatusCode;
    use velvet_db::adapters::{AdapterItem, AdapterItemUpdate, AdapterScope};
    use velvet_db::local::{FileRevision, LocalFile, LocalFileUpdate, LocalLibrary, LocalUnit};
    use velvet_db::profiles::StoredProfile;
    use velvet_plugins::SecretConfig;
    use velvet_proto::PlaybackPrefs;
    use velvet_proto::profiles::{
        MaturityCeiling, Profile, SourceMatching, SourcePolicy, UnratedPolicy,
    };
    use velvet_proto::{DiscoveryCatalog, ExternalIds, FeedPageResponse, MediaItem};

    use super::*;
    use crate::config::BrainConfig;
    use crate::local::{LocalLibraryConfig, LocalLibraryKind};

    async fn test_server(
        locals: Vec<LocalLibraryConfig>,
        secrets: SecretConfig,
    ) -> (String, Arc<BrainState>, std::path::PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "velvet-brain-library-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = BrainConfig {
            bind_addr: "127.0.0.1:0".into(),
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("secrets.toml"),
            require_auth: false,
            prewarm_artwork: false,
            ..Default::default()
        };
        config.local_libraries = locals;
        let state = Arc::new(BrainState::new(config, secrets).await.unwrap());
        state.initialize().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = state.clone();
        tokio::spawn(async move {
            let _ = crate::http::serve(listener, served).await;
        });
        (format!("http://{addr}"), state, dir)
    }

    /// Scratch parent for library roots that real root validation accepts on every OS.
    /// The system temp dir can itself be protected (Windows `AppData`, Linux `/var/tmp`),
    /// so use Cargo's target dir there and keep the native per-user temp dir on macOS.
    fn library_scratch() -> tempfile::TempDir {
        if cfg!(target_os = "macos") {
            return tempfile::tempdir().unwrap();
        }
        let target = std::env::current_dir().unwrap().join("target");
        std::fs::create_dir_all(&target).unwrap();
        tempfile::tempdir_in(target).unwrap()
    }

    fn make_local_cfg(
        dir: &std::path::Path,
        id: &str,
        kind: LocalLibraryKind,
    ) -> LocalLibraryConfig {
        let root = dir.join(id);
        std::fs::create_dir_all(&root).unwrap();
        LocalLibraryConfig {
            id: id.into(),
            name: id.into(),
            path: root,
            kind,
            enabled: true,
            removable: false,
            sentinel: None,
            nfo_precedence: Default::default(),
        }
    }

    fn online_lib(cfg: &LocalLibraryConfig) -> LocalLibrary {
        LocalLibrary {
            library_id: cfg.id.clone(),
            root_path: cfg.path.to_string_lossy().into_owned(),
            kind: cfg.kind.as_str().into(),
            root: None,
            sentinel_stamp: None,
            status: "online".into(),
            last_scan_at: Some("2026-12-28T00:00:00Z".into()),
            scan_ms: Some(10),
        }
    }

    fn local_file(
        file_id: &str,
        library_id: &str,
        media_kind: &str,
        title: &str,
        year: Option<i64>,
        tmdb_id: Option<i64>,
        mtime_secs: i64,
    ) -> LocalFile {
        LocalFile {
            file_id: file_id.into(),
            uid: format!("uid-{file_id}"),
            library_id: library_id.into(),
            rel_path: format!("{file_id}.mkv"),
            revision: FileRevision {
                dev: 1,
                ino: mtime_secs,
                size_bytes: 1_000_000,
                mtime_ns: mtime_secs * 1_000_000_000,
            },
            os_hash: None,
            probed_fp: 1,
            media_kind: media_kind.into(),
            title: title.into(),
            year,
            tmdb_id,
            imdb_id: None,
            work_id: None,
            match_state: if tmdb_id.is_some() { 1 } else { 0 },
            missing_since: None,
            certification: None,
            ..Default::default()
        }
    }

    fn with_cert(mut file: LocalFile, cert: &str) -> LocalFile {
        file.certification = Some(cert.into());
        file
    }

    #[test]
    fn parse_library_feed_keys_and_overrides() {
        assert_eq!(
            parse_library_feed("library:all", None),
            Some((LibrarySection::All, LibrarySort::Recent))
        );
        assert_eq!(
            parse_library_feed("library:movies:az", None),
            Some((LibrarySection::Movies, LibrarySort::Az))
        );
        assert_eq!(
            parse_library_feed("library:tv:recent", Some("az")),
            Some((LibrarySection::Tv, LibrarySort::Az))
        );
        assert_eq!(
            parse_library_feed("library:anime", Some("recent")),
            Some((LibrarySection::Anime, LibrarySort::Recent))
        );
        assert_eq!(parse_library_feed("library:unknown", None), None);
        assert_eq!(parse_library_feed("library:movies:bogus", None), None);
        assert_eq!(parse_library_feed("library:movies", Some("bogus")), None);
        assert_eq!(parse_library_feed("library:movies:az:extra", None), None);
    }

    #[tokio::test]
    async fn local_only_discovery_dedup_sort_enrichment_and_search() {
        let roots = library_scratch();
        let movies_cfg = make_local_cfg(roots.path(), "nas-movies", LocalLibraryKind::Movies);
        let tv_cfg = make_local_cfg(roots.path(), "nas-tv", LocalLibraryKind::Series);
        let movies_lib = online_lib(&movies_cfg);
        let tv_lib = online_lib(&tv_cfg);

        let (base, state, dir) =
            test_server(vec![movies_cfg, tv_cfg], SecretConfig::default()).await;

        // Seed 2 movies (1 matched with warm catalog art, 1 unmatched) + 3 episodes of 1 series.
        state
            .db
            .apply_local_scan(
                &[movies_lib],
                &[
                    LocalFileUpdate {
                        file: with_cert(
                            local_file(
                                "f-dune",
                                "nas-movies",
                                "movie",
                                "Dune",
                                Some(2021),
                                Some(438631),
                                1_700_000_100,
                            ),
                            "PG-13",
                        ),
                        units: vec![],
                        sidecars: vec![],
                        facts: None,
                    },
                    LocalFileUpdate {
                        file: local_file(
                            "f-alpha",
                            "nas-movies",
                            "movie",
                            "A Home Film",
                            Some(2024),
                            None,
                            1_700_000_050,
                        ),
                        units: vec![],
                        sidecars: vec![],
                        facts: None,
                    },
                ],
                &[],
            )
            .await
            .unwrap();

        let eps: Vec<LocalFileUpdate> = (1..=3)
            .map(|ep| LocalFileUpdate {
                file: with_cert(
                    local_file(
                        &format!("f-sev-e{ep}"),
                        "nas-tv",
                        "series",
                        "Severance",
                        Some(2022),
                        Some(95396),
                        1_700_000_200 + ep * 10,
                    ),
                    "TV-MA",
                ),
                units: vec![LocalUnit {
                    season: 1,
                    episode: ep,
                    abs_episode: None,
                    ..Default::default()
                }],
                sidecars: vec![],
                facts: None,
            })
            .collect();
        state
            .db
            .apply_local_scan(&[tv_lib], &eps, &[])
            .await
            .unwrap();

        // Warm catalog row for Dune so library feed enriches artwork without network calls.
        let mut dune_warm = crate::http::local_card(with_cert(
            local_file(
                "f-dune",
                "nas-movies",
                "movie",
                "Dune",
                Some(2021),
                Some(438631),
                1_700_000_100,
            ),
            "PG-13",
        ))
        .unwrap();
        dune_warm.ids = ExternalIds {
            tmdb: Some(438631),
            imdb: Some("tt1160419".into()),
            trakt: None,
        };
        dune_warm.poster_path = Some("/api/v1/artwork/poster/dune.jpg".into());
        dune_warm.overview = "Desert planet epic.".into();
        state.db.upsert_catalog_item(&dune_warm).await.unwrap();

        let client = reqwest::Client::new();

        // 1. /api/v1/discovery advertises library_only=true, movies+tv sections, no-store, and legacy list chips.
        let disc_resp = client
            .get(format!("{base}/api/v1/discovery"))
            .send()
            .await
            .unwrap();
        assert_eq!(disc_resp.status(), StatusCode::OK);
        assert_eq!(disc_resp.headers()["cache-control"], "private, no-store");
        let disc: DiscoveryCatalog = disc_resp.json().await.unwrap();
        let summary = disc.library.expect("library summary present");
        assert!(summary.enabled);
        assert!(summary.library_only);
        assert_eq!(summary.sections, vec!["movies", "tv"]);
        assert!(
            disc.categories
                .iter()
                .any(|c| c.id == "library:movies" && c.group == "list")
        );
        assert!(
            disc.categories
                .iter()
                .any(|c| c.id == "library:tv" && c.group == "list")
        );

        // 2. library:all collapses 3 episodes into 1 Severance card, ordered by newest mtime_ns.
        let all_resp = client
            .get(format!("{base}/api/v1/feed/library:all?page=1"))
            .send()
            .await
            .unwrap();
        assert_eq!(all_resp.status(), StatusCode::OK);
        assert_eq!(all_resp.headers()["cache-control"], "private, no-store");
        let all_page: FeedPageResponse = all_resp.json().await.unwrap();
        assert!(!all_page.has_more);
        let all_ids: Vec<&str> = all_page.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            all_ids,
            vec!["series:95396", "movie:438631", "local:f-alpha"]
        );
        assert_eq!(
            all_page.items[1].poster_path.as_deref(),
            Some("/api/v1/artwork/poster/dune.jpg")
        );
        assert_eq!(all_page.items[1].overview, "Desert planet epic.");

        // 3. A-Z sort via feed suffix and query override.
        let az_page: FeedPageResponse = client
            .get(format!("{base}/api/v1/feed/library:all:az?page=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let az_titles: Vec<&str> = az_page.items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(az_titles, vec!["A Home Film", "Dune", "Severance"]);

        let az_q: FeedPageResponse = client
            .get(format!("{base}/api/v1/feed/library:movies?page=1&sort=az"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let az_movie_titles: Vec<&str> = az_q.items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(az_movie_titles, vec!["A Home Film", "Dune"]);

        // 4. Unknown library feed returns 400.
        let bad = client
            .get(format!("{base}/api/v1/feed/library:bogus?page=1"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

        // 5. Unrestricted Search now finds unmatched local files too.
        let search_items: Vec<MediaItem> = client
            .get(format!("{base}/api/v1/search?q=Home+Film"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            search_items.iter().any(|i| i.id == "local:f-alpha"),
            "unrestricted search must include unmatched local files: {search_items:?}"
        );

        // 6. Local-only TMDb-key-free Brain still serves Series Detail + Season Episodes from local_units.
        let series_resp = client
            .get(format!("{base}/api/v1/series/95396"))
            .send()
            .await
            .unwrap();
        assert_eq!(series_resp.status(), StatusCode::OK);
        let series_detail: velvet_proto::SeriesDetailResponse = series_resp.json().await.unwrap();
        assert_eq!(series_detail.seasons.len(), 1);
        assert_eq!(series_detail.episodes.len(), 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn hybrid_brain_sets_library_only_false_and_dedupes_local_with_adapter() {
        let roots = library_scratch();
        let movies_cfg = make_local_cfg(roots.path(), "nas-movies", LocalLibraryKind::Movies);
        let movies_lib = online_lib(&movies_cfg);
        let secrets = SecretConfig {
            realdebrid_api_key: Some("rd-test-key".into()),
            ..Default::default()
        };
        let (base, state, dir) = test_server(vec![movies_cfg], secrets).await;

        state
            .db
            .apply_local_scan(
                &[movies_lib],
                &[LocalFileUpdate {
                    file: with_cert(
                        local_file(
                            "f-dune",
                            "nas-movies",
                            "movie",
                            "Dune",
                            Some(2021),
                            Some(438631),
                            1_700_000_100,
                        ),
                        "PG-13",
                    ),
                    units: vec![],
                    sidecars: vec![],
                    facts: None,
                }],
                &[],
            )
            .await
            .unwrap();

        // Also seed a Jellyfin adapter item in DB to verify adapter_browse_rows & dedup.
        let scope = AdapterScope {
            adapter_id: "jf-home".into(),
            kind: "jellyfin".into(),
            server_id: Some("srv-1".into()),
            server_name: Some("Home JF".into()),
            server_version: Some("10.9".into()),
            status: "online".into(),
            last_sync_at: Some("2026-12-28T00:00:00Z".into()),
            sync_ms: Some(5),
            item_count: 1,
            matched_count: 1,
            unmatched_count: 0,
            libraries: vec!["Movies".into()],
            library_entries: vec![],
            last_error: None,
            scope_key: "jf-home".into(),
        };
        let seen_items: HashSet<String> = ["jf-dune".to_string()].into_iter().collect();
        let seen_variants: HashSet<String> = HashSet::new();
        state
            .db
            .publish_adapter_sync(
                &scope,
                &[AdapterItemUpdate {
                    item: AdapterItem {
                        item_uid: "jf-dune".into(),
                        adapter_id: "jf-home".into(),
                        upstream_id: "up-dune".into(),
                        parent_upstream_id: None,
                        media_kind: "movie".into(),
                        title: "Dune".into(),
                        norm_title: "dune".into(),
                        year: Some(2021),
                        overview: "From Jellyfin.".into(),
                        genres: vec!["Sci-Fi".into()],
                        runtime_mins: Some(155),
                        tmdb_id: Some(438631),
                        imdb_id: None,
                        tvdb_id: None,
                        work_id: None,
                        match_state: 1,
                        poster_path: Some("/api/v1/artwork/poster/jf-dune.jpg".into()),
                        backdrop_path: None,
                        landscape_path: None,
                        clearlogo_path: None,
                        poster_has_title: true,
                        art_tag: None,
                        date_added: Some("2025-05-01T12:00:00Z".into()),
                        missing_since: None,
                        certification: Some("PG-13".into()),
                        library_keys: vec!["movies".into()],
                    },
                    units: vec![],
                    variants: vec![],
                }],
                &seen_items,
                &seen_variants,
                true,
            )
            .await
            .unwrap();

        let adapter_rows = state
            .db
            .adapter_browse_rows(&["jf-home".into()])
            .await
            .unwrap();
        assert_eq!(adapter_rows.len(), 1);
        assert_eq!(adapter_rows[0].0.item_uid, "jf-dune");

        let client = reqwest::Client::new();
        let disc: DiscoveryCatalog = client
            .get(format!("{base}/api/v1/discovery"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let summary = disc.library.expect("hybrid brain still advertises library");
        assert!(summary.enabled);
        assert!(
            !summary.library_only,
            "debrid key makes this a hybrid Brain"
        );

        // Verify EntryDeduper merges independent keys:
        // 1. Bare local + rich adapter sharing TMDb ID -> 1 card, max timestamp, richer poster.
        // 2. IMDb-only copy + TMDb+IMDb copy -> 1 card via alias bridging.
        // 3. `series:42` + `anime:42` -> 1 card via shared `tv` dedup domain.
        // 4. Two unmatched local episodes -> stay 2 distinct `local:` cards.
        let mut deduper = EntryDeduper::default();
        let bare = crate::http::local_card(with_cert(
            local_file(
                "f-dune",
                "nas-movies",
                "movie",
                "Dune",
                Some(2021),
                Some(438631),
                1_700_000_100,
            ),
            "PG",
        ))
        .unwrap();
        let mut rich = crate::adapters::media_item_from_adapter(
            &adapter_rows[0].0,
            AdaptivePalette::default(),
        );
        rich.ids.imdb = Some("tt1160419".into());
        let mut imdb_only = crate::http::local_card(with_cert(
            local_file(
                "f-dune-imdb",
                "nas-movies",
                "movie",
                "Dune",
                Some(2021),
                None,
                1_700_000_300,
            ),
            "R",
        ))
        .unwrap();
        imdb_only.ids.imdb = Some("tt1160419".into());

        deduper.insert(BrowseEntry {
            card: bare,
            added_epoch: 100,
            sort_title: None,
        });
        deduper.insert(BrowseEntry {
            card: imdb_only,
            added_epoch: 300,
            sort_title: None,
        });
        deduper.insert(BrowseEntry {
            card: rich,
            added_epoch: 200,
            sort_title: None,
        });

        let tv_show = crate::http::local_card(local_file(
            "f-tv42",
            "nas-movies",
            "series",
            "Cross Domain Show",
            Some(2023),
            Some(42),
            1_700_000_100,
        ))
        .unwrap();
        let anime_show = crate::http::local_card(local_file(
            "f-an42",
            "nas-movies",
            "anime",
            "Cross Domain Show",
            Some(2023),
            Some(42),
            1_700_000_250,
        ))
        .unwrap();
        deduper.insert(BrowseEntry {
            card: tv_show,
            added_epoch: 100,
            sort_title: None,
        });
        deduper.insert(BrowseEntry {
            card: anime_show,
            added_epoch: 250,
            sort_title: None,
        });

        let unmatched_e1 = crate::http::local_card(local_file(
            "f-u1",
            "nas-movies",
            "series",
            "Home Clips S01E01",
            None,
            None,
            1_700_000_010,
        ))
        .unwrap();
        let unmatched_e2 = crate::http::local_card(local_file(
            "f-u2",
            "nas-movies",
            "series",
            "Home Clips S01E02",
            None,
            None,
            1_700_000_020,
        ))
        .unwrap();
        // IMDb-only local episodes (no tmdb_id, no work_id) must also stay distinct so each is playable.
        let mut imdb_ep1 = crate::http::local_card(local_file(
            "f-imdb-e1",
            "nas-movies",
            "series",
            "IMDb Show S01E01",
            Some(2024),
            None,
            1_700_000_030,
        ))
        .unwrap();
        imdb_ep1.ids.imdb = Some("tt9999999".into());
        let mut imdb_ep2 = crate::http::local_card(local_file(
            "f-imdb-e2",
            "nas-movies",
            "series",
            "IMDb Show S01E02",
            Some(2024),
            None,
            1_700_000_040,
        ))
        .unwrap();
        imdb_ep2.ids.imdb = Some("tt9999999".into());

        // Richer IMDb-only `adapter:` movie must NEVER downgrade canonical `movie:` ID in either order.
        let mut canonical_movie = crate::http::local_card(local_file(
            "f-canon",
            "nas-movies",
            "movie",
            "Canonical Film",
            Some(2020),
            Some(88888),
            1_700_000_050,
        ))
        .unwrap();
        canonical_movie.ids.imdb = Some("tt8888888".into());
        let mut rich_adapter = canonical_movie.clone();
        rich_adapter.id = "adapter:wd-88888".into();
        rich_adapter.ids.tmdb = None;
        rich_adapter.poster_path = Some("/api/v1/artwork/poster/wd-88888.jpg".into());

        deduper.insert(BrowseEntry {
            card: unmatched_e1,
            added_epoch: 10,
            sort_title: None,
        });
        deduper.insert(BrowseEntry {
            card: unmatched_e2,
            added_epoch: 20,
            sort_title: None,
        });
        deduper.insert(BrowseEntry {
            card: imdb_ep1,
            added_epoch: 30,
            sort_title: None,
        });
        deduper.insert(BrowseEntry {
            card: imdb_ep2,
            added_epoch: 40,
            sort_title: None,
        });
        deduper.insert(BrowseEntry {
            card: rich_adapter,
            added_epoch: 50,
            sort_title: None,
        });
        deduper.insert(BrowseEntry {
            card: canonical_movie,
            added_epoch: 60,
            sort_title: None,
        });

        let deduped = deduper.into_vec();
        assert_eq!(
            deduped.len(),
            7,
            "Dune(1) + CrossDomain(1) + 2 unmatched + 2 IMDb-only episodes + CanonicalFilm(1)"
        );
        let canon = deduped
            .iter()
            .find(|e| e.card.ids.imdb.as_deref() == Some("tt8888888"))
            .unwrap();
        assert_eq!(
            canon.card.id, "movie:88888",
            "canonical ID must win over richer adapter: ID"
        );
        assert_eq!(
            canon.card.poster_path.as_deref(),
            Some("/api/v1/artwork/poster/wd-88888.jpg")
        );
        let dune = deduped
            .iter()
            .find(|e| e.card.ids.tmdb == Some(438631))
            .unwrap();
        assert_eq!(dune.added_epoch, 300);
        assert_eq!(
            dune.card.poster_path.as_deref(),
            Some("/api/v1/artwork/poster/jf-dune.jpg")
        );
        assert_eq!(
            dune.card.certification.as_deref(),
            Some("R"),
            "stricter certification must win across merged copies"
        );
        let cross = deduped
            .iter()
            .find(|e| e.card.ids.tmdb == Some(42))
            .unwrap();
        assert_eq!(cross.added_epoch, 250);

        assert_eq!(cross.card.kind, MediaKind::Anime);

        // Jellyfin labels the matched show as TV. Its anime work takes
        // precedence without moving the local movie out of Movies.
        let mut show = adapter_rows[0].0.clone();
        show.media_kind = "series".into();
        show.tmdb_id = Some(42);
        show.work_id = Some(
            state
                .db
                .create_work(&velvet_proto::WorkRecord::new(
                    velvet_proto::EntityKind::Cour,
                    velvet_proto::WorkDomain::Anime,
                    "Show",
                ))
                .await
                .unwrap(),
        );
        state.adapters.replace_configs(
            &[(
                "jf-home".into(),
                velvet_plugins::AdapterSecret {
                    url: "https://fixture.invalid".into(),
                    enabled: true,
                    ..Default::default()
                },
            )]
            .into(),
        );
        state
            .db
            .publish_adapter_sync(
                &scope,
                &[AdapterItemUpdate {
                    item: show,
                    units: vec![],
                    variants: vec![],
                }],
                &seen_items,
                &seen_variants,
                true,
            )
            .await
            .unwrap();
        let mut profile = Profile::everyone();
        assert_eq!(
            discovery_summary(&state, &profile).await.unwrap().sections,
            ["movies", "anime"]
        );
        let page = fetch_library_feed_page(&state, "library:anime", 1, None)
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].ids.tmdb, Some(42));
        profile.source_policy.allowed_adapter_libraries = Some(vec![]);
        assert_eq!(
            discovery_summary(&state, &profile).await.unwrap().sections,
            ["movies"]
        );

        // Verify WebDAV RFC2822 HTTP dates parse accurately.
        assert_eq!(
            parse_timestamp_epoch("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
        assert_eq!(
            parse_timestamp_epoch("2025-05-01T12:00:00Z"),
            Some(1_746_100_800)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn parental_scoping_and_pagination_filter_before_slicing() {
        let roots = library_scratch();
        let kids_cfg = make_local_cfg(roots.path(), "kids-lib", LocalLibraryKind::Movies);
        let adults_cfg = make_local_cfg(roots.path(), "adults-lib", LocalLibraryKind::Movies);
        let kids_lib = online_lib(&kids_cfg);
        let adults_lib = online_lib(&adults_cfg);
        let (_base, state, dir) =
            test_server(vec![kids_cfg, adults_cfg], SecretConfig::default()).await;

        // 35 kids movies + 5 adults movies, plus 1 shared movie present in BOTH libraries.
        let mut kids_updates: Vec<LocalFileUpdate> = (1..=35)
            .map(|i| LocalFileUpdate {
                file: with_cert(
                    local_file(
                        &format!("k-{i:02}"),
                        "kids-lib",
                        "movie",
                        &format!("Kid Movie {i:02}"),
                        Some(2020),
                        Some(1000 + i),
                        1_700_000_000 + i,
                    ),
                    "G",
                ),
                units: vec![],
                sidecars: vec![],
                facts: None,
            })
            .collect();
        kids_updates.push(LocalFileUpdate {
            file: with_cert(
                local_file(
                    "k-shared",
                    "kids-lib",
                    "movie",
                    "Shared Family Classic",
                    Some(2019),
                    Some(9999),
                    1_700_000_500,
                ),
                "PG",
            ),
            units: vec![],
            sidecars: vec![],
            facts: None,
        });
        state
            .db
            .apply_local_scan(&[kids_lib], &kids_updates, &[])
            .await
            .unwrap();

        let mut adult_updates: Vec<LocalFileUpdate> = (1..=5)
            .map(|i| LocalFileUpdate {
                file: with_cert(
                    local_file(
                        &format!("a-{i:02}"),
                        "adults-lib",
                        "movie",
                        &format!("Adult Film {i:02}"),
                        Some(2021),
                        Some(2000 + i),
                        1_700_001_000 + i,
                    ),
                    "R",
                ),
                units: vec![],
                sidecars: vec![],
                facts: None,
            })
            .collect();
        adult_updates.push(LocalFileUpdate {
            file: with_cert(
                local_file(
                    "a-shared",
                    "adults-lib",
                    "movie",
                    "Shared Family Classic",
                    Some(2019),
                    Some(9999),
                    1_700_001_500,
                ),
                "PG",
            ),
            units: vec![],
            sidecars: vec![],
            facts: None,
        });
        state
            .db
            .apply_local_scan(&[adults_lib], &adult_updates, &[])
            .await
            .unwrap();

        let kids_profile = Profile {
            id: "kids".into(),
            name: "Kids".into(),
            avatar: "star".into(),
            color: "oxblood".into(),
            source_matching: SourceMatching::Balanced,
            audio_mode: "original".into(),
            audio_language: None,
            subtitle_language: None,
            is_kids: true,
            max_maturity: Some(MaturityCeiling::Pg),
            unrated_policy: UnratedPolicy::Block,
            source_policy: SourcePolicy {
                allow_external_sources: false,
                allow_catalog_search: false,
                allowed_local_libraries: Some(vec!["kids-lib".into()]),
                allowed_adapter_libraries: Some(vec![]),
            },
            pin_required: false,
            pin_length: None,
            policy_rev: 1,
        };

        let summary = discovery_summary(&state, &kids_profile)
            .await
            .expect("kids profile sees kids-lib");
        assert!(summary.enabled);
        assert!(summary.library_only);
        assert_eq!(summary.sections, vec!["movies"]);

        // Profile with zero allowed libraries sees None.
        let blocked_profile = Profile {
            source_policy: SourcePolicy {
                allowed_local_libraries: Some(vec![]),
                allowed_adapter_libraries: Some(vec![]),
                ..kids_profile.source_policy.clone()
            },
            ..kids_profile.clone()
        };
        assert!(discovery_summary(&state, &blocked_profile).await.is_none());

        // Persist kids profile in DB and run paginated fetch under its viewer scope.
        state
            .db
            .store_profile(&StoredProfile {
                profile: kids_profile.clone(),
                playback: PlaybackPrefs::default(),
            })
            .await
            .unwrap();
        let page1 = velvet_db::viewer::scope("kids".into(), async {
            fetch_library_feed_page(&state, "library:movies", 1, None).await
        })
        .await
        .unwrap();
        let page2 = velvet_db::viewer::scope("kids".into(), async {
            fetch_library_feed_page(&state, "library:movies", 2, None).await
        })
        .await
        .unwrap();

        assert_eq!(page1.items.len(), 30);
        assert!(page1.has_more);
        assert_eq!(page2.items.len(), 6); // 35 kids + 1 shared = 36 total
        assert!(!page2.has_more);
        let all_ids: HashSet<String> = page1
            .items
            .iter()
            .chain(page2.items.iter())
            .map(|i| i.id.clone())
            .collect();
        assert_eq!(all_ids.len(), 36);
        assert!(
            all_ids.contains("movie:9999"),
            "multi-copy title allowed via kids-lib must remain visible"
        );
        assert!(
            !all_ids.contains("movie:2001"),
            "adults-lib R film must never leak"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn matched_anime_in_a_series_library_has_one_section_and_one_feed() {
        let roots = library_scratch();
        let cfg = make_local_cfg(roots.path(), "shows", LocalLibraryKind::Series);
        let lib = online_lib(&cfg);
        let (_, state, dir) = test_server(vec![cfg], SecretConfig::default()).await;
        let mut updates = Vec::new();
        for (id, prefix) in [(30991, "anime"), (555, "series")] {
            let file = local_file(
                &format!("show-{id}"),
                "shows",
                "series",
                "Show",
                None,
                Some(id),
                id,
            );
            let mut card = crate::http::local_card(file.clone()).unwrap();
            card.id = format!("{prefix}:{id}");
            card.kind = MediaKind::Anime;
            card.poster_path = Some("/api/v1/artwork/poster/show.jpg".into());
            state.db.upsert_catalog_item(&card).await.unwrap();
            updates.push(LocalFileUpdate {
                file,
                units: vec![LocalUnit {
                    season: 1,
                    episode: 1,
                    ..Default::default()
                }],
                sidecars: vec![],
                facts: None,
            });
        }
        state
            .db
            .apply_local_scan(&[lib], &updates, &[])
            .await
            .unwrap();
        let profile = Profile::everyone();
        assert_eq!(
            discovery_summary(&state, &profile).await.unwrap().sections,
            ["anime"]
        );
        let anime = fetch_library_feed_page(&state, "library:anime", 1, None)
            .await
            .unwrap();
        assert_eq!(anime.items.len(), 2);
        assert!(anime.items.iter().all(|card| card.kind == MediaKind::Anime));
        for feed in ["library:tv", "library:movies"] {
            assert!(
                fetch_library_feed_page(&state, feed, 1, None)
                    .await
                    .unwrap()
                    .items
                    .is_empty()
            );
        }
        // The scanner knows only the TMDb ID. A later alias should move
        // the show without another scan or an anime catalog card.
        let mut late = local_file("late", "shows", "series", "Late", None, Some(4321), 4321);
        late.art.poster = Some("/api/v1/artwork/poster/late.jpg".into());
        let mut card = crate::http::local_card(late.clone()).unwrap();
        card.poster_path = late.art.poster.clone();
        state.db.upsert_catalog_item(&card).await.unwrap();
        state
            .db
            .apply_local_scan(
                &[],
                &[LocalFileUpdate {
                    file: late,
                    units: vec![LocalUnit {
                        season: 1,
                        episode: 1,
                        ..Default::default()
                    }],
                    sidecars: vec![],
                    facts: None,
                }],
                &[],
            )
            .await
            .unwrap();
        let work = state
            .db
            .create_work(&velvet_proto::WorkRecord::new(
                velvet_proto::EntityKind::Cour,
                velvet_proto::WorkDomain::Anime,
                "Late",
            ))
            .await
            .unwrap();
        let mut alias = velvet_proto::EntityAlias::new("tmdb", "tv", "4321", work);
        alias.span = Some(velvet_proto::AliasSpan {
            season: Some(1),
            ep_start: Some(1),
            ep_end: Some(12),
            work_ep_start: Some(1),
        });
        alias.state = velvet_proto::AliasState::Proposed;
        state.db.upsert_alias(&alias).await.unwrap();
        assert_eq!(
            discovery_summary(&state, &profile).await.unwrap().sections,
            ["tv", "anime"]
        );
        alias.state = velvet_proto::AliasState::Confirmed;
        state.db.upsert_alias(&alias).await.unwrap();
        assert_eq!(
            discovery_summary(&state, &profile).await.unwrap().sections,
            ["anime"]
        );
        let page = fetch_library_feed_page(&state, "library:anime", 1, None)
            .await
            .unwrap();
        assert!(
            page.items
                .iter()
                .any(|item| item.ids.tmdb == Some(4321) && item.kind == MediaKind::Anime)
        );
        assert!(
            fetch_library_feed_page(&state, "library:tv", 1, None)
                .await
                .unwrap()
                .items
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn stricter_hydrated_cert_and_anime_discovery_compat() {
        let roots = library_scratch();
        let anime_cfg = make_local_cfg(roots.path(), "nas-anime", LocalLibraryKind::Anime);
        let anime_lib = online_lib(&anime_cfg);
        let (base, state, dir) = test_server(vec![anime_cfg], SecretConfig::default()).await;

        // Seed an anime file whose local inventory row carries PG, while warm catalog metadata
        // (or fresh hydration) reveals TV-MA / R.
        state
            .db
            .apply_local_scan(
                &[anime_lib],
                &[LocalFileUpdate {
                    file: with_cert(
                        local_file(
                            "a-mature",
                            "nas-anime",
                            "anime",
                            "Mature Anime",
                            Some(2022),
                            Some(77777),
                            1_700_000_100,
                        ),
                        "PG",
                    ),
                    units: vec![LocalUnit {
                        season: 1,
                        episode: 1,
                        abs_episode: Some(1),
                        ..Default::default()
                    }],
                    sidecars: vec![],
                    facts: None,
                }],
                &[],
            )
            .await
            .unwrap();

        let mut warm = crate::http::local_card(with_cert(
            local_file(
                "a-mature",
                "nas-anime",
                "anime",
                "Mature Anime",
                Some(2022),
                Some(77777),
                1_700_000_100,
            ),
            "TV-MA",
        ))
        .unwrap();
        warm.certification = Some("TV-MA".into());
        warm.poster_path = Some("/api/v1/artwork/poster/mature-anime.jpg".into());
        state.db.upsert_catalog_item(&warm).await.unwrap();

        // 1a. When native anime discovery is empty (no AniList plugin and no anime works),
        //     /api/v1/anime/discovery MUST stay empty so Android keeps base /api/v1/discovery
        //     categories (including its base `library:anime` entry).
        let client = reqwest::Client::new();
        let empty_anime_resp = client
            .get(format!("{base}/api/v1/anime/discovery"))
            .send()
            .await
            .unwrap();
        assert_eq!(empty_anime_resp.status(), StatusCode::OK);
        let empty_anime_disc: DiscoveryCatalog = empty_anime_resp.json().await.unwrap();
        assert!(
            empty_anime_disc.categories.is_empty(),
            "empty anime discovery must not be populated with only library:anime"
        );

        // 1b. Once native anime discovery is populated (e.g. a native anime work exists),
        //     /api/v1/anime/discovery prepends `library:anime` with `private, no-store` so
        //     legacy v0.6.0 Android TVs keep it when replacing base anime categories.
        state
            .db
            .create_work(&velvet_proto::WorkRecord::new(
                velvet_proto::EntityKind::Series,
                velvet_proto::WorkDomain::Anime,
                "Mature Anime",
            ))
            .await
            .unwrap();
        let anime_resp = client
            .get(format!("{base}/api/v1/anime/discovery"))
            .send()
            .await
            .unwrap();
        assert_eq!(anime_resp.status(), StatusCode::OK);
        assert_eq!(anime_resp.headers()["cache-control"], "private, no-store");
        let anime_disc: DiscoveryCatalog = anime_resp.json().await.unwrap();
        assert_eq!(
            anime_disc.categories.first().map(|c| c.id.as_str()),
            Some("library:anime")
        );
        assert!(
            anime_disc.categories.len() > 1,
            "native anime categories must follow library:anime"
        );

        // 2. A PG profile with UnratedPolicy::Allow must NOT see the title once metadata carries TV-MA.
        let pg_profile = Profile {
            id: "pg-allow".into(),
            name: "PG".into(),
            avatar: "star".into(),
            color: "oxblood".into(),
            source_matching: SourceMatching::Balanced,
            audio_mode: "original".into(),
            audio_language: None,
            subtitle_language: None,
            is_kids: false,
            max_maturity: Some(MaturityCeiling::Pg),
            unrated_policy: UnratedPolicy::Allow,
            source_policy: SourcePolicy {
                allow_external_sources: false,
                allow_catalog_search: false,
                allowed_local_libraries: Some(vec!["nas-anime".into()]),
                allowed_adapter_libraries: Some(vec![]),
            },
            pin_required: false,
            pin_length: None,
            policy_rev: 1,
        };
        state
            .db
            .store_profile(&StoredProfile {
                profile: pg_profile.clone(),
                playback: PlaybackPrefs::default(),
            })
            .await
            .unwrap();

        let page = velvet_db::viewer::scope("pg-allow".into(), async {
            fetch_library_feed_page(&state, "library:anime", 1, None).await
        })
        .await
        .unwrap();
        assert!(
            page.items.is_empty(),
            "stricter catalog/hydrated certification must be filtered for PG profile: {:?}",
            page.items
        );

        // Also verify `stricter_certification` directly preserves stricter rating across hydration merges.
        assert_eq!(
            stricter_certification(Some("PG".into()), Some("R".into())).as_deref(),
            Some("R")
        );
        assert_eq!(
            stricter_certification(Some("R".into()), Some("PG".into())).as_deref(),
            Some("R")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
