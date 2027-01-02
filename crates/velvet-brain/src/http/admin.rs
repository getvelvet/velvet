use super::*;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use velvet_plugins::{
    AddonError, AddonUrl, KNOWN_SLOTS, MAX_ADDON_TIMEOUT_MS, MAX_ADDONS, MIN_ADDON_TIMEOUT_MS,
    NetworkScope, StreamSample, addon_id_from_name, addon_timeout, is_known_slot,
    is_reserved_addon_id, normalize_addon_url, sanitize_label, secret_for_slot, valid_addon_id,
};
use velvet_proto::{
    ConnectedDeviceSummary, DeviceAuthPollRequest, DeviceAuthPollResponse, DeviceAuthStartRequest,
    DeviceAuthStartResponse, DeviceProfilePatchRequest, DiagnosticPlugin, DiagnosticsReport,
    ProviderSlotStatus, ProviderStatus, SetupAddonUpdateRequest, SetupAddonUpdateResponse,
    SetupAddonValidateRequest, SetupAddonValidateResponse, SetupAddonsResponse,
    SetupSecretUpdateRequest, SetupSecretUpdateResponse, SetupStatusResponse, SetupTokenResponse,
    SetupValidateRequest, SetupValidateResponse,
};

use crate::{AddonChange, AddonChangeError, providers, setup::DeviceAuthError};

pub(crate) const SETUP_HEADER: header::HeaderName =
    header::HeaderName::from_static("x-velvet-setup-token");
pub(crate) const ADMIN_HEADER: header::HeaderName =
    header::HeaderName::from_static("x-velvet-admin-token");

pub(super) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1", get(index))
        .route("/api/v1/diagnostics", get(diagnostics))
        .route(
            "/api/v1/streams/lan/telemetry",
            get(lan_readahead_telemetry),
        )
        .route("/api/v1/devices", get(devices))
        .route(
            "/api/v1/devices/{device_id}",
            axum::routing::delete(delete_device),
        )
        .route("/api/v1/devices/{device_id}/profile", post(patch_device))
        .route("/api/v1/setup/status", get(setup_status))
        .route("/api/v1/setup/token", post(mint_token))
        .route("/api/v1/pairing/link", post(mint_pairing_link))
        .route("/api/v1/setup/secrets", post(update_secret))
        .route("/api/v1/setup/validate", post(validate_secret))
        .route("/api/v1/setup/auth/{provider}/start", post(auth_start))
        .route("/api/v1/setup/auth/{provider}/poll", post(auth_poll))
        .route("/api/v1/setup/addons", get(list_addons).post(update_addon))
        .route("/api/v1/setup/addons/validate", post(validate_addon))
        .merge(super::setup_addon_import::routes())
        .merge(crate::adapters::admin_routes())
        .route("/api/v1/admin/reload", post(reload))
        .merge(super::setup_libraries::routes())
        .merge(super::setup_plugins::routes())
}

async fn lan_readahead_telemetry(State(state): State<Arc<BrainState>>) -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(state.lan_ignition.telemetry_snapshot()),
    )
}

async fn index() -> Json<serde_json::Value> {
    let routes = [
        ("GET", "/health", "Liveness and loaded plugins"),
        ("GET", "/api/v1", "API discovery"),
        ("GET", "/api/v1/pairing", "Pairing metadata"),
        (
            "GET",
            "/api/v1/pairing/qr.svg",
            "Web remote pairing QR code (SVG)",
        ),
        (
            "POST",
            "/api/v1/pairing/link",
            "Mint a short-lived single-use browser pairing link",
        ),
        (
            "POST",
            "/api/v1/pairing/exchange",
            "Exchange a pairing code or link token for a bearer token",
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
        (
            "GET",
            "/api/v1/discovery",
            "Feed categories; with lens parameters, one lens page",
        ),
        ("POST", "/api/v1/discovery", "Run a lens (JSON body)"),
        ("GET", "/api/v1/discovery/lenses", "Lens presets"),
        (
            "GET",
            "/api/v1/anime/discovery",
            "Anime-native discovery catalog",
        ),
        (
            "GET",
            "/api/v1/works/by-media/{media_id}",
            "Work detail + Franchise Spine by media id",
        ),
        (
            "GET",
            "/api/v1/works/{work_id}",
            "Work detail + Franchise Spine",
        ),
        ("GET", "/api/v1/works/{work_id}/units", "Work unit slice"),
        (
            "GET",
            "/api/v1/works/{work_id}/units/{unit}/timeline",
            "Work unit structural timeline (chapters, AniSkip, stinger guard)",
        ),
        (
            "POST",
            "/api/v1/works/{work_id}/units/{unit}/timeline",
            "Submit client chapters and duration for work unit timeline",
        ),
        (
            "GET",
            "/api/v1/works/{work_id}/prefs",
            "Per-work playback preferences (audio_mode)",
        ),
        (
            "POST",
            "/api/v1/works/{work_id}/prefs",
            "Set per-work playback preferences (audio_mode)",
        ),
        ("GET", "/api/v1/feed/{feed}", "Paginated feed"),
        (
            "GET",
            "/api/v1/library/facets",
            "Genres, tags and sources a Library section can be filtered by",
        ),
        (
            "GET",
            "/api/v1/library/collection/{id}",
            "The playable videos behind a Library folder card",
        ),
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
        (
            "GET",
            "/api/v1/local/libraries",
            "List host-configured local library status",
        ),
        (
            "POST",
            "/api/v1/local/rescan",
            "Rescan host-configured local libraries",
        ),
        (
            "POST",
            "/api/v1/local/revoke",
            "Revoke a local media or subtitle ticket",
        ),
        (
            "GET",
            "/api/v1/local/unmatched",
            "List unmatched playable local files",
        ),
        ("GET", "/api/v1/trailer/{kind}/{tmdb_id}", "Trailer"),
        ("GET", "/api/v1/trailer/{kind}/{tmdb_id}/stream", "Trailer stream"),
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
            "/api/v1/system/status",
            "Cached provider health and service status",
        ),
        (
            "GET",
            "/api/v1/system/update",
            "Cached release update status (read-only; never triggers outbound requests)",
        ),
        (
            "GET",
            "/api/v1/diagnostics",
            "Runtime details and recent stream resolves. Add ?probe=1 for live provider checks.",
        ),
        (
            "GET",
            "/api/v1/streams/lan/telemetry",
            "LAN parallel-range read-ahead proxy telemetry and memory accounting.",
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
            "GET",
            "/api/v1/setup/addons",
            "Custom Stremio addons (id, label, origin; never URLs)",
        ),
        (
            "POST",
            "/api/v1/setup/addons",
            "Add, update, or remove a public custom Stremio addon",
        ),
        (
            "POST",
            "/api/v1/setup/addons/validate",
            "Check a custom addon's manifest and sample its streams",
        ),
        (
            "POST",
            "/api/v1/setup/addons/aiomanager/preview",
            "Fetch a display-safe preview of addons from an AIOManager Hydra endpoint",
        ),
        (
            "POST",
            "/api/v1/setup/addons/aiomanager/import",
            "Import selected addons from an ephemeral AIOManager preview session",
        ),
        (
            "GET",
            "/api/v1/setup/local-libraries",
            "List configured local libraries with OS diagnostics and item counts",
        ),
        (
            "POST",
            "/api/v1/setup/local-libraries/test",
            "Pre-flight test a candidate local library folder with OS-specific diagnostics",
        ),
        (
            "POST",
            "/api/v1/setup/local-libraries",
            "Add a local library atomically and hot-reload the scanner",
        ),
        (
            "PATCH",
            "/api/v1/setup/local-libraries/{id}",
            "Update or toggle a local library atomically and hot-reload the scanner",
        ),
        (
            "DELETE",
            "/api/v1/setup/local-libraries/{id}",
            "Remove a local library atomically (preserving watch history)",
        ),
        (
            "POST",
            "/api/v1/setup/local-libraries/{id}/rescan",
            "Trigger a single-flight targeted rescan for one local library",
        ),
        (
            "POST",
            "/api/v1/setup/local-libraries/files/{file_id}/match",
            "Manually set or clear the catalog identity of an indexed local file",
        ),
        (
            "GET",
            "/api/v1/setup/plugins",
            "List installed and loaded Wasm plugins",
        ),
        (
            "POST",
            "/api/v1/setup/plugins/install",
            "Install a SHA-256-verified HTTPS Wasm plugin or pack with hot-reload and rollback",
        ),
        (
            "DELETE",
            "/api/v1/setup/plugins/{id}",
            "Remove an installed third-party Wasm plugin and hot-reload",
        ),
        (
            "GET",
            "/api/v1/setup/adapters",
            "Media-server adapters (Jellyfin, Plex, WebDAV; display-safe origin & status, never credentials)",
        ),
        (
            "POST",
            "/api/v1/setup/adapters",
            "Add, update, or remove a public media-server adapter",
        ),
        (
            "POST",
            "/api/v1/setup/adapters/validate",
            "Validate a media-server adapter connection",
        ),
        (
            "POST",
            "/api/v1/setup/adapters/{id}/sync",
            "Trigger an inventory sync for one configured media-server adapter",
        ),
        (
            "POST",
            "/api/v1/adapters/revoke",
            "Revoke a signed adapter media, subtitle, or artwork ticket",
        ),
        (
            "POST",
            "/api/v1/admin/reload",
            "Reload credentials, plugins (?plugins=1), or local libraries (?libraries=1) from disk",
        ),
        ("GET", "/ws/remote", "Remote control WebSocket"),
        ("GET", "/", "Web remote"),
        ("GET", "/remote", "Web remote"),
        ("GET", "/remote/{path}", "Web remote asset"),
    ];
    Json(json!({
        "version": env!("VELVET_VERSION"),
        "api_version": "v1",
        "capabilities": ["diagnostics", "provider_probes", "secret_hot_reload", "setup_tokens",
            "device_code_auth", "device_profiles", "device_telemetry", "embedded_remote", "mdns",
            "ws_tickets", "tv_enrollment", "custom_addons", "aiomanager_import", "media_adapters",
            "update_check", "local_libraries_setup", "verified_plugin_install"],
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
        // Public setup metadata stays auth-exempt so the browser setup shell can render.
        (&Method::GET | &Method::HEAD, "/api/v1/setup/status") => None,
        (_, "/api/v1/setup/token" | "/api/v1/pairing/link") => Some(Access::Token),
        (_, "/api/v1/diagnostics" | "/api/v1/streams/lan/telemetry") => Some(Access::SetupToken),
        (_, "/api/v1/setup/secrets" | "/api/v1/setup/validate") => Some(Access::FirstRunLan),
        (_, p) if p == "/api/v1/setup/auth" || p.starts_with("/api/v1/setup/auth/") => {
            Some(Access::FirstRunLan)
        }
        // Deny-by-default for all other /api/v1/setup/* and /api/v1/admin/* endpoints
        // (including addons, adapters, local-libraries, plugins, and admin reload): never reachable
        // via the open first-run LAN path.
        (_, p)
            if p == "/api/v1/setup"
                || p.starts_with("/api/v1/setup/")
                || p == "/api/v1/admin"
                || p.starts_with("/api/v1/admin/") =>
        {
            Some(Access::SetupToken)
        }
        (&Method::GET | &Method::HEAD, "/api/v1/devices") => Some(Access::SetupToken),
        (&Method::DELETE, p) if p.starts_with("/api/v1/devices/") => Some(Access::SetupToken),
        (&Method::POST, p) if p.starts_with("/api/v1/devices/") && p.ends_with("/profile") => {
            Some(Access::SetupToken)
        }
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
    let path = request.uri().path();
    let mutation = !matches!(*request.method(), Method::GET | Method::HEAD);
    let protected =
        mutation || path.starts_with("/api/v1/setup/") || path.starts_with("/api/v1/admin/");
    let guardian = if protected || headers.contains_key(header::AUTHORIZATION) {
        crate::profiles::guardian_length(state).await?
    } else {
        None
    };
    // No credential opens setup for a TV that is on a restricted profile.
    if let Some(length) = guardian
        && let Some(EnrolledRole::Tv(id)) = bearer_role(state, headers).await
        && state.profile_for_device(&id).await.is_restricted()
    {
        return Err(crate::profiles::required("household", length));
    }
    if admin_token_matches(state, headers)
        || !matches!(access, Access::Token) && setup_token_header_matches(state, headers)
    {
        return Ok(());
    }
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| *addr);
    // Only trust enrolled bearer tokens for admin scopes when require_auth is
    // enabled; on open LAN brains `/api/v1/pairing` exposes the pair code to
    // every caller.
    let authorized = bearer_token_matches(state, headers).await
        || matches!(access, Access::FirstRunLan)
            && first_run_lan_allowed(state, headers, host, peer);
    // Answer 401 before the PIN gate, so that a caller without a credential never
    // learns whether a Guardian PIN exists. An unlock token isn't a credential.
    if !authorized {
        return Err(if matches!(access, Access::Token) {
            api_error(
                StatusCode::UNAUTHORIZED,
                "an admin token or bearer token is required",
            )
        } else {
            setup_credential_required()
        });
    }
    // Paired phones and first-run LAN callers also need the Guardian PIN.
    if let Some(length) = guardian
        && protected
        && !privileged(state, headers)
        && !crate::profiles::granted(state, headers, "household")
    {
        return Err(crate::profiles::required("household", length));
    }
    Ok(())
}

pub(crate) fn setup_credential_required() -> ApiError {
    coded_error(
        StatusCode::UNAUTHORIZED,
        "SETUP_TOKEN_REQUIRED",
        "an admin, setup, or bearer token is required",
        Some("Use the first-run setup link or run velvet-brain setup-url on the Brain host."),
    )
}

/// True when the caller holds a credential for first-run setup routes: an admin
/// or setup token, a paired phone on a `require_auth` Brain, or an open first-run
/// LAN connection. A Guardian PIN grant never counts.
pub(crate) async fn setup_authorized(
    state: &BrainState,
    headers: &HeaderMap,
    uri: &axum::http::Uri,
    peer: Option<SocketAddr>,
) -> bool {
    let host = host_from_parts(headers, uri);
    scoped_origin_allowed(state, headers, host)
        && (privileged(state, headers)
            || bearer_token_matches(state, headers).await
            || first_run_lan_allowed(state, headers, host, peer))
}

fn setup_token_header_matches(state: &BrainState, headers: &HeaderMap) -> bool {
    headers
        .get(&SETUP_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|token| state.setup_token_authorized(token))
}

fn first_run_lan_allowed(
    state: &BrainState,
    headers: &HeaderMap,
    host: Option<&str>,
    peer: Option<SocketAddr>,
) -> bool {
    !state.config.require_auth
        && !state.setup_ever_completed()
        && state.needs_setup()
        && !super::forwarded(headers)
        && local_authority(host)
        && peer.is_some_and(|addr| {
            let ip = addr.ip().to_canonical();
            ip.is_loopback() || private_lan_peer(ip)
        })
}

fn host_from_parts<'a>(headers: &'a HeaderMap, uri: &'a axum::http::Uri) -> Option<&'a str> {
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| uri.authority().map(axum::http::uri::Authority::as_str))
}

pub(crate) fn privileged(state: &BrainState, headers: &HeaderMap) -> bool {
    admin_token_matches(state, headers) || setup_token_header_matches(state, headers)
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
    let req_port = req_auth.port_u16().or_else(|| {
        if url.scheme() == "https" {
            Some(443)
        } else {
            Some(80)
        }
    });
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
        || state
            .mdns_host()
            .is_some_and(|active| active.eq_ignore_ascii_case(&req_host))
        || state
            .tailscale_dns_name()
            .is_some_and(|active| active.eq_ignore_ascii_case(&req_host))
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
    headers: HeaderMap,
    query: Result<Query<DiagnosticsQuery>, QueryRejection>,
) -> Result<Json<DiagnosticsReport>, ApiError> {
    let Query(query) =
        query.map_err(|_| api_error(StatusCode::BAD_REQUEST, "probe must be 0 or 1"))?;
    if query.probe > 1 {
        return Err(api_error(StatusCode::BAD_REQUEST, "probe must be 0 or 1"));
    }
    let guardian_locked = crate::profiles::guardian_length(&state).await?.is_some()
        && !privileged(&state, &headers)
        && !crate::profiles::granted(&state, &headers, "household");
    let p = state.content_profile().await?;
    let restricted = p.is_restricted() || !crate::parental::external_sources_allowed(&p);
    let guardian_locked = guardian_locked || restricted;
    let allow_probe = query.probe == 1 && !guardian_locked;
    let (needs_setup, inputs) = {
        let secrets = state.secrets.read().unwrap_or_else(|e| e.into_inner());
        let inputs = KNOWN_SLOTS
            .iter()
            .map(|spec| {
                let key = secret_for_slot(spec.name, &secrets);
                (spec, key.is_some())
            })
            .collect::<Vec<_>>();
        (
            !state.has_local_libraries()
                && !state.adapters.has_enabled_adapters()
                && BrainState::secrets_need_setup_for_plugins(&secrets, &state.plugins),
            inputs,
        )
    };
    let addons = async {
        let granted = if allow_probe {
            // Diagnostics probes share the addon probe budget, so they
            // cannot bypass the validation rate limit.
            state.take_addon_probes(state.plugins.active_addon_count())
        } else {
            0
        };
        state.plugins.diagnose_addons(granted).await
    };
    let slots = futures::future::join_all(inputs.into_iter().map(|(spec, configured)| {
        let state = &state;
        async move {
            let status = if !configured {
                ProviderStatus::Missing
            } else if allow_probe {
                state
                    .manual_probe_status(spec.name, spec.role == "debrid")
                    .await
            } else {
                ProviderStatus::Unchecked
            };
            let (mut health, subscription) = state.health.snapshot(spec.name);
            if guardian_locked
                && matches!(
                    health.state,
                    velvet_proto::HealthState::Expired | velvet_proto::HealthState::QuotaExceeded
                )
            {
                health.state = velvet_proto::HealthState::Degraded;
            }
            ProviderSlotStatus {
                runtime_health: configured.then_some(health),
                subscription: subscription.filter(|_| configured && !guardian_locked),
                slot: spec.name.into(),
                configured,
                label: spec.label.into(),
                role: spec.role.into(),
                status,
                // Account identity belongs only in authenticated setup.
                account: None,
            }
        }
    }));
    let adapters_fut = state.adapters.describe_all(&state.db, allow_probe);
    let (slots, addons, adapters, ffmpeg) = tokio::join!(slots, addons, adapters_fut, async {
        state.watch.ffmpeg().await.map(|info| info.version.clone())
    });
    let pairing = state.pairing_info();
    Ok(Json(DiagnosticsReport {
        version: env!("VELVET_VERSION").into(),
        brain_name: state.config.name.clone(),
        uptime_secs: state.started.elapsed().as_secs(),
        lan_url: pairing.lan_url,
        tailscale_url: pairing.tailscale_url,
        tailscale_name_url: pairing.tailscale_name_url,
        require_auth: state.config.require_auth,
        needs_setup,
        ranker: velvet_ranker::kernel_engine_name().into(),
        plugins: state
            .plugins
            .loaded_plugins()
            .into_iter()
            .filter(|plugin| {
                !restricted
                    || !plugin
                        .roles
                        .iter()
                        .any(|r| matches!(r.as_str(), "debrid" | "scraper"))
            })
            .map(|plugin| DiagnosticPlugin {
                id: plugin.id,
                name: plugin.name,
                version: plugin.version,
                roles: plugin.roles,
            })
            .collect(),
        slots: slots
            .into_iter()
            .filter(|s| !restricted || s.role != "debrid")
            .collect(),
        devices: state.hub.list_devices(),
        recent_resolves: state.resolve_traces(),
        builtin_scrapers: state.plugins.builtin_scrapers_enabled(),
        addons: if restricted { Vec::new() } else { addons },
        adapters,
        ffmpeg,
        update: Some(state.update_checker.snapshot()),
    }))
}

async fn devices(State(state): State<Arc<BrainState>>) -> Json<Vec<ConnectedDeviceSummary>> {
    Json(state.hub.list_devices())
}

async fn delete_device(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if !crate::remote::valid_device_field(&id) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid device ID"));
    }
    match state
        .remove_offline_device(&id)
        .await
        .map_err(|_| internal("could not remove device"))?
    {
        crate::RemoveDeviceOutcome::Removed => Ok(Json(
            serde_json::json!({ "device_id": id, "removed": true }),
        )),
        crate::RemoveDeviceOutcome::Online => Err(coded_error(
            StatusCode::CONFLICT,
            "DEVICE_ONLINE",
            "cannot remove a TV while it is online",
            Some("Close Velvet on that TV first, then remove it."),
        )),
        crate::RemoveDeviceOutcome::NotFound => {
            Err(api_error(StatusCode::NOT_FOUND, "device is not registered"))
        }
    }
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

async fn setup_status(
    State(state): State<Arc<BrainState>>,
    connect: Option<axum::extract::Extension<ConnectInfo<SocketAddr>>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> impl IntoResponse {
    let mut status = state.setup_status();
    let guardian = match crate::profiles::guardian_length(&state).await {
        Ok(value) => value,
        Err(err) => return err.into_response(),
    };
    if let Some(length) = guardian
        && let Some(EnrolledRole::Tv(id)) = bearer_role(&state, &headers).await
        && state.profile_for_device(&id).await.is_restricted()
    {
        return crate::profiles::required("household", length).into_response();
    }
    let host = host_from_parts(&headers, &uri);
    let peer = connect.map(|axum::extract::Extension(ConnectInfo(addr))| addr);
    let first_run_open = first_run_lan_allowed(&state, &headers, host, peer);
    let authorized = setup_authorized(&state, &headers, &uri, peer).await;
    let pin_open = guardian.is_none()
        || privileged(&state, &headers)
        || crate::profiles::granted(&state, &headers, "household");
    // A caller who is authorized but PIN-locked needs the PIN, not a setup token.
    status.setup_token_required = !first_run_open && (pin_open || !authorized);
    status.setup_unlocked = authorized && pin_open;
    if status.setup_unlocked {
        state.warm_trakt_account_if_missing();
    } else {
        // Never expose cached account identity (username, name, avatar, VIP/private)
        // or trigger upstream Trakt requests for unauthenticated or PIN-locked callers.
        for slot in &mut status.slots {
            slot.account = None;
        }
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(status)).into_response()
}

async fn mint_token(
    State(state): State<Arc<BrainState>>,
) -> Result<Json<SetupTokenResponse>, ApiError> {
    state
        .mint_setup_token()
        .map(Json)
        .map_err(|_| internal("could not mint setup token"))
}

async fn mint_pairing_link(
    State(state): State<Arc<BrainState>>,
) -> Result<impl IntoResponse, ApiError> {
    match state.mint_pairing_link() {
        Ok(link) => Ok(([(header::CACHE_CONTROL, "no-store")], Json(link))),
        Err(crate::PairingError::AuthDisabled) => {
            let remote_url = state.pairing_info().remote_url;
            Err(coded_error(
                StatusCode::CONFLICT,
                "AUTH_NOT_REQUIRED",
                "pairing links are only needed when require_auth is enabled",
                Some(&format!(
                    "Authentication is disabled on this Brain; open {remote_url} directly."
                )),
            ))
        }
        Err(_) => Err(internal("could not mint pairing link")),
    }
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
        let is_trakt = request.slot == "trakt";
        let sign_out_only = is_trakt && request.clear && request.session_only;
        let state_for_write = state.clone();
        let response = tokio::task::spawn_blocking(move || {
            if sign_out_only {
                state_for_write.clear_trakt_session(persist)?;
            } else {
                state_for_write.update_secret_slot(&request.slot, value, persist)?;
            }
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
        if is_trakt {
            state.set_trakt_account(None).await;
        }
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
    let using_stored = request.value.is_none();
    let mut already_rotated = false;
    let (mut value, mut token) = match request.value {
        Some(key) => (Some(key), None),
        None => {
            if request.slot == "trakt" {
                let prev_tok = {
                    let secrets = state.secrets.read().unwrap_or_else(|e| e.into_inner());
                    configured_trakt_token("trakt", &secrets)
                };
                if let Some((client_id, access_token)) =
                    state.refresh_trakt_token_if_needed(None).await
                {
                    already_rotated = prev_tok.as_deref() != Some(access_token.as_str());
                    (Some(client_id), Some(access_token))
                } else {
                    let secrets = state.secrets.read().unwrap_or_else(|e| e.into_inner());
                    (
                        secret_for_slot(&request.slot, &secrets).map(str::to_owned),
                        configured_trakt_token(&request.slot, &secrets),
                    )
                }
            } else if request.slot == "realdebrid" {
                let prev_tok = {
                    let secrets = state.secrets.read().unwrap_or_else(|e| e.into_inner());
                    secret_for_slot("realdebrid", &secrets).map(str::to_owned)
                };
                if let Some(access_token) = state
                    .refresh_realdebrid_token_if_needed(
                        crate::setup::RealDebridRefreshTrigger::OnDemand,
                    )
                    .await
                {
                    already_rotated = prev_tok.as_deref() != Some(access_token.as_str());
                    (Some(access_token), None)
                } else {
                    let secrets = state.secrets.read().unwrap_or_else(|e| e.into_inner());
                    (
                        secret_for_slot(&request.slot, &secrets).map(str::to_owned),
                        None,
                    )
                }
            } else {
                let secrets = state.secrets.read().unwrap_or_else(|e| e.into_inner());
                (
                    secret_for_slot(&request.slot, &secrets).map(str::to_owned),
                    configured_trakt_token(&request.slot, &secrets),
                )
            }
        }
    };
    let base_override = match request.slot.as_str() {
        "trakt" => Some(state.trakt_api_base()),
        "realdebrid" => Some(state.realdebrid_api_base()),
        _ => None,
    };
    let (mut status, mut account) = match value.as_deref().map(str::trim) {
        Some(value) if value.len() <= 8192 && !value.chars().any(char::is_control) => {
            providers::validate_with_account(
                &state.provider_http,
                &request.slot,
                value,
                token.as_deref(),
                base_override.as_deref(),
            )
            .await
        }
        Some(_) => (ProviderStatus::Invalid, None),
        None => (ProviderStatus::Missing, None),
    };
    if using_stored
        && !already_rotated
        && request.slot == "trakt"
        && status == ProviderStatus::Invalid
        && let Some(ref prev_tok) = token
        && let Some((cid2, tok2)) = state.refresh_trakt_token_if_needed(Some(prev_tok)).await
        && &tok2 != prev_tok
    {
        value = Some(cid2);
        token = Some(tok2);
        let retry = providers::validate_with_account(
            &state.provider_http,
            "trakt",
            value.as_deref().unwrap_or(""),
            token.as_deref(),
            base_override.as_deref(),
        )
        .await;
        status = retry.0;
        account = retry.1;
    } else if using_stored
        && !already_rotated
        && request.slot == "realdebrid"
        && status == ProviderStatus::Invalid
        && let Some(ref prev_tok) = value
        && let Some(tok2) = state
            .refresh_realdebrid_token_if_needed(crate::setup::RealDebridRefreshTrigger::Forced(
                prev_tok,
            ))
            .await
        && &tok2 != prev_tok
    {
        value = Some(tok2);
        let retry = providers::validate_with_account(
            &state.provider_http,
            "realdebrid",
            value.as_deref().unwrap_or(""),
            None,
            base_override.as_deref(),
        )
        .await;
        status = retry.0;
        account = retry.1;
    }
    if using_stored
        && request.slot == "trakt"
        && status == ProviderStatus::Ok
        && let (Some(cid), Some(tok), Some(acct)) =
            (value.as_deref(), token.as_deref(), account.as_ref())
    {
        let fp = crate::setup::trakt_session_fingerprint(cid.trim(), tok);
        state
            .set_trakt_account_for_session(Some(&fp), Some(acct.clone()))
            .await;
    }
    Ok(Json(SetupValidateResponse {
        slot: request.slot,
        valid: status == ProviderStatus::Ok,
        status,
        account,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReloadQuery {
    #[serde(default)]
    plugins: u8,
    #[serde(default)]
    libraries: u8,
}

async fn reload(
    State(state): State<Arc<BrainState>>,
    connect: Option<axum::extract::Extension<ConnectInfo<SocketAddr>>>,
    uri: axum::http::Uri,
    query: Result<Query<ReloadQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Json<SetupStatusResponse>, ApiError> {
    let host = host_from_parts(&headers, &uri);
    let peer = connect.map(|axum::extract::Extension(ConnectInfo(addr))| addr);
    let unlocked_status = |state: &BrainState| {
        let mut status = state.setup_status();
        status.setup_token_required = !first_run_lan_allowed(state, &headers, host, peer);
        status.setup_unlocked = true;
        Json(status)
    };
    let Query(query) = query.map_err(|_| {
        api_error(
            StatusCode::BAD_REQUEST,
            "reload query accepts only plugins=0|1 or libraries=0|1",
        )
    })?;
    if query.plugins > 1 || query.libraries > 1 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "plugins and libraries must be 0 or 1",
        ));
    }
    if query.plugins == 1 && query.libraries == 1 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "specify at most one of plugins=1 or libraries=1",
        ));
    }
    if query.plugins == 1 {
        if !admin_token_matches(&state, &headers) {
            return Err(api_error(
                StatusCode::UNAUTHORIZED,
                "an admin token is required to reload plugins",
            ));
        }
        // Serialize against live setup plugin installs/removals and host CLI mutations.
        let _install_guard = state.plugin_install.acquire_lock().await;
        let lock_target = state.config.plugins_dir.join(".components");
        let _file_lock = tokio::task::spawn_blocking(move || {
            let _ = std::fs::create_dir_all(lock_target.parent().unwrap_or(&lock_target));
            crate::config::lock_for_update(&lock_target)
        })
        .await
        .map_err(|_| internal("could not lock plugins directory"))?
        .map_err(|error| {
            tracing::warn!(%error, "could not lock plugins directory for reload");
            internal("could not lock plugins directory")
        })?;
        crate::plugin_install::reload_live(&state, None)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "plugin reload failed");
                internal("could not reload plugins")
            })?;
        return Ok(unlocked_status(&state));
    }
    if query.libraries == 1 {
        if !admin_token_matches(&state, &headers) {
            return Err(api_error(
                StatusCode::UNAUTHORIZED,
                "an admin token is required to reload local libraries",
            ));
        }
        state
            .reload_local_libraries_from_disk()
            .await
            .map_err(|error| {
                tracing::warn!(%error, "local library reload failed");
                match error {
                    crate::local::config_edit::LibraryEditError::NotFileBacked => coded_error(
                        StatusCode::CONFLICT,
                        "CONFIG_NOT_FILE_BACKED",
                        "running brain is not backed by a velvet.toml file",
                        None,
                    ),
                    crate::local::config_edit::LibraryEditError::PolicyViolation(_) => api_error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "local_libraries in velvet.toml failed validation",
                    ),
                    _ => internal("could not reload local libraries"),
                }
            })?;
        return Ok(unlocked_status(&state));
    }

    let state_for_reload = state.clone();
    tokio::task::spawn_blocking(move || {
        state_for_reload
            .reload_secrets_from_disk()
            .map_err(|_| internal("could not reload credentials"))
    })
    .await
    .map_err(|_| internal("could not reload credentials"))??;
    state.persist_setup_completed_if_ready().await;
    Ok(unlocked_status(&state))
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

async fn list_addons(State(state): State<Arc<BrainState>>) -> Json<SetupAddonsResponse> {
    Json(SetupAddonsResponse {
        builtin_scrapers: state.plugins.builtin_scrapers_enabled(),
        max_addons: MAX_ADDONS,
        addons: state.plugins.custom_addons_with_catalogs().await,
    })
}

fn invalid_addon(message: impl std::fmt::Display) -> ApiError {
    coded_error(
        StatusCode::BAD_REQUEST,
        "INVALID_ADDON",
        message,
        Some(
            "Paste the addon's https manifest or stremio:// install link. LAN addons are added on the brain host with velvet-brain addon add.",
        ),
    )
}

fn addon_change_error(err: anyhow::Error) -> ApiError {
    match err.downcast_ref::<AddonChangeError>() {
        Some(AddonChangeError::NotFound) => coded_error(
            StatusCode::NOT_FOUND,
            "ADDON_NOT_FOUND",
            "no custom addon has this id",
            Some("See GET /api/v1/setup/addons for configured addons."),
        ),
        Some(AddonChangeError::ManagedOnHost) => coded_error(
            StatusCode::CONFLICT,
            "ADDON_MANAGED_ON_HOST",
            "this addon is managed on the brain host",
            Some(
                "Edit secrets.toml or the VELVET_ADDON_* environment on the brain host, or use velvet-brain addon.",
            ),
        ),
        Some(AddonChangeError::Limit) => coded_error(
            StatusCode::CONFLICT,
            "ADDON_LIMIT",
            format!("at most {MAX_ADDONS} custom addons are supported"),
            Some("Remove an addon first."),
        ),
        Some(AddonChangeError::MissingUrl) => invalid_addon("a new addon needs a URL"),
        Some(AddonChangeError::Exists) => coded_error(
            StatusCode::CONFLICT,
            "ADDON_EXISTS",
            "an addon with this id was just added",
            Some("Retry the request."),
        ),
        None => internal("could not update addons"),
    }
}

fn addon_validation_error(err: AddonError) -> ApiError {
    let (status, hint) = match err.provider_status() {
        ProviderStatus::Unreachable => (
            StatusCode::BAD_GATEWAY,
            "Check that the addon is online and reachable from the brain, then retry.",
        ),
        _ => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Copy the manifest link from the addon's configure page.",
        ),
    };
    coded_error(
        status,
        "VALIDATION_FAILED",
        format!("addon check failed: {err}"),
        Some(hint),
    )
}

fn rate_limited() -> ApiError {
    coded_error(
        StatusCode::TOO_MANY_REQUESTS,
        "RATE_LIMITED",
        "too many addon checks",
        Some("Wait a minute before checking again."),
    )
}

fn checked_addon_id(id: &str) -> Result<String, ApiError> {
    let id = id.trim();
    if !valid_addon_id(id) {
        return Err(invalid_addon(
            "addon id must be 1-32 lowercase letters, digits, or dashes",
        ));
    }
    Ok(id.to_string())
}

fn public_addon_url(raw: &str) -> Result<AddonUrl, ApiError> {
    // Caller-supplied URLs are always public scope: LAN addons are host-only.
    normalize_addon_url(raw, NetworkScope::Public).map_err(invalid_addon)
}

pub(super) async fn update_addon(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<SetupAddonUpdateRequest>, JsonRejection>,
) -> Result<Json<SetupAddonUpdateResponse>, ApiError> {
    let request = payload_body(payload)?;
    let persist = request.persist;
    if request.clear {
        if request.url.is_some()
            || request.name.is_some()
            || request.timeout_ms.is_some()
            || request.catalogs.is_some()
        {
            return Err(invalid_addon("send only the id with clear=true"));
        }
        let id = checked_addon_id(request.id.as_deref().unwrap_or_default())?;
        return run_addon_change(state, id, AddonChange::Remove, persist, None, None, None).await;
    }
    let url = request.url.as_deref().map(public_addon_url).transpose()?;
    if let Some(ms) = request.timeout_ms
        && !(MIN_ADDON_TIMEOUT_MS..=MAX_ADDON_TIMEOUT_MS).contains(&ms)
    {
        return Err(invalid_addon(format!(
            "timeout_ms must be between {MIN_ADDON_TIMEOUT_MS} and {MAX_ADDON_TIMEOUT_MS}"
        )));
    }
    let catalogs = request
        .catalogs
        .map(velvet_plugins::clean_catalog_selection)
        .transpose()
        .map_err(invalid_addon)?;
    let name = request.name.as_deref().and_then(sanitize_label);
    // An explicit id updates (or creates) that addon. Without one, the id is
    // derived from a name and the request only ever creates a new addon, so
    // adding a second "AIOStreams" can never replace the first one's URL.
    let explicit_id = request.id.as_deref().map(checked_addon_id).transpose()?;
    let existing = explicit_id
        .as_deref()
        .and_then(|id| state.configured_addon(id));
    if existing
        .as_ref()
        .is_some_and(|addon| addon.managed_on_host())
    {
        return Err(addon_change_error(AddonChangeError::ManagedOnHost.into()));
    }
    if let Some(id) = explicit_id.as_deref()
        && existing.is_none()
        && reserved_or_plugin_id(&state, id)
    {
        return Err(invalid_addon(
            "addon id collides with a bundled provider; choose another id",
        ));
    }
    if url.is_none() && existing.is_none() {
        return Err(invalid_addon("a new addon needs a URL"));
    }
    if explicit_id.is_none()
        && name.as_deref().and_then(addon_id_from_name).is_none()
        && !request.validate
    {
        return Err(invalid_addon("send a name for this addon"));
    }
    let mut manifest_name = None;
    let mut warning = None;
    let mut playback_links = false;
    let mut probed = None;
    let validated = if request.validate {
        if !state.allow_addon_probe() {
            return Err(rate_limited());
        }
        let timeout = addon_timeout(
            request
                .timeout_ms
                .or(existing.as_ref().and_then(|a| a.timeout_ms)),
        );
        match (&url, explicit_id.as_deref()) {
            (Some(url), _) => {
                let probe = state
                    .plugins
                    .probe_addon_url(url, NetworkScope::Public)
                    .await
                    .map_err(|err| addon_validation_error(err.for_remote()))?;
                manifest_name = probe.name.clone();
                let has_streams = probe.has_streams;
                probed = Some((url.clone(), probe));
                if has_streams
                    && let Ok(sample) = state
                        .plugins
                        .sample_addon_url(url, NetworkScope::Public, timeout)
                        .await
                {
                    playback_links = sample.links > 0;
                    warning = sample.unplayable_warning();
                }
            }
            (None, Some(id)) => match state.plugins.probe_addon(id).await.map(|info| info.status) {
                Some(ProviderStatus::Ok) => {}
                Some(ProviderStatus::Unreachable) => {
                    return Err(addon_validation_error(AddonError::Network));
                }
                _ => return Err(addon_validation_error(AddonError::NotStremioAddon)),
            },
            (None, None) => unreachable!("a new addon without a URL was rejected above"),
        }
        Some(true)
    } else {
        None
    };
    let (id, create_only) = match explicit_id {
        Some(id) => (id, false),
        None => {
            let base = name
                .as_deref()
                .or(manifest_name.as_deref())
                .and_then(addon_id_from_name)
                .ok_or_else(|| invalid_addon("send a name for this addon"))?;
            (unique_addon_id(&state, &base), true)
        }
    };
    let name = name.or_else(|| {
        if existing.is_none() {
            manifest_name.clone()
        } else {
            None
        }
    });
    let change = AddonChange::Upsert {
        url: url.map(|url| url.expose_secret().to_string()),
        playback_links,
        name,
        timeout_ms: request.timeout_ms,
        create_only,
        catalogs,
    };
    run_addon_change(state, id, change, persist, validated, warning, probed).await
}

fn reserved_or_plugin_id(state: &BrainState, id: &str) -> bool {
    is_reserved_addon_id(id) || state.plugins.loaded_plugins().iter().any(|p| p.id == id)
}

/// `base`, or `base-2`, `base-3`, ... (kept within the id length limit):
/// the first id that is not configured and not reserved.
fn unique_addon_id(state: &BrainState, base: &str) -> String {
    crate::addon_import::unique_addon_id_with(base, |id| {
        reserved_or_plugin_id(state, id) || state.configured_addon(id).is_some()
    })
}

async fn run_addon_change(
    state: Arc<BrainState>,
    id: String,
    change: AddonChange,
    persist: bool,
    validated: Option<bool>,
    warning: Option<String>,
    probed: Option<(AddonUrl, velvet_plugins::ManifestProbe)>,
) -> Result<Json<SetupAddonUpdateResponse>, ApiError> {
    let removed = matches!(change, AddonChange::Remove);
    // Finish the write even if the HTTP client disconnects mid-request.
    tokio::spawn(async move {
        let state_for_write = state.clone();
        let id_for_write = id.clone();
        tokio::task::spawn_blocking(move || {
            state_for_write.change_addon(&id_for_write, change, persist)
        })
        .await
        .map_err(|_| internal("could not update addons"))?
        .map_err(addon_change_error)?;
        if let Some((url, probe)) = &probed {
            state.plugins.seed_addon_manifest(&id, url, probe);
        }
        if persist && !removed {
            state.persist_setup_completed_if_ready().await;
        }
        let addon = if removed {
            None
        } else {
            addon_with_catalogs(&state, &id).await
        };
        Ok(Json(SetupAddonUpdateResponse {
            id,
            addon,
            removed,
            persisted: persist,
            validated,
            warning,
        }))
    })
    .await
    .map_err(|_| internal("could not update addons"))?
}

pub(super) async fn addon_with_catalogs(
    state: &BrainState,
    id: &str,
) -> Option<velvet_proto::AddonInfo> {
    let addons = state.plugins.custom_addons_with_catalogs().await;
    addons.into_iter().find(|a| a.id == id)
}

pub(super) async fn validate_addon(
    State(state): State<Arc<BrainState>>,
    payload: Result<Json<SetupAddonValidateRequest>, JsonRejection>,
) -> Result<Json<SetupAddonValidateResponse>, ApiError> {
    let request = payload_body(payload)?;
    let target = match (request.id.as_deref(), request.url.as_deref()) {
        (Some(id), None) => Ok(checked_addon_id(id)?),
        (None, Some(url)) => Err(public_addon_url(url)?),
        _ => return Err(invalid_addon("send either id or url")),
    };
    if let Ok(id) = &target
        && !state.plugins.custom_addons().iter().any(|a| &a.id == id)
    {
        return Err(addon_change_error(AddonChangeError::NotFound.into()));
    }
    if !state.allow_addon_probe() {
        return Err(rate_limited());
    }
    let (id, status, problem, manifest_name, sample) = match target {
        Ok(id) => {
            let existing = state.configured_addon(&id);
            let (info, sample) = state
                .plugins
                .validate_addon(&id)
                .await
                .ok_or_else(|| addon_change_error(AddonChangeError::NotFound.into()))?;
            if sample.as_ref().is_some_and(|s| s.links > 0)
                && let Some(existing) = existing
                && !existing.managed_on_host()
                && !existing.playback_links
            {
                let state_for_write = state.clone();
                let state_for_ready = state.clone();
                let id_for_write = id.clone();
                let expected_url = existing.url.clone();
                let expected_scope = existing.scope();
                tokio::spawn(async move {
                    let upgraded = tokio::task::spawn_blocking(move || {
                        state_for_write.mark_addon_playback_links(
                            &id_for_write,
                            &expected_url,
                            expected_scope,
                        )
                    })
                    .await
                    .map_err(|_| internal("could not update addon playback readiness"))?
                    .map_err(|_| internal("could not update addon playback readiness"))?;
                    if upgraded {
                        state_for_ready.persist_setup_completed_if_ready().await;
                    }
                    Ok::<_, ApiError>(())
                })
                .await
                .map_err(|_| internal("could not update addon playback readiness"))??;
            }
            (Some(id), info.status, info.problem, None, sample)
        }
        Err(url) => match state
            .plugins
            .probe_addon_url(&url, NetworkScope::Public)
            .await
        {
            Ok(probe) => {
                let sample = if probe.has_streams {
                    state
                        .plugins
                        .sample_addon_url(&url, NetworkScope::Public, addon_timeout(None))
                        .await
                        .ok()
                } else {
                    None
                };
                (None, ProviderStatus::Ok, None, probe.name, sample)
            }
            Err(err) => {
                let err = err.for_remote();
                (
                    None,
                    err.provider_status(),
                    Some(err.to_string()),
                    None,
                    None,
                )
            }
        },
    };
    // A check of a configured addon cached its manifest just now. Without
    // one that works there is nothing to say about its shelves.
    let catalogs = match id.as_deref().filter(|_| status == ProviderStatus::Ok) {
        Some(id) => state.plugins.addon_catalog_choices(id).await,
        None => None,
    };
    Ok(Json(SetupAddonValidateResponse {
        catalogs,
        id,
        valid: status == ProviderStatus::Ok,
        status,
        problem,
        manifest_name,
        sample_streams: sample.map(|s| s.streams),
        sample_torrents: sample.map(|s| s.torrents),
        sample_links: sample.map(|s| s.links),
        sample_nzb_only: sample.map(|s| s.nzb_only),
        sample_login: sample.map(|s| s.login),
        sample_base_url_mismatch: sample.map(|s| s.base_url_mismatch),
        sample_no_size: sample.map(|s| s.no_size),
        sample_unreachable: sample.map(|s| s.unreachable),
        warning: sample.as_ref().and_then(StreamSample::unplayable_warning),
    }))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct SampleTransport(std::sync::atomic::AtomicUsize);

    impl velvet_plugins::HttpTransport for SampleTransport {
        fn send(
            &self,
            req: velvet_plugins::OutboundRequest,
        ) -> futures::future::BoxFuture<'static, Result<velvet_plugins::OutboundResponse, String>>
        {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let body = match req.url.path() {
                "/manifest.json" => serde_json::json!({"resources":["stream"]}),
                "/texts/manifest.json" => serde_json::json!({"resources":["subtitles"]}),
                "/links/manifest.json" => serde_json::json!({"resources":["stream"]}),
                "/links/stream/movie/tt0111161.json" => serde_json::json!({"streams":[{
                    "url":"https://aio.example.com/playback/private",
                    "behaviorHints":{"videoSize":42_000_000}
                }]}),
                "/stream/movie/tt0111161.json" => serde_json::json!({"streams":[
                    {"nzbUrl":"SENTINEL-key","servers":["SENTINEL-password"]},
                    {"url":"https://SENTINEL-login@cdn.example.com/file"},
                    {"url":"https://other.example.com/api/v1/proxy/SENTINEL"},
                    {"url":"https://cdn.example.com/notice"},
                    {"url":"http://cdn.example.com/file"},
                    {"infoHash":"ab","streamData":{"torrent":{"sources":["SENTINEL"]}}}
                ]}),
                _ => panic!("a sample must never request a playback link"),
            };
            Box::pin(async move {
                Ok(velvet_plugins::OutboundResponse {
                    status: 200,
                    headers: vec![],
                    body: body.to_string().into_bytes(),
                })
            })
        }
    }

    #[tokio::test]
    async fn addon_playback_completes_setup_only_for_a_saved_source_with_links_and_a_catalog() {
        let root = tempfile::tempdir().unwrap();
        let config = crate::config::BrainConfig {
            data_dir: root.path().join("data"),
            plugins_dir: root.path().join("plugins"),
            secrets_path: root.path().join("test.toml"),
            ..Default::default()
        };
        std::fs::create_dir(&config.plugins_dir).unwrap();
        let transport = Arc::new(SampleTransport::default());
        let state = Arc::new(
            BrainState::new_with_plugin_transport(config, Default::default(), transport.clone())
                .await
                .unwrap(),
        );
        let save = async |body| {
            let request = serde_json::from_value(body).unwrap();
            let Json(reply) = update_addon(State(state.clone()), Ok(Json(request)))
                .await
                .map_err(|error| error.status())
                .unwrap();
            reply.addon.unwrap()
        };
        let texts =
            save(serde_json::json!({"id":"texts", "url":"https://aio.example.com/texts"})).await;
        assert!(!texts.playback_links);
        assert_eq!(transport.0.load(std::sync::atomic::Ordering::Relaxed), 1);
        let links = serde_json::json!({"id":"aio", "url":"https://aio.example.com/links"});
        assert!(save(links.clone()).await.playback_links);
        assert!(state.setup_status().playback_addon_configured);
        assert!(state.needs_setup(), "a stream addon still needs a catalog");
        let torrents = serde_json::json!({"id":"aio", "url":"https://aio.example.com"});
        assert!(!save(torrents.clone()).await.playback_links);
        state
            .update_secret_slot("tmdb", Some("test-catalog-key".into()), true)
            .unwrap();
        assert!(state.needs_setup(), "info hashes alone need a provider");

        let mut temporary = links.clone();
        temporary["persist"] = false.into();
        assert!(save(temporary).await.playback_links);
        assert!(!state.needs_setup());
        state.persist_setup_completed_if_ready().await;
        assert!(!state.setup_ever_completed());
        state.reload_secrets_from_disk().unwrap();
        assert!(state.needs_setup());

        assert!(save(links).await.playback_links);
        assert!(state.setup_ever_completed());
        assert!(!state.has_debrid_key());
        assert!(
            save(serde_json::json!({"id":"aio", "name":"Home"}))
                .await
                .playback_links
        );
        state.reload_secrets_from_disk().unwrap();
        assert!(!state.setup_status().needs_setup);
        let Json(report) = diagnostics(
            State(state.clone()),
            HeaderMap::new(),
            Ok(Query(DiagnosticsQuery { probe: 0 })),
        )
        .await
        .map_err(|error| error.status())
        .unwrap();
        assert!(!report.needs_setup);
        assert!(
            report
                .addons
                .iter()
                .any(|a| a.id == "aio" && a.playback_links)
        );
        let mut replacement = torrents;
        replacement["validate"] = false.into();
        assert!(!save(replacement).await.playback_links);
        assert!(state.needs_setup());
        assert!(
            state.setup_ever_completed(),
            "removal cannot reopen first-run setup"
        );
    }

    #[tokio::test]
    async fn setup_sample_keeps_advice_for_clients_that_only_read_warning() {
        let root = tempfile::tempdir().unwrap();
        let config = crate::config::BrainConfig {
            data_dir: root.path().join("data"),
            plugins_dir: root.path().join("plugins"),
            secrets_path: root.path().join("test.toml"),
            ..Default::default()
        };
        std::fs::create_dir(&config.plugins_dir).unwrap();
        let transport = Arc::new(SampleTransport::default());
        let state = Arc::new(
            BrainState::new_with_plugin_transport(
                config,
                velvet_plugins::SecretConfig {
                    addons: [(
                        "aio".into(),
                        velvet_plugins::AddonSecret {
                            url: "https://aio.example.com".into(),
                            ..Default::default()
                        },
                    )]
                    .into_iter()
                    .collect(),
                    ..Default::default()
                },
                transport.clone(),
            )
            .await
            .unwrap(),
        );
        let diagnostic = async |probe| {
            let Json(report) = diagnostics(
                State(state.clone()),
                HeaderMap::new(),
                Ok(Query(DiagnosticsQuery { probe })),
            )
            .await
            .map_err(|error| error.status())
            .unwrap();
            let wire = serde_json::to_string(&report).unwrap();
            assert!(!wire.contains("SENTINEL") && !wire.contains("other.example.com"));
            report.addons.into_iter().next().unwrap()
        };
        let plain = diagnostic(0).await;
        assert_eq!(plain.status, ProviderStatus::Unchecked);
        assert!(plain.sample_note.is_none());
        assert_eq!(transport.0.load(std::sync::atomic::Ordering::Relaxed), 0);
        let probed = diagnostic(1).await;
        assert_eq!(probed.status, ProviderStatus::Ok);
        assert_eq!(transport.0.load(std::sync::atomic::Ordering::Relaxed), 2);
        let Json(response) = validate_addon(
            State(state),
            Ok(Json(SetupAddonValidateRequest {
                id: Some("aio".into()),
                url: None,
            })),
        )
        .await
        .map_err(|error| error.status())
        .unwrap();
        assert!(response.valid);
        let wire = serde_json::to_string(&response).unwrap();
        assert!(!wire.contains("SENTINEL") && !wire.contains("other.example.com"));
        assert!(!format!("{response:?}").contains("SENTINEL"));
        assert_eq!(response.sample_streams, Some(6));
        assert_eq!(response.sample_torrents, Some(1));
        for count in [
            response.sample_nzb_only,
            response.sample_login,
            response.sample_base_url_mismatch,
            response.sample_no_size,
            response.sample_unreachable,
        ] {
            assert_eq!(count, Some(1));
        }
        #[derive(Deserialize)]
        struct OldClient {
            warning: String,
        }
        let old: OldClient = serde_json::from_str(&wire).unwrap();
        assert_eq!(probed.sample_note.as_deref(), Some(old.warning.as_str()));
        for fix in [
            "AIOStreams service instead of NNTP",
            "BASE_URL",
            "Turn on AIOStreams' proxy",
        ] {
            assert!(old.warning.contains(fix));
        }
        let old_response: SetupAddonValidateResponse =
            serde_json::from_str(r#"{"valid":true,"status":"ok","sample_streams":0}"#).unwrap();
        assert_eq!(old_response.sample_login, None);
    }

    #[tokio::test]
    async fn every_setup_and_admin_route_in_index_is_auth_scoped() {
        let Json(body) = index().await;
        let routes = body["routes"].as_array().expect("routes array");
        for entry in routes {
            let method: Method = entry["method"].as_str().unwrap().parse().unwrap();
            let path = entry["path"].as_str().unwrap();
            let concrete = path
                .replace("{id}", "sample")
                .replace("{file_id}", "00000000000000000000000000000000")
                .replace("{provider}", "realdebrid");
            if concrete == "/api/v1/setup/status" {
                assert!(scoped_access(&method, &concrete).is_none());
            } else if concrete.starts_with("/api/v1/setup/")
                || concrete.starts_with("/api/v1/admin/")
            {
                let access = scoped_access(&method, &concrete);
                assert!(
                    access.is_some(),
                    "setup/admin route {method} {concrete} must be auth-scoped"
                );
                if concrete.starts_with("/api/v1/setup/local-libraries")
                    || concrete.starts_with("/api/v1/setup/plugins")
                    || concrete.starts_with("/api/v1/setup/addons")
                    || concrete.starts_with("/api/v1/admin/")
                {
                    assert!(
                        matches!(access, Some(Access::SetupToken)),
                        "route {method} {concrete} must require SetupToken (never FirstRunLan)"
                    );
                }
            }
        }
        // Deny-by-default check for any future/unlisted /api/v1/setup/* path.
        assert!(matches!(
            scoped_access(&Method::POST, "/api/v1/setup/future-endpoint"),
            Some(Access::SetupToken)
        ));
    }

    #[tokio::test]
    async fn locked_setup_status_omits_trakt_account_and_unlock_reveals_it() {
        let dir = std::env::temp_dir().join(format!("velvet-status-gate-{}", uuid::Uuid::new_v4()));
        let cfg = crate::config::BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("config/secrets.toml"),
            require_auth: true,
            ..Default::default()
        };
        let mut secrets = velvet_plugins::SecretConfig {
            trakt_client_id: Some("trakt-cid".into()),
            ..Default::default()
        };
        secrets
            .extra_slots
            .insert("trakt_access_token".into(), "trakt-tok".into());
        let state = Arc::new(BrainState::new(cfg, secrets).await.unwrap());
        state
            .set_trakt_account(Some(velvet_proto::ProviderAccountInfo {
                username: "privateuser".into(),
                name: Some("Private User".into()),
                slug: Some("privateuser".into()),
                vip: Some(true),
                private: Some(true),
                joined_at: Some("2020-01-01T00:00:00Z".into()),
                avatar_url: None,
            }))
            .await;

        let uri: axum::http::Uri = "/api/v1/setup/status".parse().unwrap();
        let locked_resp = setup_status(State(state.clone()), None, uri.clone(), HeaderMap::new())
            .await
            .into_response();
        let locked_bytes = axum::body::to_bytes(locked_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let locked: SetupStatusResponse = serde_json::from_slice(&locked_bytes).unwrap();
        assert!(!locked.setup_unlocked);
        let locked_trakt = locked.slots.iter().find(|s| s.slot == "trakt").unwrap();
        assert!(locked_trakt.signed_in);
        assert!(
            locked_trakt.account.is_none(),
            "locked setup/status must not expose Trakt account identity"
        );

        let mut authed_headers = HeaderMap::new();
        let setup_tok = state.mint_setup_token().unwrap().token;
        authed_headers.insert(
            header::HeaderName::from_static("x-velvet-setup-token"),
            header::HeaderValue::from_str(&setup_tok).unwrap(),
        );
        let unlocked_resp = setup_status(State(state.clone()), None, uri, authed_headers)
            .await
            .into_response();
        let unlocked_bytes = axum::body::to_bytes(unlocked_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let unlocked: SetupStatusResponse = serde_json::from_slice(&unlocked_bytes).unwrap();
        assert!(unlocked.setup_unlocked);
        let unlocked_trakt = unlocked.slots.iter().find(|s| s.slot == "trakt").unwrap();
        assert_eq!(
            unlocked_trakt.account.as_ref().map(|a| a.username.as_str()),
            Some("privateuser")
        );

        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn guardian_pin_locked_setup_status_omits_trakt_account_even_when_auth_disabled() {
        let dir = std::env::temp_dir().join(format!(
            "velvet-setup-status-guardian-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = crate::BrainConfig {
            data_dir: dir.join("data"),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("secrets.toml"),
            require_auth: false,
            enable_mdns: Some(false),
            prewarm_artwork: false,
            update_check: false,
            ..Default::default()
        };
        let mut secrets = velvet_plugins::SecretConfig {
            trakt_client_id: Some("trakt-cid".into()),
            ..Default::default()
        };
        secrets
            .extra_slots
            .insert("trakt_access_token".into(), "trakt-tok".into());
        let state = Arc::new(BrainState::new(cfg, secrets).await.unwrap());
        let stored_pin = crate::pin_auth::hash_pin("household", "4829").unwrap();
        state.db.set_profile_pin(&stored_pin).await.unwrap();
        state
            .set_trakt_account(Some(velvet_proto::ProviderAccountInfo {
                username: "privateuser".into(),
                name: Some("Private User".into()),
                slug: Some("privateuser".into()),
                vip: Some(true),
                private: Some(true),
                joined_at: Some("2020-01-01T00:00:00Z".into()),
                avatar_url: None,
            }))
            .await;

        let uri: axum::http::Uri = "/api/v1/setup/status".parse().unwrap();
        let locked_resp = setup_status(State(state.clone()), None, uri.clone(), HeaderMap::new())
            .await
            .into_response();
        assert_eq!(
            locked_resp
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let locked_bytes = axum::body::to_bytes(locked_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let locked: SetupStatusResponse = serde_json::from_slice(&locked_bytes).unwrap();
        assert!(locked.setup_token_required);
        assert!(!locked.setup_unlocked);
        let locked_trakt = locked.slots.iter().find(|s| s.slot == "trakt").unwrap();
        assert!(locked_trakt.signed_in);
        assert!(
            locked_trakt.account.is_none(),
            "guardian-locked setup/status must omit Trakt account even when require_auth=false"
        );

        let grant = state.pin_auth.issue_unlock_token("household").unwrap();
        let mut granted_headers = HeaderMap::new();
        granted_headers.insert(
            header::HeaderName::from_static("x-velvet-parental-token"),
            header::HeaderValue::from_str(&grant.token).unwrap(),
        );
        // The unlock token alone is not a setup credential, so the account stays hidden.
        let pin_only_resp = setup_status(
            State(state.clone()),
            None,
            uri.clone(),
            granted_headers.clone(),
        )
        .await
        .into_response();
        let pin_only_bytes = axum::body::to_bytes(pin_only_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let pin_only: SetupStatusResponse = serde_json::from_slice(&pin_only_bytes).unwrap();
        assert!(pin_only.setup_token_required);
        assert!(!pin_only.setup_unlocked);
        assert!(pin_only.slots.iter().all(|slot| slot.account.is_none()));

        granted_headers.insert(
            &SETUP_HEADER,
            header::HeaderValue::from_str(&state.mint_setup_token().unwrap().token).unwrap(),
        );
        let unlocked_resp = setup_status(State(state.clone()), None, uri, granted_headers)
            .await
            .into_response();
        assert_eq!(
            unlocked_resp
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let unlocked_bytes = axum::body::to_bytes(unlocked_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let unlocked: SetupStatusResponse = serde_json::from_slice(&unlocked_bytes).unwrap();
        assert!(unlocked.setup_unlocked);
        let unlocked_trakt = unlocked.slots.iter().find(|s| s.slot == "trakt").unwrap();
        assert_eq!(
            unlocked_trakt.account.as_ref().map(|a| a.username.as_str()),
            Some("privateuser")
        );

        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn guardian_pin_locked_diagnostics_omits_account_and_skips_probes() {
        let trakt_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let trakt_hits_srv = trakt_hits.clone();
        let trakt_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let trakt_addr = trakt_listener.local_addr().unwrap();
        let trakt_router = axum::Router::new().route(
            "/users/settings",
            get(move || {
                let hits = trakt_hits_srv.clone();
                async move {
                    hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Json(json!({
                        "user": {
                            "username": "privateuser",
                            "name": "Private User",
                            "vip": true,
                            "private": true,
                            "joined_at": "2020-01-01T00:00:00Z",
                            "ids": { "slug": "privateuser" }
                        }
                    }))
                }
            }),
        );
        let trakt_server = tokio::spawn(async move {
            let _ = axum::serve(trakt_listener, trakt_router).await;
        });

        let root = tempfile::tempdir().unwrap();
        let cfg = crate::BrainConfig {
            data_dir: root.path().join("data"),
            plugins_dir: root.path().join("plugins"),
            secrets_path: root.path().join("secrets.toml"),
            require_auth: false,
            enable_mdns: Some(false),
            prewarm_artwork: false,
            update_check: false,
            ..Default::default()
        };
        std::fs::create_dir(&cfg.plugins_dir).unwrap();
        let transport = Arc::new(SampleTransport::default());
        let mut secrets = velvet_plugins::SecretConfig {
            trakt_client_id: Some("trakt-cid".into()),
            addons: [(
                "aio".into(),
                velvet_plugins::AddonSecret {
                    url: "https://aio.example.com".into(),
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        secrets
            .extra_slots
            .insert("trakt_access_token".into(), "trakt-tok".into());
        let mut state = BrainState::new_with_plugin_transport(cfg, secrets, transport.clone())
            .await
            .unwrap();
        state
            .device_auth
            .set_trakt_base(format!("http://{trakt_addr}/oauth"));
        let state = Arc::new(state);
        let stored_pin = crate::pin_auth::hash_pin("household", "4829").unwrap();
        state.db.set_profile_pin(&stored_pin).await.unwrap();
        state
            .set_trakt_account(Some(velvet_proto::ProviderAccountInfo {
                username: "privateuser".into(),
                name: Some("Private User".into()),
                slug: Some("privateuser".into()),
                vip: Some(true),
                private: Some(true),
                joined_at: Some("2020-01-01T00:00:00Z".into()),
                avatar_url: None,
            }))
            .await;

        // Existing bad-query validation stays intact even when Guardian-locked.
        let bad = diagnostics(
            State(state.clone()),
            HeaderMap::new(),
            Ok(Query(DiagnosticsQuery { probe: 2 })),
        )
        .await
        .map(|_| ())
        .expect_err("probe=2 must fail");
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

        // Guardian-locked caller keeps general diagnostics, omits Trakt account, and skips probes.
        let Json(locked_cached) = diagnostics(
            State(state.clone()),
            HeaderMap::new(),
            Ok(Query(DiagnosticsQuery { probe: 0 })),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        assert_eq!(locked_cached.brain_name, state.config.name);
        let locked_trakt = locked_cached
            .slots
            .iter()
            .find(|s| s.slot == "trakt")
            .unwrap();
        assert!(locked_trakt.configured);
        assert_eq!(locked_trakt.status, ProviderStatus::Unchecked);
        assert!(locked_trakt.account.is_none());

        let Json(locked_probe) = diagnostics(
            State(state.clone()),
            HeaderMap::new(),
            Ok(Query(DiagnosticsQuery { probe: 1 })),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        let locked_probe_trakt = locked_probe
            .slots
            .iter()
            .find(|s| s.slot == "trakt")
            .unwrap();
        assert_eq!(locked_probe_trakt.status, ProviderStatus::Unchecked);
        assert!(locked_probe_trakt.account.is_none());
        assert_eq!(locked_probe.addons[0].status, ProviderStatus::Unchecked);
        assert_eq!(
            trakt_hits.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "guardian-locked diagnostics?probe=1 must skip upstream Trakt probe"
        );
        assert_eq!(
            transport.0.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "guardian-locked diagnostics?probe=1 must skip live addon probes"
        );

        // An unlock allows probes without exposing identity.
        let grant = state.pin_auth.issue_unlock_token("household").unwrap();
        let mut granted_headers = HeaderMap::new();
        granted_headers.insert(
            header::HeaderName::from_static("x-velvet-parental-token"),
            header::HeaderValue::from_str(&grant.token).unwrap(),
        );
        let Json(unlocked) = diagnostics(
            State(state.clone()),
            granted_headers,
            Ok(Query(DiagnosticsQuery { probe: 0 })),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        assert!(unlocked.slots.iter().all(|s| s.account.is_none()));

        // Privileged diagnostics can probe without returning identity.
        let mut priv_headers = HeaderMap::new();
        let setup_tok = state.mint_setup_token().unwrap().token;
        priv_headers.insert(
            SETUP_HEADER,
            header::HeaderValue::from_str(&setup_tok).unwrap(),
        );
        let Json(privileged_probe) = diagnostics(
            State(state.clone()),
            priv_headers,
            Ok(Query(DiagnosticsQuery { probe: 1 })),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        let priv_trakt = privileged_probe
            .slots
            .iter()
            .find(|s| s.slot == "trakt")
            .unwrap();
        assert_eq!(priv_trakt.status, ProviderStatus::Ok);
        assert!(priv_trakt.account.is_none());
        assert_eq!(trakt_hits.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(privileged_probe.addons[0].status, ProviderStatus::Ok);
        assert_eq!(transport.0.load(std::sync::atomic::Ordering::Relaxed), 2);

        // Open diagnostics also omit identity.
        state.db.clear_profile_pin("household").await.unwrap();
        let Json(open_report) = diagnostics(
            State(state.clone()),
            HeaderMap::new(),
            Ok(Query(DiagnosticsQuery { probe: 0 })),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        assert!(open_report.slots.iter().all(|s| s.account.is_none()));

        trakt_server.abort();
    }

    #[tokio::test]
    async fn validate_secret_rotates_realdebrid_oauth_on_401_and_skips_candidate_values() {
        use axum::{
            Json as AxumJson, Router,
            extract::Request,
            routing::{get, post},
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        let token_hits = Arc::new(AtomicUsize::new(0));
        let user_hits = Arc::new(AtomicUsize::new(0));
        let th = token_hits.clone();
        let uh = user_hits.clone();
        let app = Router::new()
            .route(
                "/rest/1.0/user",
                get(move |req: Request| {
                    let uh = uh.clone();
                    async move {
                        uh.fetch_add(1, Ordering::Relaxed);
                        let auth = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok());
                        if auth == Some("Bearer RD_ROTATED_OK_77") {
                            (StatusCode::OK, AxumJson(serde_json::json!({"id": 7})))
                        } else {
                            (
                                StatusCode::UNAUTHORIZED,
                                AxumJson(serde_json::json!({"error": "bad_token"})),
                            )
                        }
                    }
                }),
            )
            .route(
                "/oauth/v2/token",
                post(move || {
                    let th = th.clone();
                    async move {
                        th.fetch_add(1, Ordering::Relaxed);
                        AxumJson(serde_json::json!({
                            "access_token": "RD_ROTATED_OK_77",
                            "refresh_token": "RD_REFRESH_SECRET_77",
                            "expires_in": 86400
                        }))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let root = tempfile::tempdir().unwrap();
        let config = crate::config::BrainConfig {
            data_dir: root.path().join("data"),
            plugins_dir: root.path().join("plugins"),
            secrets_path: root.path().join("secrets.toml"),
            ..Default::default()
        };
        std::fs::create_dir(&config.plugins_dir).unwrap();
        let mut secrets = velvet_plugins::SecretConfig {
            realdebrid_api_key: Some("RD_EXPIRED_OLD_77".into()),
            ..Default::default()
        };
        secrets.extra_slots.insert(
            "realdebrid_refresh_token".into(),
            "RD_REFRESH_OLD_77".into(),
        );
        secrets
            .extra_slots
            .insert("realdebrid_client_id".into(), "RD_CID_77".into());
        secrets
            .extra_slots
            .insert("realdebrid_client_secret".into(), "RD_CSEC_77".into());
        secrets.extra_slots.insert(
            "realdebrid_expires_at".into(),
            (chrono::Utc::now() + chrono::Duration::hours(12)).to_rfc3339(),
        );
        crate::config::write_secrets_atomic(&config.secrets_path, &secrets).unwrap();
        let mut state = BrainState::new(config, secrets).await.unwrap();
        state
            .device_auth
            .set_realdebrid_base(format!("{base}/oauth/v2"));
        let state = Arc::new(state);

        // Candidate value validation must never trigger OAuth refresh.
        let Json(candidate_res) = validate_secret(
            State(state.clone()),
            Ok(Json(SetupValidateRequest {
                slot: "realdebrid".into(),
                value: Some("candidate-bad-key".into()),
            })),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        assert_eq!(candidate_res.status, ProviderStatus::Invalid);
        assert_eq!(token_hits.load(Ordering::Relaxed), 0);

        // Stored credential validation gets 401 -> rotates once -> succeeds without leaking secrets.
        let Json(stored_res) = validate_secret(
            State(state.clone()),
            Ok(Json(SetupValidateRequest {
                slot: "realdebrid".into(),
                value: None,
            })),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        assert!(stored_res.valid);
        assert_eq!(stored_res.status, ProviderStatus::Ok);
        assert_eq!(token_hits.load(Ordering::Relaxed), 1);
        assert_eq!(user_hits.load(Ordering::Relaxed), 3);
        let rendered = serde_json::to_string(&stored_res).unwrap();
        for needle in [
            "RD_ROTATED_OK_77",
            "RD_REFRESH_SECRET_77",
            "RD_CID_77",
            "RD_CSEC_77",
        ] {
            assert!(!rendered.contains(needle), "leaked {needle} in {rendered}");
        }

        server.abort();
    }
}
