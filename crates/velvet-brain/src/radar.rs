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
    MediaItem, MediaKind, SetSavedRequest,
    profiles::{EVERYONE, GUEST, Profile, SourceMatching},
    radar::{Assessment, Confidence, Coverage, Entry, Mode, Radar, Request, State as Readiness},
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
    milestone: Option<String>,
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
            let milestone = match change.milestone.as_deref().map(str::trim) {
                None | Some("") => velvet_db::radar::DismissMilestone::Any,
                Some("ready") => velvet_db::radar::DismissMilestone::Ready,
                Some("found") => velvet_db::radar::DismissMilestone::Found,
                Some(_) => return Err(bad("invalid Radar dismiss milestone")),
            };
            let screen = current_device().unwrap_or_default();
            let (prefs, dialogue_optional) = criteria(&state, &actor).await.map_err(storage)?;
            let fingerprint = policy(&state, &prefs, &screen, dialogue_optional);
            let min_conf = graduation_confidence(prefs.source_matching);
            if !state
                .db
                .radar_dismiss_milestone(
                    &actor,
                    &key,
                    revision,
                    &screen,
                    &fingerprint,
                    min_conf,
                    milestone,
                )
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
            if velvet_db::local::parse_local_show_id(id).is_some() {
                // No catalog schedules it and no source outside the folder has it.
                return Err(bad(
                    "this show is only in your own library, so there is no release to follow",
                ));
            }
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
            // Zero-network availability check for Copy mode: if a compatible
            // local/adapter copy is already graduated for the current TV, stop
            // any replaced monitor for this title, keep it in Saved, and return
            // `already_available`.
            if mode == Mode::Copy && already_available_locally(&state, &actor, &request).await {
                let had_monitor = state
                    .db
                    .stop_monitor(&saved.canonical_key)
                    .await
                    .map_err(storage)?;
                state.radar.discard(&actor, &saved.canonical_key);
                if had_monitor {
                    state.hub.radar_changed(&actor);
                }
                let mut response = read(&state, true).await.map_err(storage)?.0;
                response.outcome = Some("already_available".into());
                return Ok(Json(response));
            }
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
    Ok(criteria(state, id).await?.0)
}

/// The viewer's preferences, and whether `Default subtitles` leaves dialogue
/// optional. One read supplies both, so a judgement and the policy it is
/// stored under always describe the same settings.
async fn criteria(state: &BrainState, id: &str) -> anyhow::Result<(Profile, bool)> {
    let stored = match state.db.stored_profile(id).await? {
        Some(stored) => stored,
        None if id == EVERYONE => crate::profiles::everyone(state).await?,
        None => anyhow::bail!("viewer is temporary or no longer active"),
    };
    let dialogue_optional = !crate::preflight::wants_dialogue_subtitles(&stored.playback);
    Ok((stored.profile, dialogue_optional))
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
fn policy(state: &BrainState, p: &Profile, device: &str, dialogue_optional: bool) -> String {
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
    // Likewise only mark the setting that changed what Radar accepts. Text
    // can't be mistaken for a revision.
    if dialogue_optional {
        inputs
            .as_array_mut()
            .unwrap()
            .push("dialogue_optional".into());
    }
    crate::sha256_hex(inputs.to_string().as_bytes())
}

/// Profile-driven graduation threshold: Exact profiles wait for Confirmed
/// streams; Balanced and Flexible profiles graduate on Likely or Confirmed.
pub(crate) fn graduation_confidence(matching: SourceMatching) -> Confidence {
    match matching {
        SourceMatching::Exact => Confidence::Confirmed,
        SourceMatching::Balanced | SourceMatching::Flexible => Confidence::Likely,
    }
}

pub(crate) fn is_graduated(entry: &Entry, min_confidence: Confidence) -> bool {
    entry.assessment.state == Readiness::Ready && entry.assessment.confidence >= min_confidence
}

/// Zero-network check used during Copy-mode enrollment: returns true when a
/// local or media-server copy is already graduated for the requesting TV.
async fn already_available_locally(state: &Arc<BrainState>, actor: &str, req: &Request) -> bool {
    let Some(screen) = current_device().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Ok((prefs, dialogue_optional)) = criteria(state, actor).await else {
        return false;
    };
    let Ok(target) = schedule::cached_target(state, req).await else {
        return false;
    };
    let Ok(mut obs) = (if prefs.is_restricted() {
        crate::season::radar::observe_for_profile(
            state,
            &target.stream,
            &target.units,
            req.mode,
            false,
            &prefs,
        )
        .await
    } else {
        crate::season::radar::observe_local(state, &target.stream, &target.units, req.mode).await
    }) else {
        return false;
    };
    obs.set_digital_released(target.digital_released);
    if obs.file_count() == 0 {
        return false;
    }
    let mut stream = target.stream;
    stream.device_id = Some(screen);
    stream.preferred_audio_lang = prefs.audio_language.clone();
    stream.preferred_subtitle_lang = prefs.subtitle_language.clone();
    stream.audio_mode = audio_mode(state, &stream).await;
    let Ok(eval) = crate::season::radar::evaluate(
        state,
        &obs,
        &stream,
        prefs.source_matching,
        dialogue_optional,
    )
    .await
    else {
        return false;
    };
    let min_conf = graduation_confidence(prefs.source_matching);
    eval.active.state == Readiness::Ready && eval.active.confidence >= min_conf
}

pub(crate) fn coverage_for(has_libraries: bool, has_verifiable_debrid: bool) -> Coverage {
    if has_libraries && has_verifiable_debrid {
        Coverage {
            tier: "confirm".into(),
            summary: "Confirms library copies for each TV and detects cached releases.".into(),
        }
    } else if has_libraries {
        Coverage {
            tier: "confirm".into(),
            summary: "Confirms library copies for each TV.".into(),
        }
    } else if has_verifiable_debrid {
        Coverage {
            tier: "detect".into(),
            summary:
                "Detects cached releases automatically. Compatibility is checked when you play."
                    .into(),
        }
    } else {
        Coverage {
            tier: "remind".into(),
            summary: "Release-date reminders only. Your sources check availability when you play."
                .into(),
        }
    }
}

/// Summarize the highest automatic Release Radar tier this household's enabled
/// sources can honestly support.
pub(crate) async fn coverage(state: &BrainState) -> Coverage {
    let has_libraries = state.has_local_libraries()
        || state
            .adapters
            .available_inventory(&state.db)
            .await
            .is_ok_and(|active| !active.is_empty());
    let has_verifiable_debrid = state.plugins.builtin_scrapers_enabled()
        && state.plugins.builtin_scraper_count() > 0
        && state.plugins.debrid_provider_ids().into_iter().any(|id| {
            state
                .plugins
                .debrid_capabilities(&id)
                .is_some_and(|c| c.typed)
                && !id.eq_ignore_ascii_case("realdebrid")
        });
    coverage_for(has_libraries, has_verifiable_debrid)
}

pub(crate) async fn enrich_arrival_card(
    state: &BrainState,
    entry: &Entry,
    item: MediaItem,
) -> MediaItem {
    progress::arrival_card(state, entry, item.clone())
        .await
        .unwrap_or(item)
}

async fn read(state: &BrainState, filter_titles: bool) -> anyhow::Result<(Radar, Confidence)> {
    let viewer = viewer::current();
    if viewer == GUEST || viewer.starts_with("viewer:") {
        return Ok((Radar::default(), Confidence::Confirmed));
    }
    let screen = current_device().unwrap_or_default();
    let (prefs, dialogue_optional) = criteria(state, &viewer).await?;
    let min_conf = graduation_confidence(prefs.source_matching);
    let mut items = state
        .db
        .radar_entries_with_confidence(
            &screen,
            &policy(state, &prefs, &screen, dialogue_optional),
            min_conf,
        )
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
            row.newly_found = false;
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
    let cov = coverage(state).await;
    Ok((
        Radar {
            items,
            outcome: None,
            coverage: Some(cov),
        },
        min_conf,
    ))
}

pub(crate) async fn viewer_entries(state: &BrainState) -> anyhow::Result<(Vec<Entry>, Confidence)> {
    let (radar, min_conf) = read(state, false).await?;
    Ok((radar.items, min_conf))
}

async fn list(State(state): State<Arc<BrainState>>) -> Result<Json<Radar>, ApiError> {
    read(&state, true)
        .await
        .map(|(radar, _)| Json(radar))
        .map_err(storage)
}
