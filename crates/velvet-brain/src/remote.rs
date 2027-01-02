use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{Notify, mpsc, watch};
use uuid::Uuid;
use velvet_proto::{
    ConnectedDeviceSummary, DeviceProfile, DeviceTelemetry, EffectiveDeviceProfile, PlaybackBuffer,
    RemoteEvent,
};

/// Why a live `/ws/remote` socket ended. First reason wins so writer and reader
/// halves agree on the close frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WsEnd {
    WriterGone,
    PeerClosed,
    Silent,
    Slow,
    Replaced,
    NotOwner,
    Unavailable,
}

impl WsEnd {
    pub(crate) fn close_frame_parts(self) -> Option<(u16, &'static str)> {
        match self {
            Self::Unavailable => Some((1013, "device_unavailable")),
            Self::Slow => Some((1013, "slow_client")),
            Self::NotOwner => Some((1008, "not_device_owner")),
            Self::Replaced => Some((4001, "replaced_by_reconnect")),
            Self::WriterGone | Self::PeerClosed | Self::Silent => None,
        }
    }
}

/// Per-connection coordination shared between [`RemoteHub`] and `remote_socket`.
pub(crate) struct ConnCtl {
    end: watch::Sender<Option<WsEnd>>,
    inbound: watch::Sender<u64>,
    probe: Notify,
    has_socket: bool,
}

impl ConnCtl {
    pub(crate) fn new(has_socket: bool) -> Self {
        Self {
            end: watch::channel(None).0,
            inbound: watch::channel(0).0,
            probe: Notify::new(),
            has_socket,
        }
    }

    pub(crate) fn request_end(&self, reason: WsEnd) {
        self.end.send_if_modified(|cur| {
            if cur.is_none() {
                *cur = Some(reason);
                true
            } else {
                false
            }
        });
    }

    pub(crate) fn end_reason(&self) -> Option<WsEnd> {
        *self.end.borrow()
    }

    pub(crate) fn subscribe_end(&self) -> watch::Receiver<Option<WsEnd>> {
        self.end.subscribe()
    }

    pub(crate) fn note_inbound(&self) {
        self.inbound.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub(crate) fn subscribe_inbound(&self) -> watch::Receiver<u64> {
        self.inbound.subscribe()
    }

    pub(crate) fn trigger_probe(&self) {
        self.probe.notify_one();
    }

    pub(crate) async fn notified_probe(&self) {
        self.probe.notified().await;
    }

    pub(crate) fn has_socket(&self) -> bool {
        self.has_socket
    }
}

/// Ownership replacement policy when claiming a `device_id` on `/ws/remote`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeviceReplaceMode {
    /// Never displace a live owner (default).
    Exclusive,
    /// Authenticated device-bound TV token proved ownership of this exact ID:
    /// atomically replace any existing connection.
    ReplaceAny,
    /// Open-LAN recovery after proving a specific incumbent connection is silent:
    /// atomically replace only if the current owner is still that exact UUID.
    ReplaceOwner(Uuid),
}

/// Per-connection outbound queue depth; a client that falls this far behind
/// is evicted instead of growing memory without bound.
pub const CONNECTION_QUEUE: usize = 64;
/// Maximum simultaneous WebSocket clients.
pub const MAX_CONNECTIONS: usize = 32;
pub const MAX_DEVICES: usize = 128;

pub(crate) fn valid_device_field(value: &str) -> bool {
    value.len() <= 128 && !value.trim().is_empty() && !value.chars().any(char::is_control)
}

pub(crate) fn valid_device_profile(profile: &DeviceProfile) -> bool {
    [&profile.device_id, &profile.name, &profile.model]
        .into_iter()
        .all(|value| valid_device_field(value))
}

fn clamp_opt_string(value: &mut Option<String>, max_bytes: usize) {
    if let Some(text) = value.as_mut()
        && text.len() > max_bytes
    {
        text.truncate(text.floor_char_boundary(max_bytes));
    }
}

fn clamp_telemetry(telemetry: &mut DeviceTelemetry) {
    clamp_opt_string(&mut telemetry.video_codec, 128);
    clamp_opt_string(&mut telemetry.audio_codec, 128);
    clamp_opt_string(&mut telemetry.audio_output, 64);
    clamp_opt_string(&mut telemetry.last_error, 512);
}

struct SeverChannel(tokio::sync::watch::Sender<bool>);

impl Default for SeverChannel {
    fn default() -> Self {
        Self(tokio::sync::watch::channel(false).0)
    }
}

type PlanBaseline = (u64, Option<String>);

#[derive(Clone, Default)]
pub struct RemoteHub {
    inner: Arc<Mutex<HubInner>>,
    /// Fires on every device-list change (plan commits wait on it for confirmation).
    changed: Arc<tokio::sync::Notify>,
    /// One commit at a time per device: a second plan for the same TV re-checks the room
    /// only after the first one's dispatch settled.
    commit_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// Shutdown sever signal for upgraded WebSocket tasks even while awaiting non-I/O work.
    sever: Arc<SeverChannel>,
    /// `(before_rev, before_playback_id)` captured right before dispatching each Play/Throw
    /// plan so `GET /plans/{id}` reconciliation requires a genuinely new playback/revision.
    plan_baselines: Arc<Mutex<HashMap<String, PlanBaseline>>>,
    /// Fires when a TV's viewer or default may have changed, so the stored copy is brought
    /// up to date (see [`crate::profiles::store_active`]).
    audience_changed: Arc<tokio::sync::Notify>,
    /// Counts those changes, and how many of them the stored copy has caught up with.
    audience_rev: Arc<AtomicU64>,
    audience_stored_rev: Arc<AtomicU64>,
    /// Held from reading the rooms to storing them, so an older reading never lands last.
    pub(crate) audience_store: Arc<tokio::sync::Mutex<()>>,
}

/// Who a TV was explicitly switched to. A TV on its default has none.
pub(crate) struct ActiveChoice {
    pub device: String,
    pub viewer: String,
    pub default: String,
    pub set_at: chrono::DateTime<chrono::Local>,
}

#[derive(Default)]
struct HubInner {
    connections: HashMap<Uuid, ConnectionEntry>,
    devices: HashMap<String, DeviceEntry>,
    /// Highest `room_rev` of any removed device. New rows start here, so a list built before a
    /// removal never outranks the same ID registering again.
    removed_room_rev: u64,
    /// The Brain is stopping. TVs drop because of that, not because they went to sleep.
    stopping: bool,
}

struct ConnectionEntry {
    tx: mpsc::Sender<String>,
    device_id: Option<String>,
    ctl: Arc<ConnCtl>,
}

#[derive(Clone)]
struct DeviceEntry {
    summary: ConnectedDeviceSummary,
    connection_id: Option<Uuid>,
    /// Registration makes the TV reachable. Only a state report confirms playback or idle.
    reported_at: Option<Instant>,
    /// When Tonight's audience was chosen (it decays at the next 4 AM).
    audience_set: Option<chrono::DateTime<chrono::Local>>,
    /// Who was watching before the Brain restarted, and since when. Waits for the TV to
    /// reconnect: until then the room is on its default like any other offline TV.
    pending_restore: Option<(velvet_proto::Audience, chrono::DateTime<chrono::Local>)>,
    default_audience: Option<velvet_proto::Audience>,
    /// Only the legacy, mid-play Guest switch suppresses an existing lease.
    guest_muted: Option<String>,
}

/// Only the fields usable by a matching, live playback. The decoder's
/// `updated_at` can stay constant for hours, so age samples by receipt.
#[derive(Clone, Copy)]
pub(crate) struct PlaybackSample {
    pub at: Instant,
    pub duration_secs: f64,
    pub paused: bool,
    pub buffer: Option<PlaybackBuffer>,
}

/// First state of an accepted playback, with the viewer captured while
/// holding the same lock that checked the reporting connection.
pub(crate) struct TvStart {
    pub device: String,
    pub viewer: Option<String>,
    pub playing: velvet_proto::NowPlayingState,
}

impl DeviceEntry {
    /// A temporary Everyone override is stored as a timestamp with no
    /// audience object. Sleeping still changes rooms with a named default.
    fn reset_audience(&mut self) {
        if self.audience_set.take().is_some() {
            self.summary.room_rev = self.summary.room_rev.wrapping_add(1).max(1);
        }
        self.summary.audience = None;
        self.pending_restore = None;
        self.guest_muted = None;
    }

    /// The TV is back: give it the viewer it had before the restart, unless 4 AM passed
    /// meanwhile. Returns whether the viewer lapsed.
    fn resume_audience(&mut self, now: chrono::DateTime<chrono::Local>) -> bool {
        let Some((audience, set_at)) = self.pending_restore.take() else {
            return false;
        };
        if audience_expired(set_at, now) {
            return true;
        }
        self.summary.audience =
            (audience.kind != velvet_proto::AudienceKind::Everyone).then_some(audience);
        self.audience_set = Some(set_at);
        false
    }

    /// Allow a little slack around Android's one-second playback tick
    /// and ten-second paused heartbeat. Use the same freshness rule for
    /// diagnostics and read-ahead, independent of the device clock.
    fn fresh_playback(&self) -> Option<(&str, PlaybackSample)> {
        self.connection_id?;
        let playing = self.summary.now_playing.as_ref()?;
        let id = playing.playback_id.as_deref().filter(|s| !s.is_empty())?;
        let at = self.reported_at?;
        let age = tokio::time::Instant::now()
            .into_std()
            .saturating_duration_since(at);
        let ttl = std::time::Duration::from_secs(if playing.paused { 12 } else { 4 });
        (age <= ttl).then(|| {
            (
                id,
                PlaybackSample {
                    at,
                    duration_secs: playing.duration_secs,
                    paused: playing.paused,
                    buffer: self.summary.telemetry.as_ref().and_then(|t| t.buffer),
                },
            )
        })
    }

    /// The summary as every screen sees it (an audience only counts while it has a time and
    /// its TV is connected).
    fn live_summary(&self) -> ConnectedDeviceSummary {
        let mut summary = self.summary.clone();
        if self.audience_set.is_none() || self.connection_id.is_none() {
            summary.audience.clone_from(&self.default_audience);
        }
        if let Some(t) = &mut summary.telemetry
            && t.buffer.is_some()
            && self.fresh_playback().is_none()
        {
            t.buffer = None;
        }
        summary
    }

    /// Materialize the 4 AM decay: an audience whose boundary passed is cleared *and* the
    /// room's revision moves, so a plan made under the old audience is stale even when
    /// nobody waited for the sweep. Returns whether it decayed.
    fn decay(&mut self, now: chrono::DateTime<chrono::Local>) -> bool {
        // Nobody sees a viewer that is still waiting for its TV, so the room itself stays put.
        let dropped = self
            .pending_restore
            .take_if(|(_, set_at)| audience_expired(*set_at, now))
            .is_some();
        match self.audience_set {
            // Old Tonight names retain their 4 AM behavior. Never force a
            // profile transition during a modern viewer or Guest session.
            Some(set)
                if audience_expired(set, now)
                    && (self.summary.now_playing.is_none()
                        || self.summary.audience.as_ref().is_some_and(|a| {
                            a.kind == velvet_proto::AudienceKind::Viewer && a.profile_id.is_none()
                        })) =>
            {
                self.reset_audience();
                true
            }
            _ => dropped,
        }
    }
}

/// Tonight's audience set at `set` has lapsed by `now`: a 4 AM boundary passed.
pub(crate) fn audience_expired(
    set: chrono::DateTime<chrono::Local>,
    now: chrono::DateTime<chrono::Local>,
) -> bool {
    use chrono::{Duration, NaiveTime, TimeZone};
    let four = NaiveTime::from_hms_opt(4, 0, 0).expect("valid time");
    let mut boundary = set.date_naive().and_time(four);
    if set.naive_local() >= boundary {
        boundary += Duration::days(1);
    }
    match chrono::Local.from_local_datetime(&boundary).earliest() {
        Some(boundary) => now >= boundary,
        None => now.naive_local() >= boundary,
    }
}

impl RemoteHub {
    /// Register a new client, or `None` when [`MAX_CONNECTIONS`] are open.
    pub fn connect(&self) -> Option<(Uuid, mpsc::Receiver<String>)> {
        self.connect_inner(false).map(|(id, rx, _)| (id, rx))
    }

    /// Register a real `/ws/remote` socket with per-connection lifecycle and probe control.
    pub(crate) fn connect_socket(&self) -> Option<(Uuid, mpsc::Receiver<String>, Arc<ConnCtl>)> {
        self.connect_inner(true)
    }

    fn connect_inner(
        &self,
        has_socket: bool,
    ) -> Option<(Uuid, mpsc::Receiver<String>, Arc<ConnCtl>)> {
        let (tx, rx) = mpsc::channel(CONNECTION_QUEUE);
        let id = Uuid::new_v4();
        let ctl = Arc::new(ConnCtl::new(has_socket));
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.connections.len() >= MAX_CONNECTIONS {
                return None;
            }
            inner.connections.insert(
                id,
                ConnectionEntry {
                    tx,
                    device_id: None,
                    ctl: Arc::clone(&ctl),
                },
            );
        }
        let snapshot = self.device_list_message();
        self.send_to_connection(id, snapshot);
        Some((id, rx, ctl))
    }

    pub fn connection_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .connections
            .len()
    }

    /// Number of currently connected registered TV sockets.
    pub(crate) fn registered_tv_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .connections
            .values()
            .filter(|c| c.device_id.is_some())
            .count()
    }

    /// Notify registered TVs of a Brain WAN connectivity transition.
    pub(crate) fn broadcast_wan_connectivity(&self, wan_online: bool) {
        if let Ok(message) = serde_json::to_string(&RemoteEvent::BrainConnectivity { wan_online }) {
            self.broadcast_where(message, |c| c.device_id.is_some());
        }
    }

    /// Send the current WAN state to one newly registered TV socket.
    pub(crate) fn send_wan_connectivity(&self, connection_id: Uuid, wan_online: bool) {
        if let Ok(message) = serde_json::to_string(&RemoteEvent::BrainConnectivity { wan_online }) {
            self.send_to_connection(connection_id, message);
        }
    }

    pub fn sever_rx(&self) -> tokio::sync::watch::Receiver<bool> {
        self.sever.0.subscribe()
    }

    /// From here on a TV that disconnects keeps its viewer, for the next start to restore.
    /// Shares the lock with [`Self::disconnect`], so each drop is clearly one or the other.
    pub(crate) fn begin_shutdown(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stopping = true;
    }

    pub fn sever_all(&self) {
        self.begin_shutdown();
        self.sever.0.send_replace(true);
    }

    pub fn remember_plan_baseline(
        &self,
        plan_id: &str,
        before_rev: u64,
        before_playback: Option<String>,
    ) {
        let mut map = self
            .plan_baselines
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if map.len() >= 256 && !map.contains_key(plan_id) {
            map.clear();
        }
        map.insert(plan_id.to_string(), (before_rev, before_playback));
    }

    pub fn plan_baseline(&self, plan_id: &str) -> Option<(u64, Option<String>)> {
        self.plan_baselines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(plan_id)
            .cloned()
    }

    /// Returns whether this put a TV to sleep, which ends its viewer's turn. The caller then
    /// stores that before anything else, so a crash can't bring the viewer back (see
    /// [`crate::profiles::settle_active`]).
    pub fn disconnect(&self, connection_id: Uuid) -> bool {
        let (device_id, slept) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let stopping = inner.stopping;
            let device_id = inner
                .connections
                .remove(&connection_id)
                .and_then(|entry| entry.device_id);
            let mut slept = false;
            if let Some(device_id) = &device_id
                && let Some(device) = inner.devices.get_mut(device_id)
                && device.connection_id == Some(connection_id)
            {
                device.connection_id = None;
                device.summary.online = false;
                if let Some(t) = &mut device.summary.telemetry {
                    t.buffer = None;
                }
                if !stopping {
                    device.reset_audience();
                    slept = true;
                }
            }
            (device_id, slept)
        };
        if device_id.is_some() {
            self.rooms_changed();
        }
        slept
    }

    pub fn handle_event(&self, source: Uuid, event: RemoteEvent) {
        self.handle_event_with_start(source, event);
    }

    pub(crate) fn handle_event_with_start(
        &self,
        source: Uuid,
        event: RemoteEvent,
    ) -> Option<TvStart> {
        let mut start = None;
        match event {
            RemoteEvent::RegisterDevice { profile } => {
                self.register_device(source, profile);
            }
            RemoteEvent::DeviceState {
                device_id,
                device_name,
                screen,
                now_playing,
                telemetry,
            } => {
                let changed = {
                    let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    if !valid_device_field(&device_name) {
                        return None;
                    }
                    // State is accepted only from the connection that registered
                    // this device ID; it never creates or claims a route.
                    let entry = inner.devices.get_mut(&device_id)?;
                    if entry.connection_id != Some(source) {
                        return None;
                    }
                    let before = entry.summary.clone();
                    let first_report = entry.reported_at.is_none();
                    entry.reported_at = Some(tokio::time::Instant::now().into_std());
                    let play_changed = before.now_playing.as_ref().map(playback_identity)
                        != now_playing.as_ref().map(playback_identity);
                    let room_moved =
                        before.screen.as_deref().unwrap_or_default() != screen || play_changed;
                    if play_changed && let Some(playing) = &now_playing {
                        let audience = if entry.audience_set.is_some() {
                            before.audience.as_ref()
                        } else {
                            entry.default_audience.as_ref()
                        };
                        start = Some(TvStart {
                            device: device_id,
                            viewer: audience.cloned().unwrap_or_default().viewer_id(),
                            playing: playing.clone(),
                        });
                    }
                    if entry.summary.profile.is_none() {
                        entry.summary.name = device_name;
                    }
                    if let Some(mut telemetry) = telemetry {
                        clamp_telemetry(&mut telemetry);
                        if now_playing.is_none() {
                            telemetry.buffer = None;
                        }
                        telemetry.updated_at.get_or_insert_with(chrono::Utc::now);
                        entry.summary.telemetry = Some(telemetry);
                    } else if let Some(t) = &mut entry.summary.telemetry {
                        // Keep the last decoder failure, never reuse a previous heartbeat.
                        t.buffer = None;
                    }
                    entry.summary.online = true;
                    entry.summary.now_playing = now_playing;
                    entry.summary.screen = Some(screen).filter(|s| !s.is_empty());
                    if room_moved {
                        entry.summary.room_rev = entry.summary.room_rev.wrapping_add(1).max(1);
                    }
                    // TVs report state on every screen change and playback
                    // tick; only fan out a device list when it changed.
                    first_report || before != entry.summary
                };
                if changed {
                    self.broadcast_device_list();
                }
            }
            RemoteEvent::PlaybackFailed {
                ref device_id,
                ref code,
            } => {
                if code == "TORBOX_MONTHLY_LIMIT"
                    && self
                        .inner
                        .lock()
                        .unwrap()
                        .devices
                        .get(device_id)
                        .is_some_and(|device| device.connection_id == Some(source))
                    && let Ok(message) = serde_json::to_string(&event)
                {
                    self.broadcast_where(message, |connection| connection.device_id.is_none());
                }
            }
            RemoteEvent::DeviceList { .. } => {
                self.send_to_connection(source, self.device_list_message());
            }
            RemoteEvent::HistoryRemoved { .. } => {}
            RemoteEvent::SavedChanged { .. } => {}
            RemoteEvent::BrainConnectivity { .. } => {}
            targeted => {
                if let Some(target) = target_device_id(&targeted) {
                    self.send_to_device(target, &targeted);
                }
            }
        }
        start
    }

    pub fn can_claim_device(&self, connection_id: Uuid, device_id: &str) -> bool {
        self.can_claim_device_with_mode(connection_id, device_id, DeviceReplaceMode::Exclusive)
    }

    pub(crate) fn can_claim_device_with_mode(
        &self,
        connection_id: Uuid,
        device_id: &str,
        mode: DeviceReplaceMode,
    ) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .can_claim_device_with_mode(connection_id, device_id, mode)
    }

    /// Snapshot the current owning connection of `device_id`, if any.
    pub(crate) fn device_owner(&self, device_id: &str) -> Option<(Uuid, Arc<ConnCtl>)> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let owner_id = inner.devices.get(device_id)?.connection_id?;
        let ctl = Arc::clone(&inner.connections.get(&owner_id)?.ctl);
        Some((owner_id, ctl))
    }

    /// Challenge an incumbent Open-LAN socket with a Ping and wait up to `timeout`
    /// for any inbound frame (including Pong). Returns `true` only if `expected_owner`
    /// is a real socket that stayed silent or ended before the deadline.
    pub(crate) async fn probe_owner_silent(
        &self,
        device_id: &str,
        expected_owner: Uuid,
        timeout: Duration,
    ) -> bool {
        let Some((owner_id, ctl)) = self.device_owner(device_id) else {
            return false;
        };
        if owner_id != expected_owner || !ctl.has_socket() {
            return false;
        }
        if ctl.end_reason().is_some() {
            return true;
        }
        let mut inbound_rx = ctl.subscribe_inbound();
        let mut end_rx = ctl.subscribe_end();
        ctl.trigger_probe();
        tokio::time::timeout(timeout, async {
            tokio::select! {
                changed = inbound_rx.changed() => {
                    // Any inbound frame (Pong/Text/etc.) proves the incumbent is live;
                    // a closed watch channel means the socket already dropped.
                    changed.is_err()
                }
                ended = end_rx.wait_for(|e| e.is_some()) => {
                    let _ = ended;
                    true
                }
            }
        })
        .await
        .unwrap_or(true)
    }

    pub(crate) fn can_add_device(&self, device_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .can_add_device(device_id)
    }

    pub(crate) fn device_is_online(&self, device_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .devices
            .get(device_id)
            .is_some_and(|device| device.connection_id.is_some())
    }

    pub fn register_device(
        &self,
        connection_id: Uuid,
        profile: impl Into<EffectiveDeviceProfile>,
    ) -> bool {
        self.register_device_with_mode(connection_id, profile, DeviceReplaceMode::Exclusive)
    }

    /// Claim `profile.device_id` for `connection_id`, optionally atomically replacing a
    /// stale incumbent under one lock without an offline flicker or audience reset.
    ///
    /// The connection alone gets a `device_registered` acknowledgement, queued under that same
    /// lock: every `device_list` built from the new row reaches it later, and one built earlier
    /// carries an older `room_rev` even if it is delivered afterwards.
    pub(crate) fn register_device_with_mode(
        &self,
        connection_id: Uuid,
        profile: impl Into<EffectiveDeviceProfile>,
        mode: DeviceReplaceMode,
    ) -> bool {
        let EffectiveDeviceProfile {
            profile,
            dolby_vision_override,
        } = profile.into();
        let (displaced_entry, acknowledged, lapsed) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !valid_device_profile(&profile)
                || !inner.can_claim_device_with_mode(connection_id, &profile.device_id, mode)
            {
                return false;
            }
            let displaced = inner
                .devices
                .get(&profile.device_id)
                .and_then(|d| d.connection_id)
                .filter(|&old| old != connection_id)
                .and_then(|old| inner.connections.remove(&old));
            let connection = inner.connections.get_mut(&connection_id).unwrap();
            connection
                .device_id
                .get_or_insert_with(|| profile.device_id.clone());
            let tx = connection.tx.clone();
            let entry = upsert_profile(&mut inner, profile, dolby_vision_override);
            if entry.connection_id != Some(connection_id) {
                entry.reported_at = None;
                entry.summary.screen = None;
                entry.summary.now_playing = None;
                entry.summary.telemetry = None;
            }
            let lapsed = entry.resume_audience(chrono::Local::now());
            entry.summary.online = true;
            entry.summary.room_rev = entry.summary.room_rev.wrapping_add(1).max(1);
            entry.connection_id = Some(connection_id);
            let acknowledged = tx.try_send(device_registered_message(&entry.summary));
            (displaced, acknowledged, lapsed)
        };
        if lapsed {
            self.audience_touched();
        }
        if let Some(old_entry) = displaced_entry {
            // Signal Replaced BEFORE dropping old_entry.tx so the writer never races
            // with channel closure (WriterGone) and always emits close code 4001.
            old_entry.ctl.request_end(WsEnd::Replaced);
            drop(old_entry);
        }
        if let Err(TrySendError::Full(_)) = acknowledged {
            self.evict(connection_id);
        }
        self.broadcast_device_list();
        true
    }

    /// One device's live summary. A read past 4 AM decays a lapsed audience first (room
    /// revision bumped, every screen told), never just hides it.
    pub fn device(&self, device_id: &str) -> Option<ConnectedDeviceSummary> {
        self.device_summary(device_id, false)
    }

    pub(crate) fn playback_sample(
        &self,
        device_id: &str,
        playback_id: &str,
    ) -> Option<PlaybackSample> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (id, sample) = inner.devices.get(device_id)?.fresh_playback()?;
        (id == playback_id).then_some(sample)
    }

    /// An empty summary before the first report cannot confirm a Stop.
    pub(crate) fn reported_device(&self, device_id: &str) -> Option<ConnectedDeviceSummary> {
        self.device_summary(device_id, true)
    }

    fn device_summary(
        &self,
        device_id: &str,
        require_report: bool,
    ) -> Option<ConnectedDeviceSummary> {
        let (summary, decayed) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let device = inner.devices.get_mut(device_id)?;
            if require_report && (device.connection_id.is_none() || device.reported_at.is_none()) {
                return None;
            }
            let decayed = device.decay(chrono::Local::now());
            (device.live_summary(), decayed)
        };
        if decayed {
            self.rooms_changed();
        }
        Some(summary)
    }

    pub(crate) fn default_audience(&self, device: &str) -> velvet_proto::Audience {
        self.inner
            .lock()
            .unwrap()
            .devices
            .get(device)
            .and_then(|d| d.default_audience.clone())
            .unwrap_or_default()
    }

    /// A new default takes effect the next time the room wakes or expires.
    /// Never move an in-progress play to a different viewer.
    pub(crate) fn set_default_audience(&self, device: &str, audience: velvet_proto::Audience) {
        {
            let mut hub = self.inner.lock().unwrap();
            let Some(entry) = hub.devices.get_mut(device) else {
                return;
            };
            let new = (audience.kind != velvet_proto::AudienceKind::Everyone).then_some(audience);
            if entry.default_audience == new {
                return;
            }
            if entry.connection_id.is_some() && entry.audience_set.is_none() {
                entry.summary.audience.clone_from(&entry.default_audience);
                entry.audience_set = Some(chrono::Local::now());
            }
            // A viewer from before a restart is no reason to wake up as anyone else.
            entry.pending_restore = None;
            entry.default_audience = new;
            entry.summary.room_rev = entry.summary.room_rev.wrapping_add(1).max(1);
        }
        self.rooms_changed();
    }

    /// Remember who was watching before the Brain restarted, for when the TV reconnects.
    pub(crate) fn restore_audience(
        &self,
        device: &str,
        audience: velvet_proto::Audience,
        set_at: chrono::DateTime<chrono::Local>,
    ) {
        let mut hub = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = hub
            .devices
            .get_mut(device)
            .filter(|entry| entry.connection_id.is_none())
        {
            entry.pending_restore = Some((audience, set_at));
        }
    }

    /// `choice` may no longer come back by itself. Does nothing once its TV reconnected:
    /// tonight's choice itself stands. Returns whether it was still waiting.
    pub(crate) fn forget_restore(&self, choice: &ActiveChoice) -> bool {
        let mut hub = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        hub.devices.get_mut(&choice.device).is_some_and(|entry| {
            entry
                .pending_restore
                .take_if(|(audience, set_at)| {
                    *set_at == choice.set_at
                        && crate::profiles::viewer_for(audience) == choice.viewer
                })
                .is_some()
        })
    }

    /// Every TV with a viewer other than by default, awake or waiting to be restored.
    pub(crate) fn active_choices(&self) -> Vec<ActiveChoice> {
        let viewer = |audience: &Option<velvet_proto::Audience>| {
            crate::profiles::viewer_for(&audience.clone().unwrap_or_default())
        };
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .devices
            .iter()
            .filter_map(|(device, entry)| {
                let (chosen, set_at) = match &entry.pending_restore {
                    Some((audience, set_at)) => (crate::profiles::viewer_for(audience), *set_at),
                    None => (viewer(&entry.summary.audience), entry.audience_set?),
                };
                Some(ActiveChoice {
                    device: device.clone(),
                    viewer: chosen,
                    default: viewer(&entry.default_audience),
                    set_at,
                })
            })
            .collect()
    }

    /// A TV's viewer, default or presence changed: tell every screen and store the choice.
    fn rooms_changed(&self) {
        self.audience_touched();
        self.broadcast_device_list();
    }

    /// The stored choices may no longer match the rooms.
    pub(crate) fn audience_touched(&self) {
        self.audience_rev.fetch_add(1, Ordering::SeqCst);
        self.audience_changed.notify_one();
    }

    /// Read before the rooms are, for [`Self::audience_stored`].
    pub(crate) fn audience_rev(&self) -> u64 {
        self.audience_rev.load(Ordering::SeqCst)
    }

    /// Every change up to `rev` is stored.
    pub(crate) fn audience_stored(&self, rev: u64) {
        self.audience_stored_rev.fetch_max(rev, Ordering::SeqCst);
    }

    pub(crate) fn audience_unstored(&self) -> bool {
        self.audience_stored_rev.load(Ordering::SeqCst) < self.audience_rev()
    }

    pub(crate) async fn audience_change(&self) {
        self.audience_changed.notified().await;
    }

    pub(crate) fn replace_profile(
        &self,
        id: &str,
        profile: Option<&velvet_proto::profiles::Profile>,
    ) {
        {
            let mut inner = self.inner.lock().unwrap();
            for entry in inner.devices.values_mut() {
                if let Some((audience, _)) = &mut entry.pending_restore
                    && crate::profiles::viewer_for(audience) == id
                {
                    match profile {
                        Some(profile) => *audience = profile.audience(),
                        None => entry.pending_restore = None,
                    }
                }
                // As with a new default, nobody from before a restart comes back over it.
                if profile.is_none()
                    && entry
                        .default_audience
                        .as_ref()
                        .is_some_and(|a| crate::profiles::viewer_for(a) == id)
                {
                    entry.pending_restore = None;
                }
                let mut changed = false;
                for value in [&mut entry.summary.audience, &mut entry.default_audience] {
                    if value
                        .as_ref()
                        .is_some_and(|a| crate::profiles::viewer_for(a) == id)
                    {
                        *value = profile.map(|p| p.audience());
                        changed = true;
                    }
                }
                if changed {
                    if profile.is_none() && entry.summary.audience.is_none() {
                        entry.audience_set = None;
                    }
                    entry.summary.room_rev = entry.summary.room_rev.wrapping_add(1).max(1);
                }
            }
        }
        self.rooms_changed();
    }

    pub(crate) fn muted_by_guest(&self, tv: &str, id: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .devices
            .get(tv)
            .and_then(|d| d.guest_muted.as_deref())
            == Some(id)
    }

    pub(crate) fn switch_if_idle(
        &self,
        device: &str,
        expected: &str,
        audience: velvet_proto::Audience,
    ) -> bool {
        self.change_audience(device, audience, Some(expected))
    }

    /// Set Tonight's audience on a connected TV (`Everyone` clears it). `false` when the
    /// TV is not connected: an audience only lives while its TV is awake.
    pub fn set_audience(&self, device_id: &str, audience: velvet_proto::Audience) -> bool {
        self.change_audience(device_id, audience, None)
    }
    fn change_audience(
        &self,
        device_id: &str,
        audience: velvet_proto::Audience,
        expected: Option<&str>,
    ) -> bool {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(device) = inner
                .devices
                .get_mut(device_id)
                .filter(|d| d.connection_id.is_some())
            else {
                return false;
            };
            let decayed = device.decay(chrono::Local::now());
            let before = device.live_summary().audience;
            if let Some(expected) = expected
                && (device.summary.now_playing.is_some()
                    || crate::profiles::viewer_for(&before.clone().unwrap_or_default()) != expected)
            {
                drop(inner);
                if decayed {
                    self.rooms_changed();
                }
                return false;
            }
            device.guest_muted =
                if expected.is_none() && audience.kind == velvet_proto::AudienceKind::Guest {
                    device
                        .summary
                        .now_playing
                        .as_ref()
                        .and_then(|p| p.playback_id.clone())
                } else {
                    None
                };
            // A caught session can carry the pre-rename label. A saved
            // viewer's ID is stable. Only the roster updates their name.
            let choice = if audience.profile_id.is_some()
                && before
                    .as_ref()
                    .is_some_and(|v| v.profile_id == audience.profile_id)
            {
                before.clone()
            } else {
                (audience.kind != velvet_proto::AudienceKind::Everyone).then_some(audience)
            };
            // A Throw back to the same viewer continues the original session.
            // A paused TV can still owe its 4 AM reset when that play ends.
            if choice != before {
                device.audience_set = (choice != device.default_audience).then(chrono::Local::now);
            }
            device.summary.audience = choice;
            // Whose history a play lands in is part of the room: a plan made before the
            // audience changed is stale.
            if device.live_summary().audience != before {
                device.summary.room_rev = device.summary.room_rev.wrapping_add(1).max(1);
            }
        }
        self.rooms_changed();
        true
    }

    /// Decay every audience whose 4 AM boundary passed, bumping each room's revision and
    /// telling every screen (so no phone stays on "Guest night"). Returns how many decayed.
    pub fn expire_audiences(&self) -> usize {
        let decayed = self.decay_audiences();
        if decayed > 0 {
            self.broadcast_device_list();
        }
        decayed
    }

    /// [`Self::expire_audiences`] without telling any screen, for a caller that stores the
    /// change first and then calls [`Self::broadcast_device_list`].
    pub(crate) fn decay_audiences(&self) -> usize {
        let decayed = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let now = chrono::Local::now();
            inner
                .devices
                .values_mut()
                .filter_map(|device| device.decay(now).then_some(()))
                .count()
        };
        if decayed > 0 {
            self.audience_touched();
        }
        decayed
    }

    /// The commit lock for `device_id` (see [`Self::commit_locks`]).
    pub fn commit_lock(&self, device_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.commit_locks.lock().unwrap_or_else(|e| e.into_inner());
        if locks.len() > 256 {
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        locks.entry(device_id.to_string()).or_default().clone()
    }

    #[cfg(test)]
    pub(crate) fn backdate_audience_for_tests(&self, device_id: &str, hours: i64) {
        if let Some(device) = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .devices
            .get_mut(device_id)
        {
            device.audience_set = device
                .audience_set
                .map(|at| at - chrono::Duration::hours(hours));
        }
    }

    /// Tonight's audience on a TV (Everyone unless one is set and still current).
    pub fn audience(&self, device_id: &str) -> velvet_proto::Audience {
        self.device(device_id)
            .and_then(|d| d.audience)
            .unwrap_or_default()
    }

    /// Check the room and enqueue a play under the same lock. The TV also
    /// checks the viewer after any asynchronous roster refresh.
    pub fn send_to_device(&self, device_id: &str, event: &RemoteEvent) -> bool {
        let mut stamped;
        if matches!(event, RemoteEvent::PlayMedia { .. }) {
            self.expire_audiences();
        }
        let (id, sent) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some(device) = inner.devices.get(device_id) else {
                return false;
            };
            let Some(id) = device.connection_id else {
                return false;
            };
            let Some(connection) = inner.connections.get(&id) else {
                return false;
            };
            let event = if let RemoteEvent::PlayMedia { viewer_id, .. } = event {
                let current = crate::profiles::viewer_for(
                    &device.live_summary().audience.unwrap_or_default(),
                );
                if viewer_id
                    .as_ref()
                    .is_some_and(|expected| expected != &current)
                {
                    return false;
                }
                stamped = event.clone();
                if let RemoteEvent::PlayMedia { viewer_id, .. } = &mut stamped {
                    *viewer_id = Some(current);
                }
                &stamped
            } else {
                event
            };
            let Ok(message) = serde_json::to_string(event) else {
                return false;
            };
            (id, connection.tx.try_send(message))
        };
        if matches!(sent, Err(TrySendError::Full(_))) {
            self.evict(id);
        }
        sent.is_ok()
    }

    /// Wait (at most `timeout`) until `ready` holds for `device_id`'s current report, re-checking
    /// on every device-list change. Returns whether it held.
    pub async fn wait_for_device(
        &self,
        device_id: &str,
        timeout: std::time::Duration,
        ready: impl Fn(&ConnectedDeviceSummary) -> bool,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self
                .reported_device(device_id)
                .is_some_and(|summary| ready(&summary))
            {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self
                    .reported_device(device_id)
                    .is_some_and(|summary| ready(&summary));
            }
        }
    }

    /// The household playhead moved: every screen hears it (TVs pause a superseded
    /// unit; phones refresh their Catch row).
    pub fn broadcast_playhead_moved(&self, event: &RemoteEvent) {
        if let Ok(message) = serde_json::to_string(event) {
            self.broadcast_raw(message);
        }
    }

    /// Drop any live route for a TV ID that was just enrolled, so only its
    /// device-bound bearer can register it again.
    pub(crate) fn reserve_device(&self, device_id: &str) {
        let changed = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.devices.get_mut(device_id).is_some_and(|device| {
                device.summary.online = false;
                device.summary.now_playing = None;
                device.summary.screen = None;
                device.reset_audience();
                device.connection_id.take().is_some()
            })
        };
        // An offline row can hold a restored viewer, so store even when nobody was connected.
        self.audience_touched();
        if changed {
            self.broadcast_device_list();
        }
    }

    pub fn register_disconnected_device(&self, profile: impl Into<EffectiveDeviceProfile>) -> bool {
        let EffectiveDeviceProfile {
            profile,
            dolby_vision_override,
        } = profile.into();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !valid_device_profile(&profile) || !inner.can_add_device(&profile.device_id) {
                return false;
            }
            upsert_profile(&mut inner, profile, dolby_vision_override);
        }
        self.broadcast_device_list();
        true
    }

    /// Remove a disconnected device from the hub and broadcast the updated list.
    /// Returns `false` if the device is unknown or currently online.
    pub fn remove_offline_device(&self, device_id: &str) -> bool {
        let removed = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match inner.devices.get(device_id) {
                Some(entry) if entry.connection_id.is_none() => {
                    inner.removed_room_rev = inner.removed_room_rev.max(entry.summary.room_rev);
                    inner.devices.remove(device_id).is_some()
                }
                _ => false,
            }
        };
        if removed {
            self.rooms_changed();
        }
        removed
    }

    /// IDs of offline devices with the exact same normalized `(name, model)` and matching ID prefix
    /// (e.g. a reinstalled Fire TV `duckie-*` or webOS `webos-*` superseding an older stale row).
    pub fn stale_offline_duplicates(&self, profile: &DeviceProfile) -> Vec<String> {
        let name = profile.name.trim().to_ascii_lowercase();
        let model = profile.model.trim().to_ascii_lowercase();
        if name.is_empty() || model.is_empty() {
            return Vec::new();
        }
        let prefix = device_id_prefix(&profile.device_id);
        let Some(prefix) = prefix else {
            return Vec::new();
        };
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .devices
            .values()
            .filter(|d| {
                d.connection_id.is_none()
                    && d.summary.device_id != profile.device_id
                    && d.summary.name.trim().eq_ignore_ascii_case(&name)
                    && d.summary.model.trim().eq_ignore_ascii_case(&model)
                    && device_id_prefix(&d.summary.device_id) == Some(prefix)
            })
            .map(|d| d.summary.device_id.clone())
            .collect()
    }

    pub fn list_devices(&self) -> Vec<ConnectedDeviceSummary> {
        let (mut devices, decayed) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let now = chrono::Local::now();
            let mut decayed = false;
            let devices: Vec<_> = inner
                .devices
                .values_mut()
                .map(|device| {
                    decayed |= device.decay(now);
                    device.live_summary()
                })
                .collect();
            (devices, decayed)
        };
        if decayed {
            // Every screen hears the decay (the list it builds finds nothing left to decay).
            self.rooms_changed();
        }
        devices.sort_unstable_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.device_id.cmp(&b.device_id))
        });
        devices
    }

    pub fn devices(&self) -> Vec<ConnectedDeviceSummary> {
        self.list_devices()
    }

    pub fn broadcast_raw(&self, message: String) {
        self.broadcast_where(message, |_| true);
    }

    /// Send `message` to every connection matching `filter`, evicting any
    /// client whose queue is full.
    fn broadcast_where(&self, message: String, filter: impl Fn(&ConnectionEntry) -> bool) {
        let senders = self
            .inner
            .lock()
            .unwrap()
            .connections
            .iter()
            .filter(|(_, connection)| filter(connection))
            .map(|(id, connection)| (*id, connection.tx.clone()))
            .collect::<Vec<_>>();
        let mut slow = Vec::new();
        for (id, tx) in senders {
            if let Err(TrySendError::Full(_)) = tx.try_send(message.clone()) {
                slow.push(id);
            }
        }
        for id in slow {
            self.evict(id);
        }
    }

    /// Drop a client whose queue is full. Signals its socket control so both
    /// writer and reader halves close promptly rather than lingering open.
    fn evict(&self, connection_id: Uuid) {
        tracing::warn!(%connection_id, "evicting slow remote client (outbound queue full)");
        let ctl = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .connections
            .get(&connection_id)
            .map(|c| Arc::clone(&c.ctl));
        if let Some(ctl) = ctl {
            ctl.request_end(WsEnd::Slow);
        }
        self.disconnect(connection_id);
    }

    /// Phones choose a room dynamically. They check the event's viewer id.
    /// TVs subscribe only to updates for the room they are currently showing.
    pub(crate) fn send_personal(&self, mut body: serde_json::Value, phones: bool, viewer: &str) {
        if viewer == velvet_proto::profiles::GUEST {
            return;
        }
        if viewer != velvet_db::HOUSEHOLD_VIEWER {
            body["viewer_id"] = json!(viewer);
        }
        let message = body.to_string();
        let senders = {
            let hub = self.inner.lock().unwrap();
            hub.connections
                .iter()
                .filter(|(_, c)| match &c.device_id {
                    None => phones,
                    Some(id) => hub.devices.get(id).is_some_and(|d| {
                        let a = d.live_summary().audience.unwrap_or_default();
                        crate::profiles::viewer_for(&a) == viewer
                    }),
                })
                .map(|(id, c)| (*id, c.tx.clone()))
                .collect::<Vec<_>>()
        };
        for (id, tx) in senders {
            if let Err(TrySendError::Full(_)) = tx.try_send(message.clone()) {
                self.evict(id);
            }
        }
    }

    /// Progress updates go to registered devices (TVs) only: the phone
    /// remote never registers a device and ignores everything but
    /// `device_list`.
    pub fn broadcast_progress(&self, progress: &velvet_proto::WatchProgress) {
        self.broadcast_viewer_progress(progress, &velvet_db::viewer::current());
    }

    pub(crate) fn broadcast_viewer_progress(
        &self,
        progress: &velvet_proto::WatchProgress,
        viewer: &str,
    ) {
        self.send_personal(
            json!({"type":"watch_progress","progress":progress}),
            false,
            viewer,
        );
    }

    pub fn broadcast_history_removed(&self, media_id: &str) {
        self.send_personal(
            json!({"type":"history_removed","media_id":media_id}),
            false,
            &velvet_db::viewer::current(),
        );
    }

    /// No names or preferences in the notification. Clients reload their
    /// roster and invalidate any prepared automatic choices for old policies.
    pub(crate) fn profiles_changed(&self) {
        self.broadcast_raw(json!({"type":"profiles_changed"}).to_string());
        // A new PIN or parental limit can decide whether a choice may outlive a restart.
        self.audience_touched();
    }

    /// Invalidate just this viewer's UI. Each screen fetches its own
    /// judgment and never receives another screen's results or title IDs.
    pub(crate) fn radar_changed(&self, viewer: &str) {
        self.send_personal(
            json!({"type":"radar_changed","viewer_id":viewer}),
            true,
            viewer,
        );
    }

    pub fn broadcast_saved_changed(&self, media_id: &str, canonical_key: &str, saved: bool) {
        self.send_personal(json!({"type":"saved_changed","media_id":media_id,"canonical_key":canonical_key,"saved":saved}),true,&velvet_db::viewer::current());
    }

    /// Household preferences changed: every screen hears it (TVs and phones
    /// both show and use `Lights out`).
    pub fn broadcast_household_prefs(&self, prefs: &velvet_proto::HouseholdPrefs) {
        if self.connection_count() != 0 {
            self.broadcast_raw(household_prefs_message(prefs));
        }
    }

    /// Shared subtitle, audio, and playback preferences changed.
    pub fn broadcast_playback_prefs(&self, prefs: &velvet_proto::PlaybackPrefs) {
        if self.connection_count() != 0
            && let Ok(body) = serde_json::from_str(&playback_prefs_message(prefs))
        {
            self.send_personal(body, true, &velvet_db::viewer::current());
        }
    }

    /// The wrestling section was turned on or off: every screen hears it.
    pub fn broadcast_wrestling_prefs(&self, prefs: &crate::wrestling::WrestlingPrefs) {
        if self.connection_count() != 0 {
            self.broadcast_raw(crate::wrestling::prefs_message(prefs));
        }
    }

    /// Bring one (re)connecting screen up to date with the wrestling flag,
    /// only once the household has ever set it (a household that never
    /// touched it sees no new event).
    pub fn send_wrestling_prefs(
        &self,
        connection_id: Uuid,
        prefs: &crate::wrestling::WrestlingPrefs,
    ) {
        if prefs.rev > 0 {
            self.send_to_connection(connection_id, crate::wrestling::prefs_message(prefs));
        }
    }

    /// Community reviews opt-in changed: notify connected screens.
    pub fn broadcast_reception_prefs(&self, prefs: &velvet_proto::ReceptionPrefs) {
        if self.connection_count() != 0 {
            self.broadcast_raw(crate::reception::prefs_message(prefs));
        }
    }

    /// Bring a (re)connecting remote up to date with the community reviews flag
    /// once the household has set it.
    pub fn send_reception_prefs(&self, connection_id: Uuid, prefs: &velvet_proto::ReceptionPrefs) {
        if prefs.rev > 0 {
            self.send_to_connection(connection_id, crate::reception::prefs_message(prefs));
        }
    }

    /// Bring one (re)connecting screen up to date with the household's
    /// preferences.
    pub fn send_household_prefs(&self, connection_id: Uuid, prefs: &velvet_proto::HouseholdPrefs) {
        self.send_to_connection(connection_id, household_prefs_message(prefs));
    }

    pub(crate) fn broadcast_device_list(&self) {
        self.changed.notify_waiters();
        if self.connection_count() != 0 {
            self.broadcast_raw(self.device_list_message());
        }
    }

    fn device_list_message(&self) -> String {
        serde_json::to_string(&RemoteEvent::DeviceList {
            devices: self.list_devices(),
        })
        .unwrap_or_else(|_| "{\"type\":\"device_list\",\"devices\":[]}".into())
    }

    fn send_to_connection(&self, connection_id: Uuid, message: String) {
        let tx = self
            .inner
            .lock()
            .unwrap()
            .connections
            .get(&connection_id)
            .map(|connection| connection.tx.clone());
        if let Some(tx) = tx
            && let Err(TrySendError::Full(_)) = tx.try_send(message)
        {
            self.evict(connection_id);
        }
    }
}

fn device_id_prefix(device_id: &str) -> Option<&str> {
    let (prefix, rest) = device_id.split_once('-')?;
    if prefix.len() >= 3 && rest.len() >= 4 {
        Some(prefix)
    } else {
        None
    }
}

/// `{"type":"device_registered","device_id":<str>,"room_rev":<u64>}`.
fn device_registered_message(device: &ConnectedDeviceSummary) -> String {
    json!({
        "type": "device_registered",
        "device_id": device.device_id,
        "room_rev": device.room_rev,
    })
    .to_string()
}

/// `{"type":"household_prefs","lights_out_mins":<num|null>,"rev":<u64>}`.
pub(crate) fn household_prefs_message(prefs: &velvet_proto::HouseholdPrefs) -> String {
    json!({
        "type": "household_prefs",
        "lights_out_mins": prefs.lights_out_mins,
        "rev": prefs.rev,
    })
    .to_string()
}

pub(crate) fn playback_prefs_message(prefs: &velvet_proto::PlaybackPrefs) -> String {
    json!({
        "type": "playback_prefs",
        "subtitle_default": prefs.subtitle_default,
        "subtitle_lang": prefs.subtitle_lang,
        "subtitle_translate_foreign": prefs.subtitle_translate_foreign,
        "subtitle_style": prefs.subtitle_style,
        "subtitle_opacity": prefs.subtitle_opacity,
        "subtitle_color": prefs.subtitle_color,
        "subtitle_size": prefs.subtitle_size,
        "subtitle_position": prefs.subtitle_position,
        "subtitle_stream_styling": prefs.subtitle_stream_styling,
        "subtitle_speaker_sfx": prefs.subtitle_speaker_sfx,
        "audio_lang": prefs.audio_lang,
        "volume_leveling": prefs.volume_leveling,
        "seek_step_secs": prefs.seek_step_secs,
        "auto_play_next": prefs.auto_play_next,
        "skip_segments": prefs.skip_segments,
        "chapters": prefs.chapters,
        "blur_unwatched_episodes": prefs.blur_unwatched_episodes,
        "rev": prefs.rev,
    })
    .to_string()
}

impl HubInner {
    fn can_add_device(&self, device_id: &str) -> bool {
        self.devices.len() < MAX_DEVICES || self.devices.contains_key(device_id)
    }

    fn can_claim_device_with_mode(
        &self,
        connection_id: Uuid,
        device_id: &str,
        mode: DeviceReplaceMode,
    ) -> bool {
        valid_device_field(device_id)
            && self.can_add_device(device_id)
            && self
                .connections
                .get(&connection_id)
                .is_some_and(|connection| {
                    connection
                        .device_id
                        .as_deref()
                        .is_none_or(|id| id == device_id)
                })
            && self
                .devices
                .get(device_id)
                .and_then(|device| device.connection_id)
                .is_none_or(|owner| match mode {
                    DeviceReplaceMode::Exclusive => owner == connection_id,
                    DeviceReplaceMode::ReplaceAny => true,
                    DeviceReplaceMode::ReplaceOwner(expected) => {
                        owner == connection_id || owner == expected
                    }
                })
    }
}

fn upsert_profile(
    inner: &mut HubInner,
    profile: DeviceProfile,
    dolby_vision_override: Option<bool>,
) -> &mut DeviceEntry {
    let entry = inner
        .devices
        .entry(profile.device_id.clone())
        .or_insert_with(|| DeviceEntry {
            summary: ConnectedDeviceSummary {
                device_id: profile.device_id.clone(),
                name: String::new(),
                model: String::new(),
                online: false,
                now_playing: None,
                screen: None,
                telemetry: None,
                profile: None,
                dolby_vision_override: None,
                room_rev: inner.removed_room_rev,
                audience: None,
            },
            connection_id: None,
            reported_at: None,
            audience_set: None,
            pending_restore: None,
            default_audience: None,
            guest_muted: None,
        });
    entry.summary.name.clone_from(&profile.name);
    entry.summary.model.clone_from(&profile.model);
    entry.summary.profile = Some(profile);
    entry.summary.dolby_vision_override = dolby_vision_override;
    entry
}

/// Episode coordinates distinguish successive plays on TVs without playback IDs.
/// Position, pause state and track changes do not invalidate a plan.
fn playback_identity(
    now: &velvet_proto::NowPlayingState,
) -> (&str, Option<&str>, Option<u16>, Option<u16>) {
    (
        &now.media_id,
        now.playback_id.as_deref(),
        now.season,
        now.episode,
    )
}

fn target_device_id(event: &RemoteEvent) -> Option<&str> {
    match event {
        RemoteEvent::Dpad {
            target_device_id, ..
        }
        | RemoteEvent::PlayMedia {
            target_device_id, ..
        }
        | RemoteEvent::PlaybackControl {
            target_device_id, ..
        }
        | RemoteEvent::SkipSegment {
            target_device_id, ..
        }
        | RemoteEvent::SearchText {
            target_device_id, ..
        } => Some(target_device_id),
        _ => None,
    }
}

impl crate::BrainState {
    pub(crate) async fn remote_play_allowed(&self, event: &RemoteEvent) -> bool {
        let RemoteEvent::PlayMedia {
            target_device_id,
            media_id,
            season,
            episode,
            stream_id,
            ..
        } = event
        else {
            return false;
        };
        self.check_playback(
            Some(target_device_id),
            media_id,
            *season,
            *episode,
            stream_id.as_deref(),
        )
        .await
        .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::{DeviceProfile, DpadAction};

    /// Past 4 AM a plain read decays a lapsed audience for real: the room revision moves
    /// (so a plan made under it is stale without waiting for the minute sweep) and every
    /// screen hears the new list. A second read changes nothing.
    #[tokio::test]
    async fn reading_past_four_am_materializes_the_decay_and_moves_the_room() {
        use velvet_proto::{Audience, AudienceKind};
        let hub = RemoteHub::default();
        let (tv, mut tv_rx) = hub.connect().unwrap();
        assert!(hub.register_device(tv, DeviceProfile::fire_tv_aftdct31("tv")));
        assert!(hub.set_audience(
            "tv",
            Audience {
                profile_id: None,
                kind: AudienceKind::Viewer,
                name: Some("Sam".into())
            }
        ));
        let planned = hub.device("tv").unwrap().room_rev;
        hub.backdate_audience_for_tests("tv", 30);
        while tv_rx.try_recv().is_ok() {}

        let read = hub.device("tv").unwrap();
        assert!(read.audience.is_none(), "the audience decayed");
        assert!(read.room_rev > planned, "and the room moved with it");
        let told = tv_rx.try_recv().expect("every screen hears the decay");
        assert!(
            told.contains("\"device_list\"") && !told.contains("Sam"),
            "{told}"
        );
        assert_eq!(
            hub.device("tv").unwrap().room_rev,
            read.room_rev,
            "a second read moves nothing"
        );
        assert!(tv_rx.try_recv().is_err());
        assert_eq!(hub.expire_audiences(), 0, "nothing left for the sweep");

        // The list read decays too.
        assert!(hub.set_audience(
            "tv",
            Audience {
                profile_id: None,
                kind: AudienceKind::Guest,
                name: None
            }
        ));
        let before = hub.device("tv").unwrap().room_rev;
        hub.backdate_audience_for_tests("tv", 30);
        let listed = hub
            .list_devices()
            .into_iter()
            .find(|d| d.device_id == "tv")
            .unwrap();
        assert!(listed.audience.is_none());
        assert!(listed.room_rev > before);
        assert_eq!(hub.audience("tv").kind, AudienceKind::Everyone);
    }

    #[tokio::test]
    async fn two_connections_cannot_claim_the_same_live_device() {
        let hub = RemoteHub::default();
        let (owner, mut owner_rx) = hub.connect().unwrap();
        let (other, mut other_rx) = hub.connect().unwrap();
        let profile = DeviceProfile::fire_tv_aftdct31("tv");
        assert!(hub.register_device(owner, profile.clone()));
        assert!(!hub.can_claim_device(other, "tv"));
        assert!(!hub.register_device(other, profile.clone()));
        assert!(!hub.register_device(owner, DeviceProfile::fire_tv_aftdct31("another-tv")));
        while owner_rx.try_recv().is_ok() {}
        while other_rx.try_recv().is_ok() {}

        hub.handle_event(
            other,
            RemoteEvent::Dpad {
                target_device_id: "tv".into(),
                action: DpadAction::Select,
                repeat: false,
            },
        );
        assert!(owner_rx.try_recv().unwrap().contains("\"type\":\"dpad\""));
        assert!(other_rx.try_recv().is_err());

        hub.disconnect(owner);
        assert!(hub.register_device(other, profile));
    }

    #[test]
    fn device_limit_covers_offline_profiles_and_telemetry_only_claims() {
        let hub = RemoteHub::default();
        for index in 0..MAX_DEVICES {
            assert!(
                hub.register_disconnected_device(DeviceProfile::fire_tv_aftdct31(
                    index.to_string()
                ))
            );
        }
        let (connection, _receiver) = hub.connect().unwrap();
        assert!(!hub.register_device(connection, DeviceProfile::fire_tv_aftdct31("overflow")));
        hub.handle_event(
            connection,
            RemoteEvent::DeviceState {
                device_id: "overflow".into(),
                device_name: "TV".into(),
                screen: "home".into(),
                now_playing: None,
                telemetry: None,
            },
        );
        assert_eq!(hub.devices().len(), MAX_DEVICES);
        assert!(hub.register_device(connection, DeviceProfile::fire_tv_aftdct31("0")));
        assert!(
            hub.devices()
                .iter()
                .any(|device| device.device_id == "0" && device.online)
        );
    }

    #[test]
    fn a_paused_catch_holds_its_viewer_across_four_am_only_until_idle() {
        let hub = RemoteHub::default();
        let (tv, _rx) = hub.connect().unwrap();
        assert!(hub.register_device(tv, DeviceProfile::fire_tv_aftdct31("tv-1")));
        let sam = velvet_proto::profiles::Profile {
            id: format!("profile:{}", uuid::Uuid::new_v4()),
            name: "Sam".into(),
            ..velvet_proto::profiles::Profile::everyone()
        };
        assert!(hub.set_audience("tv-1", sam.audience()));
        let report = |now_playing| {
            hub.handle_event(
                tv,
                RemoteEvent::DeviceState {
                    device_id: "tv-1".into(),
                    device_name: "Fire".into(),
                    screen: "player".into(),
                    telemetry: None,
                    now_playing,
                },
            )
        };
        report(Some(
            serde_json::from_value(serde_json::json!({
                "title":"Story","media_id":"movie:42","playback_id":"caught",
                "position_secs":42.0,"duration_secs":400.0,"paused":true,"stream_badge":"HD"
            }))
            .unwrap(),
        ));
        hub.backdate_audience_for_tests("tv-1", 26);
        assert_eq!(hub.expire_audiences(), 0);
        assert_eq!(hub.audience("tv-1").profile_id, Some(sam.id.clone()));
        // The caught session still carries the old name after a rename.
        let mut ash = sam.clone();
        ash.name = "Ash".into();
        hub.replace_profile(&sam.id, Some(&ash));
        let revision = hub.device("tv-1").unwrap().room_rev;
        assert!(hub.set_audience("tv-1", sam.audience()));
        assert_eq!(hub.audience("tv-1"), ash.audience());
        assert_eq!(hub.device("tv-1").unwrap().room_rev, revision);
        assert_eq!(hub.expire_audiences(), 0);
        report(None);
        hub.expire_audiences();
        assert_eq!(
            hub.audience("tv-1").viewer_id().as_deref(),
            Some("household")
        );
    }

    #[tokio::test]
    async fn delayed_play_never_carries_another_viewers_bookmark_into_this_room() {
        let hub = RemoteHub::default();
        let (tv, mut inbox) = hub.connect().unwrap();
        let (phone, _rx) = hub.connect().unwrap();
        assert!(hub.register_device(tv, DeviceProfile::fire_tv_aftdct31("tv-1")));
        let play = |viewer: Option<&str>| RemoteEvent::PlayMedia {
            display_season: None,
            target_device_id: "tv-1".into(),
            viewer_id: viewer.map(str::to_owned),
            media_id: "series:23".into(),
            season: Some(2),
            episode: Some(3),
            stream_id: None,
            season_pick: None,
            start_secs: Some(314.),
        };
        assert!(hub.set_audience("tv-1", velvet_proto::profiles::Profile::guest().audience()));
        while inbox.try_recv().is_ok() {}
        hub.handle_event(phone, play(Some("household")));
        hub.handle_event(phone, play(Some("viewer:sam")));
        assert!(inbox.try_recv().is_err());
        for expected in [None, Some("guest")] {
            hub.handle_event(phone, play(expected));
            let frame: serde_json::Value =
                serde_json::from_str(&inbox.try_recv().unwrap()).unwrap();
            assert_eq!(frame["viewer_id"], "guest");
            assert_eq!(frame["start_secs"], 314.0);
        }
        assert!(hub.set_audience("tv-1", velvet_proto::Audience::default()));
        assert!(!hub.send_to_device("tv-1", &play(Some("guest"))));
    }

    #[tokio::test]
    async fn routes_targeted_remote_events_to_registered_tv() {
        let hub = RemoteHub::default();
        let (tv_id, mut tv_rx) = hub.connect().unwrap();
        let (_remote_id, mut remote_rx) = hub.connect().unwrap();
        let profile = DeviceProfile::fire_tv_aftdct31("tv-1");
        hub.handle_event(tv_id, RemoteEvent::RegisterDevice { profile });

        let first = remote_rx.recv().await.unwrap();
        let list = if first.contains("tv-1") {
            first
        } else {
            tokio::time::timeout(std::time::Duration::from_secs(1), remote_rx.recv())
                .await
                .unwrap()
                .unwrap()
        };
        assert!(list.contains("device_list"));
        assert!(list.contains("tv-1"));

        hub.handle_event(
            Uuid::new_v4(),
            RemoteEvent::Dpad {
                target_device_id: "tv-1".into(),
                action: DpadAction::Select,
                repeat: false,
            },
        );
        let mut routed = String::new();
        for _ in 0..6 {
            routed = tokio::time::timeout(std::time::Duration::from_secs(1), tv_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if routed.contains("\"type\":\"dpad\"") {
                break;
            }
        }
        assert!(
            routed.contains("\"type\":\"dpad\""),
            "unexpected routed message: {routed}"
        );
        assert!(routed.contains("tv-1"));
    }

    #[test]
    fn play_media_preserves_the_exact_pick_and_the_legacy_id_only_for_its_tv() {
        let hub = RemoteHub::default();
        let (phone, _rx) = hub.connect().unwrap();
        let (tv, mut target) = hub.connect().unwrap();
        let (other, mut bystander) = hub.connect().unwrap();
        hub.register_device(tv, DeviceProfile::fire_tv_aftdct31("tv-1"));
        hub.register_device(other, DeviceProfile::fire_tv_aftdct31("tv-2"));
        while target.try_recv().is_ok() {}
        while bystander.try_recv().is_ok() {}
        let message = serde_json::json!({
            "type": "play_media", "target_device_id": "tv-1", "media_id": "series:1399",
            "season": 1, "episode": 2, "stream_id": "c2", "season_pick": "season:bound",
            "start_secs": 960.0
        });
        hub.handle_event(phone, serde_json::from_value(message.clone()).unwrap());
        let routed: serde_json::Value = serde_json::from_str(&target.try_recv().unwrap()).unwrap();
        // A pre-profile phone sends no viewer. The hub attaches the room's
        // current owner without changing the exact stream or episode.
        let mut expected = message;
        expected["viewer_id"] = serde_json::json!("household");
        assert_eq!(routed, expected);
        assert!(bystander.try_recv().is_err());
    }

    #[test]
    fn dpad_repeat_defaults_false_and_round_trips() {
        let legacy = r#"{"type":"dpad","target_device_id":"tv-1","action":"right"}"#;
        let parsed: RemoteEvent = serde_json::from_str(legacy).unwrap();
        match parsed {
            RemoteEvent::Dpad {
                target_device_id,
                action,
                repeat,
            } => {
                assert_eq!(target_device_id, "tv-1");
                assert_eq!(action, DpadAction::Right);
                assert!(!repeat);
            }
            other => panic!("expected Dpad, got {other:?}"),
        }

        let tap_json = serde_json::to_string(&RemoteEvent::Dpad {
            target_device_id: "tv-1".into(),
            action: DpadAction::Right,
            repeat: false,
        })
        .unwrap();
        assert!(!tap_json.contains("repeat"));

        let hold_json = serde_json::to_string(&RemoteEvent::Dpad {
            target_device_id: "tv-1".into(),
            action: DpadAction::Right,
            repeat: true,
        })
        .unwrap();
        assert!(hold_json.contains("\"repeat\":true"));
        let reparsed: RemoteEvent = serde_json::from_str(&hold_json).unwrap();
        match reparsed {
            RemoteEvent::Dpad { repeat, .. } => assert!(repeat),
            other => panic!("expected Dpad, got {other:?}"),
        }
    }

    #[test]
    fn ending_a_temporary_everyone_selection_advances_the_named_rooms_revision() {
        for reserve in [false, true] {
            let hub = RemoteHub::default();
            let (tv, _rx) = hub.connect().unwrap();
            assert!(hub.register_device(tv, DeviceProfile::fire_tv_aftdct31("tv-1")));
            let alex = velvet_proto::profiles::Profile {
                id: format!("profile:{}", uuid::Uuid::new_v4()),
                name: "Alex".into(),
                ..velvet_proto::profiles::Profile::everyone()
            };
            hub.set_default_audience("tv-1", alex.audience());
            let before = hub.device("tv-1").unwrap();
            assert!(
                before.audience.is_none(),
                "a new default preserves Everyone until sleep"
            );
            if reserve {
                hub.reserve_device("tv-1");
            } else {
                hub.disconnect(tv);
            }
            let after = hub.device("tv-1").unwrap();
            assert!(after.room_rev > before.room_rev);
            assert_eq!(after.audience, Some(alex.audience()));
        }
    }

    #[test]
    fn deleting_the_default_of_an_offline_tv_drops_whoever_it_was_waiting_to_restore() {
        let named = |id: &str| velvet_proto::profiles::Profile {
            id: id.into(),
            name: id.into(),
            ..velvet_proto::profiles::Profile::everyone()
        };
        let (lee, sam, max) = (
            named("profile:lee"),
            named("profile:sam"),
            named("profile:max"),
        );
        for (deleted, kept) in [(&lee, false), (&sam, false), (&max, true)] {
            let hub = RemoteHub::default();
            let tv = DeviceProfile::fire_tv_aftdct31("tv-1");
            assert!(hub.register_disconnected_device(tv.clone()));
            hub.set_default_audience("tv-1", lee.audience());
            hub.restore_audience("tv-1", sam.audience(), chrono::Local::now());
            hub.replace_profile(&deleted.id, None);
            assert_eq!(
                hub.active_choices().len(),
                usize::from(kept),
                "{}",
                deleted.id
            );

            let (conn, _rx) = hub.connect().unwrap();
            assert!(hub.register_device(conn, tv));
            let want = if kept {
                Some(sam.audience())
            } else {
                (deleted.id != lee.id).then(|| lee.audience())
            };
            assert_eq!(hub.device("tv-1").unwrap().audience, want, "{}", deleted.id);
        }
    }

    #[test]
    fn a_restored_viewer_waits_for_its_tv_and_lapses_at_four() {
        let sam = velvet_proto::profiles::Profile {
            id: "profile:sam".into(),
            name: "Sam".into(),
            ..velvet_proto::profiles::Profile::everyone()
        };
        let now = chrono::Local::now();
        for (hours, returns) in [(0, true), (30, false)] {
            let hub = RemoteHub::default();
            let tv = DeviceProfile::fire_tv_aftdct31("tv-1");
            assert!(hub.register_disconnected_device(tv.clone()));
            let set_at = now - chrono::Duration::hours(hours);
            hub.restore_audience("tv-1", sam.audience(), set_at);
            // Straight from the row: reading the device would already drop a lapsed viewer.
            let waiting = hub.active_choices();
            assert_eq!(waiting.len(), 1);
            assert_eq!(waiting[0].viewer, sam.id);
            let offline = hub.inner.lock().unwrap().devices["tv-1"].live_summary();
            assert_eq!(offline.audience, None, "an offline TV is on its default");

            let (conn, _rx) = hub.connect().unwrap();
            assert!(hub.register_device(conn, tv));
            let back = hub.device("tv-1").unwrap();
            assert!(back.room_rev > offline.room_rev);
            assert_eq!(back.audience, returns.then(|| sam.audience()), "{hours}h");
            // Too late to take it back, or to bring it back a second time.
            hub.forget_restore(&waiting[0]);
            assert_eq!(hub.device("tv-1").unwrap().audience, back.audience);
            assert!(hub.disconnect(conn));
            assert!(hub.active_choices().is_empty());
        }
    }

    #[tokio::test]
    async fn room_rev_keeps_rising_when_a_removed_device_registers_again() {
        let hub = RemoteHub::default();
        let profile = DeviceProfile::fire_tv_aftdct31("tv-1");
        let (old, _old_rx) = hub.connect().unwrap();
        for _ in 0..8 {
            assert!(hub.register_device(old, profile.clone()));
        }
        hub.disconnect(old);
        let removed = hub.device("tv-1").unwrap().room_rev;
        assert!(removed >= 8);
        assert!(hub.remove_offline_device("tv-1"));
        assert!(hub.device("tv-1").is_none());

        // Removing a younger row must not lower the mark.
        assert!(hub.register_disconnected_device(DeviceProfile::fire_tv_aftdct31("tv-2")));
        assert!(hub.remove_offline_device("tv-2"));

        let (new, mut rx) = hub.connect().unwrap();
        while rx.try_recv().is_ok() {}
        assert!(hub.register_device(new, profile));
        let room_rev = hub.device("tv-1").unwrap().room_rev;
        assert!(room_rev > removed, "{room_rev} <= {removed}");
        let ack: serde_json::Value = serde_json::from_str(&rx.try_recv().unwrap()).unwrap();
        assert_eq!(
            ack,
            json!({"type": "device_registered", "device_id": "tv-1", "room_rev": room_rev})
        );
    }

    /// Android's `RegistrationWatch` trusts a `device_list` row only after this frame, and only
    /// from its `room_rev` on.
    #[tokio::test]
    async fn registration_is_acknowledged_to_its_own_socket_before_the_new_row() {
        fn frames(rx: &mut mpsc::Receiver<String>) -> Vec<serde_json::Value> {
            std::iter::from_fn(|| rx.try_recv().ok())
                .map(|frame| serde_json::from_str(&frame).unwrap())
                .collect()
        }
        let hub = RemoteHub::default();
        let mut profile = DeviceProfile::fire_tv_aftdct31("tv-1");
        profile.supports_dolby_vision = true;
        let (old, mut old_rx) = hub.connect().unwrap();
        assert!(hub.register_device(old, profile.clone()));
        let (_phone, mut phone_rx) = hub.connect().unwrap();
        let (new, mut rx) = hub.connect().unwrap();
        frames(&mut old_rx);

        // The incumbent never reported a state, so an audience change looks just like a
        // takeover: a new revision of an online row with nothing playing. It is no ack.
        let sam = velvet_proto::Audience {
            kind: velvet_proto::AudienceKind::Viewer,
            name: Some("Sam".into()),
            ..Default::default()
        };
        assert!(hub.set_audience("tv-1", sam));
        let before = frames(&mut rx);
        assert_eq!(before.len(), 2);
        assert!(before.iter().all(|frame| frame["type"] == "device_list"));
        let changed = &before[1]["devices"][0];
        assert_ne!(changed["room_rev"], before[0]["devices"][0]["room_rev"]);
        assert_eq!(changed["online"], true);
        for empty in ["screen", "now_playing", "telemetry"] {
            assert!(changed[empty].is_null(), "{empty}");
        }

        profile.supports_dolby_vision = false;
        assert!(!hub.register_device(new, profile.clone()));
        assert!(frames(&mut rx).is_empty(), "a refused claim gets no ack");
        assert!(hub.register_device_with_mode(new, profile.clone(), DeviceReplaceMode::ReplaceAny));

        let after = frames(&mut rx);
        assert_eq!(after.len(), 2);
        let room_rev = hub.device("tv-1").unwrap().room_rev;
        assert!(room_rev > changed["room_rev"].as_u64().unwrap());
        assert_eq!(
            after[0],
            json!({"type": "device_registered", "device_id": "tv-1", "room_rev": room_rev})
        );
        let row = &after[1]["devices"][0];
        assert_eq!(row["room_rev"], room_rev);
        assert_eq!(row["profile"]["supports_dolby_vision"], false);
        assert_eq!(row.get("dolby_vision_override"), Some(&json!(null)));

        // An explicit profile override keeps the acknowledged revision, and is named even when it
        // matches what the TV registered.
        for value in [false, true] {
            profile.supports_dolby_vision = value;
            assert!(hub.register_disconnected_device(EffectiveDeviceProfile {
                profile: profile.clone(),
                dolby_vision_override: Some(value),
            }));
            let overridden = frames(&mut rx);
            let row = &overridden[0]["devices"][0];
            assert_eq!(row["room_rev"], room_rev);
            assert_eq!(row["profile"]["supports_dolby_vision"], value);
            assert_eq!(row["dolby_vision_override"], value);
        }

        for others in [&mut old_rx, &mut phone_rx] {
            assert!(
                frames(others)
                    .iter()
                    .all(|frame| frame["type"] == "device_list")
            );
        }
    }

    #[tokio::test]
    async fn device_disconnect_broadcasts_offline_device_list() {
        let hub = RemoteHub::default();
        let (tv_conn, _tv_rx) = hub.connect().unwrap();
        let (_remote_conn, mut remote_rx) = hub.connect().unwrap();
        hub.handle_event(
            tv_conn,
            RemoteEvent::RegisterDevice {
                profile: DeviceProfile::chromecast_sabrina("sabrina-1"),
            },
        );
        while remote_rx.try_recv().is_ok() {}
        hub.disconnect(tv_conn);
        let message = remote_rx.recv().await.unwrap();
        assert!(message.contains("sabrina-1"));
        assert!(message.contains("\"online\":false"));
    }

    #[tokio::test]
    async fn slow_clients_are_evicted_and_connections_are_capped() {
        let hub = RemoteHub::default();
        let (slow_id, _slow_rx) = hub.connect().unwrap();
        // Never drain: the queue fills and the next send evicts the client.
        for i in 0..(CONNECTION_QUEUE + 2) {
            hub.broadcast_raw(format!("msg-{i}"));
        }
        assert_eq!(
            hub.connection_count(),
            0,
            "slow client {slow_id} must be evicted"
        );

        let mut held = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            held.push(hub.connect().expect("under the cap"));
        }
        assert!(
            hub.connect().is_none(),
            "connection cap must reject client #33"
        );
        hub.disconnect(held.pop().unwrap().0);
        assert!(hub.connect().is_some());
    }

    #[tokio::test]
    async fn progress_goes_to_tvs_only_and_unchanged_device_state_is_not_rebroadcast() {
        let hub = RemoteHub::default();
        let (tv, mut tv_rx) = hub.connect().unwrap();
        let (_phone, mut phone_rx) = hub.connect().unwrap();
        hub.handle_event(
            tv,
            RemoteEvent::RegisterDevice {
                profile: DeviceProfile::fire_tv_aftdct31("tv-1"),
            },
        );
        while tv_rx.try_recv().is_ok() {}
        while phone_rx.try_recv().is_ok() {}

        let progress = velvet_proto::WatchProgress {
            media_id: "movie:1".into(),
            kind: velvet_proto::MediaKind::Movie,
            title: "M".into(),
            season: None,
            episode: None,
            position_secs: 10.0,
            duration_secs: None,
            percent: 5.0,
            watched: false,
            last_played: chrono::Utc::now(),
        };
        hub.broadcast_progress(&progress);
        assert!(tv_rx.try_recv().unwrap().contains("watch_progress"));
        assert!(
            phone_rx.try_recv().is_err(),
            "web remote must not receive progress"
        );

        let state = || RemoteEvent::DeviceState {
            device_id: "tv-1".into(),
            device_name: "Living Room".into(),
            screen: "home".into(),
            now_playing: None,
            telemetry: None,
        };
        hub.handle_event(tv, state());
        assert!(phone_rx.try_recv().unwrap().contains("device_list"));
        hub.handle_event(tv, state());
        assert!(
            phone_rx.try_recv().is_err(),
            "identical device state must not rebroadcast"
        );
        hub.handle_event(
            tv,
            RemoteEvent::DeviceState {
                device_id: "tv-1".into(),
                device_name: "Living Room".into(),
                screen: "detail".into(),
                now_playing: None,
                telemetry: None,
            },
        );
        assert!(phone_rx.try_recv().unwrap().contains("\"detail\""));
    }

    #[tokio::test(start_paused = true)]
    async fn buffer_samples_follow_the_registered_socket_and_exact_playback_only() {
        let hub = RemoteHub::default();
        let (tv, _rx) = hub.connect().unwrap();
        let (other, _other_rx) = hub.connect().unwrap();
        assert!(hub.register_device(tv, DeviceProfile::fire_tv_aftdct31("tv-1")));
        let events: Vec<RemoteEvent> = serde_json::from_str(include_str!(
            "../../../testdata/contract/remote_events.json"
        ))
        .unwrap();
        let mut state = events
            .into_iter()
            .find(|e| matches!(e, RemoteEvent::DeviceState { .. }))
            .unwrap();
        hub.handle_event(other, state.clone());
        assert!(hub.playback_sample("tv-1", "film-1").is_none());
        hub.handle_event(tv, state.clone());
        assert!(hub.playback_sample("tv-1", "film-2").is_none());
        assert!(hub.playback_sample("tv-2", "film-1").is_none());
        let sample = hub.playback_sample("tv-1", "film-1").unwrap();
        assert_eq!(sample.buffer.unwrap().buffered_ms, Some(6250));
        assert_eq!(sample.duration_secs, 9960.0);
        assert!(!sample.paused);

        tokio::time::advance(std::time::Duration::from_secs(5)).await;
        assert!(hub.playback_sample("tv-1", "film-1").is_none());
        let t = hub.device("tv-1").unwrap().telemetry.unwrap();
        assert!(t.buffer.is_none());
        assert!(t.video_codec.is_some());
        hub.handle_event(tv, state.clone());
        let sample = hub.playback_sample("tv-1", "film-1").unwrap();
        let RemoteEvent::DeviceState { telemetry, .. } = &mut state else {
            unreachable!()
        };
        *telemetry = None;
        hub.handle_event(other, state.clone());
        assert_eq!(hub.playback_sample("tv-1", "film-1").unwrap().at, sample.at);
        hub.handle_event(tv, state.clone());
        assert!(
            hub.playback_sample("tv-1", "film-1")
                .unwrap()
                .buffer
                .is_none()
        );
        let RemoteEvent::DeviceState { now_playing, .. } = &mut state else {
            unreachable!()
        };
        now_playing.as_mut().unwrap().playback_id = Some("film-2".into());
        hub.handle_event(tv, state);
        assert!(hub.playback_sample("tv-1", "film-1").is_none());
        assert!(
            hub.playback_sample("tv-1", "film-2")
                .unwrap()
                .buffer
                .is_none()
        );
        hub.disconnect(tv);
        assert!(hub.playback_sample("tv-1", "film-2").is_none());
    }

    #[tokio::test]
    async fn device_state_screen_is_tracked_in_summary() {
        let hub = RemoteHub::default();
        let (tv, _rx) = hub.connect().unwrap();
        hub.register_device(tv, DeviceProfile::chromecast_sabrina("tv-9"));
        hub.handle_event(
            tv,
            RemoteEvent::DeviceState {
                device_id: "tv-9".into(),
                device_name: "Den".into(),
                screen: "detail".into(),
                now_playing: None,
                telemetry: None,
            },
        );
        let device = hub
            .devices()
            .into_iter()
            .find(|d| d.device_id == "tv-9")
            .unwrap();
        assert_eq!(device.screen.as_deref(), Some("detail"));
    }

    #[tokio::test]
    async fn skip_segment_routes_only_to_the_target_tv() {
        let hub = RemoteHub::default();
        let (target, mut target_rx) = hub.connect().unwrap();
        let (other, mut other_rx) = hub.connect().unwrap();
        let (remote, mut remote_rx) = hub.connect().unwrap();
        hub.register_device(target, DeviceProfile::fire_tv_aftdct31("tv-skip"));
        hub.register_device(other, DeviceProfile::fire_tv_aftdct31("tv-other"));
        while target_rx.try_recv().is_ok() {}
        while other_rx.try_recv().is_ok() {}
        while remote_rx.try_recv().is_ok() {}

        let message = serde_json::json!({
            "type": "skip_segment", "target_device_id": "tv-skip",
            "playback_id": "playback-1", "offer_id": "offer-1"
        });
        hub.handle_event(remote, serde_json::from_value(message.clone()).unwrap());
        let routed: serde_json::Value =
            serde_json::from_str(&target_rx.try_recv().unwrap()).unwrap();
        assert_eq!(routed, message);
        assert!(other_rx.try_recv().is_err());
        assert!(remote_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn next_episode_playback_action_and_now_playing_field_round_trip() {
        let hub = RemoteHub::default();
        let (tv_conn, mut tv_rx) = hub.connect().unwrap();
        let (remote_conn, mut remote_rx) = hub.connect().unwrap();
        hub.register_device(tv_conn, DeviceProfile::fire_tv_aftdct31("tv-next"));
        while tv_rx.try_recv().is_ok() {}
        while remote_rx.try_recv().is_ok() {}

        hub.handle_event(
            tv_conn,
            RemoteEvent::DeviceState {
                device_id: "tv-next".into(),
                device_name: "Living Room".into(),
                screen: "player".into(),
                now_playing: Some(velvet_proto::NowPlayingState {
                    display_season: None,
                    season: None,
                    episode: None,
                    media_id: "series:77001".into(),
                    title: "The Glass Coast".into(),
                    subtitle: Some("S1 · E3 · Tide Gate".into()),
                    position_secs: 180.0,
                    duration_secs: 2880.0,
                    paused: false,
                    stream_badge: "4K · HEVC".into(),
                    playback_id: None,
                    next_episode: Some("S1 · E4 · Night Ferry".into()),
                    skip_offer: None,
                    audio_track: None,
                    subtitle_track: None,
                }),
                telemetry: None,
            },
        );
        let list_msg = remote_rx.recv().await.unwrap();
        assert!(list_msg.contains("\"next_episode\":\"S1 · E4 · Night Ferry\""));

        // Movies/finales omit next_episode cleanly
        hub.handle_event(
            tv_conn,
            RemoteEvent::DeviceState {
                device_id: "tv-next".into(),
                device_name: "Living Room".into(),
                screen: "player".into(),
                now_playing: Some(velvet_proto::NowPlayingState {
                    display_season: None,
                    season: None,
                    episode: None,
                    media_id: "movie:9001".into(),
                    title: "Constantine".into(),
                    subtitle: None,
                    position_secs: 60.0,
                    duration_secs: 7260.0,
                    paused: false,
                    stream_badge: "4K · HEVC".into(),
                    playback_id: None,
                    next_episode: None,
                    skip_offer: None,
                    audio_track: None,
                    subtitle_track: None,
                }),
                telemetry: None,
            },
        );
        let movie_msg = remote_rx.recv().await.unwrap();
        assert!(!movie_msg.contains("\"next_episode\""));
        while tv_rx.try_recv().is_ok() {}

        hub.handle_event(
            remote_conn,
            RemoteEvent::PlaybackControl {
                target_device_id: "tv-next".into(),
                action: velvet_proto::PlaybackAction::NextEpisode,
                seek_secs: None,
            },
        );
        let routed = tv_rx.recv().await.unwrap();
        assert!(routed.contains("\"action\":\"next_episode\""));
    }

    #[tokio::test]
    async fn history_removed_broadcasts_to_tvs_and_inbound_event_is_noop() {
        let hub = RemoteHub::default();
        let (tv, mut tv_rx) = hub.connect().unwrap();
        let (phone, mut phone_rx) = hub.connect().unwrap();
        hub.register_device(tv, DeviceProfile::fire_tv_aftdct31("tv-h"));
        while tv_rx.try_recv().is_ok() {}
        while phone_rx.try_recv().is_ok() {}

        hub.broadcast_history_removed("series:42");
        let msg = tv_rx.try_recv().unwrap();
        let parsed: RemoteEvent = serde_json::from_str(&msg).unwrap();
        match parsed {
            RemoteEvent::HistoryRemoved { media_id } => assert_eq!(media_id, "series:42"),
            other => panic!("expected HistoryRemoved, got {other:?}"),
        }
        assert!(
            phone_rx.try_recv().is_err(),
            "web remote should not receive history_removed"
        );

        // Inbound HistoryRemoved from a client is an explicit no-op.
        hub.handle_event(
            phone,
            RemoteEvent::HistoryRemoved {
                media_id: "movie:1".into(),
            },
        );
        assert!(tv_rx.try_recv().is_err());
        assert!(phone_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn atomic_replacement_keeps_online_preserves_audience_and_ignores_late_old_disconnect() {
        let hub = RemoteHub::default();
        let (old_conn, mut old_rx, old_ctl) = hub.connect_socket().unwrap();
        let (new_conn, mut new_rx, new_ctl) = hub.connect_socket().unwrap();
        let (observer, mut obs_rx) = hub.connect().unwrap();
        let _ = observer;

        let profile = DeviceProfile::fire_tv_aftdct31("tv-r");
        assert!(hub.register_device(old_conn, profile.clone()));
        assert!(hub.set_audience(
            "tv-r",
            velvet_proto::Audience {
                kind: velvet_proto::AudienceKind::Guest,
                name: None,
                profile_id: None,
            },
        ));
        while obs_rx.try_recv().is_ok() {}
        while old_rx.try_recv().is_ok() {}
        while new_rx.try_recv().is_ok() {}

        assert!(hub.register_device_with_mode(new_conn, profile, DeviceReplaceMode::ReplaceAny,));
        assert_eq!(old_ctl.end_reason(), Some(WsEnd::Replaced));
        assert_eq!(new_ctl.end_reason(), None);

        // Observer sees a single update with the TV still online and Guest audience preserved.
        let update = obs_rx.try_recv().unwrap();
        assert!(update.contains("\"online\":true"));
        assert!(obs_rx.try_recv().is_err());
        let dev = hub.device("tv-r").unwrap();
        assert!(dev.online);
        assert_eq!(
            dev.audience.as_ref().map(|a| a.kind),
            Some(velvet_proto::AudienceKind::Guest)
        );

        // Late disconnect from the old socket is a complete no-op.
        hub.disconnect(old_conn);
        assert!(obs_rx.try_recv().is_err());
        let dev_after = hub.device("tv-r").unwrap();
        assert!(dev_after.online);
        assert_eq!(
            dev_after.audience.as_ref().map(|a| a.kind),
            Some(velvet_proto::AudienceKind::Guest)
        );
    }

    #[tokio::test]
    async fn evict_signals_slow_socket_control() {
        let hub = RemoteHub::default();
        let (slow_conn, _slow_rx, slow_ctl) = hub.connect_socket().unwrap();
        assert!(hub.register_device(slow_conn, DeviceProfile::fire_tv_aftdct31("tv-slow")));
        // Fill outbound queue beyond CONNECTION_QUEUE so broadcast triggers eviction.
        for _ in 0..=CONNECTION_QUEUE {
            hub.broadcast_history_removed("movie:1");
        }
        assert_eq!(slow_ctl.end_reason(), Some(WsEnd::Slow));
        assert!(!hub.device("tv-slow").unwrap().online);
    }

    #[tokio::test(start_paused = true)]
    async fn probe_owner_silent_distinguishes_live_silent_and_in_process() {
        let hub = RemoteHub::default();
        // 1. In-process owner (connect(), no real socket) stays protected.
        let (in_proc, _rx1) = hub.connect().unwrap();
        assert!(hub.register_device(in_proc, DeviceProfile::fire_tv_aftdct31("tv-inproc")));
        assert!(
            !hub.probe_owner_silent("tv-inproc", in_proc, Duration::from_secs(2))
                .await
        );

        // 2. Socket owner that replies with inbound frame (Pong) stays protected.
        let (live_id, _rx2, live_ctl) = hub.connect_socket().unwrap();
        assert!(hub.register_device(live_id, DeviceProfile::fire_tv_aftdct31("tv-live")));
        let reply_ctl = Arc::clone(&live_ctl);
        let replier = tokio::spawn(async move {
            reply_ctl.notified_probe().await;
            reply_ctl.note_inbound();
        });
        assert!(
            !hub.probe_owner_silent("tv-live", live_id, Duration::from_secs(2))
                .await
        );
        replier.await.unwrap();

        // 3. Silent half-open socket owner times out and is reported silent.
        let (ghost_id, _rx3, _ghost_ctl) = hub.connect_socket().unwrap();
        assert!(hub.register_device(ghost_id, DeviceProfile::fire_tv_aftdct31("tv-ghost")));
        assert!(
            hub.probe_owner_silent("tv-ghost", ghost_id, Duration::from_millis(2500))
                .await
        );
    }
}
