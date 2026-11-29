use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

/// Per-connection outbound queue depth; a client that falls this far behind
/// is evicted instead of growing memory without bound.
pub const CONNECTION_QUEUE: usize = 64;
/// Maximum simultaneous WebSocket clients.
pub const MAX_CONNECTIONS: usize = 32;
use uuid::Uuid;
use velvet_proto::{ConnectedDeviceSummary, DeviceProfile, DeviceTelemetry, RemoteEvent};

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
            RemoteEvent::RegisterDevice { profile } => self.register_device(source, profile),
            RemoteEvent::DeviceState {
                device_id,
                device_name,
                screen,
                now_playing,
                telemetry,
            } => {
                {
                    let mut inner = self.inner.lock().unwrap();
                    if inner
                        .devices
                        .get(&device_id)
                        .and_then(|d| d.connection_id)
                        .is_some_and(|id| id != source)
                        || !claim_device(&mut inner, source, &device_id)
                    {
                        return;
                    }
                    let entry =
                        inner
                            .devices
                            .entry(device_id.clone())
                            .or_insert_with(|| DeviceEntry {
                                summary: ConnectedDeviceSummary {
                                    device_id: device_id.clone(),
                                    name: device_name.clone(),
                                    model: "unknown".into(),
                                    online: true,
                                    now_playing: None,
                                    screen: None,
                                    telemetry: None,
                                    profile: None,
                                },
                                connection_id: Some(source),
                            });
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
                    entry.connection_id = Some(source);
                }
                self.broadcast_device_list();
            }
            RemoteEvent::DeviceList { .. } => {
                self.send_to_connection(source, self.device_list_message());
            }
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

    pub fn register_device(&self, connection_id: Uuid, profile: DeviceProfile) {
        {
            let mut inner = self.inner.lock().unwrap();
            if !claim_device(&mut inner, connection_id, &profile.device_id) {
                return;
            }
            let entry = upsert_profile(&mut inner, profile);
            entry.summary.online = true;
            entry.connection_id = Some(connection_id);
        }
        self.broadcast_device_list();
    }

    pub fn register_disconnected_device(&self, profile: DeviceProfile) {
        upsert_profile(&mut self.inner.lock().unwrap(), profile);
        self.broadcast_device_list();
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
        let senders = self
            .inner
            .lock()
            .unwrap()
            .connections
            .iter()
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

    pub fn broadcast_progress(&self, progress: &velvet_proto::WatchProgress) {
        self.broadcast_raw(
            json!({
                "type": "watch_progress",
                "progress": progress,
            })
            .to_string(),
        );
    }

    fn broadcast_device_list(&self) {
        self.broadcast_raw(self.device_list_message());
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

fn claim_device(inner: &mut HubInner, connection_id: Uuid, device_id: &str) -> bool {
    let Some(connection) = inner.connections.get_mut(&connection_id) else {
        return false;
    };
    match &connection.device_id {
        Some(id) => id == device_id,
        None => {
            connection.device_id = Some(device_id.to_owned());
            true
        }
    }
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
    async fn device_state_screen_is_tracked_in_summary() {
        let hub = RemoteHub::default();
        let (tv, _rx) = hub.connect().unwrap();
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
}
