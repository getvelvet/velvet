use std::fs;
use std::io::ErrorKind;
use std::str::FromStr;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::{Output, config_path, http_url};
use crate::config::{self, CliOptions};

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Path,
    Url,
    Bind,
    Boolean,
    Minutes,
}

#[derive(Clone, Copy)]
pub struct Key {
    section: &'static str,
    name: &'static str,
    kind: Kind,
}

const KEYS: &[Key] = &[
    Key::new("brain", "name", Kind::Text),
    Key::new("brain", "bind_addr", Kind::Bind),
    Key::new("brain", "data_dir", Kind::Path),
    Key::new("brain", "plugins_dir", Kind::Path),
    Key::new("brain", "enable_web_remote", Kind::Boolean),
    Key::new("brain", "require_auth", Kind::Boolean),
    Key::new("brain", "lan_url", Kind::Url),
    Key::new("brain", "tailscale_url", Kind::Url),
    Key::new("brain", "web_remote_dir", Kind::Path),
    Key::new("brain", "enable_mdns", Kind::Boolean),
    Key::new("brain", "update_check", Kind::Boolean),
    Key::new("catalog", "warm_interval_mins", Kind::Minutes),
    Key::new("catalog", "adapter_sync_interval_mins", Kind::Minutes),
    Key::new("catalog", "prewarm_artwork", Kind::Boolean),
    Key::new("scrapers", "builtin", Kind::Boolean),
    Key::new("trailer", "proxy", Kind::Boolean),
    Key::new("secrets", "path", Kind::Path),
];

impl Key {
    const fn new(section: &'static str, name: &'static str, kind: Kind) -> Self {
        Self {
            section,
            name,
            kind,
        }
    }

    pub(super) fn parse_value(self, raw: &str) -> Result<toml_edit::Value> {
        let expected = match self.kind {
            Kind::Boolean => {
                if let Ok(value) = raw.parse::<bool>() {
                    return Ok(value.into());
                }
                "true or false"
            }
            Kind::Minutes => {
                if let Ok(value) = raw.parse::<i64>()
                    && value >= 0
                {
                    return Ok(value.into());
                }
                "a nonnegative integer such as 30"
            }
            Kind::Text => return Ok(raw.into()),
            Kind::Path if !raw.trim().is_empty() && !raw.contains('\0') => return Ok(raw.into()),
            Kind::Path => "a filesystem path",
            Kind::Url if raw.is_empty() || http_url(raw).is_ok() => return Ok(raw.into()),
            Kind::Url => "an HTTP(S) base URL, or an empty string to clear it",
            Kind::Bind if valid_bind(raw) => return Ok(raw.into()),
            Kind::Bind => "HOST:PORT, for example 0.0.0.0:7420 or [::]:7420",
        };
        bail!("{}.{} expects {expected}", self.section, self.name);
    }
}

fn valid_bind(raw: &str) -> bool {
    if raw.parse::<std::net::SocketAddr>().is_ok() {
        return true;
    }
    raw.rsplit_once(':').is_some_and(|(host, port)| {
        !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
            && port.parse::<u16>().is_ok()
    })
}

impl FromStr for Key {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        raw.split_once('.').and_then(|(section, name)| {
            KEYS.iter().copied().find(|key| key.section == section && key.name == name)
        }).context("unknown config key. Run velvet-brain config get to list keys; use auth or setup-url for credentials")
    }
}

pub(super) fn get(cli: &CliOptions, key: Option<Key>) -> Result<Output> {
    // Deliberately avoid loading or repairing the secrets file.
    let c = config::load_client_brain(cli)?;
    let value = json!({
        "brain": {
            "name": c.name,
            "bind_addr": c.bind_addr,
            "data_dir": c.data_dir,
            "plugins_dir": c.plugins_dir,
            "enable_web_remote": c.enable_web_remote,
            "require_auth": c.require_auth,
            "lan_url": c.lan_url,
            "tailscale_url": c.tailscale_url,
            "web_remote_dir": c.web_remote_dir,
            "enable_mdns": c.enable_mdns,
            "update_check": c.update_check,
        },
        "catalog": {
            "warm_interval_mins": c.warm_interval_mins,
            "adapter_sync_interval_mins": c.adapter_sync_interval_mins,
            "prewarm_artwork": c.prewarm_artwork,
        },
        "scrapers": { "builtin": c.builtin_scrapers },
        "trailer": { "proxy": c.trailer_proxy },
        "secrets": { "path": c.secrets_path },
    });
    match key {
        None => Output::new(value),
        Some(key) => {
            let result = &value[key.section][key.name];
            let mut output = Output::new(json!({
                "key": format!("{}.{}", key.section, key.name),
                "value": result,
            }))?;
            if let Value::String(value) = result {
                output = output.human(value.clone());
            } else {
                output = output.human(result.to_string());
            }
            Ok(output)
        }
    }
}

pub(super) fn set(cli: &CliOptions, key: Key, value: toml_edit::Value) -> Result<Output> {
    let path = config_path(cli);
    let _lock = config::lock_for_update(&path)?;
    let mut document = match fs::read_to_string(&path) {
        Ok(text) => text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|_| anyhow!("invalid velvet.toml. Fix its TOML syntax before editing"))?,
        Err(err) if err.kind() == ErrorKind::NotFound => toml_edit::DocumentMut::new(),
        Err(err) => return Err(err).context("could not read velvet.toml"),
    };
    config::set_config_value(&mut document, key.section, key.name, value.clone())?;
    config::write_brain_config_atomic(&path, &document)?;
    let value = match value {
        toml_edit::Value::Boolean(value) => json!(value.value()),
        toml_edit::Value::Integer(value) => json!(value.value()),
        toml_edit::Value::String(value) => json!(value.value()),
        _ => unreachable!("CLI config values are scalar"),
    };
    Output::new(json!({
        "config_path": path,
        "key": format!("{}.{}", key.section, key.name),
        "value": value,
        // velvet.toml is read at startup; only secrets.toml hot-reloads.
        "restart_required": true,
    }))
}
