//! Watch Here HTTP surface.
//!
//! * **Media** (`GET`/`HEAD`, mounted outside the bearer layer): playlists, init and
//!   media segments, the ranged original (`/file`) and WebVTT subtitles. Each needs the
//!   session capability (path-scoped cookie or `c=`); `/file` also takes an external-player
//!   ticket. Unknown sessions and wrong capabilities look the same: `404`.
//! * **Control** (`POST`, bearer): lease cookie, claim, release/undo, hand-off tickets,
//!   the night mix, resume and ending a session. Only the principal that created the
//!   session may drive it; a ticket never reaches these. Every reply (session info carries
//!   the capability) is `Cache-Control: private, no-store` and `Referrer-Policy: no-referrer`.
//! * **Loopback** (`127.0.0.1` only): the relay `ffmpeg` reads its input from.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Weak};

use axum::Router;
use axum::extract::{ConnectInfo, Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json};
use serde_json::json;
use velvet_proto::{ExternalSubtitle, HandoffTicket, WatchClaimRequest, WatchLeaseState, WatchReleaseRequest, WatchSession, WatchSubtitle};

use super::lanes::{Lane, PlaylistKind};
use super::proxy;
use super::{MediaAccess, Session, WatchError, WatchService, hls, read_scratch};
#[cfg(test)]
use super::regular_file;
use crate::{BrainState, ClientAccess};

/// Path-scoped session cookie.
pub const COOKIE: &str = "velvet_watch";

/// Media routes: no bearer, capability only.
pub(crate) fn media_routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/watch/{sid}/index.m3u8", get(index_playlist))
        .route("/api/v1/watch/{sid}/master.m3u8", get(master_playlist))
        .route("/api/v1/watch/{sid}/init.mp4", get(vod_init))
        .route("/api/v1/watch/{sid}/seg/{file}", get(vod_segment))
        .route("/api/v1/watch/{sid}/ev/{generation}/{file}", get(event_segment))
        .route("/api/v1/watch/{sid}/file", get(original_file).head(original_file))
        .route("/api/v1/watch/{sid}/subs/{file}", get(subtitle_file))
        .layer(axum::middleware::map_response(media_headers))
}

/// Control routes: inside the bearer layer.
pub(crate) fn control_routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/watch/{sid}", get(session_info))
        .route("/api/v1/watch/{sid}/lease", post(lease_cookie))
        .route("/api/v1/watch/{sid}/claim", post(claim))
        .route("/api/v1/watch/{sid}/release", post(release))
        .route("/api/v1/watch/{sid}/handoff", post(handoff))
        .route("/api/v1/watch/{sid}/handoff/revoke", post(handoff_revoke))
        .route("/api/v1/watch/{sid}/audio", post(audio))
        .route("/api/v1/watch/{sid}/resume", post(resume))
        .route("/api/v1/watch/{sid}/end", post(end))
        .layer(axum::middleware::map_response(capability_headers))
}

/// Replies that carry (or act on) a capability: never cached anywhere, and no Referer
/// leaves the page that holds them.
pub(crate) async fn capability_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

/// Every media reply, errors included: private, never cached, no Referer onward.
async fn media_headers(mut response: Response) -> Response {
    proxy::private_headers(response.headers_mut());
    response
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))).into_response()
}

fn error_reply(err: WatchError) -> Response {
    match err {
        WatchError::NotFound => not_found(),
        WatchError::InvalidAudioIndex => (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid audio_index"}))).into_response(),
        WatchError::AudioSwitchUnavailable => (
            StatusCode::CONFLICT,
            Json(json!({"error": "audio switching is unavailable for this session"})),
        ).into_response(),
        WatchError::Busy => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "2")],
            Json(json!({"error": "busy"})),
        )
            .into_response(),
        WatchError::Timeout => (StatusCode::GATEWAY_TIMEOUT, Json(json!({"error": "timeout"}))).into_response(),
        WatchError::Failed => (StatusCode::BAD_GATEWAY, Json(json!({"error": "unavailable"}))).into_response(),
    }
}

/// The capability presented on a media request: `c=` in the query, else the cookie.
fn presented(headers: &HeaderMap, query: Option<&str>) -> Option<String> {
    if let Some(c) = query
        .into_iter()
        .flat_map(|q| q.split('&'))
        .find_map(|pair| pair.strip_prefix("c="))
        .filter(|c| !c.is_empty())
    {
        return Some(c.to_string());
    }
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| kv.trim().strip_prefix(COOKIE)?.strip_prefix('='))
        .map(str::to_string)
        .filter(|c| !c.is_empty())
}

/// Resolve a session and pin its media revision for this request.
#[allow(clippy::result_large_err)]
fn media_session(state: &BrainState, sid: &str, headers: &HeaderMap, query: Option<&str>, ticket_ok: bool) -> Result<(Arc<Session>, u32), Response> {
    let session = state.watch.session(sid).ok_or_else(not_found)?;
    let access = session.access(presented(headers, query).as_deref());
    if access != MediaAccess::Session && !(ticket_ok && access == MediaAccess::Ticket) {
        return Err(not_found());
    }
    let revision = session.revision();
    let requested = query
        .into_iter()
        .flat_map(|q| q.split('&'))
        .find_map(|pair| pair.strip_prefix("v="));
    if requested.is_some_and(|value| value.parse::<u32>() != Ok(revision)) {
        return Err(not_found());
    }
    Ok((session, revision))
}

fn playlist_reply(body: String) -> Response {
    (StatusCode::OK, [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")], body).into_response()
}

async fn index_playlist(State(state): State<Arc<BrainState>>, Path(sid): Path<String>, RawQuery(query): RawQuery, headers: HeaderMap) -> Response {
    let (session, revision) = match media_session(&state, &sid, &headers, query.as_deref(), false) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    // Playlist polling never renews the idle clock (only media bytes do).
    session.touch_seen();
    let q = session.media_query_for(revision);
    match session.lane() {
        Lane::Remux { playlist: PlaylistKind::Vod, .. } => match session.segments() {
            Some(segments) => playlist_reply(hls::vod_playlist(segments, &q)),
            None => not_found(),
        },
        // A parked session (idle teardown) answers its last snapshot: polling a paused
        // player never wakes ffmpeg. Resuming goes through `POST …/resume`.
        Lane::Remux { playlist: PlaylistKind::Event, .. } => match state.watch.event_playlist_at_revision(&session, revision).await {
            Ok((generation, raw)) if revision == session.revision() => playlist_reply(hls::rewrite_event_playlist(&raw, generation, &q)),
            Ok(_) => not_found(),
            Err(err) => error_reply(err),
        },
        _ => not_found(),
    }
}

async fn master_playlist(State(state): State<Arc<BrainState>>, Path(sid): Path<String>, RawQuery(query): RawQuery, headers: HeaderMap) -> Response {
    let (session, revision) = match media_session(&state, &sid, &headers, query.as_deref(), false) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    if !matches!(session.lane(), Lane::Remux { .. }) {
        return not_found();
    }
    session.touch_seen();
    let subs: Vec<(u32, String, Option<String>)> = {
        let slot = session.subtitles.lock().unwrap();
        let q = session.media_query_for(revision);
        session
            .subtitle_tracks(slot.as_deref().unwrap_or_default(), &q)
            .into_iter()
            .map(|s| (s.id, s.label, s.lang))
            .collect()
    };
    let q = session.media_query_for(revision);
    let plan = session.plan();
    if revision != session.revision() {
        return not_found();
    }
    playlist_reply(hls::master_playlist("index.m3u8", plan.mime.as_deref(), &subs, &q))
}

/// Serve one finished scratch file (an anchored read that never follows a link). Media
/// bytes renew the idle clock.
async fn serve_scratch(session: &Session, path: std::path::PathBuf, content_type: &'static str, revision: u32) -> Response {
    let Ok(body) = read_scratch(path).await else {
        return not_found();
    };
    if revision != session.revision() {
        return not_found();
    }
    session.touch_media(body.len() as u64);
    (StatusCode::OK, [(header::CONTENT_TYPE, content_type)], body).into_response()
}

/// `{n}.m4s` → `n`; nothing else parses.
fn segment_number(file: &str) -> Option<usize> {
    let n = file.strip_suffix(".m4s")?;
    (!n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.parse().ok())?
}

async fn vod_init(State(state): State<Arc<BrainState>>, Path(sid): Path<String>, RawQuery(query): RawQuery, headers: HeaderMap) -> Response {
    let (session, revision) = match media_session(&state, &sid, &headers, query.as_deref(), false) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    match state.watch.vod_file_at_revision(&session, None, revision).await {
        Ok(path) => serve_scratch(&session, path, "video/mp4", revision).await,
        Err(err) => error_reply(err),
    }
}

async fn vod_segment(State(state): State<Arc<BrainState>>, Path((sid, file)): Path<(String, String)>, RawQuery(query): RawQuery, headers: HeaderMap) -> Response {
    let Some(n) = segment_number(&file) else {
        return not_found();
    };
    let (session, revision) = match media_session(&state, &sid, &headers, query.as_deref(), false) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    match state.watch.vod_file_at_revision(&session, Some(n), revision).await {
        Ok(path) => serve_scratch(&session, path, "video/iso.segment", revision).await,
        Err(err) => error_reply(err),
    }
}

async fn event_segment(
    State(state): State<Arc<BrainState>>,
    Path((sid, generation, file)): Path<(String, String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(generation) = generation.parse::<u32>().ok().filter(|_| generation.bytes().all(|b| b.is_ascii_digit())) else {
        return not_found();
    };
    let segment = if file == "init.mp4" {
        None
    } else {
        match segment_number(&file).and_then(|n| u32::try_from(n).ok()) {
            Some(n) => Some(n),
            None => return not_found(),
        }
    };
    let (session, revision) = match media_session(&state, &sid, &headers, query.as_deref(), false) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    match state.watch.event_file(&session, generation, segment).await {
        Ok(path) => {
            let kind = if segment.is_some() { "video/iso.segment" } else { "video/mp4" };
            serve_scratch(&session, path, kind, revision).await
        }
        Err(err) => error_reply(err),
    }
}

/// The original bytes, ranged (Direct lane, and external players with a ticket).
async fn original_file(
    State(state): State<Arc<BrainState>>,
    method: Method,
    Path(sid): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let (session, _) = match media_session(&state, &sid, &headers, query.as_deref(), true) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    let range = match proxy::parse_range(headers.get(header::RANGE).and_then(|v| v.to_str().ok())) {
        Ok(range) => range,
        Err(proxy::Unsatisfiable) => return proxy::unsatisfiable(session.source.size_bytes),
    };
    let content_type = session.source.content_type();
    let head = method == Method::HEAD;
    if head {
        session.touch_seen();
    }
    let tracker = session.clone();
    proxy::relay(state.watch.relay_ctx(), &session.source, range, head, content_type, move |n| tracker.touch_media(n)).await
}

async fn subtitle_file(
    State(state): State<Arc<BrainState>>,
    Path((sid, file)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let (session, revision) = match media_session(&state, &sid, &headers, query.as_deref(), false) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    let (id, playlist) = if let Some(id) = file.strip_suffix(".vtt") {
        (id, false)
    } else if let Some(id) = file.strip_suffix(".m3u8") {
        (id, true)
    } else {
        return not_found();
    };
    let Some(id) = id.parse::<u32>().ok().filter(|_| id.len() <= 3 && id.bytes().all(|b| b.is_ascii_digit())) else {
        return not_found();
    };
    session.touch_seen();
    if playlist {
        let duration = session.meta.duration_secs.unwrap_or(4.0 * 3600.0);
        return playlist_reply(hls::vtt_playlist(id, duration, &session.media_query_for(revision)));
    }
    match session.subtitle_vtt(&state, id).await {
        Some(vtt) if revision == session.revision() => (StatusCode::OK, [(header::CONTENT_TYPE, "text/vtt; charset=utf-8")], vtt).into_response(),
        _ => not_found(),
    }
}

// ---------------------------------------------------------------- control

/// The control caller: same principal as the session's creator.
#[allow(clippy::result_large_err)]
fn control_session(state: &BrainState, sid: &str, principal: &crate::playhead::Principal) -> Result<Arc<Session>, Response> {
    let session = state.watch.session(sid).ok_or_else(not_found)?;
    if session.owner_principal != principal.id {
        return Err(not_found());
    }
    Ok(session)
}

fn caller(
    state: &BrainState,
    access: Option<&Extension<ClientAccess>>,
    connect: Option<&Extension<ConnectInfo<SocketAddr>>>,
    headers: &HeaderMap,
) -> crate::playhead::Principal {
    let peer: Option<IpAddr> = connect.map(|Extension(ConnectInfo(addr))| addr.ip());
    crate::playhead::principal(state, access.map(|Extension(a)| a), headers, peer)
}

async fn session_info(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(sid): Path<String>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    match control_session(&state, &sid, &principal) {
        Ok(session) => {
            // Subtitles are looked up once, on the first ask (never on the catch path).
            session.ensure_subtitles(&state).await;
            Json(full_wire(&session).await).into_response()
        }
        Err(reply) => reply,
    }
}

/// The wire session with whatever subtitle list it already has.
pub(crate) async fn full_wire(session: &Arc<Session>) -> WatchSession {
    let slot = session.subtitles.lock().unwrap();
    let (mut wire, revision) = session.wire_with_revision();
    wire.subtitles = session.subtitle_tracks(slot.as_deref().unwrap_or_default(), &session.media_query_for(revision));
    wire
}

/// Mint the path-scoped `HttpOnly; SameSite=Strict` cookie for this session's media.
async fn lease_cookie(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(sid): Path<String>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    let session = match control_session(&state, &sid, &principal) {
        Ok(session) => session,
        Err(reply) => return reply,
    };
    let secure = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("https"))
        || headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("https://"));
    let cookie = format!(
        "{COOKIE}={}; Path=/api/v1/watch/{}/; HttpOnly; SameSite=Strict; Max-Age={}{}",
        session.capability(),
        session.sid,
        super::SESSION_TTL.as_secs(),
        if secure { "; Secure" } else { "" }
    );
    let mut response = StatusCode::NO_CONTENT.into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

/// The phone's first frame is up: it takes the playhead (the TV pauses on the broadcast).
async fn claim(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(sid): Path<String>,
    body: Option<Json<WatchClaimRequest>>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    let session = match control_session(&state, &sid, &principal) {
        Ok(session) => session,
        Err(reply) => return reply,
    };
    let position = body
        .and_then(|Json(b)| b.position_secs)
        .filter(|p| p.is_finite() && *p >= 0.0)
        .unwrap_or(session.start_secs());
    match crate::playhead::claim_for_session(&state, &session, &principal, position).await {
        Ok(lease) => Json(lease).into_response(),
        Err(reply) => *reply,
    }
}

async fn release(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(sid): Path<String>,
    body: Option<Json<WatchReleaseRequest>>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    let session = match control_session(&state, &sid, &principal) {
        Ok(session) => session,
        Err(reply) => return reply,
    };
    let request = body.map(|Json(b)| b).unwrap_or_default();
    let lease: Option<WatchLeaseState> = if request.undo {
        match crate::playhead::undo_catch(&state, &session).await {
            Ok(lease) => lease,
            Err(err) => return err.into_response(),
        }
    } else {
        None
    };
    state.watch.end_session(&session.sid).await;
    Json(json!({"ok": true, "lease": lease})).into_response()
}

const PLAYERS: [&str; 3] = [
    "infuse://x-callback-url/play?url={url}",
    "vlc-x-callback://x-callback-url/stream?url={url}",
    "iina://weblink?url={url}",
];

/// A revocable ranged ticket for Infuse / VLC / IINA / an Android chooser. The ticket
/// opens `/file` only and carries no control or receipt access.
async fn handoff(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(sid): Path<String>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    let session = match control_session(&state, &sid, &principal) {
        Ok(session) => session,
        Err(reply) => return reply,
    };
    let ticket = session.mint_ticket();
    Json(HandoffTicket {
        url: format!("/api/v1/watch/{}/file?c={ticket}", session.sid),
        expires_in: super::TICKET_TTL.as_secs(),
        players: PLAYERS.iter().map(|p| (*p).to_string()).collect(),
    })
    .into_response()
}

async fn handoff_revoke(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(sid): Path<String>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    match control_session(&state, &sid, &principal) {
        Ok(session) => {
            session.revoke_tickets();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(reply) => reply,
    }
}

#[derive(serde::Deserialize)]
struct AudioRequest {
    #[serde(default)]
    night: Option<bool>,
    #[serde(default)]
    audio_index: Option<usize>,
    /// The viewer's place (seconds into the title): an event session restarts there.
    #[serde(default)]
    position_secs: Option<f64>,
}

#[derive(serde::Deserialize, Default)]
struct ResumeRequest {
    #[serde(default)]
    position_secs: Option<f64>,
}

async fn audio(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(sid): Path<String>,
    Json(request): Json<AudioRequest>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    let session = match control_session(&state, &sid, &principal) {
        Ok(session) => session,
        Err(reply) => return reply,
    };
    match state.watch.set_audio(&session, request.night, request.audio_index, request.position_secs).await {
        Ok(_) => Json(full_wire(&session).await).into_response(),
        Err(err) => error_reply(err),
    }
}

/// The viewer is playing again: an event session parked by idle teardown (or one the
/// viewer moved far within) restarts at `position_secs`. The reply's `url` carries a new
/// revision and `offset_secs` maps the fresh playlist's zero to that title time.
async fn resume(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(sid): Path<String>,
    body: Option<Json<ResumeRequest>>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    let session = match control_session(&state, &sid, &principal) {
        Ok(session) => session,
        Err(reply) => return reply,
    };
    let request = body.map(|Json(b)| b).unwrap_or_default();
    session.touch_seen();
    state.watch.reposition(&session, request.position_secs).await;
    Json(full_wire(&session).await).into_response()
}

async fn end(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(sid): Path<String>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    match control_session(&state, &sid, &principal) {
        Ok(session) => {
            state.watch.end_session(&session.sid).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(reply) => reply,
    }
}

// ---------------------------------------------------------------- loopback

/// The loopback relay `ffmpeg` reads from: `/src/{sid}?k=<token>`, ranged.
pub(crate) fn loopback_router(service: Weak<WatchService>) -> Router {
    Router::new().route(
        "/src/{sid}",
        get(move |Path(sid): Path<String>, RawQuery(query): RawQuery, headers: HeaderMap| {
            let service = service.clone();
            async move {
                let Some(service) = service.upgrade() else {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                };
                let token = query
                    .as_deref()
                    .into_iter()
                    .flat_map(|q| q.split('&'))
                    .find_map(|kv| kv.strip_prefix("k="))
                    .unwrap_or_default();
                let Some(session) = service.loopback_session(&sid, token) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                let range = match proxy::parse_range(headers.get(header::RANGE).and_then(|v| v.to_str().ok())) {
                    Ok(range) => range,
                    Err(proxy::Unsatisfiable) => return proxy::unsatisfiable(session.source.size_bytes),
                };
                // ffmpeg's reads are not viewer consumption: no idle renewal here.
                proxy::relay(service.relay_ctx(), &session.source, range, false, "application/octet-stream", |_| {}).await
            }
        }),
    )
}

/// Subtitle bookkeeping on a session.
impl Session {
    /// `?c=<cap>&v=<rev>` for every URI the brain writes for this session.
    pub fn media_query(&self) -> String {
        self.media_query_for(self.revision())
    }

    pub(super) fn media_query_for(&self, revision: u32) -> String {
        format!("?c={}&v={revision}", self.capability())
    }

    /// Look up subtitles for the session's title once (OpenSubtitles + addons), leasing
    /// Cue-Clock retiming against the session's own server-owned source.
    pub(crate) async fn ensure_subtitles(&self, state: &Arc<BrainState>) {
        if self.subtitles.lock().unwrap().is_some() {
            return;
        }
        let _gate = self.subtitles_gate.lock().await;
        if self.subtitles.lock().unwrap().is_some() {
            return;
        }
        let preferred = self.meta.preferred_subtitle_lang.as_deref();
        let (mut found, preferred_tracks) = tokio::join!(
            crate::playhead::session_subtitles(state, self),
            preferred_session_subtitles(state, self),
        );
        found.extend(preferred_tracks);
        sort_subtitles(&mut found, preferred);
        *self.subtitles.lock().unwrap() = Some(found);
    }

    fn subtitle_tracks(&self, subtitles: &[ExternalSubtitle], q: &str) -> Vec<WatchSubtitle> {
        subtitles
            .iter()
            .enumerate()
            .take(24)
            .map(|(i, s)| WatchSubtitle {
                id: i as u32,
                label: s.label.clone(),
                lang: Some(s.language.clone()).filter(|l| !l.is_empty()),
                vtt_url: format!("/api/v1/watch/{}/subs/{i}.vtt{q}", self.sid),
                playlist_url: format!("/api/v1/watch/{}/subs/{i}.m3u8{q}", self.sid),
                forced: s.forced,
            })
            .collect()
    }

    /// Subtitle `id` as WebVTT on this session's timeline.
    pub(crate) async fn subtitle_vtt(&self, state: &Arc<BrainState>, id: u32) -> Option<String> {
        let (subtitle, siblings) = {
            let slot = self.subtitles.lock().unwrap();
            let list = slot.as_deref()?;
            let picked = list.get(id as usize)?.clone();
            let sibs: Vec<ExternalSubtitle> = list
                .iter()
                .enumerate()
                .filter(|(i, s)| {
                    *i != id as usize
                        && crate::subtitles::normalize_lang_code(&s.language)
                            == crate::subtitles::normalize_lang_code(&picked.language)
                })
                .map(|(_, s)| s.clone())
                .collect();
            (picked, sibs)
        };
        let filename = subtitle.url.rsplit('/').next()?.split('?').next()?.to_string();
        let (mut mime, mut bytes) = state.subtitles.fetch_file(&filename).await.ok()??;
        // For non-forced tracks, automatically merge a verified same-language Forced companion in
        // the published time base BEFORE Cue-Clock so both tracks share one timing model and Phone
        // mounts a single WebVTT track with zero double rows.
        if !subtitle.forced {
            let extra: Vec<crate::subtitles::CompanionCandidate> = siblings
                .iter()
                .filter_map(|s| {
                    let key = s.url.rsplit('/').next()?.split('?').next()?.to_string();
                    let lbl = s.label.to_ascii_lowercase();
                    let label_forced = lbl.contains("forced") || lbl.contains("foreign parts");
                    Some(crate::subtitles::CompanionCandidate {
                        file_key: key,
                        provider_forced: s.forced,
                        label_forced,
                        hash_match: s.hash_match,
                    })
                })
                .collect();
            if let Some((merged_mime, merged_bytes)) = state
                .subtitles
                .merge_with_forced_companion(&filename, &mime, &bytes, &extra, subtitle.hash_match)
                .await
            {
                mime = merged_mime;
                bytes = merged_bytes;
            }
        }
        let bytes = match subtitle.sync_id.as_deref() {
            Some(lease) => {
                state
                    .subsync
                    .serve(state.preflight.prober(), lease, &filename, self.sync_peer(), &mime, bytes)
                    .await
                    .body
            }
            None => bytes,
        };
        let vtt = hls::to_webvtt(&bytes, &mime)?;
        let offset_ms = (self.offset_secs() * 1000.0).round() as i64;
        if offset_ms > 0 {
            let cues = crate::subtitle_merge::parse_webvtt(&vtt);
            Some(crate::subtitle_merge::format_webvtt(&cues, offset_ms))
        } else {
            Some(vtt)
        }
    }
}

/// Search the TV's language separately so provider result limits preserve the English fallback.
async fn preferred_session_subtitles(state: &Arc<BrainState>, session: &Session) -> Vec<ExternalSubtitle> {
    let meta = &session.meta;
    let Some(lang) = meta.preferred_subtitle_lang.as_deref().filter(|lang| *lang != "en") else {
        return Vec::new();
    };
    let (imdb_id, tmdb_id) = state.imdb_and_tmdb_for_media(&meta.media_id).await;
    if imdb_id.is_none() && tmdb_id.is_none() {
        return Vec::new();
    }
    let kind = if meta.media_id.starts_with("movie:") {
        velvet_proto::MediaKind::Movie
    } else if meta.media_id.starts_with("anime:") || velvet_db::is_native_media_id(&meta.media_id) {
        velvet_proto::MediaKind::Anime
    } else {
        velvet_proto::MediaKind::Series
    };
    let request = velvet_proto::SubtitleSearchRequest {
        kind,
        imdb_id,
        tmdb_id,
        season: meta.season,
        episode: meta.episode,
        languages: vec![lang.into()],
        filename: session.source.filename.clone(),
        info_hash: session.source.info_hash.clone(),
        file_idx: None,
    };
    let peer = session.sync_peer();
    let Ok(mut response) = state.search_subtitles_for_peer(request.clone(), peer).await else {
        return Vec::new();
    };
    if let (Some(hash), Some(key)) = (session.source.info_hash.as_deref(), session.source.file_key)
        && session.source.demuxer() == "matroska"
    {
        state.subsync.remember_stream(
            &crate::preflight::normalize_hash(hash),
            key,
            peer,
            session.source_url(),
            session.source_headers(),
        );
        state.lease_subtitle_sync(&request, &mut response.subtitles, peer).await;
    }
    response.subtitles
}

fn sort_subtitles(subtitles: &mut [ExternalSubtitle], preferred: Option<&str>) {
    subtitles.sort_by_key(|sub| {
        let lang = crate::subtitles::normalize_lang_code(&sub.language);
        match lang.as_deref() {
            Some(lang) if !sub.forced && Some(lang) == preferred => 0,
            Some("en") if !sub.forced => 1,
            _ => 2,
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_comes_from_query_then_cookie() {
        let mut headers = HeaderMap::new();
        assert_eq!(presented(&headers, Some("v=1&c=abc")), Some("abc".into()));
        headers.insert(header::COOKIE, HeaderValue::from_static("theme=dark; velvet_watch=zzz"));
        assert_eq!(presented(&headers, None), Some("zzz".into()));
        assert_eq!(presented(&headers, Some("c=q")), Some("q".into()));
        headers.insert(header::COOKIE, HeaderValue::from_static("velvet_watchx=nope"));
        assert_eq!(presented(&headers, Some("c=")), None);
    }

    #[test]
    fn only_numeric_segment_names_parse() {
        assert_eq!(segment_number("12.m4s"), Some(12));
        for bad in ["../1.m4s", "1.m4s.tmp", ".m4s", "a.m4s", "1/2.m4s", "-1.m4s", "9999999999.m4s", "1.mp4"] {
            assert_eq!(segment_number(bad), None, "{bad}");
        }
        assert!(!regular_file(std::path::Path::new("/definitely/not/here")));
    }

    #[test]
    fn subtitle_order_is_stable_with_tv_preference_and_english_fallback() {
        let sub = |lang: &str, label: &str, forced| ExternalSubtitle {
            id: label.into(),
            provider: "Fixture".into(),
            language: lang.into(),
            language_name: String::new(),
            label: label.into(),
            format: "srt".into(),
            mime_type: "application/x-subrip".into(),
            url: format!("/api/v1/subtitles/file/{label}.srt"),
            hearing_impaired: false,
            forced,
            hash_match: false,
            sync_id: None,
        };
        let source = vec![
            sub("ita", "Italian forced", true),
            sub("eng", "English", false),
            sub("fr", "French", false),
            sub("it-IT", "Italian first", false),
            sub("ita", "Italian second", false),
            sub("en", "English forced", true),
        ];
        let mut preferred = source.clone();
        sort_subtitles(&mut preferred, Some("it"));
        let labels = preferred.iter().map(|s| s.label.as_str()).collect::<Vec<_>>();
        assert_eq!(labels, ["Italian first", "Italian second", "English", "Italian forced", "French", "English forced"]);
        let mut fallback = source;
        sort_subtitles(&mut fallback, None);
        assert_eq!(fallback[0].label, "English");
        assert_eq!(fallback[1].label, "Italian forced");
    }
}
