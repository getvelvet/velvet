//! Index coordinates shared by local disk and media servers. These are
//! independent of which scrapers ran (or whether any were configured).

use anyhow::{Context, Result, ensure};
use velvet_db::{
    Resolution,
    adapters::{AdapterCandidateRow, AdapterLookup},
    local::{LocalFile, LocalLookup},
};
use velvet_proto::{
    AliasState, EntityKind, MediaKind, StreamResolveRequest, WorkDomain, WorkStatus,
};

use crate::{BrainState, anime_crosswalk, pins};

#[derive(Default)]
pub(crate) struct OwnedLookup {
    pub work_id: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<String>,
    pub local_show_id: Option<String>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub abs_episode: Option<i64>,
    native_unit: Option<u32>,
    work_only_hints: Option<(Option<i64>, Option<String>)>,
}

fn agrees<T: PartialEq>(a: Option<T>, b: Option<T>) -> bool {
    !matches!((a, b), (Some(x), Some(y)) if x != y)
}

/// An `.nfo` says the file holds this episode, so its name doesn't have to.
pub(crate) fn nfo_numbered(
    units: &[velvet_db::local::LocalUnit],
    season: Option<i64>,
    episode: Option<i64>,
) -> bool {
    units
        .iter()
        .any(|unit| unit.from_nfo && Some(unit.season) == season && Some(unit.episode) == episode)
}

impl OwnedLookup {
    async fn native_work(state: &BrainState, media: &str) -> Result<Option<i64>> {
        let Some(id) = crate::parse_anilist_id(media) else {
            return Ok(crate::parse_work_id(media));
        };
        let Some(Resolution::Resolved(r)) = state
            .db
            .scrape_resolve_work("anilist", "anime", &id.to_string(), None)
            .await?
        else {
            return Ok(None);
        };
        Ok((r.alias.state == AliasState::Confirmed).then_some(r.work_id))
    }

    pub async fn load(state: &BrainState, req: &StreamResolveRequest) -> Result<Option<Self>> {
        let media = &req.media_id;
        let native =
            media.starts_with("work:") || media.starts_with("al:") || media.starts_with("anilist:");
        let work_id = if native {
            Self::native_work(state, media).await?
        } else {
            state.db.resolve_legacy_media_id(media).await?
        };
        let tmdb = crate::parse_tmdb_id(media);
        let imdb = media.starts_with("tt").then_some(media.as_str());
        if !agrees(req.work_id, work_id)
            || !agrees(req.ids.tmdb, tmdb)
            || !agrees(req.ids.imdb.as_deref(), imdb)
            || req
                .ids
                .tmdb
                .or(tmdb)
                .is_some_and(|id| id == 0 || id > i64::MAX as u64)
        {
            return Ok(None);
        }
        let mut lookup = Self {
            work_id,
            tmdb_id: req.ids.tmdb.or(tmdb).and_then(|id| i64::try_from(id).ok()),
            imdb_id: req.ids.imdb.clone().or_else(|| imdb.map(str::to_owned)),
            local_show_id: velvet_db::local::parse_local_show_id(media).map(str::to_owned),
            season: req.season.map(i64::from),
            episode: req.episode.map(i64::from),
            ..Self::default()
        };
        if lookup.local_show_id.is_some() {
            // Only its own files are this show. An id a client sends along can
            // only belong to something else.
            lookup.tmdb_id = None;
            lookup.imdb_id = None;
        }
        if native {
            let Some(id) = work_id else {
                return Ok(None);
            };
            let Some(record) = state.db.get_work(id).await? else {
                return Ok(None);
            };
            let valid = match req.kind {
                MediaKind::Anime => {
                    record.domain == WorkDomain::Anime
                        && lookup.map_anime(state, req.unit, &record).await?
                }
                // A cour requested with the wrong kind must never bypass
                // its mapping and match an unrelated episode by show ID.
                MediaKind::Series => {
                    record.domain == WorkDomain::Tv && record.entity_kind == EntityKind::Series
                }
                MediaKind::Movie => record.entity_kind.is_single_unit_by_default(),
            };
            if !valid {
                return Ok(None);
            }
        }
        Ok(Some(lookup))
    }

    /// Play carries no catalog IDs or kind. Derive them from the current
    /// work, keeping films and ordinary TV on their existing play paths.
    /// A missing or ambiguous native episode must never become a bypass.
    pub(crate) async fn for_play(
        state: &BrainState,
        media: &str,
        expected_work: Option<i64>,
        season: Option<u16>,
        episode: Option<u16>,
        unit: Option<u32>,
    ) -> Result<Option<Self>> {
        let id = Self::native_work(state, media)
            .await?
            .context("missing native work")?;
        ensure!(agrees(expected_work, Some(id)), "native work changed");
        let record = state
            .db
            .get_work(id)
            .await?
            .context("missing native work")?;
        if record.domain != WorkDomain::Anime
            || record.entity_kind == EntityKind::Movie
            || (record.entity_kind.is_single_unit_by_default()
                && record.episode_count.is_none_or(|n| n <= 1)
                && episode.is_none()
                && unit.is_none())
        {
            return Ok(None);
        }
        let mut lookup = Self {
            work_id: Some(id),
            season: season.map(i64::from),
            episode: episode.map(i64::from),
            ..Self::default()
        };
        ensure!(
            lookup.map_anime(state, unit, &record).await?,
            "invalid native episode"
        );
        Ok(Some(lookup))
    }

    async fn map_anime(
        &mut self,
        state: &BrainState,
        unit: Option<u32>,
        work: &velvet_proto::WorkRecord,
    ) -> Result<bool> {
        let Some(unit) = unit.or_else(|| u32::try_from(self.episode?).ok()) else {
            return Ok(false);
        };
        let id = work.work_id;
        let special = self.season == Some(0);
        if unit == 0
            || unit > u32::from(u16::MAX)
            || self.episode.is_some_and(|e| e != i64::from(unit))
            || self.season.is_some_and(|s| !matches!(s, 0 | 1))
            || (special && !anime_crosswalk::is_episodic(work.entity_kind))
            || (!special
                && work.status == Some(WorkStatus::Finished)
                && work.episode_count.is_some_and(|n| unit > n))
        {
            return Ok(false);
        }
        if matches!(work.entity_kind, EntityKind::Ova | EntityKind::Special) {
            // These have their own work-relative units. Never use a parent
            // show's IDs or season spans as an alternative index key. Keep
            // supplied hints only to reject a contradictory direct match.
            self.work_only_hints = Some((self.tmdb_id.take(), self.imdb_id.take()));
            self.season = Some(1);
            self.episode = Some(i64::from(unit));
            self.abs_episode = self.episode;
            self.native_unit = Some(unit);
            return Ok(true);
        }
        if !anime_crosswalk::is_episodic(work.entity_kind) {
            return Ok(false);
        }
        let Some(aliases) = state.db.scrape_aliases_for_work(id).await? else {
            return Ok(false);
        };
        let mut show = None;
        let mut mapped = None;
        let mut has_spans = false;
        for alias in aliases
            .iter()
            .filter(|a| a.state == AliasState::Confirmed && a.entity_kind == "tv")
        {
            if alias.namespace == "imdb" {
                if !agrees(self.imdb_id.as_deref(), Some(alias.external_id.as_str())) {
                    return Ok(false);
                }
                self.imdb_id = Some(alias.external_id.clone());
            }
            if alias.namespace != "tmdb" {
                continue;
            }
            let Ok(tmdb) = alias.external_id.parse::<i64>() else {
                return Ok(false);
            };
            if tmdb <= 0 || !agrees(show, Some(tmdb)) {
                return Ok(false);
            }
            show = Some(tmdb);
            // As in Radar, explicit spans take precedence over a whole-show
            // link. A hole or two ranges claiming this unit cannot fall back
            // to the cour's literal number.
            if !special && let Some(span) = alias.span.as_ref() {
                has_spans = true;
                if let Some(coords) = anime_crosswalk::unit_tmdb_coords(Some(span), unit)
                    && mapped.replace(coords).is_some()
                {
                    return Ok(false);
                }
            }
        }
        if self.tmdb_id.is_some() && self.tmdb_id != show {
            return Ok(false);
        }
        if special {
            // S00 is already in the show's canonical coordinates. Regular
            // cour spans and absolute episode numbers cannot identify it.
            let Some(tmdb) = show else { return Ok(false) };
            self.tmdb_id = Some(tmdb);
            self.episode = Some(i64::from(unit));
            self.native_unit = Some(unit);
            return Ok(true);
        }
        let (season, episode) = if has_spans {
            let Some(coords) = mapped else {
                return Ok(false);
            };
            coords
        } else {
            self.abs_episode = Some(i64::from(unit));
            (1, unit)
        };
        if season == 0 || episode == 0 || episode > u32::from(u16::MAX) {
            return Ok(false);
        }
        if let Some(tmdb) = show {
            let Some(links) = state
                .db
                .scrape_aliases_for_external("tmdb", "tv", &tmdb.to_string())
                .await?
            else {
                return Ok(false);
            };
            let mut owners = links.iter().filter(|a| {
                a.state == AliasState::Confirmed
                    && (!has_spans
                        || a.span.is_some_and(|s| {
                            s.season.unwrap_or(1) == season && s.covers(Some(season), Some(episode))
                        }))
            });
            if owners.next().is_none_or(|a| a.work_id != id) || owners.next().is_some() {
                return Ok(false);
            }
        }
        self.tmdb_id = show;
        self.season = Some(i64::from(season));
        self.episode = Some(i64::from(episode));
        self.native_unit = Some(unit);
        Ok(true)
    }

    // Keep admission on the very same indexed rows as gathering, before
    // conversion to a StreamCandidate loses the opened revision.
    pub(crate) async fn local_files(
        &self,
        state: &BrainState,
        kind: MediaKind,
    ) -> Result<Vec<LocalFile>> {
        let mut files = state
            .db
            .local_lookup(LocalLookup {
                media_kind: kind.as_str(),
                tmdb_id: self.tmdb_id,
                imdb_id: self.imdb_id.as_deref(),
                work_id: self.work_id,
                season: self.season,
                episode: self.episode,
                abs_episode: self.abs_episode,
                local_show_id: self.local_show_id.as_deref(),
            })
            .await?;
        let ids: Vec<_> = files.iter().map(|f| f.file_id.as_str()).collect();
        let units = state.db.local_units_for_files(&ids).await?;
        files.retain(|f| {
            let units = units.get(&f.file_id).map_or(&[][..], Vec::as_slice);
            // An unnumbered combined file can satisfy the SQL EXISTS for
            // several different episodes. Radar only accepts a single unit.
            if self.native_episode() && units.len() != 1 {
                return false;
            }
            state.local_config(&f.library_id).is_some()
                && self.local_show_id == f.local_show_id
                && self.accepts_unit(
                    f.work_id,
                    f.tmdb_id,
                    f.imdb_id.as_deref(),
                    super::filename(f),
                    nfo_numbered(units, self.season, self.episode),
                )
        });
        Ok(files)
    }

    pub(crate) async fn adapter_rows(
        &self,
        state: &BrainState,
        kind: MediaKind,
    ) -> Result<Vec<AdapterCandidateRow>> {
        let mut rows = state
            .db
            .adapter_lookup(AdapterLookup {
                media_kind: kind.as_str(),
                tmdb_id: self.tmdb_id,
                imdb_id: self.imdb_id.as_deref(),
                work_id: self.work_id,
                season: self.season,
                episode: self.episode,
                abs_episode: self.abs_episode,
            })
            .await?;
        rows.retain(|row| {
            let item = &row.item;
            self.accepts(
                item.work_id,
                item.tmdb_id,
                item.imdb_id.as_deref(),
                &row.variant.filename,
            )
        });
        Ok(rows)
    }

    pub fn native_episode(&self) -> bool {
        self.native_unit.is_some()
    }

    // Both indexes match by work OR TMDb OR IMDb. All populated fields
    // must agree before ranking can treat the result as an exact match.
    pub fn accepts(
        &self,
        work: Option<i64>,
        tmdb: Option<i64>,
        imdb: Option<&str>,
        name: &str,
    ) -> bool {
        self.accepts_unit(work, tmdb, imdb, name, false)
    }

    /// `numbered`: an `.nfo` says the file is this very episode, so a different
    /// number in its name proves nothing.
    fn accepts_unit(
        &self,
        work: Option<i64>,
        tmdb: Option<i64>,
        imdb: Option<&str>,
        name: &str,
        numbered: bool,
    ) -> bool {
        let (expected_tmdb, expected_imdb) = match &self.work_only_hints {
            Some(_) if self.work_id != work => return false,
            Some((id, external)) => (*id, external.as_deref()),
            None => (self.tmdb_id, self.imdb_id.as_deref()),
        };
        if !agrees(self.work_id, work)
            || !agrees(expected_tmdb, tmdb)
            || !agrees(expected_imdb, imdb)
        {
            return false;
        }
        let Some(episode) = self.episode else {
            return true;
        };
        numbered || Self::matches_episode(name, self.season, episode, self.native_unit)
    }

    /// The index already established the show coordinates. A qualified
    /// label must agree with them, even if that number would also be a
    /// plausible episode within the cour. Unqualified labels stay relative.
    /// Supplying an exact unit (native playback or Radar) excludes ranges.
    pub(crate) fn matches_episode(
        name: &str,
        season: Option<i64>,
        episode: i64,
        exact_unit: Option<u32>,
    ) -> bool {
        match pins::indexed_episode(name) {
            pins::IndexedEpisode::Unnumbered => true,
            pins::IndexedEpisode::Invalid => false,
            pins::IndexedEpisode::Labeled(span) => {
                if !agrees(season, span.season_num.map(i64::from)) {
                    return false;
                }
                let wanted = match (exact_unit, span.season_num) {
                    (Some(unit), None) => i64::from(unit),
                    _ => episode,
                };
                (exact_unit.is_none() || span.unit_start == span.unit_end)
                    && (i64::from(span.unit_start)..=i64::from(span.unit_end)).contains(&wanted)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_titles_can_start_with_numbers_without_weakening_pin_learning() {
        for (name, season, start, end) in [
            ("The Pitt - S01E01 - 7-00 A.M.mkv", 1, 1, 1),
            ("Mr. Robot - S04E01 - 401 Unauthorized.mkv", 4, 1, 1),
            ("Halt and Catch Fire - S01E10 - 1984.mkv", 1, 10, 10),
            ("30 Rock - S05E20-21 - 100.mkv", 5, 20, 21),
            ("24 - S01E01 - Day 1 - 12-00 A.M. - 1-00 A.M.mkv", 1, 1, 1),
            ("Show - S01E02 - Part One - 1984.mkv", 1, 2, 2),
            ("The Pitt - S01E01 [WEBDL-1080p] - 7-00 A.M.mkv", 1, 1, 1),
        ] {
            for episode in start..=end {
                assert!(
                    OwnedLookup::matches_episode(name, Some(season), episode, None),
                    "{name}"
                );
            }
            assert!(!OwnedLookup::matches_episode(
                name,
                Some(season),
                end + 1,
                None
            ));
            assert!(!OwnedLookup::matches_episode(
                name,
                Some(season + 1),
                start,
                None
            ));
            assert!(pins::episode_span(name).is_none(), "{name}");
        }
        for name in [
            "Story.S01E02 [Part - 03].mkv",
            "Show.S01E02.E04.mkv",
            "Story - S01E02 - 100 [Part - 03].mkv",
            "Story - S01E02 - 401 Unauthorized [E03].mkv",
            "Story - 03 - S01E02 - 100.mkv",
            "Story [S01E02 - 03].mkv",
            "Story [S01E02] - 03.mkv",
            "Story - S01E02 - 100 (Part - 03).mkv",
        ] {
            assert!(
                matches!(pins::indexed_episode(name), pins::IndexedEpisode::Invalid),
                "{name}"
            );
            assert!(!OwnedLookup::matches_episode(name, Some(1), 2, None));
        }
    }
}
