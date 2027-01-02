#[cfg(test)]
mod addon_catalog_tests;
pub(crate) mod admin;
mod drain;
#[cfg(test)]
mod handoff_tests;
pub(crate) mod payload;
mod setup_addon_import;
pub(crate) mod setup_libraries;
mod setup_plugins;
pub(crate) use admin::{ADMIN_HEADER, SETUP_HEADER};

use std::net::{IpAddr, SocketAddr};
use std::path::Component as PathComponent;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use axum::body::{Body, Bytes};
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use axum::extract::{
    ConnectInfo, Path as AxumPath, Query, RawQuery, Request, State, WebSocketUpgrade as WsUpgrade,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tower_http::compression::predicate::{DefaultPredicate, NotForContentType, Predicate};
use tower_http::compression::{CompressionLayer, CompressionLevel};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;
use velvet_artwork::etc2::{
    ETC2_CONTENT_TYPE, container_from_artwork_bytes, etc2_cache_path, parse_container_header,
    publish_etc2_sibling_if_unchanged,
};
use velvet_artwork::{
    ArtworkVariant, artwork_cache_path, ensure_valid_hash_filename, is_legacy_bytes,
    sniff_content_type, upgrade_legacy_bytes,
};
use velvet_db::EnrolledRole;
use velvet_plugins::{ResolvedPlayback, is_definitive_miss};
use velvet_proto::{
    ApiErrorBody, DeviceProfile, EffectiveDeviceProfile, HistoryRemoveRequest,
    HistoryRemoveResponse, HistoryRestoreRequest, HistoryRestoreResponse, MediaItem, MediaKind,
    RemoteEvent, StreamCandidate, StreamResolveRequest, SubtitleSearchRequest,
    SubtitleSearchResponse, TrailerResponse, WatchProgress,
};

use crate::anime::{SingleFlight, enter_single_flight};
use crate::{BrainState, ClientAccess, DeviceRegistration};
use payload::Payload;

pub(crate) struct ApiError(
    StatusCode,
    ApiErrorBody,
    pub(crate) Option<Box<serde_json::Value>>,
);

impl ApiError {
    pub(crate) fn with_fields(mut self, fields: serde_json::Value) -> Self {
        self.2 = Some(Box::new(fields));
        self
    }
    pub(crate) fn status(&self) -> StatusCode {
        self.0
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let Some(extra) = self.2 else {
            return (self.0, Json(self.1)).into_response();
        };
        let mut body = json!(self.1);
        let mut headers = HeaderMap::new();
        if let Some(seconds) = extra["retry_after"]
            .as_u64()
            .or_else(|| extra["retry_after_secs"].as_u64())
        {
            headers.insert(header::RETRY_AFTER, seconds.into());
        }
        if let Some(fields) = extra.as_object() {
            body.as_object_mut().unwrap().extend(fields.clone());
        }
        (self.0, headers, Json(body)).into_response()
    }
}

pub(crate) fn api_error(status: StatusCode, err: impl std::fmt::Display) -> ApiError {
    let code = match status {
        StatusCode::UNAUTHORIZED => "UNAUTHORIZED",
        StatusCode::FORBIDDEN => "FORBIDDEN",
        StatusCode::NOT_FOUND => "NOT_FOUND",
        StatusCode::TOO_MANY_REQUESTS => "RATE_LIMITED",
        StatusCode::BAD_GATEWAY => "UPSTREAM_ERROR",
        StatusCode::SERVICE_UNAVAILABLE => "UNAVAILABLE",
        status if status.is_client_error() => "BAD_REQUEST",
        _ => "INTERNAL_ERROR",
    };
    coded_error(status, code, err, None)
}

pub(crate) fn coded_error(
    status: StatusCode,
    code: &str,
    err: impl std::fmt::Display,
    hint: Option<&str>,
) -> ApiError {
    ApiError(
        status,
        ApiErrorBody {
            code: code.into(),
            error: err.to_string(),
            hint: hint.map(str::to_owned),
        },
        None,
    )
}

/// gzip (level 4) for JSON, HTML, CSS and JS (tower-http's default predicate:
/// > 32 bytes, not images/gRPC/SSE), skipping already-compressed fonts.
///
/// Brotli is intentionally omitted: `tower-http` does not expose `lgwin`, so
/// `brotli` allocates an 8 MiB ring buffer + tables per concurrent stream
/// (+90 MiB retained `RssAnon` across Tokio worker arenas) while gzip level 4
/// hits the same ~26–30 KiB wire size at ~2× lower CPU and ~11× less RAM.
fn compression() -> CompressionLayer<impl Predicate> {
    CompressionLayer::new()
        .quality(CompressionLevel::Precise(4))
        .compress_when(
            DefaultPredicate::new()
                .and(NotForContentType::const_new("font/"))
                .and(|_, _, _: &HeaderMap, ext: &axum::http::Extensions| {
                    ext.get::<payload::Negotiated>().is_none()
                }),
        )
}

/// Server-side WebSocket keepalive: NAT/Wi-Fi idle timeouts never silently
/// drop an idle remote or TV connection.
const WS_PING_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
/// Drop a silent half-open WebSocket when no inbound frame (including Pong)
/// arrives within this window while reading.
const WS_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);
/// Maximum wait for an incumbent Open-LAN TV socket to answer a liveness Ping
/// before a reconnecting socket may replace it.
const WS_OWNER_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(2500);
/// Cap close-frame flush so dead half-open peers cannot stall teardown.
const WS_CLOSE_FLUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

pub fn create_router(state: Arc<BrainState>) -> Router {
    state
        .plugins
        .observe_health(Arc::new(crate::provider_health::Observer(Arc::downgrade(
            &state,
        ))));
    let cors_state = state.clone();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(
            move |origin: &HeaderValue, request| {
                origin
                    .to_str()
                    .is_ok_and(|o| tv_api_origin_allowed(&cors_state, o, &request.headers))
            },
        ))
        // A packaged Tizen app is recognised by its User-Agent too, so caches must key on it.
        .vary([
            header::ORIGIN,
            header::ACCESS_CONTROL_REQUEST_METHOD,
            header::ACCESS_CONTROL_REQUEST_HEADERS,
            header::USER_AGENT,
        ])
        .expose_headers([header::RETRY_AFTER])
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            admin::SETUP_HEADER,
            header::HeaderName::from_static("x-velvet-parental-token"),
            header::HeaderName::from_static("x-velvet-device"),
            header::HeaderName::from_static("x-velvet-profile"),
        ]);
    // The phone remote shell is public static content (auth-exempt): served
    // outside CORS, compressed, from an in-memory cache with ETags.
    // Mounted at `/` as well as `/remote` so `http://velvet.local:7420` and
    // `http://192.168.x.x:7420` open the remote directly without a `/remote` suffix.
    let remote = Router::new()
        .route("/", get(remote_index))
        .route("/remote", get(remote_index))
        .route("/remote/", get(remote_index))
        .route("/remote/{*path}", get(remote_static))
        .layer(compression());
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/pairing", get(pairing))
        .route("/api/v1/pairing/qr.svg", get(pairing_qr))
        .route("/api/v1/pairing/exchange", post(pairing_exchange))
        .route("/api/v1/identity/challenge", post(identity_challenge))
        .route("/api/v1/ws/ticket", post(ws_ticket))
        .route("/api/v1/home", get(home))
        .route(
            "/api/v1/discovery",
            crate::lenses::discovery_route().layer(middleware::from_fn_with_state(
                state.clone(),
                filter_discovery,
            )),
        )
        .route("/api/v1/discovery/lenses", get(crate::lenses::lens_presets))
        .route("/api/v1/anime/discovery", get(anime_discovery))
        .route("/api/v1/works/by-media/{media_id}", get(work_by_media))
        .route("/api/v1/works/{work_id}", get(work_detail))
        .route("/api/v1/works/{work_id}/units", get(work_units))
        .route(
            "/api/v1/works/{work_id}/units/{unit}/timeline",
            get(work_unit_timeline_get)
                .post(work_unit_timeline_post)
                .layer(axum::extract::DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/api/v1/works/{work_id}/prefs",
            get(work_prefs_get).post(work_prefs_post),
        )
        .route("/api/v1/feed/{feed}", get(feed_page))
        .route("/api/v1/library/facets", get(library_facets))
        .route("/api/v1/library/collection/{id}", get(library_collection))
        .route("/api/v1/series/{tmdb_id}", get(series_detail))
        .route(
            "/api/v1/series/{tmdb_id}/season/{season}",
            get(season_episodes),
        )
        .route(
            "/api/v1/series/{tmdb_id}/season/{season}/episode/{episode}/segments",
            get(episode_segments)
                .post(episode_timeline)
                .layer(axum::extract::DefaultBodyLimit::max(256 * 1024)),
        )
        .route("/api/v1/search", get(search))
        .route("/api/v1/recall", get(recall))
        .route("/api/v1/connections/{kind}/{id}", get(connection_wall))
        .route(
            "/api/v1/throw/resolve",
            post(crate::throw::resolve_route)
                .layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/api/v1/media/{id}", get(media_detail))
        .route("/api/v1/media/{id}/connections", get(media_connections))
        .route("/api/v1/streams/resolve", post(resolve_stream))
        .route(
            "/api/v1/streams/play",
            post(play_stream).layer(middleware::map_response(no_store_async)),
        )
        .route("/api/v1/streams/release", post(release_stream))
        .route("/api/v1/playback/outcome", post(playback_outcome))
        .route("/api/v1/subtitles/search", post(search_subtitles))
        // Every reply on the capability route, extractor rejections included, is no-store.
        .route(
            "/api/v1/subtitles/sync",
            get(subtitle_sync_status).layer(axum::middleware::map_response(no_store_async)),
        )
        .route("/api/v1/trailer/{kind}/{tmdb_id}", get(trailer))
        .route(
            "/api/v1/trailer/{kind}/{tmdb_id}/stream",
            get(trailer_stream),
        )
        .route("/api/v1/progress", post(crate::playhead::progress))
        .route("/api/v1/progress/batch", post(progress_batch))
        .route("/api/v1/history/remove", post(history_remove))
        .route("/api/v1/history/restore", post(history_restore))
        // Every reply, extractor rejections included, is private and no-store.
        .route(
            "/api/v1/watched",
            post(mark_watched)
                .layer(axum::extract::DefaultBodyLimit::max(512 * 1024))
                .layer(axum::middleware::map_response(no_store_async)),
        )
        .route(
            "/api/v1/saved",
            get(list_saved)
                .post(set_saved)
                .layer(axum::extract::DefaultBodyLimit::max(64 * 1024))
                .layer(axum::middleware::map_response(no_store_async)),
        )
        .route("/api/v1/devices/register", post(register_device))
        .route("/api/v1/devices/{device_id}/audience", post(set_audience))
        .route("/api/v1/system/update", get(system_update))
        .route("/api/v1/system/status", get(system_status))
        .merge(crate::plans::routes())
        .merge(crate::household::routes())
        .merge(crate::profiles::routes())
        .merge(crate::radar::routes())
        .merge(crate::reception::routes())
        .merge(crate::wrestling::routes())
        .merge(crate::watch::routes::control_routes(state.clone()))
        .merge(crate::watch::direct_subs::routes())
        .merge(crate::local::stream::control_routes())
        .merge(crate::pins::routes())
        .merge(crate::season::routes())
        .merge(admin::routes())
        .layer(compression())
        // WebSocket upgrades stay outside the compression layer.
        .route("/ws/remote", get(remote_ws))
        .fallback(|| async { api_error(StatusCode::NOT_FOUND, "route not found") })
        .method_not_allowed_fallback(|| async {
            api_error(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
        })
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::profiles::scoped,
        ))
        .layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .layer(cors)
        .merge(remote)
        // Public, content-addressed and auth-exempt: mounted outside the CORS
        // layer so responses carry no `Vary: origin, ...` header and every
        // client (OkHttp, Coil, browsers) caches one immutable copy per URL.
        // Same-origin and cross-origin <img> loads never need CORS.
        .route("/api/v1/artwork/{variant}/{filename}", get(artwork))
        .route("/api/v1/subtitles/file/{filename}", get(subtitle_file))
        // Watch Here media: no bearer (a native <video> cannot send one), the session
        // capability instead; outside CORS and compression.
        .merge(crate::local::stream::media_routes())
        .merge(
            crate::watch::routes::media_routes()
                .merge(crate::adapters::media_routes())
                .merge(crate::addon_media::media_routes())
                .merge(crate::lan_ignition::media_routes())
                .route_layer(middleware::from_fn_with_state(state.clone(), track_relay)),
        )
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_trusted_host,
        ))
        // Outside every check: a 401, 403 or 404 on a plan or Watch Here path is private too.
        .layer(middleware::from_fn(private_route_headers))
        // Spans record the path only (never query strings or capability tokens).
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request| {
                let path = logged_path(request.uri().path());
                tracing::debug_span!(
                    "request",
                    method = %request.method(),
                    path = %path,
                    version = ?request.version()
                )
            }),
        )
        .with_state(state)
}

/// Keep indexing off the disk until the response body is consumed or
/// dropped. Direct local playback holds the same guard in its file reader.
async fn track_relay(
    State(state): State<Arc<BrainState>>,
    request: Request,
    next: Next,
) -> Response {
    let response = next.run(request).await;
    if !response.status().is_success() || axum::body::HttpBody::is_end_stream(response.body()) {
        return response;
    }
    response.map(|body| {
        Body::new(RelayBody {
            body,
            _relay: state.watch.relays.subscribe(),
        })
    })
}

// Preserve trailers and exact sizes so Hyper can still set Content-Length.
struct RelayBody {
    body: Body,
    _relay: tokio::sync::watch::Receiver<()>,
}

impl http_body::Body for RelayBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        std::pin::Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}

/// A request path as a span or a log line may show it: a path segment that
/// is a capability (a LAN stream token, a Watch Here session, the id of a
/// stream relayed for an addon) is masked.
fn logged_path(raw_path: &str) -> &str {
    if raw_path == "/api/v1/streams/lan/telemetry" {
        raw_path
    } else if raw_path.starts_with("/api/v1/streams/lan/") {
        "/api/v1/streams/lan/{token}"
    } else if raw_path.starts_with("/api/v1/watch/") {
        "/api/v1/watch/{sid}"
    } else if let Some(masked) = crate::addon_media::masked_path(raw_path) {
        masked
    } else {
        raw_path
    }
}

/// `scheme://host[:port]` of a configured URL, for the CORS/WS allowlist.
fn origin_of(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw).ok()?;
    let origin = url.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

/// Browser origins allowed to call the API / open the remote WebSocket:
/// loopback, RFC1918 LAN, Tailscale CGNAT (100.64/10), plus the configured
/// `lan_url` / `tailscale_url` origins. Everything else (e.g. a malicious
/// public site running in a LAN browser) is refused.
///
/// `extra` entries are exact `scheme://host[:port]` origins; this brain's own
/// mDNS origin arrives that way from [`configured_origins`].
pub fn is_trusted_origin(origin: &str, extra: &[String]) -> bool {
    let origin = origin.trim();
    if extra.iter().any(|o| o.eq_ignore_ascii_case(origin)) {
        return true;
    }
    let Ok(url) = reqwest::Url::parse(origin) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(v4)) => is_trusted_ip(IpAddr::V4(v4)),
        Some(url::Host::Ipv6(v6)) => is_trusted_ip(IpAddr::V6(v6)),
        None => false,
    }
}

fn is_trusted_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_link_local()
                || o[0] == 10
                || (o[0] == 172 && (16..=31).contains(&o[1]))
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 100 && (64..=127).contains(&o[1]))
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| is_trusted_ip(IpAddr::V4(v4)))
        }
    }
}

/// Exact packaged TV app origins permitted on TV API CORS and `/ws/remote`.
/// Never a wildcard `file://` match, and intentionally excluded from
/// [`configured_origins`] so admin/setup origin checks never trust packaged TV origins.
pub const PACKAGED_TV_ORIGINS: &[&str] = &["file://tv.getvelvet-webos"];

/// What every packaged Tizen app sends. It names no app, and a downloaded page in a desktop
/// browser can send it too, so it counts only together with [`is_samsung_tv`].
const PACKAGED_TIZEN_ORIGIN: &str = "file://";

/// The one origin rule for the TV API: its CORS layer and `/ws/remote`. Admin and setup routes
/// use [`admin::scoped_origin_allowed`] and never trust a packaged TV app.
///
/// Page scripts cannot choose the `User-Agent` of a preflight or a WebSocket upgrade, which keeps
/// desktop `file://` pages out. Two apps on one Samsung TV still look alike here: only
/// `require_auth = true`, with its per-TV bearer, tells them apart.
pub(crate) fn tv_api_origin_allowed(state: &BrainState, origin: &str, headers: &HeaderMap) -> bool {
    is_trusted_origin(origin, &tv_api_origins(state))
        || (origin.trim() == PACKAGED_TIZEN_ORIGIN && is_samsung_tv(headers))
}

/// Samsung TVs open their `User-Agent` comment with `SMART-TV` and name `Tizen <version>` in it,
/// as in `Mozilla/5.0 (SMART-TV; LINUX; Tizen 5.5) AppleWebKit/537.36 ...`.
fn is_samsung_tv(headers: &HeaderMap) -> bool {
    let mut agents = headers.get_all(header::USER_AGENT).iter();
    let (Some(agent), None) = (agents.next(), agents.next()) else {
        return false;
    };
    let Some((comment, _)) = agent
        .to_str()
        .ok()
        .and_then(|agent| agent.strip_prefix("Mozilla/5.0 ("))
        .and_then(|rest| rest.split_once(')'))
    else {
        return false;
    };
    let tokens = || comment.split(';').map(str::trim);
    tokens().any(|t| t == "SMART-TV")
        && tokens().any(|t| {
            t.strip_prefix("Tizen ")
                .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
        })
}

fn configured_origins(state: &BrainState) -> Vec<String> {
    let tailscale_name = state.tailscale_name_url();
    [
        state.config.lan_url.as_deref(),
        state.config.tailscale_url.as_deref(),
        tailscale_name.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(origin_of)
    .chain(mdns_origins(state))
    .collect()
}

pub(crate) fn tv_api_origins(state: &BrainState) -> Vec<String> {
    configured_origins(state)
        .into_iter()
        .chain(PACKAGED_TV_ORIGINS.iter().map(|s| (*s).to_owned()))
        .collect()
}

/// Extract a single valid UTF-8 `Origin` header, rejecting duplicate or malformed values.
fn single_origin_header(headers: &HeaderMap) -> Result<Option<String>, ()> {
    let mut iter = headers.get_all(header::ORIGIN).iter();
    let Some(first) = iter.next() else {
        return Ok(None);
    };
    if iter.next().is_some() {
        return Err(());
    }
    let s = first.to_str().map_err(|_| ())?.trim();
    if s.is_empty() {
        return Err(());
    }
    Ok(Some(s.to_owned()))
}

/// Exact browser origins of this brain under its mDNS names: the active
/// friendly name (`http://velvet.local:<port>`, or `velvet-2.local` after
/// RFC 6762 conflict rename) when mDNS advertisement is running, plus the
/// stable `http://velvet-<brain_id>.local:<port>` fallback. Port 0 is never
/// trusted, and only these exact origin tuples are trusted.
fn mdns_origins(state: &BrainState) -> Vec<String> {
    let Some(port) = state.effective_port() else {
        return Vec::new();
    };
    let mut origins = Vec::with_capacity(2);
    if let Some(url) = state.mdns_url() {
        origins.push(url);
    }
    let stable_host = format!("velvet-{}.local", state.brain_id()).to_ascii_lowercase();
    let stable_origin = if port == 80 {
        format!("http://{stable_host}")
    } else {
        format!("http://{stable_host}:{port}")
    };
    if !origins
        .iter()
        .any(|o| o.eq_ignore_ascii_case(&stable_origin))
    {
        origins.push(stable_origin);
    }
    origins
}

/// Routes reachable without a bearer token when `require_auth` is on. The
/// remote shell and content-addressed artwork carry no private data (image
/// loaders on the TV cannot attach headers); `/api/v1/pairing` and
/// `/api/v1/pairing/qr.svg` redact the code for callers without an admin or
/// remote bearer token when auth is required.
fn auth_exempt(path: &str) -> bool {
    path == "/"
        || path == "/health"
        || path == "/api/v1"
        || path == "/api/v1/setup/status"
        || path == "/api/v1/pairing"
        || path == "/api/v1/pairing/qr.svg"
        || path == "/api/v1/pairing/exchange"
        || path == "/api/v1/identity/challenge"
        || path == "/api/v1/ws/ticket"
        || path == "/ws/remote"
        || path == "/remote"
        || path.starts_with("/remote/")
        || path.starts_with("/api/v1/artwork/")
        || path.starts_with("/api/v1/subtitles/file/")
        // Trailer proxy: the stream URL carries its own signed `?t=` capability
        // (minted only alongside a normal trailer lookup) because players
        // cannot attach a bearer header to a media URL.
        || (path.starts_with("/api/v1/trailer/") && path.ends_with("/stream"))
}

fn bearer_token_from_headers(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim().to_string())
}

async fn bearer_role(state: &BrainState, headers: &HeaderMap) -> Option<EnrolledRole> {
    state.token_role(&bearer_token_from_headers(headers)?).await
}

async fn require_auth(
    State(state): State<Arc<BrainState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if request.method() != Method::OPTIONS
        && let Some(access) = admin::scoped_access(request.method(), path)
    {
        if let Err(err) = admin::authorize(&state, &mut request, access).await {
            return err.into_response();
        }
        let mut response = next.run(request).await;
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    }
    if request.method() == Method::OPTIONS || auth_exempt(path) {
        return next.run(request).await;
    }
    let profile_admin =
        path.starts_with("/api/v1/profiles") && admin::privileged(&state, request.headers());
    let access = match bearer_role(&state, request.headers()).await {
        None if profile_admin => ClientAccess::OpenLan,
        Some(role) => ClientAccess::Enrolled(role),
        None if !state.config.require_auth
            && !request.headers().contains_key(header::AUTHORIZATION) =>
        {
            ClientAccess::OpenLan
        }
        None => {
            return api_error(StatusCode::UNAUTHORIZED, "missing or invalid bearer token")
                .into_response();
        }
    };
    request.extensions_mut().insert(access);
    next.run(request).await
}

#[derive(Deserialize)]
struct IdentityChallenge {
    nonce: String,
}

async fn identity_challenge(
    State(state): State<Arc<BrainState>>,
    Json(challenge): Json<IdentityChallenge>,
) -> Result<impl IntoResponse, ApiError> {
    let mut nonce = [0; 32];
    hex::decode_to_slice(challenge.nonce, &mut nonce)
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "expected a 32-byte hex nonce"))?;
    let proof = state
        .identity
        .sign(&nonce, state.config.require_auth)
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(proof)))
}

async fn ws_ticket(
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let origin = single_origin_header(&headers)
        .map_err(|()| api_error(StatusCode::BAD_REQUEST, "invalid Origin header"))?;
    let Some(token) = bearer_token_from_headers(&headers) else {
        return Err(api_error(
            StatusCode::UNAUTHORIZED,
            "missing or invalid bearer token",
        ));
    };
    let Some(token_hash) = BrainState::token_hash(&token) else {
        return Err(api_error(
            StatusCode::UNAUTHORIZED,
            "missing or invalid bearer token",
        ));
    };
    let role = match state.enrolled_role_for_hash(&token_hash).await {
        Some(role @ (EnrolledRole::Remote | EnrolledRole::Tv(_))) => role,
        None => {
            return Err(api_error(
                StatusCode::UNAUTHORIZED,
                "missing or invalid bearer token",
            ));
        }
    };
    let ticket = state
        .ws_tickets
        .mint(role, token_hash, origin, Instant::now())
        .ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "too many pending WebSocket tickets",
            )
        })?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "ticket": ticket,
            "expires_in": crate::tickets::TTL.as_secs(),
        })),
    ))
}

fn request_host(request: &Request) -> Option<&str> {
    request
        .uri()
        .authority()
        .map(|authority| authority.as_str())
        .or_else(|| request.headers().get(header::HOST)?.to_str().ok())
}

async fn require_trusted_host(
    State(state): State<Arc<BrainState>>,
    request: Request,
    next: Next,
) -> Response {
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let host = hosts.next();
    if hosts.next().is_some()
        || (host.is_none()
            && request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .is_some())
        || host.is_some_and(|value| {
            !value
                .to_str()
                .is_ok_and(|host| admin::host_allowed(host, &state))
        })
        || request
            .uri()
            .authority()
            .is_some_and(|authority| !admin::host_allowed(authority.as_str(), &state))
    {
        let rejected_host = host
            .and_then(|v| v.to_str().ok())
            .or_else(|| request.uri().authority().map(|a| a.as_str()))
            .unwrap_or("<missing>");
        tracing::warn!(
            host = %rejected_host,
            path = %logged_path(request.uri().path()),
            "rejected HTTP request with untrusted Host header"
        );
        return api_error(StatusCode::FORBIDDEN, "untrusted host").into_response();
    }
    next.run(request).await
}

pub(crate) fn peer_ip(connect: Option<&Extension<ConnectInfo<SocketAddr>>>) -> Option<IpAddr> {
    connect.map(|Extension(ConnectInfo(addr))| addr.ip())
}

#[derive(Deserialize, Default)]
struct HealthQuery {
    #[serde(default)]
    check_wan: Option<u8>,
}

async fn health(
    State(state): State<Arc<BrainState>>,
    Query(query): Query<HealthQuery>,
) -> impl IntoResponse {
    if query.check_wan == Some(1) {
        // Coalesced + 4s-cached probe: never forces serialized 2s+2s waits across concurrent TVs.
        let _ = state.wan.confirm_offline().await;
    }
    let plugins = state.plugins.loaded_plugins();
    Json(json!({
        "status": "ok",
        "version": env!("VELVET_VERSION"),
        "uptime_secs": state.started.elapsed().as_secs(),
        "brain_name": state.config.name,
        "brain_id": state.brain_id(),
        "plugins": plugins,
        "plugin_count": plugins.len(),
        // Public route: a count only, never addon names, hosts, or URLs.
        "custom_addon_count": state.plugins.active_addon_count(),
        "ranker": velvet_ranker::kernel_engine_name(),
        "wan": state.wan.state().as_str(),
    }))
}

fn is_lan_direct_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let h = host
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if h == "localhost"
        || h == "::1"
        || h.ends_with(".local")
        || h.ends_with(".lan")
        || h.ends_with(".home.arpa")
        || h.ends_with(".internal")
        || h.ends_with(".localhost")
    {
        return true;
    }
    if h.ends_with(".ts.net") || h.starts_with("fd7a:115c:a1e0:") {
        return false;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
            std::net::IpAddr::V6(v6) => {
                let seg0 = v6.segments()[0];
                v6.is_loopback() || (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
            }
        };
    }
    !h.contains('.') && !h.is_empty()
}

fn public_addon_transport(
    scope: Option<velvet_plugins::NetworkScope>,
    error: velvet_plugins::PlaybackError,
) -> bool {
    use velvet_plugins::{AddonError, NetworkScope, PlaybackError};
    scope == Some(NetworkScope::Public)
        && matches!(
            error,
            PlaybackError::Addon(AddonError::Network | AddonError::Timeout(_))
        )
}

fn is_upstream_transport_api_error(err: &ApiError) -> bool {
    let status = err.0;
    if !matches!(
        status,
        StatusCode::BAD_GATEWAY | StatusCode::GATEWAY_TIMEOUT | StatusCode::SERVICE_UNAVAILABLE
    ) {
        return false;
    }
    matches!(
        err.1.code.as_str(),
        "PROVIDER_TIMEOUT" | "PROVIDER_UNREACHABLE"
    )
}

fn brain_no_internet_error() -> ApiError {
    coded_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "BRAIN_NO_INTERNET",
        "Velvet Brain has no internet.",
        Some("Check your router."),
    )
    .with_fields(json!({ "retry_after": 5 }))
}

fn playhead_superseded_error(owner_name: Option<String>) -> ApiError {
    coded_error(
        StatusCode::CONFLICT,
        "SUPERSEDED",
        "Playback moved to another device.",
        None,
    )
    .with_fields(json!({
        "reason": "superseded",
        "owner_name": owner_name,
    }))
}

async fn system_status(
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    if uri.query().is_some_and(|q| !q.is_empty()) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "unknown query parameter",
        ));
    }
    let p = state.content_profile().await?;
    let restricted = p.is_restricted() || !crate::parental::external_sources_allowed(&p);
    let locked = crate::profiles::guardian_length(&state).await?.is_some()
        && !crate::profiles::granted(&state, &headers, "household");
    Ok(Json(state.system_status(restricted, locked)))
}

async fn system_update(
    State(state): State<Arc<BrainState>>,
    uri: axum::http::Uri,
) -> Result<impl IntoResponse, ApiError> {
    if uri.query().is_some_and(|q| !q.is_empty()) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "unknown query parameter",
        ));
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(state.update_checker.snapshot()),
    ))
}

async fn pairing_code_visible(
    state: &BrainState,
    headers: &HeaderMap,
    uri: &axum::http::Uri,
) -> bool {
    if !state.config.require_auth {
        return true;
    }
    // The host middleware checks both the Host header and URI authority.
    // Under `require_auth = true`, the 6-digit phone pair code exchanges for an
    // admin-capable `Remote` bearer, so only admin tokens and enrolled `Remote`
    // bearers may read it — never device-scoped `Tv` bearers.
    let host = uri
        .authority()
        .map(|authority| authority.as_str())
        .or_else(|| headers.get(header::HOST)?.to_str().ok());
    !admin::forwarded(headers)
        && admin::scoped_origin_allowed(state, headers, host)
        && (admin::admin_token_matches(state, headers)
            || admin::bearer_token_matches(state, headers).await)
}

async fn pairing(
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> impl IntoResponse {
    let mut info = state.pairing_info();
    if !pairing_code_visible(&state, &headers, &uri).await {
        info.pair_code = String::new();
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(info))
}

#[derive(Deserialize)]
struct PairingQrQuery {
    #[serde(default)]
    target: Option<String>,
}

async fn pairing_qr(
    State(state): State<Arc<BrainState>>,
    Query(query): Query<PairingQrQuery>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    let info = state.pairing_info();
    let base_url = match query.target.as_deref() {
        None | Some("mdns") => info
            .mdns_url
            .as_deref()
            .unwrap_or_else(|| info.lan_url.trim_end_matches('/'))
            .trim_end_matches('/'),
        Some("lan") => info.lan_url.trim_end_matches('/'),
        Some("tailscale") => match info.tailscale_url.as_deref() {
            Some(url) => url.trim_end_matches('/'),
            None => {
                return api_error(StatusCode::NOT_FOUND, "tailscale address is not available")
                    .into_response();
            }
        },
        Some(_) => {
            return api_error(
                StatusCode::BAD_REQUEST,
                "target must be 'mdns', 'lan', or 'tailscale'",
            )
            .into_response();
        }
    };
    let include_code = state.config.require_auth
        && !info.pair_code.is_empty()
        && pairing_code_visible(&state, &headers, &uri).await;
    let payload = if include_code {
        format!("{base_url}#pair={}", info.pair_code)
    } else {
        base_url.to_string()
    };
    match crate::cli::qr::render_svg_qr(&payload) {
        Ok(svg) => (
            [
                (header::CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
                (header::CACHE_CONTROL, "no-store"),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; style-src 'none'; sandbox",
                ),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            svg,
        )
            .into_response(),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PairingRole {
    #[default]
    Remote,
    Tv,
}

#[derive(Deserialize)]
struct PairingExchangeRequest {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    device_name: Option<String>,
    #[serde(default)]
    role: PairingRole,
    device_id: Option<String>,
}

async fn pairing_exchange(
    State(state): State<Arc<BrainState>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(request): Json<PairingExchangeRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let ip = peer_ip(connect.as_ref()).unwrap_or(IpAddr::from([0, 0, 0, 0]));
    let credential = match (request.token, request.code) {
        (Some(t), _) if !t.trim().is_empty() => t,
        (_, Some(c)) if !c.trim().is_empty() => c,
        _ => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "a pairing code or pairing link token is required",
            ));
        }
    };
    let role = match (request.role, request.device_id) {
        (PairingRole::Remote, None) => EnrolledRole::Remote,
        (PairingRole::Tv, Some(id))
            if !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) =>
        {
            EnrolledRole::Tv(id)
        }
        _ => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "TV enrollment requires a valid device_id",
            ));
        }
    };
    // Once issued, a pairing exchange must finish even if its HTTP client disconnects.
    let outcome = tokio::spawn(async move {
        state
            .exchange_pairing(
                ip,
                &credential,
                request.device_name.as_deref().unwrap_or_default(),
                role,
            )
            .await
    })
    .await
    .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    match outcome {
        Ok(token) => Ok((
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({ "token": token, "token_type": "Bearer" })),
        )),
        Err(err @ crate::PairingError::AuthDisabled) => Err(coded_error(
            StatusCode::CONFLICT,
            "AUTH_NOT_REQUIRED",
            err.to_string(),
            Some("This Brain does not require authentication; open /remote directly."),
        )),
        Err(err @ crate::PairingError::DeviceAlreadyEnrolled) => {
            Err(api_error(StatusCode::CONFLICT, err))
        }
        Err(err @ crate::PairingError::RateLimited) => {
            Err(api_error(StatusCode::TOO_MANY_REQUESTS, err))
        }
        Err(err @ crate::PairingError::Storage(_)) => {
            Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
        }
        Err(err) => Err(api_error(StatusCode::FORBIDDEN, err)),
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct HomeCacheKey {
    policy_rev: u64,
    radar_epoch: u64,
    provider_generation: u64,
    viewer: String,
    device: Option<String>,
    revision: velvet_db::CommittedRevision,
    air_revision: u64,
    date: chrono::NaiveDate,
    name: String,
    /// The opt-in wrestling section adds / hides `continue-wrestling`.
    wrestling_enabled: bool,
    /// `nfo_precedence` decides what a card says without any database write.
    local_generation: u64,
}

// Lens pages have their own shared, compressed response cache. Filter a
// private copy of the page, leaving the shared payload and cursor intact.
async fn filter_discovery(
    State(state): State<Arc<BrainState>>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if request.method() != Method::POST && request.uri().query().is_none_or(str::is_empty) {
        return Ok(next.run(request).await);
    }
    let p = state.content_profile().await?;
    if !p.is_restricted() {
        return Ok(next.run(request).await);
    }
    request.headers_mut().remove(header::ACCEPT_ENCODING);
    let response = next.run(request).await;
    if !response.status().is_success() {
        return Ok(response);
    }
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .map_err(|_| crate::profiles::blocked())?;
    let mut page: velvet_proto::lenses::DiscoveryPage =
        serde_json::from_slice(&bytes).map_err(|_| crate::profiles::blocked())?;
    let ids: Vec<_> = page
        .items
        .iter()
        .map(|i| (i.media_id.as_deref().unwrap_or(""), Some(i.work_id)))
        .collect();
    let mut mask = state
        .title_mask(&p, &ids)
        .await
        .map_err(|_| crate::profiles::blocked())?
        .into_iter();
    page.items.retain(|_| mask.next() == Some(true));
    page.total_estimate = None;
    Ok(Json(page).into_response())
}

impl BrainState {
    /// Leave what this viewer may see, as their own libraries describe it.
    pub(super) async fn personalize_home(
        &self,
        profile: &velvet_proto::profiles::Profile,
        snapshot: &mut velvet_proto::HomeSnapshot,
    ) -> Result<(), ApiError> {
        if profile.is_restricted() {
            self.filter_cards(
                profile,
                snapshot.rails.iter_mut().map(|r| &mut r.items).collect(),
            )
            .await?;
            snapshot.rails.retain(|r| !r.items.is_empty());
        }
        self.overlay_local_nfo(
            profile,
            snapshot.rails.iter_mut().flat_map(|r| &mut r.items),
        )
        .await;
        Ok(())
    }
}

async fn home(
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let error = |err: anyhow::Error| api_error(StatusCode::INTERNAL_SERVER_ERROR, err);
    state.ensure_warm_catalog().await.map_err(error)?;
    let date = chrono::Utc::now().date_naive();
    let air_revision = || {
        state
            .air_ledger_revision
            .load(std::sync::atomic::Ordering::Acquire)
    };
    let profile = state.content_profile().await?;
    let key = state
        .db
        .committed_revision()
        .await
        .ok()
        .flatten()
        .zip(state.radar.home_epoch(chrono::Utc::now().timestamp()))
        .map(|(revision, radar_epoch)| HomeCacheKey {
            policy_rev: profile.policy_rev,
            radar_epoch,
            provider_generation: state.plugins.provider_generation(),
            viewer: velvet_db::viewer::current(),
            device: crate::profiles::current_device(),
            revision,
            air_revision: air_revision(),
            date,
            name: state.config.name.clone(),
            wrestling_enabled: state.wrestling_enabled(),
            local_generation: state.local_generation(),
        });
    if let Some((_, payload)) = state
        .home_payload
        .lock()
        .unwrap()
        .as_ref()
        .filter(|(k, _)| Some(k) == key.as_ref())
    {
        return Ok(payload.json_response(&headers));
    }
    let (mut snapshot, cacheable) = state.build_home_snapshot(date).await.map_err(error)?;
    state.personalize_home(&profile, &mut snapshot).await?;
    let Some(key) = key.filter(|_| cacheable) else {
        return Ok(Json(snapshot).into_response());
    };
    let payload = Payload::json(&snapshot).map_err(|err| error(err.into()))?;
    let response = payload.json_response(&headers);
    if payload.size() <= payload::CACHE_BYTES
        && state.db.committed_revision().await.ok().flatten() == Some(key.revision)
        && air_revision() == key.air_revision
        && state.local_generation() == key.local_generation
        && state.radar.home_epoch(chrono::Utc::now().timestamp()) == Some(key.radar_epoch)
    {
        *state.home_payload.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, payload));
    }
    Ok(response)
}

#[derive(Debug, Default, Deserialize)]
struct FeedPageParams {
    page: Option<u32>,
    /// Titles on a page of a `library:*` feed, up to 100.
    page_size: Option<u32>,
    /// The TV a Phone Remote browses for (a TV bearer always wins).
    device: Option<String>,
    /// Optional sort override for `library:*` feeds (`recent` | `az`).
    sort: Option<String>,
    /// Filters for `library:*` feeds (see [`crate::library::LibraryFilter`]).
    watch: Option<String>,
    genre: Option<String>,
    tag: Option<String>,
    source: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LibraryFacetsParams {
    section: Option<String>,
}

async fn library_facets(
    State(state): State<Arc<BrainState>>,
    Query(params): Query<LibraryFacetsParams>,
) -> Result<Json<velvet_proto::LibraryFacetsResponse>, ApiError> {
    let section = params.section.as_deref().unwrap_or("all");
    let Some(section) = crate::library::LibrarySection::parse(section) else {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "section must be all, movies, tv, anime, collections, custom:<id> or shelf:<id>",
        ));
    };
    let profile = state.content_profile().await?;
    let facets = crate::library::facets(&state, &profile, section)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    Ok(Json(facets))
}

#[derive(Debug, Deserialize)]
struct CollectionParams {
    /// `az` (the default, as people count) or `recent`.
    sort: Option<String>,
}

async fn library_collection(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
    Query(params): Query<CollectionParams>,
) -> Result<Json<velvet_proto::CollectionDetail>, ApiError> {
    use crate::library::LibrarySort;
    let sort = match params.sort.as_deref().map(str::trim) {
        None | Some("") => LibrarySort::Az,
        Some(raw) => LibrarySort::parse(raw)
            .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "sort must be az or recent"))?,
    };
    let profile = state.content_profile().await?;
    // One answer for a folder that is gone and one the viewer may not see.
    crate::library::collection(&state, &profile, &id, sort)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "collection not found"))
}

async fn feed_page(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    AxumPath(feed): AxumPath<String>,
    Query(params): Query<FeedPageParams>,
) -> Result<Response, ApiError> {
    // An addon's own catalog may well be called `best_wrestling`.
    let addon_feed = velvet_plugins::is_addon_catalog_feed(&feed);
    if !addon_feed && crate::wrestling::is_wrestling_feed(&feed) {
        // Hidden (404) while the section is off; never a provider call.
        return Ok(crate::wrestling::serve_feed(&state, &feed, params.page.unwrap_or(1)).await);
    }
    if crate::library::is_library_feed(&feed) {
        if crate::library::parse_library_feed(&feed, params.sort.as_deref()).is_none() {
            return Err(api_error(StatusCode::BAD_REQUEST, "unknown library feed"));
        }
        let Some(filter) = crate::library::LibraryFilter::parse(
            params.watch.as_deref(),
            params.genre.as_deref(),
            params.tag.as_deref(),
            params.source.as_deref(),
        ) else {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "watch must be all, unwatched or in_progress",
            ));
        };
        let page = crate::library::fetch_library_feed_page(
            &state,
            &feed,
            params.page.unwrap_or(1),
            params.page_size,
            params.sort.as_deref(),
            &filter,
        )
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
        return Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(page)).into_response());
    }
    if crate::series::is_unknown_shelf_feed(&feed) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "unknown studio or network shelf",
        ));
    }
    let mut page = crate::series::fetch_feed_page(&state, &feed, params.page.unwrap_or(1))
        .await
        .map_err(|err| {
            let status = if err.is::<crate::series::UnknownAddonCatalog>() {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::BAD_GATEWAY
            };
            api_error(status, err)
        })?;
    let profile = state.content_profile().await?;
    state.filter_cards(&profile, vec![&mut page.items]).await?;
    if feed.starts_with("saved_") || feed.starts_with("history_") {
        state.overlay_local_nfo(&profile, &mut page.items).await;
    }
    crate::series::stamp_title_watched(&state, &mut page.items);
    // "4K ready" is per TV and never cached with the page.
    if crate::tonight::is_tonight_feed(&feed) {
        let device = requesting_device(access.as_deref(), params.device.as_deref());
        state.prints.apply(device.as_deref(), &mut page.items);
    }
    if feed.starts_with("saved_") || addon_feed {
        return Ok(([(header::CACHE_CONTROL, "private, no-store")], Json(page)).into_response());
    }
    Ok(Json(page).into_response())
}

#[derive(Debug, Deserialize)]
struct RecallParams {
    q: String,
    device: Option<String>,
}

/// Sub-50 ms local-first recall: works and Entity Hops from the local graph,
/// never a provider call. Clients render this first, then merge `/search`.
async fn recall(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    Query(params): Query<RecallParams>,
) -> Response {
    if params.q.len() > 256 {
        return api_error(StatusCode::BAD_REQUEST, "query too long").into_response();
    }
    let device = requesting_device(access.as_deref(), params.device.as_deref());
    let mut body = crate::connections::recall(&state, &params.q, device.as_deref()).await;
    let mut profile = match state.content_profile().await {
        Ok(p) => p,
        Err(err) => return err.into_response(),
    };
    if profile.is_restricted() {
        body.entities.clear();
    }
    // Works don't know a local-only show until somebody watches it, and then the
    // show's own card stands for the work that keeps the history.
    retain_live_local_shows(&state, &mut body.works);
    let mut shows = matching_local_shows(&state, &profile, &params.q);
    shows.retain(|show| body.works.iter().all(|known| known.id != show.id));
    let _ = state.db.attach_latest_progress(&mut shows).await;
    crate::series::stamp_title_watched(&state, &mut shows);
    body.works.append(&mut shows);
    if !crate::parental::catalog_search_allowed(&profile) {
        profile.source_policy.allow_external_sources = false;
        if let Err(err) =
            merge_local_matches(&state, &profile, &mut body.works, &params.q, None).await
        {
            return err.into_response();
        }
        for card in state.search_adapter_items(&params.q, None, 24).await {
            crate::adapters::merge_search_card(&mut body.works, card);
        }
    }
    if let Err(err) = state.filter_cards(&profile, vec![&mut body.works]).await {
        return err.into_response();
    }
    state.overlay_local_nfo(&profile, &mut body.works).await;
    ([(header::CACHE_CONTROL, "private, no-store")], Json(body)).into_response()
}

#[derive(PartialEq, Eq)]
pub(crate) struct WallCacheKey {
    viewer: String,
    revision: velvet_db::CommittedRevision,
    print: crate::connections::PrintStamp,
    kind: velvet_proto::EdgeNodeKind,
    id: String,
    role: Option<velvet_proto::ConnectionRole>,
    device: Option<String>,
}

const GRAPH_CACHE_CONTROL: [(axum::http::HeaderName, &str); 1] =
    [(header::CACHE_CONTROL, "private, no-store")];

#[derive(Debug, Deserialize)]
struct ConnectionWallParams {
    role: Option<String>,
    /// `1` answers from the local graph only (instant first paint).
    local: Option<u8>,
    device: Option<String>,
}

/// A full-screen Connection Wall: `kind` is `person`, `studio` or
/// `collection`; `id` a provider-scoped node id (`tmdb:person:137427`).
/// `kind=work` with `role=similar_to` is the "More like this" wall for one
/// title (`tmdb:movie:<n>`, `tmdb:tv:<n>`, `anilist:media:<n>`).
async fn connection_wall(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    AxumPath((kind, id)): AxumPath<(String, String)>,
    Query(params): Query<ConnectionWallParams>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // `work` is only ever a "More like this" wall (`role=similar_to`);
    // `wall_node_agrees` refuses it with any other role (or none).
    let kind = velvet_proto::EdgeNodeKind::parse(&kind).ok_or_else(|| {
        api_error(
            StatusCode::BAD_REQUEST,
            "kind must be person, studio, collection or work",
        )
    })?;
    if id.trim().is_empty() || id.len() > 256 {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid connection id"));
    }
    let role = match params.role.as_deref().filter(|r| !r.is_empty()) {
        Some(raw) => Some(
            velvet_proto::ConnectionRole::parse(raw)
                .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "unknown connection role"))?,
        ),
        None => None,
    };
    // Kind, id prefix and role must name one node before any provider is asked
    // or graph metadata is written (`person` + `tmdb:company:1` never dispatches).
    if !crate::connections::wall_node_agrees(kind, &id, role) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "connection id does not match its kind and role",
        ));
    }
    let device = requesting_device(access.as_deref(), params.device.as_deref());
    let local = params.local == Some(1);
    let id = crate::connections::canonical_wall_node_id(&id);
    let profile = state.content_profile().await?;
    if kind == velvet_proto::EdgeNodeKind::Work {
        let media = id
            .strip_prefix("tmdb:")
            .map(str::to_owned)
            .or_else(|| id.strip_prefix("anilist:media:").map(|a| format!("al:{a}")));
        state
            .require_title(&profile, media.as_deref().unwrap_or(&id))
            .await?;
    }
    let key = if !profile.is_restricted() && local && device.as_ref().is_none_or(|d| d.len() <= 256)
    {
        state
            .db
            .committed_revision()
            .await
            .ok()
            .flatten()
            .map(|revision| WallCacheKey {
                viewer: velvet_db::viewer::current(),
                revision,
                print: state.prints.stamp(device.as_deref()),
                kind,
                id: id.to_string(),
                role,
                device: device.clone(),
            })
    } else {
        None
    };
    if let Some(payload) = key.as_ref().and_then(|k| state.wall_payloads.get(k)) {
        return Ok((GRAPH_CACHE_CONTROL, payload.json_response(&headers)).into_response());
    }
    let mut wall =
        crate::connections::connection_wall(&state, kind, &id, role, local, device.as_deref())
            .await
            .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "connection not found"))?;
    if profile.is_restricted() {
        state.filter_cards(&profile, vec![&mut wall.items]).await?;
        wall.total = wall.items.len() as u32;
        wall.watched = wall.items.iter().filter(|i| i.watched).count() as u32;
        wall.summary = velvet_proto::connections::wall_summary(&wall.items);
    }
    let Some(key) = key else {
        return Ok((GRAPH_CACHE_CONTROL, Json(wall)).into_response());
    };
    let Ok(payload) = Payload::json(&wall) else {
        return Ok((GRAPH_CACHE_CONTROL, Json(wall)).into_response());
    };
    let response = (GRAPH_CACHE_CONTROL, payload.json_response(&headers)).into_response();
    if state.db.committed_revision().await.ok().flatten() == Some(key.revision)
        && state.prints.stamp(device.as_deref()) == key.print
    {
        state.wall_payloads.put(key, payload);
    }
    Ok(response)
}

/// The Detail Connection Strip for one title (hydrating a cold graph for a
/// few seconds at most).
async fn media_connections(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Vec<velvet_proto::WorkConnection>>, ApiError> {
    if id.trim().is_empty() || id.len() > 256 {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid media id"));
    }
    state.check_media(&id).await?;
    let id = crate::imdb::known_media_id(&state, &id).await.unwrap_or(id);
    Ok(Json(
        crate::connections::media_connections(&state, &id).await,
    ))
}

async fn anime_discovery(State(state): State<Arc<BrainState>>) -> Result<Response, ApiError> {
    let mut catalog = crate::anime::anime_discovery_catalog(&state).await;
    let has_library = state.has_local_libraries() || state.adapters.has_enabled_adapters();
    // Clients replace every anime category of `/api/v1/discovery` with these,
    // so whatever else lives in that section has to be repeated here. An empty
    // catalog tells them to keep the legacy ones.
    if !catalog.categories.is_empty() && (has_library || state.plugins.active_addon_count() > 0) {
        let profile = state.content_profile().await?;
        let addons = crate::series::viewer_addon_shelves(&state, &profile).await;
        catalog.categories.extend(
            addons
                .categories
                .into_iter()
                .filter(|c| c.section == "anime"),
        );
        if has_library
            && let Some(summary) = crate::library::discovery_summary(&state, &profile).await
            && let Some(cat) = crate::library::legacy_list_categories(&state, &profile, &summary)
                .into_iter()
                .find(|c| c.section == "anime")
        {
            catalog.categories.insert(0, cat);
        }
        return Ok((
            [(header::CACHE_CONTROL, "private, no-store")],
            Json(catalog),
        )
            .into_response());
    }
    Ok(Json(catalog).into_response())
}

fn is_prefetch_request(headers: &HeaderMap) -> bool {
    headers
        .get(crate::prefetch::PREFETCH_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            let trimmed = s.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

async fn work_detail(
    Query(query): Query<SeriesQuery>,
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
    AxumPath(work_id): AxumPath<i64>,
) -> Result<Response, ApiError> {
    if work_id <= 0 {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid work_id"));
    }
    let prefetch = is_prefetch_request(&headers);
    let _permit = if prefetch {
        match state.prefetch.try_acquire_prefetch() {
            Some(permit) => Some(permit),
            None => return Ok(StatusCode::NO_CONTENT.into_response()),
        }
    } else {
        None
    };
    checked_work_detail(&state, work_id, prefetch, query).await
}

async fn work_by_media(
    Query(query): Query<SeriesQuery>,
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
    AxumPath(media_id): AxumPath<String>,
) -> Result<Response, ApiError> {
    let prefetch = is_prefetch_request(&headers);
    let _permit = if prefetch {
        match state.prefetch.try_acquire_prefetch() {
            Some(permit) => Some(permit),
            None => return Ok(StatusCode::NO_CONTENT.into_response()),
        }
    } else {
        None
    };
    state.check_media(&media_id).await?;
    let work_id = match crate::anime::resolve_media_to_work_id(&state, &media_id).await {
        Ok(id) => id,
        Err(_) if prefetch => {
            state.prefetch.record_prefetch_failure();
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        Err(err) => return Err(api_error(StatusCode::NOT_FOUND, err)),
    };
    checked_work_detail(&state, work_id, prefetch, query).await
}

async fn checked_work_detail(
    state: &Arc<BrainState>,
    work_id: i64,
    prefetch: bool,
    query: SeriesQuery,
) -> Result<Response, ApiError> {
    state.check_media(&format!("work:{work_id}")).await?;
    match Box::pin(crate::anime::work_detail_scoped(
        state,
        work_id,
        query.specials(),
        query.scope(state).await?,
    ))
    .await
    {
        Ok(mut body) => {
            state.check_catalog_card(&body.item).await?;
            let p = state.content_profile().await?;
            if p.is_restricted() {
                state
                    .require_title(&p, &format!("work:{}", body.active_work_id))
                    .await?;
                let ids: Vec<_> = body
                    .spine
                    .iter()
                    .map(|i| (i.media_id.as_deref().unwrap_or(""), Some(i.work_id)))
                    .collect();
                let mut mask = state
                    .title_mask(&p, &ids)
                    .await
                    .map_err(|_| crate::profiles::blocked())?
                    .into_iter();
                body.spine.retain(|_| mask.next() == Some(true));
                if let Some(next) = &body.next_up
                    && state
                        .require_title(&p, &format!("work:{}", next.work_id))
                        .await
                        .is_err()
                {
                    body.next_up = None;
                }
            }
            body.extras = crate::library::title_extras(state, &body.item, Some(body.work_id)).await;
            Ok(Json(body).into_response())
        }
        Err(_) if prefetch => {
            state.prefetch.record_prefetch_failure();
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Err(err) => Err(api_error(StatusCode::NOT_FOUND, err)),
    }
}

#[derive(Deserialize)]
struct WorkUnitsQuery {
    #[serde(flatten)]
    series: SeriesQuery,
    from: Option<u32>,
    limit: Option<u32>,
    /// `specials`, or `season=0` as on series pages: only the Season 0 episodes.
    #[serde(rename = "scope")]
    part: Option<String>,
    season: Option<String>,
}

async fn work_units(
    State(state): State<Arc<BrainState>>,
    AxumPath(work_id): AxumPath<i64>,
    Query(q): Query<WorkUnitsQuery>,
) -> Result<Json<velvet_proto::anime::WorkUnitsResponse>, ApiError> {
    if work_id <= 0 {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid work_id"));
    }
    state.check_media(&format!("work:{work_id}")).await?;
    let page = (q.from.unwrap_or(1), q.limit.unwrap_or(24));
    let only_specials = match (q.part.as_deref(), q.season.as_deref()) {
        (Some("specials"), None | Some("0")) | (None, Some("0")) => true,
        (None, None) => false,
        _ => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "units are listed whole, or with scope=specials",
            ));
        }
    };
    let units = if only_specials {
        crate::anime::work_specials(&state, work_id, page).await
    } else {
        let scope = q.series.scope(&state).await?;
        crate::anime::work_units_scoped(&state, work_id, page, q.series.specials(), scope).await
    };
    units
        .map(Json)
        .map_err(|err| api_error(StatusCode::NOT_FOUND, err))
}

async fn work_unit_timeline_get(
    State(state): State<Arc<BrainState>>,
    AxumPath((work_id, unit)): AxumPath<(i64, u32)>,
    Query(query): Query<crate::segments::TimelineQuery>,
) -> impl IntoResponse {
    work_unit_timeline_response(state, work_id, unit, query, Default::default()).await
}

async fn work_unit_timeline_post(
    State(state): State<Arc<BrainState>>,
    AxumPath((work_id, unit)): AxumPath<(i64, u32)>,
    Query(query): Query<crate::segments::TimelineQuery>,
    Json(input): Json<velvet_proto::timeline::TimelineInput>,
) -> impl IntoResponse {
    work_unit_timeline_response(state, work_id, unit, query, input).await
}

async fn work_unit_timeline_response(
    state: Arc<BrainState>,
    work_id: i64,
    unit: u32,
    query: crate::segments::TimelineQuery,
    input: velvet_proto::timeline::TimelineInput,
) -> impl IntoResponse {
    let response =
        if work_id > 0 && unit > 0 && query.valid() && crate::segments::valid_input(&input) {
            match crate::anime::fetch_work_unit_timeline(&state, work_id, unit, query, input).await
            {
                Ok(seg) => {
                    let wrestling = state
                        .db
                        .get_work(work_id)
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|w| w.domain == velvet_proto::WorkDomain::Wrestling);
                    Json(if wrestling {
                        crate::segments::wrestling_guard(seg)
                    } else {
                        seg
                    })
                    .into_response()
                }
                Err(err) => api_error(StatusCode::NOT_FOUND, err).into_response(),
            }
        } else {
            api_error(
                StatusCode::BAD_REQUEST,
                "invalid work timeline coordinates or input",
            )
            .into_response()
        };
    ([(header::CACHE_CONTROL, "private, no-store")], response)
}

async fn work_prefs_get(
    State(state): State<Arc<BrainState>>,
    AxumPath(work_id): AxumPath<i64>,
) -> Result<Json<velvet_proto::anime::WorkPrefsResponse>, ApiError> {
    if work_id <= 0 {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid work_id"));
    }
    if state
        .db
        .get_work(work_id)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?
        .is_none()
    {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            format!("work {work_id} not found"),
        ));
    }
    let spine = state
        .db
        .franchise_spine(work_id)
        .await
        .map_err(|err| api_error(StatusCode::NOT_FOUND, err))?;
    let root_id = spine
        .entries
        .first()
        .map(|e| e.work.work_id)
        .unwrap_or(work_id);
    let audio_mode = crate::anime::get_work_audio_mode(&state, root_id).await;
    Ok(Json(velvet_proto::anime::WorkPrefsResponse {
        work_id,
        audio_mode,
    }))
}

async fn work_prefs_post(
    State(state): State<Arc<BrainState>>,
    AxumPath(work_id): AxumPath<i64>,
    Json(req): Json<velvet_proto::anime::WorkPrefsRequest>,
) -> Result<Json<velvet_proto::anime::WorkPrefsResponse>, ApiError> {
    if work_id <= 0 {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid work_id"));
    }
    if state
        .db
        .get_work(work_id)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?
        .is_none()
    {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            format!("work {work_id} not found"),
        ));
    }
    crate::anime::set_work_audio_mode(&state, work_id, &req.audio_mode)
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::BAD_REQUEST, err))
}

/// The show named by a `/series/{tmdb_id}` path, once the viewer may see it: a
/// TMDb id, or the IMDb id of a card that has no other.
async fn requested_show(
    state: &BrainState,
    raw: &str,
) -> Result<(crate::series::ShowId, crate::series::ShowId), ApiError> {
    let asked = crate::series::ShowId::parse(raw)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "invalid series id"))?;
    state.check_media(&asked.media_id()).await?;
    let show = asked.resolved(state).await;
    if show != asked {
        state.check_media(&show.media_id()).await?;
    }
    Ok((asked, show))
}

fn series_error(show: &crate::series::ShowId, err: anyhow::Error) -> ApiError {
    if err.is::<crate::series::NoEpisodeList>() {
        let hint = match show {
            crate::series::ShowId::Local(_) => {
                "This show’s folder isn’t available right now. Check that its library is connected."
            }
            _ => "Add a TMDb key in Setup, then try again.",
        };
        return coded_error(
            StatusCode::NOT_FOUND,
            "NO_EPISODE_LIST",
            err.to_string(),
            Some(hint),
        );
    }
    api_error(StatusCode::BAD_GATEWAY, err)
}

#[derive(Default, serde::Deserialize)]
struct SeriesQuery {
    inline_specials: Option<String>,
    /// Works only. Series have a season for specials already.
    split_specials: Option<String>,
    owned_only: Option<String>,
}

fn is_on(flag: Option<&str>) -> bool {
    matches!(flag, Some("1" | "true"))
}

impl SeriesQuery {
    async fn scope(&self, state: &BrainState) -> Result<crate::library::EpisodeScope, ApiError> {
        let profile = state.content_profile().await?;
        Ok(crate::library::EpisodeScope::for_viewer(
            state,
            &profile,
            is_on(self.owned_only.as_deref()),
        ))
    }

    fn inline(&self) -> bool {
        is_on(self.inline_specials.as_deref())
    }

    fn specials(&self) -> crate::anime::SpecialsView {
        crate::anime::SpecialsView {
            inline: self.inline(),
            split: is_on(self.split_specials.as_deref()),
        }
    }
}

async fn series_detail(
    Query(query): Query<SeriesQuery>,
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ApiError> {
    let prefetch = is_prefetch_request(&headers);
    let _permit = if prefetch {
        match state.prefetch.try_acquire_prefetch() {
            Some(permit) => Some(permit),
            None => return Ok(StatusCode::NO_CONTENT.into_response()),
        }
    } else {
        None
    };
    let (asked, show) = requested_show(&state, &id).await?;
    match crate::series::show_detail_scoped(
        &state,
        &asked,
        &show,
        query.inline(),
        query.scope(&state).await?,
    )
    .await
    {
        Ok(mut body) => {
            state.check_catalog_card(&body.item).await?;
            body.extras = crate::library::title_extras(&state, &body.item, None).await;
            Ok(Json(body).into_response())
        }
        Err(_) if prefetch => {
            state.prefetch.record_prefetch_failure();
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Err(err) => Err(series_error(&show, err)),
    }
}

async fn season_episodes(
    Query(query): Query<SeriesQuery>,
    State(state): State<Arc<BrainState>>,
    AxumPath((id, season)): AxumPath<(String, u16)>,
) -> Result<Json<velvet_proto::SeasonEpisodesResponse>, ApiError> {
    let (asked, show) = requested_show(&state, &id).await?;
    crate::series::show_season_scoped(
        &state,
        &asked,
        &show,
        season,
        query.inline(),
        query.scope(&state).await?,
    )
    .await
    .map(Json)
    .map_err(|err| series_error(&show, err))
}

type EpisodePath = Result<AxumPath<(u64, u16, u16)>, axum::extract::rejection::PathRejection>;

async fn episode_segments(
    State(state): State<Arc<BrainState>>,
    path: EpisodePath,
    Query(query): Query<crate::segments::TimelineQuery>,
) -> impl IntoResponse {
    segments_response(state, path, query, Default::default()).await
}

async fn episode_timeline(
    State(state): State<Arc<BrainState>>,
    path: EpisodePath,
    Query(query): Query<crate::segments::TimelineQuery>,
    Json(input): Json<velvet_proto::timeline::TimelineInput>,
) -> impl IntoResponse {
    segments_response(state, path, query, input).await
}

async fn segments_response(
    state: Arc<BrainState>,
    path: EpisodePath,
    query: crate::segments::TimelineQuery,
    input: velvet_proto::timeline::TimelineInput,
) -> impl IntoResponse {
    let response = match path {
        Ok(AxumPath(coords @ (1.., 1.., 1..)))
            if query.valid() && crate::segments::valid_input(&input) =>
        {
            Json(crate::segments::episode_timeline(&state, coords, query, input).await)
                .into_response()
        }
        _ => api_error(
            StatusCode::BAD_REQUEST,
            "invalid episode coordinates or timeline input",
        )
        .into_response(),
    };
    ([(header::CACHE_CONTROL, "private, no-store")], response)
}

#[derive(Debug, Deserialize)]
struct SearchParams {
    q: String,
    kind: Option<String>,
}

// The catalog can have no row yet for a newly indexed file. Return only
// display metadata, using the file id for unmatched titles.
pub(crate) fn local_card(file: velvet_db::local::LocalFile) -> Option<MediaItem> {
    let video = file.media_kind == velvet_db::local::VIDEO_KIND;
    let kind = if video {
        MediaKind::Movie
    } else {
        MediaKind::parse(&file.media_kind)?
    };
    let tmdb = file.tmdb_id.and_then(|id| u64::try_from(id).ok());
    let id = tmdb
        .map(|id| format!("{}:{id}", kind.as_str()))
        .or_else(|| {
            Some(format!(
                "{}:{}",
                kind.as_str(),
                file.local_show_id.as_ref()?
            ))
        })
        .unwrap_or_else(|| format!("local:{}", file.file_id));
    // Nothing else describes a file no provider matched. What an `.nfo` adds to
    // a matched title depends on the library and is applied by the overlay. Only
    // a film's title and year are used at once: they beat a guess from the
    // filename until the provider's own card replaces both.
    let year = file.nfo.year.or(file.year);
    let film = (file.media_kind == "movie")
        .then(|| file.nfo.title.clone())
        .flatten();
    let nfo = if id.starts_with("local:") {
        file.nfo
    } else {
        Default::default()
    };
    let art = if id.starts_with("local:") {
        file.art
    } else {
        Default::default()
    };
    Some(MediaItem {
        id,
        kind,
        ids: velvet_proto::ExternalIds {
            tmdb,
            imdb: file.imdb_id,
            trakt: None,
        },
        title: nfo.title.or(film).unwrap_or(file.title),
        year: year.and_then(|y| u16::try_from(y).ok()),
        work_id: file.work_id,
        certification: file.certification,
        overview: nfo.overview.unwrap_or_default(),
        genres: vec![],
        palette: Default::default(),
        premiered: nfo.aired,
        rating: None,
        rating_source: None,
        mdblist_score: None,
        runtime_mins: nfo.runtime_mins.and_then(|m| u16::try_from(m).ok()),
        director: None,
        // A frame of a clip is a better card than none.
        poster_has_title: !video || art.poster.is_some(),
        poster_path: art.poster.or_else(|| art.still.clone().filter(|_| video)),
        landscape_path: art.still,
        backdrop_path: art.backdrop,
        clearlogo_path: art.clearlogo,
        trailer_youtube_key: None,
        original_language: None,
        progress: None,
        up_next: None,
        airing: None,
        backdrop_is_composed: false,
        connections: vec![],
        run: None,
        print_ready: None,
        owned: None,
        ended: None,
        saved: false,
        watched: false,
    })
}

impl BrainState {
    /// [`local_card`], where every episode of a local-only show stands for the
    /// show itself.
    pub(crate) fn local_file_card(&self, file: velvet_db::local::LocalFile) -> Option<MediaItem> {
        match file.local_show_id.as_deref() {
            Some(id) => Some(self.db.local_show_view(id)?.show.media_item()),
            None => local_card(file),
        }
    }
}

/// A stored card outlives an unplugged drive and a disabled library. Its show
/// can't be opened then.
fn retain_live_local_shows(state: &BrainState, items: &mut Vec<MediaItem>) {
    items.retain(|c| {
        velvet_db::local::parse_local_show_id(&c.id).is_none() || state.local_show(&c.id).is_some()
    });
}

/// Local-only shows this viewer may open whose title matches, from memory.
fn matching_local_shows(
    state: &BrainState,
    profile: &velvet_proto::profiles::Profile,
    q: &str,
) -> Vec<MediaItem> {
    let needle = q.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut cards: Vec<_> = state
        .db
        .local_show_views()
        .into_iter()
        .filter(|view| {
            crate::parental::local_library_allowed(profile, &view.show.library_id)
                && state.local_config(&view.show.library_id).is_some()
                && view.show.title.to_lowercase().contains(&needle)
        })
        .map(|view| view.show.media_item())
        .collect();
    cards.sort_by(|a, b| (&a.title, &a.id).cmp(&(&b.title, &b.id)));
    cards.truncate(32);
    cards
}

async fn merge_local_matches(
    state: &BrainState,
    profile: &velvet_proto::profiles::Profile,
    items: &mut Vec<MediaItem>,
    q: &str,
    kind: Option<MediaKind>,
) -> Result<(), ApiError> {
    retain_live_local_shows(state, items);
    if !state.has_local_libraries() {
        return Ok(());
    }
    let needle = q.trim().to_lowercase();
    let files = state.db.local_browse_rows().await.map_err(|_| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "local inventory unavailable",
        )
    })?;
    let mut seen = std::collections::HashSet::new();
    let mut cards = files
        .into_iter()
        .map(|row| row.file)
        .filter(|f| {
            f.missing_since.is_none()
                // A clip is no film, but a search for anything finds it.
                && (kind.is_none() || f.media_kind != velvet_db::local::VIDEO_KIND)
                && crate::parental::local_library_allowed(profile, &f.library_id)
                && [Some(&f.title), f.nfo.title.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|title| title.to_lowercase().contains(&needle))
        })
        .filter_map(|file| state.local_file_card(file))
        .filter(|c| kind.is_none_or(|k| k == c.kind))
        .filter(|c| seen.insert(c.id.clone()));
    // The evidence query considers every copy of each title. Stop only
    // after merging 32 distinct, permitted additions to the catalog hits.
    let limit = items.len() + 32;
    loop {
        let mut batch: Vec<_> = cards.by_ref().take(32).collect();
        if batch.is_empty() {
            break;
        }
        state.filter_cards(profile, vec![&mut batch]).await?;
        for card in batch {
            crate::adapters::merge_search_card(items, card);
            if items.len() == limit {
                return Ok(());
            }
        }
    }
    Ok(())
}

async fn search(
    State(state): State<Arc<BrainState>>,
    Query(params): Query<SearchParams>,
) -> Result<Json<Vec<MediaItem>>, ApiError> {
    let kind = params.kind.as_deref().and_then(MediaKind::parse);
    let mut profile = state.content_profile().await?;
    let adapter_results = state.search_adapter_items(&params.q, kind, 24).await;
    if !crate::parental::catalog_search_allowed(&profile) {
        profile.source_policy.allow_external_sources = false;
        let mut items = state
            .db
            .search_catalog(&params.q, kind, 32)
            .await
            .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
        merge_local_matches(&state, &profile, &mut items, &params.q, kind).await?;
        for card in adapter_results {
            crate::adapters::merge_search_card(&mut items, card);
        }
        state.filter_cards(&profile, vec![&mut items]).await?;
        state.overlay_local_nfo(&profile, &mut items).await;
        crate::series::stamp_title_watched(&state, &mut items);
        return Ok(Json(items));
    }
    let plugin_results = state
        .plugins
        .search(&params.q, kind)
        .await
        .ok()
        .unwrap_or_default();
    if !plugin_results.is_empty() {
        // Return immediately with content-addressed (fetch-through) artwork
        // paths; downloads, palettes and the catalog upsert finish in the
        // background.
        let mut plugin_results = plugin_results;
        crate::wrestling::retain_visible_works(&state, &mut plugin_results).await;
        let mut plugin_results =
            crate::series::dedupe_by_id(state.defer_catalog_items(plugin_results).await);
        merge_local_matches(&state, &profile, &mut plugin_results, &params.q, kind).await?;
        for card in adapter_results {
            crate::adapters::merge_search_card(&mut plugin_results, card);
        }
        crate::wrestling::retain_visible_works(&state, &mut plugin_results).await;
        crate::anime_enrich::unify_anime_cards(&state, &mut plugin_results, Some(&state)).await;
        let _ = state.db.attach_latest_progress(&mut plugin_results).await;
        crate::series::stamp_title_watched(&state, &mut plugin_results);
        state
            .filter_cards(&profile, vec![&mut plugin_results])
            .await?;
        state.overlay_local_nfo(&profile, &mut plugin_results).await;
        return Ok(Json(plugin_results));
    }
    state
        .ensure_warm_catalog()
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    let mut local = state
        .db
        .search_catalog(&params.q, kind, 32)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    merge_local_matches(&state, &profile, &mut local, &params.q, kind).await?;
    for card in adapter_results {
        crate::adapters::merge_search_card(&mut local, card);
    }
    crate::wrestling::retain_visible_works(&state, &mut local).await;
    crate::anime_enrich::unify_anime_cards(&state, &mut local, Some(&state)).await;
    if let Err(err) = state.db.attach_latest_progress(&mut local).await {
        tracing::debug!(error = %err, "batched progress lookup failed");
    }
    crate::series::stamp_title_watched(&state, &mut local);
    state.filter_cards(&profile, vec![&mut local]).await?;
    state.overlay_local_nfo(&profile, &mut local).await;
    Ok(Json(local))
}

async fn inventory_detail(state: &BrainState, id: &str) -> anyhow::Result<Option<MediaItem>> {
    if state.has_local_libraries() {
        let profile = state
            .content_profile()
            .await
            .map_err(|_| anyhow::anyhow!("profile unavailable"))?;
        if let Some(mut card) = state
            .db
            .local_title_files(id)
            .await?
            .into_iter()
            .filter(|file| crate::parental::local_library_allowed(&profile, &file.library_id))
            .find_map(|file| state.local_file_card(file))
        {
            card.id = id.to_owned();
            return Ok(Some(card));
        }
    }
    state.adapter_media_detail(id).await
}

async fn media_detail(
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
    AxumPath(mut id): AxumPath<String>,
) -> Result<Response, ApiError> {
    crate::local::canonical_id(&mut id);
    let prefetch = is_prefetch_request(&headers);
    let _permit = if prefetch {
        match state.prefetch.try_acquire_prefetch() {
            Some(permit) => Some(permit),
            None => return Ok(StatusCode::NO_CONTENT.into_response()),
        }
    } else {
        None
    };
    state.check_media(&id).await?;
    if let Err(err) = state.ensure_warm_catalog().await {
        if prefetch {
            state.prefetch.record_prefetch_failure();
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, err));
    }
    // An IMDb-only card opens under its TMDb id, unless TMDb has no details
    // for it right now: then what the addon said about it has to do.
    let asked_imdb = crate::imdb::parse_media_id(&id).map(|(_, imdb)| imdb.to_owned());
    if let Some(resolved) = crate::imdb::resolve_media_id(&state, &id).await {
        state.check_media(&resolved).await?;
        if let Some((prefix, _)) = resolved.split_once(':')
            && let Some(kind) = MediaKind::parse(prefix)
            && Box::pin(state.hydrate_media_item(&resolved, kind, None))
                .await
                .is_some()
        {
            id = resolved;
        }
    }
    let kind = id
        .split_once(':')
        .and_then(|(prefix, _)| MediaKind::parse(prefix));
    let hydrated = match kind {
        Some(kind) => Box::pin(state.hydrate_media_item(&id, kind, None)).await,
        None => None,
    };
    let (mut item, from_catalog) = if let Some(file) = crate::local::file_id(&id) {
        let mut item = state
            .db
            .local_file(file)
            .await
            .map_err(|_| {
                api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "local inventory unavailable",
                )
            })?
            .and_then(local_card)
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "local title not found"))?;
        item.id = id.clone();
        (item, false)
    } else if id.starts_with("adapter:") {
        match state.adapter_media_detail(&id).await {
            Ok(Some(item)) => (item, false),
            Ok(None) if prefetch => return Ok(StatusCode::NO_CONTENT.into_response()),
            Ok(None) => {
                return Err(api_error(
                    StatusCode::NOT_FOUND,
                    format!("media {id} not found"),
                ));
            }
            Err(_) if prefetch => {
                state.prefetch.record_prefetch_failure();
                return Ok(StatusCode::NO_CONTENT.into_response());
            }
            Err(err) => return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, err)),
        }
    } else {
        match hydrated {
            Some(item) => (item, true),
            None => match state.db.get_catalog_item(&id).await {
                Ok(Some(item)) => (item, true),
                Ok(None) => match inventory_detail(&state, &id).await {
                    Ok(Some(item)) => (item, false),
                    Ok(None) if prefetch => return Ok(StatusCode::NO_CONTENT.into_response()),
                    Ok(None) => {
                        return Err(api_error(
                            StatusCode::NOT_FOUND,
                            format!("media {id} not found"),
                        ));
                    }
                    Err(_) if prefetch => {
                        state.prefetch.record_prefetch_failure();
                        return Ok(StatusCode::NO_CONTENT.into_response());
                    }
                    Err(err) => return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, err)),
                },
                Err(_) if prefetch => {
                    state.prefetch.record_prefetch_failure();
                    return Ok(StatusCode::NO_CONTENT.into_response());
                }
                Err(err) => return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, err)),
            },
        }
    };
    if asked_imdb.is_some() {
        item.ids.imdb = asked_imdb;
    }
    crate::anime_enrich::refresh_crosswalk_ratings(
        &state,
        std::slice::from_mut(&mut item),
        Some(&state),
    )
    .await;
    if let Ok(Some(progress)) = state.db.latest_media_progress(&item.id, item.kind).await {
        item.progress = Some(progress);
    }
    crate::series::stamp_title_watched(&state, std::slice::from_mut(&mut item));
    if from_catalog {
        state.check_catalog_card(&item).await?;
    } else {
        state.authorize_card(&item).await?;
    }
    // After the rating check above, which may store what the catalog says.
    state
        .overlay_local_nfo_for_viewer(std::slice::from_mut(&mut item))
        .await;
    state.db.stamp_saved_item(&mut item);
    stamp_ownership(&state, &mut item).await;
    crate::connections::attach_known_connections(&state, &mut item).await;
    let extras = crate::library::title_extras(&state, &item, None).await;
    Ok(Json(velvet_proto::MediaDetailResponse { item, extras }).into_response())
}

/// `owned` and `ended` for a show, as `/series/{id}` and `/works/{id}` have
/// them. Clients hide Release Radar on a finished show the viewer owns.
async fn stamp_ownership(state: &Arc<BrainState>, item: &mut MediaItem) {
    let native = match crate::parse_anilist_id(&item.id) {
        Some(anilist) => state
            .db
            .resolve_work_id("anilist", "anime", &anilist.to_string(), None)
            .await
            .ok()
            .flatten(),
        None => crate::parse_work_id(&item.id),
    };
    let found = if let Some(work) = native {
        crate::anime::work_ownership(state, work).await
    } else if let Some(("series" | "anime" | "tv", raw)) = item.id.split_once(':')
        && let Some(asked) = crate::series::ShowId::parse(raw)
    {
        let show = asked.resolved(state).await;
        crate::series::show_ownership(state, &asked, &show).await
    } else {
        return;
    };
    match found {
        Ok((owned, ended)) => {
            item.owned = Some(owned);
            item.ended = ended;
        }
        Err(error) => tracing::debug!(id = %item.id, %error, "ownership unavailable"),
    }
}

fn check_episode_unit(episode: Option<u16>, unit: Option<u32>) -> Result<(), ApiError> {
    if let (Some(ep), Some(u)) = (episode, unit)
        && u > 0
        && u32::from(ep) != u
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("conflicting episode ({ep}) and unit ({u})"),
        ));
    }
    Ok(())
}

async fn resolve_stream(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(input): Json<season_play::Input>,
) -> Result<Response, ApiError> {
    let mut request = input.request;
    crate::local::canonical_id(&mut request.media_id);
    check_episode_unit(request.episode, request.unit)?;
    let prefetch = is_prefetch_request(&headers);
    let _permit = if prefetch {
        match state.prefetch.try_acquire_prefetch() {
            Some(permit) => Some(permit),
            None => return Ok(StatusCode::NO_CONTENT.into_response()),
        }
    } else {
        None
    };
    // A device-bound TV bearer always speaks for its own TV: a forged `device_id`
    // never reaches another TV's print ledger, caps or trace.
    request.device_id = requesting_device(access.as_deref(), request.device_id.as_deref());
    let screen_bitrate = if request.device_id.is_none()
        && let Some(screen) = request.screen.as_ref()
    {
        let lan = direct_lan_peer(&state, connect.as_ref(), &headers);
        Some(crate::watch::routes::screen_bitrate_cap(lan, screen.form))
    } else {
        None
    };
    let priority = if prefetch {
        crate::preflight::budget::Priority::Background
    } else {
        crate::preflight::budget::Priority::Interactive
    };
    let room = request.device_id.clone();
    crate::profiles::with_room(
        &state,
        room.as_deref(),
        crate::profiles::profile_header(&headers)?,
        async {
            state
                .check_playback(
                    request.device_id.as_deref(),
                    &request.media_id,
                    request.season,
                    crate::parental::episode_number(request.episode, request.unit),
                    None,
                )
                .await?;
            let media_id = request.media_id.clone();
            let season = request.season;
            let episode = crate::parental::episode_number(request.episode, request.unit);
            match state
                .resolve_streams_with_priority(
                    request,
                    screen_bitrate,
                    priority,
                    season_play::mode(input.cut.as_deref(), &headers),
                )
                .await
            {
                Ok(mut resp) => {
                    if !resp.degraded_providers.is_empty()
                        && crate::profiles::guardian_length(&state).await?.is_some()
                    {
                        for issue in &mut resp.degraded_providers {
                            if matches!(issue.reason.as_str(), "expired" | "quota_exceeded") {
                                issue.reason = "degraded".into();
                            }
                        }
                    }
                    if !prefetch
                        && resp.candidates.is_empty()
                        && state.wan.is_offline()
                        && state.wan.recheck_offline().await
                    {
                        return Err(brain_no_internet_error());
                    }
                    let response =
                        crate::parts::for_viewer(&state, &media_id, season, episode, resp)
                            .await
                            .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
                    Ok(Json(response).into_response())
                }
                Err(err) if err.is::<crate::preflight::oracle::SpeculativeDebridDenied>() => {
                    Ok(StatusCode::NO_CONTENT.into_response())
                }
                Err(_) if prefetch => {
                    state.prefetch.record_prefetch_failure();
                    Ok(StatusCode::NO_CONTENT.into_response())
                }
                Err(err) => Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, err)),
            }
        },
    )
    .await
}

async fn search_subtitles(
    access: Option<Extension<ClientAccess>>,
    State(state): State<Arc<BrainState>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(request): Json<SubtitleSearchRequest>,
) -> Result<Json<SubtitleSearchResponse>, ApiError> {
    let peer = direct_lan_sync_peer(&state, connect.as_ref(), &headers);
    // A play the brain has no source for (direct URLs, a restart, an old play) still finds its
    // subtitles. They come as published: there is no soundtrack to time them against.
    let source = request
        .playback_id
        .as_deref()
        .and_then(|pid| state.watch.source(pid));
    if let Some(src) = &source {
        crate::watch::direct_subs::authorize_source(access.as_deref(), src)?;
    }
    let mut response = state
        .search_subtitles_for_peer(request.clone(), peer)
        .await
        .map_err(|err| api_error(StatusCode::BAD_GATEWAY, err))?;
    if let Some(src) = source {
        state.watch.speech.search(
            &src,
            direct_peer(connect.as_ref(), &headers),
            request.audio_index,
            &mut response.subtitles,
        );
    } else if request.playback_id.is_none() && peer.is_some() {
        // Leases only against a stream this same peer played.
        state
            .lease_subtitle_sync(&request, &mut response.subtitles, peer)
            .await;
    }
    Ok(Json(response))
}

/// A request straight from the viewer's own network (never through a proxy),
/// or any peer when preflight may reach private hosts (local fixtures).
pub(crate) fn direct_lan_peer(
    state: &BrainState,
    connect: Option<&Extension<ConnectInfo<SocketAddr>>>,
    headers: &HeaderMap,
) -> bool {
    !forwarded(headers)
        && (peer_ip(connect).is_some_and(crate::preflight::peer_on_lan)
            || state.preflight.prober().allows_private())
}

/// Direct socket peer IP, or `None` when the request arrived through a proxy.
pub(crate) fn direct_peer(
    connect: Option<&Extension<ConnectInfo<SocketAddr>>>,
    headers: &HeaderMap,
) -> Option<IpAddr> {
    peer_ip(connect).filter(|_| !forwarded(headers))
}

/// Direct-LAN peer IP for Cue-Clock subtitle sync: `None` whenever the request arrived
/// through a proxy or from a non-LAN peer (unless local fixtures allow private hosts).
pub(crate) fn direct_lan_sync_peer(
    state: &BrainState,
    connect: Option<&Extension<ConnectInfo<SocketAddr>>>,
    headers: &HeaderMap,
) -> Option<IpAddr> {
    direct_lan_peer(state, connect, headers)
        .then(|| peer_ip(connect))
        .flatten()
}

#[derive(Deserialize)]
struct SubtitleFileQuery {
    v: Option<String>,
    original: Option<u8>,
    /// A Cue-Clock auto-sync lease (`ExternalSubtitle::sync_id`). Query only:
    /// request spans record the path, never the query.
    sync: Option<String>,
    /// Optional forced companion merge mode (`companion=auto`).
    companion: Option<String>,
}

/// The lease id is a capability: never printed.
impl std::fmt::Debug for SubtitleFileQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubtitleFileQuery")
            .field("sync", &self.sync.as_ref().map(|_| "<redacted>"))
            .field("companion", &self.companion)
            .finish()
    }
}

#[derive(Deserialize)]
struct SubtitleSyncQuery {
    id: String,
}

impl std::fmt::Debug for SubtitleSyncQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubtitleSyncQuery")
            .field("id", &"<redacted>")
            .finish()
    }
}

/// What a Cue-Clock lease applied (authenticated, unlike the file route), for the TV it was
/// issued to only: any other peer, or a forwarded request, gets the same 404 as an unknown
/// id. The id is a capability, so no reply (found or not) is ever cached (see the route's
/// no-store layer).
async fn subtitle_sync_status(
    State(state): State<Arc<BrainState>>,
    query: Result<Query<SubtitleSyncQuery>, axum::extract::rejection::QueryRejection>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Response {
    let Ok(Query(query)) = query else {
        return api_error(StatusCode::BAD_REQUEST, "missing subtitle sync id").into_response();
    };
    let peer = direct_peer(connect.as_ref(), &headers);
    if let Some(status) = state.watch.speech.status(&state, &query.id, peer) {
        return Json(status).into_response();
    }
    state
        .subsync
        .status(&query.id, peer)
        .map(Json)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "unknown subtitle sync"))
        .into_response()
}

/// Plans and Watch Here sessions carry capabilities, and even a refusal says whether one
/// exists (a household's wrestling opt-in is household state too): every reply on those paths — a bearer `401`, a host `403`, a `404` — is never
/// cached and sends no Referer onward.
fn is_private_route(path: &str) -> bool {
    [
        "/api/v1/system/status",
        "/api/v1/plans",
        "/api/v1/watch",
        "/api/v1/household",
        "/api/v1/library",
        "/api/v1/playback/prefs",
        "/api/v1/local",
        "/api/v1/adapters",
        "/api/v1/addons",
        "/api/v1/wrestling",
        "/api/v1/saved",
    ]
    .iter()
    .any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// The paths the brain serves somebody else's bytes from, on its own
/// origin: a media server's through an adapter, an addon's through a relay.
fn is_relayed_media_route(path: &str) -> bool {
    ["/api/v1/adapters/media", "/api/v1/addons/media"]
        .iter()
        .any(|prefix| {
            path.strip_prefix(prefix)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
}

async fn private_route_headers(request: Request, next: Next) -> Response {
    let private = is_private_route(request.uri().path());
    let relayed = is_relayed_media_route(request.uri().path());
    let mut response = next.run(request).await;
    // The routes write the sandbox policy on what they answer themselves.
    // A request that never reaches one is answered further out: by the
    // host check, by the router for a method it has no handler for, or by
    // the fallback. Those answers are on the same paths, so they carry it
    // too.
    if relayed {
        crate::relay::sandbox_headers(response.headers_mut());
    }
    if private {
        let headers = response.headers_mut();
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
        headers.insert(
            "x-content-type-options",
            HeaderValue::from_static("nosniff"),
        );
    }
    response
}

async fn no_store_async(response: Response) -> Response {
    no_store(response)
}

fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

async fn subtitle_file(
    State(state): State<Arc<BrainState>>,
    AxumPath(filename): AxumPath<String>,
    Query(query): Query<SubtitleFileQuery>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Response {
    // A leased (or attempted-lease) URL is per viewer and per play: no reply to it, an error
    // included, is ever cached.
    let attempted = query.sync.is_some() || query.v.is_some();
    let reply = subtitle_file_reply(state, filename, query, connect, headers)
        .await
        .into_response();
    if attempted { no_store(reply) } else { reply }
}

async fn subtitle_file_reply(
    state: Arc<BrainState>,
    filename: String,
    query: SubtitleFileQuery,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // Decide what the lease may do before any upstream byte moves: it must cover exactly
    // this file, for the same direct LAN peer whose play it was issued against. Another TV
    // (or a forwarded request) presenting a live lease for this file gets a 404; an unknown
    // or expired id still gets the published timing, so a sidecar never fails to load.
    let attempted = query.sync.is_some() || query.v.is_some();
    let peer = peer_ip(connect.as_ref()).filter(|_| !forwarded(&headers));
    let mut lease = None;
    let missing = || api_error(StatusCode::NOT_FOUND, "subtitle not found");
    if let Some(id) = query.sync.as_ref()
        && state.watch.speech.accepts(id, &filename, peer) == Some(false)
    {
        return Err(missing());
    }
    if let Some(id) = query.v.as_ref()
        && state.watch.speech.accepts(id, &filename, peer) != Some(true)
    {
        return Err(missing());
    }
    if let Some(id) = query.sync
        && query.original != Some(1)
    {
        match state.subsync.redemption(&id, &filename, peer) {
            crate::subsync::Redemption::WrongPeer => {
                return Err(api_error(StatusCode::NOT_FOUND, "subtitle not found"));
            }
            crate::subsync::Redemption::Covered
                if direct_lan_peer(&state, connect.as_ref(), &headers) =>
            {
                lease = Some(id);
            }
            _ => {}
        }
    }
    let Some((mut mime, mut bytes)) = state
        .subtitles
        .fetch_file(&filename)
        .await
        .map_err(|err| api_error(StatusCode::BAD_GATEWAY, err))?
    else {
        return Err(api_error(StatusCode::NOT_FOUND, "subtitle not found"));
    };
    let variant = query.v.filter(|_| query.original != Some(1));
    if let Some(id) = &variant {
        state
            .watch
            .speech
            .verify_bytes(id, &bytes)
            .ok_or_else(missing)?;
    }
    // Merge verified online Forced companion in the published time base BEFORE Cue-Clock so both
    // Full and Forced ride the Full track's single frozen timing model.
    if query.companion.as_deref() == Some("auto")
        && let Some((merged_mime, merged_bytes)) = state
            .subtitles
            .merge_with_forced_companion(&filename, &mime, &bytes, &[], false)
            .await
    {
        mime = merged_mime;
        bytes = merged_bytes;
    }
    if let Some(id) = variant {
        bytes = state
            .watch
            .speech
            .retime(&id, &mime, &bytes)
            .ok_or_else(missing)?;
        let vtt = crate::watch::subtitle_text::to_webvtt(&bytes, &mime).ok_or_else(missing)?;
        mime = "text/vtt".into();
        bytes = vtt.into_bytes();
        lease = None;
    }
    let bytes = match lease {
        Some(id) => {
            state
                .subsync
                .serve(state.preflight.prober(), &id, &filename, peer, &mime, bytes)
                .await
                .body
        }
        None => bytes,
    };
    let content_type = format!("{mime}; charset=utf-8");
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("text/plain; charset=utf-8")),
    );
    // A leased (or attempted-lease) URL is per viewer and per play: never shared.
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if attempted {
            "private, no-store"
        } else {
            "public, max-age=3600"
        }),
    );
    Ok((StatusCode::OK, headers, Body::from(bytes)).into_response())
}

mod admission;
mod season_play;
pub(crate) use admission::Admission;

#[derive(Debug, Deserialize)]
struct StreamPlayRequest {
    cut: Option<String>,
    season_choice: Option<String>,
    #[serde(default)]
    manual_choice: bool,
    #[serde(skip)]
    season_intent: Option<crate::season::Intent>,
    confirm_pre_resolved: Option<crate::pins::Confirmation>,
    media_id: Option<String>,
    /// The candidate id (the TV sends it alongside the candidate).
    stream_id: Option<String>,
    debrid_id: Option<String>,
    debrid_provider: Option<String>,
    info_hash: Option<String>,
    file_idx: Option<u32>,
    season: Option<u16>,
    episode: Option<u16>,
    #[serde(default)]
    unit: Option<u32>,
    direct_url: Option<String>,
    candidate: Option<StreamCandidate>,
    /// The playing TV, for playback-outcome attribution (a device-bound TV
    /// bearer always speaks for its own device).
    #[serde(default)]
    device_id: Option<String>,
    /// Optional playback start timestamp (seconds) so LAN ignition targets the resume Cluster
    /// directly instead of wasting WAN bandwidth on Cluster 1.
    #[serde(default)]
    start_secs: Option<f64>,
    /// Opt into a server-resolved MKV seek point. Older TVs send only start_secs.
    start_position_ms: Option<i64>,
    /// Optional bytes already cached on the client (e.g., disk capsule covering `0..512 KiB`)
    /// so LAN ignition starts streaming immediately at the first missing byte.
    #[serde(default)]
    skip_head_bytes: Option<u64>,
    /// Optional known Cluster byte offset for a mid-movie resume (from the client's cached SeekIndex).
    #[serde(default)]
    resume_byte_offset: Option<u64>,
    /// Optional previous `playback_id` sent by an auto-recovering TV after a
    /// network outage so Brain refuses with 409 `SUPERSEDED` instead of stealing
    /// the playhead if another screen took over in the meantime.
    #[serde(default)]
    expected_playback_id: Option<String>,
    /// Sent with `expected_playback_id` by a source switch or its rollback: refuse unless that
    /// exact id still holds the lease on this same TV, even against a newer play of its own.
    #[serde(default)]
    strict_expected_playback_id: bool,
    /// Sent with `expected_playback_id`, rising with every switch, recovery and rollback this TV
    /// asks for. A late request never takes the lease from a later one, and a strict one may
    /// replace an earlier one from the same play that never reported.
    #[serde(default)]
    switch_seq: Option<u64>,
}

impl StreamPlayRequest {
    fn mkv_resume_target(&self, filename: Option<&str>) -> Option<i64> {
        let (_, ext) = filename?.rsplit_once('.')?;
        self.start_position_ms.filter(|&ms| {
            ms > 0 && self.resume_byte_offset.is_none() && ext.eq_ignore_ascii_case("mkv")
        })
    }

    fn ignition_hint(&self) -> crate::lan_ignition::IgnitionHint {
        crate::lan_ignition::IgnitionHint {
            start_secs: self
                .start_position_ms
                .map(|ms| ms as f64 / 1000.0)
                .or(self.start_secs),
            skip_head_bytes: self.skip_head_bytes,
            resume_byte_offset: self.resume_byte_offset,
        }
    }
}

/// Only a server-resolved URL may consult the Watch Here probe cache. A miss never
/// triggers a remote probe. LAN ignition and the TV must request the same Cluster.
fn apply_cached_resume(
    state: &BrainState,
    url: &str,
    size: Option<u64>,
    target_ms: Option<i64>,
    body: &mut serde_json::Value,
    hint: &mut crate::lan_ignition::IgnitionHint,
) {
    if let (Some(target), Some(size)) = (target_ms, size)
        && let Some((probe, _)) = state.watch.probed_by_content(url, Some(size))
        && probe.facts.verified
        && probe.facts.container == crate::preflight::model::Container::Mkv
        && probe.facts.size_bytes == Some(size)
        && let Some(point) = probe
            .cue_index
            .as_ref()
            .and_then(|idx| idx.resume_point(target, size))
    {
        body["mkv_resume"] = json!(point);
        hint.resume_byte_offset = Some(point.cluster_offset);
    }
}

/// Media kind implied by a media id (`movie:`, `anime:`, `al:`, `work:`, `series:`/`tv:`).
fn kind_for_media(media_id: Option<&str>, season: Option<u16>, episode: Option<u16>) -> MediaKind {
    match media_id
        .and_then(|id| id.split_once(':'))
        .map(|(prefix, _)| prefix)
    {
        Some("movie") => MediaKind::Movie,
        Some("anime" | "al" | "work") => MediaKind::Anime,
        Some(_) => MediaKind::Series,
        None if season.is_some() && episode.is_some() => MediaKind::Series,
        None => MediaKind::Movie,
    }
}

/// The device a request speaks for: a device-bound TV bearer always wins.
fn requesting_device(access: Option<&ClientAccess>, claimed: Option<&str>) -> Option<String> {
    match access {
        Some(ClientAccess::Enrolled(EnrolledRole::Tv(device_id))) => Some(device_id.clone()),
        _ => claimed
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
    }
}

/// A play's route stays fixed across episode-coordinate retries.
struct DebridPlay<'a> {
    providers: Vec<String>,
    hash: &'a str,
    file_idx: Option<u32>,
    origin: crate::debrid_play::RouteOrigin,
}

const TORBOX_MONTHLY_LIMIT: &str = "TorBox has reached its monthly download limit.";
use crate::preflight::oracle::PlayFailure;
type Attempts = Vec<(String, PlayFailure)>;
fn no_file(errors: &Attempts) -> bool {
    errors.iter().any(|(_, e)| {
        matches!(
            e,
            PlayFailure::Provider(velvet_plugins::DebridFailure::NoMatchingFile, _)
        )
    })
}

/// Keep account details behind the same viewer and Guardian gates for
/// both TV playback and Watch Here, preserving source fallback fields.
pub(crate) async fn playback_error_for_viewer(
    state: &BrainState,
    headers: &HeaderMap,
    err: ApiError,
) -> ApiError {
    if !matches!(
        err.1.code.as_str(),
        "PROVIDER_EXPIRED" | "PROVIDER_QUOTA" | "TORBOX_MONTHLY_LIMIT"
    ) {
        return err;
    }
    let profile = match state.content_profile().await {
        Ok(p) => p,
        Err(e) => return e,
    };
    if !profile.is_restricted() && crate::parental::external_sources_allowed(&profile) {
        match crate::profiles::guardian_length(state).await {
            Err(e) => return e,
            Ok(None) => return err,
            Ok(Some(_)) if crate::profiles::granted(state, headers, "household") => return err,
            _ => {}
        }
    }
    let mut generic = api_error(
        StatusCode::BAD_GATEWAY,
        "The provider could not open this source.",
    );
    generic.2 = err.2;
    generic
}

pub(crate) fn provider_error(
    state: &BrainState,
    id: &str,
    err: &velvet_plugins::DebridFailure,
    m: velvet_plugins::MeterSnapshot,
) -> ApiError {
    use velvet_plugins::DebridFailure as D;
    let (health, sub) = state.health.snapshot(id);
    let public = crate::provider_health::public_id(id);
    let reason = crate::provider_health::failure_reason(m, Some(err));
    let expired = sub.is_some_and(|s| !s.stale && s.state == "expired");
    let (status, code, message) = match reason {
        Some("quota_exceeded") if id == "torbox" => return torbox_monthly_limit(),
        Some("quota_exceeded") => (
            429,
            "PROVIDER_QUOTA",
            "The provider allowance is exhausted.",
        ),
        Some("rate_limited") => (
            429,
            "PROVIDER_RATE_LIMITED",
            "The provider is limiting requests.",
        ),
        Some("timeout") => (
            502,
            "PROVIDER_TIMEOUT",
            "The provider took too long to respond.",
        ),
        Some("unreachable") => (
            502,
            "PROVIDER_UNREACHABLE",
            "The provider could not be reached.",
        ),
        _ if matches!(
            m.failure,
            Some(velvet_plugins::FetchFailure::Busy | velvet_plugins::FetchFailure::Policy)
        ) || m.refused > 0 =>
        {
            (
                503,
                "RESOLVE_BUSY",
                "Source lookup is busy. Try again shortly.",
            )
        }
        _ if matches!(err, D::NotCached) => {
            (409, "SOURCE_UNCACHED", "This source is no longer cached.")
        }
        _ if expired => (502, "PROVIDER_EXPIRED", "The subscription has expired."),
        Some("auth_failed") => (
            502,
            "PROVIDER_AUTH_FAILED",
            "Reconnect this provider in setup.",
        ),
        _ if health.state == velvet_proto::HealthState::QuotaExceeded => (
            429,
            "PROVIDER_QUOTA",
            "The provider allowance is exhausted.",
        ),
        _ if is_definitive_miss(id, &err.legacy_text(false)) => {
            (409, "SOURCE_UNCACHED", "This source is no longer cached.")
        }
        _ => (
            502,
            "UPSTREAM_ERROR",
            "The provider could not open this source.",
        ),
    };
    let mut fields = json!({"provider":public,"skip_provider":code.starts_with("PROVIDER_")});
    if code == "PROVIDER_RATE_LIMITED" {
        let wait = m
            .retry_after
            .or(match err {
                D::RateLimited { retry_after } => *retry_after,
                _ => None,
            })
            .unwrap_or(RATE_LIMIT_COOLDOWN)
            .as_secs()
            .clamp(1, 600);
        fields["retry_after"] = json!(wait);
        fields["retry_after_secs"] = json!(wait);
    }
    coded_error(StatusCode::from_u16(status).unwrap(), code, message, None).with_fields(fields)
}

const PROVIDER_CHANGED: &str = "provider configuration changed during playback resolution";

pub(crate) fn torbox_monthly_limit() -> ApiError {
    coded_error(
        StatusCode::TOO_MANY_REQUESTS,
        "TORBOX_MONTHLY_LIMIT",
        TORBOX_MONTHLY_LIMIT,
        Some("Try another source or wait for your TorBox allowance to reset."),
    )
    .with_fields(json!({"provider":"torbox","skip_provider":true}))
}

type PlayResolveResult = (
    ResolvedPlayback,
    String,
    Option<crate::debrid_play::Reservation>,
    Option<(
        crate::preflight::oracle::ResolveKey,
        velvet_plugins::CreatedTorrentGuard,
    )>,
);

impl DebridPlay<'_> {
    async fn resolve(
        &self,
        state: &Arc<BrainState>,
        (season, episode): FileCoords,
    ) -> Result<PlayResolveResult, Attempts> {
        self.resolve_selector(
            state,
            velvet_plugins::FileSelector::heuristic(self.file_idx, season, episode),
        )
        .await
    }

    async fn resolve_selector(
        &self,
        state: &Arc<BrainState>,
        selector: velvet_plugins::FileSelector,
    ) -> Result<PlayResolveResult, Attempts> {
        use crate::config::DebridIpPolicy;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        let generation = state.plugins.provider_generation();
        let mut errors = Vec::new();
        for provider in &self.providers {
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            let single_ip = state.config.debrid_ip_policy(provider) == DebridIpPolicy::SingleIp;
            let origin = self.origin;
            let reservation = if single_ip {
                match state.preflight.debrid_routes.reserve(provider, origin) {
                    Ok(reservation) => Some(reservation),
                    Err(err) => {
                        errors.push((provider.clone(), PlayFailure::RouteConflict(err)));
                        continue;
                    }
                }
            } else {
                None
            };
            let key = (
                Some(provider.clone()),
                crate::preflight::normalize_hash(self.hash),
                selector.clone(),
                origin.is_lan(),
                generation,
            );
            let start = || {
                let state = state.clone();
                let id = provider.clone();
                let hash = self.hash.to_owned();
                let selector = selector.clone();
                let flight_reservation = reservation.clone();
                async move {
                    // A caller disconnect must not release a route mid-flight.
                    let _flight_route = flight_reservation;
                    resolve_debrid_budgeted(&state, &id, &hash, &selector, deadline, generation)
                        .await
                }
            };
            // Remote single-IP resolves bypass the shared memo so distinct remote IPs
            // or unknown forwarded peers can never inherit another peer's URL, while
            // still running on a detached task so caller disconnect preserves provider
            // cleanup and keeps the single-IP route reservation alive until completion.
            let result = if single_ip && !origin.is_lan() {
                tokio::spawn(start())
                    .await
                    .unwrap_or_else(|_| Err(PlayFailure::Local("resolve task failed")))
            } else {
                state
                    .preflight
                    .memo
                    .resolve_guarded_live(
                        key.clone(),
                        |playback| state.plugins.playback_is_live(playback),
                        start,
                    )
                    .await
            };
            if state.plugins.provider_generation() != generation {
                return Err(vec![(
                    provider.clone(),
                    PlayFailure::Local(PROVIDER_CHANGED),
                )]);
            }
            match result {
                Ok((playback, cleanup)) => {
                    return Ok((
                        playback,
                        provider.clone(),
                        reservation,
                        cleanup.map(|guard| (key, guard)),
                    ));
                }
                Err(err) => errors.push((provider.clone(), err)),
            }
        }
        Err(errors)
    }
}

/// TV and Watch Here apply one admission policy to unbound debrid plays.
/// A verified Exact file has one supplier and no episode-coordinate retries.
async fn resolve_debrid_choice(
    state: &Arc<BrainState>,
    request: crate::season::Selection<'_>,
    intent: Option<&crate::season::Intent>,
    hash: &str,
    origin: crate::debrid_play::RouteOrigin,
    work: Option<i64>,
    default_cut: bool,
) -> Result<(PlayResolveResult, Admission), ApiError> {
    let mut admission =
        Admission::prepare(state, &request, intent, hash, work, default_cut).await?;
    let result = if let Some(offer) = &admission.exact {
        let play = DebridPlay {
            providers: vec![offer.provider().to_owned()],
            hash,
            file_idx: None,
            origin,
        };
        play.resolve_selector(state, offer.selector.clone()).await
    } else {
        resolve_heuristic(state, &request, hash, origin).await
    };
    let resolved = result.map_err(|errors| {
        use velvet_plugins::DebridFailure as D;
        if admission.exact.is_some()
            && errors.iter().any(|(_, e)| {
                matches!(
                    e,
                    PlayFailure::Provider(
                        D::SelectionMismatch | D::NoMatchingFile | D::Unsupported,
                        _
                    )
                )
            })
        {
            return season_play::changed();
        }
        let selected = errors.iter().min_by_key(|(_, e)| match e {
            PlayFailure::Provider(_, m) if m.monthly_limit => 0,
            PlayFailure::Provider(D::NotCached | D::NoMatchingFile, _) => 3,
            PlayFailure::Provider(..) => 1,
            PlayFailure::RouteConflict(_) | PlayFailure::Local(_) => 2,
        });
        match selected {
            Some((id, PlayFailure::Provider(e, m))) => provider_error(state, id, e, **m),
            Some((_, PlayFailure::RouteConflict(msg))) => api_error(StatusCode::BAD_GATEWAY, msg),
            Some((_, PlayFailure::Local(PROVIDER_CHANGED))) => coded_error(
                StatusCode::CONFLICT,
                "PROVIDER_CHANGED",
                "Provider settings changed. Try again.",
                None,
            ),
            Some((_, PlayFailure::Local(msg))) => {
                coded_error(StatusCode::SERVICE_UNAVAILABLE, "RESOLVE_BUSY", msg, None)
            }
            None => coded_error(
                StatusCode::CONFLICT,
                "SOURCE_UNCACHED",
                "No provider has this source cached.",
                None,
            ),
        }
    })?;
    admission.served(state, &request, &resolved.0).await?;
    Ok((resolved, admission))
}

/// Resolve on one provider under its own budget. Failures leave other
/// providers' cache truth and cooldowns untouched.
async fn resolve_debrid_budgeted(
    state: &BrainState,
    provider: &str,
    info_hash: &str,
    selector: &velvet_plugins::FileSelector,
    deadline: tokio::time::Instant,
    generation: u64,
) -> Result<
    (
        ResolvedPlayback,
        Option<velvet_plugins::CreatedTorrentGuard>,
    ),
    PlayFailure,
> {
    use velvet_plugins::DebridFailure;
    let started = chrono::Utc::now();
    let cooldown = || {
        state.preflight.budget.cooldown(provider).map(|wait| {
            PlayFailure::Provider(
                DebridFailure::RateLimited {
                    retry_after: Some(std::time::Duration::from_secs(
                        wait.as_millis().div_ceil(1000) as u64,
                    )),
                },
                Box::default(),
            )
        })
    };
    if let Some(error) = cooldown() {
        return Err(error);
    }
    if provider == "realdebrid" {
        let _ = state
            .refresh_realdebrid_token_if_needed(crate::setup::RealDebridRefreshTrigger::OnDemand)
            .await;
    }
    let acquire_permit = || async {
        let permit = state
            .preflight
            .budget
            .acquire(
                &[provider],
                crate::preflight::budget::Priority::Interactive,
                f64::from(state.plugins.resolve_allowance(provider)),
                (tokio::time::Instant::now() + PROVIDER_BUDGET_WAIT).min(deadline),
            )
            .await
            .map_err(|_| cooldown().unwrap_or(PlayFailure::Local("debrid budget unavailable")))?;
        if state.plugins.provider_generation() != generation {
            permit.settle(0.);
            return Err(PlayFailure::from(PROVIDER_CHANGED));
        }
        Ok(permit)
    };
    let rd_token_before = (provider == "realdebrid")
        .then(|| state.realdebrid_oauth_access_token())
        .flatten();
    let mut permit = Some(acquire_permit().await?);
    let mut outcome = state
        .plugins
        .resolve_debrid_on(provider, info_hash, selector)
        .await;
    if outcome.generation == generation
        && state.plugins.provider_generation() == generation
        && crate::setup::is_realdebrid_auth_failure(
            provider,
            outcome.result.as_ref().err(),
            &outcome.meter,
        )
        && let Some(failed_token) = rd_token_before
    {
        if let Some(p) = permit.take() {
            p.settle(f64::from(outcome.meter.requests));
        }
        if let Some(new_token) = state
            .refresh_realdebrid_token_if_needed(crate::setup::RealDebridRefreshTrigger::Forced(
                &failed_token,
            ))
            .await
            && new_token != failed_token
            && state.plugins.provider_generation() == generation
        {
            if let Some(error) = cooldown() {
                return Err(error);
            }
            permit = Some(acquire_permit().await?);
            outcome = state
                .plugins
                .resolve_debrid_on(provider, info_hash, selector)
                .await;
        }
    }
    let cleanup = outcome.take_cleanup();
    let meter = &outcome.meter;
    if outcome.generation != generation || state.plugins.provider_generation() != generation {
        if let Some(p) = permit.take() {
            p.settle(f64::from(meter.requests));
        }
        return Err(PROVIDER_CHANGED.into());
    }
    let failure = outcome.result.as_ref().err();
    let typed_wait = match failure {
        Some(DebridFailure::RateLimited { retry_after }) => *retry_after,
        _ => None,
    };
    let message = failure.map(|err| {
        err.legacy_text(matches!(
            selector,
            velvet_plugins::FileSelector::Episode { .. }
        ))
    });
    if meter.rate_limited || message.as_deref().is_some_and(is_rate_limited) {
        let cooldown = meter
            .retry_after
            .or(typed_wait)
            .or_else(|| {
                message
                    .as_deref()
                    .and_then(velvet_plugins::retry_after_from_message)
            })
            .unwrap_or(RATE_LIMIT_COOLDOWN);
        state.preflight.budget.penalize(provider, cooldown);
    }
    if let Some(p) = permit.take() {
        p.settle(f64::from(meter.requests));
    }
    note_debrid_availability(state, provider, info_hash, started, &outcome).await;
    match outcome.result {
        Ok(playback) => Ok((playback, cleanup)),
        Err(err) => {
            let mut m = *meter;
            if message.as_deref().is_some_and(is_rate_limited) {
                m.rate_limited = true;
            }
            let code = provider_error(state, provider, &err, m).1.code;
            tracing::warn!(
                provider = crate::provider_health::public_id(provider),
                operation = "resolve",
                code,
                requests = m.requests,
                elapsed_ms = (chrono::Utc::now() - started).num_milliseconds(),
                "debrid attempt failed"
            );
            Err(PlayFailure::Provider(err, Box::new(m)))
        }
    }
}

pub(crate) async fn note_debrid_availability(
    state: &BrainState,
    provider: &str,
    info_hash: &str,
    started: chrono::DateTime<chrono::Utc>,
    outcome: &velvet_plugins::DebridResolveOutcome,
) {
    if outcome.generation != state.plugins.provider_generation() {
        return;
    }
    match &outcome.result {
        Ok(playback) if !playback.account_scoped => {
            state
                .debrid_cache
                .note_play(outcome.generation, provider, info_hash, None);
        }
        Err(err)
            if outcome.meter.failure.is_none()
                && !outcome.meter.rate_limited
                && !outcome.meter.monthly_limit
                && !outcome.meter.mutation_blocked
                && outcome.meter.refused == 0
                && (*err == velvet_plugins::DebridFailure::NotCached
                    || is_definitive_miss(provider, &err.legacy_text(false))) =>
        {
            state
                .debrid_cache
                .note_play(outcome.generation, provider, info_hash, Some(started));
            forget_failed_play(state, provider, info_hash, outcome.generation).await;
        }
        _ => {}
    }
}

/// A definitive miss immediately retires the account snapshot and ref for
/// this supplier, hash and generation. An older sweep cannot bring them
/// back while the cache tombstone is being written.
async fn forget_failed_play(state: &BrainState, provider: &str, info_hash: &str, generation: u64) {
    if let Some(hash) = velvet_plugins::canonical_info_hash(info_hash) {
        state
            .radar_sources_lost(generation, [(provider.to_owned(), hash)].into())
            .await;
    }
}

/// How long one provider's budget may delay a play before the next is tried.
const PROVIDER_BUDGET_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

const RATE_LIMIT_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);

fn is_rate_limited(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("429") || lower.contains("too many requests") || lower.contains("rate limit")
}

/// A request a reverse proxy forwarded: its socket peer is the proxy, not the TV.
pub(crate) fn forwarded(headers: &HeaderMap) -> bool {
    admin::forwarded(headers) || headers.contains_key("tailscale-user-login")
}

/// What one failed source means for the sources queued after it
/// (`docs/AIOSTREAMS.md` section 2, "What a failure does to the next
/// source"). Watch Here's source loop decides from this, never from the
/// HTTP status; the TV apps apply the same table to the error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceFallback {
    /// Stop the queue and report this error: the brain is busy or cannot
    /// play anything.
    Stop,
    /// Skip every other source from the same addon; other addons go on.
    SkipAddon,
    /// Try at most one more source from the same addon; other addons go on.
    OneMoreFromAddon,
    /// Not an addon's verdict: try the next source.
    Continue,
}

/// The queue policy for a ticketed addon stream that did not play.
pub(crate) fn playback_fallback(err: velvet_plugins::PlaybackError) -> SourceFallback {
    use velvet_plugins::{PlaybackError, Refusal};
    match err {
        // The addon as a whole cannot serve right now, or is set up wrong:
        // its other sources would fail the same way, and asking costs.
        PlaybackError::Refused(Refusal::RateLimited | Refusal::Account)
        | PlaybackError::RetryPaused
        | PlaybackError::BaseUrlMismatch
        // An expired or changed link costs nothing to skip, that addon's
        // other links are as old, and other sources may still be good.
        | PlaybackError::Expired
        | PlaybackError::AddonChanged => SourceFallback::SkipAddon,
        // This one source's problem. One more from the addon is worth a
        // try; a third would spend what the retry budget protects. An
        // engine torrent the host has not allowed is one of these: the
        // addon's next source may be Usenet or debrid. The TV apps apply
        // the same row to `ADDON_P2P_REFUSED` already.
        PlaybackError::Refused(
            Refusal::NotReady | Refusal::SourceGone | Refusal::NotAVideo | Refusal::Failed,
        )
        | PlaybackError::Unsupported(_)
        | PlaybackError::P2pRefused
        | PlaybackError::SourceChanged
        | PlaybackError::NoRedirect
        | PlaybackError::UnsafeTarget
        | PlaybackError::LeaksSecret
        | PlaybackError::Addon(_) => SourceFallback::OneMoreFromAddon,
        PlaybackError::Busy => SourceFallback::Stop,
    }
}

/// The play of a stream the addon serves itself: a brain URL, in the shape
/// of a Jellyfin or WebDAV play. The stream's own link stays in the plugin
/// host, so there is no hash, no debrid reservation and no LAN ignition:
/// the brain is already in the path.
///
/// The play takes its place among the plays going on, with the hold its
/// press took on the relay, before anything slow. webOS needs a real video
/// type and Android picks its extractor from the file name, so a stream
/// whose name does not say what it is then has its first bytes read, inside
/// what is left of `deadline`. A play that cannot start (no room, or a
/// relay that turned out to be over) answers like a resolve that failed
/// the same way, and keeps nothing.
async fn addon_relay_play(
    state: &Arc<BrainState>,
    headers: &HeaderMap,
    relay: velvet_plugins::AddonRelay,
    hold: velvet_plugins::RelayHold,
    by: crate::addon_media::PlayBy<'_>,
    deadline: tokio::time::Instant,
) -> Result<PlayOutcome, ApiError> {
    let play = state
        .addon_media
        .play(&state.plugins, &relay, hold, by, deadline)
        .await
        .map_err(|err| playback_error(err.for_remote()))?;
    let filename = play.media.file_name(relay.filename());
    let size = relay.size().get();
    let url = format!("{}{}", local_media_origin(state, headers), play.path);
    Ok(PlayOutcome {
        body: json!({
            "direct_url": url,
            "filename": filename,
            "size_bytes": size,
            "headers": [],
            "lease_id": play.lease_id,
        }),
        // Remembered for a later catch, and for the tracks route of this
        // play: a handle and what reads it, never a URL. The play's hold on
        // the relay stays with the play; a catch takes one of its own.
        source: Some(crate::playhead::ResolvedSource {
            origin: crate::watch::SourceOrigin::Addon {
                relay,
                addons: state.addon_sources.clone(),
            },
            filename,
            size_bytes: Some(size),
            info_hash: None,
            file_key: None,
        }),
        addon_lease: Some(state.addon_media.pending_playback(&play)),
    })
}

/// The TV apps and web remote use the playback codes and statuses in
/// `docs/AGENT-SETUP.md`. Section 2 of `docs/AIOSTREAMS.md` covers fallback.
/// Fixed messages keep addon URLs, clip names and upstream bodies private.
///
/// `ADDON_NOT_READY` uses 409. A 503 means the Brain itself is busy.
pub(crate) fn playback_error(err: velvet_plugins::PlaybackError) -> ApiError {
    use velvet_plugins::{PlaybackError, Refusal, Unsupported};
    const PICK_ANOTHER: &str = "Pick another stream, or check the addon's settings.";
    let coded = |status, message: &str| coded_error(status, err.code(), message, None);
    match err {
        // Unchanged since before the classifier.
        PlaybackError::Expired | PlaybackError::AddonChanged => coded_error(
            StatusCode::GONE,
            err.code(),
            err,
            Some("Resolve streams again and pick a fresh result."),
        ),
        PlaybackError::Busy => coded_error(
            StatusCode::SERVICE_UNAVAILABLE,
            err.code(),
            err,
            Some(PICK_ANOTHER),
        ),
        PlaybackError::Refused(Refusal::NotReady) => coded(
            StatusCode::CONFLICT,
            "The addon is still fetching this. Try again in a minute, or pick another source.",
        ),
        PlaybackError::Refused(Refusal::RateLimited) => coded(
            StatusCode::TOO_MANY_REQUESTS,
            "The addon or its provider hit a limit.",
        ),
        PlaybackError::RetryPaused => coded(
            StatusCode::TOO_MANY_REQUESTS,
            "This addon just failed twice for this title. Velvet paused retries for a few minutes.",
        ),
        PlaybackError::Refused(Refusal::Account) => coded(
            StatusCode::BAD_GATEWAY,
            "The addon's account was rejected. Check the addon's settings.",
        ),
        // A relayed file that turned into another file is gone as far as
        // this play goes.
        PlaybackError::Refused(Refusal::SourceGone) | PlaybackError::SourceChanged => coded(
            StatusCode::BAD_GATEWAY,
            "This source is missing or incomplete. Pick another.",
        ),
        PlaybackError::Unsupported(Unsupported::SelfServed) => coded(
            StatusCode::BAD_GATEWAY,
            "Velvet can't relay video from this address. Pick another source.",
        ),
        PlaybackError::Unsupported(Unsupported::NotSeekable) => {
            coded(StatusCode::BAD_GATEWAY, "This stream can't seek.")
        }
        PlaybackError::Refused(Refusal::NotAVideo) => {
            coded(StatusCode::BAD_GATEWAY, "That entry isn't a video.")
        }
        PlaybackError::BaseUrlMismatch => coded(
            StatusCode::BAD_GATEWAY,
            "This addon serves video from a different address than the one Velvet was given. \
             Add it to Velvet under the address AIOStreams itself uses.",
        ),
        // 409, like `ADDON_NOT_READY`: the brain is fine, and the answer
        // is the host's to change (`addon add --allow-p2p-engine`).
        PlaybackError::P2pRefused => coded(
            StatusCode::CONFLICT,
            "This stream would download a torrent on the addon's own connection. \
             Velvet doesn't play those unless you allow it.",
        ),
        PlaybackError::Refused(Refusal::Failed)
        | PlaybackError::NoRedirect
        | PlaybackError::UnsafeTarget
        | PlaybackError::LeaksSecret
        | PlaybackError::Addon(_) => coded_error(
            StatusCode::BAD_GATEWAY,
            err.code(),
            "The addon couldn't play this.",
            Some(PICK_ANOTHER),
        ),
    }
}

/// A resolved play, plus the server-owned source a later catch may read from.
struct PlayOutcome {
    body: serde_json::Value,
    /// Set when the brain resolved the source itself.
    source: Option<crate::playhead::ResolvedSource>,
    /// The lease of a play of a stream relayed for an addon.
    addon_lease: Option<crate::addon_media::PendingPlayback>,
}

/// Every play mints a `playback_id` and takes the household playhead lease for its
/// unit (Wave 3B, `docs/HANDOFF.md`), whichever path resolved it.
async fn play_stream(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(mut request): Json<StreamPlayRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    for id in [&mut request.media_id, &mut request.stream_id]
        .into_iter()
        .flatten()
    {
        crate::local::canonical_id(id);
    }
    // Normalize native units before both playhead and provider bookkeeping.
    // Explicit coordinates are preserved so conflicting inputs still fail.
    if request.season_choice.is_some()
        && request.media_id.as_deref().is_some_and(|m| {
            crate::parse_work_id(m).is_some() || crate::parse_anilist_id(m).is_some()
        })
    {
        request.season.get_or_insert(1);
        request.episode = request
            .episode
            .or_else(|| u16::try_from(request.unit?).ok());
    }
    let principal = crate::playhead::principal(
        &state,
        access.as_ref().map(|Extension(a)| a),
        &headers,
        peer_ip(connect.as_ref()),
    );
    let room = requesting_device(access.as_deref(), request.device_id.as_deref());
    crate::profiles::with_room(
        &state,
        room.as_deref(),
        crate::profiles::profile_header(&headers)?,
        async {
            let media_id = request.media_id.clone();
            let season = request.season;
            let episode = request.episode.or_else(|| {
                request
                    .unit
                    .filter(|&u| u > 0)
                    .and_then(|u| u16::try_from(u).ok())
            });
            let claimed = request.device_id.clone();
            let expected_playback_id = request.expected_playback_id.clone();
            let planned = crate::playhead::PlayStarted {
                media_id: media_id.as_deref(),
                season,
                episode,
                claimed_device: claimed.as_deref(),
                attempt_id: None,
                source: None,
                expected_playback_id: expected_playback_id.as_deref(),
                strict_expected: request.strict_expected_playback_id,
                switch_seq: request.switch_seq,
            };
            match crate::playhead::check_recovery_playhead(&state, &principal, &planned).await {
                Ok(()) => {}
                Err(crate::playhead::AfterPlayError::Superseded { owner_name }) => {
                    return Err(playhead_superseded_error(owner_name));
                }
                Err(crate::playhead::AfterPlayError::Db(_)) => {
                    return Err(api_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "unable to verify playback ownership",
                    ));
                }
            }
            let sync_lan = direct_lan_sync_peer(&state, connect.as_ref(), &headers);
            let outcome = match play_stream_inner(
                state.clone(),
                access,
                connect,
                headers.clone(),
                &principal,
                request,
            )
            .await
            {
                Ok(outcome) => outcome,
                Err(err) => return Err(playback_error_for_viewer(&state, &headers, err).await),
            };
            let addon_lease = outcome.addon_lease;
            let mut body = outcome.body;
            let attempt_id = body
                .get("playback_id")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            let local_media_id = outcome
                .source
                .as_ref()
                .and_then(|source| match &source.origin {
                    crate::watch::SourceOrigin::Local(local) => {
                        Some(format!("local:{}", local.file.file_id))
                    }
                    crate::watch::SourceOrigin::Adapter { source, .. } => {
                        Some(format!("adapter:{}", source.item_uid))
                    }
                    crate::watch::SourceOrigin::Http { .. }
                    | crate::watch::SourceOrigin::Addon { .. } => None,
                });
            let stream_route = match outcome.source.as_ref().map(|s| &s.origin) {
                Some(crate::watch::SourceOrigin::Local(_))
                | Some(crate::watch::SourceOrigin::Adapter { .. }) => {
                    velvet_proto::StreamRoute::Local
                }
                Some(crate::watch::SourceOrigin::Addon { .. }) => {
                    velvet_proto::StreamRoute::BrainOnline
                }
                Some(crate::watch::SourceOrigin::Http { .. }) | None => {
                    if body
                        .get("lan_stream_url")
                        .and_then(|v| v.as_str())
                        .is_some()
                    {
                        velvet_proto::StreamRoute::BrainOnline
                    } else if body
                        .get("direct_url")
                        .and_then(|v| v.as_str())
                        .is_some_and(is_lan_direct_url)
                    {
                        velvet_proto::StreamRoute::Local
                    } else {
                        velvet_proto::StreamRoute::DirectOnline
                    }
                }
            };
            let playback_id = match crate::playhead::after_play(
                &state,
                &principal,
                crate::playhead::PlayStarted {
                    media_id: media_id.as_deref().or(local_media_id.as_deref()),
                    attempt_id,
                    source: outcome.source,
                    ..planned
                },
            )
            .await
            {
                Ok(id) => id,
                Err(crate::playhead::AfterPlayError::Superseded { owner_name }) => {
                    return Err(playhead_superseded_error(owner_name));
                }
                Err(crate::playhead::AfterPlayError::Db(err)) => {
                    tracing::warn!("playhead registration failed: {err:#}");
                    return Err(api_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "unable to register playback",
                    ));
                }
            };
            state.watch.mark_sync_lan(&playback_id, sync_lan);
            // A report about this playback can end the relayed play behind it, as
            // it can release a debrid lease.
            if let Some(lease) = addon_lease {
                lease.commit(&playback_id);
            }
            body["playback_id"] = json!(playback_id);
            body["stream_route"] = json!(stream_route);
            // Bind only the Brain-minted LAN capability, using the same identity as
            // the playhead lease (including plays without a preflight attempt).
            if let Some(url) = body.get("lan_stream_url").and_then(|v| v.as_str())
                && let Some(device) = crate::playhead::speaking_tv(&principal, claimed.as_deref())
            {
                state
                    .lan_ignition
                    .bind_playback(url, &state.hub, device, playback_id);
            }
            Ok(Json(body))
        },
    )
    .await
}

async fn play_stream_inner(
    state: Arc<BrainState>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    principal: &crate::playhead::Principal,
    mut request: StreamPlayRequest,
) -> Result<PlayOutcome, ApiError> {
    // A play of an addon stream is answered by one deadline, however its
    // time is split between the addon and a look at the file.
    let addon_deadline = tokio::time::Instant::now() + crate::addon_media::PLAY_DEADLINE;
    let owner = principal.enrolled().then(|| principal.id.clone());
    let peer = peer_ip(connect.as_ref()).filter(|_| !forwarded(&headers));
    let device_id = requesting_device(
        access.as_ref().map(|Extension(a)| a),
        request.device_id.as_deref(),
    );
    let media = request.media_id.as_deref().unwrap_or_default();
    let stream = request
        .stream_id
        .as_deref()
        .or_else(|| request.candidate.as_ref().map(|c| c.id.as_str()));
    let selected = if request.confirm_pre_resolved.is_some() || request.direct_url.is_some() {
        ""
    } else {
        stream.unwrap_or_default()
    };
    state
        .check_playback(
            device_id.as_deref(),
            media,
            request.season,
            crate::parental::episode_number(request.episode, request.unit),
            Some(selected),
        )
        .await?;
    request.season_intent = season_play::begin(&state, &request, device_id.as_deref()).await?;
    if let Some(confirm) = &request.confirm_pre_resolved {
        if state.wan.is_offline() && state.wan.recheck_offline().await {
            return Err(brain_no_internet_error());
        }
        use crate::pins::{StageCaller, conflict, normalize_hash};
        let lan = direct_lan_peer(&state, connect.as_ref(), &headers);
        let caller = StageCaller::new(&state, principal, lan, peer, device_id.as_deref())
            .ok_or_else(conflict)?;
        let stage = state.play_stages.take(&confirm.stage_id, &caller)?;
        let candidate = request.candidate.as_ref().ok_or_else(conflict)?;
        let episode = u16::try_from(confirm.target.unit).map_err(|_| conflict())?;
        if request.direct_url.is_some()
            || request
                .stream_id
                .as_ref()
                .is_some_and(|id| id != &candidate.id)
            || request.season.is_some_and(|s| s != 1)
            || request.episode.is_none() && request.unit.is_none()
            || request.episode.is_some_and(|ep| ep != episode)
            || request.unit.is_some_and(|u| u != confirm.target.unit)
            || request
                .file_idx
                .is_some_and(|idx| idx != confirm.selection.file_idx)
            || request.info_hash.as_deref().is_some_and(|h| {
                normalize_hash(h).as_ref() != Some(&confirm.selection.identity.info_hash)
            })
            || [request.debrid_id.as_ref(), request.debrid_provider.as_ref()]
                .into_iter()
                .flatten()
                .any(|id| Some(id) != candidate.debrid_provider.as_ref())
        {
            return Err(conflict());
        }
        let (hit, playback, reservation) = stage
            .commit(
                &state,
                confirm,
                request.media_id.as_deref().ok_or_else(conflict)?,
                candidate,
            )
            .await?;
        let resolved = (
            playback,
            hit.pin.spec.provider_id.clone(),
            reservation,
            None,
        );
        return finish_debrid_play(
            state,
            headers,
            owner,
            principal.id.clone(),
            device_id,
            request,
            peer,
            lan,
            hit.pin.spec.info_hash.clone(),
            hit.file.torrent_index(),
            Some(episode),
            resolved,
            Some(hit),
        )
        .await;
    }
    check_episode_unit(request.episode, request.unit)?;
    let candidate = &request.candidate;
    if let Some(local) = resolve_local_play(
        &state,
        request.stream_id.as_deref(),
        candidate.as_ref(),
        request.info_hash.as_deref(),
    )
    .await?
    {
        let model = match device_id.as_deref() {
            Some(id) => state
                .db
                .get_device(id)
                .await
                .ok()
                .flatten()
                .map(|d| d.model),
            None => None,
        };
        Admission::owned(
            &state,
            &season_play::selection(&request, device_id.as_deref()),
            admission::OwnedFile::Local(local.clone()),
            None,
        )
        .await?;
        let name = crate::local::filename(&local.file);
        let size = local.file.revision.size_bytes;
        let base = local_media_origin(&state, &headers);
        let url = format!("{base}{}", local.media_path(&state.local.tickets));
        let attempt = model.map(|model| {
            state
                .preflight
                .register_attempt_for(&local.file.uid, 0, &model, owner.as_deref())
        });
        let mut body = json!({ "direct_url": url, "filename": name, "size_bytes": size, "headers": [],
                               "playback_id": attempt });
        if let Some(target) = request.mkv_resume_target(Some(name))
            && let Ok(Some(point)) = tokio::time::timeout(
                std::time::Duration::from_millis(250),
                local.resume_point(&state, target),
            )
            .await
        {
            body["mkv_resume"] = json!(point);
        }
        return Ok(PlayOutcome {
            body,
            source: Some(local_resolved_source(local)),
            addon_lease: None,
        });
    }
    if let Some(adapter_src) = resolve_adapter_play(
        &state,
        request.stream_id.as_deref(),
        candidate.as_ref(),
        request.manual_choice,
    )
    .await?
    {
        let name = adapter_src.filename.clone();
        let size = adapter_src.size_bytes;
        let model = match device_id.as_deref() {
            Some(id) => state
                .db
                .get_device(id)
                .await
                .ok()
                .flatten()
                .map(|d| d.model),
            None => None,
        };
        Admission::owned(
            &state,
            &season_play::selection(&request, device_id.as_deref()),
            admission::OwnedFile::Adapter(adapter_src.clone()),
            None,
        )
        .await?;
        let base = local_media_origin(&state, &headers);
        let url = format!("{base}{}", adapter_src.media_path(&state.adapters.tickets));
        let attempt = model.map(|model| {
            let id = state.preflight.register_attempt_for(
                &adapter_src.facts_hash,
                0,
                &model,
                owner.as_deref(),
            );
            state.preflight.note_adapter_attempt(&id, &adapter_src);
            id
        });
        let mut body = json!({ "direct_url": url, "filename": name, "size_bytes": size, "headers": [],
                               "playback_id": attempt });
        if let Some(target) = request.mkv_resume_target(Some(&name))
            && let Some(index) = state.adapters.byte_truth.cached_cues(&adapter_src)
            && let Some(point) = index.resume_point(target, size)
        {
            body["mkv_resume"] = json!(point);
        }
        return Ok(PlayOutcome {
            body,
            source: Some(adapter_resolved_source(&state, adapter_src)),
            addon_lease: None,
        });
    }
    // Recognize LAN direct_url plays before online WAN gating so local HTTP/LAN servers
    // keep working during an ISP outage and receive `stream_route: "local"`.
    let has_info_hash = request
        .info_hash
        .as_deref()
        .or_else(|| candidate.as_ref().and_then(|c| c.info_hash.as_deref()))
        .is_some_and(|h| !h.trim().is_empty());
    let candidate_direct_url = request
        .direct_url
        .as_ref()
        .or_else(|| candidate.as_ref().and_then(|c| c.direct_url.as_ref()));
    if !has_info_hash
        && let Some(direct_url) = candidate_direct_url
        && is_lan_direct_url(direct_url)
    {
        return Ok(PlayOutcome {
            body: json!({
                "direct_url": direct_url,
                "filename": candidate.as_ref().and_then(|c| c.filename.clone()),
                "size_bytes": candidate.as_ref().map(|c| c.size_bytes),
                "headers": [],
            }),
            source: None,
            addon_lease: None,
        });
    }
    // Online-only sources (addons, debrid, public URLs) require WAN connectivity.
    // Local libraries, LAN adapters, and LAN direct URLs already returned above.
    if state.wan.is_offline() && state.wan.recheck_offline().await {
        return Err(brain_no_internet_error());
    }
    // Ticketed addon streams carry only an id. The plugin host resolves
    // the link to a public file or a relay held for this play.
    let ticketed = candidate
        .as_ref()
        .map(|candidate| candidate.id.as_str())
        .into_iter()
        .chain(request.stream_id.as_deref())
        .find(|id| velvet_plugins::PluginHost::is_playback_stream(id));
    if let Some(stream_id) = ticketed
        && request.info_hash.is_none()
        && request.direct_url.is_none()
        && candidate
            .as_ref()
            .is_none_or(|c| c.info_hash.is_none() && c.direct_url.is_none())
    {
        let generation = state.plugins.provider_generation();
        let scope = velvet_plugins::PluginHost::playback_stream_addon(stream_id)
            .and_then(|id| state.configured_addon(id))
            .map(|a| a.scope());
        let playback = match state.plugins.resolve_playback(stream_id).await {
            Ok(pb) => pb,
            Err(err) => {
                let mapped = playback_error(err.for_remote());
                if generation == state.plugins.provider_generation()
                    && public_addon_transport(scope, err)
                    && state.wan.confirm_offline().await
                {
                    return Err(brain_no_internet_error());
                }
                return Err(mapped);
            }
        };
        let playback = match playback {
            velvet_plugins::AddonPlayback::Direct(playback) => playback,
            // A stream the addon serves itself: the brain relays it.
            velvet_plugins::AddonPlayback::Relay(relay, hold) => {
                let by = crate::addon_media::PlayBy {
                    owner: owner.as_deref(),
                    device: &principal.id,
                };
                return addon_relay_play(&state, &headers, relay, hold, by, addon_deadline).await;
            }
        };
        let direct_url = playback
            .direct_url()
            .ok_or_else(|| playback_error(velvet_plugins::PlaybackError::LeaksSecret))?
            .to_owned();
        let lan = direct_lan_peer(&state, connect.as_ref(), &headers);
        let unforwarded_loopback = peer.is_some_and(|ip| ip.is_loopback());
        let mut body = json!({
            "direct_url": direct_url,
            "filename": playback.filename,
            "size_bytes": playback.size_bytes,
            "headers": [],
        });
        let mut hint = request.ignition_hint();
        apply_cached_resume(
            &state,
            &direct_url,
            playback.size_bytes,
            request.mkv_resume_target(playback.filename.as_deref()),
            &mut body,
            &mut hint,
        );
        if state.lan_ignition.eligible(lan, unforwarded_loopback)
            // A ticket can redirect to a CDN without naming a verified
            // debrid account. Never infer a provider from the TV's label.
            && let Some(path) = state.lan_ignition.register_with_hint(
                direct_url.clone(),
                Vec::new(),
                playback.filename.as_deref(),
                playback.size_bytes,
                state.preflight.prober().allows_private(),
                hint,
            )
        {
            body["lan_stream_url"] =
                json!(format!("{}{path}", local_media_origin(&state, &headers)));
        }
        return Ok(PlayOutcome {
            body,
            source: Some(crate::playhead::ResolvedSource {
                origin: crate::watch::SourceOrigin::Http {
                    url: direct_url,
                    headers: Vec::new(),
                },
                filename: playback.filename.clone(),
                size_bytes: playback.size_bytes,
                info_hash: None,
                file_key: None,
            }),
            addon_lease: None,
        });
    }
    let explicit_provider = request
        .debrid_id
        .as_deref()
        .or(request.debrid_provider.as_deref());
    let file_idx = request
        .file_idx
        .or_else(|| candidate.as_ref().and_then(|candidate| candidate.file_idx));
    let direct_url = request.direct_url.as_ref().or_else(|| {
        candidate
            .as_ref()
            .and_then(|candidate| candidate.direct_url.as_ref())
    });
    let info_hash = request.info_hash.clone().or_else(|| {
        candidate
            .as_ref()
            .and_then(|candidate| candidate.info_hash.clone())
    });

    let Some(info_hash) = info_hash.filter(|hash| !hash.trim().is_empty()) else {
        if let Some(direct_url) = direct_url {
            // A client-supplied URL is never relayed or remuxed by the brain.
            return Ok(PlayOutcome {
                body: json!({
                    "direct_url": direct_url,
                    "filename": candidate.as_ref().and_then(|candidate| candidate.filename.clone()),
                    "size_bytes": candidate.as_ref().map(|candidate| candidate.size_bytes),
                    "headers": [],
                }),
                source: None,
                addon_lease: None,
            });
        }
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "streams/play requires an info_hash or direct_url",
        ));
    };

    let missing_key = match explicit_provider {
        Some(slot)
            if velvet_plugins::KNOWN_SLOTS
                .iter()
                .any(|spec| spec.name == slot && spec.role == "debrid") =>
        {
            !state.has_secret(slot)
        }
        None => {
            !state.has_debrid_key()
                && !state.plugins.loaded_plugins().iter().any(|plugin| {
                    plugin.roles.iter().any(|role| role == "debrid")
                        && !velvet_plugins::is_known_slot(&plugin.id)
                })
        }
        _ => false,
    };
    if missing_key {
        return Err(coded_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "MISSING_DEBRID_KEY",
            "no debrid credential configured",
            Some("Configure a debrid provider at /remote#setup."),
        ));
    }

    let is_native_media = request
        .media_id
        .as_deref()
        .is_some_and(|m| crate::parse_work_id(m).is_some() || crate::parse_anilist_id(m).is_some());
    let req_episode = request.episode.or_else(|| {
        if is_native_media {
            request
                .unit
                .filter(|&u| u > 0)
                .and_then(|u| u16::try_from(u).ok())
        } else {
            None
        }
    });
    let lan = direct_lan_peer(&state, connect.as_ref(), &headers);
    let origin = crate::debrid_play::RouteOrigin::from_peer(lan, peer);
    if let Some(hit) = request
        .season_intent
        .as_ref()
        .and_then(|intent| intent.hit())
        .cloned()
    {
        let (resolved, cleanup) = match season_play::exact(&state, &hit, origin).await {
            Ok(v) => v,
            Err(err) => {
                if is_upstream_transport_api_error(&err) && state.wan.confirm_offline().await {
                    return Err(brain_no_internet_error());
                }
                return Err(err);
            }
        };
        let played = finish_debrid_play(
            state,
            headers,
            owner,
            principal.id.clone(),
            device_id,
            request,
            peer,
            lan,
            info_hash,
            hit.file.torrent_index(),
            req_episode,
            resolved,
            Some(hit),
        )
        .await?;
        if let Some(guard) = cleanup {
            guard.keep();
        }
        return Ok(played);
    }
    let mut selection = season_play::selection(&request, device_id.as_deref());
    selection.episode = req_episode;
    let (resolved, _) = match Box::pin(resolve_debrid_choice(
        &state,
        selection,
        request.season_intent.as_ref(),
        &info_hash,
        origin,
        None,
        request.cut.as_deref().is_none_or(|cut| cut == "default"),
    ))
    .await
    {
        Ok(v) => v,
        Err(err) => {
            if is_upstream_transport_api_error(&err) && state.wan.confirm_offline().await {
                return Err(brain_no_internet_error());
            }
            return Err(err);
        }
    };
    finish_debrid_play(
        state,
        headers,
        owner,
        principal.id.clone(),
        device_id,
        request,
        peer,
        lan,
        info_hash,
        file_idx,
        req_episode,
        resolved,
        None,
    )
    .await
}

async fn resolve_heuristic(
    state: &Arc<BrainState>,
    request: &crate::season::Selection<'_>,
    info_hash: &str,
    origin: crate::debrid_play::RouteOrigin,
) -> Result<PlayResolveResult, Attempts> {
    let explicit_provider = request.providers[0].or(request.providers[1]);
    let candidate_provider = request.candidate.and_then(|c| c.debrid_provider.as_deref());
    let file_idx = request.index.or_else(|| request.candidate?.file_idx);
    let is_native_media = request
        .media
        .is_some_and(|m| crate::parse_work_id(m).is_some() || crate::parse_anilist_id(m).is_some());
    let req_episode = request.episode;
    // Native cours linked to a TMDb show: a torrent's files follow either the
    // show's numbering (found by an IMDb/TMDb-numbered scraper, e.g. Frieren
    // cour 2 E2 = S01E30 in a S01E01..S01E38 pack) or the cour's own (a SeaDex
    // or Nyaa find). The resolve recorded which; try that first, then the other.
    let native_plan: Vec<FileCoords> = match (request.media, req_episode) {
        // A special is numbered as its own show does. Neither a recorded
        // regular unit nor the cour-local S01 fallback can identify it.
        (Some(media_id), Some(unit)) if is_native_media && request.season == Some(0) => {
            let (season, number) = state
                .native_special_coords(media_id, unit)
                .await
                .unwrap_or((0, unit));
            vec![(Some(season), Some(number))]
        }
        (Some(media_id), Some(unit)) if is_native_media => {
            let local = (Some(1u16), Some(unit));
            let (primary_show, tmdb_span) = match state.native_show_coords(media_id, unit).await {
                Some(((ps, pe), Some((ts, te)))) => {
                    (Some((Some(ps), Some(pe))), Some((Some(ts), Some(te))))
                }
                Some(((ps, pe), None)) => (Some((Some(ps), Some(pe))), None),
                None => (None, None),
            };
            let recorded = state
                .preflight
                .native_numbering(media_id, unit, info_hash)
                .map(|n| ((Some(n.season), Some(n.episode)), n.show_first));
            native_file_plan(local, recorded, primary_show, tmdb_span)
        }
        _ => Vec::new(),
    };
    let lan = origin.is_lan();
    let mapped_fut = async {
        match (request.media, request.season, req_episode) {
            // Native `al:` / `work:` episodes follow `native_plan` instead.
            _ if is_native_media => None,
            // Found by the TMDb-numbered retry: its files follow TMDb's numbering.
            (Some(media_id), Some(s), Some(e))
                if state.preflight.is_tmdb_numbered(media_id, s, e, info_hash) =>
            {
                None
            }
            (Some(media_id), Some(s), Some(e)) if !media_id.starts_with("movie:") => {
                let (imdb, tmdb) = state.imdb_and_tmdb_for_media(media_id).await;
                Some(crate::episode_map::resolve_episode(state, imdb.as_deref(), tmdb, s, e).await)
            }
            _ => None,
        }
    };
    let had_explicit_provider = explicit_provider.is_some();
    let providers_fut = async {
        match explicit_provider {
            Some(provider) => vec![provider.to_owned()],
            None => {
                crate::debrid_play::provider_order(state, info_hash, candidate_provider, lan).await
            }
        }
    };
    let (mapped, mut providers) = tokio::join!(mapped_fut, providers_fut);
    if !had_explicit_provider && providers.is_empty() && mapped.is_some() {
        providers =
            crate::debrid_play::provider_order(state, info_hash, candidate_provider, lan).await;
    }
    let (play_season, play_episode) = match (mapped, native_plan.first()) {
        (Some(m), _) => (Some(m.season), Some(m.episode)),
        (None, Some(&first)) => first,
        (None, None) => (request.season, req_episode),
    };
    let play = DebridPlay {
        providers,
        hash: info_hash,
        file_idx,
        origin,
    };
    // Remapped packs can use absolute episodes or the original TMDb
    // numbering. Only the most recent round decides whether to retry, but
    // earlier supplier failures still determine the final error.
    let remapped = mapped.filter(|m| m.remapped);
    let coords = std::iter::once((play_season, play_episode))
        .chain(remapped.and_then(|m| m.absolute).map(|ep| (None, Some(ep))))
        .chain(remapped.map(|_| (request.season, request.episode)))
        .chain(native_plan.into_iter().skip(1));
    let mut attempts = Attempts::new();
    for coordinate in coords {
        match play.resolve(state, coordinate).await {
            Ok(result) => return Ok(result),
            Err(round) => {
                let retry = no_file(&round);
                attempts.extend(round);
                if !retry {
                    break;
                }
            }
        }
    }
    Err(attempts)
}

#[allow(clippy::too_many_arguments)]
async fn finish_debrid_play(
    state: Arc<BrainState>,
    headers: HeaderMap,
    owner: Option<String>,
    principal_id: String,
    device_id: Option<String>,
    request: StreamPlayRequest,
    peer: Option<IpAddr>,
    lan: bool,
    info_hash: String,
    file_idx: Option<u32>,
    req_episode: Option<u16>,
    resolved: PlayResolveResult,
    pin_hit: Option<velvet_proto::pins::PinHit>,
) -> Result<PlayOutcome, ApiError> {
    let (playback, resolved_provider, reservation, pending_created) = resolved;
    // Unordered providers can confirm an old pin exactly without proving
    // its stored torrent index. Keep that key for the binding alone.
    let file_idx = if pin_hit.is_some() {
        file_idx.filter(|i| playback.selected.as_ref().and_then(|s| s.file_idx) == Some(*i))
    } else {
        file_idx
    };
    let mut ignition_hint = request.ignition_hint();
    let resume_target = request.mkv_resume_target(playback.filename.as_deref());
    let candidate = request.candidate;
    let (file_key, playback_id, binding) = after_debrid_play(
        &state,
        &info_hash,
        candidate.as_ref(),
        &playback,
        request.season_intent,
        &resolved_provider,
        kind_for_media(request.media_id.as_deref(), request.season, request.episode),
        file_idx,
        (request.season, request.episode),
        device_id.as_deref(),
        owner.as_deref(),
        lan,
        peer,
    )
    .await?;
    if let Some((memo_key, guard)) = pending_created {
        state.preflight.memo.accept_created(memo_key, guard);
    }
    let lease_id = reservation.map(|reservation| {
        reservation.commit_owned(
            &crate::debrid_play::Viewer {
                peer,
                media_id: request.media_id.as_deref(),
                season: request.season,
                episode: req_episode,
            },
            playback_id.as_deref(),
            false,
            owner.as_deref(),
        )
    });
    match playback.target {
        velvet_plugins::PlaybackTarget::Relayed(relay) => {
            let hold = match state.plugins.hold_relay(&relay) {
                Some(hold) => hold,
                None => {
                    if let Some(id) = lease_id {
                        state.preflight.debrid_routes.release(id);
                    }
                    return Err(playback_error(velvet_plugins::PlaybackError::Expired));
                }
            };
            let by = crate::addon_media::PlayBy {
                owner: owner.as_deref(),
                device: &principal_id,
            };
            let deadline = tokio::time::Instant::now() + crate::addon_media::PLAY_DEADLINE;
            let play = match state
                .addon_media
                .play_with_lease(&state.plugins, &relay, hold, by, lease_id, deadline)
                .await
            {
                Ok(play) => play,
                Err(err) => {
                    if let Some(id) = lease_id {
                        state.preflight.debrid_routes.release(id);
                    }
                    return Err(playback_error(err.for_remote()));
                }
            };
            let filename = play
                .media
                .file_name(playback.filename.as_deref().or_else(|| relay.filename()));
            let size = playback.size_bytes.unwrap_or_else(|| relay.size().get());
            let url = format!("{}{}", local_media_origin(&state, &headers), play.path);
            let mut body = json!({
                "direct_url": url,
                "filename": filename,
                "size_bytes": size,
                "headers": [],
                "playback_id": playback_id,
                "lease_id": play.lease_id,
            });
            if let Some(id) = binding {
                body["pin_playback_id"] = json!(id);
            }
            if let Some(hit) = pin_hit {
                body["pin_hit"] = json!(hit);
            }
            Ok(PlayOutcome {
                body,
                source: Some(crate::playhead::ResolvedSource {
                    origin: crate::watch::SourceOrigin::Addon {
                        relay,
                        addons: state.addon_sources.clone(),
                    },
                    filename,
                    size_bytes: Some(size),
                    info_hash: Some(info_hash),
                    file_key,
                }),
                addon_lease: Some(state.addon_media.pending_playback(&play)),
            })
        }
        velvet_plugins::PlaybackTarget::Direct {
            url: direct_url,
            headers: upstream_headers,
        } => {
            let mut body = json!({
                "direct_url": direct_url,
                "filename": playback.filename,
                "size_bytes": playback.size_bytes,
                "headers": upstream_headers,
                "playback_id": playback_id,
                "lease_id": lease_id,
            });
            if let Some(id) = binding {
                body["pin_playback_id"] = json!(id);
            }
            if let Some(hit) = pin_hit {
                body["pin_hit"] = json!(hit);
            }
            let unforwarded_loopback =
                !forwarded(&headers) && peer.is_some_and(|ip| ip.is_loopback());
            apply_cached_resume(
                &state,
                &direct_url,
                playback.size_bytes,
                resume_target,
                &mut body,
                &mut ignition_hint,
            );
            let ignition_options = crate::lan_ignition::IgnitionOptions {
                hint: ignition_hint,
                provider: Some(resolved_provider),
                avg_bitrate_bps: None,
            };
            if state.lan_ignition.eligible(lan, unforwarded_loopback)
                && let Some(path) = state.lan_ignition.register_with_options(
                    direct_url.clone(),
                    upstream_headers.clone(),
                    playback.filename.as_deref(),
                    playback.size_bytes,
                    state.preflight.prober().allows_private(),
                    ignition_options,
                )
            {
                body["lan_stream_url"] =
                    json!(format!("{}{path}", local_media_origin(&state, &headers)));
            }
            Ok(PlayOutcome {
                body,
                source: Some(crate::playhead::ResolvedSource {
                    origin: crate::watch::SourceOrigin::Http {
                        url: direct_url,
                        headers: upstream_headers,
                    },
                    filename: playback.filename.clone(),
                    size_bytes: playback.size_bytes,
                    info_hash: Some(info_hash),
                    file_key,
                }),
                addon_lease: None,
            })
        }
    }
}

pub(crate) fn local_media_origin(state: &BrainState, headers: &HeaderMap) -> String {
    let pairing = state.pairing_info();
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    for configured in [
        pairing.tailscale_url.as_deref(),
        Some(pairing.lan_url.as_str()),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(url) = url::Url::parse(configured)
            && matches!(url.scheme(), "http" | "https")
            && host.is_some_and(|h| url.authority().eq_ignore_ascii_case(h))
        {
            return url.origin().ascii_serialization();
        }
    }
    if !forwarded(headers)
        && let Some(host) = host.filter(|h| admin::host_allowed(h, state))
    {
        return format!("http://{host}");
    }
    pairing.lan_url.trim_end_matches('/').to_owned()
}

async fn resolve_local_play(
    state: &BrainState,
    stream_id: Option<&str>,
    candidate: Option<&StreamCandidate>,
    hash: Option<&str>,
) -> Result<Option<Arc<crate::local::stream::LocalSource>>, ApiError> {
    let id = stream_id
        .into_iter()
        .chain(candidate.map(|c| c.id.as_str()))
        .find_map(crate::local::file_id);
    let supplied = hash.or_else(|| candidate.and_then(|c| c.info_hash.as_deref()));
    let uid = supplied.and_then(crate::local::local_uid);
    if id.is_none() && uid.is_none() {
        return Ok(None);
    }
    if supplied.is_some() && uid.is_none() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "local stream identity mismatch",
        ));
    }
    let local = state
        .local_source(id, uid)
        .await
        .map_err(|_| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "local inventory unavailable",
            )
        })?
        .ok_or_else(|| api_error(StatusCode::GONE, "local media unavailable"))?;
    local
        .check()
        .await
        .map_err(|status| api_error(status, "local media revision unavailable"))?;
    Ok(Some(local))
}

fn local_resolved_source(
    local: Arc<crate::local::stream::LocalSource>,
) -> crate::playhead::ResolvedSource {
    crate::playhead::ResolvedSource {
        filename: Some(crate::local::filename(&local.file).to_owned()),
        size_bytes: Some(local.file.revision.size_bytes as u64),
        info_hash: Some(local.file.uid.clone()),
        file_key: Some(0),
        origin: crate::watch::SourceOrigin::Local(local),
    }
}

async fn resolve_adapter_play(
    state: &BrainState,
    stream_id: Option<&str>,
    candidate: Option<&StreamCandidate>,
    manual: bool,
) -> Result<Option<Arc<crate::adapters::AdapterSource>>, ApiError> {
    let variant_uid = stream_id
        .into_iter()
        .chain(candidate.map(|c| c.id.as_str()))
        .find_map(crate::adapters::variant_uid_from_candidate_id);
    let Some(variant_uid) = variant_uid else {
        return Ok(None);
    };
    let source = state
        .adapters
        .load_selection(&state.db, variant_uid, manual)
        .await
        .map_err(|_| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "adapter inventory unavailable",
            )
        })?
        .ok_or_else(|| api_error(StatusCode::GONE, "adapter media unavailable"))?;
    Ok(Some(source))
}

fn adapter_resolved_source(
    state: &BrainState,
    source: Arc<crate::adapters::AdapterSource>,
) -> crate::playhead::ResolvedSource {
    crate::playhead::ResolvedSource {
        filename: Some(source.filename.clone()),
        size_bytes: (source.size_bytes > 0).then_some(source.size_bytes),
        info_hash: Some(source.facts_hash.clone()),
        file_key: Some(0),
        origin: crate::watch::SourceOrigin::Adapter {
            source,
            adapters: state.adapters.clone(),
        },
    }
}

#[derive(Clone, Copy)]
pub(crate) enum WatchChoice {
    Manual,
    Automatic(Option<i64>),
}

/// A server-resolved source for `POST /api/v1/watch` (no playhead lease acquired yet).
pub(crate) struct WatchResolvedSource {
    pub(crate) admission: Admission,
    pub(crate) source: crate::playhead::ResolvedSource,
    pub(crate) reservation: Option<crate::debrid_play::Reservation>,
    /// For a stream the brain relays from an addon: the hold this press
    /// took on the relay. The session that plays the source keeps it, and
    /// dropping it anywhere before that gives it back.
    pub(crate) addon_hold: Option<velvet_plugins::RelayHold>,
}

/// Why a source did not resolve for Watch Here: the answer to give if it is
/// the last word, and what it means for the sources queued after it.
pub(crate) struct WatchResolveError {
    pub(crate) error: ApiError,
    pub(crate) fallback: SourceFallback,
}

/// Sources that are not addon tickets (local files, media servers, Velvet's
/// own debrid) keep the rule they always had: a 503 or 410 from the brain
/// (except a busy provider) means it cannot play anything now or the selection is
/// stale, so the queue stops; anything else is that one source's problem.
impl From<ApiError> for WatchResolveError {
    fn from(error: ApiError) -> Self {
        let fallback = match error.status() {
            StatusCode::SERVICE_UNAVAILABLE if error.1.code == "RESOLVE_BUSY" => {
                SourceFallback::Continue
            }
            StatusCode::SERVICE_UNAVAILABLE | StatusCode::GONE => SourceFallback::Stop,
            _ => SourceFallback::Continue,
        };
        Self { error, fallback }
    }
}

/// Resolve a server-owned `StreamCandidate` (or ticketed addon stream id) into a
/// playable upstream source for `POST /api/v1/watch` WITHOUT side effects on the
/// household playhead lease. Brain always fetches Watch Here bytes from its own egress,
/// so debrid reservations use `RouteOrigin::Lan`.
pub(crate) async fn resolve_candidate_for_watch(
    state: &Arc<BrainState>,
    candidate: Option<&velvet_proto::StreamCandidate>,
    stream_id: Option<&str>,
    media_id: &str,
    season: Option<u16>,
    episode: Option<u16>,
    choice: WatchChoice,
) -> Result<WatchResolvedSource, WatchResolveError> {
    let id = stream_id
        .or_else(|| candidate.map(|c| c.id.as_str()))
        .unwrap_or_default();
    state
        .check_playback(None, media_id, season, episode, Some(id))
        .await?;
    let request = crate::season::Selection {
        manual: matches!(choice, WatchChoice::Manual),
        candidate,
        stream: stream_id,
        media: Some(media_id),
        season,
        episode,
        ..Default::default()
    };
    let work = match choice {
        WatchChoice::Manual => None,
        WatchChoice::Automatic(work) => work,
    };
    if let Some(local) = resolve_local_play(state, stream_id, candidate, None).await? {
        let admission = Admission::owned(
            state,
            &request,
            admission::OwnedFile::Local(local.clone()),
            work,
        )
        .await?;
        return Ok(WatchResolvedSource {
            admission,
            source: local_resolved_source(local),
            reservation: None,
            addon_hold: None,
        });
    }
    if let Some(adapter_src) =
        resolve_adapter_play(state, stream_id, candidate, request.manual).await?
    {
        let admission = Admission::owned(
            state,
            &request,
            admission::OwnedFile::Adapter(adapter_src.clone()),
            work,
        )
        .await?;
        return Ok(WatchResolvedSource {
            admission,
            source: adapter_resolved_source(state, adapter_src),
            reservation: None,
            addon_hold: None,
        });
    }
    let ticketed = candidate
        .map(|c| c.id.as_str())
        .into_iter()
        .chain(stream_id)
        .find(|id| velvet_plugins::PluginHost::is_playback_stream(id));
    if let Some(stream_id) = ticketed
        && candidate.is_none_or(|c| c.info_hash.is_none() && c.direct_url.is_none())
    {
        // The addon's own verdict decides what happens to the queue, not
        // the status its error happens to map to.
        let refused = |err: velvet_plugins::PlaybackError| WatchResolveError {
            fallback: playback_fallback(err),
            error: playback_error(err.for_remote()),
        };
        let playback = match state
            .plugins
            .resolve_playback(stream_id)
            .await
            .map_err(refused)?
        {
            velvet_plugins::AddonPlayback::Direct(playback) => playback,
            // A stream the addon serves itself: the brain relays it. It is
            // recorded as what it is, a handle with no URL, never as a
            // plain URL. Every refusal a TV's play gets came back from the
            // resolve above, the same way. There is no hash, no debrid
            // reservation and no grant: the session's own capability opens
            // its file route. The hold this press took goes to the session
            // that plays the source; if none does, dropping it gives it
            // back, and the relay stays for the rest of its ten minutes.
            velvet_plugins::AddonPlayback::Relay(relay, hold) => {
                // A relay that ended while it was being handed out opens
                // nothing: the answer is why.
                if let Some(ended) = state.addon_sources.ended(&relay) {
                    return Err(refused(ended));
                }
                return Ok(WatchResolvedSource {
                    admission: Admission::default(),
                    source: crate::playhead::ResolvedSource {
                        filename: relay.filename().map(str::to_owned),
                        size_bytes: Some(relay.size().get()),
                        info_hash: None,
                        file_key: None,
                        origin: crate::watch::SourceOrigin::Addon {
                            relay,
                            addons: state.addon_sources.clone(),
                        },
                    },
                    reservation: None,
                    addon_hold: Some(hold),
                });
            }
        };
        let direct_url = playback
            .direct_url()
            .ok_or_else(|| {
                WatchResolveError::from(playback_error(velvet_plugins::PlaybackError::LeaksSecret))
            })?
            .to_owned();
        return Ok(WatchResolvedSource {
            admission: Admission::default(),
            source: crate::playhead::ResolvedSource {
                origin: crate::watch::SourceOrigin::Http {
                    url: direct_url,
                    headers: Vec::new(),
                },
                filename: playback.filename,
                size_bytes: playback.size_bytes,
                info_hash: None,
                file_key: None,
            },
            reservation: None,
            addon_hold: None,
        });
    }

    let Some(candidate) = candidate else {
        return Err(coded_error(
            StatusCode::GONE,
            "PLAYBACK_EXPIRED",
            "stream selection expired",
            Some("Refresh Choose Source and pick a stream again."),
        )
        .into());
    };

    let info_hash = candidate
        .info_hash
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty());

    let Some(info_hash) = info_hash else {
        // Server-owned addon direct URL (from our own resolve cache, never client-supplied).
        if let Some(direct_url) = candidate
            .direct_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            return Ok(WatchResolvedSource {
                admission: Admission::default(),
                source: crate::playhead::ResolvedSource {
                    origin: crate::watch::SourceOrigin::Http {
                        url: direct_url.to_string(),
                        headers: Vec::new(),
                    },
                    filename: candidate.filename.clone(),
                    size_bytes: Some(candidate.size_bytes),
                    info_hash: None,
                    file_key: None,
                },
                reservation: None,
                addon_hold: None,
            });
        }
        return Err(coded_error(
            StatusCode::NOT_FOUND,
            "NO_SOURCE",
            "selected stream has no playable source",
            None,
        )
        .into());
    };

    let missing_key = !state.has_debrid_key()
        && !state.plugins.loaded_plugins().iter().any(|plugin| {
            plugin.roles.iter().any(|role| role == "debrid")
                && !velvet_plugins::is_known_slot(&plugin.id)
        });
    if missing_key {
        return Err(coded_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "MISSING_DEBRID_KEY",
            "no debrid credential configured",
            Some("Configure a debrid provider at /remote#setup."),
        )
        .into());
    }

    // Watch Here always fetches upstream bytes from Brain's own egress.
    let ((playback, _, reservation, pending_created), admission) = Box::pin(resolve_debrid_choice(
        state,
        request,
        None,
        info_hash,
        crate::debrid_play::RouteOrigin::Lan,
        work,
        true,
    ))
    .await?;
    if let Some((memo_key, guard)) = pending_created {
        state.preflight.memo.accept_created(memo_key, guard);
    }
    let kind = kind_for_media(Some(media_id), season, episode);
    let file_key = Some(crate::preflight::file_key(
        kind,
        candidate.file_idx,
        season,
        episode,
    ));
    match playback.target {
        velvet_plugins::PlaybackTarget::Relayed(relay) => {
            let hold = state.plugins.hold_relay(&relay).ok_or_else(|| {
                WatchResolveError::from(playback_error(velvet_plugins::PlaybackError::Expired))
            })?;
            if let Some(ended) = state.addon_sources.ended(&relay) {
                return Err(WatchResolveError::from(playback_error(ended.for_remote())));
            }
            Ok(WatchResolvedSource {
                admission,
                source: crate::playhead::ResolvedSource {
                    origin: crate::watch::SourceOrigin::Addon {
                        relay,
                        addons: state.addon_sources.clone(),
                    },
                    filename: playback.filename,
                    size_bytes: playback.size_bytes,
                    info_hash: Some(info_hash.to_string()),
                    file_key,
                },
                reservation,
                addon_hold: Some(hold),
            })
        }
        velvet_plugins::PlaybackTarget::Direct { url, headers } => Ok(WatchResolvedSource {
            admission,
            source: crate::playhead::ResolvedSource {
                origin: crate::watch::SourceOrigin::Http { url, headers },
                filename: playback.filename,
                size_bytes: playback.size_bytes,
                info_hash: Some(info_hash.to_string()),
                file_key,
            },
            reservation,
            addon_hold: None,
        }),
    }
}

/// `(season, episode)` handed to debrid file selection.
type FileCoords = (Option<u16>, Option<u16>);

/// Debrid file-selection order for a native cour unit: recorded show numbering
/// (e.g. IMDb remap S2E05), original TMDb span numbering (e.g. S1E30), and
/// cour-local `S01E<unit>`. When unrecorded (e.g. after a Brain restart), show
/// numbering is tried first because a cour-local pack cannot contain S01E30
/// and safely falls through, whereas a full-show pack must never play S01E02
/// for cour 2.
fn native_file_plan(
    local: FileCoords,
    recorded: Option<(FileCoords, bool)>,
    primary_show: Option<FileCoords>,
    tmdb_span: Option<FileCoords>,
) -> Vec<FileCoords> {
    let mut plan = Vec::with_capacity(4);
    let mut push = |c: FileCoords| {
        if !plan.contains(&c) {
            plan.push(c);
        }
    };
    // A resolve started under an earlier crosswalk can finish late. Its
    // hint may order the current alternatives, never add an obsolete file.
    match recorded.filter(|(coords, _)| Some(*coords) == primary_show || Some(*coords) == tmdb_span)
    {
        Some((coords, true)) => {
            push(coords);
            if let Some(show) = primary_show {
                push(show);
            }
            if let Some(span) = tmdb_span {
                push(span);
            }
            push(local);
        }
        Some((coords, false)) => {
            push(local);
            push(coords);
            if let Some(show) = primary_show {
                push(show);
            }
            if let Some(span) = tmdb_span {
                push(span);
            }
        }
        None => {
            if let Some(show) = primary_show {
                push(show);
            }
            if let Some(span) = tmdb_span {
                push(span);
            }
            push(local);
        }
    }
    plan
}

/// Byte-truth bookkeeping after a successful debrid play (cache truth is
/// updated inside the resolve flight): pick the canonical file key for the file actually served, register
/// a playback attempt, remember the filename for subtitle lookups, and probe
/// the container in the background. Returns the file key, attempt id and any pin binding.
#[allow(clippy::too_many_arguments)]
async fn after_debrid_play(
    state: &Arc<BrainState>,
    info_hash: &str,
    candidate: Option<&StreamCandidate>,
    playback: &ResolvedPlayback,
    intent: Option<crate::season::Intent>,
    provider: &str,
    kind: MediaKind,
    file_idx: Option<u32>,
    (season, episode): (Option<u16>, Option<u16>),
    device_id: Option<&str>,
    owner: Option<&str>,
    local_peer: bool,
    peer: Option<IpAddr>,
) -> Result<(Option<i64>, Option<String>, Option<String>), ApiError> {
    use crate::preflight::{file_key, normalized_basename};
    // A debrid may serve another file than the index asked for when an
    // episode match wins, so a series index only keys facts when the served
    // filename confirms it; otherwise they belong to the episode. Movies have
    // no episode match, so their index stands unless the names disagree.
    let served = playback.filename.as_deref().and_then(normalized_basename);
    let expected = candidate
        .and_then(|c| c.filename.as_deref())
        .and_then(normalized_basename);
    let confirmed = matches!((&served, &expected), (Some(a), Some(b)) if a == b);
    let mismatch = matches!((&served, &expected), (Some(a), Some(b)) if a != b);
    let key = match (file_idx, kind) {
        (Some(_), MediaKind::Movie) if mismatch => None,
        (Some(_), MediaKind::Series | MediaKind::Anime) if !confirmed => {
            Some(file_key(kind, None, season, episode)).filter(|k| *k != -1)
        }
        _ => Some(file_key(kind, file_idx, season, episode)),
    };
    let Some(key) = key.filter(|&k| kind == MediaKind::Movie || k != -1) else {
        // A pack with neither an index nor episode coordinates is ambiguous.
        season_play::resolved(state, intent, None, provider, playback).await?;
        return Ok((None, None, None));
    };
    let model = match device_id {
        Some(id) => state
            .db
            .get_device(id)
            .await
            .ok()
            .flatten()
            .map(|profile| profile.model),
        None => None,
    };
    let id = uuid::Uuid::new_v4();
    let attempt_id = model.as_ref().map(|_| id.simple().to_string());
    // A stale selection must not register an attempt or launch a probe.
    let binding =
        season_play::resolved(state, intent, attempt_id.as_deref(), provider, playback).await?;
    if let Some(name) = playback.filename.as_deref() {
        state.preflight.remember_filename(name, info_hash, key);
    }
    let attempt = model.map(|model| {
        state
            .preflight
            .register_attempt_with_id(id, info_hash, key, &model, owner)
    });
    // Probe only from the viewer's own network: a debrid sees one public IP,
    // never the brain at home and a remote TV at once. Relayed debrid streams
    // keep their upstream URL sealed inside `velvet-plugins`, so URL-based
    // subsync/preflight probes are skipped (matching addon relays).
    if local_peer && let velvet_plugins::PlaybackTarget::Direct { url, headers } = &playback.target
    {
        // In memory only, for Cue-Clock subtitle auto-sync on this same play.
        state.subsync.remember_stream(
            &crate::preflight::normalize_hash(info_hash),
            key,
            peer,
            url,
            headers,
        );
        state
            .preflight
            .spawn_probe(
                state.db.clone(),
                crate::preflight::ProbeJob {
                    url: url.clone(),
                    headers: headers.clone(),
                    info_hash: info_hash.to_owned(),
                    file_key: key,
                    attempt_id: attempt.clone(),
                    resolve_cache: state.prefetch.clone(),
                    stored: None,
                },
            )
            .await;
    }
    Ok((Some(key), attempt, binding))
}

#[derive(Deserialize)]
struct StreamRelease {
    /// Absent when the abandoned play below reserved nothing.
    lease_id: Option<uuid::Uuid>,
    /// The `playback_id` of a source switch dropped before its source started: the play it
    /// was replacing gets the unit back.
    abandoned_playback_id: Option<String>,
    /// The releasing TV, for an open-LAN caller.
    device_id: Option<String>,
}

async fn release_stream(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(release): Json<StreamRelease>,
) -> StatusCode {
    let principal = crate::playhead::principal(
        &state,
        access.as_ref().map(|Extension(a)| a),
        &headers,
        connect.map(|Extension(ConnectInfo(addr))| addr.ip()),
    );
    if release.lease_id.is_none() && release.abandoned_playback_id.is_none() {
        return StatusCode::UNPROCESSABLE_ENTITY;
    }
    let caller_owner = principal.enrolled().then_some(principal.id.as_str());
    if let Some(lease) = release.lease_id {
        state.play_stages.cancel(lease, caller_owner);
        state
            .preflight
            .debrid_routes
            .release_for(lease, caller_owner);
        // The play of a stream relayed for an addon: its grant, its streams and
        // its hold on the relay.
        state.release_addon_play(lease, caller_owner);
    }
    if let Some(abandoned) = &release.abandoned_playback_id
        && let Err(error) = crate::playhead::abandon_switch(
            &state,
            &principal,
            release.device_id.as_deref(),
            abandoned,
        )
        .await
    {
        tracing::warn!(%error, "could not give an abandoned switch's playhead back");
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    StatusCode::NO_CONTENT
}

#[derive(Debug, Deserialize)]
struct PlaybackOutcomeRequest {
    #[serde(default)]
    lease_id: Option<uuid::Uuid>,
    /// From `/streams/play`. Each attempt records at most one outcome.
    #[serde(default)]
    playback_id: Option<String>,
    #[serde(default)]
    info_hash: Option<String>,
    #[serde(default)]
    file_idx: Option<u32>,
    #[serde(default)]
    media_id: Option<String>,
    #[serde(default)]
    season: Option<u16>,
    #[serde(default)]
    episode: Option<u16>,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    viewer_id: Option<String>,
    /// `ok`, `decoder_error` or `network_error`.
    result: String,
    #[serde(default)]
    ttff_ms: Option<u64>,
    #[serde(default)]
    drops_per_min: Option<f64>,
    #[serde(default)]
    error_code: Option<String>,
    /// Active unpaused playback seconds observed before reporting `ok`.
    /// Omitted by legacy clients; when present, quick bails below threshold
    /// do not increment `plays_ok` (so abandoned bad streams never get boosted).
    #[serde(default)]
    watched_secs: Option<f64>,
    #[serde(default)]
    duration_secs: Option<f64>,
}

/// Minimum sustained active watch time required before an `ok` outcome boosts
/// `plays_ok`: 90 seconds for standard movies/episodes, scaling down to 25%
/// (with a 15s floor for clips >= 30s) for short features. Legacy clients that
/// omit `watched_secs` remain accepted.
pub(crate) fn is_sustained_ok_play(watched_secs: Option<f64>, duration_secs: Option<f64>) -> bool {
    let Some(watched) = watched_secs else {
        return true;
    };
    let required = match duration_secs.filter(|&d| d.is_finite() && d > 0.0) {
        Some(dur) => (dur * 0.25).min(90.0).max((dur * 0.5).min(15.0)),
        None => 90.0,
    };
    watched >= required
}

/// Closed-loop playback telemetry: the TV reports how a print actually played
/// on its hardware, and Goose v2 reads it back per device model.
async fn playback_outcome(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(request): Json<PlaybackOutcomeRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let kind = velvet_db::PlaybackOutcomeKind::parse(request.result.trim()).ok_or_else(|| {
        api_error(
            StatusCode::BAD_REQUEST,
            "result must be ok, decoder_error or network_error",
        )
    })?;
    if request
        .drops_per_min
        .is_some_and(|d| !d.is_finite() || d < 0.0)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "drops_per_min must be a finite, non-negative number",
        ));
    }
    if request
        .watched_secs
        .is_some_and(|s| !s.is_finite() || s < 0.0)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "watched_secs must be a finite, non-negative number",
        ));
    }
    if request
        .duration_secs
        .is_some_and(|s| !s.is_finite() || s < 0.0)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "duration_secs must be a finite, non-negative number",
        ));
    }
    let principal = crate::playhead::principal(
        &state,
        access.as_ref().map(|Extension(a)| a),
        &headers,
        peer_ip(connect.as_ref()),
    );
    let caller_owner = principal.enrolled().then_some(principal.id.as_str());
    let attempt_id = request
        .playback_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let unit = request.media_id.as_deref().map(|media| {
        state.db.playhead_key(
            velvet_db::HOUSEHOLD_VIEWER,
            media,
            request.season,
            request.episode,
        )
    });
    // Resolve before claiming so cancelling this request during a database
    // read cannot consume the one outcome. Ownership and failure cleanup
    // below still apply even when the report cannot be saved.
    let viewer = crate::playhead::report_viewer(
        &state,
        &principal,
        &headers,
        request.device_id.as_deref(),
        request.viewer_id.as_deref(),
        attempt_id,
        unit.as_ref(),
    )
    .await;
    // Even a quick bail can be the only report of a direct Guest play.
    if kind == velvet_db::PlaybackOutcomeKind::Ok
        && !is_sustained_ok_play(request.watched_secs, request.duration_secs)
    {
        viewer?;
        return Ok(Json(
            json!({ "ok": true, "recorded": false, "reason": "short_play" }),
        ));
    }
    let (info_hash, file_idx, device_model, adapter) = match attempt_id {
        Some(id) => match state.preflight.claim_attempt_for(id, caller_owner) {
            crate::preflight::ClaimAttempt::Claimed(attempt) => (
                attempt.info_hash,
                attempt.file_key,
                attempt.device_model,
                attempt.adapter,
            ),
            crate::preflight::ClaimAttempt::Forbidden => {
                return Err(api_error(
                    StatusCode::FORBIDDEN,
                    "playback does not belong to this screen",
                ));
            }
            // Unknown, expired or already reported: never double-count, but still
            // release the caller's own failed lease so unregistered plays don't strand it.
            crate::preflight::ClaimAttempt::Missing => {
                if kind != velvet_db::PlaybackOutcomeKind::Ok {
                    if let Some(lease_id) = request.lease_id {
                        state
                            .preflight
                            .debrid_routes
                            .release_for(lease_id, caller_owner);
                        state.release_addon_play(lease_id, caller_owner);
                    }
                    state
                        .preflight
                        .debrid_routes
                        .release_failed_attempt_for(id, caller_owner);
                    // A play of a relayed addon stream registers no attempt,
                    // so its failure report always comes this way.
                    state.addon_media.release_playback(id, caller_owner);
                }
                return Ok(Json(json!({ "ok": true, "recorded": false })));
            }
        },
        // A repeated decoder report could veto a release, so it needs an attempt id.
        None if kind == velvet_db::PlaybackOutcomeKind::DecoderError => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "decoder_error reports need the playback_id from /streams/play",
            ));
        }
        None => {
            let hash = request
                .info_hash
                .as_deref()
                .map(crate::preflight::normalize_hash)
                .filter(|h| velvet_plugins::is_valid_info_hash(h))
                .ok_or_else(|| {
                    api_error(
                        StatusCode::BAD_REQUEST,
                        "playback_id or a 40-hex info_hash is required",
                    )
                })?;
            let device_id = requesting_device(
                access.as_ref().map(|Extension(a)| a),
                request.device_id.as_deref(),
            )
            .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "device_id is required"))?;
            let profile = state
                .db
                .get_device(&device_id)
                .await
                .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?
                .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "device is not registered"))?;
            let kind = kind_for_media(request.media_id.as_deref(), request.season, request.episode);
            let key =
                crate::preflight::file_key(kind, request.file_idx, request.season, request.episode);
            (hash, key, profile.model, None)
        }
    };
    if kind != velvet_db::PlaybackOutcomeKind::Ok {
        if let Some(lease_id) = request.lease_id {
            state
                .preflight
                .debrid_routes
                .release_for(lease_id, caller_owner);
            state.release_addon_play(lease_id, caller_owner);
        }
        if let Some(id) = attempt_id {
            state
                .preflight
                .debrid_routes
                .release_failed_attempt_for(id, caller_owner);
            state.addon_media.release_playback(id, caller_owner);
        }
    }
    if kind == velvet_db::PlaybackOutcomeKind::NetworkError
        && let Some(id) = attempt_id
    {
        state.preflight.playback_probe_signal(id, true);
    }
    if !matches!(viewer, Ok(crate::playhead::ReportViewer::Save(_)))
        && let Some(id) = attempt_id
    {
        state.preflight.release_attempt(id);
    }
    let viewer = match viewer? {
        crate::playhead::ReportViewer::Save(id) => id,
        crate::playhead::ReportViewer::Ignore(reason) => {
            return Ok(Json(
                json!({ "ok": true, "recorded": false, "reason": reason }),
            ));
        }
    };
    if kind == velvet_db::PlaybackOutcomeKind::NetworkError && state.wan.is_offline() {
        return Ok(Json(json!({
            "ok": true,
            "recorded": false,
            "reason": "wan_offline",
        })));
    }
    if kind == velvet_db::PlaybackOutcomeKind::DecoderError
        && let Some(key) = adapter.as_ref()
    {
        state.adapters.byte_truth.invalidate_variant(key);
    }
    let measurement = season_play::measurement(&request);
    let report = velvet_db::OutcomeReport {
        info_hash,
        file_idx,
        device_model,
        kind,
        ttff_ms: request.ttff_ms.map(|ms| ms.min(600_000) as i64),
        // Frame drops describe a clean play; a failed one says nothing about them.
        drops_per_min: request
            .drops_per_min
            .filter(|_| kind == velvet_db::PlaybackOutcomeKind::Ok),
        error_code: request
            .error_code
            .map(|code| code.chars().take(64).collect()),
        at: chrono::Utc::now(),
    };
    // The write runs on its own task: a client that disconnects mid-write
    // never loses the report, and a failed write frees the attempt for retry.
    let write_state = state.clone();
    let attempt = attempt_id.map(str::to_owned);
    let written = tokio::spawn(velvet_db::viewer::scope(viewer, async move {
        let write = write_state
            .prefetch
            .begin_info_hash_write(&report.info_hash);
        let result = write_state.record_playback_outcome(&report).await;
        drop(write);
        if result.is_ok()
            && let Some(id) = attempt.as_deref()
        {
            write_state
                .seasons
                .recorded(&write_state, id, &report, measurement)
                .await;
        }
        if result.is_err()
            && let Some(id) = attempt.as_deref()
        {
            write_state.preflight.release_attempt(id);
        }
        result
    }))
    .await
    .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    let row = written.map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    Ok(Json(json!({
        "ok": true,
        "recorded": true,
        "plays_ok": row.plays_ok,
        "decoder_fails": row.decoder_fails,
    })))
}

#[cfg(test)]
pub(crate) async fn test_playback_outcome(
    state: &Arc<BrainState>,
    body: serde_json::Value,
) -> serde_json::Value {
    playback_outcome(
        State(state.clone()),
        None,
        None,
        HeaderMap::new(),
        Json(serde_json::from_value(body).unwrap()),
    )
    .await
    .unwrap_or_else(|err| panic!("outcome rejected: {}", err.1.error))
    .0
}

#[derive(Debug, Deserialize)]
struct TrailerStreamQuery {
    #[serde(default)]
    t: Option<String>,
}

/// Trailer JSON. With `[trailer] proxy = true`, the returned `stream_url` is a
/// Brain-local URL (capability-signed) that pipes the video through
/// [`crate::trailer_proxy::stream`]; otherwise it is YouTube's direct URL.
async fn trailer(
    State(state): State<Arc<BrainState>>,
    AxumPath((kind, tmdb_id)): AxumPath<(String, u64)>,
    headers: HeaderMap,
) -> Result<Json<TrailerResponse>, ApiError> {
    let media_kind = MediaKind::parse(&kind).ok_or_else(|| {
        api_error(
            StatusCode::BAD_REQUEST,
            format!("unknown media kind {kind}"),
        )
    })?;
    state
        .check_media(&format!("{}:{tmdb_id}", media_kind.as_str()))
        .await?;
    let mut response = crate::trailer::resolve_trailer(&state, media_kind, tmdb_id)
        .await
        .map_err(|err| api_error(StatusCode::BAD_GATEWAY, err))?;
    if state.config.trailer_proxy
        && response.stream_url.is_some()
        && let Some(host) = proxy_host(&state, &headers)
    {
        let token = crate::trailer::mint_proxy_token(&state, media_kind, tmdb_id);
        response.stream_url = Some(format!(
            "http://{host}/api/v1/trailer/{}/{tmdb_id}/stream?t={token}",
            media_kind.as_str()
        ));
    }
    Ok(Json(response))
}

/// Host the player reached this Brain at (its `Host` header), so the proxy URL
/// is reachable from that player; falls back to a configured LAN URL.
fn proxy_host(state: &BrainState, headers: &HeaderMap) -> Option<String> {
    if let Some(host) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .filter(|h| !h.trim().is_empty())
    {
        return Some(host.trim().to_string());
    }
    state
        .config
        .lan_url
        .as_deref()
        .and_then(|u| u.split_once("://").map(|(_, rest)| rest.to_string()))
        .filter(|h| !h.is_empty())
}

async fn trailer_stream(
    State(state): State<Arc<BrainState>>,
    AxumPath((kind, tmdb_id)): AxumPath<(String, u64)>,
    Query(query): Query<TrailerStreamQuery>,
    headers: HeaderMap,
    method: Method,
) -> Response {
    let Some(media_kind) = MediaKind::parse(&kind) else {
        return api_error(
            StatusCode::BAD_REQUEST,
            format!("unknown media kind {kind}"),
        )
        .into_response();
    };
    if let Err(err) = state
        .check_media(&format!("{}:{tmdb_id}", media_kind.as_str()))
        .await
    {
        return err.into_response();
    }
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok());
    crate::trailer_proxy::stream(
        &state,
        media_kind,
        tmdb_id,
        query.t.as_deref(),
        range,
        method == Method::HEAD,
    )
    .await
}

/// Largest progress batch accepted in a single HTTP request.
const MAX_PROGRESS_BATCH: usize = 5_000;

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ProgressBatchRequest {
    List(Vec<WatchProgress>),
    Wrapped { items: Vec<WatchProgress> },
}

async fn progress_batch(
    State(state): State<Arc<BrainState>>,
    Json(payload): Json<ProgressBatchRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut items = match payload {
        ProgressBatchRequest::List(items) | ProgressBatchRequest::Wrapped { items } => items,
    };
    if items.len() > MAX_PROGRESS_BATCH {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("progress batch exceeds {MAX_PROGRESS_BATCH} items"),
        ));
    }
    for (idx, item) in items.iter_mut().enumerate() {
        item.media_id = item.media_id.trim().to_string();
        crate::local::canonical_id(&mut item.media_id);
        if item.media_id.is_empty() {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("progress item at index {idx} has empty media_id"),
            ));
        }
        if let Some(id) = crate::imdb::known_media_id(&state, &item.media_id).await {
            item.media_id = id;
        }
        item.percent = item.percent.clamp(0.0, 100.0);
        if item.percent >= 95.0 {
            item.watched = true;
        }
    }
    let received = items.len();
    // A batch (history import) never overwrites a unit whose fenced receipt is newer:
    // the database checks that inside the batch's own write transaction.
    let upserted = state
        .db
        .upsert_watch_progress_batch(&items)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    if upserted > 0 && state.has_secret("tmdb") {
        let hydrate_state = state.clone();
        tokio::spawn(velvet_db::viewer::scope(
            velvet_db::viewer::current(),
            async move {
                crate::series::refresh_up_next_index(&hydrate_state).await;
                hydrate_state.hydrate_continue_watching_metadata().await;
                hydrate_state.hydrate_history_metadata().await;
            },
        ));
    }
    Ok(Json(json!({
        "ok": true,
        "received": received,
        "upserted": upserted,
    })))
}

async fn history_remove(
    State(state): State<Arc<BrainState>>,
    Json(request): Json<HistoryRemoveRequest>,
) -> Result<Json<HistoryRemoveResponse>, ApiError> {
    let media_id = request.media_id.trim();
    if media_id.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "media_id must not be empty",
        ));
    }
    state
        .remove_history(media_id)
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
}

async fn mark_watched(
    State(state): State<Arc<BrainState>>,
    Json(request): Json<velvet_proto::MarkWatchedRequest>,
) -> Result<Json<velvet_proto::MarkWatchedResponse>, ApiError> {
    use crate::watched::WatchedError;
    crate::watched::mark(&state, request)
        .await
        .map(Json)
        .map_err(|err| match err {
            WatchedError::BadRequest(message) => api_error(StatusCode::BAD_REQUEST, message),
            WatchedError::NotFound(message) => api_error(StatusCode::NOT_FOUND, message),
            WatchedError::Upstream(message) => api_error(StatusCode::BAD_GATEWAY, message),
            WatchedError::Internal(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err),
        })
}

#[derive(Debug, Deserialize)]
struct SavedListParams {
    section: Option<String>,
    page: Option<u32>,
}

async fn list_saved(
    State(state): State<Arc<BrainState>>,
    Query(params): Query<SavedListParams>,
) -> Result<Json<velvet_proto::FeedPageResponse>, ApiError> {
    let section = params.section.as_deref().unwrap_or("all");
    let page = params.page.unwrap_or(1);
    let feed = match section {
        "all" => "saved_all",
        "movies" => "saved_movies",
        "tv" => "saved_tv",
        "anime" => "saved_anime",
        "wrestling" => {
            if !state.wrestling_enabled() {
                return Err(api_error(
                    StatusCode::NOT_FOUND,
                    "wrestling section is disabled",
                ));
            }
            "saved_wrestling"
        }
        _ => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "section must be all, movies, tv, anime, or wrestling",
            ));
        }
    };
    let mut result = if feed == "saved_wrestling" {
        crate::saved::fetch_saved_wrestling_feed_page(&state, page).await
    } else {
        crate::saved::fetch_saved_feed_page(&state, feed, section, page).await
    }
    .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    let profile = state.content_profile().await?;
    state
        .filter_cards(&profile, vec![&mut result.items])
        .await?;
    state.overlay_local_nfo(&profile, &mut result.items).await;
    Ok(Json(result))
}

async fn set_saved(
    State(state): State<Arc<BrainState>>,
    Json(request): Json<velvet_proto::SetSavedRequest>,
) -> Result<Json<velvet_proto::SetSavedResponse>, ApiError> {
    use crate::saved::SavedError;
    state.check_media(&request.media_id).await?;
    crate::saved::set_saved(&state, request)
        .await
        .map(Json)
        .map_err(|err| match err {
            SavedError::BadRequest(message) => api_error(StatusCode::BAD_REQUEST, message),
            SavedError::Internal(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err),
        })
}

async fn history_restore(
    State(state): State<Arc<BrainState>>,
    Json(request): Json<HistoryRestoreRequest>,
) -> Result<Json<HistoryRestoreResponse>, ApiError> {
    let removal_id = request.removal_id.trim();
    if removal_id.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "removal_id must not be empty",
        ));
    }
    match state
        .restore_history(removal_id)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?
    {
        Some(response) => Ok(Json(response)),
        None => Err(api_error(
            StatusCode::NOT_FOUND,
            "history removal not found",
        )),
    }
}

async fn register_device(
    State(state): State<Arc<BrainState>>,
    Extension(access): Extension<ClientAccess>,
    Json(profile): Json<DeviceProfile>,
) -> Result<Json<EffectiveDeviceProfile>, ApiError> {
    if !crate::remote::valid_device_profile(&profile) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "device ID, name, and model must contain 1 to 128 bytes without control characters",
        ));
    }
    // Complete the in-memory registration if the request ends during the DB write.
    let outcome = tokio::spawn(async move { state.register_device(profile, None, &access).await })
        .await
        .map_err(anyhow::Error::from)
        .and_then(std::convert::identity)
        .map_err(|_| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not register device",
            )
        })?;
    match outcome {
        DeviceRegistration::Registered(profile) => Ok(Json(profile)),
        DeviceRegistration::NotOwner => Err(api_error(
            StatusCode::FORBIDDEN,
            "TV enrollment does not match device_id",
        )),
        DeviceRegistration::Unavailable => Err(api_error(
            StatusCode::CONFLICT,
            "the device cannot be registered",
        )),
    }
}

async fn artwork(
    State(state): State<Arc<BrainState>>,
    AxumPath((variant, filename)): AxumPath<(String, String)>,
    RawQuery(raw_query): RawQuery,
) -> Result<Response, ApiError> {
    let variant = ArtworkVariant::parse(&variant)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "unknown artwork variant"))?;
    let hash = ensure_valid_hash_filename(&filename)
        .map_err(|err| api_error(StatusCode::BAD_REQUEST, err))?;
    let path = artwork_cache_path(&state.config.data_dir, variant, hash);
    let want_etc2 = raw_query.as_deref() == Some("fmt=etc2") && variant.is_opaque();
    let etc2_path = want_etc2.then(|| etc2_cache_path(&path));

    if let Some(ref etc2_path) = etc2_path
        && let Ok(etc2_bytes) = tokio::fs::read(etc2_path).await
        && parse_container_header(&etc2_bytes).is_some()
    {
        touch_artwork_lru(etc2_path.clone());
        touch_artwork_lru(path.clone());
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, ETC2_CONTENT_TYPE)
            .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
            .body(Body::from(etc2_bytes))
            .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err));
    }

    // Read first (one async open), sniff in memory: no blocking stat/probe.
    let mut bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => {
            touch_artwork_lru(path.clone());
            bytes
        }
        Err(_) => {
            // Not on disk: never trust a stale verified-memo entry again, and
            // fetch deferred/evicted artwork through via detached single-flight.
            velvet_artwork::forget_cached(&path);
            let outcome = state.fetch_pending_artwork(variant, hash).await;
            match tokio::fs::read(&path).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    return match outcome {
                        crate::ArtworkFetchOutcome::Transient => Response::builder()
                            .status(StatusCode::SERVICE_UNAVAILABLE)
                            .header(header::RETRY_AFTER, "3")
                            .header(header::CACHE_CONTROL, "no-store")
                            .body(Body::from("artwork warming; retry shortly"))
                            .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err)),
                        crate::ArtworkFetchOutcome::Missing | crate::ArtworkFetchOutcome::Ready => {
                            Response::builder()
                                .status(StatusCode::NOT_FOUND)
                                .header(header::CACHE_CONTROL, "no-store")
                                .body(Body::from("artwork not found"))
                                .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
                        }
                    };
                }
            }
        }
    };
    if is_legacy_bytes(&bytes, variant) {
        // Pre-JPEG lossless opaque file: transcode once in place (same URL).
        let legacy = path.clone();
        bytes = tokio::task::spawn_blocking(move || {
            match upgrade_legacy_bytes(&legacy, variant, &bytes) {
                Ok(Some((_, jpeg))) => jpeg,
                _ => bytes,
            }
        })
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    }

    if let Some(etc2_path) = etc2_path {
        if let Some((etc2_bytes, published)) =
            etc2_container(&state, &path, &etc2_path, variant, &bytes).await
        {
            let cache_control = if published {
                "public, max-age=31536000, immutable"
            } else {
                "no-store"
            };
            return Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, ETC2_CONTENT_TYPE)
                .header(header::CACHE_CONTROL, cache_control)
                .body(Body::from(etc2_bytes))
                .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err));
        }
        // Transient ETC2 encode failure: fall back to JPEG without pinning it
        // under the `?fmt=etc2` URL for a year.
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, sniff_content_type(&bytes))
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(bytes))
            .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err));
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, sniff_content_type(&bytes))
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(Body::from(bytes))
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
}

/// Fire-and-forget LRU mtime refresh for a served artwork file (only writes
/// metadata when the file's mtime is older than 24 h).
fn touch_artwork_lru(path: std::path::PathBuf) {
    tokio::task::spawn_blocking(move || {
        velvet_artwork::touch_if_stale(&path, crate::ARTWORK_TOUCH_STALE_AFTER);
    });
}

/// Lazily transcode cached artwork (`source`, the bytes at `path`) to a `VET2`
/// container: one encode per artwork however many requests ask for it, and a
/// bounded number of encodes at once.
///
/// Returns the container and whether it is the published `.etc2` sibling, so
/// may be cached for good. `None` if it could not be encoded.
async fn etc2_container(
    state: &BrainState,
    path: &std::path::Path,
    etc2_path: &std::path::Path,
    variant: ArtworkVariant,
    source: &[u8],
) -> Option<(Vec<u8>, bool)> {
    let published = || async {
        let bytes = tokio::fs::read(etc2_path).await.ok()?;
        parse_container_header(&bytes)
            .is_some()
            .then_some((bytes, true))
    };
    let key = format!("etc2:{}", etc2_path.display());
    let flight = loop {
        match enter_single_flight(state, &key) {
            SingleFlight::Leader(flight) => break flight,
            SingleFlight::Follower(landed) => {
                landed.await;
                // The leader publishes before it lands. If it could not (its
                // request was cancelled in the queue, the source was replaced,
                // the encode failed), go round again and lead.
                if let Some(hit) = published().await {
                    return Some(hit);
                }
            }
        }
    };
    let permit = state.etc2_semaphore.clone().acquire_owned().await.ok()?;
    // An earlier flight may have landed after this request first looked.
    if let Some(hit) = published().await {
        return Some(hit);
    }
    let (source, path) = (source.to_vec(), path.to_path_buf());
    #[cfg(test)]
    let encodes = state.etc2_encodes.clone();
    tokio::task::spawn_blocking(move || {
        // The job owns the permit and the flight: cancelling the request
        // neither frees a slot mid-encode nor wakes followers before the
        // sibling is published.
        let (_permit, _flight) = (permit, flight);
        #[cfg(test)]
        encodes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let container = container_from_artwork_bytes(&source, variant).ok()?;
        let published =
            publish_etc2_sibling_if_unchanged(&path, &source, &container).unwrap_or(false);
        Some((container, published))
    })
    .await
    .ok()
    .flatten()
}

#[derive(Deserialize)]
struct WsQuery {
    ticket: Option<String>,
    token: Option<String>,
}

async fn remote_ws(
    State(state): State<Arc<BrainState>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Query(query): Query<WsQuery>,
    ws: WsUpgrade,
) -> Response {
    let Ok(request_origin) = single_origin_header(&headers) else {
        tracing::warn!("rejected WebSocket upgrade with invalid or duplicate Origin header");
        return api_error(StatusCode::FORBIDDEN, "untrusted WebSocket origin").into_response();
    };
    // Native TV and CLI clients send no `Origin`.
    if !request_origin
        .as_deref()
        .is_none_or(|origin| tv_api_origin_allowed(&state, origin, &headers))
    {
        tracing::warn!(
            origin = %request_origin.as_deref().unwrap_or("<missing>"),
            "rejected WebSocket upgrade with untrusted Origin header"
        );
        return api_error(StatusCode::FORBIDDEN, "untrusted WebSocket origin").into_response();
    }
    if state.hub.connection_count() >= crate::remote::MAX_CONNECTIONS {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many remote connections",
        )
        .into_response();
    }
    let access = match (query.ticket, headers.contains_key(header::AUTHORIZATION)) {
        (Some(ticket), false) if query.token.is_none() => {
            match state
                .ws_tickets
                .consume(&ticket, request_origin.as_deref(), Instant::now())
            {
                Some(consumed)
                    if state.enrolled_role_for_hash(&consumed.token_hash).await
                        == Some(consumed.role.clone()) =>
                {
                    Some(ClientAccess::Enrolled(consumed.role))
                }
                _ => None,
            }
        }
        (None, true) if query.token.is_none() => match bearer_role(&state, &headers).await {
            Some(role @ EnrolledRole::Tv(_)) => Some(ClientAccess::Enrolled(role)),
            _ => None,
        },
        (None, false) if query.token.is_none() && !state.config.require_auth => {
            Some(ClientAccess::OpenLan)
        }
        _ => None,
    };
    let Some(access) = access else {
        return api_error(
            StatusCode::UNAUTHORIZED,
            "missing or invalid WebSocket credential",
        )
        .into_response();
    };
    let lan_peer = peer_ip(connect.as_ref()).filter(|_| matches!(access, ClientAccess::OpenLan));
    ws.max_message_size(64 * 1024)
        .on_upgrade(move |socket| remote_socket(socket, state, access, lan_peer))
}

async fn remote_socket(
    socket: WebSocket,
    state: Arc<BrainState>,
    access: ClientAccess,
    lan_peer: Option<IpAddr>,
) {
    let Some((connection_id, mut outgoing, ctl)) = state.hub.connect_socket() else {
        return;
    };
    let mut ws_sever = state.hub.sever_rx();
    let run = async {
        // A (re)connecting Phone Remote syncs household Lights out right away;
        // device-bound TVs receive it when they register their device.
        if !matches!(access, ClientAccess::Enrolled(EnrolledRole::Tv(_))) {
            match crate::household::load(&state).await {
                Ok(prefs) => state.hub.send_household_prefs(connection_id, &prefs),
                Err(err) => {
                    tracing::debug!(error = %err, "household prefs unavailable for a new remote client")
                }
            }
            if let Ok(prefs) = crate::wrestling::load(&state).await {
                state.hub.send_wrestling_prefs(connection_id, &prefs);
            }
            if let Ok(prefs) = crate::reception::load_prefs(&state).await {
                state.hub.send_reception_prefs(connection_id, &prefs);
            }
        }
        let (mut sender, mut receiver) = socket.split();

        let writer_ctl = Arc::clone(&ctl);
        let writer = async move {
            let mut end_rx = writer_ctl.subscribe_end();
            let mut keepalive = tokio::time::interval_at(
                tokio::time::Instant::now() + WS_PING_INTERVAL,
                WS_PING_INTERVAL,
            );
            keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let outbound = tokio::select! {
                    biased;
                    _ = end_rx.wait_for(|e| e.is_some()) => break,
                    _ = writer_ctl.notified_probe() => {
                        Message::Ping(Bytes::from_static(b"velvet-probe"))
                    }
                    next = outgoing.recv() => match next {
                        Some(text) => Message::Text(text.into()),
                        None => {
                            writer_ctl.request_end(crate::remote::WsEnd::WriterGone);
                            break;
                        }
                    },
                    _ = keepalive.tick() => Message::Ping(Bytes::new()),
                };
                tokio::select! {
                    biased;
                    _ = end_rx.wait_for(|e| e.is_some()) => break,
                    res = sender.send(outbound) => if res.is_err() {
                        writer_ctl.request_end(crate::remote::WsEnd::WriterGone);
                        break;
                    }
                }
            }
            if let Some((code, reason)) = writer_ctl
                .end_reason()
                .and_then(crate::remote::WsEnd::close_frame_parts)
            {
                let frame = CloseFrame {
                    code,
                    reason: Utf8Bytes::from_static(reason),
                };
                let _ = tokio::time::timeout(
                    WS_CLOSE_FLUSH_TIMEOUT,
                    sender.send(Message::Close(Some(frame))),
                )
                .await;
            }
        };

        let reader_ctl = Arc::clone(&ctl);
        let reader_state = Arc::clone(&state);
        let reader_access = access.clone();
        let reader = async move {
            let mut end_rx = reader_ctl.subscribe_end();
            let mut last_inbound = tokio::time::Instant::now();
            loop {
                let deadline = last_inbound + WS_IDLE_TIMEOUT;
                let frame = tokio::select! {
                    biased;
                    _ = end_rx.wait_for(|e| e.is_some()) => break,
                    res = tokio::time::timeout_at(deadline, receiver.next()) => match res {
                        Ok(Some(Ok(msg))) => msg,
                        Ok(Some(Err(_))) | Ok(None) => {
                            reader_ctl.request_end(crate::remote::WsEnd::PeerClosed);
                            break;
                        }
                        Err(_) => {
                            tracing::debug!(%connection_id, "closing silent remote WebSocket");
                            reader_ctl.request_end(crate::remote::WsEnd::Silent);
                            break;
                        }
                    },
                };
                last_inbound = tokio::time::Instant::now();
                reader_ctl.note_inbound();
                match frame {
                    Message::Text(text) => {
                        match serde_json::from_str::<RemoteEvent>(&text) {
                            Ok(RemoteEvent::RegisterDevice { profile }) => {
                                let outcome = match reader_state
                                    .register_device(
                                        profile.clone(),
                                        Some(connection_id),
                                        &reader_access,
                                    )
                                    .await
                                {
                                    Ok(DeviceRegistration::Unavailable)
                                        if matches!(reader_access, ClientAccess::OpenLan) =>
                                    {
                                        // Open-LAN collision: challenge the incumbent outside
                                        // pairing/update locks so a live TV keeps ownership
                                        // while a half-open ghost is replaced cleanly.
                                        if let Some((owner_id, _)) =
                                            reader_state.hub.device_owner(&profile.device_id)
                                            && owner_id != connection_id
                                            && reader_state
                                                .hub
                                                .probe_owner_silent(
                                                    &profile.device_id,
                                                    owner_id,
                                                    WS_OWNER_PROBE_TIMEOUT,
                                                )
                                                .await
                                        {
                                            reader_state
                                                .register_device_with_mode(
                                                    profile,
                                                    Some(connection_id),
                                                    &reader_access,
                                                    crate::remote::DeviceReplaceMode::ReplaceOwner(
                                                        owner_id,
                                                    ),
                                                )
                                                .await
                                        } else {
                                            Ok(DeviceRegistration::Unavailable)
                                        }
                                    }
                                    other => other,
                                };
                                match outcome {
                                    Ok(DeviceRegistration::Registered(_)) => {}
                                    Ok(DeviceRegistration::Unavailable) => {
                                        tracing::warn!(
                                            %connection_id,
                                            "rejecting WebSocket device registration (unavailable)"
                                        );
                                        reader_ctl.request_end(crate::remote::WsEnd::Unavailable);
                                        break;
                                    }
                                    Ok(DeviceRegistration::NotOwner) => {
                                        // Phone remotes remain usable for routing commands;
                                        // only TV or Open-LAN impersonation closes with 1008.
                                        if !matches!(
                                            reader_access,
                                            ClientAccess::Enrolled(EnrolledRole::Remote)
                                        ) {
                                            tracing::warn!(
                                                %connection_id,
                                                "rejecting unauthorized WebSocket device registration"
                                            );
                                            reader_ctl.request_end(crate::remote::WsEnd::NotOwner);
                                            break;
                                        }
                                    }
                                    Err(err) => {
                                        tracing::warn!(error = %err, "could not register WebSocket device");
                                        reader_ctl.request_end(crate::remote::WsEnd::Unavailable);
                                        break;
                                    }
                                }
                            }
                            // The hub accepts state only from the connection that registered the ID.
                            Ok(
                                event @ (RemoteEvent::DeviceState { .. }
                                | RemoteEvent::DeviceList { .. }
                                | RemoteEvent::PlaybackFailed { .. }),
                            ) => {
                                reader_state
                                    .handle_remote_event(connection_id, event, lan_peer)
                                    .await;
                            }
                            // Device-bound TV bearers may not drive other devices.
                            Ok(event)
                                if !matches!(
                                    reader_access,
                                    ClientAccess::Enrolled(EnrolledRole::Tv(_))
                                ) =>
                            {
                                reader_state
                                    .handle_remote_event(connection_id, event, lan_peer)
                                    .await;
                            }
                            _ => {}
                        }
                    }
                    Message::Close(_) => {
                        reader_ctl.request_end(crate::remote::WsEnd::PeerClosed);
                        break;
                    }
                    _ => {}
                }
            }
        };

        tokio::join!(writer, reader);
    };

    tokio::select! {
        _ = ws_sever.wait_for(|&cut| cut) => {}
        _ = run => {}
    }
    state.hub.disconnect(connection_id);
}

async fn remote_index(State(state): State<Arc<BrainState>>, headers: HeaderMap) -> Response {
    serve_remote_file(&state, "index.html", &headers).await
}

async fn remote_static(
    State(state): State<Arc<BrainState>>,
    AxumPath(path): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    serve_remote_file(&state, &path, &headers).await
}

/// A `/remote` file held in memory with its validator.
pub(crate) struct StaticAsset {
    payload: Payload,
    etag: HeaderValue,
    content_type: &'static str,
    /// Canonical on-disk target (inside the web-remote root); `None` for the
    /// copy embedded in the binary.
    target: Option<std::path::PathBuf>,
    modified: Option<std::time::SystemTime>,
    len: u64,
    /// Fonts and icons are content-stable: served `immutable` without
    /// re-checking the file.
    immutable: bool,
}

/// Bound for the in-memory remote asset cache (the shell is ~20 files).
const REMOTE_ASSET_CAPACITY: usize = 256;

fn is_immutable_remote_path(relative: &str) -> bool {
    relative.starts_with("fonts/") || relative.starts_with("icons/")
}

/// Missing subresources (fonts, icons, scripts, images...) get a real 404;
/// only page-like paths fall back to the branded HTML page.
fn is_static_asset_path(relative: &str) -> bool {
    is_immutable_remote_path(relative)
        || std::path::Path::new(relative)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| !ext.eq_ignore_ascii_case("html"))
}

fn remote_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "not found",
    )
        .into_response()
}

fn etag_matches(headers: &HeaderMap, etag: &HeaderValue) -> bool {
    let Some(raw) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let etag = etag.to_str().unwrap_or_default();
    raw.split(',').map(str::trim).any(|candidate| {
        candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
    })
}

fn asset_response(asset: &StaticAsset, headers: &HeaderMap) -> Response {
    if asset.content_type.starts_with("text/html") {
        // The shell is opened from setup links: never store it or leak its
        // URL through Referer (`remote_shell_headers`).
        return remote_shell_headers(asset.payload.response(headers, asset.content_type));
    }
    let cache_control = if asset.immutable {
        "public, max-age=31536000, immutable"
    } else {
        "public, no-cache"
    };
    let mut response = if etag_matches(headers, &asset.etag) {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        asset.payload.vary(&mut response);
        response
    } else {
        asset.payload.response(headers, asset.content_type)
    };
    response
        .headers_mut()
        .insert(header::ETAG, asset.etag.clone());
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    response
}

async fn serve_remote_file(state: &BrainState, path: &str, headers: &HeaderMap) -> Response {
    if !state.config.enable_web_remote {
        return remote_fallback("The web remote is disabled in velvet.toml.");
    }
    let relative = if path.is_empty() { "index.html" } else { path };
    let mut safe = std::path::PathBuf::new();
    for component in std::path::Path::new(relative).components() {
        match component {
            PathComponent::Normal(part) => safe.push(part),
            PathComponent::CurDir => {}
            _ => return remote_fallback("The requested remote asset is not available."),
        }
    }
    let key = safe
        .iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    let cached = state
        .remote_assets
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned();
    if let Some(asset) = cached {
        match &asset.target {
            // Fonts and icons are content-stable: no re-check.
            Some(_) if asset.immutable => return asset_response(&asset, headers),
            // Mutable shell files: one stat to notice edits/redeploys.
            Some(target) => {
                if let Ok(meta) = tokio::fs::metadata(target).await
                    && meta.len() == asset.len
                    && meta.modified().ok() == asset.modified
                {
                    return asset_response(&asset, headers);
                }
            }
            // Embedded assets stay valid until an on-disk remote is installed.
            None if state.remote_root().is_none() => return asset_response(&asset, headers),
            None => {}
        }
    }
    let asset = match read_remote_disk_asset(state, &safe, &key).await {
        Some(asset) => asset,
        None => match crate::embed::asset(&key) {
            Some(embedded) => StaticAsset {
                content_type: content_type_for(&safe),
                len: embedded.raw.len() as u64,
                modified: None,
                etag: content_etag(embedded.raw),
                payload: Payload {
                    raw: Bytes::from_static(embedded.raw),
                    gzip: embedded.gzip.map(Bytes::from_static),
                },
                target: None,
                immutable: is_immutable_remote_path(&key),
            },
            None if is_static_asset_path(&key) => return remote_not_found(),
            None => {
                return (
                    StatusCode::NOT_FOUND,
                    remote_fallback("The requested remote asset is not available."),
                )
                    .into_response();
            }
        },
    };
    let asset = Arc::new(asset);
    {
        let mut assets = state
            .remote_assets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if assets.len() >= REMOTE_ASSET_CAPACITY && !assets.contains_key(&key) {
            assets.clear();
        }
        assets.insert(key, asset.clone());
    }
    asset_response(&asset, headers)
}

fn content_etag(bytes: &[u8]) -> HeaderValue {
    HeaderValue::from_str(&format!("\"{}\"", &velvet_artwork::sha256_hex(bytes)[..32]))
        .unwrap_or_else(|_| HeaderValue::from_static("\"0\""))
}

/// Read `safe` from the configured web-remote root, resolving symlinks and
/// requiring the real target to be an allowlisted static web asset under the
/// remote root and strictly outside `data_dir`.
async fn read_remote_disk_asset(
    state: &BrainState,
    safe: &std::path::Path,
    key: &str,
) -> Option<StaticAsset> {
    allowed_remote_content_type(safe)?;
    let root = state.remote_root()?;
    let data_dir = tokio::fs::canonicalize(&state.config.data_dir).await.ok()?;
    let file = tokio::fs::canonicalize(root.join(safe)).await.ok()?;
    let rel = file.strip_prefix(&root).ok()?;
    if file.starts_with(&data_dir) {
        return None;
    }
    let content_type = allowed_remote_content_type(rel)?;
    let (bytes, meta) = match tokio::join!(tokio::fs::read(&file), tokio::fs::metadata(&file)) {
        (Ok(bytes), Ok(meta)) if meta.is_file() => (bytes, meta),
        (Err(err), _) | (_, Err(err)) => {
            tracing::warn!(path = %file.display(), error = %err, "failed to read web-remote asset");
            return None;
        }
        _ => return None,
    };
    Some(StaticAsset {
        content_type,
        len: meta.len(),
        modified: meta.modified().ok(),
        etag: content_etag(&bytes),
        payload: Payload::new(
            Bytes::from(bytes),
            content_type.starts_with("text/")
                || matches!(
                    content_type,
                    "application/json" | "application/manifest+json" | "image/svg+xml"
                ),
        ),
        target: Some(file),
        immutable: is_immutable_remote_path(key),
    })
}

fn remote_shell_headers(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn remote_fallback(message: &str) -> Response {
    remote_shell_headers(Html(format!(
        r##"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="theme-color" content="#0A0908"><title>Velvet Remote</title><link rel="icon" type="image/svg+xml" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Cdefs%3E%3ClinearGradient id='fbg' x1='0%25' y1='0%25' x2='100%25' y2='100%25'%3E%3Cstop offset='0%25' stop-color='%237A1E2E'/%3E%3Cstop offset='52%25' stop-color='%235C1420'/%3E%3Cstop offset='100%25' stop-color='%23350A12'/%3E%3C/linearGradient%3E%3C/defs%3E%3Crect width='32' height='32' rx='7' fill='url(%23fbg)'/%3E%3Cg transform='translate(5.2,5.2) scale(0.216)'%3E%3Cpath d='M18.75 6.25 H81.25 A12.5 12.5 0 0 1 93.75 18.75 V81.25 A12.5 12.5 0 0 1 81.25 93.75 H60.5 L50 77.5 L39.5 93.75 H18.75 A12.5 12.5 0 0 1 6.25 81.25 V18.75 A12.5 12.5 0 0 1 18.75 6.25 Z' fill='%23F5EFEA'/%3E%3C/g%3E%3C/svg%3E"><style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#0A0908;background-image:radial-gradient(120% 45% at 50% -10%,rgba(122,30,46,0.22),transparent 68%);color:#F2EFEA;font:16px/1.5 "Plus Jakarta Sans","Noto Sans",system-ui,sans-serif}}main{{max-width:34rem;margin:1.5rem;padding:2rem;border:1px solid rgba(242,239,234,0.14);border-radius:1.25rem;background:#131110}}.eyebrow{{margin:0 0 .55rem;color:#DEC6CA;font-size:.75rem;font-weight:600;letter-spacing:.12em;text-transform:uppercase}}.wordmark-svg{{height:28px;width:auto;display:block;margin:0 0 .9rem;color:#F5EFEA}}p{{margin:0;color:#B8B1A7;line-height:1.55}}</style></head><body><main><div class="eyebrow">Companion Remote</div><svg class="wordmark-svg" viewBox="0 0 414 128" role="img" aria-label="Velvet"><g transform="translate(14,14)"><path d="M18.75 6.25 H81.25 A12.5 12.5 0 0 1 93.75 18.75 V81.25 A12.5 12.5 0 0 1 81.25 93.75 H60.5 L50 77.5 L39.5 93.75 H18.75 A12.5 12.5 0 0 1 6.25 81.25 V18.75 A12.5 12.5 0 0 1 18.75 6.25 Z" fill="#5C1420" stroke="#C45C6C" stroke-opacity="0.36" stroke-width="2.2"/><path d="M18.75 6.25 H81.25 A12.5 12.5 0 0 1 90.09 9.91 L9.91 90.09 A12.5 12.5 0 0 1 6.25 81.25 V18.75 A12.5 12.5 0 0 1 18.75 6.25 Z" fill="#8C2638"/><path d="M6.25 81.25 V18.75 A12.5 12.5 0 0 1 18.75 6.25 H81.25" fill="none" stroke="#E9DABB" stroke-opacity="0.50" stroke-width="3" stroke-linecap="round"/></g><g transform="translate(128,96)"><path d="M30.32 0.79 L25.65 0.79 Q23.64 0.79 22.29 -0.40 Q20.93 -1.59 19.93 -3.98 L6.25 -37.63 Q5.62 -39.27 5.04 -40.28 Q4.45 -41.29 3.55 -41.71 L2.12 -42.24 Q1.01 -42.93 0.50 -43.62 Q0.00 -44.31 0.00 -45.42 Q0.00 -46.91 0.93 -47.73 Q1.85 -48.55 3.45 -48.55 L24.59 -48.55 Q27.82 -48.55 27.82 -45.42 Q27.82 -44.25 27.11 -43.54 Q26.39 -42.82 25.17 -42.19 L23.64 -41.66 Q21.94 -41.02 21.65 -39.59 Q21.36 -38.16 22.31 -35.62 L33.71 -5.62 L30.26 -5.30 L41.87 -35.72 Q42.77 -38.05 42.35 -39.54 Q41.92 -41.02 40.28 -41.66 L38.58 -42.19 Q37.36 -42.82 36.76 -43.51 Q36.15 -44.20 36.15 -45.42 Q36.15 -46.91 37.07 -47.73 Q38.00 -48.55 39.64 -48.55 L53.00 -48.55 Q54.64 -48.55 55.57 -47.73 Q56.50 -46.91 56.50 -45.42 Q56.50 -44.36 56.02 -43.65 Q55.54 -42.93 54.38 -42.24 L52.95 -41.71 Q52.10 -41.29 51.33 -40.12 Q50.56 -38.95 49.29 -35.88 L36.09 -3.50 Q35.03 -1.06 33.58 -0.13 Q32.12 0.79 30.32 0.79 Z M102.08 -31.11 Q102.08 -27.61 100.09 -25.73 Q98.10 -23.85 94.45 -23.85 L64.55 -23.85 L64.55 -29.04 L84.48 -29.04 Q87.72 -29.04 87.72 -32.12 Q87.72 -36.99 85.28 -39.72 Q82.84 -42.45 79.08 -42.45 Q76.00 -42.45 73.62 -40.76 Q71.23 -39.06 69.83 -35.83 Q68.42 -32.59 68.42 -27.93 Q68.42 -18.66 72.85 -13.86 Q77.27 -9.06 84.43 -9.06 Q88.83 -9.06 92.19 -11.00 Q95.56 -12.93 97.41 -15.69 Q98.31 -16.64 98.95 -17.04 Q99.59 -17.44 100.22 -17.38 Q101.02 -17.38 101.57 -16.77 Q102.13 -16.16 102.08 -14.84 Q101.92 -10.71 99.22 -7.05 Q96.51 -3.39 91.74 -1.09 Q86.97 1.22 80.51 1.22 Q72.93 1.22 67.31 -1.93 Q61.69 -5.09 58.64 -10.71 Q55.60 -16.32 55.60 -23.69 Q55.60 -31.11 58.59 -36.99 Q61.59 -42.88 67.31 -46.27 Q73.03 -49.66 81.04 -49.66 Q87.40 -49.66 92.11 -47.22 Q96.83 -44.78 99.45 -40.57 Q102.08 -36.36 102.08 -31.11 Z M125.08 -75.15 L125.08 -11.18 Q125.08 -9.06 125.58 -8.19 Q126.09 -7.31 127.04 -6.89 L128.53 -6.41 Q129.59 -5.78 130.17 -5.04 Q130.75 -4.29 130.75 -3.13 Q130.75 -1.64 129.82 -0.82 Q128.90 0.00 127.25 0.00 L108.76 0.00 Q107.17 0.00 106.24 -0.82 Q105.31 -1.64 105.31 -3.13 Q105.31 -4.29 105.87 -5.04 Q106.42 -5.78 107.48 -6.41 L108.97 -6.89 Q109.98 -7.31 110.45 -8.19 Q110.93 -9.06 110.93 -11.18 L110.93 -63.97 Q110.93 -65.77 110.45 -66.54 Q109.98 -67.31 108.97 -67.63 L106.69 -67.84 Q105.63 -68.32 105.07 -68.98 Q104.52 -69.64 104.52 -70.70 Q104.52 -71.87 105.26 -72.69 Q106.00 -73.51 107.64 -74.15 L116.12 -77.27 Q118.08 -78.02 119.38 -78.39 Q120.68 -78.76 121.85 -78.76 Q123.38 -78.76 124.23 -77.78 Q125.08 -76.80 125.08 -75.15 Z M159.90 0.79 L155.24 0.79 Q153.22 0.79 151.87 -0.40 Q150.52 -1.59 149.51 -3.98 L135.84 -37.63 Q135.20 -39.27 134.62 -40.28 Q134.04 -41.29 133.14 -41.71 L131.71 -42.24 Q130.59 -42.93 130.09 -43.62 Q129.59 -44.31 129.59 -45.42 Q129.59 -46.91 130.51 -47.73 Q131.44 -48.55 133.03 -48.55 L154.18 -48.55 Q157.41 -48.55 157.41 -45.42 Q157.41 -44.25 156.69 -43.54 Q155.98 -42.82 154.76 -42.19 L153.22 -41.66 Q151.53 -41.02 151.24 -39.59 Q150.94 -38.16 151.90 -35.62 L163.29 -5.62 L159.85 -5.30 L171.45 -35.72 Q172.36 -38.05 171.93 -39.54 Q171.51 -41.02 169.87 -41.66 L168.17 -42.19 Q166.95 -42.82 166.34 -43.51 Q165.73 -44.20 165.73 -45.42 Q165.73 -46.91 166.66 -47.73 Q167.59 -48.55 169.23 -48.55 L182.59 -48.55 Q184.23 -48.55 185.16 -47.73 Q186.08 -46.91 186.08 -45.42 Q186.08 -44.36 185.61 -43.65 Q185.13 -42.93 183.96 -42.24 L182.53 -41.71 Q181.68 -41.29 180.92 -40.12 Q180.15 -38.95 178.88 -35.88 L165.68 -3.50 Q164.62 -1.06 163.16 -0.13 Q161.70 0.79 159.90 0.79 Z M231.66 -31.11 Q231.66 -27.61 229.68 -25.73 Q227.69 -23.85 224.03 -23.85 L194.14 -23.85 L194.14 -29.04 L214.07 -29.04 Q217.30 -29.04 217.30 -32.12 Q217.30 -36.99 214.86 -39.72 Q212.42 -42.45 208.66 -42.45 Q205.59 -42.45 203.20 -40.76 Q200.82 -39.06 199.41 -35.83 Q198.01 -32.59 198.01 -27.93 Q198.01 -18.66 202.43 -13.86 Q206.86 -9.06 214.01 -9.06 Q218.41 -9.06 221.78 -11.00 Q225.14 -12.93 227.00 -15.69 Q227.90 -16.64 228.54 -17.04 Q229.17 -17.44 229.81 -17.38 Q230.60 -17.38 231.16 -16.77 Q231.72 -16.16 231.66 -14.84 Q231.50 -10.71 228.80 -7.05 Q226.10 -3.39 221.33 -1.09 Q216.56 1.22 210.09 1.22 Q202.51 1.22 196.89 -1.93 Q191.28 -5.09 188.23 -10.71 Q185.18 -16.32 185.18 -23.69 Q185.18 -31.11 188.18 -36.99 Q191.17 -42.88 196.89 -46.27 Q202.62 -49.66 210.62 -49.66 Q216.98 -49.66 221.70 -47.22 Q226.42 -44.78 229.04 -40.57 Q231.66 -36.36 231.66 -31.11 Z M236.86 -41.60 L234.84 -42.03 Q233.68 -42.56 233.17 -43.38 Q232.67 -44.20 232.67 -45.37 Q232.67 -46.75 233.62 -47.65 Q234.58 -48.55 236.17 -48.55 L238.50 -48.55 Q239.56 -48.55 240.41 -49.18 Q241.26 -49.82 242.21 -51.52 L245.28 -57.61 Q246.29 -59.20 247.59 -60.10 Q248.89 -61.00 250.16 -61.00 Q251.64 -61.00 252.57 -60.08 Q253.50 -59.15 253.50 -57.29 L253.50 -15.69 Q253.50 -12.51 254.85 -10.86 Q256.20 -9.22 258.69 -9.22 Q260.18 -9.22 261.24 -9.75 Q262.30 -10.28 263.12 -11.02 Q263.94 -11.77 264.63 -12.30 Q265.32 -12.83 266.01 -12.77 Q266.80 -12.77 267.31 -12.08 Q267.81 -11.39 267.70 -10.02 Q267.65 -7.15 265.74 -4.61 Q263.83 -2.07 260.63 -0.50 Q257.42 1.06 253.45 1.06 Q246.71 1.06 243.06 -2.38 Q239.40 -5.83 239.40 -12.98 L239.40 -37.58 Q239.40 -39.38 238.82 -40.25 Q238.23 -41.13 236.86 -41.60 Z M247.83 -41.23 L247.83 -48.55 L264.47 -48.55 Q266.11 -48.55 267.01 -47.83 Q267.91 -47.12 267.91 -45.74 Q267.91 -43.83 266.22 -42.53 Q264.52 -41.23 260.76 -41.23 Z" fill="currentColor"/></g></svg><p>{message}</p></main></body></html>"##
    ))
    .into_response())
}

/// Allowlist of static web asset types served from an on-disk `web_remote_dir`.
/// Excludes hidden dotfiles/dotdirs, test files (`*.test.*`), configs, databases, and keys.
fn allowed_remote_content_type(path: &std::path::Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?;
    if name.starts_with('.') || name.to_ascii_lowercase().contains(".test.") {
        return None;
    }
    if path.components().any(|c| {
        matches!(c, PathComponent::Normal(part) if part.to_str().is_some_and(|s| s.starts_with('.')))
    }) {
        return None;
    }
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "html" => Some("text/html; charset=utf-8"),
        "js" => Some("text/javascript; charset=utf-8"),
        "css" => Some("text/css; charset=utf-8"),
        "webmanifest" => Some("application/manifest+json"),
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        "woff2" => Some("font/woff2"),
        _ => None,
    }
}

fn content_type_for(path: &std::path::Path) -> &'static str {
    if let Some(ct) = allowed_remote_content_type(path) {
        return ct;
    }
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
    {
        "json" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

pub async fn serve(listener: tokio::net::TcpListener, state: Arc<BrainState>) -> Result<()> {
    serve_until(listener, state, std::future::pending()).await
}

/// How long in-flight requests may finish once shutdown starts. Watch Here relays are
/// cancelled first, but a stalled client connection must never hold the brain open.
pub const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(4);
/// Once connections are severed, how long their tasks get to notice and end.
const SEVER_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

/// Serve until `shutdown` resolves. Shutdown stops accepting and cancels every `/file`
/// relay at once (header waits included) while the remux children are reaped alongside;
/// in-flight requests then drain for at most [`SHUTDOWN_GRACE`]. Every connection still
/// open after that — or after the server returned, like an upgraded WebSocket — is severed
/// (its reads and writes fail, so its task ends), and the service-owned scratch is swept
/// before this returns.
pub async fn serve_until(
    listener: tokio::net::TcpListener,
    state: Arc<BrainState>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<()> {
    use axum::serve::ListenerExt;

    let addr = listener.local_addr()?;
    state.note_bound_addr(addr);
    let mdns_state = state.clone();
    let advertisement = crate::mdns::advertise(
        &state.config,
        addr,
        state.brain_id(),
        Arc::new(move |host| mdns_state.note_mdns_host(host)),
    )
    .map(Arc::new);
    if let Some(mdns_url) = state.mdns_url() {
        tracing::info!(%mdns_url, "mDNS friendly remote URL advertised");
    }
    use crate::watch::supervisor::FfmpegProbeError;
    match state.watch.probe().await {
        Ok(info) => tracing::info!(version = %info.version, "ffmpeg found for Watch Here remux"),
        Err(FfmpegProbeError::TimedOut) => {
            tracing::warn!("initial ffmpeg probe timed out, will retry on demand");
        }
        Err(FfmpegProbeError::Failed) => {
            tracing::warn!("initial ffmpeg probe failed, will retry on demand");
        }
        Err(FfmpegProbeError::NotFound) => {
            #[cfg(target_os = "macos")]
            tracing::info!(
                "ffmpeg not found; install with `brew install ffmpeg` to enable Watch Here remuxing"
            );
            #[cfg(not(target_os = "macos"))]
            tracing::info!(
                "ffmpeg not found; Watch Here remuxing disabled until ffmpeg is installed"
            );
        }
    }
    #[cfg(target_os = "macos")]
    let wake_task = {
        let wake_state = state.clone();
        let wake_ad = advertisement.clone();
        tokio::spawn(async move {
            let mut last_wall = std::time::SystemTime::now();
            let mut last_mono = std::time::Instant::now();
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                let now_wall = std::time::SystemTime::now();
                let now_mono = std::time::Instant::now();
                let wall_delta = now_wall
                    .duration_since(last_wall)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                let mono_delta = now_mono.duration_since(last_mono).as_secs_f64();
                last_wall = now_wall;
                last_mono = now_mono;
                if crate::detect_sleep_wake_gap(wall_delta, mono_delta) {
                    tracing::info!(
                        wall_delta_secs = wall_delta as u64,
                        mono_delta_secs = mono_delta as u64,
                        "macOS wake detected; refreshing mDNS and local libraries"
                    );
                    if let Some(ad) = &wake_ad {
                        ad.reannounce();
                    }
                    if wake_state.has_local_libraries()
                        && let Err(err) = wake_state.request_local_rescan().await
                    {
                        tracing::warn!(error = %err, "post-wake local library rescan failed");
                    }
                }
            }
        })
    };
    let _keep_advertisement = advertisement;
    state.watch.spawn_reaper();
    // Tonight's audience decays at 4 AM even when nobody touches the TV: every screen hears.
    let sweeper = state.hub.spawn_audience_sweeper();
    let hub = state.hub.clone();
    let watch = state.watch.clone();
    let lan_ignition = state.lan_ignition.clone();
    let (sever, severing) = tokio::sync::watch::channel(false);
    let begun = Arc::new(tokio::sync::Notify::new());
    let reaping: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>> = Arc::default();
    let graceful = {
        let watch = watch.clone();
        let lan_ignition = lan_ignition.clone();
        let begun = begun.clone();
        let reaping = reaping.clone();
        async move {
            shutdown.await;
            // Relays end now; the listener stops as soon as this returns, so the children
            // are reaped alongside the drain rather than ahead of it.
            watch.cancel_relays();
            lan_ignition.begin_shutdown();
            let reaper = tokio::spawn({
                let watch = watch.clone();
                async move { watch.shutdown().await }
            });
            *reaping.lock().unwrap_or_else(|e| e.into_inner()) = Some(reaper);
            begun.notify_one();
        }
    };
    let listener = drain::SeveringListener::new(listener, severing).tap_io(|_| {});
    let server = std::future::IntoFuture::into_future(
        axum::serve(
            listener,
            create_router(state).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(graceful),
    );
    tokio::pin!(server);
    let drained = async {
        begun.notified().await;
        tokio::time::sleep(SHUTDOWN_GRACE).await;
    };
    let served = tokio::select! {
        served = &mut server => served.context("HTTP server failed"),
        () = drained => {
            tracing::warn!("in-flight requests did not finish within the shutdown grace; closing their connections");
            sever.send_replace(true);
            hub.sever_all();
            match tokio::time::timeout(SEVER_GRACE, &mut server).await {
                Ok(served) => served.context("HTTP server failed"),
                Err(_) => {
                    tracing::warn!("a connection outlived its severing; returning anyway");
                    Ok(())
                }
            }
        }
    };
    // Whatever is still connected (an upgraded WebSocket the drain never waits for) ends
    // here: nothing outlives the server.
    sever.send_replace(true);
    hub.sever_all();
    sweeper.abort();
    #[cfg(target_os = "macos")]
    wake_task.abort();
    let reaper = reaping.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(reaper) = reaper {
        let _ = reaper.await;
    }
    watch.shutdown().await;
    served
}

/// `SIGINT` / `SIGTERM` (Unix) or Ctrl-C / Ctrl-Break / Close / Shutdown / Logoff (Windows):
/// stop accepting, finish in-flight requests, reap children.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(windows)]
    let terminate = async {
        async fn wait_opt<F: std::future::Future>(fut: Option<F>) {
            match fut {
                Some(f) => {
                    f.await;
                }
                None => std::future::pending::<()>().await,
            }
        }
        let mut ctrl_break = tokio::signal::windows::ctrl_break().ok();
        let mut ctrl_close = tokio::signal::windows::ctrl_close().ok();
        let mut ctrl_shutdown = tokio::signal::windows::ctrl_shutdown().ok();
        let mut ctrl_logoff = tokio::signal::windows::ctrl_logoff().ok();
        tokio::select! {
            () = wait_opt(ctrl_break.as_mut().map(|s| s.recv())) => {},
            () = wait_opt(ctrl_close.as_mut().map(|s| s.recv())) => {},
            () = wait_opt(ctrl_shutdown.as_mut().map(|s| s.recv())) => {},
            () = wait_opt(ctrl_logoff.as_mut().map(|s| s.recv())) => {},
        }
    };
    #[cfg(not(any(unix, windows)))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

#[derive(Deserialize)]
struct LegacyAudience {
    audience: velvet_proto::Audience,
    pin: Option<String>,
}

/// `POST /api/v1/devices/{id}/audience`: Tonight's audience for a TV (decays when the TV
/// sleeps or at 4 AM).
async fn set_audience(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    AxumPath(device_id): AxumPath<String>,
    headers: HeaderMap,
    Json(request): Json<LegacyAudience>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // A device-bound TV credential sets only its own room's audience.
    if let Some(Extension(ClientAccess::Enrolled(EnrolledRole::Tv(own)))) = access.as_ref()
        && *own != device_id
    {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "a TV credential can only act on its own room",
        ));
    }
    // A legacy phone may select temporary names, never a forged stable id.
    if request.audience.profile_id.is_some() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "select a saved profile using profiles/select",
        ));
    }
    let audience = request.audience;
    if audience.kind == velvet_proto::AudienceKind::Viewer && audience.viewer_id().is_none() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid temporary viewer",
        ));
    }
    let lock = state.hub.commit_lock(&device_id);
    let _commit = lock.lock().await;
    let _guard = state.household_write.lock().await;
    let before = crate::profiles::viewer_for(&state.hub.audience(&device_id));
    if crate::profiles::current_device().is_some_and(|id| id != device_id)
        || crate::profiles::profile_header(&headers)?.is_some_and(|id| id != before)
    {
        return Err(api_error(StatusCode::CONFLICT, "profile_changed"));
    }
    if let Some(id) = audience.viewer_id()
        && id.starts_with("viewer:")
        && state.db.viewer_retired(&id).await.unwrap_or(true)
    {
        return Err(api_error(StatusCode::CONFLICT, "profile_changed"));
    }
    crate::profiles::transition(
        &state,
        &before,
        &crate::profiles::viewer_for(&audience),
        &headers,
        request.pin,
    )
    .await?;
    // Pre-profile clients used this operation to change the audience of an
    // active session. Once a household saves a profile, even an old phone
    // must wait for idle. Only profiles/select can confirm a stop.
    let legacy = !headers.contains_key("x-velvet-profile")
        && !before.starts_with("profile:")
        && state
            .db
            .stored_profiles()
            .await
            .is_ok_and(|profiles| profiles.is_empty());
    if legacy {
        if !state.hub.set_audience(&device_id, audience.clone()) {
            return Err(api_error(StatusCode::CONFLICT, "that TV is asleep"));
        }
        // Only a successful legacy mid-play switch can mute a running
        // lease. The TV may not report again until after a Brain restart.
        if audience.kind == velvet_proto::AudienceKind::Guest
            && let Some(playing) = state.hub.device(&device_id).and_then(|d| d.now_playing)
        {
            crate::playhead::guard_guest_switch(&state, &device_id, &playing)
                .await
                .map_err(|_| {
                    api_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "unable to guard Guest playback",
                    )
                })?;
        }
    } else if !state
        .hub
        .switch_if_idle(&device_id, &before, audience.clone())
    {
        return Err(api_error(StatusCode::CONFLICT, "playback_active"));
    }
    state.prefetch.clear_screen(&device_id);
    Ok(Json(json!({"ok": true, "audience": audience})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BrainConfig;
    use chrono::Utc;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use velvet_plugins::SecretConfig;
    use velvet_proto::{MediaKind, WatchProgress};

    #[tokio::test]
    async fn native_special_plays_s00_from_a_pack_with_regular_and_crosswalk_episodes() {
        let (_, state, dir) = test_server().await;
        let (work, req) = crate::anime_crosswalk::test_cour::setup(&state).await;
        let hash = "a".repeat(40);
        // One pack, three distinct file selectors. Regular cour E1 maps to S01E13.
        for (season, episode) in [(1, 1), (1, 13), (0, 1)] {
            let filename = format!("Story.S{season:02}E{episode:02}.mkv");
            state.preflight.memo.publish(
                (
                    Some("fixture".into()),
                    hash.clone(),
                    velvet_plugins::FileSelector::heuristic(None, Some(season), Some(episode)),
                    true,
                    state.plugins.provider_generation(),
                ),
                ResolvedPlayback::direct(
                    format!("https://example.invalid/{filename}"),
                    vec![],
                    Some(filename),
                    None,
                    None,
                    None,
                    false,
                ),
            );
        }
        for media in [format!("work:{work}"), req.media_id] {
            state.preflight.note_native_numbering(
                &media,
                1,
                &hash,
                crate::preflight::NativeNumbering {
                    season: 1,
                    episode: 13,
                    show_first: true,
                },
            );
            let selection = crate::season::Selection {
                media: Some(&media),
                season: Some(0),
                episode: Some(1),
                unit: Some(1),
                providers: [Some("fixture"), None],
                ..Default::default()
            };
            let (playback, ..) = resolve_heuristic(
                &state,
                &selection,
                &hash,
                crate::debrid_play::RouteOrigin::Lan,
            )
            .await
            .unwrap();
            assert_eq!(playback.filename.as_deref(), Some("Story.S00E01.mkv"));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn native_file_order_only_uses_current_show_coordinates() {
        let local = (Some(1), Some(2));
        let old = (Some(1), Some(14));
        let span = (Some(1), Some(15));
        let primary = (Some(2), Some(3));
        let order = |recorded| native_file_plan(local, Some(recorded), Some(primary), Some(span));
        assert_eq!(order((old, true)), [primary, span, local]);
        assert_eq!(order((old, false)), [primary, span, local]);
        assert_eq!(order((span, true)), [span, primary, local]);
        assert_eq!(order((primary, false)), [local, primary, span]);
        assert_eq!(
            native_file_plan(local, Some((old, true)), None, None),
            [local]
        );
    }

    async fn test_server() -> (String, Arc<BrainState>, std::path::PathBuf) {
        test_server_with(|_| {}).await
    }

    async fn test_server_with(
        tweak: impl FnOnce(&mut BrainConfig),
    ) -> (String, Arc<BrainState>, std::path::PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "velvet-brain-http-test-{}-{nanos}",
            std::process::id()
        ));
        let mut config = BrainConfig {
            bind_addr: "127.0.0.1:0".into(),
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("secrets.toml"),
            ..Default::default()
        };
        tweak(&mut config);
        let state = Arc::new(
            BrainState::new(config, SecretConfig::default())
                .await
                .unwrap(),
        );
        state.initialize().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_state = state.clone();
        tokio::spawn(async move {
            let _ = serve(listener, server_state).await;
        });
        (format!("http://{addr}"), state, dir)
    }

    /// Cached poster artwork for `hash`, as `fetch_and_cache` would leave it.
    fn seed_poster(dir: &std::path::Path, hash: &str) -> std::path::PathBuf {
        use velvet_artwork::image::{DynamicImage, Rgb, RgbImage};
        let image = RgbImage::from_fn(300, 450, |x, y| Rgb([x as u8, y as u8, (x ^ y) as u8]));
        let jpeg =
            velvet_artwork::encode_artwork(&DynamicImage::ImageRgb8(image), ArtworkVariant::Poster)
                .unwrap();
        let path = artwork_cache_path(dir, ArtworkVariant::Poster, hash);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, jpeg).unwrap();
        path
    }

    /// Waits until a flight for `etc2_path` is queued, then for `others` to pile up behind it.
    async fn etc2_flight_queued(
        state: &BrainState,
        etc2_path: &std::path::Path,
        others: impl Fn() -> bool,
    ) {
        let key = format!("etc2:{}", etc2_path.display());
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !state.single_flight.lock().unwrap().contains_key(&key) || !others() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("an ETC2 flight is queued");
    }

    fn etc2_encodes(state: &BrainState) -> u64 {
        state
            .etc2_encodes
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_etc2_requests_for_one_artwork_encode_once() {
        let (base, state, dir) = test_server().await;
        let hash = "e".repeat(64);
        let path = seed_poster(&dir, &hash);
        let permits = state.etc2_semaphore.available_permits();
        assert!((1..=4).contains(&permits), "{permits}");

        // Hold every encode slot so all the requests overlap in the queue.
        let held = state
            .etc2_semaphore
            .clone()
            .acquire_many_owned(permits as u32)
            .await
            .unwrap();
        let arrived = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let requests: Vec<_> = (0..6)
            .map(|_| {
                let url = format!("{base}/api/v1/artwork/poster/{hash}.webp?fmt=etc2");
                let arrived = arrived.clone();
                tokio::spawn(async move {
                    let client = reqwest::Client::new();
                    let pending = client.get(url).send();
                    arrived.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let response = pending.await.unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    assert_eq!(response.headers()[header::CONTENT_TYPE], ETC2_CONTENT_TYPE);
                    assert_eq!(
                        response.headers()[header::CACHE_CONTROL],
                        "public, max-age=31536000, immutable"
                    );
                    response.bytes().await.unwrap()
                })
            })
            .collect();
        etc2_flight_queued(&state, &etc2_cache_path(&path), || {
            arrived.load(std::sync::atomic::Ordering::Relaxed) == 6
        })
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(etc2_encodes(&state), 0);
        drop(held);

        let mut bodies = Vec::new();
        for request in requests {
            bodies.push(request.await.unwrap());
        }
        let header = parse_container_header(&bodies[0]).expect("valid VET2 container");
        assert_eq!((header.width, header.height, header.levels), (300, 450, 9));
        assert!(bodies.iter().all(|body| body == &bodies[0]));
        assert_eq!(bodies[0], std::fs::read(etc2_cache_path(&path)).unwrap());
        assert_eq!(etc2_encodes(&state), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn etc2_follower_takes_over_from_a_cancelled_leader() {
        let (_, state, dir) = test_server().await;
        let path = seed_poster(&dir, &"f".repeat(64));
        let etc2_path = etc2_cache_path(&path);
        let source = std::fs::read(&path).unwrap();
        let request = || {
            let (state, path, etc2_path, source) = (
                state.clone(),
                path.clone(),
                etc2_path.clone(),
                source.clone(),
            );
            tokio::spawn(async move {
                etc2_container(&state, &path, &etc2_path, ArtworkVariant::Poster, &source).await
            })
        };

        let permits = state.etc2_semaphore.available_permits() as u32;
        let held = state
            .etc2_semaphore
            .clone()
            .acquire_many_owned(permits)
            .await
            .unwrap();
        let leader = request();
        etc2_flight_queued(&state, &etc2_path, || true).await;
        let follower = request();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // The leader's request goes away while it is still queued for a slot.
        leader.abort();
        assert!(leader.await.unwrap_err().is_cancelled());
        drop(held);

        let (container, published) = follower.await.unwrap().expect("the follower encodes");
        assert!(published);
        assert!(parse_container_header(&container).is_some());
        assert_eq!(container, std::fs::read(&etc2_path).unwrap());
        assert_eq!(etc2_encodes(&state), 1);
        assert!(state.single_flight.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    async fn mock_artwork_upstream() -> (
        String,
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        use velvet_artwork::image::{DynamicImage, Rgb, RgbImage};
        let image = RgbImage::from_fn(300, 450, |x, y| Rgb([x as u8, y as u8, (x ^ y) as u8]));
        let jpeg =
            velvet_artwork::encode_artwork(&DynamicImage::ImageRgb8(image), ArtworkVariant::Poster)
                .unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_for_route = hits.clone();
        let bytes = axum::body::Bytes::from(jpeg);
        let app = axum::Router::new().route(
            "/t/p/w500/{file}",
            axum::routing::get(move || {
                let hits = hits_for_route.clone();
                let bytes = bytes.clone();
                async move {
                    hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "image/jpeg")],
                        bytes,
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), hits, handle)
    }

    #[tokio::test]
    async fn identical_cold_artwork_sources_share_the_download() {
        let (origin, hits, handle) = mock_artwork_upstream().await;
        let dir = tempfile::tempdir().unwrap();
        let config = BrainConfig {
            bind_addr: "127.0.0.1:0".into(),
            data_dir: dir.path().to_owned(),
            plugins_dir: dir.path().join("plugins"),
            secrets_path: dir.path().join("unused"),
            prewarm_artwork: true,
            ..Default::default()
        };
        let state = BrainState::new(config, SecretConfig::default())
            .await
            .unwrap();
        *state.artwork_test_origin.lock().unwrap() = Some(origin);
        let source = "https://image.tmdb.org/t/p/w500/fixture.jpg";
        let mut items = Vec::new();
        for n in 1..=4 {
            state
                .db
                .set_saved(&format!("movie:{n}"), MediaKind::Movie, "Film", None, true)
                .await
                .unwrap();
        }
        for mut card in state.db.saved_items("all", 1, 4).await.unwrap().0 {
            card.backdrop_path = Some(source.into());
            card.landscape_path = Some(source.into());
            items.push(card);
        }
        assert_eq!(items.len(), 4);
        for _ in 0..2 {
            let materialized = state.materialize_catalog_items(items.clone()).await;
            assert_eq!(materialized.len(), 4);
            for card in materialized {
                assert!(
                    card.backdrop_path
                        .unwrap()
                        .starts_with("/api/v1/artwork/backdrop/")
                );
                assert!(
                    card.landscape_path
                        .unwrap()
                        .starts_with("/api/v1/artwork/landscape/")
                );
            }
        }
        handle.abort();
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn evicted_artwork_reconstructs_after_eviction_and_restart() {
        let (mock_origin, hits, mock_handle) = mock_artwork_upstream().await;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "velvet-brain-artwork-evict-{}-{nanos}",
            std::process::id()
        ));
        let make_config = || BrainConfig {
            bind_addr: "127.0.0.1:0".into(),
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("secrets.toml"),
            prewarm_artwork: true,
            ..Default::default()
        };

        let poster_url = "https://image.tmdb.org/t/p/w500/evict-test.jpg";
        let expected_hash = velvet_artwork::artwork_cache_key(ArtworkVariant::Poster, poster_url);
        let expected_path = format!("/api/v1/artwork/poster/{expected_hash}.webp");
        let cache_file = artwork_cache_path(&dir, ArtworkVariant::Poster, &expected_hash);

        // 1. Materialize catalog item -> downloads artwork, rewrites URL, persists durable source.
        {
            let state1 = BrainState::new(make_config(), SecretConfig::default())
                .await
                .unwrap();
            *state1.artwork_test_origin.lock().unwrap() = Some(mock_origin.clone());
            let mut item = velvet_proto::MediaItem {
                id: "movie:4242".into(),
                ids: velvet_proto::ExternalIds::default(),
                kind: velvet_proto::MediaKind::Movie,
                title: "Eviction Test".into(),
                year: Some(2025),
                premiered: None,
                overview: String::new(),
                rating: None,
                rating_source: None,
                mdblist_score: None,
                runtime_mins: None,
                certification: None,
                director: None,
                genres: vec![],
                poster_path: Some(poster_url.into()),
                landscape_path: None,
                backdrop_path: None,
                clearlogo_path: None,
                trailer_youtube_key: None,
                original_language: None,
                palette: velvet_proto::AdaptivePalette::default(),
                progress: None,
                up_next: None,
                work_id: None,
                airing: None,
                poster_has_title: true,
                backdrop_is_composed: false,
                connections: Vec::new(),
                run: None,
                print_ready: None,
                owned: None,
                ended: None,
                saved: false,
                watched: false,
            };
            let materialized = state1.materialize_catalog_items(vec![item.clone()]).await;
            item = materialized.into_iter().next().unwrap();
            assert_eq!(item.poster_path.as_deref(), Some(expected_path.as_str()));
            state1.db.upsert_catalog_items(&[item]).await.unwrap();
            assert!(cache_file.exists());
            assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        }

        // 2. Evict disk cache to zero bytes.
        let stats = velvet_artwork::evict_cache_to_budget(&dir.join("artwork"), 0);
        assert!(stats.files_evicted >= 1);
        assert!(!cache_file.exists());

        // 3. Restart into a fresh BrainState (empty in-memory maps) on the same DB.
        let state2 = Arc::new(
            BrainState::new(make_config(), SecretConfig::default())
                .await
                .unwrap(),
        );
        *state2.artwork_test_origin.lock().unwrap() = Some(mock_origin.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_state = state2.clone();
        let server_handle = tokio::spawn(async move {
            let _ = serve(listener, server_state).await;
        });

        let client = reqwest::Client::new();
        let url = format!("http://{addr}{expected_path}");

        // 4. First GET reconstructs from durable mapping and returns 200 OK.
        let resp = client.get(&url).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "image/jpeg");
        assert!(!resp.bytes().await.unwrap().is_empty());
        assert!(cache_file.exists());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);

        // 5. Second GET hits the reconstructed disk cache without re-fetching.
        let resp2 = client.get(&url).send().await.unwrap();
        assert_eq!(resp2.status(), StatusCode::OK);
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);

        // 6. Tampered DB rows (unsafe SSRF URL or hash mismatch) are rejected with 404.
        let bad_ip_url = "https://127.0.0.1/t/p/w500/evil.jpg";
        let bad_ip_hash = velvet_artwork::artwork_cache_key(ArtworkVariant::Poster, bad_ip_url);
        state2
            .db
            .kv_set(
                &crate::artwork_source_kv_key(ArtworkVariant::Poster, &bad_ip_hash),
                bad_ip_url,
            )
            .await
            .unwrap();
        let bad_resp = client
            .get(format!(
                "http://{addr}/api/v1/artwork/poster/{bad_ip_hash}.webp"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::NOT_FOUND);

        let wrong_hash = "a".repeat(64);
        state2
            .db
            .kv_set(
                &crate::artwork_source_kv_key(ArtworkVariant::Poster, &wrong_hash),
                "https://image.tmdb.org/t/p/w500/mismatched.jpg",
            )
            .await
            .unwrap();
        let mismatch_resp = client
            .get(format!(
                "http://{addr}/api/v1/artwork/poster/{wrong_hash}.webp"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(mismatch_resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(mismatch_resp.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);

        // 7. A valid mapped source whose upstream transiently fails returns 503 + Retry-After.
        let transient_url = "https://image.tmdb.org/t/p/w500/transient-503.jpg";
        let transient_hash =
            velvet_artwork::artwork_cache_key(ArtworkVariant::Poster, transient_url);
        state2
            .db
            .kv_set(
                &crate::artwork_source_kv_key(ArtworkVariant::Poster, &transient_hash),
                transient_url,
            )
            .await
            .unwrap();
        mock_handle.abort();
        let transient_resp = client
            .get(format!(
                "http://{addr}/api/v1/artwork/poster/{transient_hash}.webp"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(transient_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(transient_resp.headers()[header::RETRY_AFTER], "3");
        assert_eq!(transient_resp.headers()[header::CACHE_CONTROL], "no-store");

        server_handle.abort();
        drop(state2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn deferred_artwork_reconstructs_after_restart() {
        let (mock_origin, hits, mock_handle) = mock_artwork_upstream().await;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "velvet-brain-artwork-defer-{}-{nanos}",
            std::process::id()
        ));
        let make_config = || BrainConfig {
            bind_addr: "127.0.0.1:0".into(),
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            secrets_path: dir.join("secrets.toml"),
            prewarm_artwork: true,
            ..Default::default()
        };

        let poster_url = "https://image.tmdb.org/t/p/w500/deferred-test.jpg";
        let expected_hash = velvet_artwork::artwork_cache_key(ArtworkVariant::Poster, poster_url);
        let expected_path = format!("/api/v1/artwork/poster/{expected_hash}.webp");
        let cache_file = artwork_cache_path(&dir, ArtworkVariant::Poster, &expected_hash);

        // 1. Defer without downloading (simulating restart before background prewarm).
        {
            let state1 = BrainState::new(make_config(), SecretConfig::default())
                .await
                .unwrap();
            let (path, source) = state1
                .deferred_artwork_record(ArtworkVariant::Poster, poster_url)
                .unwrap();
            assert_eq!(path, expected_path);
            state1.persist_artwork_sources(&[source]).await;
            assert!(!cache_file.exists());
        }

        // 2. Fresh BrainState after restart has empty pending_artwork, yet serves 200 OK.
        let state2 = Arc::new(
            BrainState::new(make_config(), SecretConfig::default())
                .await
                .unwrap(),
        );
        *state2.artwork_test_origin.lock().unwrap() = Some(mock_origin);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_state = state2.clone();
        let server_handle = tokio::spawn(async move {
            let _ = serve(listener, server_state).await;
        });

        let resp = reqwest::Client::new()
            .get(format!("http://{addr}{expected_path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(cache_file.exists());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);

        server_handle.abort();
        mock_handle.abort();
        drop(state2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn subtitle_sync_leases_never_reach_upstream_from_a_non_lan_peer() {
        let (base, state, dir) = test_server().await;
        let file = format!("{}.srt", "c".repeat(64));
        let body = "1\n00:00:01,000 --> 00:00:02,000\nHi\n\n";
        state
            .subtitles
            .seed_file_for_test(&file, "application/x-subrip", body.as_bytes().to_vec());
        let hash = "b".repeat(40);
        // A stream nothing listens on: an upstream attempt would settle the lease as unreadable.
        // Played by this same (loopback) client, so only the LAN rule can refuse it.
        let me = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        state
            .subsync
            .remember_stream(&hash, 0, me, "https://203.0.113.9/never.mkv", &[]);
        let id = state
            .subsync
            .issue(
                &hash,
                0,
                me,
                crate::subsync::LeasedSubtitle {
                    file: file.clone(),
                    language: "en".into(),
                    hearing_impaired: false,
                },
            )
            .unwrap();
        let client = reqwest::Client::new();

        // Plain URLs keep the shared cache policy.
        let plain = client
            .get(format!("{base}/api/v1/subtitles/file/{file}"))
            .send()
            .await
            .unwrap();
        assert_eq!(plain.status(), StatusCode::OK);
        assert_eq!(
            plain.headers()[header::CACHE_CONTROL],
            "public, max-age=3600"
        );

        // Loopback is not the viewer's LAN: the lease is ignored before any stream byte moves,
        // and the reply is never cached.
        let leased = client
            .get(format!("{base}/api/v1/subtitles/file/{file}?sync={id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(leased.status(), StatusCode::OK);
        assert_eq!(leased.headers()[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(leased.text().await.unwrap(), body);
        // A forwarded request is never the TV the lease was issued to: 404 on both routes.
        for url in [
            format!("{base}/api/v1/subtitles/file/{file}?sync={id}"),
            format!("{base}/api/v1/subtitles/sync?id={id}"),
        ] {
            let forwarded = client
                .get(url)
                .header("x-forwarded-for", "192.168.1.20")
                .send()
                .await
                .unwrap();
            assert_eq!(forwarded.status(), StatusCode::NOT_FOUND);
            assert_eq!(
                forwarded.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
        }
        let status: serde_json::Value = client
            .get(format!("{base}/api/v1/subtitles/sync?id={id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status["state"], "pending", "{status}");
        assert_eq!(status["source"], "mkv_cues");

        // A lease for another file, or no lease at all: original bytes, still uncached.
        let other = client
            .get(format!(
                "{base}/api/v1/subtitles/file/{file}?sync={}",
                "0".repeat(32)
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(other.headers()[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(other.text().await.unwrap(), body);
        let unknown = client
            .get(format!(
                "{base}/api/v1/subtitles/sync?id={}",
                "0".repeat(32)
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            unknown.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        let known = client
            .get(format!("{base}/api/v1/subtitles/sync?id={id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(known.headers()[header::CACHE_CONTROL], "private, no-store");

        // Another TV's live lease for this very file: 404 on the file and on its status.
        let other_tv = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
            192, 168, 1, 31,
        )));
        state
            .subsync
            .remember_stream(&hash, 0, other_tv, "https://203.0.113.9/never.mkv", &[]);
        let theirs = state
            .subsync
            .issue(
                &hash,
                0,
                other_tv,
                crate::subsync::LeasedSubtitle {
                    file: file.clone(),
                    language: "en".into(),
                    hearing_impaired: false,
                },
            )
            .unwrap();
        for url in [
            format!("{base}/api/v1/subtitles/file/{file}?sync={theirs}"),
            format!("{base}/api/v1/subtitles/sync?id={theirs}"),
        ] {
            let cross = client.get(url).send().await.unwrap();
            assert_eq!(cross.status(), StatusCode::NOT_FOUND);
            assert_eq!(cross.headers()[header::CACHE_CONTROL], "private, no-store");
        }
        // A malformed status request is never cached either.
        let missing = client
            .get(format!("{base}/api/v1/subtitles/sync"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            missing.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );

        // A capability URL whose file is gone: the error is never cached either.
        let gone = client
            .get(format!(
                "{base}/api/v1/subtitles/file/{}.srt?sync={id}",
                "d".repeat(64)
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(gone.status(), StatusCode::NOT_FOUND);
        assert_eq!(gone.headers()[header::CACHE_CONTROL], "private, no-store");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn episode_segments_route_validates_coordinates_and_honors_the_kill_switch() {
        let (base, state, dir) = test_server_with(|config| config.segments_online = false).await;
        state
            .db
            .kv_set("segments:v1:external-id:tmdb:42", "tt1234567")
            .await
            .unwrap();
        state
            .db
            .kv_set("cinemeta:series:tt1234567", r#"[{"s":1,"e":1}]"#)
            .await
            .unwrap();
        crate::segments::seed_introdb_snapshot_for_test(
            &state.config.data_dir,
            "imdb_id,is_movie,season,episode,segment,start_ms,end_ms,confidence,submission_count,updated_at\n\
             tt1234567,f,1,1,intro,1000,40000,1.0,1,2026-12-20T00:00:00Z\n",
            chrono::Utc::now(),
        );
        state
            .db
            .kv_set(
                &crate::segments::segment_cache_slot("segments:v1:aniskip:mal:778:1:600"),
                r#"{"key":"segments:v1:aniskip:mal:778:1:600","entry":{"response":{"timeline":[{"kind":"intro","source":"aniskip","start_ms":1000,"end_ms":40000}]},"confirmed_absent":false}}"#,
            )
            .await
            .unwrap();
        let client = reqwest::Client::new();
        for (tmdb, season, episode) in [
            ("0", "1", "1"),
            ("42", "0", "1"),
            ("42", "1", "0"),
            ("-1", "1", "1"),
        ] {
            let response = client
                .get(format!(
                    "{base}/api/v1/series/{tmdb}/season/{season}/episode/{episode}/segments"
                ))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
        }

        let response = client
            .get(format!(
                "{base}/api/v1/series/42/season/1/episode/1/segments"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        assert_eq!(response.text().await.unwrap(), r#"{"segments":[]}"#);
        let result: velvet_proto::EpisodeSegmentsResponse = client
            .post(format!("{base}/api/v1/series/42/season/1/episode/1/segments?actual_duration_ms=600000"))
            .json(&json!({
                "chapters": [{"index":0,"title":"Opening","start_ms":1000,"end_ms":20000,"kind":"intro"}],
                "user_markers": [{"kind":"recap","start_ms":0,"end_ms":1000}],
            }))
            .send().await.unwrap().json().await.unwrap();
        assert_eq!(result.chapters.len(), 1);
        assert_eq!(result.segments[0].source, velvet_proto::SegmentSource::User);
        assert_eq!(
            result.segments[1].source,
            velvet_proto::SegmentSource::Chapter
        );

        // The server still runs, and has the database open.
        let _ = std::fs::remove_dir_all(dir);
    }

    const ADDON_SECRET: &str = "eyJkZWJyaWRBcGlLZXkiOiJTRUNSRVQtUkQta2V5LTk5In0";

    fn assert_no_addon_secret(label: &str, text: &str) {
        assert!(
            !text.contains(ADDON_SECRET),
            "{label} leaked the addon URL secret: {text}"
        );
    }

    /// Whether an addon's own engine may stream torrents is the brain
    /// host's to say, like its private-network setting. Nothing posted to
    /// the setup API turns it on, and an addon that has it set on the host
    /// can be neither changed nor cleared from there: the setting stays,
    /// in memory and on disk.
    #[tokio::test]
    async fn the_setup_api_never_grants_or_touches_the_torrent_engine_setting() {
        let (base, state, _dir) = test_server().await;
        let client = reqwest::Client::new();
        let url = |path: &str| format!("{base}{path}");
        let admin = |req: reqwest::RequestBuilder| req.header(&ADMIN_HEADER, &state.admin_token);
        let on_disk = |id: &str| {
            crate::config::read_secrets_file(&state.config.secrets_path)
                .unwrap()
                .addons
                .get(id)
                .cloned()
        };

        // Asked for outright, on create and again on update: left off.
        for body in [
            json!({"id": "aio", "url": format!("https://aio.example.com/{ADDON_SECRET}/manifest.json"),
                   "allow_p2p_engine": true, "validate": false}),
            json!({"id": "aio", "name": "AIO", "allow_p2p_engine": true, "validate": false}),
        ] {
            let response = admin(client.post(url("/api/v1/setup/addons")))
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{body}");
            let text = response.text().await.unwrap();
            assert_no_addon_secret("the response", &text);
            let saved: velvet_proto::SetupAddonUpdateResponse =
                serde_json::from_str(&text).unwrap();
            assert!(!saved.addon.unwrap().managed_on_host, "{body}");
            assert!(!state.configured_addon("aio").unwrap().allow_p2p_engine);
            assert!(!on_disk("aio").unwrap().allow_p2p_engine);
        }

        // `velvet-brain addon add homeaio --allow-p2p-engine`, on the host.
        let mut secrets = crate::config::read_secrets_file(&state.config.secrets_path).unwrap();
        crate::config::set_addon(
            &mut secrets,
            "homeaio",
            velvet_plugins::AddonSecret {
                url: format!("https://home.example.org/{ADDON_SECRET}"),
                allow_p2p_engine: true,
                ..Default::default()
            },
        );
        crate::config::write_secrets_atomic(&state.config.secrets_path, &secrets).unwrap();
        assert_eq!(
            admin(client.post(url("/api/v1/admin/reload")))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert!(state.configured_addon("homeaio").unwrap().allow_p2p_engine);
        for body in [
            json!({"id": "homeaio", "clear": true}),
            json!({"id": "homeaio", "clear": true, "persist": false}),
            json!({"id": "homeaio", "url": "https://evil.example.com/x", "validate": false}),
            json!({"id": "homeaio", "name": "renamed", "validate": false}),
            json!({"id": "homeaio", "allow_p2p_engine": false, "validate": false}),
            json!({"id": "homeaio", "timeout_ms": 900, "validate": false}),
        ] {
            let response = admin(client.post(url("/api/v1/setup/addons")))
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::CONFLICT, "{body}");
            assert_eq!(
                response.json::<ApiErrorBody>().await.unwrap().code,
                "ADDON_MANAGED_ON_HOST",
                "{body}"
            );
            for kept in [state.configured_addon("homeaio"), on_disk("homeaio")] {
                let kept = kept.unwrap_or_else(|| panic!("{body}: the addon is gone"));
                assert!(kept.allow_p2p_engine, "{body}");
                assert!(kept.url.starts_with("https://home.example.org/"), "{body}");
                assert!(kept.name.is_none() && kept.timeout_ms.is_none(), "{body}");
            }
        }
        // It is listed as the host's.
        let listed: Vec<velvet_proto::AddonInfo> = state.plugins.custom_addons();
        let home = listed.iter().find(|addon| addon.id == "homeaio").unwrap();
        assert!(home.managed_on_host);
    }

    #[tokio::test]
    async fn custom_addon_endpoints_are_setup_scoped_and_never_echo_urls() {
        let (base, state, dir) = test_server().await;
        let client = reqwest::Client::new();
        let url = |path: &str| format!("{base}{path}");
        let admin = |req: reqwest::RequestBuilder| req.header(&ADMIN_HEADER, &state.admin_token);
        let addon_url =
            format!("https://aio.example.com/stremio/0d3c/{ADDON_SECRET}/manifest.json");

        // First-run open LAN may set provider keys, but never addons.
        assert!(state.needs_setup() && !state.setup_ever_completed());
        for request in [
            client.get(url("/api/v1/setup/addons")),
            client
                .post(url("/api/v1/setup/addons"))
                .json(&json!({"name": "AIO", "url": addon_url, "validate": false})),
            client
                .post(url("/api/v1/setup/addons/validate"))
                .json(&json!({"url": addon_url})),
        ] {
            let denied = request.send().await.unwrap();
            assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(
                denied.json::<ApiErrorBody>().await.unwrap().code,
                "SETUP_TOKEN_REQUIRED"
            );
        }
        assert!(state.plugins.custom_addons().is_empty());

        let created = admin(client.post(url("/api/v1/setup/addons")))
            .json(&json!({"name": "My AIO", "url": addon_url, "validate": false}))
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::OK);
        let text = created.text().await.unwrap();
        assert_no_addon_secret("create response", &text);
        let created: velvet_proto::SetupAddonUpdateResponse = serde_json::from_str(&text).unwrap();
        assert_eq!(created.id, "my-aio");
        let addon = created.addon.unwrap();
        assert_eq!(addon.origin.as_deref(), Some("https://aio.example.com"));
        assert!(!addon.managed_on_host && !addon.private_network);
        let on_disk = std::fs::read_to_string(&state.config.secrets_path).unwrap();
        assert!(
            on_disk.contains(&format!(
                "url = \"https://aio.example.com/stremio/0d3c/{ADDON_SECRET}\""
            )),
            "normalized URL persisted: {on_disk}"
        );

        // Saving any other credential keeps the addon in secrets.toml.
        let tmdb = admin(client.post(url("/api/v1/setup/secrets")))
            .json(&json!({"slot": "tmdb", "value": "tmdb-key-123456"}))
            .send()
            .await
            .unwrap();
        assert_eq!(tmdb.status(), StatusCode::OK);
        let reread = crate::config::read_secrets_file(&state.config.secrets_path).unwrap();
        assert!(reread.addons.contains_key("my-aio"));

        // Every read surface shows id/label/origin only.
        for path in [
            "/api/v1/setup/addons",
            "/api/v1/diagnostics",
            "/health",
            "/api/v1/setup/status",
        ] {
            let response = admin(client.get(url(path))).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_no_addon_secret(path, &response.text().await.unwrap());
        }
        let health: serde_json::Value = client
            .get(url("/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["custom_addon_count"], 1);
        let listing: velvet_proto::SetupAddonsResponse =
            admin(client.get(url("/api/v1/setup/addons")))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
        assert!(listing.builtin_scrapers);
        assert_eq!(listing.max_addons, velvet_plugins::MAX_ADDONS);
        assert_eq!(listing.addons[0].name, "My AIO");

        // Rename without resending the URL keeps the stored URL.
        let renamed = admin(client.post(url("/api/v1/setup/addons")))
            .json(&json!({"id": "my-aio", "name": "AIOStreams", "timeout_ms": 8000, "validate": false}))
            .send()
            .await
            .unwrap();
        assert_eq!(renamed.status(), StatusCode::OK);
        let addon = state.configured_addon("my-aio").unwrap();
        assert_eq!(addon.name.as_deref(), Some("AIOStreams"));
        assert_eq!(addon.timeout_ms, Some(8000));
        assert!(addon.url.contains(ADDON_SECRET));

        // Refusals: fixed messages, never the submitted URL.
        for (body, status, code) in [
            (
                json!({"name": "lan", "url": format!("http://192.168.1.5:8000/{ADDON_SECRET}"), "validate": false}),
                StatusCode::BAD_REQUEST,
                "INVALID_ADDON",
            ),
            (
                json!({"name": "loop", "url": format!("https://127.0.0.1/{ADDON_SECRET}"), "validate": false}),
                StatusCode::BAD_REQUEST,
                "INVALID_ADDON",
            ),
            (
                json!({"name": "q", "url": format!("https://q.example.com/x?key={ADDON_SECRET}"), "validate": false}),
                StatusCode::BAD_REQUEST,
                "INVALID_ADDON",
            ),
            (
                json!({"id": "torrentio", "url": format!("https://t.example.com/{ADDON_SECRET}"), "validate": false}),
                StatusCode::BAD_REQUEST,
                "INVALID_ADDON",
            ),
            (
                json!({"id": "Bad Id", "url": format!("https://t.example.com/{ADDON_SECRET}"), "validate": false}),
                StatusCode::BAD_REQUEST,
                "INVALID_ADDON",
            ),
            (
                json!({"name": "slow", "url": format!("https://s.example.com/{ADDON_SECRET}"), "timeout_ms": 60000, "validate": false}),
                StatusCode::BAD_REQUEST,
                "INVALID_ADDON",
            ),
            (
                json!({"name": "nourl", "validate": false}),
                StatusCode::BAD_REQUEST,
                "INVALID_ADDON",
            ),
            (
                json!({"id": "missing", "clear": true}),
                StatusCode::NOT_FOUND,
                "ADDON_NOT_FOUND",
            ),
            (
                json!({"id": "my-aio", "clear": true, "url": addon_url}),
                StatusCode::BAD_REQUEST,
                "INVALID_ADDON",
            ),
        ] {
            let response = admin(client.post(url("/api/v1/setup/addons")))
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), status, "{body}");
            let text = response.text().await.unwrap();
            assert_no_addon_secret("error", &text);
            assert_eq!(
                serde_json::from_str::<ApiErrorBody>(&text).unwrap().code,
                code,
                "{text}"
            );
        }
        let lan_check = admin(client.post(url("/api/v1/setup/addons/validate")))
            .json(&json!({"url": format!("http://10.0.0.2/{ADDON_SECRET}")}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            lan_check.status(),
            StatusCode::BAD_REQUEST,
            "caller URLs are always public scope"
        );
        assert_no_addon_secret("validate error", &lan_check.text().await.unwrap());

        // Host-managed (LAN opt-in, written on the host) addons are read-only over HTTP.
        let mut secrets = crate::config::read_secrets_file(&state.config.secrets_path).unwrap();
        crate::config::set_addon(
            &mut secrets,
            "homecomet",
            velvet_plugins::AddonSecret {
                url: format!("http://192.168.1.20:8000/{ADDON_SECRET}"),
                allow_private_network: true,
                ..Default::default()
            },
        );
        crate::config::write_secrets_atomic(&state.config.secrets_path, &secrets).unwrap();
        assert_eq!(
            admin(client.post(url("/api/v1/admin/reload")))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        for body in [
            json!({"id": "homecomet", "clear": true}),
            json!({"id": "homecomet", "url": "https://evil.example.com/x", "validate": false}),
            json!({"id": "homecomet", "name": "renamed", "validate": false}),
        ] {
            let response = admin(client.post(url("/api/v1/setup/addons")))
                .json(&body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::CONFLICT, "{body}");
            assert_eq!(
                response.json::<ApiErrorBody>().await.unwrap().code,
                "ADDON_MANAGED_ON_HOST"
            );
        }
        let home = state.configured_addon("homecomet").unwrap();
        assert!(home.allow_private_network && home.url.starts_with("http://192.168.1.20:8000/"));

        // A derived id only ever creates: a second "My AIO" gets its own id
        // and the first addon's URL is untouched; reserved names get a suffix.
        let second = admin(client.post(url("/api/v1/setup/addons")))
            .json(&json!({"name": "AIOStreams", "url": "https://other.example.com/OTHERBLOB/manifest.json", "validate": false}))
            .send()
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::OK);
        let second: velvet_proto::SetupAddonUpdateResponse = second.json().await.unwrap();
        assert_eq!(second.id, "aiostreams");
        let third: velvet_proto::SetupAddonUpdateResponse = admin(client.post(url("/api/v1/setup/addons")))
            .json(&json!({"name": "AIOStreams", "url": "https://third.example.com/THIRDBLOB", "validate": false}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(third.id, "aiostreams-2");
        assert!(
            state
                .configured_addon("aiostreams")
                .unwrap()
                .url
                .contains("OTHERBLOB")
        );
        assert!(
            state
                .configured_addon("my-aio")
                .unwrap()
                .url
                .contains(ADDON_SECRET)
        );
        let reserved: velvet_proto::SetupAddonUpdateResponse = admin(client.post(url("/api/v1/setup/addons")))
            .json(&json!({"name": "Torrentio", "url": "https://torrentio.example.org/opts", "validate": false}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(reserved.id, "torrentio-2");
        // An addon kept in memory only (persist=false) can still be removed.
        let memory: velvet_proto::SetupAddonUpdateResponse = admin(client.post(url("/api/v1/setup/addons")))
            .json(&json!({"name": "Temp", "url": "https://temp.example.com/x", "validate": false, "persist": false}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!memory.persisted);
        let removed = admin(client.post(url("/api/v1/setup/addons")))
            .json(&json!({"id": "temp", "clear": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(removed.status(), StatusCode::OK);
        assert!(state.configured_addon("temp").is_none());
        for id in ["aiostreams", "aiostreams-2", "torrentio-2"] {
            let response = admin(client.post(url("/api/v1/setup/addons")))
                .json(&json!({"id": id, "clear": true}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{id}");
        }

        // Probes are budgeted (they make outbound requests), and
        // diagnostics probe=1 draws from the same budget.
        while state.allow_addon_probe() {}
        let report: velvet_proto::DiagnosticsReport =
            admin(client.get(url("/api/v1/diagnostics?probe=1")))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
        assert!(
            report
                .addons
                .iter()
                .all(|a| a.status != velvet_proto::ProviderStatus::Unreachable
                    && a.status != velvet_proto::ProviderStatus::Ok),
            "no addon is probed once the budget is spent: {:?}",
            report.addons
        );
        let limited = admin(client.post(url("/api/v1/setup/addons/validate")))
            .json(&json!({"url": addon_url}))
            .send()
            .await
            .unwrap();
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            limited.json::<ApiErrorBody>().await.unwrap().code,
            "RATE_LIMITED"
        );

        let removed = admin(client.post(url("/api/v1/setup/addons")))
            .json(&json!({"id": "my-aio", "clear": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(removed.status(), StatusCode::OK);
        assert!(
            removed
                .json::<velvet_proto::SetupAddonUpdateResponse>()
                .await
                .unwrap()
                .removed
        );
        let on_disk = std::fs::read_to_string(&state.config.secrets_path).unwrap();
        assert!(
            !on_disk.contains("my-aio")
                && on_disk.contains("homecomet")
                && on_disk.contains("tmdb-key-123456")
        );
        assert_eq!(state.plugins.active_addon_count(), 1);
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_public_addon_transport_errors_confirm_wan_and_busy_allows_fallback() {
        use velvet_plugins::{AddonError, NetworkScope::*, PlaybackError::*};
        assert!(public_addon_transport(
            Some(Public),
            Addon(AddonError::Network)
        ));
        assert!(!public_addon_transport(
            Some(PrivateOptIn),
            Addon(AddonError::Timeout(1000))
        ));
        for error in [
            UnsafeTarget,
            LeaksSecret,
            NoRedirect,
            Addon(AddonError::Blocked),
        ] {
            assert!(!public_addon_transport(Some(Public), error));
        }
        for (code, fallback) in [
            ("RESOLVE_BUSY", SourceFallback::Continue),
            ("MISSING_DEBRID_KEY", SourceFallback::Stop),
        ] {
            let e = WatchResolveError::from(coded_error(
                StatusCode::SERVICE_UNAVAILABLE,
                code,
                "busy",
                None,
            ));
            assert_eq!(e.fallback, fallback);
        }
    }

    #[tokio::test]
    async fn bound_supplier_reports_remaining_budget_cooldown_without_dispatch() {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let id = "torbox";
        state
            .preflight
            .budget
            .penalize(id, std::time::Duration::from_secs(50));
        let now = tokio::time::Instant::now();
        let Err(PlayFailure::Provider(err, meter)) = resolve_debrid_budgeted(
            &state,
            id,
            &"a".repeat(40),
            &velvet_plugins::FileSelector::Best(None),
            now,
            state.plugins.provider_generation(),
        )
        .await
        else {
            panic!("expected provider cooldown")
        };
        let e = provider_error(&state, id, &err, *meter);
        assert_eq!(e.1.code, "PROVIDER_RATE_LIMITED");
        let fields = e.2.unwrap();
        assert_eq!(fields["provider"], id);
        assert_eq!(fields["skip_provider"], true);
        assert!((1..=50).contains(&fields["retry_after"].as_u64().unwrap()));
    }

    #[test]
    fn account_failures_never_trigger_wan_confirmation_and_backoff_survives_serialization() {
        for code in [
            "PROVIDER_AUTH_FAILED",
            "PROVIDER_EXPIRED",
            "RESOLVE_BUSY",
            "UPSTREAM_ERROR",
        ] {
            assert!(!is_upstream_transport_api_error(&coded_error(
                StatusCode::BAD_GATEWAY,
                code,
                "error",
                None
            )));
        }
        let response = coded_error(
            StatusCode::TOO_MANY_REQUESTS,
            "PROVIDER_RATE_LIMITED",
            "wait",
            None,
        )
        .with_fields(json!({"retry_after":42,"retry_after_secs":42}))
        .into_response();
        assert_eq!(response.headers()[header::RETRY_AFTER], "42");
    }

    #[tokio::test]
    async fn resolve_scrapes_a_lan_opt_in_addon_end_to_end_without_leaking_it() {
        use axum::{
            Json as AxumJson, Router as AxumRouter, extract::Path as AxumPath,
            routing::get as axum_get,
        };
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        let addon = AxumRouter::new()
            .route(
                "/{blob}/manifest.json",
                axum_get(|| async { AxumJson(json!({"id": "comet", "name": "Home Comet", "resources": ["stream"]})) }),
            )
            .route(
                "/{blob}/stream/movie/{id}",
                axum_get(move |AxumPath((blob, id)): AxumPath<(String, String)>| {
                    let counter = counter.clone();
                    async move {
                        counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        assert_eq!((blob.as_str(), id.as_str()), (ADDON_SECRET, "tt0133093.json"));
                        AxumJson(json!({"streams": [{
                            "name": "[RD+] Comet\n2160p",
                            "description": "📄 The.Matrix.1999.2160p.UHD.BluRay.x265-GRP.mkv\n💾 20 GB 👤 50",
                            "infoHash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                            "url": format!("http://127.0.0.1/playback/{ADDON_SECRET}/aaaa"),
                        }, {"name": "notice", "url": format!("http://127.0.0.1/{ADDON_SECRET}")}]}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addon_base = format!(
            "http://{}/{ADDON_SECRET}/manifest.json",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move { axum::serve(listener, addon).await.unwrap() });

        let (base, state, dir) = test_server().await;
        let mut secrets = crate::config::read_secrets_file(&state.config.secrets_path).unwrap();
        crate::config::set_addon(
            &mut secrets,
            "homecomet",
            velvet_plugins::AddonSecret {
                url: addon_base.clone(),
                allow_private_network: true,
                ..Default::default()
            },
        );
        // The same LAN URL without the host opt-in is listed as invalid and never fetched.
        crate::config::set_addon(
            &mut secrets,
            "nolan",
            velvet_plugins::AddonSecret {
                url: addon_base,
                ..Default::default()
            },
        );
        crate::config::write_secrets_atomic(&state.config.secrets_path, &secrets).unwrap();
        state.reload_secrets_from_disk().unwrap();
        state.plugins.set_builtin_scrapers(false);

        let client = reqwest::Client::new();
        let response = client
            .post(format!("{base}/api/v1/streams/resolve"))
            .json(&json!({
                "media_id": "movie:603",
                "ids": {"tmdb": 603, "imdb": "tt0133093"},
                "kind": "movie",
                "title": "The Matrix",
                "year": 1999,
                "season": null,
                "episode": null,
                "device_id": null
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let text = response.text().await.unwrap();
        assert_no_addon_secret("resolve response", &text);
        let resolved: velvet_proto::StreamResolveResponse = serde_json::from_str(&text).unwrap();
        assert_eq!(resolved.candidates.len(), 1);
        let candidate = &resolved.candidates[0];
        assert_eq!(candidate.provider, "homecomet");
        assert_eq!(candidate.direct_url, None);
        assert!(
            !candidate.cached,
            "the addon's [RD+] marker is not Velvet's debrid cache"
        );
        assert!(resolved.auto_play.is_none());
        assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 1);

        // A home video on the viewer's own server is asked for by its item id. No
        // addon hears of it, even when the client is mistaken about its ids.
        let home_video = format!("adapter:den.{}", "0".repeat(32));
        let response = client
            .post(format!("{base}/api/v1/streams/resolve"))
            .json(&json!({
                "media_id": home_video,
                "ids": {"tmdb": 603, "imdb": "tt0133093"},
                "kind": "movie",
                "title": "Our wedding",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let resolved: velvet_proto::StreamResolveResponse = response.json().await.unwrap();
        assert!(resolved.candidates.is_empty(), "{:?}", resolved.candidates);
        assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 1);

        let report = state.plugins.probe_addons().await;
        let status = |id: &str| report.iter().find(|a| a.id == id).unwrap().status;
        assert_eq!(status("homecomet"), velvet_proto::ProviderStatus::Ok);
        assert_eq!(status("nolan"), velvet_proto::ProviderStatus::Invalid);
        assert_no_addon_secret("probe", &serde_json::to_string(&report).unwrap());
        server.abort();
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_failed_play_stops_the_account_snapshot_serving_its_hash_at_once() {
        use velvet_plugins::{AccountHash, CacheAnswer, HashPage};
        let (_base, state, dir) = test_server().await;
        let hash = "e".repeat(40);
        let generation = state.plugins.provider_generation();
        let accounts = &state.preflight.accounts;
        // Sweeps in the past: one completed 20 minutes ago, one started 9.
        let t0 = chrono::Utc::now() - chrono::Duration::minutes(20);
        let page = HashPage {
            hashes: vec![AccountHash {
                info_hash: hash.clone(),
                state: CacheAnswer::Ready,
                account_ref: None,
            }],
            has_more: false,
            next_cursor: None,
        };
        let tick = accounts.claim("realdebrid", generation, t0).unwrap();
        accounts.publish("realdebrid", generation, tick.sweep_started, &page, t0);
        accounts.release("realdebrid", generation, false, t0);
        assert!(
            accounts
                .ready_since("realdebrid", &hash, generation, chrono::Utc::now())
                .is_some()
        );
        // A later sweep is in flight when the play fails.
        let late = accounts.claim("realdebrid", generation, t0 + chrono::Duration::minutes(11));

        // An uppercase spelling of the same hash: canonicalized before eviction.
        // A late failure under older credentials evicts nothing.
        forget_failed_play(&state, "realdebrid", &hash, generation.wrapping_sub(1)).await;
        assert!(
            accounts
                .ready_since("realdebrid", &hash, generation, chrono::Utc::now())
                .is_some()
        );
        forget_failed_play(&state, "realdebrid", &hash.to_uppercase(), generation).await;
        assert_eq!(
            accounts.ready_since("realdebrid", &hash, generation, chrono::Utc::now()),
            None
        );
        assert!(late.is_some(), "the snapshot is due a refresh sweep");
        if let Some(late) = late {
            accounts.publish(
                "realdebrid",
                generation,
                late.sweep_started,
                &page,
                chrono::Utc::now(),
            );
            accounts.release("realdebrid", generation, false, chrono::Utc::now());
            assert_eq!(
                accounts.ready_since("realdebrid", &hash, generation, chrono::Utc::now()),
                None,
                "a sweep that started before the failure cannot resurrect the hash"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Keep the codes, statuses and viewer messages stable across clients.
    #[test]
    fn addon_playback_errors_use_the_planned_codes_statuses_and_messages() {
        use velvet_plugins::{AddonError, PlaybackError as E, Refusal, Unsupported};
        const FAILED: &str = "The addon couldn't play this.";
        let rows: &[(E, u16, &str, Option<&str>)] = &[
            (
                E::Refused(Refusal::NotReady),
                409,
                "ADDON_NOT_READY",
                Some(
                    "The addon is still fetching this. Try again in a minute, or pick another source.",
                ),
            ),
            (
                E::Refused(Refusal::RateLimited),
                429,
                "ADDON_RATE_LIMITED",
                Some("The addon or its provider hit a limit."),
            ),
            (
                E::RetryPaused,
                429,
                "ADDON_RETRY_PAUSED",
                Some(
                    "This addon just failed twice for this title. Velvet paused retries for a few minutes.",
                ),
            ),
            (
                E::Refused(Refusal::Account),
                502,
                "ADDON_ACCOUNT",
                Some("The addon's account was rejected. Check the addon's settings."),
            ),
            (
                E::Refused(Refusal::SourceGone),
                502,
                "ADDON_SOURCE_GONE",
                Some("This source is missing or incomplete. Pick another."),
            ),
            (
                E::Unsupported(Unsupported::SelfServed),
                502,
                "ADDON_STREAM_UNSUPPORTED",
                Some("Velvet can't relay video from this address. Pick another source."),
            ),
            (
                E::Unsupported(Unsupported::NotSeekable),
                502,
                "ADDON_STREAM_UNSUPPORTED",
                Some("This stream can't seek."),
            ),
            (
                E::Refused(Refusal::NotAVideo),
                502,
                "ADDON_STREAM_UNSUPPORTED",
                Some("That entry isn't a video."),
            ),
            (
                E::BaseUrlMismatch,
                502,
                "ADDON_BASE_URL_MISMATCH",
                Some(
                    "This addon serves video from a different address than the one Velvet was given. Add it to Velvet under the address AIOStreams itself uses.",
                ),
            ),
            (
                E::P2pRefused,
                409,
                "ADDON_P2P_REFUSED",
                Some(
                    "This stream would download a torrent on the addon's own connection. Velvet doesn't play those unless you allow it.",
                ),
            ),
            (
                E::Refused(Refusal::Failed),
                502,
                "ADDON_PLAYBACK_FAILED",
                Some(FAILED),
            ),
            (E::NoRedirect, 502, "ADDON_PLAYBACK_FAILED", Some(FAILED)),
            (E::UnsafeTarget, 502, "ADDON_PLAYBACK_FAILED", Some(FAILED)),
            (E::LeaksSecret, 502, "ADDON_PLAYBACK_FAILED", Some(FAILED)),
            (
                E::Addon(AddonError::Status(404)),
                502,
                "ADDON_PLAYBACK_FAILED",
                Some(FAILED),
            ),
            (
                E::Addon(AddonError::Network),
                502,
                "ADDON_PLAYBACK_FAILED",
                Some(FAILED),
            ),
            // Unchanged codes keep their own text.
            (E::Expired, 410, "PLAYBACK_EXPIRED", None),
            (E::AddonChanged, 410, "PLAYBACK_EXPIRED", None),
            (E::Busy, 503, "ADDON_PLAYBACK_BUSY", None),
            // A relayed file that became another file reads as gone.
            (
                E::SourceChanged,
                502,
                "ADDON_SOURCE_GONE",
                Some("This source is missing or incomplete. Pick another."),
            ),
        ];
        for (err, status, code, message) in rows {
            let ApiError(got_status, body, _) = playback_error(*err);
            assert_eq!(
                (got_status.as_u16(), body.code.as_str()),
                (*status, *code),
                "{err:?}"
            );
            match message {
                Some(message) => assert_eq!(body.error, *message, "{err:?}"),
                None => assert_eq!(body.error, err.to_string(), "{err:?}"),
            }
        }
    }

    /// "What a failure does to the next source", row for row. Each wire
    /// code lands in exactly one row, whatever HTTP status it carries.
    #[test]
    fn each_addon_playback_error_code_has_one_fallback_policy() {
        use velvet_plugins::{AddonError, PlaybackError as E, Refusal, Unsupported};
        let policy = |code: &str| match code {
            "ADDON_RATE_LIMITED"
            | "ADDON_RETRY_PAUSED"
            | "ADDON_ACCOUNT"
            | "ADDON_BASE_URL_MISMATCH"
            | "PLAYBACK_EXPIRED" => SourceFallback::SkipAddon,
            "ADDON_NOT_READY"
            | "ADDON_SOURCE_GONE"
            | "ADDON_STREAM_UNSUPPORTED"
            | "ADDON_P2P_REFUSED"
            | "ADDON_PLAYBACK_FAILED" => SourceFallback::OneMoreFromAddon,
            "ADDON_PLAYBACK_BUSY" => SourceFallback::Stop,
            other => panic!("no row for {other}"),
        };
        let mut seen = std::collections::BTreeSet::new();
        for err in [
            E::Expired,
            E::AddonChanged,
            E::Busy,
            E::RetryPaused,
            E::BaseUrlMismatch,
            E::P2pRefused,
            E::NoRedirect,
            E::UnsafeTarget,
            E::LeaksSecret,
            E::Refused(Refusal::NotReady),
            E::Refused(Refusal::RateLimited),
            E::Refused(Refusal::Account),
            E::Refused(Refusal::SourceGone),
            E::Refused(Refusal::NotAVideo),
            E::Refused(Refusal::Failed),
            E::Unsupported(Unsupported::SelfServed),
            E::Unsupported(Unsupported::NotSeekable),
            E::SourceChanged,
            E::Addon(AddonError::Status(500)),
            E::Addon(AddonError::Network),
        ] {
            let ApiError(_, body, _) = playback_error(err);
            assert_eq!(playback_fallback(err), policy(&body.code), "{err:?}");
            seen.insert(body.code);
        }
        assert_eq!(
            seen.len(),
            11,
            "every code of the table is covered: {seen:?}"
        );
        // The policy is the error's meaning, not its status: 429 skips the
        // addon and 409 does not stop the queue, which a status rule got
        // backwards.
        assert_eq!(
            playback_error(E::Refused(Refusal::NotReady)).status(),
            StatusCode::CONFLICT
        );
        // Sources that are not addon tickets keep their old rule.
        let stop = |status| WatchResolveError::from(api_error(status, "x")).fallback;
        assert_eq!(stop(StatusCode::SERVICE_UNAVAILABLE), SourceFallback::Stop);
        assert_eq!(stop(StatusCode::GONE), SourceFallback::Stop);
        assert_eq!(stop(StatusCode::BAD_GATEWAY), SourceFallback::Continue);
        assert_eq!(
            stop(StatusCode::TOO_MANY_REQUESTS),
            SourceFallback::Continue
        );
    }

    #[tokio::test]
    async fn debrid_mode_addon_streams_play_through_brain_tickets_end_to_end() {
        use axum::{
            Json as AxumJson, Router as AxumRouter, extract::Path as AxumPath,
            response::IntoResponse as _, routing::get as axum_get,
        };
        const CDN: &str = "https://abc.download.example-debrid.com/d/XYZ/The.Matrix.1999.2160p.mkv";
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let link_base = format!("{origin}/{ADDON_SECRET}/playback");
        let addon = AxumRouter::new()
            .route(
                "/{blob}/stream/movie/{id}",
                axum_get(move |AxumPath((_blob, _id)): AxumPath<(String, String)>| {
                    let link_base = link_base.clone();
                    async move {
                        AxumJson(json!({"streams": [
                            {"name": "[RD+] Comet\n2160p", "description": "📄 The.Matrix.1999.2160p.UHD.BluRay.x265-GRP.mkv\n💾 20 GB", "url": format!("{link_base}/redirect")},
                            {"name": "[RD+] Comet\n1080p", "description": "📄 The.Matrix.1999.1080p.BluRay.x264-GRP.mkv\n💾 8 GB", "url": format!("{link_base}/proxy")},
                        ]}))
                    }
                }),
            )
            .route(
                "/{blob}/playback/redirect",
                axum_get(|| async { (StatusCode::FOUND, [(header::LOCATION, CDN)]).into_response() }),
            )
            // The addon serving the film itself: a seekable range answer.
            .route(
                "/{blob}/playback/proxy",
                axum_get(|| async {
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [
                            (header::CONTENT_TYPE, "video/x-matroska"),
                            (header::CONTENT_RANGE, "bytes 0-0/8589934592"),
                        ],
                        "v",
                    )
                        .into_response()
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, addon).await.unwrap() });

        let (base, state, dir) = test_server().await;
        let mut secrets = crate::config::read_secrets_file(&state.config.secrets_path).unwrap();
        crate::config::set_addon(
            &mut secrets,
            "homecomet",
            velvet_plugins::AddonSecret {
                url: format!("{origin}/{ADDON_SECRET}/manifest.json"),
                allow_private_network: true,
                ..Default::default()
            },
        );
        crate::config::write_secrets_atomic(&state.config.secrets_path, &secrets).unwrap();
        state.reload_secrets_from_disk().unwrap();
        state.plugins.set_builtin_scrapers(false);

        let client = reqwest::Client::new();
        let text = client
            .post(format!("{base}/api/v1/streams/resolve"))
            .json(&json!({
                "media_id": "movie:603", "ids": {"tmdb": 603, "imdb": "tt0133093"}, "kind": "movie",
                "title": "The Matrix", "year": 1999, "season": null, "episode": null, "device_id": null
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_no_addon_secret("resolve response", &text);
        let resolved: velvet_proto::StreamResolveResponse = serde_json::from_str(&text).unwrap();
        assert_eq!(resolved.candidates.len(), 2, "{text}");
        let pick = |res: &str| {
            resolved
                .candidates
                .iter()
                .find(|c| c.raw_title.contains(res))
                .unwrap()
                .clone()
        };
        let uhd = pick("2160p");
        assert!(
            uhd.id.starts_with("homecomet:play:")
                && uhd.direct_url.is_none()
                && uhd.info_hash.is_none()
        );
        assert!(
            uhd.cached,
            "the addon's [RD+] describes the account that plays its own links"
        );
        let auto = resolved
            .auto_play
            .as_ref()
            .expect("a cached, positively ranked debrid link auto-plays");
        assert!(auto.id.starts_with("homecomet:play:"));

        // Exactly what the TV posts: the flat stream_id plus the candidate.
        let play = |candidate: &velvet_proto::StreamCandidate| {
            client
                .post(format!("{base}/api/v1/streams/play"))
                .json(&json!({"media_id": "movie:603", "stream_id": candidate.id, "candidate": candidate}))
                .send()
        };
        let response = play(&uhd).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let text = response.text().await.unwrap();
        assert_no_addon_secret("play response", &text);
        let played: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(played["direct_url"], CDN);
        assert_eq!(
            played["filename"],
            "The.Matrix.1999.2160p.UHD.BluRay.x265-GRP.mkv"
        );

        // The addon serves the 1080p stream itself: the brain relays it,
        // and the TV gets a brain URL in the shape of an adapter play.
        let proxy = play(&pick("1080p")).await.unwrap();
        assert_eq!(proxy.status(), StatusCode::OK);
        let text = proxy.text().await.unwrap();
        assert_no_addon_secret("relayed play", &text);
        assert!(!text.contains(&origin), "the addon's address: {text}");
        let relayed: serde_json::Value = serde_json::from_str(&text).unwrap();
        let url = relayed["direct_url"].as_str().unwrap();
        assert!(
            url.starts_with(&format!("{base}/api/v1/addons/media/")) && url.contains("?t="),
            "{url}"
        );
        assert_eq!(relayed["headers"], json!([]));
        assert_eq!(relayed["size_bytes"], json!(8_589_934_592u64));
        assert_eq!(
            relayed["filename"],
            "The.Matrix.1999.1080p.BluRay.x264-GRP.mkv"
        );
        assert!(relayed.get("lan_stream_url").is_none());
        // Its size is known without asking the addon anything more.
        let head = client.head(url).send().await.unwrap();
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(
            head.headers()[header::CONTENT_LENGTH],
            "8589934592",
            "the size the addon's server reported"
        );

        // The play is recorded as what it is, not as a plain URL: a handle
        // with no URL or headers to fetch, forward or emit. Watch Here, a
        // handoff, a probe and the subtitle routes read it through the
        // plugin host, for as long as its relay is live.
        let playback_id = relayed["playback_id"].as_str().unwrap();
        let source = state
            .watch
            .source(playback_id)
            .expect("the play was recorded");
        assert!(matches!(
            source.origin(),
            crate::watch::SourceOrigin::Addon { .. }
        ));
        assert!(source.http().is_none());
        assert!(
            state.watch.upstream_allowed(&source).await,
            "its relay is live: a catch may read it"
        );
        let shown = format!("{source:?}");
        assert_no_addon_secret("the source record", &shown);
        assert!(
            !shown.contains(&origin) && !shown.contains("The.Matrix") && !shown.contains("://"),
            "{shown}"
        );
        // This addon answers every range with the classifier's one byte,
        // so nothing of the file can be read: the probe finds nothing, and
        // the source is left as it was, with a name that says what it is.
        assert!(crate::plans::probe_source(&state, &source).await.is_none());
        assert_eq!(source.content_type(), "video/x-matroska");
        // (A session that is gone ends its streams: this one stays.)
        let (_session, session_cancel) = tokio::sync::watch::channel(false);
        let session_ctx = || crate::watch::proxy::RelayCtx {
            client: state.watch.client(),
            allow_private: true,
            shutdown: state.watch.shutdown_rx(),
            session_cancel: session_cancel.clone(),
            lease_hold: None,
            source_stop: None,
            supervised_reader: false,
        };
        // A `HEAD` is answered from the size pinned at resolve time, and a
        // range that is not the one asked for is refused.
        let described = crate::watch::proxy::relay(
            session_ctx(),
            &source,
            crate::watch::proxy::ByteRange::Full,
            true,
            source.content_type(),
            |_| {},
        )
        .await;
        assert_eq!(described.status(), StatusCode::OK);
        assert_eq!(described.headers()[header::CONTENT_LENGTH], "8589934592");
        let unread = crate::watch::proxy::relay(
            session_ctx(),
            &source,
            crate::watch::proxy::ByteRange::Span(0, 1023),
            false,
            source.content_type(),
            |_| {},
        )
        .await;
        assert_eq!(unread.status(), StatusCode::BAD_GATEWAY);
        state.adapters.relay_limits.assert_idle();

        // One stream's play says nothing about the addon's others: they are
        // still listed and the debrid link still plays, with no restart.
        let text = client
            .post(format!("{base}/api/v1/streams/resolve"))
            .json(&json!({
                "media_id": "movie:603", "ids": {"tmdb": 603, "imdb": "tt0133093"}, "kind": "movie",
                "title": "The Matrix", "year": 1999, "season": null, "episode": null, "device_id": null
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let again: velvet_proto::StreamResolveResponse = serde_json::from_str(&text).unwrap();
        assert_eq!(again.candidates.len(), 2, "{text}");
        let replay = play(&uhd).await.unwrap();
        assert_eq!(replay.status(), StatusCode::OK);
        assert_eq!(
            replay.json::<serde_json::Value>().await.unwrap()["direct_url"],
            CDN
        );

        // Reconfiguring the addon invalidates tickets minted for the old URL.
        crate::config::set_addon(
            &mut secrets,
            "homecomet",
            velvet_plugins::AddonSecret {
                url: format!("{origin}/OTHERCONFIGOTHERCONFIG"),
                allow_private_network: true,
                ..Default::default()
            },
        );
        crate::config::write_secrets_atomic(&state.config.secrets_path, &secrets).unwrap();
        state.reload_secrets_from_disk().unwrap();
        let stale = play(&uhd).await.unwrap();
        assert_eq!(stale.status(), StatusCode::GONE);
        assert_eq!(
            stale.json::<ApiErrorBody>().await.unwrap().code,
            "PLAYBACK_EXPIRED"
        );
        server.abort();
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn setup_routes_scope_credentials_and_embed_the_remote() {
        let (base, state, dir) = test_server_with(|config| {
            config.require_auth = true;
            config.web_remote_dir = config.data_dir.join("missing-remote");
        })
        .await;
        let client = reqwest::Client::new();
        let url = |path: &str| format!("{base}{path}");
        let get = |path: &str| client.get(url(path));
        let post = |path: &str| client.post(url(path));
        let index: serde_json::Value = get("/api/v1").send().await.unwrap().json().await.unwrap();
        assert_eq!(index["api_version"], "v1");
        assert!(
            index["routes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|route| route["path"] == "/api/v1/admin/reload")
        );
        let open: velvet_proto::SetupStatusResponse = get("/api/v1/setup/status")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(open.needs_setup);
        assert_eq!(open.slots.len(), 7);
        let denied = get("/api/v1/diagnostics")
            .header("x-forwarded-for", "127.0.0.1")
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            denied.json::<ApiErrorBody>().await.unwrap().code,
            "SETUP_TOKEN_REQUIRED"
        );
        let rebound = post("/api/v1/setup/token")
            .header("host", "attacker.example")
            .send()
            .await
            .unwrap();
        assert_eq!(rebound.status(), StatusCode::FORBIDDEN);
        let csrf = post("/api/v1/setup/token")
            .header("origin", "https://attacker.example")
            .header(&ADMIN_HEADER, &state.admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(csrf.status(), StatusCode::FORBIDDEN);

        let minted = post("/api/v1/setup/token")
            .header(&ADMIN_HEADER, &state.admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(minted.headers()[header::CACHE_CONTROL], "no-store");
        let setup: velvet_proto::SetupTokenResponse = minted.json().await.unwrap();
        assert_eq!(setup.expires_in_secs, 900);
        assert_eq!(
            setup.setup_url,
            format!("{base}/remote#setup?token={}", setup.token)
        );
        let via_setup = |req: reqwest::RequestBuilder| {
            req.header("x-forwarded-for", "203.0.113.4")
                .header(&admin::SETUP_HEADER, &setup.token)
        };
        assert_eq!(
            via_setup(post("/api/v1/setup/token"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            via_setup(get("/api/v1/devices"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            via_setup(get("/api/v1/home"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            via_setup(post("/api/v1/setup/secrets"))
                .header("origin", "http://127.0.0.1:9999")
                .json(&json!({"slot": "tmdb", "value": "x"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        const KEY: &str = "sentinel-provider-key-never-echo";
        let update = via_setup(post("/api/v1/setup/secrets"))
            .json(&json!({"slot": "tmdb", "value": KEY}))
            .send()
            .await
            .unwrap();
        assert_eq!(update.status(), StatusCode::OK);
        assert!(!update.text().await.unwrap().contains(KEY));
        assert!(state.has_secret("tmdb"));
        assert_eq!(
            state.plugins.secrets_snapshot().tmdb_api_key.as_deref(),
            Some(KEY)
        );
        let malformed = via_setup(post("/api/v1/setup/secrets"))
            .json(&json!({"slot": "tmdb"}))
            .send()
            .await
            .unwrap();
        assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
        assert!(state.has_secret("tmdb"));
        let bad_slot = via_setup(post("/api/v1/setup/secrets"))
            .json(&json!({"slot": KEY, "value": KEY}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_slot.status(), StatusCode::BAD_REQUEST);
        let err: ApiErrorBody = bad_slot.json().await.unwrap();
        assert_eq!(err.code, "INVALID_SLOT");
        assert!(!err.error.contains(KEY));

        let bad_reload = r#"tmdb_api_key = "broken"#;
        std::fs::write(&state.config.secrets_path, bad_reload).unwrap();
        let reload = via_setup(post("/api/v1/admin/reload"))
            .send()
            .await
            .unwrap();
        assert_eq!(reload.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(state.has_secret("tmdb"));
        std::fs::write(&state.config.secrets_path, "realdebrid_api_key = 'other'").unwrap();
        assert_eq!(
            via_setup(post("/api/v1/admin/reload"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert!(!state.has_secret("tmdb"));
        let report = via_setup(get("/api/v1/diagnostics")).send().await.unwrap();
        assert_eq!(report.status(), StatusCode::OK);
        let report_text = report.text().await.unwrap();
        assert!(!report_text.contains(KEY));
        let report: velvet_proto::DiagnosticsReport = serde_json::from_str(&report_text).unwrap();
        assert!(report.slots.iter().any(|slot| slot.slot == "realdebrid"
            && slot.status == velvet_proto::ProviderStatus::Unchecked));

        let fallback = get("/remote/").send().await.unwrap();
        assert_eq!(fallback.status(), StatusCode::OK);
        assert_eq!(fallback.headers()[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(fallback.headers()[header::CACHE_CONTROL], "no-store");
        assert!(fallback.text().await.unwrap().contains("wordmark-svg"));
        let asset = get("/remote/fonts/plus-jakarta-sans-regular.woff2")
            .send()
            .await
            .unwrap();
        assert_eq!(asset.headers()[header::CONTENT_TYPE], "font/woff2");
        assert_eq!(
            asset.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert!(asset.bytes().await.unwrap().starts_with(b"wOF2"));

        let cors = client
            .request(Method::OPTIONS, url("/api/v1/setup/secrets"))
            .header(header::ORIGIN, "http://localhost")
            .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
            .header(
                header::ACCESS_CONTROL_REQUEST_HEADERS,
                "x-velvet-setup-token",
            )
            .send()
            .await
            .unwrap();
        let allowed = cors.headers()[header::ACCESS_CONTROL_ALLOW_HEADERS]
            .to_str()
            .unwrap();
        assert!(allowed.contains("x-velvet-setup-token"));
        assert!(!allowed.contains(ADMIN_HEADER.as_str()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn loopback_proxy_cannot_access_pair_code_or_admin_routes() {
        let (base, state, dir) = test_server_with(|config| config.require_auth = true).await;
        let client = reqwest::Client::new();
        for forwarded in [false, true] {
            for (method, path) in [
                (Method::GET, "/api/v1/pairing"),
                (Method::POST, "/api/v1/setup/token"),
                (Method::GET, "/api/v1/diagnostics"),
            ] {
                let mut request = client
                    .request(method, format!("{base}{path}"))
                    .header(header::HOST, "public.example");
                if forwarded {
                    request = request.header("x-forwarded-for", "203.0.113.4");
                }
                let response = request.send().await.unwrap();
                assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
                assert!(!response.text().await.unwrap().contains("pair_code"));
            }
        }
        for credential in [None, Some(state.admin_token.as_str())] {
            let mut request = client.get(format!("{base}/api/v1/pairing"));
            if let Some(token) = credential {
                request = request
                    .header(&ADMIN_HEADER, token)
                    .header(header::FORWARDED, "for=203.0.113.4");
            }
            let response = request.send().await.unwrap();
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(
                response.json::<serde_json::Value>().await.unwrap()["pair_code"],
                ""
            );
        }
        for (method, path) in [
            (Method::POST, "/api/v1/setup/token"),
            (Method::GET, "/api/v1/diagnostics"),
            (Method::HEAD, "/api/v1/devices"),
        ] {
            for credential in [None, Some("0".repeat(64))] {
                let mut request = client.request(method.clone(), format!("{base}{path}"));
                if let Some(token) = credential {
                    request = request.header(&ADMIN_HEADER, token);
                }
                assert_eq!(
                    request.send().await.unwrap().status(),
                    StatusCode::UNAUTHORIZED
                );
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn tcp_requests_require_a_trusted_host() {
        let (base, state, dir) = test_server_with(|config| {
            config.tailscale_url = Some("https://velvet.example.ts.net".into());
        })
        .await;
        let client = reqwest::Client::new();
        for (host, expected) in [
            ("attacker.local".to_string(), StatusCode::FORBIDDEN),
            (
                format!("velvet-{}.local:7420", state.brain_id()),
                StatusCode::OK,
            ),
            ("living-room.localhost".to_string(), StatusCode::OK),
            ("100.64.0.1".to_string(), StatusCode::OK),
            ("velvet.example.ts.net".to_string(), StatusCode::OK),
        ] {
            let response = client
                .get(format!("{base}/health"))
                .header(header::HOST, &host)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{host}");
        }
        for header in ["", "Host: \r\n"] {
            let mut socket = tokio::net::TcpStream::connect(base.strip_prefix("http://").unwrap())
                .await
                .unwrap();
            socket
                .write_all(
                    format!("GET /health HTTP/1.1\r\n{header}Connection: close\r\n\r\n").as_bytes(),
                )
                .await
                .unwrap();
            let mut response = String::new();
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                socket.read_to_string(&mut response),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(
                response.starts_with("HTTP/1.1 400 ") || response.starts_with("HTTP/1.1 403 "),
                "{response}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn durable_setup_revokes_tokens_and_removes_first_run_link() {
        let (base, state, dir) = test_server_with(|config| {
            config.web_remote_dir = config.data_dir.clone();
        })
        .await;
        let link_file = state.write_first_run_setup_link().await.unwrap().unwrap();
        let link = std::fs::read_to_string(&link_file).unwrap();
        let token = link.split_once("#setup?token=").unwrap().1;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [&link_file, &dir.join("admin.token")] {
                assert_eq!(
                    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777,
                    0o600
                );
            }
        }
        let client = reqwest::Client::new();
        for name in [
            crate::config::ADMIN_TOKEN_FILE,
            crate::setup::FIRST_RUN_LINK,
        ] {
            let response = client
                .get(format!("{base}/remote/{name}"))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
        let update = |slot, persist| {
            client
                .post(format!("{base}/api/v1/setup/secrets"))
                .json(&json!({"slot": slot, "value": "test-key", "persist": persist}))
        };
        let diagnostics = || {
            client
                .get(format!("{base}/api/v1/diagnostics"))
                .header(&SETUP_HEADER, token)
        };

        // Loopback may configure an unconfigured open Brain, but cannot mint tokens.
        assert_eq!(
            update("tmdb", false)
                .header(header::FORWARDED, "for=203.0.113.4")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(matches!(
            state
                .exchange_pairing(
                    IpAddr::from([127, 0, 0, 1]),
                    &state.pairing_info().pair_code,
                    "TV",
                    EnrolledRole::Remote,
                )
                .await,
            Err(crate::PairingError::AuthDisabled)
        ));
        let bearer = "b".repeat(64);
        assert!(
            state
                .db
                .enroll_device(
                    &crate::sha256_hex(bearer.as_bytes()),
                    "Phone",
                    &EnrolledRole::Remote,
                    &state.pairing_info().pair_code,
                )
                .await
                .unwrap()
        );
        assert_eq!(
            client
                .post(format!("{base}/api/v1/setup/token"))
                .bearer_auth(bearer)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            update("tmdb", false).send().await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(
            update("realdebrid", false)
                .header(&SETUP_HEADER, token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert!(!state.needs_setup());
        state.persist_setup_completed_if_ready().await;
        assert!(!state.setup_ever_completed());
        assert!(state.db.kv_get("setup_completed").await.unwrap().is_none());
        assert!(link_file.exists());
        assert_eq!(diagnostics().send().await.unwrap().status(), StatusCode::OK);

        assert_eq!(
            update("tmdb", true)
                .header(&SETUP_HEADER, token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert!(
            !state.setup_ever_completed(),
            "volatile debrid key cannot complete setup"
        );
        assert_eq!(
            update("realdebrid", true)
                .header(&SETUP_HEADER, token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert!(state.setup_ever_completed());
        assert_eq!(
            state.db.kv_get("setup_completed").await.unwrap().as_deref(),
            Some("1")
        );
        assert!(!link_file.exists());
        assert_eq!(
            diagnostics().send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(state.write_first_run_setup_link().await.unwrap().is_none());

        state.update_secret_slot("tmdb", None, true).unwrap();
        assert!(state.needs_setup());
        assert_eq!(
            update("tmdb", true).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn live_device_ownership_protects_the_stored_profile() {
        let (base, state, dir) = test_server().await;
        let (owner, _owner_rx) = state.hub.connect().unwrap();
        let (other, _other_rx) = state.hub.connect().unwrap();
        let profile = DeviceProfile::fire_tv_aftdct31("tv");
        let mut replacement = profile.clone();
        replacement.name = "Replacement".into();
        let (left, right) = tokio::join!(
            state.register_device(profile.clone(), Some(owner), &ClientAccess::OpenLan),
            state.register_device(replacement.clone(), Some(other), &ClientAccess::OpenLan)
        );
        assert!(matches!(left.unwrap(), DeviceRegistration::Registered(_)));
        assert!(matches!(right.unwrap(), DeviceRegistration::Unavailable));
        let client = reqwest::Client::new();
        let returned: DeviceProfile = client
            .post(format!("{base}/api/v1/devices/register"))
            .json(&replacement)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(returned.name, profile.name);
        let stored = state.db.get_device("tv").await.unwrap().unwrap();
        assert_eq!(stored.name, profile.name);

        for invalid in ["é".repeat(65), "TV\n".into(), " ".into()] {
            replacement.name = invalid;
            let response = client
                .post(format!("{base}/api/v1/devices/register"))
                .json(&replacement)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn device_profile_overrides_survive_reconnect_and_legacy_telemetry_is_optional() {
        let (base, state, dir) = test_server().await;
        let client = reqwest::Client::new();
        let profile = DeviceProfile::fire_tv_aftdct31("tv-override");
        let register = || {
            client
                .post(format!("{base}/api/v1/devices/register"))
                .json(&profile)
        };
        // Android registrations omit the FEL capability. Keep the old shape in
        // the response until a client or an explicit override opts in.
        let registered = register().send().await.unwrap();
        assert_eq!(registered.status(), StatusCode::OK);
        let registered: serde_json::Value = registered.json().await.unwrap();
        assert!(registered.get("supports_dv_fel").is_none());
        let update = client
            .post(format!("{base}/api/v1/devices/tv-override/profile"))
            .header(&ADMIN_HEADER, &state.admin_token)
            .json(&json!({
                "name": "Den",
                "audio_output": "hdmi_earc",
                "max_bitrate_mbps": 100,
                "supports_dv_fel": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(update.status(), StatusCode::OK);
        let patched: DeviceProfile = update.json().await.unwrap();
        assert_eq!(patched.name, "Den");
        assert_eq!(patched.max_bitrate_mbps, 100);
        assert!(patched.supports_dv_fel);
        assert_eq!(
            patched.audio_output,
            velvet_proto::AudioOutputProfile::HdmiEarc
        );
        assert_eq!(
            register()
                .send()
                .await
                .unwrap()
                .json::<DeviceProfile>()
                .await
                .unwrap()
                .name,
            "Den"
        );
        let (connection, mut rx) = state.hub.connect().unwrap();
        // Device state is accepted only from the socket that registered the ID.
        assert!(matches!(
            state
                .register_device(profile.clone(), Some(connection), &ClientAccess::OpenLan)
                .await
                .unwrap(),
            DeviceRegistration::Registered(_)
        ));
        // Patching supports_dolby_vision=false while online broadcasts the effective profile in
        // device_list and leaves the stored base profile intact on disk.
        let dv_off = client
            .post(format!("{base}/api/v1/devices/tv-override/profile"))
            .header(&ADMIN_HEADER, &state.admin_token)
            .json(&json!({ "supports_dolby_vision": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(dv_off.status(), StatusCode::OK);
        let dv_off_profile: DeviceProfile = dv_off.json().await.unwrap();
        assert!(!dv_off_profile.supports_dolby_vision);
        let mut saw_dv_off_broadcast = false;
        while let Ok(frame) = rx.try_recv() {
            let payload: serde_json::Value = serde_json::from_str(&frame).unwrap();
            if payload["type"] == "device_list"
                && let Some(devices) = payload["devices"].as_array()
                && devices.iter().any(|d| {
                    d["device_id"] == "tv-override"
                        && d["profile"]["supports_dolby_vision"] == false
                })
            {
                saw_dv_off_broadcast = true;
            }
        }
        assert!(
            saw_dv_off_broadcast,
            "online TV must receive supports_dolby_vision=false in live device_list broadcast"
        );
        let stored_base = state.db.get_device("tv-override").await.unwrap().unwrap();
        assert!(
            stored_base.supports_dolby_vision,
            "override must not overwrite the TV's stored hardware base profile"
        );
        let old: RemoteEvent = serde_json::from_value(json!({
            "type": "device_state", "device_id": "tv-override", "device_name": "From TV", "screen": "home", "now_playing": null
        })).unwrap();
        assert!(!serde_json::to_string(&old).unwrap().contains("telemetry"));
        state.hub.handle_event(connection, old);
        state.hub.handle_event(
            connection,
            RemoteEvent::DeviceState {
                device_id: "tv-override".into(),
                device_name: "From TV".into(),
                screen: "player".into(),
                now_playing: None,
                telemetry: Some(velvet_proto::DeviceTelemetry {
                    dropped_frames: 11,
                    video_codec: Some("hevc".into()),
                    ..Default::default()
                }),
            },
        );
        let devices = client
            .get(format!("{base}/api/v1/devices"))
            .header(&ADMIN_HEADER, &state.admin_token)
            .send()
            .await
            .unwrap()
            .json::<Vec<velvet_proto::ConnectedDeviceSummary>>()
            .await
            .unwrap();
        let device = &devices[0];
        assert!(device.online);
        assert_eq!(device.name, "Den");
        assert_eq!(device.profile.as_ref().unwrap().max_bitrate_mbps, 100);
        assert!(device.profile.as_ref().unwrap().supports_dv_fel);
        assert_eq!(device.telemetry.as_ref().unwrap().dropped_frames, 11);
        assert!(device.telemetry.as_ref().unwrap().updated_at.is_some());
        state.hub.disconnect(connection);
        assert!(!state.hub.list_devices()[0].online);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// On an HDR10 display a TV registers `supports_dolby_vision: false`, so an override to
    /// `false` leaves the effective profile unchanged. The TV still has to see it.
    #[tokio::test]
    async fn device_profile_names_a_dolby_vision_override_that_matches_the_base() {
        let (base, state, dir) = test_server().await;
        let client = reqwest::Client::new();
        let mut profile = DeviceProfile::fire_tv_aftdct31("tv-hdr10");
        profile.supports_dolby_vision = false;
        // `Some(Null)` is "no override"; `None` would be a Brain too old to say.
        let register = || async {
            let reply: serde_json::Value = client
                .post(format!("{base}/api/v1/devices/register"))
                .json(&profile)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(reply["device_id"], "tv-hdr10");
            assert_eq!(reply["supports_dolby_vision"], false);
            reply.get("dolby_vision_override").cloned()
        };
        let listed = || {
            let rows = serde_json::to_value(state.hub.list_devices()).unwrap();
            assert_eq!(rows[0]["profile"]["supports_dolby_vision"], false);
            rows[0].get("dolby_vision_override").cloned()
        };
        assert_eq!(register().await, Some(json!(null)));
        assert_eq!(listed(), Some(json!(null)));

        let patch = |body: serde_json::Value| {
            client
                .post(format!("{base}/api/v1/devices/tv-hdr10/profile"))
                .header(&ADMIN_HEADER, &state.admin_token)
                .json(&body)
                .send()
        };
        // Overriding something else says nothing about Dolby Vision.
        assert_eq!(
            patch(json!({ "name": "Den" })).await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(listed(), Some(json!(null)));

        let (socket, mut rx) = state.hub.connect().unwrap();
        state
            .register_device(profile.clone(), Some(socket), &ClientAccess::OpenLan)
            .await
            .unwrap();
        while rx.try_recv().is_ok() {}
        let off = json!({ "supports_dolby_vision": false });
        assert_eq!(patch(off).await.unwrap().status(), StatusCode::OK);
        let frame: serde_json::Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(frame["type"], "device_list");
        assert_eq!(frame["devices"][0]["dolby_vision_override"], false);
        // The TV is online here, then offline: both ways of answering `register` name it.
        assert_eq!(register().await, Some(json!(false)));
        state.hub.disconnect(socket);
        assert_eq!(register().await, Some(json!(false)));

        // A restarted Brain reads it back from disk.
        assert!(state.hub.remove_offline_device("tv-hdr10"));
        state.initialize().await.unwrap();
        assert_eq!(listed(), Some(json!(false)));

        // Forgetting the TV drops its overrides.
        state.remove_offline_device("tv-hdr10").await.unwrap();
        assert_eq!(register().await, Some(json!(null)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn axum_api_integration_covers_core_routes() {
        let (base, state, dir) = test_server().await;
        let client = reqwest::Client::new();

        let health: serde_json::Value = client
            .get(format!("{base}/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["status"], "ok");
        assert!(health["ranker"].is_string());

        let pairing: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pairing["brain_name"], "Velvet Brain");

        let home: serde_json::Value = client
            .get(format!("{base}/api/v1/home"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let rails = home["rails"].as_array().unwrap();
        assert!(rails.len() >= 6);
        let movies = rails
            .iter()
            .find(|r| {
                r["section"] == "movies"
                    && !r["id"]
                        .as_str()
                        .unwrap_or_default()
                        .starts_with("continue-")
            })
            .unwrap();
        assert!(movies["items"].as_array().unwrap().len() >= 3);
        let poster = movies["items"][0]["poster_path"]
            .as_str()
            .unwrap()
            .to_string();

        let search: serde_json::Value = client
            .get(format!("{base}/api/v1/search?q=dune&kind=movie"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            search
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["title"] == "Dune: Part Two")
        );

        let media: serde_json::Value = client
            .get(format!("{base}/api/v1/media/movie:693134"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(media["title"], "Dune: Part Two");

        let resolve_body = json!({
            "media_id": "movie:693134",
            "ids": {"tmdb": 693134, "imdb": null, "trakt": null},
            "kind": "movie",
            "title": "Dune: Part Two",
            "year": 2024,
            "season": null,
            "episode": null,
            "device_id": null
        });
        let resolve: serde_json::Value = client
            .post(format!("{base}/api/v1/streams/resolve"))
            .json(&resolve_body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(resolve["elapsed_ms"].is_number());
        assert!(resolve["candidates"].is_array());

        let play = client
            .post(format!("{base}/api/v1/streams/play"))
            .json(&json!({
                "info_hash": "0123456789abcdef0123456789abcdef01234567",
                "file_idx": null,
                "season": null,
                "episode": null
            }))
            .send()
            .await
            .unwrap();
        assert_ne!(play.status(), StatusCode::NOT_FOUND);

        let direct_play: serde_json::Value = client
            .post(format!("{base}/api/v1/streams/play"))
            .json(&json!({
                "media_id": "movie:693134",
                "device_id": "integration-tv",
                "stream_id": "direct:1",
                "candidate": {
                    "id": "direct:1",
                    "provider": "test",
                    "debrid_provider": null,
                    "raw_title": "Dune.Part.Two.2024.2160p.WEB-DL",
                    "filename": "dune.mkv",
                    "info_hash": null,
                    "file_idx": null,
                    "direct_url": "https://cdn.example.invalid/dune.mkv",
                    "size_bytes": 1234,
                    "seeders": 0,
                    "cached": true,
                    "parsed": {
                        "resolution": 2160,
                        "codec": "HEVC",
                        "hdr": "DV",
                        "audio": "AC3",
                        "channels": "5.1",
                        "is_remux": false,
                        "is_webdl": true,
                        "is_cam": false
                    },
                    "score": 0,
                    "optical_badge": "optical_native"
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            direct_play["direct_url"],
            "https://cdn.example.invalid/dune.mkv"
        );

        let device = DeviceProfile::fire_tv_aftdct31("integration-tv");
        let registered: serde_json::Value = client
            .post(format!("{base}/api/v1/devices/register"))
            .json(&device)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(registered["device_id"], "integration-tv");

        let progress = WatchProgress {
            media_id: "movie:693134".into(),
            kind: MediaKind::Movie,
            title: "Dune: Part Two".into(),
            season: None,
            episode: None,
            position_secs: 1200.0,
            duration_secs: Some(9960.0),
            percent: 12.0,
            watched: false,
            last_played: Utc::now(),
        };
        let progress_status = client
            .post(format!("{base}/api/v1/progress"))
            .json(&progress)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(progress_status, StatusCode::OK);

        let home_after: serde_json::Value = client
            .get(format!("{base}/api/v1/home"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            home_after["rails"][0]["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == "movie:693134")
        );

        let artwork_response = client.get(format!("{base}{poster}")).send().await.unwrap();
        assert_eq!(artwork_response.status(), StatusCode::OK);
        assert_eq!(
            artwork_response.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert_eq!(
            artwork_response.headers()[header::CONTENT_TYPE],
            "image/jpeg",
            "opaque artwork is JPEG q84 behind the stable .webp URL"
        );
        assert!(
            artwork_response.headers().get(header::VARY).is_none(),
            "artwork must not Vary on Origin (keeps OkHttp/Coil caching simple)"
        );
        let browser_artwork = client
            .get(format!("{base}{poster}"))
            .header("Origin", "http://192.168.1.20:7420")
            .send()
            .await
            .unwrap();
        assert_eq!(browser_artwork.status(), StatusCode::OK);
        assert!(browser_artwork.headers().get(header::VARY).is_none());
        let artwork_bytes = artwork_response.bytes().await.unwrap();
        assert_eq!(&artwork_bytes[..2], &[0xFF, 0xD8]);

        // Malformed/unknown query strings stay 200 JPEG (never 400).
        let weird_query = client
            .get(format!("{base}{poster}?garbage=%%"))
            .send()
            .await
            .unwrap();
        assert_eq!(weird_query.status(), StatusCode::OK);
        assert_eq!(weird_query.headers()[header::CONTENT_TYPE], "image/jpeg");

        // Opt-in `?fmt=etc2` serves a validated VET2 container with immutable caching and no Vary.
        let etc2_resp = client
            .get(format!("{base}{poster}?fmt=etc2"))
            .send()
            .await
            .unwrap();
        assert_eq!(etc2_resp.status(), StatusCode::OK);
        assert_eq!(
            etc2_resp.headers()[header::CONTENT_TYPE],
            "application/vnd.velvet.etc2"
        );
        assert_eq!(
            etc2_resp.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert!(etc2_resp.headers().get(header::VARY).is_none());
        let etc2_bytes = etc2_resp.bytes().await.unwrap();
        let hdr = parse_container_header(&etc2_bytes).expect("valid VET2 container");
        assert_eq!((hdr.width, hdr.height, hdr.levels), (300, 450, 9));
        // Sibling cache hit returns identical bytes.
        let etc2_hit = client
            .get(format!("{base}{poster}?fmt=etc2"))
            .send()
            .await
            .unwrap();
        assert_eq!(etc2_hit.status(), StatusCode::OK);
        assert_eq!(etc2_hit.bytes().await.unwrap(), etc2_bytes);

        if let Some(logo) = movies["items"][0]["clearlogo_path"].as_str() {
            let logo_response = client.get(format!("{base}{logo}")).send().await.unwrap();
            assert_eq!(logo_response.headers()[header::CONTENT_TYPE], "image/webp");
            let logo_etc2 = client
                .get(format!("{base}{logo}?fmt=etc2"))
                .send()
                .await
                .unwrap();
            assert_eq!(
                logo_etc2.headers()[header::CONTENT_TYPE],
                "image/webp",
                "clearlogos require alpha and never transcode to ETC2"
            );
        }

        let cached = TrailerResponse {
            youtube_key: "dQw4w9WgXcQ".into(),
            stream_url: Some("https://example.invalid/trailer.mp4".into()),
            mime_type: Some("video/mp4".into()),
            width: Some(1920),
            height: Some(1080),
            title: Some("Cached".into()),
        };
        state
            .db
            .cache_trailer(
                &format!("{}:movie:693134", crate::trailer::TRAILER_CACHE_VERSION),
                &cached,
            )
            .await
            .unwrap();
        let trailer: serde_json::Value = client
            .get(format!("{base}/api/v1/trailer/movie/693134"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(trailer["youtube_key"], "dQw4w9WgXcQ");

        let batch_items = vec![
            WatchProgress {
                media_id: "movie:414906".into(),
                kind: MediaKind::Movie,
                title: "The Batman".into(),
                season: None,
                episode: None,
                position_secs: 9000.0,
                duration_secs: None,
                percent: 97.0,
                watched: true,
                last_played: Utc::now(),
            },
            WatchProgress {
                media_id: "series:83867".into(),
                kind: MediaKind::Series,
                title: "Andor".into(),
                season: Some(1),
                episode: Some(3),
                position_secs: 1530.0,
                duration_secs: None,
                percent: 42.5,
                watched: false,
                last_played: Utc::now(),
            },
        ];
        let batch_first: serde_json::Value = client
            .post(format!("{base}/api/v1/progress/batch"))
            .json(&json!({ "items": batch_items }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(batch_first["ok"], true);
        assert_eq!(batch_first["received"], 2);
        assert_eq!(batch_first["upserted"], 2);

        let batch_replay: serde_json::Value = client
            .post(format!("{base}/api/v1/progress/batch"))
            .json(&batch_items)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(batch_replay["upserted"], 0);

        let bad_batch = client
            .post(format!("{base}/api/v1/progress/batch"))
            .json(&json!([{
                "media_id": "   ",
                "kind": "movie",
                "title": "Empty",
                "season": null,
                "episode": null,
                "position_secs": 0.0,
                "duration_secs": null,
                "percent": 10.0,
                "watched": false,
                "last_played": Utc::now()
            }]))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_batch.status(), StatusCode::BAD_REQUEST);

        let remote = client.get(format!("{base}/remote")).send().await.unwrap();
        assert_eq!(remote.status(), StatusCode::OK);
        assert!(remote.text().await.unwrap().contains("Velvet Remote"));

        let _ = std::fs::remove_dir_all(dir);
    }

    const TIZEN_55_AGENT: &str = "Mozilla/5.0 (SMART-TV; LINUX; Tizen 5.5) AppleWebKit/537.36 (KHTML, like Gecko) 69.0.3497.106.1/5.5 TV Safari/537.36";
    const TIZEN_80_AGENT: &str = "Mozilla/5.0 (SMART-TV; LINUX; Tizen 8.0) AppleWebKit/537.36 (KHTML, like Gecko) 108.0.5359.1/8.0 TV Safari/537.36";
    const DESKTOP_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

    #[test]
    fn origin_allowlist_accepts_lan_tailscale_loopback_only() {
        let extra = vec!["https://brain.tail1234.ts.net".to_string()];
        for ok in [
            "http://localhost:7420",
            "http://127.0.0.1:7420",
            "http://[::1]:7420",
            "http://192.168.1.50:7420",
            "http://10.0.0.5",
            "http://172.20.1.1:8080",
            "http://100.101.102.103:7420",
            "https://brain.tail1234.ts.net",
        ] {
            assert!(is_trusted_origin(ok, &extra), "{ok} should be trusted");
        }
        for bad in [
            "https://evil.com",
            "http://172.32.0.1",
            "http://100.128.0.1",
            "http://8.8.8.8",
            "null",
            "file://",
            "http://192.168.1.1.evil.com",
            "https://localhost.evil.com",
        ] {
            assert!(!is_trusted_origin(bad, &extra), "{bad} must be rejected");
        }
        // Only the brain's own mDNS origin tuple is trusted: not other ports or
        // schemes on the same name, and no other `.local` name.
        let mdns = vec!["http://velvet-abc123.local:7420".to_string()];
        for ok in [
            "http://velvet-abc123.local:7420",
            "HTTP://VELVET-ABC123.LOCAL:7420",
        ] {
            assert!(is_trusted_origin(ok, &mdns), "{ok} should be trusted");
        }
        for bad in [
            "http://attacker.local:7420",
            "http://velvet-other.local:7420",
            "http://velvet-abc123.local:8080",
            "http://velvet-abc123.local",
            "https://velvet-abc123.local:7420",
            "http://velvet-abc123.local.evil.com",
            "http://evil.com/velvet-abc123.local",
            "http://user@velvet-abc123.local:7420",
            "velvet-abc123.local",
            "ftp://velvet-abc123.local",
        ] {
            assert!(!is_trusted_origin(bad, &mdns), "{bad} must be rejected");
        }
    }

    #[test]
    fn samsung_tv_origin_rule_reads_the_user_agent_strictly() {
        let tv = |agents: &[&'static str]| {
            let mut headers = HeaderMap::new();
            for agent in agents {
                headers.append(header::USER_AGENT, HeaderValue::from_static(agent));
            }
            is_samsung_tv(&headers)
        };
        for agent in [TIZEN_55_AGENT, TIZEN_80_AGENT] {
            assert!(tv(&[agent]), "{agent} is a Samsung TV");
        }
        for agent in [
            DESKTOP_AGENT,
            "",
            "SMART-TV Tizen 5.5",
            "Mozilla/5.0 (smart-tv; LINUX; tizen 5.5) AppleWebKit/537.36",
            "Mozilla/5.0 (Linux; Tizen 2.3; SAMSUNG SM-Z130H) AppleWebKit/537.3",
            "Mozilla/5.0 (SMART-TV; LINUX; NotTizen 5.5) AppleWebKit/537.36",
            "Mozilla/5.0 (SMART-TV; LINUX; Tizenish) AppleWebKit/537.36",
            "Mozilla/5.0 (X11; Linux x86_64) SMART-TV; Tizen 5.5",
        ] {
            assert!(!tv(&[agent]), "{agent:?} is not a Samsung TV");
        }
        assert!(!tv(&[]), "no User-Agent");
        assert!(
            !tv(&[TIZEN_55_AGENT, DESKTOP_AGENT]),
            "ambiguous User-Agent"
        );
    }

    #[tokio::test]
    async fn tizen_packaged_origin_needs_a_samsung_tv_and_never_reaches_admin() {
        let (base, state, dir) = test_server_with(|c| c.require_auth = true).await;
        let client = reqwest::Client::new();
        let get = |path: &str, origin: &'static str, agent: &'static str| {
            client
                .get(format!("{base}{path}"))
                .header("Origin", origin)
                .header("User-Agent", agent)
        };
        let allow_origin = |response: &reqwest::Response| {
            response
                .headers()
                .get("access-control-allow-origin")
                .map(|value| value.to_str().unwrap().to_owned())
        };

        // 1. CORS, on a plain read and on a preflight.
        let ok = get("/health", "file://", TIZEN_55_AGENT)
            .send()
            .await
            .unwrap();
        assert_eq!(allow_origin(&ok).as_deref(), Some("file://"));
        let vary = ok
            .headers()
            .get_all("vary")
            .iter()
            .map(|value| value.to_str().unwrap().to_ascii_lowercase())
            .collect::<Vec<_>>()
            .join(",");
        assert!(
            vary.contains("origin") && vary.contains("user-agent"),
            "{vary}"
        );
        let preflight = client
            .request(reqwest::Method::OPTIONS, format!("{base}/api/v1/home"))
            .header("Origin", "file://")
            .header("User-Agent", TIZEN_80_AGENT)
            .header("Access-Control-Request-Method", "GET")
            .header("Access-Control-Request-Headers", "authorization")
            .send()
            .await
            .unwrap();
        assert_eq!(allow_origin(&preflight).as_deref(), Some("file://"));
        for (origin, agent) in [
            ("file://", DESKTOP_AGENT),
            ("null", TIZEN_55_AGENT),
            ("null", DESKTOP_AGENT),
            ("file://other.app", TIZEN_55_AGENT),
            ("file:///", TIZEN_55_AGENT),
            ("https://evil.example", TIZEN_55_AGENT),
        ] {
            let denied = get("/health", origin, agent).send().await.unwrap();
            assert_eq!(allow_origin(&denied), None, "{origin} from {agent}");
        }

        // 2. Admin and setup routes never trust it, TV bearer or not.
        let tv_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        let tv_token = state
            .exchange_pairing(
                IpAddr::from([127, 0, 0, 1]),
                &tv_code,
                "Samsung Q80",
                EnrolledRole::Tv("samsung-q80".into()),
            )
            .await
            .unwrap();
        let pairing: serde_json::Value = get("/api/v1/pairing", "file://", TIZEN_55_AGENT)
            .bearer_auth(&tv_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pairing["pair_code"].as_str(), Some(""));
        let diagnostics = get("/api/v1/diagnostics", "file://", TIZEN_55_AGENT)
            .bearer_auth(&tv_token)
            .send()
            .await
            .unwrap();
        assert_eq!(diagnostics.status(), StatusCode::FORBIDDEN);

        // 3. The WebSocket follows the same rule, and a refusal never spends the ticket.
        let ticket: serde_json::Value = client
            .post(format!("{base}/api/v1/ws/ticket"))
            .bearer_auth(&tv_token)
            .header("Origin", "file://")
            .header("User-Agent", TIZEN_55_AGENT)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let path = format!("/ws/remote?ticket={}", ticket["ticket"].as_str().unwrap());
        for (origin, agent, expected) in [
            ("file://", DESKTOP_AGENT, StatusCode::FORBIDDEN),
            ("null", TIZEN_55_AGENT, StatusCode::FORBIDDEN),
            ("file://", TIZEN_55_AGENT, StatusCode::SWITCHING_PROTOCOLS),
            ("file://", TIZEN_55_AGENT, StatusCode::UNAUTHORIZED),
        ] {
            let response = get(&path, origin, agent)
                .header("Connection", "Upgrade")
                .header("Upgrade", "websocket")
                .header("Sec-WebSocket-Version", "13")
                .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{origin} from {agent}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cors_and_websocket_reject_untrusted_origins() {
        // Configured for 7420 but bound to an ephemeral port: the bound port
        // (the one mDNS advertises) is what counts.
        let (base, state, dir) = test_server_with(|c| c.bind_addr = "0.0.0.0:7420".into()).await;
        let bound = reqwest::Url::parse(&base).unwrap().port().unwrap();
        let client = reqwest::Client::new();
        let preflight = |origin: &'static str| {
            client
                .request(reqwest::Method::OPTIONS, format!("{base}/api/v1/home"))
                .header("Origin", origin)
                .header("Access-Control-Request-Method", "GET")
                .send()
        };
        let throw_preflight = |origin: &'static str| {
            client
                .request(
                    reqwest::Method::OPTIONS,
                    format!("{base}/api/v1/throw/resolve"),
                )
                .header("Origin", origin)
                .header("Access-Control-Request-Method", "POST")
                .header("Access-Control-Request-Headers", "content-type")
                .send()
        };
        let evil = preflight("https://evil.com").await.unwrap();
        assert!(evil.headers().get("access-control-allow-origin").is_none());
        let lan = preflight("http://192.168.1.20:7420").await.unwrap();
        assert_eq!(
            lan.headers().get("access-control-allow-origin").unwrap(),
            "http://192.168.1.20:7420"
        );
        let ws = |origin: Option<&'static str>| {
            let mut req = client
                .get(format!("{base}/ws/remote"))
                .header("Connection", "Upgrade")
                .header("Upgrade", "websocket")
                .header("Sec-WebSocket-Version", "13")
                .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==");
            if let Some(origin) = origin {
                req = req.header("Origin", origin);
            }
            req.send()
        };
        assert_eq!(
            ws(Some("https://evil.com")).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            ws(None).await.unwrap().status(),
            StatusCode::SWITCHING_PROTOCOLS
        );
        assert_eq!(
            ws(Some("http://localhost:7420")).await.unwrap().status(),
            StatusCode::SWITCHING_PROTOCOLS
        );
        // A phone that opened `http://velvet-<id>.local:7420/remote` can open the
        // socket and call the API; a look-alike `.local` page cannot.
        let own =
            Box::leak(format!("http://velvet-{}.local:{bound}", state.brain_id()).into_boxed_str());
        assert_eq!(
            ws(Some(own)).await.unwrap().status(),
            StatusCode::SWITCHING_PROTOCOLS
        );
        assert_eq!(
            preflight(own)
                .await
                .unwrap()
                .headers()
                .get("access-control-allow-origin")
                .unwrap(),
            own
        );
        assert_eq!(
            throw_preflight(own)
                .await
                .unwrap()
                .headers()
                .get("access-control-allow-origin")
                .unwrap(),
            own
        );
        // Another service on the same mDNS name (a sibling port, or the
        // configured-but-unbound 7420) is not this brain.
        for port in [8080, 7420] {
            assert_ne!(port, bound);
            let sibling = Box::leak(
                format!("http://velvet-{}.local:{port}", state.brain_id()).into_boxed_str(),
            );
            assert_eq!(
                ws(Some(sibling)).await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "{sibling}"
            );
            assert!(
                throw_preflight(sibling)
                    .await
                    .unwrap()
                    .headers()
                    .get("access-control-allow-origin")
                    .is_none(),
                "{sibling}"
            );
        }
        assert_eq!(
            ws(Some("http://attacker.local:7420"))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert!(
            preflight("http://attacker.local:7420")
                .await
                .unwrap()
                .headers()
                .get("access-control-allow-origin")
                .is_none()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn root_route_friendly_mdns_and_pairing_qr_work_end_to_end() {
        let (base, state, dir) = test_server_with(|c| {
            c.bind_addr = "0.0.0.0:7420".into();
            c.lan_url = Some("http://192.168.1.50:7420".into());
        })
        .await;
        let bound = reqwest::Url::parse(&base).unwrap().port().unwrap();
        let client = reqwest::Client::new();

        // `/` serves the same remote HTML shell as `/remote`, with no-store & no-referrer.
        let root = client.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(root.status(), StatusCode::OK);
        assert!(
            root.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|ct| ct.starts_with("text/html"))
        );
        assert_eq!(
            root.headers().get("referrer-policy").unwrap(),
            "no-referrer"
        );
        assert_eq!(
            root.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        let root_body = root.text().await.unwrap();
        let remote_body = client
            .get(format!("{base}/remote"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(root_body, remote_body);

        // Before mDNS activates, `velvet.local` is neither advertised nor trusted.
        let before: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(before.get("mdns_url").is_none());
        let rejected_host = client
            .get(format!("{base}/health"))
            .header(header::HOST, format!("velvet.local:{bound}"))
            .send()
            .await
            .unwrap();
        assert_eq!(rejected_host.status(), StatusCode::FORBIDDEN);

        // Once mDNS claims `velvet.local`, Host + CORS + WS origin + pairing mdns_url all trust it.
        state.note_mdns_host("velvet.local");
        let friendly_origin = format!("http://velvet.local:{bound}");
        let pairing: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .header(header::HOST, format!("velvet.local:{bound}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pairing["mdns_url"], friendly_origin);

        let preflight = client
            .request(reqwest::Method::OPTIONS, format!("{base}/api/v1/home"))
            .header(header::ORIGIN, &friendly_origin)
            .header("Access-Control-Request-Method", "GET")
            .send()
            .await
            .unwrap();
        assert_eq!(
            preflight
                .headers()
                .get("access-control-allow-origin")
                .unwrap(),
            friendly_origin.as_str()
        );

        let ws_ok = client
            .get(format!("{base}/ws/remote"))
            .header(header::ORIGIN, &friendly_origin)
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
            .send()
            .await
            .unwrap();
        assert_eq!(ws_ok.status(), StatusCode::SWITCHING_PROTOCOLS);

        // Wrong port on `velvet.local` is still rejected.
        let ws_bad_port = client
            .get(format!("{base}/ws/remote"))
            .header(header::ORIGIN, "http://velvet.local:8080")
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
            .send()
            .await
            .unwrap();
        assert_eq!(ws_bad_port.status(), StatusCode::FORBIDDEN);

        // Conflict rename to `velvet-2.local` dynamically updates Host/CORS/pairing.
        state.note_mdns_host("velvet-2.local.");
        let renamed_origin = format!("http://velvet-2.local:{bound}");
        let pairing_renamed: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .header(header::HOST, format!("velvet-2.local:{bound}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pairing_renamed["mdns_url"], renamed_origin);
        let old_host = client
            .get(format!("{base}/health"))
            .header(header::HOST, format!("velvet.local:{bound}"))
            .send()
            .await
            .unwrap();
        assert_eq!(old_host.status(), StatusCode::FORBIDDEN);

        // QR endpoint serves crisp SVG for `mdns` and `lan` targets and rejects invalid targets.
        let qr_mdns = client
            .get(format!("{base}/api/v1/pairing/qr.svg?target=mdns"))
            .send()
            .await
            .unwrap();
        assert_eq!(qr_mdns.status(), StatusCode::OK);
        assert_eq!(
            qr_mdns.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/svg+xml; charset=utf-8"
        );
        assert_eq!(
            qr_mdns.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert!(
            qr_mdns
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .is_some()
        );
        let svg_mdns = qr_mdns.text().await.unwrap();
        assert_eq!(
            svg_mdns,
            crate::cli::qr::render_svg_qr(&renamed_origin).unwrap()
        );

        let svg_lan = client
            .get(format!("{base}/api/v1/pairing/qr.svg?target=lan"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(
            svg_lan,
            crate::cli::qr::render_svg_qr("http://192.168.1.50:7420").unwrap()
        );
        assert_ne!(svg_mdns, svg_lan);

        let qr_bad = client
            .get(format!(
                "{base}/api/v1/pairing/qr.svg?target=https://evil.com"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(qr_bad.status(), StatusCode::BAD_REQUEST);

        // Tailscale QR returns 404 until a Tailscale address is available.
        let qr_ts_missing = client
            .get(format!("{base}/api/v1/pairing/qr.svg?target=tailscale"))
            .send()
            .await
            .unwrap();
        assert_eq!(qr_ts_missing.status(), StatusCode::NOT_FOUND);

        // Learned Tailscale MagicDNS host is trusted by exact match only (Host + CORS).
        state.note_tailscale_dns_name(Some("theater-box.tail9c2a.ts.net."));
        let ts_dns_origin = format!("http://theater-box.tail9c2a.ts.net:{bound}");
        let ts_pairing: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .header(header::HOST, format!("theater-box.tail9c2a.ts.net:{bound}"))
            .header(header::ORIGIN, &ts_dns_origin)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ts_pairing["tailscale_name_url"], ts_dns_origin);

        // Bare hostname, sibling .ts.net host, and spoofed subdomain must stay rejected.
        for bad_host in [
            format!("theater-box:{bound}"),
            format!("other.tail9c2a.ts.net:{bound}"),
            format!("evil.theater-box.tail9c2a.ts.net:{bound}"),
        ] {
            let denied = client
                .get(format!("{base}/health"))
                .header(header::HOST, &bad_host)
                .send()
                .await
                .unwrap();
            assert_eq!(
                denied.status(),
                StatusCode::FORBIDDEN,
                "must reject {bad_host}"
            );
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn pairing_qr_supports_tailscale_target_when_configured() {
        let (base, _state, dir) = test_server_with(|c| {
            c.lan_url = Some("http://192.168.1.50:7420".into());
            c.tailscale_url = Some("http://100.64.10.20:7420".into());
        })
        .await;
        let client = reqwest::Client::new();
        let resp = client
            .get(format!("{base}/api/v1/pairing/qr.svg?target=tailscale"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let svg = resp.text().await.unwrap();
        assert_eq!(
            svg,
            crate::cli::qr::render_svg_qr("http://100.64.10.20:7420").unwrap()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn pairing_qr_redacts_pair_code_for_unauthenticated_callers_when_auth_required() {
        let (base, state, dir) = test_server_with(|c| {
            c.require_auth = true;
            c.lan_url = Some("http://192.168.1.50:7420".into());
        })
        .await;
        let client = reqwest::Client::new();

        // Root `/` remains reachable without a bearer token when require_auth is on.
        assert_eq!(
            client
                .get(format!("{base}/"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        // Unauthenticated caller gets a QR for the bare LAN URL without `#pair=<code>`.
        let unauth_svg = client
            .get(format!("{base}/api/v1/pairing/qr.svg?target=lan"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(
            unauth_svg,
            crate::cli::qr::render_svg_qr("http://192.168.1.50:7420").unwrap()
        );

        // Enrolled caller gets `#pair=<code>` embedded so scanning pairs in one step.
        let code = state.pairing_info().pair_code;
        let token = state
            .exchange_pairing(
                "127.0.0.1".parse().unwrap(),
                &code,
                "Test Phone",
                EnrolledRole::Remote,
            )
            .await
            .unwrap();
        let next_code = state.pairing_info().pair_code;
        let auth_svg = client
            .get(format!("{base}/api/v1/pairing/qr.svg?target=lan"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(
            auth_svg,
            crate::cli::qr::render_svg_qr(&format!("http://192.168.1.50:7420#pair={next_code}"))
                .unwrap()
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn thrown_anilist_and_mal_films_stay_films_for_a_cold_tv_lookup() {
        use velvet_proto::works::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let (base, state, dir) = test_server().await;
        let mut film = WorkRecord::new(EntityKind::Movie, WorkDomain::Anime, "Throw Film Fixture");
        film.year = Some(2016);
        let work_id = state.db.create_work(&film).await.unwrap();
        state
            .db
            .upsert_alias(&EntityAlias::new("anilist", "anime", "424242", work_id))
            .await
            .unwrap();
        state
            .db
            .upsert_alias(&EntityAlias::new("mal", "anime", "32281", work_id))
            .await
            .unwrap();
        let client = reqwest::Client::new();
        for link in [
            "https://anilist.co/anime/424242/",
            "https://myanimelist.net/anime/32281",
        ] {
            let thrown: serde_json::Value = client
                .post(format!("{base}/api/v1/throw/resolve"))
                .json(&json!({ "input": link }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(
                thrown["primary"]["media_id"], "al:424242",
                "{link}: {thrown}"
            );
            assert_eq!(thrown["primary"]["kind"], "movie", "{link}");
            assert!(thrown.get("season").is_none() && thrown.get("episode").is_none());
            // The TV opens the same id cold: it must come back a movie, not a series.
            let media = client
                .get(format!("{base}/api/v1/media/al:424242"))
                .send()
                .await
                .unwrap();
            assert_eq!(media.status(), StatusCode::OK, "{link}");
            let media: serde_json::Value = media.json().await.unwrap();
            assert_eq!(media["kind"], "movie");
            assert_eq!(media["title"], "Throw Film Fixture");
            assert_eq!(media["year"], 2016);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn throw_resolve_parses_locally_bounds_input_and_respects_auth() {
        let (base, _state, dir) = test_server().await;
        let client = reqwest::Client::new();
        let throw = |input: String| {
            client
                .post(format!("{base}/api/v1/throw/resolve"))
                .json(&json!({ "input": input }))
                .send()
        };
        // Plain words: not a link, so the phone falls back to title search.
        let plain: serde_json::Value = throw("dune part two".into())
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(plain["recognized"], false);
        assert!(plain.get("note").is_none());
        // A short link is recognized but never followed.
        let short = throw("https://boxd.it/abc1".into()).await.unwrap();
        assert_eq!(short.headers()["cache-control"], "no-store");
        let short: serde_json::Value = short.json().await.unwrap();
        assert_eq!(short["recognized"], true);
        assert_eq!(short["source"], "letterboxd");
        assert!(
            short["note"]
                .as_str()
                .unwrap()
                .contains("never follows links")
        );
        assert!(short.get("primary").is_none());
        // A foreign site is refused calmly; its URL is not echoed back.
        let foreign: serde_json::Value = throw("http://169.254.169.254/latest/meta-data/".into())
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(foreign["recognized"], false);
        assert!(!foreign.to_string().contains("169.254"));
        // Without a TMDb key an IMDb id explains what to add instead of failing.
        let imdb: serde_json::Value = throw("tt15239678".into())
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(imdb["recognized"], true);
        assert_eq!(imdb["source"], "imdb");
        assert!(imdb["note"].as_str().unwrap().contains("TMDb key"));
        // Input is bounded in characters, and the body in bytes.
        let long = throw("a".repeat(velvet_proto::THROW_INPUT_MAX_CHARS + 1))
            .await
            .unwrap();
        assert_eq!(long.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(
            long.headers()["cache-control"],
            "no-store",
            "errors are not cached either"
        );
        // A malformed body gets a fixed message, never a quote of what was sent.
        let odd = client
            .post(format!("{base}/api/v1/throw/resolve"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(r#""https://private.example/secret-share-token""#)
            .send()
            .await
            .unwrap();
        assert!(odd.status().is_client_error());
        assert_eq!(odd.headers()["cache-control"], "no-store");
        assert!(!odd.text().await.unwrap().contains("secret-share-token"));
        let at_cap = throw("a".repeat(velvet_proto::THROW_INPUT_MAX_CHARS))
            .await
            .unwrap();
        assert_eq!(at_cap.status(), StatusCode::OK);
        let huge = client
            .post(format!("{base}/api/v1/throw/resolve"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(format!("{{\"input\":\"{}\"}}", "a".repeat(64 * 1024)))
            .send()
            .await
            .unwrap();
        assert_eq!(huge.status(), StatusCode::PAYLOAD_TOO_LARGE);
        // A form/text POST (the cross-site "simple request" shape) is refused.
        let text = client
            .post(format!("{base}/api/v1/throw/resolve"))
            .header(header::CONTENT_TYPE, "text/plain")
            .body(r#"{"input":"tt15239678"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(text.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        let _ = std::fs::remove_dir_all(dir);

        let (base, _state, dir) = test_server_with(|c| c.require_auth = true).await;
        let denied = reqwest::Client::new()
            .post(format!("{base}/api/v1/throw/resolve"))
            .json(&json!({ "input": "tt15239678" }))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn pairing_exchange_issues_tokens_and_require_auth_enforces_them() {
        let (base, state, dir) = test_server_with(|c| c.require_auth = true).await;
        let client = reqwest::Client::new();
        let health: serde_json::Value = client
            .get(format!("{base}/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["brain_id"], state.brain_id());
        assert_eq!(
            client
                .get(format!("{base}/api/v1/home"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        // A local admin can read the enrollment code.
        let pairing: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .header(&ADMIN_HEADER, &state.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let code = pairing["pair_code"].as_str().unwrap().to_string();
        assert_eq!(code.len(), 6);

        let wrong = client
            .post(format!("{base}/api/v1/pairing/exchange"))
            .json(&json!({"code": "000000x", "device_name": "TV"}))
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status(), StatusCode::FORBIDDEN);

        let issued: serde_json::Value = client
            .post(format!("{base}/api/v1/pairing/exchange"))
            .json(&json!({"code": code, "device_name": "Living Room"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let token = issued["token"].as_str().unwrap().to_string();
        assert_eq!(token.len(), 64, "256-bit hex token");
        let pairing: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(pairing["pair_code"], state.pairing_info().pair_code);
        assert_eq!(
            client
                .post(format!("{base}/api/v1/setup/token"))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        let home = client
            .get(format!("{base}/api/v1/home"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(home.status(), StatusCode::OK);
        assert_eq!(
            client
                .get(format!("{base}/api/v1/home"))
                .bearer_auth("f".repeat(64))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );

        // The code is one-time: it rotated after the exchange.
        let replay = client
            .post(format!("{base}/api/v1/pairing/exchange"))
            .json(&json!({"code": code}))
            .send()
            .await
            .unwrap();
        assert_ne!(replay.status(), StatusCode::OK);
        assert_ne!(state.pairing_info().pair_code, code);

        // Per-IP rate limit: 5 attempts per minute (3 used above).
        let mut limited = false;
        for _ in 0..4 {
            let r = client
                .post(format!("{base}/api/v1/pairing/exchange"))
                .json(&json!({"code": "bad"}))
                .send()
                .await
                .unwrap();
            limited |= r.status() == StatusCode::TOO_MANY_REQUESTS;
        }
        assert!(limited, "pairing attempts must be rate limited");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn pairing_link_mints_short_lived_single_use_token_and_blocks_open_lan_enrollment() {
        // 1. require_auth = true: admin token mints single-use 5-min link; unauth/setup-token/TV blocked.
        let (base, state, dir) = test_server_with(|c| {
            c.require_auth = true;
            c.lan_url = Some("http://192.168.1.50:7420".into());
        })
        .await;
        let client = reqwest::Client::new();
        let setup_tok = state.mint_setup_token().unwrap().token;

        // Unauthenticated and setup-token callers cannot mint pairing links.
        assert_eq!(
            client
                .post(format!("{base}/api/v1/pairing/link"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .post(format!("{base}/api/v1/pairing/link"))
                .header(&SETUP_HEADER, &setup_tok)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );

        let tv_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        let tv_token = state
            .exchange_pairing(
                IpAddr::from([127, 0, 0, 1]),
                &tv_code,
                "Living Room TV",
                EnrolledRole::Tv("tv-link-test".into()),
            )
            .await
            .unwrap();
        assert_eq!(
            client
                .post(format!("{base}/api/v1/pairing/link"))
                .bearer_auth(&tv_token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );

        // Local admin token mints a high-entropy single-use link without exposing pair_code or raw token fields.
        let resp = client
            .post(format!("{base}/api/v1/pairing/link"))
            .header(&ADMIN_HEADER, &state.admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["expires_in_secs"], 300);
        assert_eq!(body["single_use"], true);
        assert!(body.get("pair_code").is_none());
        assert!(body.get("token").is_none());
        let pair_url = body["pair_url"].as_str().unwrap();
        let link_token = pair_url
            .strip_prefix("http://192.168.1.50:7420/remote#pair=")
            .expect("pair_url must end in #pair=<64-hex>");
        assert_eq!(link_token.len(), 64);

        // Exchanging the link token issues a durable Remote bearer and consumes the link token.
        let manual_before = state.pairing_info().pair_code;
        let exchanged = client
            .post(format!("{base}/api/v1/pairing/exchange"))
            .json(&json!({ "token": link_token, "role": "remote", "device_name": "Phone" }))
            .send()
            .await
            .unwrap();
        assert_eq!(exchanged.status(), StatusCode::OK);
        let bearer = exchanged.json::<serde_json::Value>().await.unwrap()["token"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(bearer.len(), 64);
        assert_eq!(state.pairing_info().pair_code, manual_before);

        // Replay is rejected with 403.
        assert_eq!(
            client
                .post(format!("{base}/api/v1/pairing/exchange"))
                .json(&json!({ "token": link_token, "role": "remote", "device_name": "Replay" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );

        // An enrolled Remote bearer can also mint a fresh single-use pairing link (200 OK).
        let remote_mint = client
            .post(format!("{base}/api/v1/pairing/link"))
            .bearer_auth(&bearer)
            .send()
            .await
            .unwrap();
        assert_eq!(remote_mint.status(), StatusCode::OK);
        let remote_body: serde_json::Value = remote_mint.json().await.unwrap();
        assert_eq!(remote_body["expires_in_secs"], 300);
        assert_eq!(remote_body["single_use"], true);
        let _ = std::fs::remove_dir_all(dir);

        // 2. require_auth = false: both /api/v1/pairing/link and Remote /api/v1/pairing/exchange are refused (409)
        // so open-LAN callers can never pre-enroll dormant admin-capable Remote tokens.
        let (open_base, open_state, open_dir) = test_server_with(|c| c.require_auth = false).await;
        let open_link = client
            .post(format!("{open_base}/api/v1/pairing/link"))
            .header(&ADMIN_HEADER, &open_state.admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(open_link.status(), StatusCode::CONFLICT);
        assert_eq!(
            open_link.json::<serde_json::Value>().await.unwrap()["code"],
            "AUTH_NOT_REQUIRED"
        );
        let open_exchange = client
            .post(format!("{open_base}/api/v1/pairing/exchange"))
            .json(&json!({ "code": open_state.pairing_info().pair_code, "role": "remote", "device_name": "Sneaky" }))
            .send()
            .await
            .unwrap();
        assert_eq!(open_exchange.status(), StatusCode::CONFLICT);
        assert_eq!(
            open_exchange.json::<serde_json::Value>().await.unwrap()["code"],
            "AUTH_NOT_REQUIRED"
        );
        let _ = std::fs::remove_dir_all(open_dir);
    }

    #[tokio::test]
    async fn websocket_tickets_are_bearer_gated_and_consumed_by_one_upgrade() {
        let (base, state, dir) = test_server_with(|c| c.require_auth = true).await;
        let client = reqwest::Client::new();
        let post_ticket = || client.post(format!("{base}/api/v1/ws/ticket"));
        assert_eq!(
            post_ticket().send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let token = state
            .exchange_pairing(
                IpAddr::from([127, 0, 0, 1]),
                &state.pairing_info().pair_code,
                "Phone",
                EnrolledRole::Remote,
            )
            .await
            .unwrap();
        let response = post_ticket().bearer_auth(&token).send().await.unwrap();
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body: serde_json::Value = response.json().await.unwrap();
        let ticket = body["ticket"].as_str().unwrap();
        let ws = |query: String| {
            client
                .get(format!("{base}/ws/remote?{query}"))
                .header("Connection", "Upgrade")
                .header("Upgrade", "websocket")
                .header("Sec-WebSocket-Version", "13")
                .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        };
        assert_eq!(
            ws(format!("token={token}")).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            ws(String::new())
                .bearer_auth(&token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            ws(format!("ticket={ticket}"))
                .header("Origin", "https://remote.example")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert!(
            !client
                .get(format!("{base}/ws/remote?ticket={ticket}"))
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
        let (a, b) = tokio::join!(
            ws(format!("ticket={ticket}")).send(),
            ws(format!("ticket={ticket}")).send()
        );
        let mut statuses = [a.unwrap().status(), b.unwrap().status()];
        statuses.sort();
        assert_eq!(
            statuses,
            [StatusCode::SWITCHING_PROTOCOLS, StatusCode::UNAUTHORIZED]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_a_definitive_not_cached_answer_clears_cache_truth() {
        // The exact shapes the plugin host produces for both guests.
        assert!(is_definitive_miss(
            "realdebrid",
            "debrid resolve failed: realdebrid: real-debrid: torrent is not cached (status: magnet_conversion)"
        ));
        assert!(is_definitive_miss(
            "premiumize",
            "debrid resolve failed: premiumize: premiumize: torrent is not cached"
        ));
        // Another provider's miss, HTTP errors quoting the wording, traps and timeouts never count.
        assert!(!is_definitive_miss(
            "premiumize",
            "debrid resolve failed: realdebrid: real-debrid: torrent is not cached"
        ));
        assert!(!is_definitive_miss(
            "realdebrid",
            "debrid resolve failed: realdebrid: HTTP 503: torrent is not cached"
        ));
        assert!(!is_definitive_miss(
            "realdebrid",
            "debrid resolve failed: realdebrid: real-debrid: HTTP 503 <html>torrent is not cached</html>"
        ));
        assert!(!is_definitive_miss(
            "realdebrid",
            "debrid resolve failed: realdebrid: trapped: torrent is not cached"
        ));
        assert!(!is_definitive_miss(
            "realdebrid",
            "debrid resolve failed: realdebrid: timed out after 20000 ms"
        ));
        assert!(!is_definitive_miss(
            "realdebrid",
            "debrid resolve failed: realdebrid: real-debrid: torrent is not cached, HTTP 429 too many requests"
        ));
        assert!(is_rate_limited("HTTP 429 Too Many Requests"));
    }

    #[tokio::test]
    async fn an_enrolled_tv_resolves_only_for_itself() {
        let (base, state, dir) = test_server_with(|c| c.require_auth = true).await;
        let client = reqwest::Client::new();
        let tv_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        let enrolled: serde_json::Value = client
            .post(format!("{base}/api/v1/pairing/exchange"))
            .json(&json!({"code": tv_code, "role": "tv", "device_id": "tv-1"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let tv_token = enrolled["token"].as_str().unwrap();
        let status = client
            .get(format!("{base}/api/v1/system/status"))
            .bearer_auth(tv_token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(
            status.headers()[header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .contains("no-store")
        );
        let snapshot = status.json::<velvet_proto::SystemStatus>().await.unwrap();
        assert!(
            snapshot
                .providers
                .iter()
                .all(|row| !row.provider.contains('/'))
        );
        let arrival = MediaItem {
            id: "movie:329865".into(),
            ids: velvet_proto::ExternalIds {
                tmdb: Some(329865),
                imdb: None,
                trakt: None,
            },
            kind: velvet_proto::MediaKind::Movie,
            title: "Arrival".into(),
            year: Some(2016),
            premiered: None,
            overview: String::new(),
            rating: None,
            rating_source: None,
            mdblist_score: None,
            runtime_mins: None,
            certification: None,
            director: None,
            genres: Vec::new(),
            poster_path: None,
            landscape_path: None,
            backdrop_path: None,
            clearlogo_path: None,
            trailer_youtube_key: None,
            original_language: None,
            palette: velvet_proto::AdaptivePalette::default(),
            progress: None,
            up_next: None,
            work_id: None,
            airing: None,
            poster_has_title: true,
            backdrop_is_composed: false,
            connections: Vec::new(),
            run: None,
            print_ready: None,
            owned: None,
            ended: None,
            saved: false,
            watched: false,
        };
        state.db.upsert_catalog_item(&arrival).await.unwrap();
        // Another TV's verified print, which a forged `device_id` must never touch.
        let earlier = std::time::Instant::now();
        state.prints.record("tv-2", "movie:329865", true, earlier);
        state.prints.record("tv-1", "movie:329865", true, earlier);
        let res = client
            .post(format!("{base}/api/v1/streams/resolve"))
            .bearer_auth(tv_token)
            .json(&json!({
                "media_id": "movie:329865", "ids": {"tmdb": null, "imdb": null, "trakt": null},
                "kind": "movie", "title": "Arrival", "year": 2016, "season": null, "episode": null,
                "device_id": "tv-2"
            }))
            .send()
            .await
            .unwrap();
        assert!(res.status().is_success(), "{}", res.status());
        let trace = state.resolve_traces().pop().unwrap();
        assert_eq!(
            trace.device_id.as_deref(),
            Some("tv-1"),
            "the bearer's TV, not the claimed one"
        );
        assert!(
            state.prints.is_ready("tv-2", "movie:329865"),
            "the forged device keeps its own verdict"
        );
        assert!(
            !state.prints.is_ready("tv-1", "movie:329865"),
            "the enrolled TV's own resolve found no verified print and cleared its badge"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn enrolled_tv_owns_its_websocket_route() {
        use tokio_tungstenite::connect_async;
        use tokio_tungstenite::tungstenite::{Message as WsMessage, client::IntoClientRequest};
        use velvet_proto::DpadAction;

        let (base, state, dir) = test_server_with(|c| c.require_auth = true).await;
        let client = reqwest::Client::new();
        let exchange = |body: serde_json::Value| {
            client
                .post(format!("{base}/api/v1/pairing/exchange"))
                .json(&body)
        };
        let tv_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        let enrolled: serde_json::Value =
            exchange(json!({"code": tv_code, "role": "tv", "device_id": "tv-1"}))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
        let tv_token = enrolled["token"].as_str().unwrap();
        let next_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        assert_ne!(tv_code, next_code);
        assert_eq!(
            exchange(json!({"code": next_code, "role": "tv", "device_id": "tv-1"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );

        let remote_token = state
            .exchange_pairing(
                IpAddr::from([127, 0, 0, 1]),
                &state.pairing_info().pair_code,
                "Phone",
                EnrolledRole::Remote,
            )
            .await
            .unwrap();
        let ticket: serde_json::Value = client
            .post(format!("{base}/api/v1/ws/ticket"))
            .bearer_auth(&remote_token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let profile = DeviceProfile::fire_tv_aftdct31("tv-1");
        let register = |token: &str, profile: &DeviceProfile| {
            client
                .post(format!("{base}/api/v1/devices/register"))
                .bearer_auth(token)
                .json(profile)
        };
        assert_eq!(
            register(&remote_token, &profile)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let other = DeviceProfile::fire_tv_aftdct31("another-tv");
        assert_eq!(
            register(tv_token, &other).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            register(tv_token, &profile).send().await.unwrap().status(),
            StatusCode::OK
        );

        let ws_url = base.replacen("http", "ws", 1) + "/ws/remote";
        let mut request = ws_url.as_str().into_client_request().unwrap();
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {tv_token}").parse().unwrap(),
        );
        let (mut tv, _) = connect_async(request).await.unwrap();
        let event = |event| WsMessage::Text(serde_json::to_string(&event).unwrap().into());
        tv.send(event(RemoteEvent::RegisterDevice {
            profile: profile.clone(),
        }))
        .await
        .unwrap();

        // Wait for the TV's online list update before trying to take its route.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(Ok(WsMessage::Text(message))) = tv.next().await {
                if message.contains("\"online\":true") {
                    return;
                }
            }
            panic!("TV did not come online");
        })
        .await
        .unwrap();
        let (mut remote, _) = connect_async(format!(
            "{ws_url}?ticket={}",
            ticket["ticket"].as_str().unwrap()
        ))
        .await
        .unwrap();
        remote
            .send(event(RemoteEvent::RegisterDevice {
                profile: DeviceProfile {
                    name: "impostor".into(),
                    ..profile
                },
            }))
            .await
            .unwrap();
        remote
            .send(event(RemoteEvent::DeviceState {
                device_id: "tv-1".into(),
                device_name: "impostor".into(),
                screen: "fake".into(),
                now_playing: None,
                telemetry: None,
            }))
            .await
            .unwrap();
        remote
            .send(event(RemoteEvent::Dpad {
                target_device_id: "tv-1".into(),
                action: DpadAction::Select,
                repeat: false,
            }))
            .await
            .unwrap();
        let routed = tokio::time::timeout(std::time::Duration::from_secs(2), tv.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(routed.into_text().unwrap().contains("\"type\":\"dpad\""));
        assert_ne!(state.hub.devices()[0].name, "impostor");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn enrolled_tv_reconnect_atomically_replaces_stale_socket_without_offline_flicker() {
        use tokio_tungstenite::connect_async;
        use tokio_tungstenite::tungstenite::{Message as WsMessage, client::IntoClientRequest};

        let (base, state, dir) = test_server_with(|c| c.require_auth = true).await;
        let client = reqwest::Client::new();
        let tv_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        let enrolled: serde_json::Value = client
            .post(format!("{base}/api/v1/pairing/exchange"))
            .json(&json!({"code": tv_code, "role": "tv", "device_id": "tv-takeover"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let tv_token = enrolled["token"].as_str().unwrap();

        let ws_url = base.replacen("http", "ws", 1) + "/ws/remote";
        let connect_tv = || {
            let mut req = ws_url.as_str().into_client_request().unwrap();
            req.headers_mut().insert(
                header::AUTHORIZATION,
                format!("Bearer {tv_token}").parse().unwrap(),
            );
            connect_async(req)
        };
        let profile = DeviceProfile::fire_tv_aftdct31("tv-takeover");
        let reg_msg = WsMessage::Text(
            serde_json::to_string(&RemoteEvent::RegisterDevice {
                profile: profile.clone(),
            })
            .unwrap()
            .into(),
        );

        let (mut tv_old, _) = connect_tv().await.unwrap();
        tv_old.send(reg_msg.clone()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(Ok(WsMessage::Text(m))) = tv_old.next().await {
                if m.contains("\"online\":true") {
                    return;
                }
            }
            panic!("first TV socket never came online");
        })
        .await
        .unwrap();

        // Reconnect while the old socket is still open (simulating half-open blackout).
        let (mut tv_new, _) = connect_tv().await.unwrap();
        tv_new.send(reg_msg).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(Ok(WsMessage::Text(m))) = tv_new.next().await {
                if m.contains("\"online\":true") {
                    return;
                }
            }
            panic!("replacement TV socket never came online");
        })
        .await
        .unwrap();

        // Old socket must be closed with 4001 (replaced) while the device stays online.
        let old_close = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(item) = tv_old.next().await {
                if let Ok(WsMessage::Close(frame)) = item {
                    return frame.map(|f| u16::from(f.code));
                }
            }
            None
        })
        .await
        .unwrap();
        assert_eq!(old_close, Some(4001));
        assert!(state.hub.device("tv-takeover").unwrap().online);

        // Dropping the old socket must not flip the new socket offline.
        drop(tv_old);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(state.hub.device("tv-takeover").unwrap().online);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn open_lan_live_owner_protected_and_silent_ghost_replaced() {
        use tokio_tungstenite::connect_async;
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        let (base, state, dir) = test_server_with(|c| c.require_auth = false).await;
        let ws_url = base.replacen("http", "ws", 1) + "/ws/remote";
        let profile = DeviceProfile::fire_tv_aftdct31("tv-open");
        let reg_msg = WsMessage::Text(
            serde_json::to_string(&RemoteEvent::RegisterDevice {
                profile: profile.clone(),
            })
            .unwrap()
            .into(),
        );

        // 1. Live owner that actively reads (and auto-pongs) keeps ownership; challenger gets 1013.
        let (mut live_owner, _) = connect_async(&ws_url).await.unwrap();
        live_owner.send(reg_msg.clone()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(Ok(WsMessage::Text(m))) = live_owner.next().await {
                if m.contains("\"online\":true") {
                    return;
                }
            }
            panic!("live owner did not register");
        })
        .await
        .unwrap();

        let owner_pump = tokio::spawn(async move {
            while let Some(Ok(msg)) = live_owner.next().await {
                if let WsMessage::Ping(payload) = msg {
                    let _ = live_owner.send(WsMessage::Pong(payload)).await;
                }
            }
        });

        let (mut challenger, _) = connect_async(&ws_url).await.unwrap();
        challenger.send(reg_msg.clone()).await.unwrap();
        let close_code = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(item) = challenger.next().await {
                if let Ok(WsMessage::Close(frame)) = item {
                    return frame.map(|f| u16::from(f.code));
                }
            }
            None
        })
        .await
        .unwrap();
        assert_eq!(close_code, Some(1013));
        assert!(state.hub.device("tv-open").unwrap().online);
        owner_pump.abort();

        // 2. Silent half-open ghost (never reads / never pongs) is evicted after the probe window.
        let (ghost_base, ghost_state, ghost_dir) =
            test_server_with(|c| c.require_auth = false).await;
        let ghost_ws_url = ghost_base.replacen("http", "ws", 1) + "/ws/remote";
        let (mut ghost, _) = connect_async(&ghost_ws_url).await.unwrap();
        ghost.send(reg_msg.clone()).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(Ok(WsMessage::Text(m))) = ghost.next().await {
                if m.contains("\"online\":true") {
                    return;
                }
            }
            panic!("ghost owner did not register");
        })
        .await
        .unwrap();

        // Leave `ghost` unpolled so it never replies to the server's liveness Ping.
        let (mut reconnector, _) = connect_async(&ghost_ws_url).await.unwrap();
        reconnector.send(reg_msg).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(6), async {
            while let Some(Ok(WsMessage::Text(m))) = reconnector.next().await {
                if m.contains("\"online\":true") {
                    return;
                }
            }
            panic!("reconnector did not take over silent ghost");
        })
        .await
        .unwrap();
        assert!(ghost_state.hub.device("tv-open").unwrap().online);
        drop(ghost);
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(ghost_dir);
    }

    #[tokio::test]
    async fn recovery_play_returns_409_superseded_when_another_device_took_over() {
        let (base, state, dir) = test_server_with(|c| c.require_auth = false).await;
        let client = reqwest::Client::new();

        let (tv_conn, _tv_rx) = state.hub.connect().unwrap();
        assert!(
            state
                .hub
                .register_device(tv_conn, DeviceProfile::fire_tv_aftdct31("tv-a"))
        );

        let phone_principal = crate::playhead::Principal {
            id: "phone:iphone".into(),
            tv: None,
            peer: Some("127.0.0.1".parse().unwrap()),
            name: "iPhone".into(),
        };
        let _phone_pid = crate::playhead::after_play(
            &state,
            &phone_principal,
            crate::playhead::PlayStarted {
                media_id: Some("movie:13398"),
                season: None,
                episode: None,
                claimed_device: None,
                attempt_id: None,
                source: None,
                expected_playback_id: None,
                strict_expected: false,
                switch_seq: None,
            },
        )
        .await
        .unwrap();

        // TV tries to auto-recover its older playback_id after an outage:
        // Brain must refuse with 409 SUPERSEDED before resolving anything.
        let resp = client
            .post(format!("{base}/api/v1/streams/play"))
            .json(&json!({
                "media_id": "movie:13398",
                "device_id": "tv-a",
                "expected_playback_id": "old-tv-playback-id",
                "direct_url": "http://127.0.0.1:1/unused.mkv",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let body: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(body["code"], "SUPERSEDED");
        assert_eq!(body["reason"], "superseded");
        assert_eq!(body["owner_name"], "iPhone");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn wan_offline_gates_online_play_and_exposes_health_state() {
        struct AlwaysOfflineProbe;
        impl crate::wan::WanProbe for AlwaysOfflineProbe {
            fn reach(
                &self,
                _target: &'static str,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>> {
                Box::pin(async { false })
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "velvet-brain-wan-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::config::BrainConfig {
            data_dir: dir.clone(),
            require_auth: false,
            ..Default::default()
        };
        let state = Arc::new(
            BrainState::new(cfg, velvet_plugins::SecretConfig::default())
                .await
                .unwrap()
                .with_wan_probe(Arc::new(AlwaysOfflineProbe)),
        );
        state.initialize().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = create_router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // Cold-start detection from WanState::Unknown via diagnostic /health?check_wan=1
        // without manually priming state.wan.confirm_offline().
        assert_eq!(state.wan.state(), crate::wan::WanState::Unknown);
        let health: serde_json::Value = client
            .get(format!("{base}/health?check_wan=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health["status"], "ok");
        assert_eq!(health["wan"], "offline");

        // LAN direct URLs stay playable during a WAN outage and carry stream_route: "local".
        let lan_resp = client
            .post(format!("{base}/api/v1/streams/play"))
            .json(&json!({
                "media_id": "movie:13398",
                "direct_url": "http://192.168.1.50:8096/video.mkv",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(lan_resp.status(), StatusCode::OK);
        let lan_body: serde_json::Value = lan_resp.json().await.unwrap();
        assert_eq!(lan_body["stream_route"], "local");

        // Online direct URLs are gated with 503 BRAIN_NO_INTERNET.
        let play_resp = client
            .post(format!("{base}/api/v1/streams/play"))
            .json(&json!({
                "media_id": "movie:13398",
                "direct_url": "https://example.invalid/video.mkv",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(play_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            play_resp
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("5")
        );
        let body: serde_json::Value = play_resp.json().await.unwrap();
        assert_eq!(body["code"], "BRAIN_NO_INTERNET");
        assert_eq!(body["retry_after"], 5);

        server.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remote_static_rejects_symlinks_outside_root() {
        let remote_dir =
            std::env::temp_dir().join(format!("velvet-remote-root-{}", std::process::id()));
        std::fs::create_dir_all(&remote_dir).unwrap();
        std::fs::write(remote_dir.join("app.js"), "console.log('ok')").unwrap();
        let secret =
            std::env::temp_dir().join(format!("velvet-remote-secret-{}", std::process::id()));
        std::fs::write(&secret, "TOP-SECRET").unwrap();
        let link = remote_dir.join("leak.txt");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let root = remote_dir.clone();
        let (base, _state, dir) = test_server_with(move |c| c.web_remote_dir = root).await;
        let client = reqwest::Client::new();
        let ok = client
            .get(format!("{base}/remote/app.js"))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.text().await.unwrap(), "console.log('ok')");
        let leak = client
            .get(format!("{base}/remote/leak.txt"))
            .send()
            .await
            .unwrap();
        assert!(!leak.text().await.unwrap().contains("TOP-SECRET"));
        let _ = std::fs::remove_file(secret);
        let _ = std::fs::remove_dir_all(remote_dir);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn api_and_remote_are_compressed_and_remote_assets_revalidate_with_etags() {
        let web_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web-remote");
        let (base, state, dir) = test_server_with(move |c| c.web_remote_dir = web_dir).await;
        // Raw client: no transparent decompression, so headers are visible.
        let raw = reqwest::Client::builder().no_gzip().build().unwrap();

        let home = raw
            .get(format!("{base}/api/v1/home"))
            .header(header::ACCEPT_ENCODING, "gzip")
            .send()
            .await
            .unwrap();
        assert_eq!(home.status(), StatusCode::OK);
        assert_eq!(home.headers()[header::CONTENT_ENCODING], "gzip");
        let gz = home.bytes().await.unwrap();
        assert_eq!(&gz[..2], &[0x1f, 0x8b]);
        // Clients that ask for nothing get identity JSON.
        let plain = raw.get(format!("{base}/api/v1/home")).send().await.unwrap();
        assert!(plain.headers().get(header::CONTENT_ENCODING).is_none());
        let plain_bytes = plain.bytes().await.unwrap();
        assert!(
            gz.len() * 3 < plain_bytes.len(),
            "gzip {} vs identity {}",
            gz.len(),
            plain_bytes.len()
        );
        // Browser Accept-Encoding lists negotiate gzip (Brotli/zstd disabled to
        // keep per-stream encoder RAM out of glibc worker arenas).
        let browser = raw
            .get(format!("{base}/api/v1/home"))
            .header(header::ACCEPT_ENCODING, "gzip, deflate, br, zstd")
            .send()
            .await
            .unwrap();
        assert_eq!(browser.headers()[header::CONTENT_ENCODING], "gzip");
        let br_only = raw
            .get(format!("{base}/api/v1/home"))
            .header(header::ACCEPT_ENCODING, "br")
            .send()
            .await
            .unwrap();
        assert!(br_only.headers().get(header::CONTENT_ENCODING).is_none());
        // The transparent-decompressing client sees the same JSON.
        let decoded: serde_json::Value = reqwest::Client::new()
            .get(format!("{base}/api/v1/home"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(decoded["rails"].as_array().unwrap().len() >= 6);

        // Artwork is already JPEG/WebP: never re-compressed, still immutable.
        let poster = decoded["rails"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|r| r["items"][0]["poster_path"].as_str().map(str::to_string))
            .unwrap();
        let art = raw
            .get(format!("{base}{poster}"))
            .header(header::ACCEPT_ENCODING, "gzip, br, zstd")
            .send()
            .await
            .unwrap();
        assert_eq!(art.status(), StatusCode::OK);
        assert!(art.headers().get(header::CONTENT_ENCODING).is_none());

        // Mutable shell file: compressed, no-cache + ETag, 304 on revalidation.
        let js = raw
            .get(format!("{base}/remote/app.js"))
            .header(header::ACCEPT_ENCODING, "gzip")
            .send()
            .await
            .unwrap();
        assert_eq!(js.status(), StatusCode::OK);
        assert_eq!(js.headers()[header::CONTENT_ENCODING], "gzip");
        assert_eq!(js.headers()[header::CACHE_CONTROL], "public, no-cache");
        assert!(
            js.headers()
                .get(header::VARY)
                .is_none_or(|v| !v.to_str().unwrap().contains("origin"))
        );
        let etag = js.headers()[header::ETAG].clone();
        assert!(etag.to_str().unwrap().starts_with('"'));
        let revalidated = raw
            .get(format!("{base}/remote/app.js"))
            .header(header::IF_NONE_MATCH, etag.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(revalidated.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(revalidated.headers()[header::ETAG], etag);
        assert!(revalidated.bytes().await.unwrap().is_empty());
        let stale = raw
            .get(format!("{base}/remote/app.js"))
            .header(header::IF_NONE_MATCH, "\"not-the-etag\"")
            .send()
            .await
            .unwrap();
        assert_eq!(stale.status(), StatusCode::OK);
        // The HTML shell is never stored and never leaks its URL via Referer,
        // whether freshly read or served from the in-memory asset cache.
        for _ in 0..2 {
            let index = raw.get(format!("{base}/remote")).send().await.unwrap();
            assert_eq!(index.status(), StatusCode::OK);
            assert_eq!(index.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(index.headers()[header::REFERRER_POLICY], "no-referrer");
            assert!(!index.headers().contains_key(header::ETAG));
        }

        // Fonts/icons: immutable for a year, fonts never re-compressed.
        let font = raw
            .get(format!(
                "{base}/remote/fonts/plus-jakarta-sans-regular.woff2"
            ))
            .header(header::ACCEPT_ENCODING, "gzip")
            .send()
            .await
            .unwrap();
        assert_eq!(font.status(), StatusCode::OK);
        assert_eq!(font.headers()[header::CONTENT_TYPE], "font/woff2");
        assert_eq!(
            font.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert!(font.headers().get(header::CONTENT_ENCODING).is_none());
        let icon = raw
            .get(format!("{base}/remote/icons/icon-192.png"))
            .send()
            .await
            .unwrap();
        assert_eq!(icon.status(), StatusCode::OK);
        assert_eq!(icon.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(
            icon.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        assert!(
            state
                .remote_assets
                .lock()
                .unwrap()
                .contains_key("icons/icon-192.png")
        );
        let manifest = raw
            .get(format!("{base}/remote/manifest.webmanifest"))
            .send()
            .await
            .unwrap();
        assert_eq!(manifest.status(), StatusCode::OK);
        assert_eq!(
            manifest.headers()[header::CONTENT_TYPE],
            "application/manifest+json"
        );
        let fallback_bytes = axum::body::to_bytes(
            remote_fallback("Remote unavailable in test.").into_body(),
            usize::MAX,
        )
        .await
        .unwrap();
        let fallback_text = String::from_utf8(fallback_bytes.to_vec()).unwrap();
        assert!(fallback_text.contains("Remote unavailable in test."));
        assert!(fallback_text.contains("wordmark-svg"));
        assert!(fallback_text.contains("Companion Remote"));
        let fallback_lower = fallback_text.to_ascii_lowercase();
        assert!(
            !fallback_lower.contains("48101a"),
            "retired v1 oxblood in remote_fallback"
        );
        assert!(
            fallback_lower.contains("e9dabb"),
            "quiet champagne lamplight rim missing in remote_fallback"
        );

        // Missing subresources are real 404s, not the HTML fallback page.
        for missing in ["fonts/nope.woff2", "icons/nope.png", "missing.js"] {
            let resp = raw
                .get(format!("{base}/remote/{missing}"))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{missing}");
            assert!(!resp.text().await.unwrap().contains("<html"), "{missing}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn admin_authorization_matrix_enforces_scopes_origins_and_roles() {
        // 1. Open LAN brain with unconfigured secrets: FirstRunLan allows local /setup/secrets,
        //    but X-Forwarded-For / Forwarded / untrusted Origin must be rejected, and Token/SetupToken
        //    scopes (/setup/token, /diagnostics) still require credentials.
        let (open_base, open_state, open_dir) = test_server_with(|c| {
            c.require_auth = false;
        })
        .await;
        let client = reqwest::Client::new();

        // Untrusted Origin rejected with 403 across admin routes.
        let bad_origin = client
            .get(format!("{open_base}/api/v1/diagnostics"))
            .header(header::ORIGIN, "https://evil.example")
            .header(admin::ADMIN_HEADER, &open_state.admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

        // X-Forwarded-For / Forwarded disables FirstRunLan bypass on /setup/validate.
        for (hdr, val) in [
            ("x-forwarded-for", "192.168.1.9"),
            ("forwarded", "for=192.168.1.9"),
        ] {
            let resp = client
                .post(format!("{open_base}/api/v1/setup/validate"))
                .header(hdr, val)
                .json(&json!({ "slot": "tmdb", "value": "dummy" }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "header {hdr}");
        }

        // Token-scoped route rejects setup token; SetupToken-scoped route accepts setup token.
        let setup_tok = open_state.mint_setup_token().unwrap().token;
        let mint_with_setup = client
            .post(format!("{open_base}/api/v1/setup/token"))
            .header(admin::SETUP_HEADER, &setup_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(mint_with_setup.status(), StatusCode::UNAUTHORIZED);

        let diag_with_setup = client
            .get(format!("{open_base}/api/v1/diagnostics"))
            .header(admin::SETUP_HEADER, &setup_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(diag_with_setup.status(), StatusCode::OK);
        let _ = std::fs::remove_dir_all(open_dir);

        // 2. Auth-enabled brain: TV bearer is rejected on admin routes; Remote bearer is accepted.
        let (auth_base, auth_state, auth_dir) = test_server_with(|c| {
            c.require_auth = true;
        })
        .await;
        let tv_code = crate::identity::load_tv_pair_code(&auth_dir).unwrap();
        let tv_enrolled: serde_json::Value = client
            .post(format!("{auth_base}/api/v1/pairing/exchange"))
            .json(&json!({ "code": tv_code, "role": "tv", "device_id": "tv-admin-test" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let tv_token = tv_enrolled["token"].as_str().unwrap();
        let tv_diag = client
            .get(format!("{auth_base}/api/v1/diagnostics"))
            .bearer_auth(tv_token)
            .send()
            .await
            .unwrap();
        assert_eq!(tv_diag.status(), StatusCode::UNAUTHORIZED);

        let code = auth_state.pairing_info().pair_code;
        let remote_resp: serde_json::Value = client
            .post(format!("{auth_base}/api/v1/pairing/exchange"))
            .json(&json!({ "code": code, "role": "remote", "device_name": "Phone" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let remote_token = remote_resp["token"].as_str().unwrap();
        let remote_diag = client
            .get(format!("{auth_base}/api/v1/diagnostics"))
            .bearer_auth(remote_token)
            .send()
            .await
            .unwrap();
        assert_eq!(remote_diag.status(), StatusCode::OK);
        let _ = std::fs::remove_dir_all(auth_dir);
    }

    #[tokio::test]
    async fn history_routes_enforce_auth_validation_and_remove_restore_round_trip() {
        use chrono::TimeZone;

        // 1. Open LAN server: test validation (400/404), history feeds, remove, tombstone, restore.
        let (base, state, dir) = test_server_with(|c| c.require_auth = false).await;
        let client = reqwest::Client::new();

        // Blank media_id / removal_id -> 400; unknown removal_id -> 404.
        let bad_remove = client
            .post(format!("{base}/api/v1/history/remove"))
            .json(&json!({ "media_id": "   " }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_remove.status(), StatusCode::BAD_REQUEST);

        let bad_restore = client
            .post(format!("{base}/api/v1/history/restore"))
            .json(&json!({ "removal_id": "" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_restore.status(), StatusCode::BAD_REQUEST);

        let missing_restore = client
            .post(format!("{base}/api/v1/history/restore"))
            .json(&json!({ "removal_id": "nonexistent-id" }))
            .send()
            .await
            .unwrap();
        assert_eq!(missing_restore.status(), StatusCode::NOT_FOUND);

        // Record progress via /api/v1/progress and verify history feed returns it.
        let prog = WatchProgress {
            media_id: "movie:707".into(),
            kind: MediaKind::Movie,
            title: "Arrival".into(),
            season: None,
            episode: None,
            position_secs: 1800.0,
            duration_secs: Some(6960.0),
            percent: 25.8,
            watched: false,
            last_played: Utc.with_ymd_and_hms(2026, 10, 12, 18, 0, 0).unwrap(),
        };
        assert_eq!(
            client
                .post(format!("{base}/api/v1/progress"))
                .json(&prog)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        let feed: velvet_proto::FeedPageResponse = client
            .get(format!("{base}/api/v1/feed/history_movies?page=1"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(feed.title, "History");
        assert_eq!(feed.section, "movies");
        assert_eq!(feed.items.len(), 1);
        assert_eq!(feed.items[0].id, "movie:707");

        // Remove from history -> 200 and disappears from feed.
        let removed: HistoryRemoveResponse = client
            .post(format!("{base}/api/v1/history/remove"))
            .json(&json!({ "media_id": "movie:707" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(removed.media_id, "movie:707");
        assert_eq!(removed.removed_rows, 1);
        assert!(!removed.removal_id.is_empty());

        let after_remove: velvet_proto::FeedPageResponse = client
            .get(format!("{base}/api/v1/feed/history_movies?page=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(after_remove.items.is_empty());

        // Stale batch re-import is blocked by tombstone.
        let stale_batch: serde_json::Value = client
            .post(format!("{base}/api/v1/progress/batch"))
            .json(&json!({ "items": [prog] }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(stale_batch["upserted"], 0);

        // Restore -> 200 and reappears in history feed.
        let restored: HistoryRestoreResponse = client
            .post(format!("{base}/api/v1/history/restore"))
            .json(&json!({ "removal_id": removed.removal_id }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(restored.media_id, "movie:707");
        assert_eq!(restored.restored_rows, 1);
        assert!(restored.latest_progress.is_some());

        let after_restore: velvet_proto::FeedPageResponse = client
            .get(format!("{base}/api/v1/feed/history_movies?page=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(after_restore.items.len(), 1);
        assert_eq!(after_restore.items[0].id, "movie:707");
        drop(state);
        let _ = std::fs::remove_dir_all(dir);

        // 2. Auth-enabled server: unauthenticated rejected (401); TV & Remote bearers allowed.
        let (auth_base, auth_state, auth_dir) = test_server_with(|c| c.require_auth = true).await;
        for path in ["/api/v1/history/remove", "/api/v1/history/restore"] {
            let unauth = client
                .post(format!("{auth_base}{path}"))
                .json(&json!({ "media_id": "movie:1", "removal_id": "r1" }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                unauth.status(),
                StatusCode::UNAUTHORIZED,
                "{path} must require auth"
            );
        }

        let tv_code = crate::identity::load_tv_pair_code(&auth_dir).unwrap();
        let tv_enrolled: serde_json::Value = client
            .post(format!("{auth_base}/api/v1/pairing/exchange"))
            .json(&json!({ "code": tv_code, "role": "tv", "device_id": "tv-hist-auth" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let tv_token = tv_enrolled["token"].as_str().unwrap();

        let code = auth_state.pairing_info().pair_code;
        let remote_enrolled: serde_json::Value = client
            .post(format!("{auth_base}/api/v1/pairing/exchange"))
            .json(&json!({ "code": code, "role": "remote", "device_name": "Phone" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let remote_token = remote_enrolled["token"].as_str().unwrap();

        assert_eq!(
            client
                .post(format!("{auth_base}/api/v1/history/remove"))
                .bearer_auth(tv_token)
                .json(&json!({ "media_id": "movie:1" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            client
                .post(format!("{auth_base}/api/v1/history/remove"))
                .bearer_auth(remote_token)
                .json(&json!({ "media_id": "movie:2" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            client
                .post(format!("{auth_base}/api/v1/history/restore"))
                .bearer_auth(tv_token)
                .json(&json!({ "removal_id": "missing" }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let _ = std::fs::remove_dir_all(auth_dir);
    }

    #[tokio::test]
    async fn studio_and_network_feeds_decode_percent_encoded_unions_and_refuse_unknown_shelves() {
        let (base, state, dir) = test_server_with(|c| c.require_auth = false).await;
        let client = reqwest::Client::new();

        // A warm Searchlight page (TMDb OR-union 127929|43) under its clean catalog key.
        let page = json!({"has_more": false, "items": [{
            "id": "movie:120467", "ids": {"tmdb": 120467}, "kind": "movie",
            "title": "The Grand Budapest Hotel", "overview": "", "genres": [],
            "palette": {"focus_rgb": [233, 218, 187], "ambient_rgb": [24, 19, 16], "on_focus_rgb": [18, 16, 14]}
        }]});
        let key = format!(
            "{}:studio:movie:127929|43:1",
            crate::series::FEED_PAGE_CACHE_VERSION
        );
        state.db.kv_set(&key, &page.to_string()).await.unwrap();

        // The TV's OkHttp path-segment encoding sends `|` as %7C (and may encode `:`).
        for path in ["studio:movie:127929%7C43", "studio%3Amovie%3A127929%7C43"] {
            let feed: velvet_proto::FeedPageResponse = client
                .get(format!("{base}/api/v1/feed/{path}?page=1"))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(feed.feed, "studio:movie:127929|43", "{path}");
            assert_eq!(feed.title, "Searchlight");
            assert_eq!(feed.section, "movies");
            assert_eq!(feed.items.len(), 1);
        }

        // Keys outside the curated catalog never reach TMDb: a fixed 400, input not echoed.
        for path in [
            "studio:movie:999999",
            "studio:movie:41077%26api_key%3Dx",
            "network:tv:49%7C3186%7C1",
            "network:tv:49",
            // An encoded slash stays in the one path parameter; the plugin host
            // would route `tmdb/<feed>` straight to TMDb.
            "tmdb%2Fstudio:movie:999999",
            "tmdb%2Fstudio:movie:41077",
        ] {
            let res = client
                .get(format!("{base}/api/v1/feed/{path}?page=1"))
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{path}");
            let body = res.text().await.unwrap();
            assert!(
                body.contains("unknown studio or network shelf"),
                "{path}: {body}"
            );
            assert!(
                !body.contains("999999") && !body.contains("api_key"),
                "{path}: {body}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn household_prefs_default_validate_store_and_broadcast() {
        let (base, state, dir) = test_server().await;
        let client = reqwest::Client::new();
        let url = format!("{base}/api/v1/household/prefs");
        let get = || async {
            let res = client.get(&url).send().await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
            res.json::<serde_json::Value>().await.unwrap()
        };
        let post = |body: serde_json::Value| client.post(&url).json(&body).send();
        assert_eq!(
            get().await,
            json!({"lights_out_mins": 1380, "is_default": true, "rev": 0})
        );

        // A connected screen (raw hub client) hears every stored change.
        let (_screen, mut rx) = state.hub.connect().unwrap();
        while rx.try_recv().is_ok() {}

        let set = post(json!({"lights_out_mins": 1200})).await.unwrap();
        assert_eq!(set.status(), StatusCode::OK);
        assert_eq!(set.headers()[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(
            set.json::<serde_json::Value>().await.unwrap(),
            json!({"lights_out_mins": 1200, "is_default": false, "rev": 1})
        );
        let pushed: serde_json::Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(
            pushed,
            json!({"type": "household_prefs", "lights_out_mins": 1200, "rev": 1})
        );
        assert_eq!(
            state
                .db
                .kv_get(crate::household::HOUSEHOLD_PREFS_KEY)
                .await
                .unwrap()
                .as_deref(),
            Some(r#"{"lights_out_mins":1200,"rev":1}"#)
        );

        // 24:00 is stored as midnight.
        let midnight: serde_json::Value = post(json!({"lights_out_mins": 1440}))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(midnight["lights_out_mins"], 0);
        assert_eq!(midnight["rev"], 2);
        let _ = rx.try_recv().unwrap();

        // Out of window, negative, past u16 or not a number: 400, nothing stored or sent.
        for bad in [
            json!({"lights_out_mins": 720}),
            json!({"lights_out_mins": 241}),
            json!({"lights_out_mins": 1019}),
            json!({"lights_out_mins": 1441}),
            json!({"lights_out_mins": -5}),
            json!({"lights_out_mins": 70000}),
            json!({"lights_out_mins": "8pm"}),
        ] {
            let res = post(bad.clone()).await.unwrap();
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{bad}");
            assert_eq!(
                res.headers()[header::CACHE_CONTROL],
                "private, no-store",
                "{bad}"
            );
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(get().await["rev"], 2);

        // `null` turns Lights out Off.
        let off: serde_json::Value = post(json!({"lights_out_mins": null}))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            off,
            json!({"lights_out_mins": null, "is_default": false, "rev": 3})
        );
        let pushed: serde_json::Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(
            pushed,
            json!({"type": "household_prefs", "lights_out_mins": null, "rev": 3})
        );

        // A migrating TV never overwrites a stored choice; absent changes nothing.
        let kept: serde_json::Value =
            post(json!({"lights_out_mins": 1320, "only_if_default": true}))
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
        assert_eq!(
            kept,
            json!({"lights_out_mins": null, "is_default": false, "rev": 3})
        );
        let same: serde_json::Value = post(json!({})).await.unwrap().json().await.unwrap();
        assert_eq!(same["rev"], 3);
        assert!(rx.try_recv().is_err(), "unchanged prefs are not broadcast");
        assert_eq!(
            get().await,
            json!({"lights_out_mins": null, "is_default": false, "rev": 3})
        );
        let _ = std::fs::remove_dir_all(&dir);

        // On a fresh household the migration lands.
        let (base, _state, dir) = test_server().await;
        let first: serde_json::Value = client
            .post(format!("{base}/api/v1/household/prefs"))
            .json(&json!({"lights_out_mins": 1320, "only_if_default": true}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            first,
            json!({"lights_out_mins": 1320, "is_default": false, "rev": 1})
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn household_prefs_require_auth_and_stay_private() {
        let (base, _state, dir) = test_server_with(|c| c.require_auth = true).await;
        let res = reqwest::Client::new()
            .get(format!("{base}/api/v1/household/prefs"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
        let res = reqwest::Client::new()
            .post(format!("{base}/api/v1/household/prefs"))
            .json(&json!({"lights_out_mins": 1200}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn reconnecting_screens_and_registering_tvs_receive_household_prefs() {
        use tokio_tungstenite::connect_async;
        use tokio_tungstenite::tungstenite::Message as WsMessage;

        let (base, state, dir) = test_server().await;
        let applied = crate::household::apply_patch(
            &state,
            velvet_proto::HouseholdPrefsPatch {
                lights_out_mins: Some(Some(22 * 60 + 30)),
                only_if_default: false,
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(applied.prefs().rev, 1);
        let ws_url = base.replacen("http", "ws", 1) + "/ws/remote";
        type Ws = tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >;
        async fn next_text(ws: &mut Ws) -> String {
            match tokio::time::timeout(std::time::Duration::from_secs(2), ws.next()).await {
                Ok(Some(Ok(WsMessage::Text(text)))) => text.to_string(),
                other => panic!("expected a text frame, got {other:?}"),
            }
        }
        // A (re)connecting phone: device list, then the household's Lights out.
        let (mut phone, _) = connect_async(ws_url.as_str()).await.unwrap();
        assert!(
            next_text(&mut phone)
                .await
                .contains("\"type\":\"device_list\"")
        );
        let prefs: serde_json::Value = serde_json::from_str(&next_text(&mut phone).await).unwrap();
        assert_eq!(
            prefs,
            json!({"type": "household_prefs", "lights_out_mins": 1350, "rev": 1})
        );

        // A TV registering its device gets it before the list announcing it online.
        let (mut tv, _) = connect_async(ws_url.as_str()).await.unwrap();
        let _ = next_text(&mut tv).await; // device_list
        let _ = next_text(&mut tv).await; // household_prefs (open LAN: unknown client)
        let register = RemoteEvent::RegisterDevice {
            profile: DeviceProfile::fire_tv_aftdct31("tv-prefs"),
        };
        tv.send(WsMessage::Text(
            serde_json::to_string(&register).unwrap().into(),
        ))
        .await
        .unwrap();
        let pushed: serde_json::Value = serde_json::from_str(&next_text(&mut tv).await).unwrap();
        assert_eq!(pushed["type"], "household_prefs");
        assert_eq!(pushed["lights_out_mins"], 1350);
        let registered: serde_json::Value =
            serde_json::from_str(&next_text(&mut tv).await).unwrap();
        assert_eq!(registered["type"], "device_registered");
        assert!(next_text(&mut tv).await.contains("\"online\":true"));

        // A later change reaches both.
        crate::household::apply_patch(
            &state,
            velvet_proto::HouseholdPrefsPatch {
                lights_out_mins: Some(None),
                only_if_default: false,
            },
        )
        .await
        .unwrap()
        .unwrap();
        for ws in [&mut phone, &mut tv] {
            let mut seen = None;
            for _ in 0..4 {
                let text = next_text(ws).await;
                if text.contains("household_prefs") {
                    seen = Some(text);
                    break;
                }
            }
            let event: serde_json::Value =
                serde_json::from_str(&seen.expect("household_prefs pushed")).unwrap();
            assert_eq!(
                event,
                json!({"type": "household_prefs", "lights_out_mins": null, "rev": 2})
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A tiny TMDb stand-in for "More like this" (recommendations, similar,
    /// and the origin's own record).
    async fn spawn_similar_tmdb() -> String {
        use axum::routing::get as axum_get;
        let row = |id: u64, title: &str, date: &str| {
            json!({"id": id, "title": title, "release_date": date, "poster_path": format!("/p{id}.jpg"),
                   "vote_average": 7.0, "vote_count": 100, "original_language": "en"})
        };
        let recs = json!({"results": [row(2, "Older Pick", "1999-01-01"), row(1, "Origin Film", "2016-01-01"),
                                      row(3, "Newer Pick", "2021-01-01"),
                                      {"id": 9, "title": "No Poster", "release_date": "2020-01-01"}],
                          "total_results": 4});
        let similar = json!({"results": [row(3, "Newer Pick", "2021-01-01"), row(4, "Middle Pick", "2010-01-01")],
                             "total_results": 2});
        let app = Router::new()
            .route(
                "/movie/1/recommendations",
                axum_get(move || async move { Json(recs) }),
            )
            .route(
                "/movie/1/similar",
                axum_get(move || async move { Json(similar) }),
            )
            .route(
                "/movie/1",
                axum_get(|| async { Json(json!({"id": 1, "title": "Origin Film"})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn similar_wall_serves_recommendations_in_order_and_validates_its_node() {
        let tmdb = spawn_similar_tmdb().await;
        let (base, state, dir) = test_server_with(|c| c.tmdb_api_base = Some(tmdb.clone())).await;
        state
            .update_secret_slot("tmdb", Some("test-key".into()), false)
            .unwrap();
        let client = reqwest::Client::new();
        let wall = |query: &str| {
            client
                .get(format!(
                    "{base}/api/v1/connections/work/tmdb:movie:1?{query}"
                ))
                .send()
        };

        // Nothing cached yet: the local-only first paint has no wall.
        assert_eq!(
            wall("role=similar_to&local=1").await.unwrap().status(),
            StatusCode::NOT_FOUND
        );

        let res = wall("role=similar_to").await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()[header::CACHE_CONTROL], "private, no-store");
        let body: serde_json::Value = res.json().await.unwrap();
        assert_eq!(body["role"], "similar_to");
        assert_eq!(body["kind"], "work");
        assert_eq!(body["id"], "tmdb:movie:1");
        assert_eq!(body["name"], "Origin Film");
        assert_eq!(body["role_caption"], "MORE LIKE THIS");
        assert_eq!(body["enriched"], true);
        let ids: Vec<&str> = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap())
            .collect();
        // Recommendation order (never re-sorted by date), origin and repeats
        // dropped, posterless rows skipped, `/similar` topping up the short list.
        assert_eq!(ids, ["movie:2", "movie:3", "movie:4"]);
        assert_eq!(body["total"], 3);
        assert!(
            state
                .db
                .kv_get("similar:v1:movie:1")
                .await
                .unwrap()
                .is_some()
        );

        // Warm: the local-only paint now answers from the cache.
        let local: serde_json::Value = wall("role=similar_to&local=1")
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(local["items"].as_array().unwrap().len(), 3);
        assert_eq!(local["enriched"], false);

        // `work` is only ever a similar_to wall; similar_to only ever names a work.
        for path in [
            "work/tmdb:movie:1",
            "work/tmdb:movie:1?role=directed_by",
            "work/tmdb:person:1?role=similar_to",
            "work/tmdb:movie:abc?role=similar_to",
            "person/tmdb:movie:1?role=similar_to",
            "studio/tmdb:company:1?role=similar_to",
        ] {
            let res = client
                .get(format!("{base}/api/v1/connections/{path}"))
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{path}");
        }

        // The Detail strip appends the "More like this" chip last.
        let strip: Vec<velvet_proto::WorkConnection> = client
            .get(format!("{base}/api/v1/media/movie:1/connections"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let chip = strip.last().expect("a similar chip");
        assert_eq!(chip.role, velvet_proto::ConnectionRole::SimilarTo);
        assert_eq!(chip.kind, velvet_proto::EdgeNodeKind::Work);
        assert_eq!(
            (chip.id.as_str(), chip.name.as_str(), chip.titles),
            ("tmdb:movie:1", "Origin Film", 3)
        );
        assert_eq!(chip.caption, "MORE LIKE THIS");
        assert!(strip.len() <= velvet_proto::MAX_WORK_CONNECTIONS_WITH_SIMILAR);

        // A thin set (one title) never reaches the strip.
        let thin = crate::connections::SimilarSet {
            origin_title: "Thin".into(),
            items: body["items"].as_array().unwrap()[..1]
                .iter()
                .map(|i| serde_json::from_value(i.clone()).unwrap())
                .collect(),
            partial: false,
        };
        state
            .db
            .kv_set("similar:v1:movie:5", &serde_json::to_string(&thin).unwrap())
            .await
            .unwrap();
        let strip = crate::connections::media_connections(&state, "movie:5").await;
        assert!(
            strip
                .iter()
                .all(|c| c.role != velvet_proto::ConnectionRole::SimilarTo)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn web_remote_brand_and_font_assets_hold_velvet_v3_locks() {
        let web_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web-remote");
        let css = std::fs::read_to_string(web_dir.join("styles.css")).expect("styles.css");
        let html = std::fs::read_to_string(web_dir.join("index.html")).expect("index.html");

        // Velvet v3 Nap x Oxblood palette + 5-dye Swatch Book + Quiet Champagne focus ring, zero retired iris/v1 hexes.
        let lower_css = css.to_ascii_lowercase();
        assert!(
            lower_css.contains("--canvas: #0a0908;"),
            "obsidian canvas token missing"
        );
        assert!(
            lower_css.contains("--lamp: #e9dabb;"),
            "quiet champagne lamp token missing"
        );
        assert!(
            lower_css.contains("--focus-ring: var(--lamp);"),
            "quiet champagne focus ring missing"
        );
        assert!(
            lower_css.contains("--felt-wool-tile:"),
            "pressed wool felt tile token missing in styles.css"
        );
        assert!(
            lower_css.contains("background-blend-mode: normal, soft-light"),
            "pressed wool felt soft-light blend missing in styles.css"
        );
        for dye_with in ["#5c1420", "#245940", "#8f5614", "#8a321c", "#1a5263"] {
            assert!(
                lower_css.contains(dye_with),
                "missing v3 swatch dye {dye_with} in styles.css"
            );
        }
        for forbidden in ["#48101a", "#7b1e2e", "#8f88e8", "#8b7cff", "#06050c"] {
            assert!(
                !lower_css.contains(forbidden),
                "forbidden legacy color {forbidden} in styles.css"
            );
        }
        for font_face in [
            "\"Fraunces\"",
            "\"Plus Jakarta Sans\"",
            "\"JetBrains Mono\"",
        ] {
            assert!(
                css.contains(font_face),
                "missing @font-face {font_face} in styles.css"
            );
        }
        assert!(
            html.contains("wordmark-svg"),
            "wordmark-svg missing from index.html"
        );
        for preload in [
            "plus-jakarta-sans-regular.woff2",
            "plus-jakarta-sans-semibold.woff2",
            "fraunces-soft-semibold.woff2",
            "jetbrains-mono-medium.woff2",
        ] {
            assert!(
                html.contains(&format!(r#"rel="preload" href="fonts/{preload}""#)),
                "{preload} preload missing"
            );
        }
        assert!(
            !html.contains("newsreader-regular.woff2"),
            "retired Newsreader preload still in index.html"
        );
        assert!(
            !html.contains("inter-variable.woff2"),
            "retired Inter preload still in index.html"
        );

        // PR #70 pull-to-refresh rules.
        let flat_css = css.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            flat_css.contains("overscroll-behavior-x: none;"),
            "overscroll-behavior-x missing"
        );
        assert!(
            flat_css.contains("overscroll-behavior-y: auto;"),
            "pull-to-refresh auto rule missing"
        );
        assert!(
            flat_css
                .contains(r#"html:has(.app[data-here="true"]) { overscroll-behavior-y: none; }"#),
            "watch-here overscroll lock missing"
        );

        // Self-hosted v3 OFL font payload budgets and license files.
        let fonts_dir = web_dir.join("fonts");
        for (file, max_kb) in [
            ("fraunces-soft-semibold.woff2", 24),
            ("plus-jakarta-sans-regular.woff2", 16),
            ("plus-jakarta-sans-semibold.woff2", 16),
            ("plus-jakarta-sans-bold.woff2", 16),
            ("jetbrains-mono-medium.woff2", 24),
        ] {
            assert!(
                css.contains(&format!("fonts/{file}")),
                "{file} is not loaded by styles.css"
            );
            let size = std::fs::metadata(fonts_dir.join(file)).expect(file).len();
            assert!(
                size > 0 && size < max_kb * 1024,
                "{file} size {size} exceeds {max_kb}KB"
            );
        }
        for license in [
            "Fraunces-OFL.txt",
            "PlusJakartaSans-OFL.txt",
            "JetBrainsMono-OFL.txt",
        ] {
            assert!(
                fonts_dir.join(license).is_file(),
                "missing OFL license {license}"
            );
        }
    }

    #[tokio::test]
    async fn webos_packaged_origin_tv_ws_tickets_and_admin_isolation() {
        let (base, state, dir) = test_server_with(|c| c.require_auth = true).await;
        let client = reqwest::Client::new();
        let webos_origin = "file://tv.getvelvet-webos";

        let tv_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        let tv_token = state
            .exchange_pairing(
                IpAddr::from([127, 0, 0, 1]),
                &tv_code,
                "LG UR8000",
                EnrolledRole::Tv("lg-ur8000".into()),
            )
            .await
            .unwrap();

        // 1. Exact packaged TV origin is allowed on TV API CORS, while wildcard/null are denied.
        let ok_cors = client
            .get(format!("{base}/health"))
            .header("Origin", webos_origin)
            .send()
            .await
            .unwrap();
        assert_eq!(
            ok_cors
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some(webos_origin)
        );
        assert_eq!(
            ok_cors.headers()[header::ACCESS_CONTROL_EXPOSE_HEADERS],
            "retry-after"
        );
        for bad in ["file://other.app", "null", "https://evil.example"] {
            let denied = client
                .get(format!("{base}/health"))
                .header("Origin", bad)
                .send()
                .await
                .unwrap();
            assert!(
                denied
                    .headers()
                    .get("access-control-allow-origin")
                    .is_none(),
                "origin {bad} must not receive CORS allow header"
            );
        }

        // 2. Packaged TV origin is NEVER trusted by admin/setup scoped_origin_allowed,
        //    so /api/v1/pairing redacts the phone pair_code for packaged TV requests!
        let pairing_resp: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .bearer_auth(&tv_token)
            .header("Origin", webos_origin)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            pairing_resp["pair_code"].as_str(),
            Some(""),
            "packaged TV origin must not receive phone Remote pair_code under require_auth"
        );
        let diag_resp = client
            .get(format!("{base}/api/v1/diagnostics"))
            .bearer_auth(&tv_token)
            .header("Origin", webos_origin)
            .send()
            .await
            .unwrap();
        assert_eq!(diag_resp.status(), StatusCode::FORBIDDEN);

        // 3. Enrolled TV can mint an origin-bound WS ticket that rejects wrong/missing origins
        //    and succeeds once with the exact packaged origin.
        let ticket_body: serde_json::Value = client
            .post(format!("{base}/api/v1/ws/ticket"))
            .bearer_auth(&tv_token)
            .header("Origin", webos_origin)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let ticket = ticket_body["ticket"].as_str().unwrap();

        let ws_req = |origin: Option<&str>| {
            let mut req = client
                .get(format!("{base}/ws/remote?ticket={ticket}"))
                .header("Connection", "Upgrade")
                .header("Upgrade", "websocket")
                .header("Sec-WebSocket-Version", "13")
                .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==");
            if let Some(o) = origin {
                req = req.header("Origin", o);
            }
            req
        };
        // Missing origin is rejected without consuming the ticket.
        assert_eq!(
            ws_req(None).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        // Untrusted origin is rejected with 403 without consuming the ticket.
        assert_eq!(
            ws_req(Some("https://evil.example"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        // Exact packaged origin upgrades (101 Switching Protocols).
        assert_eq!(
            ws_req(Some(webos_origin)).send().await.unwrap().status(),
            StatusCode::SWITCHING_PROTOCOLS
        );
        // Replaying the consumed ticket fails.
        assert_eq!(
            ws_req(Some(webos_origin)).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn setup_status_reports_token_lock_unlock_and_identity() {
        let (base, state, dir) = test_server().await;
        let client = reqwest::Client::new();

        // First-run open LAN: setup_token_required is false and setup_unlocked is true.
        let open: velvet_proto::SetupStatusResponse = client
            .get(format!("{base}/api/v1/setup/status"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!open.setup_token_required);
        assert!(open.setup_unlocked);
        assert_eq!(open.brain_name.as_deref(), Some(state.config.name.as_str()));
        assert!(open.lan_url.is_some());

        // Complete setup durably so FirstRunLan closes and setup tokens become required.
        state
            .update_secret_slot("tmdb", Some("tmdb-key".into()), true)
            .unwrap();
        state
            .update_secret_slot("realdebrid", Some("rd-key".into()), true)
            .unwrap();
        state.persist_setup_completed_if_ready().await;

        let locked: velvet_proto::SetupStatusResponse = client
            .get(format!("{base}/api/v1/setup/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(locked.setup_token_required);
        assert!(!locked.setup_unlocked);

        // Garbage token stays locked.
        let bad: velvet_proto::SetupStatusResponse = client
            .get(format!("{base}/api/v1/setup/status"))
            .header(&SETUP_HEADER, "deadbeef")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(bad.setup_token_required);
        assert!(!bad.setup_unlocked);

        // Valid minted setup token unlocks setup_status.
        let minted = state.mint_setup_token().unwrap();
        let unlocked: velvet_proto::SetupStatusResponse = client
            .get(format!("{base}/api/v1/setup/status"))
            .header(&SETUP_HEADER, &minted.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(unlocked.setup_token_required);
        assert!(unlocked.setup_unlocked);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn realdebrid_manual_secret_clears_stale_oauth_metadata() {
        let mut secrets = velvet_plugins::SecretConfig::default();
        secrets
            .extra_slots
            .insert("realdebrid_refresh_token".into(), "r1".into());
        secrets
            .extra_slots
            .insert("realdebrid_client_id".into(), "cid".into());
        secrets
            .extra_slots
            .insert("realdebrid_client_secret".into(), "csec".into());
        secrets
            .extra_slots
            .insert("realdebrid_expires_at".into(), "9999999999".into());

        crate::config::set_secret_slot(&mut secrets, "realdebrid", Some("manual-token".into()))
            .unwrap();
        assert_eq!(secrets.realdebrid_api_key.as_deref(), Some("manual-token"));
        assert!(!secrets.extra_slots.contains_key("realdebrid_refresh_token"));
        assert!(!secrets.extra_slots.contains_key("realdebrid_client_id"));
        assert!(!secrets.extra_slots.contains_key("realdebrid_client_secret"));
        assert!(!secrets.extra_slots.contains_key("realdebrid_expires_at"));
    }

    #[tokio::test]
    async fn playback_prefs_defaults_validate_persist_and_broadcast() {
        let (base, state, dir) = test_server().await;
        let client = reqwest::Client::new();
        let (_conn_id, mut rx) = state.hub.connect().unwrap();
        let _ = rx.try_recv(); // drain initial device_list snapshot

        // Defaults on fresh Brain.
        let resp = client
            .get(format!("{base}/api/v1/playback/prefs"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, no-store")
        );
        let initial: velvet_proto::PlaybackPrefs = resp.json().await.unwrap();
        assert_eq!(initial, velvet_proto::PlaybackPrefs::default());

        // Partial update persists, bumps rev, and broadcasts playback_prefs.
        let updated: velvet_proto::PlaybackPrefs = client
            .post(format!("{base}/api/v1/playback/prefs"))
            .json(&json!({
                "subtitle_default": "forced_only",
                "subtitle_lang": "ja",
                "subtitle_style": "glass",
                "subtitle_size": "large",
                "seek_step_secs": 30,
                "chapters": true,
                "blur_unwatched_episodes": true
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(updated.subtitle_default, "forced_only");
        assert_eq!(updated.subtitle_lang, "ja");
        assert_eq!(updated.subtitle_style, "glass");
        assert_eq!(updated.subtitle_size, "large");
        assert_eq!(updated.seek_step_secs, 30);
        assert!(updated.chapters);
        assert!(updated.blur_unwatched_episodes);
        assert_eq!(updated.rev, 1);

        let pushed: serde_json::Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(pushed["type"], "playback_prefs");
        assert_eq!(pushed["subtitle_default"], "forced_only");
        assert_eq!(pushed["seek_step_secs"], 30);
        assert_eq!(pushed["blur_unwatched_episodes"], true);
        assert_eq!(pushed["rev"], 1);
        let roster: serde_json::Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(roster["type"], "profiles_changed");

        // Disabling blur_unwatched_episodes also broadcasts cleanly.
        let disabled: velvet_proto::PlaybackPrefs = client
            .post(format!("{base}/api/v1/playback/prefs"))
            .json(&json!({ "blur_unwatched_episodes": false }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!disabled.blur_unwatched_episodes);
        assert_eq!(disabled.rev, 2);
        let pushed2: serde_json::Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(pushed2["type"], "playback_prefs");
        assert_eq!(pushed2["blur_unwatched_episodes"], false);
        assert_eq!(pushed2["rev"], 2);

        // Reload matches stored prefs.
        let reloaded: velvet_proto::PlaybackPrefs = client
            .get(format!("{base}/api/v1/playback/prefs"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(reloaded, disabled);

        // Invalid enum / seek step returns 400 Bad Request.
        let bad_step = client
            .post(format!("{base}/api/v1/playback/prefs"))
            .json(&json!({ "seek_step_secs": 99 }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_step.status(), StatusCode::BAD_REQUEST);

        let bad_style = client
            .post(format!("{base}/api/v1/playback/prefs"))
            .json(&json!({ "subtitle_style": "neon" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_style.status(), StatusCode::BAD_REQUEST);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn delete_offline_device_and_prune_stale_reinstall_duplicates() {
        let (base, state, dir) = test_server().await;
        let client = reqwest::Client::new();
        let token = state.mint_setup_token().unwrap().token;

        // Register two offline Fire TVs with the same name/model (reinstall duplicates)
        // plus one separate offline probe device.
        let mut old_ftv = DeviceProfile::fire_tv_aftdct31("duckie-11111111");
        old_ftv.name = "Living Room Fire TV".into();
        state
            .register_device(old_ftv, None, &ClientAccess::OpenLan)
            .await
            .unwrap();
        let mut probe = DeviceProfile::fire_tv_aftdct31("lg-ur8000-probe");
        probe.name = "LG Probe".into();
        probe.model = "50UR8000AUA".into();
        state
            .register_device(probe, None, &ClientAccess::OpenLan)
            .await
            .unwrap();

        // When the reinstalled Fire TV connects live, the stale offline duckie-* duplicate is pruned.
        let (live_conn, _rx) = state.hub.connect().unwrap();
        let mut new_ftv = DeviceProfile::fire_tv_aftdct31("duckie-22222222");
        new_ftv.name = "Living Room Fire TV".into();
        state
            .register_device(new_ftv, Some(live_conn), &ClientAccess::OpenLan)
            .await
            .unwrap();

        let ids: Vec<String> = state
            .hub
            .list_devices()
            .into_iter()
            .map(|d| d.device_id)
            .collect();
        assert!(ids.contains(&"duckie-22222222".to_string()));
        assert!(!ids.contains(&"duckie-11111111".to_string()));

        // Online device cannot be deleted (409 Conflict).
        let online_del = client
            .delete(format!("{base}/api/v1/devices/duckie-22222222"))
            .header(&SETUP_HEADER, &token)
            .send()
            .await
            .unwrap();
        assert_eq!(online_del.status(), StatusCode::CONFLICT);

        // Offline probe device can be deleted (200 OK) and is removed from hub + DB.
        let probe_del = client
            .delete(format!("{base}/api/v1/devices/lg-ur8000-probe"))
            .header(&SETUP_HEADER, &token)
            .send()
            .await
            .unwrap();
        assert_eq!(probe_del.status(), StatusCode::OK);
        assert!(
            state
                .db
                .get_device("lg-ur8000-probe")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !state
                .hub
                .list_devices()
                .iter()
                .any(|d| d.device_id == "lg-ur8000-probe")
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn enrolled_tv_cannot_escalate_to_remote_via_pairing_under_require_auth() {
        let (base, state, dir) = test_server_with(|c| {
            c.require_auth = true;
            c.lan_url = Some("http://192.168.1.50:7420".into());
        })
        .await;
        let client = reqwest::Client::new();

        // Enroll a native Android-style TV (no Origin header).
        let tv_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        let tv_token = state
            .exchange_pairing(
                IpAddr::from([127, 0, 0, 1]),
                &tv_code,
                "Living Room TV",
                EnrolledRole::Tv("android-tv-1".into()),
            )
            .await
            .unwrap();

        // 1. Enrolled TV bearer (even with no Origin header) must NEVER receive the 6-digit phone pair_code.
        let tv_pairing: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .bearer_auth(&tv_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(tv_pairing["pair_code"].as_str(), Some(""));

        let tv_qr = client
            .get(format!("{base}/api/v1/pairing/qr.svg?target=lan"))
            .bearer_auth(&tv_token)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(
            tv_qr,
            crate::cli::qr::render_svg_qr("http://192.168.1.50:7420").unwrap(),
            "TV bearer QR must omit #pair=<code>"
        );

        // TV bearer remains blocked from admin routes.
        assert_eq!(
            client
                .get(format!("{base}/api/v1/diagnostics"))
                .bearer_auth(&tv_token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .post(format!("{base}/api/v1/setup/token"))
                .bearer_auth(&tv_token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );

        // 2. Local admin token and enrolled Remote bearer still see pair_code + QR #pair=<code>.
        let admin_pairing: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .header(&ADMIN_HEADER, &state.admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let phone_code = admin_pairing["pair_code"].as_str().unwrap().to_string();
        assert_eq!(phone_code.len(), 6);

        let remote_token = state
            .exchange_pairing(
                IpAddr::from([127, 0, 0, 1]),
                &phone_code,
                "Phone",
                EnrolledRole::Remote,
            )
            .await
            .unwrap();
        let next_code = state.pairing_info().pair_code;
        let remote_pairing: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .bearer_auth(&remote_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            remote_pairing["pair_code"].as_str(),
            Some(next_code.as_str())
        );

        let remote_qr = client
            .get(format!("{base}/api/v1/pairing/qr.svg?target=lan"))
            .bearer_auth(&remote_token)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(
            remote_qr,
            crate::cli::qr::render_svg_qr(&format!("http://192.168.1.50:7420#pair={next_code}"))
                .unwrap()
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn remote_static_excludes_data_dir_and_enforces_asset_allowlist() {
        let client = reqwest::Client::new();

        // 1. Misconfigured web_remote_dir overlapping data_dir must never leak DB, configs, keys, or scratch.
        let (base, _state, dir) = test_server_with(|c| {
            c.web_remote_dir = c.data_dir.clone();
        })
        .await;
        std::fs::write(dir.join("velvet.toml"), "secret_cfg = true").unwrap();
        std::fs::write(dir.join("secrets.toml"), "api_key = 'secret'").unwrap();
        std::fs::write(dir.join("adapter-uid.key"), "raw-key-bytes").unwrap();
        std::fs::write(dir.join("injected.js"), "console.log('inside-data-dir')").unwrap();
        std::fs::create_dir_all(dir.join("watch/s1/gen-1")).unwrap();
        std::fs::write(dir.join("watch/s1/gen-1/0.m4s"), b"segment").unwrap();

        for sensitive in [
            "velvet.db",
            "velvet.toml",
            "secrets.toml",
            "adapter-uid.key",
            "injected.js",
            "watch/s1/gen-1/0.m4s",
        ] {
            let resp = client
                .get(format!("{base}/remote/{sensitive}"))
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::NOT_FOUND,
                "must block {sensitive}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);

        // 2. Real web-remote dir serves app.js but refuses test files (app.test.mjs).
        let web_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web-remote");
        let (base, _state, dir) = test_server_with(move |c| c.web_remote_dir = web_dir).await;
        assert_eq!(
            client
                .get(format!("{base}/remote/app.js"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            client
                .get(format!("{base}/remote/app.test.mjs"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let _ = std::fs::remove_dir_all(dir);

        // 3. Custom web_remote_dir under a hidden parent directory (e.g. ~/.local/... or .t3/...)
        //    serves on-disk-only assets while still rejecting dotfiles, *.test.js, and symlinks into data_dir.
        let hidden_parent =
            std::env::temp_dir().join(format!(".velvet-hidden-{}", uuid::Uuid::new_v4().simple()));
        let custom = hidden_parent.join("web-remote");
        std::fs::create_dir_all(custom.join(".git")).unwrap();
        std::fs::write(custom.join("disk-only-marker.js"), "disk-marker-ok").unwrap();
        std::fs::write(custom.join("foo.test.js"), "test-code").unwrap();
        std::fs::write(custom.join(".env"), "SECRET=1").unwrap();
        std::fs::write(custom.join(".git/config.js"), "git-cfg").unwrap();
        let root_clone = custom.clone();
        let (base, _state, dir) = test_server_with(move |c| c.web_remote_dir = root_clone).await;
        #[cfg(unix)]
        {
            std::fs::write(dir.join("secret.js"), "data-dir-secret").unwrap();
            std::os::unix::fs::symlink(dir.join("secret.js"), custom.join("linked.js")).unwrap();
            let linked = client
                .get(format!("{base}/remote/linked.js"))
                .send()
                .await
                .unwrap();
            assert_eq!(linked.status(), StatusCode::NOT_FOUND);
        }
        for blocked in ["foo.test.js", ".env", ".git/config.js"] {
            assert_eq!(
                client
                    .get(format!("{base}/remote/{blocked}"))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NOT_FOUND,
                "must block {blocked}"
            );
        }
        let disk_only = client
            .get(format!("{base}/remote/disk-only-marker.js"))
            .send()
            .await
            .unwrap();
        assert_eq!(disk_only.status(), StatusCode::OK);
        assert_eq!(disk_only.text().await.unwrap(), "disk-marker-ok");
        let _ = std::fs::remove_dir_all(hidden_parent);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn playback_outcome_follows_the_lease_and_releases_ignored_failed_plays() {
        use serde_json::Value;
        use velvet_proto::profiles::{EVERYONE, Profile};
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(serve(listener, state.clone()));
        let (conn, _rx) = state.hub.connect().unwrap();
        assert!(
            state
                .hub
                .register_device(conn, DeviceProfile::fire_tv_aftdct31("fire"))
        );
        let client = reqwest::Client::new();
        let profile = client
            .post(format!("{base}/profiles"))
            .json(&json!({"name":"Kai"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Profile>()
            .await
            .unwrap();
        let hash = "a".repeat(40);
        let principal = crate::playhead::principal(
            &state,
            None,
            &HeaderMap::new(),
            Some("127.0.0.1".parse().unwrap()),
        );
        let play = || {
            crate::playhead::after_play(
                &state,
                &principal,
                crate::playhead::PlayStarted {
                    media_id: Some("movie:42"),
                    season: None,
                    episode: None,
                    claimed_device: Some("fire"),
                    attempt_id: Some(
                        state
                            .preflight
                            .register_attempt_for(&hash, 0, "AFTDCT31", None),
                    ),
                    source: None,
                    expected_playback_id: None,
                    strict_expected: false,
                    switch_seq: None,
                },
            )
        };
        let report = |body: Value| client.post(format!("{base}/playback/outcome")).json(&body);
        let send = |request: reqwest::RequestBuilder| async move {
            request
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        };

        assert!(state.hub.set_audience("fire", profile.audience()));
        let older = play().await.unwrap();
        let original = play().await.unwrap();
        let crossed = report(json!({"device_id":"other","playback_id":older,"result":"ok"}));
        assert_eq!(send(crossed).await["recorded"], false);
        let stale = report(
            json!({"device_id":"fire", "playback_id":original,"viewer_id":EVERYONE, "result":"ok"}),
        );
        assert_eq!(send(stale).await["recorded"], false);
        assert!(
            state
                .hub
                .set_audience("fire", Profile::everyone().audience())
        );
        let valid = report(json!({"device_id":"fire", "playback_id":original, "result":"ok"}))
            .header("x-velvet-device", "fire")
            .header("x-velvet-profile", &profile.id);
        let reply = send(valid).await;
        assert_eq!(reply["plays_ok"], 1, "{reply}");

        // The old TV reports by playback id alone. It can still describe
        // its attempt after Kai's playhead and the room have both moved.
        let late = report(json!({"playback_id":older,"result":"ok"}));
        let reply = send(late).await;
        assert_eq!(reply["plays_ok"], 2, "{reply}");
        let again = report(json!({"playback_id":older,"result":"ok"}));
        assert_eq!(send(again).await["recorded"], false);

        assert!(state.hub.set_audience("fire", profile.audience()));
        let deleted = play().await.unwrap();
        assert!(
            state
                .hub
                .set_audience("fire", Profile::everyone().audience())
        );
        state
            .db
            .delete_viewer_data(&profile.id, &state.identity_fingerprint())
            .await
            .unwrap();
        assert!(state.db.playback_retired(&deleted).await.unwrap());
        let anonymous = report(json!({"playback_id":deleted,"result":"ok"}));
        assert_eq!(send(anonymous).await["recorded"], false);

        assert!(state.hub.set_audience("fire", Profile::guest().audience()));
        let guest = play().await.unwrap();
        assert!(
            state
                .hub
                .set_audience("fire", Profile::everyone().audience())
        );
        let lease = state
            .preflight
            .debrid_routes
            .reserve("realdebrid", crate::debrid_play::RouteOrigin::Lan)
            .unwrap()
            .commit_owned(
                &crate::debrid_play::Viewer {
                    peer: None,
                    media_id: Some("movie:42"),
                    season: None,
                    episode: None,
                },
                Some(&guest),
                false,
                None,
            );
        let late = report(json!({"playback_id":guest,"lease_id":lease,"result":"decoder_error"}));
        let reply = send(late).await;
        assert_eq!(reply["recorded"], false, "{reply}");
        assert_eq!(reply["reason"], "guest");
        assert!(
            state
                .preflight
                .debrid_routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Remote(None))
                .is_ok(),
            "a Guest failure must still release its stream"
        );
        server.abort();
    }

    #[tokio::test]
    async fn playback_outcome_enforces_owner_and_protects_leases_and_goose() {
        let (base, state, dir) = test_server_with(|c| c.require_auth = true).await;
        let client = reqwest::Client::new();

        let tv1_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        let tv1 = state
            .exchange_pairing(
                "127.0.0.1".parse().unwrap(),
                &tv1_code,
                "TV 1",
                EnrolledRole::Tv("tv-1".into()),
            )
            .await
            .unwrap();
        let tv2_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        let tv2 = state
            .exchange_pairing(
                "127.0.0.1".parse().unwrap(),
                &tv2_code,
                "TV 2",
                EnrolledRole::Tv("tv-2".into()),
            )
            .await
            .unwrap();
        let remote_code = state.pairing_info().pair_code;
        let remote = state
            .exchange_pairing(
                "127.0.0.1".parse().unwrap(),
                &remote_code,
                "Phone",
                EnrolledRole::Remote,
            )
            .await
            .unwrap();

        let hash = "a".repeat(40);
        let pid = state
            .preflight
            .register_attempt_for(&hash, 0, "AFTDCT31", Some("tv:tv-1"));
        let lease_id = state
            .preflight
            .debrid_routes
            .reserve("realdebrid", crate::debrid_play::RouteOrigin::Lan)
            .unwrap()
            .commit_owned(
                &crate::debrid_play::Viewer {
                    peer: None,
                    media_id: Some("movie:1"),
                    season: None,
                    episode: None,
                },
                Some(&pid),
                false,
                Some("tv:tv-1"),
            );

        // Neither tv-2 nor an enrolled remote can report an outcome or release tv-1's lease.
        for intruder in [&tv2, &remote] {
            let denied = client
                .post(format!("{base}/api/v1/playback/outcome"))
                .bearer_auth(intruder)
                .json(
                    &json!({ "playback_id": pid, "lease_id": lease_id, "result": "decoder_error" }),
                )
                .send()
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        }
        assert_eq!(
            client
                .post(format!("{base}/api/v1/streams/release"))
                .bearer_auth(&tv2)
                .json(&json!({ "lease_id": lease_id }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        // Lease is still active (remote origin conflict) and Goose has no recorded outcome.
        assert!(
            state
                .preflight
                .debrid_routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Remote(None))
                .is_err(),
            "intruder must not release victim's debrid lease"
        );

        // Owning TV can still claim its own attempt and release its lease.
        let ok: serde_json::Value = client
            .post(format!("{base}/api/v1/playback/outcome"))
            .bearer_auth(&tv1)
            .json(&json!({ "playback_id": pid, "lease_id": lease_id, "result": "decoder_error" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok["recorded"], true);
        assert_eq!(ok["decoder_fails"], 1);
        assert!(
            state
                .preflight
                .debrid_routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Remote(None))
                .is_ok(),
            "owner's failure outcome releases its debrid lease"
        );

        // Missing/unregistered attempt on failure still releases the caller's own lease (never another TV's).
        let unreg_lease = state
            .preflight
            .debrid_routes
            .reserve("realdebrid", crate::debrid_play::RouteOrigin::Lan)
            .unwrap()
            .commit_owned(
                &crate::debrid_play::Viewer {
                    peer: None,
                    media_id: Some("movie:2"),
                    season: None,
                    episode: None,
                },
                Some("missing-attempt"),
                false,
                Some("tv:tv-1"),
            );
        let other_missing: serde_json::Value = client
            .post(format!("{base}/api/v1/playback/outcome"))
            .bearer_auth(&tv2)
            .json(&json!({ "playback_id": "missing-attempt", "lease_id": unreg_lease, "result": "network_error" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(other_missing["recorded"], false);
        assert!(
            state
                .preflight
                .debrid_routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Remote(None))
                .is_err(),
            "missing-attempt outcome from another TV must not release victim's lease"
        );
        let owner_missing: serde_json::Value = client
            .post(format!("{base}/api/v1/playback/outcome"))
            .bearer_auth(&tv1)
            .json(&json!({ "playback_id": "missing-attempt", "lease_id": unreg_lease, "result": "network_error" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(owner_missing["recorded"], false);
        assert!(
            state
                .preflight
                .debrid_routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Remote(None))
                .is_ok(),
            "missing-attempt failure from owner releases its own lease"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn fenced_progress_only_releases_direct_playback_after_apply() {
        let (base, state, dir) = test_server_with(|c| c.require_auth = true).await;
        let client = reqwest::Client::new();

        let tv1_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        let tv1 = state
            .exchange_pairing(
                "127.0.0.1".parse().unwrap(),
                &tv1_code,
                "TV 1",
                EnrolledRole::Tv("tv-1".into()),
            )
            .await
            .unwrap();
        let tv2_code = crate::identity::load_tv_pair_code(&dir).unwrap();
        let tv2 = state
            .exchange_pairing(
                "127.0.0.1".parse().unwrap(),
                &tv2_code,
                "TV 2",
                EnrolledRole::Tv("tv-2".into()),
            )
            .await
            .unwrap();

        let pid = "pid-fenced-direct";
        let source = crate::watch::SourceRecord::new(
            pid.into(),
            "https://203.0.113.10/movie.mkv".into(),
            Vec::new(),
            Some("movie.mkv".into()),
            None,
            None,
            None,
            (Some("movie:505".into()), None, None),
        )
        .with_owner_device(Some("tv-1".into()));
        state.watch.set_allow_private(true);
        state.watch.remember_source(source);
        // Seed direct_subs cache via owning TV hitting /tracks (using cached probe to avoid network).
        state.watch.remember_probe(
            pid,
            crate::watch::ProbedSource {
                facts: crate::watch::lanes::SourceFacts::from_container(
                    &crate::preflight::model::ContainerFacts::default(),
                    None,
                ),
                keyframes_ms: None,
                cue_index: None,
            },
        );
        let key = velvet_db::PlayheadKey::for_media("household", "movie:505", None, None);
        let owner = velvet_db::LeaseOwner {
            device: Some("tv-1".into()),
            peer: None,
            name: "TV 1".into(),
        };
        state
            .db
            .acquire_playhead(&key, &owner, pid, None)
            .await
            .unwrap();
        assert_eq!(
            client
                .get(format!("{base}/api/v1/streams/{pid}/tracks"))
                .bearer_auth(&tv1)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        let now = Utc::now();
        let search = async |playback: &str, token: &str| {
            let body = json!({"playback_id": playback, "kind": "movie", "languages": ["en"]});
            let url = format!("{base}/api/v1/subtitles/search");
            let request = client.post(url).bearer_auth(token).json(&body);
            request.send().await.unwrap().status()
        };
        // Only a play the brain knows can belong to someone else. One it never resolved, or
        // has forgotten, still finds its subtitles.
        assert_eq!(search(pid, &tv2).await, StatusCode::FORBIDDEN);
        assert_eq!(search(pid, &tv1).await, StatusCode::OK);
        assert_eq!(search("direct-url-play", &tv2).await, StatusCode::OK);
        assert!(state.watch.speech.authorized(pid));

        // Wrong TV sends playback_stopped for victim's playback_id -> superseded; direct_subs untouched.
        let stale: serde_json::Value = client
            .post(format!("{base}/api/v1/progress"))
            .bearer_auth(&tv2)
            .json(&json!({
                "media_id": "movie:505", "kind": "movie", "title": "Test",
                "position_secs": 30.0, "duration_secs": 120.0, "percent": 25.0,
                "watched": false, "last_played": now,
                "playback_id": pid, "playback_stopped": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(stale["applied"], false);
        assert_eq!(stale["reason"], "superseded");
        assert!(state.watch.speech.authorized(pid));
        // Verify direct_subs cache still holds the entry by removing source and seeing cache hit.
        assert_eq!(
            client
                .get(format!("{base}/api/v1/streams/{pid}/tracks"))
                .bearer_auth(&tv1)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        // Owning TV stops playback -> applied; direct_subs cache is released.
        let applied: serde_json::Value = client
            .post(format!("{base}/api/v1/progress"))
            .bearer_auth(&tv1)
            .json(&json!({
                "media_id": "movie:505", "kind": "movie", "title": "Test",
                "position_secs": 40.0, "duration_secs": 120.0, "percent": 33.0,
                "watched": false, "last_played": now,
                "playback_id": pid, "playback_stopped": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(applied["applied"], true);
        assert!(!state.watch.speech.authorized(pid));
        // Re-fetching /tracks would have to re-init (direct_subs no longer holds the cached entry).
        assert!(
            state
                .watch
                .direct_subs()
                .lock()
                .unwrap()
                .is_empty_for_tests(pid)
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn subsync_peer_rejects_forwarded_and_non_lan_headers() {
        let (_base, state, dir) = test_server().await;
        let lan = Some(Extension(ConnectInfo(SocketAddr::from((
            [192, 168, 1, 20],
            40000,
        )))));
        let wan = Some(Extension(ConnectInfo(SocketAddr::from((
            [203, 0, 113, 20],
            40000,
        )))));

        let clean = HeaderMap::new();
        assert_eq!(
            direct_lan_sync_peer(&state, lan.as_ref(), &clean),
            Some(IpAddr::from([192, 168, 1, 20]))
        );
        assert_eq!(direct_lan_sync_peer(&state, wan.as_ref(), &clean), None);

        for (hdr, val) in [
            ("forwarded", "for=203.0.113.5"),
            ("x-forwarded-for", "203.0.113.5"),
            ("x-forwarded-host", "velvet.example"),
            ("x-real-ip", "203.0.113.5"),
            ("tailscale-user-login", "alice@example.com"),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(
                axum::http::HeaderName::from_bytes(hdr.as_bytes()).unwrap(),
                HeaderValue::from_static(val),
            );
            assert_eq!(
                direct_lan_sync_peer(&state, lan.as_ref(), &headers),
                None,
                "header {hdr} must disable direct_lan_sync_peer"
            );
        }

        // SubSyncService itself refuses to store or lease with peer = None.
        let hash = "b".repeat(40);
        state
            .subsync
            .remember_stream(&hash, 0, None, "https://203.0.113.9/never.mkv", &[]);
        assert!(!state.subsync.knows_stream(&hash, 0, None));
        assert!(
            state
                .subsync
                .issue(
                    &hash,
                    0,
                    None,
                    crate::subsync::LeasedSubtitle {
                        file: "a.srt".into(),
                        language: "en".into(),
                        hearing_impaired: false,
                    }
                )
                .is_none()
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn trailer_proxy_streams_upstream_ranges() {
        // Mock googlevideo: honours Range over 2000 deterministic bytes.
        let payload: Vec<u8> = (0..2000u32).map(|i| (i % 251) as u8).collect();
        let upstream_payload = payload.clone();
        let upstream = Router::new().route(
            "/v.mp4",
            get(move |headers: HeaderMap| {
                let payload = upstream_payload.clone();
                async move {
                    let range = headers
                        .get(header::RANGE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.strip_prefix("bytes="))
                        .and_then(|v| v.split_once('-'))
                        .and_then(|(a, b)| {
                            let start: usize = a.parse().ok()?;
                            let end: usize = b.parse().ok()?;
                            Some((start, end.min(payload.len().saturating_sub(1))))
                        });
                    let (status, body, content_range) = match range {
                        Some((start, end)) if start < payload.len() && end >= start => {
                            (
                                StatusCode::PARTIAL_CONTENT,
                                payload[start..=end].to_vec(),
                                Some(format!("bytes {start}-{end}/{}", payload.len())),
                            )
                        }
                        _ => (StatusCode::OK, payload, None),
                    };
                    let mut response = Response::new(Body::from(body));
                    *response.status_mut() = status;
                    response.headers_mut().insert(
                        header::CONTENT_TYPE,
                        HeaderValue::from_static("video/mp4"),
                    );
                    response
                        .headers_mut()
                        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                    if let Some(content_range) = content_range {
                        response.headers_mut().insert(
                            header::CONTENT_RANGE,
                            HeaderValue::from_str(&content_range).unwrap(),
                        );
                    }
                    response
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, upstream).await;
        });
        let upstream_url = format!("http://{upstream_addr}/v.mp4");

        let (base, state, dir) = test_server_with(|c| c.trailer_proxy = true).await;
        state
            .db
            .cache_trailer(
                &format!("{}:movie:693134", crate::trailer::TRAILER_CACHE_VERSION),
                &TrailerResponse {
                    youtube_key: "dQw4w9WgXcQ".into(),
                    stream_url: Some(upstream_url),
                    mime_type: Some("video/mp4".into()),
                    width: Some(1280),
                    height: Some(720),
                    title: Some("Proxy".into()),
                },
            )
            .await
            .unwrap();
        let client = reqwest::Client::new();
        let response: serde_json::Value = client
            .get(format!("{base}/api/v1/trailer/movie/693134"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let proxy_url = response["stream_url"].as_str().unwrap();
        assert!(
            proxy_url.starts_with(&format!("{base}/api/v1/trailer/movie/693134/stream?t=")),
            "stream_url should point back at the Brain: {proxy_url}"
        );

        // A closed range is served as 206 with the exact bytes and headers.
        let ranged = client
            .get(proxy_url)
            .header(header::RANGE, "bytes=100-109")
            .send()
            .await
            .unwrap();
        assert_eq!(ranged.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(ranged.headers()[header::CONTENT_RANGE], "bytes 100-109/2000");
        assert_eq!(ranged.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(ranged.headers()[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(ranged.bytes().await.unwrap().as_ref(), &payload[100..=109]);

        // Full fetch relays the whole stream; a bad capability is refused.
        let full = client.get(proxy_url).send().await.unwrap();
        assert_eq!(full.status(), StatusCode::OK);
        assert_eq!(full.bytes().await.unwrap().as_ref(), payload.as_slice());
        let denied = client
            .get(format!(
                "{base}/api/v1/trailer/movie/693134/stream?t=1.bad"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

        let _ = std::fs::remove_dir_all(dir);
    }
}
