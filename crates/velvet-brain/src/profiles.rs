//! A viewing identity belongs to the room or to the session that left it.
//! Only Brain chooses the identity. Headers from a phone identify the room
//! and guard against sending a stale action after another screen switched it.
use crate::{
    BrainState, ClientAccess,
    http::{ApiError, api_error},
};
use axum::{
    Extension, Json, Router,
    extract::{Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;
use velvet_db::{EnrolledRole, profiles::StoredProfile, viewer};
use velvet_proto::{
    Audience, PlaybackAction, PlaybackPrefs, RemoteEvent,
    profiles::{EVERYONE, GUEST, Profile, Profiles, SourceMatching},
};

const MAX_NAMED: usize = 16;
const DEVICE: &str = "x-velvet-device";
const PROFILE: &str = "x-velvet-profile";

tokio::task_local! {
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
    let id = active(state, device.as_deref());
    let path = req.uri().path();
    let bootstrap = path == "/api/v1/profiles" && req.method() == axum::http::Method::GET;
    // These routes validate their own originating session/lease, which
    // can outlive a room switch.
    let playback = path == "/api/v1/progress"
        || path == "/api/v1/playback/outcome"
        || path == "/api/v1/streams/release"
        || crate::watch::direct_subs::is_direct_route(path)
        || path.starts_with("/api/v1/watch/");
    if !bootstrap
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
    let mut response = DEVICE_ID
        .scope(device, viewer::scope(id, next.run(req)))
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
        .route("/api/v1/profiles/select", post(select))
        .route("/api/v1/profiles/default", post(set_default))
        .route("/api/v1/profiles/delete", post(delete))
        .layer(axum::extract::DefaultBodyLimit::max(8192))
}

#[derive(Default, Deserialize)]
struct Room {
    device_id: Option<String>,
}

async fn list(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    Query(room): Query<Room>,
) -> Result<Json<Profiles>, ApiError> {
    let device = validate_room(
        access.as_ref().map(|e| &e.0),
        room.device_id.or_else(current_device).as_deref(),
    )?;
    snapshot(&state, device.as_deref()).await
}

pub(crate) async fn everyone(state: &BrainState) -> anyhow::Result<StoredProfile> {
    let playback = crate::household::legacy_playback_prefs(state).await?;
    Ok(StoredProfile {
        profile: Profile::everyone(),
        playback: PlaybackPrefs::default(),
    }
    .with_playback(playback))
}

async fn all(state: &BrainState) -> Result<Vec<StoredProfile>, ApiError> {
    let mut profiles = state.db.stored_profiles().await.map_err(unavailable)?;
    if let Some(idx) = profiles.iter().position(|p| p.profile.id == EVERYONE) {
        profiles.swap(0, idx);
    } else {
        profiles.insert(0, everyone(state).await.map_err(unavailable)?);
    }
    Ok(profiles)
}

async fn snapshot(state: &BrainState, device: Option<&str>) -> Result<Json<Profiles>, ApiError> {
    let mut profiles: Vec<_> = all(state).await?.into_iter().map(|s| s.profile).collect();
    profiles.push(Profile::guest());
    let default_id = device
        .map(|d| viewer_for(&state.hub.default_audience(d)))
        .unwrap_or_else(|| EVERYONE.into());
    let room = device.and_then(|d| state.hub.device(d));
    Ok(Json(Profiles {
        parental_pin_configured: false,
        parental_pin_length: None,
        active_restricted: false,
        profiles,
        default_id,
        room_rev: room.as_ref().map(|d| d.room_rev),
        active_id: room
            .and_then(|d| d.audience)
            .map(|audience| viewer_for(&audience))
            .unwrap_or_else(|| EVERYONE.into()),
    }))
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
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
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

fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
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
    Json(edit): Json<Edit>,
) -> Result<Json<Profile>, ApiError> {
    let _guard = state.household_write.lock().await;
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
    if edit.import_legacy {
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
        state
            .db
            .import_viewer_profile(&stored, &legacy)
            .await
            .map_err(unavailable)?;
        state.watch.end_viewer_sessions(&legacy).await;
        state.seasons.forget_exact(&legacy);
        state.hub.replace_profile(&legacy, Some(&p));
    } else {
        if edit.legacy_name.is_some() {
            return Err(bad("choose a viewer to import"));
        }
        state.db.store_profile(&stored).await.map_err(unavailable)?;
    }
    state.hub.replace_profile(&p.id, Some(&p));
    state.hub.profiles_changed();
    // Keep already checked arrivals on Home across a rename or avatar edit.
    // Only the preferences used by Radar's matching policy change a judgement.
    if !creating
        && (changed || p.audio_mode != previous_mode || p.source_matching != previous_matching)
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
    device_id: String,
    profile_id: String,
    #[serde(default)]
    stop_playback: bool,
    expected_profile_id: Option<String>,
}

async fn lookup(state: &BrainState, id: &str) -> Result<Audience, ApiError> {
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
    Json(req): Json<Select>,
) -> Result<Json<Profiles>, ApiError> {
    let device = &req.device_id;
    validate_room(access.as_ref().map(|e| &e.0), Some(device))?;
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
                    target_device_id: device.clone(),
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
        let _guard = state.household_write.lock().await;
        if lookup(&state, &req.profile_id).await? != audience
            || !state.hub.switch_if_idle(device, &before, audience)
        {
            return Err(conflict());
        }
        state.prefetch.clear_screen(device);
    }
    snapshot(&state, Some(device)).await
}

async fn set_default(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    Json(req): Json<Select>,
) -> Result<Json<Profiles>, ApiError> {
    validate_room(access.as_ref().map(|e| &e.0), Some(&req.device_id))?;
    // Do not race removal or re-registration between the DB write and the hub update.
    let _update = state.device_updates.lock().await;
    let _guard = state.household_write.lock().await;
    if req.profile_id == GUEST || state.hub.device(&req.device_id).is_none() {
        return Err(bad("choose a registered TV and a permanent profile"));
    }
    let audience = lookup(&state, &req.profile_id).await?;
    state
        .db
        .set_profile_default(&req.device_id, &req.profile_id)
        .await
        .map_err(unavailable)?;
    state.hub.set_default_audience(&req.device_id, audience);
    state.hub.profiles_changed();
    snapshot(&state, Some(&req.device_id)).await
}

#[derive(Deserialize)]
struct Delete {
    profile_id: String,
    confirm: bool,
    device_id: Option<String>,
}

async fn delete(
    State(state): State<Arc<BrainState>>,
    access: Option<Extension<ClientAccess>>,
    Json(req): Json<Delete>,
) -> Result<Json<Profiles>, ApiError> {
    let room = validate_room(
        access.as_ref().map(|e| &e.0),
        req.device_id.or_else(current_device).as_deref(),
    )?;
    let _guard = state.household_write.lock().await;
    if !req.confirm || !req.profile_id.starts_with("profile:") {
        return Err(bad("confirm deletion of a named profile"));
    }
    lookup(&state, &req.profile_id).await?;
    if viewer_active(&state, &req.profile_id) {
        return Err(api_error(StatusCode::CONFLICT, "playback_active"));
    }
    state
        .db
        .delete_viewer_data(&req.profile_id, &state.identity_fingerprint())
        .await
        .map_err(unavailable)?;
    state.watch.end_viewer_sessions(&req.profile_id).await;
    state.seasons.forget_exact(&req.profile_id);
    state.radar.forget(&req.profile_id);
    state.hub.replace_profile(&req.profile_id, None);
    state.hub.profiles_changed();
    state.prefetch.clear_resolve_cache();
    snapshot(&state, room.as_deref()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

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
            Json(serde_json::from_value(json!({"name":"Sam"})).unwrap()),
        )
        .await
        .map_err(|e| e.status())
        .unwrap();
        for device in ["fire", "cast", stale] {
            let Json(snapshot) = set_default(
                State(state.clone()),
                None,
                Json(Select {
                    device_id: device.into(),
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
            Json(Delete {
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
}
