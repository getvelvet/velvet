//! Household preferences shared by every screen in the house.
//!
//! Today that is `Lights out`: the time Tonight's "Ends Before" lens counts
//! down to. It lives on the Brain (not on each TV or phone) so the living
//! room TV, the bedroom TV and the Phone Remote all agree, and every change
//! is pushed over the remote WebSocket as
//! `{"type":"household_prefs","lights_out_mins":<num|null>,"rev":<u64>}`.
//!
//! Stored in `brain_kv` under [`HOUSEHOLD_PREFS_KEY`] as
//! `{"lights_out_mins":1200|null,"rev":7}`. A missing key answers the
//! 11 PM default with `is_default: true` and `rev: 0`.

use std::sync::Arc;

use anyhow::Result;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use velvet_proto::{
    HouseholdPrefs, HouseholdPrefsPatch, PlaybackPrefs, PlaybackPrefsPatch, valid_lights_out,
};

use crate::BrainState;
use crate::http::api_error;

/// `brain_kv` key holding the household's stored preferences.
pub const HOUSEHOLD_PREFS_KEY: &str = "household:prefs:v1";
/// `brain_kv` key holding shared subtitle, audio, and playback preferences.
pub const PLAYBACK_PREFS_KEY: &str = "playback:prefs:v1";

/// The stored form (`is_default` is implied by the key existing).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct StoredPrefs {
    lights_out_mins: Option<u16>,
    #[serde(default)]
    rev: u64,
}

/// A patch named a `Lights out` outside 5:00 PM – 4:00 AM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidLightsOut(pub u16);

impl std::fmt::Display for InvalidLightsOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "lights_out_mins {} is outside 17:00-04:00 (1020-1439, 0-240, or 1440 for midnight)",
            self.0
        )
    }
}

/// What a patch did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchOutcome {
    /// Stored (revision bumped) and broadcast.
    Applied(HouseholdPrefs),
    /// Nothing written: an `only_if_default` patch found a stored choice,
    /// or the patch changed nothing.
    Unchanged(HouseholdPrefs),
}

impl PatchOutcome {
    pub fn prefs(self) -> HouseholdPrefs {
        match self {
            Self::Applied(p) | Self::Unchanged(p) => p,
        }
    }
}

/// The household's preferences (the default when nothing is stored, or the
/// stored copy is unreadable).
pub async fn load(state: &BrainState) -> Result<HouseholdPrefs> {
    let Some(raw) = state.db.kv_get(HOUSEHOLD_PREFS_KEY).await? else {
        return Ok(HouseholdPrefs::default());
    };
    Ok(match serde_json::from_str::<StoredPrefs>(&raw) {
        Ok(stored) => HouseholdPrefs {
            // A hand-edited out-of-window value reads as Off, never as a
            // time the screens could not offer.
            lights_out_mins: stored.lights_out_mins.and_then(valid_lights_out),
            is_default: false,
            rev: stored.rev,
        },
        Err(err) => {
            tracing::warn!(error = %err, "unreadable household prefs; answering the default");
            HouseholdPrefs::default()
        }
    })
}

/// `Lights out` for Tonight's catalog feed: the household's time, or the
/// 11 PM default when it is Off or unreadable.
pub async fn lights_out_or_default(state: &BrainState) -> u16 {
    load(state)
        .await
        .ok()
        .and_then(|p| p.lights_out_mins)
        .unwrap_or(velvet_proto::DEFAULT_LIGHTS_OUT_MINS)
}

/// Validate and apply a patch: store it with a bumped revision and tell
/// every screen. Writes are serialized so revisions never repeat.
pub async fn apply_patch(
    state: &BrainState,
    patch: HouseholdPrefsPatch,
) -> Result<std::result::Result<PatchOutcome, InvalidLightsOut>> {
    let wanted = match patch.lights_out_mins {
        None => None,
        Some(None) => Some(None),
        Some(Some(raw)) => match valid_lights_out(raw) {
            Some(mins) => Some(Some(mins)),
            None => return Ok(Err(InvalidLightsOut(raw))),
        },
    };
    let _write = state.household_write.lock().await;
    let current = load(state).await?;
    if patch.only_if_default && !current.is_default {
        return Ok(Ok(PatchOutcome::Unchanged(current)));
    }
    let Some(lights_out_mins) = wanted else {
        return Ok(Ok(PatchOutcome::Unchanged(current)));
    };
    let stored = StoredPrefs {
        lights_out_mins,
        rev: current.rev.saturating_add(1),
    };
    state
        .db
        .kv_set(HOUSEHOLD_PREFS_KEY, &serde_json::to_string(&stored)?)
        .await?;
    let prefs = HouseholdPrefs {
        lights_out_mins,
        is_default: false,
        rev: stored.rev,
    };
    state.hub.broadcast_household_prefs(&prefs);
    Ok(Ok(PatchOutcome::Applied(prefs)))
}

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/household/prefs", get(get_prefs).post(post_prefs))
        .route(
            "/api/v1/playback/prefs",
            get(get_playback_prefs).post(post_playback_prefs),
        )
}

/// Load shared playback & subtitle preferences (defaults when missing or unreadable).
pub async fn load_playback_prefs(state: &BrainState) -> Result<PlaybackPrefs> {
    let id = velvet_db::viewer::current();
    if let Some(stored) = state.db.stored_profile(&id).await? {
        return Ok(stored.playback);
    }
    if id != velvet_db::HOUSEHOLD_VIEWER {
        return Ok(PlaybackPrefs::default());
    }
    legacy_playback_prefs(state).await
}

pub(crate) async fn legacy_playback_prefs(state: &BrainState) -> Result<PlaybackPrefs> {
    let Some(raw) = state.db.kv_get(PLAYBACK_PREFS_KEY).await? else {
        return Ok(PlaybackPrefs::default());
    };
    Ok(match serde_json::from_str::<PlaybackPrefs>(&raw) {
        Ok(mut prefs) => {
            prefs.sanitize();
            prefs
        }
        Err(err) => {
            tracing::warn!(error = %err, "unreadable playback prefs; answering defaults");
            PlaybackPrefs::default()
        }
    })
}

/// Validate and apply a partial patch to [`PlaybackPrefs`], bumping `rev` and broadcasting on change.
pub async fn apply_playback_prefs_patch(
    state: &BrainState,
    patch: PlaybackPrefsPatch,
) -> Result<std::result::Result<PlaybackPrefs, String>> {
    if let Err(err) = patch.validate() {
        return Ok(Err(err));
    }
    let _write = state.household_write.lock().await;
    let current = load_playback_prefs(state).await?;
    let mut next = current.clone();
    if let Some(v) = patch.subtitle_default {
        next.subtitle_default = v;
    }
    if let Some(v) = patch.subtitle_lang {
        next.subtitle_lang = v;
    }
    if let Some(v) = patch.subtitle_translate_foreign {
        next.subtitle_translate_foreign = v;
    }
    if let Some(v) = patch.subtitle_style {
        next.subtitle_style = v;
    }
    if let Some(v) = patch.subtitle_opacity {
        next.subtitle_opacity = v;
    }
    if let Some(v) = patch.subtitle_color {
        next.subtitle_color = v;
    }
    if let Some(v) = patch.subtitle_size {
        next.subtitle_size = v;
    }
    if let Some(v) = patch.subtitle_position {
        next.subtitle_position = v;
    }
    if let Some(v) = patch.subtitle_stream_styling {
        next.subtitle_stream_styling = v;
    }
    if let Some(v) = patch.subtitle_speaker_sfx {
        next.subtitle_speaker_sfx = v;
    }
    if let Some(v) = patch.audio_lang {
        next.audio_lang = v;
    }
    if let Some(v) = patch.volume_leveling {
        next.volume_leveling = v;
    }
    if let Some(v) = patch.seek_step_secs {
        next.seek_step_secs = v;
    }
    if let Some(v) = patch.auto_play_next {
        next.auto_play_next = v;
    }
    if let Some(v) = patch.skip_segments {
        next.skip_segments = v;
    }
    if let Some(v) = patch.chapters {
        next.chapters = v;
    }
    if let Some(v) = patch.blur_unwatched_episodes {
        next.blur_unwatched_episodes = v;
    }
    if next == current {
        return Ok(Ok(current));
    }
    next.rev = current.rev.saturating_add(1);
    let id = velvet_db::viewer::current();
    if let Some(stored) = state.db.stored_profile(&id).await? {
        let updated = stored.with_playback(next.clone());
        state.db.store_profile(&updated).await?;
        state
            .content_profiles
            .write()
            .unwrap()
            .insert(updated.profile.id.clone(), updated.profile);
    } else if id == velvet_db::HOUSEHOLD_VIEWER {
        state
            .db
            .kv_set(PLAYBACK_PREFS_KEY, &serde_json::to_string(&next)?)
            .await?;
    } else {
        return Ok(Err(
            "select a permanent profile to change these preferences".into(),
        ));
    }
    let changed_language =
        next.audio_lang != current.audio_lang || next.subtitle_lang != current.subtitle_lang;
    if changed_language {
        state.prefetch.clear_resolve_cache();
    }
    // Radar's verdicts and Exact offers were made from these. Withdraw them
    // before telling any screen, which may ask again at once. Rankings don't
    // need clearing for the subtitle mode: the resolve cache keys on it.
    let wants_dialogue = crate::preflight::wants_dialogue_subtitles;
    if changed_language || wants_dialogue(&next) != wants_dialogue(&current) {
        state.seasons.forget_exact(&id);
        state.reassess_radar(Some(&id)).await;
    }
    state.hub.broadcast_playback_prefs(&next);
    if changed_language {
        state.hub.profiles_changed();
    }
    Ok(Ok(next))
}

fn private_playback(body: PlaybackPrefs) -> Response {
    ([(header::CACHE_CONTROL, "private, no-store")], Json(body)).into_response()
}

async fn get_playback_prefs(State(state): State<Arc<BrainState>>) -> Response {
    match load_playback_prefs(&state).await {
        Ok(prefs) => private_playback(prefs),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

async fn post_playback_prefs(
    State(state): State<Arc<BrainState>>,
    body: std::result::Result<Json<PlaybackPrefsPatch>, JsonRejection>,
) -> Response {
    let Json(patch) = match body {
        Ok(body) => body,
        Err(rejection) => {
            return api_error(StatusCode::BAD_REQUEST, rejection.body_text()).into_response();
        }
    };
    match apply_playback_prefs_patch(&state, patch).await {
        Ok(Ok(prefs)) => private_playback(prefs),
        Ok(Err(invalid)) => api_error(StatusCode::BAD_REQUEST, invalid).into_response(),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

fn private(body: HouseholdPrefs) -> Response {
    ([(header::CACHE_CONTROL, "private, no-store")], Json(body)).into_response()
}

async fn get_prefs(State(state): State<Arc<BrainState>>) -> Response {
    match load(&state).await {
        Ok(prefs) => private(prefs),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

async fn post_prefs(
    State(state): State<Arc<BrainState>>,
    body: std::result::Result<Json<HouseholdPrefsPatch>, JsonRejection>,
) -> Response {
    // Out-of-range integers (negative, > u16) fail to parse: still a 400.
    let Json(patch) = match body {
        Ok(body) => body,
        Err(rejection) => {
            return api_error(StatusCode::BAD_REQUEST, rejection.body_text()).into_response();
        }
    };
    match apply_patch(&state, patch).await {
        Ok(Ok(outcome)) => private(outcome.prefs()),
        Ok(Err(invalid)) => api_error(StatusCode::BAD_REQUEST, invalid).into_response(),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BrainConfig;
    use velvet_plugins::SecretConfig;

    #[tokio::test]
    async fn blur_unwatched_episodes_defaults_false_and_persists_via_playback_prefs() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = BrainConfig {
            data_dir: dir.path().join("data"),
            plugins_dir: dir.path().join("plugins"),
            secrets_path: dir.path().join("secrets.toml"),
            ..Default::default()
        };
        let state = BrainState::new(cfg, SecretConfig::default()).await.unwrap();
        let initial = load_playback_prefs(&state).await.unwrap();
        assert!(!initial.blur_unwatched_episodes);

        let updated = apply_playback_prefs_patch(
            &state,
            PlaybackPrefsPatch {
                blur_unwatched_episodes: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert!(updated.blur_unwatched_episodes);
        assert!(updated.rev > initial.rev);

        let reloaded = load_playback_prefs(&state).await.unwrap();
        assert!(reloaded.blur_unwatched_episodes);
    }
}
