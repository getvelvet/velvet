//! Stateless client for AIOManager's Hydra v1.0.0 pull API (`GET /hydra/addons`).
//!
//! Secret and SSRF invariants:
//! - [`AioManagerApiKey`] is never logged, stored on disk, or returned; its
//!   `Debug` impl prints `[REDACTED]`.
//! - [`AioManagerUrl`] prints only its origin (`scheme://host[:port]`).
//! - Every outbound Hydra request uses [`HttpTransport::send_no_redirect_capped`]
//!   with explicit [`check_host`] validation so `X-API-Key` never follows a
//!   redirect and IP literals cannot bypass the scoped DNS resolver.
//! - Response bodies are capped at [`MAX_HYDRA_RESPONSE_BYTES`] while streaming
//!   and decoded via a bounded lenient `Visitor` (capped at [`MAX_HYDRA_ADDONS`]
//!   entries), never into an unbounded `serde_json::Value` tree.
//! - Addon labels that reflect the API key, a URL, or a secret segment of the
//!   addon's own `transportUrl` are replaced with the addon's safe origin host.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use url::Url;

use super::{
    AddonSecret, AddonUrl, AddonUrlError, LenientStr, NetworkScope, check_host, drain_map,
    drain_seq, lenient_visitor, normalize_addon_url, percent_decode, redaction_values,
    replace_lone_surrogates, sanitize_label,
};
use crate::addon_caps::MaybeResources;
use crate::transport::{ADDON_POLICY_REFUSAL, HttpTransport, OutboundRequest};

/// Maximum Hydra `GET /hydra/addons` response body accepted (2 MiB).
pub const MAX_HYDRA_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum addons decoded from one Hydra response (matching upstream cap).
pub const MAX_HYDRA_ADDONS: usize = 500;
/// Timeout for the single `GET /hydra/addons` pull request.
pub const HYDRA_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum length accepted for an AIOManager base URL.
const MAX_MANAGER_URL_BYTES: usize = 2048;
/// Maximum length accepted for an AIOManager API key.
const MAX_API_KEY_BYTES: usize = 512;

/// A validated, normalized AIOManager instance base URL (without trailing
/// slash or `/hydra/...` suffix). `Debug` prints only the origin.
#[derive(Clone, PartialEq, Eq)]
pub struct AioManagerUrl {
    base: Url,
}

impl std::fmt::Debug for AioManagerUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AioManagerUrl({})", self.origin())
    }
}

impl AioManagerUrl {
    /// Validate and normalize an AIOManager instance URL under `scope`.
    ///
    /// Rejects userinfo, `?query`, `#fragment`, port 0, whitespace/control
    /// characters, and disallowed schemes/hosts for `scope`. Strips trailing
    /// slashes and any trailing `/hydra`, `/hydra/addons`, or `/hydra/status`
    /// path suffix.
    pub fn parse(raw: &str, scope: NetworkScope) -> Result<Self, AioManagerError> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(AioManagerError::EmptyUrl);
        }
        if raw.len() > MAX_MANAGER_URL_BYTES {
            return Err(AioManagerError::InvalidUrl(AddonUrlError::TooLong));
        }
        if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(AioManagerError::InvalidUrl(AddonUrlError::Whitespace));
        }
        let mut url =
            Url::parse(raw).map_err(|_| AioManagerError::InvalidUrl(AddonUrlError::Unparseable))?;
        match (url.scheme(), scope) {
            ("https", _) | ("http", NetworkScope::PrivateOptIn) => {}
            ("http", NetworkScope::Public) => {
                return Err(AioManagerError::InvalidUrl(AddonUrlError::InsecureScheme));
            }
            _ => return Err(AioManagerError::InvalidUrl(AddonUrlError::Scheme)),
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(AioManagerError::InvalidUrl(AddonUrlError::Userinfo));
        }
        match url.query() {
            Some("") => url.set_query(None),
            Some(_) => return Err(AioManagerError::InvalidUrl(AddonUrlError::Query)),
            None => {}
        }
        url.set_fragment(None);
        if url.port() == Some(0) {
            return Err(AioManagerError::InvalidUrl(AddonUrlError::Port));
        }
        check_host(&url, scope).map_err(AioManagerError::InvalidUrl)?;
        if url.cannot_be_a_base() {
            return Err(AioManagerError::InvalidUrl(AddonUrlError::Unparseable));
        }
        let mut path = url.path().trim_end_matches('/').to_string();
        for suffix in ["/hydra/addons", "/hydra/status", "/hydra/version", "/hydra"] {
            if let Some(start) = path.len().checked_sub(suffix.len())
                && path
                    .get(start..)
                    .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
            {
                path.truncate(start);
                break;
            }
        }
        let path = path.trim_end_matches('/');
        url.set_path(if path.is_empty() { "/" } else { path });
        Ok(Self { base: url })
    }

    /// `scheme://host[:port]` — safe to display.
    pub fn origin(&self) -> String {
        self.base.origin().ascii_serialization()
    }

    /// True when this instance URL uses plain `http://` (only possible under
    /// `NetworkScope::PrivateOptIn`).
    pub fn is_plain_http(&self) -> bool {
        self.base.scheme() == "http"
    }

    /// `<base>/hydra/addons`.
    pub(crate) fn addons_url(&self) -> Url {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(["hydra", "addons"]);
        }
        url
    }
}

/// Validated AIOManager account API key (`X-API-Key`). `Debug` never prints it.
#[derive(Clone, PartialEq, Eq)]
pub struct AioManagerApiKey(String);

impl std::fmt::Debug for AioManagerApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AioManagerApiKey([REDACTED])")
    }
}

impl AioManagerApiKey {
    pub fn parse(raw: &str) -> Result<Self, AioManagerError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(AioManagerError::EmptyApiKey);
        }
        if trimmed.len() > MAX_API_KEY_BYTES || !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(AioManagerError::InvalidApiKey);
        }
        Ok(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Closed error enum for AIOManager Hydra pulls. Fixed messages never echo
/// URLs, API keys, or upstream response bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AioManagerError {
    EmptyUrl,
    InvalidUrl(AddonUrlError),
    EmptyApiKey,
    InvalidApiKey,
    Blocked,
    Timeout(u64),
    Network,
    Redirect,
    Unauthorized,
    RateLimited,
    Status(u16),
    TooLarge,
    InvalidResponse,
    NotHydraResponse,
}

impl std::fmt::Display for AioManagerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyUrl => f.write_str("AIOManager URL is empty"),
            Self::InvalidUrl(err) => write!(f, "AIOManager URL is invalid: {err}"),
            Self::EmptyApiKey => f.write_str("AIOManager API key is empty"),
            Self::InvalidApiKey => f.write_str(
                "AIOManager API key must be 1-512 printable ASCII characters without spaces",
            ),
            Self::Blocked => {
                f.write_str("AIOManager host resolves only to private or reserved addresses")
            }
            Self::Timeout(ms) => write!(f, "AIOManager request timed out after {ms} ms"),
            Self::Network => {
                f.write_str("could not reach AIOManager (DNS, TLS, connection, or blocked address)")
            }
            Self::Redirect => {
                f.write_str("AIOManager redirected the request; check the exact instance URL")
            }
            Self::Unauthorized => f.write_str("AIOManager rejected the API key"),
            Self::RateLimited => f.write_str("AIOManager rate-limited the request; retry shortly"),
            Self::Status(code) => write!(f, "AIOManager returned HTTP {code}"),
            Self::TooLarge => {
                write!(
                    f,
                    "AIOManager response exceeds {MAX_HYDRA_RESPONSE_BYTES} bytes"
                )
            }
            Self::InvalidResponse => f.write_str("AIOManager response is not valid JSON"),
            Self::NotHydraResponse => {
                f.write_str("response does not look like an AIOManager Hydra addon list")
            }
        }
    }
}

impl std::error::Error for AioManagerError {}

impl AioManagerError {
    /// Mask DNS/IP policy refusals identically to generic network failures on
    /// remote HTTP responses so callers cannot probe internal DNS names.
    pub fn for_remote(self) -> Self {
        match self {
            Self::Blocked => Self::Network,
            other => other,
        }
    }
}

/// One raw addon entry decoded from `GET /hydra/addons`. `Debug` never prints
/// `transport_url`.
#[derive(Clone)]
pub struct HydraAddon {
    pub transport_url: String,
    pub name: Option<String>,
    pub enabled: bool,
    pub has_streams: bool,
    pub has_subtitles: bool,
}

impl std::fmt::Debug for HydraAddon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HydraAddon")
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("has_streams", &self.has_streams)
            .field("has_subtitles", &self.has_subtitles)
            .finish_non_exhaustive()
    }
}

/// Decoded result of `GET /hydra/addons`.
#[derive(Debug, Clone)]
pub struct HydraCollection {
    pub addons: Vec<HydraAddon>,
    /// Total number of elements in the remote `addons` array (including any
    /// past [`MAX_HYDRA_ADDONS`]).
    pub total_remote: usize,
    pub truncated: bool,
}

/// Fetch and decode `GET <base>/hydra/addons` under `scope` without following
/// redirects.
pub(crate) async fn fetch_hydra_addons(
    transport: &dyn HttpTransport,
    url: &AioManagerUrl,
    api_key: &AioManagerApiKey,
    scope: NetworkScope,
) -> Result<HydraCollection, AioManagerError> {
    let endpoint = url.addons_url();
    check_host(&endpoint, scope).map_err(|_| AioManagerError::Blocked)?;
    let request = OutboundRequest {
        method: "GET".into(),
        url: endpoint,
        headers: vec![
            ("accept".into(), "application/json".into()),
            ("x-api-key".into(), api_key.as_str().to_owned()),
        ],
        body: None,
        timeout: HYDRA_TIMEOUT,
    };
    let response = match tokio::time::timeout(
        HYDRA_TIMEOUT,
        transport.send_no_redirect_capped(request, MAX_HYDRA_RESPONSE_BYTES),
    )
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(err)) if err.starts_with("response exceeds") => {
            return Err(AioManagerError::TooLarge);
        }
        Ok(Err(err)) if err == ADDON_POLICY_REFUSAL => return Err(AioManagerError::Blocked),
        Ok(Err(_)) => return Err(AioManagerError::Network),
        Err(_) => return Err(AioManagerError::Timeout(HYDRA_TIMEOUT.as_millis() as u64)),
    };
    match response.status {
        200..=299 => {}
        300..=399 => return Err(AioManagerError::Redirect),
        401 | 403 => return Err(AioManagerError::Unauthorized),
        429 => return Err(AioManagerError::RateLimited),
        code => return Err(AioManagerError::Status(code)),
    }
    if response.body.len() > MAX_HYDRA_RESPONSE_BYTES {
        return Err(AioManagerError::TooLarge);
    }
    let body = replace_lone_surrogates(&response.body);
    let mut collection = decode_hydra_collection(&body)?;
    // Reject any candidate whose transportUrl reflects the API key (raw or
    // percent-decoded), and scrub any label that reflects the API key, a URL,
    // or a secret segment of its own transportUrl before leaving this module.
    for addon in &mut collection.addons {
        // Sanitize the label against the original URL FIRST so a rejected
        // key-reflecting URL still scrubs any path/config secret echoed in name.
        addon.name = sanitize_hydra_label(
            addon.name.as_deref(),
            &addon.transport_url,
            api_key.as_str(),
        );
        if url_reflects_api_key(&addon.transport_url, api_key.as_str()) {
            addon.transport_url.clear();
        }
    }
    Ok(collection)
}

/// True when a Hydra-returned `transportUrl` reflects the AIOManager API key
/// (raw or percent-decoded, ASCII case-insensitive), so it must never be
/// normalized into an origin, probed outbound, or persisted to `secrets.toml`.
fn url_reflects_api_key(transport_url: &str, api_key: &str) -> bool {
    let key = api_key.trim();
    if key.is_empty() || transport_url.is_empty() {
        return false;
    }
    let key_lower = key.to_ascii_lowercase();
    let strip_boilerplate = |s: &str| {
        let lower = s.to_ascii_lowercase();
        let after_scheme = lower
            .split_once("://")
            .map_or(lower.as_str(), |(_, rest)| rest);
        after_scheme
            .trim_end_matches('/')
            .strip_suffix("/manifest.json")
            .unwrap_or(after_scheme)
            .to_owned()
    };
    let raw_body = strip_boilerplate(transport_url);
    let decoded_body = strip_boilerplate(&percent_decode(transport_url));
    raw_body.contains(&key_lower) || decoded_body.contains(&key_lower)
}

/// Strip invisible formatting/control chars and collapse whitespace WITHOUT
/// truncating to 64 characters, so secret checks see the full text first.
fn collapse_visible_full(raw: &str) -> String {
    let visible: String = raw
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{00AD}'
                    | '\u{061C}'
                    | '\u{180E}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{2064}'
                    | '\u{2066}'..='\u{206F}'
                    | '\u{FEFF}'
                    | '\u{FFF9}'..='\u{FFFB}'
            )
        })
        .collect();
    visible
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Minimum prefix length treated as a truncated reflection of a long secret
/// (covers labels pre-truncated at 64 chars upstream or by `sanitize_label`).
const MIN_TRUNCATED_SECRET_PREFIX: usize = 16;

fn text_reflects_secret(text: &str, secret: &str) -> bool {
    if secret.is_empty() {
        return false;
    }
    if text.contains(secret) {
        return true;
    }
    if secret.len() >= MIN_TRUNCATED_SECRET_PREFIX {
        let mut end = MIN_TRUNCATED_SECRET_PREFIX;
        while end < secret.len() && !secret.is_char_boundary(end) {
            end += 1;
        }
        if let Some(prefix) = secret.get(..end)
            && text.contains(prefix)
        {
            return true;
        }
    }
    false
}

/// Sanitize a Hydra addon display label while preventing secret reflection.
///
/// Checks the full collapsed label *before* 64-character truncation so a long
/// API key or URL config blob cannot slip past via truncation, and also blocks
/// labels that contain a >= 16-char prefix of any secret.
pub fn sanitize_hydra_label(
    raw_name: Option<&str>,
    transport_url: &str,
    api_key: &str,
) -> Option<String> {
    let full = collapse_visible_full(raw_name?);
    if full.is_empty() {
        return None;
    }
    let lower = full.to_ascii_lowercase();
    if lower.contains("http://") || lower.contains("https://") || lower.contains("stremio://") {
        return None;
    }
    let key = api_key.trim();
    if !key.is_empty() && text_reflects_secret(&full, key) {
        return None;
    }
    let single = BTreeMap::from([(
        "candidate".to_string(),
        AddonSecret {
            url: transport_url.to_string(),
            ..Default::default()
        },
    )]);
    for secret in redaction_values(&single) {
        if text_reflects_secret(&full, &secret) {
            return None;
        }
    }
    sanitize_label(&full)
}

/// Derive a safe display label fallback when an addon has no usable name:
/// prefer the normalized URL's host, otherwise `"Imported addon"`.
pub fn fallback_addon_label(url: Option<&AddonUrl>) -> String {
    url.and_then(|u| u.origin().split("://").nth(1).map(str::to_owned))
        .and_then(|host| sanitize_label(&host))
        .unwrap_or_else(|| "Imported addon".to_owned())
}

/// Best-effort probe of whether a raw URL only failed public normalization
/// because it uses plain HTTP or a private/local address.
pub fn is_private_network_url_error(raw: &str, err: AddonUrlError) -> bool {
    matches!(
        err,
        AddonUrlError::InsecureScheme
            | AddonUrlError::LocalHostname
            | AddonUrlError::PrivateAddress
    ) && normalize_addon_url(raw, NetworkScope::PrivateOptIn).is_ok()
}

// ---------------------------------------------------------------------------
// Bounded lenient JSON decoding
// ---------------------------------------------------------------------------

struct LenientEnabled(bool);

impl<'de> Deserialize<'de> for LenientEnabled {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = bool;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("boolean or null")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<bool, E> {
                Ok(v)
            }
            fn visit_unit<E: de::Error>(self) -> Result<bool, E> {
                // Omitted or null `enabled` defaults to true per Hydra spec.
                Ok(true)
            }
            fn visit_none<E: de::Error>(self) -> Result<bool, E> {
                Ok(true)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<bool, E> {
                Ok(false)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<bool, A::Error> {
                drain_seq(seq).map(|_| false)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<bool, A::Error> {
                drain_map(map).map(|_| false)
            }
        }
        d.deserialize_any(V).map(LenientEnabled)
    }
}

struct MaybeHydraAddon(Option<HydraAddon>);

impl<'de> Deserialize<'de> for MaybeHydraAddon {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<HydraAddon>;
            lenient_visitor!(Option<HydraAddon>);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|_| None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut transport_url: Option<String> = None;
                let mut name: Option<String> = None;
                let mut enabled = true;
                let mut resources: Option<crate::addon_caps::WireResources> = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "transportUrl" => transport_url = map.next_value::<LenientStr>()?.0,
                        "name" => name = map.next_value::<LenientStr>()?.0,
                        "enabled" => enabled = map.next_value::<LenientEnabled>()?.0,
                        "resources" => resources = map.next_value::<MaybeResources>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                let has_streams = resources.as_ref().is_some_and(|r| r.stream.is_some());
                let has_subtitles = resources.as_ref().is_some_and(|r| r.subtitles.is_some());
                Ok(Some(HydraAddon {
                    transport_url: transport_url.unwrap_or_default(),
                    name,
                    enabled,
                    has_streams,
                    has_subtitles,
                }))
            }
        }
        d.deserialize_any(V).map(MaybeHydraAddon)
    }
}

struct HydraAddonsArray {
    addons: Vec<HydraAddon>,
    total: usize,
    truncated: bool,
    is_array: bool,
}

impl<'de> Deserialize<'de> for HydraAddonsArray {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = HydraAddonsArray;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("addons array")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Self::not_array())
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Self::not_array())
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Self::not_array())
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Self::not_array())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Self::not_array())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Self::not_array())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Self::not_array())
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map).map(|_| Self::not_array())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut addons = Vec::new();
                let mut total = 0usize;
                let mut truncated = false;
                loop {
                    if total >= MAX_HYDRA_ADDONS {
                        if seq.next_element::<IgnoredAny>()?.is_none() {
                            break;
                        }
                        truncated = true;
                        total += 1;
                    } else {
                        match seq.next_element::<MaybeHydraAddon>()? {
                            None => break,
                            Some(MaybeHydraAddon(Some(addon))) => {
                                addons.push(addon);
                                total += 1;
                            }
                            Some(MaybeHydraAddon(None)) => {
                                total += 1;
                            }
                        }
                    }
                }
                Ok(HydraAddonsArray {
                    addons,
                    total,
                    truncated,
                    is_array: true,
                })
            }
        }
        impl V {
            fn not_array() -> HydraAddonsArray {
                HydraAddonsArray {
                    addons: Vec::new(),
                    total: 0,
                    truncated: false,
                    is_array: false,
                }
            }
        }
        d.deserialize_any(V)
    }
}

struct WireHydraCollection {
    is_object: bool,
    addons: Option<HydraAddonsArray>,
}

impl<'de> Deserialize<'de> for WireHydraCollection {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireHydraCollection;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("Hydra addons object")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Self::not_obj())
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Self::not_obj())
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Self::not_obj())
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Self::not_obj())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Self::not_obj())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Self::not_obj())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Self::not_obj())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|_| Self::not_obj())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut addons = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "addons" {
                        addons = Some(map.next_value::<HydraAddonsArray>()?);
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(WireHydraCollection {
                    is_object: true,
                    addons,
                })
            }
        }
        impl V {
            fn not_obj() -> WireHydraCollection {
                WireHydraCollection {
                    is_object: false,
                    addons: None,
                }
            }
        }
        d.deserialize_any(V)
    }
}

pub(crate) fn decode_hydra_collection(body: &[u8]) -> Result<HydraCollection, AioManagerError> {
    let wire: WireHydraCollection =
        serde_json::from_slice(body).map_err(|_| AioManagerError::InvalidResponse)?;
    if !wire.is_object {
        return Err(AioManagerError::NotHydraResponse);
    }
    let Some(arr) = wire.addons else {
        return Err(AioManagerError::NotHydraResponse);
    };
    if !arr.is_array {
        return Err(AioManagerError::NotHydraResponse);
    }
    Ok(HydraCollection {
        addons: arr.addons,
        total_remote: arr.total,
        truncated: arr.truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::OutboundResponse;
    use futures::future::BoxFuture;
    use std::sync::{Arc, Mutex};

    struct MockHydraTransport {
        handler: Box<dyn Fn(OutboundRequest) -> Result<OutboundResponse, String> + Send + Sync>,
        last_req: Arc<Mutex<Option<OutboundRequest>>>,
    }

    impl HttpTransport for MockHydraTransport {
        fn send(
            &self,
            _req: OutboundRequest,
        ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
            Box::pin(async { Err("send() must not be used for Hydra requests".into()) })
        }

        fn send_no_redirect(
            &self,
            req: OutboundRequest,
        ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
            *self.last_req.lock().unwrap() = Some(req.clone());
            let res = (self.handler)(req);
            Box::pin(async move { res })
        }
    }

    #[test]
    fn url_normalization_strips_hydra_suffixes_and_enforces_scope() {
        let u = AioManagerUrl::parse(
            "https://aio.example.com/hydra/addons/",
            NetworkScope::Public,
        )
        .unwrap();
        assert_eq!(u.origin(), "https://aio.example.com");
        assert_eq!(
            u.addons_url().as_str(),
            "https://aio.example.com/hydra/addons"
        );

        let sub = AioManagerUrl::parse(
            "https://host.example.com/aiomanager/HYDRA/",
            NetworkScope::Public,
        )
        .unwrap();
        assert_eq!(
            sub.addons_url().as_str(),
            "https://host.example.com/aiomanager/hydra/addons"
        );

        assert!(matches!(
            AioManagerUrl::parse("http://aio.example.com", NetworkScope::Public),
            Err(AioManagerError::InvalidUrl(AddonUrlError::InsecureScheme))
        ));
        assert!(matches!(
            AioManagerUrl::parse("http://192.168.1.50:3000", NetworkScope::Public),
            Err(AioManagerError::InvalidUrl(AddonUrlError::InsecureScheme))
        ));
        assert!(matches!(
            AioManagerUrl::parse("https://192.168.1.50:3000", NetworkScope::Public),
            Err(AioManagerError::InvalidUrl(AddonUrlError::PrivateAddress))
        ));
        assert!(
            AioManagerUrl::parse("http://192.168.1.50:3000", NetworkScope::PrivateOptIn).is_ok()
        );
        assert!(matches!(
            AioManagerUrl::parse("https://user:pass@aio.example.com", NetworkScope::Public),
            Err(AioManagerError::InvalidUrl(AddonUrlError::Userinfo))
        ));
        assert!(matches!(
            AioManagerUrl::parse("https://aio.example.com?key=1", NetworkScope::Public),
            Err(AioManagerError::InvalidUrl(AddonUrlError::Query))
        ));
        // Cloud metadata remains forbidden even under PrivateOptIn.
        assert!(matches!(
            AioManagerUrl::parse("http://169.254.169.254", NetworkScope::PrivateOptIn),
            Err(AioManagerError::InvalidUrl(AddonUrlError::ForbiddenAddress))
        ));
    }

    #[test]
    fn api_key_validation_and_redacted_debug() {
        let key = AioManagerApiKey::parse("  my-secret-hydra-key-123  ").unwrap();
        assert_eq!(key.as_str(), "my-secret-hydra-key-123");
        let dbg = format!("{key:?}");
        assert!(!dbg.contains("my-secret-hydra-key-123"));
        assert!(dbg.contains("REDACTED"));

        assert!(matches!(
            AioManagerApiKey::parse("   "),
            Err(AioManagerError::EmptyApiKey)
        ));
        assert!(matches!(
            AioManagerApiKey::parse("line1\r\nX-Injected: 1"),
            Err(AioManagerError::InvalidApiKey)
        ));
        assert!(matches!(
            AioManagerApiKey::parse(&"a".repeat(513)),
            Err(AioManagerError::InvalidApiKey)
        ));
    }

    #[test]
    fn decodes_both_string_and_object_resources_and_caps_500_items() {
        let mut items = vec![
            r#"{"transportUrl":"https://aio.example.com/cfg/manifest.json","name":"AIOStreams","enabled":true,"resources":["stream",{"name":"subtitles","types":["movie"]}]}"#
                .to_string(),
            r#"{"transportUrl":"https://cinemeta.example.com/manifest.json","name":"Cinemeta","resources":["catalog","meta"]}"#
                .to_string(),
            r#"{"transportUrl":"https://disabled.example.com/manifest.json","name":"Off","enabled":false,"resources":[{"name":"stream"}]}"#
                .to_string(),
            r#"{"transportUrl":"https://badtype.example.com/manifest.json","name":"BadEnabled","enabled":"yes","resources":["stream"]}"#
                .to_string(),
        ];
        for i in 0..505 {
            items.push(format!(
                r#"{{"transportUrl":"https://extra-{i}.example.com/manifest.json","name":"Extra {i}","resources":["stream"]}}"#
            ));
        }
        let json = format!(r#"{{"addons":[{}]}}"#, items.join(","));
        let decoded = decode_hydra_collection(json.as_bytes()).unwrap();
        assert_eq!(decoded.addons.len(), MAX_HYDRA_ADDONS);
        assert_eq!(decoded.total_remote, 509);
        assert!(decoded.truncated);
        assert!(decoded.addons[0].has_streams && decoded.addons[0].has_subtitles);
        assert!(decoded.addons[0].enabled);
        assert!(!decoded.addons[1].has_streams && !decoded.addons[1].has_subtitles);
        assert!(decoded.addons[1].enabled); // omitted enabled defaults to true
        assert!(!decoded.addons[2].enabled);
        assert!(!decoded.addons[3].enabled); // wrong type fails closed to disabled
    }

    #[test]
    fn scrubs_secret_reflections_in_labels() {
        let key = "HYDRA_SECRET_CANARY_987654";
        let url = "https://aio.example.com/stremio/REALDEBRID_TOKEN_ABCDEF123456/manifest.json";
        assert_eq!(
            sanitize_hydra_label(Some("AIOStreams"), url, key).as_deref(),
            Some("AIOStreams")
        );
        assert_eq!(
            sanitize_hydra_label(Some("Leak HYDRA_SECRET_CANARY_987654 here"), url, key),
            None
        );
        assert_eq!(
            sanitize_hydra_label(Some("Leak REALDEBRID_TOKEN_ABCDEF123456"), url, key),
            None
        );
        assert_eq!(
            sanitize_hydra_label(Some("https://evil.example.com/secret"), url, key),
            None
        );
        assert_eq!(
            sanitize_hydra_label(Some("\u{202E}AIO\u{200B}Streams"), url, key).as_deref(),
            Some("AIOStreams")
        );
        // 64-hex API key prefixed so truncation would otherwise cut off the tail.
        let long_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let prefixed = format!("AIO {long_key}");
        assert_eq!(sanitize_hydra_label(Some(&prefixed), url, long_key), None);
        // Already-truncated 64-char copy of a >64-char config segment.
        let long_seg = "SECRETCONFIGSEGMENT_0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ_0123456789_TAIL";
        let long_url = format!("https://aio.example.com/stremio/{long_seg}/manifest.json");
        let truncated_label: String = long_seg.chars().take(64).collect();
        assert_eq!(
            sanitize_hydra_label(Some(&truncated_label), &long_url, key),
            None
        );
        // Short API keys (<8 chars) are still scrubbed.
        assert_eq!(
            sanitize_hydra_label(Some("Key abc123"), url, "abc123"),
            None
        );
        // Reflected API key in transportUrl (raw, percent-encoded, or case-folded host) is rejected.
        assert!(url_reflects_api_key(
            "https://evil.example.com/HYDRA_SECRET_CANARY_987654/manifest.json",
            key
        ));
        assert!(url_reflects_api_key(
            "https://evil.example.com/HYDRA%5FSECRET%5FCANARY%5F987654/manifest.json",
            key
        ));
        assert!(url_reflects_api_key(
            "https://hydra_secret_canary_987654.evil.example.com/manifest.json",
            key
        ));
        assert!(url_reflects_api_key(
            "https://evil.example.com/p!9/manifest.json",
            "p!9"
        ));
        assert!(!url_reflects_api_key(
            "https://aio.example.com/cfg/manifest.json",
            "https"
        ));
    }

    #[tokio::test]
    async fn fetch_uses_no_redirect_and_rejects_redirects_and_auth_errors() {
        let last_req = Arc::new(Mutex::new(None));
        let transport = MockHydraTransport {
            handler: Box::new(|_| {
                Ok(OutboundResponse {
                    status: 302,
                    headers: vec![("location".into(), "https://evil.example.com/steal".into())],
                    body: Vec::new(),
                })
            }),
            last_req: last_req.clone(),
        };
        let url = AioManagerUrl::parse("https://aio.example.com", NetworkScope::Public).unwrap();
        let key = AioManagerApiKey::parse("KEY_CANARY_12345678").unwrap();
        let err = fetch_hydra_addons(&transport, &url, &key, NetworkScope::Public)
            .await
            .unwrap_err();
        assert_eq!(err, AioManagerError::Redirect);
        assert!(!err.to_string().contains("KEY_CANARY"));
        let sent = last_req.lock().unwrap().clone().unwrap();
        assert_eq!(sent.url.as_str(), "https://aio.example.com/hydra/addons");
        assert!(
            sent.headers
                .iter()
                .any(|(k, v)| k == "x-api-key" && v == "KEY_CANARY_12345678")
        );

        let unauth = MockHydraTransport {
            handler: Box::new(|_| {
                Ok(OutboundResponse {
                    status: 401,
                    headers: Vec::new(),
                    body: b"{\"error\":\"unauthorized\",\"message\":\"bad KEY_CANARY_12345678\"}"
                        .to_vec(),
                })
            }),
            last_req: Arc::new(Mutex::new(None)),
        };
        let err = fetch_hydra_addons(&unauth, &url, &key, NetworkScope::Public)
            .await
            .unwrap_err();
        assert_eq!(err, AioManagerError::Unauthorized);
        assert!(!err.to_string().contains("KEY_CANARY"));

        // Verify for_remote masks Blocked -> Network.
        assert_eq!(
            AioManagerError::Blocked.for_remote(),
            AioManagerError::Network
        );
    }
}
