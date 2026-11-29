use std::net::{IpAddr, Ipv4Addr};

use anyhow::{Result, bail};
use serde_json::json;

use super::{Output, absolute, config_path};
use crate::config::{self, BrainConfig, CliOptions};

pub(super) fn run(cli: &CliOptions) -> Result<Output> {
    let path = absolute(config_path(cli))?;
    let adjacent = path.with_file_name("secrets.toml");
    if adjacent == path {
        bail!("config path must differ from secrets.toml");
    }
    let created_config = config::scaffold_config(&path, Some(&adjacent))?;
    let brain = config::load_brain(cli)?;
    let secrets = absolute(&brain.secrets_path)?;
    if secrets == path || secrets.canonicalize().ok() == path.canonicalize().ok() {
        bail!("config and secrets paths must differ");
    }
    let created_secrets = config::scaffold_secrets(&secrets)?;
    let (lan_url, tailscale_url) = advertise_urls(&brain);
    Output::new(json!({
        "config_path": path,
        "secrets_path": secrets,
        "created_config": created_config,
        "created_secrets": created_secrets,
        "lan_url": lan_url,
        "tailscale_url": tailscale_url,
    }))
}

pub(super) fn advertise_urls(config: &BrainConfig) -> (String, Option<String>) {
    let port = super::local_url(config)
        .port_or_known_default()
        .unwrap_or(7420);
    let interfaces = if_addrs::get_if_addrs().unwrap_or_default();
    let tailscale_url = config.tailscale_url.clone().or_else(|| {
        interfaces
            .iter()
            .filter(|interface| tailscale_ip(interface.ip(), &interface.name))
            .map(|interface| interface.ip())
            .min()
            .map(|ip| ip_url(ip, port))
    });
    let lan_url = config.lan_url.clone().unwrap_or_else(|| {
        let inferred = crate::infer_lan_url(&config.bind_addr);
        if inferred == format!("http://127.0.0.1:{port}")
            && (config.bind_addr.starts_with("0.0.0.0:") || config.bind_addr.starts_with("[::]:"))
        {
            return interfaces
                .iter()
                .map(|interface| interface.ip())
                .filter(|ip| matches!(ip, IpAddr::V4(ip) if ip.is_private() || ip.is_link_local()))
                .min()
                .map_or(inferred, |ip| ip_url(ip, port));
        }
        inferred
    });
    (lan_url, tailscale_url)
}

fn ip_url(ip: IpAddr, port: u16) -> String {
    format!("http://{}", std::net::SocketAddr::new(ip, port))
}

fn tailscale_ip(ip: IpAddr, interface: &str) -> bool {
    let v6 = |ip: std::net::Ipv6Addr| ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0];
    match ip {
        IpAddr::V4(ip) => {
            let cgnat = u32::from(ip) >> 22 == u32::from(Ipv4Addr::new(100, 64, 0, 0)) >> 22;
            cgnat
                && (interface.starts_with("tailscale")
                    || (cfg!(target_os = "macos") && interface.starts_with("utun")))
        }
        IpAddr::V6(ip) => v6(ip),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_recognizes_tailscale_addresses_on_the_expected_interfaces() {
        assert!(tailscale_ip("100.64.10.1".parse().unwrap(), "tailscale0"));
        assert!(!tailscale_ip("100.64.10.1".parse().unwrap(), "eth0"));
        assert!(!tailscale_ip("192.168.10.1".parse().unwrap(), "tailscale0"));
        assert!(tailscale_ip("fd7a:115c:a1e0::1".parse().unwrap(), "utun4"));
        assert_eq!(
            ip_url("fd7a:115c:a1e0::1".parse().unwrap(), 7420),
            "http://[fd7a:115c:a1e0::1]:7420"
        );
    }
}
