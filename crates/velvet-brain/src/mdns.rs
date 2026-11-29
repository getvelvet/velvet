use std::net::SocketAddr;

use mdns_sd::{DaemonEvent, IfKind, ServiceDaemon, ServiceInfo};

use crate::config::BrainConfig;

pub const SERVICE_TYPE: &str = "_velvet._tcp.local.";

pub(crate) struct Advertisement(ServiceDaemon);

impl Drop for Advertisement {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

pub(crate) fn advertise(
    config: &BrainConfig,
    addr: SocketAddr,
    brain_id: &str,
) -> Option<Advertisement> {
    if !config
        .enable_mdns
        .unwrap_or_else(|| !addr.ip().is_loopback())
    {
        return None;
    }
    match register(config, addr, brain_id) {
        Ok(advertisement) => Some(advertisement),
        Err(err) => {
            tracing::warn!(error = %err, "mDNS advertisement unavailable");
            None
        }
    }
}

fn register(
    config: &BrainConfig,
    addr: SocketAddr,
    brain_id: &str,
) -> mdns_sd::Result<Advertisement> {
    let info = service(config, addr, brain_id)?;
    let advertisement = Advertisement(ServiceDaemon::new()?);
    let daemon = &advertisement.0;
    if addr.is_ipv4() {
        daemon.disable_interface(IfKind::IPv6)?;
    }
    let events = daemon.monitor()?;
    daemon.register(info)?;
    tokio::spawn(async move {
        while let Ok(event) = events.recv_async().await {
            if let DaemonEvent::Error(err) = event {
                tracing::warn!(error = %err, "mDNS advertisement error");
            }
        }
    });
    Ok(advertisement)
}

fn service(config: &BrainConfig, addr: SocketAddr, id: &str) -> mdns_sd::Result<ServiceInfo> {
    let hostname = format!("velvet-{id}.local.");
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
        ("version", env!("CARGO_PKG_VERSION")),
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
    fn dns_sd_uses_the_bound_port_and_expected_txt_records() {
        let config = BrainConfig {
            name: "Velvet Upstairs".into(),
            require_auth: true,
            ..Default::default()
        };
        let addr = "192.168.0.42:42042".parse().unwrap();
        let info = service(&config, addr, "test").unwrap();
        assert_eq!(info.get_fullname(), "Velvet Upstairs._velvet._tcp.local.");
        assert_eq!(info.get_port(), 42042);
        assert_eq!(info.get_property_val_str("id"), Some("test"));
        assert_eq!(info.get_property_val_str("name"), Some("Velvet Upstairs"));
        assert_eq!(
            info.get_property_val_str("version"),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(info.get_property_val_str("auth"), Some("true"));
        assert_eq!(info.get_property_val_str("path"), Some("/"));
        assert!(advertise(&config, "127.0.0.1:42042".parse().unwrap(), "test").is_none());
    }
}
