use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use url::Url;
use velvet_plugins::{
    AddonProber, KNOWN_SLOTS, PluginHost, SecretConfig, describe_addons, secret_for_slot,
};
use velvet_proto::{DiagnosticPlugin, DiagnosticsReport, ProviderSlotStatus, ProviderStatus};

use super::{
    BrainClient, Output, configured_brain, init::advertise_urls, local_url, response_json, service,
};
use crate::{
    BrainState,
    config::{self, BrainConfig, CliOptions},
    providers,
};

#[derive(Serialize)]
struct ToolCheck {
    available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(not(windows), allow(dead_code))]
enum FirewallStatus {
    Allowed,
    Blocked,
    NoRule,
    Unknown,
}

#[derive(Serialize)]
struct LocalLibraryCheck {
    id: String,
    path: PathBuf,
    enabled: bool,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
}

#[derive(Serialize)]
struct PowerCheck {
    sleep_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
}

#[derive(Serialize)]
struct HostDiagnostics {
    os: &'static str,
    arch: &'static str,
    ffmpeg: ToolCheck,
    adb: ToolCheck,
    #[serde(skip_serializing_if = "Option::is_none")]
    service: Option<service::ServiceStatus>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    local_libraries: Vec<LocalLibraryCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    power: Option<PowerCheck>,
}

#[derive(Serialize)]
struct ReadAheadDoctorStatus {
    mode: crate::readahead::ReadAheadMode,
    source: crate::readahead::ReadAheadConfigSource,
    max_workers: usize,
    chunk_kib: usize,
    max_stream_mib: usize,
    max_total_mib: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum TailscaleState {
    Running,
    Stopped,
    NotFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum TailscaleSource {
    Config,
    Detected,
    None,
}

#[derive(Serialize)]
struct TailscaleDoctorStatus {
    state: TailscaleState,
    source: TailscaleSource,
}

#[derive(Serialize)]
struct Doctor {
    #[serde(flatten)]
    diagnostics: DiagnosticsReport,
    brain_reachable: bool,
    config_path: PathBuf,
    config_ok: bool,
    secrets_path: PathBuf,
    secrets_permissions_ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    admin_token_permissions_ok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    firewall: Option<FirewallStatus>,
    scraper_plugin_installed: bool,
    debrid_plugin_installed: bool,
    custom_addon_configured: bool,
    radar_coverage: velvet_proto::radar::Coverage,
    readahead: ReadAheadDoctorStatus,
    tailscale: TailscaleDoctorStatus,
    host: HostDiagnostics,
    next_steps: Vec<String>,
}

#[derive(Deserialize)]
struct LiveLibrariesResponse {
    libraries: Vec<LiveLibraryItem>,
}

#[derive(Deserialize)]
struct LiveLibraryItem {
    id: String,
    status: String,
    #[serde(default)]
    issue: Option<LiveLibraryIssue>,
}

#[derive(Deserialize)]
struct LiveLibraryIssue {
    code: String,
    message: String,
    #[serde(default)]
    hint: Option<String>,
}

pub(super) async fn run(cli: &CliOptions, brain: Option<Url>, probe: bool) -> Result<Output> {
    let brain = configured_brain(brain)?;
    let path = config::client_config_path(cli)?;
    let loaded = config::load_client_brain(cli);
    let config_ok = loaded.is_ok();
    let config = loaded.unwrap_or_else(|_| {
        let mut config = config::BrainConfig::default();
        if cli.config_path.is_none() {
            config.anchor_client_paths(&path);
        }
        config
    });
    let mut steps = Vec::new();
    let external_brain = brain.is_some();
    if !config_ok {
        steps.push(format!("Check the TOML and types in {}.", path.display()));
    } else if !external_brain && !path.is_file() {
        steps.push("Run velvet-brain init to scaffold the local config and secrets files.".into());
    }

    let (permissions_ok, files_ok) = match crate::fs_acl::is_private_file(&config.secrets_path) {
        Ok(private) => {
            if !private {
                if cfg!(windows) {
                    steps.push(format!(
                        "Restrict {} to your Windows account: run velvet-brain init.",
                        config.secrets_path.display()
                    ));
                } else {
                    steps.push(format!(
                        "Set {} to mode 0600.",
                        config.secrets_path.display()
                    ));
                }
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

    let admin_token_path = config.data_dir.join(config::ADMIN_TOKEN_FILE);
    let admin_token_permissions_ok = match crate::fs_acl::is_private_file(&admin_token_path) {
        Ok(private) => {
            if !private {
                steps.push(format!(
                    "Restrict {} to your account and restart Velvet.",
                    admin_token_path.display()
                ));
            }
            Some(private)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(_) => Some(false),
    };

    let firewall = if !external_brain {
        check_windows_firewall(&config, &mut steps).await
    } else {
        None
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

    let tailscale = inspect_tailscale(&config, external_brain, &diagnostics).await;

    let host = inspect_host(
        &config,
        &client,
        brain_reachable,
        external_brain,
        diagnostics.ffmpeg.as_deref(),
        &mut steps,
    )
    .await;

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
    let playback_addon = diagnostics.addons.iter().any(|addon| {
        addon.playback_links
            && !matches!(
                addon.status,
                ProviderStatus::Invalid | ProviderStatus::Missing
            )
    });
    let adapter_configured = diagnostics
        .adapters
        .iter()
        .any(|a| a.enabled && a.origin.is_some() && a.status != ProviderStatus::Missing);
    let local_only = !external_brain
        && (config.has_local_libraries() || adapter_configured)
        && !diagnostics.needs_setup;
    if !local_only {
        if !scraper_plugin_installed && !custom_addon_configured {
            steps.push("For stream sources, run velvet-brain plugin install <pack.tar.gz> or add a custom Stremio addon with velvet-brain addon add <id>.".into());
        } else if scraper_plugin_installed
            && !diagnostics.builtin_scrapers
            && !custom_addon_configured
        {
            steps.push("Enable installed scrapers with velvet-brain config set scrapers.builtin true, or add a custom Stremio addon.".into());
        }
        if !debrid_plugin_installed && !playback_addon {
            steps.push("For torrent playback, run velvet-brain plugin install <pack.tar.gz>, then connect your provider.".into());
        }
    }

    if diagnostics.needs_setup {
        for (slot, role) in [("tmdb", "catalog"), ("realdebrid", "debrid")] {
            if role == "debrid" && playback_addon {
                continue;
            }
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
        if !local_only {
            probe_ok = ["catalog", "debrid"].iter().all(|role| {
                (*role == "debrid"
                    && diagnostics
                        .addons
                        .iter()
                        .any(|addon| addon.playback_links && addon.status == ProviderStatus::Ok))
                    || diagnostics
                        .slots
                        .iter()
                        .any(|slot| &slot.role == role && slot.status == ProviderStatus::Ok)
            });
        }
    }
    let addons_ok = addon_steps(&diagnostics, probe, &mut steps);
    let adapters_ok = adapter_steps(&diagnostics, probe, &mut steps);
    let streams_available = local_only
        || (scraper_plugin_installed && diagnostics.builtin_scrapers)
        || custom_addon_configured;
    let plugins_ok = local_only || !diagnostics.plugins.is_empty();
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
        && (local_only || playback_addon || debrid_plugin_installed)
        && !diagnostics.needs_setup
        && probe_ok
        && addons_ok
        && adapters_ok;
    let has_verifiable_debrid = scraper_plugin_installed
        && debrid_plugin_installed
        && diagnostics.builtin_scrapers
        && diagnostics.slots.iter().any(|slot| {
            slot.role == "debrid"
                && slot.configured
                && !slot.slot.eq_ignore_ascii_case("realdebrid")
        });
    let has_libraries = config.has_local_libraries() || adapter_configured;
    let radar_coverage = crate::radar::coverage_for(has_libraries, has_verifiable_debrid);
    Output::new(Doctor {
        diagnostics,
        brain_reachable,
        config_path: path,
        config_ok,
        secrets_path: config.secrets_path,
        secrets_permissions_ok: permissions_ok,
        admin_token_permissions_ok,
        firewall,
        scraper_plugin_installed,
        debrid_plugin_installed,
        custom_addon_configured,
        radar_coverage,
        readahead: ReadAheadDoctorStatus {
            mode: config.readahead.mode,
            source: config.readahead.source,
            max_workers: config.readahead.max_workers,
            chunk_kib: config.readahead.chunk_kib,
            max_stream_mib: config.readahead.max_stream_mib,
            max_total_mib: config.readahead.max_total_mib,
        },
        tailscale,
        host,
        next_steps: steps,
    })
    .map(|output| output.failed(!healthy))
}

#[cfg(test)]
#[tokio::test]
async fn parental_pin_stays_private_in_profiles_diagnostics_and_doctor() {
    let (tmp, state) = crate::season::radar::tests::brain().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(crate::http::serve(listener, state.clone()));
    let client = reqwest::Client::new();
    client
        .post(format!("{base}/api/v1/profiles/pin"))
        .header(
            "x-velvet-setup-token",
            state.mint_setup_token().unwrap().token,
        )
        .json(&serde_json::json!({"profile_id":"household","new_pin":"8472"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let stored = state.db.profile_pin("household").await.unwrap().unwrap();
    let profiles = client
        .get(format!("{base}/api/v1/profiles"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    let diagnostics = client
        .get(format!("{base}/api/v1/diagnostics"))
        .header(
            "x-velvet-setup-token",
            state.mint_setup_token().unwrap().token,
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    let config = tmp.path().join("velvet.toml");
    std::fs::write(
        &config,
        "[brain]\ndata_dir = 'data'\nplugins_dir = 'plugins'\n",
    )
    .unwrap();
    let opts = CliOptions {
        config_path: Some(config),
        data_dir: Some(state.config.data_dir.clone()),
        ..Default::default()
    };
    let report = run(&opts, Some(base.parse().unwrap()), false)
        .await
        .unwrap();
    assert_eq!(report.value["brain_reachable"], true);
    for output in [
        profiles,
        diagnostics,
        report.value.to_string(),
        format!("{stored:?}"),
    ] {
        assert!(!output.contains("\"8472\""));
        assert!(!output.contains(&stored.salt));
        assert!(!output.contains(&stored.hash));
    }
    server.abort();
}

async fn inspect_tailscale(
    config: &BrainConfig,
    external_brain: bool,
    diagnostics: &DiagnosticsReport,
) -> TailscaleDoctorStatus {
    if external_brain {
        return if diagnostics.tailscale_url.is_some() {
            TailscaleDoctorStatus {
                state: TailscaleState::Running,
                source: TailscaleSource::Detected,
            }
        } else {
            TailscaleDoctorStatus {
                state: TailscaleState::NotFound,
                source: TailscaleSource::None,
            }
        };
    }
    let has_config = config
        .tailscale_url
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_url = diagnostics.tailscale_url.is_some();
    let cli = crate::lan::probe_tailscale_cli().await;
    let state = match cli {
        crate::lan::TailscaleCliStatus::Running { .. } => TailscaleState::Running,
        crate::lan::TailscaleCliStatus::Stopped => {
            if has_url {
                TailscaleState::Running
            } else {
                TailscaleState::Stopped
            }
        }
        crate::lan::TailscaleCliStatus::NotFound => {
            if has_url {
                TailscaleState::Running
            } else {
                TailscaleState::NotFound
            }
        }
    };
    let source = if has_config {
        TailscaleSource::Config
    } else if has_url {
        TailscaleSource::Detected
    } else {
        TailscaleSource::None
    };
    TailscaleDoctorStatus { state, source }
}

async fn inspect_host(
    config: &BrainConfig,
    client: &BrainClient,
    brain_reachable: bool,
    external_brain: bool,
    live_ffmpeg_version: Option<&str>,
    steps: &mut Vec<String>,
) -> HostDiagnostics {
    let ffmpeg_path = crate::tools::find_ffmpeg();
    let (ffmpeg_available, ffmpeg_version) = if brain_reachable {
        match live_ffmpeg_version {
            Some(v) => (true, Some(v.to_owned())),
            None => {
                if !external_brain && let Some(local_path) = &ffmpeg_path {
                    steps.push(format!(
                        "ffmpeg is installed at {}, but the running brain has not detected it yet; run `velvet-brain service restart`.",
                        local_path.display()
                    ));
                }
                (false, None)
            }
        }
    } else {
        let ver = if !external_brain && ffmpeg_path.is_some() {
            crate::watch::supervisor::probe_ffmpeg()
                .await
                .ok()
                .map(|info| info.version)
        } else {
            None
        };
        (ver.is_some(), ver)
    };
    if !external_brain && !ffmpeg_available && ffmpeg_path.is_none() {
        #[cfg(target_os = "macos")]
        steps.push(
            "Install ffmpeg for browser/phone Watch Here remuxing (`brew install ffmpeg`), then run `velvet-brain service restart`."
                .into(),
        );
        #[cfg(windows)]
        steps.push(
            "Install ffmpeg for browser/phone Watch Here remuxing (`winget install Gyan.FFmpeg`), then run `velvet-brain service restart`."
                .into(),
        );
        #[cfg(not(any(target_os = "macos", windows)))]
        steps.push(
            "Install ffmpeg for browser/phone Watch Here remuxing, then restart velvet-brain."
                .into(),
        );
    }

    let adb_path = crate::tools::find_adb();
    let service = if external_brain {
        None
    } else {
        service::inspect_local_service().await
    };
    if !external_brain
        && !brain_reachable
        && let Some(svc) = &service
        && svc.installed
        && !svc.running
        && let Some(log) = &svc.log_path
    {
        steps.push(format!(
            "The service is installed but not running; inspect {} or run `velvet-brain service status`.",
            log.display()
        ));
    }
    if !external_brain
        && let Some(svc) = &service
        && svc.manager == service::Kind::Systemd
        && svc.installed
        && let Some(linger) = &svc.linger
        && !linger.is_enabled()
    {
        match linger.state {
            service::LingerState::Disabled => steps.push(format!(
                "Linux user lingering is disabled, so velvet-brain will stop on logout and will not start at boot; run `{}`.",
                linger.enable_command_str()
            )),
            service::LingerState::Unknown => steps.push(format!(
                "Could not verify Linux user lingering; to keep velvet-brain running after logout and reboot, run `{}`.",
                linger.enable_command_str()
            )),
            service::LingerState::Enabled => {}
        }
    }

    let local_libraries = if external_brain || config.local_libraries.is_empty() {
        Vec::new()
    } else {
        inspect_local_libraries(config, client, brain_reachable, steps).await
    };

    let power = if external_brain {
        None
    } else {
        inspect_macos_power().await
    };

    HostDiagnostics {
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        ffmpeg: ToolCheck {
            available: ffmpeg_available,
            path: (!external_brain).then_some(ffmpeg_path).flatten(),
            version: ffmpeg_version,
        },
        adb: ToolCheck {
            available: adb_path.is_some(),
            path: adb_path,
            version: None,
        },
        service,
        local_libraries,
        power,
    }
}

async fn inspect_local_libraries(
    config: &BrainConfig,
    client: &BrainClient,
    brain_reachable: bool,
    steps: &mut Vec<String>,
) -> Vec<LocalLibraryCheck> {
    let live: Option<Vec<LiveLibraryItem>> = if brain_reachable {
        match client
            .request(Method::GET, "/api/v1/local/libraries")
            .timeout(Duration::from_secs(3))
            .send()
            .await
        {
            Ok(resp) => response_json::<LiveLibrariesResponse>(resp, "local libraries")
                .await
                .ok()
                .map(|r| r.libraries),
            Err(_) => None,
        }
    } else {
        None
    };

    let mut out = Vec::with_capacity(config.local_libraries.len());
    for cfg in &config.local_libraries {
        if !cfg.enabled {
            out.push(LocalLibraryCheck {
                id: cfg.id.clone(),
                path: cfg.path.clone(),
                enabled: false,
                status: "disabled".into(),
                issue_code: None,
                issue: None,
                hint: None,
            });
            continue;
        }
        if let Some(item) = live
            .as_ref()
            .and_then(|rows| rows.iter().find(|r| r.id == cfg.id))
        {
            let (issue_code, issue_msg, hint) = match &item.issue {
                Some(i) => (
                    Some(i.code.clone()),
                    Some(i.message.clone()),
                    i.hint.clone(),
                ),
                None => (None, None, None),
            };
            if let Some(h) = &hint
                && matches!(
                    issue_code.as_deref(),
                    Some("permission_denied" | "mount_conflict")
                )
            {
                steps.push(format!("Local library {}: {h}", cfg.id));
            }
            out.push(LocalLibraryCheck {
                id: cfg.id.clone(),
                path: cfg.path.clone(),
                enabled: true,
                status: item.status.clone(),
                issue_code,
                issue: issue_msg,
                hint,
            });
            continue;
        }

        // Offline local probe: check root accessibility and macOS TCC / mount conflicts.
        let (status, issue_code, issue_msg, hint) = match crate::local::probe_root_access(cfg) {
            Ok(()) => ("accessible".into(), None, None, None),
            Err(issue) => {
                if let Some(h) = &issue.hint
                    && matches!(issue.code.as_str(), "permission_denied" | "mount_conflict")
                {
                    steps.push(format!("Local library {}: {h}", cfg.id));
                }
                (
                    "offline".into(),
                    Some(issue.code),
                    Some(issue.message),
                    issue.hint,
                )
            }
        };
        out.push(LocalLibraryCheck {
            id: cfg.id.clone(),
            path: cfg.path.clone(),
            enabled: true,
            status,
            issue_code,
            issue: issue_msg,
            hint,
        });
    }
    out
}

#[cfg(target_os = "macos")]
async fn inspect_macos_power() -> Option<PowerCheck> {
    let output = tokio::time::timeout(
        Duration::from_secs(2),
        crate::process::tokio_command("/usr/bin/pmset")
            .arg("-g")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let sleep_mins = text.lines().find_map(|line| {
        let trimmed = line.trim();
        let rest = trimmed.strip_prefix("sleep")?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        rest.split_whitespace().next()?.parse::<u64>().ok()
    })?;
    let sleep_enabled = sleep_mins > 0;
    Some(PowerCheck {
        sleep_enabled,
        hint: sleep_enabled.then(|| {
            format!(
                "macOS automatic system sleep is enabled ({sleep_mins} min). For an always-on TV brain, disable automatic sleep in System Settings → Energy / Battery."
            )
        }),
    })
}

#[cfg(not(target_os = "macos"))]
async fn inspect_macos_power() -> Option<PowerCheck> {
    None
}

/// Summarize recent ticket resolutions separately from addon health. A
/// failed link does not mean the addon or its other links stopped working.
fn addon_play_advice(addon: &velvet_proto::AddonInfo, steps: &mut Vec<String>) {
    let mut counts = std::collections::BTreeMap::new();
    for play in &addon.recent_plays {
        let advice = match play.code.as_str() {
            "ADDON_NOT_READY" => {
                "Wait a minute for the addon to finish fetching, or pick another source."
            }
            "ADDON_RATE_LIMITED" | "ADDON_RETRY_PAUSED" => "Wait a few minutes before retrying.",
            "ADDON_ACCOUNT" => "Check the provider account in the addon's settings.",
            "ADDON_BASE_URL_MISMATCH" => "Add the addon using the address in AIOStreams' BASE_URL.",
            "ADDON_P2P_REFUSED" => {
                "Pick a Usenet or debrid source. The addon's own torrent engine needs host approval."
            }
            "ADDON_PLAYBACK_BUSY" => "Wait for another stream to finish starting.",
            "PLAYBACK_EXPIRED" => "Search again for a fresh link.",
            "ADDON_STREAM_UNSUPPORTED" => "Choose a video that supports seeking.",
            "ADDON_SOURCE_GONE" | "ADDON_PLAYBACK_FAILED" => "Pick another source.",
            _ => continue,
        };
        *counts.entry((&play.code, advice)).or_insert(0) += 1;
    }
    for ((code, advice), count) in counts {
        let id = &addon.id;
        let total = addon.recent_plays.len();
        steps.push(if total == 1 {
            format!("The last play request for {id} returned {code}. {advice}")
        } else {
            format!("For {id}, {count} of the last {total} play requests returned {code}. {advice}")
        });
    }
}

/// Next steps for misconfigured or unreachable custom addons.
fn addon_steps(diagnostics: &DiagnosticsReport, probe: bool, steps: &mut Vec<String>) -> bool {
    let mut ok = true;
    for addon in &diagnostics.addons {
        if probe && let Some(note) = &addon.sample_note {
            steps.push(format!("Custom addon {}. {note}", addon.id));
        }
        addon_play_advice(addon, steps);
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

/// Next steps for misconfigured, cap-limited, or unreachable media-server adapters.
/// Only ids, origins, and sanitized problem descriptions are printed.
fn adapter_steps(diagnostics: &DiagnosticsReport, probe: bool, steps: &mut Vec<String>) -> bool {
    let mut ok = true;
    for adapter in &diagnostics.adapters {
        if !adapter.enabled {
            continue;
        }
        match adapter.status {
            ProviderStatus::Invalid => {
                ok = false;
                steps.push(match &adapter.problem {
                    Some(problem) => format!("Adapter {}: {problem}.", adapter.id),
                    None => format!(
                        "Adapter {} failed its check; inspect it with `velvet-brain adapter test {}`.",
                        adapter.id, adapter.id
                    ),
                });
            }
            ProviderStatus::Unreachable if probe => {
                ok = false;
                steps.push(format!(
                    "Check connectivity to adapter {} ({}) and retry doctor --probe.",
                    adapter.id,
                    adapter.origin.as_deref().unwrap_or("unknown origin")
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
            let (status, subscription) = match secret {
                None => (ProviderStatus::Missing, None),
                Some(key) if probe => {
                    let r = providers::probe(http, spec.name, key, trakt, None, None).await;
                    (r.status, r.subscription)
                }
                Some(_) => (ProviderStatus::Unchecked, None),
            };
            ProviderSlotStatus {
                runtime_health: None,
                subscription,
                slot: spec.name.into(),
                configured: secret.is_some(),
                label: spec.label.into(),
                role: spec.role.into(),
                status,
                account: None,
            }
        }
    }));
    let plugins = async {
        if !config.plugins_dir.is_dir() {
            return Vec::new();
        }
        // Inspect loadability without giving plugin initialization any
        // credentials. The brain's precompiled artifacts are reused as found
        // (never written or collected), so this does not recompile every
        // plugin next to a running brain.
        let artifact_cache = crate::plugin_cache_dir(&config.data_dir);
        match PluginHost::load_from_dir_inspecting(
            &config.plugins_dir,
            &artifact_cache,
            SecretConfig::default(),
        )
        .await
        {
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
                Ok(prober) => prober.diagnose_addons(&secrets.addons).await,
                Err(_) => describe_addons(&secrets.addons),
            }
        } else {
            describe_addons(&secrets.addons)
        }
    };
    let ffmpeg = async {
        crate::watch::supervisor::probe_ffmpeg()
            .await
            .ok()
            .map(|info| info.version)
    };
    let (slots, plugins, addons, ffmpeg) = tokio::join!(slots, plugins, addons, ffmpeg);
    if plugins.is_empty() && !config.has_local_libraries() {
        steps.push(format!(
            "Install the Velvet provider components in {}.",
            config.plugins_dir.display()
        ));
    }
    let adapters = crate::adapters::describe_adapters(&secrets.adapters);
    let has_enabled_adapter = adapters.iter().any(|a| {
        a.enabled && !matches!(a.status, ProviderStatus::Invalid | ProviderStatus::Missing)
    });
    let (lan_url, tailscale_url) = advertise_urls(config);
    Ok((
        DiagnosticsReport {
            version: env!("VELVET_VERSION").into(),
            brain_name: config.name.clone(),
            uptime_secs: 0,
            lan_url,
            tailscale_url,
            tailscale_name_url: None,
            require_auth: config.require_auth,
            needs_setup: !config.has_local_libraries()
                && !has_enabled_adapter
                && BrainState::secrets_need_setup(
                    &secrets,
                    addons.iter().any(|a| a.playback_links),
                ),
            ranker: velvet_ranker::kernel_engine_name().into(),
            plugins,
            slots,
            devices: Vec::new(),
            recent_resolves: Vec::new(),
            builtin_scrapers: config.builtin_scrapers,
            addons,
            adapters,
            ffmpeg,
            update: None,
        },
        secrets_ok,
    ))
}

#[cfg(windows)]
async fn check_windows_firewall(
    config: &BrainConfig,
    steps: &mut Vec<String>,
) -> Option<FirewallStatus> {
    let port = local_url(config).port_or_known_default().unwrap_or(7420);
    let mut apps = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(s) = exe.to_str() {
            apps.push(s.to_owned());
        }
        if let Some(parent) = exe.parent() {
            let win = parent.join("velvet-brainw.exe");
            if let Some(s) = win.to_str() {
                apps.push(s.to_owned());
            }
        }
    }
    let output = tokio::time::timeout(
        Duration::from_secs(4),
        crate::process::tokio_command("reg")
            .args([
                "query",
                r"HKLM\SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules",
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()
    .and_then(|r| r.ok())
    .filter(|out| out.status.success());

    let status = match output {
        Some(out) => classify_firewall_rules(&String::from_utf8_lossy(&out.stdout), port, &apps),
        None => FirewallStatus::Unknown,
    };
    match status {
        FirewallStatus::Blocked => {
            let app_hint = apps
                .first()
                .map(String::as_str)
                .unwrap_or("velvet-brain.exe");
            steps.insert(
                0,
                format!(
                    "Windows Firewall is blocking Velvet on Private networks. In an administrator PowerShell: Get-NetFirewallApplicationFilter -Program \"{app_hint}\" | Get-NetFirewallRule | Where-Object {{ $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' }} | Remove-NetFirewallRule, then add inbound Private allow rules for TCP {port} and UDP 5353."
                ),
            );
        }
        FirewallStatus::NoRule => {
            steps.push(format!(
                "Let TVs and phones reach Velvet on your LAN. In an administrator PowerShell: New-NetFirewallRule -DisplayName \"Velvet Brain\" -Direction Inbound -Protocol TCP -LocalPort {port} -Action Allow -Profile Private; New-NetFirewallRule -DisplayName \"Velvet Brain mDNS\" -Direction Inbound -Protocol UDP -LocalPort 5353 -Action Allow -Profile Private. Ensure your network profile is Private in Windows settings."
            ));
        }
        FirewallStatus::Allowed | FirewallStatus::Unknown => {}
    }
    Some(status)
}

#[cfg(not(windows))]
async fn check_windows_firewall(
    _config: &BrainConfig,
    _steps: &mut Vec<String>,
) -> Option<FirewallStatus> {
    None
}

/// Parse non-localized `Key=Value|` firewall rules from `reg query ...\FirewallRules`.
#[cfg_attr(not(windows), allow(dead_code))]
fn classify_firewall_rules(reg_output: &str, port: u16, apps: &[String]) -> FirewallStatus {
    let port_str = port.to_string();
    let apps_lc: Vec<String> = apps.iter().map(|a| a.to_ascii_lowercase()).collect();
    let mut saw_private_allow = false;
    let mut saw_private_block = false;

    for line in reg_output.lines() {
        let Some(rule_start) = line.find("v2.") else {
            continue;
        };
        let rule = &line[rule_start..];
        let mut active = false;
        let mut inbound = false;
        let mut action = "";
        let mut protocol = "";
        let mut lport = "";
        let mut app = "";
        let mut profiles: Vec<&str> = Vec::new();

        for part in rule.split('|') {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            match k {
                "Active" => active = v.eq_ignore_ascii_case("TRUE"),
                "Dir" => inbound = v.eq_ignore_ascii_case("In"),
                "Action" => action = v,
                "Protocol" => protocol = v,
                "LPort" => lport = v,
                "App" => app = v,
                "Profile" => profiles.push(v),
                _ => {}
            }
        }
        if !active || !inbound {
            continue;
        }
        // Empty Profile list means all profiles (Domain, Private, Public).
        let applies_to_private = profiles.is_empty()
            || profiles
                .iter()
                .any(|p| p.eq_ignore_ascii_case("Private") || p.eq_ignore_ascii_case("Any"));
        if !applies_to_private {
            continue;
        }
        let matches_app = !app.is_empty()
            && apps_lc
                .iter()
                .any(|candidate| app.eq_ignore_ascii_case(candidate));
        let matches_tcp_port = protocol == "6" && lport == port_str;
        if action.eq_ignore_ascii_case("Block") && (matches_app || matches_tcp_port) {
            saw_private_block = true;
        }
        if action.eq_ignore_ascii_case("Allow") && (matches_app || matches_tcp_port) {
            saw_private_allow = true;
        }
    }

    if saw_private_block {
        FirewallStatus::Blocked
    } else if saw_private_allow {
        FirewallStatus::Allowed
    } else {
        FirewallStatus::NoRule
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firewall_rule_classifier_detects_block_allow_and_no_rule() {
        let apps = vec![r"C:\Users\me\AppData\Local\Velvet\bin\velvet-brain.exe".into()];
        let blocked = r"    {1}    REG_SZ    v2.31|Action=Block|Active=TRUE|Dir=In|Profile=Private|App=C:\Users\me\AppData\Local\Velvet\bin\velvet-brain.exe|Name=Velvet|";
        assert_eq!(
            classify_firewall_rules(blocked, 7420, &apps),
            FirewallStatus::Blocked
        );

        // Windows' first-run prompt commonly creates Allow on Private + Block on Public.
        let private_allow_public_block = concat!(
            r"    {1}    REG_SZ    v2.31|Action=Block|Active=TRUE|Dir=In|Profile=Public|App=C:\Users\me\AppData\Local\Velvet\bin\velvet-brain.exe|",
            "\n",
            r"    {2}    REG_SZ    v2.31|Action=Allow|Active=TRUE|Dir=In|Profile=Private|App=C:\Users\me\AppData\Local\Velvet\bin\velvet-brain.exe|"
        );
        assert_eq!(
            classify_firewall_rules(private_allow_public_block, 7420, &apps),
            FirewallStatus::Allowed
        );

        let allowed_port = r"    {2}    REG_SZ    v2.31|Action=Allow|Active=TRUE|Dir=In|Protocol=6|Profile=Private|LPort=7420|Name=Velvet Brain|";
        assert_eq!(
            classify_firewall_rules(allowed_port, 7420, &apps),
            FirewallStatus::Allowed
        );

        let inactive =
            r"    {3}    REG_SZ    v2.31|Action=Allow|Active=FALSE|Dir=In|Protocol=6|LPort=7420|";
        assert_eq!(
            classify_firewall_rules(inactive, 7420, &apps),
            FirewallStatus::NoRule
        );
    }
}
