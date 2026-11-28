use std::path::Component as PathComponent;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Path as AxumPath, Query, State, WebSocketUpgrade as WsUpgrade};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use velvet_artwork::{ArtworkVariant, artwork_cache_path, ensure_valid_hash_filename};
use velvet_db::ImportStats;
use velvet_plugins::ResolvedPlayback;
use velvet_proto::{
    DeviceProfile, MediaItem, MediaKind, RemoteEvent, StreamCandidate, StreamResolveRequest,
    TrailerResponse, WatchProgress,
};

use crate::{BrainState, kind_from_str};

pub fn create_router(state: Arc<BrainState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/pairing", get(pairing))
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
        .route("/api/v1/artwork/{variant}/{filename}", get(artwork))
        .route("/api/v1/import/redlight", post(import_redlight))
        .route("/ws/remote", get(remote_ws))
        .route("/remote", get(remote_index))
        .route("/remote/{*path}", get(remote_static))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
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

async fn pairing(State(state): State<Arc<BrainState>>) -> impl IntoResponse {
    Json(state.pairing_info())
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
        let plugin_results = state.materialize_catalog_items(plugin_results).await;
        let _ = state.db.upsert_catalog_items(&plugin_results).await;
        return Ok(Json(plugin_results));
    }
    state
        .ensure_warm_catalog()
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    state
        .db
        .search_catalog(&params.q, kind, 32)
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
}

async fn media_detail(
    State(state): State<Arc<BrainState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<MediaItem>, (StatusCode, Json<serde_json::Value>)> {
    state
        .ensure_warm_catalog()
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?;
    let mut item = match state
        .db
        .get_catalog_item(&id)
        .await
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))?
    {
        Some(item) => item,
        None => fetch_plugin_detail(&state, &id)
            .await
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, format!("media {id} not found")))?,
    };
    if let Ok(Some(progress)) = state.db.watch_progress(&item.id, None, None).await {
        item.progress = Some(progress);
    }
    Ok(Json(item))
}

async fn fetch_plugin_detail(state: &Arc<BrainState>, media_id: &str) -> Option<MediaItem> {
    let (kind, external_id) = media_id.split_once(':')?;
    let detail_kind = match kind {
        "movie" => "movie",
        "series" | "anime" => "tv",
        _ => return None,
    };
    if external_id.trim().is_empty() {
        return None;
    }
    let feed = format!("details:{detail_kind}:{external_id}");
    let mut items = state.plugins.fetch_feed(&feed, 1).await.ok()?;
    let item = items.drain(..).next()?;
    let mut items = state.materialize_catalog_items(vec![item]).await;
    let item = items.pop()?;
    let _ = state.db.upsert_catalog_item(&item).await;
    Some(item)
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
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| api_error(StatusCode::NOT_FOUND, "artwork not found"))?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/webp")
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .body(Body::from(bytes))
        .map_err(|err| api_error(StatusCode::INTERNAL_SERVER_ERROR, err))
}

#[derive(Debug, Deserialize)]
struct RedLightImportRequest {
    path: String,
}

async fn import_redlight(
    State(state): State<Arc<BrainState>>,
    Json(request): Json<RedLightImportRequest>,
) -> Result<Json<ImportStats>, (StatusCode, Json<serde_json::Value>)> {
    state
        .db
        .import_redlight_watched_db(std::path::Path::new(&request.path))
        .await
        .map(Json)
        .map_err(|err| api_error(StatusCode::BAD_REQUEST, err))
}

async fn remote_ws(State(state): State<Arc<BrainState>>, ws: WsUpgrade) -> impl IntoResponse {
    ws.on_upgrade(move |socket| remote_socket(socket, state))
}

async fn remote_socket(socket: WebSocket, state: Arc<BrainState>) {
    let (connection_id, mut outgoing) = state.hub.connect();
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
    let file = state.config.web_remote_dir.join(&safe);
    match tokio::fs::read(&file).await {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type_for(&file))
            .body(Body::from(bytes))
            .unwrap_or_else(|_| remote_fallback("The web remote asset could not be served.")),
        Err(_) => remote_fallback(
            "The web remote files are not installed. Build or copy web-remote/ next to the brain to enable the zero-install remote.",
        ),
    }
}

fn remote_fallback(message: &str) -> Response {
    Html(format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Velvet Remote</title><style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#06050C;color:#EBE9F5;font:16px system-ui}}main{{max-width:34rem;padding:2rem;border:1px solid #43414C;border-radius:1.25rem;background:#100E17}}h1{{color:#8B7CFF}}p{{color:#9E9DA7;line-height:1.5}}</style></head><body><main><h1>Velvet Remote</h1><p>{message}</p></main></body></html>"#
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
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

async fn resolve_trailer(
    state: &Arc<BrainState>,
    kind: &str,
    tmdb_id: u64,
) -> Result<TrailerResponse> {
    let cache_key = format!("{kind}:{tmdb_id}");
    if let Some(cached) = state.db.cached_trailer(&cache_key).await? {
        return Ok(cached);
    }
    let youtube_key = if let Some(key) = fetch_tmdb_youtube_key(state, kind, tmdb_id)
        .await
        .ok()
        .flatten()
    {
        key
    } else {
        search_youtube_key(state, kind, tmdb_id)
            .await?
            .ok_or_else(|| anyhow!("no trailer found for {kind} TMDb id {tmdb_id}"))?
    };
    let mut response =
        resolve_youtube_stream(state, &youtube_key)
            .await
            .unwrap_or(TrailerResponse {
                youtube_key: youtube_key.clone(),
                stream_url: None,
                mime_type: None,
                width: None,
                height: None,
                title: None,
            });
    response.youtube_key = youtube_key;
    state.db.cache_trailer(&cache_key, &response).await?;
    Ok(response)
}

async fn fetch_tmdb_youtube_key(
    state: &Arc<BrainState>,
    kind: &str,
    tmdb_id: u64,
) -> Result<Option<String>> {
    let Some(api_key) = state.secrets.tmdb_api_key.as_deref() else {
        return Ok(None);
    };
    let tmdb_kind = if kind == "movie" { "movie" } else { "tv" };
    let url =
        format!("https://api.themoviedb.org/3/{tmdb_kind}/{tmdb_id}/videos?api_key={api_key}");
    let value: serde_json::Value = state
        .http
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(extract_tmdb_youtube_key(&value))
}

fn extract_tmdb_youtube_key(value: &serde_json::Value) -> Option<String> {
    let results = value.get("results")?.as_array()?;
    let mut fallback = None;
    for video in results {
        if video.get("site").and_then(|v| v.as_str()) != Some("YouTube") {
            continue;
        }
        let key = video
            .get("key")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if key.is_empty() {
            continue;
        }
        if video.get("type").and_then(|v| v.as_str()) == Some("Trailer") {
            return Some(key.to_string());
        }
        fallback.get_or_insert_with(|| key.to_string());
    }
    fallback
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

async fn resolve_youtube_stream(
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
    resolve_with_yt_dlp(youtube_key).await
}

async fn resolve_with_yt_dlp(youtube_key: &str) -> Result<TrailerResponse> {
    let watch_url = format!("https://www.youtube.com/watch?v={youtube_key}");
    let command = tokio::process::Command::new("yt-dlp")
        .args(["-g", &watch_url])
        .output();
    let output = tokio::time::timeout(Duration::from_secs(8), command)
        .await
        .map_err(|_| anyhow!("yt-dlp timed out"))?
        .map_err(|err| anyhow!("yt-dlp unavailable: {err}"))?;
    if !output.status.success() {
        return Err(anyhow!("yt-dlp failed for {youtube_key}"));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stream_url = stdout
        .lines()
        .find(|line| line.starts_with("http"))
        .map(str::to_string);
    Ok(TrailerResponse {
        youtube_key: youtube_key.into(),
        stream_url,
        mime_type: Some("video/mp4".into()),
        width: None,
        height: None,
        title: None,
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
            .map(str::to_string),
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

fn find_stream_object(value: &serde_json::Value) -> Option<serde_json::Value> {
    let mut streams = Vec::new();
    collect_stream_objects(value, &mut streams);
    streams.sort_by_key(|stream| {
        let width = stream.get("width").and_then(|v| v.as_u64()).unwrap_or(0);
        let progressive = stream
            .get("videoOnly")
            .and_then(|v| v.as_bool())
            .map(|video_only| !video_only)
            .unwrap_or(true);
        (progressive, width)
    });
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
    axum::serve(listener, create_router(state))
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
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "velvet-brain-http-test-{}-{nanos}",
            std::process::id()
        ));
        let config = BrainConfig {
            bind_addr: "127.0.0.1:0".into(),
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            enable_iroh_quic: false,
            ..Default::default()
        };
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
            "image/webp"
        );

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
            .cache_trailer("movie:693134", &cached)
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
        assert_eq!(bad_import.status(), StatusCode::BAD_REQUEST);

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
}
