use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

use crate::local::validate_libraries;
pub use crate::local::{LocalLibraryConfig, LocalLibraryKind};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use velvet_plugins::{AdapterSecret, AddonSecret, SecretConfig};

pub(crate) const ADMIN_TOKEN_FILE: &str = "admin.token";
pub(crate) const MCP_TOKEN_FILE: &str = "mcp.token";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebridIpPolicy {
    SingleIp,
    MultiIp,
    Conservative,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DebridProviderConfig {
    #[serde(default)]
    pub ip_policy: Option<DebridIpPolicy>,
    #[serde(default)]
    pub readahead_workers: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct BrainConfig {
    pub name: String,
    pub bind_addr: String,
    pub data_dir: PathBuf,
    pub plugins_dir: PathBuf,
    pub enable_web_remote: bool,
    pub lan_url: Option<String>,
    pub tailscale_url: Option<String>,
    pub web_remote_dir: PathBuf,
    pub warm_interval_mins: u64,
    /// Minutes between background inventory syncs of each media-server adapter. `0` is off.
    pub adapter_sync_interval_mins: u64,
    pub prewarm_artwork: bool,
    pub secrets_path: PathBuf,
    /// Enforce `Authorization: Bearer <token>` (from the pairing exchange) on
    /// every API/WS route except health and pairing. Off by default so
    /// existing Fire TV / LAN web-remote setups keep working.
    pub require_auth: bool,
    /// Override automatic mDNS advertisement on non-loopback listeners.
    pub enable_mdns: Option<bool>,
    /// Run the bundled public scraper plugins (`[scrapers] builtin`).
    /// Custom Stremio addons from `secrets.toml` always run.
    pub builtin_scrapers: bool,
    /// Allow online episode timestamp sync and lookups (IntroDB bulk snapshot and AniSkip).
    pub segments_online: bool,
    /// Stream trailers through the Brain (`[trailer] proxy = true`). Lets TVs play
    /// trailers when YouTube refuses their direct googlevideo request (e.g. Fire OS 6).
    pub trailer_proxy: bool,
    /// Check GitHub Releases in the background for newer Velvet versions (zero telemetry).
    /// Opt-out via `[brain] update_check = false`, `VELVET_UPDATE_CHECK=false`, or
    /// `VELVET_NO_UPDATE_CHECK=1`.
    pub update_check: bool,
    /// TMDb v3 API base for the brain's own TMDb calls (crosswalk, seasons,
    /// alternative titles). `None` = `https://api.themoviedb.org/3`. Never
    /// read from config files: an internal seam for local test doubles.
    pub tmdb_api_base: Option<String>,
    /// Internal test-only seam for the background update checker's GitHub API base.
    /// Never read from config files or environment variables.
    pub update_api_base: Option<String>,
    /// Path of the loaded `velvet.toml` file when constructed via `config::load_brain`.
    /// `None` for in-memory test configs that are not file-backed.
    pub config_path: Option<PathBuf>,
    pub debrid: HashMap<String, DebridProviderConfig>,
    pub local_libraries: Vec<LocalLibraryConfig>,
    /// Opt-in LAN sequential or parallel read-ahead (`[playback.readahead]`).
    pub readahead: crate::readahead::ReadAheadConfig,
}

impl Default for BrainConfig {
    fn default() -> Self {
        Self {
            name: "Velvet Brain".into(),
            bind_addr: "0.0.0.0:7420".into(),
            data_dir: PathBuf::from("./data"),
            plugins_dir: PathBuf::from("./plugins/dist"),
            enable_web_remote: true,
            lan_url: None,
            tailscale_url: None,
            web_remote_dir: PathBuf::from("./web-remote"),
            warm_interval_mins: 30,
            adapter_sync_interval_mins: 15,
            prewarm_artwork: true,
            secrets_path: PathBuf::from("./secrets.toml"),
            require_auth: false,
            enable_mdns: None,
            builtin_scrapers: true,
            segments_online: true,
            trailer_proxy: false,
            update_check: true,
            tmdb_api_base: None,
            update_api_base: None,
            config_path: None,
            debrid: HashMap::new(),
            local_libraries: Vec::new(),
            readahead: crate::readahead::ReadAheadConfig::default(),
        }
    }
}

impl BrainConfig {
    pub(crate) fn has_local_libraries(&self) -> bool {
        self.local_libraries.iter().any(|l| l.enabled)
    }

    pub(crate) fn anchor_client_paths(&mut self, config_path: &Path) {
        let parent = parent_dir(config_path);
        for path in [
            &mut self.data_dir,
            &mut self.secrets_path,
            &mut self.plugins_dir,
        ] {
            if path.is_relative() {
                *path = parent.join(&*path);
            }
        }
    }

    pub(crate) fn protected_paths(&self, config_dir: Option<&Path>) -> Result<Vec<PathBuf>> {
        let mut config_parents: Vec<PathBuf> = Vec::new();
        if let Some(dir) = config_dir {
            config_parents.push(dir.to_path_buf());
        } else if let Some(cfg_path) = &self.config_path {
            let parent = parent_dir(cfg_path).to_path_buf();
            config_parents.push(parent);
            if let Ok(real) = fs::canonicalize(cfg_path) {
                config_parents.push(parent_dir(&real).to_path_buf());
            }
        }
        let mut raw_paths: Vec<&Path> = vec![
            self.data_dir.as_path(),
            self.secrets_path.as_path(),
            self.plugins_dir.as_path(),
            self.web_remote_dir.as_path(),
        ];
        for dir in &config_parents {
            raw_paths.push(dir.as_path());
        }
        let mut protected = Vec::new();
        for path in raw_paths {
            let absolute = std::path::absolute(if path.as_os_str().is_empty() {
                Path::new(".")
            } else {
                path
            })?;
            let mut normalized = PathBuf::new();
            for part in absolute.components() {
                if part == Component::ParentDir {
                    normalized.pop();
                } else {
                    normalized.push(part);
                }
            }
            if let Ok(resolved) = std::fs::canonicalize(&normalized) {
                protected.push(resolved);
            }
            protected.push(normalized);
        }
        Ok(protected)
    }

    pub(crate) fn validate_library_list(
        &self,
        libraries: &[LocalLibraryConfig],
        config_dir: Option<&Path>,
    ) -> Result<()> {
        if libraries.is_empty() {
            return Ok(());
        }
        let protected = self.protected_paths(config_dir)?;
        validate_libraries(libraries, &protected)
    }

    pub(crate) fn validate_local_libraries(&self, config_dir: Option<&Path>) -> Result<()> {
        self.validate_library_list(&self.local_libraries, config_dir)
    }

    pub(crate) fn debrid_ip_policy(&self, provider: &str) -> DebridIpPolicy {
        self.debrid
            .get(provider)
            .and_then(|config| config.ip_policy)
            .unwrap_or(match provider {
                "realdebrid" => DebridIpPolicy::SingleIp,
                "torbox" => DebridIpPolicy::MultiIp,
                _ => DebridIpPolicy::Conservative,
            })
    }
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub brain: BrainConfig,
    pub secrets: SecretConfig,
}

#[derive(Debug, Clone, Default)]
pub struct CliOptions {
    pub config_path: Option<PathBuf>,
    pub bind_addr: Option<String>,
    pub data_dir: Option<PathBuf>,
    pub plugins_dir: Option<PathBuf>,
    pub log_file: Option<PathBuf>,
    pub no_web_remote: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UserDirs {
    pub config: PathBuf,
    pub local: PathBuf,
}

/// Per-user Windows locations (`%APPDATA%\Velvet` and `%LOCALAPPDATA%\Velvet`),
/// falling back to `%USERPROFILE%\AppData\{Roaming,Local}\Velvet`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn windows_user_dirs() -> Option<UserDirs> {
    let abs = |name: &str| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let profile = abs("USERPROFILE");
    let roaming =
        abs("APPDATA").or_else(|| profile.as_ref().map(|p| p.join("AppData").join("Roaming")))?;
    let local = abs("LOCALAPPDATA")
        .or_else(|| profile.as_ref().map(|p| p.join("AppData").join("Local")))?;
    Some(UserDirs {
        config: roaming.join("Velvet"),
        local: local.join("Velvet"),
    })
}

/// Per-user Unix locations (`$XDG_CONFIG_HOME/velvet` or `~/.config/velvet`,
/// and `~/.local/share/velvet` or `$XDG_DATA_HOME/velvet` matching `install.sh`).
#[cfg(not(windows))]
pub(crate) fn unix_user_dirs() -> Option<UserDirs> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())?;
    let config_root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let default_local = home.join(".local").join("share").join("velvet");
    let local = if default_local.join("plugins").is_dir() {
        default_local
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .map(|p| p.join("velvet"))
            .unwrap_or(default_local)
    };
    Some(UserDirs {
        config: config_root.join("velvet"),
        local,
    })
}

/// Preferred per-user config path for fresh guided onboarding (`velvet-brain setup`).
/// Uses `./velvet.toml` when it already exists in CWD (source checkouts), otherwise
/// `~/.config/velvet/velvet.toml` on Unix or `%APPDATA%\Velvet\velvet.toml` on Windows.
/// Default config path when `--config` is omitted.
///
/// Uses `./velvet.toml` when present in the working directory (source checkouts).
/// On Unix, falls back to an existing `~/.config/velvet/velvet.toml` (from `install.sh` / `setup`).
/// On Windows, falls back to `%APPDATA%\Velvet\velvet.toml` for per-user installs.
pub fn default_config_path() -> PathBuf {
    let cwd = PathBuf::from("velvet.toml");
    #[cfg(windows)]
    if !cwd.exists()
        && let Some(dirs) = windows_user_dirs()
    {
        return dirs.config.join("velvet.toml");
    }
    #[cfg(not(windows))]
    if !cwd.exists()
        && let Some(dirs) = unix_user_dirs()
    {
        let user_cfg = dirs.config.join("velvet.toml");
        if user_cfg.is_file() {
            return user_cfg;
        }
    }
    cwd
}

pub fn parse_cli(args: impl IntoIterator<Item = String>) -> Result<CliOptions> {
    let mut out = CliOptions::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                out.config_path = Some(PathBuf::from(required_value(&mut args, "--config")?))
            }
            "--bind" => out.bind_addr = Some(required_value(&mut args, "--bind")?),
            "--data-dir" => {
                out.data_dir = Some(PathBuf::from(required_value(&mut args, "--data-dir")?))
            }
            "--plugins-dir" => {
                out.plugins_dir = Some(PathBuf::from(required_value(&mut args, "--plugins-dir")?))
            }
            "--log-file" => {
                out.log_file = Some(PathBuf::from(required_value(&mut args, "--log-file")?))
            }
            "--no-web-remote" => out.no_web_remote = true,
            "--help" | "-h" => bail!(
                "usage: velvet-brain [--config PATH] [--bind ADDR] [--data-dir PATH] [--plugins-dir PATH] [--log-file PATH] [--no-web-remote]"
            ),
            other if other.starts_with("--") => bail!("unknown velvet-brain flag {other}"),
            other => bail!("unexpected positional argument {other}"),
        }
    }
    Ok(out)
}

fn required_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    args.next()
        .ok_or_else(|| anyhow!("{flag} requires a value"))
}

pub fn load(cli: &CliOptions) -> Result<LoadedConfig> {
    let brain = load_brain(cli)?;
    let secrets = load_secrets(&brain.secrets_path)?;
    Ok(LoadedConfig { brain, secrets })
}

pub(crate) fn load_brain(cli: &CliOptions) -> Result<BrainConfig> {
    let config_path = cli.config_path.clone().unwrap_or_else(default_config_path);
    load_brain_at(cli, &config_path, false)
}

/// Credentialed clients only discover per-user config and the Docker config mount.
pub(crate) fn client_config_path(cli: &CliOptions) -> Result<PathBuf> {
    if let Some(path) = &cli.config_path {
        return Ok(path.clone());
    }
    #[cfg(unix)]
    if let Ok(cwd) = std::env::current_dir()
        && let Some(path) =
            docker_client_config_path(&cwd, std::env::var_os("VELVET_DATA_DIR").is_some())
    {
        return Ok(path);
    }
    #[cfg(windows)]
    let dirs = windows_user_dirs();
    #[cfg(not(windows))]
    let dirs = unix_user_dirs();
    Ok(dirs
        .context("could not locate the Velvet user config directory; use --config PATH")?
        .config
        .join("velvet.toml"))
}

#[cfg(unix)]
fn docker_client_config_path(cwd: &Path, data_dir_set: bool) -> Option<PathBuf> {
    let path = Path::new("/config/velvet.toml");
    (cwd == Path::new("/config") && (data_dir_set || path.is_file())).then(|| path.to_path_buf())
}

pub(crate) fn load_client_brain(cli: &CliOptions) -> Result<BrainConfig> {
    let path = client_config_path(cli)?;
    load_brain_at(cli, &path, cli.config_path.is_none())
}

fn load_brain_at(cli: &CliOptions, config_path: &Path, anchor_paths: bool) -> Result<BrainConfig> {
    let explicit_config = cli.config_path.is_some();
    let mut brain = BrainConfig::default();
    #[cfg(windows)]
    if let Some(dirs) = windows_user_dirs() {
        let default_user_cfg = dirs.config.join("velvet.toml");
        let resolved_cfg =
            std::path::absolute(config_path).unwrap_or_else(|_| config_path.to_path_buf());
        let same_path = resolved_cfg
            .to_str()
            .zip(default_user_cfg.to_str())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
        if same_path {
            brain.data_dir = dirs.local.join("data");
            brain.plugins_dir = dirs.local.join("plugins");
            brain.secrets_path = dirs.config.join("secrets.toml");
        }
    }

    if config_path.exists() {
        let text = std::fs::read_to_string(config_path)
            .with_context(|| format!("failed to read {}", config_path.display()))?;
        let parsed: FileConfig = toml::from_str(&text).map_err(|_| {
            anyhow!(
                "invalid {}: TOML syntax or type error",
                config_path.display()
            )
        })?;
        apply_brain_file(&mut brain, parsed)?;
    } else if explicit_config {
        bail!("config file does not exist: {}", config_path.display());
    }

    apply_brain_env(&mut brain)?;
    if let Some(bind) = &cli.bind_addr {
        brain.bind_addr = bind.clone();
    }
    if let Some(data_dir) = &cli.data_dir {
        brain.data_dir = data_dir.clone();
    }
    if let Some(plugins_dir) = &cli.plugins_dir {
        brain.plugins_dir = plugins_dir.clone();
    }
    if cli.no_web_remote {
        brain.enable_web_remote = false;
    }
    if anchor_paths {
        brain.anchor_client_paths(config_path);
    }

    // Validate against both the named config directory and its resolved target.
    brain.config_path =
        Some(std::path::absolute(config_path).unwrap_or_else(|_| config_path.to_path_buf()));
    let parent = |path: &Path| {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf()
    };
    brain.validate_local_libraries(Some(&parent(config_path)))?;
    if !brain.local_libraries.is_empty()
        && let Ok(real) = fs::canonicalize(config_path)
    {
        brain.validate_local_libraries(Some(&parent(&real)))?;
    }
    Ok(brain)
}

pub fn load_secrets(path: &Path) -> Result<SecretConfig> {
    ensure_private_file(path);
    inspect_secrets(path)
}

pub(crate) fn inspect_secrets(path: &Path) -> Result<SecretConfig> {
    let mut secrets = read_secrets_file(path)?;
    apply_secret_env(&mut secrets);
    Ok(secrets)
}

pub(crate) fn read_secrets_file(path: &Path) -> Result<SecretConfig> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(SecretConfig::default()),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", path.display())),
    };
    let mut secrets = SecretConfig::default();
    apply_secrets_file(&mut secrets, parse_secrets_sanitized(&text, path)?);
    Ok(secrets)
}

pub fn set_secret_slot(
    secrets: &mut SecretConfig,
    slot: &str,
    value: Option<String>,
) -> Result<()> {
    let value = value.and_then(non_empty);
    if value
        .as_ref()
        .is_some_and(|value| value.len() > 8192 || value.chars().any(char::is_control))
    {
        bail!("invalid credential format");
    }
    match slot {
        "tmdb" => secrets.tmdb_api_key = value,
        "trakt" => {
            let clearing = value.is_none();
            let id_changed = secrets.trakt_client_id.as_deref() != value.as_deref();
            secrets.trakt_client_id = value;
            for key in [
                "trakt_access_token",
                "trakt_refresh_token",
                "trakt_expires_at",
            ] {
                secrets.extra_slots.remove(key);
            }
            if clearing || id_changed {
                secrets.extra_slots.remove("trakt_client_secret");
            }
        }
        "mdblist" => secrets.mdblist_api_key = value,
        "premiumize" => secrets.premiumize_api_key = value,
        "realdebrid" => {
            secrets.realdebrid_api_key = value;
            for key in [
                "realdebrid_refresh_token",
                "realdebrid_client_id",
                "realdebrid_client_secret",
                "realdebrid_expires_at",
            ] {
                secrets.extra_slots.remove(key);
            }
        }
        "torbox" | "alldebrid" => {
            if let Some(value) = value {
                secrets.extra_slots.insert(slot.into(), value);
            } else {
                secrets.extra_slots.remove(slot);
            }
        }
        _ => bail!("unknown provider slot"),
    }
    Ok(())
}

/// Sign out of the Trakt OAuth session while keeping the Trakt Client ID and
/// Client Secret configured so catalog feeds and future sign-ins keep working.
pub fn clear_trakt_session(secrets: &mut SecretConfig) {
    for key in [
        "trakt_access_token",
        "trakt_refresh_token",
        "trakt_expires_at",
    ] {
        secrets.extra_slots.remove(key);
    }
}

pub fn write_secrets_atomic(path: &Path, secrets: &SecretConfig) -> Result<()> {
    let text = encode_secrets(secrets)?;
    write_atomic(path, text.as_bytes(), false).map(|_| ())
}

/// Encode secrets as TOML. Addon entries that failed to parse are written
/// back verbatim from [`AddonSecret::preserved_toml`], so saving one
/// credential never rewrites or drops a hand-edited addon. An entry whose
/// original cannot be reproduced (an id defined in two sections, a
/// non-table `addons` key) makes the write fail rather than lose it.
///
/// Env-sourced addons are skipped: every writer passes the file-only
/// configuration from [`read_secrets_file`], never the env-merged one.
fn encode_secrets(secrets: &SecretConfig) -> Result<String> {
    let encode_error = || anyhow!("could not encode secrets");
    let mut base = secrets.clone();
    let addons = std::mem::take(&mut base.addons);
    let adapters = std::mem::take(&mut base.adapters);
    let mut table = toml::Table::try_from(&base).map_err(|_| encode_error())?;
    if !addons.is_empty() {
        let mut encoded = toml::Table::new();
        for (id, addon) in addons {
            if addon.from_env {
                continue;
            }
            let value = match (&addon.preserved_toml, &addon.problem) {
                (Some(raw), _) => restore_addon_value(raw).ok_or_else(encode_error)?,
                (None, Some(_)) => bail!(
                    "secrets.toml has an addon entry Velvet cannot rewrite without losing data; fix the [addons] section on the brain host"
                ),
                (None, None) => toml::Value::try_from(&addon).map_err(|_| encode_error())?,
            };
            encoded.insert(id, value);
        }
        if !encoded.is_empty() {
            table.insert("addons".into(), toml::Value::Table(encoded));
        }
    }
    if !adapters.is_empty() {
        let mut encoded = toml::Table::new();
        for (id, adapter) in adapters {
            if adapter.from_env {
                continue;
            }
            let value = match (&adapter.preserved_toml, &adapter.problem) {
                (Some(raw), _) => restore_addon_value(raw).ok_or_else(encode_error)?,
                (None, Some(_)) => bail!(
                    "secrets.toml has an adapter entry Velvet cannot rewrite without losing data; fix the [adapters] section on the brain host"
                ),
                (None, None) => toml::Value::try_from(&adapter).map_err(|_| encode_error())?,
            };
            encoded.insert(id, value);
        }
        if !encoded.is_empty() {
            table.insert("adapters".into(), toml::Value::Table(encoded));
        }
    }
    toml::to_string_pretty(&table).map_err(|_| encode_error())
}

const PRESERVED_KEY: &str = "value";

/// Encode any TOML value losslessly (wrapped in a one-key table, so strings,
/// arrays and arrays of tables survive too).
fn preserve_addon_value(value: &toml::Value) -> Option<String> {
    let mut wrapper = toml::Table::new();
    wrapper.insert(PRESERVED_KEY.into(), value.clone());
    toml::to_string(&wrapper).ok()
}

fn restore_addon_value(raw: &str) -> Option<toml::Value> {
    toml::from_str::<toml::Table>(raw)
        .ok()?
        .remove(PRESERVED_KEY)
}

/// Insert or replace an addon entry.
pub fn set_addon(secrets: &mut SecretConfig, id: &str, addon: AddonSecret) {
    secrets.addons.insert(id.to_string(), addon);
}

/// Remove an addon entry; `true` when it existed.
pub fn remove_addon(secrets: &mut SecretConfig, id: &str) -> bool {
    secrets.addons.remove(id).is_some()
}

/// Insert or replace a media-server adapter entry.
pub fn set_adapter(secrets: &mut SecretConfig, id: &str, adapter: AdapterSecret) {
    secrets.adapters.insert(id.to_string(), adapter);
}

/// Remove a media-server adapter entry; `true` when it existed.
pub fn remove_adapter(secrets: &mut SecretConfig, id: &str) -> bool {
    secrets.adapters.remove(id).is_some()
}

pub fn write_brain_config_atomic(path: &Path, document: &toml_edit::DocumentMut) -> Result<()> {
    write_atomic(path, document.to_string().as_bytes(), false).map(|_| ())
}

pub fn get_config_value(
    document: &toml_edit::DocumentMut,
    section: &str,
    key: &str,
) -> Option<toml_edit::Value> {
    document.get(section)?.get(key)?.as_value().cloned()
}

pub fn set_config_value(
    document: &mut toml_edit::DocumentMut,
    section: &str,
    key: &str,
    value: impl Into<toml_edit::Value>,
) -> Result<()> {
    let section = document
        .entry(section)
        .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
    let table = section
        .as_table_like_mut()
        .ok_or_else(|| anyhow!("configuration section must be a table"))?;
    let mut value = value.into();
    if let Some(previous) = table.get(key).and_then(toml_edit::Item::as_value) {
        *value.decor_mut() = previous.decor().clone();
    }
    table.insert(key, toml_edit::Item::Value(value));
    Ok(())
}

pub fn write_default_config_if_missing(path: &Path) -> Result<()> {
    scaffold_config(path, None).map(|_| ())
}

pub(crate) fn scaffold_config(path: &Path, secrets_path: Option<&Path>) -> Result<bool> {
    if path.try_exists()? {
        return Ok(false);
    }
    let mut document = DEFAULT_CONFIG.parse::<toml_edit::DocumentMut>()?;
    #[cfg(windows)]
    if let Some(dirs) = windows_user_dirs()
        && path == dirs.config.join("velvet.toml")
    {
        let data_dir = dirs.local.join("data");
        let plugins_dir = dirs.local.join("plugins");
        if let Some(s) = data_dir.to_str() {
            set_config_value(&mut document, "brain", "data_dir", s)?;
        }
        if let Some(s) = plugins_dir.to_str() {
            set_config_value(&mut document, "brain", "plugins_dir", s)?;
        }
    }
    #[cfg(not(windows))]
    if let Some(dirs) = unix_user_dirs()
        && path == dirs.config.join("velvet.toml")
    {
        let data_dir = dirs.local.join("data");
        let plugins_dir = dirs.local.join("plugins");
        if let Some(s) = data_dir.to_str() {
            set_config_value(&mut document, "brain", "data_dir", s)?;
        }
        if let Some(s) = plugins_dir.to_str() {
            set_config_value(&mut document, "brain", "plugins_dir", s)?;
        }
    }
    if let Some(secrets_path) = secrets_path {
        let path = secrets_path
            .to_str()
            .context("secrets path must be UTF-8")?;
        set_config_value(&mut document, "secrets", "path", path)?;
    }
    write_atomic(path, document.to_string().as_bytes(), true)
}

pub(crate) fn scaffold_secrets(path: &Path) -> Result<bool> {
    let created = if path.try_exists()? {
        false
    } else {
        write_atomic(path, b"", true)?
    };
    let info = fs::symlink_metadata(path)?;
    if !info.is_file() {
        bail!("secrets path must be a regular file");
    }
    crate::fs_acl::make_private_file(path)?;
    Ok(created)
}

pub(crate) fn lock_for_update(path: &Path) -> Result<fs::File> {
    let parent = parent_dir(path);
    fs::create_dir_all(parent)?;
    let mut name = path
        .file_name()
        .context("expected a file path")?
        .to_os_string();
    name.push(".lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // Lock a stable file because the actual TOML inode changes on rename.
    let lock = options.open(parent.join(name))?;
    lock.lock()?;
    Ok(lock)
}

const DEFAULT_CONFIG: &str = r#"[brain]
name = "Velvet Brain"
bind_addr = "0.0.0.0:7420"
data_dir = "./data"
plugins_dir = "./plugins/dist"
enable_web_remote = true
web_remote_dir = "./web-remote"
require_auth = false

[catalog]
warm_interval_mins = 30
adapter_sync_interval_mins = 15
prewarm_artwork = true

[scrapers]
# Bundled public scrapers (Torrentio, Comet, Torz). Set to false to scrape only
# your own Stremio addons ([addons.<id>] in secrets.toml).
builtin = true

[segments]
# Contains data from IntroDB (introdb.app), available under the ODbL.
# Set false to disable online episode timestamp lookups, including cached results.
online = true

[trailer]
# Stream trailers through the Brain instead of handing the TV a direct
# googlevideo URL. Off by default; turn on for players YouTube refuses
# (e.g. Fire OS 6 / old ExoPlayer gets 403). Nothing is cached or stored.
proxy = false

[secrets]
path = "./secrets.toml"
"#;

pub(crate) fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8], if_missing: bool) -> Result<bool> {
    let parent = parent_dir(path);
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".velvet-{}.tmp", uuid::Uuid::new_v4()));
    let mut file = crate::fs_acl::create_private_new(&temp)?;
    let result = (|| -> std::io::Result<bool> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if if_missing {
            // Publish without ever overwriting a concurrently created file.
            match fs::hard_link(&temp, path) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::AlreadyExists => return Ok(false),
                Err(err) => return Err(err),
            }
        } else {
            crate::fs_acl::rename_replacing(&temp, path)?;
        }
        #[cfg(unix)]
        if let Err(err) = fs::File::open(parent).and_then(|dir| dir.sync_all()) {
            tracing::warn!(error = %err, "could not sync configuration directory after commit");
        }
        Ok(true)
    })();
    if let Err(err) = fs::remove_file(&temp)
        && err.kind() != ErrorKind::NotFound
    {
        tracing::warn!(error = %err, "could not remove private configuration temporary file");
    }
    result.with_context(|| format!("failed to write {}", path.display()))
}

/// Parse `secrets.toml` without letting `toml`'s diagnostic render the raw
/// offending line (which could leak API keys into startup logs).
fn parse_secrets_sanitized(text: &str, path: &Path) -> Result<SecretsFile> {
    toml::from_str(text).map_err(|err| {
        let loc = err
            .span()
            .map(|span| {
                let prefix = text.get(..span.start).unwrap_or("");
                let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
                let col = prefix
                    .rsplit_once('\n')
                    .map(|(_, rest)| rest.len() + 1)
                    .unwrap_or(prefix.len() + 1);
                format!(" at line {line}, column {col}")
            })
            .unwrap_or_default();
        anyhow!("invalid {}: TOML syntax or type error{loc}", path.display())
    })
}

#[derive(Debug, Default, Deserialize)]
struct FileConfig {
    #[serde(default)]
    brain: BrainSection,
    #[serde(default)]
    catalog: CatalogSection,
    #[serde(default)]
    scrapers: ScrapersSection,
    #[serde(default)]
    segments: SegmentsSection,
    #[serde(default)]
    trailer: TrailerSection,
    #[serde(default)]
    debrid: HashMap<String, DebridProviderConfig>,
    #[serde(default)]
    playback: PlaybackSection,
    #[serde(default)]
    secrets: SecretsPathSection,
    #[serde(default)]
    local_libraries: Vec<LocalLibraryConfig>,
}

#[derive(Debug, Default, Deserialize)]
struct PlaybackSection {
    #[serde(default)]
    readahead: Option<ReadAheadSection>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadAheadSection {
    mode: Option<crate::readahead::ReadAheadMode>,
    max_workers: Option<usize>,
    chunk_kib: Option<usize>,
    max_stream_mib: Option<usize>,
    max_total_mib: Option<usize>,
    max_streams: Option<usize>,
    auto_bitrate_mbps: Option<u32>,
    auto_min_size_gib: Option<u32>,
    pause_after_secs: Option<u64>,
    evict_after_secs: Option<u64>,
    hedge_delay_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct SegmentsSection {
    online: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct ScrapersSection {
    builtin: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct TrailerSection {
    proxy: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct BrainSection {
    name: Option<String>,
    bind_addr: Option<String>,
    data_dir: Option<PathBuf>,
    plugins_dir: Option<PathBuf>,
    enable_web_remote: Option<bool>,
    enable_mdns: Option<bool>,
    require_auth: Option<bool>,
    lan_url: Option<String>,
    tailscale_url: Option<String>,
    web_remote_dir: Option<PathBuf>,
    update_check: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct CatalogSection {
    warm_interval_mins: Option<i64>,
    adapter_sync_interval_mins: Option<i64>,
    prewarm_artwork: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct SecretsPathSection {
    path: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
struct SecretKeySection {
    tmdb_api_key: Option<String>,
    trakt_client_id: Option<String>,
    mdblist_api_key: Option<String>,
    premiumize_api_key: Option<String>,
    realdebrid_api_key: Option<String>,
    #[serde(default)]
    extra_slots: HashMap<String, String>,
    /// Parsed per entry (see [`parse_addon_entry`]) so one malformed addon
    /// (or a non-table `addons` key) cannot make the whole secrets file fail
    /// to load.
    #[serde(default)]
    addons: Option<toml::Value>,
    /// Parsed per entry (see [`parse_adapter_entry`]) so one malformed adapter
    /// (or a non-table `adapters` key) cannot make the whole secrets file fail
    /// to load.
    #[serde(default)]
    adapters: Option<toml::Value>,
}

#[derive(Debug, Default, Deserialize)]
struct SecretsFile {
    #[serde(default)]
    api_keys: SecretKeySection,
    #[serde(default)]
    secrets: SecretKeySection,
    #[serde(flatten)]
    root: SecretKeySection,
}

fn apply_brain_file(config: &mut BrainConfig, file: FileConfig) -> Result<()> {
    config.debrid = file.debrid;
    config.local_libraries = file.local_libraries;
    for (provider, pcfg) in &config.debrid {
        if let Some(workers) = pcfg.readahead_workers {
            config
                .readahead
                .provider_max_workers
                .insert(provider.to_ascii_lowercase(), workers);
        }
    }
    if let Some(ra) = file.playback.readahead {
        if let Some(mode) = ra.mode {
            config.readahead.mode = mode;
            config.readahead.source = crate::readahead::ReadAheadConfigSource::Config;
        }
        if let Some(v) = ra.max_workers {
            config.readahead.max_workers = v;
        }
        if let Some(v) = ra.chunk_kib {
            config.readahead.chunk_kib = v;
        }
        if let Some(v) = ra.max_stream_mib {
            config.readahead.max_stream_mib = v;
        }
        if let Some(v) = ra.max_total_mib {
            config.readahead.max_total_mib = v;
        }
        if let Some(v) = ra.max_streams {
            config.readahead.max_streams = v;
        }
        if let Some(v) = ra.auto_bitrate_mbps {
            config.readahead.auto_bitrate_mbps = v;
        }
        if let Some(v) = ra.auto_min_size_gib {
            config.readahead.auto_min_size_gib = v;
        }
        if let Some(v) = ra.pause_after_secs {
            config.readahead.pause_after_secs = v;
        }
        if let Some(v) = ra.evict_after_secs {
            config.readahead.evict_after_secs = v;
        }
        if let Some(v) = ra.hedge_delay_ms {
            config.readahead.hedge_delay_ms = v;
        }
        config.readahead = config.readahead.clone().normalized();
    }
    let b = file.brain;
    config.enable_mdns = b.enable_mdns;
    if let Some(v) = b.name {
        config.name = v;
    }
    if let Some(v) = b.bind_addr {
        config.bind_addr = v;
    }
    if let Some(v) = b.data_dir {
        config.data_dir = v;
    }
    if let Some(v) = b.plugins_dir {
        config.plugins_dir = v;
    }
    if let Some(v) = b.enable_web_remote {
        config.enable_web_remote = v;
    }
    if let Some(v) = b.require_auth {
        config.require_auth = v;
    }
    if let Some(v) = b.lan_url {
        config.lan_url = non_empty(v);
    }
    if let Some(v) = b.tailscale_url {
        config.tailscale_url = non_empty(v);
    }
    if let Some(v) = b.web_remote_dir {
        config.web_remote_dir = v;
    }
    if let Some(v) = b.update_check {
        config.update_check = v;
    }
    if let Some(v) = file.catalog.warm_interval_mins {
        config.warm_interval_mins =
            u64::try_from(v).map_err(|_| anyhow!("catalog.warm_interval_mins must be positive"))?;
    }
    if let Some(v) = file.catalog.adapter_sync_interval_mins {
        config.adapter_sync_interval_mins = u64::try_from(v)
            .map_err(|_| anyhow!("catalog.adapter_sync_interval_mins must be positive"))?;
    }
    if let Some(v) = file.catalog.prewarm_artwork {
        config.prewarm_artwork = v;
    }
    if let Some(v) = file.segments.online {
        config.segments_online = v;
    }
    if let Some(v) = file.scrapers.builtin {
        config.builtin_scrapers = v;
    }
    if let Some(v) = file.trailer.proxy {
        config.trailer_proxy = v;
    }
    if let Some(v) = file.secrets.path {
        config.secrets_path = v;
    }
    Ok(())
}

fn apply_secrets_file(secrets: &mut SecretConfig, file: SecretsFile) {
    let pick =
        |a: Option<String>, b: Option<String>, c: Option<String>| a.or(b).or(c).and_then(non_empty);
    secrets.tmdb_api_key = pick(
        file.api_keys.tmdb_api_key,
        file.secrets.tmdb_api_key,
        file.root.tmdb_api_key,
    );
    secrets.trakt_client_id = pick(
        file.api_keys.trakt_client_id,
        file.secrets.trakt_client_id,
        file.root.trakt_client_id,
    );
    secrets.mdblist_api_key = pick(
        file.api_keys.mdblist_api_key,
        file.secrets.mdblist_api_key,
        file.root.mdblist_api_key,
    );
    secrets.premiumize_api_key = pick(
        file.api_keys.premiumize_api_key,
        file.secrets.premiumize_api_key,
        file.root.premiumize_api_key,
    );
    secrets.realdebrid_api_key = pick(
        file.api_keys.realdebrid_api_key,
        file.secrets.realdebrid_api_key,
        file.root.realdebrid_api_key,
    );
    secrets.extra_slots.extend(file.root.extra_slots);
    secrets.extra_slots.extend(file.secrets.extra_slots);
    secrets.extra_slots.extend(file.api_keys.extra_slots);
    for section in [file.root.addons, file.secrets.addons, file.api_keys.addons]
        .into_iter()
        .flatten()
    {
        let toml::Value::Table(entries) = section else {
            // `#` keeps this placeholder out of the valid id space; it has no
            // preserved value, so writes refuse instead of dropping the key.
            secrets.addons.insert(
                "#addons".into(),
                AddonSecret {
                    problem: Some("`addons` must be a table of [addons.<id>] entries".into()),
                    ..Default::default()
                },
            );
            continue;
        };
        for (id, value) in entries {
            match secrets.addons.get_mut(&id) {
                // Writes keep a single [addons] table, so a second definition
                // could not be written back: list it and refuse writes.
                Some(existing) => {
                    existing.problem = Some(
                        "this addon id is defined in more than one section of secrets.toml".into(),
                    );
                    existing.preserved_toml = None;
                }
                None => {
                    secrets.addons.insert(id, parse_addon_entry(value));
                }
            }
        }
    }
    for section in [
        file.root.adapters,
        file.secrets.adapters,
        file.api_keys.adapters,
    ]
    .into_iter()
    .flatten()
    {
        let toml::Value::Table(entries) = section else {
            secrets.adapters.insert(
                "#adapters".into(),
                AdapterSecret {
                    problem: Some("`adapters` must be a table of [adapters.<id>] entries".into()),
                    ..Default::default()
                },
            );
            continue;
        };
        for (id, value) in entries {
            match secrets.adapters.get_mut(&id) {
                Some(existing) => {
                    existing.problem = Some(
                        "this adapter id is defined in more than one section of secrets.toml"
                            .into(),
                    );
                    existing.preserved_toml = None;
                }
                None => {
                    secrets.adapters.insert(id, parse_adapter_entry(value));
                }
            }
        }
    }
}

const ADAPTER_KEYS: &[&str] = &[
    "kind",
    "url",
    "name",
    "token",
    "username",
    "password",
    "user_id",
    "server_id",
    "libraries",
    "tab_libraries",
    "allow_private_network",
    "sync_watch_state",
    "import_watch_state",
    "timeout_ms",
    "enabled",
];

fn parse_adapter_entry(value: toml::Value) -> AdapterSecret {
    let preserve = |value: &toml::Value, problem: String| AdapterSecret {
        problem: Some(problem),
        preserved_toml: preserve_addon_value(value),
        ..Default::default()
    };
    let toml::Value::Table(table) = &value else {
        return preserve(&value, "each [adapters.<id>] entry must be a table".into());
    };
    if let Some(key) = table
        .keys()
        .find(|key| !ADAPTER_KEYS.contains(&key.as_str()))
    {
        let shown = if key.len() <= 40 && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            format!("unknown key `{key}`")
        } else {
            "unknown key".to_string()
        };
        return preserve(&value, format!("{shown} in adapter configuration"));
    }
    match AdapterSecret::deserialize(value.clone()) {
        Ok(adapter) if adapter.url.trim().is_empty() => {
            preserve(&value, "adapter url is missing".into())
        }
        Ok(adapter)
            if adapter.kind == velvet_proto::AdapterKind::Plex && adapter.password.is_some() =>
        {
            preserve(&value, "plex adapters use token, not password".into())
        }
        Ok(adapter)
            if adapter.kind == velvet_proto::AdapterKind::Webdav && adapter.sync_watch_state =>
        {
            preserve(
                &value,
                "webdav adapters do not support sync_watch_state".into(),
            )
        }
        Ok(adapter) => adapter,
        Err(_) => preserve(
            &value,
            "invalid adapter field types; expected kind (jellyfin|plex|webdav), url, and valid option types".into(),
        ),
    }
}

const ADDON_KEYS: &[&str] = &[
    "url",
    "name",
    "allow_private_network",
    "allow_p2p_engine",
    "playback_links",
    "timeout_ms",
    "catalogs",
];

/// Parse one `[addons.<id>]` entry leniently: problems (wrong types, unknown
/// keys) are recorded on the entry, which keeps its original TOML so it is
/// written back unchanged. Problem text never includes values.
fn parse_addon_entry(value: toml::Value) -> AddonSecret {
    let preserve = |value: &toml::Value, problem: String| AddonSecret {
        problem: Some(problem),
        preserved_toml: preserve_addon_value(value),
        ..Default::default()
    };
    let toml::Value::Table(table) = &value else {
        return preserve(&value, "each [addons.<id>] entry must be a table".into());
    };
    if let Some(key) = table.keys().find(|key| !ADDON_KEYS.contains(&key.as_str())) {
        let shown = if key.len() <= 40 && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            format!("unknown key `{key}`")
        } else {
            "unknown key".to_string()
        };
        return preserve(
            &value,
            format!(
                "{shown}; expected url, name, allow_private_network, allow_p2p_engine, playback_links, timeout_ms, catalogs"
            ),
        );
    }
    match AddonSecret::deserialize(value.clone()) {
        Ok(addon) if addon.url.trim().is_empty() => preserve(&value, "addon url is missing".into()),
        Ok(mut addon) => {
            match addon.catalogs.take().map(velvet_plugins::clean_catalog_selection).transpose() {
                Ok(catalogs) => AddonSecret { catalogs, ..addon },
                Err(problem) => preserve(&value, problem),
            }
        }
        Err(_) => preserve(
            &value,
            "expected url and name as strings, allow_private_network, allow_p2p_engine and playback_links as true/false, timeout_ms as an integer, catalogs as a list of strings"
                .into(),
        ),
    }
}

fn non_empty(value: String) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn env_string(name: &str) -> Option<String> {
    std::env::var(name).ok().and_then(non_empty)
}

fn env_bool(name: &str) -> Option<bool> {
    env_string(name).and_then(|value| match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    })
}

fn apply_brain_env(config: &mut BrainConfig) -> Result<()> {
    if let Some(v) = env_string("VELVET_BRAIN_NAME") {
        config.name = v;
    }
    if let Some(v) = env_string("VELVET_BIND_ADDR") {
        config.bind_addr = v;
    }
    if let Some(v) = env_string("VELVET_DATA_DIR") {
        config.data_dir = PathBuf::from(v);
    }
    if let Some(v) = env_string("VELVET_PLUGINS_DIR") {
        config.plugins_dir = PathBuf::from(v);
    }
    if let Some(v) = env_bool("VELVET_ENABLE_WEB_REMOTE") {
        config.enable_web_remote = v;
    }
    if let Some(v) = env_bool("VELVET_ENABLE_MDNS") {
        config.enable_mdns = Some(v);
    }
    if let Some(v) = env_bool("VELVET_REQUIRE_AUTH") {
        config.require_auth = v;
    }
    if let Some(v) = env_string("VELVET_LAN_URL") {
        config.lan_url = Some(v);
    }
    if let Some(v) = env_string("VELVET_TAILSCALE_URL") {
        config.tailscale_url = Some(v);
    }
    if let Some(v) = env_string("VELVET_WEB_REMOTE_DIR") {
        config.web_remote_dir = PathBuf::from(v);
    }
    if let Some(v) = env_string("VELVET_SECRETS_PATH") {
        config.secrets_path = PathBuf::from(v);
    }
    if let Some(v) = env_string("VELVET_WARM_INTERVAL_MINS") {
        config.warm_interval_mins = v
            .parse::<u64>()
            .map_err(|_| anyhow!("VELVET_WARM_INTERVAL_MINS must be a positive integer"))?;
    }
    if let Some(v) = env_string("VELVET_ADAPTER_SYNC_INTERVAL_MINS") {
        config.adapter_sync_interval_mins = v
            .parse::<u64>()
            .map_err(|_| anyhow!("VELVET_ADAPTER_SYNC_INTERVAL_MINS must be a positive integer"))?;
    }
    if let Some(v) = env_bool("VELVET_PREWARM_ARTWORK") {
        config.prewarm_artwork = v;
    }
    if let Some(v) = env_bool("VELVET_BUILTIN_SCRAPERS") {
        config.builtin_scrapers = v;
    }
    if let Some(v) = env_bool("VELVET_UPDATE_CHECK") {
        config.update_check = v;
    }
    if env_bool("VELVET_NO_UPDATE_CHECK") == Some(true) {
        config.update_check = false;
    }
    if let Some(raw) = env_string("VELVET_LAN_READAHEAD") {
        match crate::readahead::ReadAheadMode::parse_strict(&raw) {
            Some(mode) => {
                config.readahead.mode = mode;
                config.readahead.source = crate::readahead::ReadAheadConfigSource::Env;
            }
            None => {
                tracing::warn!(
                    value = %raw,
                    "unrecognized VELVET_LAN_READAHEAD value; expected off, buffer, auto, or on — keeping read-ahead off"
                );
                config.readahead.mode = crate::readahead::ReadAheadMode::Off;
                config.readahead.source = crate::readahead::ReadAheadConfigSource::Env;
            }
        }
    }
    if let Some(ign) = env_string("VELVET_LAN_IGNITION")
        && matches!(
            ign.to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    {
        config.readahead.mode = crate::readahead::ReadAheadMode::Off;
        config.readahead.source = crate::readahead::ReadAheadConfigSource::DisabledByIgnition;
    }
    config.readahead = config.readahead.clone().normalized();
    Ok(())
}

fn apply_realdebrid_env_key(secrets: &mut SecretConfig, key: String) {
    for slot in [
        "realdebrid_refresh_token",
        "realdebrid_client_id",
        "realdebrid_client_secret",
        "realdebrid_expires_at",
    ] {
        secrets.extra_slots.remove(slot);
    }
    secrets.realdebrid_api_key = Some(key);
}

fn apply_secret_env(secrets: &mut SecretConfig) {
    if let Some(v) = env_string("VELVET_TMDB_API_KEY") {
        secrets.tmdb_api_key = Some(v);
    }
    if let Some(v) = env_string("VELVET_TRAKT_CLIENT_ID") {
        if secrets.trakt_client_id.as_ref() != Some(&v) {
            for key in [
                "trakt_access_token",
                "trakt_refresh_token",
                "trakt_expires_at",
                "trakt_client_secret",
            ] {
                secrets.extra_slots.remove(key);
            }
        }
        secrets.trakt_client_id = Some(v);
    }
    if let Some(v) = env_string("VELVET_MDBLIST_API_KEY") {
        secrets.mdblist_api_key = Some(v);
    }
    if let Some(v) = env_string("VELVET_PREMIUMIZE_API_KEY") {
        secrets.premiumize_api_key = Some(v);
    }
    if let Some(v) = env_string("VELVET_REALDEBRID_API_KEY") {
        apply_realdebrid_env_key(secrets, v);
    }
    for (slot, env) in [
        ("torbox", "VELVET_TORBOX_API_KEY"),
        ("alldebrid", "VELVET_ALLDEBRID_API_KEY"),
        ("trakt_client_secret", "VELVET_TRAKT_CLIENT_SECRET"),
    ] {
        if let Some(value) = env_string(env) {
            secrets.extra_slots.insert(slot.into(), value);
        }
    }
    let vars: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    apply_addon_env(secrets, vars.iter().cloned());
    apply_adapter_env(secrets, vars);
}

/// Apply `VELVET_ADAPTER_<ID>_<SUFFIX>` environment overrides.
/// Suffixes are matched longest-first so `_USERNAME` never collides with `_NAME`.
/// Touched adapters are marked `from_env`: read-only over HTTP and never persisted.
pub(crate) fn apply_adapter_env(
    secrets: &mut SecretConfig,
    vars: impl IntoIterator<Item = (String, String)>,
) {
    const SUFFIXES: &[&str] = &[
        "_ALLOW_PRIVATE_NETWORK",
        "_IMPORT_WATCH_STATE",
        "_SYNC_WATCH_STATE",
        "_TIMEOUT_MS",
        "_SERVER_ID",
        "_USERNAME",
        "_PASSWORD",
        "_USER_ID",
        "_ENABLED",
        "_TOKEN",
        "_KIND",
        "_NAME",
        "_URL",
    ];
    let mut found: BTreeMap<String, Vec<(&'static str, String)>> = BTreeMap::new();
    for (key, value) in vars {
        let Some(rest) = key.strip_prefix("VELVET_ADAPTER_") else {
            continue;
        };
        let Some((suffix, raw_id)) = SUFFIXES
            .iter()
            .find_map(|s| rest.strip_suffix(s).map(|id| (*s, id)))
        else {
            continue;
        };
        let id = raw_id.to_ascii_lowercase().replace('_', "-");
        if !velvet_plugins::valid_adapter_id(&id) || raw_id.bytes().any(|b| b.is_ascii_lowercase())
        {
            continue;
        }
        if let Some(value) = non_empty(value) {
            found.entry(id).or_default().push((suffix, value));
        }
    }
    for (id, values) in found {
        let had_existing = secrets.adapters.contains_key(&id);
        let adapter = secrets.adapters.entry(id).or_default();
        adapter.from_env = true;
        adapter.problem = None;
        adapter.preserved_toml = None;
        let mut saw_kind = had_existing;
        for (suffix, value) in values {
            match suffix {
                "_URL" => adapter.url = value,
                "_NAME" => adapter.name = Some(value),
                "_TOKEN" => adapter.token = Some(value),
                "_USERNAME" => adapter.username = Some(value),
                "_PASSWORD" => adapter.password = Some(value),
                "_USER_ID" => adapter.user_id = Some(value),
                "_SERVER_ID" => adapter.server_id = Some(value),
                "_KIND" => match velvet_proto::AdapterKind::parse(&value) {
                    Some(k) => {
                        adapter.kind = k;
                        saw_kind = true;
                    }
                    None => {
                        adapter.problem = Some("KIND must be jellyfin, plex, or webdav".into());
                    }
                },
                "_ALLOW_PRIVATE_NETWORK" => match value.to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => adapter.allow_private_network = true,
                    "0" | "false" | "no" | "off" => adapter.allow_private_network = false,
                    _ => {
                        adapter.problem =
                            Some("ALLOW_PRIVATE_NETWORK must be true or false".into());
                    }
                },
                "_SYNC_WATCH_STATE" => match value.to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => adapter.sync_watch_state = true,
                    "0" | "false" | "no" | "off" => adapter.sync_watch_state = false,
                    _ => {
                        adapter.problem = Some("SYNC_WATCH_STATE must be true or false".into());
                    }
                },
                "_IMPORT_WATCH_STATE" => match value.to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => adapter.import_watch_state = true,
                    "0" | "false" | "no" | "off" => adapter.import_watch_state = false,
                    _ => {
                        adapter.problem = Some("IMPORT_WATCH_STATE must be true or false".into());
                    }
                },
                "_ENABLED" => match value.to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => adapter.enabled = true,
                    "0" | "false" | "no" | "off" => adapter.enabled = false,
                    _ => adapter.problem = Some("ENABLED must be true or false".into()),
                },
                "_TIMEOUT_MS" => match value.parse::<u64>() {
                    Ok(ms) => adapter.timeout_ms = Some(ms),
                    Err(_) => adapter.problem = Some("TIMEOUT_MS must be an integer".into()),
                },
                _ => {}
            }
        }
        if adapter.problem.is_none() && (adapter.url.trim().is_empty() || !saw_kind) {
            adapter.problem = Some("VELVET_ADAPTER_<ID>_KIND and _URL must be set".into());
        }
    }
}

/// Apply
/// `VELVET_ADDON_<ID>_URL|_NAME|_ALLOW_PRIVATE_NETWORK|_ALLOW_P2P_ENGINE|_PLAYBACK_LINKS|_TIMEOUT_MS`.
/// `<ID>` is the addon id upper-cased with `_` for `-`. Touched addons are
/// marked `from_env`: they are read-only over HTTP and never persisted.
fn apply_addon_env(secrets: &mut SecretConfig, vars: impl IntoIterator<Item = (String, String)>) {
    const SUFFIXES: &[&str] = &[
        "_ALLOW_PRIVATE_NETWORK",
        "_ALLOW_P2P_ENGINE",
        "_PLAYBACK_LINKS",
        "_TIMEOUT_MS",
        "_NAME",
        "_URL",
    ];
    let mut found: BTreeMap<String, Vec<(&'static str, String)>> = BTreeMap::new();
    for (key, value) in vars {
        let Some(rest) = key.strip_prefix("VELVET_ADDON_") else {
            continue;
        };
        let Some((suffix, raw_id)) = SUFFIXES
            .iter()
            .find_map(|s| rest.strip_suffix(s).map(|id| (*s, id)))
        else {
            continue;
        };
        let id = raw_id.to_ascii_lowercase().replace('_', "-");
        if !velvet_plugins::valid_addon_id(&id) || raw_id.bytes().any(|b| b.is_ascii_lowercase()) {
            continue;
        }
        if let Some(value) = non_empty(value) {
            found.entry(id).or_default().push((suffix, value));
        }
    }
    for (id, values) in found {
        let addon = secrets.addons.entry(id).or_default();
        // An env override replaces whatever problem the file entry had.
        addon.from_env = true;
        addon.problem = None;
        addon.preserved_toml = None;
        // A different install link must not inherit a saved sample or the
        // shelves picked from another manifest. Apply
        // the explicit environment setting below regardless of env order.
        if values
            .iter()
            .any(|(suffix, value)| *suffix == "_URL" && value != &addon.url)
        {
            addon.playback_links = false;
            addon.catalogs = None;
        }
        for (suffix, value) in values {
            match suffix {
                "_URL" => addon.url = value,
                "_PLAYBACK_LINKS" => match value.to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => addon.playback_links = true,
                    "0" | "false" | "no" | "off" => addon.playback_links = false,
                    _ => addon.problem = Some("PLAYBACK_LINKS must be true or false".into()),
                },
                "_NAME" => addon.name = Some(value),
                "_ALLOW_PRIVATE_NETWORK" => match value.to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => addon.allow_private_network = true,
                    "0" | "false" | "no" | "off" => addon.allow_private_network = false,
                    _ => addon.problem = Some("ALLOW_PRIVATE_NETWORK must be true or false".into()),
                },
                "_ALLOW_P2P_ENGINE" => match value.to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => addon.allow_p2p_engine = true,
                    "0" | "false" | "no" | "off" => addon.allow_p2p_engine = false,
                    _ => addon.problem = Some("ALLOW_P2P_ENGINE must be true or false".into()),
                },
                _ => match value.parse::<u64>() {
                    Ok(ms) => addon.timeout_ms = Some(ms),
                    Err(_) => addon.problem = Some("TIMEOUT_MS must be an integer".into()),
                },
            }
        }
        if addon.url.trim().is_empty() && addon.problem.is_none() {
            addon.problem = Some("VELVET_ADDON_<ID>_URL is not set for this addon".into());
        }
    }
}

/// Warn about and repair overly permissive secret files (`secrets.toml`) to
/// private permissions (mode `0600` on Unix, owner-only protected DACL on Windows).
pub fn ensure_private_file(path: &Path) {
    if let Ok(false) = crate::fs_acl::is_private_file(path) {
        tracing::warn!(
            path = %path.display(),
            "secret file has overly permissive permissions; repairing"
        );
        if let Err(err) = crate::fs_acl::make_private_file(path) {
            tracing::warn!(path = %path.display(), error = %err, "failed to repair secret file permissions");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn docker_client_config_is_only_discovered_in_the_config_mount() {
        assert_eq!(
            docker_client_config_path(Path::new("/config"), true).as_deref(),
            Some(Path::new("/config/velvet.toml"))
        );
        assert!(docker_client_config_path(Path::new("/tmp/example/config"), true).is_none());
    }
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "velvet-brain-config-{name}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn atomic_secrets_round_trip_and_support_all_slots() {
        let dir = temp_path("atomic");
        let path = dir.join("nested/secrets.toml");
        let mut secrets = SecretConfig::default();
        for slot in velvet_plugins::KNOWN_SLOTS {
            set_secret_slot(
                &mut secrets,
                slot.name,
                Some(format!("  key-{}  ", slot.name)),
            )
            .unwrap();
        }
        assert!(set_secret_slot(&mut secrets, "unknown", Some("sentinel".into())).is_err());
        write_secrets_atomic(&path, &secrets).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let mut secrets = read_secrets_file(&path).unwrap();
        for slot in velvet_plugins::KNOWN_SLOTS {
            assert_eq!(
                velvet_plugins::secret_for_slot(slot.name, &secrets),
                Some(format!("key-{}", slot.name).as_str())
            );
            set_secret_slot(&mut secrets, slot.name, None).unwrap();
        }
        write_secrets_atomic(&path, &secrets).unwrap();
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        let reloaded = read_secrets_file(&path).unwrap();
        assert!(
            velvet_plugins::KNOWN_SLOTS
                .iter()
                .all(|slot| velvet_plugins::secret_for_slot(slot.name, &reloaded).is_none())
        );
        fs::create_dir(dir.join("target")).unwrap();
        assert!(write_secrets_atomic(&dir.join("target"), &secrets).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn config_edits_keep_other_sections_and_default_creation_does_not_overwrite() {
        let dir = temp_path("typed");
        let path = dir.join("velvet.toml");
        write_default_config_if_missing(&path).unwrap();
        let mut doc: toml_edit::DocumentMut = fs::read_to_string(&path).unwrap().parse().unwrap();
        set_config_value(&mut doc, "brain", "require_auth", true).unwrap();
        set_config_value(&mut doc, "future", "custom", 123_i64).unwrap();
        write_brain_config_atomic(&path, &doc).unwrap();
        write_default_config_if_missing(&path).unwrap();
        let doc: toml_edit::DocumentMut = fs::read_to_string(&path).unwrap().parse().unwrap();
        assert_eq!(
            get_config_value(&doc, "brain", "require_auth")
                .unwrap()
                .as_bool(),
            Some(true)
        );
        assert_eq!(
            get_config_value(&doc, "future", "custom")
                .unwrap()
                .as_integer(),
            Some(123)
        );
        assert_eq!(
            get_config_value(&doc, "catalog", "warm_interval_mins")
                .unwrap()
                .as_integer(),
            Some(30)
        );
        assert_eq!(
            get_config_value(&doc, "catalog", "adapter_sync_interval_mins")
                .unwrap()
                .as_integer(),
            Some(BrainConfig::default().adapter_sync_interval_mins as i64)
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parses_cli_flags() {
        let cli = parse_cli(vec![
            "--config".into(),
            "custom.toml".into(),
            "--bind".into(),
            "127.0.0.1:9999".into(),
            "--data-dir".into(),
            "/tmp/data".into(),
            "--plugins-dir".into(),
            "/tmp/plugins".into(),
            "--no-web-remote".into(),
        ])
        .unwrap();
        assert_eq!(cli.config_path.as_deref(), Some(Path::new("custom.toml")));
        assert_eq!(cli.bind_addr.as_deref(), Some("127.0.0.1:9999"));
        assert!(cli.no_web_remote);
    }

    #[test]
    fn parses_example_shape_and_secrets_without_inventing_credentials() {
        let dir = temp_path("load");
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("velvet.toml");
        let secrets_path = dir.join("secrets.toml");
        std::fs::write(
            &config_path,
            format!(
                r#"
[brain]
name = "Test Brain"
bind_addr = "127.0.0.1:17420"
data_dir = '{}'
plugins_dir = "./plugins-test"
enable_web_remote = true
lan_url = "http://example.test:17420"

[catalog]
warm_interval_mins = 12
adapter_sync_interval_mins = 0
prewarm_artwork = false

[secrets]
path = '{}'
"#,
                dir.join("data").display(),
                secrets_path.display()
            ),
        )
        .unwrap();
        std::fs::write(
            &secrets_path,
            r#"
tmdb_api_key = "tmdb-test"
realdebrid_api_key = "rd-test"

[extra_slots]
torz = "torz-test"
"#,
        )
        .unwrap();
        let cli = CliOptions {
            config_path: Some(config_path),
            ..Default::default()
        };
        let loaded = load(&cli).unwrap();
        assert_eq!(loaded.brain.name, "Test Brain");
        assert_eq!(loaded.brain.bind_addr, "127.0.0.1:17420");
        assert_eq!(loaded.brain.warm_interval_mins, 12);
        assert_eq!(loaded.brain.adapter_sync_interval_mins, 0);
        assert_eq!(loaded.secrets.tmdb_api_key.as_deref(), Some("tmdb-test"));
        assert_eq!(
            loaded.secrets.realdebrid_api_key.as_deref(),
            Some("rd-test")
        );
        assert_eq!(
            loaded.secrets.extra_slots.get("torz").map(String::as_str),
            Some("torz-test")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn comments_and_escapes_are_handled() {
        let parsed: FileConfig = toml::from_str(
            "[brain]\nname = \"A \\\"quoted\\\" brain\" # comment\nbind_addr=\"x\"\n",
        )
        .unwrap();
        assert_eq!(parsed.brain.name.as_deref(), Some("A \"quoted\" brain"));
    }

    #[test]
    fn secure_defaults_and_toggles() {
        let config = BrainConfig::default();
        assert!(!config.require_auth);

        let parsed: FileConfig = toml::from_str("[brain]\nrequire_auth = true\n").unwrap();
        let mut config = BrainConfig::default();
        apply_brain_file(&mut config, parsed).unwrap();
        assert!(config.require_auth);

        let sec_parsed: SecretsFile = toml::from_str(
            "[secrets]\ntmdb_api_key = 'single-quoted-ok'\n[secrets.extra_slots]\ncomet = 'c'\n",
        )
        .unwrap();
        let mut sec = SecretConfig::default();
        apply_secrets_file(&mut sec, sec_parsed);
        assert_eq!(sec.tmdb_api_key.as_deref(), Some("single-quoted-ok"));
        assert_eq!(sec.extra_slots.get("comet").map(String::as_str), Some("c"));
    }

    #[cfg(unix)]
    #[test]
    fn secret_file_permissions_are_repaired() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_path("perm");
        std::fs::write(&path, "x").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        ensure_private_file(&path);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn addons_round_trip_and_malformed_entries_are_preserved_verbatim() {
        let dir = temp_path("addons");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("secrets.toml");
        std::fs::write(
            &path,
            r#"tmdb_api_key = "tmdb-1"

[addons.aio]
url = "https://aio.example.com/stremio/u/SECRETBLOB/manifest.json"
name = "AIOStreams"
timeout_ms = 7000

[addons.home]
url = "http://192.168.1.20:8000/SECRETCFG"
allow_private_network = true

[addons.typo]
url = "https://typo.example.com/SECRETTYPO"
allow_private = true

[addons.wrongtype]
url = "https://w.example.com/SECRETW"
timeout_ms = "5000"

[secrets.addons.nested]
url = "https://n.example.com/x"
"#,
        )
        .unwrap();
        let mut secrets = read_secrets_file(&path).unwrap();
        assert_eq!(secrets.tmdb_api_key.as_deref(), Some("tmdb-1"));
        let aio = &secrets.addons["aio"];
        assert_eq!(
            (aio.name.as_deref(), aio.timeout_ms, aio.problem.as_deref()),
            (Some("AIOStreams"), Some(7000), None)
        );
        assert!(secrets.addons["home"].allow_private_network);
        assert!(secrets.addons.contains_key("nested"));
        let typo = &secrets.addons["typo"];
        assert!(
            typo.problem
                .as_deref()
                .unwrap()
                .contains("unknown key `allow_private`")
        );
        assert!(typo.managed_on_host(), "malformed entries are host-only");
        let wrong = &secrets.addons["wrongtype"];
        assert!(
            wrong
                .problem
                .as_deref()
                .unwrap()
                .contains("timeout_ms as an integer")
        );
        for addon in secrets.addons.values() {
            assert!(
                !addon
                    .problem
                    .as_deref()
                    .unwrap_or_default()
                    .contains("SECRET")
            );
        }
        let listing = velvet_plugins::describe_addons(&secrets.addons);
        assert!(!serde_json::to_string(&listing).unwrap().contains("SECRET"));

        // Saving an unrelated credential rewrites the file without touching
        // any addon, malformed ones included.
        set_secret_slot(&mut secrets, "realdebrid", Some("rd-2".into())).unwrap();
        write_secrets_atomic(&path, &secrets).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let again = read_secrets_file(&path).unwrap();
        assert_eq!(again.realdebrid_api_key.as_deref(), Some("rd-2"));
        assert_eq!(again.addons.len(), 5);
        assert_eq!(
            again.addons["aio"].url,
            "https://aio.example.com/stremio/u/SECRETBLOB/manifest.json"
        );
        assert!(
            again.addons["typo"].problem.is_some() && text.contains("allow_private = true"),
            "{text}"
        );
        assert!(text.contains("timeout_ms = \"5000\""), "{text}");
        assert!(remove_addon(&mut secrets, "typo"));
        assert!(!remove_addon(&mut secrets, "typo"));
        write_secrets_atomic(&path, &secrets).unwrap();
        assert!(
            !read_secrets_file(&path)
                .unwrap()
                .addons
                .contains_key("typo")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn addon_playback_hint_is_specific_to_the_saved_url() {
        let mut secrets = SecretConfig::default();
        let addon = parse_addon_entry(
            toml::from_str("url = 'https://aio.example.com/first'\nplayback_links = true\n")
                .unwrap(),
        );
        assert!(addon.playback_links && addon.problem.is_none());
        secrets.addons.insert("aio".into(), addon);
        let variable =
            |key: &str, value: &str| (format!("VELVET_ADDON_AIO_{key}"), value.to_string());
        apply_addon_env(&mut secrets, [variable("NAME", "New name")]);
        assert!(secrets.addons["aio"].playback_links);
        apply_addon_env(
            &mut secrets,
            [variable("URL", "https://aio.example.com/another")],
        );
        assert!(!secrets.addons["aio"].playback_links);
        apply_addon_env(
            &mut secrets,
            [
                variable("PLAYBACK_LINKS", "true"),
                variable("URL", "https://aio.example.com/third"),
            ],
        );
        assert!(secrets.addons["aio"].playback_links);
    }

    #[test]
    fn non_table_addon_entries_survive_saves_and_unsafe_rewrites_are_refused() {
        let dir = temp_path("addon-shapes");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("secrets.toml");
        std::fs::write(
            &path,
            "[addons]\ninline = \"https://i.example.com/SECRETINLINE/manifest.json\"\n\n[[addons.arr]]\nurl = \"https://a.example.com/SECRETARR\"\n",
        )
        .unwrap();
        let mut secrets = read_secrets_file(&path).unwrap();
        assert!(
            secrets.addons["inline"].managed_on_host() && secrets.addons["arr"].managed_on_host()
        );
        set_secret_slot(&mut secrets, "realdebrid", Some("rd-3".into())).unwrap();
        write_secrets_atomic(&path, &secrets).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("SECRETINLINE") && text.contains("SECRETARR"),
            "{text}"
        );
        let again = read_secrets_file(&path).unwrap();
        assert_eq!(again.realdebrid_api_key.as_deref(), Some("rd-3"));
        assert!(again.addons["inline"].problem.is_some() && again.addons["arr"].problem.is_some());

        // The same id in two sections cannot be written back as one table:
        // listed as a problem, and writes fail instead of dropping a copy.
        let original = "[addons.dup]\nurl = \"https://root.example.com/SECRETROOT\"\n\n[secrets.addons.dup]\nurl = \"https://nested.example.com/SECRETNESTED\"\n";
        std::fs::write(&path, original).unwrap();
        let secrets = read_secrets_file(&path).unwrap();
        let dup = &secrets.addons["dup"];
        assert!(
            dup.problem
                .as_deref()
                .unwrap()
                .contains("more than one section")
                && dup.managed_on_host()
        );
        let err = write_secrets_atomic(&path, &secrets)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("cannot rewrite") && !err.contains("SECRET"),
            "{err}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        // A non-table `addons` key no longer fails the whole file.
        std::fs::write(&path, "tmdb_api_key = \"t\"\naddons = \"oops\"\n").unwrap();
        let secrets = read_secrets_file(&path).unwrap();
        assert_eq!(secrets.tmdb_api_key.as_deref(), Some("t"));
        let listing = velvet_plugins::describe_addons(&secrets.addons);
        assert!(
            listing[0]
                .problem
                .as_deref()
                .unwrap()
                .contains("must be a table")
        );
        assert!(write_secrets_atomic(&path, &secrets).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The torrent-engine opt-in is a host setting like the private-network
    /// one: read from the file and the environment, written back only when
    /// set, and enough by itself to keep the setup page off the addon.
    #[test]
    fn the_torrent_engine_setting_is_read_written_and_host_managed() {
        let entry: toml::Value = toml::from_str(
            "url = \"https://aio.example.com/SECRETCFG\"\nallow_p2p_engine = true\n",
        )
        .unwrap();
        let addon = parse_addon_entry(entry);
        assert!(addon.allow_p2p_engine && addon.problem.is_none());
        assert!(addon.managed_on_host() && !addon.allow_private_network);
        let written = toml::to_string(&addon).unwrap();
        assert!(written.contains("allow_p2p_engine = true"), "{written}");
        let plain = AddonSecret {
            allow_p2p_engine: false,
            ..addon.clone()
        };
        assert!(!toml::to_string(&plain).unwrap().contains("p2p"));
        assert!(!plain.managed_on_host());
        let wrong: toml::Value = toml::from_str(
            "url = \"https://aio.example.com/SECRETCFG\"\nallow_p2p_engine = \"yes\"\n",
        )
        .unwrap();
        let problem = parse_addon_entry(wrong).problem.unwrap();
        assert!(problem.contains("allow_p2p_engine") && !problem.contains("SECRETCFG"));

        let mut secrets = SecretConfig::default();
        let vars = [
            ("VELVET_ADDON_AIO_URL", "https://env.example.com/SECRETENV"),
            ("VELVET_ADDON_AIO_ALLOW_P2P_ENGINE", "true"),
            ("VELVET_ADDON_BAD_URL", "https://bad.example.com/"),
            ("VELVET_ADDON_BAD_ALLOW_P2P_ENGINE", "perhaps"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        apply_addon_env(&mut secrets, vars);
        assert!(secrets.addons["aio"].allow_p2p_engine);
        assert_eq!(
            secrets.addons["bad"].problem.as_deref(),
            Some("ALLOW_P2P_ENGINE must be true or false")
        );
    }

    /// Catalog choices survive a save, a restart and an unrelated rewrite.
    /// An empty list (show none) stays distinct from no choice at all.
    #[test]
    fn addon_catalog_choices_round_trip_through_secrets_toml() {
        let dir = temp_path("addon-catalogs");
        let path = dir.join("secrets.toml");
        let choices = [
            ("none", Some(vec![])),
            ("top", Some(vec!["movie:top".to_string()])),
            ("unset", None),
        ];
        let mut secrets = SecretConfig::default();
        for (id, catalogs) in &choices {
            set_addon(
                &mut secrets,
                id,
                AddonSecret {
                    url: format!("https://{id}.example.com/SECRETCFG"),
                    catalogs: catalogs.clone(),
                    ..Default::default()
                },
            );
        }
        write_secrets_atomic(&path, &secrets).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("catalogs = []"), "{written}");
        assert!(written.contains("catalogs = [\"movie:top\"]"), "{written}");
        for _ in 0..2 {
            let mut reloaded = load_secrets(&path).unwrap();
            for (id, catalogs) in &choices {
                let addon = &reloaded.addons[*id];
                assert_eq!(addon.problem, None, "{id}");
                assert!(!addon.managed_on_host(), "{id}");
                assert_eq!(&addon.catalogs, catalogs, "{id}");
            }
            assert_eq!(velvet_plugins::describe_addons(&reloaded.addons).len(), 3);
            reloaded.tmdb_api_key = Some("unrelated".into());
            write_secrets_atomic(&path, &reloaded).unwrap();
        }

        let parse = |catalogs: &str| {
            parse_addon_entry(
                toml::from_str(&format!(
                    "url = \"https://aio.example.com/SECRETCFG\"\ncatalogs = {catalogs}\n"
                ))
                .unwrap(),
            )
        };
        assert_eq!(
            parse("[\" movie:top \", \"movie:top\", \"tv:mdblist:12\"]").catalogs,
            Some(vec!["movie:top".into(), "tv:mdblist:12".into()])
        );
        let too_many = format!("[{}]", "\"movie:top\",".repeat(33));
        for bad in [
            "\"movie:top\"",
            "[1]",
            "[\"top\"]",
            "[\"channel:live\"]",
            "[\"movie:..\"]",
            too_many.as_str(),
        ] {
            let addon = parse(bad);
            let problem = addon.problem.expect(bad);
            assert!(problem.contains("catalogs"), "{bad}: {problem}");
            assert!(!problem.contains("SECRETCFG"));
            assert!(addon.preserved_toml.is_some(), "kept as written: {bad}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn addon_env_overrides_mark_entries_host_managed_and_are_never_persisted() {
        let mut secrets = SecretConfig::default();
        set_addon(
            &mut secrets,
            "aio",
            AddonSecret {
                url: "https://file.example.com/x".into(),
                ..Default::default()
            },
        );
        let vars = [
            ("VELVET_ADDON_AIO_URL", "https://env.example.com/SECRETENV"),
            ("VELVET_ADDON_HOME_COMET_URL", "http://comet:8000/cfg"),
            ("VELVET_ADDON_HOME_COMET_ALLOW_PRIVATE_NETWORK", "true"),
            ("VELVET_ADDON_HOME_COMET_TIMEOUT_MS", "9000"),
            ("VELVET_ADDON_HOME_COMET_NAME", "Home Comet"),
            ("VELVET_ADDON_NOURL_NAME", "No URL"),
            ("VELVET_ADDON_BADFLAG_URL", "https://b.example.com/"),
            ("VELVET_ADDON_BADFLAG_ALLOW_PRIVATE_NETWORK", "maybe"),
            ("VELVET_ADDON_lower_URL", "https://ignored.example.com/"),
            ("VELVET_ADDON__URL", "https://ignored.example.com/"),
            ("VELVET_ADDON_URL", "https://ignored.example.com/"),
            ("VELVET_TMDB_API_KEY", "unrelated"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        apply_addon_env(&mut secrets, vars);
        let ids: Vec<&str> = secrets.addons.keys().map(String::as_str).collect();
        assert_eq!(ids, ["aio", "badflag", "home-comet", "nourl"]);
        let aio = &secrets.addons["aio"];
        assert!(aio.from_env && aio.managed_on_host());
        assert_eq!(aio.url, "https://env.example.com/SECRETENV");
        let home = &secrets.addons["home-comet"];
        assert!(home.allow_private_network && home.problem.is_none());
        assert_eq!(
            (home.timeout_ms, home.name.as_deref()),
            (Some(9000), Some("Home Comet"))
        );
        assert!(
            secrets.addons["nourl"]
                .problem
                .as_deref()
                .unwrap()
                .contains("_URL is not set")
        );
        assert!(
            secrets.addons["badflag"]
                .problem
                .as_deref()
                .unwrap()
                .contains("true or false")
        );
        let encoded = encode_secrets(&secrets).unwrap();
        assert!(
            !encoded.contains("SECRETENV") && !encoded.contains("comet:8000"),
            "{encoded}"
        );
    }

    #[test]
    fn scrapers_builtin_parses_and_defaults_on() {
        assert!(BrainConfig::default().builtin_scrapers);
        let mut config = BrainConfig::default();
        apply_brain_file(
            &mut config,
            toml::from_str("[scrapers]\nbuiltin = false\n").unwrap(),
        )
        .unwrap();
        assert!(!config.builtin_scrapers);
        let mut config = BrainConfig::default();
        apply_brain_file(&mut config, toml::from_str(DEFAULT_CONFIG).unwrap()).unwrap();
        assert!(config.builtin_scrapers);
        let example = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/velvet.example.toml"
        ))
        .unwrap();
        let mut config = BrainConfig::default();
        apply_brain_file(&mut config, toml::from_str(&example).unwrap()).unwrap();
        assert!(config.builtin_scrapers);
    }

    #[test]
    fn online_segments_default_to_true_and_can_be_disabled() {
        let mut config = BrainConfig::default();
        apply_brain_file(&mut config, toml::from_str("[segments]\n").unwrap()).unwrap();
        assert!(config.segments_online);
        let disabled = toml::from_str("[segments]\nonline = false\n").unwrap();
        apply_brain_file(&mut config, disabled).unwrap();
        assert!(!config.segments_online);
    }

    #[test]
    fn malformed_secrets_toml_never_leaks_secret_in_error() {
        let dir = temp_path("redact-secret");
        std::fs::create_dir_all(&dir).unwrap();
        let secrets_path = dir.join("secrets.toml");
        let sentinel = "SENTINEL_SECRET_KEY_NEVER_LEAK_9981";
        let malformed = format!("tmdb_api_key = \"{sentinel}\n");
        let err = parse_secrets_sanitized(&malformed, &secrets_path).unwrap_err();
        let rendered = format!("{err:#}");
        assert!(
            !rendered.contains(sentinel),
            "secrets.toml parse error must never include credential text: {rendered}"
        );
        assert!(rendered.contains("line 1"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn realdebrid_env_override_clears_stale_oauth_metadata() {
        let mut secrets = SecretConfig {
            realdebrid_api_key: Some("oauth-access".into()),
            ..Default::default()
        };
        for (k, v) in [
            ("realdebrid_refresh_token", "r1"),
            ("realdebrid_client_id", "cid"),
            ("realdebrid_client_secret", "csec"),
            ("realdebrid_expires_at", "2099-01-01T00:00:00Z"),
        ] {
            secrets.extra_slots.insert(k.into(), v.into());
        }
        apply_realdebrid_env_key(&mut secrets, "env-static-key".into());
        assert_eq!(
            secrets.realdebrid_api_key.as_deref(),
            Some("env-static-key")
        );
        assert!(!secrets.extra_slots.contains_key("realdebrid_refresh_token"));
        assert!(!secrets.extra_slots.contains_key("realdebrid_client_id"));
        assert!(!secrets.extra_slots.contains_key("realdebrid_client_secret"));
        assert!(!secrets.extra_slots.contains_key("realdebrid_expires_at"));
    }
}
