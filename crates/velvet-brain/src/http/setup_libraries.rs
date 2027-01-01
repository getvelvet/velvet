//! Setup-authenticated HTTP API for managing `[[local_libraries]]` with
//! OS-specific pre-flight diagnostics, atomic `velvet.toml` persistence,
//! live scanner hot-reload, and single-flight targeted rescans.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path as AxumPath, State, rejection::JsonRejection};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router, middleware};
use serde::{Deserialize, Deserializer, Serialize};
use velvet_db::local::{LocalLibrary, LocalLibraryCounts};
use velvet_db::{EpisodeHint, IdentityQuery};

use crate::BrainState;
use crate::http::{ApiError, api_error, coded_error, no_store_async};
use crate::local::config_edit::{
    LibraryEditError, LibraryPatch, slugify_library_id, validate_existing_library_id,
    validate_library_id, validate_library_name, validate_library_path_raw, validate_sentinel_raw,
};
use crate::local::preflight::{
    LocalLibraryDiagnostic, TestCandidate, classify_policy_error, current_os,
    diagnostic_from_runtime,
};
use crate::local::{
    LibraryRescanError, LibraryScanView, LocalLibraryConfig, LocalLibraryKind, MATCH_STATE_MANUAL,
    MATCH_STATE_UNMATCHED, NfoPrecedence, RescanAccepted, valid_id,
};

const MAX_SETUP_LIBRARY_BODY: usize = 16 * 1024;

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route(
            "/api/v1/setup/local-libraries",
            get(list_libraries).post(add_library),
        )
        .route("/api/v1/setup/local-libraries/test", post(test_library))
        .route(
            "/api/v1/setup/local-libraries/{id}",
            axum::routing::patch(update_library).delete(delete_library),
        )
        .route(
            "/api/v1/setup/local-libraries/{id}/rescan",
            post(rescan_library),
        )
        .route(
            "/api/v1/setup/local-libraries/files/{file_id}/match",
            post(set_file_match),
        )
        .layer(DefaultBodyLimit::max(MAX_SETUP_LIBRARY_BODY))
        .layer(middleware::map_response(no_store_async))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupLocalLibraryView {
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: LocalLibraryKind,
    pub enabled: bool,
    pub removable: bool,
    pub sentinel: Option<String>,
    #[serde(default)]
    pub nfo_precedence: NfoPrecedence,
    #[serde(default)]
    pub own_tab: bool,
    pub status: String,
    pub diagnostic: LocalLibraryDiagnostic,
    pub counts: LocalLibraryCounts,
    pub scan: LibraryScanView,
}

#[derive(Debug, Serialize)]
pub struct SetupLocalLibrariesResponse {
    pub libraries: Vec<SetupLocalLibraryView>,
    pub config_writable: bool,
    pub os: &'static str,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestLibraryRequest {
    pub path: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub removable: bool,
    #[serde(default)]
    pub sentinel: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddLibraryRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub path: String,
    pub kind: LocalLibraryKind,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub removable: bool,
    #[serde(default)]
    pub sentinel: Option<String>,
    #[serde(default)]
    pub nfo_precedence: NfoPrecedence,
    #[serde(default)]
    pub own_tab: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchLibraryRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub kind: Option<LocalLibraryKind>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub removable: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub sentinel: Option<Option<String>>,
    #[serde(default)]
    pub nfo_precedence: Option<NfoPrecedence>,
    #[serde(default)]
    pub own_tab: Option<bool>,
}

fn deserialize_double_option<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Serialize)]
pub struct SetupLocalLibraryMutationResponse {
    pub library: SetupLocalLibraryView,
    pub needs_setup: bool,
    pub setup_completed: bool,
}

#[derive(Debug, Serialize)]
pub struct SetupLocalLibraryDeleteResponse {
    pub id: String,
    pub removed: bool,
    pub needs_setup: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetFileMatchRequest {
    #[serde(default)]
    pub tmdb_id: Option<i64>,
    #[serde(default)]
    pub imdb_id: Option<String>,
    #[serde(default)]
    pub clear: bool,
}

#[derive(Debug, Serialize)]
pub struct SetFileMatchResponse {
    pub file_id: String,
    pub library_id: String,
    pub media_kind: String,
    pub title: String,
    pub year: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub imdb_id: Option<String>,
    pub work_id: Option<i64>,
    pub match_state: i64,
    pub counts: LocalLibraryCounts,
}

fn payload_body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    payload
        .map(|Json(v)| v)
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid JSON request body"))
}

async fn build_library_views(state: &BrainState) -> Result<Vec<SetupLocalLibraryView>, ApiError> {
    let configs = state.local_configs();
    let rows: HashMap<String, LocalLibrary> = state
        .db
        .local_libraries()
        .await
        .map_err(|_| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "local inventory unavailable",
            )
        })?
        .into_iter()
        .map(|r| (r.library_id.clone(), r))
        .collect();
    let counts = state.db.local_library_counts().await.map_err(|_| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "local inventory unavailable",
        )
    })?;

    Ok(configs
        .into_iter()
        .map(|cfg| {
            let row = rows
                .get(&cfg.id)
                .filter(|r| Path::new(&r.root_path) == cfg.path);
            let status = if !cfg.enabled {
                "disabled".to_owned()
            } else {
                row.map_or_else(|| "pending".to_owned(), |r| r.status.clone())
            };
            let issue = state.local_root_issue(&cfg.id);
            let has_sentinel_stamp = row.and_then(|r| r.sentinel_stamp.as_ref()).is_some();
            let diagnostic =
                diagnostic_from_runtime(&cfg, &status, issue.as_ref(), has_sentinel_stamp);
            let lib_counts = counts.get(&cfg.id).copied().unwrap_or_default();
            let scan = state.local_library_scan_view(
                &cfg.id,
                row.and_then(|r| r.last_scan_at.clone()),
                row.and_then(|r| r.scan_ms),
            );
            SetupLocalLibraryView {
                id: cfg.id,
                name: cfg.name,
                path: cfg.path.to_string_lossy().into_owned(),
                kind: cfg.kind,
                enabled: cfg.enabled,
                removable: cfg.removable,
                sentinel: cfg.sentinel,
                nfo_precedence: cfg.nfo_precedence,
                own_tab: cfg.own_tab,
                status,
                diagnostic,
                counts: lib_counts,
                scan,
            }
        })
        .collect())
}

async fn list_libraries(
    State(state): State<Arc<BrainState>>,
) -> Result<Json<SetupLocalLibrariesResponse>, ApiError> {
    let libraries = build_library_views(&state).await?;
    Ok(Json(SetupLocalLibrariesResponse {
        libraries,
        config_writable: state.config.config_path.is_some(),
        os: current_os(),
    }))
}

async fn test_library(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<TestLibraryRequest>, JsonRejection>,
) -> Result<Json<LocalLibraryDiagnostic>, ApiError> {
    let request = payload_body(payload)?;
    if !state.allow_preflight_test() {
        return Err(coded_error(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            "too many folder pre-flight checks",
            Some("Wait a minute before testing again."),
        ));
    }
    let exclude_id = request
        .id
        .as_deref()
        .map(validate_existing_library_id)
        .transpose()
        .map_err(map_edit_error)?
        .map(str::to_owned);
    let path = validate_library_path_raw(&request.path).map_err(map_edit_error)?;
    let sentinel = validate_sentinel_raw(request.sentinel).map_err(map_edit_error)?;
    let probe_id = exclude_id
        .clone()
        .unwrap_or_else(|| "preflight-probe".into());

    let diag = state
        .test_local_library_root(
            TestCandidate {
                id: probe_id,
                path,
                removable: request.removable,
                sentinel,
            },
            exclude_id.as_deref(),
        )
        .await
        .map_err(|_| {
            coded_error(
                StatusCode::TOO_MANY_REQUESTS,
                "PREFLIGHT_BUSY",
                "another folder inspection is already in progress",
                Some("Wait a moment and retry."),
            )
        })?;
    Ok(Json(diag))
}

async fn add_library(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<AddLibraryRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<SetupLocalLibraryMutationResponse>), ApiError> {
    let request = payload_body(payload)?;
    let name = validate_library_name(&request.name).map_err(map_edit_error)?;
    let path = validate_library_path_raw(&request.path).map_err(map_edit_error)?;
    let sentinel = validate_sentinel_raw(request.sentinel).map_err(map_edit_error)?;
    let id = match request.id.as_deref() {
        Some(raw) => validate_library_id(raw).map_err(map_edit_error)?.to_owned(),
        None => slugify_library_id(&name, &state.local_configs()),
    };
    let cfg = LocalLibraryConfig {
        id: id.clone(),
        name,
        path,
        kind: request.kind,
        enabled: request.enabled,
        removable: request.removable,
        sentinel,
        nfo_precedence: request.nfo_precedence,
        own_tab: request.own_tab,
    };

    // Run mutation in an owned task so an HTTP disconnect cannot interrupt commit/rollback.
    let state_for_op = state.clone();
    let (created, setup_completed) =
        tokio::spawn(async move { state_for_op.add_local_library(cfg).await })
            .await
            .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "library mutation failed"))?
            .map_err(map_edit_error)?;

    tracing::info!(
        library_id = %created.id,
        kind = created.kind.as_str(),
        enabled = created.enabled,
        "local library added via setup API"
    );

    let view = build_library_views(&state)
        .await?
        .into_iter()
        .find(|v| v.id == created.id)
        .ok_or_else(|| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "library not visible after add",
            )
        })?;

    Ok((
        StatusCode::CREATED,
        Json(SetupLocalLibraryMutationResponse {
            library: view,
            needs_setup: state.needs_setup(),
            setup_completed,
        }),
    ))
}

async fn update_library(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
    payload: Result<Json<PatchLibraryRequest>, JsonRejection>,
) -> Result<Json<SetupLocalLibraryMutationResponse>, ApiError> {
    let id = validate_existing_library_id(&id)
        .map_err(map_edit_error)?
        .to_owned();
    let request = payload_body(payload)?;
    let name = request
        .name
        .as_deref()
        .map(validate_library_name)
        .transpose()
        .map_err(map_edit_error)?;
    let path = request
        .path
        .as_deref()
        .map(validate_library_path_raw)
        .transpose()
        .map_err(map_edit_error)?;
    let sentinel = match request.sentinel {
        None => None,
        Some(None) => Some(None),
        Some(Some(raw)) => Some(validate_sentinel_raw(Some(raw)).map_err(map_edit_error)?),
    };
    let patch = LibraryPatch {
        name,
        path,
        kind: request.kind,
        enabled: request.enabled,
        removable: request.removable,
        sentinel,
        nfo_precedence: request.nfo_precedence,
        own_tab: request.own_tab,
    };

    let state_for_op = state.clone();
    let id_for_op = id.clone();
    let (updated, setup_completed) =
        tokio::spawn(async move { state_for_op.update_local_library(id_for_op, patch).await })
            .await
            .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "library mutation failed"))?
            .map_err(map_edit_error)?;

    tracing::info!(
        library_id = %updated.id,
        kind = updated.kind.as_str(),
        enabled = updated.enabled,
        "local library updated via setup API"
    );

    let view = build_library_views(&state)
        .await?
        .into_iter()
        .find(|v| v.id == updated.id)
        .ok_or_else(|| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "library not visible after update",
            )
        })?;

    Ok(Json(SetupLocalLibraryMutationResponse {
        library: view,
        needs_setup: state.needs_setup(),
        setup_completed,
    }))
}

async fn delete_library(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<SetupLocalLibraryDeleteResponse>, ApiError> {
    let id = validate_existing_library_id(&id)
        .map_err(map_edit_error)?
        .to_owned();
    let state_for_op = state.clone();
    let id_for_op = id.clone();
    tokio::spawn(async move { state_for_op.remove_local_library(id_for_op).await })
        .await
        .map_err(|_| api_error(StatusCode::INTERNAL_SERVER_ERROR, "library removal failed"))?
        .map_err(map_edit_error)?;

    tracing::info!(library_id = %id, "local library removed via setup API");

    Ok(Json(SetupLocalLibraryDeleteResponse {
        id,
        removed: true,
        needs_setup: state.needs_setup(),
    }))
}

async fn rescan_library(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<(StatusCode, Json<RescanAccepted>), ApiError> {
    let id = validate_existing_library_id(&id)
        .map_err(map_edit_error)?
        .to_owned();
    match state.enqueue_local_library_rescan(&id) {
        Ok(accepted) => Ok((StatusCode::ACCEPTED, Json(accepted))),
        Err(LibraryRescanError::NotFound) => Err(coded_error(
            StatusCode::NOT_FOUND,
            "LIBRARY_NOT_FOUND",
            "local library not found",
            Some("List configured libraries with GET /api/v1/setup/local-libraries."),
        )),
        Err(LibraryRescanError::Disabled) => Err(coded_error(
            StatusCode::CONFLICT,
            "LIBRARY_DISABLED",
            "cannot rescan a disabled local library",
            Some("Enable the library before triggering a rescan."),
        )),
    }
}

fn normalize_imdb_input(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let valid = trimmed.len() <= 20
        && trimmed
            .strip_prefix("tt")
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()));
    if !valid {
        return Err(coded_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "INVALID_MATCH",
            "IMDb ID must look like tt1234567",
            Some("Enter a valid IMDb ID (tt...) or a positive numeric TMDb ID."),
        ));
    }
    Ok(trimmed)
}

pub(crate) async fn set_file_match(
    State(state): State<Arc<BrainState>>,
    AxumPath(file_id): AxumPath<String>,
    payload: Result<Json<SetFileMatchRequest>, JsonRejection>,
) -> Result<Json<SetFileMatchResponse>, ApiError> {
    if !valid_id(&file_id) {
        return Err(coded_error(
            StatusCode::BAD_REQUEST,
            "INVALID_FILE_ID",
            "invalid local file id",
            Some("List unmatched files with GET /api/v1/local/unmatched."),
        ));
    }
    let request = payload_body(payload)?;
    let tmdb_id = request.tmdb_id;
    if let Some(id) = tmdb_id
        && id <= 0
    {
        return Err(coded_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "INVALID_MATCH",
            "TMDb ID must be a positive integer",
            Some("Enter a positive numeric TMDb ID or an IMDb ID like tt1234567."),
        ));
    }
    let imdb_id = request
        .imdb_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_imdb_input)
        .transpose()?;

    if request.clear {
        if tmdb_id.is_some() || imdb_id.is_some() {
            return Err(coded_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_MATCH",
                "clear cannot be combined with tmdb_id or imdb_id",
                None,
            ));
        }
    } else if tmdb_id.is_none() && imdb_id.is_none() {
        return Err(coded_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "INVALID_MATCH",
            "provide a tmdb_id, an imdb_id, or clear: true",
            Some("Enter a numeric TMDb ID or an IMDb ID like tt1234567."),
        ));
    }

    // A task of its own: a client that hangs up must not leave the match changed
    // but what it unlinked still playing.
    let apply = apply_file_match(state, file_id, request.clear, tmdb_id, imdb_id);
    let viewer = velvet_db::viewer::current();
    tokio::spawn(velvet_db::viewer::scope(viewer, apply))
        .await
        .map_err(|_| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not persist local file match",
            )
        })?
}

/// Write a validated match and end what it unlinked, both under the publish gate.
async fn apply_file_match(
    state: Arc<BrainState>,
    file_id: String,
    clear: bool,
    tmdb_id: Option<i64>,
    imdb_id: Option<String>,
) -> Result<Json<SetFileMatchResponse>, ApiError> {
    let mut gate = state.local.publish_gate.lock().await;
    let file = state
        .db
        .local_file(&file_id)
        .await
        .map_err(|_| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "local inventory unavailable",
            )
        })?
        .filter(|f| state.local_config(&f.library_id).is_some())
        .ok_or_else(|| {
            coded_error(
                StatusCode::NOT_FOUND,
                "FILE_NOT_FOUND",
                "local file not found in an active online library",
                Some("Rescan the library or check GET /api/v1/local/unmatched."),
            )
        })?;

    if file.media_kind == velvet_db::local::VIDEO_KIND {
        return Err(coded_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "VIDEO_NOT_MATCHED",
            "videos and extras are never matched to a film or show",
            Some("Move the file to a movies, series or anime library to match it."),
        ));
    }

    let updated = if clear {
        state
            .db
            .local_set_match(&file_id, None, None, None, MATCH_STATE_UNMATCHED)
            .await
    } else {
        let (domain, entity) = match file.media_kind.as_str() {
            "movie" => ("movie", "movie"),
            "anime" => ("anime", "tv"),
            _ => ("tv", "tv"),
        };
        let units = state.db.local_units(&file_id).await.map_err(|_| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "local inventory unavailable",
            )
        })?;
        // #142: show cards reach local files only through episode units, so a
        // unitless series/anime match would hide the file from every surface.
        if file.media_kind != "movie" && units.is_empty() {
            return Err(coded_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "EPISODE_REQUIRED",
                "this file has no episode number, so it cannot be matched to a show",
                Some(
                    "Rename it with an episode number (S01E01, or \"Show - 01\" in a series or anime library) and rescan. Until then it stays playable as its own library card.",
                ),
            ));
        }
        let hint = units.first().and_then(|u| {
            Some(EpisodeHint {
                season: Some(u16::try_from(u.season).ok()?),
                episode: Some(u32::try_from(u.episode).ok()?),
            })
        });
        let query = IdentityQuery {
            entity,
            domain,
            tmdb: tmdb_id,
            imdb: imdb_id.clone(),
            tvdb: None,
            title: file.title.clone(),
            year: file.year,
            hint,
        };
        let resolved = state
            .db
            .resolve_identities(&[query])
            .await
            .map_err(|_| {
                api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "local inventory unavailable",
                )
            })?
            .into_iter()
            .next()
            .unwrap_or_default();
        if resolved.conflict {
            return Err(coded_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "MATCH_CONFLICT",
                "TMDb ID and IMDb ID refer to different titles in the catalog",
                Some(
                    "Provide either the TMDb ID or the IMDb ID, or verify both match the same title.",
                ),
            ));
        }
        state
            .db
            .local_set_match(
                &file_id,
                resolved.tmdb.or(tmdb_id),
                resolved.imdb.as_deref().or(imdb_id.as_deref()),
                resolved.work_id,
                MATCH_STATE_MANUAL,
            )
            .await
    };
    state.revoke_unlinked_extras().await;
    let updated = updated
        .map_err(|_| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not persist local file match",
            )
        })?
        .ok_or_else(|| {
            coded_error(
                StatusCode::NOT_FOUND,
                "FILE_NOT_FOUND",
                "local file is no longer present",
                None,
            )
        })?;

    if !crate::local::same_match(&file, &updated) {
        if let Some(edits) = gate.as_mut() {
            edits.matches.insert(file_id.clone(), updated.clone());
        }
        let mut changes = crate::local::InventoryChanges::default();
        changes.local(&file);
        changes.local(&updated);
        state.prefetch.clear_resolve_cache();
        changes.refresh(&state).await;
    }
    let counts = state
        .db
        .local_library_counts()
        .await
        .map_err(|_| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "local inventory unavailable",
            )
        })?
        .get(&updated.library_id)
        .copied()
        .unwrap_or_default();

    tracing::info!(
        file_id = %updated.file_id,
        library_id = %updated.library_id,
        match_state = updated.match_state,
        tmdb_id = ?updated.tmdb_id,
        "local file match updated via setup API"
    );

    Ok(Json(SetFileMatchResponse {
        file_id: updated.file_id,
        library_id: updated.library_id,
        media_kind: updated.media_kind,
        title: updated.title,
        year: updated.year,
        tmdb_id: updated.tmdb_id,
        imdb_id: updated.imdb_id,
        work_id: updated.work_id,
        match_state: updated.match_state,
        counts,
    }))
}

fn map_edit_error(err: LibraryEditError) -> ApiError {
    match err {
        LibraryEditError::NotFileBacked => coded_error(
            StatusCode::CONFLICT,
            "CONFIG_NOT_FILE_BACKED",
            "running brain is not backed by a writable velvet.toml file",
            Some(
                "Start velvet-brain with a velvet.toml config file to manage local libraries over HTTP.",
            ),
        ),
        LibraryEditError::InvalidInput(msg) => coded_error(
            StatusCode::BAD_REQUEST,
            "INVALID_LIBRARY",
            msg,
            Some("Check the library id, name, path, kind, and sentinel values."),
        ),
        LibraryEditError::PolicyViolation(err) => {
            let issue = classify_policy_error(&err);
            let status = if matches!(issue.code.as_str(), "overlapping_root" | "duplicate_id") {
                StatusCode::CONFLICT
            } else {
                StatusCode::UNPROCESSABLE_ENTITY
            };
            coded_error(
                status,
                &issue.code.to_ascii_uppercase(),
                issue.message,
                issue.remediation.as_deref(),
            )
        }
        LibraryEditError::AlreadyExists(_) => coded_error(
            StatusCode::CONFLICT,
            "LIBRARY_EXISTS",
            "a local library with this id already exists",
            Some("Choose a different id or update the existing library with PATCH."),
        ),
        LibraryEditError::NotFound(_) => coded_error(
            StatusCode::NOT_FOUND,
            "LIBRARY_NOT_FOUND",
            "local library not found",
            Some("List configured libraries with GET /api/v1/setup/local-libraries."),
        ),
        LibraryEditError::LimitReached => coded_error(
            StatusCode::CONFLICT,
            "LIBRARY_LIMIT",
            err.to_string(),
            Some("Remove an unused local library before adding another."),
        ),
        LibraryEditError::Storage(_) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not persist local library configuration",
        ),
    }
}
