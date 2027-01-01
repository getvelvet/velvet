//! Pack file classification, source-stable playback and exact URL resolution.

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use chrono::Utc;
use futures::future::BoxFuture;
use serde::Deserialize;
use tokio::time::{Instant, timeout};
use uuid::{Uuid, Variant, Version};
use velvet_db::pins::{MAX_FILE_BYTES, MAX_PIN_FILES, PinBindMode, PinFault, PinFileReport};
use velvet_proto::pins::{
    FileIdentity, InventoryFile, NumberingScheme, PinClearRequest, PinFile, PinFileState, PinHit,
    PinInventory, PinLookupRequest, PinNextFrom, PinNextRequest, PinQuarantineReport,
    PinQuarantineRequest, PinResolveRequest, PinResolveResponse, PinScope, PinSelection, PinUnit,
    PinUpsertRequest, PinUpsertResponse, ResolvedPinUrl, UnitSpan,
};
use velvet_proto::{UnitKind, WatchCut};

use crate::http::{ApiError, api_error, coded_error, direct_lan_peer, peer_ip};
use crate::preflight::budget::Priority;
use crate::{BrainState, ClientAccess};

const MAX_PATH_BYTES: usize = 1024;

pub(crate) fn routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route("/api/v1/pins/{work_id}", get(inspect))
        .route(
            "/api/v1/pins/{work_id}/upsert",
            post(upsert).layer(DefaultBodyLimit::max(6 * 1024 * 1024)),
        )
        .route("/api/v1/pins/{work_id}/clear", post(clear))
        .route("/api/v1/pins/{work_id}/lookup", post(lookup))
        .route("/api/v1/pins/{work_id}/next", post(next))
        .route("/api/v1/pins/{work_id}/quarantine", post(quarantine))
        .route("/api/v1/pins/{work_id}/forgive", post(forgive))
        .route("/api/v1/pins/{work_id}/resolve", post(resolve))
}

fn pin_error(err: anyhow::Error) -> ApiError {
    let (status, code) = match err.downcast_ref::<PinFault>() {
        Some(PinFault::Missing) => (StatusCode::NOT_FOUND, "PIN_NOT_FOUND"),
        Some(PinFault::Conflict) => (StatusCode::CONFLICT, "PIN_CONFLICT"),
        Some(PinFault::Quarantined) => (StatusCode::CONFLICT, "PIN_QUARANTINED"),
        Some(PinFault::ProviderUnavailable) => return exact_unavailable(),
        None => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "pin storage failed"),
    };
    coded_error(status, code, err, None)
}

fn bad_request(message: &'static str) -> ApiError {
    api_error(StatusCode::BAD_REQUEST, message)
}

fn valid_work(work_id: i64) -> Result<(), ApiError> {
    (work_id > 0)
        .then_some(())
        .ok_or_else(|| bad_request("invalid work id"))
}

fn valid_unit(unit: PinUnit) -> Result<(), ApiError> {
    let valid = unit.unit > 0
        && match unit.unit_kind {
            UnitKind::Film => unit.unit == 1 && unit.season_num.is_none(),
            UnitKind::Episode => unit.season_num != Some(0),
            _ => true,
        };
    valid
        .then_some(())
        .ok_or_else(|| bad_request("invalid pin unit"))
}

// Manual mappings are explicit overrides. A learned show's coordinates
// must still describe the requested cour unit, including on archived resume.
async fn check_learned_mapping(state: &BrainState, hit: &PinHit) -> Result<(), ApiError> {
    if hit.pin.spec.numbering_scheme == NumberingScheme::CourRelative
        && hit.unit.unit_kind == UnitKind::Episode
        && hit.unit.season_num.is_none()
        && state
            .db
            .print_was_learned(hit.pin.revision.pin_id)
            .await
            .map_err(pin_error)?
        && !crate::season::learned_cour_hit_current(state, hit).await
    {
        return Err(pin_error(PinFault::Conflict.into()));
    }
    Ok(())
}

fn playback_id(raw: &str) -> Result<String, ApiError> {
    let id = Uuid::parse_str(raw).map_err(|_| bad_request("invalid pin playback id"))?;
    let canonical = id.to_string();
    if id.get_version() != Some(Version::Random)
        || id.get_variant() != Variant::RFC4122
        || !canonical.eq_ignore_ascii_case(raw)
    {
        return Err(bad_request("invalid pin playback id"));
    }
    Ok(canonical)
}

#[derive(Deserialize)]
struct PinQuery {
    #[serde(default)]
    cut: WatchCut,
}

async fn inspect(
    State(state): State<Arc<BrainState>>,
    Path(work): Path<i64>,
    Query(query): Query<PinQuery>,
) -> Result<Json<PinInventory>, ApiError> {
    valid_work(work)?;
    state
        .db
        .print_pin(work, query.cut)
        .await
        .map(Json)
        .map_err(pin_error)
}

async fn upsert(
    State(state): State<Arc<BrainState>>,
    Path(work): Path<i64>,
    Json(mut req): Json<PinUpsertRequest>,
) -> Result<Json<PinUpsertResponse>, ApiError> {
    valid_work(work)?;
    req.spec.info_hash =
        normalize_hash(&req.spec.info_hash).ok_or_else(|| bad_request("invalid torrent hash"))?;
    if !identifier(&req.spec.provider_id)
        || !optional_text(&req.spec.release_group)
        || !(1..=MAX_PIN_FILES).contains(&req.files.len())
    {
        return Err(bad_request("invalid pin metadata or inventory size"));
    }
    let (files, ignored_file_indices) = prepare_inventory(&req)?;
    let local_uid = crate::local::local_uid(&req.spec.info_hash);
    if (req.spec.provider_id == "local") != local_uid.is_some() {
        return Err(bad_request(
            "print pin provider and source identity disagree",
        ));
    }
    if let Some(uid) = local_uid {
        let source = state
            .local_source(None, Some(uid))
            .await
            .map_err(pin_error)?
            .ok_or_else(exact_unavailable)?;
        if source.file.work_id != Some(work)
            || !matches!(files.as_slice(), [file] if file.file_idx == 0
                && file.byte_length == source.file.revision.size_bytes as u64)
        {
            return Err(bad_request(
                "local print inventory does not match this work",
            ));
        }
    }
    let inventory = state
        .db
        .install_print_pin(work, req.expected, req.spec, files)
        .await
        .map_err(pin_error)?;
    Ok(Json(PinUpsertResponse {
        inventory,
        ignored_file_indices,
    }))
}

async fn clear(
    State(state): State<Arc<BrainState>>,
    Path(work): Path<i64>,
    Json(req): Json<PinClearRequest>,
) -> Result<StatusCode, ApiError> {
    valid_work(work)?;
    state
        .db
        .clear_print_pin(work, req.cut, req.expected)
        .await
        .map_err(pin_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn lookup(
    State(state): State<Arc<BrainState>>,
    Path(work): Path<i64>,
    Json(req): Json<PinLookupRequest>,
) -> Result<Json<PinHit>, ApiError> {
    valid_work(work)?;
    valid_unit(req.unit)?;
    let hit = state
        .db
        .lookup_print_pin(work, req.cut, req.unit)
        .await
        .map_err(pin_error)?;
    check_learned_mapping(&state, &hit).await?;
    Ok(Json(hit))
}

async fn next(
    State(state): State<Arc<BrainState>>,
    Path(work): Path<i64>,
    Json(mut req): Json<PinNextRequest>,
) -> Result<Json<PinHit>, ApiError> {
    valid_work(work)?;
    match &mut req.from {
        PinNextFrom::Target { target } => valid_unit(*target)?,
        PinNextFrom::Unit { current } => valid_unit(*current)?,
        PinNextFrom::Binding { pin_playback_id } => {
            *pin_playback_id = playback_id(pin_playback_id)?;
        }
    }
    let hit = state
        .db
        .next_print_pin(work, req.cut, req.from)
        .await
        .map_err(pin_error)?;
    check_learned_mapping(&state, &hit).await?;
    Ok(Json(hit))
}

async fn quarantine(
    State(state): State<Arc<BrainState>>,
    Path(work): Path<i64>,
    Json(req): Json<PinQuarantineRequest>,
) -> Result<StatusCode, ApiError> {
    valid_work(work)?;
    let normalized;
    let report = match &req.report {
        PinQuarantineReport::Binding { pin_playback_id } => {
            normalized = playback_id(pin_playback_id)?;
            PinFileReport::Binding(&normalized)
        }
        PinQuarantineReport::Active {
            cut,
            expected,
            file_idx,
        } => PinFileReport::Active {
            cut: *cut,
            expected: *expected,
            file_idx: *file_idx,
        },
    };
    state
        .db
        .quarantine_print_file(work, report, req.reason)
        .await
        .map_err(pin_error)?;
    defect_changed(&state, work).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn forgive(
    State(state): State<Arc<BrainState>>,
    Path(work): Path<i64>,
    Json(identity): Json<FileIdentity>,
) -> Result<StatusCode, ApiError> {
    valid_work(work)?;
    let identity = normalize_identity(identity)?;
    state
        .db
        .forgive_print_file(work, &identity)
        .await
        .map_err(pin_error)?;
    defect_changed(&state, work).await;
    Ok(StatusCode::NO_CONTENT)
}

// Defects survive switching prints and are shared by every viewer. A monitor
// may use the native ID, a legacy title or a confirmed external alias.
async fn defect_changed(state: &BrainState, work: i64) {
    state.seasons.forget_report(work);
    let Ok(aliases) = state.db.get_aliases_for_work(work).await else {
        // The write already committed. Don't leave stale ready claims live
        // if the narrower alias lookup failed.
        state.refresh_radar(None).await;
        return;
    };
    state
        .refresh_radar_inventory(&defect_media_ids(work, aliases))
        .await;
}

fn defect_media_ids(work: i64, aliases: Vec<velvet_proto::EntityAlias>) -> Vec<String> {
    let mut ids = vec![format!("work:{work}")];
    for a in aliases
        .into_iter()
        .filter(|a| a.state == velvet_proto::AliasState::Confirmed)
    {
        let id = a.external_id;
        if a.namespace == "imdb" {
            ids.push(id.clone());
        }
        match (a.namespace.as_str(), a.entity_kind.as_str()) {
            ("legacy", _) => ids.push(id),
            ("tmdb" | "imdb", "movie") => ids.push(format!("movie:{id}")),
            ("tmdb" | "imdb", "tv") => {
                ids.extend(["series", "anime", "tv", "show"].map(|kind| format!("{kind}:{id}")));
            }
            ("anilist", "anime") => ids.push(format!("al:{id}")),
            _ => {}
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

#[derive(Deserialize)]
struct ResolveQuery {
    #[serde(default)]
    stage_for_play: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Confirmation {
    pub stage_id: String,
    pub work_id: i64,
    pub target: PinUnit,
    pub selection: PinSelection,
}

pub(crate) fn conflict() -> ApiError {
    api_error(StatusCode::CONFLICT, "staged pin is no longer eligible")
}

#[derive(PartialEq, Eq)]
pub(crate) struct StageCaller {
    generation: u64,
    owner: Option<String>,
    viewer: Option<String>,
    peer: IpAddr,
    origin: crate::debrid_play::RouteOrigin,
}

impl StageCaller {
    pub fn new(
        state: &BrainState,
        principal: &crate::playhead::Principal,
        lan: bool,
        peer: Option<IpAddr>,
        claimed: Option<&str>,
    ) -> Option<Self> {
        let tv = if principal.enrolled() {
            principal.tv.as_deref()
        } else {
            claimed
        };
        Some(Self {
            generation: state.plugins.provider_generation(),
            owner: principal.enrolled().then(|| principal.id.clone()),
            viewer: crate::playhead::tv_viewer(state, tv),
            peer: peer?,
            origin: crate::debrid_play::RouteOrigin::from_peer(lan, peer),
        })
    }
}

const STAGE_LIMIT: usize = 64;
const STAGE_TTL: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct PlayStages {
    entries: std::sync::Mutex<std::collections::VecDeque<Stage>>,
    #[cfg(test)]
    resolver: Option<Arc<dyn ExactResolver + Send>>,
}

pub(crate) struct Stage {
    id: String,
    caller: StageCaller,
    hit: PinHit,
    primary: ResolvedPinUrl,
    primary_relay: Option<velvet_plugins::AddonRelay>,
    deadline: Instant,
    lease: Option<Uuid>,
    relay_leases: Vec<Uuid>,
    routes: crate::debrid_play::DebridRoutes,
    addon_media: Arc<crate::addon_media::AddonMedia>,
    timer: tokio::task::AbortHandle,
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.timer.abort();
        if let Some(id) = self.lease {
            self.routes.release(id);
        }
        for id in &self.relay_leases {
            self.addon_media.end(*id);
        }
    }
}

impl PlayStages {
    fn insert(
        state: &Arc<BrainState>,
        caller: StageCaller,
        response: &mut PinResolveResponse,
        primary_relay: Option<velvet_plugins::AddonRelay>,
        debrid_lease: Option<Uuid>,
        relay_leases: Vec<Uuid>,
    ) {
        let hit = &response.pin_hit;
        let Some(primary) = response.primary.as_ref() else {
            return;
        };
        // The WIT link expiry is optional. A reported deadline may shorten
        // the local reuse window, but its absence must never extend it.
        let remaining = primary.expires_at.map_or(STAGE_TTL, |expiry| {
            (expiry - Utc::now()).to_std().unwrap_or_default()
        });
        if remaining.is_zero()
            || primary.provider_id == "local"
            || primary.provider_id != hit.pin.spec.provider_id
            || hit.unit.unit_kind != UnitKind::Episode
            || hit.unit.season_num.is_some()
            || u16::try_from(hit.unit.unit).is_err()
        {
            return;
        }
        // Use monotonic time for the age limit and also enforce the provider's wall clock.
        let deadline = Instant::now() + remaining.min(STAGE_TTL);
        let id = Uuid::new_v4().to_string();
        let weak = Arc::downgrade(state);
        let key = id.clone();
        let mut entries = state.play_stages.entries.lock().unwrap();
        entries.retain(|s| s.caller != caller);
        if entries.len() >= STAGE_LIMIT {
            entries.pop_front();
        }
        let timer = tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(state) = weak.upgrade() {
                state
                    .play_stages
                    .entries
                    .lock()
                    .unwrap()
                    .retain(|s| s.id != key);
            }
        });
        entries.push_back(Stage {
            id: id.clone(),
            caller,
            hit: hit.clone(),
            primary: primary.clone(),
            primary_relay,
            deadline,
            lease: debrid_lease,
            relay_leases,
            routes: state.preflight.debrid_routes.clone(),
            addon_media: state.addon_media.clone(),
            timer: timer.abort_handle(),
        });
        response.stage_id = Some(id);
    }

    pub fn cancel(&self, lease: Uuid, owner: Option<&str>) {
        self.entries.lock().unwrap().retain(|s| {
            (s.lease != Some(lease) && !s.relay_leases.contains(&lease))
                || s.caller.owner.as_deref() != owner
        });
    }

    // Remove under one lock before any await. A failed or cancelled commit cannot be replayed.
    pub fn take(&self, id: &str, caller: &StageCaller) -> Result<Stage, ApiError> {
        let mut entries = self.entries.lock().unwrap();
        let index = entries
            .iter()
            .position(|s| s.id == id && &s.caller == caller)
            .ok_or_else(conflict)?;
        entries
            .remove(index)
            .filter(Stage::fresh)
            .ok_or_else(conflict)
    }
}

impl Stage {
    fn fresh(&self) -> bool {
        Instant::now() < self.deadline && self.primary.expires_at.is_none_or(|at| at > Utc::now())
    }

    fn current(&self, state: &BrainState) -> bool {
        self.fresh() && self.caller.generation == state.plugins.provider_generation()
    }

    pub async fn commit(
        self,
        state: &BrainState,
        confirm: &Confirmation,
        media: &str,
        candidate: &velvet_proto::StreamCandidate,
    ) -> Result<
        (
            PinHit,
            velvet_plugins::ResolvedPlayback,
            Option<crate::debrid_play::Reservation>,
        ),
        ApiError,
    > {
        let hit = &self.hit;
        let spec = &hit.pin.spec;
        if !self.current(state)
            || hit.pin.work_id != confirm.work_id
            || hit.unit != confirm.target
            || hit.selection() != confirm.selection
            || candidate.score <= 0
            || !candidate.cached
            || candidate.veto != 0
            || candidate.direct_url.is_some()
            || candidate.debrid_provider.as_ref() != Some(&spec.provider_id)
            || candidate.file_idx != hit.file.torrent_index()
            || candidate.size_bytes != hit.file.byte_length
            || candidate
                .filename
                .as_deref()
                .and_then(normalize_path)
                .as_ref()
                != Some(&hit.file.file_path)
            || candidate
                .info_hash
                .as_deref()
                .and_then(normalize_hash)
                .as_ref()
                != Some(&spec.info_hash)
            || !(media.starts_with("work:") || media.starts_with("al:"))
            || state.resolve_native_work_id(media).await != Some(confirm.work_id)
        {
            return Err(conflict());
        }
        let reservation = self
            .lease
            .map(|_| self.routes.reserve(&spec.provider_id, self.caller.origin))
            .transpose()
            .map_err(|_| conflict())?;
        // A fresh, server-chosen binding forces the DB to check the active revision
        // instead of resuming a previous selection after a replacement.
        let binding = Uuid::new_v4().to_string();
        if !self.current(state) {
            return Err(conflict());
        }
        let bound = state
            .db
            .bind_print_pin(
                confirm.work_id,
                spec.cut,
                hit.unit,
                hit.pin.revision,
                &binding,
                PinBindMode::Selection(&confirm.selection),
            )
            .await
            .map_err(|_| conflict())?;
        if !self.current(state) || bound.pin.spec.provider_id != spec.provider_id {
            return Err(conflict());
        }
        check_learned_mapping(state, &bound).await?;
        state
            .db
            .finish_print_pin_play(confirm.work_id, &binding)
            .await
            .map_err(|_| conflict())?;
        if !self.current(state) {
            return Err(conflict());
        }
        let target = if let Some(relay) = self.primary_relay.clone() {
            if !state.plugins.relay_is_live(&relay) {
                return Err(conflict());
            }
            velvet_plugins::PlaybackTarget::Relayed(relay)
        } else {
            velvet_plugins::PlaybackTarget::Direct {
                url: self.primary.direct_url.clone(),
                headers: self.primary.headers.clone(),
            }
        };
        let playback = velvet_plugins::ResolvedPlayback {
            target,
            filename: Some(hit.file.file_path.clone()),
            size_bytes: Some(hit.file.byte_length),
            selected: None,
            expires_at_epoch: self.primary.expires_at.map(|at| at.timestamp() as u64),
            account_scoped: true,
        };
        Ok((bound, playback, reservation))
    }
}

async fn resolve(
    State(state): State<Arc<BrainState>>,
    Path(work): Path<i64>,
    access: Option<Extension<ClientAccess>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Query(query): Query<ResolveQuery>,
    Json(req): Json<PinResolveRequest>,
) -> axum::response::Response {
    let lan = direct_lan_peer(&state, connect.as_ref(), &headers);
    let peer = peer_ip(connect.as_ref()).filter(|_| !crate::http::forwarded(&headers));
    let principal = crate::playhead::principal(
        &state,
        access.as_ref().map(|Extension(a)| a),
        &headers,
        peer,
    );
    let owner = principal.enrolled().then_some(principal.id.as_str());
    let base = crate::http::local_media_origin(&state, &headers);
    let stage = query.stage_for_play && matches!(req, PinResolveRequest::CreditsWindow { .. });
    let caller = stage
        .then(|| StageCaller::new(&state, &principal, lan, peer, None))
        .flatten();
    let response =
        match resolve_pin(&state, work, req, lan, peer, owner, &principal.id, &base).await {
            Ok(mut resolved) => {
                if let Some(caller) = caller
                    && caller.generation == state.plugins.provider_generation()
                {
                    PlayStages::insert(
                        &state,
                        caller,
                        &mut resolved.response,
                        resolved.primary_relay.take(),
                        resolved.debrid_lease,
                        std::mem::take(&mut resolved.relay_leases),
                    );
                }
                // A staging client cannot consume a link without a handle.
                if stage && resolved.response.stage_id.is_none() {
                    if let Some(lease) = resolved.debrid_lease {
                        state.preflight.debrid_routes.release(lease);
                    }
                    for lease in resolved.relay_leases {
                        state.addon_media.end(lease);
                    }
                    resolved.response.lease_id = None;
                }
                Json(resolved.response).into_response()
            }
            Err(error) => error.into_response(),
        };
    ([(header::CACHE_CONTROL, "private, no-store")], response).into_response()
}

#[derive(Debug)]
struct ResolvedPinOutcome {
    response: PinResolveResponse,
    primary_relay: Option<velvet_plugins::AddonRelay>,
    debrid_lease: Option<Uuid>,
    relay_leases: Vec<Uuid>,
}

#[allow(clippy::too_many_arguments)]
async fn resolve_pin(
    state: &BrainState,
    work: i64,
    req: PinResolveRequest,
    lan: bool,
    peer: Option<IpAddr>,
    owner: Option<&str>,
    principal_id: &str,
    local_origin: &str,
) -> Result<ResolvedPinOutcome, ApiError> {
    #[cfg(test)]
    let resolver = state
        .play_stages
        .resolver
        .as_deref()
        .map(|r| r as &dyn ExactResolver);
    #[cfg(not(test))]
    let resolver = None;
    resolve_pin_with(
        state,
        work,
        req,
        lan,
        peer,
        owner,
        principal_id,
        local_origin,
        resolver,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn resolve_pin_with(
    state: &BrainState,
    work: i64,
    req: PinResolveRequest,
    lan: bool,
    peer: Option<IpAddr>,
    owner: Option<&str>,
    principal_id: &str,
    local_origin: &str,
    custom_resolver: Option<&dyn ExactResolver>,
) -> Result<ResolvedPinOutcome, ApiError> {
    valid_work(work)?;
    let (hit, binding, confirm) = match req {
        PinResolveRequest::CreditsWindow { cut, target } => {
            valid_unit(target)?;
            (
                state
                    .db
                    .lookup_print_pin(work, cut, target)
                    .await
                    .map_err(pin_error)?,
                None,
                false,
            )
        }
        PinResolveRequest::Start {
            cut,
            target,
            expected,
            pin_playback_id,
            mut confirm_pre_resolved,
        } => {
            valid_unit(target)?;
            let id = playback_id(&pin_playback_id)?;
            if let Some(selection) = &mut confirm_pre_resolved {
                selection.identity = normalize_identity(selection.identity.clone())?;
            }
            let mut providers = state.plugins.debrid_provider_ids();
            providers.retain(|provider| state.plugins.supports_exact_resolve(provider));
            if state.has_local_libraries() {
                providers.push("local".into());
            }
            let hit = state
                .db
                .bind_print_pin(
                    work,
                    cut,
                    target,
                    expected,
                    &id,
                    confirm_pre_resolved
                        .as_ref()
                        .map_or(PinBindMode::Providers(&providers), PinBindMode::Selection),
                )
                .await
                .map_err(pin_error)?;
            (hit, Some(id), confirm_pre_resolved.is_some())
        }
        PinResolveRequest::Resume { pin_playback_id } => {
            let id = playback_id(&pin_playback_id)?;
            (
                state
                    .db
                    .print_pin_binding(work, &id)
                    .await
                    .map_err(pin_error)?,
                Some(id),
                false,
            )
        }
    };
    check_learned_mapping(state, &hit).await?;
    let credits_window = binding.is_none();
    let provider = &hit.pin.spec.provider_id;
    let origin = crate::debrid_play::RouteOrigin::from_peer(lan, peer);
    let reservation = if !confirm
        && provider != "local"
        && state.config.debrid_ip_policy(provider) == crate::config::DebridIpPolicy::SingleIp
    {
        Some(
            state
                .preflight
                .debrid_routes
                .reserve(provider, origin)
                .map_err(upstream_error)?,
        )
    } else {
        None
    };
    let (primary, fallback_url, mut created_guards) = if provider == "local" {
        let uid = crate::local::local_uid(&hit.pin.spec.info_hash).ok_or_else(exact_unavailable)?;
        let local = state
            .local_source(None, Some(uid))
            .await
            .map_err(pin_error)?
            .filter(|source| {
                source.file.work_id == Some(work)
                    && hit.file.file_idx == 0
                    && source.file.revision.size_bytes as u64 == hit.file.byte_length
            })
            .ok_or_else(exact_unavailable)?;
        local
            .check()
            .await
            .map_err(|status| api_error(status, "local print revision unavailable"))?;
        let primary = (!confirm).then(|| {
            PinMedia::Direct(ResolvedPinUrl {
                direct_url: format!("{local_origin}{}", local.media_path(&state.local.tickets)),
                provider_id: "local".into(),
                headers: Vec::new(),
                expires_at: Some(Utc::now() + crate::local::stream::TICKET_TTL),
            })
        });
        (primary, None, Vec::new())
    } else if confirm {
        (None, None, Vec::new())
    } else if let Some(resolver) = custom_resolver {
        let (main, fallback, guards) = hedged_exact(&hit, credits_window, resolver, None).await?;
        (Some(main), fallback, guards)
    } else {
        if !state.plugins.supports_exact_resolve(provider)
            || credits_window
                && !matches!(provider.as_str(), "premiumize" | "realdebrid" | "torbox")
        {
            return Err(exact_unavailable());
        }
        let adapter = PluginExact {
            state,
            credits_window,
        };
        let (main, fallback, guards) = hedged_exact(&hit, credits_window, &adapter, None).await?;
        (Some(main), fallback, guards)
    };
    // The crosswalk can change while an exact resolve is in flight.
    check_learned_mapping(state, &hit).await?;
    if let Some(id) = binding {
        state
            .db
            .finish_print_pin_play(work, &id)
            .await
            .map_err(pin_error)?;
    } else {
        let current = state
            .db
            .lookup_print_pin(work, hit.pin.spec.cut, hit.unit)
            .await
            .map_err(pin_error)?;
        if current.selection() != hit.selection() {
            return Err(pin_error(PinFault::Conflict.into()));
        }
    }
    for guard in created_guards.drain(..) {
        guard.keep();
    }
    let media_id = format!("work:{}", hit.pin.work_id);
    let is_episode = hit.unit.unit_kind == UnitKind::Episode;
    let debrid_lease = reservation.map(|reservation| {
        reservation.commit_owned(
            &crate::debrid_play::Viewer {
                peer,
                media_id: Some(&media_id),
                season: is_episode.then_some(1),
                episode: is_episode
                    .then(|| u16::try_from(hit.unit.unit).ok())
                    .flatten(),
            },
            None,
            credits_window,
            owner,
        )
    });
    let mut relay_leases = Vec::new();
    let mut primary_relay = None;
    let by = crate::addon_media::PlayBy {
        owner,
        device: principal_id,
    };
    let deadline = tokio::time::Instant::now() + crate::addon_media::PLAY_DEADLINE;
    let primary = match primary {
        Some(PinMedia::Direct(url)) => Some(url),
        Some(PinMedia::Relayed {
            relay,
            provider_id,
            expires_at,
        }) => {
            let Some(hold) = state.plugins.hold_relay(&relay) else {
                if let Some(id) = debrid_lease {
                    state.preflight.debrid_routes.release(id);
                }
                return Err(upstream_error("resolved stream expired before delivery"));
            };
            let play = match state
                .addon_media
                .play_with_lease(&state.plugins, &relay, hold, by, debrid_lease, deadline)
                .await
            {
                Ok(play) => play,
                Err(_) => {
                    if let Some(id) = debrid_lease {
                        state.preflight.debrid_routes.release(id);
                    }
                    return Err(upstream_error("could not start relayed stream"));
                }
            };
            relay_leases.push(play.lease_id);
            primary_relay = Some(relay);
            Some(ResolvedPinUrl {
                direct_url: format!("{local_origin}{}", play.path),
                provider_id,
                headers: Vec::new(),
                expires_at,
            })
        }
        None => None,
    };
    let fallback_url = match fallback_url {
        Some(PinMedia::Direct(url)) => Some(url),
        Some(PinMedia::Relayed {
            relay,
            provider_id,
            expires_at,
        }) => {
            if let Some(hold) = state.plugins.hold_relay(&relay)
                && let Ok(play) = state
                    .addon_media
                    .play(&state.plugins, &relay, hold, by, deadline)
                    .await
            {
                relay_leases.push(play.lease_id);
                Some(ResolvedPinUrl {
                    direct_url: format!("{local_origin}{}", play.path),
                    provider_id,
                    headers: Vec::new(),
                    expires_at,
                })
            } else {
                None
            }
        }
        None => None,
    };
    let lease_id = debrid_lease
        .or_else(|| relay_leases.first().copied())
        .map(|id| id.to_string());
    Ok(ResolvedPinOutcome {
        response: PinResolveResponse {
            stage_id: None,
            pin_hit: hit,
            resolved_at: Utc::now(),
            primary,
            fallback_url,
            lease_id,
        },
        primary_relay,
        debrid_lease,
        relay_leases,
    })
}

fn identifier(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn optional_text(value: &Option<String>) -> bool {
    value
        .as_ref()
        .is_none_or(|text| (1..=128).contains(&text.len()) && !text.chars().any(char::is_control))
}

fn normalize_identity(identity: FileIdentity) -> Result<FileIdentity, ApiError> {
    let info_hash =
        normalize_hash(&identity.info_hash).ok_or_else(|| bad_request("invalid torrent hash"))?;
    let file_path = normalize_path(&identity.file_path)
        .ok_or_else(|| bad_request("invalid torrent file path"))?;
    if !(1..=MAX_FILE_BYTES).contains(&identity.byte_length) {
        return Err(bad_request("invalid torrent file length"));
    }
    Ok(FileIdentity {
        info_hash,
        file_path,
        byte_length: identity.byte_length,
    })
}

pub(crate) fn normalize_hash(hash: &str) -> Option<String> {
    let hash = hash.trim();
    if let Some(uid) = crate::local::local_uid(hash) {
        return Some(uid.into());
    }
    if hash.len() == 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Some(hash.to_ascii_lowercase());
    }
    if hash.len() != 32 {
        return None;
    }
    let mut out = Vec::with_capacity(20);
    let (mut buffer, mut bits) = (0u16, 0);
    for byte in hash.bytes().map(|byte| byte.to_ascii_lowercase()) {
        let digit = match byte {
            b'a'..=b'z' => byte - b'a',
            b'2'..=b'7' => byte - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | u16::from(digit);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(hex::encode(out))
}

pub(crate) fn normalize_path(raw: &str) -> Option<String> {
    if raw.len() > MAX_PATH_BYTES || raw.chars().any(char::is_control) {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    let parts = normalized
        .split('/')
        .skip_while(|part| matches!(*part, "" | "."));
    let mut canonical = String::with_capacity(normalized.len());
    for part in parts {
        if matches!(part, "" | "." | "..") {
            return None;
        }
        if !canonical.is_empty() {
            canonical.push('/');
        }
        canonical.push_str(part);
    }
    (!canonical.is_empty()).then_some(canonical)
}

fn prepare_inventory(request: &PinUpsertRequest) -> Result<(Vec<PinFile>, Vec<u32>), ApiError> {
    let mut seen_indices = HashSet::new();
    let mut seen_paths = HashSet::new();
    let mut files = Vec::new();
    let mut ignored = Vec::new();
    let mut inferred_episodes = Vec::new();
    let mut source_seasons = HashSet::new();
    let mut absolute_evidence = Vec::new();
    for file in &request.files {
        let path = normalize_path(&file.file_path)
            .ok_or_else(|| bad_request("invalid torrent file path"))?;
        if !seen_indices.insert(file.file_idx)
            || !seen_paths.insert(path.clone())
            || !optional_text(&file.provider_file_id)
        {
            return Err(bad_request(
                "duplicate file identity or invalid provider file id",
            ));
        }
        if file.span.is_some() {
            if !is_video(&path) || is_disc_internal(&path) {
                return Err(bad_request(
                    "explicit pin span requires a standalone video file",
                ));
            }
        } else if request.spec.scope == PinScope::Franchise || is_noise(&path) {
            ignored.push(file.file_idx);
            continue;
        }
        if !(1..=MAX_FILE_BYTES).contains(&file.byte_length) {
            return Err(bad_request("invalid torrent file length"));
        }
        let placement = file.span.map_or_else(
            || infer_placement(&path, request.spec.numbering_scheme, request.season_num),
            |span| Some(Placement::Direct(span, 1.0)),
        );
        let candidate = match placement {
            Some(Placement::Direct(span, confidence)) => Some((span, confidence)),
            Some(Placement::LaterAbsolute { relative, offset }) => {
                source_seasons.extend(relative.season_num);
                absolute_evidence.push(AbsoluteEvidence {
                    file: files.len(),
                    relative,
                    offset,
                });
                None
            }
            None => None,
        };
        let classified = classify(file, path, candidate)?;
        if request.spec.numbering_scheme != NumberingScheme::SeasonEp
            && file.span.is_none()
            && let Some(span) = classified
                .span
                .filter(|span| span.unit_kind == UnitKind::Episode)
        {
            inferred_episodes.push(files.len());
            source_seasons.extend(span.season_num);
        }
        files.push(classified);
    }
    if files.is_empty() {
        return Err(bad_request("inventory has no selected video files"));
    }
    for idx in inferred_episodes {
        let file = &mut files[idx];
        // Counted work coordinates omit the provider season. Multiple
        // inferred provider seasons need a curator's explicit mapping.
        file.span.as_mut().unwrap().season_num = None;
        if source_seasons.len() > 1 {
            file.state = PinFileState::Quarantined;
            file.confidence = 0.0;
        }
    }
    if source_seasons.len() == 1
        && let Some(offset) = corroborated_absolute_offset(&absolute_evidence)
    {
        for evidence in absolute_evidence {
            let file = &mut files[evidence.file];
            file.span = Some(translate_absolute(evidence.relative, offset));
            file.state = PinFileState::Verified;
            file.confidence = 1.0;
        }
    }
    ignored.sort_unstable();
    Ok((files, ignored))
}

fn classify(
    file: &InventoryFile,
    path: String,
    placement: Option<(UnitSpan, f64)>,
) -> Result<PinFile, ApiError> {
    let (span, confidence, state) = match placement {
        Some((span, confidence)) => (Some(span), confidence, PinFileState::Verified),
        None => (None, 0.0, PinFileState::Quarantined),
    };
    if let Some(span) = span {
        valid_unit(PinUnit {
            unit_kind: span.unit_kind,
            season_num: span.season_num,
            unit: span.unit_start,
        })?;
        if span.unit_end < span.unit_start
            || span.unit_end - span.unit_start > 99
            || span.unit_kind == UnitKind::Film && span.unit_end != 1
        {
            return Err(bad_request("invalid pin file span"));
        }
    }
    Ok(PinFile {
        path_only: false,
        file_idx: file.file_idx,
        file_path: path,
        byte_length: file.byte_length,
        provider_file_id: file.provider_file_id.clone(),
        span,
        confidence,
        state,
    })
}

enum Placement {
    Direct(UnitSpan, f64),
    LaterAbsolute {
        relative: UnitSpan,
        offset: Option<u32>,
    },
}

fn translate_absolute(relative: UnitSpan, offset: u32) -> UnitSpan {
    UnitSpan {
        season_num: None,
        unit_start: relative.unit_start + offset,
        unit_end: relative.unit_end + offset,
        ..relative
    }
}

struct AbsoluteEvidence {
    file: usize,
    relative: UnitSpan,
    offset: Option<u32>,
}

fn corroborated_absolute_offset(evidence: &[AbsoluteEvidence]) -> Option<u32> {
    let offset = evidence.first()?.offset?;
    if evidence.iter().any(|item| item.offset != Some(offset)) {
        return None;
    }
    // At least two independent files must agree. A second encoding of the
    // same episode, or one file containing a merged span, cannot confirm it.
    let earliest_end = evidence.iter().map(|item| item.relative.unit_end).min()?;
    let latest_start = evidence.iter().map(|item| item.relative.unit_start).max()?;
    (earliest_end < latest_start).then_some(offset)
}

fn is_video(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "mkv" | "mp4" | "avi" | "m4v" | "mov" | "webm" | "ts" | "m2ts" | "mpg" | "mpeg"
        )
    })
}

fn strip_tags(mut stem: &str) -> &str {
    stem = stem.trim();
    while let Some(suffix) = stem
        .strip_prefix('[')
        .and_then(|text| text.split_once(']'))
        .map(|(_, suffix)| suffix)
    {
        stem = suffix.trim_start();
    }
    stem
}

fn extra_tag(token: &str) -> bool {
    ["ncop", "nced", "op", "ed", "pv", "cm"]
        .into_iter()
        .any(|prefix| {
            let Some(tail) = token.strip_prefix(prefix) else {
                return false;
            };
            let (digits, revision) = tail.split_once('v').unwrap_or((tail, ""));
            digits.len() <= 2
                && digits.bytes().all(|c| c.is_ascii_digit())
                && (revision.len() < tail.len()
                    && !revision.is_empty()
                    && revision.bytes().all(|c| c.is_ascii_digit())
                    || tail == digits)
        })
}

fn is_disc_internal(path: &str) -> bool {
    path.rsplit_once('/').is_some_and(|(dirs, _)| {
        dirs.split('/')
            .any(|dir| dir.trim().eq_ignore_ascii_case("bdmv"))
    })
}

pub(crate) fn is_noise(path: &str) -> bool {
    if !is_video(path) || is_disc_internal(path) {
        return true;
    }
    let path = path.to_ascii_lowercase();
    let (directories, file) = path.rsplit_once('/').unwrap_or(("", &path));
    if directories.split('/').any(|dir| {
        matches!(
            dir.trim(),
            "extras"
                | "extra"
                | "bonus"
                | "sp"
                | "samples"
                | "sample"
                | "featurettes"
                | "creditless"
        )
    }) {
        return true;
    }
    let raw_stem = file.rsplit_once('.').unwrap().0;
    let stem = strip_tags(raw_stem);
    let technical = |name: &str| {
        [
            "1080p", "2160p", "720p", "x264", "x265", "h264", "h265", "bluray",
        ]
        .into_iter()
        .any(|tag| name.split(['.', ' ', '_', '-']).any(|part| part == tag))
            || name.split(['.', ' ', '_']).any(|part| part == "web-dl")
    };
    if stem
        .strip_suffix("-sample")
        .is_some_and(|prefix| !prefix.ends_with(' '))
        || stem.strip_suffix(".sample").is_some_and(technical)
        || stem.starts_with("sample-")
    {
        return true;
    }
    let extras = |token: &str| {
        extra_tag(token)
            || matches!(
                token,
                "menu" | "preview" | "creditless" | "sample" | "trailer" | "featurette"
            )
    };
    let first = stem
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .next()
        .unwrap_or_default();
    let opening_extra = extras(first)
        && (extra_tag(first)
            || stem[first.len()..]
                .trim_matches(|ch: char| !ch.is_ascii_alphanumeric())
                .chars()
                .next()
                .is_none_or(|ch| ch.is_ascii_digit()));
    let bare_short_tag = matches!(first, "op" | "ed" | "pv" | "cm");
    if opening_extra && !bare_short_tag {
        return true;
    }
    if infer_placement(&path, NumberingScheme::CourRelative, None).is_some() {
        return false;
    }
    raw_stem
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(extras)
}

fn number(text: &str) -> Option<(u32, &str)> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=5).contains(&digits) {
        return None;
    }
    Some((text[..digits].parse().ok()?, &text[digits..]))
}

fn boundary(ch: char) -> bool {
    !ch.is_alphanumeric()
}

fn range(text: &str) -> Option<(u32, u32)> {
    range_with_tail(text).map(|(episodes, _)| episodes)
}

fn range_with_tail(text: &str) -> Option<((u32, u32), &str)> {
    let (start, mut rest) = number(text)?;
    let mut end = start;
    while let Some(tail) = rest.strip_prefix('e') {
        let (unit, tail) = number(tail)?;
        if unit != end + 1 {
            return None;
        }
        end = unit;
        rest = tail;
    }
    if let Some(tail) = rest.strip_prefix('-') {
        let tail = tail.strip_prefix('e').unwrap_or(tail);
        if let Some((range_end, suffix)) = number(tail)
            && let Some(suffix) = revision_suffix(suffix)
            && suffix.chars().next().is_none_or(boundary)
        {
            if range_end <= end && end != start {
                return None;
            }
            end = range_end;
            rest = suffix;
        }
    }
    rest = revision_suffix(rest)?;
    if start == 0
        || end < start
        || end - start > 99
        || has_fraction(rest)
        || rest.chars().next().is_some_and(|ch| !boundary(ch))
    {
        return None;
    }
    Some(((start, end), rest))
}

fn revision_suffix(tail: &str) -> Option<&str> {
    match tail.strip_prefix('v') {
        Some(revision) => Some(number(revision)?.1),
        None => Some(tail),
    }
}

fn has_fraction(tail: &str) -> bool {
    let Some(fraction) = tail.strip_prefix('.') else {
        return false;
    };
    let Some((_, suffix)) = number(fraction) else {
        return false;
    };
    let digits = fraction.len() - suffix.len();
    let has_channel_component = suffix.strip_prefix('.').is_some_and(|channels| {
        number(channels).is_some_and(|(_, tail)| {
            channels.len() - tail.len() == 1 && tail.chars().next().is_none_or(boundary)
        })
    });
    digits == 1
        && suffix
            .chars()
            .next()
            .is_none_or(|ch| ch == 'v' || boundary(ch))
        && !has_channel_component
}

// Keep explicit labels inside release tags. Bare numbers, resolutions and
// checksum-like strings (including E1234567 and S1E23456) aren't labels.
fn labeled_tag(tag: &str) -> bool {
    let tag = tag.trim();
    if tag.len() == 8
        && (tag.bytes().all(|b| b.is_ascii_hexdigit())
            || tag.strip_prefix('s').is_some_and(|tail| {
                tail.split_once('e').is_some_and(|(s, e)| {
                    s.len() == 1 && s.bytes().chain(e.bytes()).all(|b| b.is_ascii_digit())
                })
            }))
    {
        return false;
    }
    let episode = |tail: &str| {
        number(tail).is_some_and(|(_, rest)| {
            rest.chars()
                .next()
                .is_none_or(|ch| boundary(ch) || matches!(ch, 'e' | 'v'))
        })
    };
    season_episode_tokens(tag).any(|(_, tail)| episode(tail))
        || token_offsets(tag, 'e').any(episode)
        || anchored_tokens(tag)
            .any(|tail| number(tail).is_some_and(|(n, _)| !(1900..=2099).contains(&n)))
}

fn episode_stem(raw: &str, indexed: bool) -> Option<String> {
    let mut stem = String::with_capacity(raw.len());
    let mut closers = Vec::new();
    let mut tag_start = 0;
    let mut plain_start = 0;
    let mut in_title = false;
    // Only an unbracketed season label starts an indexed title. Mask
    // subsequent dash separators in plain text before flattening tags, so
    // "Day 1 - 12-00 A.M." is a title but "[Part - 03]" remains evidence.
    let mut push_plain = |stem: &mut String, plain: &str| {
        let mut rest = plain;
        if indexed
            && !in_title
            && let Some(after) = season_episode_tokens(plain)
                .filter_map(|(_, tail)| range_with_tail(tail).map(|(_, rest)| rest))
                .max_by_key(|rest| rest.len())
        {
            stem.push_str(&plain[..plain.len() - after.len()]);
            rest = after;
            in_title = true;
        }
        if in_title {
            stem.push_str(&rest.replace(" - ", "   "));
        } else {
            stem.push_str(rest);
        }
    };
    for (i, ch) in raw.char_indices() {
        match ch {
            '[' | '(' => {
                if closers.is_empty() {
                    push_plain(&mut stem, &raw[plain_start..i]);
                    stem.push(' ');
                    tag_start = i + 1;
                }
                closers.push(if ch == '[' { ']' } else { ')' });
            }
            ']' | ')' if !closers.is_empty() => {
                if closers.pop() != Some(ch) {
                    return None;
                }
                if closers.is_empty() {
                    plain_start = i + 1;
                    if labeled_tag(&raw[tag_start..i]) {
                        stem.push_str(&raw[tag_start..i]);
                        stem.push(' ');
                    }
                }
            }
            _ => {}
        }
    }
    if !closers.is_empty() {
        return None;
    }
    push_plain(&mut stem, &raw[plain_start..]);
    Some(stem)
}

fn looks_like_numeric_metadata(tail: &str) -> bool {
    let Some((_, suffix)) = number(tail) else {
        return false;
    };
    suffix.starts_with(|ch: char| ch.is_ascii_alphabetic() && !matches!(ch, 'e' | 'v'))
}

fn anchored_range(text: &str) -> Option<(u32, u32)> {
    let (first, rest) = number(text)?;
    if (1900..=2099).contains(&first)
        && rest
            .strip_prefix('.')
            .and_then(number)
            .is_some_and(|(month, tail)| {
                (1..=12).contains(&month)
                    && tail
                        .strip_prefix('.')
                        .and_then(number)
                        .is_some_and(|(day, _)| (1..=31).contains(&day))
            })
    {
        return None;
    }
    range(text)
}

fn anchored_tokens(stem: &str) -> impl Iterator<Item = &str> {
    stem.match_indices(" - ")
        .map(|(idx, sep)| &stem[idx + sep.len()..])
        .filter(|tail| {
            tail.starts_with(|ch: char| ch.is_ascii_digit()) && !looks_like_numeric_metadata(tail)
        })
}

fn absolute_season_offset(after_label: &str, season: u16, (start, end): (u32, u32)) -> Option<u32> {
    // The field next to the S/E label is the only place an absolute
    // coordinate can be inferred. A numeric title can occupy later fields.
    let mut fields = after_label.split(" - ");
    let absolute = if fields.next().is_some_and(|prefix| prefix.trim().is_empty()) {
        fields.next().and_then(absolute_field)
    } else {
        None
    };
    let Some((first, last)) = absolute else {
        return (season == 1).then_some(0);
    };
    if fields
        .filter_map(absolute_field)
        .any(|span| span != (first, last))
    {
        return None;
    }
    let same_width = last - first == end - start;
    let consistent = if season == 1 {
        first == start
    } else {
        first >= start + u32::from(season - 1)
    };
    (same_width && consistent).then(|| first - start)
}

fn absolute_field(field: &str) -> Option<(u32, u32)> {
    let ((start, end), rest) = range_with_tail(field.trim())?;
    // Release years and year ranges can fill a whole field too.
    (rest.is_empty() && !(1900..=2099).contains(&start)).then_some((start, end))
}

fn token_offsets(stem: &str, prefix: char) -> impl Iterator<Item = &str> {
    stem.char_indices()
        .filter(move |&(i, ch)| ch == prefix && stem[..i].chars().next_back().is_none_or(boundary))
        .map(|(i, _)| &stem[i + 1..])
}

fn only_one<T: Copy + PartialEq>(
    mut candidates: impl Iterator<Item = Option<T>>,
) -> Result<Option<T>, ()> {
    let Some(first) = candidates.next() else {
        return Ok(None);
    };
    let first = first.ok_or(())?;
    candidates
        .all(|candidate| candidate == Some(first))
        .then_some(Some(first))
        .ok_or(())
}

/// The index can supply coordinates when a file has no episode label. A
/// failed parse of explicit labels must never get that same fallback.
pub(crate) enum IndexedEpisode {
    Unnumbered,
    Labeled(UnitSpan),
    Invalid,
}

pub(crate) fn indexed_episode(name: &str) -> IndexedEpisode {
    if let Some((span, _)) = checked_episode_span(name, true) {
        return IndexedEpisode::Labeled(span);
    }
    let stem = name
        .rsplit_once('.')
        .map_or(name, |(s, _)| s)
        .to_ascii_lowercase();
    let stem = episode_stem(&stem, false).unwrap_or(stem);
    if season_episode_tokens(&stem).next().is_some()
        || token_offsets(&stem, 'e').any(|s| s.starts_with(|ch: char| ch.is_ascii_digit()))
        || anchored_tokens(&stem).next().is_some()
    {
        IndexedEpisode::Invalid
    } else {
        IndexedEpisode::Unnumbered
    }
}

/// Share token recognition with the index fallback, including the 1x02
/// spelling. Two independent labels are not the endpoints of a range.
fn season_episode_tokens(stem: &str) -> impl Iterator<Item = (u32, &str)> {
    let season_episodes = token_offsets(stem, 's').filter_map(|tail| {
        let (season, tail) = number(tail)?;
        Some((season, tail.strip_prefix('e')?))
    });
    let x_episodes = stem.char_indices().filter_map(|(index, ch)| {
        if !ch.is_ascii_digit()
            || stem[..index]
                .chars()
                .next_back()
                .is_some_and(|ch| !boundary(ch))
        {
            return None;
        }
        let (season, tail) = number(&stem[index..])?;
        let episodes = tail.strip_prefix('x')?;
        (season <= 99 && episodes.starts_with(|ch: char| ch.is_ascii_digit()))
            .then_some((season, episodes))
    });
    season_episodes.chain(x_episodes)
}

/// Preserve explicit season labels for the planner. It applies the
/// canonical crosswalk before admitting any episode to a learned pin.
pub(crate) fn episode_span(path: &str) -> Option<(UnitSpan, f64)> {
    checked_episode_span(path, false)
}

fn checked_episode_span(path: &str, indexed: bool) -> Option<(UnitSpan, f64)> {
    let Placement::Direct(span, confidence) =
        infer_placement(path, NumberingScheme::CourRelative, None)?
    else {
        return None;
    };
    if confidence < 0.9 {
        return None;
    }
    // Explicit season labels normally win over secondary title fields in
    // the manual curator. For automatic learning an independent E-number
    // or absolute field must not point at different bytes.
    let name = path
        .rsplit('/')
        .next()?
        .rsplit_once('.')?
        .0
        .to_ascii_lowercase();
    let stem = episode_stem(&name, indexed)?;
    let range = (span.unit_start, span.unit_end);
    let disagrees = token_offsets(&stem, 'e')
        .filter(|s| s.starts_with(|ch: char| ch.is_ascii_digit()))
        .any(|s| {
            // In S01E01-E03 the second E is a range endpoint, while
            // an independent [E04] is still contradictory evidence.
            let endpoint =
                span.unit_start != span.unit_end && stem[..stem.len() - s.len()].ends_with("-e");
            let expected = if endpoint {
                (span.unit_end, span.unit_end)
            } else {
                range
            };
            range_with_tail(s).is_none_or(|(other, _)| other != expected)
        })
        || anchored_tokens(&stem).any(|s| anchored_range(s) != Some(range));
    if disagrees {
        return None;
    }
    Some((span, confidence))
}

fn infer_placement(
    path: &str,
    scheme: NumberingScheme,
    season_hint: Option<u16>,
) -> Option<Placement> {
    let lower = path.to_ascii_lowercase();
    let (dirs, file) = lower.rsplit_once('/').unwrap_or(("", &lower));
    let stem = episode_stem(file.rsplit_once('.')?.0, false)?;
    let stem = stem.trim();
    let folder = only_one(dirs.split('/').filter_map(|part| {
        let rest = part
            .strip_prefix("season ")
            .or_else(|| part.strip_prefix('s'))?;
        let (season, tail) = number(rest)?;
        tail.is_empty().then_some(u16::try_from(season).ok())
    }))
    .ok()?;
    let mut explicit: Option<(u16, (u32, u32), &str)> = None;
    for (season, tail) in season_episode_tokens(stem) {
        let season = u16::try_from(season).ok()?;
        let (episodes, after_label) = range_with_tail(tail)?;
        if let Some((seen_season, seen_episodes, _)) = explicit
            && (seen_season, seen_episodes) != (season, episodes)
        {
            return None;
        }
        // Both spelling variants are valid. Use the first label in the
        // filename when equivalent labels appear more than once.
        if explicit.is_none_or(|(_, _, seen_tail)| after_label.len() > seen_tail.len()) {
            explicit = Some((season, episodes, after_label));
        }
    }
    if let Some((season, episodes, after_label)) = explicit {
        if folder.is_some_and(|folder| folder != season)
            || scheme == NumberingScheme::Absolute
                && season != 0
                && season_hint.is_some_and(|hint| hint != season)
        {
            return None;
        }
        let unit_kind = if season == 0 {
            UnitKind::Special
        } else {
            UnitKind::Episode
        };
        let relative = UnitSpan {
            unit_kind,
            season_num: Some(season),
            unit_start: episodes.0,
            unit_end: episodes.1,
        };
        if scheme == NumberingScheme::Absolute && season != 0 {
            let offset = absolute_season_offset(after_label, season, episodes);
            if season > 1 {
                return Some(Placement::LaterAbsolute { relative, offset });
            }
            offset?;
        }
        return Some(Placement::Direct(relative, 1.0));
    }
    let tagged = token_offsets(stem, 'e')
        .filter(|tail| tail.starts_with(|ch: char| ch.is_ascii_digit()))
        .map(range);
    let anchored = anchored_tokens(stem).map(anchored_range);
    let high = only_one(tagged.chain(anchored)).ok()?;
    let ((start, end), confidence) = match high {
        Some(span) => (span, 0.9),
        None => {
            let bare = stem
                .split_once([' ', '[', '('])
                .map_or(stem, |(head, _)| head);
            if !bare
                .bytes()
                .all(|byte| byte.is_ascii_digit() || b"-v".contains(&byte))
            {
                return None;
            }
            if bare.len() == 4
                && bare
                    .parse::<u32>()
                    .is_ok_and(|year| (1900..=2099).contains(&year))
            {
                return None;
            }
            (range(bare)?, 0.75)
        }
    };
    let inline_season = if scheme == NumberingScheme::Absolute {
        only_one(token_offsets(stem, 's').filter_map(|tail| {
            let (season, suffix) = number(tail.strip_prefix("eason ").unwrap_or(tail))?;
            suffix
                .trim_start()
                .starts_with("- ")
                .then_some(u16::try_from(season).ok())
        }))
        .ok()?
    } else {
        None
    };
    let context = only_one(
        [folder, season_hint, inline_season]
            .into_iter()
            .flatten()
            .map(Some),
    )
    .ok()?;
    let season_num = match scheme {
        NumberingScheme::SeasonEp => Some(context?),
        NumberingScheme::CourRelative | NumberingScheme::Absolute => context,
    };
    let unit_kind = if season_num == Some(0) {
        UnitKind::Special
    } else {
        UnitKind::Episode
    };
    let relative = UnitSpan {
        unit_kind,
        season_num,
        unit_start: start,
        unit_end: end,
    };
    if scheme == NumberingScheme::Absolute && context.is_some_and(|season| season > 1) {
        return Some(Placement::LaterAbsolute {
            relative,
            offset: None,
        });
    }
    Some(Placement::Direct(relative, confidence))
}

enum PinMedia {
    Direct(ResolvedPinUrl),
    Relayed {
        relay: velvet_plugins::AddonRelay,
        provider_id: String,
        expires_at: Option<chrono::DateTime<Utc>>,
    },
}

impl PinMedia {
    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Direct(a), Self::Direct(b)) => a.direct_url == b.direct_url,
            (Self::Relayed { relay: a, .. }, Self::Relayed { relay: b, .. }) => a.id() == b.id(),
            _ => false,
        }
    }
}

struct VerifiedUrl {
    identity: FileIdentity,
    media: PinMedia,
    cleanup: Option<velvet_plugins::CreatedTorrentGuard>,
}

trait ExactResolver: Sync {
    fn mutates_account(&self) -> bool;
    fn resolve<'a>(&'a self, hit: &'a PinHit) -> BoxFuture<'a, Result<VerifiedUrl, ApiError>>;
}

async fn check_resolved(
    resolver: &dyn ExactResolver,
    hit: &PinHit,
) -> Result<(PinMedia, Option<velvet_plugins::CreatedTorrentGuard>), ApiError> {
    let verified = resolver.resolve(hit).await?;
    if verified.identity != hit.identity() {
        return Err(upstream_error("provider did not verify the selected file"));
    }
    let invalid = match &verified.media {
        PinMedia::Direct(url) => {
            !allowed_link(&url.direct_url)
                || url.expires_at.is_some_and(|expires| expires <= Utc::now())
        }
        PinMedia::Relayed { expires_at, .. } => {
            expires_at.is_some_and(|expires| expires <= Utc::now())
        }
    };
    if invalid {
        return Err(upstream_error(
            "provider returned an ineligible or expired URL",
        ));
    }
    Ok((verified.media, verified.cleanup))
}

type HedgedPinUrls = (
    PinMedia,
    Option<PinMedia>,
    Vec<velvet_plugins::CreatedTorrentGuard>,
);

async fn hedged_exact(
    hit: &PinHit,
    credits_window: bool,
    primary: &dyn ExactResolver,
    secondary: Option<&dyn ExactResolver>,
) -> Result<HedgedPinUrls, ApiError> {
    if credits_window && primary.mutates_account() {
        return Err(exact_unavailable());
    }
    let Some(secondary) =
        secondary.filter(|resolver| !resolver.mutates_account() && !primary.mutates_account())
    else {
        return check_resolved(primary, hit)
            .await
            .map(|(url, cleanup)| (url, None, cleanup.into_iter().collect()));
    };
    let mut first = std::pin::pin!(check_resolved(primary, hit));
    if let Ok(outcome) = timeout(Duration::from_millis(120), &mut first).await {
        return match outcome {
            Ok((url, cleanup)) => Ok((url, None, cleanup.into_iter().collect())),
            Err(_) => check_resolved(secondary, hit)
                .await
                .map(|(url, cleanup)| (url, None, cleanup.into_iter().collect())),
        };
    }
    let mut second = std::pin::pin!(check_resolved(secondary, hit));
    let (winner, remaining) = tokio::select! {
        biased;
        result = &mut first => (result, &mut second),
        result = &mut second => (result, &mut first),
    };
    match winner {
        Ok((url, cleanup)) => {
            let mut guards: Vec<_> = cleanup.into_iter().collect();
            let fallback = timeout(Duration::from_millis(35), remaining)
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|(other, other_cleanup)| {
                    if !other.same_target(&url) {
                        guards.extend(other_cleanup);
                        Some(other)
                    } else {
                        None
                    }
                });
            Ok((url, fallback, guards))
        }
        Err(_) => remaining
            .await
            .map(|(url, cleanup)| (url, None, cleanup.into_iter().collect())),
    }
}

pub(crate) fn upstream_error(message: &'static str) -> ApiError {
    coded_error(StatusCode::BAD_GATEWAY, "PIN_PROVIDER_ERROR", message, None)
}

fn exact_unavailable() -> ApiError {
    coded_error(
        StatusCode::NOT_IMPLEMENTED,
        "PIN_EXACT_PROVIDER_UNAVAILABLE",
        "pin provider has no eligible exact-file resolver",
        None,
    )
}

struct PluginExact<'a> {
    state: &'a BrainState,
    credits_window: bool,
}

impl ExactResolver for PluginExact<'_> {
    fn mutates_account(&self) -> bool {
        !self.credits_window
    }

    fn resolve<'a>(&'a self, hit: &'a PinHit) -> BoxFuture<'a, Result<VerifiedUrl, ApiError>> {
        Box::pin(async move {
            let identity = hit.identity();
            let provider = hit.pin.spec.provider_id.as_str();
            let mode = if self.credits_window {
                ExactMode::Credits
            } else {
                ExactMode::Resume
            };
            let (file, cleanup) = exact_playback(self.state, hit, mode).await?;
            let expires_at = file
                .expires_at_epoch
                .and_then(|epoch| i64::try_from(epoch).ok())
                .and_then(|epoch| chrono::DateTime::from_timestamp(epoch, 0));
            let media = match file.target {
                velvet_plugins::PlaybackTarget::Direct { url, headers } => {
                    PinMedia::Direct(ResolvedPinUrl {
                        direct_url: url,
                        provider_id: provider.to_owned(),
                        headers,
                        expires_at,
                    })
                }
                velvet_plugins::PlaybackTarget::Relayed(relay) => PinMedia::Relayed {
                    relay,
                    provider_id: provider.to_owned(),
                    expires_at,
                },
            };
            Ok(VerifiedUrl {
                identity,
                media,
                cleanup,
            })
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExactMode {
    Credits,
    Resume,
    Season,
}

/// All pin entry points use the same provider-specific exact selectors,
/// metering and compatibility retries. None may guess an episode or file.
pub(crate) async fn exact_playback(
    state: &BrainState,
    hit: &PinHit,
    mode: ExactMode,
) -> Result<
    (
        velvet_plugins::ResolvedPlayback,
        Option<velvet_plugins::CreatedTorrentGuard>,
    ),
    ApiError,
> {
    let identity = hit.identity();
    let provider = hit.pin.spec.provider_id.as_str();
    let budget = &state.preflight.budget;
    let plugins = &state.plugins;
    let started = Utc::now();
    let credits_window = mode == ExactMode::Credits;
    // A season play rechecks its own inventory before reaching here.
    // The provider must still return an exact path and byte count,
    // including when the inventory came from the saved pin.
    let inspect = provider == "torbox" && mode != ExactMode::Season;
    let priority = if credits_window {
        Priority::Background
    } else {
        Priority::Interactive
    };
    let acquire_permit = |cost: f64| async move {
        let check_cooldown = || {
            if let Some(wait) = budget.cooldown(provider) {
                return Err(crate::http::provider_error(
                    state,
                    provider,
                    &velvet_plugins::DebridFailure::RateLimited {
                        retry_after: Some(Duration::from_secs(
                            wait.as_millis().div_ceil(1000) as u64
                        )),
                    },
                    Default::default(),
                ));
            }
            Ok(())
        };
        check_cooldown()?;
        let permit = budget
            .acquire(
                &[provider],
                priority,
                cost,
                Instant::now() + Duration::from_millis(500),
            )
            .await;
        if let Err(err) = check_cooldown() {
            if let Ok(p) = permit {
                p.settle(0.);
            }
            return Err(err);
        }
        permit.map_err(|_| {
            coded_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PIN_PROVIDER_BUSY",
                "provider resolution budget unavailable",
                None,
            )
        })
    };
    let generation = plugins.provider_generation();
    let provider_changed = || {
        coded_error(
            StatusCode::CONFLICT,
            "PROVIDER_CHANGED",
            "Provider settings changed. Try again.",
            None,
        )
    };
    if provider == "realdebrid" {
        let _ = state
            .refresh_realdebrid_token_if_needed(crate::setup::RealDebridRefreshTrigger::OnDemand)
            .await;
        if plugins.provider_generation() != generation {
            return Err(provider_changed());
        }
    }
    let mut rd_token_before = (provider == "realdebrid")
        .then(|| state.realdebrid_oauth_access_token())
        .flatten();
    let mut permit = Some(
        acquire_permit(f64::from(plugins.resolve_allowance(provider)) + f64::from(inspect)).await?,
    );
    if provider == "realdebrid" && plugins.provider_generation() != generation {
        if let Some(p) = permit.take() {
            p.settle(0.);
        }
        return Err(provider_changed());
    }
    let mut spent = 0.0;
    if inspect {
        let (inventory, meter) = plugins.inspect_debrid(provider, &identity.info_hash).await;
        spent += f64::from(meter.requests);
        let typed = match &inventory {
            Err(velvet_plugins::DebridFailure::RateLimited { retry_after }) => Some(*retry_after),
            _ => None,
        };
        if meter.rate_limited || typed.is_some() {
            budget.penalize(
                provider,
                meter
                    .retry_after
                    .or(typed.flatten())
                    .unwrap_or(Duration::from_secs(30)),
            );
        }
        if meter.monthly_limit {
            if let Some(p) = permit.take() {
                p.settle(spent);
            }
            return Err(crate::http::torbox_monthly_limit());
        }
        if let Err(err) = &inventory
            && (meter.rate_limited
                || typed.is_some()
                || matches!(err, velvet_plugins::DebridFailure::AuthFailed))
        {
            if let Some(p) = permit.take() {
                p.settle(spent);
            }
            return Err(crate::http::provider_error(state, provider, err, meter));
        }
        let verified = inventory.ok().is_some_and(|inventory| {
            let mut files = inventory
                .files
                .iter()
                .filter(|file| file.file_path == identity.file_path);
            inventory.complete
                && files
                    .next()
                    .is_some_and(|file| file.byte_length == identity.byte_length)
                && files.next().is_none()
        });
        if !verified {
            if let Some(p) = permit.take() {
                p.settle(spent);
            }
            return Err(upstream_error(
                "TorBox inventory did not verify the selected file",
            ));
        }
    }
    let file_path = normalize_path(&identity.file_path)
        .ok_or_else(|| upstream_error("stored pin has an invalid file path"))?;
    let pm_id = hit
        .file
        .provider_file_id
        .clone()
        .or_else(|| Some(identity.file_path.clone()));
    let selector = velvet_plugins::FileSelector::Exact {
        file_idx: hit.file.torrent_index().filter(|_| {
            provider == "realdebrid"
                || (mode == ExactMode::Season && !matches!(provider, "torbox" | "premiumize"))
        }),
        provider_file_id: match provider {
            "premiumize" => pm_id.clone(),
            "realdebrid" => hit.file.provider_file_id.clone(),
            _ if mode == ExactMode::Season => hit.file.provider_file_id.clone(),
            _ => None,
        },
        file_path: Some(file_path.clone()),
        byte_length: Some(identity.byte_length),
    };
    let hash = identity.info_hash.as_str();
    let resolve_exact = async |selector: &velvet_plugins::FileSelector| {
        if credits_window {
            plugins
                .resolve_existing_debrid_on(provider, hash, selector)
                .await
        } else {
            plugins.resolve_debrid_on(provider, hash, selector).await
        }
    };
    let record_attempt = |outcome: &velvet_plugins::DebridResolveOutcome,
                          spent: &mut f64,
                          monthly_limit: &mut bool,
                          rate_limited: &mut bool| {
        *spent += f64::from(outcome.meter.requests);
        if outcome.meter.rate_limited
            || matches!(
                outcome.result,
                Err(velvet_plugins::DebridFailure::RateLimited { .. })
            )
        {
            *rate_limited = true;
            budget.penalize(
                provider,
                outcome
                    .meter
                    .retry_after
                    .or(match &outcome.result {
                        Err(velvet_plugins::DebridFailure::RateLimited { retry_after }) => {
                            *retry_after
                        }
                        _ => None,
                    })
                    .unwrap_or(Duration::from_secs(30)),
            );
        }
        if outcome.meter.monthly_limit {
            *monthly_limit = true;
        }
    };
    let mut monthly_limit = false;
    let mut rate_limited = false;
    let mut outcome = resolve_exact(&selector).await;
    record_attempt(&outcome, &mut spent, &mut monthly_limit, &mut rate_limited);
    let mut try_rd_auth_retry = async |active_selector: &velvet_plugins::FileSelector,
                                       outcome: &mut velvet_plugins::DebridResolveOutcome,
                                       permit: &mut Option<
        crate::preflight::budget::BudgetPermit,
    >,
                                       spent: &mut f64,
                                       monthly_limit: &mut bool,
                                       rate_limited: &mut bool|
           -> Result<(), ApiError> {
        if *monthly_limit || *rate_limited {
            return Ok(());
        }
        if !crate::setup::is_realdebrid_auth_failure(
            provider,
            outcome.result.as_ref().err(),
            &outcome.meter,
        ) {
            return Ok(());
        }
        let Some(failed_token) = rd_token_before.take() else {
            return Ok(());
        };
        if outcome.generation != generation || plugins.provider_generation() != generation {
            if let Some(p) = permit.take() {
                p.settle(*spent);
            }
            return Err(provider_changed());
        }
        if let Some(p) = permit.take() {
            p.settle(*spent);
        }
        *spent = 0.0;
        let rotated = state
            .refresh_realdebrid_token_if_needed(crate::setup::RealDebridRefreshTrigger::Forced(
                &failed_token,
            ))
            .await;
        if plugins.provider_generation() != generation {
            return Err(provider_changed());
        }
        if let Some(new_token) = rotated
            && new_token != failed_token
        {
            *permit = Some(acquire_permit(f64::from(plugins.resolve_allowance(provider))).await?);
            if plugins.provider_generation() != generation {
                if let Some(p) = permit.take() {
                    p.settle(0.);
                }
                return Err(provider_changed());
            }
            *outcome = resolve_exact(active_selector).await;
            record_attempt(outcome, spent, monthly_limit, rate_limited);
            if outcome.generation != generation || plugins.provider_generation() != generation {
                if let Some(p) = permit.take() {
                    p.settle(*spent);
                }
                return Err(provider_changed());
            }
        }
        Ok(())
    };
    try_rd_auth_retry(
        &selector,
        &mut outcome,
        &mut permit,
        &mut spent,
        &mut monthly_limit,
        &mut rate_limited,
    )
    .await?;
    if !monthly_limit
        && !rate_limited
        && provider == "premiumize"
        && matches!(
            outcome.result,
            Err(velvet_plugins::DebridFailure::NoMatchingFile)
        )
        && pm_id.as_deref().is_some_and(|id| !id.starts_with('/'))
    {
        // Older Premiumize v2 components (6218e93) compare provider_file_id
        // against the raw path, which may include a leading slash.
        // Settle the spent permit and acquire a fresh one so retries never
        // exceed their prepaid budget or bypass a provider cooldown.
        if let Some(p) = permit.take() {
            p.settle(spent);
        }
        spent = 0.0;
        permit = Some(acquire_permit(f64::from(plugins.resolve_allowance(provider))).await?);
        let with_slash = velvet_plugins::FileSelector::Exact {
            file_idx: None,
            provider_file_id: Some(format!("/{file_path}")),
            file_path: Some(file_path.clone()),
            byte_length: Some(identity.byte_length),
        };
        outcome = resolve_exact(&with_slash).await;
        record_attempt(&outcome, &mut spent, &mut monthly_limit, &mut rate_limited);
    }
    if !monthly_limit
        && !rate_limited
        && !hit.file.path_only
        && provider == "realdebrid"
        && matches!(
            outcome.result,
            Err(velvet_plugins::DebridFailure::Unsupported)
        )
        && outcome.meter.requests == 0
    {
        // RD v2 components without stable torrent ordering refuse the
        // index before making any request. The other fields still
        // identify the exact file on those components.
        let velvet_plugins::FileSelector::Exact {
            provider_file_id,
            file_path,
            byte_length,
            ..
        } = selector
        else {
            unreachable!();
        };
        let by_path = velvet_plugins::FileSelector::Exact {
            file_idx: None,
            provider_file_id: provider_file_id.clone(),
            file_path: file_path.clone(),
            byte_length,
        };
        if plugins.provider_generation() != generation {
            if let Some(p) = permit.take() {
                p.settle(spent);
            }
            return Err(provider_changed());
        }
        outcome = resolve_exact(&by_path).await;
        record_attempt(&outcome, &mut spent, &mut monthly_limit, &mut rate_limited);
        try_rd_auth_retry(
            &by_path,
            &mut outcome,
            &mut permit,
            &mut spent,
            &mut monthly_limit,
            &mut rate_limited,
        )
        .await?;
        let rd_legacy_miss = matches!(
            outcome.result,
            Err(velvet_plugins::DebridFailure::NoMatchingFile)
        ) || (credits_window && outcome.meter.mutation_blocked);
        if !monthly_limit
            && !rate_limited
            && rd_legacy_miss
            && provider_file_id.is_none()
            && let Some(one_based) = hit.file.file_idx.checked_add(1)
        {
            // Older RD v2 components (6218e93) require provider_file_id even when
            // file_path + byte_length are supplied (and in credits_window mode the
            // blocked addMagnet fallback sets `mutation_blocked`); settle and
            // re-acquire so the retry stays within budget and respects cooldowns.
            if let Some(p) = permit.take() {
                p.settle(spent);
            }
            spent = 0.0;
            if plugins.provider_generation() != generation {
                return Err(provider_changed());
            }
            permit = Some(acquire_permit(f64::from(plugins.resolve_allowance(provider))).await?);
            if plugins.provider_generation() != generation {
                if let Some(p) = permit.take() {
                    p.settle(0.);
                }
                return Err(provider_changed());
            }
            let with_rd_id = velvet_plugins::FileSelector::Exact {
                file_idx: None,
                provider_file_id: Some(one_based.to_string()),
                file_path,
                byte_length,
            };
            outcome = resolve_exact(&with_rd_id).await;
            record_attempt(&outcome, &mut spent, &mut monthly_limit, &mut rate_limited);
            try_rd_auth_retry(
                &with_rd_id,
                &mut outcome,
                &mut permit,
                &mut spent,
                &mut monthly_limit,
                &mut rate_limited,
            )
            .await?;
        }
    }
    if provider == "realdebrid"
        && (outcome.generation != generation || plugins.provider_generation() != generation)
    {
        if let Some(p) = permit.take() {
            p.settle(spent);
        }
        return Err(provider_changed());
    }
    if let Some(p) = permit.take() {
        p.settle(spent);
    }
    if monthly_limit {
        return Err(crate::http::torbox_monthly_limit());
    }
    let cleanup = outcome.take_cleanup();
    if mode == ExactMode::Season
        || matches!(
            outcome.result,
            Err(velvet_plugins::DebridFailure::NotCached)
        )
    {
        crate::http::note_debrid_availability(state, provider, hash, started, &outcome).await;
    }
    let file = outcome.result.map_err(|err| {
        use velvet_plugins::DebridFailure;
        if mode == ExactMode::Season
            && matches!(
                err,
                DebridFailure::NoMatchingFile | DebridFailure::SelectionMismatch
            )
        {
            coded_error(
                StatusCode::CONFLICT,
                "PIN_CONFLICT",
                "This print has changed. Choose a source again.",
                None,
            )
        } else {
            let failure = crate::http::provider_error(state, provider, &err, outcome.meter);
            tracing::warn!(
                provider = crate::provider_health::public_id(provider),
                operation = "resolve_exact",
                status = failure.status().as_u16(),
                cause = crate::provider_health::failure_reason(outcome.meter, Some(&err)),
                "bound source failed"
            );
            failure
        }
    })?;
    Ok((file, cleanup))
}

fn allowed_link(raw: &str) -> bool {
    if raw.len() > 8192 || raw.chars().any(char::is_control) {
        return false;
    }
    url::Url::parse(raw).ok().is_some_and(|url| {
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && match url.host() {
                Some(url::Host::Domain(name)) => {
                    let name = name.trim_end_matches('.');
                    name.contains('.') && !velvet_proto::net::is_local_hostname(name)
                }
                Some(url::Host::Ipv4(ip)) => velvet_proto::net::is_public_ip(ip.into()),
                Some(url::Host::Ipv6(ip)) => velvet_proto::net::is_public_ip(ip.into()),
                None => false,
            }
    })
}

#[cfg(test)]
#[path = "../../../testdata/plugin_components.rs"]
mod plugin_components;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use velvet_proto::{EntityKind, WorkDomain, WorkRecord};

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
    const BINDING: &str = "6f4b5f7a-d88d-417b-8b74-78d81b65b5b5";

    #[tokio::test]
    async fn only_superseded_learned_units_are_blocked_including_archived_resume() {
        use velvet_proto::{AliasSpan, EntityAlias, WorkStatus};
        let (_dir, state) = crate::season::radar::tests::brain().await;
        state.plugins.set_builtin_scrapers(false);
        let mut cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
        cour.status = Some(WorkStatus::Finished);
        cour.episode_count = Some(3);
        let work = state.db.create_work(&cour).await.unwrap();
        let remap = async |start| {
            let mut link = EntityAlias::new("tmdb", "tv", "4321", work);
            link.provenance = crate::anime_crosswalk::CROSSWALK_PROVENANCE.into();
            link.span = Some(AliasSpan {
                season: Some(1),
                ep_start: Some(start),
                ep_end: Some(start + 2),
                work_ep_start: Some(1),
            });
            state
                .db
                .reconcile_anime_crosswalk(4321, &[link])
                .await
                .unwrap();
        };
        remap(13).await;
        let cut = WatchCut::Default;
        let spec = velvet_proto::pins::PinSpec {
            cut,
            scope: Default::default(),
            provider_id: "premiumize".into(),
            info_hash: HASH.into(),
            release_group: None,
            curation_tier: Default::default(),
            numbering_scheme: NumberingScheme::CourRelative,
        };
        let files = [(1, "Story.E01.mkv"), (2, "Story.S01E14.mkv")].map(|(unit, path)| PinFile {
            file_idx: unit,
            path_only: false,
            file_path: path.into(),
            byte_length: u64::from(unit) * 100,
            provider_file_id: None,
            confidence: 1.0,
            state: PinFileState::Verified,
            span: Some(UnitSpan {
                unit_kind: UnitKind::Episode,
                season_num: None,
                unit_start: unit,
                unit_end: unit,
            }),
        });
        let unit = |unit| PinUnit {
            unit_kind: UnitKind::Episode,
            season_num: None,
            unit,
        };
        let epoch = state.db.print_choice(work, cut).await.unwrap().epoch;
        let learned = state
            .db
            .learn_print_pin(work, epoch, spec.clone(), files.to_vec())
            .await
            .unwrap();
        let revision = learned.pin.revision;
        let bound = state
            .db
            .bind_print_pin(
                work,
                cut,
                unit(2),
                revision,
                BINDING,
                PinBindMode::Provider("premiumize"),
            )
            .await
            .unwrap();
        let get = async |n| {
            lookup(
                State(state.clone()),
                Path(work),
                Json(PinLookupRequest { cut, unit: unit(n) }),
            )
            .await
        };
        assert!(get(2).await.is_ok());
        remap(14).await;
        assert!(get(1).await.is_ok());
        assert_eq!(get(2).await.unwrap_err().status(), StatusCode::CONFLICT);
        let after_one = PinNextRequest {
            cut,
            from: PinNextFrom::Unit { current: unit(1) },
        };
        assert_eq!(
            next(State(state.clone()), Path(work), Json(after_one))
                .await
                .unwrap_err()
                .status(),
            StatusCode::CONFLICT
        );

        // An explicit user choice can override the same file. It cannot
        // retroactively make a different, automated resume binding manual.
        let manual = state
            .db
            .install_print_pin(work, Some(revision), spec, files.to_vec())
            .await
            .unwrap();
        assert!(get(2).await.is_ok());
        let resume = PinResolveRequest::Resume {
            pin_playback_id: BINDING.to_owned(),
        };
        assert_eq!(
            resolve_pin_with(&state, work, resume, false, None, None, "test", "", None)
                .await
                .unwrap_err()
                .status(),
            StatusCode::CONFLICT
        );
        state
            .db
            .clear_print_pin(work, cut, manual.pin.revision)
            .await
            .unwrap();
        remap(13).await;
        let original = state.db.print_pin_binding(work, BINDING).await.unwrap();
        assert_eq!(original, bound);
        assert!(check_learned_mapping(&state, &original).await.is_ok());
        assert!(
            state
                .db
                .print_choice(work, cut)
                .await
                .unwrap()
                .epoch
                .disabled
        );
    }

    #[test]
    fn a_defect_invalidates_the_native_id_and_confirmed_aliases_once() {
        use velvet_proto::{AliasState, EntityAlias};
        let ids = defect_media_ids(
            7,
            vec![
                EntityAlias::new("legacy", "work", "series:4321", 7),
                EntityAlias::new("tmdb", "tv", "4321", 7),
                EntityAlias::new("anilist", "anime", "123", 7),
                EntityAlias {
                    state: AliasState::Contested,
                    ..EntityAlias::new("tmdb", "tv", "999", 7)
                },
            ],
        );
        assert_eq!(
            ids,
            [
                "al:123",
                "anime:4321",
                "series:4321",
                "show:4321",
                "tv:4321",
                "work:7"
            ]
        );
    }

    fn candidate_span(
        path: &str,
        scheme: NumberingScheme,
        season_hint: Option<u16>,
    ) -> Option<(UnitSpan, f64)> {
        match infer_placement(path, scheme, season_hint)? {
            Placement::Direct(span, confidence) => Some((span, confidence)),
            Placement::LaterAbsolute { relative, offset } => {
                Some((translate_absolute(relative, offset?), 1.0))
            }
        }
    }

    #[test]
    fn classifies_scene_packs_and_anime_batches_without_title_word_false_positives() {
        for junk in [
            "Show/NCOP01.mkv",
            "Show/NCED2v2.mkv",
            "Show/PV01.mkv",
            "Show/CM1.mkv",
            "Show/OP01.mkv",
            "Show/ED2.mkv",
            "Show/Menu 01.mkv",
            "Show/Preview.mkv",
            "Show/Creditless.mkv",
            "Show/Trailer 1.mkv",
            "Show/Featurette.mkv",
            "Show/Extras/E05.mkv",
            "Show/Bonus/05.mp4",
            "Show/SP/05.mkv",
            "Show/Sample/Show.S01E01.mkv",
            "Show/BDMV/STREAM/00001.m2ts",
            "Show/Show.S01E01.1080p.BluRay.x264-GRP-sample.mkv",
            "Show/Show.S01E01.1080p.sample.mkv",
            "[NCOP01].mkv",
            "payload.exe",
        ] {
            assert!(is_noise(junk), "{junk}");
        }
        for (path, season, start, end) in [
            ("The.Show.S01E05.Operation.Sunset.1080p.mkv", Some(1), 5, 5),
            ("The.Show.S01E06-Edition.mkv", Some(1), 6, 6),
            ("The.Show.S01E01-E02.2160p.mkv", Some(1), 1, 2),
            ("The.Show.S01E01E02.mkv", Some(1), 1, 2),
            ("The.Show.1x03.Sample.mkv", Some(1), 3, 3),
            ("The.Show.S00E01.Preview.mkv", Some(0), 1, 1),
            ("Season 2/[Group] Show - 05v2 (Menu).mkv", Some(2), 5, 5),
            (
                "[SubsPlease] Mob Psycho 100 - 05 (1080p) [12345678].mkv",
                None,
                5,
                5,
            ),
            ("[Group] 86 - 01 - Sample.mkv", None, 1, 1),
            ("[Group] Steins;Gate 0 - 12v3.mkv", None, 12, 12),
            (
                "Batch/[SubsPlease] Jujutsu Kaisen - 59 (1080p) [EC8F1EBF].mkv",
                None,
                59,
                59,
            ),
            ("Cour/E05.mkv", None, 5, 5),
            ("Cour/05.mkv", None, 5, 5),
            ("Cour/01-02 [Dual Audio].mkv", None, 1, 2),
        ] {
            assert!(!is_noise(path), "{path}");
            let (span, _) = candidate_span(path, NumberingScheme::CourRelative, None)
                .unwrap_or_else(|| panic!("{path}"));
            assert_eq!(
                (span.season_num, span.unit_start, span.unit_end),
                (season, start, end),
                "{path}"
            );
            assert_eq!(
                span.unit_kind,
                if season == Some(0) {
                    UnitKind::Special
                } else {
                    UnitKind::Episode
                }
            );
        }
        for ambiguous in [
            "Show.S01E01E03.mkv",
            "Show.S01E05-E02.mkv",
            "Show - 12.5.mkv",
            "Season 2/Show.S01E01.mkv",
            "Season 1/Season 2/01.mkv",
            "Show - 2024-01.mkv",
            "Show 3840x2160 10bit.mkv",
            "Show - E01 - 03.mkv",
            "Show - 2024.11.05.mkv",
            "2024.mkv",
            "S00E00.mkv",
        ] {
            assert!(
                candidate_span(ambiguous, NumberingScheme::CourRelative, None).is_none(),
                "{ambiguous}"
            );
        }
    }

    #[test]
    fn bracketed_episode_labels_are_evidence_but_release_metadata_is_not() {
        for (name, season) in [
            ("Story [S01E02].mkv", Some(1)),
            ("Story (1x02) [1920x1080].mkv", Some(1)),
            ("Story.[s01e02] (1X02) [E02].mkv", Some(1)),
            ("Story [E02v2] [12345678].mkv", None),
            ("Story [E00002] [E1E12345].mkv", None),
            ("Story [Part - 02] [WEB - 1080p].mkv", None),
            ("Story - 02 [1080p] (2024) [S1E23456].mkv", None),
        ] {
            let IndexedEpisode::Labeled(span) = indexed_episode(name) else {
                panic!("{name}")
            };
            assert_eq!(
                (span.season_num, span.unit_start, span.unit_end),
                (season, 2, 2),
                "{name}"
            );
        }
        for name in [
            "Story.S01E02 [1x03].mkv",
            "Story [1x02] (S01E03).mkv",
            "Story [S01E02] [S02E02].mkv",
            "Story [E03] [1x02].mkv",
            "Story - 02 [1x03].mkv",
            "Story [E02] (E03).mkv",
            "Story.S01E02 [S01E02-E03].mkv",
            "Story.S01E01-E03 [E04].mkv",
            "Story.S01E02 [Part - 03].mkv",
        ] {
            assert!(
                matches!(indexed_episode(name), IndexedEpisode::Invalid),
                "{name}"
            );
            assert!(episode_span(name).is_none(), "{name}");
        }
        assert!(matches!(
            indexed_episode(
                "Story [1080p] [3840x2160] [2024] [E0F12345] [E1234567] [S1E23456].mkv"
            ),
            IndexedEpisode::Unnumbered
        ));
    }

    #[test]
    fn scene_metadata_and_crc_groups_are_never_episode_coordinates() {
        for (file, start) in [
            ("Fallout.S01E01.2024.2160p.WEB-DL.mkv", 1),
            ("Show.S01E05.5.1.AAC.mkv", 5),
            ("Show.S01E05.2.0.FLAC.mkv", 5),
            ("Show.S01E05.265.mkv", 5),
            ("Show.S01E05.2024.11.05.mkv", 5),
            ("Show.S01E01-1080p.mkv", 1),
            ("Show.S01E01-10bit.mkv", 1),
        ] {
            let (span, _) = candidate_span(file, NumberingScheme::SeasonEp, Some(1)).unwrap();
            assert_eq!(
                (span.season_num, span.unit_start, span.unit_end),
                (Some(1), start, start),
                "{file}"
            );
        }
        for file in [
            "[SubsPlease] Jujutsu Kaisen - 59 (1080p) [E1234567].mkv",
            "[SubsPlease] Jujutsu Kaisen - 59 (1080p) [E0F12345].mkv",
            "[SubsPlease] Jujutsu Kaisen - 59 (1080p) [S1E23456].mkv",
            "[Group] Show - 59 - 1080p.mkv",
        ] {
            let (span, _) = candidate_span(file, NumberingScheme::Absolute, None).unwrap();
            assert_eq!(
                (span.season_num, span.unit_start, span.unit_end),
                (None, 59, 59),
                "{file}"
            );
        }
        for file in [
            "Ed.S01E01.Pilot.mkv",
            "Ed, Edd n Eddy - S01E01.mkv",
            "[Group] Ed - 01.mkv",
        ] {
            assert!(!is_noise(file), "{file}");
        }
        assert!(is_noise("Show.S01E01.WEB-DL.sample.mkv"));
        let special = "Show/Specials/Show.S00E01.mkv";
        assert!(!is_noise(special));
        let (span, _) = candidate_span(special, NumberingScheme::SeasonEp, Some(1)).unwrap();
        assert_eq!(
            (span.unit_kind, span.season_num, span.unit_start),
            (UnitKind::Special, Some(0), 1)
        );
        for fractional in [
            "Show - 12.5.mkv",
            "Show - 12.5.1080p.mkv",
            "Show - 12.5v2.mkv",
            "Show - 12.5v2.1080p.mkv",
            "Show - 12.5v2.1.mkv",
            "Show - 12.5v.mkv",
            "Show.S01E12.5.1080p.mkv",
            "Show.S01E12.5v2.mkv",
        ] {
            assert!(
                candidate_span(fractional, NumberingScheme::Absolute, None).is_none(),
                "{fractional}"
            );
        }
    }

    #[test]
    fn explicit_franchise_placement_can_translate_provider_coordinates() {
        let request: PinUpsertRequest = serde_json::from_value(json!({
            "info_hash": HASH, "provider_id":"premiumize", "scope":"franchise",
            "files":[
                {"file_idx": 1, "file_path":"Season 1/Show.S01E13.mkv", "byte_length":100,
                 "span":{"unit_kind":"episode","unit_start":1,"unit_end":1}},
                {"file_idx": 2, "file_path":"Specials/S00E01.The.Menu.mkv", "byte_length":100,
                 "span":{"unit_kind":"film","unit_start":1,"unit_end":1}},
                {"file_idx": 3, "file_path":"Season 1/Show.S01E01.mkv", "byte_length":100}
            ]
        }))
        .unwrap();
        let (files, ignored) = prepare_inventory(&request).ok().unwrap();
        assert_eq!(ignored, [3]);
        assert_eq!(files.len(), 2);
        assert!(
            files
                .iter()
                .all(|file| file.state == PinFileState::Verified)
        );
        assert_eq!(files[0].span.unwrap().season_num, None);
        assert_eq!(files[1].span.unwrap().unit_kind, UnitKind::Film);
        let mut invalid = request.clone();
        invalid.files[0].file_path = "BDMV/STREAM/001.m2ts".into();
        assert!(prepare_inventory(&invalid).is_err());
    }

    #[test]
    fn single_season_labels_are_addressable_in_cour_coordinates() {
        let mut request: PinUpsertRequest = serde_json::from_value(json!({
            "info_hash": HASH, "provider_id":"premiumize", "numbering_scheme":"cour_relative",
            "files":[
                {"file_idx":1,"file_path":"Show.S02E13.mkv","byte_length":500},
                {"file_idx":2,"file_path":"Season 2/Show.S02E14.mkv","byte_length":500}
            ]
        }))
        .unwrap();
        let (files, _) = prepare_inventory(&request).ok().unwrap();
        assert_eq!(
            files
                .iter()
                .map(|file| {
                    let span = file.span.unwrap();
                    (span.season_num, span.unit_start, file.state)
                })
                .collect::<Vec<_>>(),
            [
                (None, 13, PinFileState::Verified),
                (None, 14, PinFileState::Verified)
            ]
        );
        request.files[1].file_path = "Show.S01E14.mkv".into();
        let (files, _) = prepare_inventory(&request).ok().unwrap();
        assert!(
            files
                .iter()
                .all(|file| file.state == PinFileState::Quarantined)
        );
    }

    #[test]
    fn absolute_season_labels_need_unambiguous_absolute_spans() {
        for (path, expected) in [
            ("Show.S01E05.mkv", Some((5, 5))),
            ("Show - S01E05 - 005 - Title.mkv", Some((5, 5))),
            ("Show - S01E05 - 2024.mkv", Some((5, 5))),
            ("Show - S01E05 - 2024.1080p.mkv", Some((5, 5))),
            ("Show - S01E05 - 2024-WEB-DL.mkv", Some((5, 5))),
            ("Show - S01E05 - 24 Hours.mkv", Some((5, 5))),
            ("Show - S01E01 - 1000-Year Blood War.mkv", Some((1, 1))),
            ("Mob Psycho - 100 - S01E05.mkv", Some((5, 5))),
            ("Show - S02E05 - 066 - Title.mkv", Some((66, 66))),
            ("Show - S02E05 (HD) - 066 - Title.mkv", Some((66, 66))),
            ("Show - S02E05-E06 - 066-067v2.mkv", Some((66, 67))),
            ("Show - 2x05 - 066 [1080p].mkv", Some((66, 66))),
            ("Show - S01E05 - 24 - Title.mkv", None),
            ("Show.S02E05.mkv", None),
            ("Show - S02E05 - 2024.mkv", None),
            ("Show - S02E05 - 2024.1080p.mkv", None),
            ("Show - S02E05 - 2024-WEB-DL.mkv", None),
            ("Show - S02E05 - 24 Hours.mkv", None),
            ("Show - S02E05 - 3 Days Later.mkv", None),
            ("Show - S02E05 - 003 - Title.mkv", None),
            ("Show - S02E05 - 005 - Title.mkv", None),
            ("Show - S03E01 - 002.mkv", None),
            ("Show - S03E01 - 003.mkv", Some((3, 3))),
            ("Show - S12E05 - 006.mkv", None),
            ("Show - S02E05 - Title - 066.mkv", None),
            ("Mob Psycho - 100 - S02E05.mkv", None),
            ("Show - S02E05 - 066 - 067 - Title.mkv", None),
            ("Show - S02E05-E06 - 066.mkv", None),
            ("Show - S02E05 - 066.5 - Title.mkv", None),
        ] {
            assert_eq!(
                candidate_span(path, NumberingScheme::Absolute, None)
                    .map(|(span, _)| (span.unit_start, span.unit_end)),
                expected,
                "{path}"
            );
        }
    }

    #[test]
    fn absolute_inventory_quarantines_inferred_relative_numbers_from_season_context() {
        for (path, hint) in [
            ("Season 2/Show - E05.mkv", None),
            ("Season 2/05.mkv", None),
            ("S02/Show - 05.mkv", None),
            ("[Group] Show S2 - 05.mkv", None),
            ("Show - E05.mkv", Some(2)),
            ("Show.S01E05.mkv", Some(2)),
        ] {
            let request: PinUpsertRequest = serde_json::from_value(json!({
                "info_hash": HASH, "provider_id": "premiumize", "numbering_scheme": "absolute",
                "season_num": hint, "files": [{"file_idx": 1, "file_path": path, "byte_length": 100}]
            }))
            .unwrap();
            let (files, ignored) = prepare_inventory(&request).ok().unwrap();
            assert!(ignored.is_empty(), "{path}");
            assert_eq!(files[0].state, PinFileState::Quarantined, "{path}");
            assert_eq!(files[0].span, None, "{path}");
        }
        for (path, season, start) in [
            ("Show - 066.mkv", None, 66),
            ("Season 1/05.mkv", Some(1), 5),
            ("Season 0/05.mkv", Some(0), 5),
        ] {
            let (span, _) = candidate_span(path, NumberingScheme::Absolute, None).unwrap();
            assert_eq!(
                (span.season_num, span.unit_start),
                (season, start),
                "{path}"
            );
        }
    }

    #[test]
    fn absolute_offset_requires_every_inferred_file_and_independent_ranges() {
        for paths in [
            &["Show - S02E05 - 066.mkv"][..],
            &["Show - S02E05 - 066.mkv", "Show - S02E05 - 066v2.mkv"],
            &["Show - S02E05-E06 - 066-067.mkv", "Show - S02E06 - 067.mkv"],
            &["Show - S02E05 - Title.mkv", "Show - S02E08 - 024.mkv"],
            &[
                "Show - S02E05 - 066.mkv",
                "Show - S02E06 - 067.mkv",
                "Season 2/07.mkv",
            ],
        ] {
            let files: Vec<_> = paths.iter().enumerate().map(|(idx, path)| {
                json!({"file_idx": idx + 1, "file_path": path, "byte_length": 100})
            }).collect();
            let request: PinUpsertRequest = serde_json::from_value(json!({
                "info_hash": HASH, "provider_id": "premiumize", "numbering_scheme": "absolute",
                "files": files
            }))
            .unwrap();
            let (files, ignored) = prepare_inventory(&request).ok().unwrap();
            assert_eq!(files.len(), paths.len());
            assert!(ignored.is_empty());
            assert!(
                files
                    .iter()
                    .all(|file| file.state == PinFileState::Quarantined && file.span.is_none()),
                "{paths:?}"
            );
        }

        let request: PinUpsertRequest = serde_json::from_value(json!({
            "info_hash": HASH, "provider_id": "premiumize", "numbering_scheme": "absolute",
            "files": [{"file_idx": 1, "file_path": "Show - S02E05.mkv", "byte_length": 100,
                "span": {"unit_kind": "episode", "unit_start": 66, "unit_end": 66}}]
        }))
        .unwrap();
        let (files, _) = prepare_inventory(&request).ok().unwrap();
        assert_eq!(files[0].state, PinFileState::Verified);
        assert_eq!(files[0].span.unwrap().unit_start, 66);
    }

    #[test]
    fn canonical_identity_preserves_torrent_directories_and_ellipses() {
        for local in [
            "https://localhost./x",
            "https://nas.local./x",
            "https://metadata.google.internal/x",
            "https://router.lan/x",
        ] {
            assert!(!allowed_link(local), "{local}");
        }
        assert_eq!(
            normalize_path("/./Anime\\S1\\01...mkv").as_deref(),
            Some("Anime/S1/01...mkv")
        );
        for invalid in [
            "",
            ".",
            "/",
            "show/../episode.mkv",
            "show//episode.mkv",
            "show/\0.mkv",
        ] {
            assert_eq!(normalize_path(invalid), None, "{invalid:?}");
        }
        assert_eq!(
            normalize_hash("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA").unwrap(),
            "0".repeat(40)
        );
        assert_eq!(normalize_hash(&HASH.to_ascii_uppercase()).unwrap(), HASH);
        assert!(normalize_hash("$$$$$$$$$$$$$$$$$$$$$$$$$$$$$$$$").is_none());
    }

    async fn server(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        (
            origin,
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
        )
    }

    async fn test_brain(dir: &std::path::Path) -> (Arc<BrainState>, i64) {
        let state = Arc::new(
            BrainState::new(
                crate::config::BrainConfig {
                    data_dir: dir.to_owned(),
                    plugins_dir: dir.join("plugins"),
                    ..Default::default()
                },
                velvet_plugins::SecretConfig::default(),
            )
            .await
            .unwrap(),
        );
        let work = state
            .db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Pin fixture",
            ))
            .await
            .unwrap();
        (state, work)
    }

    async fn post_json(
        client: &reqwest::Client,
        root: &str,
        action: &str,
        body: &Value,
    ) -> reqwest::Response {
        client
            .post(format!("{root}/{action}"))
            .json(body)
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn absolute_pin_lookup_uses_the_absolute_number_in_a_dual_numbered_pack() {
        let dir = tempfile::tempdir().unwrap();
        let (state, work) = test_brain(dir.path()).await;
        let (origin, task) = server(crate::http::create_router(state.clone())).await;
        let root = format!("{origin}/api/v1/pins/{work}");
        let client = reqwest::Client::new();
        let request = json!({
            "info_hash": HASH, "provider_id": "premiumize", "numbering_scheme": "absolute",
            "files": [
                {"file_idx": 1, "file_path": "Season 2/Show - S02E05 - 066 - Title.mkv", "byte_length": 123},
                {"file_idx": 2, "file_path": "Season 2/Show - S02E06-E07 - 067-068 - 24 Hours.mkv", "byte_length": 456}
            ]
        });
        let response = post_json(&client, &root, "upsert", &request).await;
        assert_eq!(response.status(), StatusCode::OK);
        let pin = state.db.print_pin(work, WatchCut::Default).await.unwrap();
        assert_eq!(pin.files.len(), 2);
        assert!(
            pin.files
                .iter()
                .all(|file| file.state == PinFileState::Verified)
        );
        for unit in [5, 6, 7, 24] {
            let response = post_json(
                &client,
                &root,
                "lookup",
                &json!({"unit_kind": "episode", "unit": unit}),
            )
            .await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "unit {unit}");
        }
        for (unit, file) in [(66, 1), (67, 2), (68, 2)] {
            let hit: PinHit = post_json(
                &client,
                &root,
                "lookup",
                &json!({"unit_kind": "episode", "unit": unit}),
            )
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
            assert_eq!(hit.file.file_idx, file);
            assert_eq!(hit.file.span.unwrap().season_num, None);
        }
        task.abort();
    }

    #[tokio::test]
    async fn conflicting_absolute_offsets_never_reach_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let (state, work) = test_brain(dir.path()).await;
        let (origin, task) = server(crate::http::create_router(state.clone())).await;
        let root = format!("{origin}/api/v1/pins/{work}");
        let client = reqwest::Client::new();
        let request = json!({
            "info_hash": HASH, "provider_id": "premiumize", "numbering_scheme": "absolute",
            "files": [
                {"file_idx": 1, "file_path": "Season 2/Show - S02E05 - 066 - Title.mkv", "byte_length": 123},
                {"file_idx": 2, "file_path": "Season 2/Show - S02E08 - 24.mkv", "byte_length": 321},
                {"file_idx": 3, "file_path": "Season 2/Show - S02E06 - 067 - Title.mkv", "byte_length": 456}
            ]
        });
        assert_eq!(
            post_json(&client, &root, "upsert", &request).await.status(),
            StatusCode::OK
        );
        let pin = state.db.print_pin(work, WatchCut::Default).await.unwrap();
        assert_eq!(pin.files.len(), 3);
        assert!(
            pin.files
                .iter()
                .all(|file| file.state == PinFileState::Quarantined && file.span.is_none())
        );
        for unit in [5, 6, 8, 24, 66, 67] {
            let response = post_json(
                &client,
                &root,
                "lookup",
                &json!({"unit_kind": "episode", "unit": unit}),
            )
            .await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "unit {unit}");
        }
        task.abort();
    }

    #[tokio::test]
    async fn routes_keep_the_bound_file_across_replacement_and_block_mutating_prefetch() {
        let dir = tempfile::tempdir().unwrap();
        let (state, work) = test_brain(dir.path()).await;
        let (origin, task) = server(crate::http::create_router(state.clone())).await;
        let root = format!("{origin}/api/v1/pins/{work}");
        let client = reqwest::Client::new();
        let request = json!({
            "info_hash": HASH, "provider_id": "realdebrid", "numbering_scheme": "cour_relative",
            "files": [
                {"file_idx": 1, "file_path": "Show - 01-02.mkv", "byte_length": 123},
                {"file_idx": 2, "file_path": "Show - 03.mkv", "byte_length": 456},
                {"file_idx": 3, "file_path": "NCOP01.mkv", "byte_length": 77}
            ]
        });
        let response = post_json(&client, &root, "upsert", &request).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{}",
            response.text().await.unwrap()
        );
        let size = state
            .db
            .print_pin(work, WatchCut::Default)
            .await
            .unwrap()
            .files
            .len();
        assert_eq!(size, 2);
        let unit = json!({"unit_kind": "episode", "unit": 2});
        let hit: PinHit = post_json(&client, &root, "lookup", &unit)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(hit.file.file_idx, 1);
        let revision = hit.pin.revision;
        let next: PinHit = post_json(
            &client,
            &root,
            "next",
            &json!({"from":"unit", "current":unit}),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!((next.unit.unit, next.file.file_idx), (3, 2));
        let before = state.db.print_pin(work, WatchCut::Default).await.unwrap();
        let credits = post_json(
            &client,
            &root,
            "resolve",
            &json!({"intent":"credits_window","target":unit}),
        )
        .await;
        assert_eq!(credits.status(), StatusCode::NOT_IMPLEMENTED);
        assert_eq!(
            credits.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        assert_eq!(
            state.db.print_pin(work, WatchCut::Default).await.unwrap(),
            before
        );

        let unsupported = json!({"intent":"start","target":unit,"expected":revision,
            "pin_playback_id":BINDING});
        assert_eq!(
            post_json(&client, &root, "resolve", &unsupported)
                .await
                .status(),
            StatusCode::NOT_IMPLEMENTED
        );
        assert!(state.db.print_pin_binding(work, BINDING).await.is_err());
        let confirm = json!({"intent":"start","target":unit,"expected":revision,
            "pin_playback_id":BINDING,"confirm_pre_resolved":hit.selection()});
        let prepared: PinResolveResponse = post_json(&client, &root, "resolve", &confirm)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(prepared.pin_hit.selection(), hit.selection());
        assert!(prepared.primary.is_none());
        let mut replacement = request.clone();
        replacement["expected"] = serde_json::to_value(revision).unwrap();
        replacement["info_hash"] = json!("a".repeat(40));
        replacement["files"][0]["file_idx"] = json!(42);
        assert_eq!(
            post_json(&client, &root, "upsert", &replacement)
                .await
                .status(),
            StatusCode::OK
        );
        let replay: PinResolveResponse = post_json(&client, &root, "resolve", &confirm)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(replay.pin_hit.selection(), hit.selection());
        let bound_next: PinHit = post_json(
            &client,
            &root,
            "next",
            &json!({"from":"binding","pin_playback_id":BINDING}),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(bound_next.pin.spec.info_hash, "a".repeat(40));
        assert_eq!(bound_next.unit.unit, 3);

        let failure =
            json!({"from":"binding","pin_playback_id":BINDING,"reason":"corrupt_container"});
        assert_eq!(
            post_json(&client, &root, "quarantine", &failure)
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            post_json(&client, &root, "resolve", &confirm)
                .await
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            post_json(
                &client,
                &root,
                "forgive",
                &serde_json::to_value(hit.identity()).unwrap()
            )
            .await
            .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            post_json(&client, &root, "resolve", &confirm)
                .await
                .status(),
            StatusCode::OK
        );
        let inspected: PinInventory = client
            .get(&root)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let quarantine = json!({"from":"active","expected":inspected.pin.revision,
            "file_idx":42,"reason":"inventory_mismatch"});
        assert_eq!(
            post_json(&client, &root, "quarantine", &quarantine)
                .await
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            post_json(&client, &root, "lookup", &unit).await.status(),
            StatusCode::CONFLICT
        );
        let stale_clear = json!({"expected":inspected.pin.revision});
        assert_eq!(
            post_json(&client, &root, "clear", &stale_clear)
                .await
                .status(),
            StatusCode::CONFLICT
        );
        let updated: PinInventory = client
            .get(&root)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            post_json(
                &client,
                &root,
                "clear",
                &json!({"expected":updated.pin.revision})
            )
            .await
            .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            client.get(&root).send().await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
        task.abort();
    }

    #[tokio::test]
    async fn premiumize_routes_verify_before_returning_urls_and_preserve_resume() {
        pinned_playback_with("pack", "premiumize").await;
    }

    #[tokio::test]
    async fn core_fixture_exact_playback_checks_pins_and_keeps_the_resume_binding() {
        pinned_playback_with("dist-test", "debrid-v2-pin").await;
    }

    async fn pinned_playback_with(group: &str, name: &str) {
        let Some(component) = super::plugin_components::component(group, name) else {
            return;
        };
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let hold = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let calls = Arc::new(AtomicUsize::new(0));
        struct Provider {
            calls: Arc<AtomicUsize>,
            started: Arc<tokio::sync::Notify>,
            release: Arc<tokio::sync::Notify>,
            hold: Arc<std::sync::atomic::AtomicBool>,
        }
        impl velvet_plugins::HttpTransport for Provider {
            fn send(
                &self,
                req: velvet_plugins::OutboundRequest,
            ) -> BoxFuture<'static, Result<velvet_plugins::OutboundResponse, String>> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                let (started, release, hold) = (
                    self.started.clone(),
                    self.release.clone(),
                    self.hold.clone(),
                );
                Box::pin(async move {
                    assert_eq!(req.url.path(), "/api/transfer/directdl");
                    let body = req.body.as_deref().unwrap();
                    let hash = url::form_urlencoded::parse(body)
                        .find(|(k, _)| k == "src")
                        .and_then(|(_, v)| {
                            v.strip_prefix("magnet:?xt=urn:btih:").map(str::to_owned)
                        })
                        .unwrap();
                    if hold.load(Ordering::Relaxed) {
                        started.notify_one();
                        release.notified().await;
                    }
                    Ok(velvet_plugins::OutboundResponse {
                        status: 200, headers: vec![], body: serde_json::to_vec(&json!({"status":"success","content":[
                            {"path":"Other/E01.mkv","size":500,"link":"https://cdn.example/wrong"},
                            {"path":"/./Pack\\E01.mkv","size":500,"link":format!("https://cdn.example/{hash}")}
                        ]})).unwrap()
                    })
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let dist = dir.path().join("plugins");
        std::fs::create_dir(&dist).unwrap();
        std::fs::copy(component, dist.join(format!("{name}.component.wasm"))).unwrap();
        let state = Arc::new(
            BrainState::new_with_plugin_transport(
                crate::config::BrainConfig {
                    data_dir: dir.path().to_owned(),
                    plugins_dir: dist,
                    ..Default::default()
                },
                velvet_plugins::SecretConfig {
                    premiumize_api_key: Some("fixture-premiumize-key".into()),
                    ..Default::default()
                },
                Arc::new(Provider {
                    calls: calls.clone(),
                    started: started.clone(),
                    release: release.clone(),
                    hold: hold.clone(),
                }),
            )
            .await
            .unwrap(),
        );
        let work = state
            .db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Pin fixture",
            ))
            .await
            .unwrap();
        let app = crate::http::create_router(state.clone()).layer(Extension(ConnectInfo(
            "127.0.0.1:1234".parse::<SocketAddr>().unwrap(),
        )));
        let (api, api_task) = server(app).await;
        let root = format!("{api}/api/v1/pins/{work}");
        let client = reqwest::Client::new();
        let mut pack = json!({"provider_id":"premiumize","info_hash":HASH,
        "numbering_scheme":"cour_relative","files":[
            {"file_idx":0,"file_path":"Pack/E01.mkv","byte_length":500}
        ]});
        let installed: PinUpsertResponse = post_json(&client, &root, "upsert", &pack)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let target = json!({"unit_kind":"episode","unit":1});
        let credits = json!({"intent":"credits_window","target":target});
        let reply = post_json(&client, &root, "resolve?stage_for_play=true", &credits)
            .await
            .error_for_status()
            .unwrap();
        assert_eq!(reply.headers()[header::CACHE_CONTROL], "private, no-store");
        let provisional: PinResolveResponse = reply.json().await.unwrap();
        // Season playback must also handle an indexed pin on Premiumize,
        // which verifies paths and lengths but has no torrent positions.
        let (season, _) = exact_playback(&state, &provisional.pin_hit, ExactMode::Season)
            .await
            .unwrap_or_else(|_| panic!("indexed Premiumize pin must resolve by path"));
        let served = season.selected.unwrap();
        assert_eq!(served.file_path.as_deref(), Some("Pack/E01.mkv"));
        assert_eq!(served.byte_length, 500);
        assert_eq!(served.file_idx, None);
        assert_eq!(
            provisional.primary.as_ref().unwrap().direct_url,
            format!("https://cdn.example/{HASH}")
        );
        assert_eq!(
            state.db.print_pin(work, WatchCut::Default).await.unwrap(),
            installed.inventory
        );

        let request = json!({"intent":"start","target":target,
            "expected":installed.inventory.pin.revision,"pin_playback_id":BINDING.to_ascii_uppercase()});
        let selected: PinResolveResponse = post_json(&client, &root, "resolve", &request)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            selected.pin_hit.selection(),
            provisional.pin_hit.selection()
        );
        assert!(selected.primary.is_some());
        assert!(
            state
                .db
                .print_pin(work, WatchCut::Default)
                .await
                .unwrap()
                .pin
                .last_used_at
                > installed.inventory.pin.last_used_at
        );

        // The core WIT fixture verifies the exact file but omits the optional
        // link expiry. Its stage must still work within the local age limit.
        if group == "dist-test" {
            assert!(provisional.primary.as_ref().unwrap().expires_at.is_none());
        }
        let handle = provisional.stage_id.expect("verified credits-window stage");
        let before = calls.load(Ordering::Relaxed);
        let streams = format!("{api}/api/v1/streams");
        let play = json!({"media_id":format!("work:{work}"),"unit":1,"candidate":{
            "id":"fixture","provider":"scraper","raw_title":"fixture","seeders":1,
            "parsed":velvet_proto::ParsedRelease::default(),"optical_badge":"unknown",
            "filename":"Pack/E01.mkv","size_bytes":500,"info_hash":HASH,
            "file_idx":0,"debrid_provider":"premiumize","cached":true,"score":10},
            "confirm_pre_resolved":{"stage_id":handle,"work_id":work,"target":target,
            "selection":provisional.pin_hit.selection()}});
        let committed: Value = post_json(&client, &streams, "play", &play)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            committed["direct_url"],
            format!("https://cdn.example/{HASH}")
        );
        assert_eq!(committed["pin_hit"]["file"]["file_path"], "Pack/E01.mkv");
        assert!(committed["playback_id"].is_string());
        assert_eq!(calls.load(Ordering::Relaxed), before);

        hold.store(true, Ordering::Relaxed);
        let pending = tokio::spawn({
            let client = client.clone();
            let root = root.clone();
            async move { post_json(&client, &root, "resolve", &credits).await }
        });
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        pack["expected"] = json!(installed.inventory.pin.revision);
        pack["info_hash"] = json!("a".repeat(40));
        pack["files"][0]["file_idx"] = json!(4);
        assert_eq!(
            post_json(&client, &root, "upsert", &pack).await.status(),
            StatusCode::OK
        );
        hold.store(false, Ordering::Relaxed);
        release.notify_one();
        assert_eq!(pending.await.unwrap().status(), StatusCode::CONFLICT);

        let resumed: PinResolveResponse = post_json(
            &client,
            &root,
            "resolve",
            &json!({"intent":"resume","pin_playback_id":BINDING}),
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
        assert_eq!(resumed.pin_hit.selection(), selected.pin_hit.selection());
        assert_eq!(
            resumed.primary.unwrap().direct_url,
            format!("https://cdn.example/{HASH}")
        );
        api_task.abort();
    }

    #[tokio::test]
    async fn missing_stage_never_falls_through_to_ordinary_play() {
        let dir = tempfile::tempdir().unwrap();
        let (state, work) = test_brain(dir.path()).await;
        let (api, task) = server(crate::http::create_router(state)).await;
        let client = reqwest::Client::new();
        let root = format!("{api}/api/v1/streams");
        let hit = fixture_hit();
        let mut request = json!({"media_id":format!("work:{work}"),"episode":1,
            "direct_url":"https://cdn.example/ordinary"});
        assert_eq!(
            post_json(&client, &root, "play", &request).await.status(),
            StatusCode::OK
        );
        request["confirm_pre_resolved"] = json!({"stage_id":Uuid::new_v4(),"work_id":work,
            "target":hit.unit,"selection":hit.selection()});
        assert_eq!(
            post_json(&client, &root, "play", &request).await.status(),
            StatusCode::CONFLICT
        );
        task.abort();
    }

    #[tokio::test]
    async fn stages_are_scoped_bounded_and_expire_even_without_a_play() {
        use crate::debrid_play::RouteOrigin;
        let dir = tempfile::tempdir().unwrap();
        let (state, _) = test_brain(dir.path()).await;
        tokio::time::pause();
        let caller = || StageCaller {
            generation: state.plugins.provider_generation(),
            owner: Some("tv:fixture".into()),
            viewer: Some("viewer".into()),
            peer: "192.168.1.2".parse().unwrap(),
            origin: RouteOrigin::Lan,
        };
        let mut response = PinResolveResponse {
            stage_id: None,
            pin_hit: fixture_hit(),
            resolved_at: Utc::now(),
            primary: Some(ResolvedPinUrl {
                provider_id: "premiumize".into(),
                direct_url: "https://cdn.example/file".into(),
                headers: vec![],
                expires_at: None,
            }),
            fallback_url: None,
            lease_id: None,
        };
        // No provider deadline still has a hard, monotonic 30 second limit.
        let stages = &state.play_stages;
        PlayStages::insert(&state, caller(), &mut response, None, None, Vec::new());
        let no_expiry = response.stage_id.take().unwrap();
        tokio::time::advance(STAGE_TTL).await;
        assert!(stages.take(&no_expiry, &caller()).is_err());
        response.primary.as_mut().unwrap().expires_at =
            Some(Utc::now() - chrono::Duration::seconds(1));
        PlayStages::insert(&state, caller(), &mut response, None, None, Vec::new());
        assert!(response.stage_id.is_none());
        response.primary.as_mut().unwrap().expires_at =
            Some(Utc::now() + chrono::Duration::minutes(1));
        PlayStages::insert(&state, caller(), &mut response, None, None, Vec::new());
        let id = response.stage_id.take().unwrap();
        for other in [
            StageCaller {
                owner: None,
                ..caller()
            },
            StageCaller {
                viewer: None,
                ..caller()
            },
            StageCaller {
                peer: "192.168.1.3".parse().unwrap(),
                ..caller()
            },
            StageCaller {
                origin: RouteOrigin::Remote(Some(caller().peer)),
                ..caller()
            },
        ] {
            assert!(stages.take(&id, &other).is_err());
        }
        tokio::time::advance(STAGE_TTL).await;
        assert!(stages.take(&id, &caller()).is_err());
        for n in 0..=STAGE_LIMIT {
            PlayStages::insert(
                &state,
                StageCaller {
                    owner: Some(format!("tv:{n}")),
                    ..caller()
                },
                &mut response,
                None,
                None,
                Vec::new(),
            );
        }
        assert_eq!(stages.entries.lock().unwrap().len(), STAGE_LIMIT);
        // Let the paused runtime run every expiry task before waking the assertion.
        tokio::time::sleep(STAGE_TTL + Duration::from_secs(1)).await;
        assert!(stages.entries.lock().unwrap().is_empty());
        response.primary.as_mut().unwrap().expires_at =
            Some(Utc::now() + chrono::Duration::seconds(2));
        PlayStages::insert(&state, caller(), &mut response, None, None, Vec::new());
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(
            stages
                .take(response.stage_id.as_ref().unwrap(), &caller())
                .is_err()
        );
    }

    #[tokio::test]
    async fn credits_stage_commits_once_through_http_and_rechecks_inventory() {
        let dir = tempfile::tempdir().unwrap();
        let (mut state, work) = test_brain(dir.path()).await;
        let resolver = Arc::new(MockResolver {
            mutating: false,
            delay: Duration::ZERO,
            calls: 0.into(),
            url: "https://cdn.example/staged",
        });
        Arc::get_mut(&mut state).unwrap().play_stages.resolver = Some(resolver.clone());
        state
            .db
            .upsert_alias(&velvet_proto::works::EntityAlias::new(
                "anilist", "anime", "42", work,
            ))
            .await
            .unwrap();
        let app = crate::http::create_router(state.clone()).layer(Extension(ConnectInfo(
            "127.0.0.1:1234".parse::<SocketAddr>().unwrap(),
        )));
        let (api, task) = server(app).await;
        let root = format!("{api}/api/v1/pins/{work}");
        let streams = format!("{api}/api/v1/streams");
        let client = reqwest::Client::new();
        let mut pack = json!({"provider_id":"realdebrid","info_hash":HASH,
            "numbering_scheme":"cour_relative","files":[
            {"file_idx":0,"file_path":"Pack/E01.mkv","byte_length":500}]});
        let installed: PinUpsertResponse = post_json(&client, &root, "upsert", &pack)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let credits = json!({"intent":"credits_window","cut":"default","target":{"unit_kind":"episode","unit":1}});
        let ordinary: Value = post_json(&client, &root, "resolve", &credits)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(ordinary.get("stage_id").is_none());
        let release = async |lease: &Value| {
            assert!(lease.is_string());
            assert_eq!(
                post_json(&client, &streams, "release", &json!({"lease_id":lease}))
                    .await
                    .status(),
                StatusCode::NO_CONTENT
            );
        };
        release(&ordinary["lease_id"]).await;
        // Without a direct peer there is no reusable handle or lingering route.
        let (unknown, unknown_task) = server(crate::http::create_router(state.clone())).await;
        let unscoped: Value = post_json(
            &client,
            &format!("{unknown}/api/v1/pins/{work}"),
            "resolve?stage_for_play=true",
            &credits,
        )
        .await
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
        assert!(unscoped.get("stage_id").is_none());
        assert!(unscoped.get("lease_id").is_none());
        unknown_task.abort();
        let stage = async || {
            let response = post_json(&client, &root, "resolve?stage_for_play=true", &credits)
                .await
                .error_for_status()
                .unwrap();
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-store"
            );
            let resolved: PinResolveResponse = response.json().await.unwrap();
            let request = json!({"media_id":"al:42","unit":1,"candidate":{
                "id":"fixture","provider":"scraper","raw_title":"fixture","seeders":1,
                "parsed":velvet_proto::ParsedRelease::default(),"optical_badge":"unknown",
                "filename":"/./Pack\\E01.mkv","size_bytes":500,"info_hash":HASH,
                "file_idx":0,"debrid_provider":"realdebrid","cached":true,"score":10},
                "confirm_pre_resolved":{"stage_id":resolved.stage_id.unwrap(),"work_id":work,
                "target":resolved.pin_hit.unit,"selection":resolved.pin_hit.selection()}});
            (request, json!(resolved.lease_id))
        };
        let rejected = async |req: &Value| {
            assert_eq!(
                post_json(&client, &streams, "play", req).await.status(),
                StatusCode::CONFLICT
            );
        };
        // Dropping a claimed stage before commit must free its provisional route.
        let (abandoned, _) = stage().await;
        let peer = "127.0.0.1".parse().unwrap();
        let caller = StageCaller {
            generation: state.plugins.provider_generation(),
            owner: None,
            viewer: crate::playhead::tv_viewer(&state, None),
            peer,
            origin: crate::debrid_play::RouteOrigin::Remote(Some(peer)),
        };
        let handle = abandoned["confirm_pre_resolved"]["stage_id"]
            .as_str()
            .unwrap();
        drop(state.play_stages.take(handle, &caller).ok().unwrap());
        assert!(
            state
                .preflight
                .debrid_routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Lan)
                .is_ok()
        );
        rejected(&abandoned).await;
        let (cancelled, lease) = stage().await;
        release(&lease).await;
        rejected(&cancelled).await;
        let (old, _) = stage().await;
        let (request, provisional) = stage().await;
        rejected(&old).await;
        assert_eq!(
            state.db.print_pin(work, WatchCut::Default).await.unwrap(),
            installed.inventory
        );
        let calls = resolver.calls.load(Ordering::Relaxed);
        let (a, b) = tokio::join!(
            post_json(&client, &streams, "play", &request),
            post_json(&client, &streams, "play", &request)
        );
        let (ok, other) = if a.status().is_success() {
            (a, b)
        } else {
            (b, a)
        };
        assert_eq!(other.status(), StatusCode::CONFLICT);
        let reply: Value = ok.error_for_status().unwrap().json().await.unwrap();
        assert_eq!(reply["direct_url"], resolver.url);
        assert_eq!(reply["headers"], json!([["X-Fixture", "synthetic"]]));
        let playhead = state
            .db
            .playhead_by_playback(reply["playback_id"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            playhead.key,
            velvet_db::PlayheadKey::for_media("household", "al:42", None, Some(1))
        );
        assert_ne!(reply["lease_id"], provisional);
        let bound: PinHit = serde_json::from_value(reply["pin_hit"].clone()).unwrap();
        assert_eq!(
            json!(bound.selection()),
            request["confirm_pre_resolved"]["selection"]
        );
        assert_eq!(bound.unit.unit, 1);
        assert_eq!(resolver.calls.load(Ordering::Relaxed), calls);
        release(&provisional).await;
        let routes = &state.preflight.debrid_routes;
        assert!(
            routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Lan)
                .is_err()
        );
        release(&reply["lease_id"]).await;
        assert!(
            routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Lan)
                .is_ok()
        );

        let (mut native, _) = stage().await;
        native["media_id"] = json!(format!("work:{work}"));
        native["season"] = json!(1);
        native["episode"] = json!(1);
        native["file_idx"] = json!(0);
        native["info_hash"] = json!(HASH);
        native["stream_id"] = json!("fixture");
        let played: Value = post_json(&client, &streams, "play", &native)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(played["pin_hit"]["pin"]["work_id"], work);
        release(&played["lease_id"]).await;

        for (key, value) in [
            ("debrid_provider", json!("premiumize")),
            ("filename", json!("Other/E01.mkv")),
            ("file_idx", json!(1)),
            ("size_bytes", json!(501)),
            ("info_hash", json!("a".repeat(40))),
            ("score", json!(0)),
            ("cached", json!(false)),
            ("veto", json!(1)),
            ("direct_url", json!("https://cdn.example/other")),
        ] {
            let (mut req, _) = stage().await;
            req["candidate"][key] = value;
            rejected(&req).await;
        }
        let (mut req, _) = stage().await;
        req["media_id"] = json!(format!("work:{}", work + 1));
        rejected(&req).await;
        let (mut wrong_selection, _) = stage().await;
        wrong_selection["confirm_pre_resolved"]["selection"]["revision"] = json!(999);
        rejected(&wrong_selection).await;
        let (mut wrong_target, _) = stage().await;
        wrong_target["confirm_pre_resolved"]["target"]["unit"] = json!(2);
        wrong_target["unit"] = json!(2);
        rejected(&wrong_target).await;
        let (stale, _) = stage().await;
        pack["expected"] = json!(installed.inventory.pin.revision);
        pack["release_group"] = json!("replacement");
        let updated: PinUpsertResponse = post_json(&client, &root, "upsert", &pack)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        rejected(&stale).await;
        let (mut quarantined, _) = stage().await;
        quarantined["media_id"] = json!(format!("work:{work}"));
        let report = json!({"from":"active","expected":updated.inventory.pin.revision,
            "file_idx":0,"reason":"inventory_mismatch"});
        post_json(&client, &root, "quarantine", &report)
            .await
            .error_for_status()
            .unwrap();
        rejected(&quarantined).await;
        assert!(
            routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Lan)
                .is_ok()
        );
        task.abort();
    }

    fn fixture_hit() -> PinHit {
        serde_json::from_value(json!({
            "pin":{"pin_id":1,"revision":0,"work_id":1,"info_hash":HASH,"provider_id":"premiumize",
                   "pinned_at":"2025-01-01T00:00:00Z","last_used_at":"2025-01-01T00:00:00Z"},
            "file":{"file_idx":0,"file_path":"Pack/E01.mkv","byte_length":500,"confidence":1.0,"state":"verified"},
            "unit":{"unit_kind":"episode","unit":1}
        })).unwrap()
    }

    #[tokio::test]
    async fn exact_playback_reports_cooldown_installed_during_permit_wait() {
        let (_dir, state) = crate::season::radar::tests::brain().await;
        tokio::time::pause();
        let hit = fixture_hit();
        let budget = &state.preflight.budget;
        let provider = hit.pin.spec.provider_id.as_str();
        let held = budget
            .acquire(
                &[provider],
                Priority::Interactive,
                budget.config().burst,
                Instant::now(),
            )
            .await
            .unwrap();
        let mut play = std::pin::pin!(exact_playback(&state, &hit, ExactMode::Resume));
        assert!(futures::poll!(&mut play).is_pending());
        budget.penalize(provider, Duration::from_secs(30));
        held.settle(0.);
        tokio::time::advance(Duration::from_millis(500)).await;
        let Err(err) = play.await else {
            panic!("expected cooldown")
        };
        let response = err.into_response();
        assert_eq!(response.headers()[header::RETRY_AFTER], "30");
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["code"], "PROVIDER_RATE_LIMITED");
        assert_eq!(json["retry_after"], 30);
    }

    struct MockResolver {
        mutating: bool,
        delay: Duration,
        calls: AtomicUsize,
        url: &'static str,
    }

    impl ExactResolver for MockResolver {
        fn mutates_account(&self) -> bool {
            self.mutating
        }

        fn resolve<'a>(&'a self, hit: &'a PinHit) -> BoxFuture<'a, Result<VerifiedUrl, ApiError>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(self.delay).await;
                Ok(VerifiedUrl {
                    identity: hit.identity(),
                    media: PinMedia::Direct(ResolvedPinUrl {
                        direct_url: self.url.into(),
                        provider_id: hit.pin.spec.provider_id.clone(),
                        headers: vec![("X-Fixture".into(), "synthetic".into())],
                        expires_at: Some(Utc::now() + chrono::Duration::minutes(1)),
                    }),
                    cleanup: None,
                })
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn hedge_is_deterministic_and_mutating_resolvers_never_run_in_background() {
        let hit = fixture_hit();
        let mutating = MockResolver {
            mutating: true,
            delay: Duration::ZERO,
            calls: 0.into(),
            url: "https://cdn.example/mutating",
        };
        let slow = MockResolver {
            mutating: false,
            delay: Duration::from_millis(145),
            calls: 0.into(),
            url: "https://cdn.example/slow",
        };
        let fast = MockResolver {
            mutating: false,
            delay: Duration::ZERO,
            calls: 0.into(),
            url: "https://cdn.example/fast",
        };
        assert!(
            hedged_exact(&hit, true, &mutating, Some(&fast))
                .await
                .is_err()
        );
        assert_eq!(mutating.calls.load(Ordering::Relaxed), 0);
        assert_eq!(fast.calls.load(Ordering::Relaxed), 0);
        let (winner, fallback, _) = hedged_exact(&hit, false, &mutating, Some(&fast))
            .await
            .ok()
            .unwrap();
        let PinMedia::Direct(winner) = winner else {
            panic!("expected direct winner");
        };
        assert_eq!(winner.direct_url, mutating.url);
        assert!(fallback.is_none());
        assert_eq!(fast.calls.load(Ordering::Relaxed), 0);
        let (winner, fallback, _) = hedged_exact(&hit, true, &slow, Some(&fast))
            .await
            .ok()
            .unwrap();
        let PinMedia::Direct(winner) = winner else {
            panic!("expected direct winner");
        };
        let Some(PinMedia::Direct(fallback)) = fallback else {
            panic!("expected direct fallback");
        };
        assert_eq!(winner.direct_url, fast.url);
        assert_eq!(fallback.direct_url, slow.url);
    }

    #[tokio::test]
    async fn enrolled_tv_owns_and_releases_its_print_pin_lease() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(
            BrainState::new(
                crate::config::BrainConfig {
                    data_dir: dir.path().to_owned(),
                    plugins_dir: dir.path().join("plugins"),
                    require_auth: true,
                    ..Default::default()
                },
                velvet_plugins::SecretConfig::default(),
            )
            .await
            .unwrap(),
        );
        let work = state
            .db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Pin Lease Fixture",
            ))
            .await
            .unwrap();
        let tv1_code = crate::identity::load_tv_pair_code(dir.path()).unwrap();
        let tv1 = state
            .exchange_pairing(
                "127.0.0.1".parse().unwrap(),
                &tv1_code,
                "TV 1",
                crate::EnrolledRole::Tv("tv-1".into()),
            )
            .await
            .unwrap();
        let tv2_code = crate::identity::load_tv_pair_code(dir.path()).unwrap();
        let tv2 = state
            .exchange_pairing(
                "127.0.0.1".parse().unwrap(),
                &tv2_code,
                "TV 2",
                crate::EnrolledRole::Tv("tv-2".into()),
            )
            .await
            .unwrap();
        let (origin, task) = server(crate::http::create_router(state.clone())).await;
        let client = reqwest::Client::new();

        // Upsert a single-IP Real-Debrid print pin on the work.
        let pack = json!({
            "provider_id": "realdebrid",
            "info_hash": HASH,
            "numbering_scheme": "cour_relative",
            "files": [{"file_idx": 0, "file_path": "Pack/E01.mkv", "byte_length": 500}]
        });
        let upserted = client
            .post(format!("{origin}/api/v1/pins/{work}/upsert"))
            .bearer_auth(&tv1)
            .json(&pack)
            .send()
            .await
            .unwrap();
        assert_eq!(upserted.status(), StatusCode::OK);

        // Resolve the print pin as enrolled tv-1 (committing a single-IP Real-Debrid lease owned by tv:tv-1).
        let mock = MockResolver {
            mutating: false,
            delay: Duration::ZERO,
            calls: 0.into(),
            url: "https://cdn.example/pin.mkv",
        };
        let resolved = resolve_pin_with(
            &state,
            work,
            PinResolveRequest::CreditsWindow {
                cut: WatchCut::Default,
                target: PinUnit {
                    unit_kind: UnitKind::Episode,
                    season_num: None,
                    unit: 1,
                },
            },
            true,
            Some("192.168.1.20".parse().unwrap()),
            Some("tv:tv-1"),
            "tv:tv-1",
            &origin,
            Some(&mock),
        )
        .await
        .ok()
        .unwrap();
        let lease_id: Uuid = resolved
            .response
            .lease_id
            .expect("single-IP pin resolve must commit a lease")
            .parse()
            .unwrap();
        assert!(
            state
                .preflight
                .debrid_routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Remote(None))
                .is_err(),
            "active pin lease blocks conflicting remote route"
        );

        // Another enrolled TV (tv-2) cannot release tv-1's print-pin lease.
        assert_eq!(
            client
                .post(format!("{origin}/api/v1/streams/release"))
                .bearer_auth(&tv2)
                .json(&json!({ "lease_id": lease_id }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        assert!(
            state
                .preflight
                .debrid_routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Remote(None))
                .is_err(),
            "other enrolled TV must not release tv-1's print-pin lease"
        );

        // Owning enrolled TV (tv-1) CAN release its own print-pin lease.
        assert_eq!(
            client
                .post(format!("{origin}/api/v1/streams/release"))
                .bearer_auth(&tv1)
                .json(&json!({ "lease_id": lease_id }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        assert!(
            state
                .preflight
                .debrid_routes
                .reserve("realdebrid", crate::debrid_play::RouteOrigin::Remote(None))
                .is_ok(),
            "owning enrolled TV must be able to release its print-pin lease"
        );
        task.abort();
    }
}
