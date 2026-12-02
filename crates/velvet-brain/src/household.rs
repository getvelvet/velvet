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
use velvet_proto::{HouseholdPrefs, HouseholdPrefsPatch, valid_lights_out};

use crate::BrainState;
use crate::http::api_error;

/// `brain_kv` key holding the household's stored preferences.
pub const HOUSEHOLD_PREFS_KEY: &str = "household:prefs:v1";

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
    Router::new().route("/api/v1/household/prefs", get(get_prefs).post(post_prefs))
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
