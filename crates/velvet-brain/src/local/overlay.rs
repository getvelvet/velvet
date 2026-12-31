//! What local `.nfo` files and artwork add to a title, applied when it is read.
//!
//! Provider metadata is cached clean. Every surface asks here after it has
//! hydrated its cards, so the viewer's libraries and the current
//! `nfo_precedence` decide, not the state at some earlier scan.

use std::collections::HashMap;

use chrono::NaiveDate;
use velvet_db::UpNextPick;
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

/// Fill one episode from the `.nfo` of a local copy. `named` says whether the
/// provider gave the episode a title at all.
fn overlay_episode(ep: &mut EpisodeItem, file: &LocalFile, unit: &LocalUnit, wins: bool) {
    let unnamed = ep.title.trim().is_empty() || ep.title == format!("Episode {}", ep.episode);
    if let Some(title) = &unit.title
        && (wins || unnamed)
    {
        ep.title.clone_from(title);
    }
    settle_text(&mut ep.overview, &unit.overview.clone().map(|v| (v, wins)));
    settle(&mut ep.air_date, &unit.aired.clone().map(|v| (v, wins)));
    let runtime = unit.runtime_mins.and_then(|m| u16::try_from(m).ok());
    settle(&mut ep.runtime_mins, &runtime.map(|v| (v, wins)));
    settle(
        &mut ep.still_path,
        &file.art.still.clone().map(|v| (v, wins)),
    );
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
    for (file, unit) in rows {
        if unit.season != i64::from(season) {
            continue;
        }
        let Ok(episode) = u16::try_from(unit.episode) else {
            continue;
        };
        let wins = state.nfo_wins(&file.library_id, unit.locked);
        let at = match episodes.iter().position(|ep| ep.episode == episode) {
            Some(at) => at,
            None if adds(unit) => {
                episodes.push(EpisodeItem {
                    season,
                    episode,
                    title: format!("Episode {episode}"),
                    overview: String::new(),
                    air_date: None,
                    runtime_mins: None,
                    rating: None,
                    still_path: None,
                    progress: progress.remove(&(season, episode)),
                });
                episodes.len() - 1
            }
            None => continue,
        };
        overlay_episode(&mut episodes[at], file, unit, wins);
    }
    episodes.sort_by_key(|ep| ep.episode);
}

/// The next episode on disk after the last watched one. A file without an air
/// date is there to be played, so it counts as aired.
pub(crate) fn next_local_episode(
    view: &LocalShowView,
    anchor: (u16, u16),
    watched: &std::collections::HashSet<(u16, u16)>,
    today: NaiveDate,
) -> Option<UpNextPick> {
    let next = view.episodes.iter().find(|e| {
        let at = (e.season, e.episode);
        e.season > 0 && at > anchor && !watched.contains(&at)
    })?;
    let date = next
        .aired
        .as_deref()
        .and_then(|raw| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok());
    if date.is_some_and(|date| date > today) {
        return None;
    }
    Some(UpNextPick {
        season: next.season,
        episode: next.episode,
        air_date: date.map(|d| d.to_string()),
        // Its arrival on disk is what matters, not a decades-old premiere.
        air_timestamp: None,
    })
}

impl BrainState {
    fn nfo_wins(&self, library_id: &str, locked: bool) -> bool {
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
