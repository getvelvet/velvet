use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use velvet_plugins::SecretConfig;

#[derive(Debug, Clone)]
pub struct BrainConfig {
    pub name: String,
    pub bind_addr: String,
    pub data_dir: PathBuf,
    pub plugins_dir: PathBuf,
    pub enable_web_remote: bool,
    pub enable_iroh_quic: bool,
    pub lan_url: Option<String>,
    pub tailscale_url: Option<String>,
    pub web_remote_dir: PathBuf,
    pub warm_interval_mins: u64,
    pub prewarm_artwork: bool,
    pub secrets_path: PathBuf,
    pub import_redlight: Option<PathBuf>,
    /// Enforce `Authorization: Bearer <token>` (from the pairing exchange) on
    /// every API/WS route except health and pairing. Off by default so
    /// existing Fire TV / LAN web-remote setups keep working.
    pub require_auth: bool,
    /// Iroh node ids allowed to call the RPC in addition to enrolled peers.
    pub iroh_allowed_peers: Vec<String>,
    /// Explicit escape hatch: accept any Iroh peer. Never the default.
    pub iroh_allow_any_peer: bool,
    /// Gate for `POST /api/v1/import/redlight` (`VELVET_ENABLE_LOCAL_IMPORT=1`).
    pub enable_local_import: bool,
    /// Only files beneath this directory may be imported over HTTP.
    pub import_dir: PathBuf,
}

impl Default for BrainConfig {
    fn default() -> Self {
        Self {
            name: "Velvet Brain".into(),
            bind_addr: "0.0.0.0:7420".into(),
            data_dir: PathBuf::from("./data"),
            plugins_dir: PathBuf::from("./plugins/dist"),
            enable_web_remote: true,
            // Opt-in: an iroh endpoint is reachable from the internet via relays.
            enable_iroh_quic: false,
            lan_url: None,
            tailscale_url: None,
            web_remote_dir: PathBuf::from("./web-remote"),
            warm_interval_mins: 30,
            prewarm_artwork: true,
            secrets_path: PathBuf::from("./secrets.toml"),
            import_redlight: None,
            require_auth: false,
            iroh_allowed_peers: Vec::new(),
            iroh_allow_any_peer: false,
            enable_local_import: false,
            import_dir: default_import_dir(),
        }
    }
}

fn default_import_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".local/share/velvet/imports")
}

fn split_list(raw: &str) -> Vec<String> {
    raw.split([',', ' ', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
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
    pub no_iroh: bool,
    pub import_redlight: Option<PathBuf>,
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
            "--no-iroh" => out.no_iroh = true,
            "--import-redlight" => {
                out.import_redlight = Some(PathBuf::from(required_value(
                    &mut args,
                    "--import-redlight",
                )?))
            }
            "--help" | "-h" => bail!(
                "usage: velvet-brain [--config PATH] [--bind ADDR] [--data-dir PATH] [--plugins-dir PATH] [--no-web-remote] [--no-iroh] [--import-redlight PATH]"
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
        let values = parse_simple_toml(&text)
            .with_context(|| format!("invalid {}", config_path.display()))?;
        apply_brain_values(&mut brain, &values)?;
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
    if cli.no_iroh {
        brain.enable_iroh_quic = false;
    }
    if let Some(path) = &cli.import_redlight {
        brain.import_redlight = Some(path.clone());
    }

    let mut secrets = SecretConfig::default();
    if brain.secrets_path.exists() {
        ensure_private_file(&brain.secrets_path);
        let text = std::fs::read_to_string(&brain.secrets_path)
            .with_context(|| format!("failed to read {}", brain.secrets_path.display()))?;
        let values = parse_simple_toml(&text)
            .with_context(|| format!("invalid {}", brain.secrets_path.display()))?;
        apply_secret_values(&mut secrets, &values)?;
    }
    apply_secret_env(&mut secrets);

    Ok(LoadedConfig { brain, secrets })
}

#[derive(Debug, Clone, PartialEq)]
enum TomlValue {
    String(String),
    Integer(i64),
    Boolean(bool),
}

fn parse_simple_toml(input: &str) -> Result<HashMap<(String, String), TomlValue>> {
    let mut section = String::new();
    let mut out = HashMap::new();
    for (line_index, raw_line) in input.lines().enumerate() {
        let line = strip_comment(raw_line).trim().to_string();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') || line.starts_with("[[") {
                bail!("line {}: malformed section header", line_index + 1);
            }
            section = line.trim_matches(['[', ']']).trim().to_string();
            if section.is_empty() {
                bail!("line {}: empty section header", line_index + 1);
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            bail!("line {}: expected key = value", line_index + 1);
        };
        let key = key.trim();
        if key.is_empty() {
            bail!("line {}: empty key", line_index + 1);
        }
        let value =
            parse_value(value.trim()).map_err(|err| anyhow!("line {}: {err}", line_index + 1))?;
        out.insert((section.clone(), key.to_string()), value);
    }
    Ok(out)
}

fn strip_comment(line: &str) -> String {
    let mut out = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        if in_string && ch == '\\' {
            out.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_string = !in_string;
            out.push(ch);
            continue;
        }
        if ch == '#' && !in_string {
            break;
        }
        out.push(ch);
    }
    out
}

fn parse_value(raw: &str) -> Result<TomlValue> {
    if raw.starts_with('"') {
        if !raw.ends_with('"') || raw.len() < 2 {
            bail!("unterminated string");
        }
        let value: String =
            serde_json::from_str(raw).map_err(|_| anyhow!("invalid string escape"))?;
        return Ok(TomlValue::String(value));
    }
    match raw {
        "true" => return Ok(TomlValue::Boolean(true)),
        "false" => return Ok(TomlValue::Boolean(false)),
        _ => {}
    }
    if let Ok(value) = raw.replace('_', "").parse::<i64>() {
        return Ok(TomlValue::Integer(value));
    }
    bail!("unsupported value {raw:?}; supported values are strings, booleans, and integers")
}

fn string_value(
    values: &HashMap<(String, String), TomlValue>,
    section: &str,
    key: &str,
) -> Option<String> {
    match values.get(&(section.into(), key.into())) {
        Some(TomlValue::String(value)) => Some(value.clone()),
        _ => None,
    }
}

fn bool_value(
    values: &HashMap<(String, String), TomlValue>,
    section: &str,
    key: &str,
) -> Option<bool> {
    match values.get(&(section.into(), key.into())) {
        Some(TomlValue::Boolean(value)) => Some(*value),
        _ => None,
    }
}

fn integer_value(
    values: &HashMap<(String, String), TomlValue>,
    section: &str,
    key: &str,
) -> Option<i64> {
    match values.get(&(section.into(), key.into())) {
        Some(TomlValue::Integer(value)) => Some(*value),
        _ => None,
    }
}

fn apply_brain_values(
    config: &mut BrainConfig,
    values: &HashMap<(String, String), TomlValue>,
) -> Result<()> {
    if let Some(v) = string_value(values, "brain", "name") {
        config.name = v;
    }
    if let Some(v) = string_value(values, "brain", "bind_addr") {
        config.bind_addr = v;
    }
    if let Some(v) = string_value(values, "brain", "data_dir") {
        config.data_dir = PathBuf::from(v);
    }
    if let Some(v) = string_value(values, "brain", "plugins_dir") {
        config.plugins_dir = PathBuf::from(v);
    }
    if let Some(v) = bool_value(values, "brain", "enable_web_remote") {
        config.enable_web_remote = v;
    }
    if let Some(v) = bool_value(values, "brain", "enable_iroh_quic") {
        config.enable_iroh_quic = v;
    }
    if let Some(v) = bool_value(values, "brain", "iroh_enabled") {
        config.enable_iroh_quic = v;
    }
    if let Some(v) = string_value(values, "brain", "iroh_allowed_peers") {
        config.iroh_allowed_peers = split_list(&v);
    }
    if let Some(v) = bool_value(values, "brain", "iroh_allow_any_peer") {
        config.iroh_allow_any_peer = v;
    }
    if let Some(v) = bool_value(values, "brain", "require_auth") {
        config.require_auth = v;
    }
    if let Some(v) = bool_value(values, "brain", "enable_local_import") {
        config.enable_local_import = v;
    }
    if let Some(v) = string_value(values, "brain", "import_dir") {
        config.import_dir = PathBuf::from(v);
    }
    if let Some(v) = string_value(values, "brain", "lan_url") {
        config.lan_url = non_empty(v);
    }
    if let Some(v) = string_value(values, "brain", "tailscale_url") {
        config.tailscale_url = non_empty(v);
    }
    if let Some(v) = string_value(values, "brain", "web_remote_dir") {
        config.web_remote_dir = PathBuf::from(v);
    }
    if let Some(v) = integer_value(values, "catalog", "warm_interval_mins") {
        config.warm_interval_mins =
            u64::try_from(v).map_err(|_| anyhow!("catalog.warm_interval_mins must be positive"))?;
    }
    if let Some(v) = bool_value(values, "catalog", "prewarm_artwork") {
        config.prewarm_artwork = v;
    }
    if let Some(v) = string_value(values, "secrets", "path") {
        config.secrets_path = PathBuf::from(v);
    }
    Ok(())
}

fn apply_secret_values(
    secrets: &mut SecretConfig,
    values: &HashMap<(String, String), TomlValue>,
) -> Result<()> {
    secrets.tmdb_api_key = secret_string(values, "tmdb_api_key");
    secrets.trakt_client_id = secret_string(values, "trakt_client_id");
    secrets.mdblist_api_key = secret_string(values, "mdblist_api_key");
    secrets.premiumize_api_key = secret_string(values, "premiumize_api_key");
    secrets.realdebrid_api_key = secret_string(values, "realdebrid_api_key");
    for ((section, key), value) in values {
        if section == "secrets.extra_slots" || section == "extra_slots" {
            if let TomlValue::String(secret) = value {
                secrets.extra_slots.insert(key.clone(), secret.clone());
            }
        }
    }
    Ok(())
}

fn secret_string(values: &HashMap<(String, String), TomlValue>, key: &str) -> Option<String> {
    string_value(values, "api_keys", key)
        .or_else(|| string_value(values, "secrets", key))
        .or_else(|| string_value(values, "", key))
        .and_then(non_empty)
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
    if let Some(v) = env_bool("VELVET_ENABLE_IROH_QUIC") {
        config.enable_iroh_quic = v;
    }
    if let Some(v) = env_bool("VELVET_IROH_ENABLED") {
        config.enable_iroh_quic = v;
    }
    if let Some(v) = env_string("VELVET_IROH_ALLOWED_PEERS") {
        config.iroh_allowed_peers = split_list(&v);
    }
    if let Some(v) = env_bool("VELVET_IROH_ALLOW_ANY_PEER") {
        config.iroh_allow_any_peer = v;
    }
    if let Some(v) = env_bool("VELVET_REQUIRE_AUTH") {
        config.require_auth = v;
    }
    if let Some(v) = env_bool("VELVET_ENABLE_LOCAL_IMPORT") {
        config.enable_local_import = v;
    }
    if let Some(v) = env_string("VELVET_IMPORT_DIR") {
        config.import_dir = PathBuf::from(v);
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
    if let Some(v) = env_string("VELVET_IMPORT_REDLIGHT") {
        config.import_redlight = Some(PathBuf::from(v));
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

/// Warn about and repair group/world-readable secret files (secrets.toml,
/// the iroh key) to mode 0600. No-op off Unix.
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

pub fn config_file_path(cli: &CliOptions) -> &Path {
    cli.config_path
        .as_deref()
        .unwrap_or_else(|| Path::new("velvet.toml"))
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
            "--no-iroh".into(),
            "--import-redlight".into(),
            "/tmp/watched.db".into(),
        ])
        .unwrap();
        assert_eq!(cli.config_path.as_deref(), Some(Path::new("custom.toml")));
        assert_eq!(cli.bind_addr.as_deref(), Some("127.0.0.1:9999"));
        assert!(cli.no_web_remote);
        assert!(cli.no_iroh);
        assert_eq!(
            cli.import_redlight.as_deref(),
            Some(Path::new("/tmp/watched.db"))
        );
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
enable_iroh_quic = false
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
        assert!(!loaded.brain.enable_iroh_quic);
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
        let values = parse_simple_toml(
            "[brain]\nname = \"A \\\"quoted\\\" brain\" # comment\nbind_addr=\"x\"\n",
        )
        .unwrap();
        assert_eq!(
            string_value(&values, "brain", "name").as_deref(),
            Some("A \"quoted\" brain")
        );
    }

    #[test]
    fn secure_defaults_and_toggles() {
        let config = BrainConfig::default();
        assert!(!config.enable_iroh_quic, "iroh must be opt-in");
        assert!(!config.require_auth);
        assert!(!config.enable_local_import);
        assert!(!config.iroh_allow_any_peer);
        assert!(config.import_dir.ends_with(".local/share/velvet/imports"));

        let values = parse_simple_toml(
            "[brain]\niroh_enabled = true\nrequire_auth = true\niroh_allowed_peers = \"a, b\"\n",
        )
        .unwrap();
        let mut config = BrainConfig::default();
        apply_brain_values(&mut config, &values).unwrap();
        assert!(config.enable_iroh_quic && config.require_auth);
        assert_eq!(config.iroh_allowed_peers, ["a", "b"]);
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
}
