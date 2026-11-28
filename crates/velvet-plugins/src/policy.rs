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
    if is_local_name(&host) {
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

fn is_local_name(host: &str) -> bool {
    !host.contains('.')
        || host == "localhost"
        || [".localhost", ".local", ".internal", ".lan", ".home.arpa", ".localdomain"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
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

struct SlotSpec {
    name: &'static str,
    domains: &'static [&'static str],
    /// The plugin must hold at least one of these (world-derived) roles.
    roles: &'static [&'static str],
}

const CATALOG_ROLES: &[&str] = &["catalog", "metadata"];
const DEBRID_ROLES: &[&str] = &["debrid"];

const SLOTS: &[SlotSpec] = &[
    SlotSpec { name: "tmdb", domains: &["api.themoviedb.org"], roles: CATALOG_ROLES },
    SlotSpec { name: "trakt", domains: &["api.trakt.tv"], roles: CATALOG_ROLES },
    SlotSpec { name: "mdblist", domains: &["api.mdblist.com", "mdblist.com"], roles: CATALOG_ROLES },
    SlotSpec { name: "premiumize", domains: &["www.premiumize.me"], roles: DEBRID_ROLES },
    SlotSpec { name: "realdebrid", domains: &["api.real-debrid.com"], roles: DEBRID_ROLES },
    SlotSpec { name: "torbox", domains: &["api.torbox.app"], roles: DEBRID_ROLES },
    SlotSpec { name: "alldebrid", domains: &["api.alldebrid.com"], roles: DEBRID_ROLES },
];

/// True when `name` is a host-known credential slot.
pub(crate) fn is_known_slot(name: &str) -> bool {
    SLOTS.iter().any(|s| s.name == name)
}

pub(crate) fn secret_for_slot<'a>(slot: &str, secrets: &'a SecretConfig) -> Option<&'a str> {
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
pub(crate) fn looks_like_jwt(value: &str) -> bool {
    value.starts_with("eyJ") && value.matches('.').count() == 2
}

/// Resolve the credential injections for `slot` on a request to `url` made by
/// a plugin holding `roles`. Denies unknown slots, slots used against any host
/// other than the slot's own domains, and slots outside the plugin's role.
pub(crate) fn credential_injections(
    slot: &str,
    url: &Url,
    roles: &[String],
    secrets: &SecretConfig,
) -> Result<Vec<Injection>, String> {
    let spec = SLOTS
        .iter()
        .find(|s| s.name == slot)
        .ok_or_else(|| format!("unknown auth slot '{slot}'"))?;
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if !spec.domains.iter().any(|d| *d == host) {
        return Err(format!("auth slot '{slot}' is not permitted for host '{host}'"));
    }
    if !roles.iter().any(|r| spec.roles.contains(&r.as_str())) {
        return Err(format!(
            "auth slot '{slot}' requires one of roles {:?}; plugin has {:?}",
            spec.roles, roles
        ));
    }
    let secret = secret_for_slot(slot, secrets)
        .ok_or_else(|| format!("credential for auth slot '{slot}' is not configured"))?
        .to_string();
    Ok(match slot {
        "tmdb" if looks_like_jwt(&secret) => vec![Injection::Header {
            name: "authorization",
            value: format!("Bearer {secret}"),
        }],
        "tmdb" => vec![Injection::Query { key: "api_key", value: secret }],
        "trakt" => vec![
            Injection::Header { name: "trakt-api-key", value: secret },
            Injection::Header { name: "trakt-api-version", value: "2".into() },
        ],
        "premiumize" if secret.len() >= 32 => vec![Injection::Header {
            name: "authorization",
            value: format!("Bearer {secret}"),
        }],
        "mdblist" | "premiumize" | "alldebrid" => vec![Injection::Query { key: "apikey", value: secret }],
        _ => vec![Injection::Header { name: "authorization", value: format!("Bearer {secret}") }],
    })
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
/// reflected back into plugin memory.
pub(crate) fn redaction_needles(secrets: &SecretConfig) -> Vec<Vec<u8>> {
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

pub(crate) fn redact_bytes(data: &[u8], needles: &[Vec<u8>]) -> Vec<u8> {
    let mut out = data.to_vec();
    for needle in needles {
        if needle.is_empty() || out.len() < needle.len() {
            continue;
        }
        let mut result = Vec::with_capacity(out.len());
        let mut i = 0;
        let mut changed = false;
        while i < out.len() {
            if out.len() - i >= needle.len() && &out[i..i + needle.len()] == needle.as_slice() {
                result.extend_from_slice(REDACTED);
                i += needle.len();
                changed = true;
            } else {
                result.push(out[i]);
                i += 1;
            }
        }
        if changed {
            out = result;
        }
    }
    out
}

pub(crate) fn redact_str(s: &str, needles: &[Vec<u8>]) -> String {
    String::from_utf8_lossy(&redact_bytes(s.as_bytes(), needles)).into_owned()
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
            credential_injections("tmdb", &tmdb, &catalog, &s).unwrap(),
            vec![Injection::Query { key: "api_key", value: "tmdbkey0123456789".into() }]
        );
        assert!(credential_injections("tmdb", &other, &catalog, &s).is_err());
        assert!(credential_injections("tmdb", &tmdb, &debrid, &s).is_err());
        assert!(credential_injections("realdebrid", &rd, &catalog, &s).is_err());
        assert!(credential_injections("nope", &tmdb, &catalog, &s).is_err());
        let unconfigured = SecretConfig::default();
        assert!(credential_injections("tmdb", &tmdb, &catalog, &unconfigured).is_err());
    }

    #[test]
    fn slot_injection_shapes() {
        let mut s = secrets();
        s.tmdb_api_key = Some("eyJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJ4In0.sig".into());
        let catalog = vec!["catalog".to_string()];
        let tmdb = Url::parse("https://api.themoviedb.org/3/movie/1").unwrap();
        assert!(matches!(
            &credential_injections("tmdb", &tmdb, &catalog, &s).unwrap()[0],
            Injection::Header { name: "authorization", value } if value.starts_with("Bearer eyJ")
        ));
        let trakt = Url::parse("https://api.trakt.tv/movies/trending").unwrap();
        let inj = credential_injections("trakt", &trakt, &catalog, &s).unwrap();
        assert!(inj.contains(&Injection::Header { name: "trakt-api-key", value: "traktclient42".into() }));
        assert!(inj.contains(&Injection::Header { name: "trakt-api-version", value: "2".into() }));
        let mdb = Url::parse("https://mdblist.com/api/").unwrap();
        assert!(credential_injections("mdblist", &mdb, &catalog, &s).is_ok());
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
    fn redaction_scrubs_raw_and_encoded_secrets() {
        let s = SecretConfig { premiumize_api_key: Some("abc def/123".into()), ..Default::default() };
        let needles = redaction_needles(&s);
        let out = redact_str("echo abc def/123 and abc+def%2F123 end", &needles);
        assert_eq!(out, "echo [redacted] and [redacted] end");
    }
}
