//! Secret configuration model for user-configured media-server adapters
//! (`[adapters.<id>]` in `secrets.toml` and `VELVET_ADAPTER_<ID>_*` env vars).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;
use velvet_proto::AdapterKind;

use crate::addons::{NetworkScope, is_reserved_addon_id, valid_addon_id};

/// Maximum number of configured media-server adapters.
pub const MAX_ADAPTERS: usize = 16;
pub const DEFAULT_ADAPTER_TIMEOUT_MS: u64 = 10_000;
pub const MIN_ADAPTER_TIMEOUT_MS: u64 = 500;
pub const MAX_ADAPTER_TIMEOUT_MS: u64 = 30_000;

/// Reserved adapter IDs that cannot collide with built-in sources or routes.
const RESERVED_ADAPTER_IDS: &[&str] = &[
    "local", "media", "art", "subs", "revoke", "sync", "validate", "jellyfin", "plex", "webdav",
    "adapter", "adapters",
];

/// Validate an adapter ID using the same strict slug grammar as addons
/// (`1..=32` lowercase ASCII alphanumerics and dashes, leading alnum).
pub fn valid_adapter_id(id: &str) -> bool {
    valid_addon_id(id)
}

/// True when `id` collides with a reserved route/provider name.
pub fn is_reserved_adapter_id(id: &str) -> bool {
    RESERVED_ADAPTER_IDS.contains(&id) || is_reserved_addon_id(id)
}

/// Clamp or default an adapter timeout in milliseconds.
pub fn adapter_timeout_ms(raw: Option<u64>) -> u64 {
    raw.map_or(DEFAULT_ADAPTER_TIMEOUT_MS, |ms| {
        ms.clamp(MIN_ADAPTER_TIMEOUT_MS, MAX_ADAPTER_TIMEOUT_MS)
    })
}

fn default_true() -> bool {
    true
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_true(value: &bool) -> bool {
    *value
}

/// One user-configured media-server adapter stored in `secrets.toml`
/// (`[adapters.<id>]`).
///
/// Custom `Debug` redacts all sensitive fields (`url`, `token`, `username`,
/// `password`, `user_id`, `server_id`, `preserved_toml`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterSecret {
    pub kind: AdapterKind,
    /// Base URL (secret: WebDAV roots or reverse-proxy paths may carry private info).
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Jellyfin API key / access token, Plex `X-Plex-Token`, or WebDAV Bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// WebDAV Basic username (never persisted for Jellyfin/Plex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// WebDAV Basic password (never persisted for Jellyfin/Plex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Jellyfin user ID (resolved at setup or configured explicitly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// TOFU-pinned upstream server identity (`ServerId` / `machineIdentifier`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    /// Optional list of library names/keys to include (empty = all video libraries).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub libraries: Vec<String>,
    /// Libraries (names/keys) that get a Library tab of their own. Only decides
    /// where titles are shown, never what is synced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tab_libraries: Vec<String>,
    /// Host-only opt-in: allow plain HTTP and LAN/loopback/Tailscale/ULA addresses.
    /// Never settable through the standard HTTP setup API.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_private_network: bool,
    /// Opt-in outbound watch-state scrobble back to Jellyfin/Plex (default false).
    #[serde(default, skip_serializing_if = "is_false")]
    pub sync_watch_state: bool,
    /// Opt-in monotonic inbound watch-state import during sync (default false).
    #[serde(default, skip_serializing_if = "is_false")]
    pub import_watch_state: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// Came from `VELVET_ADAPTER_*` environment variables; never persisted.
    #[serde(skip)]
    pub from_env: bool,
    /// Configuration problem found while loading (fixed text, never secret values).
    #[serde(skip)]
    pub problem: Option<String>,
    /// Original TOML value for a malformed hand-edited entry so unrelated writes
    /// preserve it verbatim without data loss.
    #[serde(skip)]
    pub preserved_toml: Option<String>,
}

impl Default for AdapterSecret {
    fn default() -> Self {
        Self {
            kind: AdapterKind::Jellyfin,
            url: String::new(),
            name: None,
            token: None,
            username: None,
            password: None,
            user_id: None,
            server_id: None,
            libraries: Vec::new(),
            tab_libraries: Vec::new(),
            allow_private_network: false,
            sync_watch_state: false,
            import_watch_state: false,
            timeout_ms: None,
            enabled: true,
            from_env: false,
            problem: None,
            preserved_toml: None,
        }
    }
}

impl std::fmt::Debug for AdapterSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdapterSecret")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("allow_private_network", &self.allow_private_network)
            .field("sync_watch_state", &self.sync_watch_state)
            .field("import_watch_state", &self.import_watch_state)
            .field("timeout_ms", &self.timeout_ms)
            .field("enabled", &self.enabled)
            .field("from_env", &self.from_env)
            .field("has_credentials", &self.signed_in())
            .field("problem", &self.problem)
            .finish_non_exhaustive()
    }
}

impl AdapterSecret {
    pub fn scope(&self) -> NetworkScope {
        if self.allow_private_network {
            NetworkScope::PrivateOptIn
        } else {
            NetworkScope::Public
        }
    }

    /// True when at least one credential (token or username/password) is configured.
    pub fn signed_in(&self) -> bool {
        self.token.as_deref().is_some_and(|t| !t.trim().is_empty())
            || self
                .password
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty())
            || self
                .username
                .as_deref()
                .is_some_and(|u| !u.trim().is_empty())
    }

    /// Only the brain host may modify env-sourced, private-network, or malformed entries.
    pub fn managed_on_host(&self) -> bool {
        self.from_env
            || self.allow_private_network
            || self.preserved_toml.is_some()
            || self.problem.is_some()
    }

    /// Stable SHA-256 fingerprint over every configuration & credential field
    /// so reloads detect changes and bump the adapter's ticket generation.
    /// `tab_libraries` is no part of it: moving a tab must not stop what plays.
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(b"velvet/adapter-fp/v1\0");
        h.update(self.kind.as_str().as_bytes());
        h.update([0]);
        h.update(self.url.as_bytes());
        h.update([0]);
        for opt in [
            &self.name,
            &self.token,
            &self.username,
            &self.password,
            &self.user_id,
            &self.server_id,
            &self.problem,
        ] {
            if let Some(v) = opt {
                h.update([1]);
                h.update(v.as_bytes());
            } else {
                h.update([0]);
            }
            h.update([0]);
        }
        for lib in &self.libraries {
            h.update(lib.as_bytes());
            h.update([0]);
        }
        h.update([
            u8::from(self.allow_private_network),
            u8::from(self.sync_watch_state),
            u8::from(self.import_watch_state),
            u8::from(self.enabled),
            u8::from(self.from_env),
        ]);
        h.update(adapter_timeout_ms(self.timeout_ms).to_be_bytes());
        h.finalize().into()
    }
}

/// Sensitive values from configured media-server adapters to scrub from plugin
/// responses and error strings.
///
/// Deliberately excludes bare `username` (often common short words like `"media"`
/// or `"admin"` that would corrupt unrelated catalog JSON across all plugins).
pub(crate) fn redaction_values(adapters: &BTreeMap<String, AdapterSecret>) -> Vec<String> {
    let mut values = Vec::new();
    for secret in adapters.values() {
        for field in [secret.token.as_deref(), secret.password.as_deref()]
            .into_iter()
            .flatten()
        {
            let trimmed = field.trim();
            if !trimmed.is_empty() {
                values.push(trimmed.to_string());
            }
        }
        let raw_url = secret.url.trim();
        if raw_url.is_empty() {
            continue;
        }
        match Url::parse(raw_url) {
            Ok(parsed) => {
                values.push(raw_url.to_string());
                let trimmed_slash = raw_url.trim_end_matches('/');
                if trimmed_slash != raw_url && !trimmed_slash.is_empty() {
                    values.push(trimmed_slash.to_string());
                }
                if let Some(pw) = parsed.password().filter(|p| !p.is_empty()) {
                    values.push(pw.to_string());
                }
                for seg in parsed.path().split('/').filter(|s| s.len() >= 16) {
                    values.push(seg.to_string());
                }
                for (_, val) in parsed.query_pairs() {
                    if val.len() >= 16 {
                        values.push(val.into_owned());
                    }
                }
            }
            // Mirror `addons::redaction_values`: only redact unparseable URLs
            // when long enough to avoid common short words.
            Err(_) if raw_url.len() >= 16 => values.push(raw_url.to_string()),
            Err(_) => {}
        }
    }
    values
}
