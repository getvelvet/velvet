//! Capability policy for the `velvet:provider/http` host import:
//! per-plugin host allowlists, SSRF guards, credential-slot injection, and
//! response redaction. Everything here is pure and unit-tested.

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
        return Err(format!("scheme '{}' denied: only https is permitted", url.scheme()));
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
    if !allowed_hosts.iter().any(|pattern| host_matches(pattern, &host)) {
        return Err(format!("host '{host}' is not in this plugin's allowlist"));
    }
    Ok(url)
}

pub(crate) fn host_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    if let Some(base) = pattern.strip_prefix("*.") {
        host.len() > base.len() + 1 && host.ends_with(base) && host.as_bytes()[host.len() - base.len() - 1] == b'.'
    } else {
        !pattern.is_empty() && pattern == host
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

/// Resolve the credential injections for `slot` on a request to `url` made by
/// a plugin holding `roles`. Denies unknown slots, slots used against any host
/// other than the slot's own domains, and slots outside the plugin's role.
pub(crate) fn credential_injections(
    slot: &str,
    method: &str,
    url: &Url,
    roles: &[String],
    secrets: &SecretConfig,
) -> Result<Vec<Injection>, String> {
    let spec = KNOWN_SLOTS
        .iter()
        .find(|s| s.name == slot)
        .ok_or_else(|| format!("unknown auth slot '{slot}'"))?;
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if !spec.domains.iter().any(|d| *d == host) {
        return Err(format!("auth slot '{slot}' is not permitted for host '{host}'"));
    }
    let allowed_roles = if spec.role == "catalog" {
        CATALOG_ROLES
    } else {
        DEBRID_ROLES
    };
    if !roles.iter().any(|r| allowed_roles.contains(&r.as_str())) {
        return Err(format!(
            "auth slot '{slot}' requires one of roles {:?}; plugin has {:?}",
            allowed_roles, roles
        ));
    }
    credential_route_allowed(slot, method, url.path())?;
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
        "mdblist" | "premiumize" | "alldebrid" => vec![Injection::Query { key: "apikey", value: secret }],
        _ => vec![Injection::Header { name: "authorization", value: format!("Bearer {secret}") }],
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
            ("GET", &["/api/cache/check", "/api/transfer/directdl", "/api/item/details"]),
            ("POST", &["/api/cache/check", "/api/transfer/directdl", "/api/item/details"]),
        ],
    ),
    (
        "realdebrid",
        &[
            ("GET", &["/rest/1.0/torrents/", "/rest/1.0/unrestrict/link", "/rest/1.0/user"]),
            ("POST", &["/rest/1.0/torrents/", "/rest/1.0/unrestrict/link", "/rest/1.0/user"]),
            // The stock plugin cleans up the torrent it just added on failure.
            ("DELETE", &["/rest/1.0/torrents/delete/"]),
        ],
    ),
    ("torbox", &[("GET", &["/v1/api/"]), ("POST", &["/v1/api/"])]),
    ("alldebrid", &[("GET", &["/v4/"]), ("POST", &["/v4/"])]),
];

pub(crate) fn credential_route_allowed(slot: &str, method: &str, path: &str) -> Result<(), String> {
    let lower = path.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") || path.contains('\\') {
        return Err(format!("auth slot '{slot}' denied: encoded path separators are not permitted"));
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
                        || path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
                }
            })
    });
    if allowed {
        Ok(())
    } else {
        Err(format!("auth slot '{slot}' does not permit {method} {path}"))
    }
}

/// Apply injections to the outbound URL/headers, replacing any same-named
/// values the plugin tried to supply itself.
pub(crate) fn apply_injections(url: &mut Url, headers: &mut Vec<(String, String)>, injections: Vec<Injection>) {
    for inj in injections {
        match inj {
            Injection::Query { key, value } => {
                let kept: Vec<(String, String)> = url
                    .query_pairs()
                    .filter(|(k, _)| k != key)
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                url.query_pairs_mut().clear().extend_pairs(kept).append_pair(key, &value);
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
        "host" | "connection" | "content-length" | "transfer-encoding" | "te" | "upgrade"
            | "proxy-authorization" | "proxy-connection" | "keep-alive" | "cookie"
    ) && !n.is_empty()
}

/// Every configured secret (plus its percent-encoded form) that must never be
/// reflected back into plugin memory, including custom addon URLs and their
/// secret paths.
pub(crate) fn redaction_needles(secrets: &SecretConfig) -> Vec<Vec<u8>> {
    let addon_values = crate::addons::redaction_values(&secrets.addons);
    let mut values: Vec<&str> = [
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
    .map(str::trim)
    .filter(|v| v.len() >= 4)
    .collect();
    values.sort();
    values.dedup();
    let mut needles = Vec::new();
    for v in values {
        needles.push(v.as_bytes().to_vec());
        let encoded: String = url::form_urlencoded::byte_serialize(v.as_bytes()).collect();
        if encoded != v {
            needles.push(encoded.into_bytes());
        }
    }
    // Longest first so a secret containing another is fully replaced.
    needles.sort_by_key(|n| std::cmp::Reverse(n.len()));
    needles
}

pub(crate) const REDACTED: &[u8] = b"[redacted]";

/// Replace every occurrence of each needle (in order, longest first) with
/// [`REDACTED`]. Zero-copy when no needle occurs: the input buffer is handed
/// back untouched, so the common case (no secret echoed) costs one SIMD
/// substring scan per needle and no allocation.
pub(crate) fn redact_owned(mut data: Vec<u8>, needles: &[Vec<u8>]) -> Vec<u8> {
    for needle in needles {
        if needle.is_empty() || data.len() < needle.len() {
            continue;
        }
        let finder = memchr::memmem::Finder::new(needle);
        let Some(first) = finder.find(&data) else { continue };
        let mut out = Vec::with_capacity(data.len());
        let mut pos = 0;
        let mut at = first;
        loop {
            out.extend_from_slice(&data[pos..at]);
            out.extend_from_slice(REDACTED);
            pos = at + needle.len();
            match finder.find(&data[pos..]) {
                Some(next) => at = pos + next,
                None => break,
            }
        }
        out.extend_from_slice(&data[pos..]);
        data = out;
    }
    data
}

/// [`redact_owned`] for strings: returns the input `String` itself (no copy)
/// when nothing matched.
pub(crate) fn redact_string(s: String, needles: &[Vec<u8>]) -> String {
    if !needles.iter().any(|n| !n.is_empty() && memchr::memmem::find(s.as_bytes(), n).is_some()) {
        return s;
    }
    match String::from_utf8(redact_owned(s.into_bytes(), needles)) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }
}

pub(crate) fn redact_str(s: &str, needles: &[Vec<u8>]) -> String {
    redact_string(s.to_string(), needles)
}

#[cfg(test)]
mod tests {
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
        assert!(authorize_url("https://strem.fun/", &a).is_err(), "wildcard must not match apex");
        assert!(authorize_url("https://evilstrem.fun/", &a).is_err());
        assert!(authorize_url("https://api.themoviedb.org.evil.com/", &a).is_err());
        assert!(authorize_url("https://evil.com/", &a).is_err());
    }

    #[test]
    fn ssrf_guards() {
        let a = allow(&["localhost", "127.0.0.1", "api.themoviedb.org", "printer.local"]);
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
            credential_injections("tmdb", "GET", &tmdb, &catalog, &s).unwrap(),
            vec![Injection::Query { key: "api_key", value: "tmdbkey0123456789".into() }]
        );
        assert!(credential_injections("tmdb", "GET", &other, &catalog, &s).is_err());
        assert!(credential_injections("tmdb", "GET", &tmdb, &debrid, &s).is_err());
        assert!(credential_injections("realdebrid", "GET", &rd, &catalog, &s).is_err());
        assert!(credential_injections("nope", "GET", &tmdb, &catalog, &s).is_err());
        let unconfigured = SecretConfig::default();
        assert!(credential_injections("tmdb", "GET", &tmdb, &catalog, &unconfigured).is_err());
    }

    #[test]
    fn slot_injection_shapes() {
        let mut s = secrets();
        s.tmdb_api_key = Some("eyJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJ4In0.sig".into());
        let catalog = vec!["catalog".to_string()];
        let tmdb = Url::parse("https://api.themoviedb.org/3/movie/1").unwrap();
        assert!(matches!(
            &credential_injections("tmdb", "GET", &tmdb, &catalog, &s).unwrap()[0],
            Injection::Header { name: "authorization", value } if value.starts_with("Bearer eyJ")
        ));
        let trakt = Url::parse("https://api.trakt.tv/movies/trending").unwrap();
        let inj = credential_injections("trakt", "GET", &trakt, &catalog, &s).unwrap();
        assert!(inj.contains(&Injection::Header { name: "trakt-api-key", value: "traktclient42".into() }));
        assert!(inj.contains(&Injection::Header { name: "trakt-api-version", value: "2".into() }));
        let mdb = Url::parse("https://mdblist.com/api/").unwrap();
        assert!(credential_injections("mdblist", "GET", &mdb, &catalog, &s).is_ok());
    }

    #[test]
    fn injection_replaces_plugin_supplied_values() {
        let mut url = Url::parse("https://www.premiumize.me/api/cache/check?items%5B%5D=a&apikey=forged").unwrap();
        let mut headers = vec![("Authorization".to_string(), "forged".to_string())];
        apply_injections(
            &mut url,
            &mut headers,
            vec![
                Injection::Query { key: "apikey", value: "real".into() },
                Injection::Header { name: "authorization", value: "Bearer real".into() },
            ],
        );
        let pairs: Vec<_> = url.query_pairs().into_owned().collect();
        assert_eq!(pairs, vec![("items[]".into(), "a".into()), ("apikey".into(), "real".into())]);
        assert_eq!(headers, vec![("authorization".to_string(), "Bearer real".to_string())]);
    }

    #[test]
    fn redaction_is_zero_copy_when_no_secret_matches() {
        let needles = redaction_needles(&secrets());
        let body = b"{\"results\":[1,2,3],\"note\":\"nothing secret here\"}".repeat(200);
        let ptr = body.as_ptr();
        let out = redact_owned(body, &needles);
        assert_eq!(out.as_ptr(), ptr, "unmatched body must be returned without copying");
        let header = String::from("application/json");
        let hptr = header.as_ptr();
        let out = redact_string(header, &needles);
        assert_eq!((out.as_str(), out.as_ptr()), ("application/json", hptr));
        // Matches are still replaced (repeated, adjacent, at both ends).
        let out = redact_owned(b"rd-secretxrd-secretrd-secret".to_vec(), &needles);
        assert_eq!(out, b"[redacted]x[redacted][redacted]");
        assert_eq!(redact_str("tmdbkey0123456789", &needles), "[redacted]");
        assert!(redact_owned(Vec::new(), &needles).is_empty());
    }

    #[test]
    fn redaction_scrubs_raw_and_encoded_secrets() {
        let s = SecretConfig { premiumize_api_key: Some("abc def/123".into()), ..Default::default() };
        let needles = redaction_needles(&s);
        let out = redact_str("echo abc def/123 and abc+def%2F123 end", &needles);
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
        let out = redact_str("see https://aio.example.com/stremio/u-1/SECRETBLOB/stream/x and /stremio/u-1/SECRETBLOB", &needles);
        assert!(!out.contains("SECRETBLOB"), "{out}");
    }

    #[test]
    fn credentialed_routes_are_method_and_path_scoped() {
        for (slot, method, path) in [
            ("tmdb", "GET", "/3/movie/603"),
            ("trakt", "GET", "/movies/trending"),
            ("premiumize", "GET", "/api/cache/check"),
            ("premiumize", "POST", "/api/transfer/directdl"),
            ("realdebrid", "GET", "/rest/1.0/torrents/instantAvailability/abc"),
            ("realdebrid", "POST", "/rest/1.0/torrents/addMagnet"),
            ("realdebrid", "POST", "/rest/1.0/unrestrict/link"),
            ("realdebrid", "DELETE", "/rest/1.0/torrents/delete/XYZ"),
            ("realdebrid", "GET", "/rest/1.0/user"),
        ] {
            assert!(credential_route_allowed(slot, method, path).is_ok(), "{slot} {method} {path}");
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
            assert!(credential_route_allowed(slot, method, path).is_err(), "{slot} {method} {path} must be denied");
        }
        let s = secrets();
        let catalog = vec!["catalog".to_string()];
        let rate = Url::parse("https://api.themoviedb.org/3/movie/1/rating").unwrap();
        assert!(credential_injections("tmdb", "POST", &rate, &catalog, &s).is_err());
    }
}
