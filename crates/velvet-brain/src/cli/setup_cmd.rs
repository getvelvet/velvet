//! `velvet-brain setup`: single-command guided onboarding across Linux, macOS, and Windows.
//!
//! Runs idempotent config/secrets scaffolding, installs and starts the OS background
//! service (unless `--no-service`), waits for local Brain readiness, probes optional
//! `ffmpeg` availability for Watch Here with OS-specific install hints, mints a fresh
//! `/remote#setup?token=...` link, renders a scannable UTF-8 terminal QR code, and
//! optionally opens the browser in interactive terminals.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::Method;
use serde::Serialize;
use serde_json::{Value, json};
use url::Url;
use velvet_proto::{DiagnosticsReport, SetupTokenResponse};

use super::{
    BrainClient, Output, absolute, init::advertise_urls, is_loopback, local_admin_token, local_url,
    qr, response_json, service,
};
use crate::config::{self, BrainConfig, CliOptions};

pub struct SetupOptions {
    pub no_service: bool,
    pub no_open: bool,
    pub non_interactive: bool,
    pub json: bool,
}

#[derive(Debug, Clone, Serialize)]
struct FfmpegInfo {
    available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    install_hint: Option<String>,
}

pub(super) async fn run(cli: &CliOptions, options: SetupOptions) -> Result<Output> {
    // 1. Resolve target config path and scaffold idempotently.
    let raw_cfg = config::client_config_path(cli)?;
    let config_path = absolute(&raw_cfg)?;
    let adjacent_secrets = config_path.with_file_name("secrets.toml");
    if adjacent_secrets == config_path {
        bail!("config path must differ from secrets.toml");
    }
    let created_config = config::scaffold_config(&config_path, Some(&adjacent_secrets))?;

    let effective_cli = CliOptions {
        config_path: Some(config_path.clone()),
        ..cli.clone()
    };
    let brain = config::load_brain(&effective_cli)?;
    let secrets_path = absolute(&brain.secrets_path)?;
    if secrets_path == config_path
        || secrets_path.canonicalize().ok() == config_path.canonicalize().ok()
    {
        bail!("config and secrets paths must differ");
    }
    let created_secrets = config::scaffold_secrets(&secrets_path)?;
    let (lan_url, tailscale_url) = advertise_urls(&brain);

    let mut next_steps: Vec<String> = Vec::new();
    let mut service_value: Option<Value> = None;
    let mut service_linger: Option<service::LingerStatus> = None;
    let mut service_started = false;
    let mut service_reused = false;
    let mut service_failed = false;

    // 2. Install or reuse OS background service unless --no-service was passed.
    if !options.no_service {
        if let Some(existing) = service::inspect_local_service().await
            && existing.installed
            && existing.running
            && service_unit_matches_config(&existing.path, &config_path)
        {
            service_reused = true;
            service_started = true;
            let mut obj = json!({
                "manager": existing.manager,
                "path": existing.path,
                "log_path": existing.log_path,
                "installed": true,
                "started": true,
                "reused": true,
                "pid": existing.pid,
            });
            if existing.manager == service::Kind::Systemd {
                let (linger, linger_actions) =
                    service::ensure_systemd_linger_locked(&existing.path).await;
                let reboot_persistence = linger.is_enabled();
                if !reboot_persistence {
                    obj["code"] = json!("linger_required");
                }
                obj["reboot_persistence"] = json!(reboot_persistence);
                obj["linger"] = serde_json::to_value(&linger)?;
                if !linger_actions.is_empty() {
                    obj["actions"] = serde_json::to_value(&linger_actions)?;
                }
                service_linger = Some(linger);
            }
            service_value = Some(obj);
        } else {
            match service::install(&effective_cli, None, false).await {
                Ok(out) => {
                    service_started = out
                        .value
                        .get("started")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    service_failed = !service_started;
                    service_linger = out.value.get("linger").and_then(|v| {
                        serde_json::from_value::<service::LingerStatus>(v.clone()).ok()
                    });
                    service_value = Some(out.value);
                }
                Err(err) => {
                    service_failed = true;
                    service_value = Some(json!({
                        "installed": false,
                        "started": false,
                        "error": format!("{err:#}"),
                    }));
                    next_steps.push(format!(
                        "Start Velvet Brain manually: velvet-brain serve --config {}",
                        config_path.display()
                    ));
                }
            }
        }
        if let Some(linger) = &service_linger
            && !linger.is_enabled()
        {
            next_steps.push(format!(
                "Enable Linux user lingering so Velvet keeps running after logout and reboot: {}",
                linger.enable_command_str()
            ));
        }
    }

    // 3. Wait for local Brain readiness (/health + admin.token).
    let base = local_url(&brain);
    let wait_budget = if !options.no_service && service_started {
        Duration::from_secs(15)
    } else {
        Duration::from_millis(500)
    };
    let brain_reachable = wait_for_brain_ready(&base, &brain, wait_budget).await;

    if !brain_reachable {
        if options.no_service {
            next_steps.push(format!(
                "Start Velvet Brain: velvet-brain serve --config {}",
                config_path.display()
            ));
            next_steps.push(format!(
                "Then mint a browser setup link: velvet-brain setup-url --config {}",
                config_path.display()
            ));
        } else {
            next_steps.push(
                "Brain did not respond on /health yet. Inspect logs with `velvet-brain service status`."
                    .into(),
            );
        }
    }

    // 4. Probe optional ffmpeg availability (preferring live Brain diagnostics when reachable).
    let live_ffmpeg = if brain_reachable {
        fetch_live_ffmpeg(&base, &brain).await
    } else {
        None
    };
    let ffmpeg = inspect_ffmpeg(live_ffmpeg).await;
    if !ffmpeg.available
        && let Some(hint) = &ffmpeg.install_hint
    {
        next_steps.push(format!(
            "Optional (for phone/browser Watch Here remuxing): {hint}"
        ));
    }

    // 5. Mint a fresh short-lived /remote#setup?token=... link from the local Brain.
    let setup_token = if brain_reachable {
        match mint_local_setup_url(&base, &brain, &lan_url, tailscale_url.as_deref()).await {
            Ok(token) => Some(token),
            Err(err) => {
                next_steps.push(format!(
                    "Could not mint setup link automatically ({err:#}); run `velvet-brain setup-url --config {}`.",
                    config_path.display()
                ));
                None
            }
        }
    } else {
        None
    };

    if cfg!(target_os = "macos") && !options.no_service {
        next_steps.push(
            "Approve macOS's Local Network prompt if shown so TVs auto-discover Velvet.".into(),
        );
    }

    // 6. Optionally open the setup URL in the local browser when interactive.
    let interactive = !options.json
        && !options.non_interactive
        && io::stdin().is_terminal()
        && io::stdout().is_terminal();

    let mut opened_browser = false;
    if interactive
        && !options.no_open
        && !is_ssh_session()
        && let Some(setup) = &setup_token
        && can_launch_browser_env()
        && prompt_open_browser()
    {
        opened_browser = open_url_in_browser(&setup.setup_url).is_ok();
    }

    // 7. Build human-readable output (with compact UTF-8 QR code for non-loopback LAN URLs).
    let qr_text = if !options.json
        && let Some(setup) = &setup_token
        && let Ok(parsed) = Url::parse(&setup.setup_url)
        && !is_loopback(&parsed)
    {
        qr::render_terminal_qr(&setup.setup_url, qr::should_use_ansi()).ok()
    } else {
        None
    };

    let human = format_human_summary(
        &config_path,
        &secrets_path,
        &brain,
        created_config,
        created_secrets,
        &lan_url,
        tailscale_url.as_deref(),
        options.no_service,
        service_started,
        service_reused,
        service_linger.as_ref(),
        brain_reachable,
        &ffmpeg,
        setup_token.as_ref(),
        qr_text.as_deref(),
        opened_browser,
        &next_steps,
    );

    // Service-managed setup requires the Brain to be reachable AND a setup link minted.
    // `--no-service` intentionally succeeds in scaffold-only mode when Brain isn't running yet.
    let failed =
        !options.no_service && (service_failed || !brain_reachable || setup_token.is_none());

    let payload = json!({
        "config_path": config_path,
        "secrets_path": secrets_path,
        "data_dir": brain.data_dir,
        "plugins_dir": brain.plugins_dir,
        "created_config": created_config,
        "created_secrets": created_secrets,
        "lan_url": lan_url,
        "tailscale_url": tailscale_url,
        "service": service_value,
        "brain_reachable": brain_reachable,
        "ffmpeg": ffmpeg,
        "setup": setup_token,
        "opened_browser": opened_browser,
        "next_steps": next_steps,
    });

    Ok(Output::new(payload)?.human(human).failed(failed))
}

fn service_unit_matches_config(unit_path: &Path, config_path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(unit_path) else {
        return false;
    };
    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let Some(extracted) = extract_service_config_arg(&text) else {
        return false;
    };
    let extracted_abs =
        absolute(Path::new(&extracted)).unwrap_or_else(|_| PathBuf::from(&extracted));
    if cfg!(windows) {
        extracted_abs
            .to_string_lossy()
            .eq_ignore_ascii_case(&config_path.to_string_lossy())
    } else {
        extracted_abs == config_path
    }
}

/// Extract the exact `--config` argument value from a systemd unit, launchd plist,
/// or Windows Task Scheduler XML file (avoiding substring false positives).
fn extract_service_config_arg(unit_text: &str) -> Option<String> {
    // 1. launchd plist: `<string>--config</string>` followed by `<string>PATH</string>`
    if let Some((_, after)) = unit_text.split_once("<string>--config</string>") {
        let after = after.trim_start();
        if let Some(rest) = after.strip_prefix("<string>")
            && let Some((val, _)) = rest.split_once("</string>")
        {
            return Some(unescape_xml(val));
        }
    }
    // 2. Windows Task Scheduler XML: `<Arguments>... --config "PATH" ...</Arguments>`
    if let Some((_, after)) = unit_text.split_once("<Arguments>")
        && let Some((args_xml, _)) = after.split_once("</Arguments>")
    {
        let args = unescape_xml(args_xml);
        if let Some(val) = extract_flag_value(&args, "--config") {
            return Some(val);
        }
    }
    // 3. systemd unit: `ExecStart=... --config PATH ...`
    for line in unit_text.lines() {
        let trimmed = line.trim();
        if let Some(exec) = trimmed.strip_prefix("ExecStart=")
            && let Some(val) = extract_flag_value(exec, "--config")
        {
            return Some(val);
        }
    }
    None
}

fn unescape_xml(raw: &str) -> String {
    raw.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn extract_flag_value(cmdline: &str, flag: &str) -> Option<String> {
    let tokens = split_quoted_tokens(cmdline);
    for pair in tokens.windows(2) {
        if pair[0] == flag && !pair[1].is_empty() {
            return Some(pair[1].clone());
        }
    }
    for tok in &tokens {
        if let Some(val) = tok.strip_prefix(&format!("{flag}="))
            && !val.is_empty()
        {
            return Some(val.to_owned());
        }
    }
    None
}

fn split_quoted_tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some('"') if ch == '\\' => {
                if let Some(&next) = chars.peek()
                    && (next == '"' || next == '\\')
                {
                    cur.push(chars.next().unwrap());
                } else {
                    cur.push('\\');
                }
            }
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

async fn wait_for_brain_ready(base: &Url, config: &BrainConfig, timeout: Duration) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(500))
        .timeout(Duration::from_secs(2))
        .build()
    else {
        return false;
    };
    let health_url = base.join("/health").expect("valid /health URL");
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(resp) = client.get(health_url.clone()).send().await
            && resp.status().is_success()
        {
            // Give the Brain a short window to finish writing admin.token if it just started.
            let token_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while local_admin_token(base, Some(config)).is_none()
                && tokio::time::Instant::now() < token_deadline
            {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn fetch_live_ffmpeg(base: &Url, config: &BrainConfig) -> Option<String> {
    let client = BrainClient::new(base.clone(), Some(config)).ok()?;
    let resp = client
        .request(Method::GET, "/api/v1/diagnostics")
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .ok()?;
    let diag = response_json::<DiagnosticsReport>(resp, "brain diagnostics")
        .await
        .ok()?;
    diag.ffmpeg
}

async fn inspect_ffmpeg(live_version: Option<String>) -> FfmpegInfo {
    let found_path = crate::tools::find_ffmpeg();
    if let Some(version) = live_version {
        return FfmpegInfo {
            available: true,
            path: found_path,
            version: Some(version),
            install_hint: None,
        };
    }
    if let Some(path) = found_path {
        let version = crate::watch::supervisor::probe_ffmpeg()
            .await
            .ok()
            .map(|info| info.version);
        return FfmpegInfo {
            available: true,
            path: Some(path),
            version,
            install_hint: None,
        };
    }
    FfmpegInfo {
        available: false,
        path: None,
        version: None,
        install_hint: Some(ffmpeg_install_hint()),
    }
}

pub(super) fn ffmpeg_install_hint() -> String {
    if cfg!(target_os = "macos") {
        "brew install ffmpeg".into()
    } else if cfg!(windows) {
        "winget install Gyan.FFmpeg".into()
    } else {
        linux_ffmpeg_hint()
    }
}

fn linux_ffmpeg_hint() -> String {
    if let Ok(os_release) = std::fs::read_to_string("/etc/os-release") {
        let lower = os_release.to_ascii_lowercase();
        if lower.contains("debian") || lower.contains("ubuntu") || lower.contains("raspbian") {
            return "sudo apt install ffmpeg".into();
        }
        if lower.contains("fedora") || lower.contains("rhel") || lower.contains("centos") {
            return "sudo dnf install ffmpeg".into();
        }
        if lower.contains("arch") || lower.contains("manjaro") {
            return "sudo pacman -S ffmpeg".into();
        }
        if lower.contains("alpine") {
            return "apk add ffmpeg".into();
        }
        if lower.contains("opensuse") || lower.contains("suse") {
            return "sudo zypper install ffmpeg".into();
        }
    }
    "Install ffmpeg via your package manager (e.g. sudo apt install ffmpeg or sudo dnf install ffmpeg)".into()
}

async fn mint_local_setup_url(
    base: &Url,
    config: &BrainConfig,
    lan_url: &str,
    tailscale_url: Option<&str>,
) -> Result<SetupTokenResponse> {
    let client = BrainClient::new(base.clone(), Some(config))?;
    let response = client
        .request(Method::POST, "/api/v1/setup/token")
        .send()
        .await
        .context("could not reach local brain to mint a setup URL")?;
    let setup: SetupTokenResponse = response_json(response, "setup token request").await?;
    validate_local_setup_url(&setup, base, lan_url, tailscale_url)?;
    Ok(setup)
}

/// Strictly validate that the minted setup URL points back to this local Brain's exact
/// `(scheme, host, port)` origin, keeps the token solely in the `#` fragment, and has
/// exact `/remote` path.
pub(super) fn validate_local_setup_url(
    setup: &SetupTokenResponse,
    local_base: &Url,
    lan_url: &str,
    tailscale_url: Option<&str>,
) -> Result<()> {
    let url = Url::parse(&setup.setup_url).context("brain returned an invalid setup URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.path() != "/remote"
    {
        bail!("brain returned an unexpected setup URL shape");
    }
    let valid_token = setup.token.len() == 64 && setup.token.bytes().all(|b| b.is_ascii_hexdigit());
    let fragment = url.fragment().unwrap_or_default();
    let expected_a = format!("setup?token={}", setup.token);
    let expected_b = format!("setup&token={}", setup.token);
    if !valid_token || (fragment != expected_a && fragment != expected_b) {
        bail!("brain setup URL fragment did not match expected token format");
    }
    let candidate_origin = url.origin().ascii_serialization();
    let mut allowed_origins: Vec<String> = [Some(lan_url), tailscale_url]
        .into_iter()
        .flatten()
        .filter_map(|raw| Some(Url::parse(raw).ok()?.origin().ascii_serialization()))
        .collect();
    allowed_origins.push(local_base.origin().ascii_serialization());
    let local_port = local_base.port_or_known_default();
    let same_loopback_origin = is_loopback(&url)
        && url.scheme() == local_base.scheme()
        && url.port_or_known_default() == local_port;
    let origin_ok = same_loopback_origin
        || allowed_origins
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&candidate_origin));
    if !origin_ok {
        bail!("brain setup URL origin did not match this local Brain");
    }
    Ok(())
}

fn is_ssh_session() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("SSH_CLIENT").is_some()
        || std::env::var_os("SSH_TTY").is_some()
}

fn can_launch_browser_env() -> bool {
    if cfg!(target_os = "macos") || cfg!(windows) {
        true
    } else {
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
    }
}

fn prompt_open_browser() -> bool {
    eprint!("Open setup page in your browser? [Y/n] ");
    let _ = io::stderr().flush();
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line).is_err() {
        return false;
    }
    let answer = line.trim().to_ascii_lowercase();
    answer.is_empty() || answer == "y" || answer == "yes"
}

fn open_url_in_browser(raw_url: &str) -> Result<()> {
    let parsed = Url::parse(raw_url).context("invalid URL for browser launch")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("refusing to open non-HTTP(S) URL in browser");
    }
    #[cfg(target_os = "macos")]
    {
        crate::process::std_command("/usr/bin/open")
            .arg(parsed.as_str())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("could not launch /usr/bin/open")?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        crate::process::std_command("xdg-open")
            .arg(parsed.as_str())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("could not launch xdg-open")?;
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        let op: Vec<u16> = std::ffi::OsStr::new("open")
            .encode_wide()
            .chain(Some(0))
            .collect();
        let target: Vec<u16> = std::ffi::OsStr::new(parsed.as_str())
            .encode_wide()
            .chain(Some(0))
            .collect();
        // SW_SHOWNORMAL = 1
        // SAFETY: `op` and `target` are NUL-terminated UTF-16 strings; `ShellExecuteW`
        // invokes the system URL handler directly without cmd.exe shell parsing.
        let res = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            )
        };
        if (res as isize) <= 32 {
            bail!(
                "ShellExecuteW failed to open browser (code {})",
                res as isize
            );
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn format_human_summary(
    config_path: &Path,
    secrets_path: &Path,
    brain: &BrainConfig,
    created_config: bool,
    created_secrets: bool,
    lan_url: &str,
    tailscale_url: Option<&str>,
    no_service: bool,
    service_started: bool,
    service_reused: bool,
    service_linger: Option<&service::LingerStatus>,
    brain_reachable: bool,
    ffmpeg: &FfmpegInfo,
    setup_token: Option<&SetupTokenResponse>,
    qr_text: Option<&str>,
    opened_browser: bool,
    next_steps: &[String],
) -> String {
    let mut lines = Vec::new();
    lines.push("Velvet Brain Setup".to_owned());
    lines.push(format!(
        "  config:    {} ({})",
        config_path.display(),
        if created_config {
            "created"
        } else {
            "existing"
        }
    ));
    lines.push(format!(
        "  secrets:   {} ({})",
        secrets_path.display(),
        if created_secrets {
            "created"
        } else {
            "existing"
        }
    ));
    lines.push(format!("  data:      {}", brain.data_dir.display()));
    lines.push(format!("  plugins:   {}", brain.plugins_dir.display()));
    lines.push(format!("  LAN URL:   {lan_url}"));
    if let Some(ts) = tailscale_url {
        lines.push(format!("  Tailscale: {ts}"));
    }
    let linger_incomplete = service_linger.is_some_and(|l| !l.is_enabled());
    let service_line = if no_service {
        "skipped (--no-service)".to_owned()
    } else if service_reused {
        if linger_incomplete {
            "running (reused existing service; reboot persistence incomplete)".to_owned()
        } else {
            "running (reused existing service)".to_owned()
        }
    } else if service_started {
        if linger_incomplete {
            "installed and running (reboot persistence incomplete)".to_owned()
        } else {
            "installed and running".to_owned()
        }
    } else {
        "not started (check `velvet-brain service status`)".to_owned()
    };
    lines.push(format!("  service:   {service_line}"));
    if let Some(linger) = service_linger {
        let linger_line = match linger.state {
            service::LingerState::Enabled => {
                if linger.enabled_now == Some(true) {
                    "enabled (enabled automatically; persists after logout and reboot)".to_owned()
                } else {
                    "enabled (persists after logout and reboot)".to_owned()
                }
            }
            service::LingerState::Disabled => format!(
                "disabled (reboot persistence incomplete — run: {})",
                linger.enable_command_str()
            ),
            service::LingerState::Unknown => format!(
                "unknown (reboot persistence not verified — run: {})",
                linger.enable_command_str()
            ),
        };
        lines.push(format!("  linger:    {linger_line}"));
    }
    lines.push(format!(
        "  brain:     {}",
        if brain_reachable {
            "ready"
        } else {
            "not reachable"
        }
    ));
    if ffmpeg.available {
        let ver = ffmpeg.version.as_deref().unwrap_or("installed");
        lines.push(format!("  ffmpeg:    available ({ver})"));
    } else {
        lines.push(format!(
            "  ffmpeg:    not found (optional for phone/browser Watch Here; install: {})",
            ffmpeg.install_hint.as_deref().unwrap_or("install ffmpeg")
        ));
    }

    if let Some(setup) = setup_token {
        lines.push(String::new());
        lines.push(format!(
            "Setup link (valid for {} min — open on your phone or laptop):",
            setup.expires_in_secs / 60
        ));
        lines.push(format!("  {}", setup.setup_url));
        if opened_browser {
            lines.push("  (Opened in your default browser.)".to_owned());
        }
        if let Some(qr) = qr_text {
            lines.push(String::new());
            lines.push("Scan with your phone camera:".to_owned());
            lines.push(qr.to_owned());
        }
    }

    if !next_steps.is_empty() {
        lines.push(String::new());
        lines.push("Next steps:".to_owned());
        for step in next_steps {
            lines.push(format!("  - {step}"));
        }
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_local_setup_url_strictly() {
        let local_base = Url::parse("http://127.0.0.1:7420").unwrap();
        let token = "a".repeat(64);
        let good = SetupTokenResponse {
            token: token.clone(),
            expires_in_secs: 900,
            setup_url: format!("http://192.168.1.50:7420/remote#setup?token={token}"),
        };
        assert!(
            validate_local_setup_url(&good, &local_base, "http://192.168.1.50:7420", None).is_ok()
        );

        // Wrong port on same host rejected
        let wrong_port = SetupTokenResponse {
            token: token.clone(),
            expires_in_secs: 900,
            setup_url: format!("http://192.168.1.50:9999/remote#setup?token={token}"),
        };
        assert!(
            validate_local_setup_url(&wrong_port, &local_base, "http://192.168.1.50:7420", None)
                .is_err()
        );

        // Loopback on same port always allowed for local Brain
        let local = SetupTokenResponse {
            token: token.clone(),
            expires_in_secs: 900,
            setup_url: format!("http://127.0.0.1:7420/remote#setup?token={token}"),
        };
        assert!(
            validate_local_setup_url(&local, &local_base, "http://192.168.1.50:7420", None).is_ok()
        );

        // Phishing host rejected
        let evil = SetupTokenResponse {
            token: token.clone(),
            expires_in_secs: 900,
            setup_url: format!("https://evil.example/remote#setup?token={token}"),
        };
        assert!(
            validate_local_setup_url(&evil, &local_base, "http://192.168.1.50:7420", None).is_err()
        );

        // Legacy query-param token rejected
        let query_leak = SetupTokenResponse {
            token: token.clone(),
            expires_in_secs: 900,
            setup_url: format!("http://192.168.1.50:7420/remote?setup_token={token}"),
        };
        assert!(
            validate_local_setup_url(&query_leak, &local_base, "http://192.168.1.50:7420", None)
                .is_err()
        );

        // Unexpected path rejected
        let wrong_path = SetupTokenResponse {
            token,
            expires_in_secs: 900,
            setup_url: format!(
                "http://192.168.1.50:7420/other#setup?token={}",
                "a".repeat(64)
            ),
        };
        assert!(
            validate_local_setup_url(&wrong_path, &local_base, "http://192.168.1.50:7420", None)
                .is_err()
        );
    }

    #[test]
    fn service_config_extraction_avoids_substring_false_positives() {
        let plist = "<array><string>/bin/velvet-brain</string><string>serve</string><string>--config</string><string>/home/user/.config/velvet/velvet.toml.backup</string></array>";
        assert_eq!(
            extract_service_config_arg(plist).as_deref(),
            Some("/home/user/.config/velvet/velvet.toml.backup")
        );
        let systemd = "ExecStart=\"/usr/local/bin/velvet-brain\" serve --config \"/home/user/.config/velvet/velvet.toml\"\n";
        assert_eq!(
            extract_service_config_arg(systemd).as_deref(),
            Some("/home/user/.config/velvet/velvet.toml")
        );
        let xml = "<Arguments>serve --config &quot;C:\\Users\\a\\AppData\\Roaming\\Velvet\\velvet.toml&quot;</Arguments>";
        assert_eq!(
            extract_service_config_arg(xml).as_deref(),
            Some(r"C:\Users\a\AppData\Roaming\Velvet\velvet.toml")
        );
    }

    #[test]
    fn setup_human_summary_reflects_systemd_linger_state_honestly() {
        let brain = BrainConfig::default();
        let ffmpeg = FfmpegInfo {
            available: true,
            path: None,
            version: Some("7.0".into()),
            install_hint: None,
        };
        let disabled = service::LingerStatus {
            state: service::LingerState::Disabled,
            user: Some("alice".into()),
            managed_by_velvet: false,
            enabled_now: Some(false),
            enable_command: Some("sudo loginctl enable-linger alice".into()),
            detail: Some("permission denied".into()),
        };
        let steps = vec![
            "Enable Linux user lingering so Velvet keeps running after logout and reboot: sudo loginctl enable-linger alice"
                .to_owned(),
        ];
        let summary = format_human_summary(
            Path::new("/tmp/velvet.toml"),
            Path::new("/tmp/secrets.toml"),
            &brain,
            true,
            true,
            "http://192.168.1.50:7420",
            None,
            false,
            true,
            false,
            Some(&disabled),
            true,
            &ffmpeg,
            None,
            None,
            false,
            &steps,
        );
        assert!(summary.contains("reboot persistence incomplete"));
        assert!(summary.contains("sudo loginctl enable-linger alice"));

        let enabled = service::LingerStatus {
            state: service::LingerState::Enabled,
            user: Some("alice".into()),
            managed_by_velvet: true,
            enabled_now: Some(true),
            enable_command: None,
            detail: None,
        };
        let ok_summary = format_human_summary(
            Path::new("/tmp/velvet.toml"),
            Path::new("/tmp/secrets.toml"),
            &brain,
            false,
            false,
            "http://192.168.1.50:7420",
            None,
            false,
            true,
            false,
            Some(&enabled),
            true,
            &ffmpeg,
            None,
            None,
            false,
            &[],
        );
        assert!(ok_summary.contains("enabled automatically; persists after logout and reboot"));
        assert!(!ok_summary.contains("reboot persistence incomplete"));
    }
}
