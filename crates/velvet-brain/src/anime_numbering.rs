//! Which unit of an anime work an owned file is, and which file a unit is.
//!
//! The crosswalk's spans use TMDb's seasons. Files often follow TVDB (Sonarr,
//! most media servers), which cuts the same episodes differently: *Dragon Ball
//! Super* is one season of 131 on TMDb and five on TVDB, and S02E01 of *Dragon
//! Ball Z Kai* is another episode on each. So every library and server is
//! compared with TMDb's seasons first, and only renumbered when the two are
//! known to line up. What can't be placed is never guessed and never dropped:
//! it is listed once, as the file numbers it, after the regular episodes.
//!
//! Work pages and playback both ask here, so what a page offers is what plays.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use velvet_db::adapters::{AdapterItem, AdapterShowKey, AdapterUnit};
use velvet_db::local::{LocalFile, LocalShowKey, LocalUnit, SpecialPlacement};
use velvet_proto::{AliasSpan, AliasState, EntityAlias, WorkRecord, WorkStatus};

use crate::BrainState;
use crate::anime_crosswalk::{
    self, ShowLink, link_order, regular_seasons, span_unit, tmdb_links_for_work,
};
use crate::series::ShowIds;

/// `(season number, episode count)`, regular seasons only, ascending.
type Seasons = Vec<(u16, u32)>;
type Coordinate = (u16, u16);

/// Where a file comes from. Each numbers its episodes in one way.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Source {
    Library(String),
    Server(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Layout {
    /// TMDb's seasons, give or take a stray file.
    Tmdb,
    /// The same episodes in the same order, cut into other seasons. Holds how
    /// many come before season 1, season 2, ...
    Renumbered(Vec<u32>),
    /// Other seasons, and no telling where the second one starts.
    Unaligned,
}

fn lengths(owned: &BTreeSet<Coordinate>) -> BTreeMap<u16, u32> {
    let mut out = BTreeMap::new();
    for &(season, episode) in owned {
        out.insert(season, u32::from(episode));
    }
    out
}

fn total(seasons: &[(u16, u32)]) -> u32 {
    seasons.iter().map(|(_, n)| n).sum()
}

fn offsets(lengths: impl Iterator<Item = u32>) -> Vec<u32> {
    lengths
        .scan(0, |before, n| {
            let start = *before;
            *before += n;
            Some(start)
        })
        .collect()
}

fn lists(seasons: &[(u16, u32)], (season, episode): Coordinate) -> bool {
    seasons
        .iter()
        .any(|&(s, n)| s == season && u32::from(episode) <= n)
}

impl Layout {
    /// `parts` are the positions in the whole run where an AniList part ends,
    /// `listing` another index of the same show with seasons of its own.
    fn of(
        tmdb: &[(u16, u32)],
        owned: &BTreeSet<Coordinate>,
        parts: &BTreeSet<u32>,
        listing: &[(u16, u32)],
    ) -> Self {
        let own = lengths(owned);
        let Some(&(newest, _)) = tmdb.iter().rev().find(|(_, n)| *n > 0) else {
            // Nothing to compare with. Every numbering starts with the same
            // season, and the next ones can begin anywhere.
            return if own.keys().any(|&season| season != 1) {
                Self::Unaligned
            } else {
                Self::Tmdb
            };
        };
        let length = |season| tmdb.iter().find(|(s, _)| *s == season).map(|(_, n)| *n);
        let short = |season: u16| {
            let has = own.get(&season);
            has.is_some_and(|&has| length(season).is_some_and(|n| has < n))
        };
        // The newest season, or one TMDb only announced, can be ahead of what
        // TMDb lists. When an earlier one ends too soon, its episodes moved
        // there instead.
        let ahead = |season: u16| {
            season >= newest
                && length(season).is_some()
                && !own.range(..season).any(|(&s, _)| short(s))
        };
        let mut outside = owned
            .iter()
            .copied()
            .filter(|at| !lists(tmdb, *at))
            .peekable();
        if outside.peek().is_none() {
            return Self::Tmdb;
        }
        let conflicts: Vec<Coordinate> = outside.filter(|at| !ahead(at.0)).collect();
        if total(listing) == total(tmdb)
            && listing.iter().map(|(s, _)| *s).eq(1..=listing.len() as u16)
            && owned.iter().all(|&at| lists(listing, at))
        {
            return Self::Renumbered(offsets(listing.iter().map(|(_, n)| *n)));
        }
        if conflicts.is_empty() {
            return Self::Tmdb;
        }
        if own.keys().copied().eq(1..=own.len() as u16) {
            let starts = offsets(own.values().copied());
            // The whole run is there. Seasons that only trade one episode can
            // as well be an unowned one, and one that just aired.
            let same_total = owned.len() as u32 == total(tmdb)
                && own.values().sum::<u32>() == total(tmdb)
                && (own.len() != tmdb.len() || conflicts.len() > 1);
            // Every season but the last ends where an AniList part does.
            let on_parts = own.len() > 1 && starts[1..].iter().all(|n| parts.contains(n));
            // Plain running numbers under "Season 1".
            let running = own.len() == 1 && conflicts.len() * 2 >= owned.len();
            if same_total || on_parts || running {
                return Self::Renumbered(starts);
            }
        }
        // One stray file says nothing about the others. One that continues its
        // season does, while another season ends too soon.
        let [(season, episode)] = conflicts[..] else {
            return Self::Unaligned;
        };
        let end = match length(season) {
            None if season == newest + 1 => Some(0),
            end => end,
        };
        let continues = end.is_some_and(|end| u32::from(episode) == end + 1);
        if continues && listing != tmdb && own.keys().any(|&s| s != season && short(s)) {
            Self::Unaligned
        } else {
            Self::Tmdb
        }
    }

    /// TMDb's number for a file's.
    fn to_tmdb(&self, tmdb: &[(u16, u32)], (season, episode): Coordinate) -> Option<Coordinate> {
        let position = match self {
            Self::Tmdb => return Some((season, episode)),
            Self::Renumbered(starts) => {
                let index = usize::from(season).checked_sub(1)?;
                let position = starts.get(index)? + u32::from(episode);
                if starts.get(index + 1).is_some_and(|&end| position > end) {
                    return None;
                }
                position
            }
            Self::Unaligned if season == 1 && total(tmdb) == 0 => return Some((season, episode)),
            Self::Unaligned if season == 1 => u32::from(episode),
            Self::Unaligned => return None,
        };
        let mut before = 0;
        for &(season, count) in tmdb {
            if position <= before + count {
                return Some((season, u16::try_from(position - before).ok()?));
            }
            before += count;
        }
        None
    }

    /// A file's number for TMDb's.
    fn to_file(&self, tmdb: &[(u16, u32)], (season, episode): Coordinate) -> Option<Coordinate> {
        let starts = match self {
            Self::Tmdb => return Some((season, episode)),
            Self::Renumbered(starts) => starts.as_slice(),
            Self::Unaligned if total(tmdb) == 0 => {
                return (season == 1).then_some((season, episode));
            }
            Self::Unaligned => &[0],
        };
        let mut before = 0;
        for &(s, count) in tmdb {
            if s != season {
                before += count;
                continue;
            }
            if u32::from(episode) > count {
                return None;
            }
            let position = before + u32::from(episode);
            let index = starts.partition_point(|&start| start < position) - 1;
            return Some((
                u16::try_from(index + 1).ok()?,
                u16::try_from(position - starts[index]).ok()?,
            ));
        }
        None
    }
}

/// One TMDb show of the work, and how each source numbers it.
struct Show {
    link: ShowLink,
    /// Its place in [`show_slots`], which its specials and extras count from.
    slot: u32,
    /// Confirmed links of every work on this show.
    owners: Vec<EntityAlias>,
    seasons: Seasons,
    layouts: HashMap<Source, Layout>,
    /// This work opens the show: it takes in what no other part has.
    opening: bool,
    /// Bare numbers (`Show - 15`) are indexed as S01E15. Trust that for one
    /// cour with identical numbering, never for a show in several parts.
    absolute: bool,
}

impl Show {
    fn layout(&self, source: &Source) -> &Layout {
        self.layouts.get(source).unwrap_or(&Layout::Tmdb)
    }

    fn unit(&self, (season, episode): Coordinate) -> Option<u32> {
        self.link
            .spans
            .iter()
            .find_map(|span| span_unit(span.as_ref(), season, episode))
    }

    /// TMDb's number of a unit, unless another range or part claims it too.
    fn tmdb_coordinate(&self, work: i64, unit: u32) -> Option<Coordinate> {
        let mut at = self
            .link
            .spans
            .iter()
            .filter_map(|span| anime_crosswalk::unit_tmdb_coords(span.as_ref(), unit));
        let (season, episode) = at.next()?;
        let episode = u16::try_from(episode).ok().filter(|&n| n > 0)?;
        if season == 0 || at.next().is_some() {
            return None;
        }
        let spanned = self.link.spans.iter().any(Option::is_some);
        let mut owners = self.owners.iter().filter(|a| {
            !spanned
                || a.span.is_some_and(|s| {
                    s.season.unwrap_or(1) == season
                        && s.covers(Some(season), Some(u32::from(episode)))
                })
        });
        (owners.next().is_some_and(|a| a.work_id == work) && owners.next().is_none())
            .then_some((season, episode))
    }
}

/// An indexed episode.
#[derive(Clone, Debug)]
pub(crate) struct Indexed {
    pub source: Source,
    /// The file, or the server's item.
    pub id: String,
    pub tmdb: Option<i64>,
    pub work: Option<i64>,
    pub at: (i64, i64),
    /// Its name has a running number and no season.
    pub absolute: bool,
}

impl Indexed {
    pub(crate) fn local(file: &LocalFile, unit: &LocalUnit) -> Self {
        Self {
            source: Source::Library(file.library_id.clone()),
            id: file.file_id.clone(),
            tmdb: file.tmdb_id,
            work: file.work_id,
            at: (unit.season, unit.episode),
            absolute: unit.abs_episode.is_some(),
        }
    }

    pub(crate) fn server(item: &AdapterItem, unit: &AdapterUnit) -> Self {
        Self {
            source: Source::Server(item.adapter_id.clone()),
            id: item.item_uid.clone(),
            tmdb: item.tmdb_id,
            work: item.work_id,
            at: (unit.season, unit.episode),
            absolute: unit.abs_episode.is_some(),
        }
    }

    /// As its name numbers it.
    pub(crate) fn label(&self) -> String {
        let (season, episode) = self.at;
        if self.absolute {
            format!("E{episode:02}")
        } else {
            format!("S{season:02}E{episode:02}")
        }
    }
}

/// What an indexed episode is on a work's page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    Unit(u32),
    /// No unit is known to be this file. Listed here under a number that no
    /// unit has.
    Extra(u32),
    Elsewhere,
}

/// A file no unit is known to be, by its own number. A bare `15` and `S01E15`
/// can be different episodes, and so can those of two shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Unmatched {
    /// The show's slot.
    show: u32,
    qualified: bool,
    season: u32,
    episode: u32,
}

enum Found {
    Unit(u32),
    Unmatched(Unmatched),
    Elsewhere,
}

impl Unmatched {
    /// `S02E05` is 2005, wherever no regular unit or special can be.
    fn plain(self, regular: u32, shared: bool) -> Option<u32> {
        let end = if shared { SPECIALS } else { OVERFLOW };
        (self.show == 0
            && self.qualified
            && self.episode < BLOCK
            // A block the regular units haven't reached.
            && self.season > regular / BLOCK)
            .then(|| self.season.checked_mul(BLOCK)?.checked_add(self.episode))?
            .filter(|&n| n < end)
    }

    /// A bare `15` is 60015, whether or not there is an `S01E15` too.
    fn bare(self) -> Option<u32> {
        (self.show == 0 && !self.qualified && self.season == 1)
            .then(|| OVERFLOW.checked_add(self.episode))?
            .filter(|&n| n < SCATTERED)
    }

    /// Where to start looking for a number among the rest. Seasons of a usual
    /// length, of different shows, don't meet.
    fn scattered(self) -> u32 {
        let own = u64::from(self.season) * u64::from(BLOCK) + u64::from(self.episode);
        let apart = u64::from(self.show) * 232 + u64::from(!self.qualified) * 116;
        ((own + apart) % u64::from(SCATTERED_LEN)) as u32
    }
}

/// Extras are numbered in blocks of a thousand, one per season. What doesn't
/// fit there is numbered from `OVERFLOW` up: first the bare numbers, then
/// everything else from `SCATTERED` up. Neither can take a number of another
/// kind, so files that come later don't move the ones already there.
const BLOCK: u32 = 1000;
const OVERFLOW: u32 = 60_000;
const SCATTERED: u32 = 62_000;
const SCATTERED_LEN: u32 = u16::MAX as u32 - SCATTERED + 1;

/// Specials of a work's second show start here, those of the third at twice
/// this. The first show's keep their Season 0 numbers. With more than one
/// show, no extra is numbered from here to `OVERFLOW`.
const SPECIALS: u32 = 10_000;
const SLOTS: usize = (OVERFLOW / SPECIALS) as usize;

/// Whether a number can be a unit of a work this long, and not an extra's.
pub(crate) const fn is_regular(unit: u32, regular: u32) -> bool {
    unit / BLOCK <= regular / BLOCK
}

/// The TMDb shows a work has ever been linked to, in that order. Bookmarks of
/// specials and extras hold numbers counted from a show's place here, so that
/// can't change when another link comes or goes, whichever season it is for.
fn slots_key(work: i64) -> String {
    format!("anime:show_slots:{work}")
}

async fn show_slots(state: &BrainState, work: i64) -> Result<Vec<u64>> {
    let raw = state.db.kv_get(&slots_key(work)).await?;
    Ok(raw
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default())
}

/// Add the shows that have no slot yet, the oldest link first. When all are
/// taken, a show that is no longer linked gives up its own.
fn assign_slots(slots: &mut Vec<u64>, links: &[ShowLink]) {
    let mut new: Vec<_> = links.iter().filter(|l| !slots.contains(&l.tmdb)).collect();
    new.sort_by_key(|link| link.since);
    for link in new {
        if slots.len() < SLOTS {
            slots.push(link.tmdb);
        } else if let Some(slot) = slots
            .iter_mut()
            .find(|tmdb| !links.iter().any(|l| l.tmdb == **tmdb))
        {
            *slot = link.tmdb;
        }
    }
}

/// Keep `slots`, unless someone else just stored theirs. The next page reads
/// those.
async fn store_slots(state: &BrainState, work: i64, read: &[u64], slots: &[u64]) -> Result<()> {
    static WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _write = WRITE.lock().await;
    if show_slots(state, work).await? == read {
        let raw = serde_json::to_string(slots)?;
        state.db.kv_set(&slots_key(work), &raw).await?;
    }
    Ok(())
}

/// A Season 0 episode as its host lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Special {
    pub unit: u32,
    /// The regular unit it comes before. Past the last one, it closes the list.
    pub before: u32,
    /// An `.nfo` puts it there. Everything else is at the end.
    pub placed: bool,
}

/// Index coordinates to look one unit up by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ask {
    pub tmdb: Option<i64>,
    pub season: u16,
    pub episode: u16,
    pub absolute: Option<u32>,
    /// What a file name without a season has to say.
    pub label: u32,
    pub from: Sources,
    /// By a file's own number, which no unit is known to have.
    pub extra: bool,
}

impl Ask {
    fn special(tmdb: i64, episode: u16) -> Self {
        Self {
            tmdb: Some(tmdb),
            season: 0,
            episode,
            absolute: None,
            label: u32::from(episode),
            from: Sources::AllBut(Vec::new()),
            extra: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Sources {
    /// Running numbers count from every source.
    AllBut(Vec<Source>),
    Only(Source),
}

impl Sources {
    pub(crate) fn admits(&self, source: &Source, absolute: bool) -> bool {
        match self {
            Self::AllBut(renumbered) => absolute || !renumbered.contains(source),
            Self::Only(one) => one == source,
        }
    }
}

pub(crate) struct WorkNumbering {
    work: i64,
    /// Regular units by the schedule.
    scheduled: u32,
    /// The same, counting those only owned yet, for telling extras from them.
    regular: u32,
    /// A finished work has no unit past this one.
    last: Option<u32>,
    /// By slot.
    shows: Vec<Show>,
    /// The work is, or was, linked to more than one show.
    shared: bool,
    /// Indexed episodes of this work's shows, whoever may see them: how a
    /// source is numbered doesn't depend on who asks.
    copies: Vec<Indexed>,
    extras: HashMap<Unmatched, u32>,
    /// Where an `.nfo` puts a show's specials.
    placements: HashMap<(usize, i64), SpecialPlacement>,
}

/// What the index has on the shows, including other works' parts of them.
#[derive(Default)]
struct Inventory {
    rows: Vec<Indexed>,
    /// Those that can be this work's, as in `EpisodeRows::load`.
    ours: Vec<Indexed>,
}

impl WorkNumbering {
    pub(crate) async fn load(state: &BrainState, work: &WorkRecord) -> Result<Self> {
        let id = work.work_id;
        let (mut links, imdb) = if anime_crosswalk::is_episodic(work.entity_kind) {
            (
                tmdb_links_for_work(state, id).await,
                crate::anime::work_imdb_id(state, id).await,
            )
        } else {
            (Vec::new(), None)
        };
        let schedule = state.db.work_schedule(id).await.ok().flatten();
        let scheduled = crate::anime::regular_unit_count(work, schedule.as_ref());
        let known = if links.is_empty() {
            Vec::new()
        } else {
            show_slots(state, id).await?
        };
        let mut slots = known.clone();
        assign_slots(&mut slots, &links);
        let slot = |tmdb: u64| slots.iter().position(|&s| s == tmdb).unwrap_or(SLOTS);
        links.sort_by_key(|link| slot(link.tmdb));
        let mut numbering = Self {
            work: id,
            scheduled,
            regular: scheduled,
            last: last_unit(work),
            shows: Vec::with_capacity(links.len()),
            shared: slots.len() > 1,
            copies: Vec::new(),
            extras: HashMap::new(),
            placements: HashMap::new(),
        };
        let servers = state.adapters.enabled_adapter_ids();
        let mut found = Inventory::default();
        if state.has_local_libraries() || !servers.is_empty() {
            // Each show has an IMDb id of its own. A work's can only rule out
            // copies of another show when there is just one.
            let imdb = imdb.as_deref().filter(|_| links.len() < 2);
            for index in 0..links.len().max(1) {
                let ids = ShowIds {
                    tmdb: links.get(index).and_then(|l| i64::try_from(l.tmdb).ok()),
                    imdb,
                    work: Some(id),
                };
                numbering
                    .index(state, &servers, index, ids, &mut found)
                    .await?;
            }
        }
        numbering.copies = found.ours;
        for link in links {
            let slot = slot(link.tmdb) as u32;
            let show = numbering.show(state, link, slot, &found.rows).await?;
            numbering.shows.push(show);
        }
        // An airing run can be longer than its schedule says.
        let furthest = numbering
            .copies
            .iter()
            .filter_map(|copy| match numbering.find(copy) {
                Found::Unit(unit) => Some(unit),
                _ => None,
            })
            .max();
        numbering.regular = numbering.regular.max(furthest.unwrap_or(0));
        numbering.number_extras();
        // Only once a number that counts from a slot is handed out.
        let counted =
            || !numbering.extras.is_empty() || numbering.copies.iter().any(|copy| copy.at.0 == 0);
        if slots != known && counted() {
            store_slots(state, id, &known, &slots).await?;
        }
        Ok(numbering)
    }

    /// Every copy of one show. A copy without a show of its own counts once.
    async fn index(
        &mut self,
        state: &BrainState,
        servers: &[String],
        index: usize,
        ids: ShowIds<'_>,
        found: &mut Inventory,
    ) -> Result<()> {
        let show = ShowIds { work: None, ..ids };
        let mut seen: HashSet<_> = found
            .rows
            .iter()
            .map(|copy| (copy.id.clone(), copy.at))
            .collect();
        let mut add = |copy: Indexed, imdb: Option<&str>| {
            if (index > 0 && copy.tmdb.is_none())
                || !show.agree(copy.tmdb, imdb, copy.work)
                || !seen.insert((copy.id.clone(), copy.at))
            {
                return false;
            }
            if ids.agree(copy.tmdb, imdb, copy.work) {
                found.ours.push(copy.clone());
            }
            found.rows.push(copy);
            true
        };
        let keys = [
            ids.tmdb.map(LocalShowKey::Tmdb),
            ids.imdb.map(LocalShowKey::Imdb),
            ids.work.map(LocalShowKey::Work),
        ];
        for key in keys.into_iter().flatten() {
            for (file, unit) in state.db.local_series_units(key, None).await? {
                if state.local_config(&file.library_id).is_some()
                    && add(Indexed::local(&file, &unit), file.imdb_id.as_deref())
                    && let Some(position) = unit.placement()
                {
                    self.placements
                        .entry((index, unit.episode))
                        .or_insert(position);
                }
            }
        }
        let keys = [
            ids.tmdb.map(AdapterShowKey::Tmdb),
            ids.imdb.map(AdapterShowKey::Imdb),
            ids.work.map(AdapterShowKey::Work),
        ];
        for key in keys.into_iter().flatten() {
            for (item, unit) in state.db.adapter_series_units(key, servers, None).await? {
                if item.media_kind != "movie" {
                    add(Indexed::server(&item, &unit), item.imdb_id.as_deref());
                }
            }
        }
        Ok(())
    }

    async fn show(
        &self,
        state: &BrainState,
        link: ShowLink,
        slot: u32,
        rows: &[Indexed],
    ) -> Result<Show> {
        let tmdb = i64::try_from(link.tmdb).ok();
        let first = self.shows.is_empty();
        let mut owners = state
            .db
            .aliases_for_external("tmdb", "tv", &link.tmdb.to_string())
            .await?;
        owners.retain(|a| a.state == AliasState::Confirmed);
        let mut by_source: HashMap<&Source, BTreeSet<Coordinate>> = HashMap::new();
        for copy in rows {
            if (copy.tmdb == tmdb || (first && copy.tmdb.is_none()))
                && !copy.absolute
                && let (Ok(season @ 1..), Ok(episode @ 1..)) =
                    (u16::try_from(copy.at.0), u16::try_from(copy.at.1))
            {
                by_source
                    .entry(&copy.source)
                    .or_default()
                    .insert((season, episode));
            }
        }
        let seasons = if by_source.is_empty() {
            Vec::new()
        } else {
            regular_seasons(state, link.tmdb).await
        };
        let parts = part_ends(&seasons, &owners);
        let mut layouts = HashMap::new();
        let conflict = |owned: &BTreeSet<_>| owned.iter().any(|at| !lists(&seasons, *at));
        let listing = if by_source.values().any(conflict) {
            cached_listing(state, link.tmdb, &owners).await
        } else {
            Vec::new()
        };
        for (source, owned) in by_source {
            let layout = Layout::of(&seasons, &owned, &parts, &listing);
            if layout != Layout::Tmdb {
                layouts.insert(source.clone(), layout);
            }
        }
        let opening = owners
            .iter()
            .min_by_key(|a| {
                let (_, season, start, id) = link_order(a);
                (season, start, id)
            })
            .is_none_or(|a| a.work_id == self.work);
        let absolute = link.spans == [None]
            || (link.spans.len() == 1
                && owners.iter().all(|a| a.work_id == self.work)
                && span_unit(link.spans[0].as_ref(), 1, 1) == Some(1));
        Ok(Show {
            link,
            slot,
            owners,
            seasons,
            layouts,
            opening,
            absolute,
        })
    }

    pub(crate) fn links(&self) -> impl Iterator<Item = &ShowLink> {
        self.shows.iter().map(|show| &show.link)
    }

    /// How many regular units the schedule has. More can be owned.
    pub(crate) const fn scheduled(&self) -> u32 {
        self.scheduled
    }

    /// The same, counting owned ones. Extras are numbered past these.
    pub(crate) const fn regular(&self) -> u32 {
        self.regular
    }

    /// A show's Season 0 episode, if this work is the part that lists it. An
    /// `.nfo` can place it in one part. The opening part has all others.
    pub(crate) fn special(&self, tmdb: u64, number: u16) -> Option<Special> {
        let index = self.shows.iter().position(|s| s.link.tmdb == tmdb)?;
        let show = &self.shows[index];
        let unit = show
            .slot
            .checked_mul(SPECIALS)?
            .checked_add(u32::from(number))?;
        if self.special_of(unit) != Some((index, number)) {
            return None;
        }
        let closing = self.regular + 1;
        let target = |spans: &[Option<AliasSpan>]| {
            let position = self.placements.get(&(index, i64::from(number)))?;
            // The same TMDb season can be split across several parts. Only its
            // last one gets a closing or past-the-end placement.
            let last = show
                .owners
                .iter()
                .filter_map(|a| a.span)
                .filter(|s| s.season.unwrap_or(1) == position.season)
                .map(|s| s.ep_start.unwrap_or(1))
                .max();
            let whole = show.owners.iter().all(|a| a.span.is_none()) && position.season == 1;
            special_target(position, spans, last.or(whole.then_some(1))?, self.regular)
        };
        let here = target(&show.link.spans);
        let elsewhere = || {
            show.owners
                .iter()
                .any(|a| a.work_id != self.work && target(&[a.span]).is_some())
        };
        if here.is_none() && (!show.opening || elsewhere()) {
            return None;
        }
        Some(Special {
            unit,
            // What nothing places is listed once, closing the opening part.
            before: here.unwrap_or(closing).min(closing),
            placed: here.is_some(),
        })
    }

    /// The show and Season 0 number a special is listed for.
    fn special_of(&self, unit: u32) -> Option<(usize, u16)> {
        let (slot, number) = if self.shared {
            (unit / SPECIALS, unit % SPECIALS)
        } else {
            (0, unit)
        };
        let index = self
            .shows
            .iter()
            .position(|show| show.slot == slot && (slot as usize) < SLOTS)?;
        Some((index, u16::try_from(number).ok().filter(|&n| n > 0)?))
    }

    /// How to look a special up. `None` when another part lists it.
    pub(crate) fn special_ask(&self, unit: u32) -> Option<Ask> {
        let (index, number) = self.special_of(unit)?;
        let tmdb = self.shows.get(index)?.link.tmdb;
        self.special(tmdb, number)?;
        Some(Ask::special(i64::try_from(tmdb).ok()?, number))
    }

    /// The copies listed under a number, and whether each is a bare one. An
    /// index lookup by season and episode finds more than these.
    pub(crate) fn listed(&self, unit: u32) -> HashMap<String, bool> {
        self.copies
            .iter()
            .filter(|copy| {
                copy.at.0 > 0
                    && matches!(self.place(copy), Place::Unit(n) | Place::Extra(n) if n == unit)
            })
            .map(|copy| (copy.id.clone(), copy.absolute))
            .collect()
    }

    /// [`Self::listed`] for a special.
    pub(crate) fn listed_special(&self, unit: u32) -> HashMap<String, bool> {
        let Some((index, number)) = self.special_of(unit) else {
            return HashMap::new();
        };
        self.copies
            .iter()
            .filter(|copy| copy.at == (0, i64::from(number)) && self.show_of(copy) == index)
            .map(|copy| (copy.id.clone(), copy.absolute))
            .collect()
    }

    /// Whether any source needs more than TMDb's own numbers of one show.
    pub(crate) fn is_plain(&self) -> bool {
        self.shows.len() < 2 && self.shows.iter().all(|show| show.layouts.is_empty())
    }

    /// Number the files no unit is known to be. That stays the same when files
    /// come and go, and never is a regular unit's.
    fn number_extras(&mut self) {
        let unmatched: BTreeSet<Unmatched> = self
            .copies
            .iter()
            .filter_map(|copy| match self.find(copy) {
                Found::Unmatched(own) => Some(own),
                _ => None,
            })
            .collect();
        let mut taken = HashSet::new();
        for own in unmatched {
            let first = own.scattered();
            let number = own
                .plain(self.regular, self.shared)
                .or_else(|| own.bare())
                .into_iter()
                .chain((0..SCATTERED_LEN).map(|n| SCATTERED + (first + n) % SCATTERED_LEN))
                .find(|n| !is_regular(*n, self.regular) && !taken.contains(n));
            if let Some(number) = number {
                taken.insert(number);
                self.extras.insert(own, number);
            }
        }
    }

    /// The show a copy is of. Without one of its own, it is the first's.
    fn show_of(&self, copy: &Indexed) -> usize {
        self.shows
            .iter()
            .position(|s| copy.tmdb.is_some() && copy.tmdb == i64::try_from(s.link.tmdb).ok())
            .unwrap_or(0)
    }

    pub(crate) fn place(&self, copy: &Indexed) -> Place {
        match self.find(copy) {
            Found::Unit(unit) => Place::Unit(unit),
            Found::Unmatched(own) => self
                .extras
                .get(&own)
                .map_or(Place::Elsewhere, |&n| Place::Extra(n)),
            Found::Elsewhere => Place::Elsewhere,
        }
    }

    fn find(&self, copy: &Indexed) -> Found {
        let index = self.show_of(copy);
        let show = self.shows.get(index);
        let at = match (u16::try_from(copy.at.0), u16::try_from(copy.at.1)) {
            (Ok(season @ 1..), Ok(episode @ 1..)) => Some((season, episode)),
            _ => None,
        };
        let mine = copy.work == Some(self.work);
        let (unit, elsewhere) = match (show, at) {
            (None, Some((1, episode))) => (Some(u32::from(episode)), false),
            (Some(show), Some(at)) => {
                let layout = show.layout(&copy.source);
                let tmdb = if copy.absolute {
                    show.absolute.then_some(at)
                } else {
                    layout.to_tmdb(&show.seasons, at)
                };
                // Where the first season ends is unknown too. It can only be
                // trusted for as long as the opening part lasts.
                let sure = copy.absolute || *layout != Layout::Unaligned || show.opening;
                let unit = tmdb.filter(|_| sure).and_then(|at| show.unit(at));
                let claimed = *layout != Layout::Unaligned
                    && tmdb.is_some_and(|(season, episode)| {
                        show.owners.iter().any(|a| {
                            a.work_id != self.work
                                && span_unit(a.span.as_ref(), season, episode).is_some()
                        })
                    });
                (unit, claimed || !show.opening)
            }
            _ => (None, false),
        };
        if let Some(unit) = unit.filter(|&n| self.last.is_none_or(|last| n <= last)) {
            return Found::Unit(unit);
        }
        if elsewhere && !mine {
            return Found::Elsewhere;
        }
        match (u32::try_from(copy.at.0), u32::try_from(copy.at.1)) {
            (Ok(season @ 1..), Ok(episode @ 1..)) => Found::Unmatched(Unmatched {
                show: show.map_or(0, |show| show.slot),
                qualified: !copy.absolute,
                season,
                episode,
            }),
            _ => Found::Elsewhere,
        }
    }

    /// How to look the files listed under an extra number up. Empty for a
    /// regular unit.
    pub(crate) fn extra_asks(&self, unit: u32) -> Vec<Ask> {
        let mut asks: Vec<Ask> = Vec::new();
        for copy in &self.copies {
            if self.place(copy) != Place::Extra(unit) {
                continue;
            }
            let (Ok(season), Ok(episode)) = (u16::try_from(copy.at.0), u16::try_from(copy.at.1))
            else {
                continue;
            };
            let ask = Ask {
                tmdb: copy.tmdb,
                season,
                episode,
                absolute: None,
                label: u32::from(episode),
                from: Sources::Only(copy.source.clone()),
                extra: true,
            };
            if !asks.contains(&ask) {
                asks.push(ask);
            }
        }
        asks
    }

    /// How to look a regular unit's files up. Empty when its show is ambiguous.
    pub(crate) fn asks(&self, unit: u32) -> Vec<Ask> {
        if self.shows.is_empty() {
            return u16::try_from(unit)
                .map(|episode| Ask {
                    tmdb: None,
                    season: 1,
                    episode,
                    absolute: Some(unit),
                    label: unit,
                    from: Sources::AllBut(Vec::new()),
                    extra: false,
                })
                .into_iter()
                .collect();
        }
        let mut asks = Vec::new();
        for show in &self.shows {
            let Some(at) = show.tmdb_coordinate(self.work, unit) else {
                continue;
            };
            let tmdb = i64::try_from(show.link.tmdb).ok();
            let spanned = show.link.spans.iter().any(Option::is_some);
            asks.push(Ask {
                tmdb,
                season: at.0,
                episode: at.1,
                absolute: (!spanned).then_some(unit),
                label: unit,
                from: Sources::AllBut(show.layouts.keys().cloned().collect()),
                extra: false,
            });
            for (source, layout) in &show.layouts {
                if *layout == Layout::Unaligned && !show.opening {
                    continue;
                }
                if let Some((season, episode)) = layout.to_file(&show.seasons, at) {
                    asks.push(Ask {
                        tmdb,
                        season,
                        episode,
                        absolute: None,
                        label: u32::from(episode),
                        from: Sources::Only(source.clone()),
                        extra: false,
                    });
                }
            }
        }
        asks
    }
}

/// Where in a part with these spans an `.nfo` puts a special. `last` is where
/// the season's last part starts: only that one closes the season.
fn special_target(
    pos: &SpecialPlacement,
    spans: &[Option<AliasSpan>],
    last: u32,
    total: u32,
) -> Option<u32> {
    spans.iter().find_map(|span| {
        let span = span.as_ref();
        if let Some(before) = pos.before
            && let Some(n) = span_unit(span, pos.season, before.max(1))
        {
            return Some(n);
        }
        // Don't append a special here if its target is in
        // another cour, including an earlier one.
        if pos.before.is_some_and(|n| u32::from(n) < last) {
            return None;
        }
        let start = span_unit(span, pos.season, u16::try_from(last).ok()?)?;
        let end = span
            .and_then(|s| s.ep_end)
            .and_then(|n| n.checked_sub(last))
            .map_or(total, |length| start.saturating_add(length));
        Some(end.saturating_add(1))
    })
}

/// Where each part of the show ends, counting through all of its seasons.
fn part_ends(seasons: &[(u16, u32)], owners: &[EntityAlias]) -> BTreeSet<u32> {
    let end = |span: &AliasSpan| {
        let season = span.season.unwrap_or(1);
        let before: u32 = seasons
            .iter()
            .take_while(|(s, _)| *s != season)
            .map(|(_, n)| n)
            .sum();
        Some(before + span.ep_end?)
    };
    let mut ends: BTreeMap<i64, u32> = BTreeMap::new();
    for alias in owners {
        if let Some(end) = alias.span.as_ref().and_then(end) {
            let last = ends.entry(alias.work_id).or_insert(end);
            *last = (*last).max(end);
        }
    }
    ends.into_values().collect()
}

/// The last unit of a finished work.
pub(crate) fn last_unit(work: &WorkRecord) -> Option<u32> {
    work.episode_count
        .filter(|_| work.status == Some(WorkStatus::Finished))
}

/// The show's seasons on Cinemeta, which follows TVDB, if something already
/// fetched them. Never asks: opening a page of owned files stays local.
async fn cached_listing(state: &BrainState, tmdb: u64, owners: &[EntityAlias]) -> Seasons {
    let seasons = async |imdb: &str| -> Seasons {
        let episodes = crate::episode_map::cached_cinemeta_episodes(state, imdb).await;
        let numbers: BTreeSet<_> = episodes
            .into_iter()
            .filter(|ep| ep.season > 0)
            .map(|ep| (ep.season, ep.episode))
            .collect();
        lengths(&numbers).into_iter().collect()
    };
    let show = format!("anime:{tmdb}");
    if let Some(imdb) = state.imdb_and_tmdb_for_media(&show).await.0 {
        let listed = seasons(&imdb).await;
        if !listed.is_empty() {
            return listed;
        }
    }
    // The show may have no card, or one without an IMDb id, while a work on it
    // has one. That is this show's only if the work is on no other. Any part's
    // will do, so that all parts number the files alike.
    let mut owners: Vec<_> = owners.iter().collect();
    owners.sort_by_key(|a| link_order(a));
    let mut asked = HashSet::new();
    for owner in owners {
        if asked.insert(owner.work_id)
            && tmdb_links_for_work(state, owner.work_id).await.len() == 1
            && let Some(imdb) = crate::anime::work_imdb_id(state, owner.work_id).await
        {
            let listed = seasons(&imdb).await;
            if !listed.is_empty() {
                return listed;
            }
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(seasons: &[(u16, u16)]) -> BTreeSet<Coordinate> {
        seasons
            .iter()
            .flat_map(|&(s, n)| (1..=n).map(move |e| (s, e)))
            .collect()
    }

    fn layout(tmdb: &[(u16, u32)], owned: &BTreeSet<Coordinate>, parts: &[u32]) -> Layout {
        Layout::of(tmdb, owned, &parts.iter().copied().collect(), &[])
    }

    /// Every file goes to one TMDb episode, and that one back to the file.
    fn round_trip(layout: &Layout, tmdb: &[(u16, u32)], owned: &BTreeSet<Coordinate>) {
        let mut seen = BTreeSet::new();
        for &file in owned {
            let at = layout.to_tmdb(tmdb, file).unwrap();
            assert!(seen.insert(at), "{file:?}");
            assert_eq!(layout.to_file(tmdb, at), Some(file));
        }
    }

    const SUPER: &[(u16, u32)] = &[(1, 131)];
    const SUPER_TVDB: &[(u16, u16)] = &[(1, 14), (2, 13), (3, 19), (4, 30), (5, 55)];
    /// TMDb leaves out the special that TVDB has as S01E98.
    const KAI: &[(u16, u32)] = &[(1, 26), (2, 26), (3, 25), (4, 20), (5, 35), (6, 26)];

    #[test]
    fn tvdb_seasons_line_up_when_the_totals_do() {
        let files = owned(SUPER_TVDB);
        let found = layout(SUPER, &files, &[131]);
        assert_eq!(found, Layout::Renumbered(vec![0, 14, 27, 46, 76]));
        assert_eq!(found.to_tmdb(SUPER, (2, 1)), Some((1, 15)));
        assert_eq!(found.to_file(SUPER, (1, 131)), Some((5, 55)));
        round_trip(&found, SUPER, &files);
    }

    #[test]
    fn seasons_that_end_where_parts_do_line_up_without_the_last_episodes() {
        // Clannad: 23 and 24 episodes, one TMDb season of 47.
        let files = owned(&[(1, 23), (2, 10)]);
        let found = layout(&[(1, 47)], &files, &[23, 47]);
        assert_eq!(found, Layout::Renumbered(vec![0, 23]));
        round_trip(&found, &[(1, 47)], &files);
        // The same files when no part ends there. Season 2 can start anywhere.
        assert_eq!(layout(&[(1, 47)], &files, &[47]), Layout::Unaligned);
    }

    #[test]
    fn totals_one_apart_are_never_lined_up() {
        let files = owned(&[(1, 98), (2, 61)]);
        let found = layout(KAI, &files, &[97]);
        assert_eq!(found, Layout::Unaligned);
        // S02E01 is "Seven Years Later!", TMDb's S02E01 is S01E27.
        assert_eq!(found.to_tmdb(KAI, (2, 1)), None);
        assert_eq!(found.to_tmdb(KAI, (1, 27)), Some((2, 1)));
        assert_eq!(found.to_file(KAI, (2, 1)), Some((1, 27)));
    }

    #[test]
    fn a_listing_with_the_files_seasons_lines_up_an_incomplete_run() {
        let mut files = owned(SUPER_TVDB);
        files.remove(&(2, 13));
        assert_eq!(layout(SUPER, &files, &[131]), Layout::Unaligned);
        let tvdb: Vec<_> = SUPER_TVDB.iter().map(|&(s, n)| (s, n.into())).collect();
        let found = Layout::of(SUPER, &files, &BTreeSet::from([131]), &tvdb);
        assert_eq!(found, Layout::Renumbered(vec![0, 14, 27, 46, 76]));
        round_trip(&found, SUPER, &files);
    }

    #[test]
    fn a_stray_file_or_a_new_episode_changes_nothing() {
        let tmdb = [(1, 12), (2, 12)];
        let mut files = owned(&[(1, 12), (2, 12)]);
        assert_eq!(layout(&tmdb, &files, &[12, 24]), Layout::Tmdb);
        // Aired since TMDb was last asked.
        files.insert((2, 13));
        assert_eq!(layout(&tmdb, &files, &[12, 24]), Layout::Tmdb);
        files.remove(&(2, 13));
        files.insert((1, 40));
        assert_eq!(layout(&tmdb, &files, &[12, 24]), Layout::Tmdb);
        // So does an extra episode, when the next season is as long as TMDb's.
        let files = owned(&[(1, 13), (2, 12)]);
        assert_eq!(layout(&tmdb, &files, &[12, 24]), Layout::Tmdb);
    }

    #[test]
    fn without_tmdb_s_seasons_only_the_first_one_is_known() {
        let first = owned(&[(1, 12)]);
        assert_eq!(layout(&[], &first, &[]), Layout::Tmdb);
        let both = owned(&[(1, 12), (2, 12)]);
        for tmdb in [&[][..], &[(1, 0)]] {
            let found = layout(tmdb, &both, &[]);
            assert_eq!(found, Layout::Unaligned);
            assert_eq!(found.to_tmdb(tmdb, (1, 12)), Some((1, 12)));
            assert_eq!(found.to_file(tmdb, (1, 12)), Some((1, 12)));
            assert_eq!(found.to_tmdb(tmdb, (2, 1)), None);
            assert_eq!(found.to_file(tmdb, (2, 1)), None);
        }
    }

    #[test]
    fn a_longer_last_season_after_a_short_one_is_another_cut() {
        // TVDB has two episodes and four, TMDb three and three.
        let tmdb = [(1, 3), (2, 3)];
        let files = owned(&[(1, 2), (2, 4)]);
        assert_eq!(layout(&tmdb, &files, &[6]), Layout::Unaligned);
        let of = |parts: &[u32], listing: &[(u16, u32)]| {
            Layout::of(&tmdb, &files, &parts.iter().copied().collect(), listing)
        };
        assert_eq!(of(&[2, 6], &[]), Layout::Renumbered(vec![0, 2]));
        let found = of(&[6], &[(1, 2), (2, 4)]);
        assert_eq!(found, Layout::Renumbered(vec![0, 2]));
        assert_eq!(found.to_tmdb(&tmdb, (2, 1)), Some((1, 3)));
        round_trip(&found, &tmdb, &files);
        // The finale of Season 1 is missing and Season 2 has a new episode.
        // The total is the same by chance.
        let files = owned(&[(1, 11), (2, 13)]);
        let found = layout(&[(1, 12), (2, 12)], &files, &[24]);
        assert_eq!(found, Layout::Unaligned);
    }

    #[test]
    fn an_announced_season_hides_no_cut_of_the_one_before() {
        // TMDb lists 24 in one season and a second one without episodes yet.
        // TVDB has twelve and twelve.
        let tmdb = [(1, 24), (2, 0)];
        let files = owned(&[(1, 12), (2, 12)]);
        let found = layout(&tmdb, &files, &[24]);
        assert_eq!(found, Layout::Renumbered(vec![0, 12]));
        assert_eq!(found.to_tmdb(&tmdb, (2, 1)), Some((1, 13)));
        round_trip(&found, &tmdb, &files);
        let files = owned(&[(1, 12), (2, 5)]);
        assert_eq!(layout(&tmdb, &files, &[24]), Layout::Unaligned);
        // The season before is all there, so this one has just begun.
        let files = owned(&[(1, 24), (2, 2)]);
        assert_eq!(layout(&tmdb, &files, &[24]), Layout::Tmdb);
    }

    #[test]
    fn a_partial_library_of_another_cut_is_lined_up_or_left_alone() {
        let tmdb = [(1, 3), (2, 3)];
        let files = owned(&[(1, 4), (2, 1)]);
        // TMDb's S02E01 is the file S01E04.
        assert_eq!(layout(&tmdb, &files, &[6]), Layout::Unaligned);
        let found = Layout::of(&tmdb, &files, &BTreeSet::from([6]), &[(1, 4), (2, 2)]);
        assert_eq!(found, Layout::Renumbered(vec![0, 4]));
        assert_eq!(found.to_tmdb(&tmdb, (2, 1)), Some((2, 2)));
        // The other index agrees with TMDb: the file is a stray after all.
        let found = Layout::of(&tmdb, &files, &BTreeSet::from([6]), &tmdb);
        assert_eq!(found, Layout::Tmdb);
    }

    #[test]
    fn more_than_one_stray_leaves_later_seasons_unmatched() {
        let tmdb = [(1, 12), (2, 12)];
        let mut files = owned(&[(1, 14), (2, 12)]);
        assert_eq!(layout(&tmdb, &files, &[]), Layout::Unaligned);
        files = owned(&[(1, 12), (2, 12)]);
        files.extend([(1, 40), (1, 41)]);
        assert_eq!(layout(&tmdb, &files, &[]), Layout::Unaligned);
    }

    fn library(
        regular: u32,
        last: Option<u32>,
        shows: &[u64],
        copies: &[Indexed],
    ) -> WorkNumbering {
        let show = |(at, &tmdb): (usize, &u64)| Show {
            slot: at as u32,
            link: ShowLink {
                tmdb,
                since: at as i64,
                // Nothing of Season 1 is this work's.
                spans: vec![Some(AliasSpan {
                    season: Some(90 + at as u16),
                    ep_start: Some(1),
                    ep_end: Some(1),
                    work_ep_start: Some(1),
                })],
            },
            owners: Vec::new(),
            seasons: Vec::new(),
            layouts: HashMap::new(),
            opening: true,
            absolute: false,
        };
        let mut numbering = WorkNumbering {
            work: 1,
            scheduled: regular,
            regular,
            last,
            shows: shows.iter().enumerate().map(show).collect(),
            shared: shows.len() > 1,
            copies: copies.to_vec(),
            extras: HashMap::new(),
            placements: HashMap::new(),
        };
        numbering.number_extras();
        numbering
    }

    fn file(tmdb: i64, season: i64, episode: i64) -> Indexed {
        Indexed {
            source: Source::Library("lib".into()),
            id: format!("{tmdb}:{season}:{episode}"),
            tmdb: Some(tmdb),
            work: None,
            at: (season, episode),
            absolute: false,
        }
    }

    #[test]
    fn extras_never_share_a_number_or_disappear() {
        let numbers = |numbering: &WorkNumbering| -> Vec<u32> {
            let number = |copy| match numbering.place(copy) {
                Place::Extra(n) => n,
                place => panic!("{copy:?} is {place:?}"),
            };
            numbering.copies.iter().map(number).collect()
        };
        let files = [
            file(5, 1, 1),
            file(5, 31, 1),
            file(5, 1, 1015),
            file(5, 2, 15),
            file(5, 2024, 7),
            file(6, 2, 15),
            Indexed {
                id: "bare".into(),
                absolute: true,
                ..file(5, 2, 15)
            },
        ];
        for regular in [12, 999, 1000, 1100, 5000] {
            let numbering = library(regular, None, &[5, 6], &files);
            let found = numbers(&numbering);
            let unique: BTreeSet<_> = found.iter().copied().collect();
            assert_eq!(unique.len(), files.len(), "{regular}: {found:?}");
            assert!(found.iter().all(|&n| n > regular && n <= 65_535));
            // Each number finds the file it was given to, and no other.
            for (copy, number) in files.iter().zip(&found) {
                let listed = numbering.listed(*number);
                assert_eq!(listed, HashMap::from([(copy.id.clone(), copy.absolute)]));
                assert_eq!(numbering.extra_asks(*number).len(), 1);
            }
        }
        // The plain number, wherever it can't be mistaken.
        let plain = library(12, None, &[5], &[file(5, 1, 7), file(5, 31, 1)]);
        assert_eq!(numbers(&plain), [1007, 31_001]);
        // It doesn't change when other files come.
        let more = library(
            12,
            None,
            &[5],
            &[file(5, 1, 7), file(5, 31, 1), file(5, 1, 8)],
        );
        assert_eq!(numbers(&more)[..2], [1007, 31_001]);
    }

    fn extra(numbering: &WorkNumbering, copy: &Indexed) -> u32 {
        match numbering.place(copy) {
            Place::Extra(n) => n,
            place => panic!("{copy:?} is {place:?}"),
        }
    }

    #[test]
    fn a_bare_number_never_takes_a_numbered_file_s_place() {
        let named = file(5, 1, 15);
        let bare = Indexed {
            id: "bare".into(),
            absolute: true,
            ..file(5, 1, 15)
        };
        for shows in [&[5][..], &[5, 6]] {
            let alone = library(12, None, shows, std::slice::from_ref(&named));
            assert_eq!(extra(&alone, &named), 1015);
            let alone = library(12, None, shows, std::slice::from_ref(&bare));
            assert_eq!(extra(&alone, &bare), 60_015);
            let both = library(12, None, shows, &[named.clone(), bare.clone()]);
            assert_eq!(extra(&both, &named), 1015);
            assert_eq!(extra(&both, &bare), 60_015);
        }
    }

    #[test]
    fn extras_and_the_specials_of_several_shows_share_no_numbers() {
        let mut files = Vec::new();
        for tmdb in [5, 6, 7] {
            for season in [1, 2, 9, 10, 20, 31, 59] {
                files.extend((1..=30).map(|n| file(tmdb, season, n)));
            }
        }
        let numbering = library(12, None, &[5, 6, 7], &files);
        let numbers: BTreeSet<_> = files.iter().map(|f| extra(&numbering, f)).collect();
        assert_eq!(numbers.len(), files.len());
        assert!(
            numbers
                .iter()
                .all(|n| !(SPECIALS..OVERFLOW).contains(n) && *n <= 65_535)
        );
        assert_eq!(extra(&numbering, &file(5, 9, 1)), 9001);
        // Nor does a special run into the next show's, or into the extras.
        assert_eq!(numbering.special(5, 10_001), None);
        assert_eq!(numbering.special_ask(60_001), None);
    }

    #[test]
    fn a_show_keeps_its_slot() {
        let link = |tmdb, since| ShowLink {
            tmdb,
            spans: vec![None],
            since,
        };
        let mut slots = Vec::new();
        // The oldest link first, whichever season it is for.
        assign_slots(&mut slots, &[link(10, 9), link(30, 2)]);
        assert_eq!(slots, [30, 10]);
        assign_slots(&mut slots, &[link(20, 1), link(10, 9)]);
        assert_eq!(slots, [30, 10, 20]);
        // Only when there is no room left, and never that of a linked show.
        let more: Vec<_> = [20, 10, 40, 50, 60, 70]
            .map(|tmdb| link(tmdb, tmdb as i64))
            .into();
        assign_slots(&mut slots, &more);
        assert_eq!(slots, [70, 10, 20, 40, 50, 60]);
    }

    #[test]
    fn each_show_numbers_its_own_specials() {
        let files = [file(5, 0, 1), file(6, 0, 1)];
        let numbering = library(12, None, &[5, 6], &files);
        for (tmdb, unit) in [(5, 1), (6, 10_001)] {
            let at = numbering.special(tmdb, 1).unwrap();
            assert_eq!((at.unit, at.before, at.placed), (unit, 13, false));
            let ask = numbering.special_ask(unit).unwrap();
            assert_eq!(
                (ask.tmdb, ask.season, ask.episode),
                (Some(tmdb as i64), 0, 1)
            );
            let listed = numbering.listed_special(unit);
            assert_eq!(listed.keys().collect::<Vec<_>>(), [&format!("{tmdb}:0:1")]);
        }
        assert_eq!(numbering.special_ask(20_001), None);
    }

    #[test]
    fn running_numbers_under_season_one_are_counted_through() {
        let tmdb = [(1, 12), (2, 12)];
        let files = owned(&[(1, 24)]);
        let found = layout(&tmdb, &files, &[12, 24]);
        assert_eq!(found, Layout::Renumbered(vec![0]));
        assert_eq!(found.to_tmdb(&tmdb, (1, 13)), Some((2, 1)));
        round_trip(&found, &tmdb, &files);
    }
}
