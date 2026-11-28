use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use velvet_plugins::SecretConfig;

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
    let config_path = cli
        .config_path
        .clone()
        .unwrap_or_else(|| PathBuf::from("velvet.toml"));
    let explicit_config = cli.config_path.is_some();
    let mut brain = BrainConfig::default();

    if config_path.exists() {
        let text = std::fs::read_to_string(&config_path)
            .with_context(|| format!("failed to read {}", config_path.display()))?;
        let parsed: FileConfig = toml::from_str(&text)
            .with_context(|| format!("invalid {}", config_path.display()))?;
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

    let mut secrets = SecretConfig::default();
    if brain.secrets_path.exists() {
        ensure_private_file(&brain.secrets_path);
        let text = std::fs::read_to_string(&brain.secrets_path)
            .with_context(|| format!("failed to read {}", brain.secrets_path.display()))?;
        let parsed: SecretsFile = parse_secrets_sanitized(&text, &brain.secrets_path)?;
        apply_secrets_file(&mut secrets, parsed);
    }
    apply_secret_env(&mut secrets);

    Ok(LoadedConfig { brain, secrets })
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
    let pick = |a: Option<String>, b: Option<String>, c: Option<String>| {
        a.or(b).or(c).and_then(non_empty)
    };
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
