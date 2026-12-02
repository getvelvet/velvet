use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use uuid::Uuid;
use velvet_proto::{ConnectedDeviceSummary, DeviceProfile, DeviceTelemetry, RemoteEvent};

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

#[derive(Clone, Default)]
pub struct RemoteHub {
    inner: Arc<Mutex<HubInner>>,
}

#[derive(Default)]
struct HubInner {
    connections: HashMap<Uuid, ConnectionEntry>,
    devices: HashMap<String, DeviceEntry>,
}

struct ConnectionEntry {
    tx: mpsc::Sender<String>,
    device_id: Option<String>,
}

#[derive(Clone)]
struct DeviceEntry {
    summary: ConnectedDeviceSummary,
    connection_id: Option<Uuid>,
}

impl RemoteHub {
    /// Register a new client, or `None` when [`MAX_CONNECTIONS`] are open.
    pub fn connect(&self) -> Option<(Uuid, mpsc::Receiver<String>)> {
        let (tx, rx) = mpsc::channel(CONNECTION_QUEUE);
        let id = Uuid::new_v4();
        {
            let mut inner = self.inner.lock().unwrap();
            if inner.connections.len() >= MAX_CONNECTIONS {
                return None;
            }
            inner.connections.insert(
                id,
                ConnectionEntry {
                    tx,
                    device_id: None,
                },
            );
        }
        let snapshot = self.device_list_message();
        self.send_to_connection(id, snapshot);
        Some((id, rx))
    }

    pub fn connection_count(&self) -> usize {
        self.inner.lock().unwrap().connections.len()
    }

    pub fn disconnect(&self, connection_id: Uuid) {
        let device_id = {
            let mut inner = self.inner.lock().unwrap();
            let device_id = inner
                .connections
                .remove(&connection_id)
                .and_then(|entry| entry.device_id);
            if let Some(device_id) = &device_id
                && let Some(device) = inner.devices.get_mut(device_id)
                && device.connection_id == Some(connection_id)
            {
                device.connection_id = None;
                device.summary.online = false;
            }
            device_id
        };
        if device_id.is_some() {
            self.broadcast_device_list();
        }
    }

    pub fn handle_event(&self, source: Uuid, event: RemoteEvent) {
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
                    let mut inner = self.inner.lock().unwrap();
                    if !valid_device_field(&device_name) {
                        return;
                    }
                    // State is accepted only from the connection that registered
                    // this device ID; it never creates or claims a route.
                    let Some(entry) = inner.devices.get_mut(&device_id) else {
                        return;
                    };
                    if entry.connection_id != Some(source) {
                        return;
                    }
                    let before = entry.summary.clone();
                    if entry.summary.profile.is_none() {
                        entry.summary.name = device_name;
                    }
                    if let Some(mut telemetry) = telemetry {
                        clamp_telemetry(&mut telemetry);
                        telemetry.updated_at.get_or_insert_with(chrono::Utc::now);
                        entry.summary.telemetry = Some(telemetry);
                    }
                    entry.summary.online = true;
                    entry.summary.now_playing = now_playing;
                    entry.summary.screen = Some(screen).filter(|s| !s.is_empty());
                    // TVs report state on every screen change and playback
                    // tick; only fan out a device list when it changed.
                    before != entry.summary
                };
                if changed {
                    self.broadcast_device_list();
                }
            }
            RemoteEvent::PlaybackFailed { ref device_id, ref code } => {
                if code == "TORBOX_MONTHLY_LIMIT"
                    && self.inner.lock().unwrap().devices.get(device_id)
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
            targeted => {
                let target = target_device_id(&targeted).map(str::to_string);
                if let Some(target) = target {
                    let message = serde_json::to_string(&targeted).unwrap_or_else(|_| "{}".into());
                    let destination = {
                        let inner = self.inner.lock().unwrap();
                        inner
                            .devices
                            .get(&target)
                            .and_then(|device| device.connection_id)
                    };
                    if let Some(destination) = destination {
                        self.send_to_connection(destination, message);
                    }
                }
            }
        }
    }

    pub fn can_claim_device(&self, connection_id: Uuid, device_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .can_claim_device(connection_id, device_id)
    }

    pub(crate) fn can_add_device(&self, device_id: &str) -> bool {
        self.inner.lock().unwrap().can_add_device(device_id)
    }

    pub(crate) fn device_is_online(&self, device_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .devices
            .get(device_id)
            .is_some_and(|device| device.connection_id.is_some())
    }

    pub fn register_device(&self, connection_id: Uuid, profile: DeviceProfile) -> bool {
        {
            let mut inner = self.inner.lock().unwrap();
            if !valid_device_profile(&profile)
                || !claim_device(&mut inner, connection_id, &profile.device_id)
            {
                return false;
            }
            let entry = upsert_profile(&mut inner, profile);
            entry.summary.online = true;
            entry.connection_id = Some(connection_id);
        }
        self.broadcast_device_list();
        true
    }

    /// Drop any live route for a TV ID that was just enrolled, so only its
    /// device-bound bearer can register it again.
    pub(crate) fn reserve_device(&self, device_id: &str) {
        let changed = {
            let mut inner = self.inner.lock().unwrap();
            inner.devices.get_mut(device_id).is_some_and(|device| {
                device.summary.online = false;
                device.summary.now_playing = None;
                device.summary.screen = None;
                device.connection_id.take().is_some()
            })
        };
        if changed {
            self.broadcast_device_list();
        }
    }

    pub fn register_disconnected_device(&self, profile: DeviceProfile) -> bool {
        {
            let mut inner = self.inner.lock().unwrap();
            if !valid_device_profile(&profile) || !inner.can_add_device(&profile.device_id) {
                return false;
            }
            upsert_profile(&mut inner, profile);
        }
        self.broadcast_device_list();
        true
    }

    pub fn list_devices(&self) -> Vec<ConnectedDeviceSummary> {
        let mut devices: Vec<_> = self
            .inner
            .lock()
            .unwrap()
            .devices
            .values()
            .map(|entry| entry.summary.clone())
            .collect();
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

    /// Drop a client whose queue is full. Dropping its sender ends the
    /// socket's writer task, which closes the WebSocket.
    fn evict(&self, connection_id: Uuid) {
        tracing::warn!(%connection_id, "evicting slow remote client (outbound queue full)");
        self.disconnect(connection_id);
    }

    /// Progress updates go to registered devices (TVs) only: the phone
    /// remote never registers a device and ignores everything but
    /// `device_list`.
    pub fn broadcast_progress(&self, progress: &velvet_proto::WatchProgress) {
        self.broadcast_where(
            json!({
                "type": "watch_progress",
                "progress": progress,
            })
            .to_string(),
            |connection| connection.device_id.is_some(),
        );
    }

    /// Notify registered TV clients that a title was removed from watch history.
    pub fn broadcast_history_removed(&self, media_id: &str) {
        let message = serde_json::to_string(&RemoteEvent::HistoryRemoved {
            media_id: media_id.to_string(),
        })
        .unwrap_or_else(|_| {
            json!({
                "type": "history_removed",
                "media_id": media_id,
            })
            .to_string()
        });
        self.broadcast_where(message, |connection| connection.device_id.is_some());
    }

    fn broadcast_device_list(&self) {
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

impl HubInner {
    fn can_add_device(&self, device_id: &str) -> bool {
        self.devices.len() < MAX_DEVICES || self.devices.contains_key(device_id)
    }

    fn can_claim_device(&self, connection_id: Uuid, device_id: &str) -> bool {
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
                .is_none_or(|owner| owner == connection_id)
    }
}

fn claim_device(inner: &mut HubInner, connection_id: Uuid, device_id: &str) -> bool {
    if !inner.can_claim_device(connection_id, device_id) {
        return false;
    }
    let connection = inner.connections.get_mut(&connection_id).unwrap();
    connection
        .device_id
        .get_or_insert_with(|| device_id.to_owned());
    true
}

fn upsert_profile(inner: &mut HubInner, profile: DeviceProfile) -> &mut DeviceEntry {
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
            },
            connection_id: None,
        });
    entry.summary.name.clone_from(&profile.name);
    entry.summary.model.clone_from(&profile.model);
    entry.summary.profile = Some(profile);
    entry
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

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::{DeviceProfile, DpadAction};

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
        assert_eq!(hub.connection_count(), 0, "slow client {slow_id} must be evicted");

        let mut held = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            held.push(hub.connect().expect("under the cap"));
        }
        assert!(hub.connect().is_none(), "connection cap must reject client #33");
        hub.disconnect(held.pop().unwrap().0);
        assert!(hub.connect().is_some());
    }

    #[tokio::test]
    async fn progress_goes_to_tvs_only_and_unchanged_device_state_is_not_rebroadcast() {
        let hub = RemoteHub::default();
        let (tv, mut tv_rx) = hub.connect().unwrap();
        let (_phone, mut phone_rx) = hub.connect().unwrap();
        hub.handle_event(tv, RemoteEvent::RegisterDevice { profile: DeviceProfile::fire_tv_aftdct31("tv-1") });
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
        assert!(phone_rx.try_recv().is_err(), "web remote must not receive progress");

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
        assert!(phone_rx.try_recv().is_err(), "identical device state must not rebroadcast");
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
        let device = hub.devices().into_iter().find(|d| d.device_id == "tv-9").unwrap();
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
        let routed: serde_json::Value = serde_json::from_str(&target_rx.try_recv().unwrap()).unwrap();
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
        assert!(phone_rx.try_recv().is_err(), "web remote should not receive history_removed");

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
}
