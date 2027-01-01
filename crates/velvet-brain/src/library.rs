//! Unified browsing of owned media (local libraries + enabled media-server adapters).
//!
//! Serves live, uncached, paginated `FeedPageResponse` pages for:
//! - `library:all`, `library:movies`, `library:tv`, `library:anime` (default: recently added)
//! - `library:{all,movies,tv,anime}:recent`
//! - `library:{all,movies,tv,anime}:az`
//! - `library:collections` and `library:custom:<tab id>`, sorted the same ways
//! - `library:shelf:<id>`: a smart playlist, in an order of its own (see [`playlists`])
//!
//! Home videos are in Collections or a tab only, and the titles of a library with
//! a tab of its own in that tab. Smart playlists are views: they pick from every
//! film and show the viewer may see, tabs included.
//! Files no show can list are one card per folder, which [`collection`] opens.
//!
//! [`LibraryFilter`] narrows any of them, and [`facets`] says what a section can be
//! narrowed by.
//!
//! Also computes `LibraryDiscoverySummary` for `GET /api/v1/discovery` so TVs and
//! Phone Remotes show the conditional `Library` section (and land there automatically
//! on library-only Brains with no external streaming sources).

pub(crate) mod playlists;

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Result, bail};
use chrono::DateTime;
use futures::StreamExt;
use velvet_db::adapters::{AdapterItem, AdapterVideo};
use velvet_db::local::{LocalTitleKey, push_label, same_label};
use velvet_proto::profiles::{AdapterLibraryEntry, Profile};
use velvet_proto::{
    AdapterKind, AdaptivePalette, AliasState, CollectionDetail, CollectionEntry, DiscoveryCategory,
    ExtraItem, FeedPageResponse, LibraryCustomTab, LibraryDiscoverySummary, LibraryFacetsResponse,
    LibraryShelf, LibrarySourceFacet, LibraryWatchFilter, MediaItem, MediaKind, UnitKind,
    WatchProgress, WatchReceipt,
};

use crate::BrainState;
use crate::local::LocalLibraryKind;

const LIBRARY_PAGE_SIZE: usize = 30;
const LIBRARY_MAX_PAGE_SIZE: usize = 100;
const LIBRARY_SYNC_HYDRATE_LIMIT: usize = 12;
const LIBRARY_SYNC_HYDRATE_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LibrarySection {
    All,
    Movies,
    Tv,
    Anime,
    /// Libraries of home videos without a tab of their own.
    Collections,
    /// A library with a tab of its own, by [`Tab::id`].
    Custom(String),
    /// A smart playlist, by [`playlists::Shelf::id`].
    Playlist(String),
}

impl LibrarySection {
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::All => "library",
            Self::Movies => "movies",
            Self::Tv => "tv",
            Self::Anime => "anime",
            Self::Collections => "collections",
            Self::Custom(_) => "custom",
            Self::Playlist(_) => "shelf",
        }
    }

    /// The `section` of a facets request: what follows `library:` in a feed.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(Self::All),
            "movies" => Some(Self::Movies),
            "tv" => Some(Self::Tv),
            "anime" => Some(Self::Anime),
            "collections" => Some(Self::Collections),
            _ => {
                let (kind, id) = raw.split_once(':')?;
                if id.is_empty() || id.contains(':') {
                    return None;
                }
                match kind {
                    "custom" => Some(Self::Custom(id.to_owned())),
                    "shelf" => Some(Self::Playlist(id.to_owned())),
                    _ => None,
                }
            }
        }
    }

    fn scope(&self) -> String {
        match self {
            Self::All => "all".into(),
            Self::Custom(id) => format!("custom:{id}"),
            Self::Playlist(id) => format!("shelf:{id}"),
            _ => self.as_str().into(),
        }
    }

    pub(crate) fn title(&self) -> &'static str {
        match self {
            Self::All => "My Library",
            Self::Movies => "My Movies",
            Self::Tv => "My TV Shows",
            Self::Anime => "My Anime",
            Self::Collections => "Collections",
            Self::Custom(_) | Self::Playlist(_) => "Library",
        }
    }

    fn matches_kind(&self, kind: MediaKind) -> bool {
        match self {
            Self::All | Self::Collections | Self::Custom(_) | Self::Playlist(_) => true,
            Self::Movies => kind == MediaKind::Movie,
            Self::Tv => kind == MediaKind::Series,
            Self::Anime => kind == MediaKind::Anime,
        }
    }

    /// Whether [`browse_entries`] has put its titles through [`settle_titles`].
    fn is_settled(&self) -> bool {
        matches!(self, Self::Playlist(_))
    }

    fn shelf(&self) -> Shelf {
        match self {
            Self::All | Self::Movies | Self::Tv | Self::Anime => Shelf::Main,
            Self::Collections => Shelf::Collections,
            Self::Custom(id) => Shelf::Tab(id.clone()),
            Self::Playlist(_) => Shelf::Titles,
        }
    }
}

/// Which titles are browsed together. A title is merged with its other copies
/// on the same shelf only: what a tab holds says nothing about Movies.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Shelf {
    /// All, Movies, TV Shows and Anime.
    Main,
    Collections,
    Tab(String),
    /// Every film and show of the viewer's libraries, wherever else it is shown,
    /// but no home videos. Smart playlists pick from these.
    Titles,
}

/// A library with a tab of its own that this viewer may use.
struct Tab {
    /// Without a `:`, so it fits in `library:custom:<id>:az`.
    id: String,
    label: String,
}

/// Whether a library's own id can be part of a tab's. It may hold anything.
fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// No two libraries get the same id. A plain one has a dot only between an
/// adapter and its library. The other two can't be plain: an adapter's id has no
/// `_`, and a plain key no dot.
impl Tab {
    fn local(cfg: &crate::local::LocalLibraryConfig) -> Self {
        Self {
            id: if plain_id(&cfg.id) {
                cfg.id.clone()
            } else {
                format!("local_.{}", folder_hash(&cfg.id))
            },
            label: cfg.name.clone(),
        }
    }

    fn adapter(adapter_id: &str, library: &AdapterLibraryEntry) -> Self {
        Self {
            id: if plain_id(&library.key) {
                format!("{adapter_id}.{}", library.key)
            } else {
                format!("{adapter_id}..{}", folder_hash(&library.key))
            },
            label: library.name.clone(),
        }
    }

    fn feed(&self) -> String {
        format!("library:custom:{}", self.id)
    }
}

/// The libraries this viewer may use, and where what is in them belongs.
#[derive(Default)]
struct Shelves {
    /// In the order of the settings, local libraries first.
    tabs: Vec<Tab>,
    local: HashMap<String, (crate::local::LocalLibraryKind, Shelf)>,
    /// `(adapter id, library key)` of media-server libraries with a tab.
    adapter_tabs: HashMap<(String, String), Shelf>,
}

impl Shelves {
    async fn load(state: &BrainState, profile: &Profile) -> Result<Self> {
        let mut shelves = Self::default();
        for cfg in state.local_configs() {
            if !crate::parental::local_library_allowed(profile, &cfg.id) {
                continue;
            }
            let shelf = if cfg.own_tab {
                let tab = Tab::local(&cfg);
                let shelf = Shelf::Tab(tab.id.clone());
                if cfg.enabled {
                    shelves.tabs.push(tab);
                }
                shelf
            } else if cfg.kind == crate::local::LocalLibraryKind::Videos {
                Shelf::Collections
            } else {
                Shelf::Main
            };
            shelves.local.insert(cfg.id, (cfg.kind, shelf));
        }
        let wanted: Vec<(String, Vec<String>)> = state
            .adapters
            .enabled_adapter_ids()
            .into_iter()
            .filter_map(|id| {
                let secret = state.adapters.configured(&id)?;
                let tabs = secret.tab_libraries;
                // The folders of a WebDAV server are no libraries of its own.
                (has_library_tabs(secret.kind) && !tabs.is_empty()).then_some((id, tabs))
            })
            .collect();
        if wanted.is_empty() {
            return Ok(shelves);
        }
        let scopes = state.db.adapter_scopes().await?;
        for (id, wanted) in wanted {
            let Some(scope) = scopes.iter().find(|scope| scope.adapter_id == id) else {
                continue;
            };
            for library in &scope.library_entries {
                let chosen = wanted.iter().any(|want| {
                    library.key == want.trim() || library.name.eq_ignore_ascii_case(want.trim())
                });
                if chosen {
                    let tab = Tab::adapter(&id, library);
                    let key = (id.clone(), library.key.clone());
                    shelves.adapter_tabs.insert(key, Shelf::Tab(tab.id.clone()));
                    let keys = std::slice::from_ref(&library.key);
                    if crate::parental::adapter_library_allowed(profile, &id, keys) {
                        shelves.tabs.push(tab);
                    }
                }
            }
        }
        Ok(shelves)
    }

    /// Where a media-server item is shown to this viewer, and as which home
    /// video if it is one there. It can be in several libraries, and each one
    /// counts for itself: a tab takes nothing away from Movies that Movies has as
    /// well, and neither does a library of home videos.
    fn of_adapter<'a>(
        &self,
        profile: &Profile,
        item: &'a AdapterItem,
    ) -> Vec<(Shelf, Option<&'a AdapterVideo>)> {
        if item.library_keys.is_empty() {
            let allowed = crate::parental::adapter_library_allowed(profile, &item.adapter_id, &[]);
            return allowed.then_some((Shelf::Main, None)).into_iter().collect();
        }
        let mut found: Vec<(Shelf, Option<&AdapterVideo>)> = Vec::new();
        for key in &item.library_keys {
            let keys = std::slice::from_ref(key);
            if !crate::parental::adapter_library_allowed(profile, &item.adapter_id, keys) {
                continue;
            }
            let video = item.videos.iter().find(|video| video.library == *key);
            let ordinary = match video {
                Some(_) => &Shelf::Collections,
                None => &Shelf::Main,
            };
            let place = (item.adapter_id.clone(), key.clone());
            let shelf = self.adapter_tabs.get(&place).unwrap_or(ordinary);
            // Two libraries of home videos can file it in two folders.
            let again = |(have, other): &(Shelf, Option<&AdapterVideo>)| {
                have == shelf
                    && [video, *other]
                        .iter()
                        .all(|video| video.is_none_or(|video| video.folder.is_none()))
            };
            if !found.iter().any(again) {
                found.push((shelf.clone(), video));
            }
        }
        found
    }
}

/// Whether the libraries of such a server can have a Library tab of their own.
pub(crate) fn has_library_tabs(kind: AdapterKind) -> bool {
    matches!(kind, AdapterKind::Jellyfin | AdapterKind::Plex)
}

/// A media-server item as the home video one of its libraries has it for. What
/// it may be in another library is no part of that.
fn adapter_video_card(item: &AdapterItem, video: &AdapterVideo) -> MediaItem {
    MediaItem {
        id: format!("adapter:{}", item.item_uid),
        title: video.title.clone(),
        kind: MediaKind::Movie,
        ids: Default::default(),
        work_id: None,
        ..crate::adapters::media_item_from_adapter(item, AdaptivePalette::default())
    }
}

/// What `adapter:<item>` names: the home video, if a library this viewer may use
/// has the item for one. What it is in another library has an id and progress of
/// its own.
pub(crate) fn adapter_direct_card(profile: &Profile, item: &AdapterItem) -> MediaItem {
    let video = item.videos.iter().find(|video| {
        let keys = std::slice::from_ref(&video.library);
        crate::parental::adapter_library_allowed(profile, &item.adapter_id, keys)
    });
    match video {
        Some(video) => adapter_video_card(item, video),
        None => crate::adapters::media_item_from_adapter(item, AdaptivePalette::default()),
    }
}

/// A folder of videos that no film or show stands for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Collection {
    source: CollectionSource,
    hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CollectionSource {
    Local(String),
    Adapter { id: String, library: String },
}

const COLLECTION_PREFIX: &str = "collection:";

/// Whether `id` names a folder card rather than a title.
pub(crate) fn is_collection(id: &str) -> bool {
    id.starts_with(COLLECTION_PREFIX)
}

fn folder_hash(name: &str) -> String {
    let key = format!("velvet library folder\0{name}");
    velvet_artwork::sha256_hex(key.as_bytes())[..16].to_owned()
}

impl Collection {
    /// `folder` tells the folder from every other one of its library: the name
    /// of a local one, and the id of one on a media server.
    fn new(source: CollectionSource, folder: &str) -> Self {
        Self {
            source,
            hash: folder_hash(folder),
        }
    }

    fn id(&self) -> String {
        let source = match &self.source {
            CollectionSource::Local(library) => format!("local:{library}"),
            CollectionSource::Adapter { id, library } => format!("adapter:{id}:{library}"),
        };
        format!("{COLLECTION_PREFIX}{source}:{}", self.hash)
    }

    fn parse(id: &str) -> Option<Self> {
        let (kind, rest) = id.strip_prefix(COLLECTION_PREFIX)?.split_once(':')?;
        // A hand-written local library id can hold a colon itself.
        let (source, hash) = rest.rsplit_once(':')?;
        let source = match kind {
            "local" => CollectionSource::Local(source.to_owned()),
            "adapter" => {
                let (id, library) = source.split_once(':')?;
                CollectionSource::Adapter {
                    id: id.to_owned(),
                    library: library.to_owned(),
                }
            }
            _ => return None,
        };
        (hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| Self {
            source,
            hash: hash.to_owned(),
        })
    }
}

/// The folder directly below the library that a file is in.
fn top_folder(rel_path: &str) -> Option<&str> {
    rel_path
        .split_once('/')
        .map(|(folder, _)| folder)
        .filter(|folder| !folder.is_empty())
}

/// Names as people count: `Clip 2` comes before `Clip 10`.
fn natural_key(name: &str) -> Vec<(bool, u64, String)> {
    let mut parts = Vec::new();
    let mut rest = name;
    while !rest.is_empty() {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let end = if digits > 0 {
            digits
        } else {
            rest.find(|c: char| c.is_ascii_digit())
                .unwrap_or(rest.len())
        };
        let (part, after) = rest.split_at(end);
        // Words go after numbers, and a longer number never overflows.
        parts.push(match part.parse::<u64>() {
            Ok(number) if digits > 0 => (false, number, String::new()),
            _ => (true, 0, part.to_lowercase()),
        });
        rest = after;
    }
    parts
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LibrarySort {
    Recent,
    Az,
    /// As [`browse_entries`] lists them: the order of the smart playlist.
    Listed,
}

impl LibrarySort {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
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
    let (scope, suffix) = match rest.rsplit_once(':') {
        // `library:custom:az` is the tab called `az`.
        Some(("custom" | "shelf", _)) => (rest, None),
        Some((scope, "recent")) => (scope, Some(LibrarySort::Recent)),
        Some((scope, "az")) => (scope, Some(LibrarySort::Az)),
        _ => (rest, None),
    };
    let section = LibrarySection::parse(scope)?;
    let base_sort = suffix.unwrap_or(match section {
        LibrarySection::Playlist(_) => LibrarySort::Listed,
        _ => LibrarySort::Recent,
    });
    let sort = match sort_override.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => LibrarySort::parse(raw)?,
        None => base_sort,
    };
    Some((section, sort))
}

pub(crate) fn feed_meta(feed: &str) -> Option<(String, String)> {
    let (section, _) = parse_library_feed(feed, None)?;
    Some((section.title().into(), section.as_str().into()))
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

/// An unmatched `local:<file_id>` or `adapter:<uid>` episodic file: without a TMDb
/// or work ID no series identity exists, so its card is the file itself.
fn is_episodic_direct_file(card: &MediaItem) -> bool {
    matches!(card.kind, MediaKind::Series | MediaKind::Anime)
        && is_non_canonical_id(&card.id)
        && card.ids.tmdb.is_none()
        && card.work_id.is_none_or(|w| w <= 0)
}

/// All compatible identity aliases for a browse card. Episodic direct files keep
/// their own ID, so each stays playable until a series identity exists.
fn identity_aliases(card: &MediaItem) -> Vec<String> {
    if is_episodic_direct_file(card) {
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

/// How far the viewer is through a title, counted in units: a film is one, a
/// show has one per episode in the library (specials included). What was
/// watched elsewhere of a show doesn't count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WatchState {
    units: usize,
    watched: usize,
    /// A unit has a resume point.
    paused: bool,
}

impl WatchState {
    fn completed(self) -> bool {
        self.units > 0 && self.watched >= self.units
    }

    /// Something is left to watch. A paused film still counts.
    fn unwatched(self) -> bool {
        !self.completed()
    }

    /// Started and not finished, so always [`Self::unwatched`] too.
    fn in_progress(self) -> bool {
        !self.completed() && (self.paused || self.watched > 0)
    }
}

/// One title of the viewer's library, with everything a filter can ask about.
/// Copies of the same title are merged, so each list speaks for all of them.
#[derive(Clone)]
struct BrowseEntry {
    card: MediaItem,
    added_epoch: i64,
    /// `<sorttitle>` of a title nothing but its own files describes.
    sort_title: Option<String>,
    /// `<tag>`s of its `.nfo` files. Only the user writes these.
    tags: Vec<String>,
    /// What the catalog, its server and its `.nfo` files call it together, or
    /// the `.nfo` files alone where they have precedence.
    genres: Vec<String>,
    /// Genres of `.nfo` files that have precedence over the catalog.
    nfo_genres: Vec<String>,
    /// `<country>`s of its `.nfo` files.
    countries: Vec<String>,
    /// Where its files are in their libraries, as [`playlists::path_key`]. Only
    /// read for smart playlists that ask for it, and never part of an answer.
    paths: Vec<String>,
    sources: Vec<Arc<LibrarySourceFacet>>,
    /// Every media id a copy had before it was merged, with the `(season, episode)`
    /// of that copy's files. Progress can be saved under any of these ids. The
    /// episodes are only read for [`resolve_watch_states`].
    copies: BTreeMap<String, BTreeSet<(u16, u16)>>,
    /// The folder a file stands in that is no title: with others like it, the
    /// folder is their card. On such a card, each of `copies` is a video.
    folder: Option<Arc<FolderCard>>,
    /// Set by [`resolve_watch_states`].
    watch: WatchState,
    /// The catalog has no poster for it. A local one can hide that later.
    unposted: bool,
}

struct FolderCard {
    collection: Collection,
    title: String,
    /// Home videos are shown by folder even when there is a single one.
    always: bool,
}

impl Borrow<MediaItem> for BrowseEntry {
    fn borrow(&self) -> &MediaItem {
        &self.card
    }
}

impl BrowseEntry {
    fn new(card: MediaItem, added_epoch: i64, source: Arc<LibrarySourceFacet>) -> Self {
        let copies = BTreeMap::from([(card.id.clone(), BTreeSet::new())]);
        Self {
            card,
            added_epoch,
            sort_title: None,
            tags: Vec::new(),
            genres: Vec::new(),
            nfo_genres: Vec::new(),
            countries: Vec::new(),
            paths: Vec::new(),
            sources: vec![source],
            copies,
            folder: None,
            watch: WatchState::default(),
            unposted: false,
        }
    }

    /// What the one file it was made from holds.
    fn with_episodes(mut self, episodes: Vec<(u16, u16)>) -> Self {
        self.copies
            .values_mut()
            .for_each(|own| own.extend(&episodes));
        self
    }

    fn is_folder(&self) -> bool {
        is_collection(&self.card.id)
    }

    /// `(season, episode)` of all its files, each once.
    fn episodes(&self) -> BTreeSet<(u16, u16)> {
        self.copies.values().flatten().copied().collect()
    }

    fn has_genre(&self, genre: &str) -> bool {
        self.genres.iter().any(|g| same_label(g, genre))
    }

    fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| same_label(t, tag))
    }

    fn has_source(&self, id: &str) -> bool {
        self.sources.iter().any(|s| s.id == id)
    }

    /// Settle the genres once the card is the catalog's own.
    fn settle_genres(&mut self) {
        if self.nfo_genres.is_empty() {
            let own = std::mem::take(&mut self.genres);
            push_labels(&mut self.genres, &self.card.genres);
            push_labels(&mut self.genres, &own);
        } else {
            self.genres = std::mem::take(&mut self.nfo_genres);
        }
    }

    fn alphabetical(&self) -> String {
        self.sort_title
            .as_deref()
            .unwrap_or(&self.card.title)
            .to_lowercase()
    }
}

fn push_labels(into: &mut Vec<String>, labels: &[String]) {
    // Every episode of a show brings the same list.
    if into == labels {
        return;
    }
    for label in labels {
        push_label(into, label.trim());
    }
}

/// What a Library view is narrowed to. Every part has to match. The Quick
/// Filters of `library:*` feeds fill this in from a request. They narrow a smart
/// playlist further, which has rules of its own ([`playlists`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LibraryFilter {
    pub watch: LibraryWatchFilter,
    pub genre: Option<String>,
    pub tag: Option<String>,
    /// `local:<library id>` or `adapter:<adapter id>`.
    pub source: Option<String>,
}

impl LibraryFilter {
    /// Blank values ask for nothing. `None` for a watch state there is none of.
    pub(crate) fn parse(
        watch: Option<&str>,
        genre: Option<&str>,
        tag: Option<&str>,
        source: Option<&str>,
    ) -> Option<Self> {
        fn given(raw: Option<&str>) -> Option<&str> {
            raw.map(str::trim).filter(|raw| !raw.is_empty())
        }
        Some(Self {
            watch: match given(watch) {
                Some(raw) => LibraryWatchFilter::parse(raw)?,
                None => LibraryWatchFilter::All,
            },
            genre: given(genre).map(str::to_owned),
            tag: given(tag).map(str::to_owned),
            source: given(source).map(str::to_owned),
        })
    }

    /// Whether entries need [`resolve_watch_states`] before [`Self::matches`].
    fn needs_watch_state(&self) -> bool {
        self.watch != LibraryWatchFilter::All
    }

    fn matches(&self, entry: &BrowseEntry) -> bool {
        (match self.watch {
            LibraryWatchFilter::All => true,
            LibraryWatchFilter::Unwatched => entry.watch.unwatched(),
            LibraryWatchFilter::InProgress => entry.watch.in_progress(),
        }) && self.genre.as_deref().is_none_or(|g| entry.has_genre(g))
            && self.tag.as_deref().is_none_or(|t| entry.has_tag(t))
            && self.source.as_deref().is_none_or(|s| entry.has_source(s))
    }
}

/// The newest play of one unit.
#[derive(Clone, Copy)]
struct Play {
    at: DateTime<chrono::Utc>,
    watched: bool,
    paused: bool,
}

impl Play {
    fn of(row: &WatchProgress) -> Self {
        Self {
            at: row.last_played,
            watched: row.watched,
            // The bookmarks Continue Watching offers.
            paused: velvet_db::has_resume_point(row),
        }
    }

    fn of_receipt(receipt: &WatchReceipt) -> Self {
        Self::of(&WatchProgress {
            media_id: String::new(),
            kind: MediaKind::Series,
            title: String::new(),
            season: None,
            episode: None,
            position_secs: receipt.position_secs,
            duration_secs: receipt.duration_secs,
            percent: receipt.percent,
            watched: receipt.watched,
            last_played: receipt.last_played,
        })
    }

    /// One play can be stored twice, as progress and as the receipt projected
    /// from it. Only the progress row knows the title is anime, which is watched
    /// sooner, so of two at the same time the watched one is right.
    fn newest(plays: impl Iterator<Item = Self>) -> Option<Self> {
        plays.max_by_key(|play| (play.at, play.watched))
    }
}

/// Whether a card is one thing to play: a film, or a file that stands for itself.
/// A show is never one, not even when none of its episodes are indexed.
fn is_single_unit(entry: &BrowseEntry, episodes: &BTreeSet<(u16, u16)>) -> bool {
    entry.card.kind == MediaKind::Movie
        || is_episodic_direct_file(&entry.card)
        || (is_non_canonical_id(&entry.card.id) && episodes.is_empty())
}

/// Fill in [`BrowseEntry::watch`] for the current viewer, in a fixed number of
/// queries however many entries there are. Progress may have been saved under any
/// id of a title, or against the anime work a season of it is, in that work's
/// own numbering. The newest play of a unit decides, as it does on detail pages.
///
/// Guest has no saved progress: nothing is watched, and nothing in progress.
async fn resolve_watch_states(state: &BrainState, entries: &mut [BrowseEntry]) -> Result<()> {
    let titles: Vec<_> = entries
        .iter()
        .flat_map(|entry| entry.copies.keys().map(|id| (id.as_str(), entry.card.kind)))
        .collect();
    // One list per copy, in the order of `titles`.
    let mut progress = state
        .db
        .watch_progress_for_titles(&titles)
        .await?
        .into_iter();

    let external = |movies: bool| -> Vec<String> {
        entries
            .iter()
            .filter(|entry| (entry.card.kind == MediaKind::Movie) == movies)
            .filter_map(|entry| Some(entry.card.ids.tmdb?.to_string()))
            .collect()
    };
    let mut aliases = Vec::with_capacity(2);
    for (entity, ids) in [("tv", external(false)), ("movie", external(true))] {
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let mut found = state.db.aliases_for_externals("tmdb", entity, &ids).await?;
        for list in found.values_mut() {
            list.retain(|alias| alias.state == AliasState::Confirmed);
        }
        aliases.push(found);
    }
    // The works each entry is, with the span of the show a work covers.
    let works: Vec<Vec<(i64, Option<&velvet_proto::AliasSpan>)>> = entries
        .iter()
        .map(|entry| {
            let by_kind = &aliases[usize::from(entry.card.kind == MediaKind::Movie)];
            let mut works: Vec<_> = entry
                .card
                .ids
                .tmdb
                .and_then(|id| by_kind.get(&id.to_string()))
                .into_iter()
                .flatten()
                .map(|alias| (alias.work_id, alias.span.as_ref()))
                .collect();
            if let Some(id) = entry.card.work_id.filter(|&id| id > 0)
                && !works.iter().any(|(work, _)| *work == id)
            {
                works.push((id, None));
            }
            works
        })
        .collect();
    let mut work_ids: Vec<i64> = works.iter().flatten().map(|(id, _)| *id).collect();
    work_ids.sort_unstable();
    work_ids.dedup();
    let receipts = state
        .db
        .watch_receipts_for_works(&velvet_db::viewer::current(), &work_ids)
        .await?;

    let states: Vec<WatchState> = entries
        .iter()
        .zip(&works)
        .map(|(entry, works)| {
            let rows: Vec<_> = progress.by_ref().take(entry.copies.len()).collect();
            let played: Vec<_> = works
                .iter()
                .filter_map(|(id, span)| Some((*span, receipts.get(id)?)))
                .collect();
            watch_state(entry, &rows, &played)
        })
        .collect();
    for (entry, watch) in entries.iter_mut().zip(states) {
        entry.watch = watch;
    }
    Ok(())
}

/// `progress` has the rows of each of the entry's copies, in order.
fn watch_state(
    entry: &BrowseEntry,
    progress: &[Vec<WatchProgress>],
    works: &[(Option<&velvet_proto::AliasSpan>, &Vec<WatchReceipt>)],
) -> WatchState {
    if entry.is_folder() {
        let plays: Vec<_> = progress
            .iter()
            .filter_map(|rows| Play::newest(rows.iter().map(Play::of)))
            .collect();
        return WatchState {
            units: entry.copies.len(),
            watched: plays.iter().filter(|play| play.watched).count(),
            paused: plays.iter().any(|play| play.paused),
        };
    }
    let episodes = entry.episodes();
    if is_single_unit(entry, &episodes) {
        let film = entry.card.kind == MediaKind::Movie;
        let receipts = works
            .iter()
            .flat_map(|(_, receipts)| receipts.iter())
            .filter(|r| film && r.unit_kind == UnitKind::Film);
        let play = Play::newest(
            progress
                .iter()
                .flatten()
                .filter(|row| !film || row.episode.is_none())
                .map(Play::of)
                .chain(receipts.map(Play::of_receipt)),
        );
        return WatchState {
            units: 1,
            watched: usize::from(play.is_some_and(|play| play.watched)),
            paused: play.is_some_and(|play| play.paused),
        };
    }
    let mut by_episode: HashMap<(u16, u16), Vec<Play>> = HashMap::new();
    for ((id, own), rows) in entry.copies.iter().zip(progress) {
        for row in rows {
            let play = Play::of(row);
            if let Some(key) = row.season.zip(row.episode) {
                by_episode.entry(key).or_default().push(play);
            } else if row.episode.is_none() && is_non_canonical_id(id) {
                // A file played directly is saved without numbers of its own.
                for key in own {
                    by_episode.entry(*key).or_default().push(play);
                }
            }
        }
    }
    let mut state = WatchState {
        units: episodes.len(),
        ..WatchState::default()
    };
    for (season, episode) in episodes {
        let native = works.iter().flat_map(|(span, receipts)| {
            let unit = velvet_db::crosswalk_span_unit(*span, season, episode);
            receipts
                .iter()
                .filter(move |r| match r.unit_kind {
                    UnitKind::Episode => {
                        unit.is_some_and(|unit| r.covers(Some(1), unit) || r.covers(None, unit))
                    }
                    // A special keeps the number the show gives it. One without a
                    // season is the work's own, and none of the show's.
                    UnitKind::Special => season == 0 && r.covers(Some(0), u32::from(episode)),
                    _ => false,
                })
                .map(Play::of_receipt)
        });
        let own = by_episode.get(&(season, episode)).into_iter().flatten();
        let play = Play::newest(own.copied().chain(native));
        if let Some(play) = play {
            state.watched += usize::from(play.watched);
            state.paused |= play.paused;
        }
    }
    state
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
    push_labels(&mut existing.tags, &incoming.tags);
    push_labels(&mut existing.genres, &incoming.genres);
    push_labels(&mut existing.nfo_genres, &incoming.nfo_genres);
    push_labels(&mut existing.countries, &incoming.countries);
    existing.paths.extend(incoming.paths);
    for source in incoming.sources {
        if !existing.has_source(&source.id) {
            existing.sources.push(source);
        }
    }
    for (id, episodes) in incoming.copies {
        existing.copies.entry(id).or_default().extend(episodes);
    }
    let cert = stricter_certification(
        existing.card.certification.clone(),
        incoming.card.certification.clone(),
    );
    let anime = existing.card.kind == MediaKind::Anime || incoming.card.kind == MediaKind::Anime;
    // One copy that can play is enough, whichever card is kept.
    let owned = existing.card.owned.max(incoming.card.owned);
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
    existing.card.owned = owned;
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

/// Policy for a single title. A hybrid viewer's preference must never empty
/// an unowned Discovery title, even on a direct request for a later page.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EpisodeScope {
    Catalog,
    PreferOwned,
    Owned,
}

impl EpisodeScope {
    pub(crate) fn for_viewer(state: &BrainState, profile: &Profile, requested: bool) -> Self {
        if !state.has_local_libraries() && !state.adapters.has_enabled_adapters() {
            return Self::Catalog;
        }
        if !crate::parental::external_sources_allowed(profile)
            || !state.has_external_streaming_source()
        {
            Self::Owned
        } else if requested {
            Self::PreferOwned
        } else {
            Self::Catalog
        }
    }

    pub(crate) fn restrict(self, owns_any: bool) -> bool {
        self == Self::Owned || (self == Self::PreferOwned && owns_any)
    }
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

    let shelves = Shelves::load(state, profile).await.ok()?;
    let playlists = state.library_shelves().await;
    let wanted: Vec<Shelf> = [Shelf::Main, Shelf::Collections]
        .into_iter()
        .chain(shelves.tabs.iter().map(|tab| Shelf::Tab(tab.id.clone())))
        .chain((!playlists.is_empty()).then_some(Shelf::Titles))
        .collect();
    let needs = Needs::of(playlists.iter().map(|shelf| &*shelf.playlist));
    let mut found = browse_shelves(state, profile, &shelves, &wanted, needs)
        .await
        .ok()?;
    let playlists = if playlists.is_empty() {
        Vec::new()
    } else {
        let mut titles = found.pop().unwrap_or_default();
        settle_titles(state, profile, &mut titles, needs)
            .await
            .ok()?;
        let now = playlists::Now::current();
        playlists
            .into_iter()
            .filter(|shelf| titles.iter().any(|t| shelf.playlist.matches(t, &now)))
            .map(|shelf| LibraryShelf {
                feed: format!("library:shelf:{}", shelf.id),
                label: shelf.playlist.label.clone(),
                id: shelf.id,
            })
            .collect()
    };
    let mut filled = Vec::new();
    for mut entries in found {
        retain_permitted(state, profile, &mut entries).await.ok()?;
        filled.push(entries);
    }
    let mut filled = filled.into_iter();
    let entries = filled.next().unwrap_or_default();
    let has_collections = filled.next().is_some_and(|entries| !entries.is_empty());
    let custom_tabs = shelves
        .tabs
        .iter()
        .zip(filled)
        .filter(|(_, entries)| !entries.is_empty())
        .map(|(tab, _)| LibraryCustomTab {
            id: tab.id.clone(),
            label: tab.label.clone(),
            feed: tab.feed(),
        })
        .collect();
    let sections = [
        LibrarySection::Movies,
        LibrarySection::Tv,
        LibrarySection::Anime,
    ]
    .into_iter()
    .filter(|section| {
        entries
            .iter()
            .any(|entry| section.matches_kind(entry.card.kind))
    })
    .map(|section| section.as_str().to_owned())
    .collect();

    let library_only = EpisodeScope::for_viewer(state, profile, false) == EpisodeScope::Owned;

    Some(LibraryDiscoverySummary {
        enabled: true,
        library_only,
        sections,
        custom_tabs,
        has_collections,
        shelves: playlists,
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
        // Older clients have nowhere to show a library that is in no section.
        let mut apart = !summary.custom_tabs.is_empty() || summary.has_collections;
        for cfg in state.local_configs() {
            if !cfg.enabled || !crate::parental::local_library_allowed(profile, &cfg.id) {
                continue;
            }
            if cfg.own_tab {
                apart = true;
                continue;
            }
            match cfg.kind {
                crate::local::LocalLibraryKind::Videos => apart = true,
                crate::local::LocalLibraryKind::Movies => saw_movies = true,
                crate::local::LocalLibraryKind::Series => saw_tv = true,
                crate::local::LocalLibraryKind::Anime => saw_anime = true,
                crate::local::LocalLibraryKind::Mixed => {
                    saw_movies = true;
                    saw_tv = true;
                }
            }
        }
        if !apart && !saw_movies && !saw_tv && !saw_anime {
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

/// Drop what household wrestling visibility and the profile's parental limits hide.
/// Discovery, feeds and facets all go through here, so none of them counts or
/// names a title another one leaves out.
async fn retain_permitted(
    state: &BrainState,
    profile: &Profile,
    entries: &mut Vec<BrowseEntry>,
) -> Result<()> {
    crate::wrestling::retain_visible_works(state, entries).await;
    if !profile.is_restricted() {
        return Ok(());
    }
    // An anime's work can have a rating of its own, and it can be the one that
    // blocks it. A feed page links its cards too, but only once it is sliced.
    let unlinked: Vec<&str> = entries
        .iter()
        .filter(|entry| entry.card.kind == MediaKind::Anime && entry.card.work_id.is_none())
        .map(|entry| entry.card.id.as_str())
        .collect();
    let linked = state.db.native_work_ids_for_cards(&unlinked).await?;
    for entry in entries.iter_mut() {
        if entry.card.work_id.is_none() {
            entry.card.work_id = linked.get(&entry.card.id).copied();
        }
    }
    state
        .filter_cards(profile, vec![entries])
        .await
        .map_err(|_| anyhow::anyhow!("library eligibility unavailable"))
}

/// What one Library section can be narrowed by, from the titles this viewer may
/// see in it right now. Never cached: a blocked title must not show through as a
/// genre, tag or source of its own.
pub(crate) async fn facets(
    state: &Arc<BrainState>,
    profile: &Profile,
    section: LibrarySection,
) -> Result<LibraryFacetsResponse> {
    let blocked = HashSet::new();
    let needs = Needs::default();
    let (mut entries, _) = browse_entries(state, profile, &section, needs, &blocked).await?;
    entries.retain(|entry| section.matches_kind(entry.card.kind));
    if !section.is_settled() {
        retain_permitted(state, profile, &mut entries).await?;
    }
    fn distinct<'a>(labels: impl Iterator<Item = &'a String>) -> Vec<String> {
        let mut found: HashMap<String, &String> = HashMap::new();
        for label in labels {
            found.entry(label.to_lowercase()).or_insert(label);
        }
        let mut found: Vec<_> = found.into_iter().collect();
        found.sort_unstable();
        found.into_iter().map(|(_, label)| label.clone()).collect()
    }
    let mut sources: Vec<LibrarySourceFacet> = Vec::new();
    for source in entries.iter().flat_map(|entry| &entry.sources) {
        if !sources.iter().any(|have| have.id == source.id) {
            sources.push(LibrarySourceFacet::clone(source));
        }
    }
    sources.sort_by_cached_key(|source| (source.label.to_lowercase(), source.id.clone()));
    Ok(LibraryFacetsResponse {
        section: section.scope(),
        genres: distinct(entries.iter().flat_map(|entry| &entry.genres)),
        tags: distinct(entries.iter().flat_map(|entry| &entry.tags)),
        sources,
    })
}

/// What [`browse_shelves`] only reads when something asks about it.
#[derive(Clone, Copy, Default)]
struct Needs {
    /// Which episodes each show has, for [`resolve_watch_states`].
    watch: bool,
    /// [`BrowseEntry::paths`], on [`Shelf::Titles`].
    paths: bool,
}

impl Needs {
    fn of<'a>(playlists: impl Iterator<Item = &'a playlists::Playlist>) -> Self {
        playlists.fold(Self::default(), |needs, playlist| Self {
            watch: needs.watch || playlist.needs_watch_state(),
            paths: needs.paths || playlist.needs_paths(),
        })
    }
}

/// Make [`Shelf::Titles`] ready for the rules of smart playlists: no folders,
/// nothing the viewer may not see, and each title as it is shown.
async fn settle_titles(
    state: &BrainState,
    profile: &Profile,
    titles: &mut Vec<BrowseEntry>,
    needs: Needs,
) -> Result<()> {
    titles.retain(|title| !title.is_folder());
    retain_permitted(state, profile, titles).await?;
    if needs.watch {
        resolve_watch_states(state, titles).await?;
    }
    state
        .overlay_local_nfo(profile, titles.iter_mut().map(|title| &mut title.card))
        .await;
    Ok(())
}

/// The titles of a smart playlist, with its name. One that has nothing for this
/// viewer is nameless, just like one that doesn't exist. Its titles are settled
/// already ([`settle_titles`]). `blocked` has the media ids of titles to do without.
async fn playlist_entries(
    state: &Arc<BrainState>,
    profile: &Profile,
    id: &str,
    needs: Needs,
    blocked: &HashSet<String>,
) -> Result<(Vec<BrowseEntry>, Option<String>)> {
    let shelves = state.library_shelves().await;
    let Some(shelf) = shelves.into_iter().find(|shelf| shelf.id == id) else {
        return Ok((Vec::new(), None));
    };
    let own = Needs::of(std::iter::once(&*shelf.playlist));
    let needs = Needs {
        watch: needs.watch || own.watch,
        paths: own.paths,
    };
    let places = Shelves::load(state, profile).await?;
    let wanted = [Shelf::Titles];
    let mut found = browse_shelves(state, profile, &places, &wanted, needs).await?;
    let mut titles = found.pop().unwrap_or_default();
    titles.retain(|title| !title.copies.keys().any(|id| blocked.contains(id)));
    settle_titles(state, profile, &mut titles, needs).await?;
    let now = playlists::Now::current();
    if shelf.playlist.needs_scores() {
        titles.retain(|title| shelf.playlist.matches(title, &now));
        resolve_scores(state, &mut titles).await;
    }
    let titles = shelf.playlist.select(&shelf.id, titles, &now);
    let label = (!titles.is_empty()).then(|| shelf.playlist.label.clone());
    Ok((titles, label))
}

/// Rate anime the way a page shows them, by the AniList work this viewer is at.
/// One that isn't linked yet has no score, and linking it starts here: it may
/// never get onto a page without one.
async fn resolve_scores(state: &Arc<BrainState>, titles: &mut [BrowseEntry]) {
    let (shown, mut cards): (Vec<_>, Vec<_>) = titles
        .iter_mut()
        .filter(|title| title.card.kind == MediaKind::Anime)
        .map(|title| {
            let card = title.card.clone();
            (&mut title.card, card)
        })
        .unzip();
    crate::anime_enrich::refresh_crosswalk_ratings(state, &mut cards, Some(state)).await;
    for (shown, card) in shown.into_iter().zip(cards) {
        (shown.rating, shown.rating_source) = (card.rating, card.rating_source);
    }
}

/// The titles on the shelf of one section, with what the section is called.
/// Only a smart playlist goes by `blocked` ([`playlist_entries`]).
async fn browse_entries(
    state: &Arc<BrainState>,
    profile: &Profile,
    section: &LibrarySection,
    needs: Needs,
    blocked: &HashSet<String>,
) -> Result<(Vec<BrowseEntry>, String)> {
    if let LibrarySection::Playlist(id) = section {
        let (entries, label) = playlist_entries(state, profile, id, needs, blocked).await?;
        return Ok((entries, label.unwrap_or_else(|| section.title().to_owned())));
    }
    let shelves = Shelves::load(state, profile).await?;
    let title = match section {
        LibrarySection::Custom(id) => shelves.tabs.iter().find(|tab| tab.id == *id),
        _ => None,
    }
    .map_or_else(|| section.title().to_owned(), |tab| tab.label.clone());
    let wanted = [section.shelf()];
    let mut found = browse_shelves(state, profile, &shelves, &wanted, needs).await?;
    Ok((found.pop().unwrap_or_default(), title))
}

/// Discovery and feeds must classify the same permitted, deduplicated titles
/// before filtering by section or slicing a page. Never hydrate over the network here.
/// One list per shelf in `wanted`, in that order.
async fn browse_shelves(
    state: &BrainState,
    profile: &Profile,
    shelves: &Shelves,
    wanted: &[Shelf],
    needs: Needs,
) -> Result<Vec<Vec<BrowseEntry>>> {
    let mut dedupers: Vec<EntryDeduper> = wanted.iter().map(|_| EntryDeduper::default()).collect();
    // Videos in folders of a media server. One can be in two folders, and is no
    // copy of itself then.
    let mut filed: Vec<Vec<BrowseEntry>> = wanted.iter().map(|_| Vec::new()).collect();
    let titles_at = wanted.iter().position(|want| *want == Shelf::Titles);

    // 1. Live online local library files (filtered by library allowlist before dedup).
    if state.has_local_libraries() {
        let rows = state.db.local_browse_rows().await?;
        let unnumbered = state.db.local_unnumbered_files().await?;
        let mut episodes = if needs.watch {
            state.db.local_episode_numbers().await?
        } else {
            HashMap::new()
        };
        let sources: HashMap<String, Arc<LibrarySourceFacet>> = state
            .local_configs()
            .into_iter()
            .map(|cfg| {
                let source = LibrarySourceFacet {
                    id: format!("local:{}", cfg.id),
                    label: cfg.name,
                };
                (cfg.id, Arc::new(source))
            })
            .collect();
        for mut row in rows {
            // Not one of the viewer's libraries.
            let Some((kind, shelf)) = shelves.local.get(&row.file.library_id) else {
                continue;
            };
            let unlisted = row.file.match_state == 0 && unnumbered.contains(&row.file.file_id);
            let video = *kind == LocalLibraryKind::Videos;
            let folder = (video
                || (unlisted
                    && matches!(kind, LocalLibraryKind::Series | LocalLibraryKind::Anime)))
            .then(|| top_folder(&row.file.rel_path))
            .flatten()
            .map(|name| {
                let library = CollectionSource::Local(row.file.library_id.clone());
                Arc::new(FolderCard {
                    collection: Collection::new(library, name),
                    title: name.to_owned(),
                    always: video,
                })
            });
            let own = wanted.iter().position(|want| want == shelf);
            let titles = titles_at.filter(|_| !video);
            if own.is_none() && titles.is_none() {
                continue;
            }
            let path =
                (titles.is_some() && needs.paths).then(|| playlists::path_key(&row.file.rel_path));
            let added_epoch = local_added_epoch(row.file.revision.mtime_ns, &row.indexed_at);
            let sort_title = match row.file.local_show_id.as_deref() {
                Some(id) => state
                    .db
                    .local_show_view(id)
                    .and_then(|view| view.show.sort_title.clone()),
                None if row.file.match_state == 0 => row.file.nfo.sort_title.clone(),
                None => None,
            };
            let enabled = state.local_config(&row.file.library_id).is_some();
            let numbered = !unnumbered.contains(&row.file.file_id);
            let source = sources
                .get(&row.file.library_id)
                .cloned()
                .unwrap_or_else(|| {
                    Arc::new(LibrarySourceFacet {
                        id: format!("local:{}", row.file.library_id),
                        label: row.file.library_id.clone(),
                    })
                });
            let nfo = &mut row.file.nfo;
            let tags = std::mem::take(&mut nfo.tags);
            let genres = std::mem::take(&mut nfo.genres);
            let countries = std::mem::take(&mut nfo.countries);
            let nfo_wins = state.nfo_wins(&row.file.library_id, row.file.nfo.locked);
            let episodes = episodes.remove(&row.file.file_id).unwrap_or_default();
            let Some(mut card) = state.local_file_card(row.file) else {
                continue;
            };
            if folder.is_some() && *kind == LocalLibraryKind::Anime {
                card.kind = MediaKind::Anime;
            }
            // A show's page can't list a file without an episode number. A
            // file that is its own card plays from there.
            card.owned = Some(enabled && (numbered || is_non_canonical_id(&card.id)));
            let mut entry = BrowseEntry::new(card, added_epoch, source).with_episodes(episodes);
            entry.sort_title = sort_title;
            entry.tags = tags;
            entry.countries = countries;
            if nfo_wins {
                entry.nfo_genres = genres;
            } else {
                entry.genres = genres;
            }
            entry.folder = folder;
            if let Some(at) = titles {
                let mut title = entry.clone();
                title.paths.extend(path);
                dedupers[at].insert(title);
            }
            if let Some(at) = own {
                dedupers[at].insert(entry);
            }
        }
    }

    // 2. Live enabled media-server adapter items (filtered by adapter library allowlist before dedup).
    let enabled_adapters = state.adapters.enabled_adapter_ids();
    if !enabled_adapters.is_empty() {
        let online = state.adapters.available_inventory(&state.db).await?;
        let rows = state.db.adapter_browse_rows(&enabled_adapters).await?;
        let unnumbered = state.db.adapter_unnumbered_items().await?;
        let mut episodes = if needs.watch {
            state.db.adapter_episode_numbers().await?
        } else {
            HashMap::new()
        };
        let sources: HashMap<&str, Arc<LibrarySourceFacet>> = state
            .adapters
            .source_names(&state.db, &enabled_adapters)
            .await?
            .into_iter()
            .zip(&enabled_adapters)
            .map(|(label, id)| {
                let source = LibrarySourceFacet {
                    id: format!("adapter:{id}"),
                    label,
                };
                (id.as_str(), Arc::new(source))
            })
            .collect();
        // Only these say where a file is.
        let webdav: Vec<&str> = enabled_adapters
            .iter()
            .filter(|id| {
                let secret = state.adapters.configured(id);
                secret.is_some_and(|secret| secret.kind == AdapterKind::Webdav)
            })
            .map(String::as_str)
            .collect();
        for (item, indexed_at) in rows {
            let places = shelves.of_adapter(profile, &item);
            let title = titles_at.filter(|_| places.iter().any(|(_, video)| video.is_none()));
            let places: Vec<(usize, Option<&AdapterVideo>)> = places
                .into_iter()
                .filter_map(|(shelf, video)| {
                    Some((wanted.iter().position(|want| *want == shelf)?, video))
                })
                .collect();
            if places.is_empty() && title.is_none() {
                continue;
            }
            let Some(source) = sources.get(item.adapter_id.as_str()).cloned() else {
                continue;
            };
            let added_epoch = adapter_added_epoch(item.date_added.as_deref(), &indexed_at);
            let mut card =
                crate::adapters::media_item_from_adapter(&item, AdaptivePalette::default());
            card.owned = Some(
                online.contains_key(&item.adapter_id)
                    && (!unnumbered.contains(&item.item_uid) || is_non_canonical_id(&card.id)),
            );
            let episodes = episodes.remove(&item.item_uid).unwrap_or_default();
            let mut entry = BrowseEntry::new(card, added_epoch, source).with_episodes(episodes);
            entry.genres = item.genres.clone();
            if let Some(at) = title {
                let mut title = entry.clone();
                if needs.paths && webdav.contains(&item.adapter_id.as_str()) {
                    title.paths.push(playlists::path_key(&item.upstream_id));
                }
                dedupers[at].insert(title);
            }
            for (at, video) in places {
                let mut entry = entry.clone();
                let Some(video) = video else {
                    dedupers[at].insert(entry);
                    continue;
                };
                entry.card = MediaItem {
                    owned: Some(online.contains_key(&item.adapter_id)),
                    ..adapter_video_card(&item, video)
                };
                entry.copies = BTreeMap::from([(entry.card.id.clone(), BTreeSet::new())]);
                let Some(folder) = &video.folder else {
                    dedupers[at].insert(entry);
                    continue;
                };
                let source = CollectionSource::Adapter {
                    id: item.adapter_id.clone(),
                    library: video.library.clone(),
                };
                entry.folder = Some(Arc::new(FolderCard {
                    collection: Collection::new(source, &folder.id),
                    title: folder.name.clone(),
                    always: true,
                }));
                filed[at].push(entry);
            }
        }
    }

    let mut out = Vec::with_capacity(wanted.len());
    for (deduper, mut entries) in dedupers.into_iter().zip(filed) {
        entries.extend(deduper.into_vec());
        let mut entries = group_folders(state, profile, entries).await?;
        enrich_entries(state, &mut entries).await?;
        for entry in &mut entries {
            entry.unposted = entry.card.poster_path.is_none();
        }
        out.push(entries);
    }
    Ok(out)
}

/// Put files that are no title of their own behind a card of their folder: every
/// home video, and elsewhere two files or more. What the viewer may not see is
/// dropped first, so a folder never counts or shows it.
async fn group_folders(
    state: &BrainState,
    profile: &Profile,
    entries: Vec<BrowseEntry>,
) -> Result<Vec<BrowseEntry>> {
    let (filed, mut rest): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|entry| entry.folder.is_some());
    if filed.is_empty() {
        return Ok(rest);
    }
    let mut filed = filed;
    retain_permitted(state, profile, &mut filed).await?;
    let mut folders: HashMap<Collection, Vec<BrowseEntry>> = HashMap::new();
    for entry in filed {
        let key = entry.folder.as_ref().expect("filed in a folder");
        folders
            .entry(key.collection.clone())
            .or_default()
            .push(entry);
    }
    for (collection, mut files) in folders {
        let folder = files[0].folder.clone().expect("filed in a folder");
        if files.len() < 2 && !folder.always {
            rest.append(&mut files);
            continue;
        }
        files.sort_by_cached_key(|f| (natural_key(&f.card.title), f.card.id.clone()));
        rest.push(folder_entry(collection, &folder.title, files));
    }
    Ok(rest)
}

fn folder_entry(collection: Collection, title: &str, files: Vec<BrowseEntry>) -> BrowseEntry {
    let count = files.len();
    let first = |path: fn(&MediaItem) -> &Option<String>| {
        files.iter().find_map(|file| path(&file.card).clone())
    };
    let poster = first(|card| &card.poster_path);
    let card = MediaItem {
        id: collection.id(),
        title: title.to_owned(),
        poster_has_title: files
            .iter()
            .any(|file| file.card.poster_path == poster && file.card.poster_has_title),
        overview: format!("{count} video{}", if count == 1 { "" } else { "s" }),
        poster_path: poster,
        backdrop_path: first(|card| &card.backdrop_path),
        landscape_path: first(|card| &card.landscape_path),
        certification: files.iter().fold(None, |strictest, file| {
            stricter_certification(strictest, file.card.certification.clone())
        }),
        // Otherwise a folder of clips looks like the first of them.
        ids: Default::default(),
        year: None,
        premiered: None,
        runtime_mins: None,
        clearlogo_path: None,
        genres: vec![],
        owned: files.iter().map(|file| file.card.owned).max().flatten(),
        ..files[0].card.clone()
    };
    let mut files = files.into_iter();
    let mut entry = files.next().expect("a folder has files");
    entry.card = card;
    entry.sort_title = None;
    for file in files {
        entry.added_epoch = entry.added_epoch.max(file.added_epoch);
        push_labels(&mut entry.tags, &file.tags);
        push_labels(&mut entry.genres, &file.genres);
        push_labels(&mut entry.nfo_genres, &file.nfo_genres);
        push_labels(&mut entry.countries, &file.countries);
        entry.copies.extend(file.copies);
    }
    entry
}

/// Classify and describe entries from what is stored. Never hydrates over the network.
async fn enrich_entries(state: &BrainState, all: &mut [BrowseEntry]) -> Result<()> {
    // 3. Batch-enrich from warm `catalog_items` (zero network calls) so matched titles
    //    immediately pick up local cached posters, backdrops, clearlogos, ratings & palettes.
    let mut lookup_ids: Vec<String> = all
        .iter()
        .filter(|e| !is_non_canonical_id(&e.card.id) && !e.is_folder())
        .map(|e| e.card.id.clone())
        .collect();
    // A show in a series folder may be catalogued under anime:<tmdb>,
    // or as kind=anime on series:<tmdb>. Movies have a separate ID space.
    for entry in all.iter() {
        if entry.card.id.starts_with("series:")
            && let Some(id) = entry.card.ids.tmdb
        {
            lookup_ids.push(format!("anime:{id}"));
        }
    }
    if !lookup_ids.is_empty() {
        let refs: Vec<&str> = lookup_ids.iter().map(String::as_str).collect();
        if let Ok(warm) = state.db.get_catalog_items(&refs).await {
            for entry in all.iter_mut() {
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
                    merged.owned = entry.card.owned;
                    entry.card = merged;
                }
            }
        }
    }

    all.iter_mut().for_each(BrowseEntry::settle_genres);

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
        return Ok(());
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
    for entry in all.iter_mut() {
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
    Ok(())
}

/// Equal titles are told apart by their ids, so pages always fit together.
fn sort_entries(entries: &mut [BrowseEntry], sort: LibrarySort) {
    match sort {
        LibrarySort::Listed => {}
        LibrarySort::Recent => entries.sort_by(|a, b| {
            b.added_epoch
                .cmp(&a.added_epoch)
                .then_with(|| {
                    a.card
                        .title
                        .to_lowercase()
                        .cmp(&b.card.title.to_lowercase())
                })
                .then_with(|| a.card.id.cmp(&b.card.id))
        }),
        LibrarySort::Az => entries.sort_by(|a, b| {
            a.alphabetical()
                .cmp(&b.alphabetical())
                .then_with(|| b.card.year.cmp(&a.card.year))
                .then_with(|| a.card.id.cmp(&b.card.id))
        }),
    }
}

/// Live unified Library feed page. Never written to `brain_kv` or in-memory
/// feed cache so rescans, syncs, parental changes, and progress reflect immediately.
pub(crate) async fn fetch_library_feed_page(
    state: &Arc<BrainState>,
    feed: &str,
    page: u32,
    page_size: Option<u32>,
    sort_override: Option<&str>,
    filter: &LibraryFilter,
) -> Result<FeedPageResponse> {
    let Some((section, sort)) = parse_library_feed(feed, sort_override) else {
        bail!("unknown library feed");
    };
    let page = page.max(1);
    let page_size = page_size.map_or(LIBRARY_PAGE_SIZE, |size| {
        (size as usize).clamp(1, LIBRARY_MAX_PAGE_SIZE)
    });
    let profile = state
        .content_profile()
        .await
        .map_err(|_| anyhow::anyhow!("profile unavailable"))?;

    // What a title is rated can first come to light as its page is put together. One
    // that is blocked then must not have counted on a shelf, named it or used up its
    // limit, so the shelf is made again without it. What takes its place can turn out
    // the same way, so this goes on until a page holds. Every round either blocks a
    // title or asks about one for the first time, so it ends.
    let wanted = WantedPage {
        feed,
        section,
        sort,
        page,
        page_size,
        filter,
    };
    let mut learned = Learned::default();
    loop {
        if let Some(response) = library_feed_page(state, &profile, &wanted, &mut learned).await? {
            return Ok(response);
        }
    }
}

/// What the rounds of making one page have found out.
#[derive(Default)]
struct Learned {
    /// Media ids of titles that turned out to be blocked, under every id they have.
    blocked: HashSet<String>,
    /// Card ids that hydration was tried for.
    asked: HashSet<String>,
}

struct WantedPage<'a> {
    feed: &'a str,
    section: LibrarySection,
    sort: LibrarySort,
    page: u32,
    page_size: usize,
    filter: &'a LibraryFilter,
}

/// A page, or nothing when it has to be made again with what was `learned`. Only a
/// smart playlist ever has to be.
async fn library_feed_page(
    state: &Arc<BrainState>,
    profile: &Profile,
    wanted: &WantedPage<'_>,
    learned: &mut Learned,
) -> Result<Option<FeedPageResponse>> {
    let WantedPage {
        feed,
        ref section,
        sort,
        page,
        page_size,
        filter,
    } = *wanted;
    let settled = section.is_settled();
    let needs = Needs {
        watch: filter.needs_watch_state(),
        paths: false,
    };
    let (mut all, title) = browse_entries(state, profile, section, needs, &learned.blocked).await?;
    all.retain(|entry| section.matches_kind(entry.card.kind));
    if filter.needs_watch_state() && !settled {
        resolve_watch_states(state, &mut all).await?;
    }
    // Before anything is counted: pages hold only what matches.
    all.retain(|entry| filter.matches(entry));

    // A local poster must not hide that TMDb was never asked for its own.
    let unposted: std::collections::HashSet<String> = all
        .iter()
        .filter(|entry| entry.unposted)
        .map(|entry| entry.card.id.clone())
        .collect();
    if !settled {
        state
            .overlay_local_nfo(profile, all.iter_mut().map(|entry| &mut entry.card))
            .await;
    }

    // 4. Deterministic sort before parental filtering & pagination.
    sort_entries(&mut all, sort);

    // 5. Apply household wrestling visibility & profile parental filtering BEFORE slicing
    //    so restricted/non-wrestling views never see short pages while `has_more` is true.
    if !settled {
        retain_permitted(state, profile, &mut all).await?;
    }

    let total_results = settled.then(|| u32::try_from(all.len()).unwrap_or(u32::MAX));
    let start = (page as usize - 1).saturating_mul(page_size);
    let has_more = all.len() > start.saturating_add(page_size);
    let mut all: Vec<_> = all.into_iter().skip(start).take(page_size).collect();
    let mut folders: Vec<BrowseEntry> = all
        .iter()
        .filter(|entry| entry.is_folder())
        .cloned()
        .collect();
    if !filter.needs_watch_state() {
        resolve_watch_states(state, &mut folders).await?;
    }
    // Under every id a copy has, as hydration can change the one of the card.
    let copies: Vec<Vec<String>> = (all.iter().filter(|_| settled))
        .map(|entry| entry.copies.keys().cloned().collect())
        .collect();
    let mut items: Vec<MediaItem> = all.drain(..).map(|entry| entry.card).collect();

    // 6. Bounded inline + background hydration for matched cards still missing artwork
    //    (e.g., freshly scanned local files with a TMDb id but no catalog_items row yet).
    let unhydrated: Vec<(usize, String, MediaKind, Option<u64>)> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            if !unposted.contains(&item.id) || learned.asked.contains(&item.id) {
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
    // A page that is made again is only shown once all of it was asked about.
    let remade = !learned.blocked.is_empty();
    let mut unasked = false;
    if !unhydrated.is_empty() {
        attempted_hydrate = true;
        let sync_count = unhydrated.len().min(LIBRARY_SYNC_HYDRATE_LIMIT);
        let remainder: Vec<(String, MediaKind, Option<u64>)> = unhydrated
            .iter()
            .skip(sync_count)
            .map(|(_, id, kind, tmdb)| (id.clone(), *kind, *tmdb))
            .collect();
        let sync_batch: Vec<_> = unhydrated.into_iter().take(sync_count).collect();
        (learned.asked).extend(sync_batch.iter().map(|(_, id, _, _)| id.clone()));
        unasked = remade && !remainder.is_empty();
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
                    fresh.owned = prev.owned;
                    items[idx] = fresh;
                }
            }
        }
        if !remainder.is_empty()
            && !unasked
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
        state.overlay_local_nfo(profile, &mut items).await;
    }

    // 7. Attach per-viewer progress, saved state, watched badges, and anime unification.
    // Attaching drops everything about a viewer a card may carry already.
    let owned: Vec<_> = items.iter().map(|item| item.owned).collect();
    if let Err(err) = state.db.attach_latest_progress(&mut items).await {
        tracing::debug!(feed, error = %err, "batched library progress failed");
    }
    for (item, owned) in items.iter_mut().zip(owned) {
        item.owned = owned;
    }
    state.db.stamp_saved_items(&mut items);
    crate::series::stamp_title_watched(state, &mut items);
    for item in items.iter_mut().filter(|item| is_collection(&item.id)) {
        item.watched = folders
            .iter()
            .any(|folder| folder.card.id == item.id && folder.watch.completed());
    }

    let mut enriched_anime = false;
    if !matches!(section, LibrarySection::Movies | LibrarySection::Tv) {
        let mut anime_indices = Vec::new();
        let mut anime_items = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            if item.kind == MediaKind::Anime && !is_collection(&item.id) {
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
                unified.owned = items[idx].owned;
                items[idx] = unified;
            }
        }
    }

    // 8. Re-check wrestling visibility and parental eligibility whenever inline hydration
    //    was attempted (even if the batch timed out after persisting a single lookup) or
    //    anime enrichment ran, so stricter certifications or hidden wrestling titles never leak.
    if attempted_hydrate || enriched_anime || remade {
        let shown: Vec<String> = items.iter().map(|item| item.id.clone()).collect();
        crate::wrestling::retain_visible_works(state, &mut items).await;
        if profile.is_restricted() {
            state
                .filter_cards(profile, vec![&mut items])
                .await
                .map_err(|_| anyhow::anyhow!("library eligibility unavailable"))?;
        }
        let left: HashSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
        let newly_blocked: Vec<String> = (shown.iter().zip(copies))
            .filter(|(id, _)| !left.contains(id.as_str()))
            .flat_map(|(_, copies)| copies)
            .collect();
        if unasked || !newly_blocked.is_empty() {
            learned.blocked.extend(newly_blocked);
            return Ok(None);
        }
    }

    Ok(Some(FeedPageResponse {
        feed: feed.into(),
        title,
        section: section.as_str().into(),
        page,
        has_more,
        total_results,
        items,
    }))
}

/// What is behind a folder card: the videos this viewer may see, with where they
/// left off. `None` for a folder they have nothing in, whatever the reason.
pub(crate) async fn collection(
    state: &BrainState,
    profile: &Profile,
    id: &str,
    sort: LibrarySort,
) -> Result<Option<CollectionDetail>> {
    let Some(wanted) = Collection::parse(id) else {
        return Ok(None);
    };
    struct Video {
        card: MediaItem,
        filename: String,
        duration_secs: Option<u32>,
        added_epoch: i64,
    }
    impl Borrow<MediaItem> for Video {
        fn borrow(&self) -> &MediaItem {
            &self.card
        }
    }
    let mut title = None;
    let mut videos: Vec<Video> = Vec::new();
    let seconds = |secs: i64| u32::try_from(secs).ok().filter(|secs| *secs > 0);
    match &wanted.source {
        CollectionSource::Local(library) => {
            if !crate::parental::local_library_allowed(profile, library) {
                return Ok(None);
            }
            let Some(cfg) = state.local_config(library) else {
                return Ok(None);
            };
            let video = cfg.kind == LocalLibraryKind::Videos;
            if !video && !matches!(cfg.kind, LocalLibraryKind::Series | LocalLibraryKind::Anime) {
                return Ok(None);
            }
            let mut rows = state.db.local_browse_rows().await?;
            rows.retain(|row| {
                row.file.library_id == *library
                    && top_folder(&row.file.rel_path)
                        .is_some_and(|folder| folder_hash(folder) == wanted.hash)
            });
            if !video {
                let unnumbered = state.db.local_unnumbered_files().await?;
                rows.retain(|row| {
                    row.file.match_state == 0 && unnumbered.contains(&row.file.file_id)
                });
            }
            let ids: Vec<&str> = rows.iter().map(|row| row.file.file_id.as_str()).collect();
            let durations = state.db.local_durations(&ids).await?;
            for row in rows {
                title = title.or_else(|| top_folder(&row.file.rel_path).map(str::to_owned));
                let filename = crate::local::filename(&row.file).to_owned();
                let duration_secs = durations.get(&row.file.file_id).copied().or(row
                    .file
                    .nfo
                    .runtime_mins
                    .map(|mins| mins * 60));
                let added_epoch = local_added_epoch(row.file.revision.mtime_ns, &row.indexed_at);
                if let Some(card) = state.local_file_card(row.file) {
                    videos.push(Video {
                        card,
                        filename,
                        duration_secs: duration_secs.and_then(seconds),
                        added_epoch,
                    });
                }
            }
        }
        CollectionSource::Adapter { id, library } => {
            let keys = std::slice::from_ref(library);
            if !crate::parental::adapter_library_allowed(profile, id, keys)
                || state.adapters.active_runtime(id).is_none()
            {
                return Ok(None);
            }
            let mut files = state.db.adapter_video_files(id).await?;
            let adapter = std::slice::from_ref(id);
            for (item, indexed_at) in state.db.adapter_browse_rows(adapter).await? {
                let in_folder = item.videos.iter().find_map(|video| {
                    let folder = video.folder.as_ref()?;
                    (video.library == *library && folder_hash(&folder.id) == wanted.hash)
                        .then_some((video, folder))
                });
                let Some((video, folder)) = in_folder else {
                    continue;
                };
                let Some((filename, duration_ms)) = files.remove(&item.item_uid) else {
                    continue;
                };
                title = title.or_else(|| Some(folder.name.clone()));
                videos.push(Video {
                    card: adapter_video_card(&item, video),
                    filename,
                    duration_secs: duration_ms
                        .map(|ms| ms / 1000)
                        .or(item.runtime_mins.map(|mins| mins * 60))
                        .and_then(seconds),
                    added_epoch: adapter_added_epoch(item.date_added.as_deref(), &indexed_at),
                });
            }
        }
    }
    state
        .filter_cards(profile, vec![&mut videos])
        .await
        .map_err(|_| anyhow::anyhow!("library eligibility unavailable"))?;
    let Some(title) = title.filter(|_| !videos.is_empty()) else {
        return Ok(None);
    };
    videos.sort_by_cached_key(|v| (natural_key(&v.filename), v.card.id.clone()));
    let first = |path: fn(&MediaItem) -> &Option<String>| {
        videos.iter().find_map(|video| path(&video.card).clone())
    };
    let (poster_path, backdrop_path) = (first(|c| &c.poster_path), first(|c| &c.backdrop_path));
    if sort == LibrarySort::Recent {
        videos.sort_by_key(|video| std::cmp::Reverse(video.added_epoch));
    }
    let titles: Vec<_> = videos
        .iter()
        .map(|video| (video.card.id.as_str(), video.card.kind))
        .collect();
    let progress = state.db.watch_progress_for_titles(&titles).await?;
    let items: Vec<CollectionEntry> = videos
        .into_iter()
        .zip(progress)
        .map(|(video, rows)| CollectionEntry {
            media_id: video.card.id,
            title: video.card.title,
            filename: video.filename,
            duration_secs: video.duration_secs,
            added_at: DateTime::from_timestamp(video.added_epoch, 0).unwrap_or_default(),
            still_path: video.card.landscape_path,
            progress: newest(rows),
        })
        .collect();
    Ok(Some(CollectionDetail {
        id: id.to_owned(),
        title,
        poster_path,
        backdrop_path,
        count: u32::try_from(items.len()).unwrap_or(u32::MAX),
        items,
    }))
}

fn newest(rows: Vec<WatchProgress>) -> Option<WatchProgress> {
    rows.into_iter()
        .max_by_key(|row| (row.last_played, row.watched))
}

/// Bonus videos in the folders of a title, for the viewer who opened it. They
/// are as mature as the title, and only as available as their own library.
pub(crate) async fn title_extras(
    state: &BrainState,
    item: &MediaItem,
    work_id: Option<i64>,
) -> Vec<ExtraItem> {
    let found = async {
        if !state.has_local_libraries() {
            return anyhow::Ok(Vec::new());
        }
        let imdb = item
            .ids
            .imdb
            .as_deref()
            .or_else(|| crate::imdb::parse_media_id(&item.id).map(|(_, imdb)| imdb));
        let tmdb = item.ids.tmdb.or_else(|| crate::parse_tmdb_id(&item.id));
        let key = LocalTitleKey {
            movie: item.kind == MediaKind::Movie,
            tmdb_id: tmdb.and_then(|id| i64::try_from(id).ok()),
            imdb_id: imdb.filter(|id| !id.is_empty()),
            work_id: work_id.or(item.work_id).filter(|id| *id > 0),
            local_show_id: velvet_db::local::parse_local_show_id(&item.id),
            file_id: crate::local::file_id(&item.id),
        };
        let mut extras = state.db.local_title_extras(key).await?;
        if extras.is_empty() {
            return Ok(Vec::new());
        }
        let profile = state
            .content_profile()
            .await
            .map_err(|_| anyhow::anyhow!("profile unavailable"))?;
        extras.retain(|extra| {
            state.local_config(&extra.library_id).is_some()
                && crate::parental::local_library_allowed(&profile, &extra.library_id)
        });
        let ids: Vec<String> = extras
            .iter()
            .map(|extra| format!("local:{}", extra.file_id))
            .collect();
        let titles: Vec<_> = ids.iter().map(|id| (id.as_str(), None)).collect();
        let allowed = state.title_mask(&profile, &titles).await?;
        let titles: Vec<_> = ids
            .iter()
            .map(|id| (id.as_str(), MediaKind::Movie))
            .collect();
        let progress = state.db.watch_progress_for_titles(&titles).await?;
        let mut items: Vec<ExtraItem> = extras
            .into_iter()
            .zip(&ids)
            .zip(progress)
            .zip(allowed)
            .filter(|(_, allowed)| *allowed)
            .map(|(((extra, id), rows), _)| ExtraItem {
                id: id.clone(),
                title: extra.title,
                kind: extra.kind,
                duration_secs: extra
                    .duration_secs
                    .and_then(|secs| u32::try_from(secs).ok()),
                still_path: extra.still_path,
                progress: newest(rows),
            })
            .collect();
        items.sort_by_cached_key(|item| {
            (item.kind.clone(), natural_key(&item.title), item.id.clone())
        });
        Ok(items)
    };
    found.await.unwrap_or_else(|error| {
        tracing::debug!(id = %item.id, %error, "local extras unavailable");
        Vec::new()
    })
}

#[cfg(test)]
mod tests {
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

    pub(super) async fn test_server(
        locals: Vec<LocalLibraryConfig>,
        secrets: SecretConfig,
    ) -> (String, Arc<BrainState>, std::path::PathBuf) {
        // Never name this by the clock: parallel tests can read the same
        // microsecond, then share one database.
        let dir = tempfile::Builder::new()
            .prefix("velvet-brain-library-test-")
            .tempdir()
            .unwrap()
            .keep();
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
        config.config_path = Some(dir.join("velvet.toml"));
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
    pub(super) fn library_scratch() -> tempfile::TempDir {
        if cfg!(target_os = "macos") {
            return tempfile::tempdir().unwrap();
        }
        let target = std::env::current_dir().unwrap().join("target");
        std::fs::create_dir_all(&target).unwrap();
        tempfile::tempdir_in(target).unwrap()
    }

    pub(super) fn make_local_cfg(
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
            own_tab: false,
        }
    }

    pub(super) fn online_lib(cfg: &LocalLibraryConfig) -> LocalLibrary {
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

    pub(super) fn local_file(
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

    pub(super) fn jellyfin_scope() -> AdapterScope {
        AdapterScope {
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
        }
    }

    pub(super) fn jellyfin_item() -> AdapterItem {
        AdapterItem {
            videos: Vec::new(),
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
        }
    }

    #[tokio::test]
    async fn owned_only_jellyfin_and_parental_isolation() {
        use crate::series::{ShowId, show_detail_scoped};
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "adults", LocalLibraryKind::Series);
        let (base, state, dir) = test_server(
            vec![cfg.clone()],
            SecretConfig {
                tmdb_api_key: Some("test-key".into()),
                ..Default::default()
            },
        )
        .await;
        seed_series(&state, 91, "Ended").await;
        let episode = |e: i64, key: &str| {
            let item = AdapterItem {
                tmdb_id: Some(91),
                library_keys: vec![key.into()],
                ..jellyfin_item()
            };
            (item, 3, e, format!("Story.S03E0{e}.mkv"))
        };
        seed_jellyfin(&state, "ok", vec![episode(2, "kids"), episode(4, "adults")]).await;
        let detail = get_json(&base, "series/91").await;
        assert_eq!(detail["item"]["owned"], true);
        assert_eq!(numbers(&detail, "seasons", "season_number"), [3]);
        assert_eq!(detail["active_season"], 3);
        assert_eq!(detail["seasons"][0]["episode_count"], 2);
        assert_eq!(numbers(&detail, "episodes", "episode"), [2, 4]);
        assert_eq!(
            get_json(&base, "series/91/season/3").await["episodes"],
            detail["episodes"]
        );
        seed_episodes(&state, &cfg, &[(1, 1), (3, 1)]).await;
        let mut profile = Profile::everyone();
        profile.id = "profile:kids".into();
        profile.name = "Kids".into();
        profile.is_kids = true;
        profile.source_policy.allow_external_sources = false;
        profile.source_policy.allowed_local_libraries = Some(vec![]);
        profile.source_policy.allowed_adapter_libraries = Some(vec!["jf-home/kids".into()]);
        state
            .db
            .store_profile(&StoredProfile {
                profile: profile.clone(),
                playback: Default::default(),
            })
            .await
            .unwrap();
        let show = ShowId::Tmdb(91);
        let scope = EpisodeScope::for_viewer(&state, &profile, false);
        let kids = velvet_db::viewer::scope(
            profile.id,
            show_detail_scoped(&state, &show, &show, false, scope),
        )
        .await
        .unwrap();
        assert_eq!(kids.active_season, 3);
        assert_eq!(kids.seasons.len(), 1);
        assert_eq!(kids.seasons[0].episode_count, 1);
        assert_eq!(kids.episodes[0].episode, 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Publish one server file per `(identity, season, episode, filename)`.
    async fn seed_jellyfin(
        state: &BrainState,
        status: &str,
        episodes: Vec<(AdapterItem, i64, i64, String)>,
    ) {
        use velvet_db::adapters::{AdapterUnit, AdapterVariant, AdapterVariantUpdate};
        let config = velvet_plugins::AdapterSecret {
            url: "https://fixture.invalid".into(),
            enabled: true,
            ..Default::default()
        };
        let scope = AdapterScope {
            status: status.into(),
            scope_key: crate::adapters::compute_scope_key(&config),
            ..jellyfin_scope()
        };
        state
            .adapters
            .replace_configs(&[(scope.adapter_id.clone(), config)].into());
        let updates: Vec<_> = episodes
            .into_iter()
            .enumerate()
            .map(|(n, (item, season, episode, filename))| {
                let uid = format!("adp:jf-home:{n}");
                AdapterItemUpdate {
                    item: AdapterItem {
                        item_uid: uid.clone(),
                        upstream_id: n.to_string(),
                        media_kind: "series".into(),
                        ..item
                    },
                    units: vec![AdapterUnit {
                        season,
                        episode,
                        abs_episode: None,
                    }],
                    variants: vec![AdapterVariantUpdate {
                        variant: AdapterVariant {
                            variant_uid: format!("variant-{n}"),
                            item_uid: uid,
                            adapter_id: scope.adapter_id.clone(),
                            locator_kind: "jf".into(),
                            locator_value: n.to_string(),
                            filename,
                            container: None,
                            size_bytes: 1000,
                            duration_ms: None,
                            bitrate_bps: None,
                            revision: "1".into(),
                            facts_hash: format!("hash-{n}"),
                            missing_since: None,
                        },
                        sidecars: vec![],
                        facts: None,
                    }],
                }
            })
            .collect();
        let items = updates.iter().map(|u| u.item.item_uid.clone()).collect();
        let variants = updates
            .iter()
            .map(|u| u.variants[0].variant.variant_uid.clone())
            .collect();
        state
            .db
            .publish_adapter_sync(&scope, &updates, &items, &variants, true)
            .await
            .unwrap();
    }

    /// A server knows its episodes by metadata, whatever the files are called.
    #[tokio::test]
    async fn owned_only_server_episodes_need_no_tmdb_id_or_numbered_filename() {
        use velvet_proto::{EntityKind, WorkDomain, WorkRecord};
        let (base, state, dir) = test_server(
            vec![],
            SecretConfig {
                tmdb_api_key: Some("test-key".into()),
                ..Default::default()
            },
        )
        .await;
        seed_series(&state, 91, "Ended").await;
        let mut work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Other");
        work.episode_count = Some(5);
        let id = state.db.create_work(&work).await.unwrap();
        let unmatched = || AdapterItem {
            tmdb_id: None,
            ..jellyfin_item()
        };
        let imdb = |imdb: &str| AdapterItem {
            imdb_id: Some(imdb.into()),
            ..unmatched()
        };
        let native = AdapterItem {
            work_id: Some(id),
            ..unmatched()
        };
        let another_show = AdapterItem {
            tmdb_id: Some(92),
            ..imdb("tt0000091")
        };
        seed_jellyfin(
            &state,
            "ok",
            vec![
                (imdb("tt0000091"), 2, 3, "The Long Way Home.mkv".into()),
                (another_show, 2, 4, "Elsewhere.mkv".into()),
                (native, 1, 4, "Finale.mkv".into()),
            ],
        )
        .await;
        let detail = get_json(&base, "series/91").await;
        assert_eq!(detail["item"]["owned"], true);
        assert_eq!(numbers(&detail, "seasons", "season_number"), [2]);
        assert_eq!(numbers(&detail, "episodes", "episode"), [3]);
        let native = get_json(&base, &format!("works/{id}")).await;
        assert_eq!(native["item"]["owned"], true);
        assert_eq!(numbers(&native, "units", "unit"), [4]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Owned-only lists follow playback. The full catalog without a TMDb key
    /// has nothing but the index, so an outage must not empty it.
    #[tokio::test]
    async fn an_offline_server_keeps_its_episodes_in_the_full_catalog_only() {
        for hybrid in [false, true] {
            let (base, state, dir) = test_server(
                vec![],
                SecretConfig {
                    realdebrid_api_key: hybrid.then(|| "fixture".into()),
                    ..Default::default()
                },
            )
            .await;
            let item = AdapterItem {
                tmdb_id: Some(91),
                ..jellyfin_item()
            };
            let file = (item, 3, 2, "Story.S03E02.mkv".into());
            seed_jellyfin(&state, "unreachable", vec![file]).await;
            let status = async |route: &str| {
                reqwest::get(format!("{base}/api/v1/{route}"))
                    .await
                    .unwrap()
                    .status()
                    .as_u16()
            };
            if hybrid {
                let detail = get_json(&base, "series/91").await;
                assert_eq!(detail["item"]["owned"], false);
                assert_eq!(numbers(&detail, "episodes", "episode"), [2]);
                let season = get_json(&base, "series/91/season/3").await;
                assert_eq!(season["episodes"], detail["episodes"]);
                // Nothing lists this season: an error, not an empty season.
                assert_eq!(status("series/91/season/1").await, 502);
            } else {
                assert_eq!(status("series/91").await, 404);
                let season = get_json(&base, "series/91/season/3").await;
                assert_eq!(season["episodes"], serde_json::json!([]));
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A stray S00 number is an owned file, but no episode of the catalog.
    #[tokio::test]
    async fn undescribed_specials_join_only_the_owned_list() {
        use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "anime", LocalLibraryKind::Anime);
        let (base, state, dir) = test_server(
            vec![cfg.clone()],
            SecretConfig {
                realdebrid_api_key: Some("fixture".into()),
                ..Default::default()
            },
        )
        .await;
        let mut work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
        work.episode_count = Some(3);
        let id = state.db.create_work(&work).await.unwrap();
        state
            .db
            .upsert_alias(&EntityAlias::new("tmdb", "tv", "91", id))
            .await
            .unwrap();
        seed_episodes(&state, &cfg, &[(0, 1), (0, 2), (1, 2)]).await;
        let placed = LocalFileUpdate {
            file: local_file("placed", &cfg.id, "anime", "Story", None, Some(91), 1),
            units: vec![LocalUnit {
                season: 0,
                episode: 2,
                airs_before_season: Some(1),
                airs_before_episode: Some(3),
                ..Default::default()
            }],
            sidecars: vec![],
            facts: None,
        };
        state
            .db
            .apply_local_scan(&[], &[placed], &[])
            .await
            .unwrap();
        for (query, want) in [
            ("", vec![1, 2, 3]),
            ("inline_specials=1", vec![1, 2, 2, 3]),
            ("owned_only=1", vec![2]),
            ("owned_only=1&inline_specials=1", vec![2, 2, 1]),
        ] {
            let detail = get_json(&base, &format!("works/{id}?{query}")).await;
            assert_eq!(numbers(&detail, "units", "unit"), want, "{query}");
            assert_eq!(detail["total_units"], want.len(), "{query}");
            assert_eq!(detail["item"]["owned"], true);
            let page = get_json(&base, &format!("works/{id}/units?{query}")).await;
            assert_eq!(page["units"], detail["units"], "{query}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn owned_only_film_never_matches_a_show_s_tmdb_number() {
        use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "films", LocalLibraryKind::Movies);
        let (base, state, dir) = test_server(vec![cfg.clone()], SecretConfig::default()).await;
        let film = async |namespace: &str, kind: &str, external: &str| {
            let work = WorkRecord::new(EntityKind::Movie, WorkDomain::Anime, "Film");
            let id = state.db.create_work(&work).await.unwrap();
            state
                .db
                .upsert_alias(&EntityAlias::new(namespace, kind, external, id))
                .await
                .unwrap();
            id
        };
        let owned = film("tmdb", "movie", "500").await;
        // TMDb numbers films and shows separately.
        let show_id = film("tmdb", "tv", "501").await;
        let updates: Vec<_> = [500, 501]
            .into_iter()
            .map(|tmdb| LocalFileUpdate {
                file: local_file(
                    &format!("film-{tmdb}"),
                    &cfg.id,
                    "movie",
                    "Film",
                    None,
                    Some(tmdb),
                    1,
                ),
                units: vec![],
                sidecars: vec![],
                facts: None,
            })
            .collect();
        state
            .db
            .apply_local_scan(&[online_lib(&cfg)], &updates, &[])
            .await
            .unwrap();
        for (id, want) in [(owned, true), (show_id, false)] {
            let detail = get_json(&base, &format!("works/{id}")).await;
            assert_eq!(detail["item"]["owned"], want);
            assert_eq!(detail["total_units"], u32::from(want));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    pub(super) async fn get_json(base: &str, route: &str) -> serde_json::Value {
        reqwest::get(format!("{base}/api/v1/{route}"))
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    /// As whoever is watching on the TV called `den`.
    async fn get_in_room(base: &str, route: &str) -> (u16, serde_json::Value) {
        let response = reqwest::Client::new()
            .get(format!("{base}/api/v1/{route}"))
            .header("X-Velvet-Device", "den")
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or_default())
    }

    async fn record_progress(state: &BrainState, media: &str, rows: &[(u16, u16, f32, i64)]) {
        let now = chrono::Utc::now();
        for &(season, episode, percent, minutes_ago) in rows {
            state
                .db
                .upsert_watch_progress(&velvet_proto::WatchProgress {
                    media_id: media.into(),
                    kind: MediaKind::Series,
                    title: "Story".into(),
                    season: Some(season),
                    episode: Some(episode),
                    watched: percent == 100.,
                    percent,
                    position_secs: f64::from(percent) * 10.,
                    duration_secs: Some(1000.),
                    last_played: now - chrono::Duration::minutes(minutes_ago),
                })
                .await
                .unwrap();
        }
    }

    /// A sequel over the viewer's ceiling neither makes the franchise owned
    /// nor replaces the part they asked for.
    #[tokio::test]
    async fn a_blocked_sequel_never_restricts_or_replaces_a_permitted_work() {
        use velvet_proto::profiles::{MaturityCeiling, UnratedPolicy};
        use velvet_proto::{EdgeKind, EntityEdge, EntityKind, WorkDomain, WorkRecord};
        for hybrid in [false, true] {
            let root = library_scratch();
            let cfg = make_local_cfg(root.path(), "anime", LocalLibraryKind::Anime);
            let (base, state, dir) = test_server(
                vec![cfg.clone()],
                SecretConfig {
                    realdebrid_api_key: hybrid.then(|| "fixture".into()),
                    ..Default::default()
                },
            )
            .await;
            let mut ids = Vec::new();
            for (title, rating) in [("Story", "TV-G"), ("Story Season 2", "TV-MA")] {
                let mut work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, title);
                work.episode_count = Some(3);
                work.status = Some(velvet_proto::WorkStatus::Finished);
                let id = state.db.create_work(&work).await.unwrap();
                state
                    .db
                    .set_work_certification(id, Some(rating))
                    .await
                    .unwrap();
                ids.push(id);
            }
            let (first, second) = (ids[0], ids[1]);
            state
                .db
                .upsert_edge(&EntityEdge::between_works(
                    second,
                    EdgeKind::SequelTo,
                    first,
                ))
                .await
                .unwrap();
            let mut file = local_file("sequel", &cfg.id, "anime", "Story", None, None, 1);
            file.work_id = Some(second);
            file.match_state = 1;
            let update = LocalFileUpdate {
                file,
                units: vec![LocalUnit {
                    season: 1,
                    episode: 2,
                    ..Default::default()
                }],
                sidecars: vec![],
                facts: None,
            };
            state
                .db
                .apply_local_scan(&[online_lib(&cfg)], &[update], &[])
                .await
                .unwrap();
            let mut profile = Profile::everyone();
            profile.id = "profile:kid".into();
            profile.name = "Kid".into();
            profile.max_maturity = Some(MaturityCeiling::Pg);
            profile.unrated_policy = UnratedPolicy::Block;
            let (conn, _events) = state.hub.connect().unwrap();
            let tv = velvet_proto::DeviceProfile::fire_tv_aftdct31("den");
            assert!(state.hub.register_device(conn, tv));
            assert!(state.hub.set_audience("den", profile.audience()));
            state
                .db
                .store_profile(&StoredProfile {
                    profile,
                    playback: Default::default(),
                })
                .await
                .unwrap();
            let total = if hybrid { 3 } else { 0 };
            for query in ["", "?owned_only=1"] {
                let route = format!("works/{first}{query}");
                let (status, kid) = get_in_room(&base, &route).await;
                assert_eq!(status, 200, "{route}: {kid}");
                assert_eq!(kid["active_work_id"], first);
                assert_eq!(kid["item"]["owned"], false);
                assert_eq!(kid["total_units"], total, "{route}");
                let route = format!("works/{first}/units{query}");
                let (status, units) = get_in_room(&base, &route).await;
                assert_eq!(status, 200);
                assert_eq!(units["total"], total, "{route}");
            }
            // The full franchise finished: the next part is the blocked one.
            for unit in 1..=3 {
                let receipt = serde_json::from_value(serde_json::json!({
                    "viewer_id":"profile:kid","work_id":first,"unit_kind":"episode","unit_start":unit,
                    "unit_end":unit,"position_secs":1000.0,"percent":100.0,"watched":true,
                    "last_played":chrono::Utc::now(),
                }))
                .unwrap();
                state.db.upsert_watch_receipt(&receipt).await.unwrap();
            }
            let (status, done) = get_in_room(&base, &format!("works/{first}")).await;
            assert_eq!(status, 200, "{done}");
            assert_eq!(done["active_work_id"], first);
            assert!(done["next_up"].is_null());
            // Somebody allowed to see it does open the owned sequel.
            let all = get_json(&base, &format!("works/{first}?owned_only=1")).await;
            assert_eq!(all["active_work_id"], second);
            assert_eq!(all["item"]["owned"], true);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A film's receipts carry no unit number.
    #[tokio::test]
    async fn owned_only_film_keeps_its_place_and_lets_the_story_go_on() {
        use velvet_proto::{EdgeKind, EntityEdge, EntityKind, WorkDomain, WorkRecord};
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "mixed", LocalLibraryKind::Mixed);
        let (base, state, dir) = test_server(vec![cfg.clone()], SecretConfig::default()).await;
        let film = WorkRecord::new(EntityKind::Movie, WorkDomain::Anime, "Story: The Film");
        let film = state.db.create_work(&film).await.unwrap();
        let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
        cour.episode_count = Some(3);
        let cour = state.db.create_work(&cour).await.unwrap();
        state
            .db
            .upsert_edge(&EntityEdge::between_works(cour, EdgeKind::SequelTo, film))
            .await
            .unwrap();
        let updates: Vec<_> = [(film, "movie"), (cour, "anime")]
            .into_iter()
            .map(|(work, kind)| {
                let mut file = local_file(kind, &cfg.id, kind, "Story", None, None, 1);
                file.work_id = Some(work);
                file.match_state = 1;
                LocalFileUpdate {
                    file,
                    units: (kind == "anime")
                        .then(|| LocalUnit {
                            season: 1,
                            episode: 1,
                            ..Default::default()
                        })
                        .into_iter()
                        .collect(),
                    sidecars: vec![],
                    facts: None,
                }
            })
            .collect();
        state
            .db
            .apply_local_scan(&[online_lib(&cfg)], &updates, &[])
            .await
            .unwrap();
        let play = async |percent: f64| {
            let receipt = serde_json::from_value(serde_json::json!({
                "work_id":film,"unit_kind":"film","position_secs":percent * 60.0,"percent":percent,
                "watched":percent == 100.0,"last_played":chrono::Utc::now(),
            }))
            .unwrap();
            state.db.upsert_watch_receipt(&receipt).await.unwrap();
            get_json(&base, &format!("works/{film}")).await
        };
        let paused = play(40.).await;
        assert_eq!(paused["spine"][0]["in_progress_unit"], 1, "{paused}");
        assert_eq!(paused["next_up"]["work_id"], film);
        assert_eq!(paused["next_up"]["unit_kind"], "film");
        assert_eq!(paused["next_up"]["is_resume"], true);
        assert_eq!(paused["next_up"]["resume_secs"], 2400.);
        let watched = play(100.).await;
        assert_eq!(watched["spine"][0]["watched_count"], 1, "{watched}");
        assert!(watched["spine"][0]["in_progress_unit"].is_null());
        assert_eq!(watched["next_up"]["work_id"], cour);
        assert_eq!(watched["next_up"]["is_resume"], false);
        assert_eq!(watched["active_work_id"], cour);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The newest paused entry is offered, whatever its place in the list.
    #[tokio::test]
    async fn owned_only_work_resumes_the_newest_paused_episode_or_special() {
        use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "anime", LocalLibraryKind::Anime);
        let (base, state, dir) = test_server(vec![cfg.clone()], SecretConfig::default()).await;
        let mut work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
        work.episode_count = Some(8);
        let id = state.db.create_work(&work).await.unwrap();
        state
            .db
            .upsert_alias(&EntityAlias::new("tmdb", "tv", "91", id))
            .await
            .unwrap();
        // Two specials between the first and the second episode.
        seed_episodes(&state, &cfg, &[(1, 1), (1, 2), (1, 3)]).await;
        let specials = LocalFileUpdate {
            file: local_file("specials", &cfg.id, "anime", "Story", None, Some(91), 1),
            units: (1..=2)
                .map(|episode| LocalUnit {
                    season: 0,
                    episode,
                    airs_before_season: Some(1),
                    airs_before_episode: Some(2),
                    ..Default::default()
                })
                .collect(),
            sidecars: vec![],
            facts: None,
        };
        state
            .db
            .apply_local_scan(&[], &[specials], &[])
            .await
            .unwrap();
        let media = format!("work:{id}");
        let next = async || {
            let detail = get_json(&base, &format!("works/{id}?inline_specials=1")).await;
            let next = &detail["next_up"];
            (
                next["unit_kind"].as_str().unwrap().to_owned(),
                next["unit"].as_u64().unwrap(),
                next["resume_secs"].as_f64().unwrap(),
            )
        };
        let special = |n, at| ("special".to_owned(), n, at);
        let episode = |n, at| ("episode".to_owned(), n, at);
        // Display order would offer the second special.
        record_progress(&state, &media, &[(0, 1, 30., 50), (0, 2, 20., 60)]).await;
        assert_eq!(next().await, special(1, 300.));
        // A paused episode is newer than both, then a special is again.
        record_progress(&state, &media, &[(1, 3, 40., 40)]).await;
        assert_eq!(next().await, episode(3, 400.));
        record_progress(&state, &media, &[(0, 2, 25., 30)]).await;
        assert_eq!(next().await, special(2, 250.));
        // After something was finished the list goes on from there, and the
        // paused episode it reaches keeps its position.
        record_progress(&state, &media, &[(1, 2, 100., 20)]).await;
        assert_eq!(next().await, episode(3, 400.));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn owned_only_ignores_copies_that_name_another_imdb_show() {
        let (base, state, dir) = test_server(
            vec![],
            SecretConfig {
                tmdb_api_key: Some("test-key".into()),
                ..Default::default()
            },
        )
        .await;
        seed_series(&state, 91, "Ended").await;
        let copy = |imdb: Option<&str>| AdapterItem {
            tmdb_id: Some(91),
            imdb_id: imdb.map(str::to_owned),
            ..jellyfin_item()
        };
        seed_jellyfin(
            &state,
            "ok",
            vec![
                (copy(Some("tt0000091")), 1, 1, "One.mkv".into()),
                (copy(Some("tt0000092")), 1, 2, "Two.mkv".into()),
                (copy(None), 1, 3, "Three.mkv".into()),
            ],
        )
        .await;
        let detail = get_json(&base, "series/91").await;
        assert_eq!(numbers(&detail, "episodes", "episode"), [1, 3]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A card is owned when any of its copies can play, whichever one the
    /// card was made from.
    #[tokio::test]
    async fn library_cards_of_an_unreachable_server_are_not_owned() {
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "tv", LocalLibraryKind::Series);
        let (base, state, dir) = test_server(
            vec![cfg.clone()],
            SecretConfig {
                tmdb_api_key: Some("test-key".into()),
                ..Default::default()
            },
        )
        .await;
        for id in [91, 92] {
            seed_series(&state, id, "Ended").await;
        }
        seed_episodes(&state, &cfg, &[(1, 1)]).await;
        let copy = |tmdb| AdapterItem {
            tmdb_id: Some(tmdb),
            ..jellyfin_item()
        };
        for status in ["unreachable", "ok"] {
            let files = [91, 92].map(|id| (copy(id), 1, 2, format!("{id}.mkv")));
            seed_jellyfin(&state, status, files.into()).await;
            let page = get_json(&base, "feed/library:tv").await;
            let cards = page["items"].as_array().unwrap();
            assert_eq!(cards.len(), 2, "{page}");
            for card in cards {
                let id = card["ids"]["tmdb"].as_u64().unwrap();
                let want = id == 91 || status == "ok";
                assert_eq!(card["owned"], want, "{id} {status}");
                let detail = get_json(&base, &format!("series/{id}")).await;
                assert_eq!(detail["item"]["owned"], want, "{id} {status}");
            }
        }
        // Who owns what never reaches the shared catalog.
        let mut card = state
            .db
            .get_catalog_item("series:91")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(card.owned, None);
        card.owned = Some(true);
        state.db.upsert_catalog_item(&card).await.unwrap();
        let stored = state
            .db
            .get_catalog_item("series:91")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.owned, None);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Nothing on a show's page can play a file without an episode number.
    #[tokio::test]
    async fn library_show_cards_need_a_numbered_episode_to_be_owned() {
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "tv", LocalLibraryKind::Series);
        let (base, state, dir) = test_server(
            vec![cfg.clone()],
            SecretConfig {
                tmdb_api_key: Some("test-key".into()),
                ..Default::default()
            },
        )
        .await;
        for id in [91, 92] {
            seed_series(&state, id, "Ended").await;
        }
        let unnumbered = LocalFileUpdate {
            file: local_file("extra", &cfg.id, "series", "Story", None, Some(91), 1),
            units: vec![],
            sidecars: vec![],
            facts: None,
        };
        state
            .db
            .apply_local_scan(&[online_lib(&cfg)], &[unnumbered], &[])
            .await
            .unwrap();
        // The server lists an episode, but as number zero.
        let item = AdapterItem {
            tmdb_id: Some(92),
            ..jellyfin_item()
        };
        let owned = async || {
            let page = get_json(&base, "feed/library:tv").await;
            let mut cards = Vec::new();
            for card in page["items"].as_array().unwrap() {
                let id = card["ids"]["tmdb"].as_u64().unwrap();
                let detail = get_json(&base, &format!("series/{id}")).await;
                assert_eq!(card["owned"], detail["item"]["owned"], "{id}");
                cards.push((id, card["owned"].as_bool().unwrap()));
            }
            cards.sort_unstable();
            cards
        };
        seed_jellyfin(&state, "ok", vec![(item.clone(), 1, 0, "a.mkv".into())]).await;
        assert_eq!(owned().await, [(91, false), (92, false)]);
        seed_jellyfin(&state, "ok", vec![(item, 1, 1, "a.mkv".into())]).await;
        seed_episodes(&state, &cfg, &[(1, 1)]).await;
        assert_eq!(owned().await, [(91, true), (92, true)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Without a TMDb key, history stays under the IMDb id while the files
    /// may only know the TMDb one.
    #[tokio::test]
    async fn continue_watching_finds_tmdb_copies_for_imdb_history() {
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "tv", LocalLibraryKind::Series);
        let (base, state, dir) = test_server(vec![cfg.clone()], SecretConfig::default()).await;
        seed_series(&state, 91, "Ended").await;
        seed_episodes(&state, &cfg, &[(1, 2), (1, 4)]).await;
        record_progress(&state, "series:tt0000091", &[(1, 2, 100., 10)]).await;
        let home = get_json(&base, "home").await;
        let next: Vec<_> = home["rails"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|rail| rail["items"].as_array().unwrap())
            .filter_map(|card| card.get("up_next")?["episode"].as_u64())
            .collect();
        assert_eq!(next, [4]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Finishing E02 streamed elsewhere must not put E03 on Home when only
    /// E04 is there to play, from a disk or a server.
    #[tokio::test]
    async fn owned_only_progress_and_continue_watching_skip_unowned_episodes() {
        for hybrid in [false, true] {
            let root = library_scratch();
            let cfg = make_local_cfg(root.path(), "tv", LocalLibraryKind::Series);
            let (base, state, dir) = test_server(
                vec![cfg.clone()],
                SecretConfig {
                    tmdb_api_key: Some("test-key".into()),
                    realdebrid_api_key: hybrid.then(|| "fixture".into()),
                    ..Default::default()
                },
            )
            .await;
            for id in [91, 92, 93] {
                seed_series(&state, id, "Ended").await;
            }
            seed_episodes(&state, &cfg, &[(1, 2), (1, 4)]).await;
            // One server copy is known by IMDb alone, as its show page allows.
            let by_tmdb = AdapterItem {
                tmdb_id: Some(92),
                ..jellyfin_item()
            };
            let by_imdb = AdapterItem {
                tmdb_id: None,
                imdb_id: Some("tt0000092".into()),
                ..jellyfin_item()
            };
            seed_jellyfin(
                &state,
                "ok",
                vec![
                    (by_tmdb, 1, 2, "a.mkv".into()),
                    (by_imdb, 2, 1, "b.mkv".into()),
                ],
            )
            .await;
            for id in [91, 92, 93] {
                let media = format!("series:{id}");
                record_progress(&state, &media, &[(1, 2, 100., 10)]).await;
                // Loads the air dates Up Next reads.
                let _ = crate::series::fetch_series_detail(&state, id)
                    .await
                    .unwrap();
            }
            let home = get_json(&base, "home").await;
            let mut next: Vec<_> = home["rails"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|rail| rail["items"].as_array().unwrap())
                .filter_map(|card| {
                    let up = card.get("up_next")?;
                    Some((
                        card["ids"]["tmdb"].as_u64()?,
                        up["season"].as_u64()?,
                        up["episode"].as_u64()?,
                    ))
                })
                .collect();
            next.sort_unstable();
            next.dedup();
            if hybrid {
                assert_eq!(next, [(91, 1, 3), (92, 1, 3), (93, 1, 3)]);
            } else {
                assert_eq!(next, [(91, 1, 4), (92, 2, 1)]);
            }
            // The card's own progress follows the same list.
            record_progress(&state, "series:91", &[(1, 1, 30., 5)]).await;
            let detail = get_json(&base, "series/91?owned_only=1").await;
            assert_eq!(detail["item"]["progress"]["episode"], 2, "{detail}");
            let full = crate::series::fetch_series_detail(&state, 91)
                .await
                .unwrap();
            assert_eq!(full.item.progress.unwrap().episode, Some(1));
            record_progress(&state, "series:93", &[(1, 1, 30., 5)]).await;
            let none = get_json(&base, "series/93?owned_only=1").await;
            assert_eq!(none["item"]["progress"].is_null(), !hybrid);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    async fn seed_series(state: &BrainState, id: u64, status: &str) {
        use serde_json::json;
        let card: MediaItem = serde_json::from_value(json!({
            "id":format!("series:{id}"), "kind":"series", "title":"Story", "overview":"Story",
            "genres":[], "palette":AdaptivePalette::default(), "ids":{"tmdb":id,"imdb":format!("tt{id:07}")},
            "poster_path":format!("/api/v1/artwork/poster/{}.webp","a".repeat(64)),
        })).unwrap();
        state.db.upsert_catalog_item(&card).await.unwrap();
        state
            .db
            .kv_set(&format!("hydrated:series:{id}"), "v2:imdb")
            .await
            .unwrap();
        state.db.kv_set(&format!("tmdb:tv:{id}"), &json!({
            "id":id, "status":status, "seasons":(1..=3).map(|s| json!({"season_number":s,"episode_count":5})).collect::<Vec<_>>()
        }).to_string()).await.unwrap();
        for season in 1..=3 {
            state.db.kv_set(&format!("tmdb:tv:{id}:s:{season}"), &json!({
                "episodes":(1..=5).map(|e| json!({"season_number":season,"episode_number":e,"name":format!("Part {e}"),"air_date":"2020-01-01"})).collect::<Vec<_>>()
            }).to_string()).await.unwrap();
        }
    }

    async fn seed_episodes(state: &BrainState, cfg: &LocalLibraryConfig, episodes: &[(i64, i64)]) {
        let updates: Vec<_> = episodes
            .iter()
            .map(|&(season, episode)| LocalFileUpdate {
                file: local_file(
                    &format!("{}-{season}-{episode}", cfg.id),
                    &cfg.id,
                    "series",
                    "Story",
                    None,
                    Some(91),
                    1_700_000_000 + episode,
                ),
                units: vec![LocalUnit {
                    season,
                    episode,
                    ..Default::default()
                }],
                sidecars: vec![],
                facts: None,
            })
            .collect();
        state
            .db
            .apply_local_scan(&[online_lib(cfg)], &updates, &[])
            .await
            .unwrap();
    }

    fn numbers(body: &serde_json::Value, key: &str, field: &str) -> Vec<u64> {
        body[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v[field].as_u64().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn owned_only_requires_an_enabled_library() {
        let root = library_scratch();
        let mut cfg = make_local_cfg(root.path(), "tv", LocalLibraryKind::Series);
        cfg.enabled = false;
        let (base, state, dir) = test_server(
            vec![cfg],
            SecretConfig {
                tmdb_api_key: Some("test-key".into()),
                ..Default::default()
            },
        )
        .await;
        assert!(
            discovery_summary(&state, &Profile::everyone())
                .await
                .is_none()
        );
        seed_series(&state, 91, "Ended").await;
        for flag in ["", "?owned_only=true"] {
            let detail = get_json(&base, &format!("series/91{flag}")).await;
            assert_eq!(numbers(&detail, "seasons", "season_number"), [1, 2, 3]);
            assert_eq!(detail["item"]["owned"], false);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn owned_only_sparse_season_and_discovery_fallback() {
        for hybrid in [false, true] {
            let root = library_scratch();
            let cfg = make_local_cfg(root.path(), "tv", LocalLibraryKind::Series);
            let (base, state, dir) = test_server(
                vec![cfg.clone()],
                SecretConfig {
                    tmdb_api_key: Some("test-key".into()),
                    realdebrid_api_key: hybrid.then(|| "fixture".into()),
                    ..Default::default()
                },
            )
            .await;
            seed_series(&state, 91, "Ended").await;
            seed_series(&state, 92, "Returning Series").await;
            seed_episodes(&state, &cfg, &[(3, 2), (3, 4)]).await;
            let default = get_json(&base, "series/91").await;
            assert_eq!(default["item"]["owned"], true);
            assert_eq!(default["item"]["ended"], true);
            let page = fetch_library_feed_page(
                &state,
                "library:tv",
                1,
                None,
                None,
                &LibraryFilter::default(),
            )
            .await
            .unwrap();
            assert_eq!(page.items[0].owned, Some(true));
            assert_eq!(
                numbers(&default, "seasons", "season_number"),
                if hybrid { vec![1, 2, 3] } else { vec![3] }
            );
            if hybrid {
                assert_eq!(
                    numbers(
                        &get_json(&base, "series/91/season/3").await,
                        "episodes",
                        "episode"
                    ),
                    [1, 2, 3, 4, 5]
                );
            }
            for flag in ["1", "true"] {
                let detail = get_json(&base, &format!("series/91?owned_only={flag}")).await;
                assert_eq!(numbers(&detail, "seasons", "season_number"), [3]);
                assert_eq!(detail["active_season"], 3);
                assert_eq!(detail["seasons"][0]["episode_count"], 2);
                assert_eq!(numbers(&detail, "episodes", "episode"), [2, 4]);
                assert_eq!(detail["next_up"]["episode"], 2);
                let season =
                    get_json(&base, &format!("series/91/season/3?owned_only={flag}")).await;
                assert_eq!(season["episodes"], detail["episodes"]);
                assert_eq!(
                    get_json(&base, &format!("series/91/season/1?owned_only={flag}")).await["episodes"],
                    serde_json::json!([])
                );
            }
            for (s, e, percent) in [(3, 2, 100.), (3, 4, 45.), (3, 3, 32.), (1, 1, 33.)] {
                state
                    .db
                    .upsert_watch_progress(&velvet_proto::WatchProgress {
                        media_id: "series:91".into(),
                        kind: MediaKind::Series,
                        title: "Story".into(),
                        season: Some(s),
                        episode: Some(e),
                        watched: percent == 100.,
                        percent,
                        position_secs: f64::from(percent) * 10.,
                        duration_secs: Some(1000.),
                        last_played: chrono::Utc::now(),
                    })
                    .await
                    .unwrap();
            }
            let watched = get_json(&base, "series/91?owned_only=1").await;
            assert_eq!(watched["active_season"], 3);
            assert_eq!(watched["seasons"][0]["watched_count"], 1);
            assert_eq!(watched["seasons"][0]["in_progress_episode"], 4);
            assert_eq!(watched["next_up"]["episode"], 4);
            assert_eq!(watched["next_up"]["is_resume"], true);
            let discovery = get_json(&base, "series/92?owned_only=1").await;
            assert_eq!(discovery["item"]["owned"], false);
            assert_eq!(discovery["item"]["ended"], false);
            assert_eq!(
                numbers(&discovery, "seasons", "season_number").len(),
                if hybrid { 3 } else { 0 }
            );
            assert_eq!(
                numbers(
                    &get_json(&base, "series/92/season/1?owned_only=true").await,
                    "episodes",
                    "episode"
                )
                .len(),
                if hybrid { 5 } else { 0 }
            );
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test]
    async fn owned_only_specials_and_combined_files_keep_canonical_coordinates() {
        use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "anime", LocalLibraryKind::Anime);
        let (base, state, dir) = test_server(vec![cfg.clone()], SecretConfig::default()).await;
        let mut work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
        work.episode_count = Some(8);
        let id = state.db.create_work(&work).await.unwrap();
        state
            .db
            .upsert_alias(&EntityAlias::new("tmdb", "tv", "91", id))
            .await
            .unwrap();
        let special = LocalFileUpdate {
            file: local_file("special", &cfg.id, "anime", "Story", None, Some(91), 1),
            units: vec![LocalUnit {
                season: 0,
                episode: 2,
                airs_before_season: Some(1),
                airs_before_episode: Some(5),
                title: Some("Interlude".into()),
                ..Default::default()
            }],
            sidecars: vec![],
            facts: None,
        };
        state
            .db
            .apply_local_scan(&[online_lib(&cfg)], &[special], &[])
            .await
            .unwrap();
        let only = get_json(&base, "series/91").await;
        assert_eq!(only["active_season"], 0);
        assert_eq!(numbers(&only, "episodes", "episode"), [2]);
        let combined = LocalFileUpdate {
            file: local_file(
                "story-S01E04-E05",
                &cfg.id,
                "anime",
                "Story",
                None,
                Some(91),
                2,
            ),
            units: [4, 5]
                .into_iter()
                .map(|episode| LocalUnit {
                    season: 1,
                    episode,
                    ..Default::default()
                })
                .collect(),
            sidecars: vec![],
            facts: None,
        };
        state
            .db
            .apply_local_scan(&[], &[combined], &[])
            .await
            .unwrap();
        let detail = get_json(&base, "series/91?inline_specials=1").await;
        assert_eq!(numbers(&detail, "seasons", "season_number"), [1, 0]);
        assert_eq!(detail["seasons"][0]["episode_count"], 2);
        assert_eq!(numbers(&detail, "episodes", "episode"), [4, 2, 5]);
        assert_eq!(detail["episodes"][1]["season"], 0);
        let native = get_json(&base, &format!("works/{id}?inline_specials=true")).await;
        assert_eq!(native["total_units"], 3);
        assert_eq!(numbers(&native, "units", "unit"), [4, 2, 5]);
        assert_eq!(native["units"][1]["unit_kind"], "special");
        for from in 1..=4 {
            let page = get_json(
                &base,
                &format!("works/{id}/units?from={from}&limit=1&inline_specials=1"),
            )
            .await;
            assert_eq!(page["total"], 3);
            assert_eq!(
                page["units"].as_array().unwrap(),
                &native["units"].as_array().unwrap()[from - 1..from.min(3)]
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn owned_only_cour_and_sparse_unit_pages() {
        use velvet_proto::{
            AliasSpan, EdgeKind, EntityAlias, EntityEdge, EntityKind, WorkDomain, WorkRecord,
            WorkStatus,
        };
        for hybrid in [false, true] {
            let root = library_scratch();
            let cfg = make_local_cfg(root.path(), "anime", LocalLibraryKind::Anime);
            let (base, state, dir) = test_server(
                vec![cfg.clone()],
                SecretConfig {
                    realdebrid_api_key: hybrid.then(|| "fixture".into()),
                    ..Default::default()
                },
            )
            .await;
            let mut work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
            work.episode_count = Some(5);
            work.status = Some(WorkStatus::Finished);
            let first = state.db.create_work(&work).await.unwrap();
            let empty = get_json(&base, &format!("works/{first}?owned_only=true")).await;
            assert_eq!(empty["item"]["owned"], false);
            assert_eq!(empty["item"]["ended"], true);
            assert_eq!(empty["total_units"], if hybrid { 5 } else { 0 });
            assert_eq!(
                empty["spine"].as_array().unwrap().len(),
                usize::from(hybrid)
            );
            assert_eq!(
                get_json(&base, &format!("works/{first}/units?owned_only=1")).await["total"],
                if hybrid { 5 } else { 0 }
            );
            work.canonical_title = "Story Season 2".into();
            work.status = Some(WorkStatus::Releasing);
            let second = state.db.create_work(&work).await.unwrap();
            state
                .db
                .upsert_edge(&EntityEdge::between_works(
                    second,
                    EdgeKind::SequelTo,
                    first,
                ))
                .await
                .unwrap();
            for (wid, start) in [(first, 1), (second, 6)] {
                let mut alias = EntityAlias::new("tmdb", "tv", "91", wid);
                alias.span = Some(AliasSpan {
                    season: Some(1),
                    ep_start: Some(start),
                    ep_end: Some(start + 4),
                    work_ep_start: Some(1),
                });
                state.db.upsert_alias(&alias).await.unwrap();
            }
            seed_episodes(&state, &cfg, &[(1, 7), (1, 9)]).await;
            let flag = if hybrid { "?owned_only=1" } else { "" };
            let detail = get_json(&base, &format!("works/{first}{flag}")).await;
            assert_eq!(
                numbers(&detail, "spine", "work_id"),
                [second as u64],
                "{detail}"
            );
            assert_eq!(detail["item"]["owned"], true);
            assert_eq!(detail["item"]["ended"], false);
            assert_eq!(detail["active_work_id"], second);
            assert_eq!(detail["total_units"], 2);
            assert_eq!(detail["spine"][0]["episode_count"], 2);
            assert_eq!(detail["next_up"]["unit"], 2);
            assert_eq!(numbers(&detail, "units", "unit"), [2, 4]);
            for from in 1..=3 {
                let page = get_json(
                    &base,
                    &format!("works/{second}/units?from={from}&limit=1&owned_only=true"),
                )
                .await;
                assert_eq!(page["total"], 2);
                assert_eq!(
                    page["units"].as_array().unwrap(),
                    &detail["units"].as_array().unwrap()[from - 1..from.min(2)]
                );
            }
            assert_eq!(
                get_json(&base, &format!("works/{first}/units?owned_only=1")).await["total"],
                0
            );
            let receipt = serde_json::from_value(serde_json::json!({
                "work_id":second,"unit_kind":"episode","unit_start":1,"unit_end":3,"position_secs":1000.0,
                "percent":100.0,"watched":true,"last_played":chrono::Utc::now(),
            })).unwrap();
            state.db.upsert_watch_receipt(&receipt).await.unwrap();
            let watched = get_json(&base, &format!("works/{first}{flag}")).await;
            assert_eq!(watched["spine"][0]["watched_count"], 1);
            assert_eq!(watched["next_up"]["unit"], 4);
            if hybrid {
                assert_eq!(
                    get_json(&base, &format!("works/{second}/units")).await["total"],
                    5
                );
                assert_eq!(
                    get_json(&base, &format!("works/{first}")).await["spine"]
                        .as_array()
                        .unwrap()
                        .len(),
                    2
                );
            }
            let _ = std::fs::remove_dir_all(dir);
        }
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
        // A playlist can be called `az`, and is in its own order until asked otherwise.
        let shelf = |id: &str| LibrarySection::Playlist(id.into());
        for (feed, sort, want) in [
            (
                "library:shelf:new",
                None,
                Some((shelf("new"), LibrarySort::Listed)),
            ),
            (
                "library:shelf:az",
                None,
                Some((shelf("az"), LibrarySort::Listed)),
            ),
            (
                "library:shelf:az:az",
                None,
                Some((shelf("az"), LibrarySort::Az)),
            ),
            (
                "library:shelf:new",
                Some("recent"),
                Some((shelf("new"), LibrarySort::Recent)),
            ),
            ("library:shelf:new", Some("listed"), None),
            ("library:shelf:", None, None),
            ("library:shelf", None, None),
        ] {
            assert_eq!(parse_library_feed(feed, sort), want, "{feed} {sort:?}");
        }
    }

    /// One file, a film in Films and a loose video in Home, and one in a folder.
    async fn shared_home_video() -> (String, Arc<BrainState>, AdapterScope, String) {
        let (base, state, _) = test_server(vec![], SecretConfig::default()).await;
        let secret = velvet_plugins::AdapterSecret {
            kind: AdapterKind::Jellyfin,
            url: "https://fixture.invalid".into(),
            enabled: true,
            ..Default::default()
        };
        let scope = AdapterScope {
            status: "ok".into(),
            scope_key: crate::adapters::compute_scope_key(&secret),
            ..jellyfin_scope()
        };
        state
            .adapters
            .replace_configs(&[("jf-home".to_owned(), secret)].into());
        let video = |title: &str, folder| AdapterVideo {
            library: "home".into(),
            title: title.into(),
            folder,
        };
        let shared = AdapterItem {
            item_uid: state.adapters.mint_item_uid("jf-home", "shared"),
            library_keys: vec!["films".into(), "home".into()],
            videos: vec![video("Our Dune", None)],
            ..jellyfin_item()
        };
        let italy = velvet_db::adapters::AdapterFolder {
            id: "d1".into(),
            name: "Italy".into(),
        };
        let filed = AdapterItem {
            item_uid: state.adapters.mint_item_uid("jf-home", "filed"),
            upstream_id: "up-filed".into(),
            tmdb_id: None,
            library_keys: vec!["home".into()],
            videos: vec![video("Rome", Some(italy))],
            ..jellyfin_item()
        };
        let id = format!("adapter:{}", shared.item_uid);
        let rows = [shared, filed].map(|item| AdapterItemUpdate {
            item,
            units: vec![],
            variants: vec![],
        });
        let seen = rows.iter().map(|row| row.item.item_uid.clone()).collect();
        state
            .db
            .publish_adapter_sync(&scope, &rows, &seen, &HashSet::new(), true)
            .await
            .unwrap();
        (base, state, scope, id)
    }

    /// A server that is away still shows what it had, but nobody has it now.
    #[tokio::test]
    async fn home_videos_of_an_offline_server_are_not_owned() {
        let (_, state, scope, loose) = shared_home_video().await;
        let owned = async || {
            let filter = Default::default();
            let feed = "library:collections";
            let page = fetch_library_feed_page(&state, feed, 1, None, Some("az"), &filter);
            let items = page.await.unwrap().items;
            assert_eq!(items.len(), 2, "{items:?}");
            assert!(is_collection(&items[0].id));
            assert_eq!(items[1].id, loose);
            [items[0].owned, items[1].owned]
        };
        assert_eq!(owned().await, [Some(true); 2]);
        let away = AdapterScope {
            status: "unreachable".into(),
            ..scope
        };
        state
            .db
            .publish_adapter_sync(&away, &[], &HashSet::new(), &HashSet::new(), false)
            .await
            .unwrap();
        assert_eq!(owned().await, [Some(false); 2]);
    }

    /// The video and the film are one file, each with its own page and bookmark.
    #[tokio::test]
    async fn a_home_video_that_is_also_a_film_opens_as_the_video() {
        let (base, state, _, id) = shared_home_video().await;
        for (media_id, percent) in [("movie:438631", 70.0), (id.as_str(), 20.0)] {
            let row = velvet_proto::WatchProgress {
                media_id: media_id.into(),
                kind: MediaKind::Movie,
                title: "Dune".into(),
                season: None,
                episode: None,
                position_secs: f64::from(percent),
                duration_secs: Some(100.0),
                percent,
                watched: false,
                last_played: chrono::Utc::now(),
            };
            state.db.upsert_watch_progress(&row).await.unwrap();
        }
        let detail = async |id: &str| {
            let reply = reqwest::get(format!("{base}/api/v1/media/{id}")).await;
            let reply = reply.unwrap().error_for_status().unwrap();
            reply.json::<MediaItem>().await.unwrap()
        };
        let video = detail(&id).await;
        assert_eq!((&*video.id, &*video.title), (&*id, "Our Dune"));
        assert_eq!(video.ids.tmdb, None);
        let bookmark = video.progress.unwrap();
        assert_eq!((bookmark.media_id, bookmark.percent), (id.clone(), 20.0));
        let film = detail("movie:438631").await;
        assert_eq!((&*film.id, &*film.title), ("movie:438631", "Dune"));
        assert_eq!(film.progress.unwrap().percent, 70.0);

        // To a viewer without the home videos it is the film only.
        let item = state.db.adapter_item(id.strip_prefix("adapter:").unwrap());
        let item = item.await.unwrap().unwrap();
        let mut profile = Profile::everyone();
        assert_eq!(adapter_direct_card(&profile, &item).title, "Our Dune");
        profile.source_policy.allowed_adapter_libraries = Some(vec!["jf-home/films".into()]);
        assert_eq!(adapter_direct_card(&profile, &item).id, "movie:438631");
    }

    /// Libraries can be called anything, and an adapter can be called `local`.
    #[tokio::test]
    async fn every_library_tab_has_a_feed_of_its_own() {
        let scratch = library_scratch();
        let hash = folder_hash("Concerts: Live");
        let locals = ["clips", "Concerts: Live", "Concerts Live"]
            .iter()
            .enumerate()
            .map(|(n, id)| LocalLibraryConfig {
                id: (*id).into(),
                name: (*id).into(),
                own_tab: true,
                ..make_local_cfg(scratch.path(), &n.to_string(), LocalLibraryKind::Videos)
            })
            .collect();
        let (_, state, dir) = test_server(locals, SecretConfig::default()).await;
        let keys = ["7", "Concerts: Live", "Concerts. Live", &hash];
        let tabs_of = |kind| velvet_plugins::AdapterSecret {
            kind,
            url: "https://fixture.invalid".into(),
            enabled: true,
            tab_libraries: keys.map(String::from).to_vec(),
            ..Default::default()
        };
        let servers = [
            ("local", AdapterKind::Plex),
            ("den", AdapterKind::Jellyfin),
            ("nas", AdapterKind::Webdav),
        ];
        let secrets = servers.map(|(id, kind)| (id.to_owned(), tabs_of(kind)));
        for (id, secret) in &secrets {
            let scope = AdapterScope {
                adapter_id: id.clone(),
                kind: secret.kind.as_str().into(),
                library_entries: keys
                    .map(|key| AdapterLibraryEntry {
                        key: key.into(),
                        name: key.into(),
                    })
                    .to_vec(),
                scope_key: crate::adapters::compute_scope_key(secret),
                ..jellyfin_scope()
            };
            state
                .db
                .publish_adapter_sync(&scope, &[], &HashSet::new(), &HashSet::new(), true)
                .await
                .unwrap();
        }
        state
            .adapters
            .replace_configs(&secrets.into_iter().collect());

        let profile = Profile::everyone();
        let shelves = Shelves::load(&state, &profile).await.unwrap();
        // The folders of a WebDAV server are no libraries.
        assert!(!shelves.tabs.iter().any(|tab| tab.id.starts_with("nas")));
        assert_eq!(shelves.tabs.len(), 3 + 2 * keys.len());
        let ids: HashSet<&str> = shelves.tabs.iter().map(|tab| tab.id.as_str()).collect();
        assert_eq!(ids.len(), shelves.tabs.len(), "{ids:?}");
        for plain in ["clips", "den.7", "local.7"] {
            assert!(ids.contains(plain), "{ids:?}");
        }
        for tab in &shelves.tabs {
            let section = LibrarySection::Custom(tab.id.clone());
            for (feed, sort) in [
                (tab.feed(), LibrarySort::Recent),
                (format!("{}:az", tab.feed()), LibrarySort::Az),
            ] {
                assert_eq!(
                    parse_library_feed(&feed, None),
                    Some((section.clone(), sort)),
                    "{feed}"
                );
            }
        }
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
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
        let scope = jellyfin_scope();
        let seen_items: HashSet<String> = ["jf-dune".to_string()].into_iter().collect();
        let seen_variants: HashSet<String> = HashSet::new();
        state
            .db
            .publish_adapter_sync(
                &scope,
                &[AdapterItemUpdate {
                    item: jellyfin_item(),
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
        let source = Arc::new(LibrarySourceFacet {
            id: "local:nas-movies".into(),
            label: "NAS".into(),
        });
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

        deduper.insert(BrowseEntry::new(bare, 100, source.clone()));
        deduper.insert(BrowseEntry::new(imdb_only, 300, source.clone()));
        deduper.insert(BrowseEntry::new(rich, 200, source.clone()));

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
        deduper.insert(BrowseEntry::new(tv_show, 100, source.clone()));
        deduper.insert(BrowseEntry::new(anime_show, 250, source.clone()));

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

        deduper.insert(BrowseEntry::new(unmatched_e1, 10, source.clone()));
        deduper.insert(BrowseEntry::new(unmatched_e2, 20, source.clone()));
        deduper.insert(BrowseEntry::new(imdb_ep1, 30, source.clone()));
        deduper.insert(BrowseEntry::new(imdb_ep2, 40, source.clone()));
        deduper.insert(BrowseEntry::new(rich_adapter, 50, source.clone()));
        deduper.insert(BrowseEntry::new(canonical_movie, 60, source.clone()));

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
        let page = fetch_library_feed_page(
            &state,
            "library:anime",
            1,
            None,
            None,
            &LibraryFilter::default(),
        )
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
            fetch_library_feed_page(
                &state,
                "library:movies",
                1,
                None,
                None,
                &LibraryFilter::default(),
            )
            .await
        })
        .await
        .unwrap();
        let page2 = velvet_db::viewer::scope("kids".into(), async {
            fetch_library_feed_page(
                &state,
                "library:movies",
                2,
                None,
                None,
                &LibraryFilter::default(),
            )
            .await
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
        let anime = fetch_library_feed_page(
            &state,
            "library:anime",
            1,
            None,
            None,
            &LibraryFilter::default(),
        )
        .await
        .unwrap();
        assert_eq!(anime.items.len(), 2);
        assert!(anime.items.iter().all(|card| card.kind == MediaKind::Anime));
        for feed in ["library:tv", "library:movies"] {
            assert!(
                fetch_library_feed_page(&state, feed, 1, None, None, &LibraryFilter::default())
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
        let page = fetch_library_feed_page(
            &state,
            "library:anime",
            1,
            None,
            None,
            &LibraryFilter::default(),
        )
        .await
        .unwrap();
        assert!(
            page.items
                .iter()
                .any(|item| item.ids.tmdb == Some(4321) && item.kind == MediaKind::Anime)
        );
        assert!(
            fetch_library_feed_page(
                &state,
                "library:tv",
                1,
                None,
                None,
                &LibraryFilter::default()
            )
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
            fetch_library_feed_page(
                &state,
                "library:anime",
                1,
                None,
                None,
                &LibraryFilter::default(),
            )
            .await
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

    pub(super) fn update(file: LocalFile, episodes: &[(i64, i64)]) -> LocalFileUpdate {
        LocalFileUpdate {
            file,
            units: episodes
                .iter()
                .map(|&(season, episode)| LocalUnit {
                    season,
                    episode,
                    ..Default::default()
                })
                .collect(),
            sidecars: vec![],
            facts: None,
        }
    }

    pub(super) fn labelled(mut file: LocalFile, tags: &[&str], genres: &[&str]) -> LocalFile {
        file.nfo.tags = tags.iter().map(|&t| t.into()).collect();
        file.nfo.genres = genres.iter().map(|&g| g.into()).collect();
        file
    }

    pub(super) async fn titles(base: &str, query: &str) -> Vec<String> {
        let page = get_json(base, &format!("feed/library:{query}")).await;
        page["items"]
            .as_array()
            .unwrap_or_else(|| panic!("{query}: {page}"))
            .iter()
            .map(|item| item["title"].as_str().unwrap().to_owned())
            .collect()
    }

    pub(super) fn play(media: &str, at: Option<(u16, u16)>, percent: f32) -> WatchProgress {
        WatchProgress {
            media_id: media.into(),
            kind: if at.is_none() {
                MediaKind::Movie
            } else {
                MediaKind::Series
            },
            title: media.into(),
            season: at.map(|(season, _)| season),
            episode: at.map(|(_, episode)| episode),
            position_secs: f64::from(percent) * 60.,
            duration_secs: Some(6000.),
            percent,
            watched: percent >= 100.,
            last_played: chrono::Utc::now(),
        }
    }

    pub(super) async fn save_profile(state: &BrainState, profile: &Profile) {
        state
            .db
            .store_profile(&StoredProfile {
                profile: profile.clone(),
                playback: Default::default(),
            })
            .await
            .unwrap();
    }

    /// A film is one unit and a show one per episode in the library. Each title
    /// is named after the state it is in.
    #[tokio::test]
    async fn watch_filters_follow_owned_units_of_films_and_shows() {
        use velvet_proto::{AliasSpan, EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "mixed", LocalLibraryKind::Mixed);
        let (base, state, dir) = test_server(vec![cfg.clone()], SecretConfig::default()).await;
        let film = |n: i64, title: &str| {
            let id = format!("m{n}");
            let file = local_file(&id, "mixed", "movie", title, None, Some(n), 900 - n);
            update(file, &[])
        };
        let show = |n: i64, title: &str, season: i64, last: i64| {
            (1..=last)
                .map(|e| {
                    let id = format!("s{n}-{season}-{e}");
                    let file = local_file(&id, "mixed", "series", title, None, Some(n), 800 - n);
                    update(file, &[(season, e)])
                })
                .collect::<Vec<_>>()
        };
        let mut updates = vec![
            film(1, "Film new"),
            film(2, "Film opened"),
            film(3, "Film paused"),
            film(4, "Film done"),
            // A stray file nothing matched plays as itself.
            update(
                local_file("stray", "mixed", "movie", "Stray done", None, None, 50),
                &[],
            ),
            // One file with both episodes.
            update(
                local_file("s19", "mixed", "series", "Show double", None, Some(19), 70),
                &[(1, 1), (1, 2)],
            ),
        ];
        updates.extend(show(11, "Show new", 1, 3));
        updates.extend(show(12, "Show two of three", 1, 3));
        updates.extend(show(13, "Show paused", 1, 3));
        updates.extend(show(14, "Show done", 1, 2));
        updates.extend(show(15, "Show seen elsewhere", 2, 2));
        updates.extend(show(16, "Show special left", 1, 1));
        updates.extend(show(16, "Show special left", 0, 1));
        updates.extend(show(17, "Anime done", 2, 2));
        updates.extend(show(18, "Anime started", 1, 2));
        state
            .db
            .apply_local_scan(&[online_lib(&cfg)], &updates, &[])
            .await
            .unwrap();

        let rows = [
            play("movie:2", None, 0.5),
            play("movie:3", None, 40.),
            play("movie:4", None, 95.),
            play("local:stray", None, 100.),
            play("series:12", Some((1, 1)), 100.),
            // An older spelling of the same show.
            play("tv:12", Some((1, 2)), 100.),
            play("series:13", Some((1, 2)), 30.),
            play("series:14", Some((1, 1)), 100.),
            play("series:14", Some((1, 2)), 92.),
            // Seasons that aren't in the library say nothing about the one that is.
            play("series:14", Some((2, 1)), 10.),
            play("series:15", Some((1, 1)), 100.),
            play("series:16", Some((1, 1)), 100.),
            play("series:19", Some((1, 1)), 100.),
        ];
        state.db.upsert_watch_progress_batch(&rows).await.unwrap();
        // Two shows are anime works, watched in the numbering of the work: the
        // second season of 17 is a work of its own, units 1 and 2.
        for (tmdb, season, seen) in [("17", 2, 2), ("18", 1, 1)] {
            let work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, tmdb);
            let id = state.db.create_work(&work).await.unwrap();
            let mut alias = EntityAlias::new("tmdb", "tv", tmdb, id);
            alias.span = Some(AliasSpan {
                season: Some(season),
                ep_start: Some(1),
                ep_end: None,
                work_ep_start: None,
            });
            state.db.upsert_alias(&alias).await.unwrap();
            let receipt = serde_json::from_value(serde_json::json!({
                "work_id": id, "unit_kind": "episode", "unit_start": 1, "unit_end": seen,
                "position_secs": 1000.0, "percent": 100.0, "watched": true,
                "last_played": chrono::Utc::now(),
            }))
            .unwrap();
            state.db.upsert_watch_receipt(&receipt).await.unwrap();
        }

        let sorted = async |query: &str| {
            let mut found = titles(&base, query).await;
            found.sort();
            found
        };
        let in_progress = [
            "Anime started",
            "Film paused",
            "Show double",
            "Show paused",
            "Show special left",
            "Show two of three",
        ];
        let mut unwatched = vec!["Film new", "Film opened", "Show new", "Show seen elsewhere"];
        unwatched.extend(in_progress);
        unwatched.sort_unstable();
        assert_eq!(sorted("all?watch=in_progress").await, in_progress);
        assert_eq!(sorted("all?watch=unwatched").await, unwatched);
        assert_eq!(sorted("all?watch=all").await.len(), 14);
        assert_eq!(
            sorted("all?watch=&genre=&tag=&source=").await,
            sorted("all").await
        );
        assert_eq!(
            titles(&base, "movies:az?watch=unwatched").await,
            ["Film new", "Film opened", "Film paused"]
        );
        assert_eq!(
            titles(&base, "anime?watch=in_progress").await,
            ["Anime started"]
        );

        // Watching the rest of a show takes it off both lists.
        let rest = play("series:12", Some((1, 3)), 100.);
        state.db.upsert_watch_progress(&rest).await.unwrap();
        for query in ["all?watch=unwatched", "all?watch=in_progress"] {
            let left = sorted(query).await;
            assert!(!left.contains(&"Show two of three".into()), "{query}");
        }

        // Progress belongs to one viewer. Guest has none.
        let mut other = Profile::everyone();
        other.id = "profile:other".into();
        save_profile(&state, &other).await;
        for viewer in [velvet_db::viewer::GUEST, "profile:other"] {
            for (watch, want) in [("in_progress", 0), ("unwatched", 14)] {
                let filter = LibraryFilter::parse(Some(watch), None, None, None).unwrap();
                let feed = fetch_library_feed_page(&state, "library:all", 1, None, None, &filter);
                let page = velvet_db::viewer::scope(viewer.into(), feed).await.unwrap();
                assert_eq!(page.items.len(), want, "{viewer} {watch}");
            }
        }

        for (query, status) in [
            ("feed/library:all?watch=watched", 400),
            ("feed/library:all?watch=In_Progress", 400),
            ("library/facets?section=library", 400),
            ("library/facets?section=", 400),
            ("library/facets?section=tv", 200),
        ] {
            let response = reqwest::get(format!("{base}/api/v1/{query}"))
                .await
                .unwrap();
            assert_eq!(response.status().as_u16(), status, "{query}");
            // What a viewer may see is private even where the request was wrong.
            if query.starts_with("library/") {
                let headers = response.headers();
                assert_eq!(headers["cache-control"], "private, no-store", "{query}");
                assert_eq!(headers["referrer-policy"], "no-referrer", "{query}");
                assert_eq!(headers["x-content-type-options"], "nosniff", "{query}");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Progress is where playing left it: under the id of a copy that has since
    /// been merged, or as a receipt that means a different unit than its number.
    #[tokio::test]
    async fn watch_filters_match_progress_to_the_unit_it_belongs_to() {
        use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "mixed", LocalLibraryKind::Mixed);
        let (base, state, dir) = test_server(vec![cfg.clone()], SecretConfig::default()).await;
        let work = async |title: &str, tmdb: Option<&str>| {
            let work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, title);
            let id = state.db.create_work(&work).await.unwrap();
            if let Some(tmdb) = tmdb {
                let alias = EntityAlias::new("tmdb", "tv", tmdb, id);
                state.db.upsert_alias(&alias).await.unwrap();
            }
            id
        };
        let receipt = async |work: i64, unit: &str, season: Option<u16>, number: u32| {
            let receipt = serde_json::from_value(serde_json::json!({
                "work_id": work, "unit_kind": unit, "season": season,
                "unit_start": number, "unit_end": number,
                "position_secs": 1000.0, "percent": 100.0, "watched": true,
                "last_played": chrono::Utc::now(),
            }))
            .unwrap();
            state.db.upsert_watch_receipt(&receipt).await.unwrap();
        };
        let extra = work("Work special", Some("21")).await;
        let special = work("Show special", Some("22")).await;
        let unmatched = work("Work only", None).await;

        let file = |id: &str, kind: &str, title: &str, tmdb: Option<i64>| {
            local_file(id, "mixed", kind, title, None, tmdb, 100)
        };
        let with_imdb = |mut file: LocalFile| {
            file.imdb_id = Some("tt0000025".into());
            file
        };
        let of_work = |mut file: LocalFile| {
            file.work_id = Some(unmatched);
            file
        };
        let mut updates = vec![
            update(file("a1", "anime", "Work special", Some(21)), &[(1, 1)]),
            update(file("b0", "anime", "Show special", Some(22)), &[(0, 2)]),
            update(file("b1", "anime", "Show special", Some(22)), &[(1, 1)]),
            update(file("c1", "anime", "Credits skipped", Some(23)), &[(1, 1)]),
            update(with_imdb(file("d", "movie", "Two copies", None)), &[]),
            update(of_work(file("e1", "anime", "Work only", None)), &[(1, 1)]),
            update(of_work(file("e2", "anime", "Work only", None)), &[(1, 2)]),
            update(of_work(file("e3", "anime", "Work only", None)), &[(1, 3)]),
            // Nothing says which episode of the show this is.
            update(file("f", "series", "No numbers", Some(26)), &[]),
        ];
        let scan = async |updates: &[LocalFileUpdate]| {
            let library = [online_lib(&cfg)];
            state
                .db
                .apply_local_scan(&library, updates, &[])
                .await
                .unwrap();
        };
        scan(&updates).await;
        let lists = async || {
            let mut lists = Vec::new();
            for watch in ["unwatched", "in_progress"] {
                let mut found = titles(&base, &format!("all?watch={watch}")).await;
                found.sort();
                lists.push(found.join(", "));
            }
            lists
        };
        let everything =
            "Credits skipped, No numbers, Show special, Two copies, Work only, Work special";
        assert_eq!(lists().await, [everything, ""]);

        // A work's own special 1 isn't episode 1, and a show's special 2 is
        // special 2, not episode 2.
        receipt(extra, "special", None, 1).await;
        receipt(special, "special", Some(0), 2).await;
        let rows = [
            // Enough for an anime, not for the TV work its receipt is kept under.
            play("series:23", Some((1, 1)), 88.5),
            // Watched before a matched copy of the same film turned up.
            play("local:d", None, 100.),
            // An episode the library can't say it has.
            play("series:26", Some((1, 1)), 100.),
            // The file itself was played, without a number.
            play("local:e1", None, 100.),
        ];
        state.db.upsert_watch_progress_batch(&rows).await.unwrap();
        let copy = with_imdb(file("d2", "movie", "Two copies", Some(25)));
        updates.push(update(copy, &[]));
        scan(&updates).await;
        assert_eq!(
            lists().await,
            [
                "No numbers, Show special, Work only, Work special",
                "Show special, Work only"
            ]
        );

        // The rest of both shows, in the numbers of their works.
        receipt(special, "episode", None, 1).await;
        receipt(unmatched, "episode", None, 2).await;
        assert_eq!(
            lists().await,
            ["No numbers, Work only, Work special", "Work only"]
        );
        receipt(unmatched, "episode", None, 3).await;
        assert_eq!(lists().await, ["No numbers, Work special", ""]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn of_two_plays_at_the_same_time_the_watched_one_counts() {
        let at = chrono::Utc::now();
        let play = |secs: i64, watched: bool| Play {
            at: at + chrono::Duration::seconds(secs),
            watched,
            paused: !watched,
        };
        let newest = |plays: [Play; 2]| Play::newest(plays.into_iter()).unwrap().watched;
        assert!(newest([play(0, true), play(0, false)]));
        assert!(newest([play(0, false), play(0, true)]));
        // Starting over later still does.
        assert!(!newest([play(0, true), play(1, false)]));
    }

    #[tokio::test]
    async fn filters_combine_across_copies_and_page_over_matches_only() {
        let root = library_scratch();
        let mut nas = make_local_cfg(root.path(), "nas", LocalLibraryKind::Movies);
        nas.name = "Living Room NAS".into();
        let usb = make_local_cfg(root.path(), "usb", LocalLibraryKind::Movies);
        let (base, state, dir) =
            test_server(vec![nas.clone(), usb.clone()], SecretConfig::default()).await;
        assert_eq!(
            get_json(&base, "library/facets?section=movies").await,
            serde_json::json!({"section": "movies", "genres": [], "tags": [], "sources": []})
        );
        let mut updates: Vec<_> = (1..=70)
            .map(|n| {
                let title = format!("Film {n:02}");
                let file = local_file(&title, "nas", "movie", &title, None, Some(n), n);
                let tags: &[&str] = if n % 2 == 0 { &["Even"] } else { &[] };
                update(labelled(file, tags, &["Drama"]), &[])
            })
            .collect();
        // A second copy brings its own labels to the same title.
        let copy = local_file("copy", "usb", "movie", "Film 02", None, Some(2), 2);
        updates.push(update(labelled(copy, &["EVEN", "Keep"], &["Noir"]), &[]));
        state
            .db
            .apply_local_scan(&[online_lib(&nas), online_lib(&usb)], &updates, &[])
            .await
            .unwrap();
        let mut on_server = jellyfin_item();
        on_server.title = "Server Show".into();
        on_server.tmdb_id = Some(500);
        seed_jellyfin(&state, "ok", vec![(on_server, 1, 1, "a.mkv".into())]).await;

        let first = get_json(&base, "feed/library:movies:az?tag=even").await;
        let second = get_json(&base, "feed/library:movies:az?tag=even&page=2").await;
        assert_eq!(first["items"].as_array().unwrap().len(), 30);
        assert_eq!(first["has_more"], true);
        assert_eq!(second["items"].as_array().unwrap().len(), 5);
        assert_eq!(second["has_more"], false);
        assert_eq!(second["items"][4]["title"], "Film 70");

        for (query, want) in [
            ("all?tag=keep&genre=drama", &["Film 02"][..]),
            ("all?genre=NOIR&source=local:nas", &["Film 02"]),
            ("all?source=local:usb", &["Film 02"]),
            ("all?source=adapter:jf-home", &["Server Show"]),
            ("all?genre=sci-fi", &["Server Show"]),
            ("tv?tag=Even", &[]),
            ("all?tag=Eve", &[]),
            ("all?source=usb", &[]),
            ("all?source=local:USB", &[]),
            ("all?source=local:usb&watch=in_progress", &[]),
        ] {
            assert_eq!(titles(&base, query).await, want, "{query}");
        }
        let all = get_json(&base, "library/facets").await;
        assert_eq!(all["section"], "all");
        assert_eq!(
            all["genres"],
            serde_json::json!(["Drama", "Noir", "Sci-Fi"])
        );
        assert_eq!(all["tags"], serde_json::json!(["Even", "Keep"]));
        assert_eq!(
            all["sources"],
            serde_json::json!([
                {"id": "adapter:jf-home", "label": "Home JF"},
                {"id": "local:nas", "label": "Living Room NAS"},
                {"id": "local:usb", "label": "usb"},
            ])
        );
        let tv = get_json(&base, "library/facets?section=tv").await;
        assert_eq!(tv["tags"], serde_json::json!([]));
        assert_eq!(tv["sources"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Nothing about a title a restricted viewer can't open shows in a facet, and
    /// asking for it by name finds nothing either.
    #[tokio::test]
    async fn facets_and_filters_never_name_blocked_titles() {
        use velvet_proto::{AliasSpan, EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let root = library_scratch();
        let kids = make_local_cfg(root.path(), "kids", LocalLibraryKind::Mixed);
        let adults = make_local_cfg(root.path(), "adults", LocalLibraryKind::Movies);
        let (_base, state, dir) =
            test_server(vec![kids.clone(), adults.clone()], SecretConfig::default()).await;
        let film = |id: &str, library: &str, tmdb: i64, cert: Option<&str>, label: &str| {
            let mut file = local_file(id, library, "movie", id, None, Some(tmdb), tmdb);
            file.certification = cert.map(Into::into);
            update(labelled(file, &[label], &[label]), &[])
        };
        let mut anime = film("anime", "kids", 6, Some("TV-G"), "Dark");
        anime.file.media_kind = "anime".into();
        let updates = [
            film("ok", "kids", 1, Some("G"), "Cartoon"),
            film("gory", "kids", 2, Some("R"), "Gore"),
            film("unrated", "kids", 3, None, "Mystery"),
            // Two copies of one film. Only the one in `kids` may speak for it.
            film("shared", "kids", 4, Some("PG"), "Family"),
            film("shared-adults", "adults", 4, Some("PG"), "Secret"),
            film("elsewhere", "adults", 5, Some("G"), "Hidden"),
            anime,
        ];
        state
            .db
            .apply_local_scan(&[online_lib(&kids), online_lib(&adults)], &updates, &[])
            .await
            .unwrap();
        // Only the work the anime is linked to knows how mature it is.
        let work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Anime");
        let work = state.db.create_work(&work).await.unwrap();
        for (namespace, entity, id) in [("tmdb", "tv", "6"), ("anilist", "anime", "60")] {
            let mut alias = EntityAlias::new(namespace, entity, id, work);
            alias.provenance = crate::anime_crosswalk::CROSSWALK_PROVENANCE.into();
            // One cour of the show. Only linking finds a work by a span.
            alias.span = (namespace == "tmdb").then_some(AliasSpan {
                season: Some(1),
                ep_start: Some(1),
                ep_end: None,
                work_ep_start: None,
            });
            state.db.upsert_alias(&alias).await.unwrap();
        }
        state
            .db
            .set_work_certification(work, Some("TV-MA"))
            .await
            .unwrap();
        let mut profile = Profile::everyone();
        profile.id = "profile:kids".into();
        profile.is_kids = true;
        profile.max_maturity = Some(MaturityCeiling::Pg);
        profile.unrated_policy = UnratedPolicy::Block;
        profile.source_policy.allowed_local_libraries = Some(vec!["kids".into()]);
        save_profile(&state, &profile).await;
        velvet_db::viewer::scope(profile.id.clone(), async {
            let found = facets(&state, &profile, LibrarySection::All).await.unwrap();
            let summary = discovery_summary(&state, &profile).await.unwrap();
            assert_eq!(summary.sections, ["movies"], "the one anime is blocked");
            assert_eq!(found.genres, ["Cartoon", "Family"]);
            assert_eq!(found.tags, ["Cartoon", "Family"]);
            assert_eq!(found.sources.len(), 1);
            assert_eq!(found.sources[0].id, "local:kids");
            for (tag, want) in [
                ("Cartoon", 1),
                ("Family", 1),
                ("Gore", 0),
                ("Mystery", 0),
                ("Secret", 0),
                ("Hidden", 0),
                ("Dark", 0),
            ] {
                let filter = LibraryFilter::parse(Some("unwatched"), None, Some(tag), None);
                let filter = filter.unwrap();
                let page = fetch_library_feed_page(&state, "library:all", 1, None, None, &filter);
                assert_eq!(page.await.unwrap().items.len(), want, "{tag}");
            }
            let filter = LibraryFilter::parse(None, None, None, Some("local:adults")).unwrap();
            let page = fetch_library_feed_page(&state, "library:all", 1, None, None, &filter);
            assert!(page.await.unwrap().items.is_empty());
        })
        .await;
        let found = facets(&state, &Profile::everyone(), LibrarySection::Movies).await;
        assert_eq!(found.unwrap().tags.len(), 6);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An anime blocked by the rating of its work is gone before pages are cut,
    /// so it neither shortens one nor promises another.
    #[tokio::test]
    async fn anime_blocked_by_its_work_takes_no_place_on_a_page() {
        use velvet_proto::{AliasSpan, EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let root = library_scratch();
        let cfg = make_local_cfg(root.path(), "anime", LocalLibraryKind::Anime);
        let (_base, state, dir) = test_server(vec![cfg.clone()], SecretConfig::default()).await;
        // The newest one, so it would be on the first page.
        let updates: Vec<_> = (1..=31)
            .map(|n| {
                let id = format!("a{n:02}");
                let file = local_file(&id, "anime", "anime", &id, None, Some(n), n);
                update(with_cert(file, "G"), &[(1, 1)])
            })
            .collect();
        state
            .db
            .apply_local_scan(&[online_lib(&cfg)], &updates, &[])
            .await
            .unwrap();
        let work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "a31");
        let work = state.db.create_work(&work).await.unwrap();
        for (namespace, entity, id) in [("tmdb", "tv", "31"), ("anilist", "anime", "310")] {
            let mut alias = EntityAlias::new(namespace, entity, id, work);
            alias.provenance = crate::anime_crosswalk::CROSSWALK_PROVENANCE.into();
            // One cour of the show. Only linking finds a work by a span.
            alias.span = (namespace == "tmdb").then_some(AliasSpan {
                season: Some(1),
                ep_start: Some(1),
                ep_end: None,
                work_ep_start: None,
            });
            state.db.upsert_alias(&alias).await.unwrap();
        }
        state
            .db
            .set_work_certification(work, Some("TV-MA"))
            .await
            .unwrap();
        let mut kids = Profile::everyone();
        kids.id = "profile:kids".into();
        kids.max_maturity = Some(MaturityCeiling::Pg);
        save_profile(&state, &kids).await;
        for (viewer, more) in [("profile:kids", false), ("household", true)] {
            let filter = LibraryFilter::default();
            let feed = fetch_library_feed_page(&state, "library:anime", 1, None, None, &filter);
            let page = velvet_db::viewer::scope(viewer.into(), feed).await.unwrap();
            assert_eq!((page.items.len(), page.has_more), (30, more), "{viewer}");
            assert_eq!(page.items.iter().any(|item| item.id == "anime:31"), more);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
