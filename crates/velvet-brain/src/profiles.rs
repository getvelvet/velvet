//! A viewing identity belongs to the room or to the session that left it.
//! Only Brain chooses the identity. Headers from a phone identify the room
//! and guard against sending a stale action after another screen switched it.
use crate::{
    BrainState, ClientAccess,
    http::{ApiError, api_error},
};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use std::borrow::Borrow;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use velvet_db::{EnrolledRole, profiles::StoredProfile, viewer};
use velvet_proto::{
    Audience, PlaybackAction, PlaybackPrefs, RemoteEvent,
    profiles::{
        AdapterSourceSummary, EVERYONE, GUEST, MaturityCeiling, PinUnlockResponse, Profile,
        Profiles, SourceMatching, SourcePolicy, UnratedPolicy,
    },
};

const MAX_NAMED: usize = 16;
const DEVICE: &str = "x-velvet-device";
const PROFILE: &str = "x-velvet-profile";
const VIEWER_TOKEN: &str = "x-velvet-viewer-token";
/// Followed by a device ID. Holds an [`ActiveAudience`].
const ACTIVE_PREFIX: &str = "device_active_audience:";

tokio::task_local! {
    static PIN_CLIENT: String;
    static DEVICE_ID: Option<String>;
}

pub(crate) fn current_device() -> Option<String> {
    DEVICE_ID.try_with(Clone::clone).ok().flatten()
}

/// Older TV clients identify their room only in the play or resolve body.
/// Capture its viewer before any slow I/O. Newer callers already have the
/// middleware snapshot, so only check that the body names the same room.
pub(crate) async fn with_room<T>(
    state: &BrainState,
    device: Option<&str>,
    expected: Option<String>,
    operation: impl Future<Output = Result<T, ApiError>>,
) -> Result<T, ApiError> {
    let Some(device) = device else {
        return operation.await;
    };
    if let Some(current) = current_device() {
        if current != device {
            return Err(conflict());
        }
        return operation.await;
    }
    let device = validate_room(None, Some(device))?;
    let id = active(state, device.as_deref());
    if expected.is_some_and(|value| value != id) {
        return Err(conflict());
    }
    DEVICE_ID.scope(device, viewer::scope(id, operation)).await
}

fn validate_room(
    access: Option<&ClientAccess>,
    device: Option<&str>,
) -> Result<Option<String>, ApiError> {
    if let Some(ClientAccess::Enrolled(EnrolledRole::Tv(own))) = access {
        if device.is_some_and(|d| d != own) {
            return Err(api_error(
                StatusCode::FORBIDDEN,
                "a TV can only act on its own room",
            ));
        }
        return Ok(Some(own.clone()));
    }
    if device
        .is_some_and(|s| s.trim().is_empty() || s.len() > 256 || s.chars().any(char::is_control))
    {
        return Err(bad("invalid device"));
    }
    Ok(device.map(ToOwned::to_owned))
}

fn bad(message: &str) -> ApiError {
    api_error(StatusCode::BAD_REQUEST, message)
}
fn conflict() -> ApiError {
    api_error(StatusCode::CONFLICT, "profile_changed")
}
fn unavailable(err: anyhow::Error) -> ApiError {
    tracing::warn!(error=%err,"profile storage unavailable");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "profile storage unavailable",
    )
}

pub(crate) fn viewer_for(audience: &Audience) -> String {
    audience.viewer_id().unwrap_or_else(|| GUEST.to_owned())
}

fn active(state: &BrainState, room: Option<&str>) -> String {
    room.map(|d| viewer_for(&state.hub.audience(d)))
        .unwrap_or_else(|| EVERYONE.to_owned())
}

/// Whether a browser with no TV may act as `id`. It names its own viewer, so a profile
/// with a PIN also takes the token that entering the PIN returned. Everyone needs none:
/// it is what a request without any context has always been.
async fn admit_browser(state: &BrainState, id: &str, headers: &HeaderMap) -> Result<(), ApiError> {
    if matches!(id, EVERYONE | GUEST) {
        return Ok(());
    }
    // Temporary names only ever belonged to a TV.
    if !state.content_profiles.read().unwrap().contains_key(id) {
        return Err(conflict());
    }
    let pins = state
        .db
        .profile_pin_summaries()
        .await
        .map_err(unavailable)?;
    let Some((_, length)) = pins.iter().find(|(pinned, _)| pinned == id) else {
        return Ok(());
    };
    let proven = headers
        .get(VIEWER_TOKEN)
        .and_then(|token| token.to_str().ok())
        .is_some_and(|token| state.pin_auth.validate_viewer_token(token, id));
    if proven {
        return Ok(());
    }
    // Not `PIN_REQUIRED`: no PIN sent along with this request would help. The browser has
    // to choose the profile again.
    Err(crate::http::coded_error(
        StatusCode::FORBIDDEN,
        "VIEWER_TOKEN_REQUIRED",
        "Choose this profile again and enter its PIN.",
        None,
    )
    .with_fields(serde_json::json!({"pin_target":id,"pin_length":length})))
}

/// [`admit_browser`] as a yes or no. Failing to read the profiles is neither.
async fn admitted(state: &BrainState, id: &str, headers: &HeaderMap) -> Result<bool, ApiError> {
    match admit_browser(state, id, headers).await {
        Ok(()) => Ok(true),
        Err(err) if err.status() == StatusCode::SERVICE_UNAVAILABLE => Err(err),
        Err(_) => Ok(false),
    }
}

async fn browser_viewer(state: &BrainState, headers: &HeaderMap) -> Result<String, ApiError> {
    let Some(id) = profile_header(headers)? else {
        return Ok(EVERYONE.into());
    };
    admit_browser(state, &id, headers).await?;
    Ok(id)
}

fn header_text<'a>(req: &'a Request, key: &str) -> Result<Option<&'a str>, ApiError> {
    req.headers()
        .get(key)
        .map(|v| v.to_str().map_err(|_| bad("invalid profile context")))
        .transpose()
}

/// HTTP headers only carry ASCII. Temporary name-based IDs may contain
/// Unicode, so clients escape just those IDs once. A literal percent sign in
/// an older, unprefixed header stays literal.
pub(crate) fn profile_header(headers: &axum::http::HeaderMap) -> Result<Option<String>, ApiError> {
    let invalid = || bad("invalid profile context");
    let Some(value) = headers.get(PROFILE) else {
        return Ok(None);
    };
    let raw = value.to_str().map_err(|_| invalid())?;
    let Some(encoded) = raw.strip_prefix("utf8:") else {
        return if raw.len() <= 128 && !raw.chars().any(char::is_control) {
            Ok(Some(raw.to_owned()))
        } else {
            Err(invalid())
        };
    };
    if encoded.len() > 3 * 128 {
        return Err(invalid());
    }
    let mut decoded = Vec::with_capacity(encoded.len());
    let mut bytes = encoded.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'%' => {
                let mut hex = || (bytes.next()? as char).to_digit(16).map(|d| d as u8);
                decoded.push(hex().ok_or_else(invalid)? * 16 + hex().ok_or_else(invalid)?);
            }
            b'+' | b'&' | b'=' => return Err(invalid()),
            _ => decoded.push(byte),
        }
    }
    let id = String::from_utf8(decoded).map_err(|_| invalid())?;
    let name = id.strip_prefix("viewer:").ok_or_else(invalid)?;
    if id.is_ascii() || Audience::legacy_viewer_id(name).as_ref() != Some(&id) {
        return Err(invalid());
    }
    Ok(Some(id))
}

pub(crate) async fn scoped(
    State(state): State<Arc<BrainState>>,
    req: Request,
    next: Next,
) -> Response {
    match run_scoped(&state, req, next).await {
        Ok(response) => response,
        Err(err) => err.into_response(),
    }
}

async fn run_scoped(state: &BrainState, req: Request, next: Next) -> Result<Response, ApiError> {
    let device = validate_room(
        req.extensions().get::<ClientAccess>(),
        header_text(&req, DEVICE)?,
    )?;
    let path = req.uri().path();
    let bootstrap = path == "/api/v1/profiles" && req.method() == axum::http::Method::GET;
    // These routes validate their own originating session/lease, which
    // can outlive a room switch.
    let playback = path == "/api/v1/progress"
        || path == "/api/v1/playback/outcome"
        || path == "/api/v1/streams/release"
        || crate::watch::direct_subs::is_direct_route(path)
        || path.starts_with("/api/v1/watch/");
    let id = match device.as_deref() {
        Some(room) => active(state, Some(room)),
        // A browser whose profile was deleted or locked again has to be able to find out,
        // leave it, open the settings with a PIN, and finish what it was playing.
        None => match browser_viewer(state, req.headers()).await {
            Err(err) if bootstrap && err.status() != StatusCode::SERVICE_UNAVAILABLE => {
                EVERYONE.into()
            }
            Err(_)
                if playback
                    || matches!(
                        path,
                        "/api/v1/profiles/select"
                            | "/api/v1/profiles/unlock"
                            | "/api/v1/profiles/lock"
                    ) =>
            {
                EVERYONE.into()
            }
            viewer => viewer?,
        },
    };
    if device.is_some()
        && !bootstrap
        && !playback
        && profile_header(req.headers())?.is_some_and(|expected| expected != id)
    {
        return Err(conflict());
    }
    let personal =
        path.starts_with("/api/v1/profiles") || path.starts_with("/api/v1/radar") || id != EVERYONE;
    if id == GUEST
        && req.method() != axum::http::Method::GET
        && (matches!(
            path,
            "/api/v1/watched"
                | "/api/v1/saved"
                | "/api/v1/progress/batch"
                | "/api/v1/history/remove"
                | "/api/v1/history/restore"
                | "/api/v1/radar"
                | "/api/v1/playback/prefs"
        ) || path.ends_with("/prefs") && path.contains("/works/"))
    {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "Guest night does not save personal changes",
        ));
    }
    let client = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.ip().to_string())
        .unwrap_or_default();
    let mut response = PIN_CLIENT
        .scope(
            client,
            DEVICE_ID.scope(device, viewer::scope(id, next.run(req))),
        )
        .await;
    if personal {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    Ok(response)
}

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/profiles", get(list).post(save))
        .route("/api/v1/profiles/sources", get(sources))
        .route("/api/v1/profiles/pin", post(set_pin))
        .route("/api/v1/profiles/unlock", post(unlock))
        .route("/api/v1/profiles/lock", post(lock))
        .route("/api/v1/profiles/select", post(select))
        .route("/api/v1/profiles/default", post(set_default))
        .route("/api/v1/profiles/delete", post(delete))
        .layer(axum::extract::DefaultBodyLimit::max(8192))
}

#[derive(Default, Deserialize)]
struct Room {
    device_id: Option<String>,
    /// Who a browser with no TV was last watching as.
    viewer_id: Option<String>,
}

async fn list(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    headers: HeaderMap,
    Query(room): Query<Room>,
) -> Result<Json<Profiles>, ApiError> {
    let device = validate_room(
        access.as_ref().map(|e| &e.0),
        room.device_id.or_else(current_device).as_deref(),
    )?;
    let viewer = match room.viewer_id {
        Some(id) if admitted(&state, &id, &headers).await? => id,
        Some(_) => EVERYONE.into(),
        None => viewer::current(),
    };
    snapshot(&state, device.as_deref(), &viewer).await
}

pub(crate) async fn everyone(state: &BrainState) -> anyhow::Result<StoredProfile> {
    let playback = crate::household::legacy_playback_prefs(state).await?;
    Ok(StoredProfile {
        profile: Profile::everyone(),
        playback: PlaybackPrefs::default(),
    }
    .with_playback(playback))
}

fn hydrate_pin(profile: &mut Profile, pins: &[(String, u8)]) {
    profile.pin_length = pins
        .iter()
        .find(|(id, _)| *id == profile.id)
        .map(|(_, len)| *len);
    profile.pin_required = profile.pin_length.is_some();
}

impl BrainState {
    async fn load_viewer(&self, id: &str) -> anyhow::Result<Profile> {
        let mut profile = match id {
            GUEST => Profile::guest(),
            id if id.starts_with("viewer:") => Profile {
                id: id.into(),
                ..Profile::everyone()
            },
            _ => match self.db.stored_profile(id).await? {
                Some(stored) => stored.profile,
                None if id == EVERYONE => Profile::everyone(),
                None => anyhow::bail!("profile unavailable"),
            },
        };
        hydrate_pin(&mut profile, &self.db.profile_pin_summaries().await?);
        Ok(profile)
    }
    pub async fn profile_for_viewer(&self, id: &str) -> Profile {
        self.load_viewer(id).await.unwrap_or_else(|_| Profile {
            id: id.into(),
            is_kids: true,
            unrated_policy: UnratedPolicy::Block,
            source_policy: SourcePolicy {
                allow_external_sources: false,
                allow_catalog_search: false,
                allowed_local_libraries: Some(vec![]),
                allowed_adapter_libraries: Some(vec![]),
            },
            ..Profile::everyone()
        })
    }
    pub async fn active_profile(&self) -> Profile {
        self.profile_for_viewer(&viewer::current()).await
    }
    pub async fn profile_for_device(&self, device_id: &str) -> Profile {
        self.profile_for_viewer(&active(self, Some(device_id)))
            .await
    }
}

pub(crate) fn blocked() -> ApiError {
    crate::http::coded_error(
        StatusCode::FORBIDDEN,
        "CONTENT_BLOCKED",
        "Not available on this profile.",
        None,
    )
}

use crate::parental::{self, TitleEvidence};
use velvet_proto::MediaItem;

// A provider placeholder cannot override a known certificate. On conflicting
// explicit ratings apply the more restrictive one.
fn strictest<'a>(a: Option<&'a str>, b: Option<&'a str>) -> Option<&'a str> {
    if a.and_then(parental::normalize_certification) > b.and_then(parental::normalize_certification)
    {
        a
    } else {
        b
    }
}

/// A media id without the `:season:episode` that [`parental::playback_id`] adds.
fn local_title(id: &str) -> &str {
    match id.match_indices(':').nth(1) {
        Some((at, _)) => &id[..at],
        None => id,
    }
}

fn permitted(profile: &Profile, id: &str, evidence: &TitleEvidence<'_>) -> bool {
    // Only its own live files can vouch for a title no provider knows.
    if (id.starts_with("local:")
        || velvet_db::local::parse_local_show_id(local_title(id)).is_some())
        && !evidence
            .local_libraries
            .iter()
            .any(|l| parental::local_library_allowed(profile, l))
    {
        return false;
    }
    if id.starts_with("adapter:")
        && !evidence.adapter_libraries.iter().any(|id| {
            profile
                .source_policy
                .allowed_adapter_libraries
                .as_ref()
                .is_none_or(|a| a.contains(id))
        })
    {
        return false;
    }
    if id.contains("://") && !parental::external_sources_allowed(profile) {
        return false;
    }
    parental::evaluate_title(profile, evidence).is_ok()
}

impl BrainState {
    // Content gates don't need verifier summaries or playback preferences.
    pub(crate) fn cached_content_profile(&self) -> Option<Profile> {
        let id = viewer::current();
        if let Some(profile) = self.content_profiles.read().unwrap().get(&id) {
            return Some(profile.clone());
        }
        match id.as_str() {
            GUEST => Some(Profile::guest()),
            EVERYONE => Some(Profile::everyone()),
            _ if id.starts_with("viewer:") => Some(Profile {
                id,
                ..Profile::everyone()
            }),
            _ => None,
        }
    }

    pub(crate) async fn content_profile(&self) -> Result<Profile, ApiError> {
        if let Some(profile) = self.cached_content_profile() {
            return Ok(profile);
        }
        self.db
            .stored_profile(&viewer::current())
            .await
            .map_err(unavailable)?
            .map(|s| s.profile)
            .ok_or_else(conflict)
    }

    pub(crate) async fn title_mask(
        &self,
        p: &Profile,
        ids: &[(&str, Option<i64>)],
    ) -> anyhow::Result<Vec<bool>> {
        if !p.is_restricted() {
            return Ok(vec![true; ids.len()]);
        }
        let batch = self.db.resolve_titles_parental_evidence_batch(ids).await?;
        Ok(ids
            .iter()
            .zip(batch.iter())
            .map(|((id, _), e)| permitted(p, id, &e.into()))
            .collect())
    }

    /// Drop what this viewer may not see: cards, or anything that stands for one.
    pub(crate) async fn filter_cards<T: Borrow<MediaItem>>(
        &self,
        p: &Profile,
        mut rows: Vec<&mut Vec<T>>,
    ) -> Result<(), ApiError> {
        if !p.is_restricted() {
            return Ok(());
        }
        let ids: Vec<_> = rows
            .iter()
            .flat_map(|r| r.iter().map(Borrow::borrow))
            .map(|c| (c.id.as_str(), c.work_id))
            .collect();
        let batch = self
            .db
            .resolve_titles_parental_evidence_batch(&ids)
            .await
            .map_err(unavailable)?;
        let mut evidence = batch.iter();
        for row in &mut rows {
            row.retain(|card| {
                let card = card.borrow();
                let mut e =
                    TitleEvidence::from(evidence.next().expect("one evidence row per card"));
                // A folder is made of files that each passed on their own. It
                // has no rating or library of its own to go by.
                if crate::library::is_collection(&card.id) {
                    return true;
                }
                e.certification = strictest(card.certification.as_deref(), e.certification);
                permitted(p, &card.id, &e)
            });
        }
        Ok(())
    }

    pub(crate) async fn require_title(&self, p: &Profile, id: &str) -> Result<(), ApiError> {
        if !p.is_restricted() {
            return Ok(());
        }
        if self
            .title_mask(p, &[(id.trim(), None)])
            .await
            .map_err(unavailable)?[0]
        {
            Ok(())
        } else {
            Err(blocked())
        }
    }
    pub(crate) async fn check_media(&self, id: &str) -> Result<(), ApiError> {
        self.require_title(&self.content_profile().await?, id).await
    }
    pub(crate) async fn check_catalog_card(&self, card: &MediaItem) -> Result<(), ApiError> {
        if let Some(cert) = card
            .certification
            .as_deref()
            .filter(|s| parental::normalize_certification(s).is_some())
            && self.is_catalog_rating(card).await?
        {
            let work = match card.work_id {
                Some(w) => Some(w),
                None => self
                    .db
                    .resolve_legacy_media_id(&card.id)
                    .await
                    .map_err(unavailable)?,
            };
            if let Some(w) = work {
                self.db
                    .set_work_certification(w, Some(cert))
                    .await
                    .map_err(unavailable)?;
            }
        }
        self.authorize_card(card).await
    }

    /// Whether a card's rating is the catalog's. One from an `.nfo` speaks for a
    /// single copy or folder and must not become the work's.
    async fn is_catalog_rating(&self, card: &MediaItem) -> Result<bool, ApiError> {
        if velvet_db::local::parse_local_show_id(&card.id).is_some() {
            return Ok(false);
        }
        let (libraries, rating) = self
            .db
            .local_backing_for_media_or_work(&card.id, card.work_id)
            .await
            .map_err(unavailable)?;
        if libraries.is_empty() || rating.is_none() {
            return Ok(true);
        }
        let stored = self
            .db
            .get_catalog_item(&card.id)
            .await
            .map_err(unavailable)?;
        Ok(stored.is_some_and(|item| item.certification == card.certification))
    }

    // Inventory ratings belong to individual copies or episodes. Never
    // promote one to a work-wide rating merely by opening its detail card.
    pub(crate) async fn authorize_card(&self, card: &MediaItem) -> Result<(), ApiError> {
        let p = self.content_profile().await?;
        if !p.is_restricted() {
            return Ok(());
        }
        let batch = self
            .db
            .resolve_titles_parental_evidence_batch(&[(&card.id, card.work_id)])
            .await
            .map_err(unavailable)?;
        let mut e = TitleEvidence::from(&batch[0]);
        e.certification = strictest(card.certification.as_deref(), e.certification);
        if permitted(&p, &card.id, &e) {
            Ok(())
        } else {
            Err(blocked())
        }
    }

    pub(crate) async fn check_playback(
        &self,
        device: Option<&str>,
        id: &str,
        season: Option<u16>,
        episode: Option<u16>,
        stream: Option<&str>,
    ) -> Result<(), ApiError> {
        let media = parental::playback_id(id, season, episode);
        let id = media.as_ref();
        let viewer = self.content_profile().await?;
        let mut profiles = vec![viewer];
        if let Some(d) = device
            && active(self, Some(d)) != viewer::current()
        {
            profiles.push(self.profile_for_device(d).await);
        }
        for p in profiles.iter().filter(|p| p.is_restricted()) {
            self.require_title(p, id).await?;
            if let Some(source) = stream
                && !self
                    .source_allowed(p, source, id)
                    .await
                    .map_err(unavailable)?
            {
                return Err(blocked());
            }
        }
        Ok(())
    }

    // Identify the selected file from the inventory. Client display labels
    // and provider names are never authority for library membership.
    pub(crate) async fn source_allowed(
        &self,
        p: &Profile,
        source: &str,
        media: &str,
    ) -> anyhow::Result<bool> {
        if !p.is_restricted() {
            return Ok(true);
        }
        let (cert, local, adapter) = if let Some(id) = crate::local::file_id(source) {
            let Some(file) = self.db.local_file(id).await? else {
                return Ok(false);
            };
            if !parental::local_library_allowed(p, &file.library_id) {
                return Ok(false);
            }
            // An extra is as mature as the title it comes with, whatever title
            // the request names.
            if file.media_kind == velvet_db::local::VIDEO_KIND
                && !self
                    .title_mask(p, &[(&format!("local:{id}"), None)])
                    .await?[0]
            {
                return Ok(false);
            }
            (file.certification, vec![file.library_id], Vec::new())
        } else if let Some(uid) = crate::adapters::variant_uid_from_candidate_id(source) {
            let Some(row) = self.db.adapter_variant(uid).await? else {
                return Ok(false);
            };
            let item = row.item;
            if !parental::adapter_library_allowed(p, &item.adapter_id, &item.library_keys) {
                return Ok(false);
            }
            let mut keys: Vec<_> = item
                .library_keys
                .iter()
                .map(|k| format!("{}/{k}", item.adapter_id))
                .collect();
            keys.push(item.adapter_id);
            (item.certification, Vec::new(), keys)
        } else {
            if !parental::external_sources_allowed(p) {
                return Ok(false);
            }
            (None, Vec::new(), Vec::new())
        };
        let title = self.db.resolve_title_parental_evidence(media, None).await?;
        let evidence = TitleEvidence {
            certification: strictest(cert.as_deref(), title.certification.as_deref()),
            certifications: &title.certifications,
            local_libraries: &local,
            adapter_libraries: &adapter,
        };
        Ok(parental::evaluate_title(p, &evidence).is_ok())
    }
}

async fn sources(
    State(state): State<Arc<BrainState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // The wire summary adds enabled to the v1 local library summary. Build
    // only the display fields, never serialize a config, scope or AdapterInfo.
    let local_libraries: Vec<_> = state
        .local_configs()
        .into_iter()
        .map(|l| {
            serde_json::json!({
                "id":l.id, "name":l.name, "kind":l.kind.as_str(), "enabled":l.enabled
            })
        })
        .collect();
    let scopes = state.db.adapter_scopes().await.map_err(unavailable)?;
    let mut adapters = Vec::new();
    for info in state.adapters.describe_all(&state.db, false).await {
        let libraries = scopes
            .iter()
            .find(|s| s.adapter_id == info.id)
            .map(|s| s.library_entries.clone())
            .unwrap_or_default();
        adapters.push(AdapterSourceSummary {
            id: info.id,
            name: info.name,
            kind: info.kind.as_str().into(),
            libraries,
        });
    }
    adapters.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Json(
        serde_json::json!({"local_libraries":local_libraries,"adapters":adapters}),
    ))
}

pub(crate) async fn guardian_length(state: &BrainState) -> Result<Option<u8>, ApiError> {
    Ok(state
        .db
        .profile_pin_summaries()
        .await
        .map_err(unavailable)?
        .into_iter()
        .find(|(id, _)| id == EVERYONE)
        .map(|(_, n)| n))
}
fn token(headers: &HeaderMap) -> Option<&str> {
    headers.get("x-velvet-parental-token")?.to_str().ok()
}
pub(crate) fn granted(state: &BrainState, headers: &HeaderMap, scope: &str) -> bool {
    token(headers).is_some_and(|t| state.pin_auth.validate_unlock_token(t, scope))
}
pub(crate) fn required(id: &str, len: u8) -> ApiError {
    crate::http::coded_error(
        StatusCode::FORBIDDEN,
        "PIN_REQUIRED",
        "Enter PIN to continue.",
        None,
    )
    .with_fields(serde_json::json!({"pin_target":id,"pin_length":len}))
}
fn failure(f: crate::pin_auth::PinCheckFailure, pin_length: u8) -> ApiError {
    use crate::pin_auth::PinCheckFailure::*;
    match f {
        Invalid { attempts_left } => crate::http::coded_error(
            StatusCode::FORBIDDEN,
            "PIN_INVALID",
            "That PIN didn’t match.",
            None,
        )
        .with_fields(serde_json::json!({"attempts_left":attempts_left,"pin_length":pin_length})),
        Locked { retry_after_secs } => crate::http::coded_error(
            StatusCode::TOO_MANY_REQUESTS,
            "PIN_LOCKED",
            "Too many tries.",
            None,
        )
        .with_fields(serde_json::json!({"retry_after":retry_after_secs,"attempts_left":0})),
    }
}

async fn check(state: &Arc<BrainState>, id: &str, pin: String) -> Result<(), ApiError> {
    let stored = state
        .db
        .profile_pin(id)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| bad("PIN not configured"))?;
    let pin_length = stored.pin_len;
    let client = PIN_CLIENT.try_with(Clone::clone).unwrap_or_default();
    let state = state.clone();
    tokio::task::spawn_blocking(move || state.pin_auth.check_pin(&stored, &client, &pin))
        .await
        .map_err(|_| bad("PIN check unavailable"))?
        .map_err(|err| failure(err, pin_length))
}

async fn guardian(
    state: &Arc<BrainState>,
    headers: &HeaderMap,
    pin: Option<String>,
) -> Result<(), ApiError> {
    if let Some(n) = guardian_length(state).await?
        && !crate::http::admin::privileged(state, headers)
        && !granted(state, headers, EVERYONE)
    {
        check(state, EVERYONE, pin.ok_or_else(|| required(EVERYONE, n))?).await?;
    }
    Ok(())
}

// Both room writers hold the per-TV commit lock and household_write while
// authorizing and publishing the transition. PIN changes use the same writer.
pub(crate) async fn transition(
    state: &Arc<BrainState>,
    from: &str,
    to: &str,
    headers: &HeaderMap,
    pin: Option<String>,
) -> Result<(), ApiError> {
    let from = state.load_viewer(from).await.map_err(unavailable)?;
    let to = state.load_viewer(to).await.map_err(unavailable)?;
    if let Some(req) = crate::pin_auth::profile_transition_pin_requirement(
        &from,
        &to,
        guardian_length(state).await?,
    ) && !granted(state, headers, &req.profile_id)
    {
        check(
            state,
            &req.profile_id,
            pin.ok_or_else(|| required(&req.profile_id, req.pin_length))?,
        )
        .await?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct PinChange {
    profile_id: String,
    current_pin: Option<String>,
    new_pin: Option<String>,
}
#[derive(Deserialize)]
struct Unlock {
    profile_id: Option<String>,
    pin: String,
}

async fn set_pin(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    uri: Uri,
    headers: HeaderMap,
    Json(change): Json<PinChange>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _guard = state.household_write.lock().await;
    let id = change.profile_id;
    if id != EVERYONE {
        let profile = state
            .db
            .stored_profile(&id)
            .await
            .map_err(unavailable)?
            .filter(|_| id.starts_with("profile:"))
            .ok_or_else(|| bad("choose Everyone or a saved profile"))?;
        if profile.profile.is_kids && change.new_pin.is_some() {
            return Err(bad("Kids profiles cannot set a profile PIN"));
        }
    }
    let restricted_tv = matches!(
        access,
        Some(Extension(ClientAccess::Enrolled(EnrolledRole::Tv(_))))
    ) && state.active_profile().await.is_restricted();
    let guardian = guardian_length(&state).await?;
    let own = state
        .db
        .profile_pin(&id)
        .await
        .map_err(unavailable)?
        .map(|p| p.pin_len);
    if !granted(&state, &headers, EVERYONE) {
        if restricted_tv {
            let len = guardian.ok_or_else(|| required(EVERYONE, 4))?;
            if id != EVERYONE && own.is_some() {
                return Err(required(EVERYONE, len));
            }
            check(
                &state,
                EVERYONE,
                change.current_pin.ok_or_else(|| required(EVERYONE, len))?,
            )
            .await?;
        } else if !crate::http::admin::privileged(&state, &headers)
            && !granted(&state, &headers, &id)
            && let Some(length) = own.or(guardian)
        {
            let scope = if own.is_some() { id.as_str() } else { EVERYONE };
            let pin = change.current_pin.ok_or_else(|| required(scope, length))?;
            // A named PIN typo must never count against the Guardian.
            // Guardian overrides use the explicit household grant above.
            check(&state, scope, pin).await?;
        }
    }
    // Nobody can prove a Guardian PIN that does not exist yet, so the first one
    // takes a setup credential. Otherwise any LAN or proxied caller could plant it.
    if id == EVERYONE
        && guardian.is_none()
        && !crate::http::admin::setup_authorized(
            &state,
            &headers,
            &uri,
            connect.map(|Extension(ConnectInfo(addr))| addr),
        )
        .await
    {
        return Err(crate::http::admin::setup_credential_required());
    }
    if let Some(pin) = change.new_pin {
        if !crate::pin_auth::validate_pin_format(&pin) {
            return Err(bad("PIN must be 4 to 6 digits"));
        }
        let scope = id.clone();
        let stored = tokio::task::spawn_blocking(move || crate::pin_auth::hash_pin(&scope, &pin))
            .await
            .map_err(|_| bad("PIN update unavailable"))?
            .map_err(unavailable)?;
        drop_restores(&state, |profiles| {
            if let Some(profile) = profiles.get_mut(&id) {
                hydrate_pin(profile, &[(id.clone(), stored.pin_len)]);
            }
        })
        .await?;
        state
            .db
            .set_profile_pin(&stored)
            .await
            .map_err(unavailable)?;
    } else {
        state.db.clear_profile_pin(&id).await.map_err(unavailable)?;
    }
    state.pin_auth.revoke_for_profile(&id);
    state.hub.profiles_changed();
    store_active(&state).await;
    Ok(Json(serde_json::json!({"ok":true})))
}
async fn unlock(
    State(state): State<Arc<BrainState>>,
    Json(req): Json<Unlock>,
) -> Result<Json<PinUnlockResponse>, ApiError> {
    // Never mint a grant from a verifier replaced while PBKDF2 was running.
    let _guard = state.household_write.lock().await;
    let scope = req.profile_id.as_deref().unwrap_or(EVERYONE);
    check(&state, scope, req.pin).await?;
    state
        .pin_auth
        .issue_unlock_token(scope)
        .map(Json)
        .map_err(unavailable)
}
async fn lock(State(state): State<Arc<BrainState>>, headers: HeaderMap) -> StatusCode {
    if let Some(token) = token(&headers) {
        state.pin_auth.revoke_unlock_token(token);
    }
    StatusCode::NO_CONTENT
}

async fn all(state: &BrainState) -> Result<Vec<StoredProfile>, ApiError> {
    let mut profiles = state.db.stored_profiles().await.map_err(unavailable)?;
    if let Some(idx) = profiles.iter().position(|p| p.profile.id == EVERYONE) {
        let everyone = profiles.remove(idx);
        profiles.insert(0, everyone);
    } else {
        profiles.insert(0, everyone(state).await.map_err(unavailable)?);
    }
    let pins = state
        .db
        .profile_pin_summaries()
        .await
        .map_err(unavailable)?;
    for p in &mut profiles {
        hydrate_pin(&mut p.profile, &pins);
    }
    Ok(profiles)
}

/// `viewer` is who a browser without a TV watches as. A TV has its own.
async fn snapshot(
    state: &BrainState,
    device: Option<&str>,
    viewer: &str,
) -> Result<Json<Profiles>, ApiError> {
    let mut profiles: Vec<_> = {
        let guard = state.content_profiles.read().unwrap();
        guard.values().cloned().collect()
    };
    profiles.sort_by_cached_key(|p| (p.id != EVERYONE, p.name.to_lowercase()));
    if profiles.first().is_none_or(|p| p.id != EVERYONE) {
        profiles.insert(0, everyone(state).await.map_err(unavailable)?.profile);
    }
    let pins = state
        .db
        .profile_pin_summaries()
        .await
        .map_err(unavailable)?;
    for p in &mut profiles {
        hydrate_pin(p, &pins);
    }
    profiles.push(Profile::guest());
    let default_id = device
        .map(|d| viewer_for(&state.hub.default_audience(d)))
        .unwrap_or_else(|| EVERYONE.into());
    let room = device.and_then(|d| state.hub.device(d));
    let active_id = match device {
        None if profiles.iter().any(|p| p.id == viewer) => viewer.to_owned(),
        None => EVERYONE.into(),
        Some(_) => room
            .as_ref()
            .and_then(|d| d.audience.as_ref())
            .map(viewer_for)
            .unwrap_or_else(|| EVERYONE.into()),
    };
    let parental_pin_length = profiles[0].pin_length;
    Ok(Json(Profiles {
        parental_pin_configured: parental_pin_length.is_some(),
        parental_pin_length,
        active_restricted: profiles
            .iter()
            .any(|p| p.id == active_id && p.is_restricted()),
        profiles,
        default_id,
        room_rev: room.as_ref().map(|d| d.room_rev),
        active_id,
        viewer_token: None,
    }))
}

/// Who a TV was switched to, kept so a Brain restart doesn't put it back on its default.
#[derive(Serialize, Deserialize)]
struct ActiveAudience {
    profile_id: String,
    set_at: chrono::DateTime<chrono::Utc>,
}

/// Every viewer a TV could be restored to, with PIN status. Guest night isn't one.
async fn restorable(state: &BrainState) -> anyhow::Result<HashMap<String, Profile>> {
    let mut profiles: HashMap<_, _> = state
        .db
        .stored_profiles()
        .await?
        .into_iter()
        .map(|p| (p.profile.id.clone(), p.profile))
        .collect();
    profiles
        .entry(EVERYONE.into())
        .or_insert_with(Profile::everyone);
    let pins = state.db.profile_pin_summaries().await?;
    for p in profiles.values_mut() {
        hydrate_pin(p, &pins);
    }
    Ok(profiles)
}

/// Whether a TV may come back from a restart as `viewer` with nobody there to enter a PIN.
/// It may if switching there from the TV's default takes no PIN. Under a restricted default
/// every switch takes the Guardian PIN, but a choice that only tightens the limits is kept:
/// dropping it would loosen them.
fn survives_restart(profiles: &HashMap<String, Profile>, default: &str, viewer: &str) -> bool {
    let (Some(default), Some(viewer)) = (profiles.get(default), profiles.get(viewer)) else {
        return false;
    };
    viewer.id != default.id
        && !viewer.pin_required
        && (crate::pin_auth::profile_transition_pin_requirement(
            default,
            viewer,
            profiles[EVERYONE].pin_length,
        )
        .is_none()
            || no_looser(viewer, default))
}

/// `a` shows nothing that `b` hides.
fn no_looser(a: &Profile, b: &Profile) -> bool {
    fn within(a: &Option<Vec<String>>, b: &Option<Vec<String>>) -> bool {
        match (a, b) {
            (_, None) => true,
            (None, Some(_)) => false,
            (Some(a), Some(b)) => a.iter().all(|id| b.contains(id)),
        }
    }
    let unrated = |p: &Profile| match p.unrated_policy {
        UnratedPolicy::Allow => 0,
        UnratedPolicy::AllowInAllowedLibraries => 1,
        UnratedPolicy::Block => 2,
    };
    let (sources, limit) = (&a.source_policy, &b.source_policy);
    // Under this policy a library list also lets in the unrated titles of the libraries on
    // it. No list lets in none, so there adding one loosens.
    let unrated_by_list = a.unrated_policy == UnratedPolicy::AllowInAllowedLibraries
        && b.unrated_policy == UnratedPolicy::AllowInAllowedLibraries;
    let lists_unrated = |a: &Option<_>, b: &Option<_>| a.is_some() && b.is_none();
    (a.is_kids || !b.is_kids)
        && b.max_maturity
            .is_none_or(|limit| a.max_maturity.is_some_and(|max| max <= limit))
        && unrated(a) >= unrated(b)
        && !(unrated_by_list
            && (lists_unrated(
                &sources.allowed_local_libraries,
                &limit.allowed_local_libraries,
            ) || lists_unrated(
                &sources.allowed_adapter_libraries,
                &limit.allowed_adapter_libraries,
            )))
        && (limit.allow_external_sources || !sources.allow_external_sources)
        && (limit.allow_catalog_search || !sources.allow_catalog_search)
        && within(
            &sources.allowed_local_libraries,
            &limit.allowed_local_libraries,
        )
        && within(
            &sources.allowed_adapter_libraries,
            &limit.allowed_adapter_libraries,
        )
}

/// Give up on restoring whoever may no longer come back once `change` is made to the profiles.
/// Runs before the change is saved. A TV that reconnects later is on its default, and one that
/// reconnected earlier was on before the change, like any TV that was on all along. So there is
/// no moment when a TV can bring back a viewer that the saved profiles refuse.
async fn drop_restores(
    state: &BrainState,
    change: impl FnOnce(&mut HashMap<String, Profile>),
) -> Result<(), ApiError> {
    let mut profiles = restorable(state).await.map_err(unavailable)?;
    change(&mut profiles);
    let mut dropped = false;
    for room in state.hub.active_choices() {
        if !survives_restart(&profiles, &room.default, &room.viewer) {
            dropped |= state.hub.forget_restore(&room);
        }
    }
    if dropped {
        state.hub.audience_touched();
    }
    Ok(())
}

/// Make the stored choices match the rooms, and give up on restoring any that no longer may
/// be. This compares everything instead of following each event, so no path that ends a
/// choice (sleep, 4 AM, a new default, a deleted profile, a new PIN, a removed TV) has to
/// work out which to clear.
async fn sync_active(state: &BrainState) -> anyhow::Result<()> {
    let _store = state.hub.audience_store.lock().await;
    let rev = state.hub.audience_rev();
    let profiles = restorable(state).await?;
    let mut wanted = HashMap::new();
    for room in state.hub.active_choices() {
        if survives_restart(&profiles, &room.default, &room.viewer) {
            wanted.insert(
                format!("{ACTIVE_PREFIX}{}", room.device),
                serde_json::to_string(&ActiveAudience {
                    profile_id: room.viewer,
                    set_at: room.set_at.to_utc(),
                })?,
            );
        } else {
            state.hub.forget_restore(&room);
        }
    }
    for (key, stored) in state.db.kv_scan_prefix(ACTIVE_PREFIX).await? {
        match wanted.get(&key) {
            None => state.db.kv_delete(&key).await?,
            Some(value) if *value == stored => {
                wanted.remove(&key);
            }
            Some(_) => {}
        }
    }
    for (key, value) in wanted {
        state.db.kv_set(&key, &value).await?;
    }
    state.hub.audience_stored(rev);
    Ok(())
}

/// Returns whether the rooms were stored. A failure never fails the switch itself:
/// [`spawn_active_writer`] tries again.
pub(crate) async fn store_active(state: &BrainState) -> bool {
    match sync_active(state).await {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(%error, "could not store who is watching on each TV");
            false
        }
    }
}

/// Store the rooms if they changed since they last were. Merely reading a room can end a turn
/// at 4 AM, and sending to a slow TV disconnects it, both in code that can't wait for storage.
/// So everything that can do either runs this before it answers.
pub(crate) async fn settle_active(state: &BrainState) {
    if state.hub.audience_unstored() {
        store_active(state).await;
    }
}

/// [`settle_active`] for every HTTP request.
pub(crate) async fn settled(
    State(state): State<Arc<BrainState>>,
    req: Request,
    next: Next,
) -> Response {
    let response = next.run(req).await;
    settle_active(&state).await;
    response
}

/// End every viewer's turn that 4 AM ended, and store that before any screen hears of it.
pub(crate) async fn expire_active(state: &BrainState) {
    let decayed = state.hub.decay_audiences();
    settle_active(state).await;
    if decayed > 0 {
        state.hub.broadcast_device_list();
        // Telling a slow TV can disconnect it.
        settle_active(state).await;
    }
}

/// Check for a lapsed audience every minute while the Brain runs.
pub(crate) fn spawn_audience_sweeper(state: &Arc<BrainState>) -> tokio::task::JoinHandle<()> {
    let state = Arc::downgrade(state);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let Some(state) = state.upgrade() else {
                return;
            };
            expire_active(&state).await;
        }
    })
}

/// Keep the stored choices current while the Brain runs. Whatever ends a choice stores that
/// itself where it can wait for it. This covers the rest and retries failures. Holds no
/// reference to the state between changes, so it never keeps a stopped Brain's database open.
pub(crate) fn spawn_active_writer(state: &Arc<BrainState>) -> tokio::task::JoinHandle<()> {
    let hub = state.hub.clone();
    let state = Arc::downgrade(state);
    tokio::spawn(async move {
        loop {
            hub.audience_change().await;
            loop {
                let Some(state) = state.upgrade() else {
                    return;
                };
                if store_active(&state).await {
                    break;
                }
                drop(state);
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }
    })
}

async fn restore_active(state: &BrainState) -> anyhow::Result<()> {
    let profiles = restorable(state).await?;
    let now = chrono::Local::now();
    for (key, stored) in state.db.kv_scan_prefix(ACTIVE_PREFIX).await? {
        let Some(device) = key.strip_prefix(ACTIVE_PREFIX) else {
            continue;
        };
        let Ok(choice) = serde_json::from_str::<ActiveAudience>(&stored) else {
            continue;
        };
        let set_at = choice.set_at.with_timezone(&chrono::Local);
        let default = viewer_for(&state.hub.default_audience(device));
        // The profile, its PIN or the TV's default can have changed since this was stored.
        if !crate::remote::audience_expired(set_at, now)
            && survives_restart(&profiles, &default, &choice.profile_id)
        {
            let audience = profiles[&choice.profile_id].audience();
            state.hub.restore_audience(device, audience, set_at);
        }
    }
    // Whatever was not restored is stale.
    sync_active(state).await
}

pub(crate) async fn restore_defaults(state: &BrainState) -> anyhow::Result<()> {
    let profiles = state.db.stored_profiles().await?;
    for (device, id) in state.db.profile_defaults().await? {
        if let Some(p) = profiles.iter().find(|p| p.profile.id == id) {
            state
                .hub
                .set_default_audience(&device, p.profile.audience());
        }
    }
    restore_active(state).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    pin: Option<String>,
    is_kids: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    max_maturity: Option<Option<MaturityCeiling>>,
    unrated_policy: Option<UnratedPolicy>,
    source_policy: Option<SourcePolicy>,
    id: Option<String>,
    name: String,
    avatar: Option<String>,
    color: Option<String>,
    source_matching: Option<SourceMatching>,
    audio_mode: Option<String>,
    #[serde(default, deserialize_with = "present")]
    audio_language: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    subtitle_language: Option<Option<String>>,
    #[serde(default)]
    import_legacy: bool,
    /// A colliding or reserved phone name may need a different display name.
    legacy_name: Option<String>,
}

fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

fn check_language(language: Option<String>, default: &str) -> Result<String, ApiError> {
    match language.as_deref() {
        None | Some("") => Ok(default.into()),
        Some(v) if matches!(v, "en" | "ja" | "es" | "fr") => Ok(v.into()),
        _ => Err(bad("unsupported playback language")),
    }
}

fn viewer_active(state: &BrainState, id: &str) -> bool {
    state.watch.viewer_active(id)
        || state.hub.list_devices().iter().any(|s| {
            s.online
                && s.now_playing.is_some()
                && s.audience.as_ref().is_some_and(|a| viewer_for(a) == id)
        })
}

async fn save(
    State(state): State<Arc<BrainState>>,
    headers: HeaderMap,
    Json(edit): Json<Edit>,
) -> Result<Json<Profile>, ApiError> {
    let _guard = state.household_write.lock().await;
    guardian(&state, &headers, edit.pin).await?;
    let profiles = all(&state).await?;
    let creating = edit.id.is_none();
    let mut stored = match edit.id.as_deref() {
        None if profiles.len() > MAX_NAMED => {
            return Err(bad("up to 16 named profiles are supported"));
        }
        None => StoredProfile {
            profile: Profile {
                id: format!("profile:{}", uuid::Uuid::new_v4()),
                ..Profile::everyone()
            },
            playback: PlaybackPrefs::default(),
        },
        Some(id) => profiles
            .iter()
            .find(|p| p.profile.id == id)
            .cloned()
            .ok_or_else(conflict)?,
    };
    let name = edit.name.trim();
    let name_key = name.to_lowercase();
    let p = &mut stored.profile;
    let before = p.clone();
    if let Some(kids) = edit.is_kids {
        p.is_kids = kids;
    }
    if let Some(max) = edit.max_maturity {
        p.max_maturity = max;
    } else if p.is_kids && !before.is_kids && p.max_maturity.is_none() {
        p.max_maturity = Some(MaturityCeiling::Pg);
    }
    if let Some(sources) = edit.source_policy {
        p.source_policy = sources;
    }
    if let Some(unrated) = edit.unrated_policy {
        p.unrated_policy = unrated;
    } else if p.is_kids && !before.is_kids {
        p.unrated_policy = UnratedPolicy::AllowInAllowedLibraries;
    }
    if p.id == EVERYONE && p.is_restricted() {
        return Err(bad("Everyone must stay unrestricted"));
    }
    let policy_changed = *p != before;
    if p.is_kids {
        p.pin_required = false;
        p.pin_length = None;
    }
    if policy_changed {
        p.policy_rev = p.policy_rev.saturating_add(1);
    }
    let previous_mode = p.audio_mode.clone();
    let previous_matching = p.source_matching;
    if name.is_empty()
        || name.chars().count() > 32
        || name.chars().any(char::is_control)
        || (p.id == EVERYONE && name != "Everyone")
        || matches!(name_key.as_str(), "guest" | "guest night")
    {
        return Err(bad("choose a profile name with up to 32 characters"));
    }
    if profiles
        .iter()
        .any(|s| s.profile.id != p.id && s.profile.name.to_lowercase() == name_key)
    {
        return Err(api_error(StatusCode::CONFLICT, "name_in_use"));
    }
    p.name = name.into();
    if let Some(avatar) = edit.avatar {
        if !matches!(
            avatar.as_str(),
            "initials" | "star" | "moon" | "sun" | "leaf"
        ) {
            return Err(bad("unknown avatar"));
        }
        p.avatar = avatar;
    }
    if let Some(color) = edit.color {
        if !matches!(
            color.as_str(),
            "oxblood" | "bottle" | "ochre" | "rust" | "teal"
        ) {
            return Err(bad("unknown profile color"));
        }
        p.color = color;
    }
    if let Some(mode) = edit.audio_mode {
        p.audio_mode = crate::anime::normalize_audio_mode(&mode)
            .ok_or_else(|| bad("invalid audio mode"))?
            .to_string();
    }
    if let Some(policy) = edit.source_matching {
        p.source_matching = policy;
    }
    let mut prefs = stored.playback.clone();
    if let Some(lang) = edit.audio_language {
        prefs.audio_lang = check_language(lang, "original")?;
    }
    if let Some(lang) = edit.subtitle_language {
        prefs.subtitle_lang = check_language(lang, "device_default")?;
    }
    let changed = prefs != stored.playback;
    if changed {
        prefs.rev = prefs.rev.saturating_add(1)
    }
    let stored = stored.with_playback(prefs);
    let p = stored.profile;
    let stored = StoredProfile {
        profile: p.clone(),
        playback: stored.playback,
    };
    // Everything that can refuse this edit comes before its first effect.
    let legacy = if edit.import_legacy {
        let legacy = Audience::legacy_viewer_id(edit.legacy_name.as_deref().unwrap_or(name))
            .ok_or_else(|| bad("invalid temporary viewer"))?;
        if !creating || viewer_active(&state, &legacy) {
            return Err(bad("stop playback before importing this viewer"));
        }
        if state
            .db
            .viewer_retired(&legacy)
            .await
            .map_err(unavailable)?
        {
            return Err(conflict());
        }
        Some(legacy)
    } else if edit.legacy_name.is_some() {
        return Err(bad("choose a viewer to import"));
    } else {
        None
    };
    if policy_changed && !creating {
        drop_restores(&state, |profiles| {
            profiles.insert(p.id.clone(), p.clone());
        })
        .await?;
    }
    if let Some(legacy) = legacy {
        state
            .db
            .import_viewer_profile(&stored, &legacy)
            .await
            .map_err(unavailable)?;
        state.watch.end_viewer_sessions(&legacy).await;
        state.seasons.forget_exact(&legacy);
        state.hub.replace_profile(&legacy, Some(&p));
    } else {
        state.db.store_profile(&stored).await.map_err(unavailable)?;
    }
    if p.is_kids {
        // The profile transaction has removed the verifier.
        state.pin_auth.revoke_for_profile(&p.id);
    }
    state
        .content_profiles
        .write()
        .unwrap()
        .insert(p.id.clone(), p.clone());
    state.hub.replace_profile(&p.id, Some(&p));
    state.hub.profiles_changed();
    store_active(&state).await;
    // Keep already checked arrivals on Home across a rename or avatar edit.
    // Only the preferences used by Radar's matching policy change a judgement.
    if policy_changed {
        state.home_payload.lock().unwrap().take();
    }
    if policy_changed
        || (!creating
            && (changed || p.audio_mode != previous_mode || p.source_matching != previous_matching))
    {
        state.seasons.forget_exact(&p.id);
        state.reassess_radar(Some(&p.id)).await;
        state.prefetch.clear_resolve_cache();
    }
    if changed {
        viewer::scope(p.id.clone(), async {
            state.hub.broadcast_playback_prefs(&stored.playback)
        })
        .await;
    }
    Ok(Json(p))
}

#[derive(Deserialize)]
struct Select {
    pin: Option<String>,
    /// Absent or empty: a browser with no TV chooses its own viewer.
    device_id: Option<String>,
    profile_id: String,
    #[serde(default)]
    stop_playback: bool,
    expected_profile_id: Option<String>,
}

pub(crate) async fn lookup(state: &BrainState, id: &str) -> Result<Audience, ApiError> {
    match id {
        EVERYONE => Ok(Audience::default()),
        GUEST => Ok(Profile::guest().audience()),
        _ => state
            .db
            .stored_profile(id)
            .await
            .map_err(unavailable)?
            .map(|p| p.profile.audience())
            .ok_or_else(conflict),
    }
}

async fn select(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    headers: HeaderMap,
    Json(req): Json<Select>,
) -> Result<Json<Profiles>, ApiError> {
    let device = validate_room(
        access.as_ref().map(|e| &e.0),
        req.device_id.as_deref().filter(|id| !id.is_empty()),
    )?;
    let Some(device) = device.as_deref() else {
        return select_browser(&state, &headers, req).await;
    };
    if !state.hub.device_is_online(device) {
        return Err(api_error(StatusCode::CONFLICT, "device_offline"));
    }
    let lock = state.hub.commit_lock(device);
    let _commit = lock.lock().await;
    let before = active(&state, Some(device));
    if req
        .expected_profile_id
        .as_ref()
        .is_some_and(|expected| expected != &before)
    {
        return Err(conflict());
    }
    let audience = lookup(&state, &req.profile_id).await?;
    if before != req.profile_id {
        let _guard = state.household_write.lock().await;
        transition(&state, &before, &req.profile_id, &headers, req.pin).await?;
        if state
            .hub
            .device(device)
            .is_some_and(|s| s.now_playing.is_some())
        {
            if !req.stop_playback {
                return Err(api_error(StatusCode::CONFLICT, "playback_active"));
            }
            let sent = state.hub.send_to_device(
                device,
                &RemoteEvent::PlaybackControl {
                    target_device_id: device.to_owned(),
                    action: PlaybackAction::Stop,
                    seek_secs: None,
                },
            );
            if !sent
                || !state
                    .hub
                    .wait_for_device(device, Duration::from_secs(3), |s| s.now_playing.is_none())
                    .await
            {
                return Err(api_error(StatusCode::CONFLICT, "stop_unconfirmed"));
            }
        }
        if lookup(&state, &req.profile_id).await? != audience
            || !state.hub.switch_if_idle(device, &before, audience)
        {
            return Err(conflict());
        }
        state.prefetch.clear_screen(device);
        store_active(&state).await;
    }
    snapshot(&state, Some(device), EVERYONE).await
}

/// Choose who a browser without a TV watches as. The browser keeps the choice and names it
/// on each request; nothing here touches a TV. `expected_profile_id` is who it was before.
async fn select_browser(
    state: &Arc<BrainState>,
    headers: &HeaderMap,
    req: Select,
) -> Result<Json<Profiles>, ApiError> {
    let header = profile_header(headers)?;
    if let (Some(header), Some(expected)) = (&header, &req.expected_profile_id)
        && header != expected
    {
        return Err(conflict());
    }
    let to = &req.profile_id;
    let _guard = state.household_write.lock().await;
    lookup(state, to).await?;
    let mut before = req
        .expected_profile_id
        .or(header)
        .unwrap_or_else(|| EVERYONE.into());
    // A browser was never on anything else, such as a TV's temporary name.
    if !matches!(before.as_str(), EVERYONE | GUEST) && !before.starts_with("profile:") {
        return Err(conflict());
    }
    // A deleted profile has no limits left to leave. Nor does claiming to be on the chosen
    // profile already stand in for its PIN.
    let gone = before.starts_with("profile:")
        && state
            .db
            .stored_profile(&before)
            .await
            .map_err(unavailable)?
            .is_none();
    if gone || (before == *to && !admitted(state, to, headers).await?) {
        before = EVERYONE.into();
    }
    transition(state, &before, to, headers, req.pin).await?;
    let mut chosen = snapshot(state, None, to).await?;
    if before != *to
        && *to != EVERYONE
        && chosen
            .profiles
            .iter()
            .any(|p| p.id == *to && p.pin_required)
    {
        let token = state.pin_auth.issue_viewer_token(to).map_err(unavailable)?;
        chosen.viewer_token = Some(token);
    }
    Ok(chosen)
}

async fn set_default(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    headers: HeaderMap,
    Json(req): Json<Select>,
) -> Result<Json<Profiles>, ApiError> {
    let device = req.device_id.unwrap_or_default();
    validate_room(access.as_ref().map(|e| &e.0), Some(&device))?;
    // Do not race removal or re-registration between the DB write and the hub update. A TV
    // registers under this lock too, so it can't bring back a viewer the new default drops.
    let _update = state.device_updates.lock().await;
    let _guard = state.household_write.lock().await;
    guardian(&state, &headers, req.pin).await?;
    if req.profile_id == GUEST || state.hub.device(&device).is_none() {
        return Err(bad("choose a registered TV and a permanent profile"));
    }
    let audience = lookup(&state, &req.profile_id).await?;
    state
        .db
        .set_profile_default(&device, &req.profile_id)
        .await
        .map_err(unavailable)?;
    state.hub.set_default_audience(&device, audience);
    state.hub.profiles_changed();
    store_active(&state).await;
    snapshot(&state, Some(&device), EVERYONE).await
}

#[derive(Deserialize)]
struct Delete {
    pin: Option<String>,
    profile_id: String,
    confirm: bool,
    device_id: Option<String>,
}

async fn delete(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    headers: HeaderMap,
    Json(req): Json<Delete>,
) -> Result<Json<Profiles>, ApiError> {
    let room = validate_room(
        access.as_ref().map(|e| &e.0),
        req.device_id.or_else(current_device).as_deref(),
    )?;
    let _guard = state.household_write.lock().await;
    guardian(&state, &headers, req.pin).await?;
    if !req.confirm || !req.profile_id.starts_with("profile:") {
        return Err(bad("confirm deletion of a named profile"));
    }
    lookup(&state, &req.profile_id).await?;
    if viewer_active(&state, &req.profile_id) {
        return Err(api_error(StatusCode::CONFLICT, "playback_active"));
    }
    drop_restores(&state, |profiles| {
        profiles.remove(&req.profile_id);
    })
    .await?;
    state
        .db
        .delete_viewer_data(&req.profile_id, &state.identity_fingerprint())
        .await
        .map_err(unavailable)?;
    state
        .content_profiles
        .write()
        .unwrap()
        .remove(&req.profile_id);
    state.pin_auth.revoke_for_profile(&req.profile_id);
    state.watch.end_viewer_sessions(&req.profile_id).await;
    state.seasons.forget_exact(&req.profile_id);
    state.radar.forget(&req.profile_id);
    state.hub.replace_profile(&req.profile_id, None);
    state.hub.profiles_changed();
    state.prefetch.clear_resolve_cache();
    store_active(&state).await;
    snapshot(&state, room.as_deref(), &viewer::current()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const SETUP: &str = "x-velvet-setup-token";
    const PARENTAL: &str = "x-velvet-parental-token";

    struct Household {
        _temp: tempfile::TempDir,
        state: Arc<BrainState>,
        server: tokio::task::JoinHandle<anyhow::Result<()>>,
        base: String,
        client: reqwest::Client,
        tv: tokio::sync::mpsc::Receiver<String>,
    }
    impl Drop for Household {
        fn drop(&mut self) {
            self.server.abort();
        }
    }
    impl Household {
        async fn new() -> Self {
            let (temp, state) = crate::season::radar::tests::brain().await;
            Self::serve(temp, state).await
        }
        /// No library, credential or adapter: setup has never completed.
        async fn first_run(require_auth: bool) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let cfg = crate::BrainConfig {
                data_dir: temp.path().join("data"),
                plugins_dir: temp.path().join("plugins"),
                secrets_path: temp.path().join("secrets.toml"),
                require_auth,
                enable_mdns: Some(false),
                prewarm_artwork: false,
                update_check: false,
                ..Default::default()
            };
            let state = BrainState::new(cfg, Default::default()).await.unwrap();
            Self::serve(temp, Arc::new(state)).await
        }
        async fn serve(_temp: tempfile::TempDir, state: Arc<BrainState>) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
            let server = tokio::spawn(crate::http::serve(listener, state.clone()));
            let (conn, tv) = state.hub.connect().unwrap();
            assert!(
                state
                    .hub
                    .register_device(conn, velvet_proto::DeviceProfile::fire_tv_aftdct31("fire"))
            );
            Self {
                _temp,
                state,
                server,
                base,
                client: reqwest::Client::new(),
                tv,
            }
        }
        fn post(&self, path: &str, body: Value) -> reqwest::RequestBuilder {
            self.client
                .post(format!("{}/{path}", self.base))
                .header(DEVICE, "fire")
                .json(&body)
        }
        fn get(&self, path: &str) -> reqwest::RequestBuilder {
            self.client
                .get(format!("{}/{path}", self.base))
                .header(DEVICE, "fire")
        }
        async fn ok(&self, path: &str, body: Value) -> Value {
            self.post(path, body)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap()
        }
        fn setup_token(&self) -> String {
            self.state.mint_setup_token().unwrap().token
        }
        /// The first Guardian PIN takes a setup credential.
        async fn set_guardian(&self, pin: &str) {
            self.post("profiles/pin", json!({"profile_id":EVERYONE,"new_pin":pin}))
                .header(SETUP, self.setup_token())
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        async fn select_kids(&self, library_only: bool) -> String {
            let profile = self.ok("profiles",json!({
                "name":"Junior","is_kids":true,"max_maturity":"pg","unrated_policy":"block",
                "source_policy":{"allow_catalog_search":!library_only,"allow_external_sources":!library_only,"allowed_local_libraries":["library"]}
            })).await;
            self.ok(
                "profiles/select",
                json!({"device_id":"fire","profile_id":profile["id"]}),
            )
            .await;
            profile["id"].as_str().unwrap().to_owned()
        }
        async fn read(&self, path: &str) -> Value {
            self.get(path)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap()
        }
        async fn kids(&self) -> Value {
            self.ok(
                "profiles",
                json!({"name":"Junior","is_kids":true,"max_maturity":"pg","audio_language":"ja"}),
            )
            .await
        }
    }
    async fn expect_blocked(request: reqwest::RequestBuilder) {
        let reply = request.send().await.unwrap();
        let status = reply.status();
        let text = reply.text().await.unwrap();
        assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap(),
            json!({"code":"CONTENT_BLOCKED","error":"Not available on this profile."})
        );
    }

    async fn expect_setup_token_required(request: reqwest::RequestBuilder) {
        let reply = request.send().await.unwrap();
        let status = reply.status();
        let body: Value = reply.json().await.unwrap();
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
        assert_eq!(body["code"], "SETUP_TOKEN_REQUIRED", "{body}");
        for leak in ["pin_target", "pin_length"] {
            assert!(body.get(leak).is_none(), "{body}");
        }
    }

    /// GHSA-c28x-h6qg-w9x3 on a default open Brain after setup: plant the
    /// Guardian PIN, trade it for an unlock token, then use that as an admin
    /// credential.
    #[tokio::test]
    async fn guardian_pin_never_becomes_a_setup_credential() {
        let h = Household::new().await;
        assert!(!h.state.config.require_auth && !h.state.needs_setup());
        let via = |request: reqwest::RequestBuilder, proxied: bool| {
            if proxied {
                request.header("x-forwarded-for", "203.0.113.9")
            } else {
                request
            }
        };
        let plant = json!({"profile_id":EVERYONE,"new_pin":"1234"});
        let protected = || {
            [
                h.get("setup/addons"),
                h.get("setup/local-libraries"),
                h.get("setup/plugins"),
                h.get("setup/adapters"),
                h.post("setup/addons", json!({})),
                h.post("setup/plugins/install", json!({})),
                h.post("setup/secrets", json!({"slot":"tmdb","clear":true})),
                h.post("setup/validate", json!({"slot":"tmdb"})),
                h.post("admin/reload", json!({})),
                h.post("devices/fire/profile", json!({"name":"Hijacked"})),
                h.client.delete(format!("{}/devices/cast", h.base)),
            ]
        };

        for proxied in [false, true] {
            // 1. No credential: the first PIN cannot be planted or cleared.
            expect_setup_token_required(via(h.post("profiles/pin", plant.clone()), proxied)).await;
            expect_setup_token_required(via(
                h.post("profiles/pin", json!({"profile_id":EVERYONE})),
                proxied,
            ))
            .await;
            assert!(h.state.db.profile_pin(EVERYONE).await.unwrap().is_none());
            // 2. So there is nothing to trade for an unlock token.
            let unlock = via(h.post("profiles/unlock", json!({"pin":"1234"})), proxied);
            assert_eq!(unlock.send().await.unwrap().status(), 400);
            // 3. And setup stays closed.
            for request in protected() {
                expect_setup_token_required(via(request, proxied)).await;
            }
        }

        // Even the household's real PIN is not a setup credential.
        h.set_guardian("8472").await;
        let grant = h.ok("profiles/unlock", json!({"pin":"8472"})).await;
        let grant = grant["token"].as_str().unwrap();
        for proxied in [false, true] {
            for request in protected() {
                expect_setup_token_required(via(request.header(PARENTAL, grant), proxied)).await;
            }
            // Without the grant the answer is the same, so the PIN stays unseen.
            for request in protected() {
                expect_setup_token_required(via(request, proxied)).await;
            }
            let status: Value = via(h.get("setup/status").header(PARENTAL, grant), proxied)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(status["setup_unlocked"], false);
            assert_eq!(status["setup_token_required"], true);
        }
        assert!(h.state.hub.device("fire").is_some());

        // A real credential works with the unlock token, and on its own.
        let admin = std::fs::read_to_string(h.state.config.data_dir.join("admin.token")).unwrap();
        let setup = h.setup_token();
        for (name, value) in [
            (SETUP, setup.as_str()),
            ("x-velvet-admin-token", admin.trim()),
        ] {
            for unlock in [Some(grant), None] {
                let credentialed = |request: reqwest::RequestBuilder| {
                    let request = request.header(name, value);
                    match unlock {
                        Some(token) => request.header(PARENTAL, token),
                        None => request,
                    }
                };
                for request in [h.get("setup/addons"), h.post("admin/reload", json!({}))] {
                    let reply = credentialed(request).send().await.unwrap();
                    assert_eq!(reply.status(), 200, "{name} {unlock:?}");
                }
                let status: Value = credentialed(h.get("setup/status"))
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                assert_eq!(status["setup_unlocked"], true, "{name} {unlock:?}");
            }
        }

        // A Guardian still changes and removes the PIN by proving it.
        h.ok(
            "profiles/pin",
            json!({"profile_id":EVERYONE,"current_pin":"8472","new_pin":"5511"}),
        )
        .await;
        h.ok(
            "profiles/pin",
            json!({"profile_id":EVERYONE,"current_pin":"5511","new_pin":null}),
        )
        .await;
        assert!(h.state.db.profile_pin(EVERYONE).await.unwrap().is_none());
        // Once it is gone, a stale unlock token cannot plant a new one.
        expect_setup_token_required(h.post("profiles/pin", plant).header(PARENTAL, grant)).await;
    }

    #[tokio::test]
    async fn first_guardian_pin_accepts_first_run_lan_and_paired_phones() {
        let pin = json!({"profile_id":EVERYONE,"new_pin":"8472"});

        // First-run LAN may set it; the same request through a proxy may not.
        let proxies = [
            ("x-forwarded-for", "192.168.1.9"),
            ("x-real-ip", "192.168.1.9"),
            ("forwarded", "for=192.168.1.9"),
            ("tailscale-user-login", "alice@example.com"),
        ];
        let h = Household::first_run(false).await;
        for (name, value) in proxies {
            let proxied = h.post("profiles/pin", pin.clone()).header(name, value);
            expect_setup_token_required(proxied).await;
        }
        h.ok("profiles/pin", pin.clone()).await;
        let status = h.read("setup/status").await;
        assert_eq!(status["setup_unlocked"], false);
        assert_eq!(status["setup_token_required"], false, "only the PIN");
        let secret = json!({"slot":"tmdb","clear":true});
        let locked = h.post("setup/secrets", secret.clone()).send().await;
        assert_eq!(locked.unwrap().status(), 403);
        let grant = h.ok("profiles/unlock", json!({"pin":"8472"})).await;
        let grant = grant["token"].as_str().unwrap();
        let unlocked = |request: reqwest::RequestBuilder| request.header(PARENTAL, grant);
        let reply = unlocked(h.post("setup/secrets", secret.clone())).send();
        assert_eq!(reply.await.unwrap().status(), 200);
        for (name, value) in proxies {
            let proxied = || h.post("setup/secrets", secret.clone()).header(name, value);
            expect_setup_token_required(unlocked(proxied())).await;
            expect_setup_token_required(proxied()).await;
        }
        // First-run access never reached these routes, and the PIN adds nothing.
        expect_setup_token_required(unlocked(h.get("setup/addons"))).await;

        // With require_auth, a paired phone may set it and a TV may not.
        let h = Household::first_run(true).await;
        let (phone, tv) = ("paired-phone".repeat(4), "paired-tv".repeat(5));
        for (token, device, role) in [
            (&phone, "phone", EnrolledRole::Remote),
            (&tv, "fire", EnrolledRole::Tv("fire".into())),
        ] {
            let hash = BrainState::token_hash(token).unwrap();
            h.state
                .db
                .enroll_device(&hash, device, &role, "000000")
                .await
                .unwrap();
        }
        let anonymous = h.post("profiles/pin", pin.clone()).send().await.unwrap();
        assert_eq!(anonymous.status(), 401);
        expect_setup_token_required(h.post("profiles/pin", pin.clone()).bearer_auth(&tv)).await;
        let set = h.post("profiles/pin", pin).bearer_auth(&phone).send().await;
        assert_eq!(set.unwrap().status(), 200);

        // The PIN locks the phone out of setup until it is entered.
        let addons = || h.get("setup/addons").bearer_auth(&phone);
        assert_eq!(addons().send().await.unwrap().status(), 403);
        let status: Value = h
            .get("setup/status")
            .bearer_auth(&phone)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status["setup_unlocked"], false);
        assert_eq!(status["setup_token_required"], false, "only the PIN");
        let grant = h.state.pin_auth.issue_unlock_token(EVERYONE).unwrap().token;
        let both = addons().header(PARENTAL, &grant).send().await.unwrap();
        assert_eq!(both.status(), 200);
        // The unlock token without the phone's bearer is still nothing, and a
        // caller with neither isn't told about the PIN.
        expect_setup_token_required(h.get("setup/addons").header(PARENTAL, &grant)).await;
        expect_setup_token_required(h.get("setup/addons")).await;
        // Minting admin credentials takes the phone's PIN too, never a setup token.
        let mint = || h.post("setup/token", json!({}));
        let setup = h.setup_token();
        for (request, expected) in [
            (mint(), 401),
            (mint().header(PARENTAL, &grant), 401),
            (mint().header(SETUP, &setup), 401),
            (mint().bearer_auth(&phone), 403),
            (mint().bearer_auth(&phone).header(PARENTAL, &grant), 200),
        ] {
            assert_eq!(request.send().await.unwrap().status(), expected);
        }
    }

    #[tokio::test]
    async fn parental_guardian_and_profile_grants_have_distinct_scopes() {
        let h = Household::new().await;
        let kids = h.kids().await;
        let adult = h.ok("profiles", json!({"name":"Parent"})).await;
        let select = |id: &Value| json!({"device_id":"fire","profile_id":id});
        h.set_guardian("8472").await;
        h.ok(
            "profiles/pin",
            json!({"profile_id":adult["id"],"current_pin":"8472","new_pin":"01234"}),
        )
        .await;
        let roster = h.ok("profiles/select", select(&kids["id"])).await;
        assert_eq!(roster["parental_pin_length"], 4);
        assert_eq!(roster["active_restricted"], true);
        assert_eq!(roster["profiles"][0]["pin_required"], true);
        for (path, body) in [
            ("profiles/select", select(&json!(GUEST))),
            ("profiles/select", select(&json!(EVERYONE))),
            (
                "devices/fire/audience",
                json!({"audience":{"kind":"guest"}}),
            ),
            ("profiles", json!({"name":"Extra"})),
            ("profiles/default", select(&kids["id"])),
            (
                "profiles/delete",
                json!({"profile_id":kids["id"],"confirm":true}),
            ),
        ] {
            let reply = h.post(path, body).send().await.unwrap();
            assert_eq!(reply.status(), 403, "{path}");
            assert_eq!(
                reply.json::<Value>().await.unwrap(),
                json!({"code":"PIN_REQUIRED","error":"Enter PIN to continue.","pin_target":EVERYONE,"pin_length":4}),
                "{path}"
            );
        }
        // Setup asks for a credential first and doesn't mention the PIN.
        for path in ["setup/secrets", "admin/reload"] {
            expect_setup_token_required(h.post(path, json!({}))).await;
        }
        let grant = h.ok("profiles/unlock", json!({"pin":"8472"})).await;
        let token = grant["token"].as_str().unwrap();
        assert_eq!(grant["scope_profile_id"], EVERYONE);
        assert_eq!(grant["expires_in_secs"], crate::pin_auth::UNLOCK_TTL_SECS);
        let parental = PARENTAL;
        let adult_switch = h
            .post("profiles/select", select(&adult["id"]))
            .header(parental, token)
            .send()
            .await
            .unwrap();
        assert_eq!(adult_switch.status(), 403);
        let body = adult_switch.json::<Value>().await.unwrap();
        assert_eq!(body["pin_target"], adult["id"]);
        assert_eq!(body["pin_length"], 5);
        expect_setup_token_required(h.get("setup/addons")).await;
        // The unlock token opens the PIN lock but is not a setup credential.
        expect_setup_token_required(h.get("setup/addons").header(parental, token)).await;
        assert_eq!(
            h.get("setup/addons")
                .header(parental, token)
                .header(SETUP, h.setup_token())
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        let tv = "test-only-device".repeat(3);
        h.state
            .db
            .enroll_device(
                &BrainState::token_hash(&tv).unwrap(),
                "fire",
                &EnrolledRole::Tv("fire".into()),
                "000000",
            )
            .await
            .unwrap();
        assert_eq!(
            h.get("setup/addons")
                .header(parental, token)
                .bearer_auth(&tv)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(
            h.post(
                "devices/fire/audience",
                json!({"audience":{"kind":"guest"}})
            )
            .header(parental, token)
            .send()
            .await
            .unwrap()
            .status(),
            200
        );
        assert_eq!(
            h.post("profiles/lock", json!({}))
                .header(parental, token)
                .send()
                .await
                .unwrap()
                .status(),
            204
        );
        assert_eq!(
            h.post("profiles", json!({"name":"Extra"}))
                .header(parental, token)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        let grant = h
            .ok(
                "profiles/unlock",
                json!({"profile_id":adult["id"],"pin":"01234"}),
            )
            .await;
        let token = grant["token"].as_str().unwrap();
        assert_eq!(
            h.post("profiles/select", select(&adult["id"]))
                .header(parental, token)
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        let guardian = h.ok("profiles/unlock", json!({"pin":"8472"})).await;
        h.post(
            "profiles/pin",
            json!({"profile_id":adult["id"],"new_pin":null}),
        )
        .header(parental, guardian["token"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
        assert!(
            !h.state
                .pin_auth
                .validate_unlock_token(token, adult["id"].as_str().unwrap())
        );
    }

    #[tokio::test]
    async fn converting_to_kids_clears_the_pin_and_grants() {
        let h = Household::new().await;
        let adult = h.ok("profiles", json!({"name":"Parent"})).await;
        let id = adult["id"].as_str().unwrap();
        let pin = json!({"profile_id":id,"new_pin":"12345"});
        h.ok("profiles/pin", pin.clone()).await;
        let grant = h
            .ok("profiles/unlock", json!({"profile_id":id,"pin":"12345"}))
            .await;
        let token = grant["token"].as_str().unwrap();
        assert!(h.state.pin_auth.validate_unlock_token(token, id));
        h.ok("profiles", json!({"id":id,"name":"Junior","is_kids":true}))
            .await;
        assert!(h.state.db.profile_pin(id).await.unwrap().is_none());
        assert!(!h.state.pin_auth.validate_unlock_token(token, id));
        let reply = h.post("profiles/pin", pin).send().await.unwrap();
        assert_eq!(reply.status(), 400);
        assert_eq!(
            reply.json::<Value>().await.unwrap()["error"],
            "Kids profiles cannot set a profile PIN"
        );
    }

    #[tokio::test]
    async fn profile_pin_typos_do_not_spend_guardian_attempts() {
        let h = Household::new().await;
        let adult = h.ok("profiles", json!({"name":"Parent"})).await;
        let id = &adult["id"];
        h.ok("profiles/pin", json!({"profile_id":id,"new_pin":"12345"}))
            .await;
        h.set_guardian("84721").await;
        for attempt in 1..=5 {
            let reply = h
                .post(
                    "profiles/pin",
                    json!({"profile_id":id,"current_pin":"11111","new_pin":null}),
                )
                .send()
                .await
                .unwrap();
            if attempt == 5 {
                assert_eq!(reply.status(), 429);
            } else {
                assert_eq!(reply.status(), 403);
                assert_eq!(reply.json::<Value>().await.unwrap()["pin_length"], 5);
            }
        }
        h.ok("profiles/unlock", json!({"pin":"84721"})).await;
    }

    #[tokio::test]
    async fn parental_pin_lockout_is_shared_by_legacy_select_and_unlock() {
        let h = Household::new().await;
        let kids = h.kids().await;
        h.set_guardian("8472").await;
        h.ok(
            "profiles/select",
            json!({"device_id":"fire","profile_id":kids["id"]}),
        )
        .await;
        for left in (0..5).rev() {
            let request = match left {
                4 => h.post(
                    "devices/fire/audience",
                    json!({"audience":{"kind":"everyone"},"pin":"9999"}),
                ),
                3 => h.post(
                    "profiles/select",
                    json!({"device_id":"fire","profile_id":"guest","pin":"9999"}),
                ),
                _ => h.post("profiles/unlock", json!({"pin":"9999"})),
            };
            let reply = request.send().await.unwrap();
            if left == 0 {
                assert_eq!(reply.status(), 429);
                let retry = reply.headers()[header::RETRY_AFTER]
                    .to_str()
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
                assert!(retry > 0);
                assert_eq!(
                    reply.json::<Value>().await.unwrap(),
                    json!({"code":"PIN_LOCKED","error":"Too many tries.","attempts_left":0,"retry_after":retry})
                );
            } else {
                assert_eq!(reply.status(), 403);
                assert_eq!(
                    reply.json::<Value>().await.unwrap(),
                    json!({"code":"PIN_INVALID","error":"That PIN didn’t match.","attempts_left":left,"pin_length":4})
                );
            }
        }
        assert_eq!(
            h.post("profiles/unlock", json!({"pin":"8472"}))
                .send()
                .await
                .unwrap()
                .status(),
            429
        );
    }

    #[tokio::test]
    async fn parental_browse_playback_and_remote_enforce_the_same_ceiling() {
        let mut h = Household::new().await;
        let kids = h.kids().await;
        let mut cards = Vec::new();
        for (n, cert) in ["R", "TV-MA", "PG", "G", "TV-PG", "NR"]
            .into_iter()
            .enumerate()
        {
            let id = n + 10;
            let kind = if n == 1 { "series" } else { "movie" };
            let item:MediaItem=serde_json::from_value(json!({"id":format!("{kind}:{id}"),"kind":kind,"ids":{"tmdb":id},"title":format!("Fixture {id}"),"overview":"","genres":[],"certification":cert,"palette":velvet_proto::AdaptivePalette::default()})).unwrap();
            h.state.db.upsert_catalog_item(&item).await.unwrap();
            cards.push(item);
        }
        h.state
            .db
            .upsert_home_rail(
                &velvet_proto::HomeRail {
                    id: "trending_movies".into(),
                    title: "Fixtures".into(),
                    section: "movies".into(),
                    card_style: velvet_proto::CardStyle::Poster,
                    items: cards.clone(),
                },
                0,
            )
            .await
            .unwrap();
        let household = h
            .get("home")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(household.contains("Fixture 10"));
        let plan = json!({"intent":"play","to":"fire","media":{"media_id":"movie:10"}});
        let preview = h.ok("plans", plan.clone()).await;
        h.ok(
            "profiles/select",
            json!({"device_id":"fire","profile_id":kids["id"]}),
        )
        .await;
        for path in ["home", "search?q=Fixture"] {
            let filtered = h
                .get(path)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(
                !filtered.contains("Fixture 10")
                    && !filtered.contains("Fixture 11")
                    && !filtered.contains("Fixture 15"),
                "{path}"
            );
            assert!(filtered.contains("Fixture 12"), "{path}");
        }
        let profile = h.state.profile_for_device("fire").await;
        h.state
            .filter_cards(&profile, vec![&mut cards])
            .await
            .map_err(|e| e.status())
            .unwrap();
        assert_eq!(
            cards.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["movie:12", "movie:13", "movie:14"]
        );
        for url in [
            "media/movie:10",
            "media/series:11",
            "series/11",
            "series/11/season/1",
            "works/by-media/movie:10",
            "media/movie:10/connections",
            "trailer/movie/10",
        ] {
            expect_blocked(h.get(url)).await;
        }
        for (path, body) in [
            (
                "saved",
                json!({"media_id":"movie:10","kind":"movie","saved":true}),
            ),
            (
                "radar",
                json!({"mode":"copy","media_id":"movie:10","kind":"movie","title":"Fixture"}),
            ),
            (
                "streams/play",
                json!({"media_id":"movie:10","direct_url":"https://example.invalid/"}),
            ),
            (
                "streams/resolve",
                json!({"media_id":"movie:10","kind":"movie","ids":{},"title":"Fixture"}),
            ),
            (
                "watch",
                json!({"media":{"media_id":"series:11","episode":1,"season":1},"screen":{}}),
            ),
        ] {
            expect_blocked(h.post(path, body)).await;
        }
        // No viewer headers on LAN or MCP calls. The plan must still check the target.
        expect_blocked(h.client.post(format!("{}/plans", h.base)).json(&plan)).await;
        expect_blocked(
            h.client
                .post(format!(
                    "{}/plans/{}/commit",
                    h.base,
                    preview["plan_id"].as_str().unwrap()
                ))
                .json(&json!({})),
        )
        .await;
        let (remote, _) = h.state.hub.connect().unwrap();
        while h.tv.try_recv().is_ok() {}
        for id in ["movie:10", "movie:12"] {
            let event = RemoteEvent::PlayMedia {
                display_season: None,
                target_device_id: "fire".into(),
                media_id: id.into(),
                viewer_id: None,
                stream_id: None,
                season: None,
                episode: None,
                season_pick: None,
                start_secs: None,
            };
            h.state.handle_remote_event(remote, event, None).await;
        }
        let mut forwarded = Vec::new();
        while let Ok(text) = h.tv.try_recv() {
            if let Ok(RemoteEvent::PlayMedia { media_id, .. }) = serde_json::from_str(&text) {
                forwarded.push(media_id);
            }
        }
        assert_eq!(forwarded, ["movie:12"]);
        let prefs = h
            .state
            .db
            .stored_profile(&profile.id)
            .await
            .unwrap()
            .unwrap()
            .playback;
        let changed=h.ok("profiles",json!({"id":profile.id,"name":"Junior","max_maturity":null,"source_policy":{"allow_catalog_search":false,"allow_external_sources":false}})).await;
        assert_eq!(changed["policy_rev"], profile.policy_rev + 1);
        assert!(changed.get("max_maturity").is_none());
        assert_eq!(
            prefs,
            h.state
                .db
                .stored_profile(&profile.id)
                .await
                .unwrap()
                .unwrap()
                .playback
        );
        assert_eq!(
            h.get("search?q=Fixture")
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
            json!([])
        );
    }

    fn movie(id: u64, cert: &str) -> MediaItem {
        serde_json::from_value(json!({
            "id": format!("movie:{id}"),"kind":"movie","ids":{"tmdb":id},
            "title":format!("Film {id}"),"overview":"","genres":[],"certification":cert,
            "poster_path":"/poster.jpg","palette":velvet_proto::AdaptivePalette::default()
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn parental_linked_work_rating_survives_file_placeholders_and_milder_ratings() {
        use crate::season::radar::tests::{disk, publish};
        use velvet_proto::{EntityKind, WorkDomain, WorkRecord};
        let h = Household::new().await;
        let db = &h.state.db;
        let wid = db
            .create_work(&WorkRecord::new(
                EntityKind::Movie,
                WorkDomain::Movie,
                "Story",
            ))
            .await
            .unwrap();
        db.set_work_certification(wid, Some("R")).await.unwrap();
        let mut copy = disk(0);
        copy.file.work_id = Some(wid);
        copy.file.certification = Some("PG".into());
        publish(&h.state, &[copy]).await;
        assert_eq!(h.read("media/movie:4321").await["certification"], "PG");
        assert_eq!(
            db.work_certification(wid).await.unwrap().as_deref(),
            Some("R")
        );
        h.select_kids(true).await;
        for rating in ["NR", "PG"] {
            let mut item = disk(0);
            item.file.work_id = Some(wid);
            item.file.certification = Some(rating.into());
            publish(&h.state, &[item]).await;
            let evidence = db
                .resolve_title_parental_evidence("movie:4321", None)
                .await
                .unwrap();
            assert_eq!(evidence.local_libraries, ["library"]);
            assert!(evidence.certifications.iter().any(|v| v == "R"));
            expect_blocked(h.get("media/movie:4321")).await;
        }
    }

    #[tokio::test]
    async fn parental_work_detail_uses_confirmed_alias_before_work_rating_exists() {
        use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
        let h = Household::new().await;
        let db = &h.state.db;
        db.upsert_catalog_item(&movie(4321, "PG")).await.unwrap();
        let wid = db
            .create_work(&WorkRecord::new(
                EntityKind::Movie,
                WorkDomain::Movie,
                "Story",
            ))
            .await
            .unwrap();
        db.upsert_alias(&EntityAlias::new("tmdb", "movie", "4321", wid))
            .await
            .unwrap();
        h.select_kids(false).await;
        assert_eq!(db.work_certification(wid).await.unwrap(), None);
        assert_eq!(
            db.resolve_title_parental_evidence(&format!("work:{wid}"), None)
                .await
                .unwrap()
                .certifications,
            ["PG"]
        );
        h.read("works/by-media/movie:4321").await;
        h.read(&format!("works/{wid}")).await;
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[tokio::test]
    async fn parental_library_only_nfo_cards_open_without_a_catalog() {
        use std::fs;
        let h = Household::new().await;
        let root = &h.state.config.local_libraries[0].path;
        fs::create_dir_all(root).unwrap();
        fs::write(
            root.join("Fixture (2025).mp4"),
            crate::preflight::mp4::local_fixture(),
        )
        .unwrap();
        fs::write(
            root.join("Fixture (2025).nfo"),
            "<movie><tmdbid>4321</tmdbid><imdbid>tt1004321</imdbid><mpaa>PG</mpaa></movie>",
        )
        .unwrap();
        h.state.scan_local_libraries().await.unwrap();
        h.select_kids(true).await;
        let cards = h.read("search?q=Fixture").await;
        assert_eq!(cards[0]["id"], "movie:4321");
        assert!(
            h.state
                .db
                .get_catalog_item("movie:4321")
                .await
                .unwrap()
                .is_none()
        );
        for id in ["movie:4321", "imdb:tt1004321"] {
            let detail = h.read(&format!("media/{id}")).await;
            assert_eq!(detail["id"], id);
            assert_eq!(detail["title"], cards[0]["title"]);
            assert_eq!(detail["certification"], "PG");
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[tokio::test]
    async fn parental_episode_coordinates_select_only_the_requested_rating() {
        use std::fs;
        let h = Household::new().await;
        let root = h.state.config.local_libraries[0].path.join("Story");
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("tvshow.nfo"),
            "<tvshow><tmdbid>4321</tmdbid></tvshow>",
        )
        .unwrap();
        for (n, rating) in [(1, "TV-PG"), (2, "TV-14")] {
            let stem = format!("Story S01E0{n}");
            fs::write(
                root.join(format!("{stem}.mp4")),
                crate::preflight::mp4::local_fixture(),
            )
            .unwrap();
            fs::write(
                root.join(format!("{stem}.nfo")),
                format!("<episodedetails><mpaa>{rating}</mpaa></episodedetails>"),
            )
            .unwrap();
        }
        h.state.scan_local_libraries().await.unwrap();
        h.select_kids(true).await;
        let media = |n| json!({"media_id":"series:4321","kind":"series","title":"Story","ids":{"tmdb":4321},"season":1,"episode":n,"device_id":"fire"});
        let plan = |n| json!({"intent":"play","to":"fire","media":media(n)});
        h.ok("plans", plan(1)).await;
        expect_blocked(h.post("plans", plan(2))).await;
        let resolved = h.ok("streams/resolve", media(1)).await;
        let stream = resolved["candidates"][0]["id"].as_str().unwrap();
        assert!(stream.starts_with("local:"));
        let mut play = media(1);
        play["stream_id"] = json!(stream);
        assert!(h.ok("streams/play", play).await["direct_url"].is_string());
        for path in ["streams/resolve", "streams/play"] {
            expect_blocked(h.post(path, media(2))).await;
        }
        expect_blocked(h.post(
            "watch",
            json!({"media":media(2),"screen":{},"device_id":"fire"}),
        ))
        .await;
    }

    #[tokio::test]
    async fn parental_local_search_counts_titles_instead_of_episodes() {
        use crate::season::radar::tests::{disk, publish};
        let h = Household::new().await;
        let mut files: Vec<_> = (1..=33).map(disk).collect();
        let last = &mut files[32].file;
        last.tmdb_id = Some(7777);
        last.imdb_id = None;
        last.title = "Another Story".into();
        for row in &mut files {
            row.file.certification = Some("PG".into());
        }
        publish(&h.state, &files).await;
        h.select_kids(true).await;
        let cards = h.read("search?q=Story").await;
        assert_eq!(cards.as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn parental_saved_and_history_paginate_eligible_titles_without_gaps() {
        use velvet_proto::WatchProgress;
        let h = Household::new().await;
        let viewer = h.select_kids(false).await;
        let db = &h.state.db;
        let now = chrono::Utc::now();
        let mut progress = Vec::new();
        let mut expected = std::collections::BTreeSet::new();
        viewer::scope(viewer, async {
            for n in 0..72 {
                let card = movie(80000 + n, if n < 33 { "PG" } else { "R" });
                db.upsert_catalog_item(&card).await.unwrap();
                db.set_saved(&card.id, card.kind, &card.title, None, true)
                    .await
                    .unwrap();
                if n < 33 {
                    expected.insert(card.id.clone());
                }
                progress.push(WatchProgress {
                    media_id: card.id,
                    title: card.title,
                    kind: card.kind,
                    season: None,
                    episode: None,
                    position_secs: 3600.,
                    duration_secs: Some(3600.),
                    percent: 100.,
                    watched: true,
                    last_played: now + chrono::Duration::seconds(n as i64),
                });
            }
            db.upsert_watch_progress_batch(&progress).await.unwrap();
        })
        .await;
        for route in ["saved", "feed/saved_movies", "feed/history_movies"] {
            let mut seen = std::collections::BTreeSet::new();
            for (page, count, more) in [(1, 30, true), (2, 3, false), (3, 0, false)] {
                let response = h.read(&format!("{route}?page={page}")).await;
                let items = response["items"].as_array().unwrap();
                assert_eq!(
                    (items.len(), response["has_more"].as_bool().unwrap()),
                    (count, more),
                    "{route} page {page}"
                );
                for card in items {
                    assert!(
                        seen.insert(card["id"].as_str().unwrap().to_owned()),
                        "duplicate in {route}"
                    );
                }
            }
            assert_eq!(seen, expected, "{route}");
        }

        // Only the oldest card is still eligible behind two batches of blocked saves.
        let mut titles: Vec<_> = (0..72)
            .map(|n| movie(80000 + n, if n == 0 { "PG" } else { "R" }))
            .collect();
        db.upsert_catalog_items(&titles).await.unwrap();
        for route in ["saved", "feed/saved_movies"] {
            let page = h.read(route).await;
            assert_eq!(page["items"].as_array().unwrap().len(), 1);
            assert_eq!(page["items"][0]["id"], "movie:80000");
            assert_eq!(page["has_more"], false);
        }

        h.state
            .wrestling_enabled
            .store(true, std::sync::atomic::Ordering::Release);
        for title in &mut titles {
            crate::wrestling::tag_genre(title);
        }
        db.upsert_catalog_items(&titles).await.unwrap();
        for route in [
            "saved?section=wrestling",
            "feed/saved_wrestling",
            "wrestling/feed/saved_wrestling",
            "feed/history_wrestling",
            "wrestling/feed/history_wrestling",
        ] {
            let page = h.read(route).await;
            assert_eq!(page["items"].as_array().unwrap().len(), 1, "{route}");
            assert_eq!(page["items"][0]["id"], "movie:80000");
            assert_eq!(page["has_more"], false);
        }
    }

    #[tokio::test]
    async fn parental_unrated_exception_requires_the_selected_library() {
        use crate::season::radar::tests::{disk, publish};
        let h = Household::new().await;
        let file = disk(0);
        let stream = format!("local:{}", file.file.file_id);
        publish(&h.state, &[file]).await;
        let kids = h.kids().await;
        let mut profile: Profile = serde_json::from_value(kids).unwrap();
        assert!(h.state.require_title(&profile, "movie:4321").await.is_err());
        profile.unrated_policy = UnratedPolicy::AllowInAllowedLibraries;
        assert!(h.state.require_title(&profile, "movie:4321").await.is_err());
        profile.source_policy.allowed_local_libraries = Some(vec!["library".into()]);
        assert!(
            h.state
                .source_allowed(&profile, &stream, "movie:4321")
                .await
                .unwrap()
        );
        assert!(
            !h.state
                .source_allowed(&profile, "external", "movie:4321")
                .await
                .unwrap()
        );
        h.ok("profiles",json!({"id":profile.id,"name":"Junior","source_policy":{"allow_catalog_search":false,"allow_external_sources":false,"allowed_local_libraries":["library"]}})).await;
        h.ok(
            "profiles/select",
            json!({"device_id":"fire","profile_id":profile.id}),
        )
        .await;
        for path in ["search?q=Story", "recall?q=Story"] {
            let body = h
                .get(path)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(body.contains("Story"), "{path}");
        }
        let mut file = disk(0);
        file.file.certification = Some("R".into());
        publish(&h.state, &[file]).await;
        assert!(h.state.require_title(&profile, "movie:4321").await.is_err());
        assert!(
            !h.state
                .source_allowed(&profile, &stream, "movie:4321")
                .await
                .unwrap()
        );
        let inventory = h
            .get("profiles/sources")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(
            inventory["local_libraries"][0],
            json!({"id":"library","name":"Fixture","kind":"mixed","enabled":true})
        );
    }

    #[test]
    fn temporary_names_round_trip_through_ascii_headers_once() {
        let decode = |raw: &str| {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(PROFILE, raw.parse().unwrap());
            profile_header(&headers)
                .map_err(|_| ())
                .and_then(|id| id.ok_or(()))
        };
        assert_eq!(
            decode("utf8:viewer%3Azo%C3%AB%20%2B%25").unwrap(),
            "viewer:zoë +%"
        );
        assert_eq!(decode("viewer:%20").unwrap(), "viewer:%20");
        for raw in [
            "utf8:profile%3Aabc",
            "utf8:viewer%3Ax",
            "utf8:viewer%3A%C3",
            "utf8:viewer%3A%C3%AB%0A",
            "utf8:viewer%3A%C3%AB%z1",
        ] {
            assert!(decode(raw).is_err(), "{raw}");
        }
        assert!(decode(&format!("utf8:viewer%3A{}", "%C3%AB".repeat(61))).is_err());
    }

    #[tokio::test]
    async fn a_forgotten_tv_cannot_restore_its_viewer_on_same_id_registration_or_restart() {
        use crate::RemoveDeviceOutcome;
        use velvet_proto::DeviceProfile;

        let (_dir, state) = crate::season::radar::tests::brain().await;
        let stale = "duckie-11111111";
        state
            .db
            .register_device(&DeviceProfile::fire_tv_aftdct31(stale))
            .await
            .unwrap();
        state.initialize().await.unwrap();
        let Json(profile) = save(
            State(state.clone()),
            HeaderMap::new(),
            Json(serde_json::from_value(json!({"name":"Sam"})).unwrap()),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        for device in ["fire", "cast", stale] {
            let Json(snapshot) = set_default(
                State(state.clone()),
                None,
                HeaderMap::new(),
                Json(Select {
                    pin: None,
                    device_id: Some(device.into()),
                    profile_id: profile.id.clone(),
                    stop_playback: false,
                    expected_profile_id: None,
                }),
            )
            .await
            .map_err(|e| e.status())
            .unwrap();
            assert_eq!(snapshot.default_id, profile.id);
        }
        assert_eq!(
            state.remove_offline_device("fire").await.unwrap(),
            RemoveDeviceOutcome::Removed
        );
        // A live reinstall also forgets the old offline registration.
        let (connection, _rx) = state.hub.connect().unwrap();
        state
            .register_device(
                DeviceProfile::fire_tv_aftdct31("duckie-22222222"),
                Some(connection),
                &ClientAccess::OpenLan,
            )
            .await
            .unwrap();
        for device in ["fire", stale] {
            assert!(state.hub.device(device).is_none());
            state
                .register_device(
                    DeviceProfile::fire_tv_aftdct31(device),
                    None,
                    &ClientAccess::OpenLan,
                )
                .await
                .unwrap();
            assert!(state.hub.device(device).is_some());
            assert_eq!(active(&state, Some(device)), EVERYONE);
        }
        let config = state.config.clone();
        drop(state);
        let fresh = BrainState::new(config, velvet_plugins::SecretConfig::default())
            .await
            .unwrap();
        fresh.initialize().await.unwrap();
        for device in ["fire", stale] {
            assert!(fresh.hub.device(device).is_some());
            assert_eq!(active(&fresh, Some(device)), EVERYONE);
        }
        assert_eq!(active(&fresh, Some("cast")), profile.id);
    }

    #[tokio::test]
    async fn body_only_legacy_play_uses_the_room_at_start_and_rejects_crossed_contexts() {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let (conn, _rx) = state.hub.connect().unwrap();
        assert!(
            state
                .hub
                .register_device(conn, velvet_proto::DeviceProfile::fire_tv_aftdct31("fire"))
        );
        assert!(state.hub.set_audience("fire", Profile::guest().audience()));
        with_room(&state, Some("fire"), None, async {
            assert_eq!(viewer::current(), GUEST);
            assert!(
                state
                    .hub
                    .set_audience("fire", Profile::everyone().audience())
            );
            tokio::task::yield_now().await;
            assert_eq!(viewer::current(), GUEST);
            let crossed = with_room(&state, Some("living"), None, async { Ok(()) }).await;
            assert_eq!(crossed.unwrap_err().status(), StatusCode::CONFLICT);
            Ok(())
        })
        .await
        .map_err(|e| e.status())
        .unwrap();
        assert_eq!(viewer::current(), EVERYONE);
        let stale = with_room(&state, Some("fire"), Some(GUEST.to_owned()), async {
            Ok(())
        })
        .await;
        assert_eq!(stale.unwrap_err().status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn a_reserved_phone_name_can_be_imported_once_from_guest_under_a_new_name() {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let import = |name: &str| {
            save(
                State(state.clone()),
                HeaderMap::new(),
                Json(
                    serde_json::from_value(json!({
                        "name":name, "legacy_name":"Everyone", "import_legacy":true
                    }))
                    .unwrap(),
                ),
            )
        };
        let Json(profile) = viewer::scope(GUEST.into(), import("Alex"))
            .await
            .map_err(|e| e.status())
            .unwrap();
        assert_eq!(profile.name, "Alex");
        assert!(state.db.viewer_retired("viewer:everyone").await.unwrap());
        assert_eq!(
            import("Again").await.err().unwrap().status(),
            StatusCode::CONFLICT
        );
        assert_eq!(state.db.stored_profiles().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn editing_a_profile_keeps_radar_results_until_matching_preferences_change() {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let edit = |body: Value| {
            save(
                State(state.clone()),
                HeaderMap::new(),
                Json(serde_json::from_value(body).unwrap()),
            )
        };
        let Json(profile) = edit(json!({"name":"Sam"}))
            .await
            .map_err(|e| e.status())
            .unwrap();
        viewer::scope(profile.id.clone(), async {
            let request = serde_json::from_value::<velvet_proto::radar::Request>(
                json!({"mode":"copy","kind":"movie","media_id":"movie:33","title":"Story"}),
            )
            .unwrap();
            let (key, _) = state
                .db
                .set_saved(&request.media_id, request.kind, &request.title, None, true)
                .await
                .unwrap();
            assert!(state.db.monitor_title(&key, &request).await.unwrap());
            let job = state.db.radar_due(0, 1).await.unwrap().remove(0);
            assert!(
                state
                    .db
                    .radar_publish(
                        &job,
                        "fire",
                        "en",
                        &velvet_proto::radar::Assessment {
                            state: velvet_proto::radar::State::Ready,
                            confidence: velvet_proto::radar::Confidence::Confirmed,
                            ..Default::default()
                        },
                        None
                    )
                    .await
                    .unwrap()
            );
            let current = || {
                state
                    .db
                    .radar_plan_current("fire", &key, &job.revision, job.generation)
            };
            let _ = edit(json!({"id":profile.id, "name":"Kai", "avatar":"sun","color":"teal"}))
                .await
                .map_err(|e| e.status())
                .unwrap();
            assert!(current().await.unwrap(), "the same evidence still applies");
            let _ = edit(json!({"id":profile.id, "name":"Kai", "source_matching":"exact"}))
                .await
                .map_err(|e| e.status())
                .unwrap();
            assert!(
                !current().await.unwrap(),
                "changing policy must recheck that title"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn progress_requires_the_original_viewer_or_a_matching_room() {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(crate::http::serve(listener, state.clone()));
        let (conn, _rx) = state.hub.connect().unwrap();
        assert!(
            state
                .hub
                .register_device(conn, velvet_proto::DeviceProfile::fire_tv_aftdct31("fire"))
        );
        let client = reqwest::Client::new();
        let post = |path: &str, body: Value| client.post(format!("{base}/{path}")).json(&body);
        let profile = post("profiles", json!({"name":"Lee"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Profile>()
            .await
            .unwrap();
        let play = || {
            post("streams/play",json!({"device_id":"fire","media_id":"movie:33","direct_url":"https://cdn.example/film.mkv"})).header(DEVICE,"fire")
        };
        let everyone_play = play()
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let progress = json!({"media_id":"movie:33","kind":"movie","title":"Story","position_secs":32.0,
            "duration_secs":200.0,"percent":16.0,"watched":false,"last_played":chrono::Utc::now()});
        let report = |extra: Value| {
            let mut body = progress.clone();
            body.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            post("progress", body)
        };
        let check = |req: reqwest::RequestBuilder| async move {
            req.send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        };
        assert!(state.hub.set_audience("fire", profile.audience()));
        // Body-only legacy TV and a modern room-scoped request. No claim
        // can redirect an unleased write into another viewer's history.
        for req in [
            report(json!({"device_id":"fire","viewer_id":EVERYONE})),
            report(json!({"viewer_id":EVERYONE})).header(DEVICE, "fire"),
            report(json!({"viewer_id":"viewer:Old"})).header(DEVICE, "fire"),
            report(json!({"viewer_id":profile.id})),
            report(json!({}))
                .header(DEVICE, "fire")
                .header(PROFILE, EVERYONE),
            report(json!({"device_id":"other"})).header(DEVICE, "fire"),
        ] {
            let reply = check(req).await;
            assert_eq!(reply["reason"], "profile_changed", "{reply}");
        }
        assert!(state.db.title_watch_progress("movie:33").is_empty());
        assert!(
            viewer::scope(profile.id.clone(), async {
                state.db.title_watch_progress("movie:33")
            })
            .await
            .is_empty()
        );

        // A real Everyone lease, in contrast, survives the switch.
        let valid = report(json!({"device_id":"fire","viewer_id":EVERYONE,"playback_id":everyone_play["playback_id"],"event_seq":1})).header(DEVICE,"fire").header(PROFILE,&profile.id);
        let reply = check(valid).await;
        assert_eq!(reply["applied"], true, "{reply}");
        assert_eq!(
            state.db.title_watch_progress("movie:33")[0].position_secs,
            32.0
        );

        let old_tv_play = |media: &str| {
            post(
                "streams/play",
                json!({"device_id":"fire","media_id":media,"direct_url":"https://cdn.example/film.mkv"}),
            )
        };
        let named = check(play()).await;
        check(old_tv_play("movie:34")).await;
        // A replay in the same room by the same viewer is still unambiguous.
        check(old_tv_play("movie:34")).await;
        assert!(state.hub.set_audience("fire", Profile::guest().audience()));
        let guest = check(play()).await;
        check(old_tv_play("movie:35")).await;
        let refused = check(report(json!({"device_id":"fire","viewer_id":EVERYONE}))).await;
        assert_eq!(refused["reason"], "guest");
        assert!(
            state
                .hub
                .set_audience("fire", Profile::everyone().audience())
        );
        let late = check(report(
            json!({"device_id":"fire","playback_id":guest["playback_id"]}),
        ))
        .await;
        assert_eq!(late["reason"], "guest");
        // An older TV supplies neither device nor playback id on progress.
        // Only one of these plays has unambiguous, non-Guest provenance.
        let legacy_named = check(report(json!({"media_id":"movie:34"}))).await;
        assert_eq!(legacy_named["applied"], true, "{legacy_named}");
        assert!(state.db.title_watch_progress("movie:34").is_empty());
        assert!(
            viewer::scope(profile.id.clone(), async {
                !state.db.title_watch_progress("movie:34").is_empty()
            })
            .await
        );
        let legacy_guest = check(report(json!({"media_id":"movie:35"}))).await;
        assert_eq!(legacy_guest["reason"], "guest");
        assert!(state.db.title_watch_progress("movie:35").is_empty());
        assert_eq!(check(report(json!({}))).await["reason"], "profile_changed");
        state
            .db
            .delete_viewer_data(&profile.id, &state.identity_fingerprint())
            .await
            .unwrap();
        assert_eq!(
            check(report(json!({"media_id":"movie:34"}))).await["applied"],
            false
        );
        let deleted = check(report(
            json!({"device_id":"fire","viewer_id":profile.id,"playback_id":named["playback_id"]}),
        ))
        .await;
        assert_eq!(deleted["reason"], "profile_changed");
        let anonymous = check(report(
            json!({"device_id":"fire","playback_id":named["playback_id"]}),
        ))
        .await;
        assert_eq!(anonymous["applied"], false);

        // Standalone legacy phones keep their private name until it is imported.
        let legacy = || report(json!({"viewer_id":"viewer:Old"}));
        assert_eq!(check(legacy()).await["applied"], true);
        state
            .db
            .delete_viewer_data("viewer:old", &state.identity_fingerprint())
            .await
            .unwrap();
        assert_eq!(check(legacy()).await["reason"], "profile_changed");
        server.abort();
    }

    #[tokio::test]
    async fn deleting_a_viewer_after_restart_fences_late_progress_from_an_offline_tv() {
        use axum::{extract::ConnectInfo, http::HeaderMap};
        use velvet_db::{LeaseOwner, PlayheadKey};

        let (_dir, state) = crate::season::radar::tests::brain().await;
        let create = |name: &str| {
            save(
                State(state.clone()),
                HeaderMap::new(),
                Json(serde_json::from_value(json!({"name":name})).unwrap()),
            )
        };
        let Json(sam) = create("Sam").await.map_err(|e| e.status()).unwrap();
        let Json(lee) = create("Lee").await.map_err(|e| e.status()).unwrap();
        state.db.set_profile_default("fire", &lee.id).await.unwrap();
        let owner = LeaseOwner {
            device: Some("fire".into()),
            peer: Some("192.168.1.42".into()),
            name: "Fire TV".into(),
        };
        let key = |viewer: &str, media: &str| PlayheadKey::for_media(viewer, media, None, None);
        for (viewer, media, id) in [
            (&sam.id, "movie:34", "old"),
            (&lee.id, "movie:33", "ongoing"),
        ] {
            state
                .db
                .acquire_playhead(&key(viewer, media), &owner, id, None)
                .await
                .unwrap();
        }

        // No in-memory association remains when the profile is deleted.
        let config = state.config.clone();
        drop(state);
        let state = Arc::new(
            BrainState::new(config, velvet_plugins::SecretConfig::default())
                .await
                .unwrap(),
        );
        state.initialize().await.unwrap();
        assert!(!state.hub.device("fire").unwrap().online);
        let Json(roster) = delete(
            State(state.clone()),
            None,
            HeaderMap::new(),
            Json(Delete {
                pin: None,
                profile_id: sam.id,
                confirm: true,
                device_id: Some("fire".into()),
            }),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        assert_eq!(roster.active_id, lee.id);

        let report = async |media: &str, device: Option<&str>, playback: Option<&str>| {
            let peer = device
                .is_none()
                .then(|| Extension(ConnectInfo("192.168.1.42:7420".parse().unwrap())));
            let response = crate::playhead::progress(
                State(state.clone()),
                Some(Extension(ClientAccess::OpenLan)),
                peer,
                HeaderMap::new(),
                Json(
                    serde_json::from_value(json!({
                        "media_id":media, "kind":"movie", "title":"Story",
                        "position_secs":32.0, "duration_secs":200.0, "percent":16.0,
                        "watched":false, "last_played":chrono::Utc::now(),
                        "device_id":device, "playback_id":playback,
                    }))
                    .unwrap(),
                ),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_slice::<Value>(
                &axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap(),
            )
            .unwrap()
        };
        for media in ["movie:34", "movie:33"] {
            for device in [Some("fire"), None] {
                let reply = report(media, device, None).await;
                assert_eq!(reply["applied"], false, "{reply}");
            }
            assert!(state.db.title_watch_progress(media).is_empty());
            viewer::scope(lee.id.clone(), async {
                assert!(state.db.title_watch_progress(media).is_empty());
            })
            .await;
        }

        // Lee's older lease still works with its ID. A fresh lease also
        // authorizes both legacy report shapes on that exact unit.
        let reply = report("movie:33", Some("fire"), Some("ongoing")).await;
        assert_eq!(reply["applied"], true, "{reply}");
        state
            .db
            .acquire_playhead(&key(&lee.id, "movie:34"), &owner, "fresh", None)
            .await
            .unwrap();
        for device in [Some("fire"), None] {
            let reply = report("movie:34", device, None).await;
            assert_eq!(reply["applied"], true, "{reply}");
        }
        for media in ["movie:34", "movie:33"] {
            assert!(state.db.title_watch_progress(media).is_empty());
            viewer::scope(lee.id.clone(), async {
                assert_eq!(state.db.title_watch_progress(media)[0].position_secs, 32.0);
            })
            .await;
        }
    }

    #[tokio::test]
    async fn switching_waits_for_idle_and_preserves_the_last_position_for_the_original_viewer() {
        check_switch(EVERYONE, true).await;
        check_switch(GUEST, false).await;
    }

    async fn check_switch(destination: &str, send_header: bool) {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(crate::http::serve(listener, state.clone()));
        let (conn, mut rx) = state.hub.connect().unwrap();
        assert!(
            state
                .hub
                .register_device(conn, velvet_proto::DeviceProfile::fire_tv_aftdct31("fire"))
        );
        let client = reqwest::Client::new();
        let post = |url: &str, v: Value| {
            client
                .post(format!("{base}/{url}"))
                .header(DEVICE, "fire")
                .json(&v)
        };
        let p = post("profiles", json!({"name":"Kai"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Profile>()
            .await
            .unwrap();
        let set = json!({"device_id":"fire","profile_id":p.id});
        post("profiles/select", set)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let play=post("streams/play",json!({"device_id":"fire","media_id":"movie:33","direct_url":"https://cdn.example/film.mkv"}))
            .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        let pid = play["playback_id"].as_str().unwrap();
        let report = |playing| {
            state.hub.handle_event(
                conn,
                RemoteEvent::DeviceState {
                    device_id: "fire".into(),
                    device_name: "Fire".into(),
                    screen: "player".into(),
                    telemetry: None,
                    now_playing: playing,
                },
            )
        };
        report(Some(serde_json::from_value(json!({"title":"Feature","media_id":"movie:33",
            "playback_id":pid,"position_secs":32.0,"duration_secs":200.0,"paused":false,"stream_badge":"HD"})).unwrap()));
        let mut change =
            json!({"device_id":"fire","expected_profile_id":p.id,"profile_id":destination});
        assert_eq!(
            post("profiles/select", change.clone())
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        // A pre-profile remote cannot move the room out from under Lee.
        assert_eq!(
            post(
                "devices/fire/audience",
                json!({"audience":{"kind":"guest"}})
            )
            .send()
            .await
            .unwrap()
            .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            post("profiles/delete", json!({"profile_id":p.id,"confirm":true}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(state.hub.audience("fire").profile_id.as_ref(), Some(&p.id));
        while rx.try_recv().is_ok() {}
        change["stop_playback"] = json!(true);
        let request = post("profiles/select", change);
        let confirm = async {
            let msg = tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let control: Value = serde_json::from_str(&msg).unwrap();
            assert_eq!(control["action"], "stop");
            assert_eq!(state.hub.audience("fire").profile_id.as_ref(), Some(&p.id));
            report(None);
        };
        let (response, ()) = tokio::join!(request.send(), confirm);
        assert_eq!(response.unwrap().status(), StatusCode::OK);
        assert_eq!(active(&state, Some("fire")), destination);
        let progress = json!({"media_id":"movie:33","title":"Feature","kind":"movie","playback_id":pid,
            "device_id":"fire","event_seq":1,"position_secs":34.0,"duration_secs":200.0,"percent":17.0,
            "watched":false,"playback_stopped":true,"last_played":chrono::Utc::now()});
        let mut request = post("progress", progress);
        if send_header {
            request = request.header(PROFILE, p.id.as_str());
        }
        let applied = request
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(applied["applied"], true, "{applied}");
        assert!(state.db.title_watch_progress("movie:33").is_empty());
        let history =
            viewer::scope(p.id, async { state.db.title_watch_progress("movie:33") }).await;
        assert_eq!(history[0].position_secs, 34.0);
        server.abort();
    }

    #[tokio::test]
    async fn rooms_share_catalog_but_switch_saved_preferences_and_history_independently() {
        let temp = tempfile::tempdir().unwrap();
        let state = Arc::new(
            BrainState::new(
                crate::config::BrainConfig {
                    bind_addr: "127.0.0.1:0".into(),
                    data_dir: temp.path().join("data"),
                    plugins_dir: temp.path().join("plugins"),
                    secrets_path: temp.path().join("unused.toml"),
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
        let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let serve = tokio::spawn(crate::http::serve(listener, state.clone()));
        let (connection, _rx) = state.hub.connect().unwrap();
        let tv = velvet_proto::DeviceProfile::fire_tv_aftdct31("tv");
        state.db.register_device(&tv).await.unwrap();
        assert!(state.hub.register_device(connection, tv.clone()));
        let client = reqwest::Client::new();
        let post = |url: &str, v: Value| {
            client
                .post(format!("{base}/{url}"))
                .header(DEVICE, "tv")
                .json(&v)
        };
        let get = |url: &str| client.get(format!("{base}/{url}")).header(DEVICE, "tv");
        let make = post(
            "profiles",
            json!({"name":"Sam","audio_language":"ja","source_matching":"exact"}),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Profile>()
        .await
        .unwrap();
        assert!(make.id.starts_with("profile:"));
        let id = &make.id;
        assert_eq!(
            post("profiles", json!({"name":"sam"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        let set = json!({"device_id":"tv","profile_id":id});
        post("profiles/default", set.clone())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(state.hub.audience("tv").viewer_id().unwrap(), EVERYONE);
        let before = state.hub.device("tv").unwrap().room_rev;
        let selected = post("profiles/select", set)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Profiles>()
            .await
            .unwrap();
        let room = state.hub.device("tv").unwrap();
        assert!(room.room_rev > before);
        assert_eq!(selected.room_rev, Some(room.room_rev));
        assert_eq!(selected.active_id, *id);
        assert_eq!(state.hub.audience("tv").viewer_id().as_ref(), Some(id));
        let prefs = get("playback/prefs")
            .send()
            .await
            .unwrap()
            .json::<PlaybackPrefs>()
            .await
            .unwrap();
        assert_eq!(prefs.audio_lang, "ja");
        let save = json!({"media_id":"movie:33","kind":"movie","saved":true});
        post("saved", save.clone())
            .header(PROFILE, id)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(!state.db.is_saved("movie:33", None));
        post("profiles", json!({"id":id,"name":"Taylor"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(state.hub.audience("tv").name.as_deref(), Some("Taylor"));
        assert!(viewer::scope(id.clone(), async { state.db.is_saved("movie:33", None) }).await);
        post(
            "profiles/select",
            json!({"device_id":"tv","profile_id":"guest"}),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
        assert_eq!(
            post("saved", save.clone())
                .header(PROFILE, id)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            post("saved", save).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        state.hub.disconnect(connection);
        let (connection, _rx) = state.hub.connect().unwrap();
        assert!(state.hub.register_device(connection, tv));
        assert_eq!(state.hub.audience("tv").viewer_id().as_ref(), Some(id));
        let deleted = post("profiles/delete", json!({"profile_id":id,"confirm":true}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Profiles>()
            .await
            .unwrap();
        assert_eq!(deleted.active_id, EVERYONE);
        assert_eq!(deleted.default_id, EVERYONE);
        assert!(state.db.viewer_retired(id).await.unwrap());
        assert!(!viewer::scope(id.clone(), async { state.db.is_saved("movie:33", None) }).await);
        serve.abort();
    }

    #[tokio::test]
    async fn snapshot_keeps_alphabetical_order_and_live_languages_and_pins() {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        let headers = HeaderMap::new();

        // Legacy Everyone (not yet stored in household_profiles) reflects playback prefs.
        let legacy_patch = velvet_proto::PlaybackPrefsPatch {
            audio_lang: Some("ja".into()),
            subtitle_lang: Some("en".into()),
            ..Default::default()
        };
        crate::household::apply_playback_prefs_patch(&state, legacy_patch)
            .await
            .unwrap()
            .unwrap();
        let Json(snap) = snapshot(&state, None, EVERYONE)
            .await
            .map_err(|e| e.status())
            .unwrap();
        assert_eq!(snap.profiles[0].id, EVERYONE);
        assert_eq!(snap.profiles[0].audio_language.as_deref(), Some("ja"));
        assert_eq!(snap.profiles[0].subtitle_language.as_deref(), Some("en"));

        // Create Alice, Cat, Dino (plus legacy import for Bob) and verify stable order.
        let mut alice_id = String::new();
        for name in ["Dino", "Alice", "Cat"] {
            let Json(created) = save(
                State(state.clone()),
                headers.clone(),
                Json(serde_json::from_value(json!({ "name": name })).unwrap()),
            )
            .await
            .map_err(|e| e.status())
            .unwrap();
            if name == "Alice" {
                alice_id = created.id;
            }
        }
        let Json(bob) = save(
            State(state.clone()),
            headers.clone(),
            Json(
                serde_json::from_value(json!({
                    "name": "Bob",
                    "import_legacy": true,
                    "legacy_name": "Bob"
                }))
                .unwrap(),
            ),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        assert_eq!(bob.name, "Bob");

        // Edit Everyone (now stored in household_profiles) — Alice must stay right after Everyone!
        let _ = save(
            State(state.clone()),
            headers.clone(),
            Json(
                serde_json::from_value(json!({
                    "id": EVERYONE,
                    "name": "Everyone",
                    "audio_mode": "dub"
                }))
                .unwrap(),
            ),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();

        // Update playback prefs for both stored Everyone and named Alice.
        crate::household::apply_playback_prefs_patch(
            &state,
            velvet_proto::PlaybackPrefsPatch {
                audio_lang: Some("es".into()),
                subtitle_lang: Some("fr".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
        viewer::scope(alice_id.clone(), async {
            crate::household::apply_playback_prefs_patch(
                &state,
                velvet_proto::PlaybackPrefsPatch {
                    audio_lang: Some("fr".into()),
                    subtitle_lang: Some("es".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        })
        .await;

        // Set a PIN on Alice and verify snapshot hydrates PIN live without mutating order.
        let _ = set_pin(
            State(state.clone()),
            None,
            None,
            Uri::from_static("/api/v1/profiles/pin"),
            headers.clone(),
            Json(PinChange {
                profile_id: alice_id.clone(),
                current_pin: None,
                new_pin: Some("4242".into()),
            }),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();

        let Json(snap) = snapshot(&state, None, EVERYONE)
            .await
            .map_err(|e| e.status())
            .unwrap();
        let names: Vec<_> = snap.profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            ["Everyone", "Alice", "Bob", "Cat", "Dino", "Guest night"]
        );
        assert_eq!(snap.profiles[0].audio_language.as_deref(), Some("es"));
        assert_eq!(snap.profiles[0].subtitle_language.as_deref(), Some("fr"));
        let alice = snap.profiles.iter().find(|p| p.id == alice_id).unwrap();
        assert_eq!(alice.audio_language.as_deref(), Some("fr"));
        assert_eq!(alice.subtitle_language.as_deref(), Some("es"));
        assert!(alice.pin_required);
        assert_eq!(alice.pin_length, Some(4));
        assert!(!snap.parental_pin_configured);
    }

    /// A browser with no TV: it sends its viewer and, for a PIN profile, its token.
    struct Browser<'a> {
        h: &'a Household,
        viewer: String,
        token: Option<String>,
    }
    impl<'a> Browser<'a> {
        fn new(h: &'a Household, viewer: &str) -> Self {
            Self {
                h,
                viewer: viewer.into(),
                token: None,
            }
        }
        fn send(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
            let mut request = self
                .h
                .client
                .request(method, format!("{}/{path}", self.h.base))
                .header(PROFILE, &self.viewer);
            if let Some(token) = &self.token {
                request = request.header(VIEWER_TOKEN, token);
            }
            request
        }
        async fn get(&self, path: &str) -> (u16, Value) {
            reply(self.send(reqwest::Method::GET, path)).await
        }
        async fn post(&self, path: &str, body: Value) -> (u16, Value) {
            reply(self.send(reqwest::Method::POST, path).json(&body)).await
        }
        /// What the web remote sends, moving to the new viewer when it is accepted.
        async fn select(&mut self, to: &str, pin: Option<&str>) -> (u16, Value) {
            let body = json!({"profile_id":to,"expected_profile_id":self.viewer,"pin":pin});
            let (status, body) = self.post("profiles/select", body).await;
            if status == 200 {
                assert_eq!(body["active_id"], to, "{body}");
                assert_eq!(body["default_id"], EVERYONE);
                assert!(body.get("room_rev").is_none(), "{body}");
                self.viewer = to.into();
                self.token = body["viewer_token"].as_str().map(Into::into);
            }
            (status, body)
        }
    }
    async fn reply(request: reqwest::RequestBuilder) -> (u16, Value) {
        let reply = request.send().await.unwrap();
        let status = reply.status().as_u16();
        (status, reply.json().await.unwrap_or_default())
    }

    #[tokio::test]
    async fn a_browser_without_a_tv_chooses_its_own_viewer_and_leaves_tvs_alone() {
        let h = Household::new().await;
        let kids = h.kids().await["id"].as_str().unwrap().to_owned();
        let sam = h.ok("profiles", json!({"name":"Sam"})).await;
        let sam = sam["id"].as_str().unwrap();
        let mut phone = Browser::new(&h, EVERYONE);

        // Omitted, null and empty all mean no TV, even with every TV off.
        for device in [
            json!({}),
            json!({"device_id":null}),
            json!({"device_id":""}),
        ] {
            let mut body = json!({"profile_id":kids});
            body.as_object_mut()
                .unwrap()
                .extend(device.as_object().unwrap().clone());
            let (status, body) = phone.post("profiles/select", body).await;
            assert_eq!((status, &body["active_id"]), (200, &json!(kids)), "{body}");
            assert_eq!(body["active_restricted"], true);
            assert!(body.get("viewer_token").is_none(), "no PIN, no token");
        }
        assert_eq!(phone.select(&kids, None).await.0, 200);
        assert_eq!(h.state.hub.audience("fire"), Audience::default());

        // Every personal route now answers as that viewer, and so does a reload.
        for path in ["home", "discovery", "radar", "saved", "playback/prefs"] {
            assert_eq!(phone.get(path).await.0, 200, "{path}");
        }
        assert_eq!(phone.get("playback/prefs").await.1["audio_lang"], "ja");
        for path in ["profiles".to_owned(), format!("profiles?viewer_id={kids}")] {
            let (_, roster) = phone.get(&path).await;
            assert_eq!(roster["active_id"], json!(kids), "{path}");
            assert_eq!(roster["active_restricted"], true, "{path}");
        }

        // Saving lands on the chosen viewer, and only there.
        assert_eq!(phone.select(sam, None).await.0, 200);
        let item = json!({"media_id":"movie:42","kind":"movie","title":"Film","saved":true});
        let (status, body) = phone.post("saved", item.clone()).await;
        assert_eq!(status, 200, "{body}");
        assert!(phone.get("saved").await.1.to_string().contains("movie:42"));
        let everyone = Browser::new(&h, EVERYONE);
        assert!(
            !everyone
                .get("saved")
                .await
                .1
                .to_string()
                .contains("movie:42")
        );

        // Guest night saves nothing here either.
        assert_eq!(phone.select(GUEST, None).await.0, 200);
        assert_eq!(phone.post("saved", item).await.0, 403);

        // Neither a temporary name nor an unknown profile can be chosen or claimed.
        for id in ["viewer:sam", "profile:nobody"] {
            let (status, body) = Browser::new(&h, id).get("home").await;
            assert_eq!((status, &body["error"]), (409, &json!("profile_changed")));
            let (status, _) = everyone
                .post("profiles/select", json!({"profile_id":id}))
                .await;
            assert_eq!(status, 409, "{id}");
        }
        // The browser's own idea of its viewer has to agree with itself.
        let stale = json!({"profile_id":sam,"expected_profile_id":EVERYONE});
        assert_eq!(phone.post("profiles/select", stale).await.0, 409);
        assert_eq!(h.state.hub.audience("fire"), Audience::default());
    }

    #[tokio::test]
    async fn a_browser_cannot_skip_a_pin_by_claiming_a_viewer() {
        let h = Household::new().await;
        let kids = h.kids().await["id"].as_str().unwrap().to_owned();
        let dad = h.ok("profiles", json!({"name":"Dad"})).await;
        let dad = dad["id"].as_str().unwrap().to_owned();
        let pin = json!({"profile_id":dad,"new_pin":"4829"});
        h.ok("profiles/pin", pin.clone()).await;
        h.set_guardian("8472").await;

        // Into a PIN profile, whoever the browser says it was, including that profile.
        for before in [EVERYONE, &kids, &dad, GUEST] {
            let mut phone = Browser::new(&h, before);
            let (status, body) = phone.select(&dad, None).await;
            assert_eq!((status, &body["code"]), (403, &json!("PIN_REQUIRED")));
            assert_eq!(body["pin_target"], json!(dad), "from {before}");
            let (status, body) = phone.select(&dad, Some("0000")).await;
            assert_eq!((status, &body["code"]), (403, &json!("PIN_INVALID")));
            assert_eq!(phone.select(&dad, Some("4829")).await.0, 200, "{before}");
            assert!(phone.token.is_some());
        }

        // Naming the profile is not enough to read or write as it.
        let mut phone = Browser::new(&h, &dad);
        let saved = json!({"media_id":"movie:42","kind":"movie","title":"Film","saved":true});
        for forged in [None, Some("0".repeat(64))] {
            phone.token = forged;
            for path in ["home", "saved", "radar"] {
                let (status, body) = phone.get(path).await;
                let code = json!("VIEWER_TOKEN_REQUIRED");
                assert_eq!((status, &body["code"]), (403, &code), "{path}");
                assert_eq!(body["pin_target"], json!(dad));
            }
            assert_eq!(phone.post("saved", saved.clone()).await.0, 403);
            let media = json!({"media":{"media_id":"movie:42"},"screen":{},
                "audience":{"kind":"viewer","name":"Dad","profile_id":dad}});
            assert_eq!(phone.post("watch", media).await.0, 403);
            // A reload learns that it is Everyone again instead of being stuck.
            let (_, roster) = phone.get(&format!("profiles?viewer_id={dad}")).await;
            assert_eq!(roster["active_id"], EVERYONE);
        }
        assert_eq!(phone.select(&dad, Some("4829")).await.0, 200);
        assert_eq!(phone.get("home").await.0, 200);
        let (_, roster) = phone.get(&format!("profiles?viewer_id={dad}")).await;
        assert_eq!(roster["active_id"], json!(dad));
        // Watching as Dad is not permission to change Dad's PIN or the household's settings.
        let token = phone.token.clone().unwrap();
        let clear = h
            .post("profiles/pin", json!({"profile_id":dad}))
            .header(PARENTAL, &token);
        assert_eq!(reply(clear).await.0, 403);
        // A new PIN locks the browsers that used the old one.
        let change = json!({"profile_id":dad,"current_pin":"4829","new_pin":"5937"});
        h.ok("profiles/pin", change).await;
        assert_eq!(phone.get("home").await.0, 403);

        // A locked-out browser can still go to Kids, and then needs the Guardian to leave.
        assert_eq!(phone.select(&kids, None).await.0, 200);
        for to in [EVERYONE, GUEST] {
            let (status, body) = phone.select(to, None).await;
            assert_eq!((status, &body["pin_target"]), (403, &json!(EVERYONE)));
        }
        assert_eq!(phone.select(GUEST, Some("8472")).await.0, 200);
    }

    #[tokio::test]
    async fn a_browser_on_a_locked_profile_can_still_unlock_and_lock_settings() {
        let h = Household::new().await;
        let dad = h.ok("profiles", json!({"name":"Dad"})).await;
        let dad = dad["id"].as_str().unwrap().to_owned();
        h.ok("profiles/pin", json!({"profile_id":dad,"new_pin":"4829"}))
            .await;
        h.set_guardian("8472").await;
        let change = json!({"profile_id":dad,"new_pin":"5937"});

        // While the browser is on Dad, only the PIN change itself asks for a PIN.
        let mut phone = Browser::new(&h, EVERYONE);
        assert_eq!(phone.select(&dad, Some("4829")).await.0, 200);
        let (status, body) = phone.post("profiles/pin", change.clone()).await;
        assert_eq!((status, &body["code"]), (403, &json!("PIN_REQUIRED")));
        assert_eq!(body["pin_target"], json!(dad));

        // Once it is locked out, it is the viewer that is refused, whatever it sends.
        phone.token = Some("0".repeat(64));
        for change in [
            change,
            json!({"profile_id":dad,"current_pin":"4829","new_pin":"5937"}),
        ] {
            let (status, body) = phone.post("profiles/pin", change).await;
            let code = json!("VIEWER_TOKEN_REQUIRED");
            assert_eq!((status, &body["code"]), (403, &code), "{body}");
        }
        let (status, body) = phone.post("profiles/unlock", json!({"pin":"0000"})).await;
        assert_eq!((status, &body["code"]), (403, &json!("PIN_INVALID")));
        let (status, grant) = phone.post("profiles/unlock", json!({"pin":"8472"})).await;
        assert_eq!(
            (status, &grant["scope_profile_id"]),
            (200, &json!(EVERYONE))
        );
        let token = grant["token"].as_str().unwrap();
        let lock = phone
            .send(reqwest::Method::POST, "profiles/lock")
            .header(PARENTAL, token);
        assert_eq!(reply(lock).await.0, 204);
        assert!(!h.state.pin_auth.validate_unlock_token(token, EVERYONE));
    }

    #[tokio::test]
    async fn unreadable_profiles_are_an_error_not_a_reason_to_leave_the_viewer() {
        let h = Household::new().await;
        let sam = h.ok("profiles", json!({"name":"Sam"})).await;
        let sam = sam["id"].as_str().unwrap().to_owned();
        let phone = Browser::new(&h, &sam);
        let rename = |from: &str, to: &str| {
            rusqlite::Connection::open(h.state.config.data_dir.join("velvet.db"))
                .unwrap()
                .execute_batch(&format!("ALTER TABLE {from} RENAME TO {to}"))
                .unwrap();
        };
        let roster = format!("profiles?viewer_id={sam}");
        let none = HeaderMap::new();

        rename("profile_pins", "unreadable");
        let refused = admitted(&h.state, &sam, &none)
            .await
            .map_err(|e| e.status());
        assert_eq!(refused, Err(StatusCode::SERVICE_UNAVAILABLE));
        for path in ["profiles", &roster, "home"] {
            assert_eq!(phone.get(path).await.0, 503, "{path}");
        }
        assert_eq!(
            phone
                .post("profiles/select", json!({"profile_id":sam}))
                .await
                .0,
            503
        );

        rename("unreadable", "profile_pins");
        for path in ["profiles", &roster] {
            let (status, body) = phone.get(path).await;
            assert_eq!((status, &body["active_id"]), (200, &json!(sam)), "{path}");
        }
        // A viewer that is really gone is a plain no.
        let gone = admitted(&h.state, "profile:gone", &none).await;
        assert_eq!(gone.map_err(|e| e.status()), Ok(false));
    }

    #[tokio::test]
    async fn a_browser_cannot_claim_to_leave_a_viewer_it_never_had() {
        let h = Household::new().await;
        for before in ["viewer:sam", "nonsense", "", "fire"] {
            let body = json!({"profile_id":GUEST,"expected_profile_id":before});
            let request = h
                .client
                .post(format!("{}/profiles/select", h.base))
                .json(&body);
            let (status, body) = reply(request).await;
            assert_eq!(
                (status, &body["error"]),
                (409, &json!("profile_changed")),
                "{before:?}"
            );
        }
    }

    #[test]
    fn a_library_list_that_lets_in_unrated_titles_is_looser_than_none() {
        let with = |policy, local: Option<&str>, adapter: Option<&str>| Profile {
            is_kids: true,
            max_maturity: Some(MaturityCeiling::Pg),
            unrated_policy: policy,
            source_policy: SourcePolicy {
                allowed_local_libraries: local.map(|id| vec![id.into()]),
                allowed_adapter_libraries: adapter.map(|id| vec![id.into()]),
                ..Profile::everyone().source_policy
            },
            ..Profile::everyone()
        };
        use UnratedPolicy::{AllowInAllowedLibraries as Listed, Block};
        let none = with(Listed, None, None);
        for (local, adapter) in [(Some("movies"), None), (None, Some("plex/1"))] {
            let listed = with(Listed, local, adapter);
            let unrated = TitleEvidence {
                local_libraries: &["movies".into()],
                adapter_libraries: &["plex/1".into()],
                ..Default::default()
            };
            assert!(parental::evaluate_title(&none, &unrated).is_err());
            assert!(parental::evaluate_title(&listed, &unrated).is_ok());
            assert!(!no_looser(&listed, &none), "{local:?} {adapter:?}");
            assert!(no_looser(&listed, &listed));
            // Hiding unrated titles anyway, the list only narrows.
            assert!(no_looser(&with(Block, local, adapter), &none));
        }
        assert!(no_looser(&none, &none));
    }

    #[tokio::test]
    async fn a_deleted_profile_does_not_trap_the_browser_that_was_on_it() {
        let h = Household::new().await;
        let kids = h.kids().await["id"].as_str().unwrap().to_owned();
        let sam = h.ok("profiles", json!({"name":"Sam"})).await;
        let sam = sam["id"].as_str().unwrap().to_owned();
        let mut phone = Browser::new(&h, EVERYONE);
        assert_eq!(phone.select(&kids, None).await.0, 200);

        // Deleting someone else leaves the browser where it is.
        let remove = |id: &str| json!({"profile_id":id,"confirm":true});
        let (status, roster) = phone.post("profiles/delete", remove(&sam)).await;
        assert_eq!((status, &roster["active_id"]), (200, &json!(kids)));
        let (status, roster) = phone.post("profiles/delete", remove(&kids)).await;
        assert_eq!((status, &roster["active_id"]), (200, &json!(EVERYONE)));
        h.set_guardian("8472").await;

        assert_eq!(phone.get("home").await.0, 409);
        let (status, roster) = phone.get(&format!("profiles?viewer_id={kids}")).await;
        assert_eq!((status, &roster["active_id"]), (200, &json!(EVERYONE)));
        assert_eq!(roster["active_restricted"], false);
        let lee = h.ok("profiles", json!({"name":"Lee","pin":"8472"})).await;
        assert_eq!(phone.select(lee["id"].as_str().unwrap(), None).await.0, 200);
    }

    #[tokio::test]
    async fn an_enrolled_tv_that_omits_its_id_still_switches_itself() {
        let h = Household::new().await;
        let sam = h.ok("profiles", json!({"name":"Sam"})).await;
        let Json(chosen) = select(
            State(h.state.clone()),
            Some(Extension(ClientAccess::Enrolled(EnrolledRole::Tv(
                "fire".into(),
            )))),
            HeaderMap::new(),
            Json(serde_json::from_value(json!({"profile_id":sam["id"]})).unwrap()),
        )
        .await
        .unwrap_or_else(|_| panic!("the TV could not switch itself"));
        assert!(chosen.room_rev.is_some());
        assert_eq!(json!(active(&h.state, Some("fire"))), sam["id"]);
    }

    /// A Brain that can be stopped and started again on the same data.
    struct Running {
        state: Arc<BrainState>,
        addr: SocketAddr,
        stop: tokio::sync::oneshot::Sender<()>,
        served: tokio::task::JoinHandle<anyhow::Result<()>>,
    }
    type Socket = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;
    impl Running {
        async fn start(dir: &std::path::Path) -> Self {
            let config = crate::BrainConfig {
                data_dir: dir.join("data"),
                plugins_dir: dir.join("plugins"),
                secrets_path: dir.join("secrets.toml"),
                enable_mdns: Some(false),
                prewarm_artwork: false,
                update_check: false,
                ..Default::default()
            };
            let state = BrainState::new(config, Default::default()).await.unwrap();
            state.initialize().await.unwrap();
            let state = Arc::new(state);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let served = tokio::spawn(crate::http::serve_until(
                listener,
                state.clone(),
                async move {
                    let _ = stopped.await;
                },
            ));
            Self {
                state,
                addr,
                stop,
                served,
            }
        }
        /// A Brain with neither the background writer nor the sweeper, so only what ends a
        /// viewer's turn can have stored that.
        async fn bare() -> (tempfile::TempDir, Self) {
            let (dir, state) = crate::season::radar::tests::brain().await;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = crate::http::create_router(state.clone());
            let served = tokio::spawn(async move {
                let app = router.into_make_service_with_connect_info::<SocketAddr>();
                axum::serve(listener, app).await.map_err(Into::into)
            });
            let stop = tokio::sync::oneshot::channel().0;
            (
                dir,
                Self {
                    state,
                    addr,
                    stop,
                    served,
                },
            )
        }
        /// An offline TV with a default, waiting to get `viewer` back as after a restart.
        async fn waiting(&self, tv: &str, default: &str, viewer: &str) {
            let profile = velvet_proto::DeviceProfile::fire_tv_aftdct31(tv);
            self.state.db.register_device(&profile).await.unwrap();
            assert!(self.state.hub.register_disconnected_device(profile));
            self.default(tv, default).await;
            let Ok(audience) = lookup(&self.state, viewer).await else {
                panic!("no profile {viewer}");
            };
            let now = chrono::Local::now();
            self.state.hub.restore_audience(tv, audience, now);
            assert!(store_active(&self.state).await);
            assert_eq!(self.stored(tv).await.as_deref(), Some(viewer), "{tv}");
        }
        async fn stop(self) {
            self.stop.send(()).unwrap();
            self.served.await.unwrap().unwrap();
            // The database has one writer, so the next Brain waits for this one to let go.
            let state = Arc::downgrade(&self.state);
            drop(self.state);
            tokio::time::timeout(Duration::from_secs(10), async {
                while state.strong_count() > 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the stopped Brain released its state");
        }
        /// Connect a TV. Returns its own `device_list` row, from the revision its
        /// registration was acknowledged with.
        async fn tv(&self, id: &str) -> (Socket, Value) {
            use futures::{SinkExt, StreamExt};
            use tokio_tungstenite::tungstenite::Message;
            let (mut ws, _) =
                tokio_tungstenite::connect_async(format!("ws://{}/ws/remote", self.addr))
                    .await
                    .unwrap();
            let hello = RemoteEvent::RegisterDevice {
                profile: velvet_proto::DeviceProfile::fire_tv_aftdct31(id),
            };
            ws.send(Message::Text(serde_json::to_string(&hello).unwrap().into()))
                .await
                .unwrap();
            let mut registered = None;
            loop {
                let Message::Text(text) = ws.next().await.unwrap().unwrap() else {
                    continue;
                };
                let event: Value = serde_json::from_str(&text).unwrap();
                if event["type"] == "device_registered" {
                    registered = event["room_rev"].as_u64();
                } else if let Some(floor) = registered
                    && let Some(rows) = event["devices"].as_array()
                    && let Some(own) = rows.iter().find(|row| row["device_id"] == id)
                    && own["room_rev"].as_u64() >= Some(floor)
                {
                    return (ws, own.clone());
                }
            }
        }
        async fn post(&self, path: &str, body: Value) -> Value {
            let setup = self.state.mint_setup_token().unwrap().token;
            let (status, body) = reply(
                reqwest::Client::new()
                    .post(format!("http://{}/api/v1/{path}", self.addr))
                    .header(SETUP, setup)
                    .json(&body),
            )
            .await;
            assert_eq!(status, 200, "{path}: {body}");
            body
        }
        async fn profile(&self, body: Value) -> String {
            let saved = self.post("profiles", body).await;
            saved["id"].as_str().unwrap().to_owned()
        }
        async fn select(&self, tv: &str, id: &str, pin: Option<&str>) {
            let body = json!({"device_id":tv,"profile_id":id,"pin":pin});
            self.post("profiles/select", body).await;
        }
        async fn default(&self, tv: &str, id: &str) {
            let body = json!({"device_id":tv,"profile_id":id});
            self.post("profiles/default", body).await;
        }
        async fn stored(&self, tv: &str) -> Option<String> {
            let key = format!("{ACTIVE_PREFIX}{tv}");
            let raw = self.state.db.kv_get(&key).await.unwrap()?;
            let choice: ActiveAudience = serde_json::from_str(&raw).unwrap();
            Some(choice.profile_id)
        }
        async fn wait_stored(&self, tv: &str, want: Option<&str>) {
            let reached = tokio::time::timeout(Duration::from_secs(5), async {
                while self.stored(tv).await.as_deref() != want {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
            assert!(reached.await.is_ok(), "{tv}: {:?}", self.stored(tv).await);
        }
        fn watching(&self, tv: &str) -> String {
            active(&self.state, Some(tv))
        }
    }

    #[tokio::test]
    async fn a_restart_keeps_who_is_watching_but_sleep_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let brain = Running::start(dir.path()).await;
        let mut tvs = Vec::new();
        for id in ["den", "bed", "attic"] {
            tvs.push(brain.tv(id).await.0);
        }
        let kids = brain.profile(json!({"name":"Junior","is_kids":true})).await;
        let sam = brain.profile(json!({"name":"Sam"})).await;
        brain.select("den", &kids, None).await;
        brain.select("bed", &sam, None).await;
        brain.select("attic", &kids, None).await;
        assert_eq!(brain.stored("den").await.as_ref(), Some(&kids));

        // The attic TV goes to sleep while the Brain runs: back to its default, for good.
        drop(tvs.pop());
        brain.wait_stored("attic", None).await;
        assert_eq!(brain.watching("attic"), EVERYONE);

        // Stopping cuts off the other two. Neither went to sleep.
        brain.stop().await;
        let brain = Running::start(dir.path()).await;
        for (tv, want) in [("den", &kids), ("bed", &sam)] {
            let url = format!("http://{}/api/v1/profiles?device_id={tv}", brain.addr);
            // Until the TV is back, whoever looks at it sees its default.
            assert!(!brain.state.hub.device(tv).unwrap().online);
            assert_eq!(brain.watching(tv), EVERYONE);
            let roster = reply(reqwest::Client::new().get(&url)).await.1;
            assert_eq!(roster["active_id"], EVERYONE);
            assert_eq!(roster["active_restricted"], false);
            assert_eq!(brain.stored(tv).await.as_ref(), Some(want));

            let (socket, row) = brain.tv(tv).await;
            assert_eq!(row["audience"]["profile_id"], json!(want), "{row}");
            let roster = reply(reqwest::Client::new().get(&url)).await.1;
            assert_eq!(roster["active_id"], json!(want));
            assert_eq!(roster["active_restricted"], *want == kids);
            tvs.push(socket);
        }
        assert_eq!(brain.watching("attic"), EVERYONE);

        // A restored viewer still ends like any other.
        brain.state.hub.backdate_audience_for_tests("den", 30);
        assert!(brain.state.hub.expire_audiences() > 0);
        brain.wait_stored("den", None).await;
        drop(tvs.pop());
        brain.wait_stored("bed", None).await;
        brain.stop().await;
    }

    #[tokio::test]
    async fn a_stored_viewer_is_dropped_after_four_or_when_it_no_longer_applies() {
        let dir = tempfile::tempdir().unwrap();
        let brain = Running::start(dir.path()).await;
        for tv in ["den", "bed", "attic"] {
            brain.tv(tv).await;
        }
        let kids = brain.profile(json!({"name":"Junior","is_kids":true})).await;
        let sam = brain.profile(json!({"name":"Sam"})).await;
        brain.default("bed", &sam).await;
        let path = brain.state.config.data_dir.join("velvet.db");
        brain.stop().await;

        // What a Brain that was off for a while can find when it starts.
        let now = chrono::Utc::now();
        let row = |id: &str, hours| {
            json!({"profile_id":id,"set_at":now - chrono::Duration::hours(hours)}).to_string()
        };
        let db = velvet_db::VelvetDb::open(&path).await.unwrap();
        for (tv, value) in [
            ("den", row(&kids, 30)),
            ("bed", row(&kids, 30)),
            ("attic", row("profile:deleted", 0)),
            ("unplugged", row(&kids, 0)),
            ("junk", "{".into()),
        ] {
            db.kv_set(&format!("{ACTIVE_PREFIX}{tv}"), &value)
                .await
                .unwrap();
        }
        drop(db);

        let brain = Running::start(dir.path()).await;
        let left = brain.state.db.kv_scan_prefix(ACTIVE_PREFIX).await.unwrap();
        assert!(left.is_empty(), "{left:?}");
        for (tv, want) in [("den", EVERYONE), ("bed", &sam), ("attic", EVERYONE)] {
            let (_socket, row) = brain.tv(tv).await;
            assert_eq!(brain.watching(tv), want, "{tv}: {row}");
        }
        brain.stop().await;
    }

    #[tokio::test]
    async fn nothing_that_took_a_pin_or_was_for_guests_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let brain = Running::start(dir.path()).await;
        let mut tvs = Vec::new();
        for id in ["den", "bed", "attic", "hall"] {
            tvs.push(brain.tv(id).await.0);
        }
        let kids = brain
            .profile(json!({"name":"Junior","is_kids":true,"max_maturity":"pg"}))
            .await;
        let tot = brain
            .profile(
                json!({"name":"Tot","is_kids":true,"max_maturity":"g","unrated_policy":"block"}),
            )
            .await;
        let sam = brain.profile(json!({"name":"Sam"})).await;
        let dad = brain.profile(json!({"name":"Dad"})).await;
        brain
            .post("profiles/pin", json!({"profile_id":dad,"new_pin":"4829"}))
            .await;
        for tv in ["den", "bed"] {
            brain.default(tv, &kids).await;
            brain.select(tv, &kids, None).await;
        }

        // Without a Guardian PIN, leaving a Kids default is free, so it is kept.
        brain.select("den", &sam, None).await;
        assert_eq!(brain.stored("den").await.as_ref(), Some(&sam));
        // Setting one means it no longer may be.
        brain
            .post(
                "profiles/pin",
                json!({"profile_id":EVERYONE,"new_pin":"8472"}),
            )
            .await;
        assert_eq!(brain.stored("den").await, None);
        assert_eq!(brain.watching("den"), sam, "tonight's choice itself stands");

        // An adult on the Kids TV, a PIN profile, and Guest night, each over a stored choice.
        brain.select("attic", &kids, None).await;
        brain.select("hall", &kids, None).await;
        assert_eq!(brain.stored("hall").await.as_ref(), Some(&kids));
        brain.select("attic", &dad, Some("4829")).await;
        brain.select("hall", GUEST, Some("8472")).await;
        // A stricter profile on the Kids TV only tightens, so a restart keeps it.
        brain.select("bed", &tot, Some("8472")).await;
        for tv in ["den", "attic", "hall"] {
            assert_eq!(brain.stored(tv).await, None, "{tv}");
        }
        brain.stop().await;

        let brain = Running::start(dir.path()).await;
        for (tv, want) in [
            ("den", kids.as_str()),
            ("bed", &tot),
            ("attic", EVERYONE),
            ("hall", EVERYONE),
        ] {
            let (_socket, row) = brain.tv(tv).await;
            assert_eq!(brain.watching(tv), want, "{tv}: {row}");
        }
        brain.stop().await;
    }

    #[tokio::test]
    async fn a_viewer_waiting_for_its_tv_is_dropped_when_it_no_longer_may_return() {
        let dir = tempfile::tempdir().unwrap();
        let mut brain = Running::start(dir.path()).await;
        let kids = brain.profile(json!({"name":"Junior","is_kids":true})).await;
        let sam = brain.profile(json!({"name":"Sam"})).await;
        let lee = brain.profile(json!({"name":"Lee"})).await;
        let max = brain.profile(json!({"name":"Max"})).await;
        let ash = brain.profile(json!({"name":"Ash"})).await;
        let was = [
            ("pin", &sam),
            ("default", &lee),
            ("deleted", &max),
            ("kept", &ash),
            ("guardian", &ash),
        ];
        let mut tvs = Vec::new();
        for (tv, id) in was {
            tvs.push(brain.tv(tv).await.0);
            if tv == "guardian" {
                brain.default(tv, &kids).await;
            }
            brain.select(tv, id, None).await;
        }
        brain.stop().await;
        brain = Running::start(dir.path()).await;
        for (tv, id) in was {
            assert_eq!(brain.stored(tv).await.as_ref(), Some(id), "{tv}");
        }

        // Each of these happens while every TV is still off, and is stored by the time it is
        // confirmed.
        let pin = |id: &str| json!({"profile_id":id,"new_pin":"4829"});
        brain.post("profiles/pin", pin(&sam)).await;
        assert_eq!(brain.stored("pin").await, None);
        brain.default("default", &kids).await;
        assert_eq!(brain.stored("default").await, None);
        let remove = json!({"profile_id":max,"confirm":true});
        brain.post("profiles/delete", remove).await;
        assert_eq!(brain.stored("deleted").await, None);
        assert_eq!(brain.stored("guardian").await.as_ref(), Some(&ash));
        brain.post("profiles/pin", pin(EVERYONE)).await;
        assert_eq!(
            brain.stored("guardian").await,
            None,
            "leaving Kids takes a PIN now"
        );
        // A new name is no reason to forget who it was.
        brain
            .post("profiles", json!({"id":ash,"name":"Ashley","pin":"4829"}))
            .await;

        for (tv, want) in [
            ("pin", EVERYONE),
            ("default", &kids),
            ("deleted", EVERYONE),
            ("guardian", &kids),
            ("kept", &ash),
        ] {
            let (socket, row) = brain.tv(tv).await;
            tvs.push(socket);
            assert_eq!(brain.watching(tv), want, "{tv}: {row}");
            if tv == "kept" {
                assert_eq!(row["audience"]["name"], "Ashley");
            }
        }
        brain.stop().await;
    }

    /// A TV that reconnects after a change is saved, but before the stored choices catch up
    /// with it, must not bring back a viewer the change refuses.
    #[tokio::test]
    async fn a_tv_that_reconnects_during_a_change_cannot_bring_back_a_refused_viewer() {
        for change in ["pin", "guardian", "policy", "viewer", "default"] {
            let (_dir, brain) = Running::bare().await;
            let sam = brain.profile(json!({"name":"Sam"})).await;
            let kids = brain
                .profile(json!({"name":"Junior","is_kids":true,"max_maturity":"pg"}))
                .await;
            let tot = brain
                .profile(json!({"name":"Tot","is_kids":true,"max_maturity":"g"}))
                .await;
            let guardian = json!({"profile_id":EVERYONE,"new_pin":"8472"});
            let remove = |id: &str| json!({"profile_id":id,"confirm":true});
            let (default, viewer, path, body) = match change {
                "pin" => (
                    EVERYONE,
                    &sam,
                    "profiles/pin",
                    json!({"profile_id":sam,"new_pin":"4829"}),
                ),
                "guardian" => (kids.as_str(), &sam, "profiles/pin", guardian),
                "policy" => {
                    brain.post("profiles/pin", guardian).await;
                    let body = json!({"id":tot,"name":"Tot","max_maturity":"r","pin":"8472"});
                    (kids.as_str(), &tot, "profiles", body)
                }
                "viewer" => (kids.as_str(), &sam, "profiles/delete", remove(&sam)),
                _ => (kids.as_str(), &sam, "profiles/delete", remove(&kids)),
            };
            brain.waiting("den", default, viewer).await;
            let was = restorable(&brain.state).await.unwrap();

            // Nothing can be stored from here on, so the request stops right after its change.
            let store = brain.state.hub.audience_store.clone().lock_owned().await;
            let request = brain.post(path, body);
            let reconnect = async {
                tokio::time::timeout(Duration::from_secs(10), async {
                    while restorable(&brain.state).await.unwrap() == was {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                })
                .await
                .expect("the change was saved");
                let (conn, rx) = brain.state.hub.connect().unwrap();
                let tv = velvet_proto::DeviceProfile::fire_tv_aftdct31("den");
                brain
                    .state
                    .register_device(tv, Some(conn), &ClientAccess::OpenLan)
                    .await
                    .unwrap();
                assert!(brain.state.hub.device_is_online("den"));
                let watching = brain.watching("den");
                drop(store);
                (rx, watching)
            };
            let (_, (_rx, watching)) = tokio::join!(request, reconnect);
            assert_ne!(&watching, viewer, "{change}");
            let want = if change == "default" {
                EVERYONE
            } else {
                default
            };
            assert_eq!(brain.watching("den"), want, "{change}");
            assert_eq!(brain.stored("den").await, None, "{change}");
            brain.served.abort();
        }
    }

    #[tokio::test]
    async fn a_refused_policy_edit_leaves_a_waiting_viewer_alone() {
        let (_dir, brain) = Running::bare().await;
        let kids = brain
            .profile(json!({"name":"Junior","is_kids":true,"max_maturity":"pg"}))
            .await;
        let tot = brain
            .profile(json!({"name":"Tot","is_kids":true,"max_maturity":"g"}))
            .await;
        let guardian = json!({"profile_id":EVERYONE,"new_pin":"8472"});
        brain.post("profiles/pin", guardian).await;
        brain.waiting("den", &kids, &tot).await;

        // Saved, this looser limit would end the wait.
        for (import, legacy_name) in [
            (true, Some("bad\nname")),
            (true, Some("Grandma")),
            (true, None),
            (false, Some("Grandma")),
        ] {
            let body = json!({"id":tot,"name":"Tot","max_maturity":"r","pin":"8472",
                "import_legacy":import,"legacy_name":legacy_name});
            let request = reqwest::Client::new()
                .post(format!("http://{}/api/v1/profiles", brain.addr))
                .json(&body);
            let (status, reply) = reply(request).await;
            assert_eq!(status, 400, "{body}: {reply}");
            assert!(!brain.state.hub.audience_unstored(), "{body}");
            assert_eq!(brain.stored("den").await.as_ref(), Some(&tot), "{body}");
        }
        let (_den, row) = brain.tv("den").await;
        assert_eq!(brain.watching("den"), tot, "{row}");
        brain.served.abort();
    }

    #[tokio::test]
    async fn removing_an_offline_tv_forgets_its_viewer_without_the_background_writer() {
        let (_dir, brain) = Running::bare().await;
        let sam = brain.profile(json!({"name":"Sam"})).await;
        brain.waiting("den", EVERYONE, &sam).await;
        assert_eq!(
            brain.state.remove_offline_device("den").await.unwrap(),
            crate::RemoveDeviceOutcome::Removed
        );
        assert_eq!(brain.stored("den").await, None);

        // A reinstalled app's new registration removes the old one.
        brain.waiting("duckie-11111111", EVERYONE, &sam).await;
        let (_tv, _) = brain.tv("duckie-22222222").await;
        assert!(brain.state.hub.device("duckie-11111111").is_none());
        brain.wait_stored("duckie-11111111", None).await;
        brain.served.abort();
    }

    #[tokio::test]
    async fn reading_a_room_past_four_am_stores_that_without_the_background_writer() {
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let (_dir, brain) = Running::bare().await;
        let sam = brain.profile(json!({"name":"Sam"})).await;
        let (_den, _) = brain.tv("den").await;
        for path in ["profiles?device_id=den", "devices", "system/status"] {
            brain.select("den", &sam, None).await;
            brain.state.hub.backdate_audience_for_tests("den", 30);
            assert_eq!(brain.stored("den").await.as_ref(), Some(&sam));
            let setup = brain.state.mint_setup_token().unwrap().token;
            let (status, body) = reply(
                reqwest::Client::new()
                    .get(format!("http://{}/api/v1/{path}", brain.addr))
                    .header(DEVICE, "den")
                    .header(SETUP, setup),
            )
            .await;
            assert_eq!(status, 200, "{path}: {body}");
            assert_eq!(brain.stored("den").await, None, "{path}");
            assert_eq!(brain.watching("den"), EVERYONE, "{path}");
        }

        // A phone's socket: the list it gets on connecting, and one it asks for.
        let connect = || async {
            tokio_tungstenite::connect_async(format!("ws://{}/ws/remote", brain.addr))
                .await
                .unwrap()
                .0
        };
        let mut phone = connect().await;
        for ask in [true, false] {
            brain.select("den", &sam, None).await;
            while let Ok(Some(_)) =
                tokio::time::timeout(Duration::from_millis(50), phone.next()).await
            {}
            brain.state.hub.backdate_audience_for_tests("den", 30);
            if ask {
                let list = json!({"type":"device_list","devices":[]}).to_string();
                // While nothing can be stored, the phone must not hear that the turn ended.
                let store = brain.state.hub.audience_store.clone().lock_owned().await;
                phone.send(Message::Text(list.into())).await.unwrap();
                let early = tokio::time::timeout(Duration::from_millis(300), phone.next()).await;
                assert!(early.is_err(), "{early:?}");
                assert_eq!(brain.stored("den").await.as_ref(), Some(&sam));
                drop(store);
                let frame = tokio::time::timeout(Duration::from_secs(5), phone.next()).await;
                assert_eq!(brain.stored("den").await, None);
                let Message::Text(text) = frame.unwrap().unwrap().unwrap() else {
                    panic!("expected the device list");
                };
                let list: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(list["type"], "device_list");
                let den = list["devices"].as_array().unwrap();
                let den = den.iter().find(|d| d["device_id"] == "den").unwrap();
                assert_ne!(den["audience"]["profile_id"], json!(sam), "{den}");
            } else {
                let mut other = connect().await;
                other.next().await.unwrap().unwrap();
                assert_eq!(brain.stored("den").await, None);
            }
        }
        brain.served.abort();
    }

    /// Any message to a TV that stopped reading can be the one that disconnects it.
    #[tokio::test]
    async fn evicting_a_slow_tv_is_stored_without_the_background_writer() {
        let (_dir, brain) = Running::bare().await;
        let sam = brain.profile(json!({"name":"Sam"})).await;
        // No socket task stands behind this TV, so only the request can store its eviction.
        let (conn, slow) = brain.state.hub.connect().unwrap();
        let tv = velvet_proto::DeviceProfile::fire_tv_aftdct31("den");
        brain
            .state
            .register_device(tv, Some(conn), &ClientAccess::OpenLan)
            .await
            .unwrap();
        brain.select("den", &sam, None).await;
        while slow.len() < crate::remote::CONNECTION_QUEUE {
            brain.state.hub.broadcast_raw("{}".into());
        }
        assert!(brain.state.hub.device_is_online("den"));
        assert_eq!(brain.stored("den").await.as_ref(), Some(&sam));
        brain
            .post("household/prefs", json!({"lights_out_mins":30}))
            .await;
        assert!(!brain.state.hub.device_is_online("den"));
        assert_eq!(brain.stored("den").await, None);
        brain.served.abort();
    }

    #[tokio::test]
    async fn sleep_and_four_am_are_stored_without_the_background_writer() {
        let (_dir, brain) = Running::bare().await;
        let sam = brain.profile(json!({"name":"Sam"})).await;

        let (tv, _) = brain.tv("den").await;
        brain.select("den", &sam, None).await;
        assert_eq!(brain.stored("den").await.as_ref(), Some(&sam));
        drop(tv);
        brain.wait_stored("den", None).await;
        assert!(!brain.state.hub.device_is_online("den"));

        let (tv, _) = brain.tv("den").await;
        brain.select("den", &sam, None).await;
        brain.state.hub.backdate_audience_for_tests("den", 30);
        expire_active(&brain.state).await;
        assert_eq!(brain.stored("den").await, None);
        assert_eq!(brain.watching("den"), EVERYONE);

        // A stopping Brain cuts its TVs off. That stores nothing.
        brain.select("den", &sam, None).await;
        brain.state.hub.begin_shutdown();
        drop(tv);
        tokio::time::timeout(Duration::from_secs(5), async {
            while brain.state.hub.device_is_online("den") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(store_active(&brain.state).await);
        assert_eq!(brain.stored("den").await.as_ref(), Some(&sam));
        brain.served.abort();
    }

    /// Documented: while the Brain runs, a play that crosses 4 AM keeps its viewer until it
    /// ends. A restart can't tell that the TV was playing, so it ends the turn.
    #[tokio::test]
    async fn a_restart_after_four_ends_a_turn_that_playback_was_holding() {
        use futures::SinkExt;
        let dir = tempfile::tempdir().unwrap();
        let brain = Running::start(dir.path()).await;
        let (mut tv, _) = brain.tv("den").await;
        let sam = brain.profile(json!({"name":"Sam"})).await;
        brain.select("den", &sam, None).await;
        let playing = json!({"type":"device_state","device_id":"den","device_name":"Den",
            "screen":"player","now_playing":{"media_id":"movie:42","title":"Film",
            "position_secs":60.0,"duration_secs":6000.0,"paused":false,"stream_badge":""}});
        tv.send(tokio_tungstenite::tungstenite::Message::Text(
            playing.to_string().into(),
        ))
        .await
        .unwrap();
        let reported = brain
            .state
            .hub
            .wait_for_device("den", Duration::from_secs(5), |d| d.now_playing.is_some());
        assert!(reported.await);

        brain.state.hub.backdate_audience_for_tests("den", 30);
        expire_active(&brain.state).await;
        assert_eq!(brain.watching("den"), sam, "playback holds the viewer");
        brain.stop().await;

        let brain = Running::start(dir.path()).await;
        assert_eq!(brain.stored("den").await, None);
        let (_tv, row) = brain.tv("den").await;
        assert_eq!(brain.watching("den"), EVERYONE, "{row}");
        brain.stop().await;
    }

    #[tokio::test]
    async fn a_new_default_or_a_deleted_profile_clears_the_stored_viewer() {
        let dir = tempfile::tempdir().unwrap();
        let brain = Running::start(dir.path()).await;
        let (_den, _) = brain.tv("den").await;
        let kids = brain.profile(json!({"name":"Junior","is_kids":true})).await;
        let sam = brain.profile(json!({"name":"Sam"})).await;

        brain.select("den", &kids, None).await;
        brain.select("den", EVERYONE, None).await;
        assert_eq!(brain.stored("den").await, None, "back on the default");
        brain.select("den", &kids, None).await;
        brain.default("den", &kids).await;
        assert_eq!(brain.stored("den").await, None, "the default caught up");
        // Everyone can itself be the exception to a named default.
        brain.select("den", EVERYONE, None).await;
        assert_eq!(brain.stored("den").await.as_deref(), Some(EVERYONE));
        brain.select("den", &sam, None).await;
        assert_eq!(brain.stored("den").await.as_ref(), Some(&sam));
        let remove = json!({"profile_id":sam,"confirm":true});
        brain.post("profiles/delete", remove).await;
        assert_ne!(brain.stored("den").await.as_ref(), Some(&sam));
        brain.stop().await;

        let brain = Running::start(dir.path()).await;
        assert_ne!(brain.watching("den"), sam);
        brain.stop().await;
    }
}
