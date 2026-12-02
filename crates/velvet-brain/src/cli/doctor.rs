use std::fs;
use std::io::ErrorKind;
use std::time::Duration;

use anyhow::Result;
use reqwest::Method;
use serde::Serialize;
use url::Url;
use velvet_plugins::{
    AddonProber, KNOWN_SLOTS, PluginHost, SecretConfig, describe_addons, secret_for_slot,
};
use velvet_proto::{DiagnosticPlugin, DiagnosticsReport, ProviderSlotStatus, ProviderStatus};

use super::{BrainClient, Output, config_path, init::advertise_urls, local_url, response_json};
use crate::{
    BrainState,
    config::{self, BrainConfig, CliOptions},
    providers,
};

#[derive(Serialize)]
struct Doctor {
    #[serde(flatten)]
    diagnostics: DiagnosticsReport,
    brain_reachable: bool,
    config_path: std::path::PathBuf,
    config_ok: bool,
    secrets_path: std::path::PathBuf,
    secrets_permissions_ok: bool,
    scraper_plugin_installed: bool,
    debrid_plugin_installed: bool,
    custom_addon_configured: bool,
    next_steps: Vec<String>,
}

pub(super) async fn run(cli: &CliOptions, brain: Option<Url>, probe: bool) -> Result<Output> {
    let path = config_path(cli);
    let loaded = config::load_brain(cli);
    let config_ok = loaded.is_ok();
    let config = loaded.unwrap_or_default();
    let mut steps = Vec::new();
    let external_brain = brain.is_some();
    if !config_ok {
        steps.push(format!("Check the TOML and types in {}.", path.display()));
    } else if !external_brain && !path.is_file() {
        steps.push("Run velvet-brain init to scaffold the local config and secrets files.".into());
    }

    let (permissions_ok, files_ok) = match fs::symlink_metadata(&config.secrets_path) {
        Ok(meta) if meta.is_file() => {
            #[cfg(unix)]
            let private = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o7777 == 0o600
            };
            #[cfg(not(unix))]
            let private = true;
            if !private {
                steps.push(format!(
                    "Set {} to mode 0600.",
                    config.secrets_path.display()
                ));
            }
            (private, private)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => (false, true),
        _ => {
            steps.push(format!(
                "Check that {} is a readable regular file.",
                config.secrets_path.display()
            ));
            (false, false)
        }
    };

    let client = BrainClient::new(
        brain.unwrap_or_else(|| local_url(&config)),
        config_ok.then_some(&config),
    )?;
    let mut request = client
        .request(Method::GET, "/api/v1/diagnostics")
        .timeout(Duration::from_secs(if probe { 10 } else { 4 }));
    if probe {
        request = request.query(&[("probe", "1")]);
    }
    let (brain_reachable, live) = match request.send().await {
        Ok(response) => {
            match response_json::<DiagnosticsReport>(response, "brain diagnostics").await {
                Ok(report) => (true, Some(report)),
                Err(error) => {
                    steps.push(format!("{error} Check the brain URL, version, and access."));
                    (true, None)
                }
            }
        }
        Err(_) => {
            steps.push(if external_brain {
                "Check the brain URL and network connection, then verify that the brain is running.".into()
            } else {
                "Start the brain with velvet-brain serve or configure a user service with velvet-brain service install.".into()
            });
            (false, None)
        }
    };

    let got_diagnostics = live.is_some();
    let (diagnostics, secrets_ok) = match live {
        Some(report) => (report, true),
        None => offline(&config, probe && !brain_reachable, &mut steps).await?,
    };

    let installed = |role: &str| {
        diagnostics
            .plugins
            .iter()
            .any(|p| p.roles.iter().any(|r| r == role))
    };
    let scraper_plugin_installed = installed("scraper");
    let debrid_plugin_installed = installed("debrid");
    let custom_addon_configured = diagnostics
        .addons
        .iter()
        .any(|a| !matches!(a.status, ProviderStatus::Invalid | ProviderStatus::Missing));
    if !scraper_plugin_installed && !custom_addon_configured {
        steps.push("For stream sources, run velvet-brain plugin install <pack.tar.gz> or add a custom Stremio addon with velvet-brain addon add <id>.".into());
    } else if scraper_plugin_installed && !diagnostics.builtin_scrapers && !custom_addon_configured
    {
        steps.push("Enable installed scrapers with velvet-brain config set scrapers.builtin true, or add a custom Stremio addon.".into());
    }
    if !debrid_plugin_installed {
        steps.push("For torrent playback, run velvet-brain plugin install <pack.tar.gz>, then connect your provider.".into());
    }

    if diagnostics.needs_setup {
        for (slot, role) in [("tmdb", "catalog"), ("realdebrid", "debrid")] {
            if !diagnostics.slots.iter().any(|s| {
                s.configured
                    && if slot == "tmdb" {
                        s.slot == slot
                    } else {
                        s.role == role
                    }
            }) {
                steps.push(if slot == "tmdb" {
                    "Run velvet-brain setup-url on the brain host to configure TMDb.".into()
                } else {
                    "Run velvet-brain auth realdebrid or use velvet-brain setup-url to configure a debrid provider.".into()
                });
            }
        }
    }
    let mut probe_ok = true;
    if probe {
        for slot in &diagnostics.slots {
            match slot.status {
                ProviderStatus::Invalid => steps.push(format!(
                    "Update the {} credential and run doctor --probe again.",
                    slot.label
                )),
                ProviderStatus::Unreachable => steps.push(format!(
                    "Check connectivity to {} and retry doctor --probe.",
                    slot.label
                )),
                _ => {}
            }
        }
        probe_ok = ["catalog", "debrid"].iter().all(|role| {
            diagnostics
                .slots
                .iter()
                .any(|slot| &slot.role == role && slot.status == ProviderStatus::Ok)
        });
    }
    let addons_ok = addon_steps(&diagnostics, probe, &mut steps);
    let streams_available =
        (scraper_plugin_installed && diagnostics.builtin_scrapers) || custom_addon_configured;
    let plugins_ok = !diagnostics.plugins.is_empty();
    if got_diagnostics && !plugins_ok {
        steps.push(
            "Install the Velvet provider components in the brain's plugins directory.".into(),
        );
    }
    let healthy = got_diagnostics
        && config_ok
        && files_ok
        && secrets_ok
        && plugins_ok
        && streams_available
        && debrid_plugin_installed
        && !diagnostics.needs_setup
        && probe_ok
        && addons_ok;
    Output::new(Doctor {
        diagnostics,
        brain_reachable,
        config_path: path.to_owned(),
        config_ok,
        secrets_path: config.secrets_path,
        secrets_permissions_ok: permissions_ok,
        scraper_plugin_installed,
        debrid_plugin_installed,
        custom_addon_configured,
        next_steps: steps,
    })
    .map(|output| output.failed(!healthy))
}

/// Next steps for misconfigured or unreachable custom addons. Only ids,
/// labels and origins are printed.
fn addon_steps(diagnostics: &DiagnosticsReport, probe: bool, steps: &mut Vec<String>) -> bool {
    let mut ok = true;
    for addon in &diagnostics.addons {
        match addon.status {
            ProviderStatus::Invalid => {
                ok = false;
                steps.push(match &addon.problem {
                    Some(problem) => format!("Fix custom addon {}: {problem}.", addon.id),
                    None => format!(
                        "Custom addon {} failed its manifest check; copy its manifest link again (velvet-brain addon add {}).",
                        addon.id, addon.id
                    ),
                });
            }
            ProviderStatus::Unreachable if probe => {
                ok = false;
                steps.push(format!(
                    "Check connectivity to custom addon {} ({}) and retry doctor --probe.",
                    addon.id,
                    addon.origin.as_deref().unwrap_or("unknown origin")
                ));
            }
            _ => {}
        }
    }
    ok
}

async fn offline(
    config: &BrainConfig,
    probe: bool,
    steps: &mut Vec<String>,
) -> Result<(DiagnosticsReport, bool)> {
    let (secrets, secrets_ok) = match config::inspect_secrets(&config.secrets_path) {
        Ok(secrets) => (secrets, true),
        Err(error) => {
            steps.push(format!("{error}. Check the local secrets file."));
            (SecretConfig::default(), false)
        }
    };
    let http = providers::client()?;
    let slots = futures::future::join_all(KNOWN_SLOTS.iter().map(|spec| {
        let secret = secret_for_slot(spec.name, &secrets);
        let trakt = secret_for_slot("trakt_access_token", &secrets);
        let http = &http;
        async move {
            let status = match secret {
                None => ProviderStatus::Missing,
                Some(key) if probe => providers::validate(http, spec.name, key, trakt, None).await,
                Some(_) => ProviderStatus::Unchecked,
            };
            ProviderSlotStatus {
                slot: spec.name.into(),
                configured: secret.is_some(),
                label: spec.label.into(),
                role: spec.role.into(),
                status,
            }
        }
    }));
    let plugins = async {
        if !config.plugins_dir.is_dir() {
            return Vec::new();
        }
        // Inspect loadability without giving plugin initialization any credentials.
        match PluginHost::load_from_dir(&config.plugins_dir, SecretConfig::default()).await {
            Ok(host) => host
                .loaded_plugins()
                .into_iter()
                .map(|item| DiagnosticPlugin {
                    id: item.id,
                    name: item.name,
                    version: item.version,
                    roles: item.roles,
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    };
    let addons = async {
        if probe {
            match AddonProber::new() {
                Ok(prober) => prober.probe_all(&secrets.addons).await,
                Err(_) => describe_addons(&secrets.addons),
            }
        } else {
            describe_addons(&secrets.addons)
        }
    };
    let (slots, plugins, addons) = tokio::join!(slots, plugins, addons);
    if plugins.is_empty() {
        steps.push(format!(
            "Install the Velvet provider components in {}.",
            config.plugins_dir.display()
        ));
    }
    let (lan_url, tailscale_url) = advertise_urls(config);
    Ok((
        DiagnosticsReport {
            version: env!("CARGO_PKG_VERSION").into(),
            brain_name: config.name.clone(),
            uptime_secs: 0,
            lan_url,
            tailscale_url,
            require_auth: config.require_auth,
            needs_setup: BrainState::secrets_need_setup(&secrets),
            ranker: velvet_ranker::kernel_engine_name().into(),
            plugins,
            slots,
            devices: Vec::new(),
            recent_resolves: Vec::new(),
            builtin_scrapers: config.builtin_scrapers,
            addons,
        },
        secrets_ok,
    ))
}
