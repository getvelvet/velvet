//! LAN and Tailscale address selection shared by `serve`, `init`, and `doctor`.
#![cfg_attr(target_os = "macos", allow(dead_code))]

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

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

/// Return true if `ip` belongs to Tailscale's address space (CGNAT 100.64/10 or
/// Tailscale ULA fd7a:115c:a1e0::/48) regardless of interface name.
pub(crate) fn is_tailscale_addr(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => u32::from(v4) >> 22 == u32::from(Ipv4Addr::new(100, 64, 0, 0)) >> 22,
        IpAddr::V6(v6) => v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

fn bind_host_ip(bind_addr: &str) -> Option<IpAddr> {
    if let Ok(sock) = bind_addr.parse::<SocketAddr>() {
        return Some(sock.ip());
    }
    let host = bind_addr
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(bind_addr)
        .trim_matches(['[', ']']);
    host.parse::<IpAddr>().ok()
}

/// True when the listener bind address can serve traffic on `ip` (wildcard bind
/// or bound directly to `ip`).
pub(crate) fn bind_allows_tailscale_ip(bind_addr: &str, ip: IpAddr) -> bool {
    match bind_host_ip(bind_addr) {
        Some(bound) if bound.is_unspecified() => true,
        Some(bound) => bound.to_canonical() == ip.to_canonical(),
        None => false,
    }
}

/// True when the listener bind address can serve Tailscale traffic at all
/// (wildcard bind or bound directly to a Tailscale address).
pub(crate) fn bind_allows_tailscale(bind_addr: &str) -> bool {
    match bind_host_ip(bind_addr) {
        Some(bound) => bound.is_unspecified() || is_tailscale_addr(bound),
        None => false,
    }
}

/// Pick the best Tailscale interface IP for `bind_addr`, preferring IPv4
/// (`100.64.0.0/10`) over IPv6 (`fd7a:115c:a1e0::/48`).
pub(crate) fn pick_tailscale_ip(
    interfaces: &[(String, IpAddr)],
    bind_addr: &str,
) -> Option<IpAddr> {
    interfaces
        .iter()
        .filter(|(name, ip)| is_tailscale_ip(*ip, name) && bind_allows_tailscale_ip(bind_addr, *ip))
        .map(|(_, ip)| *ip)
        .min_by_key(|ip| match ip {
            IpAddr::V4(v4) => (0u8, u128::from(u32::from(*v4))),
            IpAddr::V6(v6) => (1u8, u128::from(*v6)),
        })
}

pub(crate) fn format_http_ip_url(ip: IpAddr, port: u16) -> String {
    match (ip, port) {
        (IpAddr::V4(v4), 80) => format!("http://{v4}"),
        (IpAddr::V4(v4), p) => format!("http://{v4}:{p}"),
        (IpAddr::V6(v6), 80) => format!("http://[{v6}]"),
        (IpAddr::V6(v6), p) => format!("http://[{v6}]:{p}"),
    }
}

pub(crate) fn format_http_host_url(host: &str, port: u16) -> String {
    if port == 80 {
        format!("http://{host}")
    } else {
        format!("http://{host}:{port}")
    }
}

/// Detect the local Tailscale HTTP URL when the bind address listens on it.
pub(crate) fn infer_tailscale_url(bind_addr: &str, port: u16) -> Option<String> {
    if port == 0 {
        return None;
    }
    let interfaces: Vec<(String, IpAddr)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(|iface| {
            let ip = iface.ip();
            (iface.name, ip)
        })
        .collect();
    pick_tailscale_ip(&interfaces, bind_addr).map(|ip| format_http_ip_url(ip, port))
}

/// Shared Tailscale URL resolver used by `BrainState`, `init`, and `doctor`.
/// Explicit config wins verbatim (required for `tailscale serve` HTTPS);
/// otherwise auto-detect `100.x` (then `fd7a:…`) when the listener bind allows it.
pub(crate) fn resolve_tailscale_url(
    configured: Option<&str>,
    bind_addr: &str,
    port: u16,
) -> Option<String> {
    if let Some(raw) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(raw.to_owned());
    }
    infer_tailscale_url(bind_addr, port)
}

/// Validate and normalize a Tailscale MagicDNS FQDN (`<host>.<tailnet>.ts.net`).
/// Rejects bare names, non-`.ts.net` hosts, wildcards, and malformed DNS labels.
pub(crate) fn normalize_tailscale_dns_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 253 || !trimmed.ends_with(".ts.net") {
        return None;
    }
    let labels: Vec<&str> = trimmed.split('.').collect();
    if labels.len() < 3 {
        return None;
    }
    for label in labels {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        let bytes = label.as_bytes();
        if bytes.first() == Some(&b'-') || bytes.last() == Some(&b'-') {
            return None;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        {
            return None;
        }
    }
    Some(trimmed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TailscaleCliStatus {
    NotFound,
    Stopped,
    Running { dns_name: Option<String> },
}

pub(crate) fn parse_tailscale_status_json(raw: &str) -> Option<TailscaleCliStatus> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let backend = value.get("BackendState").and_then(|v| v.as_str());
    match backend {
        Some("Running") => {
            let dns_name = value
                .get("Self")
                .and_then(|s| s.get("DNSName"))
                .and_then(|v| v.as_str())
                .and_then(normalize_tailscale_dns_name);
            Some(TailscaleCliStatus::Running { dns_name })
        }
        Some(_) => Some(TailscaleCliStatus::Stopped),
        None => None,
    }
}

fn find_tailscale_cli() -> Option<std::path::PathBuf> {
    if let Ok(path) = which_in_path("tailscale") {
        return Some(path);
    }
    #[cfg(target_os = "macos")]
    {
        let app_cli =
            std::path::PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale");
        if app_cli.is_file() {
            return Some(app_cli);
        }
    }
    None
}

fn which_in_path(name: &str) -> Result<std::path::PathBuf, ()> {
    let path_var = std::env::var_os("PATH").ok_or(())?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return Ok(exe);
            }
        }
    }
    Err(())
}

/// Best-effort bounded probe of the local Tailscale CLI (`tailscale status --json`).
/// Never blocks for more than 2 seconds and returns `NotFound` when unavailable.
pub(crate) async fn probe_tailscale_cli() -> TailscaleCliStatus {
    let Some(cli) = find_tailscale_cli() else {
        return TailscaleCliStatus::NotFound;
    };
    let output = tokio::time::timeout(
        Duration::from_secs(2),
        crate::process::tokio_command(&cli)
            .args(["status", "--json"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await;
    let Ok(Ok(output)) = output else {
        return TailscaleCliStatus::Stopped;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    if let Some(parsed) = parse_tailscale_status_json(&text) {
        return parsed;
    }
    if output.status.success() {
        TailscaleCliStatus::Running { dns_name: None }
    } else {
        TailscaleCliStatus::Stopped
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
    lower.starts_with("vethernet") || (octets[0] == 192 && octets[1] == 168 && octets[2] == 56)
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
            cand(
                "vEthernet (WSL (Hyper-V firewall))",
                "172.24.16.1",
                true,
                false,
            ),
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
        assert!(is_tailscale_ip(
            "100.64.10.1".parse().unwrap(),
            "tailscale0"
        ));
        assert!(!is_tailscale_ip("100.64.10.1".parse().unwrap(), "Ethernet"));
        assert!(!is_tailscale_ip(
            "192.168.1.1".parse().unwrap(),
            "Tailscale"
        ));
        assert!(is_tailscale_ip(
            "fd7a:115c:a1e0::1".parse().unwrap(),
            "Tailscale"
        ));
    }

    #[test]
    fn tailscale_pick_respects_bind_addr_and_prefers_ipv4() {
        let ifaces = vec![
            ("tailscale0".into(), "fd7a:115c:a1e0::42".parse().unwrap()),
            ("tailscale0".into(), "100.64.10.20".parse().unwrap()),
            ("eth0".into(), "192.168.1.50".parse().unwrap()),
        ];
        assert_eq!(
            pick_tailscale_ip(&ifaces, "0.0.0.0:7420"),
            Some("100.64.10.20".parse().unwrap())
        );
        assert_eq!(
            pick_tailscale_ip(&ifaces, "[::]:7420"),
            Some("100.64.10.20".parse().unwrap())
        );
        assert_eq!(
            pick_tailscale_ip(&ifaces, "100.64.10.20:7420"),
            Some("100.64.10.20".parse().unwrap())
        );
        // Bound to LAN or loopback: never falsely advertise Tailscale.
        assert_eq!(pick_tailscale_ip(&ifaces, "192.168.1.50:7420"), None);
        assert_eq!(pick_tailscale_ip(&ifaces, "127.0.0.1:7420"), None);
    }

    #[test]
    fn normalizes_and_validates_tailscale_dns_names() {
        assert_eq!(
            normalize_tailscale_dns_name("Home-Box.Tail9c2a.ts.net."),
            Some("home-box.tail9c2a.ts.net".into())
        );
        // Bare hostnames, two-label names, non-.ts.net domains, wildcards rejected.
        for bad in [
            "",
            "my-mac",
            "ts.net",
            "example.com",
            "*.tail9c2a.ts.net",
            "-bad.tail9c2a.ts.net",
            "bad-.tail9c2a.ts.net",
            "bad host.tail9c2a.ts.net",
        ] {
            assert_eq!(
                normalize_tailscale_dns_name(bad),
                None,
                "should reject {bad}"
            );
        }
    }

    #[test]
    fn parses_tailscale_status_json() {
        let running = r#"{"BackendState":"Running","Self":{"DNSName":"theater.tail1234.ts.net."}}"#;
        assert_eq!(
            parse_tailscale_status_json(running),
            Some(TailscaleCliStatus::Running {
                dns_name: Some("theater.tail1234.ts.net".into()),
            })
        );
        let stopped = r#"{"BackendState":"Stopped","Self":{"DNSName":"theater.tail1234.ts.net."}}"#;
        assert_eq!(
            parse_tailscale_status_json(stopped),
            Some(TailscaleCliStatus::Stopped)
        );
        let no_dns = r#"{"BackendState":"Running","Self":{"DNSName":""}}"#;
        assert_eq!(
            parse_tailscale_status_json(no_dns),
            Some(TailscaleCliStatus::Running { dns_name: None })
        );
    }
}
