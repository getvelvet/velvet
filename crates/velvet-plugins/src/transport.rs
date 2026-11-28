//! Outbound HTTP transport behind the capability-gated host import.
//!
//! Policy (allowlist, credential injection, redaction) is enforced before a
//! request reaches a transport, so tests can swap in a deterministic mock
//! transport without weakening any of the checks.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use url::Url;

/// Maximum response body handed back to a plugin.
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// A fully authorized request (credentials already injected).
#[derive(Debug, Clone)]
pub struct OutboundRequest {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

#[derive(Debug, Clone, Default)]
pub struct OutboundResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Pluggable HTTP transport. Production uses [`ReqwestTransport`]; tests
/// supply a mock through [`crate::PluginHost::load_from_dir_with_transport`].
pub trait HttpTransport: Send + Sync + 'static {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>>;
}

/// Production transport: rustls reqwest client with a DNS resolver that
/// refuses private/loopback/link-local answers (DNS-rebinding SSRF guard) and
/// a redirect policy that only follows same-host https redirects.
#[derive(Clone)]
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    pub fn new() -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("Velvet/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(3))
            .dns_resolver(Arc::new(PublicOnlyResolver))
            // Never leak the (possibly key-bearing) URL in a Referer header.
            .referer(false)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let allowed = attempt
                    .previous()
                    .first()
                    .is_some_and(|first| redirect_hop_allowed(first, attempt.url(), attempt.previous().len()));
                if allowed { attempt.follow() } else { attempt.stop() }
            }))
            .build()?;
        Ok(Self { client })
    }
}

impl HttpTransport for ReqwestTransport {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let client = self.client.clone();
        Box::pin(async move {
            let method = reqwest::Method::from_bytes(req.method.as_bytes()).map_err(|e| e.to_string())?;
            let mut builder = client.request(method, req.url).timeout(req.timeout);
            for (name, value) in &req.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            if let Some(body) = req.body {
                builder = builder.body(body);
            }
            // Strip the URL from reqwest errors: it may carry an injected key.
            let mut resp = builder.send().await.map_err(|e| e.without_url().to_string())?;
            let status = resp.status().as_u16();
            let headers = resp
                .headers()
                .iter()
                .filter_map(|(k, v)| v.to_str().ok().map(|v| (k.as_str().to_string(), v.to_string())))
                .collect();
            let mut body = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? {
                if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                    return Err(format!("response exceeds {MAX_RESPONSE_BYTES} bytes"));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(OutboundResponse { status, headers, body })
        })
    }
}

/// Maximum redirect hops followed for a plugin request.
pub(crate) const MAX_REDIRECT_HOPS: usize = 3;

/// A redirect is followed only within the hop budget and only when the next
/// hop has the *same origin* as the authorized request: scheme, normalized
/// host and effective port all match (so `https://api.x` → `https://api.x:8443`
/// or → `http://api.x` stops), and it carries no userinfo. Because credentials
/// are only ever attached to the original authorized origin, stopping on any
/// mismatch means `Authorization`/key headers never travel cross-origin.
pub(crate) fn redirect_hop_allowed(original: &Url, next: &Url, previous_hops: usize) -> bool {
    if previous_hops > MAX_REDIRECT_HOPS {
        return false;
    }
    if next.scheme() != "https" || !next.username().is_empty() || next.password().is_some() {
        return false;
    }
    let host = |u: &Url| u.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase());
    original.scheme() == next.scheme()
        && host(original).is_some()
        && host(original) == host(next)
        && original.port_or_known_default() == next.port_or_known_default()
}

struct PublicOnlyResolver;

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|a| is_public_ip(a.ip()))
                .collect();
            if addrs.is_empty() {
                return Err(format!("{host} resolved only to non-public addresses").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xC0) == 64) // CGNAT / Tailscale 100.64/10
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19)))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00 // unique local
                || (seg[0] & 0xffc0) == 0xfe80) // link local
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_ranges_rejected() {
        for ip in ["127.0.0.1", "10.1.2.3", "192.168.1.10", "172.16.0.1", "169.254.169.254", "100.100.1.1", "::1", "fe80::1", "fd00::1", "::ffff:127.0.0.1", "0.0.0.0"] {
            assert!(!is_public_ip(ip.parse().unwrap()), "{ip} must be rejected");
        }
        for ip in ["1.1.1.1", "104.16.0.1", "2606:4700::1111"] {
            assert!(is_public_ip(ip.parse().unwrap()), "{ip} should be allowed");
        }
    }

    #[test]
    fn redirects_require_same_scheme_host_and_port() {
        let orig = Url::parse("https://api.real-debrid.com/rest/1.0/torrents/info/1").unwrap();
        let ok = Url::parse("https://API.real-debrid.com./rest/1.0/torrents/info/2").unwrap();
        let ok_port = Url::parse("https://api.real-debrid.com:443/x").unwrap();
        assert!(redirect_hop_allowed(&orig, &ok, 1));
        assert!(redirect_hop_allowed(&orig, &ok_port, 1));
        for bad in [
            "https://api.real-debrid.com:8443/x",
            "http://api.real-debrid.com/x",
            "https://evil.example.com/x",
            "https://user:pw@api.real-debrid.com/x",
            "https://real-debrid.com/x",
        ] {
            assert!(!redirect_hop_allowed(&orig, &Url::parse(bad).unwrap(), 1), "{bad} must stop");
        }
        assert!(!redirect_hop_allowed(&orig, &ok, MAX_REDIRECT_HOPS + 1));
    }
}
