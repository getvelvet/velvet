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
use axum::extract::{ConnectInfo, Path, RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json};
use serde_json::json;
use velvet_db::viewer;
use velvet_proto::{
    Audience, AudienceKind, ExternalSubtitle, HandoffTicket, IDEMPOTENCY_KEY_MAX, MediaKind,
    ScreenCaps, StreamCandidate, StreamResolveRequest, WatchClaimRequest, WatchLeaseState,
    WatchReleaseRequest, WatchSession, WatchStartRequest,
};

use super::lanes::{self, DirectVia, Env, Lane, LanePlan, Locality, PlaylistKind};
use super::proxy;
#[cfg(test)]
use super::regular_file;
use super::{
    MediaAccess, NewSession, ProbedSource, Session, SessionMeta, SourceOrigin, SourceRecord,
    StartIdempotency, WatchError, WatchService, hls, read_scratch,
};
use crate::{BrainState, ClientAccess};

/// Path-scoped session cookie.
pub const COOKIE: &str = "velvet_watch";

/// Media routes: no bearer, capability only.
pub(crate) fn media_routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/watch/{sid}/index.m3u8", get(index_playlist))
        .route("/api/v1/watch/{sid}/master.m3u8", get(master_playlist))
        .route("/api/v1/watch/{sid}/stream.mp4", get(remux_stream))
        .route("/api/v1/watch/{sid}/init.mp4", get(vod_init))
        .route("/api/v1/watch/{sid}/seg/{file}", get(vod_segment))
        .route(
            "/api/v1/watch/{sid}/ev/{generation}/{file}",
            get(event_segment),
        )
        .route(
            "/api/v1/watch/{sid}/file",
            get(original_file).head(original_file),
        )
        .route("/api/v1/watch/{sid}/subs/{file}", get(subtitle_file))
        .layer(axum::middleware::map_response(media_headers))
}

/// Control routes: inside the bearer layer.
pub(crate) fn control_routes(state: Arc<BrainState>) -> Router<Arc<BrainState>> {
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
        .route_layer(middleware::from_fn_with_state(state, session_context))
        .route("/api/v1/watch", post(start_watch))
        .layer(axum::middleware::map_response(capability_headers))
}

impl WatchService {
    /// An active session owns its playback id, even after a room switch.
    pub(crate) fn session_by_playback_id(&self, id: &str) -> Option<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .find(|s| s.playback_id == id && !s.is_closed())
            .cloned()
    }

    /// Yield background work while a browser plays. Abandoned sessions
    /// remain resumable for hours after actual media traffic stops.
    pub(crate) fn has_active(&self) -> bool {
        self.playing(None)
    }

    pub(crate) fn viewer_active(&self, id: &str) -> bool {
        self.playing(Some(id))
    }

    fn playing(&self, viewer: Option<&str>) -> bool {
        self.sessions.lock().unwrap().values().any(|s| {
            !s.is_closed()
                && (s.media_idle() <= super::IDLE_TEARDOWN || s.reported_playing())
                && viewer.is_none_or(|id| id == crate::profiles::viewer_for(&s.meta.audience))
        })
    }
}

/// Replies that carry (or act on) a capability: never cached anywhere, and no Referer
/// leaves the page that holds them.
pub(crate) async fn capability_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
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

pub(crate) fn gone() -> Response {
    (StatusCode::GONE, Json(json!({"error": "gone"}))).into_response()
}

/// Whether `session` may still serve media of `revision`. Ask again after every wait:
/// its local lease can be revoked, or its media change, in the meantime.
#[allow(clippy::result_large_err)]
fn still_current(session: &Session, revision: u32) -> Result<(), Response> {
    if session.lease_revoked() {
        return Err(gone());
    }
    if revision != session.revision() {
        return Err(not_found());
    }
    Ok(())
}

/// Why `session` has no media: a revoked lease explains any error.
fn media_error(session: &Session, err: WatchError) -> Response {
    if session.lease_revoked() {
        gone()
    } else {
        error_reply(err)
    }
}

fn error_reply(err: WatchError) -> Response {
    match err {
        WatchError::NotFound => not_found(),
        WatchError::InvalidAudioIndex => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid audio_index"})),
        )
            .into_response(),
        WatchError::AudioSwitchUnavailable => (
            StatusCode::CONFLICT,
            Json(json!({"error": "audio switching is unavailable for this session"})),
        )
            .into_response(),
        WatchError::Busy => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "2")],
            Json(json!({"error": "busy"})),
        )
            .into_response(),
        WatchError::Timeout => (
            StatusCode::GATEWAY_TIMEOUT,
            Json(json!({"error": "timeout"})),
        )
            .into_response(),
        WatchError::Failed => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": "unavailable"})),
        )
            .into_response(),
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
fn media_session(
    state: &BrainState,
    sid: &str,
    headers: &HeaderMap,
    query: Option<&str>,
    ticket_ok: bool,
) -> Result<(Arc<Session>, u32), Response> {
    let session = state.watch.session(sid).ok_or_else(not_found)?;
    let access = session.access(presented(headers, query).as_deref());
    if access != MediaAccess::Session && !(ticket_ok && access == MediaAccess::Ticket) {
        return Err(not_found());
    }
    let revision = session.revision();
    still_current(&session, revision)?;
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
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
        body,
    )
        .into_response()
}

async fn index_playlist(
    State(state): State<Arc<BrainState>>,
    Path(sid): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let (session, revision) = match media_session(&state, &sid, &headers, query.as_deref(), false) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    // Playlist polling never renews the idle clock (only media bytes do).
    session.touch_seen();
    let q = session.media_query_for(revision);
    match session.lane() {
        Lane::Remux {
            playlist: PlaylistKind::Vod,
            ..
        } => match session.segments() {
            Some(segments) => {
                playlist_reply(hls::vod_playlist_from(segments, &q, session.start_secs()))
            }
            None => not_found(),
        },
        // A parked session (idle teardown) answers its last snapshot: polling a paused
        // player never wakes ffmpeg. Resuming goes through `POST …/resume`.
        Lane::Remux {
            playlist: PlaylistKind::Event,
            ..
        } => match state
            .watch
            .event_playlist_at_revision(&session, revision)
            .await
        {
            Ok((generation, raw)) => match still_current(&session, revision) {
                Ok(()) => playlist_reply(hls::rewrite_event_playlist(&raw, generation, &q)),
                Err(reply) => reply,
            },
            Err(err) => media_error(&session, err),
        },
        _ => not_found(),
    }
}

async fn master_playlist(
    State(state): State<Arc<BrainState>>,
    Path(sid): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let (session, revision) = match media_session(&state, &sid, &headers, query.as_deref(), false) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    if !matches!(session.lane(), Lane::Remux { .. }) {
        return not_found();
    }
    session.touch_seen();
    let subs: Vec<(u32, String, Option<String>)> = {
        let slot = session.subtitles.lock().unwrap_or_else(|e| e.into_inner());
        let q = session.media_query_for(revision);
        super::display_ordered_subtitles(
            &slot.entries,
            session.meta.preferred_subtitle_lang.as_deref(),
            &session.sid,
            &q,
        )
        .into_iter()
        .map(|s| (s.id, s.label, s.lang))
        .collect()
    };
    let q = session.media_query_for(revision);
    let plan = session.plan();
    if let Err(reply) = still_current(&session, revision) {
        return reply;
    }
    playlist_reply(hls::master_playlist(
        "index.m3u8",
        plan.mime.as_deref(),
        &subs,
        &q,
    ))
}

/// Serve one finished scratch file (an anchored read that never follows a link). Media
/// bytes renew the idle clock.
async fn serve_scratch(
    session: &Session,
    path: std::path::PathBuf,
    content_type: &'static str,
    revision: u32,
) -> Response {
    let body = read_scratch(path).await;
    if let Err(reply) = still_current(session, revision) {
        return reply;
    }
    let Ok(body) = body else {
        return not_found();
    };
    session.touch_media(body.len() as u64);
    (StatusCode::OK, [(header::CONTENT_TYPE, content_type)], body).into_response()
}

/// Serve an HLS `init.mp4` scratch file, repairing an empty HEVC `hvcC` when present.
async fn serve_init_scratch(
    session: &Session,
    path: std::path::PathBuf,
    revision: u32,
) -> Response {
    let body = super::read_init_segment(session, path).await;
    if let Err(reply) = still_current(session, revision) {
        return reply;
    }
    let Ok(body) = body else {
        return not_found();
    };
    session.touch_media(body.len() as u64);
    (StatusCode::OK, [(header::CONTENT_TYPE, "video/mp4")], body).into_response()
}

/// `{n}.m4s` → `n`; nothing else parses.
fn segment_number(file: &str) -> Option<usize> {
    let n = file.strip_suffix(".m4s")?;
    (!n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit()))
        .then(|| n.parse().ok())?
}

async fn vod_init(
    State(state): State<Arc<BrainState>>,
    Path(sid): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let (session, revision) = match media_session(&state, &sid, &headers, query.as_deref(), false) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    match state
        .watch
        .vod_file_at_revision(&session, None, revision)
        .await
    {
        Ok(path) => serve_init_scratch(&session, path, revision).await,
        Err(err) => media_error(&session, err),
    }
}

async fn vod_segment(
    State(state): State<Arc<BrainState>>,
    Path((sid, file)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(n) = segment_number(&file) else {
        return not_found();
    };
    let (session, revision) = match media_session(&state, &sid, &headers, query.as_deref(), false) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    match state
        .watch
        .vod_file_at_revision(&session, Some(n), revision)
        .await
    {
        Ok(path) => {
            let reply = serve_scratch(&session, path, "video/iso.segment", revision).await;
            state.watch.maybe_prewarm_auto_embedded_subtitle(&session);
            reply
        }
        Err(err) => media_error(&session, err),
    }
}

async fn event_segment(
    State(state): State<Arc<BrainState>>,
    Path((sid, generation, file)): Path<(String, String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let Some(generation) = generation
        .parse::<u32>()
        .ok()
        .filter(|_| generation.bytes().all(|b| b.is_ascii_digit()))
    else {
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
            let reply = if segment.is_some() {
                serve_scratch(&session, path, "video/iso.segment", revision).await
            } else {
                serve_init_scratch(&session, path, revision).await
            };
            if segment.is_some() {
                state.watch.maybe_prewarm_auto_embedded_subtitle(&session);
            }
            reply
        }
        Err(err) => media_error(&session, err),
    }
}

/// Media type for single-RTT inline framed control + sub-GOP fMP4 streaming responses.
/// Wire format: `[u32 BE json_len][b"vlvt"][JSON control payload]` followed directly by
/// `[ftyp+moov][moof+mdat]...` boxes from [`super::stream::StreamPipe`].
pub const WATCH_STREAM_MIME: &str = "application/vnd.velvet.watch-stream";

/// True when the client opts into a single-RTT inline framed control + fMP4 stream response.
pub(crate) fn accepts_framed_watch_stream(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| {
            accept.split(',').any(|part| {
                part.split(';')
                    .next()
                    .is_some_and(|m| m.trim().eq_ignore_ascii_case(WATCH_STREAM_MIME))
            })
        })
}

/// True when this screen will play a Remux lane via the browser MSE streaming feeder
/// (Android Chrome, desktop Chrome/Firefox/Edge, iOS 17.1+ ManagedMediaSource) rather
/// than legacy native HLS.
pub(crate) fn screen_prefers_mse_stream(screen: &ScreenCaps) -> bool {
    !(screen.native_hls && screen.prefer_native_hls) && screen.mse
}

/// The body of `/stream.mp4`. It ends cleanly only once `ffmpeg` finished the title and every
/// fragment went out. Anything else that stops it (idle teardown, a cancel, a revoked lease, a
/// newer revision, a stalled source) is an error, so hyper aborts the chunked reply and the player knows to
/// reconnect instead of taking a clean end for the end of the title.
fn pipe_body_stream(
    pipe: Arc<super::stream::StreamPipe>,
    watch_svc: Arc<WatchService>,
    session: Arc<Session>,
    revision: u32,
) -> impl futures::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send + 'static {
    let rx = pipe.subscribe();
    let shutdown = watch_svc.shutdown_rx();
    let cancel = session.cancel_rx();

    struct StreamBodyState {
        pipe: Arc<super::stream::StreamPipe>,
        rx: tokio::sync::watch::Receiver<super::stream::StreamProgress>,
        seq: usize,
        watch_svc: Arc<WatchService>,
        session: Arc<Session>,
        revision: u32,
        shutdown: tokio::sync::watch::Receiver<bool>,
        cancel: tokio::sync::watch::Receiver<bool>,
        prewarmed_subs: bool,
        _reading: super::stream::ReaderGuard,
    }

    let body_state = StreamBodyState {
        _reading: super::stream::ReaderGuard::new(&pipe),
        pipe,
        rx,
        seq: 0,
        watch_svc,
        session,
        revision,
        shutdown,
        cancel,
        prewarmed_subs: false,
    };

    let interrupted = || Err(std::io::Error::other("remux stream interrupted"));
    // How a cancelled body ends: cleanly when its reader already has the whole title.
    let cancelled =
        move |st: &StreamBodyState| (!st.pipe.complete_at(st.seq)).then(|| (interrupted(), None));

    // `None` after an error: the body is over.
    futures::stream::unfold(Some(body_state), move |st| async move {
        let mut st = st?;
        loop {
            if *st.shutdown.borrow()
                || *st.cancel.borrow()
                || st.session.is_closed()
                || st.session.lease_revoked()
                || st.session.revision() != st.revision
            {
                return cancelled(&st);
            }
            let pace_sess = st.session.clone();
            if let Some(chunk) = st
                .pipe
                .get_chunk(st.seq, &move |paced| pace_sess.set_paced(paced))
            {
                let cur_seq = st.seq;
                st.seq += 1;
                st.session.touch_media(chunk.len() as u64);
                if cur_seq >= 1 && !st.prewarmed_subs {
                    st.prewarmed_subs = true;
                    st.watch_svc
                        .maybe_prewarm_auto_embedded_subtitle(&st.session);
                }
                return Some((Ok::<_, std::io::Error>(chunk), Some(st)));
            }
            let prog = *st.rx.borrow_and_update();
            if prog.next_seq > st.seq {
                continue;
            }
            if prog.failed {
                return Some((Err(std::io::Error::other("remux stream failed")), None));
            }
            if prog.done {
                return None;
            }
            let next = async {
                let stall = std::time::Duration::from_secs(1);
                if let Ok(changed) = tokio::time::timeout(stall, st.rx.changed()).await {
                    return changed;
                }
                // The viewer has run dry: sampling waits until media flows again.
                let _priority = st.watch_svc.speech.playback();
                st.rx.changed().await
            };
            let changed = tokio::select! {
                biased;
                _ = st.shutdown.wait_for(|s| *s) => None,
                _ = st.cancel.wait_for(|s| *s) => None,
                res = tokio::time::timeout(proxy::RELAY_IDLE, next) => Some(res),
            };
            match changed {
                // `ffmpeg` may have finished in the same instant.
                None => return cancelled(&st),
                Some(Ok(Ok(()))) => continue,
                _ => return Some((interrupted(), None)),
            }
        }
    })
}

/// Single-RTT inline framed response: flushes `[u32 BE len][b"vlvt"][JSON]` immediately at
/// session creation, then streams `[ftyp+moov][moof+mdat]...` directly from `StreamPipe` on
/// the same HTTP response body, skipping the second client↔Brain RTT.
pub(crate) fn framed_watch_stream_response<T: serde::Serialize>(
    state: &Arc<BrainState>,
    session: &Arc<Session>,
    control_payload: &T,
) -> Response {
    let Ok(json_bytes) = serde_json::to_vec(control_payload) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(len32) = u32::try_from(json_bytes.len()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut header_frame = Vec::with_capacity(8 + json_bytes.len());
    header_frame.extend_from_slice(&len32.to_be_bytes());
    header_frame.extend_from_slice(b"vlvt");
    header_frame.extend_from_slice(&json_bytes);
    let first_chunk = axum::body::Bytes::from(header_frame);

    let watch_svc = state.watch.clone();
    let sess = session.clone();
    let revision = session.revision();

    enum Phase {
        Header(Option<axum::body::Bytes>),
        Opening,
        Streaming(
            std::pin::Pin<
                Box<dyn futures::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send>,
            >,
        ),
        Done,
    }

    let body_stream = futures::stream::unfold(
        (Phase::Header(Some(first_chunk)), watch_svc, sess, revision),
        |(mut phase, watch_svc, sess, revision)| async move {
            loop {
                match phase {
                    Phase::Header(Some(chunk)) => {
                        return Some((
                            Ok::<_, std::io::Error>(chunk),
                            (Phase::Opening, watch_svc, sess, revision),
                        ));
                    }
                    Phase::Header(None) => phase = Phase::Opening,
                    Phase::Opening => match watch_svc.open_stream(&sess, None, revision).await {
                        Ok(pipe) => {
                            let inner = Box::pin(pipe_body_stream(
                                pipe,
                                watch_svc.clone(),
                                sess.clone(),
                                revision,
                            ));
                            phase = Phase::Streaming(inner);
                        }
                        // No media went out, which the player reads as a failed start. An
                        // error here could drop the control frame if it is still unflushed.
                        Err(_) => return None,
                    },
                    Phase::Streaming(mut inner) => {
                        use futures::StreamExt;
                        match inner.next().await {
                            Some(item) => {
                                return Some((
                                    item,
                                    (Phase::Streaming(inner), watch_svc, sess, revision),
                                ));
                            }
                            None => {
                                phase = Phase::Done;
                            }
                        }
                    }
                    Phase::Done => return None,
                }
            }
        },
    );

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(WATCH_STREAM_MIME),
    );
    proxy::private_headers(&mut headers);
    let mut resp = (
        StatusCode::OK,
        headers,
        axum::body::Body::from_stream(body_stream),
    )
        .into_response();
    resp.extensions_mut()
        .insert(crate::http::payload::Negotiated);
    resp
}

/// Zero-disk sub-GOP streaming fMP4 route for MSE clients (`/api/v1/watch/{sid}/stream.mp4`).
async fn remux_stream(
    State(state): State<Arc<BrainState>>,
    Path(sid): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let (session, revision) = match media_session(&state, &sid, &headers, query.as_deref(), false) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    if !matches!(session.lane(), Lane::Remux { .. }) {
        return not_found();
    }
    let from_secs = query_param(query.as_deref(), "from")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0);
    let pipe = match state.watch.open_stream(&session, from_secs, revision).await {
        Ok(pipe) => pipe,
        Err(err) => return media_error(&session, err),
    };
    if let Err(reply) = still_current(&session, revision) {
        return reply;
    }
    let body_stream = pipe_body_stream(pipe, state.watch.clone(), session, revision);
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
    proxy::private_headers(&mut resp_headers);
    let mut resp = (
        StatusCode::OK,
        resp_headers,
        axum::body::Body::from_stream(body_stream),
    )
        .into_response();
    resp.extensions_mut()
        .insert(crate::http::payload::Negotiated);
    resp
}

/// The original bytes, ranged (Direct lane, and external players with a ticket).
pub(crate) async fn original_file(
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
    let range = match crate::local::stream::request_range(&headers) {
        Ok(range) => range,
        Err(proxy::Unsatisfiable) => return proxy::unsatisfiable(session.source.size_bytes),
    };
    let content_type = session.source.content_type();
    let head = method == Method::HEAD;
    if head {
        session.touch_seen();
    }
    let tracker = session.clone();
    let reply = proxy::relay_cached(
        state.watch.relay_ctx_for(&session),
        &session.source,
        &session.read_cache,
        range,
        head,
        content_type,
        false,
        None,
        move |n| tracker.touch_media(n),
    )
    .await;
    // The lease can end while the file is opened.
    if session.lease_revoked() {
        return gone();
    }
    if !head {
        state.watch.maybe_prewarm_auto_embedded_subtitle(&session);
    }
    reply
}

fn query_param<'a>(query: Option<&'a str>, key: &str) -> Option<&'a str> {
    query?
        .split('&')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
        .filter(|v| !v.is_empty())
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
    if session.is_closed() {
        return not_found();
    }
    let (id, playlist) = if let Some(id) = file.strip_suffix(".vtt") {
        (id, false)
    } else if let Some(id) = file.strip_suffix(".m3u8") {
        (id, true)
    } else {
        return not_found();
    };
    let Some(id) = id
        .parse::<u32>()
        .ok()
        .filter(|_| id.len() <= 3 && id.bytes().all(|b| b.is_ascii_digit()))
    else {
        return not_found();
    };
    // Subtitle reads never renew `touch_media` (idle clock) and never wake ffmpeg.
    session.touch_seen();
    if playlist {
        let progressive = {
            let subs = session.subtitles.lock().unwrap_or_else(|e| e.into_inner());
            match subs.by_id(id) {
                Some(entry) => entry.progressive,
                None => return not_found(),
            }
        };
        let duration = session.meta.duration_secs.unwrap_or(4.0 * 3600.0);
        let mut q = session.media_query_for(revision);
        if let Some(v) = query_param(query.as_deref(), "timing")
            && state
                .watch
                .speech
                .variant(v, &session.source, Some(&sid), id, None)
                .is_some()
        {
            q.push_str(&format!("&timing={v}"));
        }
        if query_param(query.as_deref(), "original") == Some("1") {
            q.push_str("&original=1");
        }
        return if progressive {
            playlist_reply(hls::vtt_segmented_playlist(
                id,
                duration,
                super::SUB_WINDOW_SECS,
                &q,
            ))
        } else {
            playlist_reply(hls::vtt_playlist(id, duration, &q))
        };
    }
    let from_secs = query_param(query.as_deref(), "from")
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0);
    let hls_seg = query_param(query.as_deref(), "seg")
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|&n| n < 480);
    let original = query_param(query.as_deref(), "original") == Some("1");
    let variant = query_param(query.as_deref(), "timing").filter(|_| !original);
    match session
        .subtitle_vtt(&state, id, from_secs, hls_seg, variant)
        .await
    {
        Some(vtt) if !session.is_closed() && still_current(&session, revision).is_ok() => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/vtt; charset=utf-8"),
                (header::CACHE_CONTROL, "private, no-store"),
            ],
            vtt,
        )
            .into_response(),
        _ => media_error(&session, WatchError::NotFound),
    }
}

// ---------------------------------------------------------------- control

/// Check ownership once for every control operation. From now on all
/// personal data belongs to the session, whatever the room shows today.
async fn session_context(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    Path(sid): Path<String>,
    mut request: Request,
    next: Next,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), request.headers());
    let Some(session) = state.watch.session(&sid) else {
        return not_found();
    };
    if session.owner_principal != principal.id {
        return not_found();
    }
    let id = crate::profiles::viewer_for(&session.meta.audience);
    // An idle session can outlive profile deletion. Never return its
    // manifest, restart a relay or mint a ticket for a retired viewer.
    // Ending the session and revoking its outstanding tickets still work
    // (a release then undoes nothing once its local lease is revoked).
    let cleanup = ["/end", "/release", "/handoff/revoke"]
        .into_iter()
        .any(|path| request.uri().path().ends_with(path));
    // Nothing can be claimed, resumed or handed off once its local file is off limits.
    if !cleanup && session.lease_revoked() {
        return gone();
    }
    if !cleanup && id != viewer::GUEST && id != velvet_db::HOUSEHOLD_VIEWER {
        match state.db.viewer_retired(&id).await {
            Ok(false) => {}
            Ok(true) => {
                return crate::http::api_error(StatusCode::CONFLICT, "profile_changed")
                    .into_response();
            }
            Err(_) => {
                return crate::http::api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "profile storage unavailable",
                )
                .into_response();
            }
        }
    }
    request.extensions_mut().insert(principal);
    request.extensions_mut().insert(session);
    viewer::scope(id, next.run(request)).await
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

fn start_payload_hash(request: &WatchStartRequest) -> String {
    let mut canonical = request.clone();
    canonical.idempotency_key = None;
    if let Some(audience) = canonical.audience.as_mut()
        && audience.profile_id.is_some()
    {
        // A display name can change during a retry. Ownership cannot.
        audience.name = None;
    }
    velvet_artwork::sha256_hex(
        serde_json::to_string(&canonical)
            .unwrap_or_default()
            .as_bytes(),
    )
}

fn infer_media_kind(media_id: &str, season: Option<u16>, episode: Option<u16>) -> MediaKind {
    if media_id.starts_with("movie:") {
        MediaKind::Movie
    } else if crate::plans::is_anime_media(media_id) {
        MediaKind::Anime
    } else if media_id.starts_with("series:")
        || media_id.starts_with("tv:")
        || season.is_some()
        || episode.is_some()
    {
        MediaKind::Series
    } else {
        MediaKind::Movie
    }
}

/// Pure, zero-network lane playability predictor matching `lanes::plan_lane`'s early exits,
/// including 8-bit vs 10-bit HEVC/AV1/AVC checks.
fn predict_browser_playable(candidate: &StreamCandidate, screen: &ScreenCaps) -> bool {
    let parsed = &candidate.parsed;
    if parsed.dv_profile == Some(velvet_proto::DolbyVisionProfile::Profile5) {
        return false;
    }
    let hdr = parsed.hdr.as_str();
    let is_hdr = matches!(hdr, "DV" | "DV+HDR10" | "HDR10+" | "HDR10" | "HLG");
    if is_hdr && !screen.hdr_display {
        return false;
    }
    if hdr == "DV" && parsed.dv_profile != Some(velvet_proto::DolbyVisionProfile::Profile8) {
        return false;
    }
    // Older candidates lack a depth. Only consult the name when the ranker has none.
    let depth = parsed
        .bit_depth
        .filter(|&depth| depth != 0)
        .unwrap_or_else(|| {
            velvet_ranker::parse_kernel_fields(&candidate.raw_title, candidate.filename.as_deref())
                .bit_depth
        });
    let is_10bit = if depth > 0 { depth > 8 } else { is_hdr };
    match parsed.codec.as_str() {
        "AVC" => !is_10bit,
        "HEVC" if is_10bit => screen.hevc_10.unwrap_or(screen.hevc),
        "HEVC" => screen.hevc,
        "AV1" if is_10bit => screen.av1_10.unwrap_or(screen.av1),
        "AV1" => screen.av1,
        _ => true,
    }
}

/// Target link bitrate (Mbps) for browser ranking & Watch Here auto-pick.
/// Phones prefer compact ~9–13 Mbps encodes on LAN instead of 25–30 Mbps Blu-ray remuxes,
/// while tablets stay generous and desktops/older clients keep the existing 40/20 Mbps caps.
pub(crate) fn screen_bitrate_cap(lan: bool, form: Option<velvet_proto::ScreenForm>) -> u16 {
    use velvet_proto::ScreenForm;
    match (lan, form) {
        (true, Some(ScreenForm::Phone)) => 15,
        (false, Some(ScreenForm::Phone)) => 10,
        (true, Some(ScreenForm::Tablet)) => 25,
        (false, Some(ScreenForm::Tablet)) => 15,
        (true, _) => 40,
        (false, _) => 20,
    }
}

/// Replace the leading phrase of a lane truth string ("Same print · Stereo for headphones")
/// while preserving its audio/playback suffix.
pub(super) fn replace_truth_lead(truth: &str, lead: &str) -> String {
    match truth.split_once(" · ") {
        Some((_, tail)) => format!("{lead} · {tail}"),
        None => lead.to_string(),
    }
}

/// Cheap filename/title hint for direct-playable MP4 containers when FFmpeg is absent.
fn is_likely_direct_mp4(candidate: &StreamCandidate) -> bool {
    let check = |raw: &str| {
        let lower = raw.trim().to_ascii_lowercase();
        let clean = lower.split('?').next().unwrap_or_default();
        clean.ends_with(".mp4") || clean.ends_with(".m4v")
    };
    candidate.filename.as_deref().is_some_and(check) || check(&candidate.raw_title)
}

/// Prioritize up to 3 cached candidates for browser auto-pick:
/// 1. When FFmpeg is unavailable, likely-MP4 unvetoed predicted-playable prints first so
///    Direct-playable MP4s are never crowded out by MKVs that would fall back to Handoff.
/// 2. Unvetoed, positively scored, predicted browser-playable prints.
/// 3. Unvetoed, positively scored prints.
/// 4. Soft-vetoed (`VETO_OVER_RESOLUTION | VETO_OVER_LINK` only) cached prints, lightest first.
/// 5. Compatibility-vetoed cached prints whose byte probe (`plan_lane`) can verify playability
///    or offer handoff — NEVER CAM, 3D SBS, ambiguous identity, wrong language/sub, broken
///    container/seekability, ordered chapters, or prior failed outcomes.
///
/// When both unvetoed candidates and a predicted-playable over-cap fallback exist, reserves
/// the 3rd probe slot for the lightest playable over-cap fallback so unplayable or decoy
/// in-budget candidates can never crowd out a sole playable heavy print.
/// Which sources of an automatic Watch Here queue are still worth resolving
/// after earlier ones failed (`docs/AIOSTREAMS.md` section 2). An addon's
/// rate limit, paused retries, rejected account or wrong address rules out
/// its other sources; any other addon failure leaves it one more try.
/// Sources that are not addon tickets, and other addons, are unaffected.
#[derive(Default)]
struct SourceQueue {
    /// Tries left for an addon's ticketed sources once one has failed.
    tries_left: std::collections::HashMap<String, u8>,
}

impl SourceQueue {
    /// A successful ticket may have cost a grab, even if it redirected
    /// to a CDN and the browser then needs a handoff. Don't spend another
    /// one on the same addon while looking for a browser-compatible file.
    fn resolved(&mut self, addon: Option<&str>) {
        if let Some(addon) = addon {
            self.tries_left.insert(addon.to_owned(), 0);
        }
    }

    /// Whether to resolve the next source, from `addon` if it is an addon
    /// ticket. Counts the try.
    fn admit(&mut self, addon: Option<&str>) -> bool {
        match addon.and_then(|addon| self.tries_left.get_mut(addon)) {
            Some(0) => false,
            Some(left) => {
                *left -= 1;
                true
            }
            None => true,
        }
    }

    /// Record that the source just tried failed. True when the whole queue
    /// stops and that failure is the answer.
    fn failed(&mut self, addon: Option<&str>, fallback: crate::http::SourceFallback) -> bool {
        use crate::http::SourceFallback;
        match (fallback, addon) {
            (SourceFallback::Stop, _) => return true,
            (SourceFallback::SkipAddon, Some(addon)) => {
                self.tries_left.insert(addon.to_string(), 0);
            }
            // The first failure grants one more try; that try's own failure
            // finds the count already spent.
            (SourceFallback::OneMoreFromAddon, Some(addon)) => {
                self.tries_left.entry(addon.to_string()).or_insert(1);
            }
            (SourceFallback::Continue, _)
            | (SourceFallback::SkipAddon | SourceFallback::OneMoreFromAddon, None) => {}
        }
        false
    }
}

/// Sources an automatic start may open when none is refused for the viewer's
/// language preferences, and the most it opens when some are.
const SHORTLIST: usize = 3;
const MAX_AUTOMATIC_SOURCES: usize = 10;
/// A replacement for a refused source is opened and looked at within this
/// long of the tap, ranking included. Web Remote stops waiting for a start at
/// 45 seconds, and the session still has to be created.
const REPLACE_WITHIN: std::time::Duration = std::time::Duration::from_secs(35);
/// With less than this left, no replacement is started.
const REPLACEMENT_MIN: std::time::Duration = std::time::Duration::from_secs(1);

/// How far an automatic start may still go through its queue. A source whose
/// tracks miss the viewer's languages gives its place back, so the next ready
/// one is opened instead. Passing over a source is free.
///
/// A custom addon's ticket can cost its owner an indexer download each time
/// one is opened (`docs/AIOSTREAMS.md`). Once a source has been refused, a
/// ticket is never opened in its stead: only one that was in the shortlist
/// anyway, and only as the first ticket of the tap. Copies from the viewer's
/// own debrid, library and media servers cost nothing to try.
struct Attempts {
    started: tokio::time::Instant,
    left: usize,
    opened: usize,
    ticket_opened: bool,
    /// What the refused sources failed, together.
    refused: Option<Unmet>,
    /// Whether a ready source was left without a look at its tracks.
    unopened: bool,
}

impl Attempts {
    fn new(started: tokio::time::Instant) -> Self {
        Self {
            started,
            left: SHORTLIST,
            opened: 0,
            ticket_opened: false,
            refused: None,
            unopened: false,
        }
    }

    /// When a replacement has to be done, `None` before any refusal.
    fn replace_by(&self) -> Option<tokio::time::Instant> {
        self.refused.map(|_| self.started + REPLACE_WITHIN)
    }

    fn spent(&self, now: tokio::time::Instant) -> bool {
        self.left == 0
            || self.opened == MAX_AUTOMATIC_SOURCES
            || self
                .replace_by()
                .is_some_and(|by| now + REPLACEMENT_MIN > by)
    }

    fn may_open_ticket(&self, place: usize) -> bool {
        self.refused.is_none() || (place < SHORTLIST && !self.ticket_opened)
    }

    fn open(&mut self, ticket: bool) {
        self.left -= 1;
        self.opened += 1;
        self.ticket_opened |= ticket;
    }

    fn refuse(&mut self, unmet: Unmet) {
        self.left += 1;
        self.refused.get_or_insert_default().add(unmet);
    }
}

/// `work`, given up at `by` if there is such a time.
async fn finish_by<T>(
    by: Option<tokio::time::Instant>,
    work: impl std::future::Future<Output = T>,
) -> Option<T> {
    match by {
        Some(by) => tokio::time::timeout_at(by, work).await.ok(),
        None => Some(work.await),
    }
}

/// The shortlist, then every other ready source, best first. What excludes an
/// addon or a provider is only known once one of its sources has been opened,
/// so the whole list is kept.
fn automatic_queue(
    resolved: &velvet_proto::StreamResolveResponse,
    screen: &ScreenCaps,
    ffmpeg: bool,
) -> Vec<StreamCandidate> {
    browser_order(&automatic_pool(resolved), screen, ffmpeg, usize::MAX)
}

/// Apply the same automatic selection constraints as on TV before choosing
/// browser probe candidates. Manual picks never come through this path.
#[cfg(test)]
pub(crate) fn automatic_shortlist(
    resolved: &velvet_proto::StreamResolveResponse,
    screen: &ScreenCaps,
    ffmpeg: bool,
) -> Vec<StreamCandidate> {
    browser_shortlist(&automatic_pool(resolved), screen, ffmpeg)
}

fn automatic_pool(resolved: &velvet_proto::StreamResolveResponse) -> Vec<StreamCandidate> {
    let Some(indices) = &resolved.auto_fallback_indices else {
        if let Some(pick) = resolved.auto_play.as_ref()
            && resolved.candidates.first().is_some_and(|c| c.id != pick.id)
        {
            return std::iter::once(pick)
                .chain(resolved.candidates.iter().filter(|c| c.id != pick.id))
                .cloned()
                .collect();
        }
        if !resolved.continuations.is_empty() {
            // Without a pick the browser may still try an over-cap file.
            return resolved
                .candidates
                .iter()
                .filter(|c| !resolved.continuations.contains(&c.id))
                .cloned()
                .collect();
        }
        return resolved.candidates.clone();
    };
    let Some(primary) = resolved.auto_play.as_ref() else {
        return Vec::new();
    };
    std::iter::once(primary)
        .chain(indices.iter().filter_map(|&i| resolved.candidates.get(i)))
        .cloned()
        .collect()
}

/// The saved language requirements a source failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Unmet {
    audio: bool,
    subtitles: bool,
}

impl Unmet {
    fn add(&mut self, other: Self) {
        self.audio |= other.audio;
        self.subtitles |= other.subtitles;
    }

    /// The requirement in words, such as "French audio".
    fn describe(self, audio: Option<&str>, subtitle: &str) -> Option<String> {
        let name = |lang: Option<&str>| super::language_display_name(lang);
        let audio = audio.map(|lang| format!("{} audio", name(Some(lang))));
        let subtitles = format!("{} subtitles", name(Some(subtitle)));
        match (self.audio, self.subtitles) {
            (true, true) => audio.map(|audio| format!("{audio} and {subtitles}")),
            (true, false) => audio,
            (false, true) => Some(subtitles),
            (false, false) => None,
        }
    }
}

/// What the log may say about a source: where it comes from. Release and file
/// names are an addon's or a tracker's words, tickets and media ids arrive
/// from outside, and any of them could carry a key.
fn source_kind(c: &StreamCandidate) -> &'static str {
    if crate::local::is_candidate(c) {
        "library"
    } else if crate::adapters::is_candidate(c) {
        "media server"
    } else if velvet_plugins::PluginHost::is_playback_stream(&c.id) {
        "addon"
    } else {
        match c.debrid_provider.as_deref() {
            Some("torbox") => "torbox",
            Some("realdebrid") => "realdebrid",
            Some("premiumize") => "premiumize",
            Some(_) => "debrid",
            None => "direct",
        }
    }
}

/// An automatic pick may be the first time we can inspect this file.
/// Keep the saved requests distinct from playback defaults such as English
/// subtitles or the film's original soundtrack.
struct AutomaticTracks {
    kind: MediaKind,
    langs: crate::preflight::TrackLanguages,
    mode: velvet_ranker::AudioMode,
    required: (bool, bool),
    enforce_mode: bool,
    /// Whether the viewer wants full dialogue subtitles at all. With `Forced
    /// only` or `Off`, a file without them is as good as one with them.
    dialogue: bool,
}

impl AutomaticTracks {
    async fn for_resolve(
        state: &BrainState,
        mut request: StreamResolveRequest,
        resolved: &velvet_proto::StreamResolveResponse,
        dialogue: bool,
    ) -> Self {
        let required = (
            request.preferred_audio_lang.is_some(),
            dialogue && request.preferred_subtitle_lang.is_some(),
        );
        // An inferred Sub and an explicitly saved Sub have the same wire
        // value. Preserve the latter as a requirement when a browser probe
        // is the first source of complete track evidence.
        let enforce_mode = request.kind == MediaKind::Anime
            && (request.audio_mode.is_some()
                || required.0
                || required.1
                || matches!(
                    resolved.audio_mode.as_deref(),
                    Some("dub" | "dual" | "original")
                )
                || (resolved.audio_mode.as_deref() == Some("sub")
                    && crate::anime::inherited_audio_mode(
                        state,
                        request.kind,
                        &request.media_id,
                        request.work_id,
                    )
                    .await
                    .1
                    .is_some()));
        // The resolver has applied per-work and viewer mode preferences.
        request.audio_mode.clone_from(&resolved.audio_mode);
        let (room, langs) = BrainState::room_preferences(
            &request,
            resolved.original_language.as_deref(),
            (0, false),
        );
        Self {
            kind: request.kind,
            langs,
            mode: room.audio_mode,
            required,
            enforce_mode,
            dialogue,
        }
    }

    /// Whether an opened file is held to anything here.
    fn enforces(&self) -> bool {
        self.enforce_mode || self.required.0 || self.required.1
    }

    /// The audio language an unmet audio requirement asked for.
    fn wanted_audio(&self) -> Option<&str> {
        use velvet_ranker::AudioMode;
        match self.mode {
            AudioMode::Dub | AudioMode::DualPreferred => Some(self.langs.target_audio(self.kind)),
            AudioMode::Original if self.langs.audio.is_some() => self.langs.audio.as_deref(),
            AudioMode::Original | AudioMode::Sub => self.langs.original.as_deref(),
        }
    }

    fn describe(&self, unmet: Unmet) -> Option<String> {
        unmet.describe(self.wanted_audio(), &self.langs.subtitle)
    }

    /// What these tracks are known to lack, apart from subtitles in a file of
    /// their own. Nothing, when they fit or might.
    fn lacks(
        &self,
        mut tracks: crate::preflight::VerifiedLanguage,
        target_audio: bool,
        enforce_mode: bool,
    ) -> Unmet {
        let conflict = |tracks: crate::preflight::VerifiedLanguage| {
            tracks.conflicts(
                &self.langs,
                self.mode,
                target_audio,
                self.required,
                enforce_mode,
            )
        };
        tracks.has_target_sub |= !self.dialogue;
        if !conflict(tracks) {
            return Unmet::default();
        }
        let no_dialogue = !tracks.has_target_sub && tracks.subtitles_complete;
        // A sidecar can cover missing dialogue, never a missing soundtrack.
        tracks.has_target_sub = true;
        let audio = conflict(tracks);
        Unmet {
            audio,
            subtitles: !audio || (self.required.1 && no_dialogue),
        }
    }

    fn matches_subtitle(&self, lang: Option<&str>) -> bool {
        lang.and_then(crate::subtitles::normalize_lang_code)
            .as_deref()
            == Some(&self.langs.subtitle)
    }

    async fn local_sidecar(&self, state: &BrainState, file_id: &str) -> bool {
        // An unreadable index proves nothing missing.
        state.db.local_sidecars(file_id).await.map_or(true, |subs| {
            subs.iter()
                .any(|s| !s.forced && self.matches_subtitle(s.lang.as_deref()))
        })
    }

    /// The saved requirements this file is known to fail, if any.
    async fn unmet(
        &self,
        state: &BrainState,
        source: &SourceRecord,
        facts: &lanes::SourceFacts,
    ) -> Option<Unmet> {
        if !facts.tracks_complete || !self.enforces() {
            return None;
        }
        let (tracks, target_audio) = crate::preflight::VerifiedLanguage::from_probe(
            &facts.audio_tracks,
            &facts.sub_tracks,
            facts.tracks_complete,
            &self.langs,
            self.kind,
        );
        let mut unmet = self.lacks(tracks, target_audio, self.enforce_mode);
        if unmet.subtitles {
            let covered = match source.origin() {
                SourceOrigin::Local(local) => self.local_sidecar(state, &local.file.file_id).await,
                SourceOrigin::Adapter { source, .. } => state
                    .db
                    .adapter_sidecars(&source.variant_uid)
                    .await
                    .map_or(true, |subs| {
                        subs.iter()
                            .any(|s| !s.forced && self.matches_subtitle(s.lang.as_deref()))
                    }),
                SourceOrigin::Http { .. } | SourceOrigin::Addon { .. } => false,
            };
            unmet.subtitles = !covered;
        }
        (unmet != Unmet::default()).then_some(unmet)
    }

    /// Why ranking ruled these sources out, from the facts it used. Empty for
    /// one it can't explain.
    async fn ranked_out(
        &self,
        state: &BrainState,
        request: &StreamResolveRequest,
        candidates: &[&StreamCandidate],
    ) -> Vec<Unmet> {
        let mut request = request.clone();
        crate::normalize_unit(&mut request);
        let keys: Vec<_> = candidates
            .iter()
            .map(|c| crate::fact_keys(c, &request))
            .collect();
        let facts = state
            .db
            .release_facts(&keys.concat())
            .await
            .unwrap_or_default();
        // Ranking holds every anime to its mode, saved or not.
        let anime = self.kind == MediaKind::Anime;
        let mut out = Vec::with_capacity(candidates.len());
        for (c, keys) in candidates.iter().zip(&keys) {
            let mut unmet = Unmet::default();
            let mut read = false;
            if let Some(row) = keys.iter().find_map(|k| facts.get(k)) {
                let (truth, tracks) = crate::preflight::truth_and_language_from_facts(
                    row,
                    &self.langs,
                    self.kind,
                    true,
                );
                read = tracks.complete;
                unmet = self.lacks(tracks, truth.has_target_audio, self.enforce_mode || anime);
                if unmet.subtitles
                    && let Some(id) = crate::local::file_id(&c.id)
                {
                    unmet.subtitles = !self.local_sidecar(state, id).await;
                }
            }
            if anime
                && !read
                && unmet == Unmet::default()
                && velvet_ranker::parse_kernel_fields(&c.raw_title, c.filename.as_deref()).is_raw()
            {
                // Ranking went by the name: a raw has neither subtitles nor a dub.
                if self.mode == velvet_ranker::AudioMode::Dub {
                    unmet.audio = true;
                } else {
                    unmet.subtitles = self.dialogue;
                }
            }
            out.push(unmet);
        }
        out
    }
}

/// A Dual pick can qualify on original audio plus dialogue subtitles even
/// when the target dub is absent. Play that track before the file default.
fn select_browser_audio(
    probe: &ProbedSource,
    hints: &crate::plans::CatchTrackHints,
    automatic: Option<&AutomaticTracks>,
) -> lanes::SourceFacts {
    let Some(dual) = automatic.filter(|a| a.mode == velvet_ranker::AudioMode::DualPreferred) else {
        return hints.select_audio(probe);
    };
    probe.facts.clone().with_audio_fallback(
        hints.tv_audio_track.as_deref(),
        hints.is_anime,
        Some(dual.langs.target_audio(dual.kind)),
        dual.langs.original.as_deref(),
    )
}

/// Every source an automatic start could use was ruled out. Name the setting
/// when one is known to be the reason. `all` is whether every ready source was
/// looked at, so the message never claims more than was checked.
fn no_matching_source(
    requirements: &AutomaticTracks,
    unmet: Unmet,
    all: bool,
) -> crate::http::ApiError {
    let Some(missing) = requirements.describe(unmet) else {
        return crate::http::coded_error(
            StatusCode::NOT_FOUND,
            "NO_SOURCE",
            "No confirmed source matches your profile.",
            Some("Open Choose Source to pick a copy manually."),
        );
    };
    let setting = match (unmet.audio, unmet.subtitles) {
        (true, true) => "audio or subtitle language",
        (true, false) => "audio language",
        _ => "subtitle language",
    };
    crate::http::coded_error(
        StatusCode::NOT_FOUND,
        "NO_SOURCE",
        if all {
            format!("No source has {missing}.")
        } else {
            format!("None of the sources checked has {missing}.")
        },
        Some(&format!(
            "Change your {setting} or open Choose Source to pick a copy manually."
        )),
    )
}

#[cfg(test)]
pub(super) fn browser_shortlist(
    candidates: &[StreamCandidate],
    screen: &ScreenCaps,
    ffmpeg: bool,
) -> Vec<StreamCandidate> {
    browser_order(candidates, screen, ffmpeg, SHORTLIST)
}

/// The first [`SHORTLIST`] are the same whatever the `cap`.
fn browser_order(
    candidates: &[StreamCandidate],
    screen: &ScreenCaps,
    ffmpeg: bool,
    cap: usize,
) -> Vec<StreamCandidate> {
    const SOFT_BROWSER_VETOS: u32 =
        velvet_ranker::VETO_OVER_RESOLUTION | velvet_ranker::VETO_OVER_LINK;
    const PROBE_RESOLVABLE_VETOS: u32 = SOFT_BROWSER_VETOS
        | velvet_ranker::VETO_CODEC_UNSUPPORTED
        | velvet_ranker::VETO_HI10P_NO_HW_DECODE
        | velvet_ranker::VETO_DV_EL_UNSUPPORTED;

    let mut soft_candidates: Vec<&StreamCandidate> = candidates
        .iter()
        .filter(|c| c.cached && c.veto != 0 && (c.veto & !SOFT_BROWSER_VETOS) == 0)
        .collect();
    // Order soft-vetoed over-cap prints lightest-first (unknown size last), preserving ranker order on ties.
    soft_candidates.sort_by_key(|c| {
        (
            !predict_browser_playable(c, screen),
            !ffmpeg && !is_likely_direct_mp4(c),
            if c.size_bytes > 0 {
                c.size_bytes
            } else {
                u64::MAX
            },
        )
    });
    let reserved_soft = soft_candidates
        .iter()
        .copied()
        .find(|c| predict_browser_playable(c, screen));
    let primary_cap = if reserved_soft.is_some() {
        SHORTLIST - 1
    } else {
        SHORTLIST
    };

    let mut picked = Vec::with_capacity(SHORTLIST);
    let mut seen = std::collections::HashSet::new();
    let mut push_up_to = |cand: &StreamCandidate, cap: usize| {
        if picked.len() < cap && seen.insert(cand.id.clone()) {
            picked.push(cand.clone());
        }
    };
    if !ffmpeg {
        for c in candidates.iter().filter(|c| {
            c.cached
                && c.veto == 0
                && c.score > 0
                && predict_browser_playable(c, screen)
                && is_likely_direct_mp4(c)
        }) {
            push_up_to(c, primary_cap);
        }
    }
    for c in candidates
        .iter()
        .filter(|c| c.cached && c.veto == 0 && c.score > 0 && predict_browser_playable(c, screen))
    {
        push_up_to(c, primary_cap);
    }
    for c in candidates
        .iter()
        .filter(|c| c.cached && c.veto == 0 && c.score > 0)
    {
        push_up_to(c, primary_cap);
    }
    if let Some(fallback) = reserved_soft {
        push_up_to(fallback, SHORTLIST);
    }
    // Refill any remaining slots from unvetoed, then soft-vetoed (lightest first), then probe-resolvable.
    if !ffmpeg {
        for c in candidates.iter().filter(|c| {
            c.cached
                && c.veto == 0
                && c.score > 0
                && predict_browser_playable(c, screen)
                && is_likely_direct_mp4(c)
        }) {
            push_up_to(c, cap);
        }
    }
    for c in candidates
        .iter()
        .filter(|c| c.cached && c.veto == 0 && c.score > 0 && predict_browser_playable(c, screen))
    {
        push_up_to(c, cap);
    }
    for c in candidates
        .iter()
        .filter(|c| c.cached && c.veto == 0 && c.score > 0)
    {
        push_up_to(c, cap);
    }
    for c in soft_candidates {
        push_up_to(c, cap);
    }
    for c in candidates
        .iter()
        .filter(|c| c.cached && (c.veto & !PROBE_RESOLVABLE_VETOS) == 0)
    {
        push_up_to(c, cap);
    }
    picked
}

/// The body can confirm the selected viewer. It cannot select a persistent
/// profile. Old standalone clients may still send a temporary name or Guest.
async fn start_audience(
    state: &BrainState,
    requested: Option<Audience>,
    has_profile_header: bool,
) -> Result<Audience, crate::http::ApiError> {
    let conflict = || crate::http::api_error(StatusCode::CONFLICT, "profile_changed");
    let invalid = || crate::http::api_error(StatusCode::BAD_REQUEST, "invalid audience");
    let unavailable = |_| {
        crate::http::api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "profile storage unavailable",
        )
    };
    if let Some(a) = &requested
        && ((a.profile_id.is_some() && a.kind != AudienceKind::Viewer)
            || (a.kind == AudienceKind::Viewer && a.viewer_id().is_none()))
    {
        return Err(invalid());
    }
    let active = viewer::current();
    let audience = if let Some(room) = crate::profiles::current_device() {
        let selected = state.hub.audience(&room);
        if crate::profiles::viewer_for(&selected) != active
            || requested
                .as_ref()
                .is_some_and(|a| crate::profiles::viewer_for(a) != active)
        {
            return Err(conflict());
        }
        selected
    } else {
        // Without a room, the request's own context already admitted its viewer.
        let a = match requested {
            Some(a) => a,
            None => crate::profiles::lookup(state, &active).await?,
        };
        if (a.profile_id.is_some() || has_profile_header)
            && crate::profiles::viewer_for(&a) != active
        {
            return Err(conflict());
        }
        a
    };
    if let Some(id) = &audience.profile_id {
        return state
            .db
            .stored_profile(id)
            .await
            .map_err(unavailable)?
            .map(|s| s.profile.audience())
            .ok_or_else(conflict);
    }
    if audience.kind == AudienceKind::Viewer {
        let id = audience.viewer_id().ok_or_else(invalid)?;
        if state.db.viewer_retired(&id).await.map_err(unavailable)? {
            return Err(conflict());
        }
    }
    Ok(audience)
}

/// Commit only after slow source selection and probing. A delete or import
/// that won the race must not leave a new session behind under the old ID.
pub(crate) async fn admit_session(
    state: &BrainState,
    new: NewSession,
) -> Result<Arc<Session>, crate::http::ApiError> {
    let _guard = state.household_write.lock().await;
    let conflict = || crate::http::api_error(StatusCode::CONFLICT, "profile_changed");
    let unavailable = |_| {
        crate::http::api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "profile storage unavailable",
        )
    };
    let id = crate::profiles::viewer_for(&new.meta.audience);
    let room = new
        .meta
        .from_device
        .clone()
        .or_else(crate::profiles::current_device);
    if room
        .as_deref()
        .is_some_and(|room| crate::profiles::viewer_for(&state.hub.audience(room)) != id)
        || id.starts_with("profile:")
            && state
                .db
                .stored_profile(&id)
                .await
                .map_err(unavailable)?
                .is_none()
        || id.starts_with("viewer:") && state.db.viewer_retired(&id).await.map_err(unavailable)?
    {
        return Err(conflict());
    }
    if id == velvet_proto::profiles::GUEST {
        state
            .db
            .retire_guest_playback(&new.playback_id)
            .await
            .map_err(unavailable)?;
    }
    state
        .watch
        .create_session(new)
        .map_err(|error| crate::http::api_error(StatusCode::INTERNAL_SERVER_ERROR, error))
}

/// Start a Watch Here session directly on a phone or desktop browser without an active TV
/// (Issue #76). Resolves server-owned sources only, pins the current playhead lease
/// without acquiring it (claiming waits for the browser's first frame), and never spawns
/// ffmpeg until media is actually requested.
#[derive(serde::Deserialize)]
struct WatchInput {
    #[serde(flatten)]
    request: WatchStartRequest,
    device_id: Option<String>,
}

async fn start_watch(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(input): Json<WatchInput>,
) -> Response {
    // One clock for the whole tap: who asks and finding the sources count too.
    let started = tokio::time::Instant::now();
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    if principal.tv.is_some() {
        return crate::http::api_error(
            StatusCode::FORBIDDEN,
            "a TV credential cannot start a browser watch session",
        )
        .into_response();
    }
    let mut request = input.request;
    crate::local::canonical_id(&mut request.media.media_id);
    if let Some(id) = &mut request.media.stream_id {
        crate::local::canonical_id(id);
    }
    let target = input.device_id.as_deref();
    let brain = state.clone();
    crate::profiles::with_room(&brain, target, None, async move {
        state
            .check_playback(
                target,
                &request.media.media_id,
                request.media.season,
                crate::parental::episode_number(request.media.episode, request.media.unit),
                request.media.stream_id.as_deref(),
            )
            .await?;
        let audience = start_audience(
            &state,
            request.audience.take(),
            headers.contains_key("x-velvet-profile"),
        )
        .await?;
        let id = crate::profiles::viewer_for(&audience);
        // Resolve ownership before the idempotency lookup. A retry under a
        // different viewer must never replay the first viewer's session.
        request.audience = Some(audience);
        Ok(viewer::scope(
            id,
            // Keep the large player/resolver future off the task-local wrapper's
            // stack. The database parser also needs headroom during local lookup.
            Box::pin(start_for_viewer(
                state, principal, connect, headers, request, started,
            )),
        )
        .await)
    })
    .await
    .into_response()
}

/// Stands in for the scrapers and debrid accounts in a test of the start
/// itself: the ranking, and what a source opens as (`None` for the real way).
#[cfg(test)]
pub(super) struct Script {
    pub(super) ranked: velvet_proto::StreamResolveResponse,
    /// How long the ranking takes.
    pub(super) ranking: std::time::Duration,
    #[allow(clippy::type_complexity)]
    pub(super) open: Box<
        dyn Fn(
                &StreamCandidate,
            ) -> futures::future::BoxFuture<
                'static,
                Result<crate::http::WatchResolvedSource, crate::http::WatchResolveError>,
            > + Send
            + Sync,
    >,
}

#[cfg(test)]
tokio::task_local! {
    static SCRIPT: Arc<Script>;
}

/// An automatic start of `movie:603` from `script`.
#[cfg(test)]
pub(super) async fn scripted_start(
    state: &Arc<BrainState>,
    script: Script,
) -> (StatusCode, serde_json::Value) {
    let request = serde_json::from_value(json!({
        "media": {"media_id": "movie:603", "kind": "movie", "title": "Film"},
        "screen": {"audio_decode": ["aac"], "containers": ["mp4"], "max_height": 1080}
    }))
    .unwrap();
    let input = WatchInput {
        request,
        device_id: None,
    };
    let start = start_watch(
        State(state.clone()),
        None,
        None,
        HeaderMap::new(),
        Json(input),
    );
    let response = SCRIPT.scope(Arc::new(script), Box::pin(start)).await;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

async fn rank_sources(
    state: &Arc<BrainState>,
    request: StreamResolveRequest,
    bitrate: u16,
) -> anyhow::Result<velvet_proto::StreamResolveResponse> {
    #[cfg(test)]
    if let Ok((ranked, wait)) = SCRIPT.try_with(|s| (s.ranked.clone(), s.ranking)) {
        tokio::time::sleep(wait).await;
        return Ok(ranked);
    }
    state
        .resolve_streams_with_bitrate(request, Some(bitrate))
        .await
}

async fn open_source(
    state: &Arc<BrainState>,
    candidate: Option<&StreamCandidate>,
    stream_id: Option<&str>,
    (media_id, season, episode): (&str, Option<u16>, Option<u16>),
    choice: crate::http::WatchChoice,
) -> Result<crate::http::WatchResolvedSource, crate::http::WatchResolveError> {
    #[cfg(test)]
    if let Some(candidate) = candidate
        && let Ok(opened) = SCRIPT.try_with(|s| (s.open)(candidate))
    {
        return opened.await;
    }
    crate::http::resolve_candidate_for_watch(
        state, candidate, stream_id, media_id, season, episode, choice,
    )
    .await
}

async fn start_for_viewer(
    state: Arc<BrainState>,
    principal: crate::playhead::Principal,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    request: WatchStartRequest,
    started: tokio::time::Instant,
) -> Response {
    let raw_media_id = request.media.media_id.trim();
    if raw_media_id.is_empty() {
        return crate::http::api_error(StatusCode::BAD_REQUEST, "watch requires media.media_id")
            .into_response();
    }
    let idem_key = match request
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
    {
        Some(k) if k.len() > IDEMPOTENCY_KEY_MAX => {
            return crate::http::api_error(StatusCode::BAD_REQUEST, "idempotency_key is too long")
                .into_response();
        }
        other => other.map(str::to_owned),
    };

    if let (Some(ep), Some(unit)) = (request.media.episode, request.media.unit)
        && u32::from(ep) != unit
    {
        return crate::http::api_error(
            StatusCode::BAD_REQUEST,
            "media.episode and media.unit disagree",
        )
        .into_response();
    }
    let req_episode = match (request.media.episode, request.media.unit) {
        (Some(ep), _) => Some(ep),
        (None, Some(0)) => {
            return crate::http::api_error(StatusCode::BAD_REQUEST, "media.unit must be positive")
                .into_response();
        }
        (None, Some(u)) => match u16::try_from(u) {
            Ok(ep) => Some(ep),
            Err(_) => {
                return crate::http::api_error(
                    StatusCode::BAD_REQUEST,
                    "media.unit is out of range",
                )
                .into_response();
            }
        },
        (None, None) => None,
    };

    // Single-flight idempotency keyed by (principal, key).
    let mut idem_guard = None;
    if let Some(key) = idem_key.as_deref() {
        let hash = start_payload_hash(&request);
        let viewer = viewer::current();
        let owned = |session: &Session| {
            session.owner_principal == principal.id
                && crate::profiles::viewer_for(&session.meta.audience) == viewer
        };
        loop {
            match state
                .watch
                .begin_start_idempotency(&principal.id, key, &hash)
            {
                StartIdempotency::Conflict => {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "error": "idempotency_key already used with a different watch request",
                            "code": "IDEMPOTENCY_CONFLICT",
                        })),
                    )
                        .into_response();
                }
                StartIdempotency::Replay(sid) => {
                    if let Some(session) = state.watch.session(&sid) {
                        if !owned(&session) {
                            return not_found();
                        }
                        return Json(session.wire()).into_response();
                    }
                    // The replayed session ended between admission and lookup; clear the stale record and re-enter admission.
                    state.watch.clear_stale_start_key(&principal.id, key, &sid);
                }
                StartIdempotency::Follow(mut rx) => {
                    if rx.wait_for(|v| v.is_some()).await.is_ok()
                        && let Some(Ok(sid)) = rx.borrow().as_ref()
                        && let Some(session) = state.watch.session(sid)
                        && owned(&session)
                    {
                        return Json(session.wire()).into_response();
                    }
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        [(header::RETRY_AFTER, "1")],
                        Json(json!({"error": "concurrent watch start failed; retry"})),
                    )
                        .into_response();
                }
                StartIdempotency::Leader(guard) => {
                    idem_guard = Some(guard);
                    break;
                }
            }
        }
    }

    // Normalize anime franchise/spine coordinates up front so candidate lookup, scraper
    // input, playheads, and a later Throw share the exact concrete part identity.
    let wire_unit =
        crate::plans::anime_wire_unit(&state, raw_media_id, request.media.season, req_episode)
            .await;
    let (wire_media_id, wire_season, wire_episode, wire_work_id, rewritten_part) = match &wire_unit
    {
        Some(unit) => (
            unit.media_id.clone(),
            unit.season,
            unit.episode,
            unit.work_id
                .or_else(|| crate::parse_work_id(&unit.media_id)),
            true,
        ),
        None => (
            raw_media_id.to_string(),
            request.media.season,
            req_episode,
            request
                .media
                .work_id
                .or_else(|| crate::parse_work_id(raw_media_id)),
            false,
        ),
    };

    if rewritten_part
        && let Err(err) = state
            .check_media(&crate::parental::playback_id(
                &wire_media_id,
                wire_season,
                wire_episode,
            ))
            .await
    {
        return err.into_response();
    }
    let audience = request.audience.clone().unwrap_or_default();
    let viewer_id = audience.viewer_id();

    // Snapshot the unit's current playhead lease BEFORE any slow scraping or debrid I/O.
    let existing = match viewer_id.as_deref() {
        Some(viewer) => {
            let key = state
                .db
                .playhead_key(viewer, &wire_media_id, wire_season, wire_episode);
            match state.db.playhead(&key).await {
                Ok(found) => found,
                Err(err) => {
                    return crate::http::api_error(StatusCode::INTERNAL_SERVER_ERROR, err)
                        .into_response();
                }
            }
        }
        None => None,
    };

    // Refuse silent hijacking if a live TV is actively playing this exact unit; client offers Catch.
    if let Some(lease) = existing.as_ref()
        && let Some(owner_device) = lease.owner_device.as_deref()
        && let Some(tv) = state.hub.device(owner_device)
        && tv.online
        && tv
            .now_playing
            .as_ref()
            .and_then(|n| n.playback_id.as_deref())
            == Some(lease.playback_id.as_str())
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!("already playing on {}", tv.name),
                "code": "PLAYING_ELSEWHERE",
                "owner_device": tv.device_id,
                "owner_name": tv.name,
            })),
        )
            .into_response();
    }

    let expected_lease = viewer_id.as_ref().map(|_| velvet_db::LeaseExpectation {
        playback_id: existing.as_ref().map(|p| p.playback_id.clone()),
        epoch: existing.as_ref().map(|p| p.epoch),
        ..Default::default()
    });
    let explicit_start = request.start_secs.filter(|s| s.is_finite() && *s >= 0.0);
    // A phone can send Resume as the episode position. Only the saved file
    // can translate that position into a seek, even when the queue retries.
    let resume_part = if let Some(ep) = wire_episode
        && explicit_start != Some(0.0)
    {
        let season =
            wire_season.or_else(|| velvet_db::is_native_media_id(&wire_media_id).then_some(1));
        match state.db.resume_part(&wire_media_id, season, ep).await {
            Ok(saved) => saved.filter(|part| {
                explicit_start.is_none_or(|s| (s - part.bookmark_secs).abs() <= 1.0)
            }),
            Err(err) => {
                return crate::http::api_error(StatusCode::INTERNAL_SERVER_ERROR, err)
                    .into_response();
            }
        }
    } else {
        None
    };
    let default_start = explicit_start
        .or_else(|| {
            existing
                .as_ref()
                .and_then(|p| p.position_secs)
                .map(|s| s.max(0.0))
        })
        .unwrap_or(0.0);

    let loc = crate::plans::locality(&principal, &headers);
    let screen_bitrate = screen_bitrate_cap(loc == Locality::Lan, request.screen.form);
    let env = Env {
        ffmpeg: state.watch.ffmpeg().await.is_some(),
        locality: loc,
    };
    let explicit_stream_id = request
        .media
        .stream_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut title = wire_unit
        .as_ref()
        .and_then(|u| u.title.clone())
        .or_else(|| {
            request
                .media
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        });
    let mut kind = if let Some(unit) = wire_unit.as_ref() {
        if unit.is_movie {
            MediaKind::Movie
        } else {
            MediaKind::Anime
        }
    } else {
        request
            .media
            .kind
            .unwrap_or_else(|| infer_media_kind(&wire_media_id, wire_season, wire_episode))
    };

    // Build candidate list: explicit stream_id (1 exact print bound to this title unit,
    // including addon tickets) OR browser-ranked shortlist (<= 3).
    enum CandidateChoice {
        Ticketed(String),
        Resolved {
            candidate: Box<StreamCandidate>,
            over_cap: bool,
        },
    }
    let playback_prefs = crate::household::load_playback_prefs(&state)
        .await
        .unwrap_or_default();
    let resolve_pref_audio = match playback_prefs
        .audio_lang
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "original" | "device_default" => None,
        raw => crate::subtitles::normalize_lang_code(raw),
    };
    let resolve_pref_sub = match playback_prefs
        .subtitle_lang
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "device_default" => None,
        raw => crate::subtitles::normalize_lang_code(raw),
    };

    let mut skipped_heavy_for_form = false;
    let mut resolved_audio = None;
    let mut automatic_tracks = None;
    // What ranking ruled sources out for, and whether all of it is explained.
    let mut ranked_out: Option<Unmet> = None;
    let mut explained = true;
    let choices: Vec<CandidateChoice> = if let Some(stream_id) = explicit_stream_id {
        let mut targets = vec![(wire_media_id.as_str(), wire_season, wire_episode)];
        if rewritten_part {
            targets.push((raw_media_id, request.media.season, req_episode));
        }
        let Some(entry) = state.watch.lookup_candidate(stream_id, &targets) else {
            return crate::http::coded_error(
                StatusCode::GONE,
                "PLAYBACK_EXPIRED",
                "selected stream expired",
                Some("Open Choose Source again to refresh available streams."),
            )
            .into_response();
        };
        if title.is_none() && !entry.title.trim().is_empty() {
            title = Some(entry.title);
        }
        if !rewritten_part {
            kind = entry.kind;
        }
        if velvet_plugins::PluginHost::is_playback_stream(&entry.candidate.id) {
            vec![CandidateChoice::Ticketed(entry.candidate.id)]
        } else {
            vec![CandidateChoice::Resolved {
                candidate: Box::new(entry.candidate),
                over_cap: false,
            }]
        }
    } else {
        // When a franchise coordinate was rewritten to a concrete spine part, never carry
        // stale parent franchise IMDb/TMDb IDs into the scraper; look them up for the part.
        let mut ids = if rewritten_part {
            velvet_proto::ExternalIds::default()
        } else {
            request.media.ids.clone().unwrap_or_default()
        };
        if ids.imdb.is_none() || ids.tmdb.is_none() {
            let (imdb, tmdb) = state.imdb_and_tmdb_for_media(&wire_media_id).await;
            if ids.imdb.is_none() {
                ids.imdb = imdb;
            }
            if ids.tmdb.is_none() {
                ids.tmdb = tmdb;
            }
        }
        if title.is_none()
            && let Some(wid) = wire_work_id
            && let Ok(Some(work)) = state.db.get_work(wid).await
        {
            title = Some(work.canonical_title);
        }
        let resolve_req = StreamResolveRequest {
            media_id: wire_media_id.clone(),
            ids,
            kind,
            title: title.clone().unwrap_or_default(),
            year: if rewritten_part {
                None
            } else {
                request.media.year
            },
            season: wire_season,
            episode: wire_episode,
            device_id: None,
            preferred_audio_lang: resolve_pref_audio,
            preferred_subtitle_lang: resolve_pref_sub.clone(),
            original_language: None,
            work_id: wire_work_id,
            unit: wire_episode.map(u32::from),
            audio_mode: request.media.audio_mode.clone(),
            screen: Some(request.screen.clone()),
        };
        let resolved = match rank_sources(&state, resolve_req.clone(), screen_bitrate).await {
            Ok(resp) => resp,
            Err(err) => {
                return crate::http::api_error(StatusCode::BAD_GATEWAY, err).into_response();
            }
        };
        let tracks = AutomaticTracks::for_resolve(
            &state,
            resolve_req.clone(),
            &resolved,
            crate::preflight::wants_dialogue_subtitles(&playback_prefs),
        )
        .await;
        resolved_audio = resolved.preferred_audio_lang.clone();
        skipped_heavy_for_form = matches!(
            request.screen.form,
            Some(velvet_proto::ScreenForm::Phone | velvet_proto::ScreenForm::Tablet)
        ) && resolved
            .candidates
            .iter()
            .any(|c| c.cached && (c.veto & velvet_ranker::VETO_OVER_LINK) != 0);
        // Ranking already knows the tracks of a file opened before.
        let (ranks, out): (Vec<_>, Vec<_>) = resolved
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| c.cached && c.veto & velvet_ranker::VETO_NO_TARGET_SUB_OR_AUDIO != 0)
            .unzip();
        if !out.is_empty() {
            let reasons = tracks.ranked_out(&state, &resolve_req, &out).await;
            for ((rank, c), unmet) in ranks.iter().zip(&out).zip(reasons) {
                ranked_out.get_or_insert_default().add(unmet);
                let requirement = tracks.describe(unmet);
                explained &= requirement.is_some();
                tracing::info!(
                    tmdb = crate::parse_tmdb_id(&wire_media_id),
                    rank = rank + 1,
                    source = source_kind(c),
                    requirement = requirement.as_deref().unwrap_or("an understood language"),
                    "watch here skipped a source: known tracks miss the viewer's languages"
                );
            }
        }
        let queue = automatic_queue(&resolved, &request.screen, env.ffmpeg);
        if queue.is_empty() && (resolved.auto_fallback_indices.is_some() || ranked_out.is_some()) {
            // Exact matching can also hold back sources that fit, and then
            // the languages aren't why nothing plays.
            let cached = || resolved.candidates.iter().filter(|c| c.cached);
            let unmet = ranked_out
                .filter(|_| !cached().any(|c| c.veto == 0 && c.score > 0))
                .unwrap_or_default();
            let all = explained
                && cached().all(|c| c.veto & velvet_ranker::VETO_NO_TARGET_SUB_OR_AUDIO != 0);
            return no_matching_source(&tracks, unmet, all).into_response();
        }
        automatic_tracks = Some(tracks);
        queue
            .into_iter()
            .map(|c| {
                let over_cap = (c.veto & velvet_ranker::VETO_OVER_LINK) != 0;
                if velvet_plugins::PluginHost::is_playback_stream(&c.id) {
                    CandidateChoice::Ticketed(c.id)
                } else {
                    CandidateChoice::Resolved {
                        candidate: Box::new(c),
                        over_cap,
                    }
                }
            })
            .collect()
    };

    if choices.is_empty() {
        return crate::http::coded_error(
            StatusCode::NOT_FOUND,
            "NO_SOURCE",
            "No ready source for this title.",
            Some("Check your stream providers or open Choose Source."),
        )
        .into_response();
    }

    let is_anime = kind == MediaKind::Anime || crate::plans::is_anime_media(&wire_media_id);
    let preferred_audio_lang = if resolved_audio.is_some() {
        resolved_audio
    } else {
        crate::plans::resolve_preferred_audio_lang(
            &state,
            Some(&wire_media_id),
            wire_work_id,
            is_anime,
            request.media.audio_mode.as_deref(),
            None,
            &playback_prefs,
        )
        .await
    };
    let track_hints = crate::plans::CatchTrackHints {
        tv_audio_track: None,
        preferred_subtitle_lang: None,
        subtitles_off: playback_prefs.subtitle_default == "off",
        is_anime,
        preferred_audio_lang,
    };

    struct PlannedCandidate {
        start_secs: f64,
        source: SourceRecord,
        admission: crate::http::Admission,
        probed: Option<Arc<ProbedSource>>,
        facts: Option<lanes::SourceFacts>,
        plan: LanePlan,
        reservation: Option<crate::debrid_play::Reservation>,
        /// The hold on the relay of a relayed addon stream: the session's,
        /// if this candidate becomes one. Dropped with a candidate that
        /// does not, which gives it back.
        addon_hold: Option<velvet_plugins::RelayHold>,
        over_cap: bool,
    }

    let mut winner: Option<PlannedCandidate> = None;
    let mut fallback_handoff: Option<PlannedCandidate> = None;
    let mut attempts = Attempts::new(started);
    let mut last_error: Option<crate::http::ApiError> = None;
    let mut queue = SourceQueue::default();
    let mut skipped = std::collections::HashSet::new();

    let selection = if explicit_stream_id.is_some() {
        crate::http::WatchChoice::Manual
    } else {
        crate::http::WatchChoice::Automatic(wire_work_id)
    };
    for (place, choice) in choices.iter().enumerate() {
        if attempts.spent(tokio::time::Instant::now()) {
            attempts.unopened = true;
            break;
        }
        // The addon behind a ticketed source: failures are judged per addon.
        let addon = match choice {
            CandidateChoice::Ticketed(id) => velvet_plugins::PluginHost::playback_stream_addon(id),
            CandidateChoice::Resolved { .. } => None,
        };
        let debrid = match choice {
            CandidateChoice::Resolved { candidate, .. } => candidate.debrid_provider.as_deref(),
            _ => None,
        };
        let ticket = matches!(choice, CandidateChoice::Ticketed(_));
        if explicit_stream_id.is_none()
            && ((ticket && !attempts.may_open_ticket(place))
                || debrid.is_some_and(|d| skipped.contains(d))
                || !queue.admit(addon))
        {
            attempts.unopened = true;
            continue;
        }
        let replace_by = attempts.replace_by();
        attempts.open(ticket);
        // A start on an addon's stream is answered by one deadline, as a
        // TV's play is: what the resolve leaves of it is what a look at the
        // file may take. A replacement has what is left of the tap's.
        let answer_by = tokio::time::Instant::now() + crate::addon_media::PLAY_DEADLINE;
        let answer_by = replace_by.map_or(answer_by, |by| by.min(answer_by));
        // Always resolve through `resolve_candidate_for_watch` so file selection (`file_key`)
        // and Brain's LAN egress route reservation (`debrid_routes`) are enforced consistently.
        let (candidate, stream_id, over_cap) = match choice {
            CandidateChoice::Ticketed(id) => (None, Some(id.as_str()), false),
            CandidateChoice::Resolved {
                candidate,
                over_cap,
            } => (Some(&**candidate), None, *over_cap),
        };
        let start_secs = match &resume_part {
            Some(saved)
                if candidate.map(|c| c.id.as_str()).or(stream_id)
                    == Some(saved.candidate_id.as_str()) =>
            {
                saved.start_secs
            }
            Some(_) => 0.0,
            None => default_start,
        };
        let Some(resolved) = finish_by(
            replace_by,
            open_source(
                &state,
                candidate,
                stream_id,
                (&wire_media_id, wire_season, wire_episode),
                selection,
            ),
        )
        .await
        else {
            attempts.unopened = true;
            break;
        };
        let (source, reservation, addon_hold, admission) = match resolved {
            Ok(out) => {
                queue.resolved(addon);
                let source_id = uuid::Uuid::new_v4().simple().to_string();
                let record = SourceRecord::from_origin(
                    source_id,
                    out.source.origin,
                    out.source.filename,
                    out.source.size_bytes,
                    out.source.info_hash,
                    out.source.file_key,
                    (Some(wire_media_id.clone()), wire_season, wire_episode),
                );
                (record, out.reservation, out.addon_hold, out.admission)
            }
            Err(err) => {
                // A source picked by hand never falls through to another: it
                // reports its own error. In an automatic queue the failure's
                // own meaning decides (never its HTTP status): stop, skip the
                // addon's other sources, or allow it one more.
                if explicit_stream_id.is_some() || queue.failed(addon, err.fallback) {
                    return crate::http::playback_error_for_viewer(&state, &headers, err.error)
                        .await
                        .into_response();
                }
                if let Some(fields) = err.error.2.as_ref()
                    && fields["skip_provider"] == true
                    && let Some(id) = fields["provider"].as_str().or(debrid)
                {
                    skipped.insert(id.to_owned());
                }
                // What stopped a whole provider is worth more to the viewer
                // than what was wrong with one source after it.
                let provider_failed = |e: &crate::http::ApiError| {
                    e.2.as_ref().is_some_and(|f| f["skip_provider"] == true)
                };
                if !last_error.as_ref().is_some_and(provider_failed) {
                    last_error = Some(err.error);
                }
                continue;
            }
        };

        match finish_by(replace_by, state.watch.upstream_allowed(&source)).await {
            Some(true) => {}
            Some(false) => {
                attempts.unopened = true;
                continue;
            }
            None => {
                attempts.unopened = true;
                break;
            }
        }
        // One resolve per tap (`docs/AIOSTREAMS.md`, section 5). A stream
        // the brain relays from an addon has been paid for by now: the
        // resolve may have cost its owner an indexer download, and the next
        // source of that addon would cost another. A timeout or browser
        // incompatibility allows hand-off. A proven language conflict only
        // moves on to sources that cost nothing ([`Attempts`]). The viewer's
        // own debrid is relayed the same way, and isn't an addon's ticket.
        let relayed = source.addon_relay().is_some();
        let probed = if relayed {
            // With under a second left to answer in, no look is started.
            let left = answer_by.saturating_duration_since(tokio::time::Instant::now());
            if left < std::time::Duration::from_secs(1) {
                None
            } else {
                crate::plans::probe_source_by(&state, &source, Some(answer_by)).await
            }
        } else {
            finish_by(
                replace_by,
                crate::plans::probe_source_for_watch(&state, &source, start_secs <= 0.5),
            )
            .await
            .flatten()
        };
        if let (Some(requirements), Some(probe)) = (&automatic_tracks, &probed) {
            let checked = finish_by(
                replace_by,
                requirements.unmet(&state, &source, &probe.facts),
            )
            .await;
            let Some(unmet) = checked else {
                // Out of time before its sidecars could settle it.
                state.watch.discard_probed_span(&source.source_id);
                attempts.unopened = true;
                break;
            };
            if let Some(unmet) = unmet {
                state.watch.discard_probed_span(&source.source_id);
                tracing::info!(
                    tmdb = crate::parse_tmdb_id(&wire_media_id),
                    position = place + 1,
                    source = candidate.map_or("addon", source_kind),
                    requirement = requirements
                        .describe(unmet)
                        .as_deref()
                        .unwrap_or("the original audio"),
                    "watch here refused a source: its tracks miss the viewer's languages"
                );
                attempts.refuse(unmet);
                continue;
            }
        }
        state.watch.remember_source(source.clone());
        let facts = probed
            .as_deref()
            .map(|probe| select_browser_audio(probe, &track_hints, automatic_tracks.as_ref()));
        let plan = match &facts {
            Some(facts) => {
                let mut plan = lanes::plan_lane(facts, &request.screen, &env, request.night_mix);
                if let Lane::Direct { .. } = plan.lane {
                    plan.lane = Lane::Direct {
                        via: DirectVia::Brain,
                    };
                }
                if let Lane::Remux { playlist, .. } = &mut plan.lane
                    && probed
                        .as_ref()
                        .and_then(|p| p.keyframes_ms.as_ref())
                        .is_none()
                {
                    *playlist = PlaylistKind::Event;
                }
                if matches!(plan.lane, Lane::Sibling { .. }) {
                    plan = LanePlan {
                        lane: Lane::Handoff,
                        handoff_reason: plan
                            .handoff_reason
                            .or(Some(velvet_proto::HandoffReason::IncompatibleMedia)),
                        truth: plan.truth,
                        print: plan.print,
                        mime: None,
                    };
                }
                plan
            }
            None => LanePlan {
                lane: Lane::Handoff,
                handoff_reason: Some(velvet_proto::HandoffReason::IncompatibleMedia),
                truth: lanes::handoff_truth(&request.screen),
                print: String::new(),
                mime: None,
            },
        };
        let is_browser_playable = matches!(plan.lane, Lane::Direct { .. } | Lane::Remux { .. });
        let candidate_plan = PlannedCandidate {
            start_secs,
            source,
            admission,
            probed,
            facts,
            plan,
            reservation,
            addon_hold,
            over_cap,
        };
        if !is_browser_playable {
            tracing::debug!(
                tmdb = crate::parse_tmdb_id(&wire_media_id),
                position = place + 1,
                source = candidate.map_or("addon", source_kind),
                requirement = "playable in this browser",
                reason = ?candidate_plan.plan.handoff_reason,
                "watch here source needs another player"
            );
        }
        if is_browser_playable || relayed {
            winner = Some(candidate_plan);
            break;
        }
        state
            .watch
            .discard_probed_span(&candidate_plan.source.source_id);
        let upgrades_to_ffmpeg_missing = fallback_handoff.as_ref().is_some_and(|prev| {
            prev.plan.handoff_reason != Some(velvet_proto::HandoffReason::FfmpegMissing)
                && candidate_plan.plan.handoff_reason
                    == Some(velvet_proto::HandoffReason::FfmpegMissing)
        });
        if fallback_handoff.is_none() || upgrades_to_ffmpeg_missing {
            fallback_handoff = Some(candidate_plan);
        }
    }

    let Some(mut chosen) = winner.or(fallback_handoff) else {
        // A source that failed to open was never looked at, and its error can
        // be one the viewer has to act on. A refusal doesn't hide it.
        if let Some(err) = last_error {
            return crate::http::playback_error_for_viewer(&state, &headers, err)
                .await
                .into_response();
        }
        if let (Some(mut unmet), Some(tracks)) = (attempts.refused, &automatic_tracks) {
            unmet.add(ranked_out.unwrap_or_default());
            let all = explained && !attempts.unopened;
            return no_matching_source(tracks, unmet, all).into_response();
        }
        return crate::http::coded_error(
            StatusCode::NOT_FOUND,
            "NO_SOURCE",
            "No ready source could be opened for this title.",
            Some("Open Choose Source to pick a copy manually."),
        )
        .into_response();
    };
    if explicit_stream_id.is_none()
        && matches!(chosen.plan.lane, Lane::Direct { .. } | Lane::Remux { .. })
    {
        if chosen.over_cap {
            chosen.plan.truth = replace_truth_lead(&chosen.plan.truth, "Heavy print");
        } else if skipped_heavy_for_form {
            let lead = match request.screen.form {
                Some(velvet_proto::ScreenForm::Phone) => "Sized for this phone",
                Some(velvet_proto::ScreenForm::Tablet) => "Sized for this tablet",
                _ => "Same print",
            };
            chosen.plan.truth = replace_truth_lead(&chosen.plan.truth, lead);
        }
    }

    let playback_id = uuid::Uuid::new_v4().simple().to_string();
    let source = match &chosen.facts {
        Some(facts) => chosen.source.with_facts(facts),
        None => chosen.source,
    };
    let subtitle_line = match (wire_season, wire_episode) {
        (Some(s), Some(e)) => Some(format!("S{s} E{e}")),
        (None, Some(e)) => Some(format!("Episode {e}")),
        _ => None,
    };
    let duration_secs = chosen
        .probed
        .as_ref()
        .and_then(|p| p.facts.duration_ms)
        .map(|ms| ms as f64 / 1000.0);
    let audio_channels = chosen.facts.as_ref().and_then(|f| f.main_audio?.channels);
    // Auto-prefer English subtitles on direct playback when the selected audio
    // track is non-English (e.g., Japanese anime), falling back to the title's original
    // language when the audio track is untagged. Keeps subs off by default for English audio.
    let preferred_subtitle_lang = match resolve_pref_sub {
        Some(lang) => Some(lang),
        None => {
            resolve_preferred_subtitle_lang(
                &state,
                Some(&wire_media_id),
                wire_work_id,
                chosen.facts.as_ref(),
            )
            .await
        }
    };
    let direct_peer =
        crate::http::peer_ip(connect.as_ref()).filter(|_| !crate::http::forwarded(&headers));
    let sync_peer = crate::http::direct_lan_sync_peer(&state, connect.as_ref(), &headers);
    let caller_owner = principal.enrolled().then_some(principal.id.as_str());
    // A defect can be reported while probing this file or trying another
    // browser lane. Recheck the actual winner before creating a session.
    if let Err(err) = chosen.admission.check(&state).await {
        state.watch.discard_probed_span(&source.source_id);
        return err.into_response();
    }
    // Commit the debrid lease BEFORE publishing the session so eviction or shutdown can never miss it.
    let debrid_lease = chosen.reservation.map(|reservation| {
        let lease_id = reservation.commit_owned(
            &crate::debrid_play::Viewer {
                peer: direct_peer,
                media_id: Some(&wire_media_id),
                season: wire_season,
                episode: wire_episode,
            },
            Some(&playback_id),
            false,
            caller_owner,
        );
        super::DebridLease::new(state.preflight.debrid_routes.clone(), lease_id)
    });
    let session = match admit_session(
        &state,
        NewSession {
            source,
            plan: chosen.plan,
            keyframes_ms: chosen.probed.as_ref().and_then(|p| p.keyframes_ms.clone()),
            cue_index: chosen.probed.as_ref().and_then(|p| p.cue_index.clone()),
            start_secs: chosen.start_secs,
            meta: SessionMeta {
                title: title.unwrap_or_else(|| wire_media_id.clone()),
                subtitle: subtitle_line,
                artwork: None,
                media_id: wire_media_id.clone(),
                season: wire_season,
                display_season: None,
                episode: wire_episode,
                audience,
                from_device: None,
                from_name: None,
                from_playback_id: None,
                duration_secs,
                preferred_subtitle_lang,
                subtitles_off: track_hints.subtitles_off,
                expected_lease,
            },
            owner_principal: principal.id.clone(),
            playback_id: playback_id.clone(),
            audio_channels,
            debrid_lease,
            addon_hold: chosen.addon_hold,
        },
    )
    .await
    {
        Ok(session) => session,
        Err(err) => return err.into_response(),
    };
    session.set_sync_peer(sync_peer);
    state.watch.spawn_reaper();
    let prefer_stream = screen_prefers_mse_stream(&request.screen);
    state.watch.preignite(&session, prefer_stream);
    if let Some(guard) = idem_guard {
        guard.finish(session.sid.clone());
    }
    let wire = session.wire();
    if accepts_framed_watch_stream(&headers)
        && prefer_stream
        && matches!(session.lane(), Lane::Remux { .. })
    {
        return framed_watch_stream_response(&state, &session, &wire);
    }
    Json(wire).into_response()
}

async fn timing_wire(state: &BrainState, session: &Arc<Session>, peer: Option<IpAddr>) -> Response {
    let mut wire = full_wire(session).await;
    let subs = session.subtitles.lock().unwrap();
    state.watch.speech.inventory(
        &session.source,
        Some(&session.sid),
        peer,
        wire.audio_index,
        session.subtitle_index(),
        &subs.entries,
        &mut wire.subtitles,
    );
    wire.auto_subtitle = state
        .watch
        .speech
        .ranked(&wire.subtitles, wire.auto_subtitle)
        .or(wire.auto_subtitle);
    Json(wire).into_response()
}

async fn session_info(
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    State(state): State<Arc<BrainState>>,
    Extension(session): Extension<Arc<Session>>,
) -> Response {
    // Subtitles are looked up once, on the first ask (never on the catch path).
    session.ensure_subtitles(&state).await;
    timing_wire(
        &state,
        &session,
        crate::http::direct_peer(connect.as_ref(), &headers),
    )
    .await
}

/// The wire session with whatever subtitle list it already has.
pub(crate) async fn full_wire(session: &Arc<Session>) -> WatchSession {
    session.wire()
}

/// Mint the path-scoped `HttpOnly; SameSite=Strict` cookie for this session's media.
async fn lease_cookie(Extension(session): Extension<Arc<Session>>, headers: HeaderMap) -> Response {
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
    Extension(session): Extension<Arc<Session>>,
    Extension(principal): Extension<crate::playhead::Principal>,
    body: Option<Json<WatchClaimRequest>>,
) -> Response {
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
    Extension(session): Extension<Arc<Session>>,
    body: Option<Json<WatchReleaseRequest>>,
) -> Response {
    let request = body.map(|Json(b)| b).unwrap_or_default();
    let lease: Option<WatchLeaseState> = if request.undo && session.meta.from_device.is_some() {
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
async fn handoff(Extension(session): Extension<Arc<Session>>) -> Response {
    let ticket = session.mint_ticket();
    Json(HandoffTicket {
        url: format!("/api/v1/watch/{}/file?c={ticket}", session.sid),
        expires_in: super::TICKET_TTL.as_secs(),
        players: PLAYERS.iter().map(|p| (*p).to_string()).collect(),
    })
    .into_response()
}

async fn handoff_revoke(Extension(session): Extension<Arc<Session>>) -> Response {
    session.revoke_tickets();
    StatusCode::NO_CONTENT.into_response()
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
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    State(state): State<Arc<BrainState>>,
    Extension(session): Extension<Arc<Session>>,
    Json(request): Json<AudioRequest>,
) -> Response {
    match state
        .watch
        .set_audio(
            &session,
            request.night,
            request.audio_index,
            request.position_secs,
        )
        .await
    {
        Ok(_) => {
            timing_wire(
                &state,
                &session,
                crate::http::direct_peer(connect.as_ref(), &headers),
            )
            .await
        }
        Err(err) => error_reply(err),
    }
}

/// The viewer is playing again: an event session parked by idle teardown (or one the
/// viewer moved far within) restarts at `position_secs`. The reply's `url` carries a new
/// revision and `offset_secs` maps the fresh playlist's zero to that title time.
async fn resume(
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    State(state): State<Arc<BrainState>>,
    Extension(session): Extension<Arc<Session>>,
    body: Option<Json<ResumeRequest>>,
) -> Response {
    let request = body.map(|Json(b)| b).unwrap_or_default();
    session.touch_seen();
    state
        .watch
        .reposition(&session, request.position_secs)
        .await;
    timing_wire(
        &state,
        &session,
        crate::http::direct_peer(connect.as_ref(), &headers),
    )
    .await
}

async fn end(
    State(state): State<Arc<BrainState>>,
    Extension(session): Extension<Arc<Session>>,
) -> Response {
    state.watch.end_session(&session.sid).await;
    StatusCode::NO_CONTENT.into_response()
}

// ---------------------------------------------------------------- loopback

/// The loopback relay `ffmpeg` reads from: `/src/{sid}?k=<token>`, ranged.
pub(crate) fn loopback_router(service: Weak<WatchService>) -> Router {
    Router::new().route(
        "/src/{sid}",
        get(
            move |Path(sid): Path<String>,
                  RawQuery(query): RawQuery,
                  method: Method,
                  headers: HeaderMap| {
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
                    let range = match crate::local::stream::request_range(&headers) {
                        Ok(range) => range,
                        Err(proxy::Unsatisfiable) => {
                            return proxy::unsatisfiable(session.source.size_bytes);
                        }
                    };
                    // ffmpeg's reads are not viewer consumption: no idle renewal here.
                    let head = method == Method::HEAD;
                    let superseded = (!head && service.tuning().fast_ffmpeg_probe)
                        .then(|| session.begin_loopback_read());
                    let grace_after_probed = session.start_secs() > 0.5;
                    let relay = service.relays.subscribe();
                    let response = proxy::relay_cached(
                        proxy::RelayCtx {
                            supervised_reader: true,
                            ..service.relay_ctx_for(&session)
                        },
                        &session.source,
                        &session.read_cache,
                        range,
                        head,
                        "application/octet-stream",
                        grace_after_probed,
                        superseded,
                        move |_| {
                            let _ = &relay;
                        },
                    )
                    .await;
                    if head {
                        response
                    } else {
                        proxy::pace_response(
                            response,
                            session.pace_rx(),
                            service.shutdown_rx(),
                            session.cancel_rx(),
                            proxy::PACE_TRICKLE_INTERVAL,
                        )
                    }
                }
            },
        ),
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

    fn subtitle_index(&self) -> Option<&Arc<crate::preflight::cues::CueIndex>> {
        self.cue_index
            .as_ref()
            .or_else(|| self.tx3g.get()?.as_ref())
    }

    /// Look up external/sidecar subtitles for the session's title once (OpenSubtitles + addons),
    /// appending them after any embedded MKV tracks seeded at session creation without shifting IDs.
    pub(crate) async fn ensure_subtitles(&self, state: &Arc<BrainState>) {
        if self
            .subtitles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .externals_loaded
        {
            return;
        }
        let _gate = self.subtitles_gate.lock().await;
        if self
            .subtitles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .externals_loaded
        {
            return;
        }
        if self.cue_index.is_none() && self.source.demuxer() == "mov" && self.tx3g.get().is_none() {
            let index = self
                .tx3g
                .get_or_init(|| async {
                    let p = crate::plans::probe_source(state, &self.source).await?;
                    crate::subsync::speech::mp4_index(state, &self.source, &p).await
                })
                .await;
            if let Some(idx) = index {
                let mut subs = self.subtitles.lock().unwrap();
                if subs.entries.is_empty() {
                    *subs = super::seed_embedded_subtitles(Some(idx));
                }
            }
        }
        let preferred = self.meta.preferred_subtitle_lang.as_deref();
        let (found, preferred_tracks, sidecars) = match self.source.origin() {
            SourceOrigin::Local(_) | SourceOrigin::Adapter { .. } => (
                crate::playhead::session_subtitles(state, self).await,
                Vec::new(),
                true,
            ),
            // The ordinary search by title, for a relayed addon stream too:
            // it has no sidecar files, and neither search leases a subtitle
            // sync for a source without a URL.
            SourceOrigin::Http { .. } | SourceOrigin::Addon { .. } => {
                let (found, preferred_tracks) = tokio::join!(
                    crate::playhead::session_subtitles(state, self),
                    preferred_session_subtitles(state, self),
                );
                (found, preferred_tracks, false)
            }
        };
        // Never cache a transient provider error as an empty list permanently; leave
        // `externals_loaded = false` so a follow-up `GET /api/v1/watch/{sid}` retries cleanly,
        // while any embedded MKV tracks remain published and playable throughout.
        let Some(mut found) = found else {
            return;
        };
        found.extend(preferred_tracks);
        sort_subtitles(&mut found, preferred);
        let mut subs = self.subtitles.lock().unwrap_or_else(|e| e.into_inner());
        for sub in found {
            let id = subs.next_id();
            subs.entries
                .push(super::make_external_sub_entry(id, sub, sidecars));
        }
        subs.externals_loaded = true;
    }

    /// Subtitle `id` as WebVTT on this session's timeline (or title-time windowed WebVTT when `from_secs` is given).
    pub(crate) async fn subtitle_vtt(
        &self,
        state: &Arc<BrainState>,
        id: u32,
        from_secs: Option<f64>,
        hls_seg: Option<u32>,
        variant: Option<&str>,
    ) -> Option<String> {
        let model = if let Some(v) = variant {
            Some(
                state
                    .watch
                    .speech
                    .variant(v, &self.source, Some(&self.sid), id, None)?,
            )
        } else {
            None
        };
        let (entry, siblings) = {
            let slot = self.subtitles.lock().unwrap_or_else(|e| e.into_inner());
            let picked = slot.by_id(id)?.clone();
            let sibs: Vec<ExternalSubtitle> = match &picked.kind {
                super::SessionSubKind::External(ext) => slot
                    .entries
                    .iter()
                    .filter_map(|e| {
                        if e.id == id {
                            return None;
                        }
                        let super::SessionSubKind::External(other) = &e.kind else {
                            return None;
                        };
                        if crate::subtitles::normalize_lang_code(&other.language)
                            == crate::subtitles::normalize_lang_code(&ext.language)
                        {
                            Some((**other).clone())
                        } else {
                            None
                        }
                    })
                    .collect(),
                super::SessionSubKind::Embedded { .. } => Vec::new(),
            };
            (picked, sibs)
        };

        if let super::SessionSubKind::Embedded { track_slot, .. } = entry.kind {
            return self
                .embedded_subtitle_vtt(state, track_slot, from_secs, hls_seg, model)
                .await;
        }

        let super::SessionSubKind::External(subtitle) = entry.kind else {
            return None;
        };
        let vtt_title_time =
            external_title_vtt(state, &self.source, &subtitle, &siblings, variant).await?;

        // Windowed client requests (`?from=`) always receive title-time WebVTT with a complete NOTE
        // so the browser's single TextTrack engine can rebase across offset changes without refetching.
        if from_secs.is_some() {
            let dur = self.meta.duration_secs.unwrap_or(14_400.0).max(0.0);
            let note = format!("NOTE velvet from=0.000 until={dur:.3} complete=1");
            return Some(super::subtitle_text::add_vtt_header_line(
                &vtt_title_time,
                &note,
            ));
        }

        let offset_ms = (self.offset_secs() * 1000.0).round() as i64;
        if offset_ms > 0 {
            let cues = crate::subtitle_merge::parse_webvtt(&vtt_title_time);
            Some(crate::subtitle_merge::format_webvtt(&cues, offset_ms))
        } else {
            Some(vtt_title_time)
        }
    }

    async fn embedded_subtitle_vtt(
        &self,
        state: &Arc<BrainState>,
        track_slot: usize,
        from_secs: Option<f64>,
        hls_seg: Option<u32>,
        model: Option<crate::subsync::align::Model>,
    ) -> Option<String> {
        let index = self.subtitle_index()?;
        let src = super::SubSource {
            source: &self.source,
            cue_index: index,
        };
        let offset_ms = (self.offset_secs() * 1000.0).round() as i64;
        embedded_window_vtt(
            state,
            src,
            track_slot,
            self.meta.duration_secs,
            self.start_secs(),
            from_secs,
            hls_seg,
            offset_ms,
            model,
        )
        .await
    }
}

/// Shared preferred-subtitle-language decision for both Watch Here and direct-play TVs.
pub(crate) async fn resolve_preferred_subtitle_lang(
    state: &Arc<BrainState>,
    media_id: Option<&str>,
    work_id: Option<i64>,
    facts: Option<&super::lanes::SourceFacts>,
) -> Option<String> {
    let audio_lang = facts.and_then(|facts| {
        let main = facts.main_audio?;
        facts
            .audio_tracks
            .iter()
            .enumerate()
            .find(|(ordinal, t)| t.stream_index.unwrap_or(*ordinal) == main.index)
            .and_then(|(_, t)| t.lang.as_deref())
            .and_then(crate::subtitles::normalize_lang_code)
    });
    let effective_audio_lang = match audio_lang {
        Some(lang) => Some(lang),
        None => {
            let from_media = match media_id {
                Some(mid) if !mid.is_empty() => state.original_language_for_media(mid).await,
                _ => None,
            };
            match from_media {
                Some(lang) => Some(lang),
                None => match work_id {
                    Some(wid) => state
                        .db
                        .get_work(wid)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|w| w.original_lang)
                        .and_then(|l| crate::subtitles::normalize_lang_code(&l)),
                    None => None,
                },
            }
        }
    };
    effective_audio_lang
        .filter(|lang| lang != "en")
        .map(|_| "en".to_string())
}

/// Shared external/local subtitle WebVTT renderer (title-time) for Watch Here and direct-play TVs.
pub(crate) async fn external_title_vtt(
    state: &Arc<BrainState>,
    source: &super::SourceRecord,
    subtitle: &ExternalSubtitle,
    siblings: &[ExternalSubtitle],
    variant: Option<&str>,
) -> Option<String> {
    let sidecar = match source.origin() {
        SourceOrigin::Local(local) => {
            Some(crate::local::stream::watch_subtitle(state, local, subtitle).await?)
        }
        SourceOrigin::Adapter { source, adapters }
            if subtitle.url.starts_with("/api/v1/adapters/subs/") =>
        {
            Some(
                crate::adapters::proxy::fetch_watch_subtitle(state, adapters, source, subtitle)
                    .await?,
            )
        }
        // No sidecar: the subtitle is fetched from the provider that
        // listed it. (A relayed addon stream never has a sidecar.)
        SourceOrigin::Adapter { .. } | SourceOrigin::Http { .. } | SourceOrigin::Addon { .. } => {
            None
        }
    };
    if let Some(bytes) = sidecar {
        let raw = String::from_utf8(bytes).ok()?;
        return Some(super::subtitle_text::to_webvtt(raw.as_bytes(), "text/vtt").unwrap_or(raw));
    }
    let filename = subtitle
        .url
        .rsplit('/')
        .next()?
        .split('?')
        .next()?
        .to_string();
    let (mut mime, mut bytes) = state.subtitles.fetch_file(&filename).await.ok()??;
    if let Some(v) = variant {
        state.watch.speech.verify_bytes(v, &bytes)?;
    }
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
    if let Some(v) = variant {
        return hls::to_webvtt(&state.watch.speech.retime(v, &mime, &bytes)?, &mime);
    }
    hls::to_webvtt(&bytes, &mime)
}

/// Shared embedded MKV windowed WebVTT renderer (identical between Watch Here and direct-play TVs).
/// Coverage (`NOTE velvet from= until= complete=`) advances strictly across contiguous complete
/// windows; failed or budget-exceeded windows never falsely mark an interval as covered.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn embedded_window_vtt(
    state: &Arc<BrainState>,
    src: super::SubSource<'_>,
    track_slot: usize,
    duration_secs: Option<f64>,
    default_start_secs: f64,
    from_secs: Option<f64>,
    hls_seg: Option<u32>,
    offset_ms: i64,
    model: Option<crate::subsync::align::Model>,
) -> Option<String> {
    let track = src.cue_index.tracks.get(track_slot)?;
    let codec = track.sub.codec;
    let codec_private = track.codec_private.as_deref();
    let last_cue_secs = track
        .events
        .last()
        .map(|e| (e.start_ms.saturating_add(e.dur_ms.unwrap_or(4_000)) as f64) / 1000.0)
        .unwrap_or(0.0);
    let total_secs = duration_secs
        .unwrap_or(last_cue_secs)
        .max(last_cue_secs)
        .max(1.0);
    let max_window = ((total_secs.ceil() as u64) / super::SUB_WINDOW_SECS) as u32;

    if let Some(m) = model {
        let asked = hls_seg
            .map(|n| n as f64 * super::SUB_WINDOW_SECS as f64)
            .or(from_secs)
            .unwrap_or(default_start_secs);
        if !asked.is_finite() || asked < 0. || asked > total_secs + 300. {
            return None;
        }
        let span = if hls_seg.is_some() {
            super::SUB_WINDOW_SECS as f64
        } else {
            90.
        };
        // At or past the end there is nothing after `asked` to cover, so the answer is the
        // last window: a real range the client can hold, never an empty one it would refetch.
        let start = if hls_seg.is_none() && asked + 1. > total_secs {
            (total_secs - span).max(0.)
        } else {
            asked
        };
        let end = (start + span).min(total_secs);
        let (from_ms, until_ms) = ((start * 1000.) as u64, (end * 1000.) as u64);
        let inverse =
            |t: f64| ((t * 1000. - m.offset_ms) / m.ratio).max(0.) as u64 / super::SUB_WINDOW_MS;
        let mut merged = Vec::new();
        for win in inverse(start)..=inverse(end) {
            let part = state
                .watch
                .extract_embedded_window(src, track_slot, u32::try_from(win).ok()?)
                .await
                .ok()?;
            if !part.complete {
                return None;
            }
            for mut e in part.events.iter().cloned() {
                e.start_ms = m.apply(e.start_ms as i64) as u64;
                e.end_ms = m.apply(e.end_ms as i64) as u64;
                // Clients join `from=` windows by exact cue times, so those stay whole. An
                // HLS segment stands alone and must keep to its own span.
                if hls_seg.is_some() {
                    e.start_ms = e.start_ms.max(from_ms);
                    e.end_ms = e.end_ms.min(until_ms);
                }
                if e.end_ms > e.start_ms && e.start_ms < until_ms && e.end_ms > from_ms {
                    merged.push(e);
                }
            }
        }
        merged.sort_by(|a, b| {
            (a.start_ms, a.end_ms, &a.payload).cmp(&(b.start_ms, b.end_ms, &b.payload))
        });
        merged.dedup();
        let note = if hls_seg.is_some() {
            "X-TIMESTAMP-MAP=MPEGTS:0,LOCAL:00:00:00.000".into()
        } else {
            let complete = usize::from(end >= total_secs);
            format!("NOTE velvet from={start:.3} until={end:.3} complete={complete}")
        };
        return Some(super::subtitle_text::embedded_events_to_vtt(
            codec,
            codec_private,
            &merged,
            if from_secs.is_some() { 0 } else { offset_ms },
            Some(&note),
        ));
    }
    // 1. Native HLS segmented WebVTT rendition (`&seg=N`, 60 s segment with X-TIMESTAMP-MAP).
    if let Some(seg) = hls_seg {
        if seg > max_window.saturating_add(1) {
            return None;
        }
        let window = state
            .watch
            .extract_embedded_window(src, track_slot, seg)
            .await
            .ok()?;
        return Some(super::subtitle_text::embedded_events_to_vtt(
            codec,
            codec_private,
            &window.events,
            offset_ms,
            Some("X-TIMESTAMP-MAP=MPEGTS:0,LOCAL:00:00:00.000"),
        ));
    }

    // 2. Unified windowed client request (`?from=<title secs>`): title-time cues + NOTE velvet.
    if let Some(from) = from_secs {
        if !from.is_finite() || from < 0.0 || from > total_secs + 300.0 {
            return None;
        }
        let req_from = from.min(total_secs);
        let req_until = (req_from + 90.0).min(total_secs);
        let start_win = ((req_from.max(0.0) as u64) / super::SUB_WINDOW_SECS) as u32;
        let end_win = ((req_until.ceil() as u64).saturating_sub(1) / super::SUB_WINDOW_SECS)
            .min(u64::from(max_window)) as u32;
        let clamped_end = end_win.min(start_win.saturating_add(2));
        let mut merged = Vec::new();
        let mut succeeded_any = false;
        let mut contiguous_complete_end: Option<u32> = None;
        let mut chain_broken = false;
        for win in start_win..=clamped_end {
            match state
                .watch
                .extract_embedded_window(src, track_slot, win)
                .await
            {
                Ok(part) => {
                    succeeded_any = true;
                    merged.extend(part.events.iter().cloned());
                    if !chain_broken && part.complete {
                        contiguous_complete_end = Some(win);
                    } else {
                        chain_broken = true;
                    }
                }
                Err(_) => {
                    chain_broken = true;
                }
            }
        }
        if !succeeded_any {
            return None;
        }
        merged.sort_by(|a, b| {
            (a.start_ms, a.end_ms, &a.payload).cmp(&(b.start_ms, b.end_ms, &b.payload))
        });
        merged.dedup();
        let covered_from = (u64::from(start_win) * super::SUB_WINDOW_SECS) as f64;
        let covered_until = match contiguous_complete_end {
            Some(last_complete) => {
                (((u64::from(last_complete) + 1) * super::SUB_WINDOW_SECS) as f64).min(total_secs)
            }
            None => covered_from,
        };
        let complete = usize::from(
            contiguous_complete_end.is_some()
                && covered_until + 0.5 >= total_secs
                && start_win == 0,
        );
        let note = format!(
            "NOTE velvet from={covered_from:.3} until={covered_until:.3} complete={complete}"
        );
        return Some(super::subtitle_text::embedded_events_to_vtt(
            codec,
            codec_private,
            &merged,
            0,
            Some(&note),
        ));
    }

    // 3. Legacy single-file fetch (no `from`, no `seg`): serve bounded 3-window span from start_secs
    // so older clients get immediate captions without walking a multi-GB file.
    let start_win = ((default_start_secs.max(0.0) as u64) / super::SUB_WINDOW_SECS) as u32;
    let end_win = start_win.saturating_add(2).min(max_window);
    let mut merged = Vec::new();
    let mut succeeded_any = false;
    for win in start_win..=end_win {
        if let Ok(part) = state
            .watch
            .extract_embedded_window(src, track_slot, win)
            .await
        {
            succeeded_any = true;
            merged.extend(part.events.iter().cloned());
        }
    }
    if !succeeded_any {
        return None;
    }
    merged.sort_by(|a, b| {
        (a.start_ms, a.end_ms, &a.payload).cmp(&(b.start_ms, b.end_ms, &b.payload))
    });
    merged.dedup();
    Some(super::subtitle_text::embedded_events_to_vtt(
        codec,
        codec_private,
        &merged,
        offset_ms,
        None,
    ))
}

/// Search the TV's language separately so provider result limits preserve the English fallback.
async fn preferred_session_subtitles(
    state: &Arc<BrainState>,
    session: &Session,
) -> Vec<ExternalSubtitle> {
    let meta = &session.meta;
    let Some(lang) = meta
        .preferred_subtitle_lang
        .as_deref()
        .filter(|lang| *lang != "en")
    else {
        return Vec::new();
    };
    let (kind, imdb_id, tmdb_id, season, episode) = state
        .subtitle_coordinates_for_media(&meta.media_id, meta.season, meta.episode)
        .await;
    if imdb_id.is_none() && tmdb_id.is_none() {
        return Vec::new();
    }
    let request = velvet_proto::SubtitleSearchRequest {
        playback_id: None,
        audio_index: None,
        kind,
        imdb_id,
        tmdb_id,
        season,
        episode,
        languages: vec![lang.into()],
        filename: session.source.filename.clone(),
        info_hash: session.source.info_hash.clone(),
        file_idx: None,
    };
    let peer = session.sync_peer();
    let Ok(response) = state.search_subtitles_for_peer(request, peer).await else {
        return Vec::new();
    };
    // Issue async timing only after track ids and the selected audio are known.
    response.subtitles
}

pub(crate) fn sort_subtitles(subtitles: &mut [ExternalSubtitle], preferred: Option<&str>) {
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

    use crate::watch::stream::StreamPipe;
    use crate::watch::{NewSession, SessionMeta, SourceRecord};
    use futures::StreamExt;
    use std::time::Duration;
    use tokio::io::{AsyncWriteExt, DuplexStream};

    type MediaBody = std::pin::Pin<
        Box<dyn futures::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send>,
    >;

    /// A session whose current generation is a `/stream.mp4` pipe fed by the test, not `ffmpeg`.
    struct StreamRig {
        watch: Arc<WatchService>,
        session: Arc<Session>,
        _root: tempfile::TempDir,
    }

    impl StreamRig {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let watch = Arc::new(WatchService::new(root.path()).unwrap());
            let session = watch
                .create_session(NewSession {
                    source: SourceRecord::new(
                        "stream".into(),
                        "http://127.0.0.1:9/unused".into(),
                        vec![],
                        None,
                        None,
                        None,
                        None,
                        (Some("movie:42".into()), None, None),
                    ),
                    plan: LanePlan {
                        lane: Lane::Direct {
                            via: DirectVia::Brain,
                        },
                        handoff_reason: None,
                        truth: String::new(),
                        print: String::new(),
                        mime: None,
                    },
                    keyframes_ms: None,
                    cue_index: None,
                    start_secs: 0.0,
                    meta: SessionMeta::default(),
                    owner_principal: "test".into(),
                    playback_id: "stream".into(),
                    audio_channels: None,
                    debrid_lease: None,
                    addon_hold: None,
                })
                .unwrap();
            Self {
                watch,
                session,
                _root: root,
            }
        }

        /// Install a claimed pipe holding an init segment and `fragments` fragments.
        async fn pipe(&self, fragments: usize) -> (Arc<StreamPipe>, DuplexStream) {
            let (mut ffmpeg, stdout) = tokio::io::duplex(64 * 1024);
            let pipe = StreamPipe::start_reader(
                0,
                None,
                stdout,
                Default::default(),
                |_| {},
                self.watch.shutdown_rx(),
                self.session.cancel_rx(),
            );
            pipe.claim_reader();
            for name in [b"ftyp", b"moov"] {
                ffmpeg.write_all(&mp4_box(name)).await.unwrap();
            }
            for _ in 0..fragments {
                for name in [b"moof", b"mdat"] {
                    ffmpeg.write_all(&mp4_box(name)).await.unwrap();
                }
            }
            let mut progress = pipe.subscribe();
            progress
                .wait_for(|p| p.next_seq == fragments + 1)
                .await
                .unwrap();
            self.session.slot.lock().await.stream = Some(pipe.clone());
            (pipe, ffmpeg)
        }

        fn body(&self, pipe: &Arc<StreamPipe>) -> MediaBody {
            Box::pin(pipe_body_stream(
                pipe.clone(),
                self.watch.clone(),
                self.session.clone(),
                self.session.revision(),
            ))
        }

        async fn has_stream(&self) -> bool {
            self.session.slot.lock().await.stream.is_some()
        }
    }

    fn mp4_box(name: &[u8; 4]) -> Vec<u8> {
        [&12u32.to_be_bytes()[..], name, &[0; 4]].concat()
    }

    /// Chunks left in a body, and whether it ended cleanly (`true`) or with an error.
    async fn drain(mut body: MediaBody) -> (usize, bool) {
        let mut chunks = 0;
        while let Some(item) = body.next().await {
            if item.is_err() {
                assert!(body.next().await.is_none(), "nothing follows the error");
                return (chunks, false);
            }
            chunks += 1;
        }
        (chunks, true)
    }

    #[tokio::test]
    async fn a_finished_stream_ends_cleanly_even_when_reaped_before_the_last_poll() {
        let rig = StreamRig::new();
        let (pipe, ffmpeg) = rig.pipe(2).await;
        drop(ffmpeg);
        assert_eq!(drain(rig.body(&pipe)).await, (3, true));

        for ending in ["terminate", "cancel"] {
            let rig = StreamRig::new();
            let (pipe, ffmpeg) = rig.pipe(2).await;
            let mut body = rig.body(&pipe);
            drop(ffmpeg);
            pipe.subscribe().wait_for(|p| p.done).await.unwrap();
            for _ in 0..3 {
                body.next().await.unwrap().unwrap();
            }
            match ending {
                "terminate" => pipe.terminate().await,
                _ => rig.session.cancel_relays(),
            }
            assert_eq!(drain(body).await, (0, true), "{ending}");
        }
    }

    /// `ffmpeg` finishes and the cancel lands before the waiting reader runs again.
    #[tokio::test]
    async fn a_cancel_that_races_the_end_of_the_title_still_ends_the_body_cleanly() {
        for ending in ["cancel", "shutdown"] {
            for finished in [true, false] {
                let rig = StreamRig::new();
                let (pipe, ffmpeg) = rig.pipe(1).await;
                let mut body = rig.body(&pipe);
                for _ in 0..2 {
                    body.next().await.unwrap().unwrap();
                }
                // Polled by hand, the body stays parked in its wait until `drain` below.
                assert!(futures::poll!(body.next()).is_pending());
                let _running = if finished {
                    drop(ffmpeg);
                    pipe.subscribe().wait_for(|p| p.done).await.unwrap();
                    None
                } else {
                    Some(ffmpeg)
                };
                match ending {
                    "cancel" => rig.session.cancel_relays(),
                    _ => rig.watch.cancel_relays(),
                }
                assert_eq!(drain(body).await, (0, finished), "{ending}");
            }
        }
    }

    #[tokio::test]
    async fn a_stream_stopped_before_the_title_is_over_aborts_its_body() {
        for ending in ["terminate", "cancel", "shutdown", "revision", "unread tail"] {
            let rig = StreamRig::new();
            let (pipe, ffmpeg) = rig.pipe(3).await;
            let mut body = rig.body(&pipe);
            for _ in 0..2 {
                body.next().await.unwrap().unwrap();
            }
            match ending {
                "terminate" => pipe.terminate().await,
                "cancel" => rig.session.cancel_relays(),
                "shutdown" => rig.watch.cancel_relays(),
                "revision" => {
                    rig.session
                        .rev
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                // ffmpeg finished, but the reader had not got to the end yet.
                _ => {
                    drop(ffmpeg);
                    pipe.subscribe().wait_for(|p| p.done).await.unwrap();
                    pipe.terminate().await;
                }
            }
            assert_eq!(drain(body).await, (0, false), "{ending}");
        }

        // The same while the reader is already waiting for the next fragment.
        for ending in ["terminate", "cancel"] {
            let rig = StreamRig::new();
            let (pipe, _ffmpeg) = rig.pipe(1).await;
            let waiting = tokio::spawn(drain(rig.body(&pipe)));
            tokio::time::sleep(Duration::from_millis(30)).await;
            match ending {
                "terminate" => pipe.terminate().await,
                _ => rig.session.cancel_relays(),
            }
            assert_eq!(waiting.await.unwrap(), (2, false), "{ending}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_goes_silent_aborts_its_body() {
        let rig = StreamRig::new();
        let (pipe, _ffmpeg) = rig.pipe(1).await;
        let started = tokio::time::Instant::now();
        assert_eq!(drain(rig.body(&pipe)).await, (2, false));
        assert!(started.elapsed() >= proxy::RELAY_IDLE);
    }

    /// What the browser sees: hyper leaves out the terminating chunk, so the read fails.
    #[tokio::test]
    async fn an_interrupted_stream_is_a_failed_read_over_http() {
        for finished in [true, false] {
            let rig = StreamRig::new();
            let (pipe, ffmpeg) = rig.pipe(1).await;
            let body = axum::body::Body::from_stream(rig.body(&pipe));
            let body = Arc::new(std::sync::Mutex::new(Some(body)));
            let app = Router::new().route(
                "/",
                get(move || async move { Response::new(body.lock().unwrap().take().unwrap()) }),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let server = tokio::spawn(async move { axum::serve(listener, app).await });
            let mut reply = reqwest::get(url).await.unwrap();
            assert!(reply.chunk().await.unwrap().is_some());
            if finished {
                drop(ffmpeg);
            } else {
                pipe.terminate().await;
            }
            assert_eq!(reply.bytes().await.is_ok(), finished);
            server.abort();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn idle_teardown_spares_a_connected_player_that_reports_playback() {
        let idle = crate::watch::IDLE_TEARDOWN + Duration::from_secs(1);
        let rig = StreamRig::new();
        let (pipe, _ffmpeg) = rig.pipe(1).await;
        let body = rig.body(&pipe);

        // Just opened for a viewer who had been away: the idle clock is still the old one.
        rig.session.age_media_for_tests(idle);
        rig.watch.reap_once().await;
        assert!(rig.has_stream().await, "a fresh stream gets its start");

        tokio::time::advance(idle).await;
        rig.session.report_activity(false);
        rig.watch.reap_once().await;
        assert!(rig.has_stream().await, "playing from its buffer");

        // Paused, the reports stop.
        rig.session.report_activity(true);
        rig.watch.reap_once().await;
        assert!(!rig.has_stream().await, "a paused player lets ffmpeg go");
        assert!(!drain(body).await.1, "and its body does not end cleanly");

        // Reports alone do not keep a stream nobody is connected to.
        rig.session.age_media_for_tests(idle);
        let (pipe, _ffmpeg) = rig.pipe(1).await;
        drop(rig.body(&pipe));
        tokio::time::advance(idle).await;
        rig.session.report_activity(false);
        rig.watch.reap_once().await;
        assert!(!rig.has_stream().await);
    }

    #[tokio::test]
    async fn a_session_keeps_its_own_viewer_after_the_tv_switches() {
        use velvet_db::profiles::StoredProfile;
        use velvet_proto::{DeviceProfile, profiles::Profile};
        let root = tempfile::tempdir().unwrap();
        let state = Arc::new(
            BrainState::new(
                crate::config::BrainConfig {
                    bind_addr: "127.0.0.1:0".into(),
                    data_dir: root.path().join("db"),
                    plugins_dir: root.path().join("plugins"),
                    secrets_path: root.path().join("unused.toml"),
                    tmdb_api_base: Some("http://127.0.0.1:9".into()),
                    require_auth: false,
                    ..Default::default()
                },
                Default::default(),
            )
            .await
            .unwrap(),
        );
        state.initialize().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let base = format!("{api}/watch");
        let server = tokio::spawn(crate::http::serve(listener, state.clone()));
        let (connection, _rx) = state.hub.connect().unwrap();
        assert!(
            state
                .hub
                .register_device(connection, DeviceProfile::fire_tv_aftdct31("tv"))
        );
        let profile = Profile {
            id: format!("profile:{}", uuid::Uuid::new_v4()),
            name: "Sam".into(),
            ..Profile::everyone()
        };
        state
            .db
            .store_profile(&StoredProfile {
                profile: profile.clone(),
                playback: Default::default(),
            })
            .await
            .unwrap();

        // No upstream is contacted. Seed a completed single-flight start,
        // then exercise the real HTTP request, owner and session boundaries.
        let mut request = WatchStartRequest {
            media: velvet_proto::PlanMedia {
                media_id: "movie:42".into(),
                ..Default::default()
            },
            audience: Some(profile.audience()),
            idempotency_key: Some("repeat".into()),
            ..Default::default()
        };
        let client = reqwest::Client::new();
        let post = |url: &str| {
            client
                .post(url)
                .header("x-velvet-device", "tv")
                .header("x-velvet-profile", &profile.id)
        };
        assert_eq!(
            client
                .post(&base)
                .json(&request)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        // A browser without a TV starts as the viewer its request was admitted as.
        viewer::scope(profile.id.clone(), async {
            for asked in [Some(profile.audience()), None] {
                let audience = start_audience(&state, asked, true).await;
                assert_eq!(audience.ok(), Some(profile.audience()));
            }
            for other in [Audience::default(), Profile::guest().audience()] {
                assert!(start_audience(&state, Some(other), true).await.is_err());
            }
        })
        .await;
        assert!(state.hub.set_audience("tv", profile.audience()));
        let new_session = || NewSession {
            source: SourceRecord::new(
                "session".into(),
                "http://127.0.0.1:9/unused".into(),
                vec![],
                None,
                None,
                None,
                None,
                (Some("movie:42".into()), None, None),
            ),
            plan: LanePlan {
                lane: Lane::Direct {
                    via: DirectVia::Brain,
                },
                handoff_reason: None,
                truth: String::new(),
                print: String::new(),
                mime: None,
            },
            keyframes_ms: None,
            cue_index: None,
            start_secs: 37.0,
            meta: SessionMeta {
                media_id: "movie:42".into(),
                audience: profile.audience(),
                ..Default::default()
            },
            owner_principal: "lan:127.0.0.1".into(),
            playback_id: "phone-session".into(),
            audio_channels: None,
            debrid_lease: None,
            addon_hold: None,
        };
        let session = admit_session(&state, new_session())
            .await
            .map_err(|e| e.status())
            .unwrap();
        let StartIdempotency::Leader(guard) = state.watch.begin_start_idempotency(
            &session.owner_principal,
            "repeat",
            &start_payload_hash(&request),
        ) else {
            panic!("unexpected prior start")
        };
        guard.finish(session.sid.clone());
        assert!(state.watch.has_active());
        assert!(state.watch.viewer_active(&profile.id));
        assert!(!state.watch.viewer_active(velvet_db::HOUSEHOLD_VIEWER));
        request.audience = Some(Audience::default());
        assert_eq!(
            post(&base).json(&request).send().await.unwrap().status(),
            StatusCode::CONFLICT
        );
        request.audience = None;
        let replay = post(&base)
            .json(&request)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<WatchSession>()
            .await
            .unwrap();
        assert_eq!(replay.audience, profile.audience());
        assert_eq!(
            state
                .watch
                .session_by_playback_id("phone-session")
                .unwrap()
                .sid,
            session.sid
        );
        assert!(state.hub.set_audience("tv", Audience::default()));
        // Identical body after a switch cannot reuse a previous viewer's session.
        assert_eq!(
            client
                .post(&base)
                .json(&request)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        let sid = format!("{base}/{}", session.sid);
        let resumed = post(&format!("{sid}/resume"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<WatchSession>()
            .await
            .unwrap();
        assert_eq!(resumed.audience, profile.audience());
        let claim = || post(&format!("{sid}/claim"));
        claim().send().await.unwrap().error_for_status().unwrap();
        let lease = state
            .db
            .playhead_by_playback("phone-session")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.key.viewer_id, profile.id);
        assert_eq!(lease.position_secs, Some(37.0));
        // A browser does not resend room headers on playback reports.
        client
            .post(format!("{api}/progress"))
            .json(&json!({
                "media_id": "movie:42", "kind": "movie", "title": "Example",
                "position_secs": 42.0, "duration_secs": 100.0, "percent": 42.0,
                "watched": false, "last_played": chrono::Utc::now(),
                "playback_id": session.playback_id, "event_seq": 1,
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(state.db.title_watch_progress("movie:42").is_empty());
        let progress = viewer::scope(
            profile.id.clone(),
            state.db.watch_progress("movie:42", None, None),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(progress.position_secs, 42.0);
        session
            .age_media_for_tests(super::super::IDLE_TEARDOWN + std::time::Duration::from_secs(2));
        session.report_activity(false);
        assert!(state.watch.viewer_active(&profile.id));
        session.report_activity(true);
        assert!(!state.watch.viewer_active(&profile.id));
        state
            .db
            .delete_viewer_data(&profile.id, &state.identity_fingerprint())
            .await
            .unwrap();
        assert_eq!(
            admit_session(&state, new_session())
                .await
                .err()
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        for path in ["resume", "handoff", "claim"] {
            assert_eq!(
                post(&format!("{sid}/{path}"))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::CONFLICT
            );
        }
        post(&format!("{sid}/end"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(!state.watch.has_active());
        assert!(
            state
                .watch
                .session_by_playback_id("phone-session")
                .is_none()
        );
        let legacy = Audience {
            kind: AudienceKind::Viewer,
            name: Some("Alex".into()),
            profile_id: None,
        };
        assert_eq!(
            start_audience(&state, Some(legacy.clone()), false)
                .await
                .map_err(|err| err.status())
                .unwrap()
                .viewer_id()
                .as_deref(),
            Some("viewer:alex")
        );
        let unicode = Audience {
            name: Some("夏".repeat(17)),
            ..legacy.clone()
        };
        assert_eq!(
            start_audience(&state, Some(unicode.clone()), false)
                .await
                .map_err(|e| e.status())
                .unwrap()
                .viewer_id(),
            unicode.viewer_id()
        );
        state
            .db
            .delete_viewer_data("viewer:alex", &state.identity_fingerprint())
            .await
            .unwrap();
        assert!(start_audience(&state, Some(legacy), false).await.is_err());
        server.abort();
    }

    #[test]
    fn capability_comes_from_query_then_cookie() {
        let mut headers = HeaderMap::new();
        assert_eq!(presented(&headers, Some("v=1&c=abc")), Some("abc".into()));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("theme=dark; velvet_watch=zzz"),
        );
        assert_eq!(presented(&headers, None), Some("zzz".into()));
        assert_eq!(presented(&headers, Some("c=q")), Some("q".into()));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("velvet_watchx=nope"),
        );
        assert_eq!(presented(&headers, Some("c=")), None);
    }

    #[test]
    fn only_numeric_segment_names_parse() {
        assert_eq!(segment_number("12.m4s"), Some(12));
        for bad in [
            "../1.m4s",
            "1.m4s.tmp",
            ".m4s",
            "a.m4s",
            "1/2.m4s",
            "-1.m4s",
            "9999999999.m4s",
            "1.mp4",
        ] {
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
        let labels = preferred
            .iter()
            .map(|s| s.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            labels,
            [
                "Italian first",
                "Italian second",
                "English",
                "Italian forced",
                "French",
                "English forced"
            ]
        );
        let mut fallback = source;
        sort_subtitles(&mut fallback, None);
        assert_eq!(fallback[0].label, "English");
        assert_eq!(fallback[1].label, "Italian forced");
    }

    fn test_candidate(
        id: &str,
        raw_title: &str,
        codec: &str,
        hdr: &str,
        veto: u32,
        score: i32,
    ) -> StreamCandidate {
        StreamCandidate {
            id: id.into(),
            provider: "fixture".into(),
            debrid_provider: None,
            raw_title: raw_title.into(),
            filename: Some(format!("{raw_title}.mkv")),
            info_hash: None,
            file_idx: None,
            direct_url: None,
            size_bytes: 2_000_000_000,
            seeders: 10,
            cached: true,
            parsed: velvet_proto::ParsedRelease {
                resolution: 1080,
                codec: codec.into(),
                hdr: hdr.into(),
                audio: "AAC".into(),
                channels: "2.0".into(),
                is_webdl: true,
                ..Default::default()
            },
            score,
            optical_badge: velvet_proto::OpticalAudioBadge::Unknown,
            veto,
            why: 0,
            provenance: None,
            veto_line: None,
            print: None,
            release_group: None,
        }
    }

    #[tokio::test]
    async fn watch_start_provider_failures_hide_account_details_behind_guardian() {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let pin = crate::pin_auth::hash_pin("household", "1234").unwrap();
        state.db.set_profile_pin(&pin).await.unwrap();
        let mut unlocked = HeaderMap::new();
        let grant = state.pin_auth.issue_unlock_token("household").unwrap();
        unlocked.insert("x-velvet-parental-token", grant.token.parse().unwrap());
        for code in ["PROVIDER_EXPIRED", "PROVIDER_QUOTA", "TORBOX_MONTHLY_LIMIT"] {
            for (headers, restricted, expected) in [
                (&HeaderMap::new(), false, "UPSTREAM_ERROR"),
                (&unlocked, false, code),
                (&unlocked, true, "UPSTREAM_ERROR"),
            ] {
                let mut profile = velvet_proto::profiles::Profile::everyone();
                profile.is_kids = restricted;
                state
                    .content_profiles
                    .write()
                    .unwrap()
                    .insert(profile.id.clone(), profile);
                let err = crate::http::coded_error(
                    StatusCode::BAD_GATEWAY,
                    code,
                    "private",
                    Some("private"),
                )
                .with_fields(serde_json::json!({"skip_provider": true}));
                let response = crate::http::playback_error_for_viewer(&state, headers, err)
                    .await
                    .into_response();
                let body = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(json["code"], expected);
                assert_eq!(json["skip_provider"], true);
                if expected != code {
                    assert!(!json.to_string().contains("private"));
                }
            }
        }
    }

    #[test]
    fn a_failed_source_rules_out_only_what_its_meaning_says() {
        use crate::http::SourceFallback::{Continue, OneMoreFromAddon, SkipAddon, Stop};
        let (aio, other) = (Some("aio"), Some("other"));

        let mut queue = SourceQueue::default();
        assert!(queue.admit(aio));
        queue.resolved(aio);
        assert!(
            !queue.admit(aio),
            "a direct CDN handoff must not spend a second grab"
        );
        assert!(queue.admit(other) && queue.admit(None));

        // A rate limit, paused retries, a rejected account or a wrong
        // address: none of the addon's other sources is tried.
        let mut queue = SourceQueue::default();
        assert!(queue.admit(aio));
        assert!(!queue.failed(aio, SkipAddon), "the queue itself goes on");
        assert!(!queue.admit(aio) && !queue.admit(aio));
        // Other addons, and sources that are not addon tickets, go on.
        assert!(queue.admit(other) && queue.admit(None));

        // Any other addon failure: one more source from it, then no more,
        // however that one ends.
        let mut queue = SourceQueue::default();
        assert!(queue.admit(aio));
        assert!(!queue.failed(aio, OneMoreFromAddon));
        assert!(queue.admit(aio), "one more");
        assert!(!queue.failed(aio, OneMoreFromAddon));
        assert!(!queue.admit(aio), "never a third");
        assert!(queue.admit(other));
        let mut queue = SourceQueue::default();
        assert!(queue.admit(aio));
        assert!(!queue.failed(aio, OneMoreFromAddon));
        assert!(queue.admit(aio));
        assert!(
            !queue.admit(aio),
            "the one more try was used, even if it worked"
        );
        // One more is never a way back in after the addon was ruled out.
        let mut queue = SourceQueue::default();
        assert!(queue.admit(aio));
        assert!(!queue.failed(aio, OneMoreFromAddon));
        assert!(queue.admit(aio));
        assert!(!queue.failed(aio, SkipAddon));
        assert!(!queue.admit(aio));

        // A busy brain or a stale selection ends the queue, for any source.
        let mut queue = SourceQueue::default();
        assert!(queue.failed(aio, Stop) && queue.failed(None, Stop));
        // Failures that are not an addon's verdict rule nothing out.
        let mut queue = SourceQueue::default();
        for _ in 0..5 {
            assert!(queue.admit(None));
            assert!(!queue.failed(None, Continue));
        }
        assert!(queue.admit(aio));
    }

    #[tokio::test]
    async fn browser_dual_plays_the_qualifying_original_until_the_requested_dub_is_available() {
        use crate::preflight::{
            AudioCodec, ContainerFacts, SubCodec,
            model::{AudioTrack, SubTrack},
        };
        use crate::season::radar::tests::{brain, request};

        let (_dir, state) = brain().await;
        let mut req = request(1);
        req.kind = MediaKind::Anime;
        req.audio_mode = Some("dual".into());
        req.preferred_audio_lang = Some("fr".into());
        req.preferred_subtitle_lang = Some("es".into());
        let audio = |index, lang: &str| AudioTrack {
            track_idx: index as u32 + 1,
            stream_index: Some(index),
            codec: AudioCodec::Aac,
            channels: Some(2),
            lang: Some(lang.into()),
            title: None,
            is_default: index == 0,
            is_commentary: false,
        };
        let source = SourceRecord::new(
            "dual".into(),
            "https://example.invalid/dual.mkv".into(),
            vec![],
            None,
            None,
            None,
            None,
            Default::default(),
        );
        for (original, tag) in [("ja", "jpn"), ("ko", "kor")] {
            let resolved = serde_json::from_value(json!({
                "audio_mode":"dual", "original_language":original,
                "preferred_audio_lang":"fr", "preferred_subtitle_lang":"es",
                "elapsed_ms":1, "candidates":[]
            }))
            .unwrap();
            let dual = AutomaticTracks::for_resolve(&state, req.clone(), &resolved, true).await;
            let hints = crate::plans::CatchTrackHints {
                is_anime: true,
                preferred_audio_lang: resolved.preferred_audio_lang.clone(),
                ..Default::default()
            };
            let mut probe = ProbedSource {
                facts: lanes::SourceFacts::from_container(
                    &ContainerFacts {
                        tracks_complete: true,
                        audio_tracks: vec![audio(0, "eng"), audio(3, tag)],
                        sub_tracks: vec![SubTrack {
                            track_idx: 5,
                            codec: SubCodec::Srt,
                            lang: Some("spa".into()),
                            title: None,
                            is_default: false,
                            is_forced: false,
                            is_sdh: false,
                        }],
                        ..Default::default()
                    },
                    None,
                ),
                keyframes_ms: None,
                cue_index: None,
            };
            assert_eq!(dual.unmet(&state, &source, &probe.facts).await, None);
            let selected = |probe: &ProbedSource,
                            hints: &crate::plans::CatchTrackHints,
                            automatic: Option<&AutomaticTracks>| {
                let facts = select_browser_audio(probe, hints, automatic);
                source.clone().with_facts(&facts).audio_index
            };
            assert_eq!(selected(&probe, &hints, Some(&dual)), Some(3));
            assert_eq!(selected(&probe, &hints, None), Some(0), "manual source");
            let mut french = audio(5, "fra");
            french.is_commentary = true;
            probe.facts.audio_tracks.push(french);
            assert_eq!(selected(&probe, &hints, Some(&dual)), Some(3));
            probe.facts.audio_tracks[2].is_commentary = false;
            assert_eq!(selected(&probe, &hints, Some(&dual)), Some(5));
            let caught = crate::plans::CatchTrackHints {
                tv_audio_track: Some("English · AAC".into()),
                ..hints
            };
            assert_eq!(selected(&probe, &caught, Some(&dual)), Some(0));
        }
    }

    #[tokio::test]
    async fn browser_probe_distinguishes_saved_sub_mode_from_an_inferred_default() {
        use crate::season::radar::tests::{brain, request};
        let (_dir, state) = brain().await;
        let mut request = request(1);
        request.audio_mode = None;
        request.kind = MediaKind::Anime;
        request.original_language = Some("ja".into());
        let resolved = serde_json::from_value(serde_json::json!({
            "audio_mode":"sub", "original_language":"ja", "elapsed_ms":1, "candidates":[]
        }))
        .unwrap();
        let inferred = AutomaticTracks::for_resolve(&state, request.clone(), &resolved, true).await;
        assert!(!inferred.enforces());
        state
            .db
            .store_profile(&velvet_db::profiles::StoredProfile {
                profile: velvet_proto::profiles::Profile::everyone(),
                playback: Default::default(),
            })
            .await
            .unwrap();
        let saved = AutomaticTracks::for_resolve(&state, request, &resolved, true).await;
        assert!(saved.enforce_mode);
        assert!(matches!(saved.mode, velvet_ranker::AudioMode::Sub));
    }

    #[test]
    fn browser_automatic_retries_respect_the_profile_and_leave_manual_choices_intact() {
        let screen = ScreenCaps {
            mse: true,
            ..Default::default()
        };
        let candidate = |id| test_candidate(id, "Movie.2025.1080p.WEB-DL", "AVC", "SDR", 0, 20);
        let mut resolved = velvet_proto::StreamResolveResponse {
            resolve_status: None,
            degraded_providers: Vec::new(),
            audio_mode: None,
            preferred_audio_lang: None,
            preferred_subtitle_lang: None,
            auto_play: Some(candidate("chosen")),
            episode_parts: Vec::new(),
            continuations: Vec::new(),
            auto_fallback_indices: Some(vec![]),
            candidates: vec![
                candidate("other"),
                candidate("chosen"),
                candidate("similar"),
            ],
            original_language: None,
            season_plan: None,
            elapsed_ms: 1,
        };
        let picks = |r: &velvet_proto::StreamResolveResponse| {
            automatic_shortlist(r, &screen, true)
                .into_iter()
                .map(|c| c.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(picks(&resolved), ["chosen"]);
        resolved.auto_fallback_indices = Some(vec![2]);
        assert_eq!(picks(&resolved), ["chosen", "similar"]);
        resolved.auto_play = None;
        assert!(picks(&resolved).is_empty());
        assert_eq!(resolved.candidates.len(), 3);
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[tokio::test]
    async fn watch_here_seeks_only_the_saved_part_of_a_split_episode() -> anyhow::Result<()> {
        use crate::season::radar::tests::{brain, request};
        use velvet_db::{FencedProgress, LeaseOwner, ProgressFence};
        use velvet_proto::{PartBookmark, PlanMedia, WatchProgress};

        let (dir, state) = brain().await;
        let media = dir.path().join("media/Story {tmdb-4321}/Season 01");
        std::fs::create_dir_all(&media)?;
        let fixture = crate::preflight::mp4::local_fixture();
        for n in 1..=2 {
            std::fs::write(media.join(format!("Story S01E08 Part {n}.mp4")), &fixture)?;
        }
        state.scan_local_libraries().await?;
        let mut r = request(8);
        r.device_id = None;
        let screen = ScreenCaps {
            audio_decode: vec!["aac".into()],
            containers: vec!["mp4".into()],
            max_height: Some(1080),
            ..Default::default()
        };
        r.screen = Some(screen.clone());
        let ranked = state.resolve_streams(r.clone()).await?;
        let parts = &ranked.episode_parts[0].parts;
        let second = parts[1].candidate_id.clone();
        assert_eq!(ranked.auto_play.unwrap().id, parts[0].candidate_id);
        let now = chrono::Utc::now();
        state
            .db
            .apply_fenced_progress(FencedProgress {
                viewer_id: "household".into(),
                progress: WatchProgress {
                    media_id: r.media_id.clone(),
                    kind: r.kind,
                    title: r.title.clone(),
                    season: r.season,
                    episode: r.episode,
                    position_secs: 115.0,
                    duration_secs: Some(1200.0),
                    percent: 9.6,
                    watched: false,
                    last_played: now,
                },
                part_bookmark: Some(PartBookmark {
                    candidate_id: second.clone(),
                    start_secs: 7.0,
                }),
                fence: ProgressFence::Lease {
                    playback_id: "previous".into(),
                    event_seq: Some(1),
                },
                writer: LeaseOwner {
                    device: Some("tv".into()),
                    ..Default::default()
                },
                timer_bookmark_secs: None,
                stopped: true,
                received_at: now,
            })
            .await?;

        for (stream_id, start_secs, expected) in [
            (None, None, 0.0),
            (None, Some(115.0), 0.0),
            (Some(second.clone()), None, 7.0),
            (Some(second.clone()), Some(116.0), 7.0),
            (Some(second), Some(0.0), 0.0),
            (None, Some(42.0), 42.0),
        ] {
            let request = WatchStartRequest {
                media: PlanMedia {
                    media_id: r.media_id.clone(),
                    kind: Some(r.kind),
                    title: Some(r.title.clone()),
                    ids: Some(r.ids.clone()),
                    season: r.season,
                    episode: r.episode,
                    stream_id,
                    ..Default::default()
                },
                screen: screen.clone(),
                start_secs,
                ..Default::default()
            };
            let response = start_watch(
                State(state.clone()),
                None,
                None,
                HeaderMap::new(),
                Json(WatchInput {
                    request,
                    device_id: None,
                }),
            )
            .await;
            let body = axum::body::to_bytes(response.into_body(), 65536).await?;
            let session: WatchSession = serde_json::from_slice(&body)
                .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&body)));
            assert_eq!(session.start_secs, expected);
        }
        state.watch.shutdown().await;
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[tokio::test]
    async fn watch_rechecks_probed_languages_before_accepting_an_automatic_source() {
        use crate::season::radar::tests::{brain, request};
        use velvet_db::profiles::StoredProfile;
        use velvet_proto::{PlanMedia, PlaybackPrefs, profiles::Profile};

        let (dir, state) = brain().await;
        let media = dir.path().join("media");
        std::fs::create_dir_all(&media).unwrap();
        let fixture = crate::preflight::mp4::local_fixture(); // English AAC, no subtitles
        for (height, sub) in [(1080, "fr.forced"), (720, "fr")] {
            let stem = format!("Story.2024.{height}p.WEB-DL.H264 {{tmdb-4321}}");
            std::fs::write(media.join(format!("{stem}.mp4")), &fixture).unwrap();
            std::fs::write(media.join(format!("{stem}.{sub}.srt")), "Bonjour").unwrap();
        }
        state.scan_local_libraries().await.unwrap();
        let files = state.db.local_inventory().await.unwrap();
        assert_eq!(files.len(), 2);
        // Start each choice with only the picture available at rank time.
        // The real MP4 probe supplies the first evidence of each soundtrack.
        let picture_only = async || {
            for file in &files {
                let key = (file.uid.clone(), 0);
                let mut row = state
                    .db
                    .release_facts(std::slice::from_ref(&key))
                    .await
                    .unwrap()
                    .remove(&key)
                    .unwrap();
                if file.rel_path.contains("1080p") {
                    row.height = Some(1080);
                    row.width = Some(1920);
                }
                row.evidence &= !crate::preflight::EVIDENCE_TRACKS_COMPLETE;
                row.audio_tracks_json = "[]".into();
                row.probed_at = chrono::Utc::now();
                state.db.upsert_release_facts(&row).await.unwrap();
            }
        };
        picture_only().await;
        let profile = StoredProfile {
            profile: Profile::everyone(),
            playback: PlaybackPrefs::default(),
        };
        state
            .db
            .store_profile(&profile.clone().with_playback(PlaybackPrefs {
                audio_lang: "fr".into(),
                ..Default::default()
            }))
            .await
            .unwrap();
        let mut r = request(0);
        r.device_id = None;
        r.screen = Some(ScreenCaps {
            audio_decode: vec!["aac".into()],
            containers: vec!["mp4".into()],
            max_height: Some(1080),
            ..Default::default()
        });
        let start = |stream_id| {
            let request = WatchStartRequest {
                media: PlanMedia {
                    media_id: r.media_id.clone(),
                    kind: Some(r.kind),
                    title: Some(r.title.clone()),
                    year: r.year,
                    ids: Some(r.ids.clone()),
                    stream_id,
                    ..Default::default()
                },
                screen: r.screen.clone().unwrap(),
                ..Default::default()
            };
            Box::pin(start_watch(
                State(state.clone()),
                None,
                None,
                HeaderMap::new(),
                Json(WatchInput {
                    request,
                    device_id: None,
                }),
            ))
        };
        let ranked = state.resolve_streams(r.clone()).await.unwrap();
        let first = ranked.auto_play.unwrap();
        assert!(first.raw_title.contains("1080p"));
        let denied = start(None).await;
        assert_eq!(denied.status(), StatusCode::NOT_FOUND);
        let body = axum::body::to_bytes(denied.into_body(), 4096)
            .await
            .unwrap();
        let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(error["code"], "NO_SOURCE");
        assert_eq!(error["error"], "No source has French audio.");
        assert!(error["hint"].as_str().unwrap().contains("Choose Source"));
        assert_eq!(state.watch.session_count(), 0);
        assert_eq!(start(Some(first.id)).await.status(), StatusCode::OK);

        // Playback persisted the fixture's actual picture and language.
        // Restore the synthetic evidence for the independent subtitle choice.
        let key = (first.info_hash.unwrap(), 0);
        let rows = state
            .db
            .release_facts(std::slice::from_ref(&key))
            .await
            .unwrap();
        assert_eq!(rows[&key].height, Some(720));
        assert!(rows[&key].audio_tracks_json.contains("eng"));
        assert!(rows[&key].os_file_hash.is_some());
        picture_only().await;
        // The higher-ranked print has only forced signs. The next print's
        // French sidecar covers full dialogue, so the queue can use it.
        state
            .db
            .store_profile(&profile.with_playback(PlaybackPrefs {
                subtitle_lang: "fr".into(),
                ..Default::default()
            }))
            .await
            .unwrap();
        let ranked = state.resolve_streams(r.clone()).await.unwrap();
        assert!(ranked.auto_play.unwrap().raw_title.contains("1080p"));
        let response = start(None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        let session: WatchSession = serde_json::from_slice(&body).unwrap();
        let source = state
            .watch
            .session_source_by_playback_id(&session.playback_id)
            .unwrap();
        assert!(source.filename.unwrap().contains("720p"));
        state.watch.shutdown().await;
    }

    /// Issue #197. Five ready copies of an English film, none with full
    /// English subtitles.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    struct SubtitleRig {
        _dir: tempfile::TempDir,
        media: std::path::PathBuf,
        state: Arc<BrainState>,
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    impl SubtitleRig {
        const COPIES: u16 = 5;

        /// Copy 0 also has a forced English sidecar.
        async fn new() -> Self {
            let (dir, state) = crate::season::radar::tests::brain().await;
            let media = dir.path().join("media");
            std::fs::create_dir_all(&media).unwrap();
            let fixture = crate::preflight::mp4::local_fixture(); // English AAC, no subtitles
            for n in 0..Self::COPIES {
                let mut bytes = fixture.clone();
                bytes.resize(bytes.len() + 4096 * usize::from(Self::COPIES - n), 0);
                std::fs::write(media.join(format!("{}.mp4", Self::stem(n))), bytes).unwrap();
            }
            let rig = Self {
                _dir: dir,
                media,
                state,
            };
            rig.subtitle(0, "en.forced").await;
            rig
        }

        fn stem(n: u16) -> String {
            format!("Story.2024.720p.WEB-DL.H264-COPY{n} {{tmdb-4321}}")
        }

        async fn subtitle(&self, n: u16, tag: &str) {
            let name = format!("{}.{tag}.srt", Self::stem(n));
            std::fs::write(self.media.join(name), "Hello").unwrap();
            self.state.scan_local_libraries().await.unwrap();
        }

        /// Changed the way Settings changes it, so a stale ranking would show.
        async fn prefer(&self, mode: &str, audio: &str) {
            crate::household::apply_playback_prefs_patch(
                &self.state,
                velvet_proto::PlaybackPrefsPatch {
                    subtitle_default: Some(mode.into()),
                    subtitle_lang: Some("en".into()),
                    audio_lang: Some(audio.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        }

        /// Make every copy look unread, as a debrid file is before its first
        /// play: the start itself then finds the tracks.
        async fn forget_tracks(&self) {
            for file in self.state.db.local_inventory().await.unwrap() {
                let key = (file.uid.clone(), 0);
                let mut rows = self
                    .state
                    .db
                    .release_facts(std::slice::from_ref(&key))
                    .await
                    .unwrap();
                let mut row = rows.remove(&key).unwrap();
                row.evidence &= !crate::preflight::EVIDENCE_TRACKS_COMPLETE;
                row.audio_tracks_json = "[]".into();
                row.probed_at = chrono::Utc::now();
                self.state.db.upsert_release_facts(&row).await.unwrap();
            }
            self.state.prefetch.clear_resolve_cache();
        }

        async fn start(&self) -> (StatusCode, serde_json::Value) {
            let r = crate::season::radar::tests::request(0);
            let response = Box::pin(start_watch(
                State(self.state.clone()),
                None,
                None,
                HeaderMap::new(),
                Json(WatchInput {
                    request: WatchStartRequest {
                        media: velvet_proto::PlanMedia {
                            media_id: r.media_id,
                            kind: Some(r.kind),
                            title: Some(r.title),
                            year: r.year,
                            ids: Some(r.ids),
                            ..Default::default()
                        },
                        screen: ScreenCaps {
                            audio_decode: vec!["aac".into()],
                            containers: vec!["mp4".into()],
                            max_height: Some(1080),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    device_id: None,
                }),
            ))
            .await;
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap();
            (status, serde_json::from_slice(&body).unwrap())
        }

        fn played(&self, session: &serde_json::Value) -> String {
            self.state
                .watch
                .session_source_by_playback_id(session["playback_id"].as_str().unwrap())
                .unwrap()
                .filename
                .unwrap()
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[tokio::test]
    async fn forced_or_no_subtitles_never_refuse_a_source_for_missing_dialogue() {
        let rig = SubtitleRig::new().await;
        // Once the tracks are known, `On` leaves a cached ranking with every
        // copy ruled out. The other modes must not reuse it.
        rig.prefer("on", "original").await;
        assert_eq!(rig.start().await.0, StatusCode::NOT_FOUND);
        rig.state.prefetch.clear_resolve_cache();
        assert_eq!(rig.start().await.0, StatusCode::NOT_FOUND);
        for mode in ["forced_only", "off"] {
            rig.prefer(mode, "original").await;
            // First with the tracks known to ranking, then found by the start.
            for read in [true, false] {
                if !read {
                    rig.forget_tracks().await;
                }
                let (status, body) = rig.start().await;
                assert_eq!(status, StatusCode::OK, "{mode}, read: {read}: {body}");
            }
            // The audio language is still a requirement of its own.
            rig.prefer(mode, "fr").await;
            rig.forget_tracks().await;
            let (status, body) = rig.start().await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{mode}");
            assert_eq!(body["error"], "No source has French audio.", "{mode}");
        }
        rig.state.watch.shutdown().await;
    }

    #[derive(Clone, Default)]
    struct LogSink(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for LogSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[tokio::test]
    async fn full_subtitles_try_every_ready_source_then_name_the_missing_language() {
        let rig = SubtitleRig::new().await;
        rig.prefer("on", "original").await;
        // With one subscriber alive, `tracing` lets whichever test thread
        // reaches a log line first switch it off for all. Two prevent that.
        let _second = tracing::Dispatch::new(tracing_subscriber::registry());
        let sink = LogSink::default();
        let writer = sink.clone();
        let _log = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish(),
        );
        // The start finds the tracks first. Then ranking already knows them.
        for known in [false, true] {
            rig.state.prefetch.clear_resolve_cache();
            let (status, body) = rig.start().await;
            assert_eq!(status, StatusCode::NOT_FOUND, "known: {known}");
            assert_eq!(body["code"], "NO_SOURCE");
            assert_eq!(body["error"], "No source has English subtitles.");
            assert_eq!(
                body["hint"],
                "Change your subtitle language or open Choose Source to pick a copy manually."
            );
            // Each copy is there with the requirement it failed, and no name.
            let log = std::mem::take(&mut *sink.0.lock().unwrap());
            let log = String::from_utf8(log).unwrap();
            let lines: Vec<_> = log.lines().filter(|l| l.contains("watch here")).collect();
            assert_eq!(lines.len(), usize::from(SubtitleRig::COPIES), "{log}");
            let place = if known { "rank" } else { "position" };
            for (n, line) in lines.iter().enumerate() {
                assert!(line.contains(&format!("{place}={}", n + 1)), "{line}");
                assert!(line.contains("source=\"library\"") && line.contains("tmdb=4321"));
                assert!(line.contains("requirement=\"English subtitles\""), "{line}");
                assert!(!line.contains("COPY") && !line.contains("movie:"), "{line}");
            }
        }

        // Only the copy ranked last has dialogue, past the usual three tries.
        rig.forget_tracks().await;
        let ranked = {
            let mut r = crate::season::radar::tests::request(0);
            r.device_id = None;
            rig.state.resolve_streams(r).await.unwrap().candidates
        };
        assert_eq!(ranked.len(), usize::from(SubtitleRig::COPIES));
        let last = (0..SubtitleRig::COPIES)
            .find(|n| {
                let name = ranked.last().unwrap().filename.as_deref().unwrap();
                name.contains(&format!("COPY{n}"))
            })
            .unwrap();
        rig.subtitle(last, "en").await;
        rig.forget_tracks().await;
        let (status, body) = rig.start().await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(rig.played(&body).contains(&format!("COPY{last}")));
        rig.state.watch.shutdown().await;
    }

    #[test]
    fn a_refusal_names_what_was_missing() {
        let (audio, subtitles) = (true, true);
        let say = |audio, subtitles, lang| Unmet { audio, subtitles }.describe(lang, "en");
        assert_eq!(
            say(audio, subtitles, Some("fr")).as_deref(),
            Some("French audio and English subtitles")
        );
        assert_eq!(
            say(audio, false, Some("fr")).as_deref(),
            Some("French audio")
        );
        assert_eq!(
            say(false, subtitles, None).as_deref(),
            Some("English subtitles")
        );
        assert_eq!(say(audio, false, None), None);
        assert_eq!(say(false, false, Some("fr")), None);
    }

    #[test]
    fn automatic_queue_is_the_shortlist_then_every_other_ready_source() {
        let screen = ScreenCaps {
            mse: true,
            ..Default::default()
        };
        let mut candidates: Vec<_> = (0..40)
            .map(|n| {
                let id = format!("c{n}");
                test_candidate(&id, "Movie.2025.1080p.WEB-DL", "AVC", "SDR", 0, 100 - n)
            })
            .collect();
        candidates[30].veto = velvet_ranker::VETO_OVER_LINK;
        candidates[31].veto = velvet_ranker::VETO_CAM;
        candidates[32].cached = false;
        let resolved: velvet_proto::StreamResolveResponse = serde_json::from_value(json!({
            "elapsed_ms": 1, "candidates": candidates
        }))
        .unwrap();
        for ffmpeg in [true, false] {
            let ids =
                |list: &[StreamCandidate]| list.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
            let queue = ids(&automatic_queue(&resolved, &screen, ffmpeg));
            assert_eq!(
                queue[..SHORTLIST],
                ids(&browser_shortlist(&candidates, &screen, ffmpeg))
            );
            assert_eq!(queue[..4], ["c0", "c1", "c30", "c2"]);
            assert_eq!(queue.len(), 38, "all but the CAM and the uncached one");
            let unique: std::collections::HashSet<_> = queue.iter().collect();
            assert_eq!(unique.len(), queue.len());
        }
    }

    /// The reason an anime was ruled out by ranking comes from its tracks.
    #[tokio::test]
    async fn ranked_out_anime_keep_the_reason_they_failed() {
        use crate::season::radar::tests::{brain, request};
        let (_dir, state) = brain().await;
        let mut req = request(1);
        req.kind = MediaKind::Anime;
        req.media_id = "anime:4321".into();
        req.original_language = Some("ja".into());
        req.audio_mode = None;
        let mut candidates = Vec::new();
        for (hash, name, audio, sub) in [
            ("a", "Show", "jpn", None),
            ("b", "[Ohys-Raws] Show", "ita", Some("eng")),
            (
                "c",
                "[Ohys-Raws] Show - 01 (BS11 1280x720 x264 AAC)",
                "",
                None,
            ),
            ("d", "Show", "", None),
        ] {
            let mut c = test_candidate(hash, name, "AVC", "SDR", 0, 1);
            c.info_hash = Some(hash.repeat(40));
            c.file_idx = Some(0);
            if !audio.is_empty() {
                let row: velvet_db::ReleaseFactsRow = velvet_db::ReleaseFactsRow {
                    info_hash: hash.repeat(40),
                    file_idx: 0,
                    audio_tracks_json: json!([{"track_idx":1,"codec":"aac","channels":2,
                        "lang":audio,"is_default":true,"is_commentary":false}])
                    .to_string(),
                    sub_tracks_json: sub.map_or("[]".into(), |lang| {
                        json!([{"track_idx":2,"codec":"ass","lang":lang,
                            "is_default":false,"is_forced":false,"is_sdh":false}])
                        .to_string()
                    }),
                    evidence: crate::preflight::EVIDENCE_TRACKS_COMPLETE,
                    ..crate::season::radar::tests::facts(&hash.repeat(40), 0, 1)
                };
                state.db.upsert_release_facts(&row).await.unwrap();
            }
            candidates.push(c);
        }
        let out: Vec<_> = candidates.iter().collect();
        let (audio, subtitles) = (
            Unmet {
                audio: true,
                subtitles: false,
            },
            Unmet {
                audio: false,
                subtitles: true,
            },
        );
        // The last two were never read. The name of one says it is a raw, and
        // nothing explains the other.
        let none = Unmet::default();
        for (mode, dialogue, want) in [
            ("sub", true, [subtitles, audio, subtitles, none]),
            ("sub", false, [none, audio, none, none]),
            ("dub", true, [audio, audio, audio, none]),
        ] {
            let resolved = serde_json::from_value(json!({
                "audio_mode": mode, "original_language": "ja", "elapsed_ms": 1, "candidates": []
            }))
            .unwrap();
            let tracks =
                AutomaticTracks::for_resolve(&state, req.clone(), &resolved, dialogue).await;
            assert_eq!(
                tracks.ranked_out(&state, &req, &out).await,
                want,
                "{mode}, dialogue: {dialogue}"
            );
            let name = if mode == "dub" {
                "English audio"
            } else {
                "Japanese audio"
            };
            assert_eq!(tracks.describe(audio).as_deref(), Some(name));
        }

        // A native unit has no season, and a play stored its facts under
        // season 1. Even a file named as a raw is then judged by its tracks.
        let mut native = req.clone();
        (native.media_id, native.season) = ("al:4321".into(), None);
        (native.episode, native.unit) = (Some(2), Some(2));
        let hash = "e".repeat(40);
        let mut c = test_candidate("e", "[Ohys-Raws] Show", "AVC", "SDR", 0, 1);
        (c.info_hash, c.file_idx) = (Some(hash.clone()), None);
        let key = crate::preflight::file_key(MediaKind::Anime, None, Some(1), Some(2));
        let row = velvet_db::ReleaseFactsRow {
            audio_tracks_json: json!([{"track_idx":1,"codec":"aac","channels":2,
                "lang":"ita","is_default":true,"is_commentary":false}])
            .to_string(),
            sub_tracks_json: json!([{"track_idx":2,"codec":"ass","lang":"eng",
                "is_default":false,"is_forced":false,"is_sdh":false}])
            .to_string(),
            evidence: crate::preflight::EVIDENCE_TRACKS_COMPLETE,
            ..crate::season::radar::tests::facts(&hash, key, 2)
        };
        state.db.upsert_release_facts(&row).await.unwrap();
        let resolved = serde_json::from_value(json!({
            "audio_mode": "sub", "original_language": "ja", "elapsed_ms": 1, "candidates": []
        }))
        .unwrap();
        let tracks = AutomaticTracks::for_resolve(&state, native.clone(), &resolved, true).await;
        assert_eq!(tracks.ranked_out(&state, &native, &[&c]).await, [audio]);
    }

    #[test]
    fn browser_shortlist_never_admits_cam_or_ambiguous_identity_vetoes() {
        let screen = ScreenCaps {
            mse: true,
            hevc: true,
            hevc_10: Some(false),
            hdr_display: false,
            ..Default::default()
        };
        let candidates = vec![
            test_candidate(
                "cam",
                "Movie.2025.1080p.HDCAM",
                "AVC",
                "SDR",
                velvet_ranker::VETO_CAM,
                i32::MIN,
            ),
            test_candidate(
                "ambig",
                "Movie.2025.1080p.WEB-DL",
                "AVC",
                "SDR",
                velvet_ranker::VETO_IDENTITY_AMBIGUOUS,
                i32::MIN,
            ),
            test_candidate(
                "sbs",
                "Movie.2025.1080p.3D.SBS",
                "AVC",
                "SDR",
                velvet_ranker::VETO_3D_SBS,
                i32::MIN,
            ),
            test_candidate(
                "overlink",
                "Movie.2025.2160p.WEB-DL",
                "HEVC",
                "SDR",
                velvet_ranker::VETO_OVER_LINK,
                i32::MIN,
            ),
        ];
        let picked = browser_shortlist(&candidates, &screen, true);
        assert_eq!(
            picked.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["overlink"]
        );
    }

    #[test]
    fn predict_browser_playable_distinguishes_8bit_from_10bit_hevc_and_av1() {
        let screen = ScreenCaps {
            mse: true,
            hevc: true,
            hevc_10: Some(false),
            av1: true,
            av1_10: Some(false),
            hdr_display: true,
            ..Default::default()
        };
        let hevc8 = test_candidate("h8", "Movie.2025.1080p.x265.WEB-DL", "HEVC", "SDR", 0, 800);
        let hevc10 = test_candidate(
            "h10",
            "Movie.2025.1080p.10bit.x265.WEB-DL",
            "HEVC",
            "SDR",
            0,
            800,
        );
        let av1_8 = test_candidate("a8", "Movie.2025.1080p.AV1.WEB-DL", "AV1", "SDR", 0, 800);
        let av1_hdr = test_candidate("a10", "Movie.2025.2160p.AV1.HDR10", "AV1", "HDR10", 0, 800);
        assert!(predict_browser_playable(&hevc8, &screen));
        assert!(!predict_browser_playable(&hevc10, &screen));
        assert!(predict_browser_playable(&av1_8, &screen));
        assert!(!predict_browser_playable(&av1_hdr, &screen));
        let profile = velvet_proto::DeviceProfile::for_screen(&screen, 40);
        assert!(
            profile.supports_hevc,
            "8-bit HEVC screen stays HEVC-capable for ranking"
        );
        assert!(
            profile.supports_av1,
            "8-bit AV1 screen stays AV1-capable for ranking"
        );
        assert!(!profile.supports_hdr10, "HDR10 requires 10-bit decode");
    }

    fn assert_verified_avc_shortlisted(name: &str) {
        use velvet_ranker::{
            CandidateSignals, ContainerTruth, DeviceCaps, RoomPrefs, TruthCodec, TruthHdr,
        };
        let screen = ScreenCaps {
            mse: true,
            hevc: false,
            ..Default::default()
        };
        let caps = DeviceCaps::from(&velvet_proto::DeviceProfile::for_screen(&screen, 40));
        let mut rows = vec![test_candidate("verified", name, "AVC", "SDR", 0, 10)];
        for id in ["low1", "low2", "low3"] {
            rows.push(test_candidate(
                id,
                "Film.720p.WEB-DL.x264.AAC",
                "AVC",
                "SDR",
                0,
                1,
            ));
        }
        let signals = [CandidateSignals {
            truth: Some(ContainerTruth {
                vcodec: Some(TruthCodec::Avc),
                height: 1080,
                bit_depth: 8,
                hdr: Some(TruthHdr::Sdr),
                ..Default::default()
            }),
            ..Default::default()
        }];
        velvet_ranker::rank_candidates_v2(&mut rows, &caps, &RoomPrefs::default(), &signals);
        assert_eq!(rows[0].id, "verified");
        assert_eq!(rows[0].veto, 0);
        assert_eq!(rows[0].parsed.codec, "AVC");
        assert_eq!(rows[0].parsed.bit_depth, Some(8));
        let picked = browser_shortlist(&rows, &screen, true);
        let ids: Vec<_> = picked.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(ids.first(), Some(&"verified"), "{ids:?}");
        assert!(predict_browser_playable(&rows[0], &screen));
    }

    #[test]
    fn browser_respects_verified_codec_over_release_name() {
        assert_verified_avc_shortlisted("Film.1080p.BluRay.HEVC.AAC");
    }

    #[test]
    fn browser_respects_verified_8bit_over_release_name() {
        assert_verified_avc_shortlisted("Film.1080p.BluRay.10bit.x264.AAC");
    }
}
