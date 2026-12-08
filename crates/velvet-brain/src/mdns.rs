#[cfg(target_os = "macos")]
use std::net::IpAddr;
use std::net::SocketAddr;
use std::sync::Arc;

use mdns_sd::{DaemonEvent, IfKind, RRType, ServiceDaemon, ServiceInfo};

use crate::config::BrainConfig;

pub const SERVICE_TYPE: &str = "_velvet._tcp.local.";
/// Friendly mDNS hostname advertised for human-readable LAN remote access
/// (`http://velvet.local:7420`). RFC 6762 conflict resolution automatically
/// renames to `velvet-2.local`, `velvet-3.local`, etc. if another host on the
/// same LAN already claims `velvet.local`.
pub const FRIENDLY_HOST: &str = "velvet.local";

/// Normalize and validate a Velvet friendly mDNS hostname (`velvet.local` or
/// RFC 6762 conflict suffix `velvet-<digits>.local`). Rejects unrelated names.
pub(crate) fn normalize_friendly_host(raw: &str) -> Option<String> {
    let host = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    let label = host.strip_suffix(".local")?;
    if label == "velvet" {
        return Some(host);
    }
    let suffix = label.strip_prefix("velvet-")?;
    if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
        return Some(host);
    }
    None
}

pub(crate) struct Advertisement {
    daemon: ServiceDaemon,
    #[cfg(target_os = "macos")]
    info: ServiceInfo,
}

#[cfg(target_os = "macos")]
impl Advertisement {
    /// Re-register the service info so Bonjour/mDNS immediately re-announces
    /// after macOS sleep/wake or network transitions.
    pub(crate) fn reannounce(&self) {
        if let Err(err) = self.daemon.register(self.info.clone()) {
            tracing::warn!(error = %err, "mDNS re-announcement failed");
        }
    }
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        let _ = self.daemon.shutdown();
    }
}

pub(crate) fn advertise(
    config: &BrainConfig,
    addr: SocketAddr,
    brain_id: &str,
    on_host_change: Arc<dyn Fn(&str) + Send + Sync>,
) -> Option<Advertisement> {
    if !config
        .enable_mdns
        .unwrap_or_else(|| !addr.ip().is_loopback())
    {
        return None;
    }
    match register(config, addr, brain_id, on_host_change) {
        Ok(advertisement) => Some(advertisement),
        Err(err) => {
            tracing::warn!(error = %err, "mDNS advertisement unavailable");
            None
        }
    }
}

#[cfg(target_os = "macos")]
fn disable_macos_virtual_interfaces(daemon: &ServiceDaemon) {
    let _ = daemon.disable_interface(IfKind::LoopbackV4);
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        let mut disabled = std::collections::HashSet::new();
        for iface in interfaces {
            if crate::is_excluded_lan_interface(&iface.name) && disabled.insert(iface.name.clone())
            {
                let _ = daemon.disable_interface(IfKind::Name(iface.name));
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn disable_if_excluded_ip(daemon: &ServiceDaemon, ip: IpAddr) {
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for iface in interfaces {
            if iface.ip() == ip && crate::is_excluded_lan_interface(&iface.name) {
                let _ = daemon.disable_interface(IfKind::Name(iface.name));
            }
        }
    }
}

fn register(
    config: &BrainConfig,
    addr: SocketAddr,
    brain_id: &str,
    on_host_change: Arc<dyn Fn(&str) + Send + Sync>,
) -> mdns_sd::Result<Advertisement> {
    let info = service(config, addr, brain_id)?;
    let daemon = ServiceDaemon::new()?;
    if addr.is_ipv4() {
        daemon.disable_interface(IfKind::IPv6)?;
    }
    #[cfg(target_os = "macos")]
    disable_macos_virtual_interfaces(&daemon);
    let events = daemon.monitor()?;
    #[cfg(target_os = "macos")]
    daemon.register(info.clone())?;
    #[cfg(not(target_os = "macos"))]
    daemon.register(info)?;
    on_host_change(FRIENDLY_HOST);
    #[cfg(target_os = "macos")]
    let monitor_daemon = daemon.clone();
    tokio::spawn(async move {
        while let Ok(event) = events.recv_async().await {
            match event {
                DaemonEvent::Error(err) => {
                    tracing::warn!(error = %err, "mDNS advertisement error");
                }
                DaemonEvent::NameChange(change)
                    if matches!(change.rr_type, RRType::A | RRType::AAAA) =>
                {
                    if let Some(new_host) = normalize_friendly_host(&change.new_name) {
                        tracing::info!(
                            original = %change.original,
                            new_host = %new_host,
                            interface = %change.intf_name,
                            "mDNS host renamed after LAN name conflict"
                        );
                        on_host_change(&new_host);
                    }
                }
                #[cfg(target_os = "macos")]
                DaemonEvent::IpAdd(ip) => {
                    disable_if_excluded_ip(&monitor_daemon, ip);
                }
                _ => {}
            }
        }
    });
    Ok(Advertisement {
        daemon,
        #[cfg(target_os = "macos")]
        info,
    })
}

fn service(config: &BrainConfig, addr: SocketAddr, id: &str) -> mdns_sd::Result<ServiceInfo> {
    let hostname = format!("{FRIENDLY_HOST}.");
    let auth = if config.require_auth { "true" } else { "false" };
    let name = config.name.replace(['.', '\\'], " ");
    // Leave space for a DNS-SD conflict suffix, and truncate on a UTF-8 boundary.
    let instance = name.trim();
    let instance = if instance.is_empty() {
        "Velvet Brain"
    } else {
        instance
    };
    let instance = &instance[..instance.floor_char_boundary(55)];
    let display_name = &config.name[..config.name.floor_char_boundary(250)];
    let stable_id = &id[..id.floor_char_boundary(64)];
    let properties = [
        ("id", stable_id),
        ("name", display_name),
        ("version", env!("VELVET_VERSION")),
        ("auth", auth),
        ("path", "/"),
    ];
    let address = if addr.ip().is_unspecified() {
        String::new()
    } else {
        addr.ip().to_string()
    };
    let info = ServiceInfo::new(
        SERVICE_TYPE,
        instance,
        &hostname,
        address.as_str(),
        addr.port(),
        &properties[..],
    )?;
    Ok(if address.is_empty() {
        info.enable_addr_auto()
    } else {
        info
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_sd_uses_friendly_host_bound_port_and_expected_txt_records() {
        let config = BrainConfig {
            name: "Velvet Upstairs".into(),
            require_auth: true,
            ..Default::default()
        };
        let addr = "192.168.0.42:42042".parse().unwrap();
        let info = service(&config, addr, "test").unwrap();
        assert_eq!(info.get_fullname(), "Velvet Upstairs._velvet._tcp.local.");
        assert_eq!(info.get_hostname(), "velvet.local.");
        assert_eq!(info.get_port(), 42042);
        assert_eq!(info.get_property_val_str("id"), Some("test"));
        assert_eq!(info.get_property_val_str("name"), Some("Velvet Upstairs"));
        assert_eq!(
            info.get_property_val_str("version"),
            Some(env!("VELVET_VERSION"))
        );
        assert_eq!(info.get_property_val_str("auth"), Some("true"));
        assert_eq!(info.get_property_val_str("path"), Some("/"));
        assert!(
            advertise(
                &config,
                "127.0.0.1:42042".parse().unwrap(),
                "test",
                Arc::new(|_| {}),
            )
            .is_none()
        );
    }

    #[test]
    fn normalize_friendly_host_accepts_velvet_and_conflict_suffixes_only() {
        assert_eq!(
            normalize_friendly_host("velvet.local."),
            Some("velvet.local".into())
        );
        assert_eq!(
            normalize_friendly_host("VELVET.LOCAL"),
            Some("velvet.local".into())
        );
        assert_eq!(
            normalize_friendly_host("velvet-2.local."),
            Some("velvet-2.local".into())
        );
        assert_eq!(
            normalize_friendly_host("velvet-12.local"),
            Some("velvet-12.local".into())
        );
        for bad in [
            "",
            "attacker.local",
            "velvet-abc.local",
            "velvet-.local",
            "velvet.local.evil.com",
            "velvet",
        ] {
            assert_eq!(normalize_friendly_host(bad), None, "{bad} must be rejected");
        }
    }
}
