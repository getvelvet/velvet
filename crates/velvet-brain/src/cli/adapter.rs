//! `velvet-brain adapter list|add|remove|test|sync`: manage Jellyfin, Plex,
//! and WebDAV media-server adapters in the local `secrets.toml`.
//!
//! The brain host operator is trusted, so this is where `allow_private_network`
//! (LAN/self-hosted NAS servers) is enabled. Credentials (API tokens / passwords)
//! are NEVER accepted as command-line arguments: they are read from stdin (with
//! terminal echo disabled on a TTY) so they never appear in `ps` or shell history.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use reqwest::Method;
use serde_json::json;
use url::Url;
use velvet_plugins::{
    AdapterSecret, MAX_ADAPTER_TIMEOUT_MS, MIN_ADAPTER_TIMEOUT_MS, NetworkScope,
    is_reserved_adapter_id, sanitize_label, valid_adapter_id,
};
use velvet_proto::{AdapterInfo, AdapterKind, AdapterSyncReceipt, ProviderStatus};

use super::stdin_secret;
use super::{BrainClient, Output, local_url, response_json};
use crate::adapters::{self, AdapterHttp, AdapterUrl, adapter_impl};
use crate::config::{self, BrainConfig, CliOptions};

const MAX_CRED_INPUT: u64 = 8 * 1024;

pub struct AddOptions {
    pub id: String,
    pub kind: AdapterKind,
    pub url: String,
    pub name: Option<String>,
    pub username: Option<String>,
    pub user_id: Option<String>,
    pub allow_private_network: bool,
    pub sync_watch_state: bool,
    pub import_watch_state: bool,
    pub tab_libraries: Vec<String>,
    pub timeout_ms: Option<u64>,
    pub validate: bool,
}

pub(super) fn checked_id(raw: &str) -> Result<String> {
    if !valid_adapter_id(raw) {
        bail!(
            "adapter id must be 1-32 lowercase letters, digits, or dashes, starting with a letter or digit"
        );
    }
    if is_reserved_adapter_id(raw) {
        bail!("adapter id is reserved; choose another id");
    }
    Ok(raw.to_owned())
}

pub(super) fn checked_kind(raw: &str) -> Result<AdapterKind> {
    AdapterKind::parse(raw).ok_or_else(|| anyhow!("--kind must be one of: jellyfin, plex, webdav"))
}

pub(super) fn checked_timeout(raw: &str) -> Result<u64> {
    raw.parse::<u64>()
        .ok()
        .filter(|ms| (MIN_ADAPTER_TIMEOUT_MS..=MAX_ADAPTER_TIMEOUT_MS).contains(ms))
        .with_context(|| {
            format!(
                "--timeout-ms must be between {MIN_ADAPTER_TIMEOUT_MS} and {MAX_ADAPTER_TIMEOUT_MS}"
            )
        })
}

fn human_listing(items: &[AdapterInfo]) -> String {
    if items.is_empty() {
        return "No media-server adapters configured.".into();
    }
    let mut lines = Vec::with_capacity(items.len());
    for a in items {
        let mut flags = Vec::new();
        if a.private_network {
            flags.push("lan");
        }
        if a.from_env {
            flags.push("env");
        }
        if a.sync_watch_state {
            flags.push("scrobble");
        }
        if !a.enabled {
            flags.push("disabled");
        }
        let flags = if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(", "))
        };
        let status = serde_json::to_value(a.status)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let mut line = format!(
            "{}  ({})  {}  {}{}  {}",
            a.id,
            a.kind.display_name(),
            a.name,
            a.origin.as_deref().unwrap_or("(invalid URL)"),
            flags,
            status
        );
        if let Some(problem) = &a.problem {
            line.push_str(&format!("  ({problem})"));
        }
        lines.push(line);
    }
    lines.join("\n")
}

pub(super) async fn list(cli: &CliOptions, probe: bool) -> Result<Output> {
    let config = config::load_client_brain(cli)?;
    let secrets = config::inspect_secrets(&config.secrets_path)?;
    let mut items = adapters::describe_adapters(&secrets.adapters);
    if probe {
        let http = AdapterHttp::new()?;
        for item in &mut items {
            if let Some(secret) = secrets.adapters.get(&item.id)
                && secret.enabled
                && secret.problem.is_none()
                && item.status != ProviderStatus::Invalid
            {
                let device_id = format!("velvet-cli-{}", item.id);
                match adapter_impl(secret.kind)
                    .probe(&http, secret, &device_id)
                    .await
                {
                    Ok(res) => {
                        item.status = ProviderStatus::Ok;
                        item.server_version = res.server_version;
                        if !res.libraries.is_empty() {
                            item.libraries = res.libraries;
                        }
                    }
                    Err(err) => {
                        item.status = err.provider_status();
                        item.problem = Some(err.to_string());
                    }
                }
            }
        }
    }
    let failed = items.iter().any(|a| {
        a.status == ProviderStatus::Invalid || (probe && a.status == ProviderStatus::Unreachable)
    });
    let human = human_listing(&items);
    Ok(Output::new(json!({
        "secrets_path": config.secrets_path,
        "adapters": items,
    }))?
    .human(human)
    .failed(failed))
}

async fn read_secret_from_stdin(prompt: &str, required: bool) -> Result<Option<String>> {
    let empty_error = required.then_some("no credential supplied on stdin");
    let value = stdin_secret::read_secret_from_stdin(prompt, MAX_CRED_INPUT, empty_error).await?;
    if let Some(ref trimmed) = value
        && trimmed.chars().any(char::is_control)
    {
        bail!("credential contains control characters");
    }
    Ok(value)
}

async fn reload_local_brain(config: &BrainConfig) -> bool {
    let Ok(client) = BrainClient::new(local_url(config), Some(config)) else {
        return false;
    };
    client
        .request(Method::POST, "/api/v1/admin/reload")
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
}

pub(super) async fn add(cli: &CliOptions, options: AddOptions) -> Result<Output> {
    let config = config::load_client_brain(cli)?;
    let scope = if options.allow_private_network {
        NetworkScope::PrivateOptIn
    } else {
        NetworkScope::Public
    };
    if options.kind == AdapterKind::Webdav && options.sync_watch_state {
        bail!("WebDAV adapters do not support --sync-watch-state");
    }
    if !options.tab_libraries.is_empty() && !crate::library::has_library_tabs(options.kind) {
        bail!("only the libraries of Jellyfin and Plex can have a tab; leave out --tab-libraries");
    }
    let parsed_url = AdapterUrl::parse(&options.url, scope).map_err(|err| match err {
        adapters::AdapterError::Blocked => anyhow!(
            "adapter URL points to a private or local network; pass --allow-private-network for LAN servers"
        ),
        other => anyhow!("{other}"),
    })?;

    let prompt = match options.kind {
        AdapterKind::Jellyfin => "Jellyfin API key / access token (input hidden): ",
        AdapterKind::Plex => "Plex X-Plex-Token (input hidden): ",
        AdapterKind::Webdav if options.username.is_some() => "WebDAV password (input hidden): ",
        AdapterKind::Webdav => {
            "WebDAV Bearer token (leave blank if unauthenticated, input hidden): "
        }
    };
    let cred_required = options.kind != AdapterKind::Webdav;
    let secret_val = read_secret_from_stdin(prompt, cred_required).await?;

    let has_username = options.username.is_some();
    let mut adapter = AdapterSecret {
        kind: options.kind,
        url: options.url.trim().to_owned(),
        name: options.name.as_deref().and_then(sanitize_label),
        token: if options.kind == AdapterKind::Webdav && has_username {
            None
        } else {
            secret_val.clone()
        },
        username: if options.kind == AdapterKind::Webdav {
            options.username
        } else {
            None
        },
        password: if options.kind == AdapterKind::Webdav && has_username {
            secret_val
        } else {
            None
        },
        user_id: options.user_id,
        allow_private_network: options.allow_private_network,
        sync_watch_state: options.sync_watch_state,
        import_watch_state: options.import_watch_state,
        tab_libraries: options.tab_libraries,
        timeout_ms: options.timeout_ms,
        enabled: true,
        ..Default::default()
    };

    let mut warnings: Vec<String> = Vec::new();
    if parsed_url.scheme() == "http" && (adapter.token.is_some() || adapter.password.is_some()) {
        warnings
            .push("Warning: adapter credentials will be sent over plain HTTP on your LAN.".into());
    }

    let mut validated = None;
    if options.validate {
        let http = AdapterHttp::new()?;
        let device_id = format!("velvet-cli-{}", options.id);
        let probe = adapter_impl(adapter.kind)
            .probe(&http, &adapter, &device_id)
            .await
            .map_err(|err| {
                anyhow!("adapter check failed: {err}. Use --no-validate to save anyway")
            })?;
        if adapter.name.is_none() {
            adapter.name = probe.server_name;
        }
        if adapter.server_id.is_none() {
            adapter.server_id = probe.server_id;
        }
        if adapter.user_id.is_none() {
            adapter.user_id = probe.resolved_user_id;
        }
        validated = Some(true);
    }

    {
        let _lock = config::lock_for_update(&config.secrets_path)?;
        let mut secrets = config::read_secrets_file(&config.secrets_path)?;
        if !secrets.adapters.contains_key(&options.id)
            && secrets.adapters.len() >= velvet_plugins::MAX_ADAPTERS
        {
            bail!(
                "at most {} media-server adapters are supported; remove one first",
                velvet_plugins::MAX_ADAPTERS
            );
        }
        config::set_adapter(&mut secrets, &options.id, adapter.clone());
        config::write_secrets_atomic(&config.secrets_path, &secrets)?;
    }

    let reloaded = reload_local_brain(&config).await;
    if !reloaded {
        warnings.push(
            "The local brain did not reload; it will pick up the adapter on its next start or SIGHUP."
                .into(),
        );
    }
    let info = adapters::describe_one(&options.id, &adapter, None);
    let human = format!(
        "Saved {} adapter {} ({}) to {}.{}",
        adapter.kind.display_name(),
        options.id,
        info.origin.as_deref().unwrap_or("?"),
        config.secrets_path.display(),
        warnings
            .iter()
            .map(|w| format!("\n{w}"))
            .collect::<String>()
    );
    Ok(Output::new(json!({
        "id": options.id,
        "adapter": info,
        "persisted": true,
        "validated": validated,
        "reloaded": reloaded,
        "warnings": warnings,
    }))?
    .human(human))
}

pub(super) async fn remove(cli: &CliOptions, id: String) -> Result<Output> {
    let config = config::load_client_brain(cli)?;
    let removed = {
        let _lock = config::lock_for_update(&config.secrets_path)?;
        let mut secrets = config::read_secrets_file(&config.secrets_path)?;
        let removed = config::remove_adapter(&mut secrets, &id);
        if removed {
            config::write_secrets_atomic(&config.secrets_path, &secrets)?;
        }
        removed
    };
    if !removed {
        bail!(
            "no adapter {id} in {}. Adapters from VELVET_ADAPTER_* environment variables are removed by unsetting them",
            config.secrets_path.display()
        );
    }
    let reloaded = reload_local_brain(&config).await;
    let human = format!("Removed adapter {id}. Velvet watch history was preserved.");
    Ok(Output::new(json!({
        "id": id,
        "removed": true,
        "reloaded": reloaded,
    }))?
    .human(human))
}

pub(super) async fn test(cli: &CliOptions, id: String) -> Result<Output> {
    let config = config::load_client_brain(cli)?;
    let secrets = config::inspect_secrets(&config.secrets_path)?;
    let secret = secrets
        .adapters
        .get(&id)
        .ok_or_else(|| anyhow!("no adapter {id} configured"))?;
    let http = AdapterHttp::new()?;
    let device_id = format!("velvet-cli-{id}");
    let started = Instant::now();
    match adapter_impl(secret.kind)
        .probe(&http, secret, &device_id)
        .await
    {
        Ok(res) => {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let scope_tag = if res.lan { "LAN" } else { "Direct" };
            let name = res
                .server_name
                .as_deref()
                .or(secret.name.as_deref())
                .unwrap_or(&id);
            let ver = res.server_version.as_deref().unwrap_or("unknown");
            let human = format!(
                "{name} · {} {ver} · {} libraries · reachable in {elapsed_ms} ms ({scope_tag})",
                secret.kind.display_name(),
                res.libraries.len()
            );
            Ok(Output::new(json!({
                "id": id,
                "kind": secret.kind,
                "valid": true,
                "status": ProviderStatus::Ok,
                "server_name": res.server_name,
                "server_version": res.server_version,
                "libraries": res.libraries,
                "lan": res.lan,
                "elapsed_ms": elapsed_ms,
            }))?
            .human(human))
        }
        Err(err) => {
            let human = format!("Adapter {id} check failed: {err}");
            Ok(Output::new(json!({
                "id": id,
                "kind": secret.kind,
                "valid": false,
                "status": err.provider_status(),
                "problem": err.to_string(),
            }))?
            .human(human)
            .failed(true))
        }
    }
}

pub(super) async fn sync_cmd(cli: &CliOptions, id: String, brain: Option<Url>) -> Result<Output> {
    let (base, config) = super::brain_target(cli, brain)?;
    let client = BrainClient::new(base, config.as_ref())?;
    let path = format!("/api/v1/setup/adapters/{id}/sync");
    let resp = client
        .request(Method::POST, &path)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|_| {
            super::CliError::runtime(
                "brain_unreachable",
                "could not reach Velvet Brain to run adapter sync",
                Some("Start velvet-brain serve or verify --brain URL."),
            )
        })?;
    let receipt: AdapterSyncReceipt = response_json(resp, "adapter sync").await?;
    let human = format!(
        "Synced adapter {}: {} items ({} matched, {} unmatched).",
        receipt.id, receipt.scanned, receipt.matched, receipt.unmatched
    );
    Ok(Output::new(&receipt)?.human(human))
}
