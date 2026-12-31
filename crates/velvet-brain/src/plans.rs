//! `Plan → Commit` (`docs/HANDOFF.md`): every screen-changing action is planned first
//! (a read-only preview with preconditions), then committed exactly once.
//!
//! * `POST /api/v1/plans` — preview. Reads the room, the playhead and the print's facts;
//!   never resolves a provider or touches a screen.
//! * `POST /api/v1/plans/{id}/commit` — one `BEGIN IMMEDIATE`: the plan is still the
//!   caller's, unexpired and uncommitted, and its preconditions (room revision, playhead
//!   epoch, online) still hold; then dispatch, then wait up to 8 s for the screen to
//!   confirm. Retries replay the stored result. A changed payload or a moved precondition
//!   is a `409` with the difference.
//! * `GET /api/v1/plans/{id}` — status, reconciling a `sent_unconfirmed` dispatch.
//!
//! Plans carry capabilities (a catch commit returns the watch session), so every reply is
//! `Cache-Control: private, no-store` and `Referrer-Policy: no-referrer`. A device-bound
//! TV credential plans and commits only for its own room (`403` otherwise).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use velvet_db::plans::{CommitDecision, InsertPlan, StoredPlan};
use velvet_proto::{
    Audience, CommitRequest, CommitResponse, CommitState, ConnectedDeviceSummary, HandoffReason,
    IDEMPOTENCY_KEY_MAX, PlanIntent, PlanPreconditions, PlanPreview, PlanRequest, PlanResponse,
    PlanRisk, PlanStatus, PlaybackAction, RemoteEvent, ScreenCaps, WatchLane,
};

use crate::playhead::Principal;
use crate::watch::lanes::{self, Env, Lane, LanePlan, Locality, SourceFacts};
use crate::watch::{NewSession, ProbedSource, SessionMeta, SourceOrigin, SourceRecord};
use crate::{BrainState, ClientAccess};

/// A plan is good for this long.
pub const PLAN_TTL: Duration = Duration::from_secs(120);
/// How long a commit waits for the screen to confirm.
pub const CONFIRM_WAIT: Duration = Duration::from_secs(8);
/// A catch starts a little before the TV's playhead, so nobody misses a line.
pub const CATCH_REWIND_SECS: f64 = 5.0;
const PROBE_BUDGET: Duration = Duration::from_secs(4);

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/plans", post(create_plan))
        .route("/api/v1/plans/{id}", get(plan_status))
        .route("/api/v1/plans/{id}/commit", post(commit_plan))
        .layer(axum::middleware::map_response(
            crate::watch::routes::capability_headers,
        ))
}

/// Everything the commit needs that the caller must not be able to change.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlanRecord {
    response: PlanResponse,
    request: PlanRequest,
    #[serde(default)]
    display_season: Option<u16>,
    /// The device the commit acts on (`catch`: the TV it comes from).
    device: Option<String>,
    device_name: Option<String>,
    media_id: Option<String>,
    season: Option<u16>,
    episode: Option<u16>,
    title: Option<String>,
    subtitle: Option<String>,
    duration_secs: Option<f64>,
    /// `catch`: the server-owned source the session plays.
    source_id: Option<String>,
    /// The viewer whose playhead epoch is pinned.
    viewer_id: Option<String>,
    audience: Audience,
    /// `catch`: the `playback_id` the TV was playing when the plan was made.
    #[serde(default)]
    source_playback_id: Option<String>,
    /// The TV's track choices at the time the catch was planned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    catch_tracks: Option<CatchTrackHints>,
    /// `play`/`throw` of a native anime franchise or work id at a spine season: the unit
    /// the TV reports once that part plays (its own id, wire season 1).
    #[serde(default)]
    wire_unit: Option<WireUnit>,
    /// `catch`: the `playback_id` of the unit's lease when the plan was made (with the
    /// pinned epoch, what the first claim must still find).
    #[serde(default)]
    lease_playback_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct CatchTrackHints {
    pub(crate) tv_audio_track: Option<String>,
    pub(crate) preferred_subtitle_lang: Option<String>,
    #[serde(default)]
    pub(crate) subtitles_off: bool,
    pub(crate) is_anime: bool,
    /// Target audio language (e.g. `"ja"` for a Japanese film in Original mode) used
    /// when selecting the initial audio track for Watch Here or unlabelled TV catches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) preferred_audio_lang: Option<String>,
}

impl CatchTrackHints {
    fn from_now_playing(
        media_id: &str,
        now: &velvet_proto::NowPlayingState,
        prefs: &velvet_proto::PlaybackPrefs,
    ) -> Self {
        // The TV's explicit track (including Off) wins. Only a missing
        // report falls back to the original viewer's saved preference.
        let (preferred_subtitle_lang, subtitles_off) = match now.subtitle_track.as_deref() {
            Some(label)
                if matches!(
                    label.trim().to_ascii_lowercase().as_str(),
                    "" | "off" | "none"
                ) =>
            {
                (None, true)
            }
            Some(label) => (lanes::track_label_lang(label), false),
            None if prefs.subtitle_default == "off" => (None, true),
            None => (
                crate::subtitles::normalize_lang_code(&prefs.subtitle_lang),
                false,
            ),
        };
        Self {
            tv_audio_track: now.audio_track.clone(),
            preferred_subtitle_lang,
            subtitles_off,
            is_anime: is_anime_media(media_id) || is_anime_media(&now.media_id),
            preferred_audio_lang: None,
        }
    }

    pub(crate) fn select_audio(&self, probed: &ProbedSource) -> SourceFacts {
        probed.facts.clone().with_audio_hints(
            self.tv_audio_track.as_deref(),
            self.is_anime,
            self.preferred_audio_lang.as_deref(),
        )
    }
}

/// Resolve the preferred audio language for Watch Here track selection from per-title
/// `audio_mode`, household `PlaybackPrefs.audio_lang` (default `"original"`), and the
/// title's authoritative `original_language` (e.g. `"ja"` for Japanese films).
pub(crate) fn preferred_audio_lang_for(
    audio_mode: Option<&str>,
    prefs_audio_lang: &str,
    original_language: Option<&str>,
    is_anime: bool,
) -> Option<String> {
    let original = original_language
        .and_then(crate::subtitles::normalize_lang_code)
        .or_else(|| is_anime.then(|| "ja".to_string()));
    let explicit_pref = match prefs_audio_lang.trim().to_ascii_lowercase().as_str() {
        "" | "original" | "device_default" => None,
        raw => crate::subtitles::normalize_lang_code(raw),
    };
    match audio_mode.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("sub" | "original") => original,
        Some("dub") => explicit_pref.or_else(|| {
            if original.as_deref() == Some("en") {
                None
            } else {
                Some("en".to_string())
            }
        }),
        _ => match prefs_audio_lang.trim().to_ascii_lowercase().as_str() {
            "original" | "" => original,
            "device_default" => None,
            _ => explicit_pref,
        },
    }
}

pub(crate) async fn resolve_preferred_audio_lang(
    state: &BrainState,
    media_id: Option<&str>,
    work_id: Option<i64>,
    is_anime: bool,
    audio_mode: Option<&str>,
    resolved_original_language: Option<&str>,
    prefs: &velvet_proto::PlaybackPrefs,
) -> Option<String> {
    let mut original = resolved_original_language.and_then(crate::subtitles::normalize_lang_code);
    if original.is_none()
        && let Some(mid) = media_id
        && !mid.is_empty()
    {
        original = state.original_language_for_media(mid).await;
    }
    if original.is_none()
        && let Some(wid) = work_id
        && let Ok(Some(work)) = state.db.get_work(wid).await
    {
        original = work
            .original_lang
            .as_deref()
            .and_then(crate::subtitles::normalize_lang_code);
    }
    let inherited;
    let mode = if is_anime && audio_mode.is_none() {
        inherited = crate::anime::inherited_audio_mode(
            state,
            velvet_proto::MediaKind::Anime,
            media_id.unwrap_or_default(),
            work_id,
        )
        .await
        .1;
        inherited.as_deref()
    } else {
        audio_mode
    };
    if is_anime && matches!(mode, Some("dub" | "dual" | "dual_preferred")) {
        let languages = crate::preflight::TrackLanguages {
            audio: crate::subtitles::normalize_lang_code(&prefs.audio_lang),
            original: original.or_else(|| Some("ja".into())),
            subtitle: crate::subtitles::normalize_lang_code(&prefs.subtitle_lang)
                .unwrap_or_else(|| "en".into()),
        };
        return Some(
            languages
                .target_audio(velvet_proto::MediaKind::Anime)
                .to_owned(),
        );
    }
    preferred_audio_lang_for(mode, &prefs.audio_lang, original.as_deref(), is_anime)
}

pub(crate) fn is_anime_media(media_id: &str) -> bool {
    media_id.starts_with("anime:") || velvet_db::is_native_media_id(media_id)
}

/// A unit as a TV reports it in `now_playing` (`docs/HANDOFF.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WireUnit {
    pub(crate) media_id: String,
    pub(crate) season: Option<u16>,
    pub(crate) episode: Option<u16>,
    #[serde(default)]
    pub(crate) work_id: Option<i64>,
    #[serde(default)]
    pub(crate) is_movie: bool,
    #[serde(default)]
    pub(crate) title: Option<String>,
}

/// The wire unit a native anime play lands on: a franchise container (`work:<franchise>`)
/// with any spine season N, or a native work (`work:<id>`, `al:<id>`) with spine season
/// N > 1, plays the spine's Nth part, which the TV reports under the part's own id
/// (`al:<anilist>` when confirmed, else `work:<id>`), wire season 1 and the planned
/// episode (a film part: neither). A concrete part with season 1 already names its own
/// wire coordinates (matching `MediaIds.namesSpinePart` on TV) and returns `None`.
/// Read from the brain's own works graph only: a plan never resolves a provider.
pub(crate) async fn anime_wire_unit(
    state: &BrainState,
    media_id: &str,
    season: Option<u16>,
    episode: Option<u16>,
) -> Option<WireUnit> {
    use velvet_proto::works::{AliasState, EntityKind};
    let season = season?;
    let index = usize::from(season).checked_sub(1)?;
    let work_id = match (
        crate::parse_work_id(media_id),
        crate::parse_anilist_id(media_id),
    ) {
        (Some(work_id), _) => work_id,
        (None, Some(anilist)) => state
            .db
            .resolve_work_id("anilist", "anime", &anilist.to_string(), None)
            .await
            .ok()
            .flatten()?,
        (None, None) => return None,
    };
    if season == 1 {
        let work = state.db.get_work(work_id).await.ok().flatten()?;
        if work.entity_kind != EntityKind::Franchise {
            return None;
        }
    }
    let spine = state.db.franchise_spine(work_id).await.ok()?;
    let part = spine
        .entries
        .iter()
        .filter(|e| e.work.entity_kind != EntityKind::Franchise)
        .nth(index)?;
    let part_id = part.work.work_id;
    let aliases = state
        .db
        .get_aliases_for_work(part_id)
        .await
        .unwrap_or_default();
    let wire_id = aliases
        .iter()
        .find(|a| a.namespace == "anilist" && a.state == AliasState::Confirmed)
        .and_then(|a| a.external_id.parse::<u64>().ok())
        .map_or_else(
            || format!("work:{part_id}"),
            |anilist| format!("al:{anilist}"),
        );
    let film = part.work.entity_kind == EntityKind::Movie;
    Some(WireUnit {
        media_id: wire_id,
        season: (!film).then_some(1),
        episode: episode.filter(|_| !film),
        work_id: Some(part_id),
        is_movie: film,
        title: (!part.work.canonical_title.trim().is_empty())
            .then(|| part.work.canonical_title.clone()),
    })
}

fn conflict(message: &str, diff: Vec<String>) -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({"error": message, "code": "STALE", "state": "stale", "diff": diff})),
    )
        .into_response()
}

fn bad_request(message: &str) -> Response {
    crate::http::api_error(StatusCode::BAD_REQUEST, message).into_response()
}

fn not_found() -> Response {
    crate::http::api_error(StatusCode::NOT_FOUND, "plan not found").into_response()
}

fn internal(err: impl std::fmt::Display) -> Response {
    crate::http::api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response()
}

fn expired() -> Response {
    (
        StatusCode::GONE,
        Json(json!({"error": "plan expired", "code": "EXPIRED", "state": "expired"})),
    )
        .into_response()
}

/// A device-bound TV credential acts only on its own room: it can't plan, commit or read
/// a plan that targets another TV.
#[allow(clippy::result_large_err)]
pub(crate) fn tv_scope(principal: &Principal, target: Option<&str>) -> Result<(), Response> {
    match (principal.tv.as_deref(), target) {
        (Some(own), Some(target)) if own != target => Err(crate::http::api_error(
            StatusCode::FORBIDDEN,
            "a TV credential can only act on its own room",
        )
        .into_response()),
        _ => Ok(()),
    }
}

/// The TV a request acts on.
fn plan_target(request: &PlanRequest) -> Option<&str> {
    match request.intent {
        PlanIntent::Catch => request.from.as_deref(),
        _ => request.to.as_deref(),
    }
}

fn caller(
    state: &BrainState,
    access: Option<&Extension<ClientAccess>>,
    connect: Option<&Extension<ConnectInfo<SocketAddr>>>,
    headers: &HeaderMap,
) -> Principal {
    let peer: Option<IpAddr> = connect.map(|Extension(ConnectInfo(addr))| addr.ip());
    crate::playhead::principal(state, access.map(|Extension(a)| a), headers, peer)
}

/// `h:mm:ss` / `m:ss` for plain-language effects.
pub fn clock(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Capitalise the first letter for the start of a sentence ("the TV" → "The TV").
fn sentence(raw: &str) -> String {
    let mut chars = raw.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

pub(crate) fn locality(principal: &Principal, headers: &HeaderMap) -> Locality {
    let forwarded = crate::http::forwarded(headers);
    match principal.peer {
        Some(ip) if !forwarded && crate::preflight::peer_on_lan(ip) => Locality::Lan,
        Some(IpAddr::V4(v4)) if v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]) => {
            Locality::Tailnet
        }
        _ if forwarded => Locality::Tailnet,
        _ => Locality::Remote,
    }
}

/// The unit a TV is playing. Its `playback_id` names the authoritative wire unit (the one
/// `/streams/play` leased and `/progress` writes under): the source that play resolved,
/// else the live lease under that id. Only a TV with neither falls back to its report
/// (an anime franchise part is reported under its franchise id, not the wire id).
async fn playing_unit(
    state: &BrainState,
    tv: &ConnectedDeviceSummary,
) -> Option<(String, Option<u16>, Option<u16>, Option<String>)> {
    let np = tv.now_playing.as_ref()?;
    let pid = np.playback_id.clone();
    if let Some(id) = pid.as_deref() {
        if let Some(source) = state.watch.source(id)
            && let Some(media_id) = source.media_id.clone().filter(|m| !m.trim().is_empty())
        {
            return Some((media_id, source.season, source.episode, pid));
        }
        if let Ok(Some(lease)) = state.db.playhead_by_playback(id).await {
            let media_id =
                if state.db.title_key(&np.media_id) == state.db.title_key(&lease.key.title_key) {
                    np.media_id.clone()
                } else {
                    media_id_of_title_key(&lease.key.title_key)
                };
            return Some((
                media_id,
                u16::try_from(lease.key.season_num).ok(),
                u16::try_from(lease.key.unit_num).ok(),
                pid,
            ));
        }
    }
    Some((np.media_id.clone(), np.season, np.episode, pid))
}

/// A media id for a lease's title key (`show:` keys are series).
fn media_id_of_title_key(title_key: &str) -> String {
    match title_key.strip_prefix("show:") {
        Some(raw) => format!("series:{raw}"),
        None => title_key.to_string(),
    }
}

/// Byte-probe a server-owned source once (facts + the Matroska keyframe grid).
pub(crate) async fn probe_source(
    state: &BrainState,
    source: &SourceRecord,
) -> Option<Arc<ProbedSource>> {
    probe_source_opts(state, source, None, false).await
}

/// [`probe_source`] for cold Watch Here starts: optionally keeps the byte-0 probe HTTP
/// response open and hands it straight into a live `WatchSpan` (`allow_fused_span = true`).
pub(crate) async fn probe_source_for_watch(
    state: &BrainState,
    source: &SourceRecord,
    allow_fused_span: bool,
) -> Option<Arc<ProbedSource>> {
    probe_source_opts(state, source, None, allow_fused_span).await
}

/// [`probe_source`], for a caller that has to answer by `wait_until`. Only
/// a relayed addon stream's probe is slow enough for that to matter: the
/// probe runs on to its own deadline for whoever asks next, and this caller
/// plans with what is known.
pub(crate) async fn probe_source_by(
    state: &BrainState,
    source: &SourceRecord,
    wait_until: Option<tokio::time::Instant>,
) -> Option<Arc<ProbedSource>> {
    probe_source_opts(state, source, wait_until, false).await
}

fn looks_like_mp4_filename(name: Option<&str>) -> bool {
    let Some(name) = name else { return false };
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".mp4") || lower.ends_with(".m4v") || lower.ends_with(".mov")
}

async fn probe_source_opts(
    state: &BrainState,
    source: &SourceRecord,
    wait_until: Option<tokio::time::Instant>,
    allow_fused_span: bool,
) -> Option<Arc<ProbedSource>> {
    let mut http_content_key = None;
    let (facts, cue_index, cache) = match source.origin() {
        SourceOrigin::Adapter {
            source: adapter,
            adapters,
        } => {
            return probe_remembered_adapter(state, &source.source_id, adapter, adapters).await;
        }
        SourceOrigin::Local(local) => {
            if let Some(cached) = state.watch.probed(&source.source_id) {
                return Some(cached);
            }
            let report = local.probe(state).await?;
            let facts = SourceFacts::from_container(&report.facts, report.facts.video_sample_entry);
            let cue_index = if facts.container == crate::preflight::model::Container::Mkv
                && facts.cues == crate::preflight::CuesState::Present
            {
                local.read_cue_index().await.map(Arc::new)
            } else {
                None
            };
            (facts, cue_index, true)
        }
        // There is no URL to hand the HTTP prober: the sparse parser reads
        // bounded ranges through the plugin host, as looks at the file.
        // What it found is remembered by relay, behind a liveness check,
        // so a catch and the tracks route of the TV's play share one read.
        SourceOrigin::Addon { relay, addons } => {
            let budget = tokio::time::Instant::now() + addons.probe_budget();
            let wait_until = wait_until.map_or(budget, |until| until.min(budget));
            return addons.probe(relay, wait_until).await;
        }
        SourceOrigin::Http { url, headers } => {
            if let Some(cached) = state.watch.probed(&source.source_id) {
                return Some(cached);
            }
            if let Some((cached, cached_bytes)) =
                state.watch.probed_by_content(url, source.size_bytes)
            {
                if let Some(bytes) = cached_bytes {
                    state
                        .watch
                        .remember_probed_bytes_arc(&source.source_id, bytes);
                }
                return Some(cached);
            }
            let tuning = state.watch.tuning();
            let is_mp4_hint = looks_like_mp4_filename(source.filename.as_deref());
            let stream_len = if allow_fused_span && tuning.fuse_probe_span {
                Some(if is_mp4_hint {
                    crate::watch::proxy::WATCH_DIRECT_PREFETCH_LEN
                } else {
                    2 * 1024 * 1024
                })
            } else {
                None
            };
            let speculative_tail_size = if tuning.parallel_mkv_tail_probe && !is_mp4_hint {
                source.size_bytes
            } else {
                None
            };
            let opts = crate::preflight::WatchProbeOpts {
                stream_len,
                stream_client: stream_len.map(|_| state.watch.client().clone()),
                shutdown: stream_len.map(|_| state.watch.shutdown_rx()),
                speculative_tail_size,
            };
            let (report, cues, sparse, live_span) = state
                .preflight
                .prober()
                .probe_for_watch(url, headers, PROBE_BUDGET, opts)
                .await
                .ok()?;
            let sparse_arc = Arc::new(sparse);
            state
                .watch
                .remember_probed_bytes_arc(&source.source_id, sparse_arc.clone());
            if let Some(span) = live_span {
                state.watch.remember_probed_span(&source.source_id, span);
            }
            let facts = SourceFacts::from_container(&report.facts, report.facts.video_sample_entry);
            let cue_index = cues.map(|read| Arc::new(read.index));
            let cache =
                report.facts.cues != crate::preflight::CuesState::Present || cue_index.is_some();
            http_content_key = Some((
                url,
                source.size_bytes.or(report.facts.size_bytes),
                Some(sparse_arc),
            ));
            (facts, cue_index, cache)
        }
    };
    let keyframes_ms = cue_index
        .as_ref()
        .map(|idx| idx.keyframes_ms.clone())
        .filter(|k| k.len() >= 2);
    let probed = ProbedSource {
        facts,
        keyframes_ms,
        cue_index,
    };
    let stored = if cache {
        state.watch.remember_probe(&source.source_id, probed)
    } else {
        Arc::new(probed)
    };
    if cache && let Some((url, size_bytes, sparse_arc)) = http_content_key {
        state
            .watch
            .remember_probed_content(url, size_bytes, stored.clone(), sparse_arc);
    }
    Some(stored)
}

async fn probe_remembered_adapter(
    state: &BrainState,
    source_id: &str,
    adapter: &crate::adapters::AdapterSource,
    adapters: &crate::adapters::AdaptersService,
) -> Option<Arc<ProbedSource>> {
    // A sync can retire the remembered playback revision without changing
    // the adapter runtime generation.
    let current = adapters
        .load_source(&state.db, &adapter.variant_uid)
        .await
        .ok()??;
    let same_revision = |current: &crate::adapters::AdapterSource| {
        current.generation == adapter.generation
            && current.revision == adapter.revision
            && current.size_bytes == adapter.size_bytes
    };
    if !same_revision(&current) {
        return None;
    }
    if let Some(cached) = state.watch.probed(source_id)
        && cached.facts.container != crate::preflight::model::Container::Mkv
    {
        return Some(cached);
    }
    let probe = probe_adapter(adapter, adapters).await?;
    let current = adapters
        .load_source(&state.db, &adapter.variant_uid)
        .await
        .ok()??;
    if !same_revision(&current) {
        return None;
    }
    if probe.facts.container != crate::preflight::model::Container::Mkv {
        return Some(
            state
                .watch
                .remember_probe(source_id, Arc::unwrap_or_clone(probe)),
        );
    }
    Some(probe)
}

pub(crate) async fn probe_adapter(
    source: &crate::adapters::AdapterSource,
    adapters: &crate::adapters::AdaptersService,
) -> Option<Arc<ProbedSource>> {
    let truth = adapters.byte_truth.probe(adapters, source).await?;
    let facts = SourceFacts::from_container(&truth.facts, truth.facts.video_sample_entry);
    let cue_index = truth.cues.clone();
    let keyframes_ms = cue_index
        .as_ref()
        .map(|idx| idx.keyframes_ms.clone())
        .filter(|k| k.len() >= 2);
    Some(Arc::new(ProbedSource {
        facts,
        keyframes_ms,
        cue_index,
    }))
}

/// Plan the lane for a catch (sibling prints only from other remembered sources).
async fn plan_catch_lane(
    state: &BrainState,
    source: &SourceRecord,
    title_key: &str,
    screen: &ScreenCaps,
    env: &Env,
    night: bool,
    tracks: &CatchTrackHints,
) -> (LanePlan, String) {
    let Some(probed) = probe_source(state, source).await else {
        let plan = LanePlan {
            lane: Lane::Handoff,
            handoff_reason: Some(HandoffReason::IncompatibleMedia),
            truth: lanes::handoff_truth(screen),
            print: String::new(),
            mime: None,
        };
        return (plan, source.source_id.clone());
    };
    let facts = tracks.select_audio(&probed);
    let mut plan = lanes::plan_lane(&facts, screen, env, night);
    // A remux lane without the VOD grid grows as it is made.
    if let Lane::Remux { playlist, .. } = &mut plan.lane
        && probed.keyframes_ms.is_none()
    {
        *playlist = lanes::PlaylistKind::Event;
    }
    if matches!(plan.lane, Lane::Sibling { .. })
        || plan.handoff_reason == Some(HandoffReason::FfmpegMissing)
    {
        let others: Vec<SourceRecord> = state
            .watch
            .sources_for_unit(&source.viewer, title_key, source.season, source.episode)
            .into_iter()
            .filter(|s| s.source_id != source.source_id)
            .collect();
        let mut candidates = Vec::new();
        let mut ids = Vec::new();
        for other in others.iter().take(4) {
            if !state.watch.upstream_allowed(other).await {
                continue;
            }
            if let Some(p) = probe_source(state, other).await {
                candidates.push(tracks.select_audio(&p));
                ids.push(other.source_id.clone());
            }
        }
        if let Some((i, sibling)) = lanes::pick_sibling(&facts, &candidates, screen, env) {
            return (sibling, ids[i].clone());
        }
        plan = LanePlan {
            lane: Lane::Handoff,
            handoff_reason: plan
                .handoff_reason
                .or(Some(HandoffReason::IncompatibleMedia)),
            truth: plan.truth,
            print: plan.print,
            mime: None,
        };
    }
    (plan, source.source_id.clone())
}

fn payload_hash(request: &PlanRequest) -> String {
    let mut canonical = request.clone();
    canonical.idempotency_key = None;
    velvet_artwork::sha256_hex(
        serde_json::to_string(&canonical)
            .unwrap_or_default()
            .as_bytes(),
    )
}

fn catch_stream(source: &crate::watch::SourceRecord) -> String {
    match source.origin() {
        crate::watch::SourceOrigin::Local(local) => format!("local:{}", local.file.file_id),
        crate::watch::SourceOrigin::Adapter { source, .. } => {
            format!("adapter:{}", source.variant_uid)
        }
        _ => String::new(),
    }
}

async fn allowed_plan(
    state: &BrainState,
    record: &PlanRecord,
) -> Result<(), crate::http::ApiError> {
    if record.request.intent == PlanIntent::Stop {
        return Ok(());
    }
    let device = record.device.as_deref();
    let source = record
        .source_id
        .as_deref()
        .and_then(|id| state.watch.source(id))
        .map(|s| catch_stream(&s));
    let stream = source
        .as_deref()
        .or_else(|| record.request.media.as_ref()?.stream_id.as_deref());
    if let Some(id) = &record.media_id {
        state
            .check_playback(device, id, record.season, record.episode, stream)
            .await?;
    }
    if let Some(unit) = &record.wire_unit {
        state
            .check_playback(device, &unit.media_id, unit.season, unit.episode, stream)
            .await?;
    }
    Ok(())
}

async fn checked_replay(
    state: &BrainState,
    existing: &StoredPlan,
    request: &PlanRequest,
) -> Response {
    if let Ok(record) = serde_json::from_str::<PlanRecord>(&existing.plan_json)
        && let Err(response) = allowed_plan(state, &record).await
    {
        return response.into_response();
    }
    replay_plan(existing, request)
}

async fn create_plan(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(request): Json<PlanRequest>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    if let Err(reply) = tv_scope(&principal, plan_target(&request)) {
        return reply;
    }
    if let Some(key) = request.idempotency_key.as_deref() {
        if key.is_empty() || key.len() > IDEMPOTENCY_KEY_MAX || key.chars().any(char::is_control) {
            return bad_request("idempotency_key must be 1-128 printable characters");
        }
        // A retry under a known key replays the plan it made before looking at the room
        // again: a catch retried after the TV stopped still gets its plan back.
        match state.db.plan_by_key(&principal.id, key).await {
            Ok(Some(existing)) => return checked_replay(&state, &existing, &request).await,
            Ok(None) => {}
            Err(err) => return internal(err),
        }
    }
    let record = match build_plan(&state, &principal, &headers, &request).await {
        Ok(record) => record,
        Err(reply) => return reply,
    };
    if let Err(response) = allowed_plan(&state, &record).await {
        return response.into_response();
    }
    let now = Utc::now();
    let stored = StoredPlan {
        plan_id: record.response.plan_id.clone(),
        principal_id: principal.id.clone(),
        idempotency_key: request.idempotency_key.clone(),
        intent: request.intent.as_str().into(),
        payload_hash: payload_hash(&request),
        plan_json: serde_json::to_string(&record).unwrap_or_default(),
        created_at: now,
        expires_at: now + chrono::Duration::from_std(PLAN_TTL).unwrap_or_default(),
        state: "planned".into(),
        command_id: None,
        commit_state: None,
        committed_at: None,
        result_json: None,
    };
    let _ = state.db.prune_plans().await;
    match state.db.insert_plan(stored).await {
        Ok(InsertPlan::Inserted(_)) => Json(record.response).into_response(),
        // A concurrent retry under the same key got there first.
        Ok(InsertPlan::Existing(existing) | InsertPlan::Conflict(existing)) => {
            checked_replay(&state, &existing, &request).await
        }
        Err(err) => internal(err),
    }
}

/// The plan already made under a request's idempotency key: the same plan for the same
/// payload, `409` for another payload, `410` once it lapsed uncommitted (a lapsed plan is
/// never handed back as if it were still good).
fn replay_plan(existing: &StoredPlan, request: &PlanRequest) -> Response {
    if existing.payload_hash != payload_hash(request) {
        return conflict(
            "idempotency key reused with a different request",
            vec!["payload".into()],
        );
    }
    if !existing.is_committed() && existing.expires_at <= Utc::now() {
        return expired();
    }
    match serde_json::from_str::<PlanRecord>(&existing.plan_json) {
        Ok(previous) => Json(previous.response).into_response(),
        Err(err) => internal(err),
    }
}

#[allow(clippy::result_large_err)]
async fn build_plan(
    state: &Arc<BrainState>,
    principal: &Principal,
    headers: &HeaderMap,
    request: &PlanRequest,
) -> Result<PlanRecord, Response> {
    let plan_id = uuid::Uuid::new_v4().simple().to_string();
    let expires_at =
        (Utc::now() + chrono::Duration::from_std(PLAN_TTL).unwrap_or_default()).to_rfc3339();
    let base = |risk, effects, preconditions, preview| PlanResponse {
        plan_id: plan_id.clone(),
        expires_at: expires_at.clone(),
        intent: request.intent,
        risk,
        effects,
        preconditions,
        preview,
    };
    match request.intent {
        PlanIntent::Catch => {
            let from = request
                .from
                .as_deref()
                .ok_or_else(|| bad_request("catch needs `from`, the TV now playing"))?;
            let tv = state
                .hub
                .device(from)
                .ok_or_else(|| bad_request("unknown TV"))?;
            let tv_name = Some(tv.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "TV".into());
            let not_playing = || {
                conflict(
                    "nothing is playing on that TV",
                    vec![format!("{tv_name} is not playing")],
                )
            };
            let np = tv.now_playing.clone().ok_or_else(not_playing)?;
            let (media_id, season, episode, playback_id) =
                playing_unit(state, &tv).await.ok_or_else(not_playing)?;
            // Handoff inherits the TV's audience tonight.
            let audience = state.hub.audience(from);
            let viewer_id = audience.viewer_id();
            let title_key = velvet_db::canonical_history_key(&media_id);
            let lease = match &viewer_id {
                Some(v) => state
                    .db
                    .playhead(&state.db.playhead_key(v, &media_id, season, episode))
                    .await
                    .ok()
                    .flatten(),
                None => None,
            };
            let epoch = lease.as_ref().map(|p| p.epoch);
            let owner = crate::profiles::viewer_for(&audience);
            let source = match playback_id.as_deref() {
                Some(pid) => state.watch.source(pid).filter(|s| {
                    s.owner_device
                        .as_deref()
                        .is_none_or(|device| device == from)
                        && (s.viewer == owner
                            || (s.owner_device.is_none()
                                && lease.as_ref().is_some_and(|l| {
                                    l.playback_id == pid && l.owner_device.as_deref() == Some(from)
                                })))
                }),
                None => state
                    .watch
                    .source_for_media(&owner, from, &title_key, season, episode),
            };
            let stream = source.as_ref().map(catch_stream);
            state
                .check_playback(Some(from), &media_id, season, episode, stream.as_deref())
                .await
                .map_err(IntoResponse::into_response)?;
            // A source whose upstream fails the host checks (a loopback or private address,
            // literal or resolved) is never offered: the catch stays on the TV.
            let source = match source {
                Some(source) if state.watch.upstream_allowed(&source).await => Some(source),
                _ => None,
            };
            let screen = request.screen.clone().unwrap_or_default();
            let env = Env {
                ffmpeg: state.watch.ffmpeg().await.is_some(),
                locality: locality(principal, headers),
            };
            let start = (np.position_secs - CATCH_REWIND_SECS).max(0.0);
            let playback_prefs = velvet_db::viewer::scope(
                crate::profiles::viewer_for(&audience),
                crate::household::load_playback_prefs(state),
            )
            .await
            .unwrap_or_default();
            let mut catch_tracks =
                CatchTrackHints::from_now_playing(&media_id, &np, &playback_prefs);
            catch_tracks.preferred_audio_lang = velvet_db::viewer::scope(
                crate::profiles::viewer_for(&audience),
                resolve_preferred_audio_lang(
                    state,
                    Some(&media_id),
                    crate::parse_work_id(&media_id),
                    catch_tracks.is_anime,
                    None,
                    None,
                    &playback_prefs,
                ),
            )
            .await;
            let (lane, handoff_reason, truth, print, source_id) = match &source {
                Some(source) => {
                    let (plan, source_id) = plan_catch_lane(
                        state,
                        source,
                        &title_key,
                        &screen,
                        &env,
                        request.night_mix,
                        &catch_tracks,
                    )
                    .await;
                    let wire_lane = plan.lane.wire();
                    (
                        wire_lane,
                        (wire_lane == WatchLane::Handoff)
                            .then_some(plan.handoff_reason)
                            .flatten(),
                        plan.truth,
                        Some(plan.print).filter(|p| !p.is_empty()),
                        Some(source_id),
                    )
                }
                None => (
                    WatchLane::Unavailable,
                    None,
                    "This one only plays on the TV".to_string(),
                    None,
                    None,
                ),
            };
            let effects = if lane == WatchLane::Unavailable {
                vec![format!("Nothing changes on {tv_name}")]
            } else {
                vec![
                    format!("Starts {} on this screen at {}", np.title, clock(start)),
                    format!("Pauses {tv_name} once this screen is playing"),
                ]
            };
            Ok(PlanRecord {
                response: base(
                    PlanRisk::Medium,
                    effects,
                    PlanPreconditions {
                        room_rev: tv.room_rev,
                        playhead_epoch: epoch,
                        online: tv.online,
                    },
                    PlanPreview {
                        lane: Some(lane),
                        handoff_reason,
                        print,
                        start_secs: Some(start),
                        audience: audience.clone(),
                        truth: Some(truth),
                        title: Some(np.title.clone()),
                    },
                ),
                request: request.clone(),
                display_season: np.display_season.filter(|&s| season == Some(0) && s > 0),
                device: Some(from.to_string()),
                device_name: Some(tv_name),
                media_id: Some(media_id),
                season,
                episode,
                title: Some(np.title.clone()),
                subtitle: np.subtitle.clone(),
                duration_secs: Some(np.duration_secs).filter(|d| *d > 0.0),
                source_id,
                viewer_id,
                audience,
                source_playback_id: playback_id,
                catch_tracks: Some(catch_tracks),
                wire_unit: None,
                lease_playback_id: lease.map(|p| p.playback_id),
            })
        }
        PlanIntent::Throw | PlanIntent::Play => {
            let to = request
                .to
                .as_deref()
                .ok_or_else(|| bad_request("this plan needs `to`, a TV"))?;
            let tv = state.hub.device(to);
            let online = tv.as_ref().is_some_and(|t| t.online);
            let tv_name = tv
                .as_ref()
                .map(|t| t.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "the TV".into());
            let session = request
                .session
                .as_deref()
                .and_then(|sid| state.watch.session(sid));
            if request.session.is_some()
                && session
                    .as_ref()
                    .is_none_or(|s| s.owner_principal != principal.id)
            {
                return Err(bad_request("unknown session"));
            }
            if let Some((id, season, episode)) = session
                .as_ref()
                .map(|s| (s.meta.media_id.as_str(), s.meta.season, s.meta.episode))
                .or_else(|| {
                    request
                        .media
                        .as_ref()
                        .map(|m| (m.media_id.as_str(), m.season, m.episode))
                })
            {
                state
                    .check_playback(
                        Some(to),
                        id,
                        season,
                        episode,
                        request.media.as_ref().and_then(|m| m.stream_id.as_deref()),
                    )
                    .await
                    .map_err(IntoResponse::into_response)?;
            }
            let current = state.hub.audience(to);
            if let Some(s) = &session
                && (s.meta.audience.profile_id.is_some() || current.profile_id.is_some())
                && crate::profiles::viewer_for(&s.meta.audience)
                    != crate::profiles::viewer_for(&current)
            {
                return Err(conflict(
                    "profile_changed",
                    vec!["Select the original viewer on this TV".into()],
                ));
            }
            let (media_id, season, episode, title, audience) = match (&session, &request.media) {
                (Some(s), _) => (
                    s.meta.media_id.clone(),
                    s.meta.season,
                    s.meta.episode,
                    Some(s.meta.title.clone()),
                    if current.profile_id.is_some() {
                        current
                    } else {
                        s.meta.audience.clone()
                    },
                ),
                (None, Some(m)) if !m.media_id.trim().is_empty() => (
                    m.media_id.trim().to_string(),
                    m.season,
                    m.episode,
                    None,
                    current,
                ),
                _ => return Err(bad_request("this plan needs `media` or a `session`")),
            };
            let viewer_id = audience.viewer_id();
            let epoch = match &viewer_id {
                Some(v) => state
                    .db
                    .playhead(&state.db.playhead_key(v, &media_id, season, episode))
                    .await
                    .ok()
                    .flatten()
                    .map(|p| p.epoch),
                None => None,
            };
            // A caught session already carries the part's concrete wire coordinates; only a
            // direct media request can specify a franchise spine position.
            let wire_unit = if session.is_some() {
                None
            } else {
                anime_wire_unit(state, &media_id, season, episode).await
            };
            let start = request.start_secs.filter(|s| s.is_finite() && *s >= 0.0);
            let name = title.clone().unwrap_or_else(|| "it".into());
            let mut effects = vec![match start {
                Some(s) => format!("Plays {name} on {tv_name} from {}", clock(s)),
                None => format!("Plays {name} on {tv_name}"),
            }];
            if request.intent == PlanIntent::Throw {
                effects.push(format!("Pauses this screen once {tv_name} is playing"));
            }
            if !online {
                effects = vec![format!("{} is off", sentence(&tv_name))];
            }
            Ok(PlanRecord {
                response: base(
                    PlanRisk::Medium,
                    effects,
                    PlanPreconditions {
                        room_rev: tv.as_ref().map_or(0, |t| t.room_rev),
                        playhead_epoch: epoch,
                        online,
                    },
                    PlanPreview {
                        lane: None,
                        handoff_reason: None,
                        print: None,
                        start_secs: start,
                        audience: audience.clone(),
                        truth: None,
                        title,
                    },
                ),
                request: request.clone(),
                display_season: session
                    .as_ref()
                    .and_then(|s| s.meta.display_season)
                    .or(request.display_season),
                device: Some(to.to_string()),
                device_name: Some(tv_name),
                media_id: Some(media_id),
                season,
                episode,
                title: None,
                subtitle: None,
                duration_secs: None,
                source_id: None,
                viewer_id,
                audience,
                source_playback_id: None,
                catch_tracks: None,
                wire_unit,
                lease_playback_id: None,
            })
        }
        PlanIntent::Stop => {
            let to = request
                .to
                .as_deref()
                .ok_or_else(|| bad_request("stop needs `to`, a TV"))?;
            let tv = state.hub.device(to);
            let online = tv.as_ref().is_some_and(|t| t.online);
            let tv_name = tv
                .as_ref()
                .map(|t| t.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "the TV".into());
            Ok(PlanRecord {
                response: base(
                    PlanRisk::Medium,
                    vec![if online {
                        format!("Stops {tv_name}")
                    } else {
                        format!("{} is off", sentence(&tv_name))
                    }],
                    PlanPreconditions {
                        room_rev: tv.as_ref().map_or(0, |t| t.room_rev),
                        playhead_epoch: None,
                        online,
                    },
                    PlanPreview::default(),
                ),
                request: request.clone(),
                display_season: None,
                device: Some(to.to_string()),
                device_name: Some(tv_name),
                media_id: None,
                season: None,
                episode: None,
                title: None,
                subtitle: None,
                duration_secs: None,
                source_id: None,
                viewer_id: None,
                audience: Audience::default(),
                source_playback_id: None,
                catch_tracks: None,
                wire_unit: None,
                lease_playback_id: None,
            })
        }
    }
}

/// What moved since the plan was made (empty: still good).
fn precondition_diff(
    record: &PlanRecord,
    live: Option<&ConnectedDeviceSummary>,
    epoch: Option<i64>,
) -> Vec<String> {
    let mut diff = Vec::new();
    let planned = &record.response.preconditions;
    let name = record
        .device_name
        .clone()
        .unwrap_or_else(|| "The TV".into());
    let online = live.is_some_and(|d| d.online);
    if planned.online && !online {
        diff.push(format!("{name} is off"));
    }
    if live.map_or(0, |d| d.room_rev) != planned.room_rev && online {
        diff.push(format!("{name} changed what it is showing"));
    }
    if epoch != planned.playhead_epoch {
        diff.push("The playhead moved to another screen".into());
    }
    diff
}

pub(crate) async fn commit_plan(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(plan_id): Path<String>,
    body: Option<Json<CommitRequest>>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    let sync_peer = crate::http::direct_lan_sync_peer(&state, connect.as_ref(), &headers);
    let wants_framed_stream = crate::watch::routes::accepts_framed_watch_stream(&headers);
    let commit = body.map(|Json(b)| b).unwrap_or_default();
    let record = match readable_plan(&state, &principal, &plan_id).await {
        Ok((_, record)) => record,
        Err(reply) => return reply,
    };
    if let Err(response) = allowed_plan(&state, &record).await {
        return response.into_response();
    }
    if record.response.preview.lane == Some(WatchLane::Unavailable) {
        return conflict(
            "nothing on this screen can play it",
            vec!["This one only plays on the TV".into()],
        );
    }
    // The commit lock, the commit transaction and the dispatch run as one detached task:
    // a request cancelled at any point (the phone locked, the socket dropped) either never
    // committed or commits, dispatches and records its result. Never committed without a
    // dispatch, never a dispatch whose result nobody stores.
    let task = tokio::spawn({
        let state = state.clone();
        velvet_db::viewer::scope(crate::profiles::viewer_for(&record.audience), async move {
            commit_and_dispatch(
                &state,
                principal,
                sync_peer,
                plan_id,
                commit,
                record,
                wants_framed_stream,
            )
            .await
        })
    });
    match task.await {
        Ok(reply) => reply,
        Err(err) => internal(err),
    }
}

/// A plan the caller may act on: a TV credential is refused (`403`) for another room's
/// plan before ownership is even looked at, so it never learns less than "not yours";
/// otherwise a plan that is not the caller's is not found.
#[allow(clippy::result_large_err)]
async fn readable_plan(
    state: &BrainState,
    principal: &Principal,
    plan_id: &str,
) -> Result<(StoredPlan, PlanRecord), Response> {
    let Ok(Some(stored)) = state.db.get_plan(plan_id).await else {
        return Err(not_found());
    };
    let Ok(record) = serde_json::from_str::<PlanRecord>(&stored.plan_json) else {
        return Err(if stored.principal_id == principal.id {
            internal("unreadable plan")
        } else {
            not_found()
        });
    };
    tv_scope(principal, record.device.as_deref())?;
    if stored.principal_id != principal.id {
        return Err(not_found());
    }
    Ok((stored, record))
}

/// The detached half of a commit: one commit per room at a time, the transaction, then the
/// dispatch with its stored result.
async fn commit_and_dispatch(
    state: &Arc<BrainState>,
    principal: Principal,
    sync_peer: Option<IpAddr>,
    plan_id: String,
    commit: CommitRequest,
    record: PlanRecord,
    wants_framed_stream: bool,
) -> Response {
    // One commit at a time per TV: a second plan for the same room re-checks it only once
    // the first one's dispatch settled (so two plans made on one snapshot never both act).
    let guard = match record.device.as_deref() {
        Some(device) => Some(state.hub.commit_lock(device).lock_owned().await),
        None => None,
    };
    if let Err(response) = allowed_plan(state, &record).await {
        return response.into_response();
    }
    // A completed Throw releases the phone session. Validate liveness only
    // for a new commit, after the database has had a chance to replay it.
    let missing_profile = match &record.audience.profile_id {
        Some(id) => state.db.stored_profile(id).await.ok().flatten().is_none(),
        None => false,
    };
    let key = match (&record.viewer_id, &record.media_id) {
        (Some(viewer), Some(media)) => Some(state.db.playhead_key(
            viewer,
            media,
            record.season,
            record.episode,
        )),
        _ => None,
    };
    let command_id = uuid::Uuid::new_v4().simple().to_string();
    // The room is read inside the commit transaction, never from a snapshot taken before it.
    let decision = state
        .db
        .commit_plan(
            &plan_id,
            &principal.id,
            commit.idempotency_key.as_deref(),
            &command_id,
            key.as_ref(),
            |_, epoch| {
                let live = record.device.as_deref().and_then(|d| state.hub.device(d));
                let mut diff = precondition_diff(&record, live.as_ref(), epoch);
                if missing_profile
                    || record.audience.profile_id.as_ref().is_some_and(|id| {
                        record.device.as_deref().is_some_and(|device| {
                            state.hub.audience(device).profile_id.as_ref() != Some(id)
                        })
                    })
                {
                    diff.push("The viewer changed".into());
                }
                if let Some(sid) = record.request.session.as_deref()
                    && state.watch.session(sid).is_none_or(|s| {
                        s.owner_principal != principal.id
                            || crate::profiles::viewer_for(&s.meta.audience)
                                != crate::profiles::viewer_for(&record.audience)
                    })
                {
                    diff.push("The session changed".into());
                }
                diff
            },
        )
        .await;
    match decision {
        Ok(CommitDecision::Committed(plan)) => {
            let response = dispatch(state, &principal, sync_peer, &plan, record).await;
            drop(guard);
            if wants_framed_stream
                && response.state == CommitState::Confirmed
                && let Some(watch_wire) = &response.watch
                && watch_wire.stream_url.is_some()
                && let Some(session) = state.watch.session(&watch_wire.sid)
                && matches!(session.lane(), Lane::Remux { .. })
            {
                return crate::watch::routes::framed_watch_stream_response(
                    state, &session, &response,
                );
            }
            Json(response).into_response()
        }
        Ok(CommitDecision::Replay(plan)) => {
            drop(guard);
            replay(state, &plan).await
        }
        Ok(CommitDecision::NotFound) => not_found(),
        Ok(CommitDecision::KeyMismatch) => conflict(
            "idempotency key does not match this plan",
            vec!["idempotency_key".into()],
        ),
        Ok(CommitDecision::Expired) => {
            conflict("plan expired", vec!["The plan expired; plan again".into()])
        }
        Ok(CommitDecision::Stale(diff)) => conflict("plan is stale", diff),
        Err(err) => internal(err),
    }
}

/// The screen now shows what a play/throw plan sent: the same title (any spelling of it),
/// and the planned season and episode when the plan named them, playing — or, for a native
/// anime part planned by franchise and spine season, that part's wire unit.
fn shows_planned(
    db: &velvet_db::VelvetDb,
    record: &PlanRecord,
    now: &velvet_proto::NowPlayingState,
) -> bool {
    let is = |media_id: &str, season: Option<u16>, episode: Option<u16>| {
        db.title_key(&now.media_id) == db.title_key(media_id)
            && season.is_none_or(|s| now.season == Some(s))
            && episode.is_none_or(|e| now.episode == Some(e))
    };
    !now.paused
        && (record
            .media_id
            .as_deref()
            .is_some_and(|m| is(m, record.season, record.episode))
            || record
                .wire_unit
                .as_ref()
                .is_some_and(|w| is(&w.media_id, w.season, w.episode)))
}

/// A retried commit: the stored result (or, mid-dispatch, the command it is waiting on).
async fn replay(state: &Arc<BrainState>, plan: &StoredPlan) -> Response {
    let deadline = tokio::time::Instant::now() + CONFIRM_WAIT + Duration::from_secs(1);
    let mut plan = plan.clone();
    while plan.result_json.is_none() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
        match state.db.get_plan(&plan.plan_id).await {
            Ok(Some(fresh)) => plan = fresh,
            _ => break,
        }
    }
    match plan
        .result_json
        .as_deref()
        .and_then(|r| serde_json::from_str::<CommitResponse>(r).ok())
    {
        Some(mut response) => {
            response.replayed = true;
            Json(response).into_response()
        }
        None => Json(CommitResponse {
            plan_id: plan.plan_id.clone(),
            command_id: plan.command_id.clone().unwrap_or_default(),
            state: CommitState::SentUnconfirmed,
            watch: None,
            replayed: true,
        })
        .into_response(),
    }
}

/// Run a freshly committed plan. Its result is stored before the reply goes out.
async fn dispatch(
    state: &Arc<BrainState>,
    principal: &Principal,
    sync_peer: Option<IpAddr>,
    plan: &StoredPlan,
    record: PlanRecord,
) -> CommitResponse {
    let command_id = plan.command_id.clone().unwrap_or_default();
    let (commit_state, watch) = match record.request.intent {
        PlanIntent::Catch => match start_catch(state, principal, sync_peer, &record).await {
            Some(session) => (
                CommitState::Confirmed,
                Some(crate::watch::routes::full_wire(&session).await),
            ),
            None => (CommitState::Stale, None),
        },
        PlanIntent::Throw | PlanIntent::Play => {
            let to = record.device.clone().unwrap_or_default();
            let media_id = record.media_id.clone().unwrap_or_default();
            if record.request.intent == PlanIntent::Throw {
                // The TV inherits the thrown session's audience.
                state.hub.set_audience(&to, record.audience.clone());
            }
            // The baseline is the room *after* the audience change (which moves the room
            // itself) and just before the command goes out: only the TV acting on this
            // command can confirm it. A TV that reports a `playback_id` confirms with a
            // new one (a fresh `/streams/play`), so a title already on screen never
            // confirms a throw of itself.
            let baseline = state.hub.device(&to);
            let before_rev = baseline.as_ref().map_or(0, |d| d.room_rev);
            let before_playback = baseline
                .and_then(|d| d.now_playing)
                .and_then(|n| n.playback_id);
            state
                .hub
                .remember_plan_baseline(&plan.plan_id, before_rev, before_playback.clone());
            // When the plan resolved a native anime spine part (`wire_unit`), dispatch those
            // concrete part coordinates directly so even a cold TV (empty work-detail cache)
            // plays the exact selected part rather than falling back to the franchise root.
            let (play_media_id, play_season, play_episode) = match record.wire_unit.as_ref() {
                Some(w) => (w.media_id.clone(), w.season, w.episode),
                None => (media_id.clone(), record.season, record.episode),
            };
            let sent = state.hub.send_to_device(
                &to,
                &RemoteEvent::PlayMedia {
                    display_season: record
                        .display_season
                        .filter(|&s| play_season == Some(0) && s > 0),
                    target_device_id: to.clone(),
                    viewer_id: Some(crate::profiles::viewer_for(&record.audience)),
                    media_id: play_media_id,
                    season: play_season,
                    episode: play_episode,
                    season_pick: None,
                    stream_id: record
                        .request
                        .media
                        .as_ref()
                        .and_then(|m| m.stream_id.clone()),
                    start_secs: record.response.preview.start_secs,
                },
            );
            let confirmed = sent
                && state
                    .hub
                    .wait_for_device(&to, CONFIRM_WAIT, |d| {
                        let Some(now) = d.now_playing.as_ref() else {
                            return false;
                        };
                        let fresh = match before_playback.as_deref() {
                            Some(before) => {
                                now.playback_id.as_deref().is_some_and(|id| id != before)
                            }
                            None => d.room_rev != before_rev,
                        };
                        fresh && shows_planned(&state.db, &record, now)
                    })
                    .await;
            let commit_state = match (sent, confirmed) {
                (false, _) => CommitState::Stale,
                (true, true) => CommitState::Confirmed,
                (true, false) => CommitState::SentUnconfirmed,
            };
            (commit_state, None)
        }
        PlanIntent::Stop => {
            let to = record.device.clone().unwrap_or_default();
            let sent = state.hub.send_to_device(
                &to,
                &RemoteEvent::PlaybackControl {
                    target_device_id: to.clone(),
                    action: PlaybackAction::Stop,
                    seek_secs: None,
                },
            );
            let confirmed = sent
                && state
                    .hub
                    .wait_for_device(&to, CONFIRM_WAIT, |d| d.now_playing.is_none())
                    .await;
            let commit_state = match (sent, confirmed) {
                (false, _) => CommitState::Stale,
                (true, true) => CommitState::Confirmed,
                (true, false) => CommitState::SentUnconfirmed,
            };
            (commit_state, None)
        }
    };
    let response = CommitResponse {
        plan_id: plan.plan_id.clone(),
        command_id,
        state: commit_state,
        watch,
        replayed: false,
    };
    let result = serde_json::to_string(&response).unwrap_or_default();
    if let Err(err) = state
        .db
        .finish_plan(&plan.plan_id, commit_state.as_str(), &result)
        .await
    {
        tracing::warn!(error = %err, "failed to record a plan result");
    }
    response
}

/// Open the catching screen's session on the planned source.
async fn start_catch(
    state: &Arc<BrainState>,
    principal: &Principal,
    sync_peer: Option<IpAddr>,
    record: &PlanRecord,
) -> Option<Arc<crate::watch::Session>> {
    let source = state.watch.source(record.source_id.as_deref()?)?;
    // A catch of a relayed addon stream plays the TV play's relay and asks
    // the addon nothing. The plan may be two minutes old: the relay is
    // checked again here and held in the same step, by a hold of the
    // session's own. A relay that has ended since is a stale plan, answered
    // at once.
    let addon_hold = match source.origin() {
        SourceOrigin::Addon { relay, addons } => Some(addons.hold(relay)?),
        SourceOrigin::Http { .. } | SourceOrigin::Local(_) | SourceOrigin::Adapter { .. } => None,
    };
    let screen = record.request.screen.clone().unwrap_or_default();
    let env = Env {
        ffmpeg: state.watch.ffmpeg().await.is_some(),
        locality: Locality::Remote,
    };
    let probed = probe_source(state, &source).await;
    let catch_tracks = match record.catch_tracks.clone() {
        Some(tracks) => tracks,
        None => {
            let is_anime = record.media_id.as_deref().is_some_and(is_anime_media);
            let playback_prefs = crate::household::load_playback_prefs(state)
                .await
                .unwrap_or_default();
            let preferred_audio_lang = resolve_preferred_audio_lang(
                state,
                record.media_id.as_deref(),
                record.media_id.as_deref().and_then(crate::parse_work_id),
                is_anime,
                None,
                None,
                &playback_prefs,
            )
            .await;
            CatchTrackHints {
                is_anime,
                preferred_audio_lang,
                preferred_subtitle_lang: crate::subtitles::normalize_lang_code(
                    &playback_prefs.subtitle_lang,
                ),
                subtitles_off: playback_prefs.subtitle_default == "off",
                ..Default::default()
            }
        }
    };
    let facts = probed
        .as_deref()
        .map(|probe| catch_tracks.select_audio(probe));
    let plan = match &facts {
        Some(facts) => {
            let mut plan = lanes::plan_lane(facts, &screen, &env, record.request.night_mix);
            // The plan's locality decided CDN vs brain; keep what was previewed.
            if record.response.preview.lane == Some(WatchLane::Handoff)
                || matches!(plan.lane, Lane::Sibling { .. })
            {
                plan.lane = Lane::Handoff;
                plan.handoff_reason = record
                    .response
                    .preview
                    .handoff_reason
                    .or(plan.handoff_reason)
                    .or(Some(HandoffReason::IncompatibleMedia));
            }
            if record.response.preview.lane == Some(WatchLane::Direct)
                && let Lane::Direct { .. } = plan.lane
            {
                plan.lane = Lane::Direct {
                    via: lanes::DirectVia::Brain,
                };
            }
            plan.truth = record.response.preview.truth.clone().unwrap_or(plan.truth);
            plan
        }
        None => {
            let reason = record
                .response
                .preview
                .handoff_reason
                .unwrap_or(HandoffReason::IncompatibleMedia);
            let truth = if record.response.preview.lane == Some(WatchLane::Handoff) {
                record.response.preview.truth.clone()
            } else {
                None
            }
            .unwrap_or_else(|| match reason {
                HandoffReason::FfmpegMissing => lanes::ffmpeg_missing_truth(&screen),
                HandoffReason::HdrOnSdr => lanes::hdr_on_sdr_truth(&screen),
                _ => lanes::handoff_truth(&screen),
            });
            LanePlan {
                lane: Lane::Handoff,
                handoff_reason: Some(reason),
                truth,
                print: String::new(),
                mime: None,
            }
        }
    };
    let playback_id = uuid::Uuid::new_v4().simple().to_string();
    let source = match &facts {
        Some(facts) => source.with_facts(facts),
        None => source,
    };
    let live_start_secs = record
        .device
        .as_deref()
        .and_then(|d| state.hub.reported_device(d))
        .and_then(|d| d.now_playing)
        .filter(|np| {
            record
                .source_playback_id
                .as_deref()
                .is_none_or(|pb| np.playback_id.as_deref() == Some(pb))
                && record.media_id.as_deref().is_none_or(|m| np.media_id == m)
        })
        .map(|np| (np.position_secs - 5.0).max(0.0));
    let session = crate::watch::routes::admit_session(
        state,
        NewSession {
            source,
            plan,
            keyframes_ms: probed.as_ref().and_then(|p| p.keyframes_ms.clone()),
            cue_index: probed.as_ref().and_then(|p| p.cue_index.clone()),
            start_secs: live_start_secs
                .unwrap_or_else(|| record.response.preview.start_secs.unwrap_or(0.0)),
            meta: SessionMeta {
                display_season: record.display_season,
                title: record.title.clone().unwrap_or_default(),
                subtitle: record.subtitle.clone(),
                artwork: None,
                media_id: record.media_id.clone().unwrap_or_default(),
                season: record.season,
                episode: record.episode,
                audience: record.audience.clone(),
                from_device: record.device.clone(),
                from_name: record.device_name.clone(),
                from_playback_id: record.source_playback_id.clone(),
                preferred_subtitle_lang: catch_tracks.preferred_subtitle_lang,
                subtitles_off: catch_tracks.subtitles_off,
                expected_lease: record
                    .viewer_id
                    .as_ref()
                    .map(|_| velvet_db::LeaseExpectation {
                        playback_id: record.lease_playback_id.clone(),
                        epoch: record.response.preconditions.playhead_epoch,
                        ..Default::default()
                    }),
                duration_secs: record.duration_secs.or_else(|| {
                    probed
                        .as_ref()
                        .and_then(|p| p.facts.duration_ms)
                        .map(|ms| ms as f64 / 1000.0)
                }),
            },
            owner_principal: principal.id.clone(),
            playback_id,
            audio_channels: facts.as_ref().and_then(|facts| facts.main_audio?.channels),
            debrid_lease: None,
            addon_hold,
        },
    )
    .await
    .ok()?;
    session.set_sync_peer(sync_peer);
    state.watch.spawn_reaper();
    state.watch.preignite(
        &session,
        crate::watch::routes::screen_prefers_mse_stream(&screen),
    );
    Some(session)
}

async fn plan_status(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Path(plan_id): Path<String>,
) -> Response {
    let principal = caller(&state, access.as_ref(), connect.as_ref(), &headers);
    let (mut plan, record) = match readable_plan(&state, &principal, &plan_id).await {
        Ok((plan, record)) => (plan, Some(record)),
        Err(reply) => return reply,
    };
    // Reconcile a dispatch nobody confirmed in time.
    if plan.commit_state.as_deref() == Some(CommitState::SentUnconfirmed.as_str())
        && let Some(record) = &record
        && let Some(live) = record
            .device
            .as_deref()
            .and_then(|d| state.hub.reported_device(d))
    {
        let landed = match record.request.intent {
            PlanIntent::Stop => live.now_playing.is_none(),
            _ => state.hub.plan_baseline(&plan.plan_id).is_some_and(
                |(before_rev, before_playback)| {
                    live.now_playing.as_ref().is_some_and(|n| {
                        let fresh = match before_playback.as_deref() {
                            Some(before) => n.playback_id.as_deref().is_some_and(|id| id != before),
                            None => live.room_rev != before_rev,
                        };
                        fresh && shows_planned(&state.db, record, n)
                    })
                },
            ),
        };
        if landed
            && let Some(mut response) = plan
                .result_json
                .as_deref()
                .and_then(|r| serde_json::from_str::<CommitResponse>(r).ok())
        {
            response.state = CommitState::Confirmed;
            let result = serde_json::to_string(&response).unwrap_or_default();
            if state
                .db
                .finish_plan(&plan.plan_id, CommitState::Confirmed.as_str(), &result)
                .await
                .is_ok()
            {
                plan.commit_state = Some(CommitState::Confirmed.as_str().into());
                plan.result_json = Some(result);
            }
        }
    }
    let expired = !plan.is_committed() && plan.expires_at <= Utc::now();
    Json(PlanStatus {
        plan_id: plan.plan_id.clone(),
        intent: record
            .as_ref()
            .map_or(PlanIntent::Play, |r| r.request.intent),
        state: if expired {
            "expired".into()
        } else {
            plan.state.clone()
        },
        expires_at: plan.expires_at.to_rfc3339(),
        command_id: plan.command_id.clone(),
        commit_state: plan.commit_state.as_deref().and_then(CommitState::parse),
        result: plan
            .result_json
            .as_deref()
            .and_then(|r| serde_json::from_str(r).ok()),
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_reads_like_a_player() {
        assert_eq!(clock(4360.4), "1:12:40");
        assert_eq!(clock(65.0), "1:05");
        assert_eq!(clock(-3.0), "0:00");
    }

    /// A native anime part planned by franchise and spine season confirms on its wire unit
    /// only: not on the franchise's own first part at the same episode, not paused.
    #[tokio::test]
    async fn shows_planned_accepts_the_mapped_wire_unit_and_nothing_else() {
        let db = velvet_db::VelvetDb::open(":memory:").await.unwrap();
        let shows_planned = |record: &PlanRecord, now: &velvet_proto::NowPlayingState| {
            super::shows_planned(&db, record, now)
        };
        let mut record: PlanRecord =
            serde_json::from_str(&stored(&PlanRequest::default(), false, 60).plan_json).unwrap();
        record.media_id = Some("al:111".into());
        record.season = Some(3);
        record.episode = Some(4);
        record.wire_unit = Some(WireUnit {
            media_id: "al:222".into(),
            season: Some(1),
            episode: Some(4),
            work_id: None,
            is_movie: false,
            title: None,
        });
        let now = |media_id: &str, season, episode, paused| velvet_proto::NowPlayingState {
            display_season: None,
            media_id: media_id.into(),
            title: String::new(),
            subtitle: None,
            position_secs: 10.0,
            duration_secs: 1400.0,
            paused,
            stream_badge: String::new(),
            playback_id: None,
            next_episode: None,
            skip_offer: None,
            audio_track: None,
            subtitle_track: None,
            season,
            episode,
        };
        assert!(shows_planned(
            &record,
            &now("al:222", Some(1), Some(4), false)
        ));
        assert!(
            !shows_planned(&record, &now("al:222", Some(1), Some(4), true)),
            "paused is not playing"
        );
        assert!(
            !shows_planned(&record, &now("al:111", Some(1), Some(4), false)),
            "the first part is not the third"
        );
        assert!(
            !shows_planned(&record, &now("al:222", Some(1), Some(5), false)),
            "another episode"
        );
        assert!(
            shows_planned(&record, &now("al:111", Some(3), Some(4), false)),
            "the plan's own spelling still counts"
        );
        record.wire_unit = Some(WireUnit {
            media_id: "work:9".into(),
            season: None,
            episode: None,
            work_id: None,
            is_movie: true,
            title: None,
        });
        assert!(
            shows_planned(&record, &now("work:9", None, None, false)),
            "a film part has no season or episode"
        );
    }

    fn stored(request: &PlanRequest, committed: bool, expires_in: i64) -> StoredPlan {
        let now = Utc::now();
        let record = PlanRecord {
            response: PlanResponse {
                plan_id: "p1".into(),
                expires_at: now.to_rfc3339(),
                intent: request.intent,
                risk: PlanRisk::Medium,
                effects: Vec::new(),
                preconditions: PlanPreconditions {
                    room_rev: 1,
                    playhead_epoch: None,
                    online: true,
                },
                preview: PlanPreview::default(),
            },
            request: request.clone(),
            display_season: None,
            device: Some("lr".into()),
            device_name: None,
            media_id: None,
            season: None,
            episode: None,
            title: None,
            subtitle: None,
            duration_secs: None,
            source_id: None,
            viewer_id: None,
            audience: Audience::default(),
            source_playback_id: None,
            catch_tracks: None,
            wire_unit: None,
            lease_playback_id: None,
        };
        StoredPlan {
            plan_id: "p1".into(),
            principal_id: "lan:1".into(),
            idempotency_key: request.idempotency_key.clone(),
            intent: "stop".into(),
            payload_hash: payload_hash(request),
            plan_json: serde_json::to_string(&record).unwrap(),
            created_at: now,
            expires_at: now + chrono::Duration::seconds(expires_in),
            state: if committed {
                "committed".into()
            } else {
                "planned".into()
            },
            command_id: None,
            commit_state: None,
            committed_at: None,
            result_json: None,
        }
    }

    /// A key reused after its plan lapsed uncommitted is never replayed as a live plan.
    #[test]
    fn replayed_keys_check_payload_and_expiry() {
        let request = PlanRequest {
            intent: PlanIntent::Stop,
            to: Some("lr".into()),
            idempotency_key: Some("k".into()),
            ..Default::default()
        };
        assert_eq!(
            replay_plan(&stored(&request, false, 60), &request).status(),
            StatusCode::OK
        );
        assert_eq!(
            replay_plan(&stored(&request, false, -1), &request).status(),
            StatusCode::GONE
        );
        assert_eq!(
            replay_plan(&stored(&request, true, -1), &request).status(),
            StatusCode::OK,
            "a committed plan still reconciles"
        );
        let other = PlanRequest {
            to: Some("den".into()),
            ..request.clone()
        };
        assert_eq!(
            replay_plan(&stored(&request, false, 60), &other).status(),
            StatusCode::CONFLICT
        );
    }

    #[test]
    fn tv_credentials_are_scoped_to_their_room() {
        let tv = Principal {
            id: "tv:lr".into(),
            tv: Some("lr".into()),
            peer: None,
            name: "Living Room".into(),
        };
        let phone = Principal {
            id: "lan:1".into(),
            tv: None,
            peer: None,
            name: "iPhone".into(),
        };
        assert!(tv_scope(&tv, Some("lr")).is_ok());
        assert_eq!(
            tv_scope(&tv, Some("den")).unwrap_err().status(),
            StatusCode::FORBIDDEN
        );
        assert!(tv_scope(&phone, Some("den")).is_ok());
        assert_eq!(media_id_of_title_key("show:1399"), "series:1399");
        assert_eq!(media_id_of_title_key("al:5114"), "al:5114");
    }

    #[test]
    fn catch_track_hints_follow_the_reported_unit_and_subtitle_language() {
        let mut now: velvet_proto::NowPlayingState = serde_json::from_value(json!({
            "media_id": "al:5114", "title": "Anime", "position_secs": 10.0, "duration_secs": 1200.0,
            "paused": false, "stream_badge": "", "audio_track": "Japanese · AAC 2.0",
            "subtitle_track": "French #2"
        }))
        .unwrap();
        let mut prefs = velvet_proto::PlaybackPrefs {
            subtitle_lang: "de".into(),
            ..Default::default()
        };
        let hints = CatchTrackHints::from_now_playing("series:1", &now, &prefs);
        assert!(hints.is_anime);
        assert_eq!(hints.tv_audio_track.as_deref(), Some("Japanese · AAC 2.0"));
        assert_eq!(hints.preferred_subtitle_lang.as_deref(), Some("fr"));
        for off in ["Off", "None", "  "] {
            now.subtitle_track = Some(off.into());
            let hints = CatchTrackHints::from_now_playing("series:1", &now, &prefs);
            assert!(hints.preferred_subtitle_lang.is_none());
            assert!(hints.subtitles_off);
        }
        now.subtitle_track = None;
        let hints = CatchTrackHints::from_now_playing("series:1", &now, &prefs);
        assert_eq!(hints.preferred_subtitle_lang.as_deref(), Some("de"));
        assert!(!hints.subtitles_off);
        prefs.subtitle_default = "off".into();
        assert!(CatchTrackHints::from_now_playing("series:1", &now, &prefs).subtitles_off);
        now.media_id = "movie:1".into();
        assert!(CatchTrackHints::from_now_playing("work:1", &now, &prefs).is_anime);
        assert!(!CatchTrackHints::from_now_playing("movie:1", &now, &prefs).is_anime);
    }

    #[test]
    fn payload_hash_ignores_the_key_only() {
        let a = PlanRequest {
            intent: PlanIntent::Stop,
            to: Some("lr".into()),
            idempotency_key: Some("k1".into()),
            ..Default::default()
        };
        let b = PlanRequest {
            idempotency_key: Some("k2".into()),
            ..a.clone()
        };
        let c = PlanRequest {
            to: Some("bedroom".into()),
            ..a.clone()
        };
        assert_eq!(payload_hash(&a), payload_hash(&b));
        assert_ne!(payload_hash(&a), payload_hash(&c));
    }

    #[test]
    fn preferred_audio_lang_honors_original_language_for_movies_and_explicit_prefs() {
        // Non-anime Japanese movie (e.g. Princess Mononoke) with default Original audio preference.
        assert_eq!(
            preferred_audio_lang_for(None, "original", Some("ja"), false).as_deref(),
            Some("ja")
        );
        assert_eq!(
            preferred_audio_lang_for(None, "original", Some("ko"), false).as_deref(),
            Some("ko")
        );
        assert_eq!(
            preferred_audio_lang_for(None, "original", Some("en"), false).as_deref(),
            Some("en")
        );
        // Explicit household audio language overrides Original.
        assert_eq!(
            preferred_audio_lang_for(None, "en", Some("ja"), false).as_deref(),
            Some("en")
        );
        assert_eq!(
            preferred_audio_lang_for(None, "ja", Some("en"), false).as_deref(),
            Some("ja")
        );
        // Device default leaves selection to container/anime defaults.
        assert_eq!(
            preferred_audio_lang_for(None, "device_default", Some("ja"), false),
            None
        );
        // Per-title audio mode overrides household preference.
        assert_eq!(
            preferred_audio_lang_for(Some("sub"), "en", Some("ja"), true).as_deref(),
            Some("ja")
        );
        assert_eq!(
            preferred_audio_lang_for(Some("dub"), "original", Some("ja"), true).as_deref(),
            Some("en")
        );
        assert_eq!(
            preferred_audio_lang_for(Some("dub"), "fr", Some("ja"), true).as_deref(),
            Some("fr")
        );
    }

    fn legacy_episode(season: u16, episode: u16, position: f64) -> RemoteEvent {
        RemoteEvent::DeviceState {
            device_id: "lr".into(),
            device_name: "Living Room".into(),
            screen: "player".into(),
            now_playing: Some(velvet_proto::NowPlayingState {
                display_season: None,
                season: Some(season),
                episode: Some(episode),
                media_id: "series:77001".into(),
                title: "The Glass Coast".into(),
                subtitle: None,
                position_secs: position,
                duration_secs: 2880.0,
                paused: false,
                stream_badge: "HD".into(),
                playback_id: None,
                next_episode: None,
                skip_offer: None,
                audio_track: None,
                subtitle_track: None,
            }),
            telemetry: None,
        }
    }

    #[tokio::test]
    async fn stop_plan_expires_when_legacy_tv_changes_episode() {
        let hub = crate::remote::RemoteHub::default();
        let (conn, _receiver) = hub.connect().unwrap();
        assert!(hub.register_device(conn, velvet_proto::DeviceProfile::fire_tv_aftdct31("lr")));
        hub.handle_event(conn, legacy_episode(1, 3, 2870.0));
        let request = PlanRequest {
            intent: PlanIntent::Stop,
            to: Some("lr".into()),
            ..Default::default()
        };
        let mut plan: PlanRecord =
            serde_json::from_str(&stored(&request, false, 60).plan_json).unwrap();
        plan.response.preconditions.room_rev = hub.device("lr").unwrap().room_rev;
        hub.handle_event(conn, legacy_episode(1, 3, 2875.0));
        assert!(precondition_diff(&plan, hub.device("lr").as_ref(), None).is_empty());
        hub.handle_event(conn, legacy_episode(1, 4, 0.0));
        let live = hub.device("lr").unwrap();
        assert_eq!(live.now_playing.as_ref().unwrap().episode, Some(4));
        assert!(
            !precondition_diff(&plan, Some(&live), None).is_empty(),
            "E3 -> E4 left room_rev at {}, E3 stop plan still valid",
            live.room_rev
        );
        hub.handle_event(conn, legacy_episode(2, 4, 0.0));
        assert_ne!(live.room_rev, hub.device("lr").unwrap().room_rev);
    }

    #[tokio::test]
    async fn reconnect_needs_a_fresh_report_to_confirm_idle() {
        let hub = crate::remote::RemoteHub::default();
        let (conn, _receiver) = hub.connect().unwrap();
        let profile = velvet_proto::DeviceProfile::fire_tv_aftdct31("lr");
        assert!(hub.register_device(conn, profile.clone()));
        hub.handle_event(conn, legacy_episode(1, 3, 2870.0));
        // A capability refresh on the same connection must preserve live playback.
        assert!(hub.register_device(conn, profile.clone()));
        assert!(hub.reported_device("lr").unwrap().now_playing.is_some());
        hub.disconnect(conn);
        assert!(hub.reported_device("lr").is_none());
        assert!(!hub.device("lr").unwrap().online);
        let (next, _receiver2) = hub.connect().unwrap();
        assert!(hub.register_device(next, profile));
        let live = hub.device("lr").unwrap();
        assert!(live.online);
        assert!(live.now_playing.is_none() && live.screen.is_none() && live.telemetry.is_none());
        let idle =
            || hub.wait_for_device("lr", std::time::Duration::ZERO, |d| d.now_playing.is_none());
        assert!(!idle().await, "registration alone cannot acknowledge Stop");
        hub.handle_event(
            next,
            RemoteEvent::DeviceState {
                device_id: "lr".into(),
                device_name: "Living Room".into(),
                screen: String::new(),
                now_playing: None,
                telemetry: None,
            },
        );
        assert!(idle().await);
    }
}
