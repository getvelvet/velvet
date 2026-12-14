//! Release Radar. A durable request is separate from a Saved title. All
//! active checks run on one background worker, never a Home or Saved read.
mod measurements;
pub(crate) mod play;
mod progress;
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
    revision: Option<String>,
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
            let revision = change
                .revision
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| bad("dismiss requires a Radar revision"))?;
            let screen = current_device().unwrap_or_default();
            let prefs = preferences(&state, &actor).await.map_err(storage)?;
            let fingerprint = policy(&state, &prefs, &screen);
            if !state
                .db
                .radar_dismiss(&actor, &key, revision, &screen, &fingerprint)
                .await
                .map_err(storage)?
            {
                return Err(api_error(
                    StatusCode::CONFLICT,
                    "this arrival has changed or was already dismissed",
                ));
            }
        }
        Action::Copy | Action::Season => {
            state.check_media(id).await?;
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
    req: &velvet_proto::StreamResolveRequest,
) -> Option<String> {
    crate::anime::inherited_audio_mode(state, req.kind, &req.media_id, req.work_id)
        .await
        .1
}

/// Match a result against the screen's actual capabilities, preferences
/// and current provider generation. Never reuse another TV's judgement.
fn policy(state: &BrainState, p: &Profile, device: &str) -> String {
    let caps = state.hub.device(device).and_then(|d| d.profile);
    let mut inputs = serde_json::json!([
        p.source_matching,
        p.audio_mode,
        p.audio_language,
        p.subtitle_language,
        caps,
        state.plugins.provider_generation()
    ]);
    // Preserve v0.3.0 approvals for viewers with no policy history.
    if p.is_restricted() || p.policy_rev != 0 {
        inputs.as_array_mut().unwrap().push(p.policy_rev.into());
    }
    crate::sha256_hex(inputs.to_string().as_bytes())
}

async fn read(state: &BrainState, filter_titles: bool) -> anyhow::Result<Radar> {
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
    if filter_titles && prefs.is_restricted() {
        let ids: Vec<_> = items
            .iter()
            .map(|row| (row.request.media_id.as_str(), row.request.work_id))
            .collect();
        let mut mask = state.title_mask(&prefs, &ids).await?.into_iter();
        items.retain(|_| mask.next() == Some(true));
    }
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
    read(&state, true).await.map(Json).map_err(storage)
}

pub(crate) async fn add_rails(state: &BrainState, rails: &mut Vec<HomeRail>) -> anyhow::Result<()> {
    if current_device().is_none() || !state.db.has_monitors().await? {
        return Ok(());
    }
    // Home batches all rails, including Newly Ready, together.
    let entries = read(state, false).await?;
    let mut wanted: std::collections::HashMap<_, _> = entries
        .items
        .iter()
        .filter(|e| {
            e.newly_ready && e.assessment.confidence == velvet_proto::radar::Confidence::Confirmed
        })
        .filter_map(|e| {
            state
                .db
                .saved_key(&e.request.media_id, e.request.work_id)
                .map(|key| (key, e))
        })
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
                .is_some_and(|key| wanted.contains_key(&key))
        })
        .await?;
    let (mut movies, mut shows, mut anime) = (Vec::new(), Vec::new(), Vec::new());
    for item in items {
        let Some(entry) = state
            .db
            .saved_key(&item.id, item.work_id)
            .and_then(|key| wanted.remove(&key))
        else {
            continue;
        };
        let cards = match entry.request.kind {
            MediaKind::Movie => &mut movies,
            MediaKind::Series => &mut shows,
            MediaKind::Anime => &mut anime,
        };
        if cards.len() < 24
            && let Some(card) = progress::arrival_card(state, entry, item).await
        {
            cards.push(card);
        }
    }
    for (section, cards) in [("movies", movies), ("tv", shows), ("anime", anime)] {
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
