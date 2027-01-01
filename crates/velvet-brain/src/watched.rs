//! `POST /api/v1/watched`: mark or unmark a movie, one episode (or anime
//! unit) or a whole season / cour as watched without playing it.
//!
//! * Mark writes household progress rows at 100% (`watched: true`) through
//!   the normal batch upsert, so the receipt projection (work-native views)
//!   follows, a newer write lands past any history tombstone, and a newer
//!   fenced receipt is never overwritten.
//! * Unmark deletes the rows outright (no tombstone, no undo snapshot): the
//!   title leaves Continue Watching / History / walls immediately and a later
//!   play or mark writes normally.
//! * A season mark takes the caller's explicit episode list, or resolves the
//!   aired episodes on the brain: the season as it is listed (TMDb's, with the
//!   household's own episodes) for `series:` / `anime:` /
//!   `tv:` ids, an anime work's aired units for `al:` / `work:` ids (or any id
//!   carrying `work_id`). A season unmark without a list clears every stored
//!   row of that season.
//! * Changes go to the viewer's TVs and connected phones as `watch_progress`.
//!   Unmarking a whole title also sends `history_removed`
//!   so a TV drops its local Continue Watching copy.

use std::sync::Arc;

use chrono::Utc;
use serde_json::json;
use velvet_db::viewer;
use velvet_proto::works::{EntityKind, WorkStatus};
use velvet_proto::{
    MarkWatchedRequest, MarkWatchedResponse, MediaKind, WatchProgress, WatchedScope,
};

use crate::BrainState;

/// Longest explicit episode list one request may carry.
pub(crate) const MAX_EPISODES: usize = 5_000;
const MAX_MEDIA_ID: usize = 256;
const MAX_TITLE: usize = 512;

#[derive(Debug)]
pub(crate) enum WatchedError {
    BadRequest(String),
    NotFound(String),
    Upstream(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for WatchedError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal(err)
    }
}

fn bad(message: impl Into<String>) -> WatchedError {
    WatchedError::BadRequest(message.into())
}

type Unit = (Option<u16>, Option<u16>);

pub(crate) async fn mark(
    state: &Arc<BrainState>,
    request: MarkWatchedRequest,
) -> Result<MarkWatchedResponse, WatchedError> {
    if viewer::current() == viewer::GUEST {
        return Err(bad("Guest doesn't save watched status"));
    }
    let mut media_id = request.media_id.trim().to_string();
    if media_id.is_empty() {
        return Err(bad("media_id must not be empty"));
    }
    if media_id.len() > MAX_MEDIA_ID {
        return Err(bad("media_id is too long"));
    }
    crate::local::canonical_id(&mut media_id);
    if let Some(id) = crate::imdb::known_media_id(state, &media_id).await {
        media_id = id;
    }
    if request.episodes.len() > MAX_EPISODES {
        return Err(bad(format!("at most {MAX_EPISODES} episodes per request")));
    }
    let title: String = request.title.trim().chars().take(MAX_TITLE).collect();
    let show = show_tmdb_id(&media_id);
    let resolved_work = work_target(state, &request, &media_id, show.is_some()).await?;
    let units: Vec<Unit> = match request.scope {
        WatchedScope::Title => {
            if request.kind == MediaKind::Series {
                return Err(bad("a series is marked by episode or season"));
            }
            vec![(None, None)]
        }
        WatchedScope::Episode => match (request.season, request.episode) {
            (Some(season), Some(episode)) => vec![(Some(season), Some(episode))],
            _ => return Err(bad("episode scope needs season and episode")),
        },
        WatchedScope::Season => {
            season_units(state, &request, &media_id, show, resolved_work).await?
        }
    };
    let response = if request.watched {
        mark_units(
            state,
            &media_id,
            request.kind,
            &title,
            request.scope,
            resolved_work,
            &units,
        )
        .await?
    } else {
        unmark_units(
            state,
            &media_id,
            request.kind,
            &title,
            request.scope,
            resolved_work,
            &units,
        )
        .await?
    };
    // The linked Jellyfin/Plex account belongs to Everyone.
    // Enqueue as one batch job so a full-season mark never overflows the scrobble queue.
    if !units.is_empty() && viewer::current() == velvet_db::HOUSEHOLD_VIEWER {
        let items = units
            .iter()
            .map(|&(season, episode)| (media_id.clone(), request.kind, season, episode))
            .collect();
        state
            .adapters
            .enqueue_scrobble(crate::adapters::ScrobbleEvent::BatchWatched {
                items,
                watched: request.watched,
            });
    }
    Ok(response)
}

/// The units a season-scoped request covers (in episode order).
async fn season_units(
    state: &Arc<BrainState>,
    request: &MarkWatchedRequest,
    media_id: &str,
    show: Option<u64>,
    work: Option<i64>,
) -> Result<Vec<Unit>, WatchedError> {
    if let Some(first) = request.episodes.first() {
        if request.season.is_none() && request.episodes.iter().any(|e| e.season != first.season) {
            return Err(bad("season scope needs a single season"));
        }
        let mut units: Vec<Unit> = request
            .episodes
            .iter()
            .filter(|e| request.season.is_none_or(|season| e.season == season))
            .map(|e| (Some(e.season), Some(e.episode)))
            .collect();
        units.sort_unstable();
        units.dedup();
        return Ok(units);
    }
    let season = match (request.season, work) {
        (Some(season), _) => season,
        // Work units are numbered within season 1 (see `build_units_slice`).
        (None, Some(_)) => 1,
        (None, None) => return Err(bad("season scope needs episodes, a season or a work_id")),
    };
    if !request.watched {
        // Unmark: every stored row of that season across all confirmed aliases and crosswalks.
        let mut units: Vec<Unit> = state
            .db
            .work_unit_progress_coords(media_id, work)
            .await?
            .into_iter()
            .filter(|&(s, e)| s == Some(season) && e.is_some())
            .collect();
        units.sort_unstable();
        units.dedup();
        return Ok(units);
    }
    let episodes = match (show, work) {
        (Some(tmdb_id), _) => {
            crate::series::aired_season_episodes(state, tmdb_id, season, Utc::now().date_naive())
                .await
                .map_err(|err| {
                    WatchedError::Upstream(format!("season {season} unavailable: {err}"))
                })?
        }
        (None, Some(work_id)) => aired_work_units(state, work_id).await?,
        (None, None) => match (
            velvet_db::local::parse_local_show_id(media_id),
            crate::imdb::parse_media_id(media_id),
        ) {
            (Some(id), _) => {
                let show = crate::series::ShowId::Local(id.to_owned());
                aired_listed_episodes(state, &show, season, true).await?
            }
            (None, Some((_, imdb))) => {
                let show = crate::series::ShowId::Imdb(imdb.to_owned());
                aired_listed_episodes(state, &show, season, false).await?
            }
            (None, None) => return Err(bad("season scope needs episodes or a show/work id")),
        },
    };
    Ok(episodes
        .into_iter()
        .map(|e| (Some(season), Some(e)))
        .collect())
}

/// TMDb show id of a `series:` / `anime:` / `tv:` / `show:` media id.
fn show_tmdb_id(media_id: &str) -> Option<u64> {
    velvet_db::canonical_history_key(media_id)
        .strip_prefix("show:")?
        .parse()
        .ok()
        .filter(|&id| id > 0)
}

/// The anime work whose units a season request covers: an explicit
/// `work_id` (when the id is not a TMDb show), or the work a native `al:` /
/// `work:` id names.
async fn work_target(
    state: &Arc<BrainState>,
    request: &MarkWatchedRequest,
    media_id: &str,
    is_show: bool,
) -> Result<Option<i64>, WatchedError> {
    if is_show || velvet_db::local::parse_local_show_id(media_id).is_some() {
        return Ok(None);
    }
    if let Some(work_id) = request.work_id.filter(|&w| w > 0) {
        return Ok(Some(work_id));
    }
    if crate::parse_work_id(media_id).is_some() || crate::parse_anilist_id(media_id).is_some() {
        return crate::anime::resolve_media_to_work_id(state, media_id)
            .await
            .map(Some)
            .map_err(|err| WatchedError::NotFound(err.to_string()));
    }
    Ok(None)
}

/// Episodes of a season without TMDb that have aired. An undated one counts
/// when the household `owns` it: the file is there.
async fn aired_listed_episodes(
    state: &Arc<BrainState>,
    show: &crate::series::ShowId,
    season: u16,
    owns: bool,
) -> Result<Vec<u16>, WatchedError> {
    let today = Utc::now().date_naive().to_string();
    let listed = crate::series::fetch_show_season(state, show, season, false)
        .await
        .map_err(|err| WatchedError::NotFound(err.to_string()))?;
    // A mixed Cinemeta/local list can contain undated episodes from either source.
    let mut owned = std::collections::HashSet::new();
    if let crate::series::ShowId::Imdb(id) = show
        && let Some(rows) = state.db.local_imdb_episodes(id)
    {
        let profile = state
            .content_profile()
            .await
            .map_err(|_| bad("content profile unavailable"))?;
        for (library, unit) in rows.iter() {
            if unit.season == season && crate::parental::local_library_allowed(&profile, library) {
                owned.insert(unit.episode);
            }
        }
    }
    Ok(listed
        .episodes
        .into_iter()
        .filter(|ep| ep.season == season)
        .filter(|ep| {
            ep.air_date.as_ref().map_or_else(
                || owns || owned.contains(&ep.episode),
                |date| *date <= today,
            )
        })
        .map(|ep| ep.episode)
        .collect())
}

/// Aired units of an anime work (same clamp as the units list).
async fn aired_work_units(state: &BrainState, work_id: i64) -> Result<Vec<u16>, WatchedError> {
    let work = state
        .db
        .get_work(work_id)
        .await?
        .ok_or_else(|| WatchedError::NotFound(format!("work {work_id} not found")))?;
    let single = matches!(work.entity_kind, EntityKind::Movie | EntityKind::Special)
        && work.episode_count.unwrap_or(1) <= 1;
    if single {
        return Ok(vec![1]);
    }
    let schedule = state.db.work_schedule(work_id).await.ok().flatten();
    let aired = if work.status == Some(WorkStatus::Upcoming) {
        Some(0)
    } else if work.status == Some(WorkStatus::Releasing)
        && let Some(next) = schedule
            .as_ref()
            .and_then(|s| s.next_episode)
            .filter(|&n| n >= 1)
    {
        Some(next - 1)
    } else {
        work.episode_count
    };
    let aired = aired.ok_or_else(|| bad("this work's episode count is unknown; send episodes"))?;
    Ok((1..=aired.min(MAX_EPISODES as u32))
        .filter_map(|e| u16::try_from(e).ok())
        .collect())
}

async fn mark_units(
    state: &Arc<BrainState>,
    media_id: &str,
    kind: MediaKind,
    title: &str,
    scope: WatchedScope,
    work_id: Option<i64>,
    units: &[Unit],
) -> Result<MarkWatchedResponse, WatchedError> {
    if units.is_empty() {
        return Ok(MarkWatchedResponse {
            ok: true,
            watched: true,
            updated: 0,
        });
    }
    let now = Utc::now();
    // Always land strictly after any recent history tombstone so a large season
    // mark never backdates its early episodes behind a fresh removal.
    let base = state
        .db
        .history_tombstone(media_id)
        .map_or(now, |t| now.max(t + chrono::Duration::milliseconds(1)));
    let last = units.len() - 1;
    let rows: Vec<WatchProgress> = units
        .iter()
        .enumerate()
        .map(|(idx, &(season, episode))| WatchProgress {
            media_id: media_id.to_string(),
            kind,
            title: title.to_string(),
            season,
            episode,
            position_secs: 1.0,
            duration_secs: Some(1.0),
            percent: 100.0,
            watched: true,
            last_played: base + chrono::Duration::milliseconds(idx as i64),
        })
        .collect();
    let updated = state.db.upsert_watch_progress_batch(&rows).await?;
    let newest = &rows[last];
    if updated > 0 {
        broadcast_progress(state, newest);
        broadcast_watched_changed(
            state,
            media_id,
            kind,
            scope,
            true,
            work_id,
            newest.season,
            newest.episode,
            usize::try_from(updated).unwrap_or(usize::MAX),
        );
        after_write(state, newest).await;
    }
    Ok(MarkWatchedResponse {
        ok: true,
        watched: true,
        updated: usize::try_from(updated).unwrap_or(usize::MAX),
    })
}

async fn unmark_units(
    state: &Arc<BrainState>,
    media_id: &str,
    kind: MediaKind,
    title: &str,
    scope: WatchedScope,
    work_id: Option<i64>,
    units: &[Unit],
) -> Result<MarkWatchedResponse, WatchedError> {
    let deleted = state
        .db
        .delete_watch_progress_units_for_work(media_id, work_id, units)
        .await?;
    if !deleted.is_empty() {
        let representative = deleted
            .iter()
            .max_by_key(|row| (row.season, row.episode))
            .expect("deleted is non-empty");
        let (season, episode) = (representative.season, representative.episode);
        let title = if title.is_empty() {
            representative.title.clone()
        } else {
            title.to_string()
        };
        broadcast_progress(
            state,
            &WatchProgress {
                media_id: media_id.to_string(),
                kind,
                title,
                season,
                episode,
                position_secs: 0.0,
                duration_secs: None,
                percent: 0.0,
                watched: false,
                last_played: Utc::now(),
            },
        );
        broadcast_watched_changed(
            state,
            media_id,
            kind,
            scope,
            false,
            work_id,
            season,
            episode,
            deleted.len(),
        );
        if scope == WatchedScope::Title && state.db.title_watch_progress(media_id).is_empty() {
            state.hub.broadcast_history_removed(media_id);
        }
    }
    Ok(MarkWatchedResponse {
        ok: true,
        watched: false,
        updated: deleted.len(),
    })
}

/// Keep phones in sync as well as TVs showing this viewer.
fn broadcast_progress(state: &BrainState, progress: &WatchProgress) {
    state.hub.send_personal(
        json!({ "type": "watch_progress", "progress": progress }),
        true,
        &viewer::current(),
    );
}

/// Scoped invalidation so other phones and TVs refresh season lists, Up Next,
/// Continue Watching, and Connection Walls when a watched mark/unmark lands.
#[allow(clippy::too_many_arguments)]
fn broadcast_watched_changed(
    state: &BrainState,
    media_id: &str,
    kind: MediaKind,
    scope: WatchedScope,
    watched: bool,
    work_id: Option<i64>,
    season: Option<u16>,
    episode: Option<u16>,
    updated: usize,
) {
    state.hub.send_personal(
        json!({
            "type": "watched_changed",
            "media_id": media_id,
            "kind": kind,
            "scope": scope,
            "watched": watched,
            "work_id": work_id,
            "season": season,
            "episode": episode,
            "updated": updated,
        }),
        true,
        &viewer::current(),
    );
}

/// Same follow-up as a played progress report: keep the show's Up Next
/// ledger current and hydrate metadata for newly watched titles.
async fn after_write(state: &Arc<BrainState>, newest: &WatchProgress) {
    if let Some((tmdb_id, season)) = crate::series::progress_series_season(state, newest)
        && !state.air_ledger_covers(tmdb_id, season)
    {
        crate::series::ensure_air_ledger_from_cache(state, tmdb_id, season).await;
        if !state.air_ledger_covers(tmdb_id, season) && state.has_secret("tmdb") {
            let state = state.clone();
            tokio::spawn(async move {
                crate::series::rebuild_air_ledger(&state, tmdb_id, season).await;
            });
        }
    }
    let id = viewer::current();
    if state.has_secret("tmdb")
        && let Some(job_guard) =
            state.try_begin_job(&velvet_db::profiles::viewer_key(&id, "watched:hydrate"))
    {
        let state = state.clone();
        tokio::spawn(viewer::scope(id, async move {
            let _job_guard = job_guard;
            state.hydrate_continue_watching_metadata().await;
            state.hydrate_history_metadata().await;
        }));
    }
}

impl std::fmt::Display for WatchedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(m) | Self::NotFound(m) | Self::Upstream(m) => f.write_str(m),
            Self::Internal(err) => write!(f, "{err}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;
    use serde_json::Value;
    use tokio::sync::mpsc::Receiver;
    use velvet_proto::works::{WorkDomain, WorkRecord};

    async fn server(
        require_auth: bool,
        tmdb: bool,
    ) -> (String, Arc<BrainState>, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let state = Arc::new(
            BrainState::new(
                crate::config::BrainConfig {
                    bind_addr: "127.0.0.1:0".into(),
                    data_dir: root.path().join("db"),
                    plugins_dir: root.path().join("plugins"),
                    secrets_path: root.path().join("secrets.toml"),
                    tmdb_api_base: Some("http://127.0.0.1:9".into()),
                    require_auth,
                    ..Default::default()
                },
                velvet_plugins::SecretConfig {
                    tmdb_api_key: tmdb.then(|| "tmdbkey".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap(),
        );
        state.initialize().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = state.clone();
        tokio::spawn(async move {
            let _ = crate::http::serve(listener, served).await;
        });
        (format!("http://{addr}"), state, root)
    }

    async fn post(base: &str, body: Value) -> (StatusCode, Value, String) {
        let response = reqwest::Client::new()
            .post(format!("{base}/api/v1/watched"))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let cache = response
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let body = response.json::<Value>().await.unwrap_or(Value::Null);
        (status, body, cache)
    }

    /// Next `watch_progress` broadcast a screen received.
    async fn next_progress(rx: &mut Receiver<String>) -> Value {
        loop {
            let raw = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let event: Value = serde_json::from_str(&raw).unwrap();
            // Connecting also delivers `device_list`; only progress matters here.
            if event["type"] == "watch_progress" {
                return event["progress"].clone();
            }
        }
    }

    fn episodes_of(state: &BrainState, media_id: &str) -> Vec<(Option<u16>, Option<u16>, bool)> {
        let mut rows: Vec<_> = state
            .db
            .title_watch_progress(media_id)
            .into_iter()
            .map(|r| (r.season, r.episode, r.watched))
            .collect();
        rows.sort_unstable();
        rows
    }

    #[tokio::test]
    async fn manual_marks_and_work_units_belong_to_one_viewer() {
        let (_base, state, _root) = server(false, false).await;
        let (_, mut phone) = state.hub.connect().unwrap();
        let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "One Cour");
        cour.episode_count = Some(2);
        cour.status = Some(WorkStatus::Finished);
        let work = state.db.create_work(&cour).await.unwrap();
        let media = format!("work:{work}");
        let request = || {
            serde_json::from_value(json!({
            "media_id": media, "kind": "anime", "watched": true, "scope": "season", "work_id": work
        })).unwrap()
        };
        let viewer_id = "profile:sam";
        viewer::scope(viewer_id.into(), async {
            assert_eq!(mark(&state, request()).await.unwrap().updated, 2);
            let page = crate::anime::fetch_work_units(&state, work, 1, 10)
                .await
                .unwrap();
            assert_eq!(page.units.len(), 2);
            assert!(
                page.units
                    .iter()
                    .all(|u| u.progress.as_ref().is_some_and(|p| p.watched))
            );
        })
        .await;
        for kind in ["watch_progress", "watched_changed"] {
            loop {
                let message = tokio::time::timeout(std::time::Duration::from_secs(2), phone.recv())
                    .await
                    .unwrap()
                    .unwrap();
                let event: Value = serde_json::from_str(&message).unwrap();
                if event["type"] == "device_list" {
                    continue;
                }
                assert_eq!(event["type"], kind);
                assert_eq!(event["viewer_id"], viewer_id);
                break;
            }
        }
        assert!(matches!(
            viewer::scope(viewer::GUEST.into(), mark(&state, request())).await,
            Err(WatchedError::BadRequest(_))
        ));
        assert!(state.db.title_watch_progress(&media).is_empty());
        let page = crate::anime::fetch_work_units(&state, work, 1, 10)
            .await
            .unwrap();
        assert!(page.units.iter().all(|u| u.progress.is_none()));
    }

    #[tokio::test]
    async fn movies_mark_and_unmark_broadcast_to_every_screen_and_leave_no_ghost() {
        let (base, state, _root) = server(false, false).await;
        let (_, mut phone) = state.hub.connect().unwrap();
        let (_, mut tv) = state.hub.connect().unwrap();
        // Half-watched first: it sits in Continue Watching.
        state
            .db
            .upsert_watch_progress(&WatchProgress {
                media_id: "movie:603".into(),
                kind: MediaKind::Movie,
                title: "The Matrix".into(),
                season: None,
                episode: None,
                position_secs: 3000.0,
                duration_secs: Some(8160.0),
                percent: 36.0,
                watched: false,
                last_played: Utc::now() - chrono::Duration::hours(1),
            })
            .await
            .unwrap();

        let (status, body, cache) = post(
            &base,
            json!({ "media_id": " movie:603 ", "kind": "movie", "title": "The Matrix", "watched": true, "scope": "title" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cache, "private, no-store");
        assert_eq!(body, json!({ "ok": true, "watched": true, "updated": 1 }));
        let stored = state
            .db
            .watch_progress("movie:603", None, None)
            .await
            .unwrap()
            .unwrap();
        assert!(stored.watched && stored.percent == 100.0 && stored.duration_secs == Some(1.0));
        for rx in [&mut phone, &mut tv] {
            let progress = next_progress(rx).await;
            assert_eq!(
                (progress["media_id"].as_str(), progress["watched"].as_bool()),
                (Some("movie:603"), Some(true))
            );
        }

        let (status, body, _) = post(
            &base,
            json!({ "media_id": "movie:603", "kind": "movie", "watched": false, "scope": "title" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({ "ok": true, "watched": false, "updated": 1 }));
        assert!(
            state
                .db
                .latest_media_progress("movie:603", MediaKind::Movie)
                .await
                .unwrap()
                .is_none()
        );
        for rx in [&mut phone, &mut tv] {
            let progress = next_progress(rx).await;
            assert_eq!(progress["watched"], false);
            assert_eq!(progress["percent"], 0.0);
            assert_eq!(progress["position_secs"], 0.0);
            assert_eq!(
                progress["title"], "The Matrix",
                "the stored title fills an empty request title"
            );
        }
        // Unmarking again is a harmless no-op; marking again works (no tombstone).
        let (_, body, _) = post(
            &base,
            json!({ "media_id": "movie:603", "kind": "movie", "watched": false, "scope": "title" }),
        )
        .await;
        assert_eq!(body["updated"], 0);
        let (_, body, _) = post(
            &base,
            json!({ "media_id": "movie:603", "kind": "movie", "watched": true, "scope": "title" }),
        )
        .await;
        assert_eq!(body["updated"], 1);
    }

    #[tokio::test]
    async fn single_episodes_mark_and_unmark_without_touching_their_neighbours() {
        let (base, state, _root) = server(false, false).await;
        for episode in [1, 2] {
            let (status, _, _) = post(
                &base,
                json!({ "media_id": "series:1399", "kind": "series", "title": "Show", "watched": true,
                        "scope": "episode", "season": 1, "episode": episode }),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        assert_eq!(
            episodes_of(&state, "series:1399"),
            [(Some(1), Some(1), true), (Some(1), Some(2), true)]
        );
        let (_, body, _) = post(
            &base,
            json!({ "media_id": "anime:1399", "kind": "anime", "watched": false, "scope": "episode", "season": 1, "episode": 1 }),
        )
        .await;
        assert_eq!(
            body["updated"], 1,
            "any alias spelling of the show unmarks its row"
        );
        assert_eq!(
            episodes_of(&state, "series:1399"),
            [(Some(1), Some(2), true)]
        );
        let series = state.db.series_watch_progress(1399).await.unwrap();
        assert_eq!(series.len(), 1);
    }

    #[tokio::test]
    async fn seasons_mark_from_explicit_lists_and_unmark_everything_stored_in_them() {
        let (base, state, _root) = server(false, false).await;
        let (_, mut phone) = state.hub.connect().unwrap();
        let (_, body, _) = post(
            &base,
            json!({ "media_id": "anime:500", "kind": "anime", "title": "Cour", "watched": true, "scope": "season",
                    "episodes": [{"season": 1, "episode": 3}, {"season": 1, "episode": 1}, {"season": 1, "episode": 2}, {"season": 1, "episode": 2}] }),
        )
        .await;
        assert_eq!(body, json!({ "ok": true, "watched": true, "updated": 3 }));
        let progress = next_progress(&mut phone).await;
        assert_eq!(
            progress["episode"], 3,
            "the latest episode is the one broadcast"
        );
        let rows = state.db.title_watch_progress("anime:500");
        let newest = rows.iter().max_by_key(|r| r.last_played).unwrap();
        assert_eq!(
            newest.episode,
            Some(3),
            "timestamps rise with episode order"
        );
        // Another season's row survives a season unmark.
        post(&base, json!({ "media_id": "anime:500", "kind": "anime", "watched": true, "scope": "episode", "season": 2, "episode": 1 })).await;
        let (_, body, _) =
            post(&base, json!({ "media_id": "anime:500", "kind": "anime", "watched": false, "scope": "season", "season": 1 })).await;
        assert_eq!(body["updated"], 3);
        assert_eq!(episodes_of(&state, "anime:500"), [(Some(2), Some(1), true)]);
    }

    #[tokio::test]
    async fn seasons_resolve_aired_tmdb_episodes_on_the_brain() {
        let (base, state, _root) = server(false, true).await;
        let season = json!({ "name": "Season 2", "episodes": [
            { "season_number": 2, "episode_number": 1, "air_date": "2020-01-01" },
            { "season_number": 2, "episode_number": 2, "air_date": "2020-01-08" },
            { "season_number": 2, "episode_number": 3, "air_date": "2999-01-01" },
            { "season_number": 2, "episode_number": 4 }
        ]});
        state
            .db
            .kv_set("tmdb:tv:1399:s:2", &season.to_string())
            .await
            .unwrap();
        let (status, body, _) = post(
            &base,
            json!({ "media_id": "series:1399", "kind": "series", "title": "Show", "watched": true, "scope": "season", "season": 2 }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["updated"], 2, "only aired episodes");
        assert_eq!(
            episodes_of(&state, "series:1399"),
            [(Some(2), Some(1), true), (Some(2), Some(2), true)]
        );
        let (_, body, _) =
            post(&base, json!({ "media_id": "series:1399", "kind": "series", "watched": false, "scope": "season", "season": 2 })).await;
        assert_eq!(body["updated"], 2);
        assert!(episodes_of(&state, "series:1399").is_empty());
        // TMDb unreachable with no cached season: an upstream error, nothing written.
        let (status, _, _) =
            post(&base, json!({ "media_id": "series:1399", "kind": "series", "watched": true, "scope": "season", "season": 3 })).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
    }

    #[tokio::test]
    async fn anime_cours_resolve_their_aired_units_from_the_work() {
        let (base, state, _root) = server(false, false).await;
        let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Cour Two");
        cour.episode_count = Some(12);
        cour.status = Some(WorkStatus::Finished);
        let work_id = state.db.create_work(&cour).await.unwrap();
        let media_id = format!("work:{work_id}");
        // TV shape: just the media id + work id.
        let (status, body, _) = post(
            &base,
            json!({ "media_id": media_id, "kind": "anime", "title": "Cour Two", "watched": true, "scope": "season", "work_id": work_id }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["updated"], 12);
        let units = crate::anime::fetch_work_units(&state, work_id, 1, 100)
            .await
            .unwrap();
        assert_eq!(units.units.len(), 12);
        assert!(
            units
                .units
                .iter()
                .all(|u| u.progress.as_ref().is_some_and(|p| p.watched)),
            "work units read the marks"
        );

        let (_, body, _) =
            post(&base, json!({ "media_id": media_id, "kind": "anime", "watched": false, "scope": "season", "work_id": work_id })).await;
        assert_eq!(body["updated"], 12);
        let units = crate::anime::fetch_work_units(&state, work_id, 1, 100)
            .await
            .unwrap();
        assert!(
            units.units.iter().all(|u| u.progress.is_none()),
            "unmark clears the projection too"
        );

        // A releasing cour stops before its next episode.
        let mut airing = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Airing");
        airing.episode_count = Some(24);
        airing.status = Some(WorkStatus::Upcoming);
        let upcoming = state.db.create_work(&airing).await.unwrap();
        let (_, body, _) = post(
            &base,
            json!({ "media_id": format!("work:{upcoming}"), "kind": "anime", "watched": true, "scope": "season" }),
        )
        .await;
        assert_eq!(body["updated"], 0, "nothing has aired yet");
        let (status, _, _) =
            post(&base, json!({ "media_id": "work:999999", "kind": "anime", "watched": true, "scope": "season" })).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn validation_and_auth_refuse_bad_marks_privately() {
        let (base, state, _root) = server(false, false).await;
        for (body, why) in [
            (
                json!({ "media_id": "  ", "kind": "movie", "watched": true, "scope": "title" }),
                "blank media id",
            ),
            (
                json!({ "media_id": "series:1", "kind": "series", "watched": true, "scope": "episode", "season": 1 }),
                "no episode",
            ),
            (
                json!({ "media_id": "series:1", "kind": "series", "watched": true, "scope": "title" }),
                "series title",
            ),
            (
                json!({ "media_id": "movie:1", "kind": "movie", "watched": true, "scope": "season" }),
                "season without anything",
            ),
            (
                json!({ "media_id": "x".repeat(300), "kind": "movie", "watched": true, "scope": "title" }),
                "long id",
            ),
        ] {
            let (status, _, cache) = post(&base, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
            assert_eq!(cache, "private, no-store", "{why}");
        }
        let (status, _, cache) = post(
            &base,
            json!({ "media_id": "movie:1", "kind": "movie", "watched": true, "scope": "cour" }),
        )
        .await;
        assert!(status.is_client_error());
        assert_eq!(
            cache, "private, no-store",
            "extractor rejections are private too"
        );
        assert!(state.db.title_watch_progress("movie:1").is_empty());

        let (auth_base, auth_state, _auth_root) = server(true, false).await;
        let mark =
            json!({ "media_id": "movie:9", "kind": "movie", "watched": true, "scope": "title" });
        let (status, _, _) = post(&auth_base, mark.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let code = auth_state.pairing_info().pair_code;
        let enrolled: Value = reqwest::Client::new()
            .post(format!("{auth_base}/api/v1/pairing/exchange"))
            .json(&json!({ "code": code, "role": "remote", "device_name": "Phone" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let response = reqwest::Client::new()
            .post(format!("{auth_base}/api/v1/watched"))
            .bearer_auth(enrolled["token"].as_str().unwrap())
            .json(&mark)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            auth_state
                .db
                .watch_progress("movie:9", None, None)
                .await
                .unwrap()
                .is_some_and(|p| p.watched)
        );
    }

    #[tokio::test]
    async fn history_import_prefers_watched_on_ties_across_batches() {
        let (base, state, _root) = server(false, false).await;
        let client = reqwest::Client::new();
        for (i, order) in [[true, false], [false, true]].into_iter().enumerate() {
            for split in [true, false] {
                let id = format!("movie:{}", 1 + i * 2 + usize::from(split));
                let rows = order.map(|watched| {
                    json!({"media_id":id,"kind":"movie","title":"History",
                    "position_secs":if watched {100.0}else{25.0}, "duration_secs":100.0,
                    "percent":if watched {100.0}else{25.0}, "watched":watched,
                    "last_played":"2026-05-22T18:15:00Z"})
                });
                let mut counts = Vec::new();
                for _ in 0..2 {
                    for chunk in rows.chunks(if split { 1 } else { 2 }) {
                        let reply = client
                            .post(format!("{base}/api/v1/progress/batch"))
                            .json(chunk)
                            .send()
                            .await
                            .unwrap()
                            .error_for_status()
                            .unwrap()
                            .json::<Value>()
                            .await
                            .unwrap();
                        counts.push(reply["upserted"].as_u64().unwrap());
                    }
                }
                let saved = state
                    .db
                    .watch_progress(&id, None, None)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(saved.watched, "{order:?} split={split} {counts:?}");
                assert_eq!(counts[counts.len() / 2..].iter().sum::<u64>(), 0);
                if !split {
                    assert_eq!(counts[0], 1);
                }
                let (status, _, _) = post(
                    &base,
                    json!({
                        "media_id":id, "kind":"movie", "title":"History",
                        "watched":false, "scope":"title"
                    }),
                )
                .await;
                assert_eq!(status, StatusCode::OK);
                assert!(
                    state
                        .db
                        .watch_progress(&id, None, None)
                        .await
                        .unwrap()
                        .is_none()
                );
            }
        }
    }
    #[tokio::test]
    async fn sleep_timer_keeps_episode_in_continue_watching() {
        let (base, state, _root) = server(false, false).await;
        let body = json!({"media_id":"series:1399", "kind":"series", "title":"Sleep example",
            "season":1,"episode":1,"position_secs":7000.0,"duration_secs":7440.0,
            "timer_bookmark_secs":4380.0,"playback_id":"test-timer","event_seq":3,
            "percent":94.086, "watched":false, "last_played":"2026-05-22T18:15:00Z"});
        let reply = reqwest::Client::new()
            .post(format!("{base}/api/v1/progress"))
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(reply["applied"], true);
        let raw = state.db.title_watch_progress("series:1399");
        let series = state.db.series_watch_progress(1399).await.unwrap();
        let mut cw = state.db.continue_watching_items().await.unwrap();
        crate::series::stamp_title_watched(&state, &mut cw);
        assert_eq!(
            (raw[0].watched, series[0].watched, cw.len()),
            (false, false, 1)
        );
        assert!(!cw[0].watched);
        assert_eq!(cw[0].progress.as_ref().unwrap().position_secs, 7000.0);
    }
}
