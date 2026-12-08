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
    LibraryRescanError, LibraryScanView, LocalLibraryConfig, LocalLibraryKind, RescanAccepted,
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
