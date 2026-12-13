//! Release Radar. A durable request is separate from a Saved title. All
//! active checks run on one background worker, never a Home or Saved read.
mod measurements;
pub(crate) mod play;
mod schedule;
#[cfg(test)]
mod tests;
mod worker;
use crate::{
    BrainState,
    http::{ApiError, api_error},
    profiles::current_device,
};
use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use chrono::Utc;
use serde::Deserialize;
use std::sync::Arc;
use velvet_db::{canonical_history_key, viewer};
use velvet_proto::{
    CardStyle, HomeRail, MediaKind, SetSavedRequest,
    profiles::{EVERYONE, GUEST, Profile},
    radar::{Assessment, Mode, Radar, Request, State as Readiness},
};
pub(crate) use worker::Worker;

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/radar", get(list).post(update))
        .route("/api/v1/radar/measurements", get(measurements::report))
        .layer(axum::extract::DefaultBodyLimit::max(8192))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Copy,
    Season,
    Stop,
    Dismiss,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    mode: Action,
    media_id: String,
    kind: Option<MediaKind>,
    #[serde(default)]
    title: String,
    work_id: Option<i64>,
    season: Option<u16>,
    episode: Option<u16>,
}
fn bad(msg: &str) -> ApiError {
    api_error(StatusCode::BAD_REQUEST, msg)
}
fn storage(err: anyhow::Error) -> ApiError {
    tracing::warn!(error=%err,"Radar unavailable");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Radar is temporarily unavailable",
    )
}

async fn update(
    State(state): State<Arc<BrainState>>,
    Json(change): Json<Change>,
) -> Result<Json<Radar>, ApiError> {
    let actor = viewer::current();
    if actor != EVERYONE && !actor.starts_with("profile:") {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "Choose a persistent profile to use Release Radar",
        ));
    }
    let id = change.media_id.trim();
    if id.is_empty()
        || id.len() > 256
        || id.chars().any(char::is_control)
        || change.title.len() > 512
        || change.work_id.is_some_and(|w| w <= 0)
        || change.season == Some(0)
        || change.episode == Some(0)
    {
        return Err(bad("invalid Radar title or coordinates"));
    }
    let key = state
        .db
        .saved_key(id, change.work_id)
        .unwrap_or_else(|| canonical_history_key(id));
    match change.mode {
        Action::Stop => {
            state.db.stop_monitor(&key).await.map_err(storage)?;
            state.radar.discard(&viewer::current(), &key);
        }
        Action::Dismiss => {
            state
                .db
                .radar_acknowledge(&actor, &key, None, None, true)
                .await
                .map_err(storage)?;
        }
        Action::Copy | Action::Season => {
            let kind = change
                .kind
                .ok_or_else(|| bad("choose a title to monitor"))?;
            let mode = if matches!(change.mode, Action::Season) {
                Mode::Season
            } else {
                Mode::Copy
            };
            if kind == MediaKind::Movie
                && (mode == Mode::Season || change.season.is_some() || change.episode.is_some())
                || mode == Mode::Season && change.episode.is_some()
                || velvet_db::is_native_media_id(id)
                    && (kind == MediaKind::Series || change.season.is_some_and(|s| s != 1))
                || id.starts_with("movie:") && kind != MediaKind::Movie
                || matches!(id.split(':').next(), Some("tv" | "series" | "anime"))
                    && kind == MediaKind::Movie
            {
                return Err(bad("these episode coordinates do not match the title"));
            }
            let native = velvet_db::is_native_media_id(id);
            let resolved = if native || change.work_id.is_some() {
                state
                    .db
                    .resolve_legacy_media_id(id)
                    .await
                    .map_err(storage)?
            } else {
                None
            };
            if native && kind == MediaKind::Movie {
                let wid = resolved.ok_or_else(|| bad("open the movie before following it"))?;
                if !state
                    .db
                    .get_work(wid)
                    .await
                    .map_err(storage)?
                    .is_some_and(|work| {
                        work.entity_kind == velvet_proto::EntityKind::Movie && work.domain.is_core()
                    })
                {
                    return Err(bad("the selected part is not a movie"));
                }
            }
            let work_id = resolved
                .or_else(|| crate::parse_work_id(id))
                .or(change.work_id);
            if change.work_id.is_some() && work_id != change.work_id {
                return Err(bad("the work and title disagree"));
            }
            let mut request = Request {
                media_id: id.to_string(),
                title: change.title,
                kind,
                mode,
                season: change.season,
                episode: change.episode,
                work_id,
            };
            schedule::select_unit(&state, &mut request).await;
            let saved = crate::saved::set_saved(
                &state,
                SetSavedRequest {
                    media_id: request.media_id.clone(),
                    title: request.title.clone(),
                    kind,
                    work_id,
                    saved: true,
                },
            )
            .await
            .map_err(|e| match e {
                crate::saved::SavedError::BadRequest(message) => bad(&message),
                crate::saved::SavedError::Internal(err) => storage(err),
            })?;
            if !state
                .db
                .monitor_title(&saved.canonical_key, &request)
                .await
                .map_err(storage)?
            {
                return Err(api_error(
                    StatusCode::CONFLICT,
                    "check Saved or stop monitoring another title",
                ));
            }
            state.radar.notify();
        }
    }
    state.hub.radar_changed(&actor);
    list(State(state)).await
}

pub(super) async fn preferences(state: &BrainState, id: &str) -> anyhow::Result<Profile> {
    if let Some(stored) = state.db.stored_profile(id).await? {
        return Ok(stored.profile);
    }
    if id == EVERYONE {
        return Ok(crate::profiles::everyone(state).await?.profile);
    }
    anyhow::bail!("viewer is temporary or no longer active")
}

/// Do not invent language requirements from device defaults. Anime keeps its
/// explicit franchise preference, then the viewer’s preferred mode.
async fn audio_mode(
    state: &BrainState,
    p: &Profile,
    req: &velvet_proto::StreamResolveRequest,
) -> Option<String> {
    if req.kind != MediaKind::Anime {
        return None;
    }
    if let Some(id) = req.work_id {
        let root = state
            .db
            .franchise_spine(id)
            .await
            .ok()
            .and_then(|s| s.entries.first().map(|e| e.work.work_id))
            .unwrap_or(id);
        if let Some(mode) = crate::anime::get_work_audio_mode_opt(state, root).await {
            return Some(mode);
        }
    }
    // Before Everyone's first profile edit, preserve the original ranker's
    // language-based default. A saved Original or Dub choice is explicit.
    if p.id == EVERYONE
        && state
            .db
            .stored_profile(EVERYONE)
            .await
            .ok()
            .flatten()
            .is_none()
    {
        return None;
    }
    Some(p.audio_mode.clone())
}

/// Match a result against the screen's actual capabilities, preferences
/// and current provider generation. Never reuse another TV's judgement.
fn policy(state: &BrainState, p: &Profile, device: &str) -> String {
    let caps = state.hub.device(device).and_then(|d| d.profile);
    crate::sha256_hex(
        serde_json::json!([
            p.source_matching,
            p.audio_mode,
            p.audio_language,
            p.subtitle_language,
            caps,
            state.plugins.credential_generation()
        ])
        .to_string()
        .as_bytes(),
    )
}

async fn read(state: &BrainState) -> anyhow::Result<Radar> {
    let viewer = viewer::current();
    if viewer == GUEST || viewer.starts_with("viewer:") {
        return Ok(Radar::default());
    }
    let screen = current_device().unwrap_or_default();
    let prefs = preferences(state, &viewer).await?;
    let mut items = state
        .db
        .radar_entries(&screen, &policy(state, &prefs, &screen))
        .await?;
    for row in &mut items {
        if row.assessment.state == Readiness::Ready
            && !(0..=worker::FRESH).contains(
                &Utc::now()
                    .timestamp()
                    .saturating_sub(row.assessment.checked_at),
            )
        {
            row.newly_ready = false;
            row.assessment = Assessment {
                state: Readiness::Found,
                summary: "Previously found · Availability needs a fresh check".into(),
                found: row.assessment.found,
                total: row.assessment.total,
                checked_at: row.assessment.checked_at,
                ..Default::default()
            };
        }
    }
    Ok(Radar { items })
}

async fn list(State(state): State<Arc<BrainState>>) -> Result<Json<Radar>, ApiError> {
    read(&state).await.map(Json).map_err(storage)
}

pub(crate) async fn add_rails(state: &BrainState, rails: &mut Vec<HomeRail>) -> anyhow::Result<()> {
    if current_device().is_none() || !state.db.has_monitors().await? {
        return Ok(());
    }
    let entries = read(state).await?;
    let wanted: std::collections::HashSet<_> = entries
        .items
        .iter()
        .filter(|e| {
            e.newly_ready && e.assessment.confidence == velvet_proto::radar::Confidence::Confirmed
        })
        .filter_map(|e| state.db.saved_key(&e.request.media_id, e.request.work_id))
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let (items, _) = state
        .db
        .saved_items_filtered("all", 1, 256, |i| {
            state
                .db
                .saved_key(&i.id, i.work_id)
                .is_some_and(|key| wanted.contains(&key))
        })
        .await?;
    for (section, kind) in [
        ("movies", MediaKind::Movie),
        ("tv", MediaKind::Series),
        ("anime", MediaKind::Anime),
    ] {
        let cards: Vec<_> = items
            .iter()
            .filter(|item| item.kind == kind)
            .take(24)
            .cloned()
            .collect();
        if cards.is_empty() {
            continue;
        }
        let position = rails
            .iter()
            .position(|r| r.id == format!("continue-{section}"))
            .map(|p| p + 1)
            .or_else(|| rails.iter().position(|r| r.section == section))
            .unwrap_or(rails.len());
        rails.insert(
            position,
            HomeRail {
                id: format!("newly_ready_{section}"),
                section: section.into(),
                title: "Newly Ready".into(),
                card_style: CardStyle::Poster,
                items: cards,
            },
        );
    }
    Ok(())
}
