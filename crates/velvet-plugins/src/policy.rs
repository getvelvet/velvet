//! Capability policy for the `velvet:provider/http` host import:
//! per-plugin host allowlists, SSRF guards, credential-slot injection, and
//! response redaction. Everything here is pure and unit-tested.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use url::{Host, Url};

use crate::SecretConfig;

/// Validate a plugin-supplied URL against the plugin's allowlist.
///
/// Rules: `https` only, default port only, no userinfo, no IP-literal hosts,
/// no local/internal names, and the host must match an allowlist entry
/// (`example.com` exact or `*.example.com` for subdomains).
pub(crate) fn authorize_url(raw: &str, allowed_hosts: &[String]) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|e| format!("invalid url: {e}"))?;
    if url.scheme() != "https" {
        return Err(format!(
            "scheme '{}' denied: only https is permitted",
            url.scheme()
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("userinfo in url denied".into());
    }
    let host = match url.host() {
        Some(Host::Domain(d)) => d.trim_end_matches('.').to_ascii_lowercase(),
        Some(Host::Ipv4(_)) | Some(Host::Ipv6(_)) => {
            return Err("ip-literal host denied: plugins must use allowlisted hostnames".into());
        }
        None => return Err("url has no host".into()),
    };
    if velvet_proto::net::is_local_hostname(&host) {
        return Err(format!("local host '{host}' denied"));
    }
    if let Some(port) = url.port().filter(|p| *p != 443) {
        return Err(format!("non-default port {port} denied"));
    }
    if !allowed_hosts
        .iter()
        .any(|pattern| host_matches(pattern, &host))
    {
        return Err(format!("host '{host}' is not in this plugin's allowlist"));
    }
    Ok(url)
}

/// True when a declared `allowed_hosts` pattern is safe to accept: either an
/// exact hostname with no wildcards/empty labels, or a `*.domain.tld` wildcard
/// whose base has at least two non-empty, wildcard-free labels (so single-label
/// TLD wildcards like `*.com` or `*.org` are always refused).
pub(crate) fn valid_allowed_host_pattern(pattern: &str) -> bool {
    let p = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    if p.is_empty() {
        return false;
    }
    if let Some(base) = p.strip_prefix("*.") {
        let mut labels = base.split('.');
        let valid_label = |l: &str| !l.is_empty() && !l.contains('*');
        matches!((labels.next(), labels.next()), (Some(a), Some(b)) if valid_label(a) && valid_label(b))
            && labels.all(valid_label)
    } else {
        !p.contains('*') && p.split('.').all(|l| !l.is_empty())
    }
}

pub(crate) fn host_matches(pattern: &str, host: &str) -> bool {
    if !valid_allowed_host_pattern(pattern) {
        return false;
    }
    let pattern = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    if let Some(base) = pattern.strip_prefix("*.") {
        host.len() > base.len() + 1
            && host.ends_with(base)
            && host.as_bytes()[host.len() - base.len() - 1] == b'.'
    } else {
        pattern == host
    }
}

/// Where and how a credential is placed on an outbound request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Injection {
    Query { key: &'static str, value: String },
    Header { name: &'static str, value: String },
}

pub struct SlotSpec {
    pub name: &'static str,
    pub label: &'static str,
    pub role: &'static str,
    pub auth_mode: &'static str,
    pub docs_url: &'static str,
    domains: &'static [&'static str],
}

pub(crate) const DEBRID_ROLES: &[&str] = &["debrid"];
pub(crate) const CATALOG_ROLES: &[&str] = &["catalog", "metadata"];

pub const KNOWN_SLOTS: &[SlotSpec] = &[
    SlotSpec {
        name: "tmdb",
        label: "TMDb",
        role: "catalog",
        auth_mode: "api_key",
        docs_url: "https://developer.themoviedb.org/docs/getting-started",
        domains: &["api.themoviedb.org"],
    },
    SlotSpec {
        name: "trakt",
        label: "Trakt",
        role: "catalog",
        auth_mode: "oauth_device",
        docs_url: "https://trakt.tv/oauth/applications",
        domains: &["api.trakt.tv"],
    },
    SlotSpec {
        name: "mdblist",
        label: "MDBList",
        role: "catalog",
        auth_mode: "api_key",
        docs_url: "https://mdblist.com/preferences/",
        domains: &["api.mdblist.com", "mdblist.com"],
    },
    SlotSpec {
        name: "realdebrid",
        label: "Real-Debrid",
        role: "debrid",
        auth_mode: "oauth_device",
        docs_url: "https://real-debrid.com/apitoken",
        domains: &["api.real-debrid.com"],
    },
    SlotSpec {
        name: "premiumize",
        label: "Premiumize",
        role: "debrid",
        auth_mode: "api_key",
        docs_url: "https://www.premiumize.me/account",
        domains: &["www.premiumize.me"],
    },
    SlotSpec {
        name: "torbox",
        label: "TorBox",
        role: "debrid",
        auth_mode: "api_key",
        docs_url: "https://torbox.app/settings",
        domains: &["api.torbox.app"],
    },
    SlotSpec {
        name: "alldebrid",
        label: "AllDebrid",
        role: "debrid",
        auth_mode: "api_key",
        docs_url: "https://alldebrid.com/apikeys/",
        domains: &["api.alldebrid.com"],
    },
];

/// True when `name` is a host-known credential slot.
pub fn is_known_slot(name: &str) -> bool {
    KNOWN_SLOTS.iter().any(|s| s.name == name)
}

pub fn secret_for_slot<'a>(slot: &str, secrets: &'a SecretConfig) -> Option<&'a str> {
    let value = match slot {
        "tmdb" => secrets.tmdb_api_key.as_deref(),
        "trakt" => secrets.trakt_client_id.as_deref(),
        "mdblist" => secrets.mdblist_api_key.as_deref(),
        "premiumize" => secrets.premiumize_api_key.as_deref(),
        "realdebrid" => secrets.realdebrid_api_key.as_deref(),
        other => secrets.extra_slots.get(other).map(String::as_str),
    };
    value.map(str::trim).filter(|v| !v.is_empty())
}

/// TMDb v4 read-access tokens are JWTs; v3 keys are 32 hex chars.
pub fn looks_like_jwt(value: &str) -> bool {
    value.starts_with("eyJ") && value.matches('.').count() == 2
}

/// Which origin a slot's credential may be sent to, and by which plugin: the
/// slot's own domains, over https on the default port, for the plugin with
/// the slot's id and role. Credentialed requests never follow a redirect (see
/// [`crate::HttpTransport::send_no_redirect`]): a guest that wants the next
/// hop has to ask for it, so each hop passes here and the route table again.
fn slot_grant(slot: &str, url: &Url, plugin_id: &str, roles: &[String]) -> Result<(), String> {
    let spec = KNOWN_SLOTS
        .iter()
        .find(|s| s.name == slot)
        .ok_or_else(|| format!("unknown auth slot '{slot}'"))?;
    if slot != plugin_id {
        return Err(format!(
            "auth slot '{slot}' is only granted to the plugin with id '{slot}'"
        ));
    }
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(format!(
            "auth slot '{slot}' is only sent over https on port 443, without userinfo"
        ));
    }
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if !spec.domains.iter().any(|d| *d == host) {
        return Err(format!(
            "auth slot '{slot}' is not permitted for host '{host}'"
        ));
    }
    let allowed_roles = if spec.role == "catalog" {
        CATALOG_ROLES
    } else {
        DEBRID_ROLES
    };
    if !roles.iter().any(|r| allowed_roles.contains(&r.as_str())) {
        return Err(format!(
            "auth slot '{slot}' requires one of roles {allowed_roles:?}; plugin has {roles:?}"
        ));
    }
    Ok(())
}

/// Resolve the credential injections for `slot` on a request to `url` made by
/// a plugin holding `roles`. Denies unknown slots, slots used against any host
/// other than the slot's own domains, and slots outside the plugin's role.
pub(crate) fn credential_injections(
    slot: &str,
    method: &str,
    url: &Url,
    plugin_id: &str,
    roles: &[String],
    secrets: &SecretConfig,
) -> Result<Vec<Injection>, String> {
    slot_grant(slot, url, plugin_id, roles)?;
    credential_route_allowed(slot, method, url.path())?;
    injections_for(slot, secrets)
}

/// The header/query placement of `slot`'s configured secret.
fn injections_for(slot: &str, secrets: &SecretConfig) -> Result<Vec<Injection>, String> {
    let secret = secret_for_slot(slot, secrets)
        .ok_or_else(|| format!("credential for auth slot '{slot}' is not configured"))?
        .to_string();
    Ok(match slot {
        "tmdb" if looks_like_jwt(&secret) => vec![Injection::Header {
            name: "authorization",
            value: format!("Bearer {secret}"),
        }],
        "tmdb" => vec![Injection::Query {
            key: "api_key",
            value: secret,
        }],
        "trakt" => {
            let mut headers = vec![
                Injection::Header {
                    name: "trakt-api-key",
                    value: secret,
                },
                Injection::Header {
                    name: "trakt-api-version",
                    value: "2".into(),
                },
            ];
            // Trakt still requires the application ID when using an OAuth token.
            if let Some(token) = secret_for_slot("trakt_access_token", secrets) {
                headers.push(Injection::Header {
                    name: "authorization",
                    value: format!("Bearer {token}"),
                });
            }
            headers
        }
        "premiumize" if secret.len() >= 32 => vec![Injection::Header {
            name: "authorization",
            value: format!("Bearer {secret}"),
        }],
        "mdblist" | "premiumize" | "alldebrid" => vec![Injection::Query {
            key: "apikey",
            value: secret,
        }],
        _ => vec![Injection::Header {
            name: "authorization",
            value: format!("Bearer {secret}"),
        }],
    })
}

/// Per-provider method + path-prefix allowlist for *credentialed* requests,
/// so a compromised plugin holding a slot cannot reach account-management or
/// deletion endpoints beyond what the stock plugin needs. A prefix ending in
/// `/` matches any sub-path; otherwise the path must equal the prefix or
/// continue with `/`.
type MethodRoutes = (&'static str, &'static [&'static str]);

const CREDENTIAL_ROUTES: &[(&str, &[MethodRoutes])] = &[
    ("tmdb", &[("GET", &["/3/"])]),
    ("trakt", &[("GET", &["/"]), ("POST", &["/"])]),
    ("mdblist", &[("GET", &["/"])]),
    (
        "premiumize",
        &[
            (
                "GET",
                &[
                    "/api/cache/check",
                    "/api/transfer/directdl",
                    "/api/item/details",
                ],
            ),
            (
                "POST",
                &[
                    "/api/cache/check",
                    "/api/transfer/directdl",
                    "/api/item/details",
                ],
            ),
        ],
    ),
    (
        "realdebrid",
        &[
            (
                "GET",
                &[
                    "/rest/1.0/torrents/",
                    "/rest/1.0/unrestrict/link",
                    "/rest/1.0/user",
                ],
            ),
            (
                "POST",
                &[
                    "/rest/1.0/torrents/",
                    "/rest/1.0/unrestrict/link",
                    "/rest/1.0/user",
                ],
            ),
            // The stock plugin cleans up the torrent it just added on failure.
            ("DELETE", &["/rest/1.0/torrents/delete/"]),
        ],
    ),
    ("alldebrid", &[("GET", &["/v4/"]), ("POST", &["/v4/"])]),
];

pub(crate) fn credential_route_allowed(slot: &str, method: &str, path: &str) -> Result<(), String> {
    let lower = path.to_ascii_lowercase();
    if lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || path.contains('\\')
    {
        return Err(format!(
            "auth slot '{slot}' denied: encoded path separators are not permitted"
        ));
    }
    let routes = CREDENTIAL_ROUTES
        .iter()
        .find(|(name, _)| *name == slot)
        .map(|(_, routes)| *routes)
        .ok_or_else(|| format!("auth slot '{slot}' has no permitted routes"))?;
    let method = method.to_ascii_uppercase();
    let allowed = routes.iter().any(|(m, prefixes)| {
        *m == method
            && prefixes.iter().any(|prefix| {
                if prefix.ends_with('/') {
                    path.starts_with(prefix)
                } else {
                    path == *prefix
                        || path
                            .strip_prefix(prefix)
                            .is_some_and(|rest| rest.starts_with('/'))
                }
            })
    });
    if allowed {
        Ok(())
    } else {
        Err(format!(
            "auth slot '{slot}' does not permit {method} {path}"
        ))
    }
}

/// Apply injections to the outbound URL/headers, replacing any same-named
/// values the plugin tried to supply itself.
pub(crate) fn apply_injections(
    url: &mut Url,
    headers: &mut Vec<(String, String)>,
    injections: Vec<Injection>,
) {
    for inj in injections {
        match inj {
            Injection::Query { key, value } => {
                let kept: Vec<(String, String)> = url
                    .query_pairs()
                    .filter(|(k, _)| k != key)
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                url.query_pairs_mut()
                    .clear()
                    .extend_pairs(kept)
                    .append_pair(key, &value);
            }
            Injection::Header { name, value } => {
                headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
                headers.push((name.to_string(), value));
            }
        }
    }
}

/// Headers a plugin may never set itself.
pub(crate) fn header_allowed(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    !matches!(
        n.as_str(),
        "host"
            | "connection"
            | "content-length"
            | "transfer-encoding"
            | "te"
            | "upgrade"
            | "proxy-authorization"
            | "proxy-connection"
            | "keep-alive"
            | "cookie"
    ) && !n.is_empty()
}

/// Distinct configured secret strings (length >= 4) across API keys, extra
/// slots, custom Stremio addons, and media-server adapters, sorted longest first.
fn raw_secret_strings(secrets: &SecretConfig) -> Vec<String> {
    let addon_values = crate::addons::redaction_values(&secrets.addons);
    let adapter_values = crate::adapter_secrets::redaction_values(&secrets.adapters);
    let mut values: Vec<String> = [
        secrets.tmdb_api_key.as_deref(),
        secrets.trakt_client_id.as_deref(),
        secrets.mdblist_api_key.as_deref(),
        secrets.premiumize_api_key.as_deref(),
        secrets.realdebrid_api_key.as_deref(),
    ]
    .into_iter()
    .flatten()
    .chain(secrets.extra_slots.values().map(String::as_str))
    .chain(addon_values.iter().map(String::as_str))
    .chain(adapter_values.iter().map(String::as_str))
    .map(str::trim)
    .filter(|v| v.len() >= 4)
    .map(str::to_owned)
    .collect();
    values.sort();
    values.dedup();
    // Longest first so a secret containing another is fully replaced.
    values.sort_by_key(|v| Reverse(v.len()));
    values
}

/// Every configured secret (plus its percent-encoded form) that must never be
/// reflected back into plugin memory, including custom addon and adapter secrets.
pub(crate) fn redaction_needles(secrets: &SecretConfig) -> Vec<Vec<u8>> {
    let mut needles = Vec::new();
    for v in raw_secret_strings(secrets) {
        let encoded: String = url::form_urlencoded::byte_serialize(v.as_bytes()).collect();
        if encoded != v {
            needles.push(encoded.into_bytes());
        }
        needles.push(v.into_bytes());
    }
    // Longest first so a secret containing another is fully replaced.
    needles.sort_by_key(|n| Reverse(n.len()));
    needles
}

pub(crate) const REDACTED: &[u8] = b"[redacted]";

/// One credential snapshot: its [`redaction_needles`] and [`secret_values`].
pub(crate) type SecretSpellings<'a> = (&'a [Vec<u8>], &'a [Vec<u8>]);

/// How one configured secret can be spelled in a response.
#[derive(Clone, Copy)]
enum Spelling<'a> {
    /// These exact bytes ([`redaction_needles`]).
    Literal(&'a [u8]),
    /// The secret with any of its characters percent- or JSON-escaped
    /// ([`secret_values`]).
    Escaped(&'a [u8]),
}

impl Spelling<'_> {
    /// The first occurrence starting at or after `from`, as `(start, end)`.
    fn next(self, data: &[u8], mut from: usize) -> Option<(usize, usize)> {
        match self {
            Self::Literal(needle) => {
                let start = from + memchr::memmem::find(&data[from..], needle)?;
                Some((start, start + needle.len()))
            }
            Self::Escaped(secret) => loop {
                let start = from + memchr::memchr3(secret[0], b'%', b'\\', &data[from..])?;
                if let Some(end) = match_encoded(data, start, secret) {
                    return Some((start, end));
                }
                from = start + 1;
            },
        }
    }
}

/// `data` with every spelling of a secret replaced by [`REDACTED`], or `None`
/// when there is none.
///
/// All spellings are looked up in the original bytes, and occurrences that
/// overlap (of different secrets, or of one with itself) become a single
/// replacement. Replacing one secret at a time would cut into the next one
/// and leave the rest of it behind.
///
/// `sets` holds the `(needles, values)` of each credential snapshot to scrub.
/// They need one pass for the same reason.
fn redact(data: &[u8], sets: &[SecretSpellings]) -> Option<Vec<u8>> {
    // Without an escape character only the literal spellings can occur.
    let has_escape = memchr::memchr2(b'%', b'\\', data).is_some();
    // The next occurrence of each spelling that occurs, first start on top:
    // scratch space grows with the number of secrets, not of matches.
    let mut spellings = Vec::new();
    let mut upcoming = BinaryHeap::new();
    let literal = sets
        .iter()
        .flat_map(|(needles, _)| *needles)
        .filter(|n| !n.is_empty())
        .map(|n| Spelling::Literal(n));
    let escaped = sets
        .iter()
        .filter(|_| has_escape)
        .flat_map(|(_, values)| *values)
        .filter(|v| !v.is_empty())
        .map(|v| Spelling::Escaped(v));
    for spelling in literal.chain(escaped) {
        if let Some((start, end)) = spelling.next(data, 0) {
            upcoming.push(Reverse((start, end, spellings.len())));
            spellings.push(spelling);
        }
    }
    if upcoming.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    let mut copied = 0;
    while let Some(&Reverse((start, first_end, _))) = upcoming.peek() {
        out.extend_from_slice(&data[copied..start]);
        out.extend_from_slice(REDACTED);
        copied = first_end;
        while let Some(&Reverse((at, end, i))) = upcoming.peek()
            && at < copied
        {
            upcoming.pop();
            copied = copied.max(end);
            if let Some((next, end)) = spellings[i].next(data, at + 1) {
                upcoming.push(Reverse((next, end, i)));
            }
        }
    }
    out.extend_from_slice(&data[copied..]);
    Some(out)
}

/// Scrub `data` of the literal spellings in `needles` ([`redaction_needles`])
/// and the escaped spellings of `values` ([`secret_values`]). Zero-copy when
/// nothing matches: the input buffer is handed back untouched, so the common
/// case (no secret echoed) costs one SIMD substring scan per needle and no
/// allocation.
pub(crate) fn redact_owned(data: Vec<u8>, needles: &[Vec<u8>], values: &[Vec<u8>]) -> Vec<u8> {
    redact(&data, &[(needles, values)]).unwrap_or(data)
}

/// [`redact_owned`] for strings: returns the input `String` itself (no copy)
/// when nothing matched.
pub(crate) fn redact_string(s: String, needles: &[Vec<u8>], values: &[Vec<u8>]) -> String {
    redact_string_sets(s, &[(needles, values)])
}

/// [`redact_string`] for the secrets of several credential snapshots at once.
pub(crate) fn redact_string_sets(s: String, sets: &[SecretSpellings]) -> String {
    match redact(s.as_bytes(), sets).map(String::from_utf8) {
        None => s,
        Some(Ok(redacted)) => redacted,
        Some(Err(e)) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }
}

// ---------------------------------------------------------------------------
// velvet:provider@0.2.0 policy
//
// v1 keeps every rule above unchanged. v2 adds: a positive request-header
// allowlist, validated conditional validators, a slot grant bound to the
// plugin id, exact route patterns (an exact path never opens its subtree),
// and a read-only route table for calls that must never mutate an account.
// ---------------------------------------------------------------------------

/// Request headers a v2 guest may set. Everything else (including
/// `authorization`, method overrides and `if-*`) is dropped; conditional
/// validators travel only through the typed `conditional` field.
const V2_HEADERS: &[&str] = &["accept", "accept-language", "content-type"];
/// Headers kept per v2 request, and the longest value kept.
pub(crate) const V2_MAX_HEADERS: usize = 16;
const V2_MAX_HEADER_VALUE: usize = 1024;
/// Longest entity-tag list accepted in either direction.
const MAX_ETAG_BYTES: usize = 256;
/// A v2 credential must be at least this long: response redaction (and so
/// the guarantee that an echoed secret never reaches the guest) only covers
/// secrets of 4 bytes or more, and real keys are far longer.
const V2_MIN_SECRET_BYTES: usize = 8;

/// Keep only allowlisted, well-formed v2 request headers.
pub(crate) fn v2_headers(raw: Vec<(String, String)>) -> Vec<(String, String)> {
    raw.into_iter()
        .filter(|(name, value)| {
            let name = name.to_ascii_lowercase();
            V2_HEADERS.contains(&name.as_str()) && visible_ascii(value, V2_MAX_HEADER_VALUE, true)
        })
        .map(|(name, value)| (name.to_ascii_lowercase(), value))
        .take(V2_MAX_HEADERS)
        .collect()
}

/// `1..=max` bytes of visible ASCII (and spaces when `spaces`).
fn visible_ascii(value: &str, max: usize, spaces: bool) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|b| b.is_ascii_graphic() || (spaces && b == b' '))
}

/// An `If-None-Match` / `ETag` value: `*`, or a comma list of strong
/// (`"…"`) or weak (`W/"…"`) entity tags whose bodies are `etagc` bytes.
pub(crate) fn valid_entity_tags(value: &str) -> bool {
    if value.is_empty() || value.len() > MAX_ETAG_BYTES {
        return false;
    }
    if value == "*" {
        return true;
    }
    value.split(',').all(|part| {
        let tag = part.trim_matches(' ');
        let tag = tag.strip_prefix("W/").unwrap_or(tag);
        tag.len() >= 2
            && tag.starts_with('"')
            && tag.ends_with('"')
            && tag[1..tag.len() - 1]
                .bytes()
                .all(|b| b == 0x21 || (0x23..=0x7e).contains(&b))
    })
}

/// An IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`), the only HTTP date
/// form a v2 conditional may carry.
pub(crate) fn valid_http_date(value: &str) -> bool {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let b = value.as_bytes();
    if b.len() != 29 || !value.is_ascii() {
        return false;
    }
    let digits = |range: std::ops::Range<usize>| b[range].iter().all(u8::is_ascii_digit);
    let num = |range: std::ops::Range<usize>| value[range].parse::<u32>().unwrap_or(u32::MAX);
    DAYS.contains(&&value[0..3])
        && &value[3..5] == ", "
        && digits(5..7)
        && (1..=31).contains(&num(5..7))
        && b[7] == b' '
        && MONTHS.contains(&&value[8..11])
        && b[11] == b' '
        && digits(12..16)
        && b[16] == b' '
        && digits(17..19)
        && num(17..19) < 24
        && b[19] == b':'
        && digits(20..22)
        && num(20..22) < 60
        && b[22] == b':'
        && digits(23..25)
        && num(23..25) < 61
        && &value[25..] == " GMT"
}

/// How a v2 route matches a request path.
#[derive(Debug, Clone, Copy)]
pub(crate) enum RouteMatch {
    /// The path equals this string, and nothing below it matches.
    Exact(&'static str),
    /// The path starts with this string, which ends with `/`.
    Prefix(&'static str),
    /// The path's segments match these patterns exactly.
    Pattern(&'static [Seg]),
}

/// One path segment pattern.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Seg {
    Lit(&'static str),
    /// A provider id: `[A-Za-z0-9]{1,64}`.
    Id,
    /// One to 100 trailing info-hash segments (40 hex or 32 base32).
    Hashes,
}

/// Which query parameters a route accepts.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Query {
    Any,
    /// No query string at all.
    None,
    /// Only these keys, each value checked.
    Keys(&'static [(&'static str, QueryValue)]),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum QueryValue {
    /// Decimal `1..=max`.
    Count(u32),
    /// An info hash (40 hex or 32 base32), at most `max` repeats of the key.
    Hash {
        max: usize,
    },
    HashList,
    Decimal(u64),
    Bool,
    Literal(&'static str),
    Ip,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Route {
    methods: &'static [&'static str],
    path: RouteMatch,
    query: Query,
}

const fn route(methods: &'static [&'static str], path: RouteMatch) -> Route {
    Route {
        methods,
        path,
        query: Query::Any,
    }
}

const GET: &[&str] = &["GET", "HEAD"];
const GET_POST: &[&str] = &["GET", "HEAD", "POST"];
const POST: &[&str] = &["POST"];

pub(crate) const TORBOX_LINK: &str = "/v1/api/torrents/requestdl";
pub(crate) const TORBOX_CREATE: &str = "/v1/api/torrents/createtorrent";
pub(crate) const TORBOX_CONTROL: &str = "/v1/api/torrents/controltorrent";
const TORBOX_CHECK: Route = Route {
    methods: &["GET"],
    path: RouteMatch::Exact("/v1/api/torrents/checkcached"),
    query: Query::Keys(&[
        ("hash", QueryValue::HashList),
        ("format", QueryValue::Literal("object")),
        ("list_files", QueryValue::Bool),
    ]),
};
const TORBOX_LIST: Route = Route {
    methods: &["GET"],
    path: RouteMatch::Exact("/v1/api/torrents/mylist"),
    query: Query::Keys(&[
        ("id", QueryValue::Decimal(u64::MAX)),
        ("bypass_cache", QueryValue::Bool),
        ("offset", QueryValue::Decimal(1_000_000)),
        ("limit", QueryValue::Count(1000)),
    ]),
};
const TORBOX_USER: Route = Route {
    methods: &["GET"],
    path: RouteMatch::Exact("/v1/api/user/me"),
    query: Query::None,
};

/// v2 credentialed routes for standard and mutating calls.
const V2_CREDENTIAL_ROUTES: &[(&str, &[Route])] = &[
    ("tmdb", &[route(GET, RouteMatch::Prefix("/3/"))]),
    ("trakt", &[route(GET_POST, RouteMatch::Prefix("/"))]),
    ("mdblist", &[route(GET, RouteMatch::Prefix("/"))]),
    (
        "premiumize",
        &[
            route(GET_POST, RouteMatch::Exact("/api/cache/check")),
            route(GET_POST, RouteMatch::Exact("/api/transfer/directdl")),
            route(GET_POST, RouteMatch::Exact("/api/item/details")),
        ],
    ),
    (
        "realdebrid",
        &[
            route(GET, RouteMatch::Exact("/rest/1.0/torrents")),
            route(GET_POST, RouteMatch::Prefix("/rest/1.0/torrents/")),
            route(POST, RouteMatch::Exact("/rest/1.0/unrestrict/link")),
            route(GET, RouteMatch::Exact("/rest/1.0/user")),
            // The stock plugin cleans up the torrent it just added on failure.
            route(
                &["DELETE"],
                RouteMatch::Pattern(&[
                    Seg::Lit("rest"),
                    Seg::Lit("1.0"),
                    Seg::Lit("torrents"),
                    Seg::Lit("delete"),
                    Seg::Id,
                ]),
            ),
        ],
    ),
    (
        "torbox",
        &[
            TORBOX_CHECK,
            TORBOX_LIST,
            TORBOX_USER,
            Route {
                methods: POST,
                path: RouteMatch::Exact(TORBOX_CREATE),
                query: Query::None,
            },
            Route {
                methods: POST,
                path: RouteMatch::Exact(TORBOX_CONTROL),
                query: Query::None,
            },
            Route {
                methods: &["GET"],
                path: RouteMatch::Exact(TORBOX_LINK),
                query: Query::Keys(&[
                    ("torrent_id", QueryValue::Decimal(u64::MAX)),
                    ("file_id", QueryValue::Decimal(u64::MAX)),
                    ("zip_link", QueryValue::Literal("false")),
                    ("redirect", QueryValue::Literal("false")),
                    ("user_ip", QueryValue::Ip),
                ]),
            },
        ],
    ),
    ("alldebrid", &[route(GET_POST, RouteMatch::Prefix("/v4/"))]),
];

/// The only credentialed routes a read-only call (`check-cache`, `inspect`,
/// `account-hashes`) may reach: provider reads that never add, select,
/// unrestrict or delete anything.
const READ_ONLY_ROUTES: &[(&str, &[Route])] = &[
    (
        "realdebrid",
        &[
            Route {
                methods: GET,
                path: RouteMatch::Exact("/rest/1.0/torrents"),
                query: Query::Keys(&[
                    ("page", QueryValue::Count(1000)),
                    ("limit", QueryValue::Count(5000)),
                ]),
            },
            Route {
                methods: GET,
                path: RouteMatch::Pattern(&[
                    Seg::Lit("rest"),
                    Seg::Lit("1.0"),
                    Seg::Lit("torrents"),
                    Seg::Lit("info"),
                    Seg::Id,
                ]),
                query: Query::None,
            },
            Route {
                methods: GET,
                path: RouteMatch::Pattern(&[
                    Seg::Lit("rest"),
                    Seg::Lit("1.0"),
                    Seg::Lit("torrents"),
                    Seg::Lit("instantAvailability"),
                    Seg::Hashes,
                ]),
                query: Query::None,
            },
            Route {
                methods: GET,
                path: RouteMatch::Exact("/rest/1.0/user"),
                query: Query::None,
            },
        ],
    ),
    (
        "premiumize",
        // Premiumize documents POST for this endpoint; the stock plugins
        // have always used its GET form, which read-only calls keep to.
        &[Route {
            methods: GET,
            path: RouteMatch::Exact("/api/cache/check"),
            query: Query::Keys(&[("items[]", QueryValue::Hash { max: 100 })]),
        }],
    ),
    ("torbox", &[TORBOX_CHECK, TORBOX_LIST, TORBOX_USER]),
    (
        "alldebrid",
        &[
            route(GET, RouteMatch::Exact("/v4/magnet/status")),
            route(GET, RouteMatch::Exact("/v4/user")),
        ],
    ),
];

pub(crate) fn existing_playback_route(slot: Option<&str>, method: &str, url: &Url) -> bool {
    match slot {
        Some("premiumize") => method == "POST" && url.path() == "/api/transfer/directdl",
        Some("realdebrid") => {
            (method == "POST" && url.path() == "/rest/1.0/unrestrict/link")
                || v2_route_allowed(READ_ONLY_ROUTES, "realdebrid", method, url).is_ok()
        }
        Some("torbox") => {
            (method == "GET" && url.path() == TORBOX_LINK)
                || v2_route_allowed(READ_ONLY_ROUTES, "torbox", method, url).is_ok()
        }
        _ => false,
    }
}

/// An account record a mutating call can create, and the route that
/// deletes one. After an upstream rate limit, the only request a call may
/// still send is the delete of a record that same call created (its cleanup).
pub(crate) struct CreatedRecord {
    pub(crate) slot: &'static str,
    /// A successful `POST` here answers JSON whose `id_field` names the record.
    pub(crate) create_path: &'static str,
    pub(crate) id_field: &'static str,
    pub(crate) delete: DeleteRecord,
}

pub(crate) enum DeleteRecord {
    PathPrefix(&'static str),
    TorBoxControl,
}

pub(crate) const CREATED_RECORDS: &[CreatedRecord] = &[
    CreatedRecord {
        slot: "realdebrid",
        create_path: "/rest/1.0/torrents/addMagnet",
        id_field: "id",
        delete: DeleteRecord::PathPrefix("/rest/1.0/torrents/delete/"),
    },
    CreatedRecord {
        slot: "torbox",
        create_path: TORBOX_CREATE,
        id_field: "/data/torrent_id",
        delete: DeleteRecord::TorBoxControl,
    },
];

pub(crate) fn torbox_create_is_cache_only(
    headers: &[(String, String)],
    body: Option<&[u8]>,
) -> bool {
    const BOUNDARY: &str = "velvet-torbox-cache-only";
    const PREFIX: &str = "--velvet-torbox-cache-only\r\nContent-Disposition: form-data; name=\"magnet\"\r\n\r\nmagnet:?xt=urn:btih:";
    const SUFFIX: &str = "\r\n--velvet-torbox-cache-only\r\nContent-Disposition: form-data; name=\"add_only_if_cached\"\r\n\r\ntrue\r\n--velvet-torbox-cache-only--\r\n";
    let expected = format!("multipart/form-data; boundary={BOUNDARY}");
    let mut types = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    types.next().is_some_and(|(_, value)| *value == expected)
        && types.next().is_none()
        && body
            .and_then(|b| std::str::from_utf8(b).ok())
            .and_then(|s| s.strip_prefix(PREFIX)?.strip_suffix(SUFFIX))
            .is_some_and(is_hash_segment)
}

fn is_hash_segment(seg: &str) -> bool {
    (seg.len() == 40 && seg.bytes().all(|b| b.is_ascii_hexdigit()))
        || (seg.len() == 32
            && seg
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'2'..=b'7')))
}

fn path_matches(pattern: RouteMatch, path: &str) -> bool {
    match pattern {
        RouteMatch::Exact(exact) => path == exact,
        RouteMatch::Prefix(prefix) => path.starts_with(prefix) && path.len() > prefix.len(),
        RouteMatch::Pattern(segs) => {
            let Some(rest) = path.strip_prefix('/') else {
                return false;
            };
            let parts: Vec<&str> = rest.split('/').collect();
            let mut i = 0;
            for (n, seg) in segs.iter().enumerate() {
                match seg {
                    Seg::Lit(lit) => {
                        if parts.get(i) != Some(lit) {
                            return false;
                        }
                        i += 1;
                    }
                    Seg::Id => {
                        match parts.get(i) {
                            Some(id)
                                if (1..=64).contains(&id.len())
                                    && id.bytes().all(|b| b.is_ascii_alphanumeric()) => {}
                            _ => return false,
                        }
                        i += 1;
                    }
                    Seg::Hashes => {
                        // Only valid as the last pattern segment.
                        let tail = &parts[i.min(parts.len())..];
                        return n + 1 == segs.len()
                            && (1..=100).contains(&tail.len())
                            && tail.iter().all(|s| is_hash_segment(s));
                    }
                }
            }
            i == parts.len()
        }
    }
}

fn query_matches(rule: Query, url: &Url) -> bool {
    match rule {
        Query::Any => true,
        Query::None => url.query().is_none_or(str::is_empty),
        Query::Keys(keys) => {
            let mut counts = vec![0usize; keys.len()];
            url.query_pairs().all(|(k, v)| {
                let Some(pos) = keys.iter().position(|(name, _)| *name == k) else {
                    return false;
                };
                counts[pos] += 1;
                match keys[pos].1 {
                    QueryValue::Count(max) => {
                        counts[pos] == 1
                            && v.len() <= 10
                            && v.bytes().all(|b| b.is_ascii_digit())
                            && v.parse::<u32>().is_ok_and(|n| (1..=max).contains(&n))
                    }
                    QueryValue::Hash { max } => counts[pos] <= max && is_hash_segment(&v),
                    QueryValue::HashList => {
                        counts[pos] == 1
                            && v.split(',').count() <= 100
                            && v.split(',').all(is_hash_segment)
                    }
                    QueryValue::Decimal(max) => {
                        counts[pos] == 1
                            && v.len() <= 20
                            && v.bytes().all(|b| b.is_ascii_digit())
                            && v.parse::<u64>().is_ok_and(|n| n <= max)
                    }
                    QueryValue::Bool => counts[pos] == 1 && matches!(v.as_ref(), "true" | "false"),
                    QueryValue::Literal(value) => counts[pos] == 1 && v == value,
                    QueryValue::Ip => counts[pos] == 1 && v.parse::<std::net::IpAddr>().is_ok(),
                }
            })
        }
    }
}

/// Is `(method, url)` one of `table`'s routes for `slot`?
fn v2_route_allowed(
    table: &[(&str, &[Route])],
    slot: &str,
    method: &str,
    url: &Url,
) -> Result<(), String> {
    let path = url.path();
    let lower = path.to_ascii_lowercase();
    if lower.contains("%2e")
        || lower.contains("%2f")
        || lower.contains("%5c")
        || path.contains('\\')
    {
        return Err(format!(
            "auth slot '{slot}' denied: encoded path separators are not permitted"
        ));
    }
    let routes = table
        .iter()
        .find(|(name, _)| *name == slot)
        .map(|(_, routes)| *routes)
        .ok_or_else(|| format!("auth slot '{slot}' has no permitted routes"))?;
    let method = method.to_ascii_uppercase();
    let allowed = routes.iter().any(|r| {
        r.methods.contains(&method.as_str())
            && path_matches(r.path, path)
            && query_matches(r.query, url)
    });
    if allowed {
        Ok(())
    } else {
        Err(format!(
            "auth slot '{slot}' does not permit {method} {path}"
        ))
    }
}

/// Credential injections for a `velvet:provider@0.2.0` request. On top of
/// the v1 checks (known slot, the slot's own domain, the world's role), the
/// slot must be the plugin's own id, the route must be in the v2 table (or,
/// for read-only calls, the read-only table), and the secret long enough to
/// be redacted from any echo.
pub(crate) fn credential_injections_v2(
    slot: &str,
    method: &str,
    url: &Url,
    plugin_id: &str,
    roles: &[String],
    read_only: bool,
    secrets: &SecretConfig,
) -> Result<Vec<Injection>, String> {
    slot_grant(slot, url, plugin_id, roles)?;
    let table = if read_only {
        READ_ONLY_ROUTES
    } else {
        V2_CREDENTIAL_ROUTES
    };
    v2_route_allowed(table, slot, method, url)?;
    // Every secret the injection would place on the request (the slot's own
    // and auxiliary ones such as Trakt's OAuth bearer) must be redactable
    // from any echo: long enough for the scrubber and made only of URL
    // unreserved characters, so every percent, form or JSON spelling of it
    // is the raw spelling the scrubber matches.
    let mut injected = vec![slot];
    if slot == "trakt" {
        injected.push("trakt_access_token");
    }
    for name in injected {
        if let Some(secret) = secret_for_slot(name, secrets)
            && !redactable_secret(secret)
        {
            return Err(format!(
                "credential for auth slot '{slot}' cannot be protected (needs {V2_MIN_SECRET_BYTES}+ URL-safe characters)"
            ));
        }
    }
    if slot == "torbox" && url.path() == TORBOX_LINK {
        // Only the host can supply the token. Refuse omitted flags because
        // upstream defaults can change and a redirect must never be requested.
        let keys: Vec<_> = url.query_pairs().map(|(key, _)| key.into_owned()).collect();
        if ["torrent_id", "file_id", "zip_link", "redirect"]
            .iter()
            .any(|key| !keys.iter().any(|k| k == key))
        {
            return Err("TorBox requestdl requires a file and explicit non-redirect flags".into());
        }
        let token = secret_for_slot(slot, secrets).ok_or("TorBox credential is not configured")?;
        return Ok(vec![Injection::Query {
            key: "token",
            value: token.to_owned(),
        }]);
    }
    injections_for(slot, secrets)
}

/// Official TorBox CDN base domains that serve `requestdl` downloads with
/// `?token=<api_key>`. `api.torbox.app` is deliberately excluded so account
/// API endpoints can never be admitted as media relay targets.
const TORBOX_CDN_SUFFIXES: &[&str] = &[
    ".tb-cdn.io",
    ".tb-cdn.cx",
    ".tb-cdn.pw",
    ".tb-cdn.sh",
    ".tb-cdn.st",
    ".tb-cdn.to",
    ".tb-cdn.earth",
];

/// Query parameter names treated as credential-carrying across addons and
/// CDNs. Kept in lockstep with `addons::CREDENTIAL_PARAMS`.
const CDN_CREDENTIAL_PARAMS: &[&str] = &[
    "token",
    "apikey",
    "api_key",
    "api_password",
    "password",
    "oauth_token",
    "access_token",
    "key",
    "secret",
];

/// True when `url` targets a canonical HTTPS port-443 TorBox CDN host with
/// no userinfo, no fragment, no trailing dot, and no IP literal.
pub(crate) fn is_torbox_cdn_host(url: &Url) -> bool {
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.port().is_some_and(|p| p != 443)
        || url.port_or_known_default() != Some(443)
    {
        return false;
    }
    let Some(url::Host::Domain(host)) = url.host() else {
        return false;
    };
    if host.ends_with('.') {
        return false;
    }
    let host = host.to_ascii_lowercase();
    TORBOX_CDN_SUFFIXES.iter().any(|suffix| {
        host.strip_suffix(suffix).is_some_and(|prefix| {
            !prefix.is_empty()
                && !prefix.starts_with('.')
                && !prefix.ends_with('.')
                && prefix.split('.').all(|label| {
                    !label.is_empty()
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
        })
    })
}

/// Validated TorBox CDN URL split into its single `token` query value and a
/// copy of the URL with `token` removed (for checking the remaining host,
/// path, and query parameters for any other secret or credential echo).
pub(crate) struct TorBoxCdnSplit {
    pub(crate) token: String,
    pub(crate) scrubbed: Url,
}

/// Parse and validate a TorBox CDN URL carrying exactly one non-empty `token`
/// query parameter and no other credential-named query parameters.
pub(crate) fn split_torbox_cdn_url(url: &Url) -> Option<TorBoxCdnSplit> {
    if !is_torbox_cdn_host(url) {
        return None;
    }
    let raw_query = url.query()?;
    // Refuse semicolon smuggling or empty/ambiguous query segments.
    if raw_query.is_empty() || raw_query.contains(';') {
        return None;
    }
    let mut raw_token_count = 0usize;
    for part in raw_query.split('&') {
        let Some((raw_key, raw_val)) = part.split_once('=') else {
            continue;
        };
        if raw_key.eq_ignore_ascii_case("token") {
            if raw_key != "token" || raw_val.is_empty() {
                return None;
            }
            raw_token_count += 1;
        }
    }
    if raw_token_count != 1 {
        return None;
    }

    let mut token: Option<String> = None;
    let mut others: Vec<(String, String)> = Vec::new();
    for (k, v) in url.query_pairs() {
        let lower = k.to_ascii_lowercase();
        if lower == "token" {
            if k != "token" || v.is_empty() || token.is_some() {
                return None;
            }
            token = Some(v.into_owned());
        } else if CDN_CREDENTIAL_PARAMS.contains(&lower.as_str()) {
            return None;
        } else {
            others.push((k.into_owned(), v.into_owned()));
        }
    }
    let token = token?;
    let mut scrubbed = url.clone();
    if others.is_empty() {
        scrubbed.set_query(None);
    } else {
        let mut pairs = scrubbed.query_pairs_mut();
        pairs.clear();
        for (k, v) in others {
            pairs.append_pair(&k, &v);
        }
    }
    Some(TorBoxCdnSplit { token, scrubbed })
}

/// Rewrite the single `token` query parameter of a validated TorBox CDN URL
/// to `replacement`, preserving scheme, host, path, and all other parameters.
pub(crate) fn rewrite_torbox_cdn_token(url: &Url, replacement: &str) -> Option<Url> {
    let _ = split_torbox_cdn_url(url)?;
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| {
            if k == "token" {
                (k.into_owned(), replacement.to_owned())
            } else {
                (k.into_owned(), v.into_owned())
            }
        })
        .collect();
    let mut out = url.clone();
    {
        let mut qp = out.query_pairs_mut();
        qp.clear();
        for (k, v) in pairs {
            qp.append_pair(&k, &v);
        }
    }
    Some(out)
}

/// True when `value` spells any configured credential other than the `torbox`
/// slot and (when specified) `current_addon_id`'s own config values.
/// Used to verify that an addon TorBox CDN redirect's `?token=` parameter
/// never smuggles an unrelated Velvet secret (Real-Debrid, TMDb, adapter, or
/// another addon's credentials).
pub(crate) fn non_torbox_secret_matches(
    secrets: &SecretConfig,
    current_addon_id: Option<&str>,
    value: &str,
) -> bool {
    let mut other_addons = secrets.addons.clone();
    if let Some(id) = current_addon_id {
        other_addons.remove(id);
    }
    let addon_values = crate::addons::redaction_values(&other_addons);
    let adapter_values = crate::adapter_secrets::redaction_values(&secrets.adapters);
    let raw: Vec<String> = [
        secrets.tmdb_api_key.as_deref(),
        secrets.trakt_client_id.as_deref(),
        secrets.mdblist_api_key.as_deref(),
        secrets.premiumize_api_key.as_deref(),
        secrets.realdebrid_api_key.as_deref(),
    ]
    .into_iter()
    .flatten()
    .chain(
        secrets
            .extra_slots
            .iter()
            .filter(|(k, _)| k.as_str() != "torbox")
            .map(|(_, v)| v.as_str()),
    )
    .chain(addon_values.iter().map(String::as_str))
    .chain(adapter_values.iter().map(String::as_str))
    .map(str::trim)
    .filter(|v| v.len() >= 4)
    .map(str::to_owned)
    .collect();
    if raw.is_empty() {
        return false;
    }
    let mut needles = Vec::new();
    let mut values = Vec::new();
    for v in raw {
        let encoded: String = url::form_urlencoded::byte_serialize(v.as_bytes()).collect();
        if encoded != v {
            needles.push(encoded.into_bytes());
        }
        needles.push(v.as_bytes().to_vec());
        values.push(v.into_bytes());
    }
    SecretMatcher::new(&needles, &values).contains_any_case(value.as_bytes())
}

/// At least [`V2_MIN_SECRET_BYTES`] bytes of `A-Z a-z 0-9 - . _` (RFC 3986
/// unreserved minus `~`, which form encoding escapes): every standard
/// percent, form or JSON serialization of it is the raw spelling, and
/// [`redact_owned`] catches the non-standard escaped spellings.
fn redactable_secret(secret: &str) -> bool {
    secret.len() >= V2_MIN_SECRET_BYTES
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

/// Raw secret values (at least 4 bytes, any UTF-8) that [`redact_owned`]
/// matches through escapes.
pub(crate) fn secret_values(secrets: &SecretConfig) -> Vec<Vec<u8>> {
    raw_secret_strings(secrets)
        .into_iter()
        .map(String::into_bytes)
        .collect()
}

/// One UTF-8 scalar (1..=4 bytes) an escape spells.
#[derive(Clone, Copy)]
struct Decoded {
    bytes: [u8; 4],
    len: usize,
}

impl Decoded {
    fn byte(b: u8) -> Self {
        Self {
            bytes: [b, 0, 0, 0],
            len: 1,
        }
    }

    fn scalar(c: char) -> Self {
        let mut bytes = [0u8; 4];
        let len = c.encode_utf8(&mut bytes).len();
        Self { bytes, len }
    }

    fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// What an escape at `i` spells, and where it ends: `%XX` (either hex
/// case), a JSON `\uXXXX` (any scalar, surrogate pairs joined; a lone
/// surrogate is left literal), the standard JSON escapes (`\/`, `\\`,
/// `\"`, `\b`, `\f`, `\n`, `\r`, `\t`), or the byte itself.
fn decode_at(data: &[u8], i: usize) -> (Decoded, usize) {
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    fn hex4(data: &[u8], at: usize) -> Option<u32> {
        let digits = data.get(at..at + 4)?;
        digits
            .iter()
            .try_fold(0u32, |acc, &b| Some((acc << 4) | hex(b)? as u32))
    }
    match data[i] {
        b'%' if i + 2 < data.len() => match (hex(data[i + 1]), hex(data[i + 2])) {
            (Some(h), Some(l)) => (Decoded::byte((h << 4) | l), i + 3),
            _ => (Decoded::byte(b'%'), i + 1),
        },
        b'\\' if data.get(i + 1) == Some(&b'u') => {
            let Some(unit) = hex4(data, i + 2) else {
                return (Decoded::byte(b'\\'), i + 1);
            };
            if (0xD800..0xDC00).contains(&unit) {
                // A high surrogate joins the low one that must follow.
                if data.get(i + 6) == Some(&b'\\')
                    && data.get(i + 7) == Some(&b'u')
                    && let Some(low) =
                        hex4(data, i + 8).filter(|low| (0xDC00..0xE000).contains(low))
                    && let Some(c) =
                        char::from_u32(0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00))
                {
                    return (Decoded::scalar(c), i + 12);
                }
                return (Decoded::byte(b'\\'), i + 1);
            }
            match char::from_u32(unit) {
                Some(c) => (Decoded::scalar(c), i + 6),
                None => (Decoded::byte(b'\\'), i + 1),
            }
        }
        b'\\' if i + 1 < data.len() => match data[i + 1] {
            b'/' => (Decoded::byte(b'/'), i + 2),
            b'\\' => (Decoded::byte(b'\\'), i + 2),
            b'"' => (Decoded::byte(b'"'), i + 2),
            b'b' => (Decoded::byte(0x08), i + 2),
            b'f' => (Decoded::byte(0x0c), i + 2),
            b'n' => (Decoded::byte(b'\n'), i + 2),
            b'r' => (Decoded::byte(b'\r'), i + 2),
            b't' => (Decoded::byte(b'\t'), i + 2),
            _ => (Decoded::byte(b'\\'), i + 1),
        },
        b => (Decoded::byte(b), i + 1),
    }
}

/// Where `secret` ends when it is spelled at `start`, through escapes.
fn match_encoded(data: &[u8], start: usize, secret: &[u8]) -> Option<usize> {
    let (mut i, mut j) = (start, 0);
    while j < secret.len() {
        if i >= data.len() {
            return None;
        }
        let (got, next) = decode_at(data, i);
        let got = got.as_slice();
        if secret.len() - j < got.len() || &secret[j..j + got.len()] != got {
            return None;
        }
        j += got.len();
        i = next;
    }
    Some(i)
}

/// Every configured secret spelling, compiled once per credential change,
/// for content served verbatim (a subtitle file): one Aho-Corasick pass
/// finds the literal and form-encoded spellings (`needles`, see
/// [`redaction_needles`]), and a second pass over the escape-decoded bytes
/// (`%XX`, `\uXXXX`) finds any mix of escaped characters (`values`, see
/// [`secret_values`]). The decoded view is exactly what a standard decoder
/// would reveal. Cost is linear in the content, whatever the number of
/// configured secrets.
pub(crate) struct SecretMatcher {
    literal: Option<aho_corasick::AhoCorasick>,
    decoded: Option<aho_corasick::AhoCorasick>,
    /// Both pattern sets without regard to ASCII case, for
    /// [`Self::contains_any_case`].
    folded: Option<aho_corasick::AhoCorasick>,
    /// An automaton could not be built: every check fails closed.
    broken: bool,
}

/// Shortest secret matched without regard to case. A shorter one could
/// match an ordinary word in a URL.
const MIN_FOLDED_SECRET: usize = 10;

impl SecretMatcher {
    pub(crate) fn new(needles: &[Vec<u8>], values: &[Vec<u8>]) -> Self {
        let mut broken = false;
        let mut build = |patterns: &[Vec<u8>]| {
            let patterns: Vec<&[u8]> = patterns
                .iter()
                .filter(|p| !p.is_empty())
                .map(Vec::as_slice)
                .collect();
            if patterns.is_empty() {
                return None;
            }
            let built = aho_corasick::AhoCorasick::new(patterns).ok();
            broken |= built.is_none();
            built
        };
        let (literal, decoded) = (build(needles), build(values));
        let long: Vec<&[u8]> = needles
            .iter()
            .chain(values)
            .filter(|p| p.len() >= MIN_FOLDED_SECRET)
            .map(Vec::as_slice)
            .collect();
        let folded = (!long.is_empty())
            .then(|| {
                let built = aho_corasick::AhoCorasick::builder()
                    .ascii_case_insensitive(true)
                    .build(long)
                    .ok();
                broken |= built.is_none();
                built
            })
            .flatten();
        Self {
            literal,
            decoded,
            folded,
            broken,
        }
    }

    /// [`Self::contains`], and also any secret of at least
    /// [`MIN_FOLDED_SECRET`] bytes spelled in another letter case. For a URL
    /// about to be handed to a client: a URL parser lower-cases the host, so
    /// a key placed there no longer matches byte for byte.
    pub(crate) fn contains_any_case(&self, data: &[u8]) -> bool {
        if self.contains(data) {
            return true;
        }
        let Some(folded) = &self.folded else {
            return false;
        };
        if folded.is_match(data) {
            return true;
        }
        if memchr::memchr2(b'%', b'\\', data).is_none() {
            return false;
        }
        let mut decoded = Vec::with_capacity(data.len());
        let mut i = 0;
        while i < data.len() {
            let (scalar, next) = decode_at(data, i);
            decoded.extend_from_slice(scalar.as_slice());
            i = next;
        }
        folded.is_match(&decoded)
    }

    pub(crate) fn contains(&self, data: &[u8]) -> bool {
        if self.broken {
            return true;
        }
        if self.literal.as_ref().is_some_and(|ac| ac.is_match(data)) {
            return true;
        }
        if memchr::memchr2(b'%', b'\\', data).is_none() {
            return false;
        }
        let mut decoded = Vec::with_capacity(data.len());
        let mut i = 0;
        while i < data.len() {
            let (scalar, next) = decode_at(data, i);
            decoded.extend_from_slice(scalar.as_slice());
            i = next;
        }
        self.decoded
            .as_ref()
            .is_some_and(|ac| ac.is_match(&decoded))
    }
}

/// The first `name` header value (case-insensitive) when it is a valid
/// single entity tag (responses carry one tag, never a list).
pub(crate) fn response_etag(headers: &[(String, String)]) -> Option<String> {
    let value = header_value(headers, "etag")?;
    (valid_entity_tags(value) && !value.contains(',') && value != "*").then(|| value.to_string())
}

/// The response `last-modified`, when it is an IMF-fixdate.
pub(crate) fn response_last_modified(headers: &[(String, String)]) -> Option<String> {
    let value = header_value(headers, "last-modified")?;
    valid_http_date(value).then(|| value.to_string())
}

/// A rate-limit answer's `Retry-After`, as delta-seconds or an IMF-fixdate
/// (see [`retry_after_at`]), capped at a day.
pub(crate) fn retry_after_secs(headers: &[(String, String)]) -> Option<u32> {
    retry_after_at(headers, std::time::SystemTime::now())
}

/// [`retry_after_secs`] at `now`: delta-seconds, or an IMF-fixdate turned
/// into the seconds until it (a date in the past is no wait). Capped at a
/// day here; callers clamp to their own backoff bounds.
pub(crate) fn retry_after_at(
    headers: &[(String, String)],
    now: std::time::SystemTime,
) -> Option<u32> {
    let value = header_value(headers, "retry-after")?;
    if !value.is_empty() && value.len() <= 9 && value.bytes().all(|b| b.is_ascii_digit()) {
        return value.parse::<u32>().ok().map(|s| s.min(86_400));
    }
    let at = http_date_epoch(value)?;
    let now = now.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some(at.saturating_sub(now).clamp(0, 86_400) as u32)
}

/// Seconds since the epoch of a valid IMF-fixdate.
fn http_date_epoch(value: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if !valid_http_date(value) {
        return None;
    }
    let num = |range: std::ops::Range<usize>| value[range].parse::<i64>().ok();
    let (day, year) = (num(5..7)?, num(12..16)?);
    let month = MONTHS.iter().position(|m| *m == &value[8..11])? as i64 + 1;
    let (hour, minute, second) = (num(17..19)?, num(20..22)?, num(23..25)?);
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
}

#[cfg(test)]
mod v2_tests {
    use super::*;

    fn secrets() -> SecretConfig {
        SecretConfig {
            realdebrid_api_key: Some("rd-secret-0123456789".into()),
            premiumize_api_key: Some("pm-secret-0123456789".into()),
            tmdb_api_key: Some("tmdbkey0123456789".into()),
            ..Default::default()
        }
    }

    fn debrid() -> Vec<String> {
        vec!["debrid".into()]
    }

    #[test]
    fn exact_routes_never_open_their_subtree() {
        let ok = |m: &str, u: &str, ro: bool| {
            credential_injections_v2(
                "realdebrid",
                m,
                &Url::parse(u).unwrap(),
                "realdebrid",
                &debrid(),
                ro,
                &secrets(),
            )
        };
        let rd = "https://api.real-debrid.com";
        // Read-only: exact list, info by id, availability hashes, user.
        assert!(
            ok(
                "GET",
                &format!("{rd}/rest/1.0/torrents?page=2&limit=500"),
                true
            )
            .is_ok()
        );
        assert!(ok("GET", &format!("{rd}/rest/1.0/torrents"), true).is_ok());
        assert!(ok("GET", &format!("{rd}/rest/1.0/torrents/info/ABC123"), true).is_ok());
        let h = "0123456789abcdef0123456789abcdef01234567";
        assert!(
            ok(
                "GET",
                &format!("{rd}/rest/1.0/torrents/instantAvailability/{h}/{h}"),
                true
            )
            .is_ok()
        );
        assert!(ok("GET", &format!("{rd}/rest/1.0/user"), true).is_ok());
        // Never in read-only: mutations, subtree escapes, bad params.
        for (m, u) in [
            ("POST", format!("{rd}/rest/1.0/torrents/addMagnet")),
            ("GET", format!("{rd}/rest/1.0/torrents/addMagnet")),
            ("POST", format!("{rd}/rest/1.0/torrents/selectFiles/ABC")),
            ("POST", format!("{rd}/rest/1.0/unrestrict/link")),
            ("DELETE", format!("{rd}/rest/1.0/torrents/delete/ABC")),
            ("GET", format!("{rd}/rest/1.0/torrents/info/ABC/extra")),
            ("GET", format!("{rd}/rest/1.0/torrents/info/../../settings")),
            ("GET", format!("{rd}/rest/1.0/torrents?page=0")),
            ("GET", format!("{rd}/rest/1.0/torrents?page=1&page=2")),
            ("GET", format!("{rd}/rest/1.0/torrents?filter=x")),
            (
                "GET",
                format!("{rd}/rest/1.0/torrents/instantAvailability/nothash"),
            ),
            ("GET", format!("{rd}/rest/1.0/torrents/info/ABC?x=1")),
            ("GET", format!("{rd}/rest/1.0/userx")),
        ] {
            assert!(ok(m, &u, true).is_err(), "read-only must refuse {m} {u}");
        }
        // Mutating calls may add and unrestrict, but the exact list route
        // still does not open other paths.
        assert!(ok("POST", &format!("{rd}/rest/1.0/torrents/addMagnet"), false).is_ok());
        assert!(ok("POST", &format!("{rd}/rest/1.0/unrestrict/link"), false).is_ok());
        assert!(
            ok(
                "DELETE",
                &format!("{rd}/rest/1.0/torrents/delete/ABC"),
                false
            )
            .is_ok()
        );
        assert!(
            ok(
                "DELETE",
                &format!("{rd}/rest/1.0/torrents/delete/ABC/x"),
                false
            )
            .is_err()
        );
        assert!(ok("GET", &format!("{rd}/rest/1.0/settings"), false).is_err());
        assert!(ok("POST", &format!("{rd}/rest/1.0/user"), false).is_err());
    }

    #[test]
    fn slot_is_granted_only_to_the_plugin_with_its_id() {
        let url = Url::parse("https://api.real-debrid.com/rest/1.0/user").unwrap();
        assert!(
            credential_injections_v2(
                "realdebrid",
                "GET",
                &url,
                "realdebrid",
                &debrid(),
                true,
                &secrets()
            )
            .is_ok()
        );
        let err = credential_injections_v2(
            "realdebrid",
            "GET",
            &url,
            "premiumize",
            &debrid(),
            true,
            &secrets(),
        )
        .unwrap_err();
        assert!(err.contains("only granted"), "{err}");
        let catalog = vec!["catalog".to_string()];
        assert!(
            credential_injections_v2(
                "realdebrid",
                "GET",
                &url,
                "realdebrid",
                &catalog,
                true,
                &secrets()
            )
            .is_err()
        );
        for bad in [
            "short",
            "has space 0123456789",
            "slash/0123456789",
            "plus+0123456789",
            "tilde~0123456789",
        ] {
            let secrets = SecretConfig {
                realdebrid_api_key: Some(bad.into()),
                ..Default::default()
            };
            let err = credential_injections_v2(
                "realdebrid",
                "GET",
                &url,
                "realdebrid",
                &debrid(),
                true,
                &secrets,
            )
            .unwrap_err();
            assert!(err.contains("cannot be protected"), "{bad}: {err}");
        }
        // A JWT (base64url + dots) is URL-safe.
        let jwt = SecretConfig {
            tmdb_api_key: Some("eyJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJ4In0.sig-_".into()),
            ..Default::default()
        };
        let tmdb = Url::parse("https://api.themoviedb.org/3/movie/1").unwrap();
        let catalog = vec!["catalog".to_string()];
        assert!(
            credential_injections_v2("tmdb", "GET", &tmdb, "tmdb", &catalog, false, &jwt).is_ok()
        );
    }

    #[test]
    fn premiumize_read_only_is_the_get_cache_check_alone() {
        let pm = |m: &str, u: &str| {
            credential_injections_v2(
                "premiumize",
                m,
                &Url::parse(u).unwrap(),
                "premiumize",
                &debrid(),
                true,
                &secrets(),
            )
        };
        let h = "0123456789abcdef0123456789abcdef01234567";
        assert!(
            pm(
                "GET",
                &format!(
                    "https://www.premiumize.me/api/cache/check?items%5B%5D={h}&items%5B%5D={h}"
                )
            )
            .is_ok()
        );
        assert!(pm("POST", "https://www.premiumize.me/api/transfer/directdl").is_err());
        assert!(pm("GET", "https://www.premiumize.me/api/transfer/directdl").is_err());
        assert!(
            pm(
                "GET",
                "https://www.premiumize.me/api/cache/check?items%5B%5D=bad"
            )
            .is_err()
        );
        assert!(
            pm(
                "GET",
                &format!("https://www.premiumize.me/api/cache/check?src={h}")
            )
            .is_err()
        );
        let many: String = (0..101)
            .map(|_| format!("items%5B%5D={h}"))
            .collect::<Vec<_>>()
            .join("&");
        assert!(
            pm(
                "GET",
                &format!("https://www.premiumize.me/api/cache/check?{many}")
            )
            .is_err()
        );
    }

    #[test]
    fn encoded_echoes_of_secrets_are_redacted() {
        let secrets = vec![b"rd-SECRET-55aa77ee".to_vec()];
        // Escaped spellings only: no literal needles are given.
        let body = br#"{"a":"rd%2DSECRET%2d55aa77ee","b":"\u0072d-SECRET-55aa77ee","c":"%72%64-SECRET-55AA77EE","d":"ok %zz \u00e9"}"#.to_vec();
        let out = String::from_utf8(redact_owned(body, &[], &secrets)).unwrap();
        assert!(
            !out.contains("SECRET-55aa77ee") && !out.contains("SECRET%2d55aa77ee"),
            "{out}"
        );
        assert_eq!(out.matches("[redacted]").count(), 2, "{out}");
        // Different case of a letter is a different secret.
        assert!(out.contains("55AA77EE"), "{out}");
        assert!(out.contains("ok %zz"), "{out}");
        // Zero-copy when no escape character is present.
        let plain = b"nothing escaped here".to_vec();
        let ptr = plain.as_ptr();
        let same = redact_owned(plain, &[], &secrets);
        assert_eq!(same.as_ptr(), ptr);
        // Truncated escapes at the end never panic.
        for tail in [&b"rd-SECRET-55aa77e%6"[..], br"\u00", b"%", br"\"] {
            let _ = redact_owned(tail.to_vec(), &[], &secrets);
        }
    }

    #[test]
    fn overlapping_secrets_are_scrubbed_whole_through_escapes() {
        let secrets = SecretConfig {
            extra_slots: [
                ("a".to_string(), "abcd1234".to_string()),
                ("b".to_string(), "abcd1234XYZ999".to_string()),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let values = secret_values(&secrets);
        assert_eq!(values[0], b"abcd1234XYZ999".to_vec(), "longest first");
        let out =
            String::from_utf8(redact_owned(b"k=%61bcd1234XYZ999;".to_vec(), &[], &values)).unwrap();
        assert_eq!(
            out, "k=[redacted];",
            "no tail of the longer secret survives"
        );
    }

    /// Two secrets that share bytes in an echo are removed together. Scrubbing
    /// one after the other would leave the rest of the second one behind.
    #[test]
    fn partially_overlapping_secrets_leave_no_bytes_behind() {
        let config = SecretConfig {
            extra_slots: [
                ("a".to_string(), "AlphaKey-1234".to_string()),
                ("b".to_string(), "1234-BetaKey".to_string()),
                ("c".to_string(), "abcabcabc".to_string()),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let (needles, values) = (redaction_needles(&config), secret_values(&config));
        for (echo, expected) in [
            // Both literal, in either order of length.
            ("x AlphaKey-1234-BetaKey y", "x [redacted] y"),
            // The second one escaped after, or inside, the shared bytes.
            ("x AlphaKey-1234%2DBetaKey y", "x [redacted] y"),
            (r"x AlphaKey-12\u00334-BetaKey y", "x [redacted] y"),
            // The first one escaped, the second literal.
            ("x %41lphaKey-1234-BetaKey y", "x [redacted] y"),
            // A secret overlapping itself.
            ("x abcabcabcabc y", "x [redacted] y"),
            ("x abcabcabc%61bc y", "x [redacted] y"),
            // Neighbours that only touch stay two replacements.
            ("AlphaKey-1234AlphaKey-1234", "[redacted][redacted]"),
        ] {
            assert_eq!(
                redact_string(echo.into(), &needles, &values),
                expected,
                "{echo}"
            );
        }
    }

    /// Every byte any occurrence covers is gone, checked against a plain
    /// quadratic oracle over a small alphabet (so that overlaps are common).
    #[test]
    fn redaction_matches_a_brute_force_oracle() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut roll = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for _ in 0..5_000 {
            let secrets: Vec<Vec<u8>> = (0..1 + roll(4))
                .map(|_| (0..2 + roll(4)).map(|_| b"ab"[roll(2)]).collect())
                .collect();
            let data: Vec<u8> = (0..roll(24))
                .flat_map(|_| [&b"a"[..], b"b", b"c", b"%61", br"\u0062"][roll(5)].to_vec())
                .collect();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for at in 0..data.len() {
                let end = secrets
                    .iter()
                    .filter_map(|s| match_encoded(&data, at, s))
                    .max();
                match (end, spans.last_mut()) {
                    (Some(end), Some(last)) if at < last.1 => last.1 = last.1.max(end),
                    (Some(end), _) => spans.push((at, end)),
                    (None, _) => {}
                }
            }
            let (mut expected, mut pos) = (Vec::new(), 0);
            for (start, end) in spans {
                expected.extend_from_slice(&data[pos..start]);
                expected.extend_from_slice(REDACTED);
                pos = end;
            }
            expected.extend_from_slice(&data[pos..]);
            assert_eq!(
                String::from_utf8_lossy(&redact_owned(data.clone(), &secrets, &secrets)),
                String::from_utf8_lossy(&expected),
                "{} / {secrets:?}",
                String::from_utf8_lossy(&data)
            );
        }
    }

    /// The verbatim check is linear in the content whatever the number of
    /// secrets: a 2 MiB clean file full of escape markers against 200
    /// configured values.
    #[test]
    fn verbatim_checks_stay_linear_with_many_secrets_and_escapes() {
        let secrets = SecretConfig {
            extra_slots: (0..200)
                .map(|i| (format!("slot{i}"), format!("secret-value-{i:04}-abcdefgh")))
                .collect(),
            ..Default::default()
        };
        let matcher = SecretMatcher::new(&redaction_needles(&secrets), &secret_values(&secrets));
        let body: Vec<u8> = b"s%2 \\u00 %zz secret-value-x "
            .iter()
            .copied()
            .cycle()
            .take(2 * 1024 * 1024)
            .collect();
        let started = std::time::Instant::now();
        assert!(!matcher.contains(&body));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        let mut echo = body.clone();
        echo.extend_from_slice(b"%73ecret-value-0199-abcdefgh");
        assert!(matcher.contains(&echo));
    }

    #[test]
    fn unicode_escapes_spell_non_ascii_secrets_including_surrogate_pairs() {
        let secrets = SecretConfig {
            extra_slots: [
                ("a".to_string(), "pässwörd-0123456789".to_string()),
                ("b".to_string(), "key-😀-0123456789".to_string()),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let values = secret_values(&secrets);
        let matcher = SecretMatcher::new(&redaction_needles(&secrets), &values);
        for echo in [
            &br#"{"p":"p\u00e4ssw\u00f6rd-0123456789"}"#[..],
            br#"{"k":"key-\ud83d\ude00-0123456789"}"#,
        ] {
            assert!(matcher.contains(echo), "{}", String::from_utf8_lossy(echo));
            let out = String::from_utf8(redact_owned(echo.to_vec(), &[], &values)).unwrap();
            assert!(
                out.contains("[redacted]") && !out.contains("0123456789"),
                "{out}"
            );
        }
        // A lone surrogate stays literal and matches nothing.
        assert!(!matcher.contains(br#"key-\ud83d-0123456789"#));
    }

    #[test]
    fn standard_json_escapes_are_secret_spellings_too() {
        let secret = b"https://aio.example.com/abc/def-0123456789".to_vec();
        let echo = br#"{"u":"https:\/\/aio.example.com\/abc\/def-0123456789"}"#.to_vec();
        let matcher = SecretMatcher::new(&[], std::slice::from_ref(&secret));
        assert!(matcher.contains(&echo));
        let out =
            String::from_utf8(redact_owned(echo, &[], std::slice::from_ref(&secret))).unwrap();
        assert_eq!(out, r#"{"u":"[redacted]"}"#);
    }

    #[test]
    fn verbatim_content_is_checked_for_every_secret_spelling() {
        let secrets = SecretConfig {
            realdebrid_api_key: Some("rd-SECRET-55aa77ee".into()),
            ..Default::default()
        };
        let matcher = SecretMatcher::new(&redaction_needles(&secrets), &secret_values(&secrets));
        for echo in [
            &b"1\n00:00:01,000 --> 00:00:02,000\nkey rd-SECRET-55aa77ee\n"[..],
            b"q=rd-SECRET-55aa77ee%26",
            b"rd%2DSECRET%2d55aa77ee",
            br"\u0072d-SECRET-55aa77ee",
        ] {
            assert!(matcher.contains(echo), "{}", String::from_utf8_lossy(echo));
        }
        for clean in [
            &b"1\n00:00:01,000 --> 00:00:02,000\nHello 100%\n"[..],
            b"rd-SECRET-55AA77EE",
            b"",
            br"\u00",
        ] {
            assert!(
                !matcher.contains(clean),
                "{}",
                String::from_utf8_lossy(clean)
            );
        }
    }

    #[test]
    fn encoded_scrub_of_a_body_full_of_echoes_is_bounded() {
        let secret = b"rd-SECRET-55aa77ee".to_vec();
        let echo = b"%72d-SECRET-55aa77ee,";
        let body: Vec<u8> = echo
            .iter()
            .copied()
            .cycle()
            .take(echo.len() * 50_000)
            .collect();
        let out = redact_owned(body, &[], &[secret]);
        // Each 21-byte echo becomes "[redacted]," (11 bytes): output shrinks.
        assert_eq!(out.len(), 11 * 50_000);
        assert!(!out.windows(6).any(|w| w == b"SECRET"));
    }

    #[test]
    fn v2_headers_are_a_positive_allowlist() {
        let kept = v2_headers(vec![
            ("Accept".into(), "application/json".into()),
            ("authorization".into(), "Bearer forged".into()),
            ("X-HTTP-Method-Override".into(), "DELETE".into()),
            ("If-None-Match".into(), "\"x\"".into()),
            (
                "content-type".into(),
                "application/x-www-form-urlencoded".into(),
            ),
            ("accept-language".into(), "en\r\nX-Evil: 1".into()),
        ]);
        assert_eq!(
            kept,
            vec![
                ("accept".to_string(), "application/json".to_string()),
                (
                    "content-type".to_string(),
                    "application/x-www-form-urlencoded".to_string()
                ),
            ]
        );
    }

    #[test]
    fn validators_are_strict() {
        for good in ["\"abc\"", "W/\"abc\"", "\"a\", W/\"b\"", "*", "\"\""] {
            assert!(valid_entity_tags(good), "{good}");
        }
        for bad in [
            "abc",
            "\"a b\"",
            "\"a\"\r\n",
            "W/abc",
            "\"a\"x",
            "",
            &"\"a\"".repeat(100),
        ] {
            assert!(!valid_entity_tags(bad), "{bad:?}");
        }
        assert!(valid_http_date("Sun, 06 Nov 1994 08:49:37 GMT"));
        for bad in [
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun, 06 Nov 1994 25:49:37 GMT",
            "Sun, 06 Nov 1994 08:49:37 UTC",
            "Sun, 06 Nov 1994 08:49:37 GMT\r\n",
        ] {
            assert!(!valid_http_date(bad), "{bad:?}");
        }
        let headers = vec![
            ("ETag".to_string(), "W/\"v1\"".to_string()),
            (
                "Last-Modified".into(),
                "Sun, 06 Nov 1994 08:49:37 GMT".into(),
            ),
        ];
        assert_eq!(response_etag(&headers).as_deref(), Some("W/\"v1\""));
        assert!(response_last_modified(&headers).is_some());
        assert_eq!(
            response_etag(&[("etag".into(), "\"a\", \"b\"".into())]),
            None
        );
    }

    #[test]
    fn retry_after_reads_http_dates_as_the_wait_until_them() {
        let h = |v: &str| vec![("Retry-After".to_string(), v.to_string())];
        assert_eq!(
            http_date_epoch("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        let now = std::time::UNIX_EPOCH + std::time::Duration::from_secs(784_111_777 - 45);
        assert_eq!(
            retry_after_at(&h("Sun, 06 Nov 1994 08:49:37 GMT"), now),
            Some(45)
        );
        let later = std::time::UNIX_EPOCH + std::time::Duration::from_secs(784_111_777 + 10);
        assert_eq!(
            retry_after_at(&h("Sun, 06 Nov 1994 08:49:37 GMT"), later),
            Some(0),
            "a past date is no wait"
        );
        assert_eq!(
            retry_after_at(&h("Sunday, 06-Nov-94 08:49:37 GMT"), now),
            None
        );
    }

    #[test]
    fn retry_after_is_read_as_bounded_delta_seconds() {
        let h = |v: &str| vec![("Retry-After".to_string(), v.to_string())];
        assert_eq!(retry_after_secs(&h("12")), Some(12));
        assert_eq!(retry_after_secs(&h(" 7 ")), Some(7));
        assert_eq!(
            retry_after_secs(&h("999999999")),
            Some(86_400),
            "capped at a day"
        );
        for bad in ["", "-1", "1.5", "12s", "1234567890"] {
            assert_eq!(retry_after_secs(&h(bad)), None, "{bad:?}");
        }
        // A date in the past is a valid HTTP-date: no wait.
        assert_eq!(
            retry_after_secs(&h("Wed, 21 Oct 2015 07:28:00 GMT")),
            Some(0)
        );
        assert_eq!(retry_after_secs(&[]), None);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn torbox_create_body_cannot_drop_or_override_the_cache_only_flag() {
        let headers = vec![(
            "content-type".into(),
            "multipart/form-data; boundary=velvet-torbox-cache-only".into(),
        )];
        let hash = "a".repeat(40);
        let body = format!(
            concat!(
                "--velvet-torbox-cache-only\r\nContent-Disposition: form-data; name=\"magnet\"\r\n\r\n",
                "magnet:?xt=urn:btih:{}\r\n--velvet-torbox-cache-only\r\n",
                "Content-Disposition: form-data; name=\"add_only_if_cached\"\r\n\r\n",
                "true\r\n--velvet-torbox-cache-only--\r\n"
            ),
            hash
        );
        assert!(torbox_create_is_cache_only(&headers, Some(body.as_bytes())));
        assert!(!torbox_create_is_cache_only(
            &headers,
            Some(body.replace("true", "false").as_bytes())
        ));
        assert!(!torbox_create_is_cache_only(
            &headers,
            Some(b"add_only_if_cached=true")
        ));
        assert!(!torbox_create_is_cache_only(&[], Some(body.as_bytes())));
    }

    #[test]
    fn torbox_slots_accept_only_the_exact_routes_and_safe_query_values() {
        let secrets = SecretConfig {
            extra_slots: [("torbox".into(), "torbox-test-long-key".into())].into(),
            ..Default::default()
        };
        let roles = ["debrid".to_owned()];
        let request = |method: &str, path: &str, read_only| {
            let url = Url::parse(&format!("https://api.torbox.app/v1/api/{path}")).unwrap();
            credential_injections_v2(
                "torbox", method, &url, "torbox", &roles, read_only, &secrets,
            )
        };
        let hash = "0123456789abcdef0123456789abcdef01234567";
        assert!(
            request(
                "GET",
                &format!("torrents/checkcached?hash={hash}%2C{hash}&format=object&list_files=true"),
                true
            )
            .is_ok()
        );
        assert!(
            request(
                "GET",
                "torrents/mylist?id=42&bypass_cache=true&offset=0&limit=100",
                true
            )
            .is_ok()
        );
        assert!(request("GET", "user/me", false).is_ok());
        assert!(request("POST", "torrents/createtorrent", false).is_ok());
        assert!(request("POST", "torrents/createtorrent", true).is_err());
        for path in [
            "user/me?token=forged",
            "user/refreshtoken",
            "torrents/mylist/anything",
            "torrents/mylist?api_key=forged",
            "torrents/mylist?limit=100&limit=100",
            "torrents/mylist?offset=-1",
            "torrents/checkcached?hash=not-a-hash&format=object",
            "torrents/requestdl?torrent_id=42&zip_link=false&redirect=false",
            "torrents/requestdl?torrent_id=42&file_id=0&zip_link=false&redirect=true",
            "torrents/requestdl?torrent_id=42&file_id=0&zip_link=false&redirect=false&%74oken=forged",
            "torrents/requestdl?torrent_id=42&file_id=0&zip_link=false&redirect=false&user_ip=hostname",
        ] {
            assert!(request("GET", path, false).is_err(), "{path}");
        }
        let link = "torrents/requestdl?torrent_id=42&file_id=0&zip_link=false&redirect=false&user_ip=198.51.100.5";
        assert!(request("GET", link, true).is_err());
        assert_eq!(
            request("GET", link, false).unwrap(),
            [Injection::Query {
                key: "token",
                value: "torbox-test-long-key".to_owned()
            },]
        );
    }

    use super::*;

    fn allow(hosts: &[&str]) -> Vec<String> {
        hosts.iter().map(|h| h.to_string()).collect()
    }

    fn secrets() -> SecretConfig {
        SecretConfig {
            tmdb_api_key: Some("tmdbkey0123456789".into()),
            trakt_client_id: Some("traktclient42".into()),
            mdblist_api_key: Some("mdbkey".into()),
            premiumize_api_key: Some("pm-secret".into()),
            realdebrid_api_key: Some("rd-secret".into()),
            ..Default::default()
        }
    }

    #[test]
    fn allowlist_enforced() {
        let a = allow(&["api.themoviedb.org", "*.strem.fun"]);
        assert!(authorize_url("https://api.themoviedb.org/3/x", &a).is_ok());
        assert!(authorize_url("https://torrentio.strem.fun/stream", &a).is_ok());
        assert!(
            authorize_url("https://strem.fun/", &a).is_err(),
            "wildcard must not match apex"
        );
        assert!(authorize_url("https://evilstrem.fun/", &a).is_err());
        assert!(authorize_url("https://api.themoviedb.org.evil.com/", &a).is_err());
        assert!(authorize_url("https://evil.com/", &a).is_err());
    }

    #[test]
    fn ssrf_guards() {
        let a = allow(&[
            "localhost",
            "127.0.0.1",
            "api.themoviedb.org",
            "printer.local",
        ]);
        for bad in [
            "http://api.themoviedb.org/",
            "https://127.0.0.1/",
            "https://[::1]/",
            "https://localhost/",
            "https://printer.local/",
            "https://api.themoviedb.org:8443/",
            "https://user:pw@api.themoviedb.org/",
            "file:///etc/passwd",
            "https://2130706433/",
        ] {
            assert!(authorize_url(bad, &a).is_err(), "{bad} should be denied");
        }
        assert!(authorize_url("https://api.themoviedb.org:443/ok", &a).is_ok());
    }

    #[test]
    fn slot_requires_domain_and_role() {
        let s = secrets();
        let catalog = vec!["catalog".to_string()];
        let debrid = vec!["debrid".to_string()];
        let tmdb = Url::parse("https://api.themoviedb.org/3/movie/1").unwrap();
        let other = Url::parse("https://evil.example.com/").unwrap();
        let rd = Url::parse("https://api.real-debrid.com/rest/1.0/user").unwrap();
        assert_eq!(
            credential_injections("tmdb", "GET", &tmdb, "tmdb", &catalog, &s).unwrap(),
            vec![Injection::Query {
                key: "api_key",
                value: "tmdbkey0123456789".into()
            }]
        );
        assert!(credential_injections("tmdb", "GET", &tmdb, "other", &catalog, &s).is_err());
        assert!(credential_injections("tmdb", "GET", &other, "tmdb", &catalog, &s).is_err());
        assert!(credential_injections("tmdb", "GET", &tmdb, "tmdb", &debrid, &s).is_err());
        assert!(
            credential_injections("realdebrid", "GET", &rd, "realdebrid", &catalog, &s).is_err()
        );
        assert!(credential_injections("nope", "GET", &tmdb, "nope", &catalog, &s).is_err());
        let unconfigured = SecretConfig::default();
        assert!(
            credential_injections("tmdb", "GET", &tmdb, "tmdb", &catalog, &unconfigured).is_err()
        );
    }

    #[test]
    fn slot_injection_shapes() {
        let mut s = secrets();
        s.tmdb_api_key = Some("eyJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJ4In0.sig".into());
        let catalog = vec!["catalog".to_string()];
        let tmdb = Url::parse("https://api.themoviedb.org/3/movie/1").unwrap();
        assert!(matches!(
            &credential_injections("tmdb", "GET", &tmdb, "tmdb", &catalog, &s).unwrap()[0],
            Injection::Header { name: "authorization", value } if value.starts_with("Bearer eyJ")
        ));
        let trakt = Url::parse("https://api.trakt.tv/movies/trending").unwrap();
        let inj = credential_injections("trakt", "GET", &trakt, "trakt", &catalog, &s).unwrap();
        assert!(inj.contains(&Injection::Header {
            name: "trakt-api-key",
            value: "traktclient42".into()
        }));
        assert!(inj.contains(&Injection::Header {
            name: "trakt-api-version",
            value: "2".into()
        }));
        let mdb = Url::parse("https://mdblist.com/api/").unwrap();
        assert!(credential_injections("mdblist", "GET", &mdb, "mdblist", &catalog, &s).is_ok());
    }

    #[test]
    fn injection_replaces_plugin_supplied_values() {
        let mut url =
            Url::parse("https://www.premiumize.me/api/cache/check?items%5B%5D=a&apikey=forged")
                .unwrap();
        let mut headers = vec![("Authorization".to_string(), "forged".to_string())];
        apply_injections(
            &mut url,
            &mut headers,
            vec![
                Injection::Query {
                    key: "apikey",
                    value: "real".into(),
                },
                Injection::Header {
                    name: "authorization",
                    value: "Bearer real".into(),
                },
            ],
        );
        let pairs: Vec<_> = url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            vec![
                ("items[]".into(), "a".into()),
                ("apikey".into(), "real".into())
            ]
        );
        assert_eq!(
            headers,
            vec![("authorization".to_string(), "Bearer real".to_string())]
        );
    }

    #[test]
    fn redaction_is_zero_copy_when_no_secret_matches() {
        let needles = redaction_needles(&secrets());
        let body = b"{\"results\":[1,2,3],\"note\":\"nothing secret here\"}".repeat(200);
        let ptr = body.as_ptr();
        let out = redact_owned(body, &needles, &[]);
        assert_eq!(
            out.as_ptr(),
            ptr,
            "unmatched body must be returned without copying"
        );
        let header = String::from("application/json");
        let hptr = header.as_ptr();
        let out = redact_string(header, &needles, &[]);
        assert_eq!((out.as_str(), out.as_ptr()), ("application/json", hptr));
        // Matches are still replaced (repeated, adjacent, at both ends).
        let out = redact_owned(b"rd-secretxrd-secretrd-secret".to_vec(), &needles, &[]);
        assert_eq!(out, b"[redacted]x[redacted][redacted]");
        assert_eq!(
            redact_string("tmdbkey0123456789".into(), &needles, &[]),
            "[redacted]"
        );
        assert!(redact_owned(Vec::new(), &needles, &[]).is_empty());
    }

    #[test]
    fn redaction_scrubs_raw_and_encoded_secrets() {
        let s = SecretConfig {
            premiumize_api_key: Some("abc def/123".into()),
            ..Default::default()
        };
        let needles = redaction_needles(&s);
        let out = redact_string(
            "echo abc def/123 and abc+def%2F123 end".into(),
            &needles,
            &[],
        );
        assert_eq!(out, "echo [redacted] and [redacted] end");
    }

    #[test]
    fn redaction_covers_custom_addon_urls() {
        let mut s = SecretConfig::default();
        s.addons.insert(
            "aio".into(),
            crate::AddonSecret {
                url: "https://aio.example.com/stremio/u-1/SECRETBLOB/manifest.json".into(),
                ..Default::default()
            },
        );
        let needles = redaction_needles(&s);
        let out = redact_string(
            "see https://aio.example.com/stremio/u-1/SECRETBLOB/stream/x and /stremio/u-1/SECRETBLOB".into(),
            &needles,
            &[],
        );
        assert!(!out.contains("SECRETBLOB"), "{out}");
    }

    #[test]
    fn credentialed_routes_are_method_and_path_scoped() {
        for (slot, method, path) in [
            ("tmdb", "GET", "/3/movie/603"),
            ("trakt", "GET", "/movies/trending"),
            ("premiumize", "GET", "/api/cache/check"),
            ("premiumize", "POST", "/api/transfer/directdl"),
            (
                "realdebrid",
                "GET",
                "/rest/1.0/torrents/instantAvailability/abc",
            ),
            ("realdebrid", "POST", "/rest/1.0/torrents/addMagnet"),
            ("realdebrid", "POST", "/rest/1.0/unrestrict/link"),
            ("realdebrid", "DELETE", "/rest/1.0/torrents/delete/XYZ"),
            ("realdebrid", "GET", "/rest/1.0/user"),
        ] {
            assert!(
                credential_route_allowed(slot, method, path).is_ok(),
                "{slot} {method} {path}"
            );
        }
        for (slot, method, path) in [
            ("tmdb", "POST", "/3/movie/603/rating"),
            ("tmdb", "GET", "/4/account"),
            ("premiumize", "GET", "/api/account/info"),
            ("premiumize", "POST", "/api/item/delete"),
            ("premiumize", "GET", "/api/cache/checkout"),
            ("realdebrid", "DELETE", "/rest/1.0/downloads/delete/1"),
            ("realdebrid", "POST", "/rest/1.0/settings/update"),
            ("realdebrid", "GET", "/rest/1.0/userx"),
            ("realdebrid", "GET", "/rest/1.0/torrents/%2e%2e/settings"),
            ("vault", "GET", "/"),
        ] {
            assert!(
                credential_route_allowed(slot, method, path).is_err(),
                "{slot} {method} {path} must be denied"
            );
        }
        let s = secrets();
        let catalog = vec!["catalog".to_string()];
        let rate = Url::parse("https://api.themoviedb.org/3/movie/1/rating").unwrap();
        assert!(credential_injections("tmdb", "POST", &rate, "tmdb", &catalog, &s).is_err());
    }

    /// The host follows no redirect for a credentialed request, so the next
    /// hop is a new request that must earn the credential by itself: origin,
    /// effective port, method and path, in both ABIs.
    #[test]
    fn every_hop_is_bound_to_the_slot_origin_port_method_and_path() {
        let secrets = SecretConfig {
            realdebrid_api_key: Some("rd-secret-token-123456".into()),
            ..Default::default()
        };
        let roles = ["debrid".to_string()];
        let granted = |method: &str, url: &str| {
            let url = Url::parse(url).unwrap();
            let v1 =
                credential_injections("realdebrid", method, &url, "realdebrid", &roles, &secrets);
            let v2 = credential_injections_v2(
                "realdebrid",
                method,
                &url,
                "realdebrid",
                &roles,
                false,
                &secrets,
            );
            assert_eq!(v1.is_ok(), v2.is_ok(), "{method} {url}");
            v1.is_ok()
        };
        for (method, url) in [
            ("GET", "https://api.real-debrid.com/rest/1.0/user"),
            ("GET", "https://API.real-debrid.com:443/rest/1.0/user"),
            (
                "POST",
                "https://api.real-debrid.com/rest/1.0/unrestrict/link",
            ),
        ] {
            assert!(granted(method, url), "{method} {url}");
        }
        for (method, url) in [
            ("GET", "https://api.real-debrid.com:8443/rest/1.0/user"),
            ("GET", "http://api.real-debrid.com/rest/1.0/user"),
            ("GET", "http://api.real-debrid.com:443/rest/1.0/user"),
            ("GET", "https://u:p@api.real-debrid.com/rest/1.0/user"),
            ("GET", "https://real-debrid.com/rest/1.0/user"),
            ("GET", "https://api.real-debrid.com.evil.com/rest/1.0/user"),
            ("DELETE", "https://api.real-debrid.com/rest/1.0/user"),
            ("GET", "https://api.real-debrid.com/rest/1.0/settings"),
            (
                "GET",
                "https://api.real-debrid.com/rest/1.0/torrents/../settings",
            ),
        ] {
            assert!(!granted(method, url), "{method} {url}");
        }
    }

    #[test]
    fn single_label_tld_wildcards_are_rejected() {
        for bad in [
            "*.com",
            "*.org",
            "*.org.",
            "*.",
            "*",
            "*.*",
            "*.*.com",
            "*..com",
            ".example.com",
            "a..b",
        ] {
            assert!(
                !valid_allowed_host_pattern(bad),
                "pattern {bad} must be rejected"
            );
            assert!(
                !host_matches(bad, "evil.com"),
                "{bad} must not match evil.com"
            );
            assert!(
                !host_matches(bad, "sub.evil.org"),
                "{bad} must not match sub.evil.org"
            );
            let allowed = vec![bad.to_string()];
            assert!(
                authorize_url("https://evil.com/x", &allowed).is_err(),
                "{bad}"
            );
            assert!(
                authorize_url("https://sub.evil.org/x", &allowed).is_err(),
                "{bad}"
            );
        }
        assert!(valid_allowed_host_pattern("*.example.com"));
        assert!(valid_allowed_host_pattern("api.themoviedb.org"));
        assert!(host_matches("*.example.com", "api.example.com"));
        assert!(!host_matches("*.example.com", "example.com"));
    }

    #[test]
    fn redaction_covers_media_adapter_secrets() {
        let mut s = SecretConfig::default();
        s.adapters.insert(
            "home-jf".into(),
            crate::AdapterSecret {
                url: "https://davuser:URLPASS99@nas.example.com/dav/SECRETSEGMENT123456/?api_key=QUERYSECRET987654".into(),
                token: Some("jf-token-88776655".into()),
                username: Some("media".into()),
                password: Some("dav-pass/with+chars".into()),
                ..Default::default()
            },
        );
        // Short unparseable URL must not become a global redaction needle.
        s.adapters.insert(
            "broken".into(),
            crate::AdapterSecret {
                url: "video".into(),
                ..Default::default()
            },
        );
        let needles = redaction_needles(&s);
        let values = secret_values(&s);
        let matcher = SecretMatcher::new(&needles, &values);

        // Common username / short unparseable URL must NOT corrupt plugin JSON.
        let catalog_json = r#"{"media_type":"movie","video":false,"user":"admin"}"#;
        assert_eq!(
            redact_string(catalog_json.into(), &needles, &values),
            catalog_json
        );

        let sample = "tok=jf-token-88776655 pw=dav-pass/with+chars \
                      enc=dav-pass%2Fwith%2Bchars seg=SECRETSEGMENT123456 q=QUERYSECRET987654 upw=URLPASS99";
        let scrubbed = redact_string(sample.into(), &needles, &values);
        for secret in [
            "jf-token-88776655",
            "dav-pass/with+chars",
            "dav-pass%2Fwith%2Bchars",
            "SECRETSEGMENT123456",
            "QUERYSECRET987654",
            "URLPASS99",
        ] {
            assert!(!scrubbed.contains(secret), "{secret} leaked in {scrubbed}");
            assert!(
                matcher.contains(secret.as_bytes()),
                "{secret} missing from matcher"
            );
        }
    }
}

#[cfg(test)]
mod any_case_tests {
    use super::*;

    #[test]
    fn a_url_check_finds_a_long_secret_in_any_letter_case() {
        let key = b"RDKEY0123456789abcdefA".to_vec();
        let short = b"Ab3".to_vec();
        let matcher = SecretMatcher::new(&[key.clone(), short.clone()], &[key, short]);
        // Byte for byte, as before.
        assert!(matcher.contains(b"https://cdn.example.net/RDKEY0123456789abcdefA/f.mkv"));
        assert!(!matcher.contains(b"https://rdkey0123456789abcdefa.cdn.example.net/f.mkv"));
        // A URL parser lower-cases the host; the URL check still sees it.
        assert!(matcher.contains_any_case(b"https://rdkey0123456789abcdefa.cdn.example.net/f.mkv"));
        assert!(matcher.contains_any_case(b"https://cdn.example.net/dl/RDKEY0123456789ABCDEFA"));
        // Percent-escapes are read through, in either case.
        assert!(matcher.contains_any_case(b"https://cdn.example.net/dl/%72dkey0123456789abcdefa"));
        // A short secret is only ever matched exactly: `ab3` is a word.
        assert!(matcher.contains_any_case(b"https://cdn.example.net/Ab3/f.mkv"));
        assert!(!matcher.contains_any_case(b"https://cdn.example.net/ab3/f.mkv"));
        assert!(!matcher.contains_any_case(b"https://cdn.example.net/d/XYZ/f.mkv"));
    }

    #[test]
    fn torbox_cdn_policy_accepts_official_cdn_hosts_and_rejects_smuggling() {
        for good in [
            "https://nexus-042.cnam.tb-cdn.io/dld/abc123/Movie.2024.mkv?token=tb-secret-1234567890",
            "https://store-052.weur.tb-cdn.io/dld/xyz/Show.S01E01.mkv?token=tb-key-abcdef&dl=1",
            "https://edge-1.tb-cdn.earth/path/file.mp4?token=abc123",
            "https://edge-1.tb-cdn.cx/path/file.mp4?token=abc123",
            "https://edge-1.tb-cdn.pw/path/file.mp4?token=abc123",
            "https://edge-1.tb-cdn.sh/path/file.mp4?token=abc123",
            "https://edge-1.tb-cdn.st/path/file.mp4?token=abc123",
            "https://edge-1.tb-cdn.to/path/file.mp4?token=abc123",
        ] {
            let parsed = Url::parse(good).unwrap();
            let split = split_torbox_cdn_url(&parsed).expect(good);
            assert!(!split.token.is_empty());
            assert!(!split.scrubbed.as_str().contains(&split.token));
            let rewritten = rewrite_torbox_cdn_token(&parsed, "deadbeef").unwrap();
            assert!(rewritten.as_str().contains("token=deadbeef"));
            assert!(!rewritten.as_str().contains(&split.token));
        }

        for bad in [
            // Not HTTPS or non-443 port
            "http://nexus-042.cnam.tb-cdn.io/f.mkv?token=abc",
            "https://nexus-042.cnam.tb-cdn.io:8443/f.mkv?token=abc",
            // Bare domain, wrong suffix, API host, trailing dot, IP literal
            "https://tb-cdn.io/f.mkv?token=abc",
            "https://evil-tb-cdn.io/f.mkv?token=abc",
            "https://nexus-042.tb-cdn.io.evil.com/f.mkv?token=abc",
            "https://api.torbox.app/v1/api/torrents/requestdl?token=abc",
            "https://nexus-042.cnam.tb-cdn.io./f.mkv?token=abc",
            "https://1.2.3.4/f.mkv?token=abc",
            // Userinfo or fragment
            "https://u:p@nexus-042.cnam.tb-cdn.io/f.mkv?token=abc",
            "https://nexus-042.cnam.tb-cdn.io/f.mkv?token=abc#frag",
            // Missing/empty/duplicate/wrong-case/smuggled query params
            "https://nexus-042.cnam.tb-cdn.io/f.mkv",
            "https://nexus-042.cnam.tb-cdn.io/f.mkv?token=",
            "https://nexus-042.cnam.tb-cdn.io/f.mkv?TOKEN=abc",
            "https://nexus-042.cnam.tb-cdn.io/f.mkv?token=a&token=b",
            "https://nexus-042.cnam.tb-cdn.io/f.mkv?token=a&api_key=b",
            "https://nexus-042.cnam.tb-cdn.io/f.mkv?token=a;api_key=b",
            "https://nexus-042.cnam.tb-cdn.io/f.mkv?%74oken=abc",
        ] {
            let parsed = Url::parse(bad).unwrap();
            assert!(
                split_torbox_cdn_url(&parsed).is_none(),
                "should reject {bad}"
            );
        }
    }

    #[test]
    fn non_torbox_secret_check_allows_torbox_and_own_addon_only() {
        let mut secrets = SecretConfig {
            realdebrid_api_key: Some("rd-secret-0123456789".into()),
            ..Default::default()
        };
        secrets
            .extra_slots
            .insert("torbox".into(), "tb-secret-0123456789".into());
        secrets.addons.insert(
            "aio".into(),
            crate::AddonSecret {
                url: "https://aio.example.com/OWNADDONSECRET123456/manifest.json".into(),
                ..Default::default()
            },
        );
        secrets.addons.insert(
            "other".into(),
            crate::AddonSecret {
                url: "https://other.example.com/OTHERADDONSECRET9999/manifest.json".into(),
                ..Default::default()
            },
        );

        assert!(!non_torbox_secret_matches(
            &secrets,
            Some("aio"),
            "tb-secret-0123456789"
        ));
        assert!(!non_torbox_secret_matches(
            &secrets,
            Some("aio"),
            "OWNADDONSECRET123456"
        ));
        assert!(non_torbox_secret_matches(
            &secrets,
            Some("aio"),
            "rd-secret-0123456789"
        ));
        assert!(non_torbox_secret_matches(
            &secrets,
            Some("aio"),
            "OTHERADDONSECRET9999"
        ));
    }
}
