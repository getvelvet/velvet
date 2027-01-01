//! Planning is a cache-only consumer of Velvet's work and airing ledgers.

use chrono::Utc;
use std::collections::BTreeSet;
use velvet_db::{EpisodeHint, Resolution};
use velvet_proto::pins::{PinFile, PinHit, PinUnit, UnitSpan};
use velvet_proto::season::SeasonPlan;
use velvet_proto::{
    AliasSpan, AliasState, EntityKind, MediaKind, StreamResolveRequest, UnitKind, WorkDomain,
    WorkStatus,
};

use crate::BrainState;

pub(super) const MAX_UNITS: usize = 200;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Target {
    pub media: String,
    pub work: Option<i64>,
    pub(super) show: Option<u64>,
    pub season: Option<u16>,
    pub episode: u16,
    pub spans: Vec<AliasSpan>,
    pub aired: BTreeSet<u16>,
    pub future: u16,
    pub uncertain: bool,
}

impl Target {
    pub async fn load(state: &BrainState, request: &StreamResolveRequest) -> Option<Self> {
        let episode = request
            .episode
            .or_else(|| u16::try_from(request.unit?).ok())?;
        if request.kind == MediaKind::Movie
            || episode == 0
            || request.media_id.len() > 80
            || request.unit.is_some_and(|u| u != u32::from(episode))
        {
            return None;
        }
        let media = &request.media_id;
        let native =
            crate::parse_work_id(media).is_some() || crate::parse_anilist_id(media).is_some();
        let mut target = Self {
            media: media.clone(),
            work: None,
            show: None,
            season: None,
            episode,
            spans: Vec::new(),
            aired: BTreeSet::new(),
            future: 0,
            uncertain: true,
        };
        if native {
            if request.kind != MediaKind::Anime || request.season.is_some_and(|s| s != 1) {
                return None;
            }
            let work_id = match crate::parse_work_id(media) {
                Some(id) => id,
                None => {
                    let id = crate::parse_anilist_id(media)?;
                    let Resolution::Resolved(resolved) = state
                        .db
                        .scrape_resolve_work("anilist", "anime", &id.to_string(), None)
                        .await
                        .ok()??
                    else {
                        return None;
                    };
                    if resolved.alias.state != AliasState::Confirmed {
                        return None;
                    }
                    resolved.work_id
                }
            };
            let work = state.db.get_work(work_id).await.ok()??;
            if work.domain != WorkDomain::Anime
                || !crate::anime_crosswalk::is_episodic(work.entity_kind)
            {
                return None;
            }
            target.work = Some(work_id);
            // Fails closed on a work with too many aliases to read.
            state.db.scrape_aliases_for_work(work_id).await.ok()??;
            // A part can be in several shows. Plan with the one playback
            // scrapes, or the one the request names.
            let links = crate::anime_crosswalk::tmdb_links_for_work(state, work_id).await;
            let link = match request.ids.tmdb {
                Some(asked) => Some(links.into_iter().find(|link| link.tmdb == asked)?),
                None => links.into_iter().next(),
            };
            let tmdb = link.as_ref().map(|link| link.tmdb);
            target
                .spans
                .extend(link.into_iter().flat_map(|link| link.spans).flatten());
            target.show = tmdb;
            if let Some(show) = tmdb {
                let links = state
                    .db
                    .scrape_aliases_for_external("tmdb", "tv", &show.to_string())
                    .await
                    .ok()??;
                if !unambiguous_spans(&target.spans, work_id, &links) {
                    return None;
                }
            }
            if let Some(next) = state
                .db
                .work_schedule(work_id)
                .await
                .ok()?
                .filter(|s| {
                    s.next_airing_at
                        .is_none_or(|ts| ts > Utc::now().timestamp())
                })
                .and_then(|s| s.next_episode)
                && work.status == Some(WorkStatus::Releasing)
                && next > 0
                && work.episode_count.is_none_or(|n| next <= n)
            {
                let aired = next - 1;
                if aired as usize <= MAX_UNITS {
                    target.aired.extend(1..=aired as u16);
                    target.future = work
                        .episode_count
                        .and_then(|n| u16::try_from(n - aired).ok())
                        .unwrap_or(1);
                    target.uncertain = work.episode_count.is_none();
                }
            } else if work.status == Some(WorkStatus::Upcoming)
                && let Some(count) = work
                    .episode_count
                    .filter(|&n| n > 0 && n as usize <= MAX_UNITS)
            {
                target.future = count as u16;
                target.uncertain = false;
            } else if work.status == Some(WorkStatus::Finished)
                && let Some(count) = work
                    .episode_count
                    .filter(|&n| n > 0 && n as usize <= MAX_UNITS)
            {
                target.aired.extend(1..=count as u16);
                target.uncertain = false;
            }
        } else if velvet_db::local::parse_local_show_id(media).is_some() {
            // Nobody but the files knows this show, and those need no aliases.
            target.season = Some(request.season.filter(|&n| n > 0)?);
        } else {
            let season = request.season.filter(|&n| n > 0)?;
            let show = media
                .strip_prefix("series:")
                .or_else(|| media.strip_prefix("tv:"))
                .or_else(|| media.strip_prefix("anime:"))?
                .parse::<u64>()
                .ok()?;
            if show == 0 || request.ids.tmdb.is_some_and(|id| id != show) {
                return None;
            }
            target.show = Some(show);
            let hint = EpisodeHint::new(Some(season), Some(u32::from(episode)));
            let aliases = state
                .db
                .scrape_aliases_for_external("tmdb", "tv", &show.to_string())
                .await
                .ok()??;
            if aliases.iter().any(|a| {
                a.state == AliasState::Confirmed
                    && a.span
                        .is_some_and(|span| span.season.unwrap_or(1) == season)
            }) {
                // This is a work-relative cour projected onto part of the
                // show. Only its own work request may claim that range.
                return None;
            }
            let resolution = velvet_db::choose_alias(aliases, Some(hint));
            let mapped = match resolution {
                Resolution::Unknown => None,
                Resolution::Resolved(r)
                    if r.alias.state == AliasState::Confirmed && r.alias.span.is_none() =>
                {
                    Some(r.work_id)
                }
                // A crosswalked cour must be requested on its own work spine.
                _ => return None,
            };
            let legacy = state.db.resolve_legacy_media_id(media).await.ok()?;
            if legacy.is_some() && mapped.is_some() && legacy != mapped {
                return None;
            }
            target.work = mapped.or(legacy);
            if let Some(id) = target.work {
                let work = state.db.get_work(id).await.ok()??;
                if !matches!(work.domain, WorkDomain::Tv | WorkDomain::Anime)
                    || work.entity_kind != EntityKind::Series
                {
                    return None;
                }
            }
            target.season = Some(season);
            let cached = crate::series::cached_season_dates(state, show, season).await;
            if let Some((count, rows)) = cached
                && count as usize <= MAX_UNITS
                && rows.len() <= MAX_UNITS
            {
                let mut seen = BTreeSet::new();
                let today = Utc::now().date_naive();
                for (ep, date) in rows {
                    if !seen.insert(ep) || (count > 0 && ep > count) {
                        return None;
                    }
                    match date {
                        Some(day) if day <= today => {
                            target.aired.insert(ep);
                        }
                        Some(_) => target.future += 1,
                        None => {}
                    }
                }
                target.uncertain = count == 0
                    || target.aired.len() + usize::from(target.future) != usize::from(count);
            }
        }
        if request.work_id.is_some() && request.work_id != target.work {
            return None;
        }
        Some(target)
    }

    async fn from_identity(
        state: &BrainState,
        media_id: String,
        kind: MediaKind,
        season: Option<u16>,
        episode: u16,
        work_id: Option<i64>,
    ) -> Option<Self> {
        let request = StreamResolveRequest {
            media_id,
            kind,
            season: season.or(Some(1)),
            episode: Some(episode),
            work_id,
            unit: None,
            ids: Default::default(),
            title: String::new(),
            original_language: None,
            year: None,
            device_id: None,
            preferred_audio_lang: None,
            preferred_subtitle_lang: None,
            audio_mode: None,
            screen: None,
        };
        Self::load(state, &request).await
    }

    pub async fn reload(&self, state: &BrainState, kind: MediaKind) -> Option<Self> {
        // The first progress write can establish the canonical work between
        // source selection and the accepted outcome. Recheck its full scope.
        let current = Self::from_identity(
            state,
            self.media.clone(),
            kind,
            self.season,
            self.episode,
            self.work,
        )
        .await?;
        let mut expected = self.clone();
        if expected.work.is_none() {
            expected.work = current.work;
        }
        (expected == current).then_some(current)
    }

    /// A learned file's stored span is already work-relative. Re-derive it
    /// from the original label before trusting it as current evidence.
    pub fn matches_learned_file(&self, file: &PinFile) -> bool {
        self.season.is_some()
            || crate::pins::episode_span(&file.file_path)
                .and_then(|(raw, _)| self.map_span(raw))
                .is_some_and(|span| Some(span) == file.span)
    }

    pub fn unit(&self) -> PinUnit {
        PinUnit {
            unit_kind: UnitKind::Episode,
            season_num: self.season,
            unit: u32::from(self.episode),
        }
    }

    pub fn summary(&self) -> SeasonPlan {
        let known = !self.aired.is_empty() || self.future > 0;
        SeasonPlan {
            work_id: self.work,
            season: self.season,
            episode: self.episode,
            aired: known.then_some(self.aired.len() as u16),
            remaining: known.then(|| self.aired.range(self.episode..).count() as u16),
            future: self.future,
            schedule_unknown: self.uncertain,
            ..Default::default()
        }
    }

    /// Season labels keep their actual season. Unqualified cour numbers are
    /// already work-relative. Explicit show labels require one unique mapping.
    pub fn map_span(&self, span: UnitSpan) -> Option<UnitSpan> {
        if span.unit_kind != UnitKind::Episode
            || span.unit_start == 0
            || span.unit_end < span.unit_start
        {
            return None;
        }
        if self.season.is_some() {
            return (span.season_num == self.season).then_some(span);
        }
        let translate = |episode: u32| {
            let Some(season) = span.season_num else {
                return Some(episode);
            };
            if self.spans.is_empty() {
                return (season == 1).then_some(episode);
            }
            let mut matches = self.spans.iter().filter(|s| {
                s.season.unwrap_or(1) == season && s.covers(Some(season), Some(episode))
            });
            let mapping = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            let relative = episode
                .checked_sub(mapping.ep_start.unwrap_or(1))?
                .checked_add(mapping.work_ep_start.unwrap_or(1))?;
            // A literal local episode and a show coordinate cannot both
            // describe different aired units of the same cour.
            if season == 1
                && episode != relative
                && u16::try_from(episode).is_ok_and(|e| self.aired.contains(&e))
            {
                return None;
            }
            Some(relative)
        };
        let start = translate(span.unit_start)?;
        let end = translate(span.unit_end)?;
        (start > 0 && end.checked_sub(start)? == span.unit_end - span.unit_start).then_some(
            UnitSpan {
                season_num: None,
                unit_start: start,
                unit_end: end,
                ..span
            },
        )
    }
}

pub(crate) async fn learned_cour_hit_current(state: &BrainState, hit: &PinHit) -> bool {
    let Ok(episode) = u16::try_from(hit.unit.unit) else {
        return false;
    };
    let work = hit.pin.work_id;
    Target::from_identity(
        state,
        format!("work:{work}"),
        MediaKind::Anime,
        None,
        episode,
        Some(work),
    )
    .await
    .is_some_and(|target| target.matches_learned_file(&hit.file))
}

/// A show unit has one owner. The reverse mapping must also be unique so
/// two disjoint provider ranges cannot both claim the same local episode.
fn unambiguous_spans(spans: &[AliasSpan], work: i64, links: &[velvet_proto::EntityAlias]) -> bool {
    let overlaps = |a: &AliasSpan, b: &AliasSpan| {
        a.season.unwrap_or(1) == b.season.unwrap_or(1)
            && a.ep_start.unwrap_or(1) <= b.ep_end.unwrap_or(u32::MAX)
            && b.ep_start.unwrap_or(1) <= a.ep_end.unwrap_or(u32::MAX)
    };
    let local = |span: &AliasSpan| {
        let first = span.work_ep_start.unwrap_or(1);
        let start = span.ep_start.unwrap_or(1);
        let end = span.ep_end.unwrap_or(u32::MAX);
        let last = first.saturating_add(end.checked_sub(start)?);
        (start > 0 && first > 0 && span.season != Some(0)).then_some(first..=last)
    };
    for (i, span) in spans.iter().enumerate() {
        let Some(range) = local(span) else {
            return false;
        };
        for other in &spans[..i] {
            let Some(rhs) = local(other) else {
                return false;
            };
            if overlaps(span, other) || range.contains(rhs.start()) || rhs.contains(range.start()) {
                return false;
            }
        }
    }
    !links.iter().any(|a| {
        a.state == AliasState::Confirmed
            && a.work_id != work
            && (spans.is_empty()
                || a.span
                    .is_some_and(|other| spans.iter().any(|span| overlaps(span, &other))))
    })
}
