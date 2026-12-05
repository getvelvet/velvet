//! Shared DNS-pinned, SSRF-guarded outbound HTTP egress helpers for AGPL host
//! clients (custom Stremio addons and media-server adapters).
//!
//! Keeps one authoritative implementation of IP-scope classification, host
//! checking, same-origin redirect validation, and DNS-pinned `reqwest` client
//! construction so policy never drifts between addons and media adapters.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use url::Url;

use crate::addons::{AddonUrlError, NetworkScope};
use crate::transport::{Lookup, ScopedResolver, SystemLookup};

/// Validate a URL's host literal or hostname against `scope`.
///
/// Must be called before every request and redirect hop because `reqwest` does
/// not invoke the custom DNS resolver for IP literals.
pub fn check_host(url: &Url, scope: NetworkScope) -> Result<(), AddonUrlError> {
    crate::addons::check_host(url, scope)
}

/// Whether a resolved or literal IP address is reachable under `scope`.
///
/// Even under [`NetworkScope::PrivateOptIn`], link-local (`169.254.0.0/16`,
/// `fe80::/10`), cloud metadata (`100.100.100.200`, `fd00:ec2::254`),
/// unspecified, multicast, broadcast, and reserved addresses remain refused.
pub fn scope_allows_ip(scope: NetworkScope, ip: IpAddr) -> bool {
    crate::addons::scope_allows_ip(scope, ip)
}

/// True when a redirect hop stays on the exact same origin (scheme, normalized
/// host, effective port) with no userinfo and within the hop budget.
pub fn same_origin_hop_allowed(original: &Url, next: &Url, previous_hops: usize) -> bool {
    crate::transport::same_origin_hop_allowed(original, next, previous_hops)
}

/// True when `err` or any source in its chain was caused by the scoped DNS
/// resolver refusing all resolved addresses.
pub fn refused_by_policy(err: &(dyn std::error::Error + 'static)) -> bool {
    crate::transport::refused_by_policy(err)
}

/// Swappable DNS lookup seam for testing DNS-rebinding defenses without live DNS.
pub trait DnsLookup: Send + Sync + 'static {
    fn lookup(&self, host: String) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>>;
}

struct LookupBridge(Arc<dyn DnsLookup>);

impl Lookup for LookupBridge {
    fn lookup(&self, host: String) -> BoxFuture<'static, std::io::Result<Vec<SocketAddr>>> {
        self.0.lookup(host)
    }
}

/// Build a hardened `reqwest::ClientBuilder` pinned to `scope`:
/// - Custom DNS resolver filters every answer through [`scope_allows_ip`] at
///   connect time (eliminating DNS-rebinding TOCTOU).
/// - Ambient HTTP proxies are disabled (`.no_proxy()`).
/// - Automatic redirects are disabled (`.redirect(Policy::none())`) so callers
///   validate every hop and never leak custom auth headers like `X-Plex-Token`
///   or `X-Emby-Token` cross-origin.
/// - Referer headers and automatic protocol retries are disabled.
pub fn scoped_client_builder(scope: NetworkScope) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(concat!("Velvet/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(3))
        .dns_resolver(Arc::new(ScopedResolver {
            scope,
            lookup: Arc::new(SystemLookup),
        }))
        .no_proxy()
        .referer(false)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
}

/// Same as [`scoped_client_builder`] with a custom DNS lookup for tests.
pub fn scoped_client_builder_with_lookup(
    scope: NetworkScope,
    lookup: Arc<dyn DnsLookup>,
) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(concat!("Velvet/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(3))
        .dns_resolver(Arc::new(ScopedResolver {
            scope,
            lookup: Arc::new(LookupBridge(lookup)),
        }))
        .no_proxy()
        .referer(false)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
}
