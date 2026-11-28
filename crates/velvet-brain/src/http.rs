use std::net::{IpAddr, SocketAddr};
use std::path::Component as PathComponent;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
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
use velvet_db::ImportStats;
use velvet_plugins::ResolvedPlayback;
use velvet_proto::{
    DeviceProfile, MediaItem, MediaKind, RemoteEvent, StreamCandidate, StreamResolveRequest,
    TrailerResponse, WatchProgress,
};

use crate::{BrainState, kind_from_str};

pub fn create_router(state: Arc<BrainState>) -> Router {
    let extra_origins: Arc<Vec<String>> = Arc::new(
        [state.config.lan_url.as_deref(), state.config.tailscale_url.as_deref()]
            .into_iter()
            .flatten()
            .filter_map(origin_of)
            .collect(),
    );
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
        .route("/api/v1/devices/register", post(register_device))
        .route("/api/v1/import/redlight", post(import_redlight))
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
        .layer(TraceLayer::new_for_http())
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
        || path == "/remote"
        || path.starts_with("/remote/")
        || path.starts_with("/api/v1/artwork/")
}

fn bearer_token(request: &Request) -> Option<String> {
    if let Some(value) = request.headers().get(header::AUTHORIZATION) {
        let value = value.to_str().ok()?;
        let (scheme, token) = value.split_once(' ')?;
        return scheme
            .eq_ignore_ascii_case("bearer")
            .then(|| token.trim().to_string());
    }
    // Browsers cannot set headers on WebSocket upgrades: allow `?token=`.
    if request.uri().path() == "/ws/remote" {
        return request.uri().query().and_then(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .find(|(k, _)| k == "token")
                .map(|(_, v)| v.into_owned())
        });
    }
    None
}

async fn require_auth(State(state): State<Arc<BrainState>>, request: Request, next: Next) -> Response {
    if !state.config.require_auth
        || request.method() == Method::OPTIONS
        || auth_exempt(request.uri().path())
    {
        return next.run(request).await;
    }
    match bearer_token(&request) {
        Some(token) if state.token_authorized(&token).await => next.run(request).await,
        _ => api_error(StatusCode::UNAUTHORIZED, "missing or invalid bearer token").into_response(),
    }
}

fn peer_ip(connect: Option<&Extension<ConnectInfo<SocketAddr>>>) -> Option<IpAddr> {
    connect.map(|Extension(ConnectInfo(addr))| addr.ip())
}

fn api_error(
    status: StatusCode,
    err: impl std::fmt::Display,
) -> (StatusCode, Json<serde_json::Value>) {
    (status, Json(json!({ "error": err.to_string() })))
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
        "iroh_endpoint_id": state.iroh_endpoint_id.read().unwrap().clone(),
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
        let authed = match headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split_once(' '))
        {
            Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => {
                state.token_authorized(token).await
            }
            _ => false,
        };
        if !loopback && !authed {
            info.pair_code = String::new();
        }
    }
    Json(info)
}

#[derive(Debug, Deserialize)]
struct PairingExchangeRequest {
    code: String,
    #[serde(default)]
    device_name: Option<String>,
    #[serde(default)]
    iroh_node_id: Option<String>,
}

async fn pairing_exchange(
    State(state): State<Arc<BrainState>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(request): Json<PairingExchangeRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let ip = peer_ip(connect.as_ref()).unwrap_or(IpAddr::from([0, 0, 0, 0]));
    match state
        .exchange_pairing(
            ip,
            &request.code,
            request.device_name.as_deref().unwrap_or_default(),
            request.iroh_node_id.as_deref(),
        )
        .await
    {
        Ok(token) => Ok(Json(json!({ "token": token, "token_type": "Bearer" }))),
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
) -> Result<Json<velvet_proto::HomeSnapshot>, (StatusCode, Json<serde_json::Value>)> {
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
) -> Result<Json<velvet_proto::FeedPageResponse>, (StatusCode, Json<serde_json::Value>)> {
    crate::series::fetch_feed_page(&state, &feed, params.page.unwrap_or(1))
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::BAD_GATEWAY, err))
}

async fn series_detail(
    State(state): State<Arc<BrainState>>,
    AxumPath(tmdb_id): AxumPath<u64>,
) -> Result<Json<velvet_proto::SeriesDetailResponse>, (StatusCode, Json<serde_json::Value>)> {
    crate::series::fetch_series_detail(&state, tmdb_id)
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::BAD_GATEWAY, err))
}

async fn season_episodes(
    State(state): State<Arc<BrainState>>,
    AxumPath((tmdb_id, season)): AxumPath<(u64, u16)>,
) -> Result<Json<velvet_proto::SeasonEpisodesResponse>, (StatusCode, Json<serde_json::Value>)> {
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
) -> Result<Json<Vec<MediaItem>>, (StatusCode, Json<serde_json::Value>)> {
    let kind = params.kind.as_deref().and_then(kind_from_str);
    let plugin_results = state
        .plugins
        .search(&params.q, kind)
        .await
        .ok()
        .unwrap_or_default();
    if !plugin_results.is_empty() {
        let plugin_results =
            crate::series::dedupe_by_id(state.materialize_catalog_items(plugin_results).await);
        let _ = state.db.upsert_catalog_items(&plugin_results).await;
        return Ok(Json(attach_latest_progress(&state, plugin_results).await));
    }
    state
        .ensure_warm_catalog()
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    let local = state
        .db
        .search_catalog(&params.q, kind, 32)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    Ok(Json(attach_latest_progress(&state, local).await))
}

/// Series-aware progress for every item (TV/Anime use the latest episode row).
async fn attach_latest_progress(state: &Arc<BrainState>, mut items: Vec<MediaItem>) -> Vec<MediaItem> {
    if let Err(err) = state.db.attach_latest_progress(&mut items).await {
        tracing::debug!(error = %err, "batched progress lookup failed");
    }
    items
}

async fn media_detail(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<MediaItem>, (StatusCode, Json<serde_json::Value>)> {
    state
        .ensure_warm_catalog()
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    let kind = id
        .split_once(':')
        .and_then(|(prefix, _)| kind_from_str(prefix));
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
) -> Result<Json<velvet_proto::StreamResolveResponse>, (StatusCode, Json<serde_json::Value>)> {
    state
        .resolve_streams(request)
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
struct StreamPlayRequest {
    media_id: Option<String>,
    device_id: Option<String>,
    stream_id: Option<String>,
    debrid_id: Option<String>,
    debrid_provider: Option<String>,
    provider: Option<String>,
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
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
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
) -> Result<Json<TrailerResponse>, (StatusCode, Json<serde_json::Value>)> {
    let media_kind = kind_from_str(&kind).ok_or_else(|| {
        api_error(
            StatusCode::BAD_REQUEST,
            format!("unknown media kind {kind}"),
        )
    })?;
    let canonical_kind = match media_kind {
        MediaKind::Movie => "movie",
        MediaKind::Series => "series",
        MediaKind::Anime => "anime",
    };
    resolve_trailer(&state, canonical_kind, tmdb_id)
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::BAD_GATEWAY, err))
}

async fn progress(
    State(state): State<Arc<BrainState>>,
    Json(progress): Json<WatchProgress>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    state
        .upsert_progress(progress)
        .await
        .map(|_| Json(json!({ "ok": true })))
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
}

async fn register_device(
    State(state): State<Arc<BrainState>>,
    Json(profile): Json<DeviceProfile>,
) -> Result<Json<DeviceProfile>, (StatusCode, Json<serde_json::Value>)> {
    state
        .db
        .register_device(&profile)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    state.hub.register_disconnected_device(profile.clone());
    Ok(Json(profile))
}

async fn artwork(
    State(state): State<Arc<BrainState>>,
    AxumPath((variant, filename)): AxumPath<(String, String)>,
) -> Result<Response, (StatusCode, Json<serde_json::Value>)> {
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

#[derive(Debug, Deserialize)]
struct RedLightImportRequest {
    path: String,
}

/// Largest Red Light database accepted over HTTP.
const MAX_IMPORT_BYTES: u64 = 50 * 1024 * 1024;

async fn import_redlight(
    State(state): State<Arc<BrainState>>,
    Json(request): Json<RedLightImportRequest>,
) -> Result<Json<ImportStats>, (StatusCode, Json<serde_json::Value>)> {
    if !state.config.enable_local_import {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "local import is disabled; set VELVET_ENABLE_LOCAL_IMPORT=1 to enable it",
        ));
    }
    let path = validate_import_path(&state.config.import_dir, std::path::Path::new(&request.path))
        .map_err(|err| api_error(StatusCode::BAD_REQUEST, err))?;
    state
        .db
        .import_redlight_watched_db(&path)
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::BAD_REQUEST, err))
}

/// Canonicalize and require a regular file <= 50 MiB beneath `allowed_dir`
/// (symlinks resolved first, so they cannot escape it).
fn validate_import_path(
    allowed_dir: &std::path::Path,
    requested: &std::path::Path,
) -> Result<std::path::PathBuf> {
    let root = allowed_dir
        .canonicalize()
        .with_context(|| format!("import directory {} is unavailable", allowed_dir.display()))?;
    let target = requested
        .canonicalize()
        .map_err(|_| anyhow!("import file does not exist"))?;
    if !target.starts_with(&root) {
        return Err(anyhow!("import file must be inside {}", root.display()));
    }
    let meta = std::fs::metadata(&target).context("import file is unreadable")?;
    if !meta.is_file() {
        return Err(anyhow!("import path is not a regular file"));
    }
    if meta.len() > MAX_IMPORT_BYTES {
        return Err(anyhow!("import file exceeds {MAX_IMPORT_BYTES} bytes"));
    }
    Ok(target)
}

async fn remote_ws(
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
    ws: WsUpgrade,
) -> Response {
    if !ws_origin_allowed(&headers, &configured_origins(&state)) {
        return api_error(StatusCode::FORBIDDEN, "untrusted WebSocket origin").into_response();
    }
    if state.hub.connection_count() >= crate::remote::MAX_CONNECTIONS {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "too many remote connections")
            .into_response();
    }
    ws.max_message_size(64 * 1024)
        .on_upgrade(move |socket| remote_socket(socket, state))
}

async fn remote_socket(socket: WebSocket, state: Arc<BrainState>) {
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
                if let Ok(event) = serde_json::from_str::<RemoteEvent>(&text) {
                    if let RemoteEvent::RegisterDevice { profile } = &event {
                        let _ = state.db.register_device(profile).await;
                    }
                    state.hub.handle_event(connection_id, event);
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

/// Bump when the cached trailer shape/selection changes so entries produced
/// by older logic (e.g. video-only AV1 itag 401) are never served again.
const TRAILER_CACHE_VERSION: &str = "v2";
/// Cached YouTube stream URLs are considered dead this long before `expire`.
const TRAILER_EXPIRY_MARGIN_SECS: i64 = 15 * 60;
/// Successful trailer entries are refreshed at least this often.
const TRAILER_SUCCESS_TTL_SECS: i64 = 3 * 3600;
/// Failed lookups (age-restricted, transient YouTube errors) retry after this.
const TRAILER_FAILURE_TTL_SECS: i64 = 30 * 60;
const YT_DLP_TIMEOUT: Duration = Duration::from_secs(15);
/// TMDb trailer/teaser keys tried before giving up.
const MAX_TRAILER_KEYS: usize = 4;

async fn resolve_trailer(
    state: &Arc<BrainState>,
    kind: &str,
    tmdb_id: u64,
) -> Result<TrailerResponse> {
    let cache_key = format!("{TRAILER_CACHE_VERSION}:{kind}:{tmdb_id}");
    if let Some((cached, fetched_at)) = state.db.cached_trailer_entry(&cache_key).await? {
        if trailer_cache_valid(&cached, fetched_at, chrono::Utc::now()) {
            return Ok(cached);
        }
    }
    let mut keys = fetch_tmdb_youtube_keys(state, kind, tmdb_id)
        .await
        .unwrap_or_default();
    if keys.is_empty() {
        if let Some(key) = search_youtube_key(state, kind, tmdb_id).await? {
            keys.push(key);
        }
    }
    let first_key = keys
        .first()
        .cloned()
        .ok_or_else(|| anyhow!("no trailer found for {kind} TMDb id {tmdb_id}"))?;

    // yt-dlp first (≈2s); age-restricted or broken keys fall through to the
    // next TMDb trailer/teaser key.
    let mut resolved = None;
    for key in &keys {
        match resolve_with_yt_dlp(key).await {
            Ok(response) => {
                resolved = Some(response);
                break;
            }
            Err(err) => tracing::debug!(key, error = %err, "yt-dlp trailer resolve failed"),
        }
    }
    // Piped/Invidious only as a bounded last resort.
    if resolved.is_none() {
        resolved = tokio::time::timeout(
            Duration::from_secs(10),
            resolve_youtube_stream_fallback(state, &first_key),
        )
        .await
        .ok()
        .and_then(Result::ok);
    }
    let response = resolved.unwrap_or(TrailerResponse {
        youtube_key: first_key,
        stream_url: None,
        mime_type: None,
        width: None,
        height: None,
        title: None,
    });
    state.db.cache_trailer(&cache_key, &response).await?;
    Ok(response)
}

/// Cache policy: a stream URL is valid until 15 min before its YouTube
/// `expire` (query `expire=` or path `/expire/<secs>/`) and for at most 3h;
/// a failed lookup (`stream_url: None`) is retried after 30 min.
pub fn trailer_cache_valid(
    cached: &TrailerResponse,
    fetched_at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let age = now.signed_duration_since(fetched_at).num_seconds();
    if age < 0 {
        return false;
    }
    match cached.stream_url.as_deref() {
        Some(url) => {
            if age >= TRAILER_SUCCESS_TTL_SECS {
                return false;
            }
            match youtube_expiry(url) {
                Some(expire) => now.timestamp() + TRAILER_EXPIRY_MARGIN_SECS < expire,
                None => true,
            }
        }
        None => age < TRAILER_FAILURE_TTL_SECS,
    }
}

/// Unix expiry of a googlevideo URL, from `?expire=` or `/expire/<secs>/`.
fn youtube_expiry(raw: &str) -> Option<i64> {
    let url = reqwest::Url::parse(raw).ok()?;
    if let Some((_, v)) = url.query_pairs().find(|(k, _)| k == "expire") {
        return v.parse().ok();
    }
    let mut segments = url.path_segments()?;
    while let Some(seg) = segments.next() {
        if seg == "expire" {
            return segments.next()?.parse().ok();
        }
    }
    None
}

async fn fetch_tmdb_youtube_keys(
    state: &Arc<BrainState>,
    kind: &str,
    tmdb_id: u64,
) -> Result<Vec<String>> {
    let Some(api_key) = state.secrets.tmdb_api_key.as_deref() else {
        return Ok(Vec::new());
    };
    let tmdb_kind = if kind == "movie" { "movie" } else { "tv" };
    let url =
        format!("https://api.themoviedb.org/3/{tmdb_kind}/{tmdb_id}/videos?api_key={api_key}");
    let value: serde_json::Value = state
        .http
        .get(url)
        .send()
        .await
        .map_err(|err| anyhow!("TMDb videos request failed: {}", err.without_url()))?
        .error_for_status()
        .map_err(|err| anyhow!("TMDb videos request failed: {}", err.without_url()))?
        .json()
        .await
        .map_err(|err| anyhow!("TMDb videos response invalid: {}", err.without_url()))?;
    Ok(extract_tmdb_youtube_keys(&value))
}

#[cfg(test)]
fn extract_tmdb_youtube_key(value: &serde_json::Value) -> Option<String> {
    extract_tmdb_youtube_keys(value).into_iter().next()
}

/// YouTube keys ordered by preference: official trailers, trailers, official
/// teasers, teasers, then anything else; deduped and capped.
fn extract_tmdb_youtube_keys(value: &serde_json::Value) -> Vec<String> {
    let Some(results) = value.get("results").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut ranked: Vec<(u8, usize, String)> = Vec::new();
    for (index, video) in results.iter().enumerate() {
        if video.get("site").and_then(|v| v.as_str()) != Some("YouTube") {
            continue;
        }
        let key = video
            .get("key")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if key.is_empty() || key.len() > 32 {
            continue;
        }
        let official = video.get("official").and_then(|v| v.as_bool()) == Some(true);
        let rank = match (video.get("type").and_then(|v| v.as_str()), official) {
            (Some("Trailer"), true) => 0,
            (Some("Trailer"), false) => 1,
            (Some("Teaser"), true) => 2,
            (Some("Teaser"), false) => 3,
            _ => 4,
        };
        ranked.push((rank, index, key.to_string()));
    }
    ranked.sort();
    let mut out: Vec<String> = Vec::new();
    for (_, _, key) in ranked {
        if !out.contains(&key) {
            out.push(key);
        }
        if out.len() >= MAX_TRAILER_KEYS {
            break;
        }
    }
    out
}

async fn fetch_json(state: &Arc<BrainState>, url: &str) -> Result<serde_json::Value> {
    state
        .http
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json::<serde_json::Value>()
        .await
        .context("failed to decode JSON response")
}

async fn trailer_search_query(state: &Arc<BrainState>, kind: &str, tmdb_id: u64) -> String {
    let media_kind = kind_from_str(kind);
    let prefix = match media_kind {
        Some(MediaKind::Movie) => "movie",
        Some(MediaKind::Anime) => "anime",
        Some(MediaKind::Series) => "series",
        None if kind == "movie" => "movie",
        None => "series",
    };
    let media_id = format!("{prefix}:{tmdb_id}");
    if let Ok(Some(item)) = state.db.get_catalog_item(&media_id).await {
        return match item.year {
            Some(year) => format!("{} {year} official trailer", item.title),
            None => format!("{} official trailer", item.title),
        };
    }
    format!("{kind} {tmdb_id} official trailer")
}

async fn search_youtube_key(
    state: &Arc<BrainState>,
    kind: &str,
    tmdb_id: u64,
) -> Result<Option<String>> {
    let query = trailer_search_query(state, kind, tmdb_id).await;
    for base in [
        "https://pipedapi.kavin.rocks",
        "https://pipedapi.adminforge.de",
    ] {
        let url = format!(
            "{base}/api/v1/search?q={}&filter=videos",
            url_encode(&query)
        );
        if let Ok(value) = fetch_json(state, &url).await {
            if let Some(key) = extract_video_key_recursive(&value) {
                return Ok(Some(key));
            }
        }
    }
    for base in ["https://yewtu.be", "https://inv.nadeko.net"] {
        let url = format!("{base}/api/v1/search?q={}&type=video", url_encode(&query));
        if let Ok(value) = fetch_json(state, &url).await {
            if let Some(key) = extract_video_key_recursive(&value) {
                return Ok(Some(key));
            }
        }
    }
    Ok(None)
}

async fn resolve_youtube_stream_fallback(
    state: &Arc<BrainState>,
    youtube_key: &str,
) -> Result<TrailerResponse> {
    for base in [
        "https://pipedapi.kavin.rocks",
        "https://pipedapi.adminforge.de",
    ] {
        let url = format!("{base}/streams/{youtube_key}");
        if let Ok(value) = fetch_json(state, &url).await {
            if let Some(response) = parse_stream_response(youtube_key, &value) {
                return Ok(response);
            }
        }
    }
    for base in ["https://yewtu.be", "https://inv.nadeko.net"] {
        let url = format!("{base}/api/v1/videos/{youtube_key}");
        if let Ok(value) = fetch_json(state, &url).await {
            if let Some(response) = parse_stream_response(youtube_key, &value) {
                return Ok(response);
            }
        }
    }
    Err(anyhow!("no Piped/Invidious stream with audio for {youtube_key}"))
}

fn valid_youtube_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 32
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn resolve_with_yt_dlp(youtube_key: &str) -> Result<TrailerResponse> {
    if !valid_youtube_key(youtube_key) {
        return Err(anyhow!("invalid YouTube key"));
    }
    let watch_url = format!("https://www.youtube.com/watch?v={youtube_key}");
    let command = tokio::process::Command::new("yt-dlp")
        .args(["--no-playlist", "--no-warnings", "-j", "--", &watch_url])
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(YT_DLP_TIMEOUT, command)
        .await
        .map_err(|_| anyhow!("yt-dlp timed out"))?
        .map_err(|err| anyhow!("yt-dlp unavailable: {err}"))?;
    if !output.status.success() {
        return Err(anyhow!("yt-dlp failed for {youtube_key}"));
    }
    let info: serde_json::Value =
        serde_json::from_slice(&output.stdout).context("yt-dlp returned invalid JSON")?;
    let pick = select_trailer_format(&info)
        .ok_or_else(|| anyhow!("no playable audio+video format for {youtube_key}"))?;
    Ok(TrailerResponse {
        youtube_key: youtube_key.into(),
        stream_url: Some(pick.url),
        mime_type: Some(pick.mime.into()),
        width: pick.width,
        height: pick.height,
        title: info.get("title").and_then(|v| v.as_str()).map(str::to_string),
    })
}

#[derive(Debug, Clone, PartialEq)]
struct TrailerPick {
    url: String,
    mime: &'static str,
    width: Option<u16>,
    height: Option<u16>,
}

const HLS_MIME: &str = "application/x-mpegURL";

fn codec_present(format: &serde_json::Value, key: &str) -> bool {
    format
        .get(key)
        .and_then(|v| v.as_str())
        .is_some_and(|c| !c.is_empty() && c != "none")
}

/// True when a `yt-dlp -j` format entry carries audio. YouTube's HLS audio
/// renditions (itags 233/234) omit `acodec` and instead set `audio_ext: "mp4"`
/// and `resolution: "audio only"`.
fn has_audio_track(format: &serde_json::Value) -> bool {
    codec_present(format, "acodec")
        || format
            .get("audio_ext")
            .and_then(|v| v.as_str())
            .is_some_and(|e| !e.is_empty() && e != "none")
        || format
            .get("resolution")
            .and_then(|v| v.as_str())
            .is_some_and(|r| r.eq_ignore_ascii_case("audio only"))
}

fn is_av1(format: &serde_json::Value) -> bool {
    format
        .get("vcodec")
        .and_then(|v| v.as_str())
        .is_some_and(|c| c.starts_with("av01"))
}

fn is_hls(format: &serde_json::Value) -> bool {
    format
        .get("protocol")
        .and_then(|v| v.as_str())
        .is_some_and(|p| p.starts_with("m3u8"))
        || format
            .get("url")
            .and_then(|v| v.as_str())
            .is_some_and(|u| u.contains(".m3u8") || u.contains("/hls_playlist/") || u.contains("/hls_variant/"))
}

fn dim(format: &serde_json::Value, key: &str) -> Option<u16> {
    format
        .get(key)
        .and_then(|v| v.as_u64())
        .and_then(|v| u16::try_from(v).ok())
}

/// Pick a trailer stream from `yt-dlp -j` output that always has audio and
/// avoids AV1 (no hardware decode on Chromecast `sabrina`):
/// 1. an HLS master manifest that carries both non-AV1 video variants and an
///    audio rendition (YouTube's HLS variants are video-only individually,
///    with audio in separate groups the master references), or a muxed HLS
///    variant — returned as `application/x-mpegURL`;
/// 2. else the highest progressive format with both audio and video (e.g.
///    itag 18 H.264+AAC) as `video/mp4`.
///
/// Never returns a video-only stream, and never labels HLS as MP4.
fn select_trailer_format(info: &serde_json::Value) -> Option<TrailerPick> {
    let formats: Vec<&serde_json::Value> = info
        .get("formats")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().collect())
        .unwrap_or_default();

    // 1a. HLS master manifests with video + audio renditions.
    let mut best_master: Option<(u16, TrailerPick)> = None;
    let mut manifests: Vec<&str> = formats
        .iter()
        .filter(|f| is_hls(f))
        .filter_map(|f| f.get("manifest_url").and_then(|v| v.as_str()))
        .collect();
    manifests.sort();
    manifests.dedup();
    for manifest in manifests {
        let members: Vec<&&serde_json::Value> = formats
            .iter()
            .filter(|f| f.get("manifest_url").and_then(|v| v.as_str()) == Some(manifest))
            .collect();
        let has_audio = members.iter().any(|f| has_audio_track(f));
        let best_video = members
            .iter()
            .filter(|f| codec_present(f, "vcodec") && !is_av1(f))
            .max_by_key(|f| dim(f, "height").unwrap_or(0));
        if let (true, Some(video)) = (has_audio, best_video) {
            let height = dim(video, "height").unwrap_or(0);
            if best_master.as_ref().is_none_or(|(h, _)| height > *h) {
                best_master = Some((
                    height,
                    TrailerPick {
                        url: manifest.to_string(),
                        mime: HLS_MIME,
                        width: dim(video, "width"),
                        height: dim(video, "height"),
                    },
                ));
            }
        }
    }
    if let Some((_, pick)) = best_master {
        return Some(pick);
    }

    // 1b. Muxed HLS variants (audio + video in one playlist).
    if let Some(f) = formats
        .iter()
        .filter(|f| is_hls(f) && codec_present(f, "vcodec") && codec_present(f, "acodec") && !is_av1(f))
        .max_by_key(|f| dim(f, "height").unwrap_or(0))
    {
        if let Some(url) = f
            .get("manifest_url")
            .or_else(|| f.get("url"))
            .and_then(|v| v.as_str())
        {
            return Some(TrailerPick {
                url: url.to_string(),
                mime: HLS_MIME,
                width: dim(f, "width"),
                height: dim(f, "height"),
            });
        }
    }

    // 2. Progressive audio+video (itag 18 and friends).
    let f = formats
        .iter()
        .filter(|f| !is_hls(f))
        .filter(|f| codec_present(f, "vcodec") && codec_present(f, "acodec") && !is_av1(f))
        .filter(|f| {
            f.get("url")
                .and_then(|v| v.as_str())
                .is_some_and(|u| u.starts_with("https://"))
        })
        .max_by_key(|f| (dim(f, "height").unwrap_or(0), f.get("ext").and_then(|v| v.as_str()) == Some("mp4")))?;
    let mime = match f.get("ext").and_then(|v| v.as_str()) {
        Some("webm") => "video/webm",
        _ => "video/mp4",
    };
    Some(TrailerPick {
        url: f.get("url")?.as_str()?.to_string(),
        mime,
        width: dim(f, "width"),
        height: dim(f, "height"),
    })
}

fn parse_stream_response(youtube_key: &str, value: &serde_json::Value) -> Option<TrailerResponse> {
    let title = value
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let stream = find_stream_object(value)?;
    Some(TrailerResponse {
        youtube_key: youtube_key.into(),
        stream_url: stream
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        mime_type: stream
            .get("mimeType")
            .or_else(|| stream.get("mime_type"))
            .or_else(|| stream.get("type"))
            .and_then(|v| v.as_str())
            .map(|m| m.split(';').next().unwrap_or(m).trim().to_string()),
        width: stream
            .get("width")
            .and_then(|v| v.as_u64())
            .map(|v| v as u16),
        height: stream
            .get("height")
            .and_then(|v| v.as_u64())
            .map(|v| v as u16),
        title,
    })
}

/// Best Piped/Invidious stream that is explicitly audio+video (never
/// `videoOnly`), not AV1, and not an HLS URL mislabelled as MP4.
fn find_stream_object(value: &serde_json::Value) -> Option<serde_json::Value> {
    let mut streams = Vec::new();
    collect_stream_objects(value, &mut streams);
    streams.retain(|stream| {
        // Piped marks muxed streams `videoOnly: false`; Invidious
        // `formatStreams` name the audio codec in their mime type.
        let explicit_av = stream.get("videoOnly").and_then(|v| v.as_bool()) == Some(false);
        let mime = stream
            .get("mimeType")
            .or_else(|| stream.get("mime_type"))
            .or_else(|| stream.get("type"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let audio_in_mime = ["mp4a", "opus", "vorbis", "ac-3", "ec-3"]
            .iter()
            .any(|codec| mime.contains(codec));
        let url = stream.get("url").and_then(|v| v.as_str()).unwrap_or_default();
        let codec = stream
            .get("codec")
            .or_else(|| stream.get("encoding"))
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        (explicit_av || audio_in_mime)
            && !codec.starts_with("av01")
            && !mime.contains("av01")
            && !url.contains(".m3u8")
    });
    streams.sort_by_key(|stream| stream.get("width").and_then(|v| v.as_u64()).unwrap_or(0));
    streams.pop()
}

fn collect_stream_objects<'a>(value: &'a serde_json::Value, out: &mut Vec<serde_json::Value>) {
    match value {
        serde_json::Value::Object(map) => {
            let has_url = map
                .get("url")
                .and_then(|v| v.as_str())
                .is_some_and(|url| url.starts_with("http"));
            let mime = map
                .get("mimeType")
                .or_else(|| map.get("mime_type"))
                .or_else(|| map.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if has_url && mime.starts_with("video/") {
                out.push(serde_json::Value::Object(map.clone()));
            }
            for child in map.values() {
                collect_stream_objects(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for child in items {
                collect_stream_objects(child, out);
            }
        }
        _ => {}
    }
}

fn extract_video_key_recursive(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Object(map) => {
            for key_name in ["videoId", "video_id", "id"] {
                if let Some(id) = map.get(key_name).and_then(|v| v.as_str()) {
                    if id.len() == 11 {
                        return Some(id.to_string());
                    }
                }
            }
            if let Some(url) = map.get("url").and_then(|v| v.as_str()) {
                if let Some(id) = url.split("watch?v=").nth(1).and_then(|rest| rest.get(..11)) {
                    return Some(id.to_string());
                }
            }
            map.values().find_map(extract_video_key_recursive)
        }
        serde_json::Value::Array(items) => items.iter().find_map(extract_video_key_recursive),
        _ => None,
    }
}

fn url_encode(input: &str) -> String {
    let mut out = String::new();
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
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
            enable_iroh_quic: false,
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
            .cache_trailer(&format!("{TRAILER_CACHE_VERSION}:movie:693134"), &cached)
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

        let bad_import = client
            .post(format!("{base}/api/v1/import/redlight"))
            .json(&json!({"path": dir.join("missing.db")}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            bad_import.status(),
            StatusCode::FORBIDDEN,
            "Red Light import must be disabled by default"
        );

        let remote = client.get(format!("{base}/remote")).send().await.unwrap();
        assert_eq!(remote.status(), StatusCode::OK);
        assert!(remote.text().await.unwrap().contains("Velvet Remote"));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tmdb_and_stream_json_extractors_work() {
        let tmdb = json!({"results":[{"site":"YouTube","type":"Trailer","key":"abc123def45"}]});
        assert_eq!(
            extract_tmdb_youtube_key(&tmdb).as_deref(),
            Some("abc123def45")
        );
        let piped = json!({
            "title": "Trailer",
            "videoStreams": [
                {"url":"https://example.test/low.mp4","mimeType":"video/mp4","width":640,"height":360,"videoOnly":false},
                {"url":"https://example.test/high.mp4","mimeType":"video/mp4","width":1920,"height":1080,"videoOnly":false}
            ]
        });
        let parsed = parse_stream_response("abc123def45", &piped).unwrap();
        assert_eq!(
            parsed.stream_url.as_deref(),
            Some("https://example.test/high.mp4")
        );
        assert_eq!(parsed.width, Some(1920));
    }

    fn yt_format(id: &str, protocol: &str, vcodec: &str, acodec: &str, height: u64, manifest: Option<&str>, url: &str, ext: &str) -> serde_json::Value {
        let mut f = json!({
            "format_id": id, "protocol": protocol, "vcodec": vcodec, "acodec": acodec,
            "height": height, "width": height * 16 / 9, "url": url, "ext": ext,
        });
        if let Some(m) = manifest {
            f["manifest_url"] = json!(m);
        }
        f
    }

    #[test]
    fn yt_dlp_selection_prefers_hls_master_with_audio_and_rejects_video_only_av1() {
        let master = "https://manifest.googlevideo.com/api/manifest/hls_variant/expire/1795905855/id/x/file/index.m3u8";
        let info = json!({"title": "Trailer", "formats": [
            yt_format("233", "m3u8_native", "none", "mp4a.40.5", 0, Some(master), "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/233/index.m3u8", "mp4"),
            yt_format("270", "m3u8_native", "avc1.640028", "none", 1080, Some(master), "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/270/index.m3u8", "mp4"),
            yt_format("616", "m3u8_native", "vp09.00.40.08", "none", 1080, Some(master), "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/616/index.m3u8", "mp4"),
            yt_format("401", "https", "av01.0.12M.08", "none", 2160, None, "https://rr.googlevideo.com/videoplayback?itag=401", "mp4"),
            yt_format("18", "https", "avc1.42001E", "mp4a.40.2", 360, None, "https://rr.googlevideo.com/videoplayback?itag=18", "mp4"),
        ]});
        let pick = select_trailer_format(&info).unwrap();
        assert_eq!(pick.url, master);
        assert_eq!(pick.mime, "application/x-mpegURL");
        assert_eq!(pick.height, Some(1080));

        // Real YouTube yt-dlp shape: HLS audio renditions (233/234) omit `acodec`
        // and carry `audio_ext: "mp4"` + `resolution: "audio only"`.
        let real_yt = json!({"formats": [
            {
                "format_id": "234",
                "protocol": "m3u8_native",
                "vcodec": "none",
                "audio_ext": "mp4",
                "video_ext": "none",
                "resolution": "audio only",
                "manifest_url": master,
                "url": "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/234/index.m3u8"
            },
            yt_format("270", "m3u8_native", "avc1.640028", "none", 1080, Some(master), "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/270/index.m3u8", "mp4"),
        ]});
        let pick2 = select_trailer_format(&real_yt).unwrap();
        assert_eq!(pick2.url, master);
        assert_eq!(pick2.mime, "application/x-mpegURL");
    }

    #[test]
    fn yt_dlp_selection_falls_back_to_progressive_av_and_never_video_only() {
        // HLS present but video-only with no audio rendition: not acceptable.
        let master = "https://manifest.googlevideo.com/api/manifest/hls_variant/m.m3u8";
        let info = json!({"formats": [
            yt_format("616", "m3u8_native", "vp09.00.40.08", "none", 1080, Some(master), "https://x/616.m3u8", "mp4"),
            yt_format("401", "https", "av01.0.12M.08", "none", 2160, None, "https://rr.googlevideo.com/videoplayback?itag=401", "mp4"),
            yt_format("399", "https", "av01.0.08M.08", "mp4a.40.2", 1080, None, "https://rr.googlevideo.com/videoplayback?itag=399", "mp4"),
            yt_format("137", "https", "avc1.640028", "none", 1080, None, "https://rr.googlevideo.com/videoplayback?itag=137", "mp4"),
            yt_format("18", "https", "avc1.42001E", "mp4a.40.2", 360, None, "https://rr.googlevideo.com/videoplayback?itag=18", "mp4"),
        ]});
        let pick = select_trailer_format(&info).unwrap();
        assert!(pick.url.ends_with("itag=18"), "{pick:?}");
        assert_eq!(pick.mime, "video/mp4");

        // Muxed HLS variant: returned as HLS, never as MP4.
        let muxed = json!({"formats": [
            yt_format("96", "m3u8_native", "avc1.640028", "mp4a.40.2", 1080, None, "https://x/96/index.m3u8", "mp4"),
        ]});
        let pick = select_trailer_format(&muxed).unwrap();
        assert_eq!(pick.mime, "application/x-mpegURL");
        assert!(pick.url.contains(".m3u8"));

        // Only video-only / AV1 formats: nothing playable with audio.
        let none = json!({"formats": [
            yt_format("401", "https", "av01.0.12M.08", "none", 2160, None, "https://rr/401", "mp4"),
            yt_format("137", "https", "avc1.640028", "none", 1080, None, "https://rr/137", "mp4"),
        ]});
        assert!(select_trailer_format(&none).is_none());
    }

    #[test]
    fn piped_fallback_skips_video_only_and_hls_mislabelled_as_mp4() {
        let piped = json!({"videoStreams": [
            {"url":"https://example.test/av1.mp4","mimeType":"video/mp4","codec":"av01.0.08M.08","width":3840,"videoOnly":false},
            {"url":"https://example.test/vo.mp4","mimeType":"video/mp4","width":1920,"videoOnly":true},
            {"url":"https://example.test/x.m3u8","mimeType":"video/mp4","width":1920,"videoOnly":false},
            {"url":"https://example.test/ok.mp4","mimeType":"video/mp4","width":640,"videoOnly":false}
        ]});
        let parsed = parse_stream_response("abc123def45", &piped).unwrap();
        assert_eq!(parsed.stream_url.as_deref(), Some("https://example.test/ok.mp4"));
        let invidious = json!({
            "adaptiveFormats": [{"url":"https://example.test/adaptive.mp4","type":"video/mp4; codecs=\"avc1.640028\"","width":1920}],
            "formatStreams": [{"url":"https://example.test/muxed.mp4","type":"video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"","width":640}]
        });
        let parsed = parse_stream_response("abc123def45", &invidious).unwrap();
        assert_eq!(parsed.stream_url.as_deref(), Some("https://example.test/muxed.mp4"));
        assert_eq!(parsed.mime_type.as_deref(), Some("video/mp4"));
    }

    #[test]
    fn tmdb_trailer_keys_are_ordered_with_alternates() {
        let tmdb = json!({"results":[
            {"site":"YouTube","type":"Teaser","key":"teaser00001","official":true},
            {"site":"Vimeo","type":"Trailer","key":"vimeo"},
            {"site":"YouTube","type":"Trailer","key":"unofficial1","official":false},
            {"site":"YouTube","type":"Trailer","key":"NYFJqJGvUHE","official":true},
            {"site":"YouTube","type":"Featurette","key":"featurette1"},
            {"site":"YouTube","type":"Trailer","key":"NYFJqJGvUHE","official":true}
        ]});
        assert_eq!(
            extract_tmdb_youtube_keys(&tmdb),
            ["NYFJqJGvUHE", "unofficial1", "teaser00001", "featurette1"]
        );
        assert!(valid_youtube_key("NYFJqJGvUHE"));
        assert!(!valid_youtube_key("--exec=rm"));
    }

    #[test]
    fn trailer_cache_ttl_honours_expiry_age_and_failures() {
        let now = Utc::now();
        let expire_in = |secs: i64| (now.timestamp() + secs).to_string();
        let ok = |url: String| TrailerResponse {
            youtube_key: "k".into(),
            stream_url: Some(url),
            mime_type: Some("video/mp4".into()),
            width: None,
            height: None,
            title: None,
        };
        let fresh = now - chrono::Duration::minutes(5);
        assert!(trailer_cache_valid(&ok(format!("https://rr.googlevideo.com/videoplayback?expire={}&itag=18", expire_in(7200))), fresh, now));
        // Inside the 15-minute safety margin: expired.
        assert!(!trailer_cache_valid(&ok(format!("https://rr.googlevideo.com/videoplayback?expire={}", expire_in(600))), fresh, now));
        // Path-style expiry on HLS manifests.
        assert!(!trailer_cache_valid(&ok(format!("https://manifest.googlevideo.com/api/manifest/hls_variant/expire/{}/id/x", expire_in(300))), fresh, now));
        assert!(trailer_cache_valid(&ok(format!("https://manifest.googlevideo.com/api/manifest/hls_variant/expire/{}/id/x", expire_in(9000))), fresh, now));
        // Older than 3h regardless of expiry.
        let old = now - chrono::Duration::hours(4);
        assert!(!trailer_cache_valid(&ok(format!("https://rr.googlevideo.com/videoplayback?expire={}", expire_in(20000))), old, now));
        // Failures retry after 30 minutes.
        let failed = TrailerResponse { stream_url: None, ..ok(String::new()) };
        assert!(trailer_cache_valid(&failed, now - chrono::Duration::minutes(10), now));
        assert!(!trailer_cache_valid(&failed, now - chrono::Duration::minutes(31), now));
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
    async fn redlight_import_enabled_is_confined_to_import_dir() {
        let import_root = std::env::temp_dir().join(format!("velvet-import-root-{}", std::process::id()));
        std::fs::create_dir_all(&import_root).unwrap();
        let root = import_root.clone();
        let (base, _state, dir) = test_server_with(move |c| {
            c.enable_local_import = true;
            c.import_dir = root;
        })
        .await;
        let outside = dir.join("outside.db");
        std::fs::write(&outside, b"not sqlite").unwrap();
        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{base}/api/v1/import/redlight"))
            .json(&json!({"path": outside}))
            .send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert!(resp.text().await.unwrap().contains("must be inside"));

        #[cfg(unix)]
        {
            let link = import_root.join("escape.db");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(validate_import_path(&import_root, &link).is_err(), "symlink escape must be rejected");
        }
        assert!(validate_import_path(&import_root, &import_root).is_err(), "directories are rejected");
        let _ = std::fs::remove_dir_all(import_root);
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
