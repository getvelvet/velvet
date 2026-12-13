//! Establish the actual target before allowing a source check. A run ending
//! at the most recently aired episode does not establish a season finale.
use crate::{BrainState, series};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use velvet_proto::{
    AliasState, EntityKind, MediaKind, StreamResolveRequest, UnitKind, WorkDomain, WorkStatus,
    radar::{Mode, Request},
};

const MAX_UNITS: u16 = 200;
type Progress = BTreeMap<(u16, u16), (DateTime<Utc>, bool)>;
pub(super) struct Target {
    pub stream: StreamResolveRequest,
    pub units: Vec<u16>,
}

/// Copy watches one specific unit. Freeze the first unwatched unit when
/// monitoring begins, so a missing episode can never be skipped by a scan.
pub(super) async fn select_unit(state: &BrainState, request: &mut Request) {
    if request.kind == MediaKind::Movie
        || (request.season.is_some() && (request.mode == Mode::Season || request.episode.is_some()))
    {
        return;
    }
    let progress = state.db.title_watch_progress(&request.media_id);
    let mut season = *request.season.get_or_insert_with(|| {
        if velvet_db::is_native_media_id(&request.media_id) {
            return 1;
        }
        progress
            .iter()
            .filter(|p| p.season.is_some_and(|s| s > 0))
            .max_by_key(|p| p.last_played)
            .and_then(|p| p.season)
            .unwrap_or(1)
    });
    if request.mode != Mode::Copy || request.episode.is_some() {
        return;
    }
    // The same unit may have history under more than one spelling. A newer
    // partial play must not be skipped because of an older completed row.
    let mut watched = Progress::new();
    for mut row in progress {
        if let Some(ep) = row.episode {
            state.db.normalize_watched(&mut row, Some(request.kind));
            record(
                &mut watched,
                row.season.unwrap_or(1),
                ep,
                row.last_played,
                row.watched,
            );
        }
    }
    if velvet_db::is_native_media_id(&request.media_id) {
        add_native_progress(state, request, &mut watched).await;
    }
    let show_id = velvet_db::parse_tmdb_media_id(&request.media_id);
    loop {
        request.season = Some(season);
        request.episode =
            (1..=u16::MAX).find(|n| !matches!(watched.get(&(season, *n)), Some((_, true))));
        let (Some(id), Some(ep)) = (show_id, request.episode) else {
            break;
        };
        // Enrollment reads the local schedule only. A rolling count is not
        // a finale, and a finale alone does not announce another season.
        if ep == 1 {
            break;
        }
        let Some((count, dates)) = series::cached_season_dates(state, id, season).await else {
            break;
        };
        if count == 0 || count.checked_add(1) != Some(ep) {
            break;
        }
        let Some(show) = cached_json(state, &format!("tmdb:tv:{id}")).await else {
            break;
        };
        let Some(next) = announced_after(&show, season) else {
            break;
        };
        let Some(page) = cached_json(state, &format!("tmdb:tv:{id}:s:{season}")).await else {
            break;
        };
        if !closed(&show, &page, season, count, &dates, Utc::now().date_naive()) {
            break;
        }
        season = next;
    }
}

fn record(rows: &mut Progress, season: u16, ep: u16, at: DateTime<Utc>, watched: bool) {
    if rows.get(&(season, ep)).is_none_or(|row| row.0 <= at) {
        rows.insert((season, ep), (at, watched));
    }
}

/// Match work detail's receipt and crosswalk overlay, without looking up
/// other cours or fetching metadata on the enrollment path.
async fn add_native_progress(state: &BrainState, request: &Request, progress: &mut Progress) {
    let work = if let Some(id) = crate::parse_work_id(&request.media_id) {
        id
    } else if let Some(al) = crate::parse_anilist_id(&request.media_id)
        && let Ok(velvet_db::Resolution::Resolved(r)) = state
            .db
            .resolve_work("anilist", "anime", &al.to_string(), None)
            .await
        && r.alias.state == AliasState::Confirmed
    {
        r.work_id
    } else {
        return;
    };
    if request.work_id.is_some_and(|id| id != work) {
        return;
    }
    if let Ok(mut overlay) = state.db.legacy_overlay(&[work]).await
        && let Some(rows) = overlay.remove(&work)
    {
        for row in rows.into_values() {
            if let Some(ep) = row.episode {
                record(progress, 1, ep, row.last_played, row.watched);
            }
        }
    }
    let Ok(receipts) = state
        .db
        .watch_receipts_for_work(&velvet_db::viewer::current(), work)
        .await
    else {
        return;
    };
    for row in receipts {
        if row.unit_kind != UnitKind::Episode || row.season.is_some_and(|sn| sn != 1) {
            continue;
        }
        let (Some(first), Some(last)) = (row.unit_start, row.unit_end) else {
            continue;
        };
        for unit in first..=last.min(u32::from(u16::MAX)) {
            record(progress, 1, unit as u16, row.last_played, row.watched);
        }
    }
}

async fn cached_json(state: &BrainState, key: &str) -> Option<Value> {
    serde_json::from_str(&state.db.kv_get(key).await.ok()??).ok()
}

fn announced_after(show: &Value, season: u16) -> Option<u16> {
    let next = season.checked_add(1)?;
    let matches = |entry: &Value| entry["season_number"].as_u64() == Some(u64::from(next));
    let upcoming = &show["next_episode_to_air"];
    let announced = matches(upcoming) && upcoming["episode_number"].as_u64().is_some_and(|n| n > 0)
        || show["seasons"].as_array().is_some_and(|seasons| {
            seasons.iter().any(|entry| {
                matches(entry)
                    && (entry["episode_count"].as_u64().is_some_and(|n| n > 0)
                        || entry["air_date"].as_str().and_then(date).is_some())
            })
        });
    announced.then_some(next)
}

fn date(raw: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()
}

fn closed(
    show: &Value,
    page: &Value,
    season: u16,
    count: u16,
    dates: &[(u16, Option<NaiveDate>)],
    today: NaiveDate,
) -> bool {
    if !(1..=MAX_UNITS).contains(&count)
        || usize::from(count) != dates.len()
        || page["season_number"]
            .as_u64()
            .is_some_and(|n| n != u64::from(season))
    {
        return false;
    }
    let mut units = BTreeSet::new();
    if dates
        .iter()
        .any(|(n, air)| *n == 0 || *n > count || !units.insert(*n) || air.is_none_or(|d| d > today))
    {
        return false;
    }
    // A schedule can be published week by week. Require independent closure
    // evidence even when today's count equals the number of rows.
    let this = |v: &Value| v["season_number"].as_u64() == Some(u64::from(season));
    let next = &show["next_episode_to_air"];
    let last = &show["last_episode_to_air"];
    if this(next)
        || this(last)
            && (last["episode_number"]
                .as_u64()
                .is_some_and(|n| n != u64::from(count))
                || last["air_date"]
                    .as_str()
                    .and_then(date)
                    .is_some_and(|d| d > today))
    {
        return false;
    }
    let finale = |ep: &Value| {
        ep["episode_number"].as_u64() == Some(u64::from(count))
            && ep["episode_type"].as_str() == Some("finale")
    };
    (show["status"].as_str() == Some("Ended")
        && show["in_production"].as_bool() != Some(true)
        && next.is_null())
        || (this(last) && finale(last))
        || page["episodes"]
            .as_array()
            .is_some_and(|eps| eps.iter().any(finale))
        || show["seasons"].as_array().is_some_and(|seasons| {
            seasons.iter().any(|s| {
                s["season_number"]
                    .as_u64()
                    .is_some_and(|n| n > u64::from(season))
                    && s["air_date"]
                        .as_str()
                        .and_then(date)
                        .is_some_and(|d| d <= today)
            })
        })
}

const WAIT_DATE: &str = "Waiting for a release date";
const WAIT_SEASON: &str = "Waiting for the season to finish";
const WAIT_SCHEDULE: &str = "Waiting for a complete episode schedule";
const WAIT_COUR: &str = "Waiting for the cour to finish";

pub(super) async fn target(state: &Arc<BrainState>, req: &Request) -> Result<Target, &'static str> {
    resolve_target(state, req, false).await
}

/// An inventory change or room registration may need a fresh verdict
/// while a provider retry is still hours away. Never fetch metadata here.
pub(super) async fn cached_target(
    state: &Arc<BrainState>,
    req: &Request,
) -> Result<Target, &'static str> {
    resolve_target(state, req, true).await
}

/// Follow the same schedule for a work and its AniList card. Hydration may
/// return an old work after a failed refresh, so verify the confirmed owner
/// again before consulting its status or freshness stamp.
async fn native_identity(
    state: &BrainState,
    req: &Request,
    local_only: bool,
) -> Option<(i64, Option<u64>)> {
    let work = crate::parse_work_id(&req.media_id);
    let al = if let Some(id) = work {
        if req.work_id.is_some_and(|expected| expected != id) {
            return None;
        }
        let aliases = state.db.scrape_aliases_for_work(id).await.ok()??;
        let mut ids = aliases.iter().filter(|a| {
            a.namespace == "anilist" && a.entity_kind == "anime" && a.state == AliasState::Confirmed
        });
        let Some(first) = ids.next() else {
            return Some((id, None));
        };
        if ids.any(|a| a.external_id != first.external_id) {
            return None;
        }
        first.external_id.parse::<u64>().ok().filter(|&n| n > 0)?
    } else {
        crate::parse_anilist_id(&req.media_id)?
    };
    if !local_only {
        crate::anime::hydrate_anilist_work_for(state, al, true).await?;
    }
    let velvet_db::Resolution::Resolved(link) = state
        .db
        .scrape_resolve_work("anilist", "anime", &al.to_string(), None)
        .await
        .ok()??
    else {
        return None;
    };
    (link.alias.state == AliasState::Confirmed
        && work
            .or(req.work_id)
            .is_none_or(|expected| expected == link.work_id))
    .then_some((link.work_id, Some(al)))
}

async fn resolve_target(
    state: &Arc<BrainState>,
    req: &Request,
    local_only: bool,
) -> Result<Target, &'static str> {
    let today = Utc::now().date_naive();
    let item = state
        .db
        .get_catalog_item(&req.media_id)
        .await
        .map_err(|_| WAIT_DATE)?;
    let native = velvet_db::is_native_media_id(&req.media_id);
    let mut ids = item.as_ref().map(|i| i.ids.clone()).unwrap_or_default();
    if !native {
        ids.tmdb = ids
            .tmdb
            .or_else(|| velvet_db::parse_tmdb_media_id(&req.media_id));
    }
    let mut stream = StreamResolveRequest {
        media_id: req.media_id.clone(),
        ids,
        kind: req.kind,
        title: item
            .as_ref()
            .map(|i| i.title.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| req.title.clone()),
        year: item.as_ref().and_then(|i| i.year),
        season: req.season,
        episode: req.episode,
        device_id: None,
        preferred_audio_lang: None,
        preferred_subtitle_lang: None,
        original_language: item.as_ref().and_then(|i| i.original_language.clone()),
        work_id: req.work_id,
        unit: None,
        audio_mode: None,
        screen: None,
    };
    if req.kind == MediaKind::Movie {
        if native {
            req.work_id.ok_or(WAIT_DATE)?;
            let (id, _) = native_identity(state, req, local_only)
                .await
                .ok_or(WAIT_DATE)?;
            let work = state
                .db
                .get_work(id)
                .await
                .map_err(|_| WAIT_DATE)?
                .ok_or(WAIT_DATE)?;
            if work.entity_kind != EntityKind::Movie
                || !work.domain.is_core()
                || work.status == Some(WorkStatus::Upcoming)
            {
                return Err(WAIT_DATE);
            }
            stream.year = work.year.or(stream.year);
            stream.original_language = stream.original_language.or(work.original_lang);
            stream.title = work.canonical_title;
        }
        let premiere = item.as_ref().and_then(|i| date(i.premiered.as_deref()?));
        if premiere.is_some_and(|d| d > today)
            || (premiere.is_none() && stream.year.is_some_and(|y| i32::from(y) > today.year()))
        {
            return Err("Waiting for the movie to be released");
        }
        return Ok(Target {
            stream,
            units: vec![0],
        });
    }
    let season = req.season.ok_or(WAIT_SCHEDULE)?;
    let ep = if req.mode == Mode::Copy {
        req.episode.ok_or(WAIT_SCHEDULE)?
    } else {
        1
    };
    stream.episode = Some(ep);
    if native {
        if req.kind != MediaKind::Anime || season != 1 || ep == 0 {
            return Err(WAIT_SCHEDULE);
        }
        let (id, anilist) = native_identity(state, req, local_only)
            .await
            .ok_or(WAIT_SCHEDULE)?;
        let work = state
            .db
            .get_work(id)
            .await
            .ok()
            .flatten()
            .ok_or(WAIT_SCHEDULE)?;
        if work.domain != WorkDomain::Anime
            || !crate::anime_crosswalk::is_episodic(work.entity_kind)
        {
            return Err(WAIT_SCHEDULE);
        }
        let now = Utc::now();
        // AniList hydration can return an old work when the refresh failed.
        // A successful lookup may refresh the stamp without changing a row.
        if !velvet_db::is_fresh(work.updated_at, now, series::UP_NEXT_REFRESH_SECS)
            && (work.status == Some(WorkStatus::Releasing) || anilist.is_some())
        {
            let al = anilist.ok_or(WAIT_SCHEDULE)?;
            let (_, stamp) = state
                .db
                .kv_get_with_updated_at(&format!("anime:work_hydrated:{al}"))
                .await
                .ok()
                .flatten()
                .ok_or(WAIT_SCHEDULE)?;
            if !velvet_db::is_fresh(stamp, now, series::UP_NEXT_REFRESH_SECS) {
                return Err(WAIT_SCHEDULE);
            }
        }
        let schedule = state
            .db
            .work_schedule(id)
            .await
            .map_err(|_| WAIT_SCHEDULE)?;
        let future = schedule
            .and_then(|s| s.next_airing_at)
            .is_some_and(|t| t > now.timestamp());
        if work.status == Some(WorkStatus::Finished) && future {
            return Err(WAIT_SCHEDULE);
        }
        stream.work_id = Some(id);
        stream.unit = Some(u32::from(ep));
        stream.original_language = work.original_lang;
        stream.title = work.canonical_title;
        let count = work.episode_count.unwrap_or(0);
        let units = match req.mode {
            Mode::Season
                if work.status == Some(WorkStatus::Finished)
                    && (1..=u32::from(MAX_UNITS)).contains(&count) =>
            {
                (1..=count as u16).collect()
            }
            Mode::Season => return Err(WAIT_COUR),
            Mode::Copy => {
                let aired = match work.status {
                    Some(WorkStatus::Finished) => u32::from(ep) <= count,
                    Some(WorkStatus::Releasing) => {
                        future
                            && schedule.and_then(|s| s.next_episode).is_some_and(|n| {
                                n > u32::from(ep)
                                    && work.episode_count.is_none_or(|total| n <= total)
                            })
                    }
                    _ => false,
                };
                if !aired {
                    return Err("Waiting for this episode to air");
                }
                vec![ep]
            }
        };
        return Ok(Target { stream, units });
    }
    let show_id = stream.ids.tmdb.ok_or(WAIT_SCHEDULE)?;
    let show = if local_only {
        cached_json(state, &format!("tmdb:tv:{show_id}"))
            .await
            .ok_or(WAIT_SCHEDULE)?
    } else {
        let raw = series::tmdb_show_raw(state, show_id)
            .await
            .map_err(|_| WAIT_SCHEDULE)?;
        serde_json::from_str(&raw).map_err(|_| WAIT_SCHEDULE)?
    };
    if stream.original_language.is_none() {
        stream.original_language = show["original_language"].as_str().map(str::to_owned)
    }
    // At most one season page. Never fetch individual episodes.
    if !local_only {
        series::load_season_detail(state, show_id, season)
            .await
            .map_err(|_| WAIT_SCHEDULE)?;
    }
    let (count, dates) = series::cached_season_dates(state, show_id, season)
        .await
        .ok_or(WAIT_SCHEDULE)?;
    // The interactive metadata helpers can serve stale data on an outage.
    // cached_season_dates reports zero for a missing or stale show summary.
    if count == 0 {
        return Err(WAIT_SCHEDULE);
    }
    let units = match req.mode {
        Mode::Copy => {
            let mut matches = dates.iter().filter(|(n, _)| *n == ep);
            let (_, day) = matches.next().ok_or(WAIT_DATE)?;
            if matches.next().is_some() {
                return Err(WAIT_SCHEDULE);
            }
            if day.is_none_or(|d| d > today) {
                return Err("Waiting for this episode to air");
            }
            vec![ep]
        }
        Mode::Season => {
            let page = cached_json(state, &format!("tmdb:tv:{show_id}:s:{season}"))
                .await
                .ok_or(WAIT_SCHEDULE)?;
            if !closed(&show, &page, season, count, &dates, today) {
                return Err(WAIT_SEASON);
            }
            (1..=count).collect()
        }
    };
    Ok(Target { stream, units })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use velvet_proto::{WatchProgress, WorkRecord, lenses::WorkSchedule};

    async fn fixture() -> (tempfile::TempDir, Arc<BrainState>) {
        let dir = tempfile::tempdir().unwrap();
        let state = BrainState::new(
            crate::config::BrainConfig {
                data_dir: dir.path().join("data"),
                plugins_dir: dir.path().join("plugins"),
                secrets_path: dir.path().join("unused"),
                tmdb_api_base: Some("http://127.0.0.1:9".into()),
                ..Default::default()
            },
            Default::default(),
        )
        .await
        .unwrap();
        (dir, Arc::new(state))
    }

    fn copy() -> Request {
        Request {
            media_id: "series:91".into(),
            title: "Signal".into(),
            kind: MediaKind::Series,
            work_id: None,
            mode: Mode::Copy,
            season: Some(1),
            episode: None,
        }
    }

    async fn upcoming_film(state: &BrainState) -> Request {
        let mut film = WorkRecord::new(EntityKind::Movie, WorkDomain::Anime, "Signal");
        film.status = Some(WorkStatus::Upcoming);
        let id = state.db.create_work(&film).await.unwrap();
        state
            .db
            .upsert_alias(&velvet_proto::EntityAlias::new(
                "anilist", "anime", "70001", id,
            ))
            .await
            .unwrap();
        Request {
            media_id: "al:70001".into(),
            kind: MediaKind::Movie,
            work_id: Some(id),
            season: None,
            ..copy()
        }
    }

    #[tokio::test]
    async fn stale_native_movie_cannot_follow_a_different_work_or_assume_release() {
        let (_dir, state) = fixture().await;
        let mut request = upcoming_film(&state).await;
        assert_eq!(target(&state, &request).await.err(), Some(WAIT_DATE));
        let mut released = WorkRecord::new(EntityKind::Movie, WorkDomain::Anime, "Other");
        released.status = Some(WorkStatus::Finished);
        let other = state.db.create_work(&released).await.unwrap();
        request.work_id = Some(other);
        assert_eq!(target(&state, &request).await.err(), Some(WAIT_DATE));
        request.media_id = format!("work:{other}");
        assert_eq!(target(&state, &request).await.unwrap().units, [0]);
    }

    mod plugin_components {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../testdata/plugin_components.rs"
        ));
    }

    async fn released_fixture(
        format: &'static str,
        episodes: u32,
    ) -> Option<(tempfile::TempDir, Arc<BrainState>)> {
        use velvet_plugins::{HttpTransport, OutboundRequest, OutboundResponse};

        struct Released {
            format: &'static str,
            episodes: u32,
        }
        impl HttpTransport for Released {
            fn send(
                &self,
                req: OutboundRequest,
            ) -> futures::future::BoxFuture<'static, Result<OutboundResponse, String>> {
                assert_eq!(req.url.host_str(), Some("graphql.anilist.co"));
                let data = json!({"data":{"Media":{
                    "id":70001, "format":self.format, "status":"FINISHED", "type":"ANIME",
                    "title":{"english":"Signal","romaji":"Signal","native":"Signal"},
                    "isAdult":false, "episodes":self.episodes, "duration":90, "startDate":{"year":2020},
                    "genres":[], "tags":[], "synonyms":[], "relations":{"edges":[]},
                    "studios":{"edges":[],"nodes":[]}, "staff":{"edges":[]}
                }}});
                Box::pin(async move {
                    Ok(OutboundResponse {
                        status: 200,
                        headers: vec![("content-type".into(), "application/json".into())],
                        body: serde_json::to_vec(&data).unwrap(),
                    })
                })
            }
        }

        let component = plugin_components::component("dist", "anilist")?;
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::BrainConfig {
            data_dir: dir.path().join("data"),
            plugins_dir: dir.path().join("plugins"),
            secrets_path: dir.path().join("unused"),
            ..Default::default()
        };
        std::fs::create_dir(&config.plugins_dir).unwrap();
        std::fs::copy(component, config.plugins_dir.join("anilist.component.wasm")).unwrap();
        let state = Arc::new(
            BrainState::new_with_plugin_transport(
                config,
                Default::default(),
                Arc::new(Released { format, episodes }),
            )
            .await
            .unwrap(),
        );
        Some((dir, state))
    }

    #[tokio::test]
    async fn native_movie_refreshes_upcoming_anilist_status_before_the_release_check() {
        let Some((_dir, state)) = released_fixture("MOVIE", 1).await else {
            return;
        };
        let mut request = upcoming_film(&state).await;
        request.media_id = format!("work:{}", request.work_id.unwrap());
        assert_eq!(cached_target(&state, &request).await.err(), Some(WAIT_DATE));
        let released = target(&state, &request).await.unwrap();
        assert_eq!(released.units, [0]);
        assert_eq!(released.stream.year, Some(2020));
        request.media_id = "al:70001".into();
        assert_eq!(target(&state, &request).await.unwrap().units, [0]);
        assert_eq!(cached_target(&state, &request).await.unwrap().units, [0]);
    }

    #[tokio::test]
    async fn only_a_full_check_refreshes_a_releasing_work_through_its_anilist_alias() {
        let Some((_dir, state)) = released_fixture("ONA", 3).await else {
            return;
        };
        let mut work = WorkRecord::new(EntityKind::Ona, WorkDomain::Anime, "Signal");
        work.status = Some(WorkStatus::Releasing);
        work.episode_count = Some(3);
        let id = state.db.create_work(&work).await.unwrap();
        state
            .db
            .upsert_alias(&velvet_proto::EntityAlias::new(
                "anilist", "anime", "70001", id,
            ))
            .await
            .unwrap();
        let mut req = Request {
            media_id: format!("work:{id}"),
            kind: MediaKind::Anime,
            mode: Mode::Season,
            work_id: Some(id),
            ..copy()
        };
        assert_eq!(cached_target(&state, &req).await.err(), Some(WAIT_COUR));
        assert_eq!(target(&state, &req).await.unwrap().units, [1, 2, 3]);
        req.media_id = "al:70001".into();
        assert_eq!(cached_target(&state, &req).await.unwrap().units, [1, 2, 3]);
    }

    #[tokio::test]
    async fn native_episodic_aliases_share_the_same_closed_run_and_local_evidence() {
        let (_dir, state) = fixture().await;
        for (n, kind) in [
            EntityKind::Ona,
            EntityKind::Short,
            EntityKind::Cour,
            EntityKind::Series,
        ]
        .into_iter()
        .enumerate()
        {
            let mut work = WorkRecord::new(kind, WorkDomain::Anime, "Signal");
            work.status = Some(WorkStatus::Finished);
            work.episode_count = Some(3);
            let id = state.db.create_work(&work).await.unwrap();
            let al = 70001 + n;
            let mut alias = velvet_proto::EntityAlias::new("anilist", "anime", al.to_string(), id);
            state.db.upsert_alias(&alias).await.unwrap();
            for media_id in [
                format!("work:{id}"),
                format!("al:{al}"),
                format!("anilist:{al}"),
            ] {
                let mut req = Request {
                    media_id,
                    kind: MediaKind::Anime,
                    mode: Mode::Season,
                    work_id: Some(id),
                    ..copy()
                };
                let closed = cached_target(&state, &req).await.unwrap();
                assert_eq!(closed.stream.work_id, Some(id));
                assert_eq!(closed.units, [1, 2, 3]);
                crate::season::radar::observe_local(
                    &state,
                    &closed.stream,
                    &closed.units,
                    req.mode,
                )
                .await
                .unwrap();
                req.mode = Mode::Copy;
                req.episode = Some(2);
                assert_eq!(cached_target(&state, &req).await.unwrap().units, [2]);
                req.episode = Some(4);
                assert!(cached_target(&state, &req).await.is_err());
                req.episode = Some(2);
                req.work_id = Some(id + 1);
                assert_eq!(cached_target(&state, &req).await.err(), Some(WAIT_SCHEDULE));
            }
            let other = state.db.create_work(&work).await.unwrap();
            alias.work_id = other;
            state.db.upsert_alias(&alias).await.unwrap();
            let req = Request {
                media_id: format!("work:{id}"),
                kind: MediaKind::Anime,
                mode: Mode::Season,
                work_id: Some(id),
                ..copy()
            };
            assert_eq!(cached_target(&state, &req).await.err(), Some(WAIT_SCHEDULE));
        }
    }

    #[tokio::test]
    async fn rolling_count_does_not_skip_a_run_or_invent_a_season() {
        let (_dir, state) = fixture().await;
        let show_key = "tmdb:tv:91";
        let page_key = "tmdb:tv:91:s:1";
        let mut show = json!({
            "id":91, "status":"Returning Series", "in_production":true,
            "seasons":[{"season_number":1,"episode_count":2},{"season_number":2,"episode_count":0,"air_date":null}],
            "next_episode_to_air":{"season_number":1,"episode_number":3,"air_date":"2099-01-01"}
        });
        let mut page = json!({"season_number":1, "episodes":[
            {"season_number":1,"episode_number":1,"air_date":"2021-01-01","episode_type":"standard"},
            {"season_number":1,"episode_number":2,"air_date":"2021-01-08","episode_type":"standard"}
        ]});
        for (season, episode) in [(1, 1), (1, 2), (2, 1)] {
            state
                .db
                .upsert_watch_progress(&WatchProgress {
                    media_id: "tv:91".into(),
                    kind: MediaKind::Series,
                    title: "Signal".into(),
                    season: Some(season),
                    episode: Some(episode),
                    position_secs: 1200.0,
                    duration_secs: Some(1200.0),
                    percent: 100.0,
                    watched: true,
                    last_played: Utc::now(),
                })
                .await
                .unwrap();
        }
        state.db.kv_set(show_key, &show.to_string()).await.unwrap();
        state.db.kv_set(page_key, &page.to_string()).await.unwrap();
        let mut frozen = copy();
        select_unit(&state, &mut frozen).await;
        assert_eq!((frozen.season, frozen.episode), (Some(1), Some(3)));
        let whole = Request {
            mode: Mode::Season,
            ..copy()
        };
        assert_eq!(target(&state, &whole).await.err(), Some(WAIT_SEASON));

        show["next_episode_to_air"] = Value::Null;
        state.db.kv_set(show_key, &show.to_string()).await.unwrap();
        assert_eq!(target(&state, &whole).await.err(), Some(WAIT_SEASON));
        page["episodes"][1]["episode_type"] = json!("finale");
        state.db.kv_set(page_key, &page.to_string()).await.unwrap();
        assert_eq!(target(&state, &whole).await.unwrap().units, vec![1, 2]);
        assert_eq!(
            cached_target(&state, &whole).await.unwrap().units,
            vec![1, 2]
        );
        let mut unannounced = copy();
        select_unit(&state, &mut unannounced).await;
        assert_eq!(unannounced.season, Some(1));

        show["seasons"][1] = json!({"season_number":2,"episode_count":5,"air_date":"2099-01-01"});
        state.db.kv_set(show_key, &show.to_string()).await.unwrap();
        let mut next = copy();
        select_unit(&state, &mut next).await;
        assert_eq!((next.season, next.episode), (Some(2), Some(2)));
        // A later schedule or progress update cannot move an enrolled target.
        select_unit(&state, &mut frozen).await;
        assert_eq!((frozen.season, frozen.episode), (Some(1), Some(3)));
        let mut explicit = Request {
            episode: Some(1),
            ..copy()
        };
        select_unit(&state, &mut explicit).await;
        assert_eq!((explicit.season, explicit.episode), (Some(1), Some(1)));
    }

    #[tokio::test]
    async fn native_target_uses_receipts_and_needs_a_current_airing_boundary() {
        let (_dir, state) = fixture().await;
        let mut work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Signal");
        work.status = Some(WorkStatus::Releasing);
        work.episode_count = Some(4);
        let id = state.db.create_work(&work).await.unwrap();
        let receipt = serde_json::from_value(json!({
            "work_id":id, "unit_kind":"episode", "unit_start":1, "unit_end":2,
            "position_secs":2400.0, "duration_secs":2400.0, "percent":100.0, "watched":true,
            "last_played":Utc::now()
        }))
        .unwrap();
        state.db.upsert_watch_receipt(&receipt).await.unwrap();
        let mut req = Request {
            media_id: format!("work:{id}"),
            kind: MediaKind::Anime,
            work_id: Some(id),
            ..copy()
        };
        select_unit(&state, &mut req).await;
        assert_eq!((req.season, req.episode), (Some(1), Some(3)));
        let now = Utc::now().timestamp();
        for (next, at, ready) in [
            (4, None, false),
            (4, Some(now - 60), false),
            (5, Some(now + 3600), false),
            (4, Some(now + 3600), true),
        ] {
            state
                .db
                .upsert_work_schedules(&[WorkSchedule {
                    work_id: id,
                    season: None,
                    season_year: None,
                    next_episode: Some(next),
                    next_airing_at: at,
                }])
                .await
                .unwrap();
            assert_eq!(target(&state, &req).await.is_ok(), ready);
        }
        let run = Request {
            mode: Mode::Season,
            episode: None,
            ..req
        };
        assert_eq!(target(&state, &run).await.err(), Some(WAIT_COUR));
        work.work_id = id;
        work.status = Some(WorkStatus::Finished);
        state.db.update_work(&work).await.unwrap();
        assert_eq!(target(&state, &run).await.err(), Some(WAIT_SCHEDULE));
    }

    #[test]
    fn airing_to_date_is_not_a_finished_season() {
        let today = date("2026-02-02").unwrap();
        let show = json!({"status":"Returning Series"});
        let dates = [(1, Some(today)), (2, Some(today))];
        assert!(!closed(&show, &Value::Null, 1, 2, &dates, today));
        let finale = json!({"episodes":[{"episode_number":2,"episode_type":"finale"}]});
        assert!(closed(&show, &finale, 1, 2, &dates, today));
        let continuing = json!({"next_episode_to_air":{"season_number":1,"episode_number":3}});
        assert!(!closed(&continuing, &finale, 1, 2, &dates, today));
        let stale = json!({"status":"Ended","in_production":true});
        assert!(!closed(&stale, &Value::Null, 1, 2, &dates, today));
        let behind =
            json!({"status":"Ended","last_episode_to_air":{"season_number":1,"episode_number":3}});
        assert!(!closed(&behind, &finale, 1, 2, &dates, today));
        for bad in [
            [dates[0], (2, None)],
            [dates[0], dates[0]],
            [dates[0], (2, today.succ_opt())],
        ] {
            assert!(!closed(&show, &finale, 1, 2, &bad, today));
        }
        assert!(!closed(&show, &finale, 1, 3, &dates, today));
    }
}
