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
use velvet_db::local::{LocalFile, LocalShowKey, LocalUnit};
use velvet_proto::{AliasSpan, AliasState, EntityAlias, WorkRecord, WorkStatus};

use crate::BrainState;
use crate::anime_crosswalk::{
    self, ShowLink, cached_regular_seasons, link_order, span_unit, tmdb_links_for_work,
};

/// `(season number, episode count)`, regular seasons only, ascending.
type Seasons = Vec<(u16, u32)>;
type Coordinate = (u16, u16);
/// A work on a show, and the spans it has there.
type Part = (i64, Vec<Option<AliasSpan>>);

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

impl Layout {
    /// `parts` are the positions in the whole run where an AniList part ends,
    /// `listing` another index of the same show with seasons of its own.
    fn of(
        tmdb: &[(u16, u32)],
        owned: &BTreeSet<Coordinate>,
        parts: &BTreeSet<u32>,
        listing: &[(u16, u32)],
    ) -> Self {
        let Some(&(newest, _)) = tmdb.last() else {
            return Self::Tmdb;
        };
        let lists = |seasons: &[(u16, u32)], (season, episode): Coordinate| {
            seasons
                .iter()
                .any(|&(s, n)| s == season && u32::from(episode) <= n)
        };
        // The newest season can be ahead of a cached listing.
        let outside = owned
            .iter()
            .filter(|&&at| at.0 != newest && !lists(tmdb, at))
            .count();
        if outside == 0 {
            return Self::Tmdb;
        }
        let own = lengths(owned);
        let contiguous = own.keys().copied().eq(1..=own.len() as u16);
        let starts = offsets(own.values().copied());
        let most = outside * 2 >= owned.len();
        if contiguous {
            let same_total = own.values().sum::<u32>() == total(tmdb);
            // Every season but the last ends where an AniList part does.
            let on_parts = own.len() > 1 && starts[1..].iter().all(|n| parts.contains(n));
            // Plain running numbers under "Season 1".
            let running = own.len() == 1 && most;
            if same_total || on_parts || running {
                return Self::Renumbered(starts);
            }
        }
        if total(listing) == total(tmdb)
            && listing.iter().map(|(s, _)| *s).eq(1..=listing.len() as u16)
            && owned.iter().all(|&at| lists(listing, at))
        {
            return Self::Renumbered(offsets(listing.iter().map(|(_, n)| *n)));
        }
        if most { Self::Unaligned } else { Self::Tmdb }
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

/// An indexed regular episode.
#[derive(Clone, Debug)]
pub(crate) struct Indexed {
    pub source: Source,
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
            tmdb: file.tmdb_id,
            work: file.work_id,
            at: (unit.season, unit.episode),
            absolute: unit.abs_episode.is_some(),
        }
    }

    pub(crate) fn server(item: &AdapterItem, unit: &AdapterUnit) -> Self {
        Self {
            source: Source::Server(item.adapter_id.clone()),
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
    /// No unit is known to be this file. Listed here under this number, which
    /// keeps the file's own season and episode.
    Extra(u32),
    Elsewhere,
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
}

impl Ask {
    pub(crate) fn special(tmdb: i64, episode: u32) -> Self {
        Self {
            tmdb: Some(tmdb),
            season: 0,
            episode: u16::try_from(episode).unwrap_or(0),
            absolute: None,
            label: episode,
            from: Sources::AllBut(Vec::new()),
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
    /// Regular units, for telling extras from them.
    regular: u32,
    /// A finished work has no unit past this one.
    last: Option<u32>,
    shows: Vec<Show>,
    /// Indexed regular episodes, whoever may see them: how a source is numbered
    /// doesn't depend on who asks.
    copies: Vec<Indexed>,
}

impl WorkNumbering {
    pub(crate) async fn load(state: &BrainState, work: &WorkRecord) -> Result<Self> {
        let id = work.work_id;
        let (links, imdb) = if anime_crosswalk::is_episodic(work.entity_kind) {
            (
                tmdb_links_for_work(state, id).await,
                crate::anime::work_imdb_id(state, id).await,
            )
        } else {
            (Vec::new(), None)
        };
        let schedule = state.db.work_schedule(id).await.ok().flatten();
        let mut numbering = Self {
            work: id,
            regular: crate::anime::regular_unit_count(work, schedule.as_ref()),
            last: work
                .episode_count
                .filter(|_| work.status == Some(WorkStatus::Finished)),
            shows: Vec::with_capacity(links.len()),
            copies: Vec::new(),
        };
        let servers = state.adapters.enabled_adapter_ids();
        let inventory = state.has_local_libraries() || !servers.is_empty();
        let mut keys: Vec<_> = links
            .iter()
            .filter_map(|link| i64::try_from(link.tmdb).ok())
            .map(|tmdb| (LocalShowKey::Tmdb(tmdb), AdapterShowKey::Tmdb(tmdb)))
            .collect();
        if let Some(imdb) = imdb.as_deref() {
            keys.push((LocalShowKey::Imdb(imdb), AdapterShowKey::Imdb(imdb)));
        }
        keys.push((LocalShowKey::Work(id), AdapterShowKey::Work(id)));
        let mut seen = HashSet::new();
        for (local, server) in keys.into_iter().filter(|_| inventory) {
            for (file, unit) in state.db.local_series_units(local, None).await? {
                if unit.season > 0 && seen.insert((file.file_id.clone(), unit.season, unit.episode))
                {
                    numbering.copies.push(Indexed::local(&file, &unit));
                }
            }
            for (item, unit) in state
                .db
                .adapter_series_units(server, &servers, None)
                .await?
            {
                if unit.season > 0
                    && seen.insert((item.item_uid.clone(), unit.season, unit.episode))
                {
                    numbering.copies.push(Indexed::server(&item, &unit));
                }
            }
        }
        for link in links {
            let show = numbering.show(state, link).await?;
            numbering.shows.push(show);
        }
        // An airing run can be longer than its schedule says.
        let furthest = numbering
            .copies
            .iter()
            .filter_map(|copy| match numbering.place(copy) {
                Place::Unit(unit) => Some(unit),
                _ => None,
            })
            .max();
        numbering.regular = numbering.regular.max(furthest.unwrap_or(0));
        Ok(numbering)
    }

    async fn show(&self, state: &BrainState, link: ShowLink) -> Result<Show> {
        let mut owners = state
            .db
            .aliases_for_external("tmdb", "tv", &link.tmdb.to_string())
            .await?;
        owners.retain(|a| a.state == AliasState::Confirmed);
        let mut by_source: HashMap<&Source, BTreeSet<Coordinate>> = HashMap::new();
        for copy in &self.copies {
            if copy.tmdb == i64::try_from(link.tmdb).ok()
                && !copy.absolute
                && let (Ok(season), Ok(episode @ 1..)) =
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
            cached_regular_seasons(state, link.tmdb).await
        };
        let parts = part_ends(&seasons, &owners);
        let mut layouts = HashMap::new();
        let mut listing = None;
        for (source, owned) in by_source {
            let mut layout = Layout::of(&seasons, &owned, &parts, &[]);
            if layout == Layout::Unaligned {
                if listing.is_none() {
                    listing = Some(cached_listing(state, link.tmdb).await);
                }
                layout = Layout::of(&seasons, &owned, &parts, listing.as_deref().unwrap_or(&[]));
            }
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

    /// Every part of a linked show with its spans, and whether this work opens
    /// the show.
    pub(crate) fn parts(&self, tmdb: u64) -> (Vec<Part>, bool) {
        let Some(show) = self.shows.iter().find(|s| s.link.tmdb == tmdb) else {
            return (Vec::new(), false);
        };
        let mut parts: BTreeMap<i64, Vec<Option<AliasSpan>>> = BTreeMap::new();
        for alias in &show.owners {
            parts.entry(alias.work_id).or_default().push(alias.span);
        }
        (parts.into_iter().collect(), show.opening)
    }

    /// Whether any source needs more than TMDb's own numbers of one show.
    pub(crate) fn is_plain(&self) -> bool {
        self.shows.len() < 2 && self.shows.iter().all(|show| show.layouts.is_empty())
    }

    /// The number an unplaced file is listed under: `S02E05` is 2005. It stays
    /// the same when files come and go, and never is a regular unit's.
    fn extra(&self, (season, episode): (i64, i64)) -> Option<u32> {
        let (season, episode) = (u32::try_from(season).ok()?, u32::try_from(episode).ok()?);
        if season == 0 || !(1..1000).contains(&episode) {
            return None;
        }
        let number = season.checked_mul(1000)?.checked_add(episode)?;
        [number, number.checked_add(30_000)?]
            .into_iter()
            .find(|&n| n > self.regular && n <= u32::from(u16::MAX))
    }

    pub(crate) fn place(&self, copy: &Indexed) -> Place {
        let show = self
            .shows
            .iter()
            .find(|s| copy.tmdb.is_some() && copy.tmdb == i64::try_from(s.link.tmdb).ok())
            .or_else(|| self.shows.first());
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
            return Place::Unit(unit);
        }
        if elsewhere && !mine {
            return Place::Elsewhere;
        }
        self.extra(copy.at).map_or(Place::Elsewhere, Place::Extra)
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
                    });
                }
            }
        }
        asks
    }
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

/// The show's seasons on Cinemeta, which follows TVDB, if something already
/// fetched them. Never asks: opening a page of owned files stays local.
async fn cached_listing(state: &BrainState, tmdb: u64) -> Seasons {
    let Some(imdb) = state
        .imdb_and_tmdb_for_media(&format!("anime:{tmdb}"))
        .await
        .0
    else {
        return Vec::new();
    };
    let episodes = crate::episode_map::cached_cinemeta_episodes(state, &imdb).await;
    let numbers: BTreeSet<_> = episodes
        .into_iter()
        .filter(|ep| ep.season > 0)
        .map(|ep| (ep.season, ep.episode))
        .collect();
    lengths(&numbers).into_iter().collect()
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
        // The same files when no part ends there.
        assert_eq!(layout(&[(1, 47)], &files, &[47]), Layout::Tmdb);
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
        // Nothing to compare with.
        assert_eq!(layout(&[], &files, &[]), Layout::Tmdb);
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
