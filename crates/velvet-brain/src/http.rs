use std::net::{IpAddr, SocketAddr};
use std::path::Component as PathComponent;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{
    ConnectInfo, Path as AxumPath, Query, Request, State, WebSocketUpgrade as WsUpgrade,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;
use velvet_artwork::{
    ArtworkVariant, artwork_cache_path, ensure_valid_hash_filename, is_legacy_artwork,
    sniff_content_type, upgrade_legacy_artwork,
};
use velvet_db::EnrolledRole;
use velvet_plugins::ResolvedPlayback;
use velvet_proto::{
    DeviceProfile, MediaItem, MediaKind, RemoteEvent, StreamCandidate, StreamResolveRequest,
    TrailerResponse, WatchProgress,
};

use crate::BrainState;

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn api_error(status: StatusCode, err: impl std::fmt::Display) -> ApiError {
    ApiError(status, err.to_string())
}

pub fn create_router(state: Arc<BrainState>) -> Router {
    let extra_origins = Arc::new(configured_origins(&state));
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            origin
                .to_str()
                .is_ok_and(|o| is_trusted_origin(o, &extra_origins))
        }))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([header::CONTENT_TYPE, header::AUTHORIZATION]);
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/pairing", get(pairing))
        .route("/api/v1/pairing/exchange", post(pairing_exchange))
        .route("/api/v1/identity/challenge", post(identity_challenge))
        .route("/api/v1/ws/ticket", post(ws_ticket))
        .route("/api/v1/home", get(home))
        .route("/api/v1/discovery", get(discovery))
        .route("/api/v1/feed/{feed}", get(feed_page))
        .route("/api/v1/series/{tmdb_id}", get(series_detail))
        .route("/api/v1/series/{tmdb_id}/season/{season}", get(season_episodes))
        .route("/api/v1/search", get(search))
        .route("/api/v1/media/{id}", get(media_detail))
        .route("/api/v1/streams/resolve", post(resolve_stream))
        .route("/api/v1/streams/play", post(play_stream))
        .route("/api/v1/trailer/{kind}/{tmdb_id}", get(trailer))
        .route("/api/v1/progress", post(progress))
        .route("/api/v1/progress/batch", post(progress_batch))
        .route("/api/v1/devices/register", post(register_device))
        .route("/ws/remote", get(remote_ws))
        .route("/remote", get(remote_index))
        .route("/remote/{*path}", get(remote_static))
        .layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .layer(cors)
        // Public, content-addressed and auth-exempt: mounted outside the CORS
        // layer so responses carry no `Vary: origin, ...` header and every
        // client (OkHttp, Coil, browsers) caches one immutable copy per URL.
        // Same-origin and cross-origin <img> loads never need CORS.
        .route("/api/v1/artwork/{variant}/{filename}", get(artwork))
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request| {
                tracing::debug_span!(
                    "request",
                    method = %request.method(),
                    path = %request.uri().path(),
                    version = ?request.version()
                )
            }),
        )
        .with_state(state)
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
pub fn is_trusted_origin(origin: &str, extra: &[String]) -> bool {
    let origin = origin.trim();
    if extra.iter().any(|o| o.eq_ignore_ascii_case(origin)) {
        return true;
    }
    let Ok(url) = reqwest::Url::parse(origin) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() {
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
                || o[0] == 10
                || (o[0] == 172 && (16..=31).contains(&o[1]))
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 100 && (64..=127).contains(&o[1]))
        }
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| is_trusted_ip(IpAddr::V4(v4)))
        }
    }
}

/// WebSocket origin check: native TV/CLI clients send no `Origin`; browsers
/// must come from a trusted origin.
fn ws_origin_allowed(headers: &HeaderMap, extra: &[String]) -> bool {
    match headers.get(header::ORIGIN) {
        None => true,
        Some(value) => value.to_str().is_ok_and(|o| is_trusted_origin(o, extra)),
    }
}

fn configured_origins(state: &BrainState) -> Vec<String> {
    [state.config.lan_url.as_deref(), state.config.tailscale_url.as_deref()]
        .into_iter()
        .flatten()
        .filter_map(origin_of)
        .collect()
}

/// Routes reachable without a bearer token when `require_auth` is on. The
/// remote shell and content-addressed artwork carry no private data (image
/// loaders on the TV cannot attach headers); `/api/v1/pairing` redacts the
/// code for unauthenticated non-loopback callers.
fn auth_exempt(path: &str) -> bool {
    path == "/health"
        || path == "/api/v1/pairing"
        || path == "/api/v1/pairing/exchange"
        || path == "/api/v1/identity/challenge"
        || path == "/api/v1/ws/ticket"
        || path == "/ws/remote"
        || path == "/remote"
        || path.starts_with("/remote/")
        || path.starts_with("/api/v1/artwork/")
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

#[derive(Clone)]
enum Access {
    OpenLan,
    Enrolled(EnrolledRole),
}

async fn require_auth(
    State(state): State<Arc<BrainState>>,
    mut request: Request,
    next: Next,
) -> Response {
    if request.method() == Method::OPTIONS || auth_exempt(request.uri().path()) {
        return next.run(request).await;
    }
    let access = match bearer_role(&state, request.headers()).await {
        Some(role) => Access::Enrolled(role),
        None if !state.config.require_auth
            && !request.headers().contains_key(header::AUTHORIZATION) =>
        {
            Access::OpenLan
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
    match bearer_role(&state, &headers).await {
        Some(EnrolledRole::Remote) => {}
        Some(EnrolledRole::Tv(_)) => {
            return Err(api_error(
                StatusCode::FORBIDDEN,
                "remote enrollment required",
            ));
        }
        None => {
            return Err(api_error(
                StatusCode::UNAUTHORIZED,
                "missing or invalid bearer token",
            ));
        }
    }
    let ticket = state.ws_tickets.mint(Instant::now()).ok_or_else(|| {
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

fn peer_ip(connect: Option<&Extension<ConnectInfo<SocketAddr>>>) -> Option<IpAddr> {
    connect.map(|Extension(ConnectInfo(addr))| addr.ip())
}

async fn health(State(state): State<Arc<BrainState>>) -> impl IntoResponse {
    let plugins = state.plugins.loaded_plugins();
    Json(json!({
        "status": "ok",
        "uptime_secs": state.started.elapsed().as_secs(),
        "brain_name": state.config.name,
        "plugins": plugins,
        "plugin_count": plugins.len(),
        "ranker": velvet_ranker::kernel_engine_name(),
    }))
}

async fn pairing(
    State(state): State<Arc<BrainState>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let mut info = state.pairing_info();
    if state.config.require_auth {
        // With auth enforced the code is the enrollment secret: only show it
        // to the brain host itself or to an already-enrolled client.
        let loopback = peer_ip(connect.as_ref()).is_some_and(|ip| ip.is_loopback());
        let authed = bearer_role(&state, &headers).await.is_some();
        if !loopback && !authed {
            info.pair_code = String::new();
        }
    }
    ([(header::CACHE_CONTROL, "no-store")], Json(info))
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
    code: String,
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
                &request.code,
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

async fn home(
    State(state): State<Arc<BrainState>>,
) -> Result<Json<velvet_proto::HomeSnapshot>, ApiError> {
    state
        .home_snapshot()
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
}

async fn discovery() -> Json<velvet_proto::DiscoveryCatalog> {
    Json(crate::series::discovery_catalog())
}

#[derive(Debug, Deserialize)]
struct FeedPageParams {
    page: Option<u32>,
}

async fn feed_page(
    State(state): State<Arc<BrainState>>,
    AxumPath(feed): AxumPath<String>,
    Query(params): Query<FeedPageParams>,
) -> Result<Json<velvet_proto::FeedPageResponse>, ApiError> {
    crate::series::fetch_feed_page(&state, &feed, params.page.unwrap_or(1))
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::BAD_GATEWAY, err))
}

async fn series_detail(
    State(state): State<Arc<BrainState>>,
    AxumPath(tmdb_id): AxumPath<u64>,
) -> Result<Json<velvet_proto::SeriesDetailResponse>, ApiError> {
    crate::series::fetch_series_detail(&state, tmdb_id)
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::BAD_GATEWAY, err))
}

async fn season_episodes(
    State(state): State<Arc<BrainState>>,
    AxumPath((tmdb_id, season)): AxumPath<(u64, u16)>,
) -> Result<Json<velvet_proto::SeasonEpisodesResponse>, ApiError> {
    crate::series::fetch_season_episodes(&state, tmdb_id, season)
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::BAD_GATEWAY, err))
}

#[derive(Debug, Deserialize)]
struct SearchParams {
    q: String,
    kind: Option<String>,
}

async fn search(
    State(state): State<Arc<BrainState>>,
    Query(params): Query<SearchParams>,
) -> Result<Json<Vec<MediaItem>>, ApiError> {
    let kind = params.kind.as_deref().and_then(MediaKind::parse);
    let plugin_results = state
        .plugins
        .search(&params.q, kind)
        .await
        .ok()
        .unwrap_or_default();
    if !plugin_results.is_empty() {
        let mut plugin_results =
            crate::series::dedupe_by_id(state.materialize_catalog_items(plugin_results).await);
        let _ = state.db.upsert_catalog_items(&plugin_results).await;
        let _ = state.db.attach_latest_progress(&mut plugin_results).await;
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
    if let Err(err) = state.db.attach_latest_progress(&mut local).await {
        tracing::debug!(error = %err, "batched progress lookup failed");
    }
    Ok(Json(local))
}

async fn media_detail(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<MediaItem>, ApiError> {
    state
        .ensure_warm_catalog()
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    let kind = id
        .split_once(':')
        .and_then(|(prefix, _)| MediaKind::parse(prefix));
    let hydrated = match kind {
        Some(kind) => state.hydrate_media_item(&id, kind, None).await,
        None => None,
    };
    let mut item = match hydrated {
        Some(item) => item,
        None => state
            .db
            .get_catalog_item(&id)
            .await
            .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, format!("media {id} not found")))?,
    };
    if let Ok(Some(progress)) = state.db.latest_media_progress(&item.id, item.kind).await {
        item.progress = Some(progress);
    }
    Ok(Json(item))
}

async fn resolve_stream(
    State(state): State<Arc<BrainState>>,
    Json(request): Json<StreamResolveRequest>,
) -> Result<Json<velvet_proto::StreamResolveResponse>, ApiError> {
    state
        .resolve_streams(request)
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
}

#[derive(Debug, Deserialize)]
struct StreamPlayRequest {
    debrid_id: Option<String>,
    debrid_provider: Option<String>,
    info_hash: Option<String>,
    file_idx: Option<u32>,
    season: Option<u16>,
    episode: Option<u16>,
    direct_url: Option<String>,
    candidate: Option<StreamCandidate>,
}

async fn play_stream(
    State(state): State<Arc<BrainState>>,
    Json(request): Json<StreamPlayRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let candidate = request.candidate;
    let debrid = request.debrid_id.or(request.debrid_provider).or_else(|| {
        candidate
            .as_ref()
            .and_then(|candidate| candidate.debrid_provider.clone())
    });
    let file_idx = request
        .file_idx
        .or_else(|| candidate.as_ref().and_then(|candidate| candidate.file_idx));
    let direct_url = request.direct_url.or_else(|| {
        candidate
            .as_ref()
            .and_then(|candidate| candidate.direct_url.clone())
    });
    let info_hash = request.info_hash.or_else(|| {
        candidate
            .as_ref()
            .and_then(|candidate| candidate.info_hash.clone())
    });

    let Some(info_hash) = info_hash.filter(|hash| !hash.trim().is_empty()) else {
        if let Some(direct_url) = direct_url {
            return Ok(Json(json!({
                "direct_url": direct_url,
                "filename": candidate.as_ref().and_then(|candidate| candidate.filename.clone()),
                "size_bytes": candidate.as_ref().map(|candidate| candidate.size_bytes),
                "headers": [],
            })));
        }
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "streams/play requires an info_hash or direct_url",
        ));
    };

    let playback: ResolvedPlayback = state
        .plugins
        .resolve_debrid(
            debrid.as_deref(),
            &info_hash,
            file_idx,
            request.season,
            request.episode,
        )
        .await
        .map_err(|err| api_error(StatusCode::BAD_GATEWAY, err))?;
    Ok(Json(json!({
        "direct_url": playback.direct_url,
        "filename": playback.filename,
        "size_bytes": playback.size_bytes,
        "headers": playback.headers,
    })))
}

async fn trailer(
    State(state): State<Arc<BrainState>>,
    AxumPath((kind, tmdb_id)): AxumPath<(String, u64)>,
) -> Result<Json<TrailerResponse>, ApiError> {
    let media_kind = MediaKind::parse(&kind).ok_or_else(|| {
        api_error(
            StatusCode::BAD_REQUEST,
            format!("unknown media kind {kind}"),
        )
    })?;
    crate::trailer::resolve_trailer(&state, media_kind, tmdb_id)
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::BAD_GATEWAY, err))
}

async fn progress(
    State(state): State<Arc<BrainState>>,
    Json(progress): Json<WatchProgress>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .upsert_progress(progress)
        .await
        .map(|_| Json(json!({ "ok": true })))
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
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
        if item.media_id.is_empty() {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("progress item at index {idx} has empty media_id"),
            ));
        }
        item.percent = item.percent.clamp(0.0, 100.0);
        if item.percent >= 95.0 {
            item.watched = true;
        }
    }
    let received = items.len();
    let upserted = state
        .db
        .upsert_watch_progress_batch(&items)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    if upserted > 0 && state.secrets.tmdb_api_key.is_some() {
        let hydrate_state = state.clone();
        tokio::spawn(async move {
            hydrate_state.hydrate_continue_watching_metadata().await;
        });
    }
    Ok(Json(json!({
        "ok": true,
        "received": received,
        "upserted": upserted,
    })))
}

async fn register_device(
    State(state): State<Arc<BrainState>>,
    Extension(access): Extension<Access>,
    Json(profile): Json<DeviceProfile>,
) -> Result<Json<DeviceProfile>, ApiError> {
    register_profile(&state, &access, &profile, None).await?;
    Ok(Json(profile))
}

async fn register_profile(
    state: &BrainState,
    access: &Access,
    profile: &DeviceProfile,
    connection_id: Option<uuid::Uuid>,
) -> Result<(), ApiError> {
    // Serialize the open LAN fallback with enrollment so it cannot overwrite an
    // enrolled profile between the authorization check and the route update.
    let _guard = state.pairing_lock.lock().await;
    let allowed = match access {
        Access::Enrolled(EnrolledRole::Tv(id)) => id == &profile.device_id,
        Access::Enrolled(EnrolledRole::Remote) => false,
        Access::OpenLan => !state
            .db
            .tv_enrolled(&profile.device_id)
            .await
            .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?,
    };
    if !allowed {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "TV enrollment does not match device_id",
        ));
    }
    state
        .db
        .register_device(profile)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    match connection_id {
        Some(id) => state.hub.register_device(id, profile.clone()),
        None => state.hub.register_disconnected_device(profile.clone()),
    }
    Ok(())
}

async fn artwork(
    State(state): State<Arc<BrainState>>,
    AxumPath((variant, filename)): AxumPath<(String, String)>,
) -> Result<Response, ApiError> {
    let variant = ArtworkVariant::parse(&variant)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "unknown artwork variant"))?;
    let hash = ensure_valid_hash_filename(&filename)
        .map_err(|err| api_error(StatusCode::BAD_REQUEST, err))?;
    let path = artwork_cache_path(&state.config.data_dir, variant, hash);
    if !path.exists() {
        // Deferred episode stills are fetched through on first request.
        state.fetch_pending_artwork(variant, hash).await;
    } else if is_legacy_artwork(&path, variant) {
        // Pre-JPEG lossless opaque file: transcode once in place (same URL).
        let legacy = path.clone();
        let _ = tokio::task::spawn_blocking(move || upgrade_legacy_artwork(&legacy, variant)).await;
    }
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| api_error(StatusCode::NOT_FOUND, "artwork not found"))?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, sniff_content_type(&bytes))
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(Body::from(bytes))
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
}

#[derive(Deserialize)]
struct WsQuery {
    ticket: Option<String>,
    token: Option<String>,
}

async fn remote_ws(
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
    Query(query): Query<WsQuery>,
    ws: WsUpgrade,
) -> Response {
    if !ws_origin_allowed(&headers, &configured_origins(&state)) {
        return api_error(StatusCode::FORBIDDEN, "untrusted WebSocket origin").into_response();
    }
    if state.hub.connection_count() >= crate::remote::MAX_CONNECTIONS {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "too many remote connections")
            .into_response();
    }
    let access = match (query.ticket, headers.contains_key(header::AUTHORIZATION)) {
        (Some(ticket), false)
            if query.token.is_none() && state.ws_tickets.consume(&ticket, Instant::now()) =>
        {
            Some(Access::Enrolled(EnrolledRole::Remote))
        }
        (None, true) if query.token.is_none() => match bearer_role(&state, &headers).await {
            Some(role @ EnrolledRole::Tv(_)) => Some(Access::Enrolled(role)),
            _ => None,
        },
        (None, false) if query.token.is_none() && !state.config.require_auth => {
            Some(Access::OpenLan)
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
    ws.max_message_size(64 * 1024)
        .on_upgrade(move |socket| remote_socket(socket, state, access))
}

async fn remote_socket(socket: WebSocket, state: Arc<BrainState>, access: Access) {
    let Some((connection_id, mut outgoing)) = state.hub.connect() else {
        return;
    };
    let (mut sender, mut receiver) = socket.split();
    let writer = tokio::spawn(async move {
        while let Some(text) = outgoing.recv().await {
            if sender.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(message) = receiver.next().await {
        match message {
            Ok(Message::Text(text)) => {
                match serde_json::from_str::<RemoteEvent>(&text) {
                    Ok(RemoteEvent::RegisterDevice { profile }) => {
                        let _ =
                            register_profile(&state, &access, &profile, Some(connection_id)).await;
                    }
                    Ok(event @ RemoteEvent::DeviceState { .. }) => {
                        // The hub accepts state only from the connection that registered the ID.
                        state.hub.handle_event(connection_id, event);
                    }
                    Ok(event @ RemoteEvent::DeviceList { .. }) => {
                        state.hub.handle_event(connection_id, event);
                    }
                    Ok(event) if !matches!(access, Access::Enrolled(EnrolledRole::Tv(_))) => {
                        state.hub.handle_event(connection_id, event);
                    }
                    _ => {}
                }
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    state.hub.disconnect(connection_id);
    writer.abort();
}

async fn remote_index(State(state): State<Arc<BrainState>>) -> impl IntoResponse {
    serve_remote_file(state, "index.html").await
}

async fn remote_static(
    State(state): State<Arc<BrainState>>,
    AxumPath(path): AxumPath<String>,
) -> impl IntoResponse {
    serve_remote_file(state, &path).await
}

async fn serve_remote_file(state: Arc<BrainState>, path: &str) -> Response {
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
    // Resolve symlinks and require the real target to stay under the root.
    let contained = async {
        let root = tokio::fs::canonicalize(&state.config.web_remote_dir).await.ok()?;
        let target = tokio::fs::canonicalize(root.join(&safe)).await.ok()?;
        target.starts_with(&root).then_some(target)
    };
    let Some(file) = contained.await else {
        tracing::warn!(dir = %state.config.web_remote_dir.display(), path = %relative, "web-remote files missing or outside root; serving fallback page");
        return remote_fallback(
            "The phone remote is not installed on this Velvet brain.",
        );
    };
    match tokio::fs::read(&file).await {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type_for(&file))
            .body(Body::from(bytes))
            .unwrap_or_else(|_| remote_fallback("The phone remote asset could not be served.")),
        Err(err) => {
            tracing::warn!(path = %file.display(), error = %err, "failed to read web-remote asset");
            remote_fallback("The phone remote is not installed on this Velvet brain.")
        }
    }
}

fn remote_fallback(message: &str) -> Response {
    Html(format!(
        r##"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="theme-color" content="#0A0908"><title>Velvet Remote</title><link rel="icon" type="image/svg+xml" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Cdefs%3E%3CradialGradient id='g' cx='50%25' cy='80%25' r='80%25'%3E%3Cstop offset='0%25' stop-color='%2348101A'/%3E%3Cstop offset='65%25' stop-color='%2314090B'/%3E%3Cstop offset='100%25' stop-color='%230A0908'/%3E%3C/radialGradient%3E%3C/defs%3E%3Crect width='32' height='32' rx='7' fill='url(%23g)'/%3E%3Cg transform='translate(3.2,3.7) scale(0.256)'%3E%3Cpath d='M13 16h25c.8 23 4.4 45 8.6 68h-4.2C29 62.5 18.2 40.5 13 16z' fill='%23F2EFEA'/%3E%3Cpath d='M69.5 16H87c-5.2 24.5-16 46.5-29.4 68h-4.2C60.5 61 66.2 39 69.5 16z' fill='%23E9DABB'/%3E%3C/g%3E%3C/svg%3E"><style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#0A0908;background-image:radial-gradient(120% 45% at 50% -10%,rgba(78,18,29,0.36),transparent 68%);color:#F2EFEA;font:16px/1.5 "Noto Sans",Inter,system-ui,sans-serif}}main{{max-width:34rem;margin:1.5rem;padding:2rem;border:1px solid rgba(242,239,234,0.14);border-radius:1.25rem;background:#12100E}}.eyebrow{{margin:0 0 .35rem;color:#E9DABB;font-size:.75rem;font-weight:600;letter-spacing:.12em;text-transform:uppercase}}h1{{margin:0 0 .75rem;color:#F2EFEA;font-family:Newsreader,Georgia,serif;font-weight:400;letter-spacing:-0.022em;font-size:2rem;line-height:1.1}}p{{margin:0;color:#BDB6AB;line-height:1.55}}</style></head><body><main><div class="eyebrow">Companion Remote</div><h1>velvet</h1><p>{message}</p></main></body></html>"##
    ))
    .into_response()
}

fn content_type_for(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
    {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

pub async fn serve(listener: tokio::net::TcpListener, state: Arc<BrainState>) -> Result<()> {
    axum::serve(
        listener,
        create_router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .context("HTTP server failed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BrainConfig;
    use chrono::Utc;
    use std::time::{SystemTime, UNIX_EPOCH};
    use velvet_plugins::SecretConfig;
    use velvet_proto::{MediaKind, WatchProgress};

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
                    && !r["id"].as_str().unwrap_or_default().starts_with("continue-")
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
        if let Some(logo) = movies["items"][0]["clearlogo_path"].as_str() {
            let logo_response = client.get(format!("{base}{logo}")).send().await.unwrap();
            assert_eq!(logo_response.headers()[header::CONTENT_TYPE], "image/webp");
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

    #[test]
    fn origin_allowlist_accepts_lan_tailscale_loopback_only() {
        let extra = vec!["https://brain.tail1234.ts.net".to_string()];
        for ok in [
            "http://localhost:7420", "http://127.0.0.1:7420", "http://[::1]:7420",
            "http://192.168.1.50:7420", "http://10.0.0.5", "http://172.20.1.1:8080",
            "http://100.101.102.103:7420", "https://brain.tail1234.ts.net",
        ] {
            assert!(is_trusted_origin(ok, &extra), "{ok} should be trusted");
        }
        for bad in [
            "https://evil.com", "http://172.32.0.1", "http://100.128.0.1", "http://8.8.8.8",
            "null", "file://", "http://192.168.1.1.evil.com", "https://localhost.evil.com",
        ] {
            assert!(!is_trusted_origin(bad, &extra), "{bad} must be rejected");
        }
        let mut headers = HeaderMap::new();
        assert!(ws_origin_allowed(&headers, &[]), "native clients send no Origin");
        headers.insert(header::ORIGIN, HeaderValue::from_static("https://evil.com"));
        assert!(!ws_origin_allowed(&headers, &[]));
        headers.insert(header::ORIGIN, HeaderValue::from_static("http://192.168.1.50:7420"));
        assert!(ws_origin_allowed(&headers, &[]));
    }

    #[tokio::test]
    async fn cors_and_websocket_reject_untrusted_origins() {
        let (base, _state, dir) = test_server().await;
        let client = reqwest::Client::new();
        let preflight = |origin: &'static str| {
            client
                .request(reqwest::Method::OPTIONS, format!("{base}/api/v1/home"))
                .header("Origin", origin)
                .header("Access-Control-Request-Method", "GET")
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
        assert_eq!(ws(Some("https://evil.com")).await.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(ws(None).await.unwrap().status(), StatusCode::SWITCHING_PROTOCOLS);
        assert_eq!(
            ws(Some("http://localhost:7420")).await.unwrap().status(),
            StatusCode::SWITCHING_PROTOCOLS
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn pairing_exchange_issues_tokens_and_require_auth_enforces_them() {
        let (base, state, dir) = test_server_with(|c| c.require_auth = true).await;
        let client = reqwest::Client::new();
        assert_eq!(client.get(format!("{base}/health")).send().await.unwrap().status(), StatusCode::OK);
        assert_eq!(
            client.get(format!("{base}/api/v1/home")).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        // Loopback callers (the brain host) can read the code to pair.
        let pairing: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .send().await.unwrap().json().await.unwrap();
        let code = pairing["pair_code"].as_str().unwrap().to_string();
        assert_eq!(code.len(), 6);

        let wrong = client
            .post(format!("{base}/api/v1/pairing/exchange"))
            .json(&json!({"code": "000000x", "device_name": "TV"}))
            .send().await.unwrap();
        assert_eq!(wrong.status(), StatusCode::FORBIDDEN);

        let issued: serde_json::Value = client
            .post(format!("{base}/api/v1/pairing/exchange"))
            .json(&json!({"code": code, "device_name": "Living Room"}))
            .send().await.unwrap().json().await.unwrap();
        let token = issued["token"].as_str().unwrap().to_string();
        assert_eq!(token.len(), 64, "256-bit hex token");

        let home = client
            .get(format!("{base}/api/v1/home"))
            .bearer_auth(&token)
            .send().await.unwrap();
        assert_eq!(home.status(), StatusCode::OK);
        assert_eq!(
            client.get(format!("{base}/api/v1/home")).bearer_auth("f".repeat(64)).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );

        // The code is one-time: it rotated after the exchange.
        let replay = client
            .post(format!("{base}/api/v1/pairing/exchange"))
            .json(&json!({"code": code}))
            .send().await.unwrap();
        assert_ne!(replay.status(), StatusCode::OK);
        assert_ne!(state.pairing_info().pair_code, code);

        // Per-IP rate limit: 5 attempts per minute (3 used above).
        let mut limited = false;
        for _ in 0..4 {
            let r = client
                .post(format!("{base}/api/v1/pairing/exchange"))
                .json(&json!({"code": "bad"}))
                .send().await.unwrap();
            limited |= r.status() == StatusCode::TOO_MANY_REQUESTS;
        }
        assert!(limited, "pairing attempts must be rate limited");
        let _ = std::fs::remove_dir_all(dir);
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
            }))
            .await
            .unwrap();
        remote
            .send(event(RemoteEvent::Dpad {
                target_device_id: "tv-1".into(),
                action: DpadAction::Select,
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

    #[cfg(unix)]
    #[tokio::test]
    async fn remote_static_rejects_symlinks_outside_root() {
        let remote_dir = std::env::temp_dir().join(format!("velvet-remote-root-{}", std::process::id()));
        std::fs::create_dir_all(&remote_dir).unwrap();
        std::fs::write(remote_dir.join("app.js"), "console.log('ok')").unwrap();
        let secret = std::env::temp_dir().join(format!("velvet-remote-secret-{}", std::process::id()));
        std::fs::write(&secret, "TOP-SECRET").unwrap();
        let link = remote_dir.join("leak.txt");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let root = remote_dir.clone();
        let (base, _state, dir) = test_server_with(move |c| c.web_remote_dir = root).await;
        let client = reqwest::Client::new();
        let ok = client.get(format!("{base}/remote/app.js")).send().await.unwrap();
        assert_eq!(ok.text().await.unwrap(), "console.log('ok')");
        let leak = client.get(format!("{base}/remote/leak.txt")).send().await.unwrap();
        assert!(!leak.text().await.unwrap().contains("TOP-SECRET"));
        let _ = std::fs::remove_file(secret);
        let _ = std::fs::remove_dir_all(remote_dir);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn web_remote_and_fallback_use_v2_branding_and_manual_pairing_ui() {
        let body_bytes = axum::body::to_bytes(
            remote_fallback("Remote unavailable in test.").into_body(),
            usize::MAX,
        )
        .await
        .unwrap();
        let fallback_html = String::from_utf8(body_bytes.to_vec()).unwrap();
        assert!(fallback_html.contains("#0A0908"));
        assert!(fallback_html.contains("#12100E"));
        assert!(fallback_html.contains("#F2EFEA"));
        assert!(fallback_html.contains("#E9DABB"));
        assert!(fallback_html.contains("<h1>velvet</h1>"));
        assert!(fallback_html.contains("rgba(78,18,29"));
        assert!(fallback_html.contains("rel=\"icon\""));
        assert!(!fallback_html.contains("#8B7CFF"));
        assert!(!fallback_html.contains("#06050C"));

        let web_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web-remote");
        let (base, state, dir) = test_server_with(move |c| {
            c.web_remote_dir = web_dir;
            c.require_auth = true;
        })
        .await;
        let client = reqwest::Client::new();

        let index = client
            .get(format!("{base}/remote"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(index.contains("class=\"wordmark-svg\""));
        assert!(index.contains("icons/favicon.svg"));
        assert!(index.contains("icons/apple-touch-icon.png"));
        assert!(index.contains("fonts/newsreader-display.woff2"));
        assert!(index.contains("id=\"pair-form\""));
        assert!(index.contains("id=\"pair-input\""));
        assert!(index.contains("id=\"pair-code-panel\""));
        assert!(index.contains("id=\"brain-diagnostics\""));
        assert!(index.contains("#0A0908"));

        let css = client
            .get(format!("{base}/remote/styles.css"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(css.contains("#0a0908"));
        assert!(css.contains("#e9dabb"));
        assert!(css.contains("@font-face"));
        assert!(css.contains("newsreader-display.woff2"));
        assert!(css.contains("rgb(78 18 29"));
        assert!(!css.contains("#8b7cff"));

        let manifest_resp = client
            .get(format!("{base}/remote/manifest.webmanifest"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            manifest_resp.headers().get(reqwest::header::CONTENT_TYPE).unwrap(),
            "application/manifest+json"
        );
        let manifest = manifest_resp.text().await.unwrap();
        assert!(manifest.contains("icon-192.png"));
        assert!(manifest.contains("icon-512.png"));
        assert!(manifest.contains("icon-maskable-512.png"));

        let font_resp = client
            .get(format!("{base}/remote/fonts/newsreader-display.woff2"))
            .send()
            .await
            .unwrap();
        assert_eq!(font_resp.status(), StatusCode::OK);
        assert_eq!(
            font_resp.headers().get(reqwest::header::CONTENT_TYPE).unwrap(),
            "font/woff2"
        );

        let icon_resp = client
            .get(format!("{base}/remote/icons/icon-192.png"))
            .send()
            .await
            .unwrap();
        assert_eq!(icon_resp.status(), StatusCode::OK);
        assert_eq!(
            icon_resp.headers().get(reqwest::header::CONTENT_TYPE).unwrap(),
            "image/png"
        );

        let js = client
            .get(format!("{base}/remote/app.js"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(js.contains("exchangePairCode"));
        assert!(js.contains("haptic"));
        assert!(!js.contains("fonts.googleapis.com"));

        let pairing: serde_json::Value = client
            .get(format!("{base}/api/v1/pairing"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let code = pairing["pair_code"].as_str().unwrap();
        assert_eq!(code.len(), 6);

        let exchanged: serde_json::Value = client
            .post(format!("{base}/api/v1/pairing/exchange"))
            .json(&serde_json::json!({ "code": code, "device_name": "Browser Test" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let token = exchanged["token"].as_str().unwrap();
        assert!(!token.is_empty());
        assert_ne!(state.pairing_info().pair_code, code);

        let authed = client
            .get(format!("{base}/health"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(authed.status(), StatusCode::OK);

        let _ = std::fs::remove_dir_all(dir);
    }
}
