use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use velvet_plugins::SecretConfig;

pub(crate) const ADMIN_TOKEN_FILE: &str = "admin.token";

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
    pub prewarm_artwork: bool,
    pub secrets_path: PathBuf,
    /// Enforce `Authorization: Bearer <token>` (from the pairing exchange) on
    /// every API/WS route except health and pairing. Off by default so
    /// existing Fire TV / LAN web-remote setups keep working.
    pub require_auth: bool,
    /// Override automatic mDNS advertisement on non-loopback listeners.
    pub enable_mdns: Option<bool>,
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
            prewarm_artwork: true,
            secrets_path: PathBuf::from("./secrets.toml"),
            require_auth: false,
            enable_mdns: None,
        }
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
    pub no_web_remote: bool,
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
            "--no-web-remote" => out.no_web_remote = true,
            "--help" | "-h" => bail!(
                "usage: velvet-brain [--config PATH] [--bind ADDR] [--data-dir PATH] [--plugins-dir PATH] [--no-web-remote]"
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
    let config_path = cli
        .config_path
        .clone()
        .unwrap_or_else(|| PathBuf::from("velvet.toml"));
    let explicit_config = cli.config_path.is_some();
    let mut brain = BrainConfig::default();

    if config_path.exists() {
        let text = std::fs::read_to_string(&config_path)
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
            secrets.trakt_client_id = value;
            secrets.extra_slots.remove("trakt_access_token");
        }
        "mdblist" => secrets.mdblist_api_key = value,
        "premiumize" => secrets.premiumize_api_key = value,
        "realdebrid" => secrets.realdebrid_api_key = value,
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

pub fn write_secrets_atomic(path: &Path, secrets: &SecretConfig) -> Result<()> {
    let text = toml::to_string_pretty(secrets).map_err(|_| anyhow!("could not encode secrets"))?;
    write_atomic(path, text.as_bytes(), false).map(|_| ())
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o7777 != 0o600 {
            // Change permissions on the opened file, after checking we opened
            // the same file that was stat'ed.
            use std::os::unix::fs::MetadataExt;
            let file = fs::File::open(path)?;
            let opened = file.metadata()?;
            if opened.ino() != info.ino() || opened.dev() != info.dev() {
                bail!("secrets file changed while correcting permissions");
            }
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
    }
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
prewarm_artwork = true

[secrets]
path = "./secrets.toml"
"#;

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8], if_missing: bool) -> Result<bool> {
    let parent = parent_dir(path);
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".velvet-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    let result = (|| -> std::io::Result<bool> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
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
            fs::rename(&temp, path)?;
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
    secrets: SecretsPathSection,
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
}

#[derive(Debug, Default, Deserialize)]
struct CatalogSection {
    warm_interval_mins: Option<i64>,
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
    if let Some(v) = file.catalog.warm_interval_mins {
        config.warm_interval_mins =
            u64::try_from(v).map_err(|_| anyhow!("catalog.warm_interval_mins must be positive"))?;
    }
    if let Some(v) = file.catalog.prewarm_artwork {
        config.prewarm_artwork = v;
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
    if let Some(v) = env_bool("VELVET_PREWARM_ARTWORK") {
        config.prewarm_artwork = v;
    }
    Ok(())
}

fn apply_secret_env(secrets: &mut SecretConfig) {
    if let Some(v) = env_string("VELVET_TMDB_API_KEY") {
        secrets.tmdb_api_key = Some(v);
    }
    if let Some(v) = env_string("VELVET_TRAKT_CLIENT_ID") {
        if secrets.trakt_client_id.as_ref() != Some(&v) {
            secrets.extra_slots.remove("trakt_access_token");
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
        secrets.realdebrid_api_key = Some(v);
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
}

/// Warn about and repair group/world-readable secret files (`secrets.toml`)
/// to mode 0600. No-op off Unix.
pub fn ensure_private_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mode = meta.permissions().mode();
            if mode & 0o077 != 0 {
                tracing::warn!(
                    path = %path.display(),
                    mode = format!("{:o}", mode & 0o777),
                    "secret file is group/world accessible; repairing to 0600"
                );
                if let Err(err) =
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                {
                    tracing::warn!(path = %path.display(), error = %err, "failed to repair secret file permissions");
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;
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
data_dir = "{}"
plugins_dir = "./plugins-test"
enable_web_remote = true
lan_url = "http://example.test:17420"

[catalog]
warm_interval_mins = 12
prewarm_artwork = false

[secrets]
path = "{}"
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
}
