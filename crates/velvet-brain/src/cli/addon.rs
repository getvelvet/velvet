//! `velvet-brain addon list|add|remove`: manage custom Stremio addons in the
//! local `secrets.toml`.
//!
//! The brain host operator is trusted, so this is the one place that can set
//! `allow_private_network` (LAN/self-hosted addons). The addon URL is a
//! secret: it is read from stdin (with echo disabled on a terminal) and never
//! accepted as an argument, because argv shows up in `ps`, shell history, and
//! process accounting.

use std::io::{IsTerminal, Read, Write};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::Method;
use serde_json::json;
use velvet_plugins::{
    AddonError, AddonProber, AddonSecret, MAX_ADDON_TIMEOUT_MS, MIN_ADDON_TIMEOUT_MS, NetworkScope,
    addon_timeout, describe_addons, is_reserved_addon_id, normalize_addon_url, sanitize_label,
    valid_addon_id,
};
use velvet_proto::{AddonInfo, ProviderStatus};

use super::{BrainClient, Output, local_url};
use crate::config::{self, BrainConfig, CliOptions};

/// Upper bound for the URL read from stdin.
const MAX_URL_INPUT: u64 = 8 * 1024;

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

/// Restores terminal echo when dropped.
#[cfg(unix)]
struct EchoOff(bool);

#[cfg(unix)]
impl EchoOff {
    fn new() -> Self {
        let off = std::process::Command::new("stty")
            .arg("-echo")
            .stdin(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        Self(off)
    }
}

#[cfg(unix)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        if self.0 {
            let _ = std::process::Command::new("stty")
                .arg("echo")
                .stdin(std::process::Stdio::inherit())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

/// Restores Windows console input echo when dropped.
#[cfg(windows)]
struct EchoOff(Option<(windows_sys::Win32::Foundation::HANDLE, u32)>);

#[cfg(windows)]
impl EchoOff {
    fn new() -> Self {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
        };

        // SAFETY: queries and updates the current process's stdin console mode.
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return Self(None);
            }
            let mut mode = 0u32;
            if GetConsoleMode(handle, &mut mode) == 0 {
                return Self(None);
            }
            if SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) == 0 {
                return Self(None);
            }
            Self(Some((handle, mode)))
        }
    }
}

#[cfg(windows)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        if let Some((handle, original_mode)) = self.0 {
            // SAFETY: restores the console mode captured in `EchoOff::new`.
            unsafe {
                windows_sys::Win32::System::Console::SetConsoleMode(handle, original_mode);
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
struct EchoOff;

#[cfg(not(any(unix, windows)))]
impl EchoOff {
    fn new() -> Self {
        Self
    }
}

/// Read the addon URL from stdin: a hidden prompt on a terminal, otherwise
/// the whole (bounded) input.
async fn read_url_from_stdin() -> Result<String> {
    let raw = if std::io::stdin().is_terminal() {
        eprint!("Addon URL (manifest or stremio:// link, input hidden): ");
        let _ = std::io::stderr().flush();
        let echo = EchoOff::new();
        // A detached thread does the blocking read, so Ctrl-C can restore
        // terminal echo (the guard drops) and exit without waiting on it.
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let result = std::io::stdin()
                .lock()
                .take(MAX_URL_INPUT)
                .read_line_into(&mut line)
                .map(|_| line);
            let _ = tx.send(result);
        });
        let line = tokio::select! {
            line = rx => line.context("could not read the addon URL")?.context("could not read the addon URL")?,
            _ = tokio::signal::ctrl_c() => {
                drop(echo);
                eprintln!();
                bail!("cancelled");
            }
        };
        drop(echo);
        eprintln!();
        line
    } else {
        let mut raw = String::new();
        std::io::stdin()
            .lock()
            .take(MAX_URL_INPUT)
            .read_to_string(&mut raw)
            .context("could not read the addon URL from stdin")?;
        raw
    };
    let raw = raw.trim().to_owned();
    if raw.is_empty() {
        bail!("no addon URL on stdin. Pipe it in, e.g. velvet-brain addon add aio < url.txt");
    }
    Ok(raw)
}

trait ReadLineInto {
    fn read_line_into(&mut self, out: &mut String) -> std::io::Result<usize>;
}

impl<R: Read> ReadLineInto for R {
    fn read_line_into(&mut self, out: &mut String) -> std::io::Result<usize> {
        let mut byte = [0u8; 1];
        let mut bytes = Vec::new();
        while self.read(&mut byte)? == 1 && byte[0] != b'\n' {
            bytes.push(byte[0]);
        }
        let text = String::from_utf8(bytes).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "input is not UTF-8")
        })?;
        out.push_str(&text);
        Ok(text.len())
    }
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
        if let Ok(sample) = prober
            .sample(&url, scope, addon_timeout(options.timeout_ms))
            .await
            && sample.streams > 0
            && sample.torrents == 0
            && sample.links == 0
        {
            warnings.push(format!(
                "The addon returned {} streams but none are playable in Velvet: no torrents and no debrid links with a known size. Check the addon's configuration.",
                sample.streams
            ));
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
