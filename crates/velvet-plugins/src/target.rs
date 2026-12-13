//! What a scrape is for: every id and coordinate the brain knows about one
//! title (or one episode of it). The same target feeds `@0.1.0` scrapers
//! (as their IMDb-centric `scrape-query`), `@0.2.0` scrapers (as typed
//! `scrape-key`s), and custom Stremio addons (as the `(type, id)` pair their
//! manifest accepts).

use velvet_proto::{ExternalIds, MediaKind};

/// Anime and secondary database ids, in Velvet's work-identity namespaces.
/// Only *confirmed* aliases of an unambiguously resolved work belong here:
/// a wrong id scrapes the wrong show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnimeIds {
    pub kitsu: Option<u64>,
    pub anilist: Option<u64>,
    pub mal: Option<u64>,
    pub anidb: Option<u64>,
    pub tvdb: Option<u64>,
}

impl AnimeIds {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// One scrape request.
///
/// Episode coordinates are kept apart because they mean different things:
/// - `season` + `episode`: provider numbering, what `tt…:S:E` ids use
///   (IMDb's when the brain remapped them for IMDb);
/// - `tmdb_episode`: TMDb's own `(season, episode)` when that remap changed
///   them, what `tmdb:…:S:E` ids use;
/// - `relative_episode`: the resolved work's own numbering (a cour's episode
///   6 is TMDb S1E30 of a long show), what `kitsu:` / `anilist:` / `mal:` /
///   `anidb:` ids use;
/// - `absolute_episode`: franchise-absolute numbering (anime batch packs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrapeTarget {
    pub ids: ExternalIds,
    pub anime: AnimeIds,
    pub kind: MediaKind,
    pub title: String,
    /// Alternative titles, best first (romaji, English, synonyms).
    pub titles: Vec<String>,
    pub year: Option<u16>,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub relative_episode: Option<u32>,
    pub absolute_episode: Option<u32>,
    /// TMDb's own coordinates when `season` / `episode` are remapped to
    /// IMDb numbering; `None` when they are TMDb's too.
    pub tmdb_episode: Option<(u16, u16)>,
}

impl ScrapeTarget {
    /// The target `scrape_all`'s historical arguments describe.
    pub fn new(
        ids: &ExternalIds,
        kind: MediaKind,
        title: &str,
        year: Option<u16>,
        season: Option<u16>,
        episode: Option<u16>,
    ) -> Self {
        Self {
            ids: ids.clone(),
            anime: AnimeIds::default(),
            kind,
            title: title.to_string(),
            titles: Vec::new(),
            year,
            season,
            episode,
            relative_episode: None,
            absolute_episode: None,
            tmdb_episode: None,
        }
    }

    /// Provider episode coordinates as v1 scrapers and IMDb ids use them: a
    /// bare episode means season 1.
    pub fn provider_episode(&self) -> Option<(u16, u16)> {
        match (self.season, self.episode) {
            (Some(season), Some(episode)) => Some((season, episode)),
            (None, Some(episode)) => Some((1, episode)),
            _ => None,
        }
    }

    /// Includes anime films and shows with a confirmed anime alias.
    pub(crate) fn is_anime_target(&self) -> bool {
        self.kind == MediaKind::Anime
            || self.anime.anilist.is_some()
            || self.anime.mal.is_some()
            || self.anime.kitsu.is_some()
            || self.anime.anidb.is_some()
    }

    /// The coordinates a TMDb id goes with: TMDb's own when the provider
    /// ones were remapped for IMDb.
    pub fn tmdb_coordinates(&self) -> Option<(u16, u16)> {
        self.tmdb_episode.or_else(|| self.provider_episode())
    }

    /// True when one provider coordinate cannot serve both IMDb and TMDb
    /// ids (a v2 scrape query carries a single one for all its keys).
    pub fn tmdb_numbering_differs(&self) -> bool {
        self.tmdb_episode
            .is_some_and(|tmdb| Some(tmdb) != self.provider_episode())
    }
}
