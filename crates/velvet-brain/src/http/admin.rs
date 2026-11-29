use super::*;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use velvet_plugins::{KNOWN_SLOTS, is_known_slot, secret_for_slot};
use velvet_proto::{
    ConnectedDeviceSummary, DeviceAuthPollRequest, DeviceAuthPollResponse, DeviceAuthStartRequest,
    DeviceAuthStartResponse, DeviceProfilePatchRequest, DiagnosticPlugin, DiagnosticsReport,
    ProviderSlotStatus, ProviderStatus, SetupSecretUpdateRequest, SetupSecretUpdateResponse,
    SetupStatusResponse, SetupTokenResponse, SetupValidateRequest, SetupValidateResponse,
};

use crate::{providers, setup::DeviceAuthError};

pub(crate) const SETUP_HEADER: header::HeaderName =
    header::HeaderName::from_static("x-velvet-setup-token");
pub(crate) const ADMIN_HEADER: header::HeaderName =
    header::HeaderName::from_static("x-velvet-admin-token");

pub(super) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1", get(index))
        .route("/api/v1/diagnostics", get(diagnostics))
        .route("/api/v1/devices", get(devices))
        .route("/api/v1/devices/{device_id}/profile", post(patch_device))
        .route("/api/v1/setup/status", get(setup_status))
        .route("/api/v1/setup/token", post(mint_token))
        .route("/api/v1/setup/secrets", post(update_secret))
        .route("/api/v1/setup/validate", post(validate_secret))
        .route("/api/v1/setup/auth/{provider}/start", post(auth_start))
        .route("/api/v1/setup/auth/{provider}/poll", post(auth_poll))
        .route("/api/v1/admin/reload", post(reload))
}

async fn index() -> Json<serde_json::Value> {
    let routes = [
        ("GET", "/health", "Liveness and loaded plugins"),
        ("GET", "/api/v1", "API discovery"),
        ("GET", "/api/v1/pairing", "Pairing metadata"),
        (
            "POST",
            "/api/v1/pairing/exchange",
            "Exchange a pairing code for a bearer token",
        ),
        (
            "POST",
            "/api/v1/identity/challenge",
            "Sign a nonce with the pinned Brain identity",
        ),
        (
            "POST",
            "/api/v1/ws/ticket",
            "Exchange a phone-remote bearer for a single-use WebSocket ticket",
        ),
        ("GET", "/api/v1/home", "Home rails"),
        ("GET", "/api/v1/discovery", "Feed categories"),
        ("GET", "/api/v1/feed/{feed}", "Paginated feed"),
        ("GET", "/api/v1/search", "Search the catalog"),
        ("GET", "/api/v1/media/{id}", "Media detail"),
        ("GET", "/api/v1/series/{tmdb_id}", "Series detail"),
        (
            "GET",
            "/api/v1/series/{tmdb_id}/season/{season}",
            "Season episodes",
        ),
        ("POST", "/api/v1/streams/resolve", "Find and rank streams"),
        ("POST", "/api/v1/streams/play", "Resolve a playable URL"),
        ("GET", "/api/v1/trailer/{kind}/{tmdb_id}", "Trailer"),
        ("POST", "/api/v1/progress", "Update watch progress"),
        (
            "POST",
            "/api/v1/progress/batch",
            "Batch update watch progress",
        ),
        (
            "POST",
            "/api/v1/devices/register",
            "Register device hardware",
        ),
        (
            "GET",
            "/api/v1/artwork/{variant}/{filename}",
            "Cached artwork",
        ),
        (
            "GET",
            "/api/v1/diagnostics",
            "Runtime details and recent stream resolves. Add ?probe=1 for live provider checks.",
        ),
        (
            "GET",
            "/api/v1/devices",
            "Registered and live devices with profiles and telemetry",
        ),
        (
            "POST",
            "/api/v1/devices/{device_id}/profile",
            "Patch a device profile",
        ),
        (
            "GET",
            "/api/v1/setup/status",
            "Public provider setup metadata",
        ),
        (
            "POST",
            "/api/v1/setup/token",
            "Mint a temporary setup token",
        ),
        (
            "POST",
            "/api/v1/setup/secrets",
            "Set or clear a provider credential",
        ),
        (
            "POST",
            "/api/v1/setup/validate",
            "Validate a supplied or configured credential",
        ),
        (
            "POST",
            "/api/v1/setup/auth/{provider}/start",
            "Start Real-Debrid or Trakt device authorization",
        ),
        (
            "POST",
            "/api/v1/setup/auth/{provider}/poll",
            "Poll device authorization",
        ),
        (
            "POST",
            "/api/v1/admin/reload",
            "Reload credentials from disk",
        ),
        ("GET", "/ws/remote", "Remote control WebSocket"),
        ("GET", "/remote", "Web remote"),
        ("GET", "/remote/{path}", "Web remote asset"),
    ];
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "api_version": "v1",
        "capabilities": ["diagnostics", "provider_probes", "secret_hot_reload", "setup_tokens",
            "device_code_auth", "device_profiles", "device_telemetry", "embedded_remote", "mdns",
            "ws_tickets", "tv_enrollment"],
        "routes": routes
            .into_iter()
            .map(|(method, path, description)| json!({ "method": method, "path": path, "description": description }))
            .collect::<Vec<_>>(),
    }))
}

pub(super) enum Access {
    Token,
    SetupToken,
    FirstRunLan,
}

pub(super) fn scoped_access(method: &Method, path: &str) -> Option<Access> {
    match (method, path) {
        (_, "/api/v1/setup/token") => Some(Access::Token),
        (_, "/api/v1/diagnostics" | "/api/v1/admin/reload") => Some(Access::SetupToken),
        (&Method::GET | &Method::HEAD, "/api/v1/devices") => Some(Access::SetupToken),
        (&Method::POST, p)
            if p.starts_with("/api/v1/devices/") && p.ends_with("/profile") =>
        {
            Some(Access::SetupToken)
        }
        (_, "/api/v1/setup/secrets" | "/api/v1/setup/validate") => Some(Access::FirstRunLan),
        (_, p) if p.starts_with("/api/v1/setup/auth/") => Some(Access::FirstRunLan),
        _ => None,
    }
}

pub(super) async fn authorize(
    state: &BrainState,
    request: &mut Request,
    access: Access,
) -> Result<(), ApiError> {
    let headers = request.headers();
    let host = request_host(request);
    if !scoped_origin_allowed(state, headers, host) {
        return Err(api_error(StatusCode::FORBIDDEN, "untrusted origin"));
    }
    if admin_token_matches(state, headers) {
        return Ok(());
    }
    if !matches!(access, Access::Token)
        && headers
            .get(&SETUP_HEADER)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|token| state.setup_token_authorized(token))
    {
        return Ok(());
    }
    // Only trust enrolled bearer tokens for admin scopes when require_auth is
    // enabled; on open LAN brains `/api/v1/pairing` exposes the pair code to
    // every caller.
    if bearer_token_matches(state, headers).await {
        return Ok(());
    }
    if matches!(access, Access::FirstRunLan)
        && !state.config.require_auth
        && !state.setup_ever_completed()
        && state.needs_setup()
        && !forwarded(headers)
        && local_authority(host)
        && request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .is_some_and(|ConnectInfo(addr)| {
                let ip = addr.ip().to_canonical();
                ip.is_loopback() || private_lan_peer(ip)
            })
    {
        return Ok(());
    }
    if matches!(access, Access::Token) {
        return Err(api_error(
            StatusCode::UNAUTHORIZED,
            "an admin token or bearer token is required",
        ));
    }
    Err(coded_error(
        StatusCode::UNAUTHORIZED,
        "SETUP_TOKEN_REQUIRED",
        "an admin, setup, or bearer token is required",
        Some("Use the first-run setup link or run velvet-brain setup-url on the Brain host."),
    ))
}

pub(super) fn admin_token_matches(state: &BrainState, headers: &HeaderMap) -> bool {
    headers
        .get(&ADMIN_HEADER)
        .is_some_and(|value| state.admin_token_authorized(value.as_bytes()))
}

/// Admin scopes accept phone-remote bearers only: TV bearers are device-bound.
pub(super) async fn bearer_token_matches(state: &BrainState, headers: &HeaderMap) -> bool {
    state.config.require_auth
        && matches!(
            bearer_role(state, headers).await,
            Some(EnrolledRole::Remote)
        )
}

pub(super) fn scoped_origin_allowed(
    state: &BrainState,
    headers: &HeaderMap,
    host: Option<&str>,
) -> bool {
    let Some(value) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = value.to_str() else {
        return false;
    };
    let origin = origin.trim();
    if configured_origins(state)
        .iter()
        .any(|o| o.eq_ignore_ascii_case(origin))
    {
        return true;
    }
    let Some(host) = host.map(str::trim).filter(|h| !h.is_empty()) else {
        return false;
    };
    let Ok(url) = reqwest::Url::parse(origin) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() {
        return false;
    }
    let Ok(req_auth) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let origin_host = match url.host() {
        Some(url::Host::Domain(d)) => d.trim_end_matches('.').to_ascii_lowercase(),
        Some(url::Host::Ipv4(v4)) => v4.to_string(),
        Some(url::Host::Ipv6(v6)) => v6.to_string(),
        None => return false,
    };
    let req_host = req_auth
        .host()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let origin_port = url.port_or_known_default();
    let req_port = req_auth
        .port_u16()
        .or_else(|| if url.scheme() == "https" { Some(443) } else { Some(80) });
    origin_host == req_host && origin_port == req_port
}

pub(super) fn host_allowed(raw: &str, state: &BrainState) -> bool {
    let Ok(authority) = raw.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    if raw.contains('@') || (raw.len() > authority.host().len() && authority.port().is_none()) {
        return false;
    }
    let req_host = authority
        .host()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if req_host == "localhost"
        || req_host.ends_with(".localhost")
        || req_host
            .strip_prefix("velvet-")
            .and_then(|host| host.strip_suffix(".local"))
            .is_some_and(|id| id.eq_ignore_ascii_case(state.brain_id()))
        || req_host
            .parse::<IpAddr>()
            .is_ok_and(|ip| match ip.to_canonical() {
                IpAddr::V4(ip) => {
                    ip.is_loopback()
                        || ip.is_private()
                        || ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1])
                }
                IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
            })
    {
        return true;
    }
    [
        state.config.lan_url.as_deref(),
        state.config.tailscale_url.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(|raw| reqwest::Url::parse(raw).ok())
    .any(|url| {
        url.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .trim_end_matches('.')
                .eq_ignore_ascii_case(&req_host)
        })
    })
}

fn local_authority(host: Option<&str>) -> bool {
    let Some(authority) = host.and_then(|raw| raw.parse::<axum::http::uri::Authority>().ok())
    else {
        return false;
    };
    let host = authority.host().trim_end_matches('.');
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || private_lan_peer(ip))
}

pub(super) fn forwarded(headers: &HeaderMap) -> bool {
    headers.contains_key(header::FORWARDED)
        || headers
            .keys()
            .any(|name| name.as_str().starts_with("x-forwarded-") || name.as_str() == "x-real-ip")
}

fn private_lan_peer(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

#[derive(Default, Deserialize)]
struct DiagnosticsQuery {
    #[serde(default)]
    probe: u8,
}

async fn diagnostics(
    State(state): State<Arc<BrainState>>,
    query: Result<Query<DiagnosticsQuery>, QueryRejection>,
) -> Result<Json<DiagnosticsReport>, ApiError> {
    let Query(query) =
        query.map_err(|_| api_error(StatusCode::BAD_REQUEST, "probe must be 0 or 1"))?;
    if query.probe > 1 {
        return Err(api_error(StatusCode::BAD_REQUEST, "probe must be 0 or 1"));
    }
    let (needs_setup, inputs) = {
        let secrets = state.secrets.read().unwrap();
        let inputs = KNOWN_SLOTS
            .iter()
            .map(|spec| {
                let key = secret_for_slot(spec.name, &secrets);
                let probe = if query.probe == 1 {
                    key.map(|key| (key.to_owned(), configured_trakt_token(spec.name, &secrets)))
                } else {
                    None
                };
                (spec, key.is_some(), probe)
            })
            .collect::<Vec<_>>();
        (
            BrainState::secrets_need_setup_for_plugins(&secrets, &state.plugins),
            inputs,
        )
    };
    let slots = futures::future::join_all(inputs.into_iter().map(|(spec, configured, probe)| {
        let http = &state.provider_http;
        async move {
            let status = match probe {
                Some((key, token)) => {
                    providers::validate(http, spec.name, &key, token.as_deref(), None).await
                }
                None if configured => ProviderStatus::Unchecked,
                None => ProviderStatus::Missing,
            };
            ProviderSlotStatus {
                slot: spec.name.into(),
                configured,
                label: spec.label.into(),
                role: spec.role.into(),
                status,
            }
        }
    }))
    .await;
    let pairing = state.pairing_info();
    Ok(Json(DiagnosticsReport {
        version: env!("CARGO_PKG_VERSION").into(),
        brain_name: state.config.name.clone(),
        uptime_secs: state.started.elapsed().as_secs(),
        lan_url: pairing.lan_url,
        tailscale_url: pairing.tailscale_url,
        require_auth: state.config.require_auth,
        needs_setup,
        ranker: velvet_ranker::kernel_engine_name().into(),
        plugins: state
            .plugins
            .loaded_plugins()
            .into_iter()
            .map(|plugin| DiagnosticPlugin {
                id: plugin.id,
                name: plugin.name,
                version: plugin.version,
                roles: plugin.roles,
            })
            .collect(),
        slots,
        devices: state.hub.list_devices(),
        recent_resolves: state.resolve_traces(),
    }))
}

async fn devices(State(state): State<Arc<BrainState>>) -> Json<Vec<ConnectedDeviceSummary>> {
    Json(state.hub.list_devices())
}

async fn patch_device(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
    payload: Result<Json<DeviceProfilePatchRequest>, JsonRejection>,
) -> Result<Json<DeviceProfile>, ApiError> {
    let mut patch = payload_body(payload)?;
    if !crate::remote::valid_device_field(&id) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid device ID"));
    }
    for field in [&mut patch.name, &mut patch.model].into_iter().flatten() {
        if !crate::remote::valid_device_field(field) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "device name and model must contain 1 to 128 bytes without control characters",
            ));
        }
        *field = field.trim().to_owned();
    }
    if [patch.max_width, patch.max_height, patch.max_bitrate_mbps].contains(&Some(0)) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "device dimensions and bitrate must be positive",
        ));
    }
    state
        .update_device_profile(&id, patch)
        .await
        .map_err(|_| internal("could not update device profile"))?
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "device is not registered"))
}

async fn setup_status(State(state): State<Arc<BrainState>>) -> Json<SetupStatusResponse> {
    Json(state.setup_status())
}

async fn mint_token(
    State(state): State<Arc<BrainState>>,
) -> Result<Json<SetupTokenResponse>, ApiError> {
    state
        .mint_setup_token()
        .map(Json)
        .map_err(|_| internal("could not mint setup token"))
}

async fn update_secret(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<SetupSecretUpdateRequest>, JsonRejection>,
) -> Result<Json<SetupSecretUpdateResponse>, ApiError> {
    let request = payload_body(payload)?;
    check_slot(&request.slot)?;
    let value = match (request.clear, request.value) {
        (true, None | Some(None)) => None,
        (false, Some(value)) => value,
        _ => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "send a credential value or set clear=true",
            ));
        }
    };
    if value.as_deref().is_some_and(|v| {
        let v = v.trim();
        v.len() > 8192 || v.chars().any(char::is_control)
    }) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid credential format",
        ));
    }
    let validated = if request.validate {
        let key = value
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .ok_or_else(|| {
                api_error(
                    StatusCode::BAD_REQUEST,
                    "validation requires a credential value",
                )
            })?;
        let status =
            providers::validate_provider_slot(&state.provider_http, &request.slot, key).await;
        if status != ProviderStatus::Ok {
            return Err(validation_error(status));
        }
        Some(true)
    } else {
        None
    };
    // Finish revocation even if the HTTP client disconnects during the disk write.
    tokio::spawn(async move {
        let persist = request.persist;
        let state_for_write = state.clone();
        let response = tokio::task::spawn_blocking(move || {
            state_for_write.update_secret_slot(&request.slot, value, persist)?;
            Ok::<_, anyhow::Error>(Json(SetupSecretUpdateResponse {
                configured: state_for_write.has_secret(&request.slot),
                slot: request.slot,
                persisted: persist,
                validated,
                needs_setup: state_for_write.needs_setup(),
            }))
        })
        .await
        .map_err(|_| internal("could not update credentials"))?
        .map_err(|_| internal("could not update credentials"))?;
        if persist {
            state.persist_setup_completed_if_ready().await;
        }
        Ok(response)
    })
    .await
    .map_err(|_| internal("could not update credentials"))?
}

async fn validate_secret(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<SetupValidateRequest>, JsonRejection>,
) -> Result<Json<SetupValidateResponse>, ApiError> {
    let request = payload_body(payload)?;
    check_slot(&request.slot)?;
    let (value, token) = match request.value {
        Some(key) => (Some(key), None),
        None => {
            let secrets = state.secrets.read().unwrap();
            (
                secret_for_slot(&request.slot, &secrets).map(str::to_owned),
                configured_trakt_token(&request.slot, &secrets),
            )
        }
    };
    let status = match value.as_deref().map(str::trim) {
        Some(value) if value.len() <= 8192 && !value.chars().any(char::is_control) => {
            providers::validate(
                &state.provider_http,
                &request.slot,
                value,
                token.as_deref(),
                None,
            )
            .await
        }
        Some(_) => ProviderStatus::Invalid,
        None => ProviderStatus::Missing,
    };
    Ok(Json(SetupValidateResponse {
        slot: request.slot,
        valid: status == ProviderStatus::Ok,
        status,
    }))
}

fn configured_trakt_token(slot: &str, secrets: &velvet_plugins::SecretConfig) -> Option<String> {
    (slot == "trakt")
        .then(|| secret_for_slot("trakt_access_token", secrets).map(str::to_owned))
        .flatten()
}

fn validation_error(status: ProviderStatus) -> ApiError {
    let (http_status, message, hint) = if status == ProviderStatus::Unreachable {
        (
            StatusCode::BAD_GATEWAY,
            "provider validation was unavailable",
            "Retry when the provider is reachable.",
        )
    } else {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "the provider rejected this credential",
            "Check the credential in the provider's account settings.",
        )
    };
    coded_error(http_status, "VALIDATION_FAILED", message, Some(hint))
}

async fn auth_start(
    State(state): State<Arc<BrainState>>,
    AxumPath(provider): AxumPath<String>,
    payload: Result<Json<DeviceAuthStartRequest>, JsonRejection>,
) -> Result<Json<DeviceAuthStartResponse>, ApiError> {
    let request = match payload {
        Err(JsonRejection::MissingJsonContentType(_)) => DeviceAuthStartRequest::default(),
        value => payload_body(value)?,
    };
    state
        .start_device_auth(&provider, request)
        .await
        .map(Json)
        .map_err(auth_error)
}

async fn auth_poll(
    State(state): State<Arc<BrainState>>,
    AxumPath(provider): AxumPath<String>,
    payload: Result<Json<DeviceAuthPollRequest>, JsonRejection>,
) -> Result<Json<DeviceAuthPollResponse>, ApiError> {
    let request = payload_body(payload)?;
    state
        .poll_device_auth(&provider, &request.session_id)
        .await
        .map(Json)
        .map_err(auth_error)
}

async fn reload(
    State(state): State<Arc<BrainState>>,
) -> Result<Json<SetupStatusResponse>, ApiError> {
    let state_for_reload = state.clone();
    let response = tokio::task::spawn_blocking(move || {
        state_for_reload
            .reload_secrets_from_disk()
            .map_err(|_| internal("could not reload credentials"))?;
        Ok(Json(state_for_reload.setup_status()))
    })
    .await
    .map_err(|_| internal("could not reload credentials"))??;
    state.persist_setup_completed_if_ready().await;
    Ok(response)
}

fn auth_error(err: DeviceAuthError) -> ApiError {
    match err {
        DeviceAuthError::InvalidProvider => {
            invalid_slot("provider does not support device authorization")
        }
        DeviceAuthError::TraktCredentials => api_error(
            StatusCode::BAD_REQUEST,
            "Trakt device authorization requires an application client ID and client secret",
        ),
        DeviceAuthError::Capacity => api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many active device authorization sessions",
        ),
        DeviceAuthError::Upstream => coded_error(
            StatusCode::BAD_GATEWAY,
            "VALIDATION_FAILED",
            "provider device authorization request failed",
            Some("Retry while the code is active."),
        ),
        DeviceAuthError::Storage => internal("could not save authorized credential"),
    }
}

fn payload_body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    payload
        .map(|Json(value)| value)
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid JSON request body"))
}

fn check_slot(slot: &str) -> Result<(), ApiError> {
    if is_known_slot(slot) {
        Ok(())
    } else {
        Err(invalid_slot("unknown provider slot"))
    }
}

fn invalid_slot(message: &str) -> ApiError {
    coded_error(
        StatusCode::BAD_REQUEST,
        "INVALID_SLOT",
        message,
        Some("See GET /api/v1/setup/status for supported slots."),
    )
}

fn internal(message: &str) -> ApiError {
    api_error(StatusCode::INTERNAL_SERVER_ERROR, message)
}
