//! LAN and Tailscale address selection shared by `serve`, `init`, and `doctor`.
#![cfg_attr(target_os = "macos", allow(dead_code))]

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub name: String,
    pub ip: Ipv4Addr,
    pub up: bool,
    pub p2p: bool,
}

/// Return true if `ip` is a Tailscale address on a Tailscale interface.
pub(crate) fn is_tailscale_ip(ip: IpAddr, interface: &str) -> bool {
    let v6 = |ip: std::net::Ipv6Addr| ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0];
    match ip {
        IpAddr::V4(ip) => {
            let cgnat = u32::from(ip) >> 22 == u32::from(Ipv4Addr::new(100, 64, 0, 0)) >> 22;
            let lower = interface.to_ascii_lowercase();
            cgnat
                && (lower.starts_with("tailscale")
                    || (cfg!(target_os = "macos") && lower.starts_with("utun")))
        }
        IpAddr::V6(ip) => v6(ip),
    }
}

fn is_rfc1918(ip: Ipv4Addr) -> bool {
    ip.is_private()
}

fn is_excluded_interface(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("vethernet (wsl") || lower.starts_with("vethernet (default switch") {
        return true;
    }
    if lower.starts_with("veth") && !lower.starts_with("vethernet") {
        return true;
    }
    const EXCLUDED: &[&str] = &[
        "wsl",
        "tailscale",
        "wireguard",
        "zerotier",
        "openvpn",
        "wintun",
        "tap-",
        "vpn",
        "virtualbox",
        "vmware",
        "vmnet",
        "docker",
        "br-",
        "loopback",
        "bluetooth",
        "npcap",
    ];
    EXCLUDED.iter().any(|needle| lower.contains(needle))
}

fn is_deprioritized(candidate: &Candidate) -> bool {
    let lower = candidate.name.to_ascii_lowercase();
    let octets = candidate.ip.octets();
    lower.starts_with("vethernet")
        || (octets[0] == 192 && octets[1] == 168 && octets[2] == 56)
}

fn subnet_rank(ip: Ipv4Addr) -> u8 {
    match ip.octets() {
        [192, 168, ..] => 0,
        [10, ..] => 1,
        [172, 16..=31, ..] => 2,
        _ => 3,
    }
}

fn is_eligible(candidate: &Candidate) -> bool {
    candidate.up
        && !candidate.p2p
        && is_rfc1918(candidate.ip)
        && !is_excluded_interface(&candidate.name)
}

/// Choose the best LAN IPv4 address from local interfaces and the OS default-route probe.
///
/// Pure and unit-testable on every platform.
pub(crate) fn pick(candidates: &[Candidate], routed: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
    let eligible: Vec<&Candidate> = candidates.iter().filter(|c| is_eligible(c)).collect();
    if let Some(routed) = routed {
        if eligible.iter().any(|c| c.ip == routed) {
            return Some(routed);
        }
        // If `if_addrs` returned nothing (e.g. restricted sandbox) but the OS route probe
        // returned a private IPv4, still trust it.
        if candidates.is_empty() && is_rfc1918(routed) {
            return Some(routed);
        }
    }
    eligible
        .into_iter()
        .min_by_key(|c| (is_deprioritized(c), subnet_rank(c.ip), c.ip))
        .map(|c| c.ip)
}

fn probe_default_route() -> Option<Ipv4Addr> {
    let addr = UdpSocket::bind("0.0.0.0:0")
        .and_then(|socket| {
            socket.connect("192.0.2.1:80")?;
            socket.local_addr()
        })
        .ok()?;
    match addr.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

pub(crate) fn current_candidates() -> Vec<Candidate> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|iface| match iface.ip() {
            IpAddr::V4(ip) => Some(Candidate {
                up: iface.is_oper_up(),
                p2p: iface.is_p2p(),
                name: iface.name,
                ip,
            }),
            IpAddr::V6(_) => None,
        })
        .collect()
}

pub(crate) fn infer_lan_url(bind_addr: &str) -> String {
    let port = bind_addr
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .unwrap_or(7420);
    let host = if bind_addr.starts_with("0.0.0.0") || bind_addr.starts_with("[::]") {
        let routed = probe_default_route();
        let candidates = current_candidates();
        pick(&candidates, routed)
            .or(routed)
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "127.0.0.1".into())
    } else {
        bind_addr
            .rsplit_once(':')
            .map(|(host, _)| host.trim_matches(['[', ']']).to_string())
            .unwrap_or_else(|| "127.0.0.1".into())
    };
    if host.contains(':') {
        format!("http://[{host}]:{port}")
    } else {
        format!("http://{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(name: &str, ip: &str, up: bool, p2p: bool) -> Candidate {
        Candidate {
            name: name.into(),
            ip: ip.parse().unwrap(),
            up,
            p2p,
        }
    }

    #[test]
    fn filters_windows_virtual_adapters_and_prefers_real_lan() {
        let candidates = vec![
            cand("vEthernet (WSL (Hyper-V firewall))", "172.24.16.1", true, false),
            cand("vEthernet (Default Switch)", "172.28.64.1", true, false),
            cand("Tailscale", "100.88.12.4", true, false),
            cand("VirtualBox Host-Only Network", "192.168.56.1", true, false),
            cand("Wi-Fi", "192.168.1.42", true, false),
            cand("Ethernet 2", "169.254.12.34", true, false),
        ];
        // Even if the OS probe hits WSL/Tailscale first, real Wi-Fi wins.
        assert_eq!(
            pick(&candidates, Some("172.24.16.1".parse().unwrap())),
            Some("192.168.1.42".parse().unwrap())
        );
        assert_eq!(
            pick(&candidates, Some("100.88.12.4".parse().unwrap())),
            Some("192.168.1.42".parse().unwrap())
        );
    }

    #[test]
    fn keeps_external_hyperv_switch_as_deprioritized_fallback() {
        let only_vswitch = vec![
            cand("vEthernet (WSL)", "172.20.0.1", true, false),
            cand("vEthernet (External Ethernet)", "192.168.1.50", true, false),
        ];
        assert_eq!(
            pick(&only_vswitch, None),
            Some("192.168.1.50".parse().unwrap())
        );

        let with_physical = vec![
            cand("vEthernet (External Ethernet)", "192.168.1.50", true, false),
            cand("Ethernet", "10.0.0.20", true, false),
        ];
        assert_eq!(
            pick(&with_physical, None),
            Some("10.0.0.20".parse().unwrap())
        );
    }

    #[test]
    fn tailscale_detection_is_case_insensitive_for_windows_adapter() {
        assert!(is_tailscale_ip("100.64.10.1".parse().unwrap(), "Tailscale"));
        assert!(is_tailscale_ip("100.64.10.1".parse().unwrap(), "tailscale0"));
        assert!(!is_tailscale_ip("100.64.10.1".parse().unwrap(), "Ethernet"));
        assert!(!is_tailscale_ip("192.168.1.1".parse().unwrap(), "Tailscale"));
        assert!(is_tailscale_ip("fd7a:115c:a1e0::1".parse().unwrap(), "Tailscale"));
    }
}
