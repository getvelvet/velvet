//! Direct-play TV embedded & external subtitle endpoints.
//!
//! Serves direct-play TVs (LG webOS, Tizen, etc.) that play an MKV stream straight
//! from its resolved URL via Starfish/AVPlay without creating a Watch Here remux
//! session. Reuses the exact Phase 2 `Cues`-guided windowed MKV extractor and
//! `NOTE velvet` WebVTT contract, authenticated with the TV's bearer token and
//! bound to the owning device's active playback attempt.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use velvet_proto::{ExternalSubtitle, WatchAudioTrack, WatchSubtitle};

use crate::http::{ApiError, api_error};
use crate::{BrainState, ClientAccess, EnrolledRole};

use super::routes::{
    embedded_window_vtt, external_title_vtt, resolve_preferred_subtitle_lang, sort_subtitles,
};
use super::{
    CueIndex, SUB_WINDOW_SECS, SessionSubKind, SessionSubs, SourceOrigin, SourceRecord, SubSource,
    compute_auto_subtitle, display_ordered_subtitles_with_url, make_external_sub_entry,
    seed_embedded_subtitles,
};

const MAX_DIRECT_SUBS: usize = 64;
const EXTERNALS_TIMEOUT: Duration = Duration::from_secs(6);

pub(crate) struct DirectSubEntry {
    source: SourceRecord,
    cue_index: Option<Arc<CueIndex>>,
    audio_tracks: Vec<WatchAudioTrack>,
    audio_index: Option<usize>,
    duration_secs: Option<f64>,
    preferred_subtitle_lang: Option<String>,
    subs: Mutex<SessionSubs>,
    externals_gate: tokio::sync::Mutex<()>,
}

#[derive(Default)]
pub(crate) struct DirectSubCache {
    entries: HashMap<String, Arc<DirectSubEntry>>,
    order: VecDeque<String>,
}

impl DirectSubCache {
    fn get(&self, pid: &str) -> Option<Arc<DirectSubEntry>> {
        self.entries.get(pid).cloned()
    }

    fn insert(&mut self, pid: String, entry: Arc<DirectSubEntry>) {
        if let Some(slot) = self.entries.get_mut(&pid) {
            *slot = entry;
            return;
        }
        while self.entries.len() >= MAX_DIRECT_SUBS {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(pid.clone());
        self.entries.insert(pid, entry);
    }

    pub(crate) fn remove(&mut self, pid: &str) {
        self.entries.remove(pid);
        self.order.retain(|k| k != pid);
    }

    #[cfg(test)]
    pub(crate) fn is_empty_for_tests(&self, pid: &str) -> bool {
        !self.entries.contains_key(pid)
    }
}

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/streams/{playback_id}/tracks", get(direct_tracks))
        .route(
            "/api/v1/streams/{playback_id}/subs/{id}",
            get(direct_subtitle_vtt),
        )
}

#[derive(Debug, Deserialize)]
struct TracksQuery {
    #[serde(default)]
    externals: Option<u8>,
    #[serde(default)]
    start: Option<f64>,
    #[serde(default)]
    audio_index: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct DirectSubQuery {
    #[serde(default)]
    from: Option<f64>,
}

#[derive(Debug, Serialize)]
struct DirectTracksResponse {
    playback_id: String,
    duration_secs: Option<f64>,
    cues: &'static str,
    subtitles: Vec<WatchSubtitle>,
    auto_subtitle: Option<u32>,
    audio_tracks: Vec<WatchAudioTrack>,
    audio_index: Option<usize>,
    preferred_subtitle_lang: Option<String>,
    externals_pending: bool,
}

fn authorize_source(access: Option<&ClientAccess>, source: &SourceRecord) -> Result<(), ApiError> {
    if let Some(ClientAccess::Enrolled(EnrolledRole::Tv(device_id))) = access
        && source.owner_device.as_deref() != Some(device_id.as_str())
    {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "playback does not belong to this device",
        ));
    }
    Ok(())
}

async fn get_or_init_entry(
    state: &Arc<BrainState>,
    pid: &str,
    access: Option<&ClientAccess>,
) -> Result<Arc<DirectSubEntry>, ApiError> {
    let source = state.watch.source(pid).ok_or_else(|| {
        api_error(
            StatusCode::NOT_FOUND,
            "playback source not found or expired",
        )
    })?;
    authorize_source(access, &source)?;

    // A relayed addon stream is read through its relay, and a relay that is
    // over can show no track: the play it belonged to has ended, and the
    // answer is the one an expired stream gets. Asked before anything
    // remembered is used; it costs no request.
    if let SourceOrigin::Addon { relay, addons } = source.origin()
        && let Some(ended) = addons.ended(relay)
    {
        return Err(crate::http::playback_error(ended.for_remote()));
    }

    if let Some(existing) = state
        .watch
        .direct_subs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(pid)
    {
        return Ok(existing);
    }

    // Refuse private/loopback upstream URLs unless private sources are explicitly permitted.
    if !state.watch.upstream_allowed(&source).await {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "playback source is not reachable",
        ));
    }

    let probed = crate::plans::probe_source(state, &source).await;
    let cue_index = probed.as_ref().and_then(|p| p.cue_index.clone());
    let is_anime = source
        .media_id
        .as_deref()
        .is_some_and(crate::plans::is_anime_media);
    let playback_prefs = crate::household::load_playback_prefs(state)
        .await
        .unwrap_or_default();
    let preferred_audio_lang = crate::plans::resolve_preferred_audio_lang(
        state,
        source.media_id.as_deref(),
        source.media_id.as_deref().and_then(crate::parse_work_id),
        is_anime,
        None,
        None,
        &playback_prefs,
    )
    .await;
    let facts = probed.as_ref().map(|p| {
        p.facts
            .clone()
            .with_audio_hints(None, is_anime, preferred_audio_lang.as_deref())
    });
    let facts = facts.as_ref();
    let duration_secs = facts
        .and_then(|f| f.duration_ms)
        .map(|ms| ms as f64 / 1000.0);
    let audio_tracks = facts
        .map(|f| f.watch_audio_tracks())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| source.audio_tracks.clone());
    let audio_index = facts
        .and_then(|f| f.main_audio.map(|m| m.index))
        .or(source.audio_index);
    let preferred_subtitle_lang =
        resolve_preferred_subtitle_lang(state, source.media_id.as_deref(), None, facts).await;

    let mut subs = seed_embedded_subtitles(cue_index.as_deref());
    // Local and adapter sidecars are fast and locally indexed; seed them up front.
    // (A relayed addon stream has none.)
    let seed_sidecars = match source.origin() {
        SourceOrigin::Local(_) | SourceOrigin::Adapter { .. } => true,
        SourceOrigin::Http { .. } | SourceOrigin::Addon { .. } => false,
    };
    if seed_sidecars
        && let Some(media_id) = source.media_id.as_deref()
        && let Some(local_subs) = crate::playhead::source_subtitles(
            state,
            &source,
            media_id,
            source.season,
            source.episode,
            preferred_subtitle_lang.as_deref(),
            None,
        )
        .await
    {
        for sub in local_subs {
            let id = subs.next_id();
            subs.entries.push(make_external_sub_entry(id, sub, true));
        }
        subs.externals_loaded = true;
    }

    let entry = Arc::new(DirectSubEntry {
        source,
        cue_index,
        audio_tracks,
        audio_index,
        duration_secs,
        preferred_subtitle_lang,
        subs: Mutex::new(subs),
        externals_gate: tokio::sync::Mutex::new(()),
    });

    let mut cache = state
        .watch
        .direct_subs()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(winner) = cache.get(pid) {
        return Ok(winner);
    }
    cache.insert(pid.to_owned(), entry.clone());
    Ok(entry)
}

async fn ensure_externals(
    state: &Arc<BrainState>,
    entry: &Arc<DirectSubEntry>,
    peer: Option<std::net::IpAddr>,
) {
    if entry
        .subs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .externals_loaded
    {
        return;
    }
    let _guard = entry.externals_gate.lock().await;
    if entry
        .subs
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .externals_loaded
    {
        return;
    }
    let Some(media_id) = entry.source.media_id.as_deref().filter(|m| !m.is_empty()) else {
        entry
            .subs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .externals_loaded = true;
        return;
    };
    let pref = entry.preferred_subtitle_lang.as_deref();
    let res = tokio::time::timeout(
        EXTERNALS_TIMEOUT,
        crate::playhead::source_subtitles(
            state,
            &entry.source,
            media_id,
            entry.source.season,
            entry.source.episode,
            pref,
            peer,
        ),
    )
    .await;
    // Never cache a transient error or timeout as permanently empty.
    let Ok(Some(mut found)) = res else {
        return;
    };
    sort_subtitles(&mut found, pref);
    let mut subs = entry.subs.lock().unwrap_or_else(|e| e.into_inner());
    for sub in found {
        let id = subs.next_id();
        subs.entries.push(make_external_sub_entry(id, sub, false));
    }
    subs.externals_loaded = true;
}

async fn direct_tracks(
    State(state): State<Arc<BrainState>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    access: Option<Extension<ClientAccess>>,
    headers: HeaderMap,
    Path(playback_id): Path<String>,
    Query(query): Query<TracksQuery>,
) -> Result<Response, ApiError> {
    let pid = playback_id.trim();
    if pid.is_empty() || pid.len() > 128 {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid playback_id"));
    }
    let entry = get_or_init_entry(&state, pid, access.as_ref().map(|Extension(a)| a)).await?;
    if query.externals == Some(1) {
        let peer = crate::http::direct_lan_sync_peer(&state, connect.as_ref(), &headers);
        ensure_externals(&state, &entry, peer).await;
    }

    let selected_audio_idx = query.audio_index.or(entry.audio_index);
    let selected_audio_lang = selected_audio_idx
        .and_then(|idx| entry.audio_tracks.iter().find(|t| t.index == idx))
        .and_then(|t| t.lang.as_deref())
        .and_then(crate::subtitles::normalize_lang_code);

    let (subtitles, auto_subtitle, externals_pending, auto_embedded_slot) = {
        let mut subs = entry.subs.lock().unwrap_or_else(|e| e.into_inner());
        let effective_pref = match selected_audio_lang.as_deref() {
            Some("en") => None,
            Some(_) => Some("en"),
            None => entry.preferred_subtitle_lang.as_deref(),
        };
        let computed = compute_auto_subtitle(
            &subs.entries,
            &entry.audio_tracks,
            selected_audio_idx,
            effective_pref,
        );
        let picked = match subs.last_auto {
            Some((prev_audio, Some(prev_id)))
                if prev_audio == selected_audio_idx && subs.by_id(prev_id).is_some() =>
            {
                Some(prev_id)
            }
            _ => {
                subs.last_auto = Some((selected_audio_idx, computed));
                computed
            }
        };
        let ordered = display_ordered_subtitles_with_url(
            &subs.entries,
            effective_pref,
            |id| format!("/api/v1/streams/{pid}/subs/{id}.vtt"),
            |_| String::new(),
        );
        let auto_slot = picked.and_then(|id| match subs.by_id(id).map(|e| &e.kind) {
            Some(SessionSubKind::Embedded { track_slot, .. }) => Some(*track_slot),
            _ => None,
        });
        (ordered, picked, !subs.externals_loaded, auto_slot)
    };

    // Prewarm the first 60 s window around `start` for an auto-selected embedded track.
    if let (Some(slot), Some(cue_index)) = (auto_embedded_slot, entry.cue_index.clone()) {
        let start = query
            .start
            .filter(|s| s.is_finite() && *s >= 0.0)
            .unwrap_or(0.0);
        let start_win = ((start as u64) / SUB_WINDOW_SECS) as u32;
        state.watch.prewarm_embedded_source_window(
            entry.source.clone(),
            cue_index,
            slot,
            start_win,
        );
    }

    let cues = match entry.cue_index.as_ref() {
        Some(idx) if idx.tracks.iter().any(|t| t.addressable) => "present",
        _ if entry.source.is_matroska() => "absent",
        _ => "unknown",
    };

    let body = DirectTracksResponse {
        playback_id: pid.to_owned(),
        duration_secs: entry.duration_secs,
        cues,
        subtitles,
        auto_subtitle,
        audio_tracks: entry.audio_tracks.clone(),
        audio_index: selected_audio_idx,
        preferred_subtitle_lang: entry.preferred_subtitle_lang.clone(),
        externals_pending,
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

async fn direct_subtitle_vtt(
    State(state): State<Arc<BrainState>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    access: Option<Extension<ClientAccess>>,
    headers: HeaderMap,
    Path((playback_id, raw_id)): Path<(String, String)>,
    Query(query): Query<DirectSubQuery>,
) -> Result<Response, ApiError> {
    let pid = playback_id.trim();
    if pid.is_empty() || pid.len() > 128 {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid playback_id"));
    }
    let id: u32 = raw_id
        .strip_suffix(".vtt")
        .unwrap_or(&raw_id)
        .parse()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid subtitle track id"))?;
    if let Some(from) = query.from
        && (!from.is_finite() || from < 0.0 || from > 86_400.0)
    {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid from timestamp"));
    }

    let entry = get_or_init_entry(&state, pid, access.as_ref().map(|Extension(a)| a)).await?;

    let (picked, siblings) = {
        let subs = entry.subs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(picked) = subs.by_id(id).cloned() else {
            return Err(api_error(StatusCode::NOT_FOUND, "subtitle track not found"));
        };
        let sibs: Vec<ExternalSubtitle> = match &picked.kind {
            SessionSubKind::External(ext) => subs
                .entries
                .iter()
                .filter_map(|e| {
                    if e.id == id {
                        return None;
                    }
                    let SessionSubKind::External(other) = &e.kind else {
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
            SessionSubKind::Embedded { .. } => Vec::new(),
        };
        (picked, sibs)
    };

    let vtt = match picked.kind {
        SessionSubKind::Embedded { track_slot, .. } => {
            let index = entry.cue_index.as_ref().ok_or_else(|| {
                api_error(StatusCode::NOT_FOUND, "embedded subtitle index unavailable")
            })?;
            let src = SubSource {
                source: &entry.source,
                cue_index: index,
            };
            embedded_window_vtt(
                &state,
                src,
                track_slot,
                entry.duration_secs,
                0.0,
                query.from,
                None,
                0,
            )
            .await
            .ok_or_else(|| {
                api_error(
                    StatusCode::BAD_GATEWAY,
                    "embedded subtitle window unavailable",
                )
            })?
        }
        SessionSubKind::External(subtitle) => {
            let peer = crate::http::direct_lan_sync_peer(&state, connect.as_ref(), &headers);
            let base = external_title_vtt(&state, &entry.source, &subtitle, &siblings, peer)
                .await
                .ok_or_else(|| {
                    api_error(StatusCode::BAD_GATEWAY, "external subtitle unavailable")
                })?;
            if query.from.is_some() {
                let dur = entry.duration_secs.unwrap_or(14_400.0).max(0.0);
                let note = format!("NOTE velvet from=0.000 until={dur:.3} complete=1");
                super::subtitle_text::add_vtt_header_line(&base, &note)
            } else {
                base
            }
        }
    };

    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/vtt; charset=utf-8"),
            (header::CACHE_CONTROL, "private, max-age=60"),
        ],
        vtt,
    )
        .into_response())
}
