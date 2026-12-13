//! Index coordinates shared by local disk and media servers. These are
//! independent of which scrapers ran (or whether any were configured).

use anyhow::Result;
use velvet_db::Resolution;
use velvet_proto::{
    AliasState, EntityKind, MediaKind, StreamResolveRequest, WorkDomain, WorkStatus,
};

use crate::{BrainState, anime_crosswalk, pins};

pub(crate) struct OwnedLookup {
    pub work_id: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<String>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub abs_episode: Option<i64>,
    native_unit: Option<u32>,
    work_only_hints: Option<(Option<i64>, Option<String>)>,
}

fn agrees<T: PartialEq>(a: Option<T>, b: Option<T>) -> bool {
    !matches!((a, b), (Some(x), Some(y)) if x != y)
}

impl OwnedLookup {
    pub async fn load(state: &BrainState, req: &StreamResolveRequest) -> Result<Option<Self>> {
        let media = &req.media_id;
        let work = crate::parse_work_id(media);
        let anilist = crate::parse_anilist_id(media);
        let native = work.is_some() || anilist.is_some();
        if !native
            && (media.starts_with("work:")
                || media.starts_with("al:")
                || media.starts_with("anilist:"))
        {
            return Ok(None);
        }
        let work_id = if let Some(id) = anilist {
            let Some(Resolution::Resolved(r)) = state
                .db
                .scrape_resolve_work("anilist", "anime", &id.to_string(), None)
                .await?
            else {
                return Ok(None);
            };
            if r.alias.state != AliasState::Confirmed {
                return Ok(None);
            }
            Some(r.work_id)
        } else if work.is_some() {
            work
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
            season: req.season.map(i64::from),
            episode: req.episode.map(i64::from),
            abs_episode: None,
            native_unit: None,
            work_only_hints: None,
        };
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
                        && lookup.map_anime(state, req, &record).await?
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

    async fn map_anime(
        &mut self,
        state: &BrainState,
        req: &StreamResolveRequest,
        work: &velvet_proto::WorkRecord,
    ) -> Result<bool> {
        let Some(unit) = req.unit.or(req.episode.map(u32::from)) else {
            return Ok(false);
        };
        let id = work.work_id;
        if unit == 0
            || unit > u32::from(u16::MAX)
            || req.episode.is_some_and(|e| u32::from(e) != unit)
            || req.season.is_some_and(|s| s != 1)
            || (work.status == Some(WorkStatus::Finished)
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
            if let Some(span) = alias.span.as_ref() {
                has_spans = true;
                if let Some(coords) = anime_crosswalk::unit_tmdb_coords(Some(span), unit)
                    && mapped.replace(coords).is_some()
                {
                    return Ok(false);
                }
            }
        }
        if req.ids.tmdb.is_some() && self.tmdb_id != show {
            return Ok(false);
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
        Self::matches_episode(name, self.season, episode, self.native_unit)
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
