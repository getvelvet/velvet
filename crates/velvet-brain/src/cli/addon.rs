//! `velvet-brain addon list|add|remove`: manage custom Stremio addons in the
//! local `secrets.toml`.
//!
//! The brain host operator is trusted, so this is the one place that can set
//! `allow_private_network` (LAN/self-hosted addons). The addon URL is a
//! secret: it is read from stdin (with echo disabled on a terminal) and never
//! accepted as an argument, because argv shows up in `ps`, shell history, and
//! process accounting.

use std::collections::{HashMap, HashSet};
use std::io::IsTerminal;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures::stream::{self, StreamExt};
use reqwest::Method;
use serde_json::json;
use velvet_plugins::{
    AddonError, AddonProber, AddonSecret, AioManagerApiKey, AioManagerUrl, KNOWN_SLOTS,
    MAX_ADDON_TIMEOUT_MS, MAX_ADDONS, MIN_ADDON_TIMEOUT_MS, NetworkScope, addon_id_from_name,
    addon_timeout, describe_addons, is_reserved_addon_id, normalize_addon_url, sanitize_label,
    secret_for_slot, valid_addon_id,
};
use velvet_proto::{
    AddonInfo, AioManagerImportOutcome, AioManagerImportSkipReason, ProviderStatus,
};

use super::archive::PLUGIN_SUFFIX;
use super::stdin_secret;
use super::{BrainClient, Output, local_url};
use crate::addon_import::{index_existing_addons, plan_aiomanager_preview, unique_addon_id_with};
use crate::config::{self, BrainConfig, CliOptions};
use crate::plugin_install::component_files;

/// Upper bound for the URL or API key read from stdin.
const MAX_URL_INPUT: u64 = 8 * 1024;
const MAX_KEY_INPUT: u64 = 4 * 1024;
const MAX_CLI_IMPORT_CONCURRENCY: usize = 4;

pub struct ImportOptions {
    pub url: Option<String>,
    pub allow_private_network: bool,
    pub dry_run: bool,
    pub include_disabled: bool,
    pub timeout_ms: Option<u64>,
    pub validate: bool,
}

pub struct AddOptions {
    pub id: String,
    pub name: Option<String>,
    pub allow_private_network: bool,
    /// Let the addon's own engine stream torrents (`docs/AIOSTREAMS.md`,
    /// section 9). Like the private-network opt-in, only this command on
    /// the brain host can set it.
    pub allow_p2p_engine: bool,
    pub timeout_ms: Option<u64>,
    pub validate: bool,
}

/// Validate an addon id given on the command line.
pub(super) fn checked_id(raw: &str) -> Result<String> {
    if !valid_addon_id(raw) {
        bail!(
            "addon id must be 1-32 lowercase letters, digits, or dashes, starting with a letter or digit"
        );
    }
    if is_reserved_addon_id(raw) {
        bail!("addon id collides with a bundled provider; choose another id");
    }
    Ok(raw.to_owned())
}

pub(super) fn checked_timeout(raw: &str) -> Result<u64> {
    raw.parse::<u64>()
        .ok()
        .filter(|ms| (MIN_ADDON_TIMEOUT_MS..=MAX_ADDON_TIMEOUT_MS).contains(ms))
        .with_context(|| {
            format!(
                "--timeout-ms must be between {MIN_ADDON_TIMEOUT_MS} and {MAX_ADDON_TIMEOUT_MS}"
            )
        })
}

fn human_listing(builtin: bool, addons: &[AddonInfo]) -> String {
    let mut lines = vec![format!(
        "Bundled scrapers: {}",
        if builtin { "on" } else { "off" }
    )];
    if addons.is_empty() {
        lines.push("No custom addons configured.".into());
    }
    for addon in addons {
        let mut flags = Vec::new();
        if addon.private_network {
            flags.push("lan");
        }
        if addon.from_env {
            flags.push("env");
        }
        let flags = if flags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", flags.join(", "))
        };
        let status = serde_json::to_value(addon.status)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let mut line = format!(
            "{}  {}  {}{}  {}",
            addon.id,
            addon.name,
            addon.origin.as_deref().unwrap_or("(invalid URL)"),
            flags,
            status
        );
        if let Some(problem) = &addon.problem {
            line.push_str(&format!("  ({problem})"));
        }
        lines.push(line);
    }
    lines.join("\n")
}

pub(super) async fn list(cli: &CliOptions, probe: bool) -> Result<Output> {
    let config = config::load_client_brain(cli)?;
    // Read-only: never repairs permissions or writes the secrets file.
    let secrets = config::inspect_secrets(&config.secrets_path)?;
    let addons = if probe {
        AddonProber::new()?.probe_all(&secrets.addons).await
    } else {
        describe_addons(&secrets.addons)
    };
    let failed = addons.iter().any(|a| {
        a.status == ProviderStatus::Invalid || (probe && a.status == ProviderStatus::Unreachable)
    });
    let human = human_listing(config.builtin_scrapers, &addons);
    Ok(Output::new(json!({
        "builtin_scrapers": config.builtin_scrapers,
        "secrets_path": config.secrets_path,
        "addons": addons,
    }))?
    .human(human)
    .failed(failed))
}

/// Read the addon URL from stdin: a hidden prompt on a terminal, otherwise
/// the whole (bounded) input.
async fn read_url_from_stdin() -> Result<String> {
    stdin_secret::read_secret_from_stdin(
        "Addon URL (manifest or stremio:// link, input hidden): ",
        MAX_URL_INPUT,
        Some("no addon URL on stdin. Pipe it in, e.g. velvet-brain addon add aio < url.txt"),
    )
    .await?
    .context("no addon URL on stdin")
}

/// Ask the local running brain to reload `secrets.toml`. Best effort: the
/// brain also reads the file on start and on SIGHUP.
async fn reload_local_brain(config: &BrainConfig) -> bool {
    let Ok(client) = BrainClient::new(local_url(config), Some(config)) else {
        return false;
    };
    client
        .request(Method::POST, "/api/v1/admin/reload")
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

fn env_override_warning(id: &str) -> Option<String> {
    let env = format!(
        "VELVET_ADDON_{}_URL",
        id.to_ascii_uppercase().replace('-', "_")
    );
    std::env::var_os(&env)
        .map(|_| format!("{env} is set and overrides this entry while it is set."))
}

pub(super) async fn add(cli: &CliOptions, options: AddOptions) -> Result<Output> {
    let config = config::load_client_brain(cli)?;
    let scope = if options.allow_private_network {
        NetworkScope::PrivateOptIn
    } else {
        NetworkScope::Public
    };
    let raw = read_url_from_stdin().await?;
    let url = normalize_addon_url(&raw, scope).map_err(|err| anyhow!("{err}"))?;
    drop(raw);
    let mut warnings = Vec::new();
    let mut manifest_name = None;
    let mut validated = None;
    let mut playback_links = false;
    if options.validate {
        let prober = AddonProber::new()?;
        let probe = prober.probe(&url, scope).await.map_err(|err| match err {
            AddonError::Blocked => anyhow!(
                "addon check failed: the host resolves only to private or reserved addresses. For an addon on your own network, add --allow-private-network"
            ),
            err => anyhow!("addon check failed: {err}. Use --no-validate to save it anyway"),
        })?;
        manifest_name = probe.name;
        validated = Some(true);
        if probe.has_streams
            && let Ok(sample) = prober
                .sample(&url, scope, addon_timeout(options.timeout_ms))
                .await
        {
            playback_links = sample.links > 0;
            warnings.extend(sample.unplayable_warning());
        }
    }
    let addon = AddonSecret {
        url: url.expose_secret().to_owned(),
        name: options
            .name
            .as_deref()
            .and_then(sanitize_label)
            .or(manifest_name),
        allow_private_network: options.allow_private_network,
        allow_p2p_engine: options.allow_p2p_engine,
        playback_links,
        timeout_ms: options.timeout_ms,
        ..Default::default()
    };
    {
        let _lock = config::lock_for_update(&config.secrets_path)?;
        let mut secrets = config::read_secrets_file(&config.secrets_path)?;
        config::set_addon(&mut secrets, &options.id, addon.clone());
        config::write_secrets_atomic(&config.secrets_path, &secrets)?;
    }
    warnings.extend(env_override_warning(&options.id));
    let reloaded = reload_local_brain(&config).await;
    if !reloaded {
        warnings.push(
            "The local brain did not reload; it picks the change up on its next start or SIGHUP."
                .into(),
        );
    }
    let info = describe_addons(&[(options.id.clone(), addon)].into_iter().collect())
        .into_iter()
        .next();
    let human = format!(
        "Saved addon {} ({}) to {}.{}",
        options.id,
        info.as_ref()
            .and_then(|i| i.origin.as_deref())
            .unwrap_or("?"),
        config.secrets_path.display(),
        warnings
            .iter()
            .map(|w| format!("\n{w}"))
            .collect::<String>()
    );
    Ok(Output::new(json!({
        "id": options.id,
        "addon": info,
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
        let removed = config::remove_addon(&mut secrets, &id);
        if removed {
            config::write_secrets_atomic(&config.secrets_path, &secrets)?;
        }
        removed
    };
    if !removed {
        bail!(
            "no addon {id} in {}. Addons from VELVET_ADDON_* environment variables are removed by unsetting them",
            config.secrets_path.display()
        );
    }
    let mut warnings: Vec<String> = env_override_warning(&id).into_iter().collect();
    let reloaded = reload_local_brain(&config).await;
    if !reloaded {
        warnings.push(
            "The local brain did not reload; it picks the change up on its next start or SIGHUP."
                .into(),
        );
    }
    let human = format!(
        "Removed addon {id}.{}",
        warnings
            .iter()
            .map(|w| format!("\n{w}"))
            .collect::<String>()
    );
    Ok(Output::new(json!({
        "id": id,
        "removed": true,
        "reloaded": reloaded,
        "warnings": warnings,
    }))?
    .human(human))
}

fn skip_reason_label(reason: AioManagerImportSkipReason) -> &'static str {
    match reason {
        AioManagerImportSkipReason::Disabled => "disabled in AIOManager",
        AioManagerImportSkipReason::UnsupportedResources => {
            "catalog/meta only (no streams or subtitles)"
        }
        AioManagerImportSkipReason::InvalidUrl => "invalid addon URL",
        AioManagerImportSkipReason::PrivateNetworkRequired => {
            "LAN/http URL (needs --allow-private-network)"
        }
        AioManagerImportSkipReason::DuplicateInSource => "duplicate URL in AIOManager",
        AioManagerImportSkipReason::AlreadyConfigured => "already configured in Velvet",
    }
}

pub(super) async fn import_aiomanager(cli: &CliOptions, options: ImportOptions) -> Result<Output> {
    let config = config::load_client_brain(cli)?;
    let scope = if options.allow_private_network {
        NetworkScope::PrivateOptIn
    } else {
        NetworkScope::Public
    };

    let raw_url = match options.url {
        Some(url) => url,
        None if std::io::stdin().is_terminal() => {
            stdin_secret::read_visible_line_tty(
                "AIOManager URL (e.g. https://aio.example.com): ",
                MAX_URL_INPUT,
            )
            .await?
        }
        None => bail!(
            "pass --url URL when piping the AIOManager API key on stdin, e.g. velvet-brain addon import aiomanager --url https://aio.example.com < apikey.txt"
        ),
    };
    let manager_url = AioManagerUrl::parse(&raw_url, scope).map_err(|err| anyhow!("{err}"))?;
    drop(raw_url);

    let mut warnings = Vec::new();
    if manager_url.is_plain_http() {
        let warn = "Warning: sending your AIOManager API key over plain http:// (LAN opt-in).";
        eprintln!("{warn}");
        warnings.push(warn.to_owned());
    }

    let raw_key = stdin_secret::read_secret_from_stdin(
        "AIOManager API key (input hidden): ",
        MAX_KEY_INPUT,
        Some("no AIOManager API key on stdin. Pipe it in, e.g. velvet-brain addon import aiomanager --url https://aio.example.com < apikey.txt"),
    )
    .await?
    .context("no AIOManager API key on stdin")?;
    let api_key = AioManagerApiKey::parse(&raw_key).map_err(|err| anyhow!("{err}"))?;
    drop(raw_key);

    let prober = AddonProber::new()?;
    let collection = prober
        .fetch_aiomanager_addons(&manager_url, &api_key, scope)
        .await
        .map_err(|err| anyhow!("AIOManager fetch failed: {err}"))?;
    drop(api_key);

    let installed_plugin_ids: HashSet<String> = component_files(&config.plugins_dir)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|name| name.strip_suffix(PLUGIN_SUFFIX).map(str::to_owned))
        .collect();
    let effective_secrets = config::inspect_secrets(&config.secrets_path)?;
    let planned = plan_aiomanager_preview(
        &collection,
        &effective_secrets.addons,
        &installed_plugin_ids,
        config.builtin_scrapers,
        scope,
    );

    // Select eligible candidates in stream-first order up to `remaining_slots`,
    // skipping same-origin `similar_existing_id` entries by default so re-running
    // import does not silently stack duplicate configs beside an existing entry.
    let mut eligible_keys: Vec<u32> = Vec::new();
    for want_streams in [true, false] {
        for cand in &planned.candidates {
            if cand.item.importable
                && (cand.item.enabled || options.include_disabled)
                && cand.item.similar_existing_id.is_none()
                && cand.item.has_streams == want_streams
            {
                eligible_keys.push(cand.key);
            }
        }
    }
    let selected_key_set: HashSet<u32> = eligible_keys
        .iter()
        .take(planned.remaining_slots)
        .copied()
        .collect();
    let overflow_key_set: HashSet<u32> = eligible_keys
        .iter()
        .skip(planned.remaining_slots)
        .copied()
        .collect();

    for cand in &planned.candidates {
        if let Some(sim_id) = &cand.item.similar_existing_id
            && cand.item.importable
            && (cand.item.enabled || options.include_disabled)
        {
            warnings.push(format!(
                "Skipped {} (same host as existing addon \"{sim_id}\"); add it explicitly with `velvet-brain addon add` if you want both.",
                cand.item.name
            ));
        }
    }

    if options.dry_run {
        let mut lines = vec![format!(
            "AIOManager {} — {} remote addons ({} of {} Velvet slots free)",
            manager_url.origin(),
            planned.total_remote,
            planned.remaining_slots,
            MAX_ADDONS
        )];
        let mut items_json = Vec::with_capacity(planned.candidates.len());
        for cand in &planned.candidates {
            let item = &cand.item;
            let will_import = selected_key_set.contains(&cand.key);
            let status = if will_import {
                if cand.needs_private_network {
                    "import [lan]".to_owned()
                } else {
                    "import".to_owned()
                }
            } else if overflow_key_set.contains(&cand.key) {
                format!("skip (exceeds {MAX_ADDONS}-addon limit)")
            } else if let Some(sim_id) = &item.similar_existing_id {
                format!("skip (same host as existing \"{sim_id}\")")
            } else if let Some(reason) = item.skip_reason {
                format!("skip ({})", skip_reason_label(reason))
            } else {
                "skip".to_owned()
            };
            lines.push(format!(
                "  {}  {}  [{}]",
                item.name,
                item.origin.as_deref().unwrap_or("(invalid URL)"),
                status
            ));
            let mut val = serde_json::to_value(item)?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert("will_import".into(), json!(will_import));
            }
            items_json.push(val);
        }
        if !warnings.is_empty() {
            lines.extend(warnings.iter().cloned());
        }
        return Ok(Output::new(json!({
            "source_origin": manager_url.origin(),
            "dry_run": true,
            "total_remote": planned.total_remote,
            "truncated": planned.truncated,
            "configured_addons": planned.configured_addons,
            "max_addons": MAX_ADDONS,
            "remaining_slots": planned.remaining_slots,
            "items": items_json,
            "warnings": warnings,
        }))?
        .human(lines.join("\n")));
    }

    let mut results = Vec::new();
    let mut selected = Vec::new();
    for cand in planned.candidates {
        if selected_key_set.contains(&cand.key) {
            selected.push(cand);
        } else if overflow_key_set.contains(&cand.key) {
            results.push(json!({
                "key": cand.key,
                "name": cand.item.name,
                "outcome": AioManagerImportOutcome::CapacityExceeded,
                "problem": format!("at most {MAX_ADDONS} custom addons are supported"),
            }));
        }
    }

    if selected.is_empty() {
        let failed_count = results.len();
        let mut lines = vec![if failed_count > 0 {
            format!(
                "No free Velvet addon slots ({MAX_ADDONS}/{MAX_ADDONS} in use); {failed_count} importable addon(s) skipped."
            )
        } else {
            format!(
                "No new stream or subtitle addons to import from {}.",
                manager_url.origin()
            )
        }];
        for item in &results {
            if let Some(problem) = item.get("problem").and_then(|v| v.as_str()) {
                let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("Addon");
                lines.push(format!("  ! {name}: {problem}"));
            }
        }
        lines.extend(warnings.iter().cloned());
        return Ok(Output::new(json!({
            "source_origin": manager_url.origin(),
            "imported_count": 0,
            "skipped_count": 0,
            "failed_count": failed_count,
            "reloaded": false,
            "results": results,
            "warnings": warnings,
        }))?
        .human(lines.join("\n"))
        .failed(failed_count > 0));
    }

    let allow_private_fallback = options.allow_private_network;
    let mut validated_specs = Vec::new();
    if options.validate {
        let probed = stream::iter(selected.into_iter().map(|cand| {
            let prober = &prober;
            async move {
                let url = cand.url.expect("importable candidate has normalized URL");
                let mut needs_private = cand.needs_private_network;
                let mut cand_scope = if needs_private {
                    NetworkScope::PrivateOptIn
                } else {
                    NetworkScope::Public
                };
                let mut res = prober.probe(&url, cand_scope).await;
                // When --allow-private-network was explicitly passed, a public-looking
                // dotted hostname that resolves to a private/LAN IP fails the Public
                // resolver with Blocked; retry under PrivateOptIn and persist the LAN
                // grant only for addons that actually need it.
                if allow_private_fallback
                    && !needs_private
                    && matches!(res, Err(AddonError::Blocked))
                {
                    let retry = prober.probe(&url, NetworkScope::PrivateOptIn).await;
                    if retry.is_ok() {
                        needs_private = true;
                        cand_scope = NetworkScope::PrivateOptIn;
                    }
                    res = retry;
                }
                (cand.key, cand.item, url, needs_private, cand_scope, res)
            }
        }))
        .buffer_unordered(MAX_CLI_IMPORT_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;

        for (key, item, url, needs_private, cand_scope, res) in probed {
            match res {
                Ok(probe) => {
                    // Keep the scrubbed preview label and trust only the
                    // verified manifest's stream capability.
                    validated_specs.push((
                        key,
                        item.name,
                        url,
                        needs_private,
                        cand_scope,
                        probe.has_streams,
                        false,
                    ));
                }
                Err(err) => {
                    results.push(json!({
                        "key": key,
                        "name": item.name,
                        "outcome": AioManagerImportOutcome::ValidationFailed,
                        "problem": format!("addon check failed: {err}"),
                    }));
                }
            }
        }
    } else {
        if allow_private_fallback {
            warnings.push(
                "Note: --no-validate skips DNS checks, so HTTPS addons on dotted LAN hostnames are saved without allow_private_network."
                    .into(),
            );
        }
        for cand in selected {
            let url = cand.url.expect("importable candidate has normalized URL");
            let cand_scope = if cand.needs_private_network {
                NetworkScope::PrivateOptIn
            } else {
                NetworkScope::Public
            };
            validated_specs.push((
                cand.key,
                cand.item.name,
                url,
                cand.needs_private_network,
                cand_scope,
                cand.item.has_streams,
                false,
            ));
        }
    }

    validated_specs.sort_by_key(|entry| entry.0);

    // Sample at most one stream addon only when Velvet has no playback source
    // configured yet (libraries, adapters, installed debrid plugins, or playback_links addons).
    let installed_debrid: HashSet<&str> = KNOWN_SLOTS
        .iter()
        .filter(|spec| spec.role == "debrid" && installed_plugin_ids.contains(spec.name))
        .map(|spec| spec.name)
        .collect();
    let has_any_debrid = KNOWN_SLOTS.iter().any(|spec| {
        spec.role == "debrid"
            && secret_for_slot(spec.name, &effective_secrets).is_some()
            && if installed_debrid.is_empty() {
                matches!(spec.name, "realdebrid" | "premiumize" | "torbox")
            } else {
                installed_debrid.contains(spec.name)
            }
    });
    let has_enabled_adapter = effective_secrets
        .adapters
        .values()
        .any(|a| a.enabled && a.problem.is_none());
    let has_playback_source = config.has_local_libraries()
        || has_enabled_adapter
        || has_any_debrid
        || effective_secrets.addons.values().any(|a| a.playback_links);
    if options.validate && !has_playback_source && !validated_specs.is_empty() {
        let sample_idx = validated_specs
            .iter()
            .position(|entry| {
                entry.5
                    && (entry.1.to_ascii_lowercase().contains("aiostreams")
                        || entry.2.origin().to_ascii_lowercase().contains("aiostreams"))
            })
            .or_else(|| validated_specs.iter().position(|entry| entry.5));
        if let Some(idx) = sample_idx {
            let entry = &mut validated_specs[idx];
            if let Ok(sample) = prober
                .sample(&entry.2, entry.4, addon_timeout(options.timeout_ms))
                .await
            {
                if sample.links > 0 {
                    entry.6 = true;
                }
                if let Some(warning) = sample.unplayable_warning() {
                    warnings.push(format!("{}: {warning}", entry.1));
                }
            }
        }
    }

    let mut imported_count = 0usize;
    let mut skipped_count = 0usize;
    let mut failed_count = results.len();
    let mut newly_added_map: HashMap<String, AddonSecret> = HashMap::new();

    if !validated_specs.is_empty() {
        let _lock = config::lock_for_update(&config.secrets_path)?;
        let mut disk = config::read_secrets_file(&config.secrets_path)?;
        let locked_effective = config::inspect_secrets(&config.secrets_path)?;
        let (mut existing_urls, _) = index_existing_addons(&disk.addons);
        let (env_urls, _) = index_existing_addons(&locked_effective.addons);
        for (u, id) in env_urls {
            existing_urls.entry(u).or_insert(id);
        }
        let mut taken_ids: HashSet<String> = disk
            .addons
            .keys()
            .chain(locked_effective.addons.keys())
            .cloned()
            .collect();
        let mut effective_count = locked_effective.addons.len();

        for (key, name, url, needs_private, _scope, _has_streams, playback_links) in validated_specs
        {
            let canonical = url.expose_secret().to_owned();
            if let Some(existing_id) = existing_urls.get(&canonical) {
                skipped_count += 1;
                results.push(json!({
                    "key": key,
                    "name": name,
                    "id": existing_id,
                    "outcome": AioManagerImportOutcome::AlreadyAdded,
                }));
                continue;
            }
            if disk.addons.len() >= MAX_ADDONS || effective_count >= MAX_ADDONS {
                failed_count += 1;
                results.push(json!({
                    "key": key,
                    "name": name,
                    "outcome": AioManagerImportOutcome::CapacityExceeded,
                    "problem": format!("at most {MAX_ADDONS} custom addons are supported"),
                }));
                continue;
            }
            let base = addon_id_from_name(&name).unwrap_or_else(|| "imported".to_owned());
            let id = unique_addon_id_with(&base, |cand| {
                is_reserved_addon_id(cand)
                    || installed_plugin_ids.contains(cand)
                    || taken_ids.contains(cand)
            });
            taken_ids.insert(id.clone());
            existing_urls.insert(canonical.clone(), id.clone());
            effective_count += 1;
            let secret = AddonSecret {
                url: canonical,
                name: Some(name.clone()),
                allow_private_network: needs_private,
                allow_p2p_engine: false,
                playback_links,
                timeout_ms: options.timeout_ms,
                ..Default::default()
            };
            config::set_addon(&mut disk, &id, secret.clone());
            newly_added_map.insert(id.clone(), secret);
            imported_count += 1;
            results.push(json!({
                "key": key,
                "id": id,
                "name": name,
                "origin": url.origin(),
                "private_network": needs_private,
                "outcome": AioManagerImportOutcome::Imported,
            }));
        }

        if imported_count > 0 {
            config::write_secrets_atomic(&config.secrets_path, &disk)?;
        }
    }

    let reloaded = if imported_count > 0 {
        let ok = reload_local_brain(&config).await;
        if !ok {
            warnings.push(
                "The local brain did not reload; it picks the change up on its next start or SIGHUP."
                    .into(),
            );
        }
        ok
    } else {
        false
    };

    let mut lines = vec![format!(
        "Imported {imported_count} addon(s) from {} ({skipped_count} already configured, {failed_count} failed).",
        manager_url.origin()
    )];
    let described = describe_addons(&newly_added_map.into_iter().collect());
    for info in &described {
        lines.push(format!(
            "  + {} ({}){}",
            info.id,
            info.origin.as_deref().unwrap_or("?"),
            if info.private_network { " [lan]" } else { "" }
        ));
    }
    for item in &results {
        if let Some(problem) = item.get("problem").and_then(|v| v.as_str()) {
            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("Addon");
            lines.push(format!("  ! {name}: {problem}"));
        }
    }
    lines.extend(warnings.iter().cloned());

    Ok(Output::new(json!({
        "source_origin": manager_url.origin(),
        "imported_count": imported_count,
        "skipped_count": skipped_count,
        "failed_count": failed_count,
        "persisted": imported_count > 0,
        "reloaded": reloaded,
        "results": results,
        "warnings": warnings,
    }))?
    .human(lines.join("\n"))
    .failed(imported_count == 0 && failed_count > 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_timeouts_are_checked() {
        assert_eq!(checked_id("aio").unwrap(), "aio");
        assert!(checked_id("Torrentio").is_err());
        assert!(checked_id("torrentio").is_err());
        assert!(checked_id("realdebrid").is_err());
        assert!(checked_id("a/b").is_err());
        assert_eq!(checked_timeout("5000").unwrap(), 5000);
        assert!(checked_timeout("10").is_err());
        assert!(checked_timeout("x").is_err());
    }

    #[test]
    fn listing_shows_origin_and_flags_only() {
        let addons = describe_addons(
            &[
                (
                    "home".to_string(),
                    AddonSecret {
                        url: "http://192.168.1.20:8000/SECRETCFG".into(),
                        allow_private_network: true,
                        ..Default::default()
                    },
                ),
                (
                    "bad".to_string(),
                    AddonSecret {
                        url: "http://plain.example.com/SECRETCFG".into(),
                        ..Default::default()
                    },
                ),
            ]
            .into_iter()
            .collect(),
        );
        let text = human_listing(false, &addons);
        assert!(text.contains("Bundled scrapers: off"));
        assert!(
            text.contains("home  home  http://192.168.1.20:8000 [lan]  unchecked"),
            "{text}"
        );
        assert!(
            text.contains("bad  bad  (invalid URL)  invalid  (addon URL must use https"),
            "{text}"
        );
        assert!(!text.contains("SECRETCFG"));
    }
}
