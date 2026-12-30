//! Direct-play TV embedded & external subtitle endpoints.
//!
//! Serves direct-play TVs (LG webOS, Tizen, etc.) that play an MKV stream straight
//! from its resolved URL via Starfish/AVPlay without creating a Watch Here remux
//! session. Reuses the exact Phase 2 `Cues`-guided windowed MKV extractor and
//! `NOTE velvet` WebVTT contract, authenticated with the TV's bearer token and
//! bound to the owning device's active playback attempt.

use std::collections::{HashMap, HashSet, VecDeque};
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
    subtitles_off: bool,
    inventory: Mutex<SubInventory>,
    externals_gate: tokio::sync::Mutex<()>,
}

struct SubInventory {
    tracks: SessionSubs,
    // Keep track ids stable when another language is requested. Reuse a
    // completed search for the same language and never cache a timeout.
    loaded: HashSet<String>,
    auto_language: Option<String>,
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

    pub(crate) fn expire(&mut self, ttl: Duration) {
        self.entries
            .retain(|_, entry| entry.source.registered.elapsed() < ttl);
        self.order.retain(|pid| self.entries.contains_key(pid));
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

/// Only these two endpoints can use the originating playback's viewer
/// instead of the screen's current profile.
pub(crate) fn is_direct_route(path: &str) -> bool {
    let Some((id, route)) = path
        .strip_prefix("/api/v1/streams/")
        .and_then(|p| p.split_once('/'))
    else {
        return false;
    };
    !id.is_empty()
        && (route == "tracks"
            || route
                .strip_prefix("subs/")
                .is_some_and(|id| !id.is_empty() && !id.contains('/')))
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
    #[serde(default)]
    preferred_subtitle_lang: Option<String>,
}

#[derive(Deserialize)]
struct DirectSubQuery {
    original: Option<u8>,
    v: Option<String>,
    #[serde(default)]
    from: Option<f64>,
}

/// The variant id is a capability: never printed.
impl std::fmt::Debug for DirectSubQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectSubQuery")
            .field("original", &self.original)
            .field("v", &self.v.as_ref().map(|_| "<redacted>"))
            .field("from", &self.from)
            .finish()
    }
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

pub(crate) fn authorize_source(
    access: Option<&ClientAccess>,
    source: &SourceRecord,
) -> Result<(), ApiError> {
    let wrong_tv = matches!(access, Some(ClientAccess::Enrolled(EnrolledRole::Tv(device)))
        if source.owner_device.as_ref() != Some(device));
    let wrong_room = crate::profiles::current_device()
        .zip(source.owner_device.as_ref())
        .is_some_and(|(room, device)| &room != device);
    if wrong_tv || wrong_room {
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
    headers: &HeaderMap,
    requested: Option<&str>,
) -> Result<(Arc<DirectSubEntry>, Option<String>), ApiError> {
    let mut source = state.watch.source(pid).ok_or_else(|| {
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

    let existing = state
        .watch
        .direct_subs()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(pid);
    let unavailable = |_| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "playback storage unavailable",
        )
    };
    if let Some(entry) = &existing {
        source.viewer.clone_from(&entry.source.viewer);
    } else if let Some(lease) = state
        .db
        .playhead_by_playback(pid)
        .await
        .map_err(unavailable)?
    {
        if source.owner_device.is_some() && source.owner_device != lease.owner_device {
            return Err(api_error(StatusCode::FORBIDDEN, "playback changed devices"));
        }
        source.viewer = lease.key.viewer_id;
    }
    let current = velvet_db::viewer::current();
    let expected = crate::profiles::profile_header(headers)?;
    if expected
        .as_deref()
        .is_some_and(|id| id != source.viewer && id != current)
        || (current != source.viewer
            && source.viewer != velvet_db::HOUSEHOLD_VIEWER
            && source.viewer != velvet_db::viewer::GUEST
            && state
                .db
                .viewer_retired(&source.viewer)
                .await
                .map_err(unavailable)?)
    {
        return Err(api_error(StatusCode::CONFLICT, "profile_changed"));
    }
    // A screen that switched to another viewer must not apply that viewer's
    // language to the old play. Original headers and legacy requests work.
    let original = expected.map_or_else(
        || current == source.viewer || crate::profiles::current_device().is_none(),
        |id| id == source.viewer,
    );
    let preferred = requested
        .filter(|_| original)
        .and_then(crate::subtitles::normalize_lang_code);
    let entry = match existing {
        Some(entry) => entry,
        None => {
            velvet_db::viewer::scope(source.viewer.clone(), init_entry(state, pid, source)).await?
        }
    };
    let preferred = preferred.or_else(|| entry.preferred_subtitle_lang.clone());
    Ok((entry, preferred))
}

async fn init_entry(
    state: &Arc<BrainState>,
    pid: &str,
    source: SourceRecord,
) -> Result<Arc<DirectSubEntry>, ApiError> {
    // Refuse private/loopback upstream URLs unless private sources are explicitly permitted.
    if !state.watch.upstream_allowed(&source).await {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "playback source is not reachable",
        ));
    }

    let probed = crate::plans::probe_source(state, &source).await;
    let mut cue_index = probed.as_ref().and_then(|p| p.cue_index.clone());
    if let Some(p) = &probed
        && cue_index.is_none()
        && (!matches!(source.origin(), SourceOrigin::Http { .. }) || source.sync_lan.is_some())
    {
        cue_index = crate::subsync::speech::mp4_index(state, &source, p).await;
    }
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
        match crate::subtitles::normalize_lang_code(&playback_prefs.subtitle_lang) {
            Some(lang) => Some(lang),
            None => {
                resolve_preferred_subtitle_lang(
                    state,
                    source.media_id.as_deref(),
                    source.media_id.as_deref().and_then(crate::parse_work_id),
                    facts,
                )
                .await
            }
        };
    let inventory = SubInventory {
        tracks: seed_embedded_subtitles(cue_index.as_deref()),
        loaded: HashSet::new(),
        auto_language: None,
    };
    let entry = Arc::new(DirectSubEntry {
        source,
        cue_index,
        audio_tracks,
        audio_index,
        duration_secs,
        preferred_subtitle_lang,
        subtitles_off: playback_prefs.subtitle_default == "off",
        inventory: Mutex::new(inventory),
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
    drop(cache);
    state.watch.spawn_reaper();
    Ok(entry)
}

async fn ensure_externals(
    state: &Arc<BrainState>,
    entry: &Arc<DirectSubEntry>,
    peer: Option<std::net::IpAddr>,
    pref: Option<&str>,
    sidecars: bool,
) {
    let _guard = entry.externals_gate.lock().await;
    let lang = pref.unwrap_or("en");
    if entry
        .inventory
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .loaded
        .contains(lang)
    {
        return;
    }
    let found = match entry.source.media_id.as_deref().filter(|m| !m.is_empty()) {
        None => Vec::new(),
        Some(media_id) => {
            let res = tokio::time::timeout(
                EXTERNALS_TIMEOUT,
                velvet_db::viewer::scope(
                    entry.source.viewer.clone(),
                    crate::playhead::source_subtitles(
                        state,
                        &entry.source,
                        media_id,
                        entry.source.season,
                        entry.source.episode,
                        pref,
                        peer,
                    ),
                ),
            )
            .await;
            let Ok(Some(mut found)) = res else {
                return;
            };
            sort_subtitles(&mut found, pref);
            found
        }
    };
    let mut inventory = entry.inventory.lock().unwrap_or_else(|e| e.into_inner());
    let subs = &mut inventory.tracks;
    for sub in found {
        if subs.entries.iter().any(|e| matches!(&e.kind, SessionSubKind::External(other)
            if other.provider == sub.provider && other.id == sub.id && other.language == sub.language)) {
            continue;
        }
        let id = subs.next_id();
        subs.entries
            .push(make_external_sub_entry(id, sub, sidecars));
    }
    inventory.loaded.insert(lang.to_owned());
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
    let (entry, preferred) = get_or_init_entry(
        &state,
        pid,
        access.as_ref().map(|Extension(a)| a),
        &headers,
        query.preferred_subtitle_lang.as_deref(),
    )
    .await?;
    // Local and adapter sidecars are indexed and can be offered immediately.
    let sidecars = matches!(
        entry.source.origin(),
        SourceOrigin::Local(_) | SourceOrigin::Adapter { .. }
    );
    if sidecars || query.externals == Some(1) {
        let peer = crate::http::direct_lan_sync_peer(&state, connect.as_ref(), &headers);
        ensure_externals(&state, &entry, peer, preferred.as_deref(), sidecars).await;
    }

    let selected_audio_idx = query.audio_index.or(entry.audio_index);
    let (subtitles, auto_subtitle, externals_pending, auto_embedded_slot) = {
        let mut inventory = entry.inventory.lock().unwrap_or_else(|e| e.into_inner());
        let effective_pref = preferred.as_deref();
        let pending = !inventory.loaded.contains(effective_pref.unwrap_or("en"));
        if inventory.auto_language != preferred {
            inventory.auto_language.clone_from(&preferred);
            inventory.tracks.last_auto = None;
        }
        let subs = &mut inventory.tracks;
        let picked = match subs.last_auto {
            _ if entry.subtitles_off => None,
            Some((prev_audio, Some(prev_id)))
                if prev_audio == selected_audio_idx && subs.by_id(prev_id).is_some() =>
            {
                Some(prev_id)
            }
            _ => {
                let computed = compute_auto_subtitle(
                    &subs.entries,
                    &entry.audio_tracks,
                    selected_audio_idx,
                    effective_pref,
                );
                subs.last_auto = Some((selected_audio_idx, computed));
                computed
            }
        };
        let mut ordered = display_ordered_subtitles_with_url(
            &subs.entries,
            effective_pref,
            |id| format!("/api/v1/streams/{pid}/subs/{id}.vtt"),
            |_| String::new(),
        );
        state.watch.speech.inventory(
            &entry.source,
            None,
            crate::http::direct_peer(connect.as_ref(), &headers),
            selected_audio_idx,
            entry.cue_index.as_ref(),
            &subs.entries,
            &mut ordered,
        );
        let picked = state.watch.speech.ranked(&ordered, picked).or(picked);
        let auto_slot = picked.and_then(|id| match subs.by_id(id).map(|e| &e.kind) {
            Some(SessionSubKind::Embedded { track_slot, .. }) => Some(*track_slot),
            _ => None,
        });
        (ordered, picked, pending, auto_slot)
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
        preferred_subtitle_lang: preferred,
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

    let (entry, preferred) = get_or_init_entry(
        &state,
        pid,
        access.as_ref().map(|Extension(a)| a),
        &headers,
        None,
    )
    .await?;

    // A player may reload an existing sidecar URL after the track cache
    // was evicted, without first requesting a fresh manifest.
    if matches!(
        entry.source.origin(),
        SourceOrigin::Local(_) | SourceOrigin::Adapter { .. }
    ) && entry
        .inventory
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .loaded
        .is_empty()
    {
        ensure_externals(&state, &entry, None, preferred.as_deref(), true).await;
    }

    let (picked, siblings) = {
        let inventory = entry.inventory.lock().unwrap_or_else(|e| e.into_inner());
        let subs = &inventory.tracks;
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

    let variant = query.v.as_deref().filter(|_| query.original != Some(1));
    let model = if let Some(v) = variant {
        Some(
            state
                .watch
                .speech
                .variant(
                    v,
                    &entry.source,
                    None,
                    picked.id,
                    crate::http::direct_peer(connect.as_ref(), &headers),
                )
                .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "unknown subtitle variant"))?,
        )
    } else {
        None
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
                model,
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
            let base = external_title_vtt(&state, &entry.source, &subtitle, &siblings, variant)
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
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        vtt,
    )
        .into_response())
}
