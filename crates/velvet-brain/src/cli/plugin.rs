use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use flate2::read::MultiGzDecoder;
use reqwest::{Method, redirect::Policy};
use serde_json::json;
use sha2::{Digest, Sha256};
use url::{Host, Url};
use velvet_plugins::{MAX_PLUGIN_FILE_BYTES, MAX_PLUGINS, PluginHost, SecretConfig};
use velvet_proto::{
    DiagnosticPlugin, DiagnosticsReport,
    net::{is_local_hostname, is_public_ip},
};

use super::{BrainClient, Output, local_admin_token, local_url, response_json};
use crate::config::{self, BrainConfig, CliOptions};

const SUFFIX: &str = ".component.wasm";
const MAX_DOWNLOAD: u64 = 20 * 1024 * 1024;
const MAX_UNPACKED: u64 = 64 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 256;

pub(super) fn checked_id(id: &str) -> Result<&str> {
    let mut bytes = id.bytes();
    let first_ok = bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    ensure!(
        first_ok
            && bytes
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')),
        "plugin id must start with a lowercase letter or digit and contain only lowercase letters, digits, hyphens, or underscores"
    );
    Ok(id)
}

fn checked_name(name: &str) -> Result<&str> {
    let id = name
        .strip_suffix(SUFFIX)
        .context("expected a .component.wasm filename")?;
    checked_id(id)?;
    Ok(name)
}

fn is_archive(name: &str) -> bool {
    name.ends_with(".tar.gz") || name.ends_with(".tgz")
}

fn read_bounded(mut reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "source exceeds {limit} bytes");
    Ok(bytes)
}

fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // An operator can select a FIFO by mistake. Opening it must not wait
        // for a writer before we can reject it as a non-regular file.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "plugin source must be a regular file");
    ensure!(metadata.len() <= limit, "source exceeds {limit} bytes");
    read_bounded(file, limit).with_context(|| format!("read {}", path.display()))
}

type Components = BTreeMap<String, Vec<u8>>;

fn insert_component(components: &mut Components, name: &str, bytes: Vec<u8>) -> Result<()> {
    checked_name(name)?;
    ensure!(
        bytes.starts_with(b"\0asm"),
        "{name} is missing the Wasm magic bytes"
    );
    ensure!(!components.contains_key(name), "duplicate component {name}");
    ensure!(
        components.len() < MAX_PLUGINS,
        "too many components (limit {MAX_PLUGINS})"
    );
    components.insert(name.into(), bytes);
    Ok(())
}

fn read_archive(bytes: &[u8]) -> Result<Components> {
    let decoder = MultiGzDecoder::new(bytes).take(MAX_UNPACKED + 1);
    let mut archive = tar::Archive::new(decoder);
    let mut components = Components::new();
    // Use raw entries so extensions cannot silently override the checked path or type.
    for (index, entry) in archive.entries()?.raw(true).enumerate() {
        ensure!(index < MAX_ARCHIVE_ENTRIES, "too many archive entries");
        let entry = entry?;
        let path = entry.path_bytes();
        let path = std::str::from_utf8(&path).context("archive entry path must be UTF-8")?;
        ensure!(
            !path.is_empty()
                && !path.starts_with('/')
                && !path.contains(['\\', ':'])
                && !path.split('/').any(|part| part == ".."),
            "unsafe archive entry path"
        );
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_file() || kind.is_dir(),
            "unsupported archive entry type"
        );
        let name = path.rsplit('/').next().expect("nonempty path");
        if kind.is_file() && name.ends_with(SUFFIX) {
            let name = checked_name(name)?.to_owned();
            ensure!(
                entry.size() <= MAX_PLUGIN_FILE_BYTES,
                "{name} exceeds the component size limit"
            );
            let size = entry.size();
            let bytes = read_bounded(entry, MAX_PLUGIN_FILE_BYTES)?;
            ensure!(bytes.len() as u64 == size, "truncated component {name}");
            insert_component(&mut components, &name, bytes)?;
        }
    }
    // Read the gzip trailer and check for payloads after the tar end marker.
    let mut reader = archive.into_inner();
    let mut buffer = [0; 8192];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        ensure!(
            buffer[..read].iter().all(|&b| b == 0),
            "unexpected data after tar entries"
        );
    }
    ensure!(
        reader.limit() > 0,
        "archive exceeds {MAX_UNPACKED} unpacked bytes"
    );
    Ok(components)
}

fn public_https(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && match url.host() {
            Some(Host::Domain(name)) => {
                !is_local_hostname(name.to_ascii_lowercase().trim_end_matches('.'))
            }
            Some(Host::Ipv4(ip)) => is_public_ip(ip.into()),
            Some(Host::Ipv6(ip)) => is_public_ip(ip.into()),
            None => false,
        }
}

async fn download(url: Url) -> Result<Vec<u8>> {
    ensure!(
        public_https(&url),
        "plugin downloads require a public HTTPS URL without credentials"
    );
    // The resolver filters the addresses used by the actual connection. The
    // redirect policy also checks literal addresses, which bypass DNS.
    let client = velvet_artwork::public_client_builder()
        .https_only(true)
        .referer(false)
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(60))
        .redirect(Policy::custom(|hop| {
            if hop.previous().len() <= 5 && public_https(hop.url()) {
                hop.follow()
            } else {
                hop.error("plugin download redirect refused")
            }
        }))
        .no_gzip()
        .build()?;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    ensure!(
        response.status().is_success(),
        "plugin download failed (HTTP {})",
        response.status()
    );
    ensure!(
        response.content_length().unwrap_or(0) <= MAX_DOWNLOAD,
        "download exceeds {MAX_DOWNLOAD} bytes"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            bytes.len() as u64 + chunk.len() as u64 <= MAX_DOWNLOAD,
            "download exceeds {MAX_DOWNLOAD} bytes"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn check_source_name(name: &str) -> Result<()> {
    if !is_archive(name) {
        checked_name(name)?;
    }
    Ok(())
}

async fn source_components(source: &str, hash: Option<[u8; 32]>) -> Result<Components> {
    let (name, bytes) = if source.contains("://") {
        let url = Url::parse(source).context("invalid plugin download URL")?;
        let name = url.path().rsplit('/').next().unwrap_or_default().to_owned();
        check_source_name(&name)?;
        (name, download(url).await?)
    } else {
        let path = Path::new(source);
        if path.is_dir() {
            ensure!(
                hash.is_none(),
                "--sha256 requires a component file or archive"
            );
            return read_directory(path);
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("expected a plugin source filename")?;
        check_source_name(name)?;
        (name.into(), read_file(path, MAX_DOWNLOAD)?)
    };
    if let Some(expected) = hash {
        ensure!(Sha256::digest(&bytes)[..] == expected, "SHA-256 mismatch");
    }
    if is_archive(&name) {
        return read_archive(&bytes).context("read plugin archive");
    }
    ensure!(
        bytes.len() as u64 <= MAX_PLUGIN_FILE_BYTES,
        "{name} exceeds the component size limit"
    );
    let mut components = Components::new();
    insert_component(&mut components, &name, bytes)?;
    Ok(components)
}

fn read_directory(dir: &Path) -> Result<Components> {
    let mut components = Components::new();
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let filename = entry.file_name();
        let Some(name) = filename.to_str().filter(|name| name.ends_with(SUFFIX)) else {
            continue;
        };
        checked_name(name)?;
        ensure!(
            entry.file_type()?.is_file(),
            "{name} must be a regular file"
        );
        let bytes = read_file(
            &entry.path(),
            MAX_PLUGIN_FILE_BYTES.min(MAX_UNPACKED - total),
        )?;
        total += bytes.len() as u64;
        insert_component(&mut components, name, bytes)?;
    }
    Ok(components)
}

fn component_files(dir: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("read {}", dir.display())),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.path().is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(SUFFIX) {
                files.push(name);
            }
        }
    }
    files.sort_unstable();
    Ok(files)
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
    let config = config::load_brain(cli)?;
    let files = component_files(&config.plugins_dir)?;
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
    let config = config::load_brain(cli)?;
    let components = source_components(source, hash).await?;
    ensure!(
        !components.is_empty(),
        "source contains no .component.wasm files"
    );
    let dir = &config.plugins_dir;
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let stage = tempfile::Builder::new()
        .prefix(".velvet-install-")
        .tempdir_in(dir)?;
    for (name, bytes) in &components {
        fs::write(stage.path().join(name), bytes)?;
    }

    // The production loader checks the binary component, WIT imports/exports
    // and bounded guest initialization. It has no credentials in this stage.
    let host = PluginHost::load_from_dir(stage.path(), SecretConfig::default()).await?;
    let loaded = host.loaded_plugins();
    for name in components.keys() {
        ensure!(
            loaded
                .iter()
                .any(|plugin| plugin.path == stage.path().join(name)),
            "{name} is not a loadable Velvet component or has a duplicate plugin id"
        );
    }
    drop(host);

    let installed: Vec<_> = components.into_keys().collect();
    {
        let _lock = config::lock_for_update(&dir.join(".components"))?;
        let mut inventory = component_files(dir)?;
        inventory.extend(installed.iter().cloned());
        inventory.sort_unstable();
        inventory.dedup();
        ensure!(
            inventory.len() <= MAX_PLUGINS,
            "plugin directory would exceed the {MAX_PLUGINS}-component limit"
        );

        // Preflight and save overwritten files before publishing anything.
        let backups = stage.path().join("backups");
        fs::create_dir(&backups)?;
        for name in &installed {
            let dest = dir.join(name);
            match fs::symlink_metadata(&dest) {
                Ok(meta) if meta.is_file() => {
                    fs::hard_link(dest, backups.join(name))?;
                }
                Ok(_) => bail!("destination {name} must be a regular file"),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        for (index, name) in installed.iter().enumerate() {
            if let Err(error) = fs::rename(stage.path().join(name), dir.join(name)) {
                for published in &installed[..index] {
                    let backup = backups.join(published);
                    let dest = dir.join(published);
                    let restored = if backup.exists() {
                        fs::rename(backup, dest)
                    } else {
                        fs::remove_file(dest)
                    };
                    if let Err(rollback) = restored {
                        let backup_dir = stage.keep();
                        bail!(
                            "could not install {name}: {error}; rollback of {published} failed: {rollback} (staging retained at {})",
                            backup_dir.display()
                        );
                    }
                }
                return Err(error).with_context(|| format!("install {name}"));
            }
        }
    }
    let reloaded = reload_local(&config).await;
    let mut human = format!("Installed {} in {}.", installed.join(", "), dir.display());
    human.push_str(reload_status(reloaded));
    Ok(Output::new(json!({
        "plugins_dir": dir,
        "installed": installed,
        "reloaded": reloaded,
    }))?
    .human(human))
}

pub(super) async fn remove(cli: &CliOptions, id: &str) -> Result<Output> {
    let name = format!("{}{SUFFIX}", checked_id(id)?);
    let config = config::load_brain(cli)?;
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
