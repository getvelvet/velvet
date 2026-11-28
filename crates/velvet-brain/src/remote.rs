use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::mpsc;
use uuid::Uuid;
use velvet_proto::{ConnectedDeviceSummary, DeviceProfile, RemoteEvent};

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
    tx: mpsc::UnboundedSender<String>,
    device_id: Option<String>,
}

#[derive(Clone)]
struct DeviceEntry {
    summary: ConnectedDeviceSummary,
    connection_id: Option<Uuid>,
}

impl RemoteHub {
    pub fn connect(&self) -> (Uuid, mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let id = Uuid::new_v4();
        self.inner.lock().unwrap().connections.insert(
            id,
            ConnectionEntry {
                tx,
                device_id: None,
            },
        );
        let snapshot = self.device_list_message();
        self.send_to_connection(id, snapshot);
        (id, rx)
    }

    pub fn disconnect(&self, connection_id: Uuid) {
        let device_id = {
            let mut inner = self.inner.lock().unwrap();
            let device_id = inner
                .connections
                .remove(&connection_id)
                .and_then(|entry| entry.device_id);
            if let Some(device_id) = &device_id {
                if let Some(device) = inner.devices.get_mut(device_id) {
                    if device.connection_id == Some(connection_id) {
                        device.connection_id = None;
                        device.summary.online = false;
                    }
                }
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
                screen: _,
                now_playing,
            } => {
                {
                    let mut inner = self.inner.lock().unwrap();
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
                                },
                                connection_id: Some(source),
                            });
                    entry.summary.name = device_name;
                    entry.summary.online = true;
                    entry.summary.now_playing = now_playing;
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
            if let Some(connection) = inner.connections.get_mut(&connection_id) {
                connection.device_id = Some(profile.device_id.clone());
            }
            inner.devices.insert(
                profile.device_id.clone(),
                DeviceEntry {
                    summary: ConnectedDeviceSummary {
                        device_id: profile.device_id.clone(),
                        name: profile.name.clone(),
                        model: profile.model.clone(),
                        online: true,
                        now_playing: None,
                    },
                    connection_id: Some(connection_id),
                },
            );
        }
        self.broadcast_device_list();
    }

    pub fn register_disconnected_device(&self, profile: DeviceProfile) {
        let mut inner = self.inner.lock().unwrap();
        inner
            .devices
            .entry(profile.device_id.clone())
            .and_modify(|entry| {
                entry.summary.name = profile.name.clone();
                entry.summary.model = profile.model.clone();
            })
            .or_insert_with(|| DeviceEntry {
                summary: ConnectedDeviceSummary {
                    device_id: profile.device_id.clone(),
                    name: profile.name.clone(),
                    model: profile.model.clone(),
                    online: false,
                    now_playing: None,
                },
                connection_id: None,
            });
    }

    pub fn devices(&self) -> Vec<ConnectedDeviceSummary> {
        self.inner
            .lock()
            .unwrap()
            .devices
            .values()
            .map(|entry| entry.summary.clone())
            .collect()
    }

    pub fn broadcast_raw(&self, message: String) {
        let senders = self
            .inner
            .lock()
            .unwrap()
            .connections
            .values()
            .map(|connection| connection.tx.clone())
            .collect::<Vec<_>>();
        for tx in senders {
            let _ = tx.send(message.clone());
        }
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
        let mut devices = self.devices();
        devices.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.device_id.cmp(&b.device_id))
        });
        serde_json::to_string(&RemoteEvent::DeviceList { devices })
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
        if let Some(tx) = tx {
            let _ = tx.send(message);
        }
    }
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
        let (tv_id, mut tv_rx) = hub.connect();
        let (_remote_id, mut remote_rx) = hub.connect();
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
        let (tv_conn, _tv_rx) = hub.connect();
        let (_remote_conn, mut remote_rx) = hub.connect();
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
}
