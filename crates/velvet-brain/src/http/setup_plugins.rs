//! Setup-authenticated HTTP API for listing, installing (strictly HTTPS +
//! SHA-256 verified), and removing Wasm plugins with hot-reload & rollback.

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path as AxumPath, State, rejection::JsonRejection};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router, middleware};
use serde::{Deserialize, Serialize};
use velvet_plugins::MAX_PLUGINS;

use crate::BrainState;
use crate::http::{ApiError, api_error, coded_error, no_store_async};
use crate::plugin_install::{
    InstallPolicy, PluginInstallError, PluginInstallOutcome, SetupPluginView, install_remote_live,
    list_plugins_view, parse_sha256_hex, remove_plugin_live,
};

const MAX_SETUP_PLUGIN_BODY: usize = 16 * 1024;

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/setup/plugins", get(list_plugins))
        .route("/api/v1/setup/plugins/install", post(install_plugin))
        .route("/api/v1/setup/plugins/{id}", delete(delete_plugin))
        .layer(DefaultBodyLimit::max(MAX_SETUP_PLUGIN_BODY))
        .layer(middleware::map_response(no_store_async))
}

#[derive(Debug, Serialize)]
pub struct SetupPluginsResponse {
    pub plugins: Vec<SetupPluginView>,
    pub max_plugins: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupPluginInstallRequest {
    pub url: String,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SetupPluginDeleteResponse {
    pub id: String,
    pub filename: String,
    pub removed: bool,
    pub reloaded: bool,
}

async fn list_plugins(
    State(state): State<Arc<BrainState>>,
) -> Result<Json<SetupPluginsResponse>, ApiError> {
    let plugins = list_plugins_view(&state).map_err(map_install_error)?;
    Ok(Json(SetupPluginsResponse {
        plugins,
        max_plugins: MAX_PLUGINS,
    }))
}

async fn install_plugin(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<SetupPluginInstallRequest>, JsonRejection>,
) -> Result<Json<PluginInstallOutcome>, ApiError> {
    let request = payload
        .map(|Json(v)| v)
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid JSON request body"))?;
    let explicit_sha256 = request
        .sha256
        .as_deref()
        .map(parse_sha256_hex)
        .transpose()
        .map_err(map_install_error)?;
    // Validate URL syntax/SSRF policy BEFORE consuming an outbound rate-limit token.
    crate::plugin_install::validate_remote_plugin_url(&request.url, explicit_sha256.is_some())
        .map_err(map_install_error)?;
    if !state.plugin_install.allow_http_install() {
        return Err(coded_error(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            "too many plugin install requests",
            Some("Wait a few minutes before installing another plugin."),
        ));
    }

    // Run inside an owned task so an HTTP client disconnect mid-download/swap
    // never interrupts atomic installation or rollback.
    let state_for_op = state.clone();
    let url = request.url;
    let outcome = tokio::spawn(async move {
        install_remote_live(
            &state_for_op,
            &url,
            explicit_sha256,
            InstallPolicy::HttpSetup,
        )
        .await
    })
    .await
    .map_err(|_| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "plugin install task failed",
        )
    })?
    .map_err(map_install_error)?;

    tracing::info!(
        origin = ?outcome.source_origin,
        sha256 = ?outcome.sha256,
        verification = ?outcome.verification,
        installed = ?outcome.filenames,
        "plugin installed via setup API"
    );

    Ok(Json(outcome))
}

async fn delete_plugin(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<SetupPluginDeleteResponse>, ApiError> {
    let state_for_op = state.clone();
    let id_for_op = id.clone();
    let filename = tokio::spawn(async move {
        remove_plugin_live(&state_for_op, &id_for_op, InstallPolicy::HttpSetup).await
    })
    .await
    .map_err(|_| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "plugin removal task failed",
        )
    })?
    .map_err(map_install_error)?;

    tracing::info!(plugin_id = %id, filename = %filename, "plugin removed via setup API");

    Ok(Json(SetupPluginDeleteResponse {
        id,
        filename,
        removed: true,
        reloaded: true,
    }))
}

fn map_install_error(err: PluginInstallError) -> ApiError {
    let status = match &err {
        PluginInstallError::InvalidUrl(_) => StatusCode::BAD_REQUEST,
        PluginInstallError::ChecksumMismatch
        | PluginInstallError::SumsUnavailable(_)
        | PluginInstallError::InvalidArchive(_)
        | PluginInstallError::NotAComponent(_)
        | PluginInstallError::IdMismatch { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        PluginInstallError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        PluginInstallError::DownloadFailed(_) => StatusCode::BAD_GATEWAY,
        PluginInstallError::IdReserved(_)
        | PluginInstallError::IdCollision(_)
        | PluginInstallError::PluginLimit
        | PluginInstallError::PluginBundled(_)
        | PluginInstallError::InstallInProgress => StatusCode::CONFLICT,
        PluginInstallError::NotFound(_) => StatusCode::NOT_FOUND,
        PluginInstallError::RolledBack(_) => StatusCode::UNPROCESSABLE_ENTITY,
        PluginInstallError::RollbackFailed | PluginInstallError::Storage(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    coded_error(status, err.code(), err.to_string(), Some(err.hint()))
}
