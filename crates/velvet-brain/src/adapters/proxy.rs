//! Authenticated SSRF-guarded HTTP transport, HMAC-SHA256 signed media/art/subtitle
//! capability tickets, and zero-credential Range relay for media-server adapters.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use axum::Router;
use axum::extract::{Path as RoutePath, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ring::hmac;
use sha2::{Digest, Sha256};
use url::Url;
use velvet_plugins::egress::{
    check_host, refused_by_policy, same_origin_hop_allowed, scoped_client_builder,
};
use velvet_plugins::{AdapterSecret, NetworkScope};
use velvet_proto::{AdapterKind, ProviderStatus};

use crate::BrainState;
use crate::local::stream::request_range;
pub use crate::relay::allowlisted_video_mime;
use crate::relay::{
    Relay, RelayKey, RelayPolicy, sandbox_headers, sandbox_status, unsatisfiable,
    validate_content_range,
};
use crate::sparse_probe::ProbeReply;
use crate::watch::proxy::{ByteRange, HEADER_WAIT, RelayCtx};

pub const VIDEO_TICKET_TTL: Duration = Duration::from_secs(6 * 60 * 60);
pub const ART_TICKET_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_REVOKED_TICKETS: usize = 16_384;
const MAX_ADAPTER_URL_BYTES: usize = 4096;
const MAX_REDIRECT_HOPS: usize = 3;
const MAX_API_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_ART_RESPONSE_BYTES: usize = 10 * 1024 * 1024;
const MAX_SUB_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

const TICKET_VERSION: u8 = 1;
const TICKET_PAYLOAD_LEN: usize = 1 + 1 + 2 + 8 + 8 + 16 + 16; // 52 bytes
const TICKET_TOTAL_BYTES: usize = TICKET_PAYLOAD_LEN + 32; // + HMAC-SHA256 = 84 bytes = 168 hex chars

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TicketScope {
    Video = 0,
    Subtitle = 1,
    Artwork = 2,
}

impl TicketScope {
    fn from_byte(b: u8) -> Option<Self> {
        match b {
            0 => Some(Self::Video),
            1 => Some(Self::Subtitle),
            2 => Some(Self::Artwork),
            _ => None,
        }
    }
}

/// Normalized adapter base URL whose `Debug` prints `scheme://host[:port]` only.
#[derive(Clone)]
pub struct AdapterUrl {
    base: Url,
}

impl std::fmt::Debug for AdapterUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("AdapterUrl").field(&self.origin()).finish()
    }
}

impl AdapterUrl {
    /// Normalize and validate an adapter base URL against `scope`.
    /// Rejects userinfo, query strings, fragments, disallowed schemes, and blocked hosts.
    pub fn parse(raw: &str, scope: NetworkScope) -> Result<Self, AdapterError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_ADAPTER_URL_BYTES {
            return Err(AdapterError::InvalidUrl("adapter URL is empty or too long"));
        }
        if trimmed.chars().any(char::is_control) {
            return Err(AdapterError::InvalidUrl(
                "adapter URL contains control characters",
            ));
        }
        let mut url =
            Url::parse(trimmed).map_err(|_| AdapterError::InvalidUrl("malformed adapter URL"))?;
        match (scope, url.scheme()) {
            (NetworkScope::Public, "https") => {}
            (NetworkScope::PrivateOptIn, "http" | "https") => {}
            (NetworkScope::Public, "http") => {
                return Err(AdapterError::InvalidUrl(
                    "public adapter URL must use https; use allow_private_network on the brain host for LAN http servers",
                ));
            }
            _ => {
                return Err(AdapterError::InvalidUrl(
                    "adapter URL must use http or https",
                ));
            }
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(AdapterError::InvalidUrl(
                "adapter URL must not embed username or password",
            ));
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(AdapterError::InvalidUrl(
                "adapter URL must not include a query string or fragment",
            ));
        }
        if let Err(err) = check_host(&url, scope) {
            return Err(match err {
                velvet_plugins::AddonUrlError::LocalHostname
                | velvet_plugins::AddonUrlError::PrivateAddress => AdapterError::Blocked,
                _ => AdapterError::InvalidUrl("adapter host is not allowed"),
            });
        }
        // Normalize trailing slash on path while preserving root prefix.
        let path = url.path().trim_end_matches('/').to_owned();
        url.set_path(&path);
        Ok(Self { base: url })
    }

    /// Display-safe `scheme://host[:port]` origin (never path, query, or creds).
    pub fn origin(&self) -> String {
        self.base.origin().ascii_serialization()
    }

    pub fn scheme(&self) -> &str {
        self.base.scheme()
    }

    /// Raw base URL for internal request building only.
    pub(crate) fn as_url(&self) -> &Url {
        &self.base
    }

    /// Normalized path prefix (empty string or `/prefix` without trailing slash).
    pub(crate) fn root_prefix(&self) -> &str {
        self.base.path().trim_end_matches('/')
    }

    /// True when the URL points to a loopback or private/Tailscale/ULA host.
    pub fn is_lan_host(&self) -> bool {
        match self.base.host() {
            Some(url::Host::Ipv4(ip)) => !velvet_proto::net::is_public_ip(std::net::IpAddr::V4(ip)),
            Some(url::Host::Ipv6(ip)) => !velvet_proto::net::is_public_ip(std::net::IpAddr::V6(ip)),
            Some(url::Host::Domain(d)) => {
                let lower = d.trim_end_matches('.').to_ascii_lowercase();
                velvet_proto::net::is_local_hostname(&lower) || lower.ends_with(".plex.direct")
            }
            None => false,
        }
    }

    /// Build a request URL by appending pre-validated path segments and optional query pairs.
    pub(crate) fn join_segments(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> Result<Url, AdapterError> {
        let mut url = self.base.clone();
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|_| AdapterError::InvalidUrl("cannot build request path"))?;
            segs.pop_if_empty();
            for seg in segments {
                if seg.is_empty()
                    || *seg == "."
                    || *seg == ".."
                    || seg.contains('/')
                    || seg.contains('\\')
                    || seg.chars().any(char::is_control)
                {
                    return Err(AdapterError::InvalidResponse);
                }
                segs.push(seg);
            }
        }
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        Ok(url)
    }
}

/// Closed, sanitized adapter error enum: fixed text only, NEVER echoes credentials,
/// upstream URLs, or upstream response bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterError {
    InvalidUrl(&'static str),
    InvalidConfig(&'static str),
    Blocked,
    Timeout,
    Network,
    Tls,
    Redirected,
    Unauthorized,
    Status(u16),
    TooLarge,
    InvalidResponse,
    NotAServer(AdapterKind),
    ServerMismatch,
    Limit(&'static str),
    Unsupported(&'static str),
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl(msg) | Self::InvalidConfig(msg) => write!(f, "{msg}"),
            Self::Blocked => write!(f, "adapter destination blocked by network policy"),
            Self::Timeout => write!(f, "adapter request timed out"),
            Self::Network => write!(f, "adapter request failed"),
            Self::Tls => write!(f, "adapter TLS handshake failed"),
            Self::Redirected => write!(f, "adapter attempted a disallowed redirect"),
            Self::Unauthorized => write!(f, "adapter rejected credentials"),
            Self::Status(code) => write!(f, "adapter returned HTTP {code}"),
            Self::TooLarge => write!(f, "adapter response exceeded size cap"),
            Self::InvalidResponse => write!(f, "adapter returned an unexpected response"),
            Self::NotAServer(kind) => write!(f, "endpoint is not a {} server", kind.display_name()),
            Self::ServerMismatch => write!(f, "server identity changed unexpectedly"),
            Self::Limit(what) => write!(f, "adapter sync hit safety limit ({what})"),
            Self::Unsupported(what) => write!(f, "unsupported adapter operation: {what}"),
        }
    }
}

impl std::error::Error for AdapterError {}

impl AdapterError {
    /// Says nothing about the library or the credentials, only that the
    /// server could not answer right now.
    pub(crate) fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Timeout | Self::Network | Self::Status(429 | 502..=504)
        )
    }

    /// Collapse DNS/private-network/TLS errors for remote HTTP callers so setup
    /// probes cannot be used as an internal port or DNS oracle.
    pub fn for_remote(self) -> Self {
        match self {
            Self::Blocked | Self::Tls => Self::Network,
            other => other,
        }
    }

    pub fn provider_status(&self) -> ProviderStatus {
        match self {
            Self::Unauthorized
            | Self::InvalidUrl(_)
            | Self::InvalidConfig(_)
            | Self::NotAServer(_)
            | Self::ServerMismatch
            | Self::TooLarge
            | Self::InvalidResponse
            | Self::Limit(_)
            | Self::Unsupported(_)
            | Self::Status(400 | 401 | 403 | 404 | 410) => ProviderStatus::Invalid,
            _ => ProviderStatus::Unreachable,
        }
    }
}

/// An upstream HTTP request built by a protocol adapter and executed by [`AdapterHttp`].
pub struct AdapterRequest {
    pub method: Method,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
    /// When true (WebDAV media relay only), allows a single cross-origin hop to a
    /// Public HTTPS target with all auth and cookie headers stripped.
    pub allow_public_media_redirect: bool,
    /// Optional WebDAV root prefix that same-origin redirects must stay inside.
    pub webdav_root_prefix: Option<String>,
}

pub struct AdapterResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub final_url: Url,
    pub body: Vec<u8>,
}

/// Hardened per-scope HTTP executor for media-server adapters.
#[derive(Clone)]
pub struct AdapterHttp {
    public: reqwest::Client,
    private: reqwest::Client,
}

impl AdapterHttp {
    pub fn new() -> Result<Self> {
        let public = scoped_client_builder(NetworkScope::Public)
            .tcp_nodelay(true)
            .no_gzip()
            .build()?;
        let private = scoped_client_builder(NetworkScope::PrivateOptIn)
            .tcp_nodelay(true)
            .no_gzip()
            .build()?;
        Ok(Self { public, private })
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn new_with_lookup(
        lookup: Arc<dyn velvet_plugins::egress::DnsLookup>,
    ) -> Result<Self> {
        let public = velvet_plugins::egress::scoped_client_builder_with_lookup(
            NetworkScope::Public,
            lookup.clone(),
        )
        .tcp_nodelay(true)
        .no_gzip()
        .build()?;
        let private = velvet_plugins::egress::scoped_client_builder_with_lookup(
            NetworkScope::PrivateOptIn,
            lookup,
        )
        .tcp_nodelay(true)
        .no_gzip()
        .build()?;
        Ok(Self { public, private })
    }

    fn client_for(&self, scope: NetworkScope) -> &reqwest::Client {
        match scope {
            NetworkScope::Public => &self.public,
            NetworkScope::PrivateOptIn => &self.private,
        }
    }

    /// Execute an API/metadata/artwork request with strict manual redirect validation
    /// and streaming body cap.
    pub async fn execute_capped(
        &self,
        scope: NetworkScope,
        req: AdapterRequest,
        max_bytes: usize,
    ) -> Result<AdapterResponse, AdapterError> {
        let cap = max_bytes.min(MAX_ART_RESPONSE_BYTES.max(MAX_API_RESPONSE_BYTES));
        let mut resp = self.send_following_safe_redirects(scope, req).await?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let final_url = resp.url().clone();
        if let Some(len) = resp.content_length()
            && len > cap as u64
        {
            return Err(AdapterError::TooLarge);
        }
        // Content-Length is untrusted but already bounded by `cap` above.
        let declared = resp.content_length().map_or(0, |len| len as usize);
        let mut buf = Vec::with_capacity(declared.min(cap));
        while let Some(chunk) = resp.chunk().await.map_err(map_reqwest_err)? {
            if buf.len().saturating_add(chunk.len()) > cap {
                return Err(AdapterError::TooLarge);
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(AdapterResponse {
            status,
            headers,
            final_url,
            body: buf,
        })
    }

    /// Send a request and follow only validated redirects without ever leaking
    /// custom credentials (`X-Plex-Token`, `X-Emby-Token`, `Authorization`) cross-origin.
    pub(crate) async fn send_following_safe_redirects(
        &self,
        initial_scope: NetworkScope,
        req: AdapterRequest,
    ) -> Result<reqwest::Response, AdapterError> {
        let original_url = req.url.clone();
        let mut current_url = req.url;
        let mut current_scope = initial_scope;
        let mut current_headers = req.headers;
        let mut current_method = req.method;
        let mut current_body = req.body;
        let mut hops = 0usize;

        loop {
            check_host(&current_url, current_scope).map_err(|_| AdapterError::Blocked)?;
            let client = self.client_for(current_scope);
            let mut builder = client
                .request(current_method.clone(), current_url.clone())
                .timeout(req.timeout);
            for (name, value) in &current_headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            if let Some(body) = &current_body {
                builder = builder.body(body.clone());
            }
            let resp = builder.send().await.map_err(map_reqwest_err)?;
            let status = resp.status();
            if !status.is_redirection() {
                return Ok(resp);
            }
            let Some(loc) = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Err(AdapterError::Redirected);
            };
            hops += 1;
            if hops > MAX_REDIRECT_HOPS {
                return Err(AdapterError::Redirected);
            }
            let next_url = current_url
                .join(loc.trim())
                .map_err(|_| AdapterError::Redirected)?;
            if !next_url.username().is_empty() || next_url.password().is_some() {
                return Err(AdapterError::Redirected);
            }

            if same_origin_hop_allowed(&original_url, &next_url, hops) {
                if let Some(prefix) = &req.webdav_root_prefix
                    && !path_within_root(next_url.path(), prefix)
                {
                    return Err(AdapterError::Redirected);
                }
                check_host(&next_url, initial_scope).map_err(|_| AdapterError::Blocked)?;
                current_url = next_url;
                // Preserve method/body on 307/308, and preserve WebDAV PROPFIND across
                // canonicalization 301/302 redirects (e.g. adding trailing slash).
                let is_propfind = current_method.as_str().eq_ignore_ascii_case("PROPFIND");
                if (status.as_u16() == 303
                    || (matches!(status.as_u16(), 301 | 302) && !is_propfind))
                    && current_method != Method::HEAD
                {
                    current_method = Method::GET;
                    current_body = None;
                }
                continue;
            }

            // Cross-origin redirect: ONLY allowed for WebDAV media to a Public HTTPS
            // target, at most once, with ALL auth/cookie headers stripped.
            if req.allow_public_media_redirect
                && hops == 1
                && next_url.scheme() == "https"
                && check_host(&next_url, NetworkScope::Public).is_ok()
            {
                current_scope = NetworkScope::Public;
                current_url = next_url;
                current_headers.retain(|(name, _)| {
                    name.eq_ignore_ascii_case("range") || name.eq_ignore_ascii_case("accept")
                });
                if matches!(status.as_u16(), 301..=303) && current_method != Method::HEAD {
                    current_method = Method::GET;
                    current_body = None;
                }
                continue;
            }

            return Err(AdapterError::Redirected);
        }
    }
}

pub(crate) fn path_within_root(path: &str, root_prefix: &str) -> bool {
    let prefix = root_prefix.trim_end_matches('/');
    if prefix.is_empty() {
        return path.starts_with('/');
    }
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn map_reqwest_err(err: reqwest::Error) -> AdapterError {
    if refused_by_policy(&err) {
        return AdapterError::Blocked;
    }
    if err.is_timeout() {
        return AdapterError::Timeout;
    }
    // Discard URL & detailed transport strings so secrets never escape.
    let clean = err.without_url();
    let msg = clean.to_string().to_ascii_lowercase();
    if msg.contains("tls") || msg.contains("certificate") || msg.contains("handshake") {
        AdapterError::Tls
    } else {
        AdapterError::Network
    }
}

/// HMAC-SHA256 signed capability ticket issuer & verifier for adapter media/sub/art routes.
pub struct AdapterTickets {
    key: hmac::Key,
    started: Instant,
    revoked: Mutex<HashMap<[u8; 16], u64>>,
    #[cfg(test)]
    clock_offset_secs: std::sync::atomic::AtomicU64,
}

#[derive(Debug, Clone, Copy)]
pub struct TicketGrant {
    pub scope: TicketScope,
    pub sub_idx: u16,
    pub generation: u64,
    pub expires_at: u64,
    pub item_rev: [u8; 16],
    pub nonce: [u8; 16],
}

impl AdapterTickets {
    pub fn new() -> Result<Self> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|err| anyhow!("adapter media ticket key: {err}"))?;
        Ok(Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, &key),
            started: Instant::now(),
            revoked: Mutex::new(HashMap::new()),
            #[cfg(test)]
            clock_offset_secs: Default::default(),
        })
    }

    pub fn revision_digest(revision: &str) -> [u8; 16] {
        let digest = Sha256::digest(revision.as_bytes());
        let mut out = [0u8; 16];
        out.copy_from_slice(&digest[..16]);
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub fn mint(
        &self,
        adapter_id: &str,
        uid: &str,
        scope: TicketScope,
        sub_idx: u16,
        generation: u64,
        revision: &str,
        ttl: Duration,
    ) -> String {
        let expires_at = self.now().saturating_add(ttl.as_secs());
        let item_rev = Self::revision_digest(revision);
        let nonce: [u8; 16] = *uuid::Uuid::new_v4().as_bytes();

        let mut payload = [0u8; TICKET_PAYLOAD_LEN];
        payload[0] = TICKET_VERSION;
        payload[1] = scope as u8;
        payload[2..4].copy_from_slice(&sub_idx.to_be_bytes());
        payload[4..12].copy_from_slice(&generation.to_be_bytes());
        payload[12..20].copy_from_slice(&expires_at.to_be_bytes());
        payload[20..36].copy_from_slice(&item_rev);
        payload[36..52].copy_from_slice(&nonce);

        let tag = self.sign(adapter_id, uid, &payload);
        let mut raw = [0u8; TICKET_TOTAL_BYTES];
        raw[..TICKET_PAYLOAD_LEN].copy_from_slice(&payload);
        raw[TICKET_PAYLOAD_LEN..].copy_from_slice(tag.as_ref());
        hex::encode(raw)
    }

    pub fn verify(
        &self,
        adapter_id: &str,
        uid: &str,
        query: Option<&str>,
        expected_scope: TicketScope,
        expected_generation: u64,
    ) -> Option<TicketGrant> {
        let token = query_token(query)?;
        let grant = self.parse_and_verify_mac(adapter_id, uid, token)?;
        if grant.scope != expected_scope
            || grant.generation != expected_generation
            || grant.expires_at <= self.now()
        {
            return None;
        }
        if self
            .revoked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&grant.nonce)
        {
            return None;
        }
        Some(grant)
    }

    pub fn revoke(&self, adapter_id: &str, uid: &str, token: &str) -> bool {
        let Some(grant) = self.parse_and_verify_mac(adapter_id, uid, token) else {
            return false;
        };
        let now = self.now();
        let mut revoked = self.revoked.lock().unwrap_or_else(|e| e.into_inner());
        revoked.retain(|_, exp| *exp > now);
        if revoked.len() >= MAX_REVOKED_TICKETS
            && let Some(oldest) = revoked.iter().min_by_key(|(_, exp)| **exp).map(|(k, _)| *k)
        {
            revoked.remove(&oldest);
        }
        if grant.expires_at > now {
            revoked.insert(grant.nonce, grant.expires_at);
        }
        true
    }

    pub fn is_nonce_revoked(&self, nonce: &[u8; 16]) -> bool {
        self.revoked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(nonce)
    }

    fn parse_and_verify_mac(
        &self,
        adapter_id: &str,
        uid: &str,
        token: &str,
    ) -> Option<TicketGrant> {
        if token.len() != TICKET_TOTAL_BYTES * 2 {
            return None;
        }
        let mut raw = [0u8; TICKET_TOTAL_BYTES];
        hex::decode_to_slice(token, &mut raw).ok()?;
        let (payload, tag) = raw.split_at(TICKET_PAYLOAD_LEN);
        if payload[0] != TICKET_VERSION {
            return None;
        }
        let msg = self.mac_input(adapter_id, uid, payload);
        hmac::verify(&self.key, &msg, tag).ok()?;

        let scope = TicketScope::from_byte(payload[1])?;
        let sub_idx = u16::from_be_bytes(payload[2..4].try_into().ok()?);
        let generation = u64::from_be_bytes(payload[4..12].try_into().ok()?);
        let expires_at = u64::from_be_bytes(payload[12..20].try_into().ok()?);
        let item_rev: [u8; 16] = payload[20..36].try_into().ok()?;
        let nonce: [u8; 16] = payload[36..52].try_into().ok()?;
        Some(TicketGrant {
            scope,
            sub_idx,
            generation,
            expires_at,
            item_rev,
            nonce,
        })
    }

    fn sign(&self, adapter_id: &str, uid: &str, payload: &[u8]) -> hmac::Tag {
        let msg = self.mac_input(adapter_id, uid, payload);
        hmac::sign(&self.key, &msg)
    }

    fn mac_input(&self, adapter_id: &str, uid: &str, payload: &[u8]) -> Vec<u8> {
        let mut msg = Vec::with_capacity(24 + adapter_id.len() + uid.len() + payload.len());
        msg.extend_from_slice(b"velvet/adapter-media/v1\0");
        msg.extend_from_slice(adapter_id.as_bytes());
        msg.push(0);
        msg.extend_from_slice(uid.as_bytes());
        msg.push(0);
        msg.extend_from_slice(payload);
        msg
    }

    fn now(&self) -> u64 {
        let elapsed = self.started.elapsed().as_secs();
        #[cfg(test)]
        let elapsed = elapsed
            + self
                .clock_offset_secs
                .load(std::sync::atomic::Ordering::Relaxed);
        elapsed
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn advance_clock(&self, duration: Duration) {
        self.clock_offset_secs
            .fetch_add(duration.as_secs(), std::sync::atomic::Ordering::Relaxed);
    }
}

fn query_token(query: Option<&str>) -> Option<&str> {
    let mut pairs = query?.split('&');
    let token = pairs.next()?.strip_prefix("t=")?;
    pairs.all(|pair| pair == "companion=auto").then_some(token)
}

/// Server-owned handle to one playable adapter variant, used by both the TV
/// proxy route and Watch Here (`SourceOrigin::Adapter`).
#[derive(Clone)]
pub struct AdapterSource {
    pub adapter_id: String,
    pub kind: AdapterKind,
    pub variant_uid: String,
    pub item_uid: String,
    pub upstream_id: String,
    pub locator_kind: String,
    pub locator_value: String,
    pub filename: String,
    pub container: Option<String>,
    pub size_bytes: u64,
    pub revision: String,
    pub facts_hash: String,
    pub generation: u64,
}

impl std::fmt::Debug for AdapterSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdapterSource")
            .field("adapter_id", &self.adapter_id)
            .field("kind", &self.kind)
            .field("variant_uid", &self.variant_uid)
            .field("size_bytes", &self.size_bytes)
            .finish_non_exhaustive()
    }
}

impl AdapterSource {
    pub fn media_path(&self, tickets: &AdapterTickets) -> String {
        let token = tickets.mint(
            &self.adapter_id,
            &self.variant_uid,
            TicketScope::Video,
            0,
            self.generation,
            &self.revision,
            VIDEO_TICKET_TTL,
        );
        format!("/api/v1/adapters/media/{}?t={token}", self.variant_uid)
    }

    pub fn content_type(&self) -> &'static str {
        allowlisted_video_mime(self.container.as_deref(), &self.filename)
    }
}

/// Capability-authenticated adapter media and subtitle routes.
/// Mounted outside CORS and bearer auth (like `local::stream::media_routes`),
/// inside `require_trusted_host` and `private_route_headers`.
pub(crate) fn media_routes() -> Router<Arc<BrainState>> {
    Router::new()
        .route(
            "/api/v1/adapters/media/{variant_uid}",
            get(serve_media).head(serve_media),
        )
        .route(
            "/api/v1/adapters/subs/{variant_uid}/{idx}",
            get(serve_subtitle),
        )
}

async fn serve_media(
    State(state): State<Arc<BrainState>>,
    RoutePath(variant_uid): RoutePath<String>,
    RawQuery(query): RawQuery,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Some(adapter_id) = super::adapter_id_from_uid(&variant_uid) else {
        return sandbox_status(StatusCode::NOT_FOUND);
    };
    let Some((secret, generation)) = state.adapters.active_runtime(adapter_id) else {
        return sandbox_status(StatusCode::NOT_FOUND);
    };
    let Some(grant) = state.adapters.tickets.verify(
        adapter_id,
        &variant_uid,
        query.as_deref(),
        TicketScope::Video,
        generation,
    ) else {
        return sandbox_status(StatusCode::NOT_FOUND);
    };
    // An existing grant already passed automatic or explicit admission.
    // Continue to check its server generation and exact file revision.
    let source = match state
        .adapters
        .load_selection(&state.db, &variant_uid, true)
        .await
    {
        Ok(Some(src)) => src,
        Ok(None) => return sandbox_status(StatusCode::GONE),
        Err(_) => return sandbox_status(StatusCode::INTERNAL_SERVER_ERROR),
    };
    if AdapterTickets::revision_digest(&source.revision) != grant.item_rev {
        return sandbox_status(StatusCode::CONFLICT);
    }
    let range = match request_range(&headers) {
        Ok(r) => r,
        Err(_) => return unsatisfiable((source.size_bytes > 0).then_some(source.size_bytes)),
    };
    relay_adapter_media(
        state.adapters.clone(),
        &secret,
        &source,
        generation,
        Some(grant.nonce),
        range,
        method == Method::HEAD,
        None,
        |_| {},
    )
    .await
}

/// Relay bytes for an adapter source (used by both `/api/v1/adapters/media/...`
/// and Watch Here `SourceOrigin::Adapter`, including the loopback ffmpeg feeder).
pub(crate) async fn relay_for_service(
    adapters: &Arc<super::AdaptersService>,
    source: &AdapterSource,
    range: ByteRange,
    head: bool,
    ctx: RelayCtx<'_>,
    on_bytes: impl Fn(u64) + Send + Sync + 'static,
) -> Response {
    let Some((secret, generation)) = adapters.active_runtime(&source.adapter_id) else {
        return sandbox_status(StatusCode::GONE);
    };
    if generation != source.generation {
        return sandbox_status(StatusCode::GONE);
    }
    relay_adapter_media(
        adapters.clone(),
        &secret,
        source,
        generation,
        None,
        range,
        head,
        Some(ctx),
        on_bytes,
    )
    .await
}

fn range_header(range: ByteRange) -> Option<String> {
    match range {
        ByteRange::Full => None,
        ByteRange::From(a) => Some(format!("bytes={a}-")),
        ByteRange::Span(a, b) => Some(format!("bytes={a}-{b}")),
        ByteRange::Suffix(n) => Some(format!("bytes=-{n}")),
    }
}

fn total_from_content_range(value: Option<&HeaderValue>) -> Option<u64> {
    value?
        .to_str()
        .ok()?
        .rsplit_once('/')?
        .1
        .trim()
        .parse()
        .ok()
}

#[allow(clippy::too_many_arguments)]
async fn relay_adapter_media(
    adapters: Arc<super::AdaptersService>,
    secret: &AdapterSecret,
    source: &AdapterSource,
    expected_gen: u64,
    ticket_nonce: Option<[u8; 16]>,
    range: ByteRange,
    head: bool,
    ctx: Option<RelayCtx<'_>>,
    on_bytes: impl Fn(u64) + Send + Sync + 'static,
) -> Response {
    let Some(permits) = adapters
        .relay_limits
        .try_acquire(RelayKey::Adapter(source.adapter_id.clone()))
    else {
        return sandbox_status(StatusCode::SERVICE_UNAVAILABLE);
    };
    // The inventory size is a hint. Preserve unpinned framing and demand-driven reads.
    let mut relay = Relay::new(
        permits,
        ctx,
        RelayPolicy {
            pinned_size: None,
            downstream_timeout: None,
        },
    );

    let ask = if head { ByteRange::Span(0, 0) } else { range };
    let Ok(mut req) = super::build_media_request(secret, source, range_header(ask)) else {
        return sandbox_status(StatusCode::BAD_GATEWAY);
    };
    // Streaming relays use RELAY_IDLE/HEADER_WAIT instead of a short total timeout.
    req.timeout = Duration::from_secs(6 * 60 * 60);
    let send = adapters
        .http
        .send_following_safe_redirects(secret.scope(), req);
    let upstream = match relay
        .until_cancelled(tokio::time::timeout(HEADER_WAIT, send))
        .await
    {
        None => return sandbox_status(StatusCode::SERVICE_UNAVAILABLE),
        Some(Ok(Ok(response))) => response,
        Some(Ok(Err(AdapterError::Timeout)) | Err(_)) => {
            return sandbox_status(StatusCode::GATEWAY_TIMEOUT);
        }
        Some(Ok(Err(_))) => return sandbox_status(StatusCode::BAD_GATEWAY),
    };

    let known_size = (source.size_bytes > 0).then_some(source.size_bytes);
    let content_range = upstream.headers().get(header::CONTENT_RANGE);
    let span = match upstream.status() {
        StatusCode::RANGE_NOT_SATISFIABLE => {
            return unsatisfiable(total_from_content_range(content_range).or(known_size));
        }
        StatusCode::PARTIAL_CONTENT => {
            let Some(span) = validate_content_range(content_range, ask) else {
                return sandbox_status(StatusCode::BAD_GATEWAY);
            };
            Some(span)
        }
        // Never send byte zero to a seeking player when the server ignored Range.
        StatusCode::OK if !head && range != ByteRange::Full => return unsatisfiable(known_size),
        StatusCode::OK => None,
        _ => return sandbox_status(StatusCode::BAD_GATEWAY),
    };
    let mime = source.content_type();
    let length = upstream.content_length();
    if head {
        let total = span.map(|s| s.total).or(length).or(known_size);
        return crate::relay::head_response(mime, total);
    }

    let adapter_id = source.adapter_id.clone();
    let live = move || {
        adapters.is_generation_live(&adapter_id, expected_gen)
            && !ticket_nonce
                .as_ref()
                .is_some_and(|n| adapters.tickets.is_nonce_revoked(n))
    };
    let chunks = futures::stream::try_unfold(upstream, |mut response| async move {
        Ok::<_, reqwest::Error>(response.chunk().await?.map(|bytes| (bytes, response)))
    });
    relay.respond(
        crate::relay::MediaHead {
            range,
            mime,
            span,
            length,
        },
        chunks,
        |_, _| {},
        live,
        on_bytes,
    )
}

async fn serve_subtitle(
    State(state): State<Arc<BrainState>>,
    RoutePath((variant_uid, idx_raw)): RoutePath<(String, String)>,
    RawQuery(query): RawQuery,
) -> Response {
    let Some(adapter_id) = super::adapter_id_from_uid(&variant_uid) else {
        return sandbox_status(StatusCode::NOT_FOUND);
    };
    let Ok(idx) = idx_raw.parse::<u16>() else {
        return sandbox_status(StatusCode::NOT_FOUND);
    };
    let Some((secret, generation)) = state.adapters.active_runtime(adapter_id) else {
        return sandbox_status(StatusCode::NOT_FOUND);
    };
    let Some(grant) = state.adapters.tickets.verify(
        adapter_id,
        &variant_uid,
        query.as_deref(),
        TicketScope::Subtitle,
        generation,
    ) else {
        return sandbox_status(StatusCode::NOT_FOUND);
    };
    if grant.sub_idx != idx {
        return sandbox_status(StatusCode::NOT_FOUND);
    }
    let Ok(sidecars) = state.db.adapter_sidecars(&variant_uid).await else {
        return sandbox_status(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let Some(sidecar) = sidecars.into_iter().find(|s| s.idx == i64::from(idx)) else {
        return sandbox_status(StatusCode::NOT_FOUND);
    };
    if AdapterTickets::revision_digest(&sidecar.revision) != grant.item_rev {
        return sandbox_status(StatusCode::CONFLICT);
    }
    let Ok(req) = super::build_subtitle_request(&secret, &sidecar.locator_value) else {
        return sandbox_status(StatusCode::BAD_GATEWAY);
    };
    let Ok(resp) = state
        .adapters
        .http
        .execute_capped(secret.scope(), req, MAX_SUB_RESPONSE_BYTES)
        .await
    else {
        return sandbox_status(StatusCode::BAD_GATEWAY);
    };
    if !(200..300).contains(&resp.status) {
        return sandbox_status(StatusCode::BAD_GATEWAY);
    }
    let mime = crate::subtitles::mime_for_format(&sidecar.format);
    let Ok(normalized) = crate::subtitles::normalize_subtitle_bytes_for_format(&resp.body, mime)
    else {
        return sandbox_status(StatusCode::UNPROCESSABLE_ENTITY);
    };
    let mut headers = HeaderMap::new();
    sandbox_headers(&mut headers);
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    (StatusCode::OK, headers, normalized).into_response()
}

/// Fetch and normalize an adapter sidecar subtitle for Watch Here (in-process,
/// without exposing credentials or routing through external subtitle providers).
pub(crate) async fn fetch_watch_subtitle(
    state: &Arc<BrainState>,
    adapters: &super::AdaptersService,
    source: &AdapterSource,
    subtitle: &velvet_proto::ExternalSubtitle,
) -> Option<Vec<u8>> {
    let path = subtitle.url.split('?').next()?;
    let rest = path.strip_prefix("/api/v1/adapters/subs/")?;
    let (uid, idx_raw) = rest.split_once('/')?;
    if uid != source.variant_uid {
        return None;
    }
    let idx: u16 = idx_raw.parse().ok()?;
    let (secret, generation) = adapters.active_runtime(&source.adapter_id)?;
    if generation != source.generation {
        return None;
    }
    let sidecars = state.db.adapter_sidecars(uid).await.ok()?;
    let sidecar = sidecars.into_iter().find(|s| s.idx == i64::from(idx))?;
    let req = super::build_subtitle_request(&secret, &sidecar.locator_value).ok()?;
    let resp = adapters
        .http
        .execute_capped(secret.scope(), req, MAX_SUB_RESPONSE_BYTES)
        .await
        .ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    let mime = crate::subtitles::mime_for_format(&sidecar.format);
    crate::subtitles::normalize_subtitle_bytes_for_format(&resp.body, mime).ok()
}

/// Fetch a bounded byte window from an adapter media source via `AdapterHttp`.
pub(crate) async fn read_adapter_range(
    adapters: &super::AdaptersService,
    source: &AdapterSource,
    offset: u64,
    len: usize,
) -> Result<(Vec<u8>, Option<u64>)> {
    if len == 0 {
        return Ok((
            Vec::new(),
            (source.size_bytes > 0).then_some(source.size_bytes),
        ));
    }
    let reply = read_adapter_range_reply(adapters, source, offset, len, false).await?;
    Ok((reply.bytes, Some(reply.total)))
}

pub(crate) async fn read_adapter_probe_range(
    adapters: &super::AdaptersService,
    source: &AdapterSource,
    offset: u64,
    len: usize,
) -> Result<ProbeReply> {
    read_adapter_range_reply(adapters, source, offset, len, false).await
}

async fn read_adapter_range_reply(
    adapters: &super::AdaptersService,
    source: &AdapterSource,
    offset: u64,
    len: usize,
    require_partial: bool,
) -> Result<ProbeReply> {
    let (secret, generation) = adapters
        .active_runtime(&source.adapter_id)
        .ok_or_else(|| anyhow::anyhow!("adapter unavailable"))?;
    if generation != source.generation {
        anyhow::bail!("adapter generation changed");
    }
    let end = offset.saturating_add(len.saturating_sub(1) as u64);
    let ask = ByteRange::Span(offset, end);
    let mut req = super::build_media_request(&secret, source, range_header(ask))
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    req.timeout = HEADER_WAIT;
    let resp = adapters
        .http
        .execute_capped(secret.scope(), req, len.min(4 * 1024 * 1024))
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    if resp
        .headers
        .get(header::CONTENT_ENCODING)
        .is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        anyhow::bail!("encoded adapter range");
    }
    let validator = adapter_validator(&resp.headers);
    if resp.status == 206 {
        let Some(span) = validate_content_range(resp.headers.get(header::CONTENT_RANGE), ask)
        else {
            anyhow::bail!("invalid adapter Content-Range");
        };
        let expected = span.len() as usize;
        if resp.body.len() != expected {
            anyhow::bail!("adapter range body length mismatch");
        }
        return Ok(ProbeReply {
            bytes: resp.body,
            total: span.total,
            validator,
        });
    }
    if !require_partial && resp.status == 200 && offset == 0 && resp.body.len() <= len {
        let total = resp.body.len() as u64;
        if let Some(advertised) = resp
            .headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            && advertised != total
        {
            anyhow::bail!("adapter 200 Content-Length mismatch ({advertised} != {total})");
        }
        return Ok(ProbeReply {
            bytes: resp.body,
            total,
            validator,
        });
    }
    anyhow::bail!("adapter range read failed with status {}", resp.status)
}

fn adapter_validator(headers: &HeaderMap) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    let mut present = false;
    for name in [header::ETAG, header::LAST_MODIFIED] {
        if let Some(value) = headers.get(&name) {
            present = true;
            digest.update(name.as_str().as_bytes());
            digest.update((value.as_bytes().len() as u64).to_be_bytes());
            digest.update(value.as_bytes());
        }
    }
    present.then(|| digest.finalize().into())
}

/// `RangeSource` adapter for Watch Here embedded MKV subtitle window extraction.
pub(crate) struct AdapterRangeSource {
    adapters: Arc<super::AdaptersService>,
    source: Arc<AdapterSource>,
}

impl AdapterRangeSource {
    pub(crate) fn new(adapters: Arc<super::AdaptersService>, source: Arc<AdapterSource>) -> Self {
        Self { adapters, source }
    }
}

impl crate::preflight::mkv::subblocks::RangeSource for AdapterRangeSource {
    fn read_range<'a>(
        &'a self,
        offset: u64,
        len: usize,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<u8>>> + Send + 'a>> {
        Box::pin(async move {
            let (bytes, _) = read_adapter_range(&self.adapters, &self.source, offset, len).await?;
            Ok(bytes)
        })
    }
}

#[cfg(test)]
mod relay_tests;
