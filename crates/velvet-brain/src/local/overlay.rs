//! What local `.nfo` files and artwork add to a title, applied when it is read.
//!
//! Provider metadata is cached clean. Every surface asks here after it has
//! hydrated its cards, so the viewer's libraries and the current
//! `nfo_precedence` decide, not the state at some earlier scan.

use std::collections::HashMap;

use velvet_db::local::{LocalFile, LocalShow, LocalShowView, LocalUnit, parse_local_show_id};
use velvet_proto::profiles::Profile;
use velvet_proto::{EpisodeItem, MediaItem, WatchProgress};

use super::NfoPrecedence;
use crate::{BrainState, parental};

/// A local value, and whether it beats the provider's.
type Value<T> = Option<(T, bool)>;

#[derive(Default)]
struct Overlay {
    title: Value<String>,
    overview: Value<String>,
    year: Value<u16>,
    premiered: Value<String>,
    runtime_mins: Value<u16>,
    poster: Value<String>,
    backdrop: Value<String>,
    clearlogo: Value<String>,
}

fn offer<T: Clone>(slot: &mut Value<T>, value: Option<&T>, wins: bool) {
    if let Some(value) = value
        && slot.as_ref().is_none_or(|(_, taken)| wins && !taken)
    {
        *slot = Some((value.clone(), wins));
    }
}

fn settle<T: Clone>(slot: &mut Option<T>, value: &Value<T>) {
    if let Some((value, wins)) = value
        && (*wins || slot.is_none())
    {
        *slot = Some(value.clone());
    }
}

fn settle_text(slot: &mut String, value: &Value<String>) {
    if let Some((value, wins)) = value
        && (*wins || slot.trim().is_empty())
    {
        slot.clone_from(value);
    }
}

fn year_of(date: Option<&String>) -> Option<u16> {
    date?.get(..4)?.parse().ok()
}

impl Overlay {
    fn movie(&mut self, file: &LocalFile, wins: bool) {
        let nfo = &file.nfo;
        offer(&mut self.title, nfo.title.as_ref(), wins);
        offer(&mut self.overview, nfo.overview.as_ref(), wins);
        offer(&mut self.premiered, nfo.aired.as_ref(), wins);
        let year = nfo
            .year
            .and_then(|y| u16::try_from(y).ok())
            .or_else(|| year_of(nfo.aired.as_ref()));
        offer(&mut self.year, year.as_ref(), wins);
        let runtime = nfo.runtime_mins.and_then(|m| u16::try_from(m).ok());
        offer(&mut self.runtime_mins, runtime.as_ref(), wins);
        offer(&mut self.poster, file.art.poster.as_ref(), wins);
        offer(&mut self.backdrop, file.art.backdrop.as_ref(), wins);
        offer(&mut self.clearlogo, file.art.clearlogo.as_ref(), wins);
    }

    fn show(&mut self, show: &LocalShow, wins: bool) {
        offer(&mut self.title, Some(&show.title), wins);
        offer(&mut self.overview, show.overview.as_ref(), wins);
        offer(&mut self.premiered, show.premiered.as_ref(), wins);
        let year = show.year.and_then(|y| u16::try_from(y).ok());
        offer(&mut self.year, year.as_ref(), wins);
        offer(&mut self.poster, show.poster_path.as_ref(), wins);
        offer(&mut self.backdrop, show.backdrop_path.as_ref(), wins);
        offer(&mut self.clearlogo, show.clearlogo_path.as_ref(), wins);
    }

    fn apply(&self, item: &mut MediaItem) {
        settle_text(&mut item.title, &self.title);
        settle_text(&mut item.overview, &self.overview);
        settle(&mut item.year, &self.year);
        settle(&mut item.premiered, &self.premiered);
        settle(&mut item.runtime_mins, &self.runtime_mins);
        settle(&mut item.poster_path, &self.poster);
        settle(&mut item.backdrop_path, &self.backdrop);
        settle(&mut item.clearlogo_path, &self.clearlogo);
    }
}

/// The provider title a card stands for. Native anime cards are one cour, not
/// the show a folder describes.
#[derive(PartialEq, Eq, Hash)]
enum TitleKey {
    Tmdb(bool, i64),
    Imdb(bool, String),
}

fn title_key(id: &str) -> Option<TitleKey> {
    let movie = id.starts_with("movie:");
    if let Some(tmdb) = velvet_db::parse_tmdb_media_id(id) {
        return Some(TitleKey::Tmdb(movie, i64::try_from(tmdb).ok()?));
    }
    let (_, imdb) = crate::imdb::parse_media_id(id)?;
    Some(TitleKey::Imdb(movie, imdb.to_owned()))
}

/// What an `.nfo` that beats the provider says an episode is. Its numbering can
/// differ from the provider's: *Cowboy Bebop* aired in another order than its
/// sessions, so session 1 is TMDb's episode 13.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct EpisodeIdentity {
    pub title: Option<String>,
    pub aired: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ProviderEpisode<'a> {
    pub number: u32,
    pub title: Option<&'a str>,
    pub aired: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProviderMatch {
    /// The one with the same number, or nothing says otherwise.
    Same,
    /// Another one of the list.
    Other(usize),
    /// Not the one with the same number, and no telling which.
    Unknown,
}

/// Air dates this close are one broadcast (Japan is a day ahead).
const SAME_BROADCAST_DAYS: i64 = 2;
const OTHER_BROADCAST_DAYS: i64 = 7;

/// A title that names the episode, not just its number.
pub(crate) fn real_title(raw: Option<&str>) -> Option<&str> {
    let title = raw?.trim();
    let word = title.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ' || c == '#');
    let placeholder = ["", "tba", "tbd", "episode", "ep", "ep."]
        .iter()
        .any(|p| word.eq_ignore_ascii_case(p));
    (!placeholder).then_some(title)
}

pub(crate) fn same_title(a: &str, b: &str) -> bool {
    crate::anime_crosswalk::fold_title(a) == crate::anime_crosswalk::fold_title(b)
}

/// The same title, give or take a subtitle. `Part 1` and `Part 12` differ.
pub(crate) fn similar_titles(a: &str, b: &str) -> bool {
    let (a, b) = (
        crate::anime_crosswalk::fold_title(a),
        crate::anime_crosswalk::fold_title(b),
    );
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if short == long {
        return true;
    }
    let cut = |rest: &str| !rest.starts_with(|c: char| c.is_ascii_digit());
    short.chars().count() >= 4
        && (long.ends_with(&short) || long.strip_prefix(&short).is_some_and(cut))
}

/// Titles in different scripts are translations for all we know.
pub(crate) fn titles_conflict(a: Option<&str>, b: Option<&str>) -> bool {
    let (Some(a), Some(b)) = (real_title(a), real_title(b)) else {
        return false;
    };
    let latin = |t: &str| t.chars().any(|c| c.is_ascii_alphabetic());
    latin(a) == latin(b) && !similar_titles(a, b)
}

pub(crate) fn days_apart(a: Option<&str>, b: Option<&str>) -> Option<i64> {
    let day = |raw: Option<&str>| {
        chrono::NaiveDate::parse_from_str(raw?.trim().get(..10)?, "%Y-%m-%d").ok()
    };
    Some((day(a)? - day(b)?).num_days().abs())
}

impl EpisodeIdentity {
    /// From the copies of one episode, in the order they are overlaid.
    pub(crate) fn of<'a>(
        state: &BrainState,
        copies: impl IntoIterator<Item = (&'a LocalFile, &'a LocalUnit)>,
    ) -> Option<Self> {
        let mut identity = Self::default();
        for (file, unit) in copies {
            if !state.nfo_wins(&file.library_id, unit.locked) {
                continue;
            }
            if real_title(unit.title.as_deref()).is_some() {
                identity.title.clone_from(&unit.title);
            }
            if unit.aired.is_some() {
                identity.aired.clone_from(&unit.aired);
            }
        }
        (identity != Self::default()).then_some(identity)
    }

    /// Which episode of a season this is, when it should be `number`. A title
    /// found elsewhere in the season decides, even over an air date that was
    /// filled in by number. A title found nowhere may be a translation, so
    /// then the date does. The number alone is only trusted when neither
    /// points to another episode.
    pub(crate) fn find(&self, number: u32, season: &[ProviderEpisode<'_>]) -> ProviderMatch {
        let own = season.iter().find(|ep| ep.number == number);
        let title = real_title(self.title.as_deref());
        let own_title = own.and_then(|ep| real_title(ep.title));
        if title
            .zip(own_title)
            .is_some_and(|(a, b)| similar_titles(a, b))
        {
            return ProviderMatch::Same;
        }
        let other = |wanted: &dyn Fn(&ProviderEpisode<'_>) -> bool| {
            let mut others = season
                .iter()
                .enumerate()
                .filter(|(_, ep)| ep.number != number);
            let (at, _) = others.find(|(_, ep)| wanted(ep))?;
            others.all(|(_, ep)| !wanted(ep)).then_some(at)
        };
        if let Some(title) = title
            && let Some(at) =
                other(&|ep| real_title(ep.title).is_some_and(|t| same_title(t, title)))
        {
            return ProviderMatch::Other(at);
        }
        let aired = self.aired.as_deref();
        let own_days = days_apart(aired, own.and_then(|ep| ep.aired));
        if own_days.is_some_and(|days| days <= SAME_BROADCAST_DAYS) {
            return ProviderMatch::Same;
        }
        let same_day = |ep: &ProviderEpisode<'_>| {
            days_apart(aired, ep.aired).is_some_and(|days| days <= SAME_BROADCAST_DAYS)
                // Without a date for this number, another episode of that day
                // may just have aired together with it.
                && (own_days.is_some() || !titles_conflict(title, ep.title))
        };
        if let Some(at) = other(&same_day) {
            return ProviderMatch::Other(at);
        }
        // A title in another script is a translation for all we know, but not
        // of an episode that aired some other time.
        if titles_conflict(title, own_title)
            || own_days.is_some_and(|days| days > OTHER_BROADCAST_DAYS)
        {
            ProviderMatch::Unknown
        } else {
            ProviderMatch::Same
        }
    }
}

/// Give episodes an `.nfo` renumbered the provider's details of the episode
/// they really are, or none of another one's. `provider` is the whole season,
/// before anything was left out of `episodes`.
fn realign_episodes(
    state: &BrainState,
    provider: &[EpisodeItem],
    episodes: &mut [EpisodeItem],
    rows: &[(LocalFile, LocalUnit)],
    season: u16,
) {
    let listed: Vec<_> = provider.iter().filter(|ep| ep.season == season).collect();
    let season_list: Vec<_> = listed
        .iter()
        .map(|ep| ProviderEpisode {
            number: u32::from(ep.episode),
            title: Some(&ep.title),
            aired: ep.air_date.as_deref(),
        })
        .collect();
    for ep in episodes.iter_mut().filter(|ep| ep.season == season) {
        let copies = rows
            .iter()
            .filter(|(_, u)| (u.season, u.episode) == (i64::from(season), i64::from(ep.episode)))
            .map(|(file, unit)| (file, unit));
        let Some(identity) = EpisodeIdentity::of(state, copies) else {
            continue;
        };
        match identity.find(u32::from(ep.episode), &season_list) {
            ProviderMatch::Same => {}
            ProviderMatch::Other(at) => {
                let right = listed[at];
                ep.title.clone_from(&right.title);
                ep.overview.clone_from(&right.overview);
                ep.air_date.clone_from(&right.air_date);
                ep.runtime_mins = right.runtime_mins;
                ep.rating = right.rating;
                ep.still_path.clone_from(&right.still_path);
            }
            ProviderMatch::Unknown => {
                ep.title = format!("Episode {}", ep.episode);
                ep.air_date = None;
                ep.runtime_mins = None;
                ep.overview.clear();
                ep.rating = None;
                ep.still_path = None;
            }
        }
    }
}

/// The fields shared by provider episodes and work-relative anime units.
/// Coordinates and progress remain in the caller's numbering scheme.
pub(crate) struct EpisodeFields<'a> {
    pub number: u32,
    pub title: &'a mut String,
    pub overview: &'a mut String,
    pub air_date: &'a mut Option<String>,
    pub runtime_mins: &'a mut Option<u16>,
    pub still_path: &'a mut Option<String>,
}

impl EpisodeFields<'_> {
    pub(crate) fn overlay(self, state: &BrainState, file: &LocalFile, unit: &LocalUnit) {
        let wins = state.nfo_wins(&file.library_id, unit.locked);
        let unnamed =
            self.title.trim().is_empty() || *self.title == format!("Episode {}", self.number);
        if let Some(title) = &unit.title
            && (wins || unnamed)
        {
            self.title.clone_from(title);
        }
        settle_text(self.overview, &unit.overview.clone().map(|v| (v, wins)));
        settle(self.air_date, &unit.aired.clone().map(|v| (v, wins)));
        let runtime = unit.runtime_mins.and_then(|m| u16::try_from(m).ok());
        settle(self.runtime_mins, &runtime.map(|v| (v, wins)));
        settle(self.still_path, &file.art.still.clone().map(|v| (v, wins)));
    }
}

/// Merge local copies of one show's episodes into `episodes`. A copy may add
/// the episode only when `adds` agrees.
pub(crate) fn merge_episodes(
    state: &BrainState,
    episodes: &mut Vec<EpisodeItem>,
    rows: &[(LocalFile, LocalUnit)],
    season: u16,
    progress: &mut HashMap<(u16, u16), WatchProgress>,
    adds: impl Fn(&LocalUnit) -> bool,
) {
    let provider = episodes.clone();
    merge_episodes_of(state, &provider, episodes, rows, season, progress, adds);
}

/// [`merge_episodes`] when `episodes` no longer is the provider's whole season.
pub(crate) fn merge_episodes_of(
    state: &BrainState,
    provider: &[EpisodeItem],
    episodes: &mut Vec<EpisodeItem>,
    rows: &[(LocalFile, LocalUnit)],
    season: u16,
    progress: &mut HashMap<(u16, u16), WatchProgress>,
    adds: impl Fn(&LocalUnit) -> bool,
) {
    realign_episodes(state, provider, episodes, rows, season);
    for (file, unit) in rows {
        if unit.season != i64::from(season) {
            continue;
        }
        let Ok(episode) = u16::try_from(unit.episode) else {
            continue;
        };
        let at = match episodes.iter().position(|ep| ep.episode == episode) {
            Some(at) => at,
            None if adds(unit) => {
                episodes.push(EpisodeItem {
                    display_season: None,
                    season,
                    episode,
                    title: format!("Episode {episode}"),
                    overview: String::new(),
                    air_date: None,
                    runtime_mins: None,
                    rating: None,
                    still_path: None,
                    progress: progress.get(&(season, episode)).cloned(),
                });
                episodes.len() - 1
            }
            None => continue,
        };
        let ep = &mut episodes[at];
        EpisodeFields {
            number: u32::from(episode),
            title: &mut ep.title,
            overview: &mut ep.overview,
            air_date: &mut ep.air_date,
            runtime_mins: &mut ep.runtime_mins,
            still_path: &mut ep.still_path,
        }
        .overlay(state, file, unit);
    }
    episodes.sort_by_key(|ep| ep.episode);
}

impl BrainState {
    pub(crate) fn nfo_wins(&self, library_id: &str, locked: bool) -> bool {
        locked
            || self
                .local_config(library_id)
                .is_some_and(|cfg| cfg.nfo_precedence == NfoPrecedence::PreferNfo)
    }

    /// Apply local metadata and artwork to provider cards. Copies in libraries
    /// this viewer can't use contribute nothing.
    pub(crate) async fn overlay_local_nfo<'a>(
        &self,
        profile: &Profile,
        items: impl IntoIterator<Item = &'a mut MediaItem>,
    ) {
        if !self.has_local_libraries() {
            return;
        }
        let items: Vec<_> = items
            .into_iter()
            .filter_map(|item| Some((title_key(&item.id)?, item)))
            .collect();
        let mut tmdb = [Vec::new(), Vec::new()];
        let mut imdb: [Vec<&str>; 2] = [Vec::new(), Vec::new()];
        for (key, _) in &items {
            match key {
                TitleKey::Tmdb(movie, id) => tmdb[usize::from(*movie)].push(*id),
                TitleKey::Imdb(movie, id) => imdb[usize::from(*movie)].push(id),
            }
        }
        for ids in &mut tmdb {
            ids.sort_unstable();
            ids.dedup();
        }
        let mut found: HashMap<TitleKey, Overlay> = HashMap::new();
        if !(tmdb[1].is_empty() && imdb[1].is_empty()) {
            match self.db.local_movie_overlays(&tmdb[1], &imdb[1]).await {
                Ok(files) => {
                    for file in files {
                        if !parental::local_library_allowed(profile, &file.library_id) {
                            continue;
                        }
                        let wins = self.nfo_wins(&file.library_id, file.nfo.locked);
                        let keys = [
                            file.tmdb_id.map(|id| TitleKey::Tmdb(true, id)),
                            file.imdb_id.clone().map(|id| TitleKey::Imdb(true, id)),
                        ];
                        for key in keys.into_iter().flatten() {
                            found.entry(key).or_default().movie(&file, wins);
                        }
                    }
                }
                Err(error) => tracing::debug!(%error, "local movie metadata unavailable"),
            }
        }
        if !(tmdb[0].is_empty() && imdb[0].is_empty()) {
            match self.db.local_show_overlays(&tmdb[0], &imdb[0]).await {
                Ok(shows) => {
                    for show in shows {
                        if !parental::local_library_allowed(profile, &show.library_id) {
                            continue;
                        }
                        let wins = self.nfo_wins(&show.library_id, show.nfo_locked);
                        let keys = [
                            show.tmdb_id.map(|id| TitleKey::Tmdb(false, id)),
                            show.imdb_id.clone().map(|id| TitleKey::Imdb(false, id)),
                        ];
                        for key in keys.into_iter().flatten() {
                            found.entry(key).or_default().show(&show, wins);
                        }
                    }
                }
                Err(error) => tracing::debug!(%error, "local show metadata unavailable"),
            }
        }
        if found.is_empty() {
            return;
        }
        for (key, item) in items {
            // One title can be on several cards.
            if let Some(overlay) = found.get(&key) {
                overlay.apply(item);
            }
        }
    }

    /// [`Self::overlay_local_nfo`] for the current viewer.
    pub(crate) async fn overlay_local_nfo_for_viewer(&self, items: &mut [MediaItem]) {
        if let Ok(profile) = self.content_profile().await {
            self.overlay_local_nfo(&profile, items).await;
        }
    }

    /// The local-only show behind a media id, while it can be played.
    pub(crate) fn local_show(&self, media_id: &str) -> Option<std::sync::Arc<LocalShowView>> {
        let view = self.db.local_show_view(parse_local_show_id(media_id)?)?;
        self.local_config(&view.show.library_id).map(|_| view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(
        nfo: (Option<&str>, Option<&str>),
        number: u32,
        season: &[(u32, &str, &str)],
    ) -> ProviderMatch {
        let listed: Vec<_> = season
            .iter()
            .map(|&(number, title, aired)| ProviderEpisode {
                number,
                title: (!title.is_empty()).then_some(title),
                aired: (!aired.is_empty()).then_some(aired),
            })
            .collect();
        EpisodeIdentity {
            title: nfo.0.map(str::to_owned),
            aired: nfo.1.map(str::to_owned),
        }
        .find(number, &listed)
    }

    #[test]
    fn a_positive_match_beats_a_number_nothing_confirms() {
        use ProviderMatch::{Other, Same, Unknown};
        let season = [
            (1, "Episode 1", ""),
            (2, "Blues", "2020-01-08"),
            (3, "", "2020-01-15"),
            (4, "夜明け", "2020-01-22"),
        ];
        // The provider has no name or date for the number.
        assert_eq!(find((Some("Blues"), None), 1, &season), Other(1));
        assert_eq!(find((None, Some("2020-01-15")), 1, &season), Other(2));
        // Nor the number at all.
        assert_eq!(find((Some("Blues"), None), 9, &season), Other(1));
        assert_eq!(find((Some("New"), None), 9, &season), Same);
        // A name in another script confirms nothing.
        assert_eq!(find((Some("Blues"), None), 4, &season), Other(1));
        assert_eq!(find((Some("Dawn"), None), 4, &season), Same);
        // Aired together, and called something else.
        assert_eq!(find((Some("Red"), Some("2020-01-08")), 1, &season), Same);
        // Nothing positive.
        assert_eq!(find((Some("Red"), None), 1, &season), Same);
        assert_eq!(find((Some("Red"), None), 2, &season), Unknown);
        assert_eq!(find((None, Some("2021-01-01")), 3, &season), Unknown);
        // Another script, and the day settles it: months apart is no
        // translation, a few days can be.
        assert_eq!(
            find((Some("Dawn"), Some("2020-06-01")), 4, &season),
            Unknown
        );
        assert_eq!(find((Some("Dawn"), Some("2020-01-27")), 4, &season), Same);
        // Two of that name.
        let twice = [(1, "", ""), (2, "Recap", ""), (3, "Recap", "")];
        assert_eq!(find((Some("Recap"), None), 1, &twice), Same);
    }
}
