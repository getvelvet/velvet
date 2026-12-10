use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::{Method, redirect::Policy};
use serde_json::json;
use velvet_proto::{DiagnosticPlugin, DiagnosticsReport};

use super::archive::{PLUGIN_SUFFIX, checked_plugin_id};
use super::{BrainClient, Output, local_admin_token, local_url, response_json};
use crate::config::{self, BrainConfig, CliOptions};
use crate::plugin_install::{PublicHttpsFetcher, component_files, install_cli_source};

pub(super) fn checked_id(id: &str) -> Result<&str> {
    checked_plugin_id(id)
}

async fn loaded_plugins(config: &BrainConfig) -> Option<Vec<DiagnosticPlugin>> {
    let client = BrainClient::new(local_url(config), Some(config)).ok()?;
    let response = client
        .request(Method::GET, "/api/v1/diagnostics")
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .ok()?;
    let diagnostics = response_json::<DiagnosticsReport>(response, "brain diagnostics")
        .await
        .ok()?;
    Some(diagnostics.plugins)
}

pub(super) async fn list(cli: &CliOptions) -> Result<Output> {
    let config = config::load_client_brain(cli)?;
    let files = component_files(&config.plugins_dir).map_err(|e| anyhow::anyhow!("{e}"))?;
    let loaded = loaded_plugins(&config).await;
    let mut lines = vec![format!(
        "Plugin directory: {}",
        config.plugins_dir.display()
    )];
    if files.is_empty() {
        lines.push("No component files installed.".into());
    }
    lines.extend(files.iter().cloned());
    if let Some(plugins) = &loaded {
        lines.push("Loaded components:".into());
        lines.extend(
            plugins
                .iter()
                .map(|p| format!("{} {}  {}", p.id, p.version, p.roles.join(", "))),
        );
    }
    Ok(Output::new(json!({
        "plugins_dir": config.plugins_dir,
        "files": files,
        "loaded": loaded,
    }))?
    .human(lines.join("\n")))
}

async fn reload_local(config: &BrainConfig) -> bool {
    let base = local_url(config);
    let Some(token) = local_admin_token(&base, Some(config)) else {
        return false;
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(30))
        .build()
    else {
        return false;
    };
    let url = base
        .join("/api/v1/admin/reload?plugins=1")
        .expect("valid reload route");
    client
        .post(url)
        .header(crate::http::ADMIN_HEADER, token)
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

pub(super) async fn install(
    cli: &CliOptions,
    source: &str,
    hash: Option<[u8; 32]>,
) -> Result<Output> {
    let config = config::load_client_brain(cli)?;
    let artifact_cache = crate::plugin_cache_dir(&config.data_dir);
    let outcome = install_cli_source(
        &config.plugins_dir,
        source,
        hash,
        &PublicHttpsFetcher,
        Some(&artifact_cache),
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;

    let reloaded = reload_local(&config).await;
    let mut human = format!(
        "Installed {} in {}.",
        outcome.filenames.join(", "),
        config.plugins_dir.display()
    );
    if let Some(digest) = &outcome.sha256 {
        human.push_str(&format!(" Verified SHA-256: {digest}."));
    }
    human.push_str(reload_status(reloaded));
    Ok(Output::new(json!({
        "plugins_dir": config.plugins_dir,
        "installed": outcome.filenames,
        "plugins": outcome.installed,
        "sha256": outcome.sha256,
        "verification": outcome.verification,
        "reloaded": reloaded,
    }))?
    .human(human))
}

pub(super) async fn remove(cli: &CliOptions, id: &str) -> Result<Output> {
    let name = format!("{}{PLUGIN_SUFFIX}", checked_id(id)?);
    let config = config::load_client_brain(cli)?;
    let path: PathBuf = config.plugins_dir.join(&name);
    {
        ensure!(
            config.plugins_dir.is_dir(),
            "plugin directory does not exist"
        );
        let _lock = config::lock_for_update(&config.plugins_dir.join(".components"))?;
        // Unlink only the directory entry. remove_file never follows a symlink.
        fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
    }
    let reloaded = reload_local(&config).await;
    let human = format!("Removed {name}.{}", reload_status(reloaded));
    Ok(Output::new(json!({
        "plugins_dir": config.plugins_dir,
        "removed": name,
        "reloaded": reloaded,
    }))?
    .human(human))
}

fn reload_status(reloaded: bool) -> &'static str {
    if reloaded {
        " The local Brain reloaded its plugins."
    } else {
        " The local Brain will pick this up on its next start."
    }
}
